
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Deserialize;
use serde_json::json;

use crate::{ApiError, AppState, update_work::ScanScope};
use super::*;

/// POST /api/v1/update/preview — 映射 `preview_manual_update`（spec §4.2）。
pub async fn update_preview(
    State(state): State<AppState>,
    body: Option<Json<ProjectReq>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let identity = resolve_identity(&state, &req)?;
    if aios_database::options::data_face().is_read_through() {
        return Ok(Json(json!({
            "project": identity.project,
            "mdb": identity.mdb,
            "namespace": identity.namespace,
            "data_face": "read-through",
            "dbnums": [],
            "pending_model_retries": [],
            "warnings": ["read-through 模式不生成数据摄入预览；执行只复核模型与缓存"],
            "up_to_date": true,
            "data_batches": [],
            "message": "read-through preview only schedules model/cache refresh; applied_sesno is unchanged"
        })));
    }
    let preview = aios_database::runtime_exec::manual_update::ManualUpdateService::new(&state.mgr)
        .preview_manual_update(&identity.project, Some(&identity.mdb))
        .await
        .map_err(ApiError::from_domain)?;
    serde_json::to_value(&preview)
        .map(Json)
        .map_err(|e| ApiError::from_domain(e.into()))
}

/// `POST /update/execute` 的请求体：范围三元组 + 可选的 dbnum 子集（ADR-020）。
#[derive(Debug, Default, Deserialize)]
pub struct ExecuteReq {
    #[serde(flatten)]
    pub base: ProjectReq,
    /// ADR-020 第 3 项：**范围内的子集选择**（S2-G 勾选折算出的 `dbnums[]`）。
    /// 缺省 = 全范围，行为与今天完全一致；带了名单则未勾选的库不入队、水位不动，
    #[serde(default)]
    pub dbnums: Option<Vec<u32>>,
    /// 房间参照模型处于 `Degraded`（存在缺口）时，操作员显式勾选确认已知悉缺口后放行。
    #[serde(default)]
    pub allow_degraded_rooms: bool,
}

/// POST /api/v1/update/execute — 扫描 + 入队，202 返回入队回执（ADR-011 §12）。
/// 单飞预检与当年那道 `sync_live` 拒绝都随合流退役：数据批次由单 worker 天然串行，
pub async fn update_execute(
    State(state): State<AppState>,
    body: Option<Json<ExecuteReq>>,
) -> Result<impl IntoResponse, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    check_room_init_gate(&state.increment, req.allow_degraded_rooms)?;
    let identity = resolve_identity(&state, &req.base)?;
    if aios_database::options::data_face().is_read_through() {
        state.increment.arm_auto_work();
        let attributes = state.element_attributes.clone();
        let increment = state.increment.clone();
        state.update_work.read_through.request((), move |()| {
            let attributes = attributes.clone();
            let increment = increment.clone();
            async move {
                aios_database::runtime_exec::startup_reconcile::reconcile_model_coverage_at_startup(
                    &increment,
                )
                .await;
                if let Err(error) = attributes.refresh_cached().await {
                    log::warn!("manual read-through cache refresh degraded: {error:#}");
                }
            }
        })?;
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "project": identity.project,
                "mdb": identity.mdb,
                "namespace": identity.namespace,
                "data_face": "read-through",
                "data_batches": [],
                "status": "model_refresh_queued",
                "applied_sesno_changed": false
            })),
        ).into_response());
    }
    let scope = ScanScope {
        dbnums: req.dbnums.map(|mut dbnums| {
            dbnums.sort_unstable();
            dbnums.dedup();
            dbnums
        }),
        watch: state.increment.watch_dbnums(),
        debug: state.increment.debug_dbnums(),
        allow_degraded_rooms: req.allow_degraded_rooms,
    };
    let scans = state.update_work.scans.clone();
    let mut rx = scans.request(scope, move |scope| execute_scan(state.clone(), scope))?;
    rx.changed().await.map_err(|_| {
        ApiError::service_unavailable("update_scans_busy", "更新扫描中断，请稍后重试")
    })?;
    let result = rx.borrow().clone().expect("a completed scan publishes its receipt");
    Ok(accepted_scan(result.as_ref().clone()?))
}

