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
        aios_database::room::rules::RoomRuleError::Unsupported(msg) => {
            ApiError::coded(StatusCode::CONFLICT, "unsupported", msg)
        }
        aios_database::room::rules::RoomRuleError::BadRequest(msg) => ApiError::bad_request(msg),
        aios_database::room::rules::RoomRuleError::Internal(msg) => {
            ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", msg)
        }
    }
}

pub(crate) fn current_room_rule_response() -> Result<Value, ApiError> {
    let snapshot = aios_database::room::rules::current_room_rule().map_err(map_rule_error)?;
    serde_json::to_value(snapshot)
        .map_err(|e| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))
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
    let value = serde_json::to_value(snapshot).map_err(|e| {
        ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string())
    })?;
    Ok(Json(value))
}

/// POST /api/v1/rooms/rule/preview — 只读预览房间筛选与房间号提取结果：不写库、不改现行规则。
pub async fn rooms_rule_preview(
    State(_state): State<AppState>,
    Json(req): Json<RoomRulePreviewRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let preview = aios_database::room::rules::preview_room_rule(req)
        .await
        .map_err(map_rule_error)?;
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
    let conflict = |error: anyhow::Error| ApiError::coded(StatusCode::CONFLICT, "updating", format!("{error:#}"));
    let body = match req.dbnum {
        Some(dbnum) => {
            let roots = aios_database::room::audit_ledger::submit_dbnum(dbnum).await.map_err(conflict)?;
            json!({ "status": "accepted", "dbnum": dbnum, "dbnums": [dbnum], "roots": roots })
        }
        None => {
            let submitted = aios_database::room::audit_ledger::submit_all().await.map_err(conflict)?;
            let roots: usize = submitted.iter().map(|(_, n)| n).sum();
            let dbnums: Vec<u32> = submitted.iter().map(|(dbnum, _)| *dbnum).collect();
            json!({ "status": "accepted", "dbnum": null, "dbnums": dbnums, "roots": roots })
        }
    };
    Ok((StatusCode::ACCEPTED, Json(body)))
}

/// POST /api/v1/rooms/rebuild — 「重新初始化房间模型」（Spec 036）。
pub async fn rooms_rebuild(
    State(state): State<AppState>,
    _body: axum::body::Bytes,
) -> Result<impl IntoResponse, ApiError> {
    aios_database::runtime_exec::room_rebuild::start_rooms_rebuild(state.increment.clone()).map_err(|err| {
        match err {
            aios_database::runtime_exec::room_rebuild::RebuildStartError::Unsupported(msg) => {
                ApiError::coded(StatusCode::CONFLICT, "unsupported", msg)
            }
            aios_database::runtime_exec::room_rebuild::RebuildStartError::Updating(msg) => {
                ApiError::coded(StatusCode::CONFLICT, "updating", msg)
            }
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
