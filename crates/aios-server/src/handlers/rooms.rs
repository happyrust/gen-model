#![allow(unused_imports)]
use std::str::FromStr;
use std::time::Duration;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use anyhow::Context;
use axum::Json;
use axum::body::Body;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use aios_database::data_interface::initialization_phase::InitializationNotReady;
use aios_database::data_interface::on_demand_model::{
    ModelGenerationInProgress, ModelStaleAfterGeneration, UnresolvableRoot,
};
use aios_database::fast_model::{rule_check, spatial_clearance, spatial_query, surface_clearance};
use crate::{ApiError, AppState, ServiceIdentity};
use super::*;

/// 生成前的常驻房间模型门：本进程算得了房间（`room_membership()`）时，每次生成的落库 flush 都会冻房间计算器
/// （`persist_roots_batched` → `frozen_room_calculator`），常驻 `Loading`/`Blocked` 时等不到它——
/// 不加这道门，请求会跑完整趟几何再让 write-behind flush 把全部根记 `Blocked`，响应却已经回 200。
/// 在开工前快败成 409/updating（可重试冲突），与 `ensure_error` 归的同一码，任何介质、任何路由同判。
///
/// 「重新初始化房间模型」从触发到逐库重算结束，这道门同样不放（Spec 036 FR-031）：那一趟的后半段跑在就绪 /
/// 有缺口之下，只看生命周期拦不住。判定在 [`room_generation_door`]。
pub(crate) fn require_room_resident_ready() -> Result<(), ApiError> {
    use aios_database::fast_model::room_resident as resident;
    let room_membership = aios_database::options::room_membership();
    // 先问计算器、后看「有一趟在做」：反过来的话，两次读之间开始的那一趟若正好处在生命周期被开工前对齐
    // 改写成就绪的那一小段里，两样都会放行。
    let calculator = if room_membership {
        resident::current_for_calculation()
            .map(|_| ())
            .map_err(|error| error.to_string())
    } else {
        Ok(())
    };
    room_generation_door(
        room_membership,
        resident::rebuild_in_progress(),
        &resident::progress(),
        calculator,
    )
    .map_err(|message| ApiError::coded(StatusCode::CONFLICT, "updating", message))
}

/// 整库生成的两条异步入口（[`dbnum_model_rebuild`]、[`dbnum_model_ensure`]）的房间门：只拦「重新初始化房间模型」
/// 那一趟——从占门到逐库重算走完，经接口触发的生成一律 409 `updating`（Spec 036 FR-031），判定与文案同
/// [`require_room_resident_ready`]（[`room_generation_door`] 的前两条）。常驻模型装载中 / 未通过不归这道门管：
/// 那两种情形下这两条入口原来怎么受理、现在还怎么受理，任务自己的准入与对齐不在这里改。
pub(crate) fn require_no_room_reinit_in_progress() -> Result<(), ApiError> {
    use aios_database::fast_model::room_resident as resident;
    room_generation_door(
        aios_database::options::room_membership(),
        resident::rebuild_in_progress(),
        &resident::progress(),
        Ok(()),
    )
    .map_err(|message| ApiError::coded(StatusCode::CONFLICT, "updating", message))
}

/// [`require_room_resident_ready`] 的判定，纯函数。本进程不算房间（`room_membership` 关）= 没有这道门；
/// 其余按次序：
/// 1. 有一趟重新初始化在做（`reinit_active`：从占门到那一趟走完）→ 不接；
/// 2. 逐库重算在飞（`edge_recompute_in_flight`）→ 不接；
/// 3. 冻不出房间计算器（装载中 / 未通过，`calculator` 带着原因）→ 不接，原因照传。
///
/// 前两种的文案带当前阶段与进度（[`room_progress_text`]），并以 `RESIDENT_MODEL_UPDATING` 打头——与装载中
/// 那一种（`room_resident::ensure_ready`）同一个前缀。调用方一律回 409 `updating`，客户端按「稍后重试」处理。
pub(crate) fn room_generation_door(
    room_membership: bool,
    reinit_active: bool,
    progress: &aios_database::fast_model::room_resident::ResidentProgress,
    calculator: Result<(), String>,
) -> Result<(), String> {
    use aios_database::fast_model::room_resident::RESIDENT_MODEL_UPDATING;
    if !room_membership {
        return Ok(());
    }
    if reinit_active {
        return Err(format!(
            "{RESIDENT_MODEL_UPDATING}: 房间模型正在重新初始化（{}），做完之前不接生成任务，请稍后重试",
            room_progress_text(progress)
        ));
    }
    if progress.edge_recompute_in_flight {
        return Err(format!(
            "{RESIDENT_MODEL_UPDATING}: 房间关系正在逐库重算（{}），算完之前不接生成任务，请稍后重试",
            room_progress_text(progress)
        ));
    }
    calculator
}