// 每轮只序列化一次。Bytes 的克隆共享底层缓冲，等待者无需逐个复制所有库的回执。
fn accepted_scan(body: Bytes) -> axum::response::Response {
    (
        StatusCode::ACCEPTED,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        body,
    ).into_response()
}

async fn execute_scan(state: AppState, scope: ScanScope) -> Result<Bytes, ApiError> {
    check_room_init_gate(&state.increment, scope.allow_degraded_rooms)?;
    let identity = &state.identity;
    let mut receipt =
        aios_database::runtime_exec::manual_update::ManualUpdateService::new(&state.mgr)
            .enqueue_manual_update(
                &identity.project,
                Some(&identity.mdb),
                scope.dbnums.as_deref(),
            )
            .await;
    // `/update/execute` is an explicit operator trigger, not a passive startup
    // rescan.  Even when every selected dbnum is already at its watermark, the
    // request must release durable model/room backlog for this process.  Without
    // this arm an `AIOS_STARTUP_AUTORUN=0` canary returns `up_to_date` forever
    state.increment.arm_auto_work();
    // 人工执行是通用的「再试一次」（2026-11-12）：数据已是最新、模型侧却停着 / 退避着的库，上面那次扫描已经
    // 清了它们的失败账与失败根的退避（回执 `model_retry_released`）；这里把它们的模型补算这就重排，并把
    aios_database::runtime_exec::manual_update::requeue_released_model_catch_up(
        &state.increment,
        &mut receipt,
    )
    .await;
    // 摄入形态下目录库不进数据批次（ADR-058 D1），上面那次扫描对「目录换了版」一声不响；
    let increment = state.increment.clone();
    state.update_work.catalogue.request((), move |()| {
        let increment = increment.clone();
        async move {
            aios_database::model::coverage::reconcile_catalogue_versions_now(
                &increment, "update-execute",
            ).await;
        }
    })?;
    let increment = state.increment.clone();
    state.update_work.generator.request((), move |()| {
        let increment = increment.clone();
        async move {
            aios_database::runtime_exec::generator_reconcile::reconcile_generator_now(
                &increment, "update-execute",
            ).await;
        }
    })?;
    // 保留 INC-J01 的兼容提示。并发触发共享后台核对，回执数量不能用于推算执行次数。
    receipt.warnings.push(
        "目录版本核对已随本次执行另起任务（并发请求可合并），结果见 /health.catalogue_reconcile".to_owned(),
    );
    receipt.warnings.push(
        "生成器身份核对已随本次执行另起任务（并发请求可合并），结果见 /health.generator_reconcile".to_owned(),
    );
    receipt.project.clone_from(&identity.project);
    receipt.mdb.clone_from(&identity.mdb);
    receipt.namespace.clone_from(&identity.namespace);
    serde_json::to_vec(&receipt)
        .map(Bytes::from)
        .map_err(|e| ApiError::from_domain(e.into()))
}

#[tokio::test]
async fn concurrent_scan_receipts_share_the_json_bytes_and_preserve_the_http_contract() {
    let receipt = json!({"enqueued": [{"dbnum": 8000}], "warnings": ["已受理"]});
    let payload = Bytes::from(serde_json::to_vec(&receipt).unwrap());
    for _ in 0..2 {
        let response = accepted_scan(payload.clone());
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(response.headers()["content-type"], "application/json");
        let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(body.as_ptr(), payload.as_ptr());
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), receipt);
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct TaskListQuery {
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    /// 入队时刻上界（RFC3339，不含）：把上一页最老那条的 `created_at` 传回来就是下一页。
    #[serde(default)]
    pub before: Option<String>,
}

