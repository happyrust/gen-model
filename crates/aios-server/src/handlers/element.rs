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

#[derive(Debug, Default, Deserialize)]
pub struct ProjectReq {
    #[serde(default)]
    pub project: Option<String>,
    /// 本期执行范围照哪个 MDB 解。缺省回落到服务端配置里的 `mdb_name`。
    ///
    /// 范围既然由 MDB 定，发起方就该说清自己开的是哪个 MDB：服务端与客户端
    /// 各有一份 `DbOption.toml`，都写 `mdb_name = "ALL"` 纯属巧合，改一边不改
    /// 另一边，界面显示的范围与真跑的范围会静默错开。
    #[serde(default)]
    pub mdb: Option<String>,
    #[serde(default)]
    pub namespace: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct QueryReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub tool: String,
    #[serde(default = "empty_arguments")]
    pub arguments: Value,
}

#[derive(Debug, Deserialize)]
pub struct ElementAttributesReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub refno: String,
}

#[derive(Debug, Deserialize)]
pub struct ElementEnsureReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub refno: String,
    #[serde(default = "default_ensure_depth")]
    pub depth: usize,
}

pub(crate) fn default_ensure_depth() -> usize {
    1
}

/// POST /api/v1/element/attributes — complete e3d-io attributes.  Rendering is
/// blocking file work; the compatibility backup is merely queued by the service.
pub async fn element_attributes(
    State(state): State<AppState>,
    Json(req): Json<ElementAttributesReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let refno = RefU64::from_str(&req.refno)
        .map_err(|_| ApiError::bad_request(format!("refno 格式非法（应为 a/b）: {}", req.refno)))?;
    let service = state
        .element_attributes
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let response = tokio::task::spawn_blocking(move || service.read(refno))
        .await
        .map_err(|error| ApiError::from_domain(anyhow::anyhow!("attribute task failed: {error}")))?
        .map_err(ApiError::from_domain)?;
    serde_json::to_value(response)
        .map(Json)
        .map_err(|error| ApiError::from_domain(error.into()))
}

/// POST /api/v1/element/ensure — explicit synchronous compatibility backup.
pub async fn element_ensure(
    State(state): State<AppState>,
    Json(req): Json<ElementEnsureReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &req.identity)?;
    let refno = RefU64::from_str(&req.refno)
        .map_err(|_| ApiError::bad_request(format!("refno 格式非法（应为 a/b）: {}", req.refno)))?;
    let service = state
        .element_attributes
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let response = service.ensure(refno, req.depth).await.map_err(|error| {
        let message = format!("{error:#}");
        if message.contains("DATA_FACE_INGEST_OWNS_CACHE") {
            ApiError::coded(StatusCode::CONFLICT, "DATA_FACE_INGEST_OWNS_CACHE", message)
        } else if message.contains("CATALOGUE_NOT_PERSISTED") {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "CATALOGUE_NOT_PERSISTED",
                message,
            )
        } else if message.contains("ENSURE_SCOPE_TOO_LARGE") {
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "ENSURE_SCOPE_TOO_LARGE",
                message,
            )
        } else {
            ApiError::from_domain(error)
        }
    })?;
    serde_json::to_value(response)
        .map(Json)
        .map_err(|error| ApiError::from_domain(error.into()))
}

/// `GET /api/v1/element/rooms?refno=…` 的 query 串：身份三格 + `refno`。
#[derive(Debug, Default, Deserialize)]
pub struct ElementRoomsReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub refno: Option<String>,
}


/// GET /api/v1/element/rooms — 一个构件的全部房间归属（契约见 `web-service-api.md` §4.13.8）。
///
/// 客户端（plant-ui）此前自己拼 `room_relate` 图查询，那套写法要求构件在库里有 `pe` 记录、
/// 子层有 `pe_owner` 边；平表化库里这两张表空或不全时它恒返回空，于是同一个构件后端答得出
/// R512、界面显示「无房间归属」。归属口径本来就该由服务端一处定义，这条接口把它收回来。
///
/// 房间体制没就绪、房间模型正在更新都不是错误：照样 200，由答复里的 `status` / `settled` 说清。只有请求不对
/// （400）、构件不存在（404）、构件是 WORL / SITE / ZONE 这类层级容器（422 `container`）、读出来的行解析不了
/// 或读库出错（500）走错误包封。
pub async fn element_rooms(
    State(state): State<AppState>,
    Query(request): Query<ElementRoomsReq>,
) -> Result<Json<crate::room_membership_api::ElementRoomsReply>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let raw = request
        .refno
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("缺少 refno"))?;
    let refno = RefnoEnum::from(RefU64::from_str(raw).map_err(|_| {
        ApiError::bad_request(format!(
            "refno 格式非法（应为 a/b，如 24381/100677）: {raw}"
        ))
    })?);
    let tree = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    crate::room_membership_api::element_rooms(
        refno,
        tree,
        aios_database::options::data_face().is_read_through(),
    )
    .await
    .map(Json)
    .map_err(|error| {
        if error.is::<crate::room_membership_api::ContainerScope>() {
            ApiError::container(format!("{error:#}"))
        } else {
            ApiError::from_domain(error)
        }
    })
}

pub(crate) fn empty_arguments() -> Value {
    json!({})
}

pub(crate) fn resolve_identity<'a>(
    state: &'a AppState,
    requested: &ProjectReq,
) -> Result<&'a ServiceIdentity, ApiError> {
    state.identity.validate(
        requested.project.as_deref(),
        requested.mdb.as_deref(),
        requested.namespace.as_deref(),
    )?;
    Ok(&state.identity)
}

