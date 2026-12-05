//! `/api/v1/db-hex`：失败或异常数据库的二进制 Hex 诊断端点（支持内网无法导出文件时拍照或复制排查）。
//!
//! 这里只做 HTTP 这一层：参数校验、监控目录白名单、按 dbnum 找库文件、取失败原因。
//! 读文件、定位、解码页头、排版与 CRC 都在 `data_interface::db_hex_inspect`，
//! 与失败日志（`batch_failure_log`）共用同一套逻辑。
//!
//! 只读、严格限定字节长度（16..=4096）与白名单监控目录内的 E3D 库文件：
//! 不接受来自查询参数的裸路径，避免任意文件读取。
//!
//! 带 `failure_id` 时先打开 `batch_failure_log` 里的那条记录：记录存了失败那一刻的字节就直接给（不读磁盘），
//! 否则读那条记录对应的当前文件——路径取自本进程写的记录，照样过监控目录白名单。

use std::path::PathBuf;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::Value;

use super::{ApiError, AppState};
use aios_database::data_interface::db_hex_inspect::{
    DEFAULT_HEX_LENGTH, DbHexDump, ErrorLocation, HexInspectParams, captured_dump_from_record, find_file_in_roots,
    inspect_file_hex, parse_error_location, parse_offset_param, pick_best_failure_reason, pick_primary_within_roots,
    resolve_extent_path, verify_path_within_roots,
};
use aios_database::data_interface::dbnum_state::DbnumState;
use aios_database::data_interface::{batch_failure_log, essential_data, project_paths};

#[derive(Debug, Deserialize)]
pub struct DbHexQuery {
    pub dbnum: u32,
    pub extent: Option<u16>,
    pub page: Option<u32>,
    pub offset: Option<String>,
    pub length: Option<usize>,
    pub reason: Option<String>,
    /// 失败记录的编号（`batch_failure_log` 写的 `id`）。空串当没给。
    pub failure_id: Option<String>,
    /// `captured`（缺省）看失败时保存的字节，`current` 读当前文件；只在带 `failure_id` 时起作用。
    pub view: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HexView {
    Captured,
    Current,
}

/// `failure_id` 与 `view` 的校验，规则同部署代理：空值当没给，别的写法 400。
fn parse_failure_selector(
    failure_id: Option<&str>,
    view: Option<&str>,
) -> Result<(Option<String>, Option<HexView>), String> {
    let failure_id = match failure_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) if batch_failure_log::is_valid_failure_id(id) => Some(id.to_string()),
        Some(_) => return Err("failure_id 只能是 1..=64 个字母、数字或 . _ -".to_string()),
        None => None,
    };
    let view = match view.map(str::trim).filter(|s| !s.is_empty()) {
        Some("captured") => Some(HexView::Captured),
        Some("current") => Some(HexView::Current),
        Some(_) => return Err("view 只能是 captured 或 current".to_string()),
        None => None,
    };
    Ok((failure_id, view))
}

/// 打开一条失败记录之后，这一次给哪份字节。
#[derive(Debug)]
enum RecordPlan {
    Captured(Box<DbHexDump>),
    /// 读当前文件。路径与原话取自那条记录；记录里没有路径时照不带 `failure_id` 的办法找文件。
    Current {
        file_path: Option<PathBuf>,
        reason: Option<String>,
        note: Option<String>,
    },
}

const NO_SAVED_BYTES_NOTE: &str =
    "这条失败记录没有保存失败时的字节（老版本的记录、park 记录，或失败当时文件读不出），下面是当前文件";