/// 进度帧的一句话：阶段名，加上这一阶段数的那一对「已完成 / 总数」。不计数的阶段（`clear`）只有阶段名。
pub(crate) fn room_progress_text(progress: &aios_database::fast_model::room_resident::ResidentProgress) -> String {
    use aios_database::fast_model::room_resident::PANEL_GENERATE_PHASE;
    let counted = match progress.phase.as_str() {
        "source-snapshot" => Some((progress.files_done, progress.files_total, "个设计库文件")),
        PANEL_GENERATE_PHASE => Some((progress.panels_done, progress.panels_total, "块面板")),
        "mesh-warm" => Some((progress.meshes_done, progress.meshes_total, "个网格")),
        "edge-recompute" => Some((progress.dbnums_done, progress.dbnums_total, "个库")),
        _ => None,
    };
    let phase = if progress.phase.is_empty() {
        "未知"
    } else {
        progress.phase.as_str()
    };
    match counted {
        Some((done, total, unit)) => format!("阶段 {phase}，已完成 {done}/{total} {unit}"),
        None => format!("阶段 {phase}"),
    }
}

#[derive(Debug, Deserialize)]
pub struct RoomRuleUpdateRequest {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub key_words: Option<Vec<String>>,
    #[serde(default)]
    pub room_noun: Option<String>,
    #[serde(default)]
    pub panel_depth: Option<usize>,
    /// 省略 = 不改；空串 `""` = 恢复默认提取（按 `-` 分割取最后一段）；非空 = 正则提取房间号。
    #[serde(default)]
    pub extract_rule: Option<String>,
    /// 省略 = 不改；空串 `""` = 不校验房间号；非空 = 校验房间号的正则。
    #[serde(default)]
    pub name_rule: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct RoomRulePreviewRequest {
    #[serde(default)]
    pub key_words: Option<Vec<String>>,
    #[serde(default)]
    pub room_noun: Option<String>,
    #[serde(default)]
    pub panel_depth: Option<usize>,
    /// 空串或省略 = 按 `-` 分割取最后一段；非空 = 按正则提取（有第 1 捕获组取第 1 组，否则取整段匹配）。
    #[serde(default)]
    pub extract_rule: Option<String>,
    /// 空串或省略 = 不校验房间号；非空 = 校验房间号的正则。
    #[serde(default)]
    pub name_rule: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

pub(crate) fn current_room_rule_response() -> Result<Value, ApiError> {
    use aios_database::fast_model::room_model::{RoomNameMatcher, room_rule_with_matcher};
    use aios_database::fast_model::room_topology::RoomHierarchy;

    let Some(hierarchy) = RoomHierarchy::configured() else {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "unsupported",
            "本进程没有房间体制（编译时没有 project_hd / project_hh 特性）",
        ));
    };
    let option = aios_core::get_db_option();
    let key_words = aios_database::options::effective_room_key_words(option);
    let matcher = RoomNameMatcher::configured();
    let rule = room_rule_with_matcher(&hierarchy, &key_words, &matcher);
    Ok(json!({
        "enabled": aios_database::options::room_membership(),
        "room_noun": rule.room_noun,
        "panel_depth": rule.panel_depth,
        "key_words": rule.key_words,
        "extract_rule": rule.extract_rule,
        "name_rule": rule.name_rule,
        "name_rule_text": rule.name_rule_text,
    }))
}

/// GET /api/v1/rooms/rule — 读取本进程当前生效的房间认定规则（含运行期热更新）。
pub async fn rooms_rule_get(State(_state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(current_room_rule_response()?))
}

