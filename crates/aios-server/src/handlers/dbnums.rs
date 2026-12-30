use std::str::FromStr;
use std::time::Duration;

use aios_core::pdms_types::RefU64;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use aios_database::runtime_exec::increment_host::{
    IncrementHost, InitializationNotReady, ManualEnqueueOptions,
};
use aios_database::runtime_exec::on_demand_model::{
    ModelGenerationInProgress, ModelStaleAfterGeneration, UnresolvableRoot,
};
use crate::{ApiError, AppState};
use super::*;

/// POST /api/v1/dbnums/{dbnum}/data/reinitialize — 人工「重新解析」（2026-09-10 重新计算契约 C2 / C3）。
/// 它就是 `enqueue_manual_update(selected=[dbnum], reinitialize=true)` 的单库糖：排一条
/// `intent=reinitialize` 且 `reinit_requested` 的批次，worker 冻结点复核无身份歧义后
/// `wipe_dbnum_for_reinit` 整库清空 → 首次导入 → 整库模型 → 房间（回退重建同一条路，
/// ADR-021 §3）。**不要求调用方暂停队列**——清库在 worker 里做，本来就受暂停 /
/// `startup_autorun` 约束；不受 `auto_initialize_new_dbnums` 门控（手动路径，d-103）。
/// 监听限定外 400（SYS meta 不受监听限定，与发现同口径，ADR-108）；身份歧义进回执 `blocked` 桶带原因
pub async fn dbnum_data_reinitialize(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Json(identity): Json<ProjectReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), ApiError> {
    let identity = resolve_identity(&state, &identity)?;
    if !reinitialize_admits(
        &state.increment,
        registered_db_type(&state.increment, dbnum).await.as_deref(),
        dbnum,
    ) {
        return Err(ApiError::bad_request(
            state.increment.watch_excluded_reason(dbnum),
        ));
    }
    if aios_database::options::data_face().is_read_through() {
        return Err(ApiError::conflict(
            "read-through data face has no ingested data to reinitialize",
        ));
    }
    let mut receipt =
        aios_database::runtime_exec::manual_update::ManualUpdateService::new(&state.mgr)
            .enqueue_manual_update_with(
                &identity.project,
                Some(&identity.mdb),
                Some(&[dbnum]),
                ManualEnqueueOptions { reinitialize: true },
            )
            .await;
    // 与 `/update/execute` 同一条纪律：显式触发要放行本进程的持久积压。
    state.increment.arm_auto_work();
    receipt.project.clone_from(&identity.project);
    receipt.mdb.clone_from(&identity.mdb);
    receipt.namespace.clone_from(&identity.namespace);
    serde_json::to_value(&receipt)
        .map(|value| (StatusCode::ACCEPTED, Json(value)))
        .map_err(|e| ApiError::from_domain(e.into()))
}

/// 人工重新解析的范围门（ADR-108）：与发现、调试限定同口径，SYS meta 不受监听限定。
/// 登记表里没有这个库（`db_type` 为 `None`）时只能按库号判。
pub(crate) fn reinitialize_admits(
    increment: &IncrementHost,
    db_type: Option<&str>,
    dbnum: u32,
) -> bool {
    match db_type {
        Some(db_type) => aios_database::runtime_exec::increment_manager::watch_scope_admits(
            increment,
            &db_type.trim().to_ascii_uppercase(),
            dbnum,
        ),
        None => increment.watch_admits(dbnum),
    }
}

/// 登记表里这个库的类型。没配监听名单时范围门不看类型，不读库。
pub(crate) async fn registered_db_type(increment: &IncrementHost, dbnum: u32) -> Option<String> {
    if !increment.watch_active() {
        return None;
    }
    aios_database::store_ops::dbnum_state::read(dbnum)
        .await
        .ok()
        .flatten()
        .map(|state| state.db_type)
        .filter(|db_type| !db_type.trim().is_empty())
}

/// 在 `anyhow` 链上找某个领域错误：先看顶层（`Error::new(E)` 与 `.context(..)` 包着的
/// 「生成根 … 正在后台生成」回的是 500 `internal`，不是约定的 409。
pub(crate) fn domain_cause<T: std::error::Error + Send + Sync + 'static>(error: &anyhow::Error) -> Option<&T> {
    error
        .downcast_ref::<T>()
        .or_else(|| error.chain().find_map(|cause| cause.downcast_ref::<T>()))
}

/// 解不出生成根不是服务端的错，客户端对这三种的出路也各不相同——都压成
/// `internal` 的话它只能干瞪眼（ADR-0009 要求客户端认出容器并展开一层）。
pub(crate) fn ensure_error(error: anyhow::Error) -> ApiError {
    let message = format!("{error:#}");
    // 房间参照模型还在建 / 建死：语义与查询侧的 `UPDATING` 同码——409 可重试冲突，
    if error.chain().any(|cause| {
        cause
            .to_string()
            .starts_with(aios_database::room::resident::RESIDENT_MODEL_UPDATING)
    }) {
        return ApiError::coded(StatusCode::CONFLICT, "updating", message);
    }
    if domain_cause::<InitializationNotReady>(&error).is_some() {
        return ApiError::initialization_not_ready(message);
    }
    if domain_cause::<ModelGenerationInProgress>(&error).is_some()
        || domain_cause::<ModelStaleAfterGeneration>(&error).is_some()
    {
        // 两种都是「重试就好」的 409；文案不同，排障时分得开（后者说得出是源前移还是目标核对不过）。
        return ApiError::conflict(message);
    }
    match domain_cause::<UnresolvableRoot>(&error) {
        Some(UnresolvableRoot::Container) => ApiError::container(message),
        Some(UnresolvableRoot::NotFound) => ApiError::not_found(message),
        Some(UnresolvableRoot::NoRoot) => ApiError::precondition(message),
        None => ApiError::from_domain(error),
    }
}

/// `GET /api/v1/datacenter/deletes` 的查询串（spec §4.14）。列表参数按本服务惯例逗号分隔。
#[derive(Debug, Default, Deserialize)]
pub struct DatacenterDeletesReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// 逗号分隔的 ZONE refno（`a/b` / `a_b`）：只要 `zone_refno` 在其中的行。缺省不按 ZONE 筛。
    #[serde(default)]
    pub zone_refno: Option<String>,
    /// `true` = 只要 `zone_refno` 为空（找不到所属 ZONE）的行，即 `deletes/tree` 的「未归属区域」。
    /// 不能与 `zone_refno` 同用。
    #[serde(default)]
    pub unassigned: Option<bool>,
    #[serde(default)]
    pub dbnum: Option<u32>,
    /// `deleted` | `renamed`（大小写不敏感）。缺省两种都要。
    #[serde(default)]
    pub reason: Option<String>,
    /// 只要发生在这一版及之后（`sesno >= since_sesno`）的行。须同时给 `dbnum`：sesno 是各库自己的
    /// 会话号，跨库比大小没有意义，缺 `dbnum` → 400。
    #[serde(default)]
    pub since_sesno: Option<u32>,
    /// 只要 `sesno_time >= from` 的行（含）。RFC3339 带时区，或纯日期 `YYYY-MM-DD`（北京时间零点）。
    /// 不要求 `dbnum`：时刻跨库可比。
    #[serde(default)]
    pub from: Option<String>,
    /// 只要 `sesno_time < to` 的行（不含），写法同 `from`：`to=2026-09-28` 到 9/28 北京时间零点为止，
    /// 即含 9/27 全天。
    #[serde(default)]
    pub to: Option<String>,
    /// 一页几条：缺省 500、上限 5000（超过夹到上限，不报错）。
    #[serde(default)]
    pub limit: Option<usize>,
    /// 跳过前几条。
    #[serde(default)]
    pub start: Option<usize>,
    /// `true` 只要已被接替的行、`false` 只要没被接替的（名称口径，#138）；缺省不筛。
    #[serde(default)]
    pub superseded: Option<bool>,
}