fn plan_for_record(record: &Value, dbnum: u32, view: HexView) -> Result<RecordPlan, String> {
    let recorded = record.get("dbnum").and_then(Value::as_u64);
    if recorded != Some(u64::from(dbnum)) {
        return Err(format!(
            "失败记录 {} 是 dbnum={} 的，与请求的 dbnum={dbnum} 对不上",
            record.get("id").and_then(Value::as_str).unwrap_or("?"),
            recorded.map_or_else(|| "?".to_string(), |n| n.to_string()),
        ));
    }
    if view == HexView::Captured
        && let Some(dump) = captured_dump_from_record(record)
    {
        return Ok(RecordPlan::Captured(Box::new(dump)));
    }
    let text = |key: &str| {
        record
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Ok(RecordPlan::Current {
        file_path: text("file_path").map(PathBuf::from),
        reason: text("reason").or_else(|| text("last_reason")),
        note: (view == HexView::Captured).then(|| NO_SAVED_BYTES_NOTE.to_string()),
    })
}

fn allowed_watch_roots(db_option: &aios_core::options::DbOption) -> Vec<PathBuf> {
    let mut dirs = project_paths::discovered_watch_dirs();
    if dirs.is_empty() {
        dirs = project_paths::plan_watch_dirs(db_option).dirs();
    } else {
        for planned in project_paths::plan_watch_dirs(db_option).dirs() {
            if !dirs.contains(&planned) {
                dirs.push(planned);
            }
        }
    }
    let mut out = Vec::new();
    for dir in dirs {
        if let Ok(canon) = std::fs::canonicalize(&dir)
            && !out.contains(&canon)
        {
            out.push(canon);
        }
    }
    out
}

fn select_auto_location(
    explicit_given: bool,
    record_reason: Option<&str>,
    query_reason: Option<&str>,
    fallback_reason: Option<&str>,
) -> Option<ErrorLocation> {
    if explicit_given {
        return None;
    }
    record_reason
        .and_then(parse_error_location)
        .or_else(|| query_reason.and_then(parse_error_location))
        .or_else(|| fallback_reason.and_then(parse_error_location))
}

fn resolve_primary_and_reason_blocking(
    roots: &[PathBuf],
    dbnum: u32,
    record_path: Option<PathBuf>,
    dbnum_state_path: Option<PathBuf>,
) -> (Option<PathBuf>, Option<String>) {
    let recent = batch_failure_log::recent(
        &["batch_failure", "batch_park"],
        None,
        Some(dbnum),
        10,
    );
    let records = recent
        .get("records")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut candidates = Vec::new();
    if let Some(rp) = record_path {
        candidates.push(rp);
    }
    for rec in records {
        if let Some(fp) = rec
            .get("file_path")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            candidates.push(PathBuf::from(fp));
        }
    }
    if let Some(dp) = dbnum_state_path {
        candidates.push(dp);
    }

    let mut found_reason = pick_best_failure_reason(records);
    let mut preferred_names = Vec::new();
    let ess = essential_data::health();
    if let Some(libs) = ess.get("libraries").and_then(|v| v.as_array()) {
        for lib in libs {
            if lib.get("dbnum").and_then(|v| v.as_u64()) != Some(u64::from(dbnum)) {
                continue;
            }
            if let Some(file) = lib
                .get("file")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            {
                preferred_names.push(file.to_string());
            }
            if found_reason
                .as_deref()
                .and_then(parse_error_location)
                .is_none()
                && let Some(r) = lib
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            {
                found_reason = Some(r.to_string());
            }
        }
    }

    let found_path = pick_primary_within_roots(&candidates, roots)
        .or_else(|| find_file_in_roots(roots, dbnum, &preferred_names));
    (found_path, found_reason)
}