/// PUT /api/v1/rooms/rule — 运行期热更新房间开关与认定规则（无需重启进程；随后调用
/// `POST /api/v1/rooms/rebuild` 按新规则重新初始化房间模型）。
pub async fn rooms_rule_put(
    State(_state): State<AppState>,
    Json(req): Json<RoomRuleUpdateRequest>,
) -> Result<impl IntoResponse, ApiError> {
    use aios_database::fast_model::room_model::RoomNameMatcher;
    use aios_database::fast_model::room_topology::RoomHierarchy;

    if RoomHierarchy::compile_default().is_none() {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "unsupported",
            "本进程没有房间体制（编译时没有 project_hd / project_hh 特性）",
        ));
    }

    let next_enabled = req.enabled.unwrap_or_else(aios_database::options::room_membership);

    let key_words = match req.key_words {
        None => None,
        Some(raw) => {
            let mut out = Vec::new();
            for w in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if w.chars().count() > 32 {
                    return Err(ApiError::bad_request(format!(
                        "房间关键字「{w}」太长（最多 32 个字符）"
                    )));
                }
                if w.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
                    return Err(ApiError::bad_request(format!(
                        "房间关键字「{w}」不能含引号、反斜杠或控制字符"
                    )));
                }
                if !out.iter().any(|x| x == w) {
                    out.push(w.to_string());
                }
            }
            if next_enabled && out.is_empty() {
                return Err(ApiError::bad_request(
                    "房间关键字至少要有一个（如 -RM）".to_string(),
                ));
            }
            if out.len() > 16 {
                return Err(ApiError::bad_request("房间关键字最多 16 个".to_string()));
            }
            if out.is_empty() { None } else { Some(out) }
        }
    };

    let room_noun = match req.room_noun {
        None => None,
        Some(raw) => {
            let noun = raw.trim().to_ascii_uppercase();
            if noun.is_empty()
                || noun.len() > 16
                || !noun.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(ApiError::bad_request(
                    "房间节点类型须为 1~16 位字母/数字（如 FRMW、SBFR）".to_string(),
                ));
            }
            Some(noun)
        }
    };

    let panel_depth = match req.panel_depth {
        None => None,
        Some(d) if (1..=8).contains(&d) => Some(d),
        Some(_) => {
            return Err(ApiError::bad_request(
                "面板搜索层数须在 1 到 8 之间".to_string(),
            ));
        }
    };

    let extract_rule = match req.extract_rule {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(None)
            } else {
                aios_database::fast_model::room_model::RoomNumExtractor::from_pattern(Some(trimmed))
                    .map_err(ApiError::bad_request)?;
                Some(Some(trimmed.to_string()))
            }
        }
    };

    let name_rule = match req.name_rule {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(None)
            } else {
                RoomNameMatcher::from_pattern(Some(trimmed))
                    .map_err(ApiError::bad_request)?;
                Some(Some(trimmed.to_string()))
            }
        }
    };

    aios_database::options::set_runtime_room_rule(
        req.enabled,
        aios_database::options::RuntimeRoomRuleOverride {
            key_words,
            room_noun,
            panel_depth,
            name_rule,
            extract_rule,
        },
    );

    if req.enabled == Some(false) {
        aios_database::fast_model::room_resident::mark_disabled(
            aios_database::options::room_membership_off_reason(),
        );
    }

    Ok(Json(current_room_rule_response()?))
}