/// `from` / `to` 的两种写法：RFC3339 带时区，或纯日期 `YYYY-MM-DD`（按北京时间零点）。
pub(crate) fn datacenter_deletes_time_bound(
    name: &str,
    raw: Option<&str>,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, ApiError> {
    use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone, Utc};
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    if let Ok(time) = DateTime::parse_from_rfc3339(raw) {
        return Ok(Some(time.with_timezone(&Utc)));
    }
    let beijing = FixedOffset::east_opt(8 * 3600).expect("+08:00 is a valid offset");
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .and_then(|midnight| beijing.from_local_datetime(&midnight).single())
        .map(|time| Some(time.with_timezone(&Utc)))
        .ok_or_else(|| {
            ApiError::bad_request(format!(
                "{name} 要 RFC3339 带时区（如 2026-09-21T00:00:00+08:00，查询串里 + 须写成 %2B）\
                 或纯日期 YYYY-MM-DD，收到 {raw}"
            ))
        })
}

/// `reason` 查询参数：缺省 / 空串 = 两种都要，别的字串 → 400 `bad_request`。
pub(crate) fn datacenter_deletes_reason(
    raw: Option<&str>,
) -> Result<Option<aios_database::model::datacenter_delete_reader::DeleteReason>, ApiError> {
    use aios_database::model::datacenter_delete_reader::DeleteReason;
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(raw) => DeleteReason::parse(raw).map(Some).ok_or_else(|| {
            ApiError::bad_request(format!("reason 只认 deleted / renamed，收到 {raw}"))
        }),
    }
}

/// 查询串 → 校验过的过滤条件。refno 解不出 / `unassigned` 与 `zone_refno` 同给 / `reason` 不是两个
/// 枚举之一 / `since_sesno` 没带 `dbnum` / `from`、`to` 解不出或 `from >= to` → 400 `bad_request`。
pub(crate) fn datacenter_deletes_filter(
    req: &DatacenterDeletesReq,
) -> Result<aios_database::model::datacenter_delete_reader::DeleteRecordFilter, ApiError> {
    use aios_database::model::datacenter_delete_reader::DeleteRecordFilter;
    let mut zone_refnos = Vec::new();
    for raw in req
        .zone_refno
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
    {
        let refno = RefU64::from_str(raw)
            .ok()
            .filter(RefU64::is_valid)
            .ok_or_else(|| ApiError::bad_request(format!("zone_refno 不是合法的 refno: {raw}")))?;
        zone_refnos.push(refno);
    }
    let zone_unassigned = req.unassigned.unwrap_or(false);
    if zone_unassigned && !zone_refnos.is_empty() {
        return Err(ApiError::bad_request(
            "unassigned=true 取的是找不到所属 ZONE 的行，不能再带 zone_refno",
        ));
    }
    let reason = datacenter_deletes_reason(req.reason.as_deref())?;
    if req.since_sesno.is_some() && req.dbnum.is_none() {
        return Err(ApiError::bad_request(
            "since_sesno 须与 dbnum 同用：sesno 是各库自己的会话号",
        ));
    }
    let from = datacenter_deletes_time_bound("from", req.from.as_deref())?;
    let to = datacenter_deletes_time_bound("to", req.to.as_deref())?;
    if let Some((from, to)) = from.zip(to).filter(|(from, to)| from >= to) {
        return Err(ApiError::bad_request(format!(
            "from 必须早于 to（半开区间 [from, to)），收到 from={} to={}",
            from.to_rfc3339(),
            to.to_rfc3339()
        )));
    }
    Ok(DeleteRecordFilter {
        zone_refnos,
        zone_unassigned,
        dbnum: req.dbnum,
        reason,
        since_sesno: req.since_sesno,
        from,
        to,
        superseded: req.superseded,
        start: req.start.unwrap_or(0),
        limit: req.limit.unwrap_or(0),
    })
}

/// GET /api/v1/datacenter/deletes — 交付删除记录只读分页（spec §4.14；plant-ui #1 的对外口）。
/// 读 `datacenter_delete`（交付单元自身被删 / 改位号时增量随窗落下的「这个 refno 曾以哪个位号
/// 发布过、如今该位号要从中台删掉」），每行附 `published`（`datacenter_version:{refno}` 有没有行）。
/// **只读**：gen-model 对这张表只写不删（plan 2026-09-22 D7），删行归 rs-server 在中台 `remove-apply`
/// 成功之后；不带 `instance_code`（那是 rs-server 的编码规则，调用方拿 `name` 原文自己编）。
pub async fn datacenter_deletes(
    State(state): State<AppState>,
    Query(req): Query<DatacenterDeletesReq>,
) -> Result<Json<aios_database::model::datacenter_delete_reader::DeleteRecordsPage>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let filter = datacenter_deletes_filter(&req)?;
    let page = aios_database::model::datacenter_delete_reader::list_delete_records_with(
        &aios_core::SUL_DB,
        &filter,
        &aios_database::history::name_diff_source::configured_name_rules(),
    )
    .await
    .map_err(ApiError::from_domain)?;
    Ok(Json(page))
}

/// `GET /api/v1/datacenter/deletes/tree` 的查询串（spec §4.14.1）：只收库与原因，时间 / 会话起点不进聚合。
#[derive(Debug, Default, Deserialize)]
pub struct DatacenterDeleteTreeReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub dbnum: Option<u32>,
    /// `deleted` | `renamed`（大小写不敏感）。缺省两种都要。
    #[serde(default)]
    pub reason: Option<String>,
}

pub(crate) fn datacenter_delete_tree_filter(
    req: &DatacenterDeleteTreeReq,
) -> Result<aios_database::model::datacenter_delete_reader::DeleteRecordFilter, ApiError> {
    Ok(
        aios_database::model::datacenter_delete_reader::DeleteRecordFilter {
            dbnum: req.dbnum,
            reason: datacenter_deletes_reason(req.reason.as_deref())?,
            ..Default::default()
        },
    )
}

