use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde_json::{Value, json};

use crate::{ApiError, AppState};

pub type RoomRuleUpdateRequest = aios_database::room::rules::RoomRuleUpdate;
pub type RoomRulePreviewRequest = aios_database::room::rules::RoomRulePreviewInput;

pub(crate) fn require_room_resident_ready() -> Result<(), ApiError> {
    aios_database::room::gate::require_room_resident_ready()
        .map_err(|message| ApiError::coded(StatusCode::CONFLICT, "updating", message))
}

pub(crate) fn require_no_room_reinit_in_progress() -> Result<(), ApiError> {
    aios_database::room::gate::require_no_room_reinit_in_progress()
        .map_err(|message| ApiError::coded(StatusCode::CONFLICT, "updating", message))
}

fn map_rule_error(err: aios_database::room::rules::RoomRuleError) -> ApiError {
    match err {
        aios_database::room::rules::RoomRuleError::Unsupported(msg) => ApiError::coded(StatusCode::CONFLICT, "unsupported", msg),
        aios_database::room::rules::RoomRuleError::BadRequest(msg) => ApiError::bad_request(msg),
        aios_database::room::rules::RoomRuleError::Internal(msg) => {
            ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", msg)
        }
    }
}

pub(crate) fn current_room_rule_response() -> Result<Value, ApiError> {
    let snapshot = aios_database::room::rules::current_room_rule().map_err(map_rule_error)?;
    serde_json::to_value(snapshot).map_err(|e| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))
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
    let snapshot = aios_database::room::rules::update_room_rule(req).map_err(map_rule_error)?;
    let value =
        serde_json::to_value(snapshot).map_err(|e| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?;
    Ok(Json(value))
}

/// POST /api/v1/rooms/rule/preview — 只读预览房间筛选与房间号提取结果：不写库、不改现行规则。
pub async fn rooms_rule_preview(
    State(_state): State<AppState>,
    Json(req): Json<RoomRulePreviewRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let preview = aios_database::room::rules::preview_room_rule(req).await.map_err(map_rule_error)?;
    Ok(Json(preview))
}

/// GET /api/v1/rooms/audit — 房间计算复核账（`room_audit` 开关）：按库的计数与问题行。开关关着时 `state = disabled`。
pub async fn rooms_audit_get(State(_state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(aios_database::room::audit_ledger::snapshot()))
}

#[derive(Debug, serde::Deserialize)]
pub struct RoomsAuditRunRequest {
    /// 不给就复核全部含房间的库。
    #[serde(default)]
    pub dbnum: Option<u32>,
}

/// POST /api/v1/rooms/audit/run — 手动复核已算完的房间归属：`{dbnum}` 复核一个库，不给 `dbnum` 复核全部含房间的库。
/// 不受 `room_audit` 开关限制（开关只管生成过程中的自动复核），202 立即返回。
pub async fn rooms_audit_run(
    State(_state): State<AppState>,
    Json(req): Json<RoomsAuditRunRequest>,
) -> Result<impl IntoResponse, ApiError> {
    use aios_database::room::audit_ledger::{QueueFull, start, submit_all};
    let reject = |error: anyhow::Error| {
        if error.is::<QueueFull>() {
            ApiError::coded(StatusCode::TOO_MANY_REQUESTS, "queue_full", error.to_string())
        } else {
            ApiError::coded(StatusCode::CONFLICT, "updating", format!("{error:#}"))
        }
    };
    let body = match req.dbnum {
        Some(dbnum) => {
            let ticket = start(dbnum).await.map_err(reject)?;
            json!({ "status": "accepted", "dbnum": dbnum, "dbnums": [dbnum], "roots": ticket.roots, "run_id": ticket.run_id })
        }
        None => {
            let submitted = submit_all().await.map_err(reject)?;
            let roots: usize = submitted.accepted.iter().map(|ticket| ticket.roots).sum();
            let dbnums: Vec<u32> = submitted.accepted.iter().map(|ticket| ticket.dbnum).collect();
            let status = if submitted.rejected.is_empty() { "accepted" } else { "partial" };
            json!({ "status": status, "dbnum": null, "dbnums": dbnums, "roots": roots,
                "accepted": submitted.accepted, "rejected": submitted.rejected })
        }
    };
    Ok((StatusCode::ACCEPTED, Json(body)))
}

use aios_database::room::audit_ledger::runs;
use axum::extract::{Path as AuditPath, Query as AuditQuery};

#[derive(serde::Deserialize)]
pub struct AuditPage {
    offset: Option<usize>,
    limit: Option<usize>,
}

async fn read_audit(f: impl FnOnce() -> anyhow::Result<Value> + Send + 'static) -> Result<Json<Value>, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "audit_read", "复核报告读取异常"))?
        .map(Json)
        .map_err(|_| ApiError::coded(StatusCode::NOT_FOUND, "audit_missing", "复核报告不存在或无法读取"))
}
pub async fn audit_history() -> Result<Json<Value>, ApiError> {
    read_audit(runs::history).await
}
pub async fn audit_detail(AuditPath(id): AuditPath<String>) -> Result<Json<Value>, ApiError> {
    read_audit(move || runs::detail(&id)).await
}
pub async fn audit_findings(
    AuditPath(id): AuditPath<String>,
    AuditQuery(page): AuditQuery<AuditPage>,
) -> Result<Json<Value>, ApiError> {
    read_audit(move || runs::findings(&id, page.offset.unwrap_or(0), page.limit.unwrap_or(100))).await
}
pub async fn audit_cancel(AuditPath(id): AuditPath<String>) -> Result<Json<Value>, ApiError> {
    runs::cancel(&id)
        .map(Json)
        .map_err(|e| ApiError::coded(StatusCode::CONFLICT, "audit_inactive", e.to_string()))
}

/// POST /api/v1/rooms/rebuild — 「重新初始化房间模型」（Spec 036）。
pub async fn rooms_rebuild(State(state): State<AppState>, _body: axum::body::Bytes) -> Result<impl IntoResponse, ApiError> {
    aios_database::runtime_exec::room_rebuild::start_rooms_rebuild(state.increment.clone()).map_err(|err| match err {
        aios_database::runtime_exec::room_rebuild::RebuildStartError::Unsupported(msg) => {
            ApiError::coded(StatusCode::CONFLICT, "unsupported", msg)
        }
        aios_database::runtime_exec::room_rebuild::RebuildStartError::Updating(msg) => {
            ApiError::coded(StatusCode::CONFLICT, "updating", msg)
        }
    })?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "status": "accepted",
            "phase": "clear",
            "progress_in": "/api/v1/health -> room_build.resident",
        })),
    ))
}

pub async fn audit_repair_plan(AuditPath(id): AuditPath<String>) -> Result<Json<Value>, ApiError> {
    read_audit(move || runs::repair_plan(&id)).await
}
pub async fn audit_diff(AuditPath(id): AuditPath<String>) -> Result<Json<Value>, ApiError> {
    read_audit(move || runs::diff(&id)).await
}

#[derive(serde::Deserialize)]
pub struct ConfirmRepair {
    dbnum: u32,
    confirm_run: String,
}

pub async fn audit_repair(AuditPath(id): AuditPath<String>, Json(body): Json<ConfirmRepair>) -> Result<impl IntoResponse, ApiError> {
    if body.confirm_run != id {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "confirmation_required",
            "复核任务编号不匹配",
        ));
    }
    let value = runs::repair(id, body.dbnum)
        .await
        .map_err(|e| ApiError::coded(StatusCode::CONFLICT, "repair_rejected", e.to_string()))?;
    Ok((StatusCode::ACCEPTED, Json(value)))
}