/// POST /api/v1/rooms/rule/preview — 只读预览房间筛选与房间号提取结果：不写库、不改现行规则。
pub async fn rooms_rule_preview(
    State(_state): State<AppState>,
    Json(req): Json<RoomRulePreviewRequest>,
) -> Result<impl IntoResponse, ApiError> {
    use aios_database::fast_model::room_load::RoomLoadPolicy;
    use aios_database::fast_model::room_model::{RoomNameMatcher, RoomNumExtractor};
    use aios_database::fast_model::room_topology::{
        RoomHierarchy, flatten_groups_by_file, load_room_groups_from_files,
    };

    let Some(cur_hierarchy) = RoomHierarchy::configured() else {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "unsupported",
            "本进程没有房间体制（编译时没有 project_hd / project_hh 特性）",
        ));
    };

    let noun = match req.room_noun.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => cur_hierarchy.room_noun().to_string(),
        Some(raw) => {
            let up = raw.to_ascii_uppercase();
            if up.len() > 16 || !up.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(ApiError::bad_request(
                    "房间节点类型须为 1~16 位字母/数字（如 FRMW、SBFR）".to_string(),
                ));
            }
            up
        }
    };
    let depth = match req.panel_depth {
        None => cur_hierarchy.panel_depth(),
        Some(d) if (1..=8).contains(&d) => d,
        Some(_) => {
            return Err(ApiError::bad_request(
                "面板搜索层数须在 1 到 8 之间".to_string(),
            ));
        }
    };
    let hierarchy = RoomHierarchy::from_rule(&noun, depth);

    let option = aios_core::get_db_option();
    let key_words: Vec<String> = match req.key_words {
        None => aios_database::options::effective_room_key_words(option),
        Some(raw) => {
            let mut out = Vec::new();
            for w in raw.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                if !out.iter().any(|x| x == w) {
                    out.push(w.to_string());
                }
            }
            if out.is_empty() {
                return Err(ApiError::bad_request(
                    "房间关键字至少要有一个（如 -RM、-R-）".to_string(),
                ));
            }
            out
        }
    };

    let extractor = RoomNumExtractor::from_pattern(req.extract_rule.as_deref())
        .map_err(ApiError::bad_request)?;
    let matcher =
        RoomNameMatcher::from_pattern(req.name_rule.as_deref()).map_err(ApiError::bad_request)?;

    let loaded = load_room_groups_from_files(hierarchy.clone(), RoomLoadPolicy::Reuse)
        .await
        .map_err(|e| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("扫描设计文件失败：{e:#}"),
            )
        })?;
    let groups = flatten_groups_by_file(loaded.by_file);
    let candidates = groups.len();
    let sample_limit = req.limit.unwrap_or(50).clamp(1, 200);
    let reject_limit = 20usize;

    let mut keyword_hits = 0usize;
    let mut compliant = 0usize;
    let mut samples = Vec::new();
    let mut rejected = Vec::new();

    for group in &groups {
        if !key_words
            .iter()
            .any(|kw| !kw.is_empty() && group.name.contains(kw.as_str()))
        {
            continue;
        }
        keyword_hits += 1;
        match extractor.extract(&group.name) {
            None => {
                if rejected.len() < reject_limit {
                    rejected.push(json!({
                        "refno": group.room.to_string(),
                        "name": group.name,
                        "room_num": "",
                        "panels": group.panels.len(),
                        "reason": "房间号提取正则未匹配",
                    }));
                }
            }
            Some(room_num) => {
                if matcher.is_match(&room_num) {
                    compliant += 1;
                    if samples.len() < sample_limit {
                        samples.push(json!({
                            "refno": group.room.to_string(),
                            "name": group.name,
                            "room_num": room_num,
                            "panels": group.panels.len(),
                        }));
                    }
                } else if rejected.len() < reject_limit {
                    rejected.push(json!({
                        "refno": group.room.to_string(),
                        "name": group.name,
                        "room_num": room_num,
                        "panels": group.panels.len(),
                        "reason": "不满足房间号命名正则",
                    }));
                }
            }
        }
    }

    Ok(Json(json!({
        "rule": {
            "room_noun": hierarchy.room_noun(),
            "panel_depth": hierarchy.panel_depth(),
            "key_words": key_words,
            "extract_rule": extractor.pattern(),
            "name_rule": matcher.pattern(),
            "name_rule_text": matcher.text(),
        },
        "funnel": {
            "candidates": candidates,
            "keyword_hits": keyword_hits,
            "compliant": compliant,
        },
        "total_matched": compliant,
        "samples": samples,
        "rejected": rejected,
    })))
}

/// POST /api/v1/rooms/rebuild — 「重新初始化房间模型」（Spec 036）：把房间数据清干净（库里三张表与各库对齐代号、
/// 盘上的房间输入缓存、进程内的房间缓存）、从设计文件全部重新生成参照模型、逐库整库重算房间边。
/// 202 立即返回；进度与阶段看 `/health.room_build.resident.progress`
/// （`clear` → `source-snapshot` → `panel-generate` → `mesh-warm` → `edge-recompute`），生命周期在 `status` 里，
/// 每一步的结果看 `/health.room_build.reinit`（回执）。
///
/// 这里只同步做两件事，好立刻回 202 / 409；其余在后台（[`run_rooms_rebuild`]，顺序写在那里）：
/// - 占门：`try_begin_rebuild` 原子地「判 + 翻 `Loading`」并取这一趟的独占——startup 首建、开工前对齐的换代、
///   上一趟重新初始化（直到它的逐库重算走完）在跑就 409。
/// - 回执开张：占到门的那一刻起，`/health.room_build.reinit` 说的就是这一趟。
///
/// 从占门到这一趟走完，经接口触发的生成一律 409（FR-031）：按需生成过 `require_room_resident_ready`，整库的两条
/// 异步入口过 `require_no_room_reinit_in_progress`。后台那一半里：
/// - 清理在装载之前，全程 `Loading`：没有人能把新边写进来再被清掉。
/// - 逐库重算在就绪 / 有缺口之下跑；单库失败不盖 `model_room_generation`——电平型欠账留着，下个任务自动补。
/// - 逐库重算开工拿守卫（`room_resident::start_edge_recompute`）：相位 / 库数 / 「在飞」一次
///   就位，守卫活到函数末尾（收尾之后）才 `Drop`，独占紧跟着放下（正常返回与 panic 展开同一条路，
///   手工成对在展开的路上到不了）——那一刻准入闸才重开；那一刻库上的账（边 + 水位 + 记录）必须已经一致，
///   不然第二趟能踩着一个「说已最新」的记录清账。
pub async fn rooms_rebuild(
    State(_state): State<AppState>,
    _body: axum::body::Bytes,
) -> Result<impl IntoResponse, ApiError> {
    use aios_database::fast_model::room_reinit as reinit;
    use aios_database::fast_model::room_resident as resident;
    if resident::ResidentInputs::configured().is_none() {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "unsupported",
            "本进程没有房间体制（编译时没有 project_hd / project_hh 特性）",
        ));
    }
    if !aios_database::options::room_membership() {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "unsupported",
            format!(
                "{}，没有可重建的参照模型",
                aios_database::options::room_membership_off_reason()
            ),
        ));
    }
    let Some(ticket) = resident::try_begin_rebuild() else {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "updating",
            "房间参照模型正在装载、重新初始化或逐库重算中，等它翻篇再试",
        ));
    };
    // 回执在占到门的这一刻开张（Spec 036 FR-041）：每一步做了什么、哪一步没成，`/health` 的
    // `room_build.reinit` 随时看得到；收尾落进 `room_build:main`，重启后仍可查。
    let receipt =
        reinit::ReinitRun::open(reinit::TRIGGER_ROOMS_REBUILD, reinit::ReinitStage::Clear);
    tokio::spawn(run_rooms_rebuild(ticket, receipt));
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "status": "accepted",
            "phase": "clear",
            "progress_in": "/api/v1/health -> room_build.resident",
        })),
    ))
}