/// GET /api/v1/datacenter/deletes/tree — 交付删除记录按 SITE → ZONE 计数（spec §4.14.1；模型中心
/// 「待删除节点」页签，gen-model #94）。
/// 只读。单元一级不在这里：展开 ZONE 走 `datacenter/deletes?zone_refno=`，展开「未归属区域」走
/// `datacenter/deletes?unassigned=true`，同带本次的 `dbnum` / `reason`，各级计数与展开出来的行同一个口径。
pub async fn datacenter_delete_tree(
    State(state): State<AppState>,
    Query(req): Query<DatacenterDeleteTreeReq>,
) -> Result<Json<aios_database::model::datacenter_delete_reader::DeleteRecordTree>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let filter = datacenter_delete_tree_filter(&req)?;
    let tree = aios_database::model::datacenter_delete_reader::delete_record_tree_with(
        &aios_core::SUL_DB,
        &filter,
        &aios_database::history::name_diff_source::configured_name_rules(),
    )
    .await
    .map_err(ApiError::from_domain)?;
    Ok(Json(tree))
}

#[derive(Debug, Deserialize)]
pub struct IncrementViewReq {
    #[serde(flatten)]
    identity: ProjectReq,
    dbnum: u32,
    site: Option<String>,
    root_refno: Option<String>,
    name_contains: Option<String>,
    noun: Option<String>,
    change_type: Option<aios_database::history::increment_view::ChangeType>,
    #[serde(default)]
    view: aios_database::history::increment_view::View,
    #[serde(default)]
    all_history: bool,
    continuation: Option<String>,
    since: Option<chrono::DateTime<chrono::FixedOffset>>,
    until: Option<chrono::DateTime<chrono::FixedOffset>>,
    a: Option<u32>,
    from: Option<u32>,
    b: Option<u32>,
    #[serde(default)]
    by_name: bool,
    #[serde(default)]
    by_unit: bool,
    #[serde(default)]
    ignore_coordinate_roundoff: bool,
    #[serde(default)]
    cursor: usize,
    limit: Option<usize>,
}

/// GET /api/v1/increment-view — 只读，目标不超过本库已应用会话。
pub async fn increment_view(
    State(state): State<AppState>,
    axum::Extension(index): axum::Extension<Option<aios_database::history::increment_view::index::ChangeIndex>>,
    Query(req): Query<IncrementViewReq>,
) -> Result<Json<aios_database::history::increment_view::ViewReport>, ApiError> {
    use aios_database::history::cancel::{CancelOnDrop, CancelToken};
    use aios_database::history::increment_view::{ViewQuery, increment_view_indexed};
    resolve_identity(&state, &req.identity)?;
    if req.dbnum == 0 {
        return Err(ApiError::bad_request("DB 号必须是正整数"));
    }
    let applied =
        aios_database::store_ops::dbnum_state::applied_sesno_on(&aios_core::SUL_DB, req.dbnum)
            .await
            .map_err(ApiError::from_domain)?;
    let top = u32::try_from(applied)
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            ApiError::coded(
                StatusCode::CONFLICT,
                "DB_NOT_INGESTED",
                "此库还没有已入库会话",
            )
        })?;
    let query = ViewQuery {
        root_refno: req.root_refno,
        name_contains: req.name_contains,
        noun: req.noun,
        change_type: req.change_type,
        view: req.view,
        all_history: req.all_history,
        continuation: req.continuation,
        dbnum: req.dbnum,
        site: req.site,
        since: req.since,
        until: req.until,
        a: req.a,
        from: req.from,
        b: req.b,
        by_name: req.by_name,
        by_unit: req.by_unit,
        ignore_coordinate_roundoff: req.ignore_coordinate_roundoff,
        cursor: req.cursor,
        limit: req.limit,
    };
    let cancel = CancelToken::new();
    let _cancel_on_drop = CancelOnDrop(cancel.clone());
    let report = tokio::task::spawn_blocking(move || {
        increment_view_indexed(query, top, &cancel, index.as_ref())
    })
        .await
        .map_err(|e| {
            ApiError::coded(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("增量查看失败 {e}"),
            )
        })?
        .map_err(unit_versions_error)?;
    Ok(Json(report))
}

#[cfg(test)]
#[test]
fn increment_view_parses_local_times_and_project_identity() {
    let uri = "/api/v1/increment-view?project=P&mdb=ALL&namespace=N&dbnum=8000&site=%2FA%20B&since=2026-12-16T09%3A15%3A00%2B08%3A00&until=2026-12-16T02%3A00%3A00Z&by_name=true&by_unit=false&limit=100&cursor=200";
    let Query(q) = Query::<IncrementViewReq>::try_from_uri(&uri.parse().unwrap()).unwrap();
    assert_eq!(q.identity.project.as_deref(), Some("P"));
    assert_eq!(q.identity.mdb.as_deref(), Some("ALL"));
    assert_eq!(q.identity.namespace.as_deref(), Some("N"));
    assert_eq!((q.dbnum, q.site.as_deref()), (8000, Some("/A B")));
    assert_eq!((q.until.unwrap() - q.since.unwrap()).num_minutes(), 45);
    assert_eq!(
        (q.by_name, q.by_unit, q.limit, q.cursor),
        (true, false, Some(100), 200)
    );
    let parse = |query: &str| {
        Query::<IncrementViewReq>::try_from_uri(
            &format!("/api/v1/increment-view?{query}").parse().unwrap(),
        )
    };
    let Query(q) = parse("dbnum=8000&by_name=true&ignore_coordinate_roundoff=true").unwrap();
    assert!(q.by_name && q.ignore_coordinate_roundoff);
    let Query(q) = parse("dbnum=8000&root_refno=24384%2F10&name_contains=%2FA%26B&view=saves&all_history=true").unwrap();
    assert_eq!(q.root_refno.as_deref(), Some("24384/10"));
    assert_eq!(q.name_contains.as_deref(), Some("/A&B"));
    assert!(q.all_history && q.view == aios_database::history::increment_view::View::Saves);
    assert!(parse("dbnum=8000&view=unknown").is_err());
    let Query(q) = parse("dbnum=8000&noun=EQUI&change_type=deleted").unwrap();
    assert_eq!(q.noun.as_deref(), Some("EQUI"));
    assert_eq!(
        q.change_type,
        Some(aios_database::history::increment_view::ChangeType::Deleted)
    );
    assert!(parse("dbnum=8000&change_type=unchanged").is_err());
    let Query(q) = parse("dbnum=8000&from=24&b=25").unwrap();
    assert!(!q.ignore_coordinate_roundoff);
    assert_eq!(
        (q.from, q.b, q.by_name, q.by_unit, q.cursor),
        (Some(24), Some(25), false, false, 0)
    );
    for bad in [
        "site=abc",
        "dbnum=1&since=bad",
        "dbnum=1&by_name=maybe",
        "dbnum=1&ignore_coordinate_roundoff=1",
        "dbnum=1&cursor=-1",
    ] {
        assert!(parse(bad).is_err());
    }
}