/// `/tasks` 的一页：注册表里的（含未收口的）⊕ 落盘归档里注册表已经没有的，按 `created_at` 倒序，
pub(crate) fn tasks_page(
    registry: &aios_database::store_ops::task_registry::TaskRegistry,
    state: Option<&str>,
    kind: Option<&str>,
    before: Option<&str>,
    limit: usize,
) -> (Vec<serde_json::Value>, bool) {
    let want = limit.saturating_add(1);
    let live = registry.list_before(state, kind, before, want);
    let live_ids = registry.task_ids();
    let archived = aios_database::store_ops::task_history_log::TaskHistory::global()
        .page(&live_ids, state, kind, before, want);
    let mut rows: Vec<(String, serde_json::Value)> = live
        .into_iter()
        .filter_map(|mut entry| {
            let result = entry.result.take();
            let mut value = serde_json::to_value(&entry).ok()?;
            if let Some(result) = result {
                value["result"] = result;
            }
            Some((entry.created_at, value))
        })
        .chain(archived.into_iter().map(|value| {
            let created_at = value
                .get("created_at")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (created_at, value)
        }))
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    let has_more = rows.len() > limit;
    rows.truncate(limit);
    (rows.into_iter().map(|(_, value)| value).collect(), has_more)
}

/// GET /api/v1/tasks
pub async fn tasks_list(
    State(state): State<AppState>,
    Query(query): Query<TaskListQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // `model_drain` 每页保留 10 个根样本时，200 条任务会超过 256 KiB；
    // 160 条保留足够查询窗口，同时守住单响应体积契约。默认 50 不变。
    let limit = query.limit.unwrap_or(50).min(160);
    let registry = state.tasks;
    let (tasks, has_more) = tokio::task::spawn_blocking(move || {
        tasks_page(registry, query.state.as_deref(), query.kind.as_deref(), query.before.as_deref(), limit)
    }).await.map_err(|error| ApiError::from_domain(error.into()))?;
    let mut page = json!({ "has_more": has_more });
    page["tasks"] = serde_json::Value::Array(tasks);
    Ok(Json(page))
}

/// GET /api/v1/tasks/{id}
/// 注册表里没有（重启前收口的、或已被容量剔掉的）就翻落盘归档：列表里列得出的行，详情也要答得出。
pub async fn task_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let registry = state.tasks;
    tokio::task::spawn_blocking(move || {
        if let Some(entry) = registry.get(&id) {
            return serde_json::to_value(&entry)
                .map(Json)
                .map_err(|e| ApiError::from_domain(e.into()));
        }
        aios_database::store_ops::task_history_log::TaskHistory::global()
            .get(&id)
            .map(Json)
            .ok_or_else(|| ApiError::not_found(format!("task_id 不存在: {id}")))
    }).await.map_err(|error| ApiError::from_domain(error.into()))?
}

#[derive(Debug, Default, Deserialize)]
pub struct TaskChangesQuery {
    #[serde(default)]
    pub cursor: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// GET /api/v1/tasks/{id}/changes（计划 2026-10-24 W3）
/// 一批的元素级变化清单，`cursor` / `limit` 分页（`limit` 夹 1..=1000，缺省 200）。任务不存在 404；任务在、清单没有
/// （非数据批次 / 老版本收口的 / 崩溃回放 / 日志已清）也 404，文案分开。
pub async fn task_changes(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<TaskChangesQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let created_at = state.tasks.created_at(&id)
        .or_else(|| aios_database::store_ops::task_history_log::TaskHistory::global().created_at(&id))
        .ok_or_else(|| ApiError::not_found(format!("task_id 不存在: {id}")))?;
    let changes = aios_database::model::task_change_list::ChangeStore::global()
        .get(&id, &created_at)
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "任务 {id} 没有元素级变化清单（不是数据批次 / 老版本收口 / 崩溃回放的窗口 / logs 里当天的 task-changes 已清）"
            ))
        })?;
    let limit = query.limit.unwrap_or(200).clamp(1, 1000);
    let cursor = query.cursor.unwrap_or(0).min(changes.items.len());
    let items: Vec<&aios_database::model::task_change_list::ElementChange> =
        changes.items.iter().skip(cursor).take(limit).collect();
    let next = cursor + items.len();
    Ok(Json(json!({
        "task_id": changes.task_id,
        "dbnum": changes.dbnum,
        "start_sesno": changes.start_sesno,
        "end_sesno": changes.end_sesno,
        "total": changes.total,
        "truncated": changes.truncated,
        "next_cursor": (next < changes.items.len()).then_some(next),
        "items": items,
    })))
}