// Explicit connection seam for isolated tests; production still passes SUL_DB.
// 清边必须在同一笔里作废整库对齐承诺：边已全库归零，水位若还留着旧代号，
// `library_alignment_owed` 只比代号就会判「不欠」，逐库重算失败 / 被跳过的库
// 便永不补（#52）。`NONE` + 空 stray 与 `task_end` 的 `Cleared` 同一种写法；
// 没有水位行时 UPDATE 不建行，算齐的库随后在 `recompute_dbnum_room_edges_now` 盖回。
//
// 同一笔里还有两项（Spec 036 FR-001）：`resident_reference = NONE`——上次结算所依据的文件版本与拓扑摘要，
// 房间数据清掉之后它不再对应任何东西；回执标记 `running_receipt`——「进行中、清理已提交」的那份回执
// （`room_reinit::ReinitRun::clear_marker`）。标记与清理同进退：提交了，进程此后没了，重启读回的回执也说得出
// 「库里的房间数据清过、没做完」；回滚了，库里还是上一次的回执。
pub(crate) async fn clear_room_rebuild_edges_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    running_receipt: &str,
) -> Result<aios_database::fast_model::room_reinit::ClearCounts, surrealdb::Error> {
    // One request is not one transaction: failure of either invalidation must
    // roll back both edge deletes, otherwise old credentials can certify empty edges.
    // 清理之前各有多少，在同一笔事务里先数后删（Spec 036 FR-041）：数与删之间没有别的写者插得进来，
    // 回执里的「清掉多少」就是这一笔删掉的。
    let mut response = db
        .query(format!(
            "BEGIN TRANSACTION; \
             LET $room_relate = (SELECT count() FROM room_relate GROUP ALL)[0].count ?? 0; \
             LET $room_panel_relate = (SELECT count() FROM room_panel_relate GROUP ALL)[0].count ?? 0; \
             LET $room_panel_anchor = (SELECT count() FROM room_panel_anchor GROUP ALL)[0].count ?? 0; \
             LET $alignment_rows = (SELECT count() FROM dbnum_watermark WHERE model_room_generation != NONE GROUP ALL)[0].count ?? 0; \
             DELETE room_relate; DELETE room_panel_relate; DELETE room_panel_anchor; \
             UPDATE dbnum_watermark SET model_room_generation = NONE, model_room_stray_generations = []; \
             UPSERT room_build:main SET room_update_record = NONE, room_updated_at = NONE, resident_reference = NONE, {receipt}; \
             RETURN {{ room_relate: $room_relate, room_panel_relate: $room_panel_relate, room_panel_anchor: $room_panel_anchor, alignment_rows: $alignment_rows }}; \
             COMMIT TRANSACTION;",
            receipt = aios_database::fast_model::room_reinit::receipt_assignment(running_receipt),
        ))
        .await
        .and_then(|response| response.check())?;
    if std::ptr::eq(db, &*aios_core::SUL_DB) {
        aios_database::fast_model::room_anchor_sync::invalidate_synced_generation();
    }
    // 走到这里事务已经提交。计数取不出来不是清理失败：那几格如实留空（「没数」），不拿它否掉已经做完的清理。
    let counted = response.num_statements().saturating_sub(1);
    let counts = response
        .take::<Option<aios_database::fast_model::room_reinit::ClearCounts>>(counted)
        .unwrap_or_else(|error| {
            eprintln!("[房间重建] 清理已提交，但清理前的行数取不出来（回执里这几格留空）: {error}");
            None
        })
        .unwrap_or_default();
    Ok(counts)
}