/// `GET /api/v1/name-diff` 的查询串（spec §4.17）。范围节点 `refno` 可重复、也可逗号分隔，从原始查询串里收。
#[derive(Debug, Default, Deserialize)]
pub struct NameDiffReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub dbnum: Option<u32>,
    /// 基准会话号；与 `b` 同给 = 显式两会话入口，同不给 = 缺省入口。
    #[serde(default)]
    pub a: Option<u32>,
    #[serde(default)]
    pub b: Option<u32>,
    /// 批次窗口的起点会话号：与 `b` 同给 = 窗口入口（一批增量入库的会话区间 `from..=b`），基准取会话链上
    #[serde(default)]
    pub from: Option<u32>,
    /// 逗号分隔：`added` / `deleted` / `modified` / `unchanged`。
    #[serde(default)]
    pub category: Option<String>,
    /// `renumbered`（缺省）/ `all` / `none`。
    #[serde(default)]
    pub unchanged: Option<String>,
    /// `1`（缺省）出元素行；`0` 只出单元汇总。
    #[serde(default)]
    pub rows: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
}

/// 校验过的 `name-diff` 请求。
#[derive(Debug, Clone)]
pub(crate) struct NameDiffRequest {
    pub dbnum: u32,
    /// `Some((a, b))` = 显式两会话入口。
    pub sessions: Option<(u32, u32)>,
    /// `Some((from, b))` = 批次窗口入口。
    pub window: Option<(u32, u32)>,
    pub scope: Vec<e3d_io::refno::RefNo>,
    pub query: aios_database::history::name_diff_source::NameDiffQuery,
}

/// 查询串 → 校验过的请求。缺 `dbnum`、`a` / `b` 只给一个、`a` 与 `from` 同给、`from` 没带 `b`、`category` / `unchanged` / `rows` / `cursor` 写错
/// → 400 `bad_request`；`refno` 解不出 → 400 `INVALID_REFNO`。
pub(crate) fn name_diff_request(
    req: &NameDiffReq,
    raw_query: Option<&str>,
) -> Result<NameDiffRequest, ApiError> {
    use aios_database::history::name_diff::Category;
    use aios_database::history::name_diff_source::{NameDiffQuery, UnchangedRows};
    let dbnum = req
        .dbnum
        .ok_or_else(|| ApiError::bad_request("缺 dbnum"))?;
    let (sessions, window) = match (req.a, req.from, req.b) {
        (Some(a), None, Some(b)) => (Some((a, b)), None),
        (None, Some(from), Some(b)) => (None, Some((from, b))),
        (None, None, None) => (None, None),
        (Some(_), Some(_), _) => {
            return Err(ApiError::bad_request("a 与 from 只能给一个"));
        }
        _ => {
            return Err(ApiError::bad_request(
                "a、b 要么都给（显式两会话），要么都不给（以上一次提资为基准）；批次窗口给 from 和 b",
            ));
        }
    };
    let mut scope = Vec::new();
    for (key, value) in url::form_urlencoded::parse(raw_query.unwrap_or_default().as_bytes()) {
        if key != "refno" {
            continue;
        }
        for raw in value.split(',').map(str::trim).filter(|raw| !raw.is_empty()) {
            let refno = aios_database::model::service::parse_refno(raw).map_err(|error| {
                ApiError::coded(StatusCode::BAD_REQUEST, "INVALID_REFNO", format!("{error:#}"))
            })?;
            scope.push(refno);
        }
    }
    let mut categories = std::collections::BTreeSet::new();
    for raw in req
        .category
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
    {
        categories.insert(Category::parse(raw).ok_or_else(|| {
            ApiError::bad_request(format!(
                "category 只认 added / deleted / modified / unchanged，收到 {raw}"
            ))
        })?);
    }
    let unchanged = match req.unchanged.as_deref().map(str::trim) {
        None | Some("") => UnchangedRows::default(),
        Some(raw) => UnchangedRows::parse(raw).ok_or_else(|| {
            ApiError::bad_request(format!("unchanged 只认 renumbered / all / none，收到 {raw}"))
        })?,
    };
    let rows = match req.rows.as_deref().map(str::trim) {
        None | Some("") | Some("1") | Some("true") => true,
        Some("0") | Some("false") => false,
        Some(raw) => return Err(ApiError::bad_request(format!("rows 只认 1 / 0，收到 {raw}"))),
    };
    let cursor = match req.cursor.as_deref().map(str::trim) {
        None | Some("") => 0,
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| ApiError::bad_request(format!("cursor 不认识：{raw}")))?,
    };
    Ok(NameDiffRequest {
        dbnum,
        sessions,
        window,
        scope,
        query: NameDiffQuery {
            categories,
            unchanged,
            rows,
            limit: req.limit,
            cursor,
        },
    })
}

/// GET /api/v1/name-diff — 名称口径（ADR-098）：同一个库里按 `NAME` 配对构件、不看参考号，给每个有名构件
/// 一行（新增 / 删除 / 修改 / 未修改，另标换号）、每个有真实名字的单元一条汇总。
/// 查不了记一条告警。重 I/O，放 `spawn_blocking`。
pub async fn name_diff(
    State(state): State<AppState>,
    Query(req): Query<NameDiffReq>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
) -> Result<Json<aios_database::history::name_diff_source::NameDiffReport>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let NameDiffRequest {
        dbnum,
        sessions,
        window,
        scope,
        query,
    } = name_diff_request(&req, raw_query.as_deref())?;
    let published = match sessions.or(window) {
        Some(_) => None,
        None => {
            let applied = aios_database::store_ops::dbnum_state::applied_sesno_on(
                &aios_core::SUL_DB,
                dbnum,
            )
            .await
            .map_err(ApiError::from_domain)?;
            let target = u32::try_from(applied).ok().filter(|sesno| *sesno > 0).ok_or_else(|| {
                ApiError::coded(
                    StatusCode::CONFLICT,
                    "DB_NOT_INGESTED",
                    format!("dbnum {dbnum} 还没有入库（应用水位为 0）：缺省入口没有目标会话"),
                )
            })?;
            let ledger = aios_database::model::name_keyed_ledger::read_published_ledger(
                &aios_core::SUL_DB,
                dbnum,
            )
            .await
            .map_err(ApiError::from_domain)?;
            Some((target, ledger))
        }
    };
    let mut report = tokio::task::spawn_blocking(move || match (sessions, window, published) {
        (Some((a, b)), _, _) => {
            aios_database::history::name_diff_source::name_diff_sessions(dbnum, a, b, &scope, &query)
        }
        (None, Some((from, b)), _) => {
            aios_database::history::name_diff_source::name_diff_window(dbnum, from, b, &scope, &query)
        }
        (None, None, Some((target, ledger))) => {
            aios_database::history::name_diff_published::name_diff_published(
                dbnum, target, &scope, &query, &ledger,
            )
        }
        (None, None, None) => unreachable!("缺省入口一定先读了应用水位与台账"),
    })
    .await
    .map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("名称口径计算线程异常退出: {error}"),
        )
    })?
    .map_err(unit_versions_error)?;
    attach_same_name_elsewhere(&mut report).await;
    Ok(Json(report))
}

