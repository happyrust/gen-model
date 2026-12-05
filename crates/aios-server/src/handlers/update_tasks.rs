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
    let preview = state
        .mgr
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
    /// 范围外的请求直接拒（回执 warnings）。
    #[serde(default)]
    pub dbnums: Option<Vec<u32>>,
    /// 房间参照模型处于 `Degraded`（存在缺口）时，操作员显式勾选确认已知悉缺口后放行。
    #[serde(default)]
    pub allow_degraded_rooms: bool,
}

/// POST /api/v1/update/execute — 扫描 + 入队，202 返回入队回执（ADR-011 §12）。
///
/// 单飞预检与当年那道 `sync_live` 拒绝都随合流退役：数据批次由单 worker 天然串行，
/// 互斥是调度器的性质，在 HTTP 层再写一遍只会产生假冲突。watcher 如今无条件起
/// （ADR-058 D8），手动触发的意义是「别等下一个 30s 轮询，现在就扫一遍」。
pub async fn update_execute(
    State(state): State<AppState>,
    body: Option<Json<ExecuteReq>>,
) -> Result<impl IntoResponse, ApiError> {
    let req = body.map(|b| b.0).unwrap_or_default();
    check_room_init_gate(req.allow_degraded_rooms)?;
    let identity = resolve_identity(&state, &req.base)?;
    if aios_database::options::data_face().is_read_through() {
        aios_database::data_interface::batch_scheduler::BatchScheduler::global().arm_auto_work();
        let attributes = state.element_attributes.clone();
        tokio::spawn(async move {
            aios_database::data_interface::startup_reconcile::reconcile_model_coverage_at_startup().await;
            if let Err(error) = attributes.refresh_cached().await {
                log::warn!("manual read-through cache refresh degraded: {error:#}");
            }
        });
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
        ));
    }
    let mut receipt = state
        .mgr
        .enqueue_manual_update(
            &identity.project,
            Some(&identity.mdb),
            req.dbnums.as_deref(),
        )
        .await;
    // `/update/execute` is an explicit operator trigger, not a passive startup
    // rescan.  Even when every selected dbnum is already at its watermark, the
    // request must release durable model/room backlog for this process.  Without
    // this arm an `AIOS_STARTUP_AUTORUN=0` canary returns `up_to_date` forever
    // while its pre-existing room work remains stranded.
    aios_database::data_interface::batch_scheduler::BatchScheduler::global().arm_auto_work();
    // 人工执行是通用的「再试一次」（2026-11-12）：数据已是最新、模型侧却停着 / 退避着的库，上面那次扫描已经
    // 清了它们的失败账与失败根的退避（回执 `model_retry_released`）；这里把它们的模型补算这就重排，并把
    // 「排上了没有、没排是为什么」写回回执。没有这种库时什么都不做。在这里等它：只读一次 MDB 成员与注册表，
    // 比上面那次扫描轻，而「我点了执行它动没动」必须回执自己说得出。
    aios_database::data_interface::manual_update::requeue_released_model_catch_up(&mut receipt).await;
    // 摄入形态下目录库不进数据批次（ADR-058 D1），上面那次扫描对「目录换了版」一声不响；
    // 显式执行是人在说「现在就核」，目录版本核对随之另起任务跑一次（H1 (b)），与读透分支的
    // `reconcile_model_coverage_at_startup` 对称。不在这里等它：反查要开 MDB 的每个设计库。
    tokio::spawn(async {
        aios_database::data_interface::model_coverage::reconcile_catalogue_versions_now("update-execute")
            .await;
    });
    receipt.warnings.push(
        "目录版本核对已随本次执行另起任务（目录库不进数据批次，前移只触发模型面重算引用它的根）：\
         结果见 /health.catalogue_reconcile"
            .to_string(),
    );
    // GitHub #73：生成器身份核对与目录核对对称——显式执行时也核一次「这个库的几何是哪一版生成器算的」，
    // 库级落款与本进程不一致的库整库排 ModelOnly 起点 0。不在这里等它：要读登记表与水位行。
    tokio::spawn(async {
        aios_database::data_interface::generator_reconcile::reconcile_generator_now("update-execute").await;
    });
    receipt.warnings.push(
        "生成器身份核对已随本次执行另起任务（库级生成器落款与本进程不一致的库整库重排）：\
         结果见 /health.generator_reconcile"
            .to_string(),
    );
    receipt.project.clone_from(&identity.project);
    receipt.mdb.clone_from(&identity.mdb);
    receipt.namespace.clone_from(&identity.namespace);
    serde_json::to_value(&receipt)
        .map(|value| (StatusCode::ACCEPTED, Json(value)))
        .map_err(|e| ApiError::from_domain(e.into()))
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
    /// 缺省 = 从最新的起。翻到注册表里没有的，就翻落盘归档（`task_history_log`）。
    #[serde(default)]
    pub before: Option<String>,
}