/// 「重新初始化房间模型」的后台本体（Spec 036 plan §1）。先清、再生成、后重算：
///
/// - S0 拿开工前对齐的串行锁、重申 `Loading`：持锁到新模型装上为止，期间没有哪一趟对齐能装上自己建的模型。
/// - S1 读库内三路清单来源 → S2 清盘上的房间输入缓存 → S3 库内清理（一笔事务）。这三步任何一步没成：
///   旧房间数据与旧模型原样，状态放回占门之前那一帧，回执点名，结束。
/// - S4 作废进程内的房间缓存与镜像 → S5 全部重新生成并装上新模型（缓存一律不读）→ S6 回填面板锚点。
///   S5 没成 = 「未通过」：库里没有房间数据、没有对齐代号，修好之后再触发一次。
/// - S7 五路并集定逐库清单 → 立「在飞」→ 翻就绪 / 有缺口 → 放开串行锁。
/// - S8 逐库整库重算 → S9 全部成功才写房间更新记录 → S10 回执收尾落库。
///
/// 清理提交之后整轮不作跨阶段回滚或重试；未完成的逐库欠账靠 `model_room_generation` 与常驻代号的不等兜底。
/// 每个出口都先把回执收尾落库（FR-044）：哪一步没成、为什么，回执里都有。
///
/// 两个参数放下的次序与声明相反：函数体里的东西（「在飞」守卫在内）先放，然后是回执，最后是 `ticket`——
/// 独占最后归还，下一次触发过得了闸时，这一趟的一切都已落定。
pub(crate) async fn run_rooms_rebuild(
    mut ticket: aios_database::fast_model::room_resident::RebuildTicket,
    mut receipt: aios_database::fast_model::room_reinit::ReinitRun<'static>,
) {
    use aios_database::fast_model::room_load::RoomLoadPolicy;
    use aios_database::fast_model::room_reinit::{self as reinit, RecordSettle, ReinitStage};
    use aios_database::fast_model::room_resident as resident;
    let initialization =
        aios_database::data_interface::initialization_phase::InitializationCoordinator::global();
    // S0：持开工前对齐的那把串行锁，直到新模型装上、状态翻过（S7）。拿到锁时排在前面的那一趟对齐已经走完——
    // 它可能把占门时写下的 `Loading` 改写成了自己的结局，所以重申一次，并改记此刻真正被换下的那一帧。
    // 持锁期间不拿任何库任务锁：持着库任务锁等这把锁的任务会与这里互相等死。
    let refresh_guard = resident::hold_refresh_lock().await;
    ticket.reassert_loading();

    // S1：逐库清单在库里的三路来源必须在**清理之前**读齐：清理那一笔会把水位行整表改写、把
    // `room_update_record` 清空，之后再想枚举「哪些库有过房间 / 有过模型」就晚了。任何一路读不出来就此中止
    // （D1）——少读一路，就会有库的边被整表清掉却不在重算清单里，永远补不回来（2026-11-17）。
    let reads = reinit::SourceReads {
        registered: aios_database::data_interface::dbnum_state::DbnumState::list_registered()
            .await
            .map(|states| {
                states
                    .iter()
                    .map(|state| (state.dbnum, state.db_type.clone()))
                    .collect::<Vec<_>>()
            })
            .map_err(|error| format!("{error:#}")),
        model_rows: aios_database::data_interface::room_recompute::dbnums_with_model_rows()
            .await
            .map_err(|error| format!("{error:#}")),
        previous_record: resident::read_room_update_record_on(&aios_core::SUL_DB)
            .await
            .map(|record| {
                record
                    .map(|record| record.room_dbnum_sesnos.keys().copied().collect::<Vec<_>>())
                    .unwrap_or_default()
            })
            .map_err(|error| format!("{error:#}")),
    };
    let sources = match reads.settle() {
        Ok(sources) => sources,
        Err(unreadable) => {
            for (route, error) in &unreadable.routes {
                eprintln!(
                    "[房间重建] 重算清单的来源「{}」读不出来，什么都没清就中止（旧房间数据与旧模型原样）: {error}",
                    route.label()
                );
            }
            receipt.note_sources_unreadable(&unreadable);
            ticket.restore_displaced();
            receipt.finish().await;
            return;
        }
    };
    receipt.note_sources_settled(&sources.model_rows);

    // S2：盘上的房间输入缓存。任何一项删不掉就中止：库还没动；已经删掉的几项只是少了加速，下次装载照设计文件重建。
    match reinit::clear_room_input_cache().await {
        Ok(files) => receipt.note_cache_cleared(files),
        Err(error) => {
            eprintln!(
                "[房间重建] 盘上的房间输入缓存没清完，库没动就中止（旧房间数据与旧模型原样）: {error}"
            );
            receipt.note_cache_clear_failed(&error);
            ticket.restore_displaced();
            receipt.finish().await;
            return;
        }
    }

    // S3：库内清理，一笔事务——三张表、各库对齐代号、更新记录、`resident_reference`，连同回执标记
    // 「进行中、清理已提交」。没提交 = 回滚 = 什么都没删，就此中止。
    let marker = receipt.clear_marker();
    let cleared = match clear_room_rebuild_edges_on(&aios_core::SUL_DB, &marker).await {
        Ok(counts) => counts,
        Err(error) => {
            eprintln!("[房间重建] 库内清理没提交（事务回滚，旧房间数据与旧模型原样）: {error:#}");
            receipt.note_clear_failed(format!("{error:#}"));
            ticket.restore_displaced();
            receipt.finish().await;
            return;
        }
    };
    receipt.note_cleared(cleared);

    // S4：库里的房间数据清掉了，进程里照着它们记的东西一并作废。
    // 水位已整表改写：进程内镜像整表作废，免得 `DbnumState::read`
    // 还拿旧代号冒充已对齐（整表清理正是 `invalidate_mirror` 的用途）。
    aios_database::data_interface::dbnum_state::DbnumState::invalidate_mirror();
    // 逐出候选看的另一层镜像也整表清：库上那一格现在是 `NONE`，留着旧代号就等于替库里说
    // 「已经是那一代了」——那一代的 ACK 会被放行逐出，而它是「那几根的边是另一代算的」的
    // 唯一凭据（ADR-073 F3，2026-10-15）。
    aios_database::fast_model::model_memory_store::ModelMemoryStore::global()
        .clear_stamped_room_generations();
    // 其余的收在一处（FR-003）：分组缓存、已装上的房间模型与面板网格、停放的反查链（旧代的段对不上新代
    // 准入链）、面板锚点同步代号、上一笔更新记录的镜像。
    let invalidated = reinit::invalidate_in_process();
    println!(
        "[房间重建] 清理已提交，进程内作废：分组缓存 {} 代、房间模型 {} 代、面板网格 {} 块、换代段 {} 段、停放链 {} 条",
        invalidated.group_generations,
        invalidated.rooms.models,
        invalidated.rooms.meshes,
        invalidated.rooms.swap_segments,
        invalidated.parked_reverse
    );
    // 启动首建还没结算过（上次启动没建起来）时，这一趟顶替它：协调器回到「初始化中」。放在清理提交之后——
    // 此前中止的那三种失败什么都没动，协调器也不该动。
    if initialization.startup_rooms_pending() {
        initialization.begin_startup_rooms();
    }

    // S5：全部重新生成——分组与面板几何的缓存一律不读，只认设计文件；生成之后照旧写回。
    // 阶段从 `clear` 换成装载的第一段，后面几段由装载器自己推进。
    resident::mark_loading("source-snapshot");
    receipt.enter(ReinitStage::SourceSnapshot);
    let generate_started = std::time::Instant::now();
    let outcome = match resident::rebuild_resident_model(RoomLoadPolicy::Regenerate).await {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!(
                "[房间重建] 房间模型重新生成失败（库里的房间数据已清，生成按 blocked 拒；修好后再触发一次）: {error:#}"
            );
            // 装载器那句原因带着「存量边不动」，这条路上房间数据已经清了：往下三处记的是改写之后的同一份。
            let error = reinit::generate_failure(error);
            receipt.note_generate_failed(reinit::generating_stage_now(), format!("{error:#}"));
            resident::record_startup_init(Err(&error)).await;
            initialization.fail_startup_rooms("blocked", format!("{error:#}"));
            receipt.finish().await;
            return;
        }
    };
    receipt.note_generated(
        &outcome.model,
        generate_started.elapsed().as_millis() as u64,
    );

    // S6：锚点表随库内清理整表清过，照新模型回填。没回填上是一处失败，要进回执，不是「尽力而为」（FR-044）。
    match aios_database::fast_model::room_anchor_sync::sync_room_anchors_reporting(&outcome.model).await {
        Ok(stats) => receipt.note_anchors(stats.rooms, stats.panels),
        Err(error) => {
            eprintln!("[房间重建] 面板锚点（room_panel_anchor）没回填上: {error:#}");
            receipt.note_anchor_failure(format!("{error:#}"));
        }
    }

    // S7：逐库清单 = 清理之前读齐的库内三路 + 新模型的两路（MDB 声明的设计库、常驻含房的库），五路并集。
    // 只拿 MDB 声明的 DESI 库号会漏掉「已经生成过模型、但不在声明里」的库——它们的边被整表清掉后永远补不回来
    // （2026-11-17）。不看限定域：整库重建属房间侧，watch 只是增量监测的范围（房间是参照系，不是增量的
    // 一部分，2026-10-15 口径）。
    let resident_room_dbnums = outcome.model.room_dbnums();
    let dbnums: Vec<u32> = aios_database::data_interface::room_recompute::room_rebuild_targets(
        &outcome.expected_dbnums(),
        &resident_room_dbnums,
        &sources.registered,
        &sources.model_rows,
        &sources.previous_record,
    )
    .into_iter()
    .collect();
    println!(
        "[房间重建] 目标库 {} 个（MDB 声明 {}、常驻含房 {}、注册水位 {}、模型行 {}、上轮记录 {}，五路并集去重后 {}）",
        dbnums.len(),
        outcome.expected_dbnums().len(),
        resident_room_dbnums.len(),
        sources.registered.len(),
        sources.model_rows.len(),
        sources.previous_record.len(),
        dbnums.len()
    );
    // 逐库重算的相位与库数在翻就绪**之前**就位：就绪与「逐库重算在跑」必须同时被
    // `/health` 看见，不然客户端会拿 `ready` + 旧相位（`mesh-warm`）当「全做完了」提前收摊。
    // 相位 / 库数 / 「在飞」一格一次就位，守卫由它交付；放开只走它的 Drop
    // （2026-10-15，`room_resident::RoomRebuildFlight`）。
    let _flight = resident::start_edge_recompute(dbnums.len());
    receipt.begin_recompute(dbnums.len());
    resident::record_startup_init(Ok(&outcome)).await;
    initialization.settle_startup_rooms();
    if aios_database::options::data_face().is_read_through() {
        let _ = initialization.open_model_phase();
        let _ = initialization.mark_model_ready();
    } else {
        aios_database::data_interface::batch_scheduler::BatchScheduler::global().wake();
    }
    // 新模型装上、状态翻过了，串行锁到此放开：下面逐库要拿库任务锁，而持着库任务锁的任务正等着这把锁。
    drop(refresh_guard);

    // S8：逐库整库重算房间边。生命周期已是就绪 / 有缺口，这段不进 `ensure_ready` 的拦截面（经接口触发的生成
    // 由 `require_room_resident_ready` 拦到这一趟走完）；进度只走 `progress` 槽的 `edge-recompute` 相位。
    let mut all_ok = true;
    for dbnum in &dbnums {
        let library = aios_database::data_interface::room_recompute::recompute_dbnum_room_edges_reporting(
            *dbnum,
            reinit::TRIGGER_ROOMS_REBUILD,
        )
        .await;
        if !library.stamped {
            all_ok = false;
        }
        receipt.note_library(library);
        resident::note_recompute_dbnum_done();
    }
    // S9：全部成功才写房间更新记录。
    if all_ok {
        // 整库重建没有「没看」的库：空集合 + 上一笔记录为空（库里那一格随清理清了，进程内的镜像随 S4 清了）。
        if aios_database::data_interface::room_recompute::refresh_room_update_record_with_model(
            &outcome.model,
            &std::collections::BTreeSet::new(),
            None,
        )
        .await
        {
            receipt.note_record(RecordSettle::Written);
            println!("[房间重建] 收尾：{} 个库的整库房间边重算完成", dbnums.len());
        } else {
            receipt.note_record(RecordSettle::WriteFailed);
            eprintln!(
                "[房间重建] 收尾：{} 个库的整库房间边已重算，但更新记录没写进库，room_updated_at 不推进，下次启动继续补检",
                dbnums.len()
            );
        }
    } else {
        receipt.note_record(RecordSettle::NotAttempted);
        eprintln!(
            "[房间重建] 收尾：{} 个库里有未完成项（见上面逐库日志），未全部重算完成，room_updated_at 不推进",
            dbnums.len()
        );
    }
    // S10：回执在「在飞」放下之前落定：下一趟过闸时，这一趟的结局已经在库里。
    receipt.finish().await;
    // 「在飞」不在这里手工放下：`_flight` 活到函数末尾，Drop 才是放开的那一刻——第五笔的
    // 「收尾落定之后才放」与第三处未闭面的「panic 展开也要放下」由它同一条路保证。独占（`ticket`）跟在它后面放下。
}