pub(crate) async fn attach_same_name_elsewhere(report: &mut aios_database::history::name_diff_source::NameDiffReport) {
    use aios_database::model::name_keyed_ledger::{MAX_NAMES_ELSEWHERE, same_name_elsewhere};
    let mut names = aios_database::history::name_diff_source::names_to_check_elsewhere(report);
    if names.is_empty() {
        return;
    }
    if names.len() > MAX_NAMES_ELSEWHERE {
        report.warnings.push(format!(
            "新增、删除的名称有 {} 个，只查了前 {MAX_NAMES_ELSEWHERE} 个在别的库里有没有同名",
            names.len()
        ));
        names.truncate(MAX_NAMES_ELSEWHERE);
    }
    match same_name_elsewhere(&aios_core::SUL_DB, report.dbnum, &names).await {
        Ok(found) => report.same_name_elsewhere = found,
        Err(error) => report
            .warnings
            .push(format!("查不了别的库里的同名元素，本次不提示: {error:#}")),
    }
}

/// GET /api/v1/dbnums — 映射 `dbnum_statuses`（spec §4.7）。
/// 登记表 ∪ 项目扫描，每行带 `anomaly` / `blocked` / `excluded`：阻断与排除的库
/// 压根不入队，队列面板没有它们的行，这里是「这个库的水位为什么一直不动」的
/// 其余走 `dbnum_statuses` 全量。引导那一份的字段取舍见 [`annotate_skeleton_status`]。
pub async fn dbnums(
    State(state): State<AppState>,
    Query(query): Query<ProjectReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let bootstrap_request =
        query.project.is_none() && query.mdb.is_none() && query.namespace.is_none();
    let identity = resolve_identity(&state, &query)?;
    if bootstrap_request {
        let service = state
            .direct_tree
            .get()
            .await
            .map_err(ApiError::from_domain)?;
        let body = aios_database::runtime_exec::runtime_status::collect_bootstrap_dbnums(
            &state.mgr,
            service,
            &identity.project,
            &identity.mdb,
        )
        .await
        .map_err(ApiError::from_domain)?;
        return Ok(Json(body));
    }
    if aios_database::options::data_face().is_read_through() {
        let service = state
            .direct_tree
            .get()
            .await
            .map_err(ApiError::from_domain)?;
        let body = aios_database::runtime_exec::runtime_status::collect_cold_read_through_dbnums(
            service,
        )
        .await
        .map_err(ApiError::from_domain)?;
        return Ok(Json(body));
    }
    let body = aios_database::runtime_exec::runtime_status::collect_full_dbnums(
        &state.mgr,
        &identity.project,
        &identity.mdb,
    )
    .await
    .map_err(ApiError::from_domain)?;
    Ok(Json(body))
}

#[cfg(test)]
pub(crate) use aios_database::runtime_exec::runtime_status::{
    annotate_exclusion, annotate_model_source, annotate_ref0s, annotate_skeleton_status,
    append_cold_read_through_dbnums, awaiting_manual_initialization_of, skeleton_dbnums,
};

#[derive(Debug, Default, Deserialize)]
pub struct FastDeleteDbnumReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// Must equal the path DBNUM. This keeps an accidental DELETE issued by a
    /// generic HTTP client from becoming a large data mutation.
    #[serde(default)]
    pub confirm: Option<u32>,
    /// 整库清理模型时要不要连这个库引用过的几何（`inst_geo` 行 + 盘上的 `.mesh`）一起清
    /// （2026-10-22，与右键「清理模型」那一格同一件事）。数据面那条路（`dbnum_fast_delete`）不收
    /// 这一格，收到就 400——它删的是数据面行，网格由重解析自己收拾。
    #[serde(default)]
    pub purge_meshes: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct PruneAboveWatermarkReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// Must equal `{dbnum}:{watermark}` for the DELETE request.
    #[allow(dead_code)]
    #[serde(default)]
    pub confirm: Option<String>,
}

/// 整库模型清理的闸门（E4）：同库队列行、在飞整库重建、在飞整库即时生成，任一即 409。
pub(crate) fn ensure_model_face_idle(increment: &IncrementHost, dbnum: u32) -> Result<(), ApiError> {
    if let Some(row) = increment
        .snapshot()
        .into_iter()
        .find(|row| row.dbnum == dbnum)
    {
        return Err(ApiError::conflict(format!(
            "dbnum {dbnum} 有任务在跑（{}，task_id={}），稍后再清理模型",
            row.state, row.task_id
        )));
    }
    if let Some(receipt) = aios_database::runtime_exec::model_rebuild::active_for_dbnum(dbnum) {
        return Err(ApiError::conflict(format!(
            "dbnum {dbnum} 有整库重建在飞（task_id={}），稍后再清理模型",
            receipt.task_id
        )));
    }
    if let Some(entry) = increment
        .tasks()
        .active_dbnum_model_ensure(dbnum)
    {
        return Err(ApiError::conflict(format!(
            "dbnum {dbnum} 有整库即时生成在飞（task_id={}），稍后再清理模型",
            entry.task_id
        )));
    }
    Ok(())
}

pub(crate) fn ensure_dbnum_mutation_idle(increment: &IncrementHost, dbnum: u32) -> Result<(), ApiError> {
    if !increment.is_paused() {
        return Err(ApiError::conflict(
            "queue must be paused before DBNUM data cleanup; POST /api/v1/queue/pause first",
        ));
    }
    if let Some(row) = increment
        .snapshot()
        .into_iter()
        .find(|row| row.dbnum == dbnum)
    {
        return Err(ApiError::conflict(format!(
            "dbnum {dbnum} still has a {} batch (task_id={}); wait for/remove it before cleanup",
            row.state, row.task_id
        )));
    }
    Ok(())
}

/// DELETE /api/v1/dbnums/{dbnum}/model — 只清这个库的模型面（清理模型计划 G3）。
/// `confirm` 必须等于路径 dbnum。不要求暂停队列：不碰数据面。同库有排队 / 运行中的批次、
/// 在飞整库重建或整库即时生成、或生成锁拿不到，都是 409、一行不删。
/// `purge_meshes=true` 时另把**这个库引用过的**几何（`inst_geo` 行 + `.mesh`）一起清（库行
/// 「清理模型（整库）」的深度清理那一档）：收键 / 删行 / 删几何的先后都在 `wipe_dbnum_model_face` 里
pub async fn dbnum_model_delete(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Query(query): Query<FastDeleteDbnumReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &query.identity)?;
    if query.confirm != Some(dbnum) {
        return Err(ApiError::bad_request(format!(
            "confirm must equal path dbnum: confirm={:?}, dbnum={dbnum}",
            query.confirm
        )));
    }
    if !state.increment.watch_admits(dbnum) {
        return Err(ApiError::bad_request(
            state.increment.watch_excluded_reason(dbnum),
        ));
    }
    ensure_model_face_idle(&state.increment, dbnum)?;
    // 「一并删除网格文件」那一格只是一个开关：收键 / 删行 / 删几何的先后都在 `wipe_dbnum_model_face`
    // 里（生成锁之内收、行删完再清；spec §4.5.1D），handler 自己不收键、不删文件。
    let geometry = aios_database::runtime_exec::mesh_purge::ClearGeometry::from_flag(query.purge_meshes);
    let result = aios_database::runtime_exec::fast_delete::wipe_dbnum_model_face(dbnum, geometry)
        .await
        .map_err(|error| {
            if error
                .downcast_ref::<aios_database::runtime_exec::fast_delete::ModelFaceGenerationBusy>()
                .is_some()
            {
                ApiError::conflict(error.to_string())
            } else {
                ApiError::from_domain(error)
            }
        })?;
    let mut payload = json!({
        "dbnum": result.dbnum,
        "scope": "model_face",
        "status": "deleted",
        // 库上那一侧做了什么：`model_face`（权威面，按 pe 圈到的 Ref0 清）/ `residue`（基线没落的库，连 pe 圈不到的
        "database": result.database.as_str(),
        "ref0s": result.ref0s,
        "range_statements": result.range_statements,
        "elapsed_ms": result.elapsed_ms,
        "model_source_after": "memory",
    });
    if let Some(purge) = &result.geometry
        && let Some(object) = payload.as_object_mut()
    {
        annotate_geometry_purge(object, purge, "清理模型（整库）");
    }
    Ok(Json(payload))
}