/// `GET /api/v1/db-hex?dbnum=&extent=&page=&offset=&length=&reason=&failure_id=&view=`
///
/// 带 `failure_id`、`view` 不是 `current` 且记录存了字节时，给存下的那段（不读磁盘、不看 extent / page / offset）；
/// 记录没存字节或 `view=current` 时读那条记录对应的当前文件，没给位置就按记录的原话定位。记录找不到时照不带
/// `failure_id` 的办法读当前文件，`note` 里说明；记录的 dbnum 与请求不符回 400。
pub async fn db_hex(
    State(state): State<AppState>,
    Query(query): Query<DbHexQuery>,
) -> Result<Json<DbHexDump>, ApiError> {
    if query.dbnum == 0 {
        return Err(ApiError::bad_request("dbnum 必须为正整数"));
    }
    if query.extent == Some(0) {
        return Err(ApiError::bad_request("extent 必须大于或等于 1"));
    }
    let explicit_offset = match query.offset.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            Some(parse_offset_param(raw).map_err(ApiError::bad_request)?)
        }
        _ => None,
    };
    let (failure_id, view) = parse_failure_selector(query.failure_id.as_deref(), query.view.as_deref())
        .map_err(ApiError::bad_request)?;

    let dbnum = query.dbnum;
    let dbnum_state_path = match tokio::time::timeout(Duration::from_secs(3), DbnumState::read(dbnum)).await {
        Ok(Ok(Some(st))) if !st.file_path.trim().is_empty() => Some(PathBuf::from(st.file_path)),
        _ => None,
    };

    let db_option = state.mgr.db_option.clone();
    let req_extent = query.extent;
    let req_page = query.page;
    let req_length = query.length.unwrap_or(DEFAULT_HEX_LENGTH);
    let query_reason = query
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let dump = tokio::task::spawn_blocking(move || -> Result<DbHexDump, ApiError> {
        let mut opened_id: Option<String> = None;
        let mut record_path: Option<PathBuf> = None;
        let mut record_reason: Option<String> = None;
        let mut note: Option<String> = None;

        if let Some(id) = failure_id {
            match batch_failure_log::find_by_id(&id, None) {
                None => {
                    note = Some(format!(
                        "没找到失败记录 {id}（超出了回读的天数，或编号不对），下面是当前文件，照不带失败记录时的办法定位"
                    ));
                }
                Some(record) => {
                    match plan_for_record(&record, dbnum, view.unwrap_or(HexView::Captured))
                        .map_err(ApiError::bad_request)?
                    {
                        RecordPlan::Captured(mut dump) => {
                            if req_extent.is_some() || req_page.is_some() || explicit_offset.is_some() {
                                dump.note = Some(
                                    "失败时只保存了这一段，extent / page / offset 对它不起作用；要看别的位置请改看当前文件（view=current）"
                                        .to_string(),
                                );
                            }
                            return Ok(*dump);
                        }
                        RecordPlan::Current { file_path, reason, note: why } => {
                            opened_id = Some(id);
                            record_path = file_path;
                            record_reason = reason;
                            note = why;
                        }
                    }
                }
            }
        } else if view == Some(HexView::Captured) {
            note = Some("没有给 failure_id，取不到失败时保存的字节，下面是当前文件".to_string());
        }

        let roots = allowed_watch_roots(&db_option);
        if roots.is_empty() {
            return Err(ApiError::coded(
                StatusCode::FORBIDDEN,
                "forbidden",
                "没有已配置的数据库监控目录，无法定位库文件",
            ));
        }

        let (primary_path, fallback_reason) =
            resolve_primary_and_reason_blocking(&roots, dbnum, record_path, dbnum_state_path);
        let Some(primary_path) = primary_path else {
            return Err(ApiError::not_found(format!(
                "未在监控目录与失败账本中找到 dbnum={dbnum} 对应的数据库文件"
            )));
        };

        let auto_loc = select_auto_location(
            req_extent.is_some() || req_page.is_some() || explicit_offset.is_some(),
            record_reason.as_deref(),
            query_reason.as_deref(),
            fallback_reason.as_deref(),
        );
        // 按失败记录打开时以记录里的原话为准：面板带来的是代理拼过的那行字（前面可能加了「已停自动重跑：」）。
        let effective_reason = record_reason.or(query_reason).or(fallback_reason);

        let target_extent = req_extent
            .or_else(|| auto_loc.as_ref().and_then(|l| l.extent))
            .unwrap_or(1);
        let target_page = req_page.or_else(|| auto_loc.as_ref().and_then(|l| l.page));
        // 错误原话指向的偏移：即使显示起点是页首，也要在页面上高亮它。
        let error_offset = auto_loc.as_ref().and_then(|l| l.offset);
        let target_offset = explicit_offset.or(error_offset);
        let auto_located_from = auto_loc.map(|l| l.label);

        let candidate_path = resolve_extent_path(&primary_path, target_extent);
        let target_canon = verify_path_within_roots(&candidate_path, &roots).map_err(|msg| {
            if msg.starts_with("拒绝访问") {
                ApiError::coded(StatusCode::FORBIDDEN, "forbidden", msg)
            } else {
                let logical = project_paths::logical_file_name(&candidate_path)
                    .unwrap_or_else(|| format!("dbnum={dbnum} extent={target_extent}"));
                ApiError::not_found(format!("extent {target_extent} 对应文件不存在或不可访问: {logical}"))
            }
        })?;

        let mut dump = inspect_file_hex(
            &target_canon,
            dbnum,
            target_extent,
            HexInspectParams {
                extent: Some(target_extent),
                page: target_page,
                offset: target_offset,
                length: req_length,
                reason: effective_reason,
                auto_located_from,
                error_offset,
            },
        )
        .map_err(ApiError::bad_request)?;

        dump.failure_id = opened_id;
        dump.note = note;
        Ok(dump)
    })
    .await
    .map_err(|e| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", format!("{e}")))??;

    Ok(Json(dump))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_database::data_interface::db_hex_inspect::{HexSource, capture_failure_hex_context};
    use serde_json::json;

    const ID: &str = "bf-20261203T130914.123-5100-1";
    const REASON: &str = "extent 1 page 2 is page type 4294967295, not a session page (type 3)";

    fn record(file_path: Option<&str>, hex_context: Option<Value>) -> Value {
        json!({
            "event": "batch_failure",
            "at": "2026-12-03T13:09:14.123+08:00",
            "id": ID,
            "dbnum": 5100,
            "file_path": file_path,
            "reason": REASON,
            "hex_context": hex_context,
        })
    }

    #[test]
    fn failure_id_and_view_follow_the_agent_rules() {
        assert_eq!(parse_failure_selector(None, None), Ok((None, None)));
        assert_eq!(parse_failure_selector(Some(""), Some("  ")), Ok((None, None)), "空值当没给");
        assert_eq!(
            parse_failure_selector(Some(&format!(" {ID} ")), Some("current")),
            Ok((Some(ID.to_string()), Some(HexView::Current)))
        );
        assert_eq!(
            parse_failure_selector(Some(ID), Some("captured")),
            Ok((Some(ID.to_string()), Some(HexView::Captured)))
        );
        assert!(parse_failure_selector(Some(&"a".repeat(64)), None).is_ok());
        assert!(parse_failure_selector(Some(&"a".repeat(65)), None).is_err());
        for bad_id in ["bf 1", "../logs/x", "编号"] {
            assert!(parse_failure_selector(Some(bad_id), None).is_err(), "{bad_id}");
        }
        for bad_view in ["later", "CURRENT", "saved"] {
            assert!(parse_failure_selector(None, Some(bad_view)).is_err(), "{bad_view}");
        }
    }

    #[test]
    fn a_record_with_saved_bytes_is_served_as_captured() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("ams5100_0001");
        let mut raw = vec![0u8; 4 * 2048];
        raw[0x34..0x38].copy_from_slice(&512u32.to_be_bytes());
        raw[2 * 2048..2 * 2048 + 16].fill(0xff);
        std::fs::write(&path, &raw).unwrap();
        let fp = path.to_string_lossy().into_owned();
        let rec = record(Some(&fp), capture_failure_hex_context(&fp, 5100, REASON));

        match plan_for_record(&rec, 5100, HexView::Captured) {
            Ok(RecordPlan::Captured(dump)) => {
                assert_eq!(dump.source, HexSource::Captured);
                assert_eq!(dump.failure_id.as_deref(), Some(ID));
                assert_eq!(dump.captured_at.as_deref(), Some("2026-12-03T13:09:14.123+08:00"));
                assert_eq!(dump.page, Some(2));
                assert!(!dump.truncated);
            }
            other => panic!("要给失败时保存的字节: {other:?}"),
        }
        match plan_for_record(&rec, 5100, HexView::Current) {
            Ok(RecordPlan::Current { file_path, reason, note }) => {
                assert_eq!(file_path, Some(PathBuf::from(&fp)));
                assert_eq!(reason.as_deref(), Some(REASON));
                assert!(note.is_none(), "view=current 是人自己选的，不用解释");
            }
            other => panic!("view=current 要读当前文件: {other:?}"),
        }
    }

    #[test]
    fn a_record_without_saved_bytes_falls_back_to_the_current_file_with_a_note() {
        let rec = record(Some(r"D:\release\JEU000\ams5100_0001"), None);
        match plan_for_record(&rec, 5100, HexView::Captured) {
            Ok(RecordPlan::Current { file_path, reason, note }) => {
                assert_eq!(file_path, Some(PathBuf::from(r"D:\release\JEU000\ams5100_0001")));
                assert_eq!(reason.as_deref(), Some(REASON));
                assert_eq!(note.as_deref(), Some(NO_SAVED_BYTES_NOTE));
            }
            other => panic!("{other:?}"),
        }

        let park = json!({
            "event": "batch_park",
            "id": "bp-20261203T130914.123-5100-2",
            "dbnum": 5100,
            "file_path": null,
            "last_reason": "读取增量数据失败: boom",
        });
        match plan_for_record(&park, 5100, HexView::Captured) {
            Ok(RecordPlan::Current { file_path, reason, note }) => {
                assert!(file_path.is_none(), "没有路径时交给按 dbnum 找文件的老办法");
                assert_eq!(reason.as_deref(), Some("读取增量数据失败: boom"));
                assert_eq!(note.as_deref(), Some(NO_SAVED_BYTES_NOTE));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_record_of_another_dbnum_is_refused() {
        let err = plan_for_record(&record(None, None), 5101, HexView::Captured).unwrap_err();
        assert!(err.contains("5100") && err.contains("5101") && err.contains(ID), "{err}");
        assert!(
            plan_for_record(&json!({ "id": ID }), 5100, HexView::Current).is_err(),
            "没有 dbnum 的记录对不上任何库"
        );
    }

    #[test]
    fn auto_location_falls_back_from_unlocatable_summary_to_failure_location() {
        let loc = select_auto_location(
            false,
            None,
            Some("DICT 5100: 入库失败 3 次"),
            Some("extent 1 page 47 is page type 4294967295"),
        )
        .unwrap();
        assert_eq!((loc.extent, loc.page), (Some(1), Some(47)));
    }
}