/// `/tasks` 的一页：注册表里的（含未收口的）⊕ 落盘归档里注册表已经没有的，按 `created_at` 倒序，
/// 至多 `limit` 条；第二格是「后面还有」——两边各多要一条，合并后超出 `limit` 就是还有。
/// 归档行是收口那一刻的注册表行原样，形状与注册表行一致，客户端不必分辨。
pub(crate) fn tasks_page(
    registry: &aios_database::data_interface::task_registry::TaskRegistry,
    state: Option<&str>,
    kind: Option<&str>,
    before: Option<&str>,
    limit: usize,
) -> (Vec<serde_json::Value>, bool) {
    let want = limit.saturating_add(1);
    let live = registry.list_before(state, kind, before, want);
    let live_ids = registry.task_ids();
    let archived = aios_database::data_interface::task_history_log::TaskHistory::global()
        .page(&live_ids, state, kind, before, want);
    let mut rows: Vec<(String, serde_json::Value)> = live
        .iter()
        .filter_map(|entry| {
            serde_json::to_value(entry)
                .ok()
                .map(|value| (entry.created_at.clone(), value))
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
) -> Json<serde_json::Value> {
    // `model_drain` 每页保留 10 个根样本时，200 条任务会超过 256 KiB；
    // 160 条保留足够查询窗口，同时守住单响应体积契约。默认 50 不变。
    let limit = query.limit.unwrap_or(50).min(160);
    let (tasks, has_more) = tasks_page(
        &state.tasks,
        query.state.as_deref(),
        query.kind.as_deref(),
        query.before.as_deref(),
        limit,
    );
    Json(json!({ "tasks": tasks, "has_more": has_more }))
}

/// GET /api/v1/tasks/{id}
///
/// 注册表里没有（重启前收口的、或已被容量剔掉的）就翻落盘归档：列表里列得出的行，详情也要答得出。
pub async fn task_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if let Some(entry) = state.tasks.get(&id) {
        return serde_json::to_value(&entry)
            .map(Json)
            .map_err(|e| ApiError::from_domain(e.into()));
    }
    aios_database::data_interface::task_history_log::TaskHistory::global()
        .get(&id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("task_id 不存在: {id}")))
}

#[derive(Debug, Default, Deserialize)]
pub struct TaskChangesQuery {
    #[serde(default)]
    pub cursor: Option<usize>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// GET /api/v1/tasks/{id}/changes（计划 2026-10-24 W3）
///
/// 一批的元素级变化清单，`cursor` / `limit` 分页（`limit` 夹 1..=1000，缺省 200）。任务不存在 404；任务在、清单没有
/// （非数据批次 / 老版本收口的 / 崩溃回放 / 日志已清）也 404，文案分开。
pub async fn task_changes(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<TaskChangesQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let created_at = match state.tasks.get(&id) {
        Some(entry) => entry.created_at,
        None => aios_database::data_interface::task_history_log::TaskHistory::global()
            .get(&id)
            .and_then(|row| {
                row.get("created_at")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .ok_or_else(|| ApiError::not_found(format!("task_id 不存在: {id}")))?,
    };
    let changes = aios_database::data_interface::task_change_list::ChangeStore::global()
        .get(&id, &created_at)
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "任务 {id} 没有元素级变化清单（不是数据批次 / 老版本收口 / 崩溃回放的窗口 / logs 里当天的 task-changes 已清）"
            ))
        })?;
    let limit = query.limit.unwrap_or(200).clamp(1, 1000);
    let cursor = query.cursor.unwrap_or(0).min(changes.items.len());
    let items: Vec<&aios_database::data_interface::task_change_list::ElementChange> =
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