/// DELETE /api/v1/dbnums/{dbnum}/data — Ref0 record-id range fast delete.
/// Operational contract:
/// 2. wait until this DBNUM has no queued/running batch;
/// 3. call with `?confirm={dbnum}`.
pub async fn dbnum_fast_delete(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Query(query): Query<FastDeleteDbnumReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &query.identity)?;
    if query.confirm != Some(dbnum) {
        return Err(ApiError::bad_request(format!(
            "confirm must equal path dbnum: confirm={:?}, dbnum={dbnum}",
            query.confirm
        )));
    }
    // `purge_meshes` 只在模型面那条（`dbnum_model_delete`）有意义：数据面删的是数据行，网格由重解析
    // 自己收拾。收到了就 400，免得调用方以为网格也清了（spec §4.5.1D）。
    if query.purge_meshes {
        return Err(ApiError::bad_request(
            "purge_meshes 只在 DELETE /api/v1/dbnums/{dbnum}/model 上有效；数据面清理不收这一格"
                .to_string(),
        ));
    }

    ensure_dbnum_mutation_idle(&state.increment, dbnum)?;

    let result = aios_database::runtime_exec::fast_delete::delete_dbnum_fast(dbnum)
        .await
        .map_err(ApiError::from_domain)?;
    serde_json::to_value(&result)
        .map(Json)
        .map_err(|error| ApiError::from_domain(error.into()))
}

/// GET /api/v1/dbnums/{dbnum}/data/above/{watermark} — preview residue rows.
pub async fn dbnum_prune_above_preview(
    State(state): State<AppState>,
    Path((dbnum, watermark)): Path<(u32, i32)>,
    Query(query): Query<PruneAboveWatermarkReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &query.identity)?;
    let preview =
        aios_database::runtime_exec::fast_delete::preview_prune_above_watermark(dbnum, watermark)
            .await
            .map_err(ApiError::from_domain)?;
    serde_json::to_value(preview)
        .map(Json)
        .map_err(|error| ApiError::from_domain(error.into()))
}

// `POST /dbnums/{dbnum}/realign`（单库回退对齐，2026-08-12 引入）随 ADR-021
// 移除：回退由扫描路径自动入队重建批次、worker 冻结点复核后整库清空重建，
// 端点没有剩余职责。手工兜底保留同家族的 `DELETE /dbnums/{dbnum}/data`（整库

/// GET /api/v1/queue — 队列快照：`{ paused, rows }`（rollout 服务端第 6 项）。
/// 行按队列序（运行中在前），字段与任务行经 task_id 对得上；`paused` 是界面上
#[derive(Default, Deserialize)]
pub(crate) struct QueueQuery {
    #[serde(default)]
    pub compact: bool,
}

fn age_ms(now: i64, timestamp: &Value) -> Option<i64> {
    let then = chrono::DateTime::parse_from_rfc3339(timestamp.as_str()?).ok()?;
    Some(now.saturating_sub(then.timestamp_millis()).max(0))
}

/// 只解释当前快照，不把等待独占执行、暂停和前置条件未满足算成 worker 停滞。
fn queue_wait_summary(
    rows: &mut [Value],
    paused: bool,
    data_enabled: bool,
    model_enabled: bool,
    now: i64,
) -> Value {
    let running = rows.iter().find(|r| r["state"] == "running")
        .and_then(|r| r["task_id"].as_str()).map(str::to_owned);
    let mut oldest = None;
    let mut queued = 0;
    let mut waiting_for_worker = 0;
    for row in rows {
        if row["state"] == "running" {
            if let Some(ms) = age_ms(now, &row["stage_last_progress_at"]) {
                row["stage_idle_ms"] = ms.into();
            }
            continue;
        }
        if row["state"] == "held" {
            row["wait_reason"] = "held".into();
            continue;
        }
        queued += 1;
        if let Some(ms) = age_ms(now, &row["created_at"]) {
            row["queued_ms"] = ms.into();
            oldest = Some(ms.max(oldest.unwrap_or(0)));
        }
        let reason = if !data_enabled {
            "data_disabled"
        } else if !model_enabled && row["intent"] == "model_only" {
            "model_disabled"
        } else if paused && row.get("pause_release").is_none() {
            "paused"
        } else if row.get("waiting_on_link").is_some() {
            "link"
        } else if let Some(gate) = row["waiting_on_gate"].as_str() {
            gate
        } else if row["blocked_by_phase"].is_string() {
            "phase"
        } else if running.is_some() {
            waiting_for_worker += 1;
            "running_batch"
        } else {
            "queued"
        };
        let reason = Value::from(reason);
        row["wait_reason"] = reason;
    }
    json!({
        "queued": queued,
        "oldest_queued_ms": oldest,
        "running_task_id": running,
        "waiting_for_worker": waiting_for_worker,
    })
}

pub async fn queue_snapshot(
    State(state): State<AppState>,
    Query(query): Query<QueueQuery>,
) -> Json<serde_json::Value> {
    let initialization = state.increment.initialization_snapshot();
    let paused = state.increment.is_paused();
    let (mut rows, dependencies) = state.increment.panel_snapshot(query.compact);
    let wait = queue_wait_summary(
        &mut rows, paused, aios_database::options::data_incremental(),
        aios_database::options::model_incremental(), chrono::Utc::now().timestamp_millis(),
    );
    let mut snapshot = json!({
        "paused": paused,
        "wait": wait,
        "update_work": state.update_work.snapshot(),
        "epoch_id": initialization.epoch_id,
        "blocked_by_phase": initialization.current_phase,
        // 行上的 `blocked_by_phase` 只说得出「在等哪一相」。挡住它的是哪个库、
        // 去哪儿取那个库的失败原因，都在这里——否则读队列的人得自己再取一趟
        "blockers": initialization.blocked_by,
        "shadowed": initialization.shadowed,
        "node_generate_ingest": aios_database::runtime_exec::node_generate_ingest::queue_block(&state.increment),
    });
    snapshot["rows"] = Value::Array(rows);
    if query.compact {
        snapshot["waiting_on_by_phase"] = json!(dependencies);
    }
    Json(snapshot)
}

#[test]
fn queue_waits_explain_an_exclusive_batch_without_calling_it_stalled() {
    let mut rows = [
        json!({"state": "running", "task_id": "long", "stage_last_progress_at": "1970-01-01T00:01:30Z"}),
        json!({"state": "queued", "created_at": "1970-01-01T00:00:01Z"}),
        json!({"state": "queued", "waiting_on_gate": "room_resident", "blocked_by_phase": "design"}),
        json!({"state": "queued", "blocked_by_phase": "meta"}),
        json!({"state": "held", "created_at": "1970-01-01T00:00:00Z"}),
    ];
    let summary = queue_wait_summary(&mut rows, false, true, true, 120_000);
    assert_eq!(summary["running_task_id"], "long");
    assert_eq!(summary["waiting_for_worker"], 1);
    assert_eq!(summary["oldest_queued_ms"], 119_000);
    assert_eq!(summary["queued"], 3);
    assert_eq!(rows[0]["stage_idle_ms"], 30_000);
    assert_eq!(rows[1]["wait_reason"], "running_batch");
    assert_eq!(rows[2]["wait_reason"], "room_resident");
    assert_eq!(rows[3]["wait_reason"], "phase");
    assert_eq!(rows[4]["wait_reason"], "held");
}

/// POST /api/v1/queue/pause — 暂停出队（ADR-011 §9）。
/// 只挡出队与空闲轮，**正在跑的那条会跑完为止**——服务端没有中止接口，界面
pub async fn queue_pause(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .increment
        .set_paused_persistent(true)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(json!({ "paused": true })))
}

/// POST /api/v1/queue/resume — 恢复出队并唤醒 worker（ADR-011 §9）。
pub async fn queue_resume(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .increment
        .set_paused_persistent(false)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(json!({ "paused": false })))
}

#[derive(Debug, Deserialize)]
pub struct SearchReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub query: String,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
    /// 搜索数据源：`direct`（默认，e3d-io 快照索引）或 `db`（SurrealDB `pe.name` 索引范围扫）。
    #[serde(default)]
    pub source: Option<String>,
}

/// GET /api/v1/search — NAME search against the pinned file indexes or SurrealDB (`?source=db`).
pub async fn search(
    State(state): State<AppState>,
    Query(request): Query<SearchReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let source = aios_database::runtime_exec::db_tree::TreeSource::parse(request.source.as_deref())
        .map_err(ApiError::bad_request)?;
    if request.query.trim().is_empty() {
        return Err(ApiError::bad_request("query 不能为空"));
    }
    let limit = request.limit.unwrap_or(100).clamp(1, 500);
    let cursor = request.cursor.unwrap_or(0);
    if source == aios_database::runtime_exec::db_tree::TreeSource::Db {
        aios_database::runtime_exec::db_tree::ensure_db_tree_available()
            .map_err(|error| ApiError::from_domain(error.into()))?;
        let (hits, total, truncated) = aios_database::runtime_exec::db_tree::db_search_names_on(
            &aios_core::SUL_DB,
            &request.query,
            limit,
            cursor,
        )
        .await
        .map_err(ApiError::from_domain)?;
        let nodes = hits
            .into_iter()
            .map(|hit| {
                json!({
                    "name": hit.name,
                    "refno": hit.refno.to_pdms_str(),
                    "dbnum": hit.dbnum,
                    "noun": hit.noun,
                })
            })
            .collect::<Vec<_>>();
        let next = cursor.saturating_add(nodes.len());
        return Ok(Json(json!({
            "source": "db",
            "epoch": 0,
            "session_vector": [],
            "items": nodes,
            "total": total,
            "truncated": truncated,
            "next_cursor": truncated.then_some(next),
        })));
    }
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let all = service
        .search_names(&request.query)
        .map_err(ApiError::from_domain)?;
    let total = all.len();
    // `noun` 只给这一页解：名称索引里没有它，得回元素记录读一次 TYPE。一页最多 500 条，
    // 全集不解——搜「PIPE」在大库上命中几万条，逐条读记录就把搜索拖成秒级。读不出来
    // 给空串而不是 null：plant-ui 那边 `noun: String` 带 `serde(default)`，缺省可以、
    let nodes = all
        .into_iter()
        .skip(cursor)
        .take(limit)
        .map(|(name, refno, dbnum)| {
            let noun = service.noun_of(refno.refno()).unwrap_or_default();
            json!({
                "name": name,
                "refno": refno.to_pdms_str(),
                "dbnum": dbnum,
                "noun": noun,
            })
        })
        .collect::<Vec<_>>();
    let next = cursor.saturating_add(nodes.len());
    let skeleton = service.metadata().map_err(ApiError::from_domain)?;
    let fingerprint = skeleton.session_fingerprint();
    Ok(Json(json!({
        "source": "snapshot",
        "epoch": skeleton.epoch(),
        "session_vector": fingerprint.iter().map(|(dbnum, _, sesno)| json!({"dbnum": dbnum, "sesno": sesno})).collect::<Vec<_>>(),
        "items": nodes,
        "total": total,
        "truncated": next < total,
        "next_cursor": (next < total).then_some(next),
    })))
}

/// 一次批量 `model/records` 最多带多少根（spec §4.5.2，决策 d-181）。
pub const MAX_MODEL_RECORDS_ROOTS: usize = 64;

#[derive(Debug, Deserialize)]
pub struct ModelRecordsReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// 单根（原有形状）。与 `generation_roots` 互斥。
    #[serde(default)]
    pub generation_root: Option<String>,
    /// 多根批量（spec §4.5.2）：`1..=64` 条、不重复、同库；与 `generation_root` 互斥。
    #[serde(default)]
    pub generation_roots: Option<Vec<String>>,
    pub limit: Option<usize>,
    pub cursor: Option<usize>,
}

/// 请求到底要哪些根：`generation_root` 与 `generation_roots` 二选一。
/// 返回 `(roots, batch)`——`batch = false` 是单根请求，响应保持原有形状。
pub(crate) fn requested_generation_roots(
    generation_root: Option<&str>,
    generation_roots: Option<&[String]>,
) -> Result<(Vec<String>, bool), String> {
    match (generation_root, generation_roots) {
        (Some(_), Some(_)) => Err(
            "generation_root and generation_roots are mutually exclusive; send exactly one".into(),
        ),
        (None, None) => Err("one of generation_root or generation_roots is required".into()),
        (Some(root), None) => Ok((vec![root.to_string()], false)),
        (None, Some(roots)) => {
            if roots.is_empty() {
                return Err("generation_roots must not be empty".into());
            }
            if roots.len() > MAX_MODEL_RECORDS_ROOTS {
                return Err(format!(
                    "generation_roots carries {} roots; at most {MAX_MODEL_RECORDS_ROOTS} per request",
                    roots.len()
                ));
            }
            let mut seen = std::collections::HashSet::with_capacity(roots.len());
            if let Some(duplicate) = roots.iter().find(|root| !seen.insert(root.as_str())) {
                return Err(format!(
                    "generation_roots repeats {duplicate}; list each root at most once"
                ));
            }
            Ok((roots.to_vec(), true))
        }
    }
}

use aios_database::runtime_exec::model_records::{CollectedRecords, collect_model_records};
pub(crate) use aios_database::runtime_exec::model_records::page_records_across_roots;
#[cfg(test)]
pub(crate) use aios_database::runtime_exec::model_records::{
    GroupRecordsFetch, RecordRead, expand_requested_roots, group_records_body,
    group_records_route, records_source_label,
};

/// `/model/records` 响应上的 `Server-Timing` 头（A6，2026-11-10；spec §4.5.2）：`read` = 取记录那一段（读库或读投影，
/// （含在 `read` 里）。分组请求逐库取数、不报这一格（`reads` 传 `None`）。
pub(crate) type RecordsTiming = [(axum::http::HeaderName, String); 1];

pub(crate) fn records_timing(
    read: Duration,
    total: Duration,
    rows: usize,
    reads: Option<&aios_database::model::read_pool::ReadTally>,
) -> RecordsTiming {
    let mut value = format!(
        "read;dur={:.1};desc=\"{rows} rows\", total;dur={:.1}",
        read.as_secs_f64() * 1000.0,
        total.as_secs_f64() * 1000.0
    );
    if let Some(reads) = reads {
        value.push_str(&format!(
            ", conn;dur={:.1};desc=\"{}\"",
            reads.waited().as_secs_f64() * 1000.0,
            reads.label()
        ));
    }
    [(axum::http::HeaderName::from_static("server-timing"), value)]
}

/// POST /api/v1/model/records — 按生成根分页取模型记录：单根（原有形状）或
/// `generation_roots[]` 多根批量（spec §4.5.2，决策 d-181）。
pub async fn model_records(
    State(state): State<AppState>,
    Json(request): Json<ModelRecordsReq>,
) -> Result<(RecordsTiming, Json<serde_json::Value>), ApiError> {
    let started = std::time::Instant::now();
    resolve_identity(&state, &request.identity)?;
    let (roots, batch) = requested_generation_roots(
        request.generation_root.as_deref(),
        request.generation_roots.as_deref(),
    )
    .map_err(ApiError::bad_request)?;
    let parsed_roots = roots
        .iter()
        .map(|root| {
            aios_database::model::types::parse_refno(root)
                .map_err(|error| ApiError::bad_request(format!("{error:#}")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let limit = request.limit.unwrap_or(1000).clamp(1, 5000);
    let cursor = request.cursor.unwrap_or(0);
    // 分组只在单根形状里展开：批量形状的 `generation_roots[]` 按约定就是生成根。
    if !batch {
        let root = parsed_roots[0];
        let refno = RefU64::from_two_nums(root.word0, root.word1);
        if requested_is_group(&state, refno).await {
            return model_records_of_group(&state, &roots[0], refno, cursor, limit)
                .await
                .map(|body| {
                    // 分组的取数在展开成员那一侧，这里只有总数可报。
                    let total = started.elapsed();
                    let rows = body
                        .get("items")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len);
                    (records_timing(total, total, rows, None), Json(body))
                });
        }
    }
    let dbnum = aios_database::runtime_exec::model_records::resolve_shared_dbnum(&roots)
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let route = aios_database::model_domain::model_read_route::route_for(dbnum)
        .await
        .map_err(ApiError::from_domain)?;
    let read_started = std::time::Instant::now();
    let CollectedRecords {
        per_root,
        ready_page,
        durable_fallback_roots,
        incomplete_roots,
        source,
        db_reads,
    } = collect_model_records(
        &route,
        &roots,
        &parsed_roots,
        // 单根显示按页读：每一页只向后多读一页，不再为了切出第 N 页把整根重读一遍。
        if batch { None } else { Some((cursor, limit)) },
    )
    .await
    .map_err(ApiError::from_domain)?;
    let read = read_started.elapsed();
    let model_sessions = aios_database::model::record_reader::model_sessions(
        ready_page.iter().flat_map(|page| &page.items)
            .chain(per_root.iter().flat_map(|(_, rows)| rows)),
    );
    let page = match ready_page {
        Some(page) => page,
        None => page_records_across_roots(per_root, cursor, limit),
    };
    let snapshot =
        aios_database::e3d_direct::mdb_memory_store::get(&state.identity.project, &state.identity.mdb);
    let session_vector = snapshot
        .as_ref()
        .map(|snapshot| snapshot.session_fingerprint())
        .unwrap_or_default();
    let mut payload = json!({
        "source": source,
        "dbnum": dbnum,
        "model_source": route.source.as_str(),
        "model_source_reason": route.reason.map(|reason| reason.as_str()),
        "durable": route.is_database(),
        "complete": incomplete_roots.is_empty(),
        "incomplete_roots": incomplete_roots,
        // GitHub #74：模型落后时投影里没有回执、改从库里 S 时刻那份回读的根（请求里的写法）；库路由恒空。
        "durable_fallback_roots": durable_fallback_roots,
        "snapshot_epoch": snapshot.as_ref().map(|snapshot| snapshot.epoch()).unwrap_or_default(),
        "session_vector": session_vector.iter().map(|(dbnum, _, sesno)| json!({"dbnum": dbnum, "sesno": sesno})).collect::<Vec<_>>(),
        "items": page.items,
        "total": page.total,
        "truncated": page.next_cursor.is_some(),
        "next_cursor": page.next_cursor,
    });
    let object = payload
        .as_object_mut()
        .expect("model/records payload is a JSON object");
    if !model_sessions.is_empty() {
        object.insert("model_sessions".into(), json!(model_sessions));
    }
    if batch {
        // 批量：回显 `generation_roots`，多一格 `roots`（整批逐根总数，每页都带）。
        object.insert("generation_roots".into(), json!(roots));
        object.insert(
            "roots".into(),
            json!(
                page.per_root_total
                    .iter()
                    .map(|(root, total)| json!({ "generation_root": root, "total": total }))
                    .collect::<Vec<_>>()
            ),
        );
    } else {
        // 单根：形状一字不改。
        object.insert("generation_root".into(), json!(roots[0]));
    }
    Ok((
        records_timing(read, started.elapsed(), page.items.len(), Some(&db_reads)),
        Json(payload),
    ))
}

pub(crate) async fn model_records_of_group(
    state: &AppState,
    requested: &str,
    group: RefU64,
    cursor: usize,
    limit: usize,
) -> Result<serde_json::Value, ApiError> {
    let tree = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let snapshot =
        aios_database::e3d_direct::mdb_memory_store::get(&state.identity.project, &state.identity.mdb);
    let session_vector = snapshot
        .as_ref()
        .map(|snapshot| snapshot.session_fingerprint())
        .unwrap_or_default()
        .iter()
        .map(|(dbnum, _, sesno)| json!({"dbnum": dbnum, "sesno": sesno}))
        .collect();
    let snapshot_epoch = snapshot
        .as_ref()
        .map(|snapshot| snapshot.epoch())
        .unwrap_or_default();
    aios_database::runtime_exec::model_records::fetch_group_records(
        tree,
        requested,
        group,
        snapshot_epoch,
        session_vector,
        cursor,
        limit,
    )
    .await
    .map_err(ApiError::from_domain)
}

