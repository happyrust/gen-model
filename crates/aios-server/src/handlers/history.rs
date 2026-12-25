use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, AppState};
use super::*;

#[derive(Clone)]
pub(crate) struct HistoryReadState {
    pub identity: crate::ServiceIdentity,
    pub element_attributes: aios_database::e3d_direct::element_attributes::ElementAttributeProvider,
}

impl axum::extract::FromRef<AppState> for HistoryReadState {
    fn from_ref(s: &AppState) -> Self {
        Self { identity: s.identity.clone(), element_attributes: s.element_attributes.clone() }
    }
}

impl axum::extract::FromRef<HistoryReadState> for crate::ServiceIdentity {
    fn from_ref(s: &HistoryReadState) -> Self { s.identity.clone() }
}

impl HistoryReadState {
    fn validate(&self, req: &ProjectReq) -> Result<(), ApiError> {
        self.identity.validate(req.project.as_deref(), req.mdb.as_deref(), req.namespace.as_deref())
    }
}

#[derive(Debug, Deserialize)]
pub struct HistoricalGenerateReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    pub refno: String,
    #[serde(default)]
    pub sesno: Option<u32>,
    #[serde(default)]
    pub time: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct HistoricalQueryReq {
    pub snapshot_key: String,
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
}

pub(crate) fn historical_error(error: aios_database::history::historical_model::HistoricalModelError) -> ApiError {
    let status = match error.code {
        "INVALID_SELECTOR" | "INVALID_REFNO" => StatusCode::BAD_REQUEST,
        "SESSION_NOT_FOUND" | "REFNO_NOT_FOUND_AT_SESSION" | "SNAPSHOT_NOT_FOUND" => {
            StatusCode::NOT_FOUND
        }
        "TIME_BEFORE_OLDEST_SESSION" | "REFNO_OUTSIDE_SNAPSHOT" => StatusCode::UNPROCESSABLE_ENTITY,
        "GENERATION_LIMIT_EXCEEDED" => StatusCode::PAYLOAD_TOO_LARGE,
        "GENERATION_CANCELLED" => StatusCode::REQUEST_TIMEOUT,
        "SESSION_TIME_UNAVAILABLE" | "SOURCE_NOT_FOUND" | "SOURCE_CHANGED" => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError::coded(status, error.code, error.message)
}

/// POST /api/v1/model/history/generate — rebuild one source session into kv-mem.
pub async fn model_history_generate(
    State(state): State<AppState>,
    Json(req): Json<HistoricalGenerateReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    resolve_identity(&state, &req.identity)?;
    let refno = aios_database::model::service::parse_refno(&req.refno)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let selector =
        aios_database::history::historical_model::parse_selector(req.sesno, req.time.as_deref())
            .map_err(historical_error)?;
    let task_id = aios_database::store_ops::task_registry::TaskRegistry::new_task_id("model-history");
    state.tasks.insert_running_model_history(
        &task_id,
        &state.identity.project,
        req.dbnum,
        json!({"refno": req.refno, "sesno": req.sesno, "time": req.time}),
    );
    let registry = state.tasks;
    let worker_id = task_id.clone();
    tokio::spawn(async move {
        let request = aios_database::history::historical_model::HistoricalModelRequest {
            dbnum: req.dbnum,
            refno,
            selector,
            failure_policy: aios_database::store_ops::geom_error::GeometryFailurePolicy::Required,
        };
        let result = tokio::time::timeout(
            Duration::from_secs(300),
            aios_database::history::historical_model::generate_historical(request),
        )
        .await;
        match result {
            Ok(Ok(report)) => {
                registry.set_units_done(&worker_id, 1);
                registry.finish(
                    &worker_id,
                    aios_database::store_ops::task_registry::TaskState::Succeeded,
                    serde_json::to_value(report).unwrap_or_else(|error| json!({"error": error.to_string()})),
                );
            }
            Ok(Err(error)) => registry.finish(
                &worker_id,
                aios_database::store_ops::task_registry::TaskState::Failed,
                json!({"code": error.code, "message": error.message}),
            ),
            Err(_) => registry.finish(
                &worker_id,
                aios_database::store_ops::task_registry::TaskState::Failed,
                json!({"code": "GENERATION_CANCELLED", "message": "historical generation exceeded 300 seconds"}),
            ),
        }
    });
    Ok((StatusCode::ACCEPTED, Json(json!({"task_id": task_id}))))
}

/// `GET /api/v1/model/versions` 的查询串：与 `/tree/*` 同一套请求身份 + `dbnum` + `refno`（`a/b` 或 `a_b`）。
#[derive(Debug, Deserialize)]
pub struct ModelVersionsReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    pub refno: String,
    /// 只列链序在它之后的会话（翻页游标）；不在链上是 404 `SESSION_NOT_FOUND`。
    #[serde(default)]
    pub since_sesno: Option<u32>,
    /// 缺省 500、上限 5000；尾部截断回 `truncated: true`。
    #[serde(default)]
    pub limit: Option<usize>,
}

pub(crate) fn unit_versions_error(
    error: aios_database::history::unit_versions::UnitVersionsError,
) -> ApiError {
    let status = match error.code {
        "INVALID_REFNO" | "INVALID_VERSION_PAIR" | "INVALID_PAGE" => StatusCode::BAD_REQUEST,
        "REFNO_NOT_FOUND" | "SESSION_NOT_FOUND" => StatusCode::NOT_FOUND,
        "NOT_A_DELIVERY_UNIT_ROOT" | "HISTORY_INCOMPLETE" => StatusCode::UNPROCESSABLE_ENTITY,
        "COMPUTATION_TIMEOUT" => StatusCode::GATEWAY_TIMEOUT,
        "SOURCE_NOT_FOUND" | "SESSION_TIME_UNAVAILABLE" | "SOURCE_CHANGED" => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let api = ApiError::coded(status, error.code, error.message);
    match error.detail {
        Some(detail) => api.with_detail(detail),
        None => api,
    }
}

/// GET /api/v1/model/versions — 某最小交付单元的模型版本表（ADR-081）。
/// 从 dabacon 会话链按需算（e3d-io 索引差分 × 单元子树归属 × 元素级模型影响），普通服务使用进程内缓存，显式启用历史目录后可按请求持久化结果。
/// 五态 `impact_kind` 沿用 legacy 词表。单元根合法性由服务端按项目 `delivery_unit_types` 判，
/// 前端不再持类型清单。整条链冷算是重 I/O，放 `spawn_blocking`。
pub(crate) async fn model_versions(
    State(state): State<HistoryReadState>,
    Query(req): Query<ModelVersionsReq>,
) -> Result<Json<aios_database::history::unit_versions::UnitVersionsReport>, ApiError> {
    state.validate(&req.identity)?;
    let refno = aios_database::model::service::parse_refno(&req.refno).map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!("{error:#}"),
        )
    })?;
    let dbnum = req.dbnum;
    let since_sesno = req.since_sesno;
    let limit = req.limit;
    let report = tokio::task::spawn_blocking(move || {
        aios_database::history::unit_versions::unit_versions(dbnum, refno, since_sesno, limit)
    })
    .await
    .map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("版本表计算线程异常退出: {error}"),
        )
    })?
    .map_err(unit_versions_error)?;
    Ok(Json(report))
}

/// GET /api/v1/element/versions — 某个**构件**的模型版本表。
/// 与上面那条的分工：`model/versions` 折整棵单元子树，这条只认 `refno == 目标` 那一条变化，
/// 任意 refno 都受理——非交付单元根在这里不是错误，那正是它存在的理由。同样是重 I/O，放 `spawn_blocking`。
pub(crate) async fn element_versions(
    State(state): State<HistoryReadState>,
    Query(req): Query<ModelVersionsReq>,
) -> Result<Json<aios_database::history::element_versions::ElementVersionsReport>, ApiError> {
    state.validate(&req.identity)?;
    let refno = aios_database::model::service::parse_refno(&req.refno).map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!("{error:#}"),
        )
    })?;
    let dbnum = req.dbnum;
    let since_sesno = req.since_sesno;
    let limit = req.limit;
    let report = tokio::task::spawn_blocking(move || {
        aios_database::history::element_versions::element_versions(dbnum, refno, since_sesno, limit)
    })
    .await
    .map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("构件版本表计算线程异常退出: {error}"),
        )
    })?
    .map_err(unit_versions_error)?;
    Ok(Json(report))
}

/// GET /api/v1/element/attribute-history — 某个**节点**的属性变化时间线（plant3d-web ADR 0066）。
/// 与 `element/versions` 的分工：那张表只说「这一版它变没变」（两列五态）；这条说「谁在哪一版改了什么」——
/// 同一个渲染器出字）。任意 refno 都受理。重 I/O，放 `spawn_blocking`。
pub(crate) async fn element_attribute_history(
    State(state): State<HistoryReadState>,
    Query(req): Query<ModelVersionsReq>,
) -> Result<Json<aios_database::history::attribute_history::AttributeHistoryReport>, ApiError> {
    state.validate(&req.identity)?;
    let refno = aios_database::model::service::parse_refno(&req.refno).map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!("{error:#}"),
        )
    })?;
    let attributes = state
        .element_attributes
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let dbnum = req.dbnum;
    let since_sesno = req.since_sesno;
    let limit = req.limit;
    let report = tokio::task::spawn_blocking(move || {
        aios_database::history::attribute_history::attribute_history(
            dbnum,
            refno,
            since_sesno,
            limit,
            &attributes,
        )
    })
    .await
    .map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("属性时间线计算线程异常退出: {error}"),
        )
    })?
    .map_err(unit_versions_error)?;
    Ok(Json(report))
}

/// `GET /api/v1/element/attribute-diff` 的查询串：节点 + 两个会话。
#[derive(Debug, Deserialize)]
pub struct ElementAttributeDiffReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    /// `a/b` / `a_b`，任意节点
    pub refno: String,
    /// 较早的一版（链序在 `b` 之前，否则 400 `INVALID_VERSION_PAIR`）
    pub a: u32,
    /// 较新的一版
    pub b: u32,
    pub manifest_revision: Option<String>,
}

/// GET /api/v1/element/attribute-diff — 节点 A 与 B 两版之间的属性净差（plant3d-web ADR 0066 第四条）。
/// 两个会话各钉一个 `DbSet`，属性面板同一个渲染器两端各出一次字，字不同就是变了；成员增删 / 重排与 owner 改挂另列，
/// A 侧不存在 → `created`，B 侧不存在 → `deleted`，两端都不存在 404。两个会话集 + 两次渲染，放 `spawn_blocking`。
pub(crate) async fn element_attribute_diff(
    State(state): State<HistoryReadState>,
    Query(req): Query<ElementAttributeDiffReq>,
) -> Result<Json<aios_database::history::attribute_diff::AttributeDiffReport>, ApiError> {
    state.validate(&req.identity)?;
    let refno = aios_database::model::service::parse_refno(&req.refno).map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!("{error:#}"),
        )
    })?;
    let attributes = state
        .element_attributes
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let ElementAttributeDiffReq { dbnum, a, b, .. } = req;
    let report = tokio::task::spawn_blocking(move || {
        aios_database::history::attribute_diff::attribute_diff_at_revision(
            dbnum, refno, a, b, &attributes, req.manifest_revision.as_deref(),
        )
    })
    .await
    .map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("属性净差计算线程异常退出: {error}"),
        )
    })?
    .map_err(unit_versions_error)?;
    Ok(Json(report))
}

/// `GET /api/v1/node/diff-summary` 的查询串：节点 + 两个会话 + 对比范围。
#[derive(Debug, Deserialize)]
pub struct NodeDiffSummaryReq {
    /// Include visible attribute changes outside the model extractor.
    #[serde(default)]
    pub include_attributes: bool,
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    pub refno: String,
    /// 较早的一版（链序在 `b` 之前，否则 400 `INVALID_VERSION_PAIR`）
    pub a: u32,
    /// 较新的一版
    pub b: u32,
    /// `self` / `subtree`，缺省 `subtree`
    #[serde(default)]
    pub scope: aios_database::history::node_diff_summary::DiffScope,
}

/// GET /api/v1/node/diff-summary — 节点在 A→B 之间的差异摘要（plant3d-web ADR 0066）。
/// 不生成几何：一次索引差分 + 逐候选按生成路同一把尺子判新增 / 删除 / 修改 / noop，按最小交付单元分组，
/// `history/generate`，未变的一份都不算。重 I/O，放 `spawn_blocking`。
pub(crate) async fn node_diff_summary(
    State(state): State<HistoryReadState>,
    Query(req): Query<NodeDiffSummaryReq>,
) -> Result<Json<aios_database::history::node_diff_summary::DiffSummaryReport>, ApiError> {
    state.validate(&req.identity)?;
    let refno = aios_database::model::service::parse_refno(&req.refno).map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!("{error:#}"),
        )
    })?;
    let attributes = if req.include_attributes {
        Some(state.element_attributes.get().await.map_err(ApiError::from_domain)?)
    } else {
        None
    };
    let NodeDiffSummaryReq {
        dbnum, a, b, scope, ..
    } = req;
    let report = tokio::task::spawn_blocking(move || {
        aios_database::history::node_diff_summary::node_diff_summary_with_attributes(
            dbnum, refno, a, b, scope, attributes.as_deref(),
        )
    })
    .await
    .map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("差异摘要计算线程异常退出: {error}"),
        )
    })?
    .map_err(unit_versions_error)?;
    Ok(Json(report))
}

#[derive(Debug, Deserialize)]
pub struct HistoryLevelReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    pub refno: String,
    pub sesno: Option<u32>,
    pub revision: Option<String>,
    pub parent_refno: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

/// A pinned root and one level of children. Does not wait for the diff or the attribute renderer.
pub(crate) async fn node_history_level(
    State(state): State<HistoryReadState>,
    Query(req): Query<HistoryLevelReq>,
) -> Result<Json<aios_database::history::history_level::Level>, ApiError> {
    state.validate(&req.identity)?;
    let parse = |value: &str| aios_database::model::service::parse_refno(value)
        .map_err(|e| ApiError::coded(StatusCode::BAD_REQUEST, "INVALID_REFNO", format!("{e:#}")));
    let root = parse(&req.refno)?;
    let parent = req.parent_refno.as_deref().map(parse).transpose()?;
    let level = tokio::task::spawn_blocking(move || {
        use aios_database::history::history_level::{history_level, initial_level};
        let limit = req.limit.unwrap_or(256);
        match req.sesno {
            Some(sesno) => history_level(req.dbnum, root, sesno, req.revision.as_deref(), parent,
                req.offset.unwrap_or_default(), limit),
            None if parent.is_none() && req.offset.unwrap_or_default() == 0 && req.revision.is_none() =>
                initial_level(req.dbnum, root, limit),
            None => Err(aios_database::history::unit_versions::UnitVersionsError::new(
                "INVALID_PAGE", "历史子级续页必须指定保存")),
        }
    }).await.map_err(|e| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?
      .map_err(unit_versions_error)?;
    Ok(Json(level))
}

#[derive(Debug, Deserialize)]
pub struct HistoryTreeReq {
    #[serde(default)]
    pub scope: aios_database::history::node_diff_summary::DiffScope,
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    pub refno: String,
    pub sesno: u32,
    pub revision: String,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub parent_refno: Option<String>,
}

pub(crate) async fn node_history_tree(
    State(state): State<HistoryReadState>,
    Query(req): Query<HistoryTreeReq>,
) -> Result<Json<aios_database::history::history_tree::HistoryTree>, ApiError> {
    state.validate(&req.identity)?;
    let root = aios_database::model::service::parse_refno(&req.refno)
        .map_err(|e| ApiError::coded(StatusCode::BAD_REQUEST, "INVALID_REFNO", format!("{e:#}")))?;
    let attributes = state.element_attributes.get().await.map_err(ApiError::from_domain)?;
    let tree = tokio::task::spawn_blocking(move || {
        use aios_database::history::history_tree::{history_tree_in_scope, tree_page_in_scope, PageRequest};
        if req.offset.is_none() && req.limit.is_none() && req.parent_refno.is_none() {
            return history_tree_in_scope(req.dbnum, root, req.sesno, req.revision, &attributes, req.scope);
        }
        tree_page_in_scope(req.dbnum, root, req.sesno, req.revision, &attributes, PageRequest {
            offset:req.offset.unwrap_or_default(),limit:req.limit.unwrap_or(1000),
            parent:req.parent_refno.map(|s| s.replace('/', "_")),
        }, req.scope)
    }).await.map_err(|e| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?
      .map_err(unit_versions_error)?;
    Ok(Json(tree))
}

#[derive(Debug, Deserialize)]
pub struct HistoryManifestReq {
    #[serde(default)]
    pub scope: aios_database::history::node_diff_summary::DiffScope,
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    pub refno: String,
    pub sesno: u32,
    pub revision: Option<String>,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub base_sesno: Option<u32>,
}

/// Resolve the requested scope at this save, independent of the current model store.
pub(crate) async fn node_history_manifest(
    State(state): State<HistoryReadState>,
    Query(req): Query<HistoryManifestReq>,
) -> Result<Json<aios_database::history::history_manifest::Manifest>, ApiError> {
    state.validate(&req.identity)?;
    let root = aios_database::model::service::parse_refno(&req.refno)
        .map_err(|e| ApiError::coded(StatusCode::BAD_REQUEST, "INVALID_REFNO", format!("{e:#}")))?;
    let manifest = tokio::task::spawn_blocking(move || {
        aios_database::history::history_manifest::manifest_in_scope(
            req.dbnum, root, req.sesno, req.revision.as_deref(),
            req.offset.unwrap_or(0), req.limit.unwrap_or(1000), req.base_sesno, req.scope,
        )
    }).await.map_err(|e| ApiError::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", e.to_string()))?
      .map_err(unit_versions_error)?;
    Ok(Json(manifest))
}

/// `GET /api/v1/node/versions` 的查询串：节点 + 对比范围 + 分页。
#[derive(Debug, Deserialize)]
pub struct NodeVersionsReq {
    /// Include visible attribute changes outside the model extractor.
    #[serde(default)]
    pub include_attributes: bool,
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    /// `a/b` / `a_b`，任意节点（构件 / 单元根 / SITE、ZONE 容器）
    pub refno: String,
    /// `self` / `subtree`，缺省 `subtree`
    #[serde(default)]
    pub scope: aios_database::history::node_diff_summary::DiffScope,
    /// 只给链序在它之后的版本；它必须在链上。
    #[serde(default)]
    pub since_sesno: Option<u32>,
    /// 缺省 500、上限 5000；尾部截断回 `truncated: true`。
    #[serde(default)]
    pub limit: Option<usize>,
}

/// GET /api/v1/node/versions — 任意**节点**按对比范围折叠的模型版本表（plant3d-web ADR 0066）。
/// 与前两张表的分工：`model/versions` 只收单元根、折整棵单元子树；`element/versions` 只认构件自己那一条；这条任意节点都
/// 单元」。容器（SITE / ZONE）「所有子节点」下的时间线只有它能列。整条链冷算是重 I/O，放 `spawn_blocking`。
pub(crate) async fn node_versions(
    State(state): State<HistoryReadState>,
    Query(req): Query<NodeVersionsReq>,
) -> Result<Json<aios_database::history::node_versions::NodeVersionsReport>, ApiError> {
    state.validate(&req.identity)?;
    let refno = aios_database::model::service::parse_refno(&req.refno).map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!("{error:#}"),
        )
    })?;
    let attributes = if req.include_attributes {
        Some(state.element_attributes.get().await.map_err(ApiError::from_domain)?)
    } else {
        None
    };
    let NodeVersionsReq {
        dbnum,
        scope,
        since_sesno,
        limit,
        ..
    } = req;
    let report = tokio::task::spawn_blocking(move || {
        aios_database::history::node_versions::node_versions_with_attributes(
            dbnum, refno, scope, since_sesno, limit, attributes.as_deref(),
        )
    })
    .await
    .map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("节点版本表计算线程异常退出: {error}"),
        )
    })?
    .map_err(unit_versions_error)?;
    Ok(Json(report))
}

/// `GET /api/v1/model/history/geometry` 的查询串：请求身份 + 原样收下的四个参数。
/// 全部 `Option<String>`：由 `validate_request` 裁决，避免 axum 反序列化失败时回 axum 自带的 400 体
#[derive(Debug, Default, Deserialize)]
pub struct RealtimeGeometryReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(flatten)]
    pub params: aios_database::history::realtime::RealtimeQueryParams,
    /// Supplied by history-manifest only. Normal unit queries retain their version-table semantics.
    pub manifest_revision: Option<String>,
}

#[cfg(test)]
#[test]
fn manifest_query_and_geometry_query_keep_the_same_revision() {
    use axum::extract::Query;
    let manifest: Query<HistoryManifestReq> = Query::try_from_uri(
        &"/api/v1/node/history-manifest?dbnum=8000&refno=24384%2F22399&sesno=645&base_sesno=643&revision=abc&offset=5&limit=10".parse().unwrap()
    ).unwrap();
    assert_eq!(manifest.base_sesno, Some(643));
    assert_eq!(manifest.offset, Some(5));
    assert_eq!(manifest.revision.as_deref(), Some("abc"));
    let geometry: Query<RealtimeGeometryReq> = Query::try_from_uri(
        &"/api/v1/model/history/geometry?dbnum=8000&unit_refno=24384%2F23257&sesno=645&manifest_revision=abc".parse().unwrap()
    ).unwrap();
    assert_eq!(geometry.manifest_revision,manifest.revision);
    assert_eq!(geometry.params.sesno.as_deref(),Some("645"));
    assert_eq!(geometry.params.unit_refno.as_deref(),Some("24384/23257"));
}

/// `If-None-Match` 的候选值：逗号分隔，逐项去 `W/` 前缀与引号。
pub(crate) fn if_none_match_candidates(value: Option<&str>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    value
        .split(',')
        .map(str::trim)
        .map(|item| item.strip_prefix("W/").unwrap_or(item))
        .map(|item| item.trim_matches('"').trim())
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// GET /api/v1/model/history/geometry — 实时历史几何（spec `model-version-timeline-scrub`）。
/// 只读、同步：请求内由 e3d-model 按会话链算出单元在该会话下的几何，`instances` 与 `tubes`
/// 同一个响应返回；不建任务、不写投影存储、不碰历史快照表（Requirement 6.12）。
/// - 304：`If-None-Match` 命中同一 `geometryKey`，头与 200 相同；
pub async fn model_history_geometry(
    State(identity): State<crate::ServiceIdentity>,
    Query(req): Query<RealtimeGeometryReq>,
    headers: axum::http::HeaderMap,
) -> Result<Response, ApiError> {
    identity.validate(req.identity.project.as_deref(), req.identity.mdb.as_deref(), req.identity.namespace.as_deref())?;
    let if_none_match = if_none_match_candidates(
        headers
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok()),
    );
    let cancel = aios_database::history::cancel::CancelToken::new();
    // future 被丢弃时（连接断开）置位；正常返回时计算已结束，置位无害。
    let _guard = aios_database::history::cancel::CancelOnDrop(cancel.clone());
    let request = aios_database::history::realtime::RealtimeHistoryRequest {
        params: req.params,
        if_none_match,
    };
    let outcome = if let Some(revision) = req.manifest_revision {
        aios_database::history::realtime::query::query_manifest_geometry(request, cancel, revision).await
    } else {
        aios_database::history::realtime::query_realtime(request, cancel).await
    }.map_err(realtime_error)?;
    Ok(realtime_response(outcome))
}

#[derive(Debug, Deserialize)]
pub struct HistoryGeometryBatchReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: u32,
    pub sesno: u32,
    pub manifest_revision: String,
    pub unit_refnos: Vec<String>,
}

pub async fn model_history_geometry_batch(
    State(identity): State<crate::ServiceIdentity>,
    Json(req): Json<HistoryGeometryBatchReq>,
) -> Result<Response, ApiError> {
    use aios_database::history::cancel::{CancelOnDrop, CancelToken};
    use aios_database::history::realtime::query::query_manifest_geometry_batch;

    identity.validate(req.identity.project.as_deref(), req.identity.mdb.as_deref(), req.identity.namespace.as_deref())?;
    let cancel = CancelToken::new();
    let _guard = CancelOnDrop(cancel.clone());
    let outcome = query_manifest_geometry_batch(
        req.dbnum, req.sesno, req.manifest_revision, req.unit_refnos, cancel,
    ).await.map_err(realtime_error)?;
    Ok(batch_response(outcome))
}

fn batch_response(outcome: aios_database::history::realtime::query::BatchOutcome) -> Response {
    use aios_database::history::realtime::{RealtimeOutcome, query::BatchOutcome};

    let items = match outcome {
        BatchOutcome::Busy(busy) => return realtime_response(RealtimeOutcome::Busy(busy)),
        BatchOutcome::Items(items) => items,
    };
    let mut body = Vec::with_capacity(12 + items.iter().map(|item| item.body.len() + 1).sum::<usize>());
    body.extend_from_slice(br#"{"items":["#);
    for (index, item) in items.iter().enumerate() {
        if index != 0 {
            body.push(b',');
        }
        body.extend_from_slice(&item.body);
    }
    body.extend_from_slice(b"]}");
    let mut response = Response::new(Body::from(body));
    apply_scrub_headers(&mut response, &[
        ("Content-Type", "application/json".into()),
        ("Cache-Control", "no-store".into()),
    ]);
    response
}

#[cfg(test)]
#[path = "history_geometry_tests.rs"]
mod history_geometry_tests;

#[cfg(test)]
#[tokio::test]
async fn history_batch_returns_ordered_get_bodies_and_preserves_retry_after() {
    use aios_database::history::realtime::{CachedHistoryResponse, GateBusy, query::BatchOutcome};
    use std::sync::Arc;

    let req: HistoryGeometryBatchReq = serde_json::from_value(json!({
        "dbnum": 8000, "sesno": 645, "manifest_revision": "abc",
        "unit_refnos": ["24384_9", "24384_7"], "project": "AMS", "mdb": "/ALL"
    })).unwrap();
    assert_eq!(req.identity.project.as_deref(), Some("AMS"));
    assert_eq!(req.identity.mdb.as_deref(), Some("/ALL"));
    let items = req.unit_refnos.iter().map(|id| {
        let value = json!({"unit_refno": id, "sesno": req.sesno, "instances": [], "tubes": []});
        Arc::new(CachedHistoryResponse::new(req.sesno, None, "g:key".into(), serde_json::to_vec(&value).unwrap()))
    }).collect();
    let response = batch_response(BatchOutcome::Items(items));
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body, json!({"items": [
        {"unit_refno": "24384_9", "sesno": 645, "instances": [], "tubes": []},
        {"unit_refno": "24384_7", "sesno": 645, "instances": [], "tubes": []}
    ]}));
    let busy = batch_response(BatchOutcome::Busy(GateBusy {
        in_flight: 2, limit: 2, retry_after_secs: 2,
    }));
    assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(busy.headers()[header::RETRY_AFTER], "2");
}

pub(crate) fn realtime_error(error: aios_database::history::realtime::RealtimeError) -> ApiError {
    let status = StatusCode::from_u16(error.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let api = ApiError::coded(status, error.code, error.message);
    match error.detail {
        Some(detail) => api.with_detail(detail),
        None => api,
    }
}

/// 把编排结局搬成 HTTP 响应：200 / 304 都带全套头，503 带 `Retry-After`。
pub(crate) fn realtime_response(outcome: aios_database::history::realtime::RealtimeOutcome) -> Response {
    use aios_database::history::realtime::RealtimeOutcome;
    match outcome {
        RealtimeOutcome::Body(cached) => {
            let mut response = Response::new(Body::from(cached.body.clone()));
            *response.status_mut() = StatusCode::OK;
            apply_scrub_headers(&mut response, &cached.headers);
            response
        }
        RealtimeOutcome::NotModified {
            sesno,
            session_time,
            geometry_key,
        } => {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            apply_scrub_headers(
                &mut response,
                &[
                    ("ETag", format!("\"{geometry_key}\"")),
                    ("X-Sesno", sesno.to_string()),
                    ("X-Session-Time", session_time.unwrap_or_default()),
                    ("Cache-Control", "no-cache".to_string()),
                ],
            );
            response
        }
        RealtimeOutcome::Busy(busy) => {
            let body = json!({
                "code": "HISTORY_BUSY",
                "message": format!(
                    "实时历史计算已满（{}/{}），请 {} 秒后重试",
                    busy.in_flight, busy.limit, busy.retry_after_secs
                ),
                "detail": {
                    "in_flight": busy.in_flight,
                    "limit": busy.limit,
                    "retry_after_secs": busy.retry_after_secs,
                },
            });
            let mut response = Response::new(Body::from(body.to_string()));
            *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            if let Ok(value) = HeaderValue::from_str(&busy.retry_after_secs.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            response
        }
    }
}

pub(crate) fn apply_scrub_headers(response: &mut Response, headers: &[(&'static str, String)]) {
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
}

/// `If-None-Match` 的候选值解析 + `matches_key` 的合并入口：Property 38 与 handler 共用同一段逻辑。
#[cfg(test)]
pub(crate) fn conditional_outcome(
    if_none_match: &[String],
    geometry_key: &str,
    cached: std::sync::Arc<aios_database::history::realtime::CachedHistoryResponse>,
) -> aios_database::history::realtime::RealtimeOutcome {
    use aios_database::history::realtime::{RealtimeOutcome, query::matches_key};
    if matches_key(if_none_match, geometry_key) {
        RealtimeOutcome::NotModified {
            sesno: cached.sesno,
            session_time: cached.session_time.clone(),
            geometry_key: cached.geometry_key.clone(),
        }
    } else {
        RealtimeOutcome::Body(cached)
    }
}

/// `GET /api/v1/node/versions/resolve` 的查询串（Requirement 8）。
/// 字段全用 `Option<String>` 原样收下：axum 的 `Query` 反序列化失败会给自带的 400 体
/// 而 Requirement 8.4 / 8.8 要的是 `INVALID_SELECTOR` + `detail.params`。
#[derive(Debug, Default, Deserialize)]
pub struct ResolveNodeTimeReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: Option<String>,
    /// `a/b` 或 `a_b`
    pub refno: Option<String>,
    /// `self` / `subtree`，缺省 `self`（Requirement 8.7 的「节点版本表」默认口径）
    #[serde(default)]
    pub scope: Option<String>,
    /// 时间点；不带偏移时按链序第一条带时间行的偏移解释（Requirement 8.1）
    pub at: Option<String>,
}

/// GET /api/v1/node/versions/resolve — 把时间点解析成节点版本表上的一个会话（Requirement 8）。
/// 与 `node/versions` 共用同一张表与同一条链序规则（`resolve_at_rows`），所以
/// 错误：`scope` / `at` 不合法 → 400 `INVALID_SELECTOR`；节点不存在 → 404 `NODE_NOT_FOUND`；
pub(crate) async fn node_versions_resolve(
    State(state): State<HistoryReadState>,
    Query(req): Query<ResolveNodeTimeReq>,
) -> Result<Json<Value>, ApiError> {
    state.validate(&req.identity)?;
    let scope = match req.scope.as_deref().map(str::trim) {
        None | Some("") => aios_database::history::node_diff_summary::DiffScope::SelfOnly,
        Some("self") => aios_database::history::node_diff_summary::DiffScope::SelfOnly,
        Some("subtree") => aios_database::history::node_diff_summary::DiffScope::Subtree,
        Some(other) => {
            return Err(ApiError::coded(
                StatusCode::BAD_REQUEST,
                "INVALID_SELECTOR",
                format!("scope 只能是 self 或 subtree，收到 {other:?}"),
            )
            .with_detail(json!({ "params": ["scope"] })));
        }
    };
    // 缺字段与非法值一视同仁，都归 `INVALID_SELECTOR` 并点名 `at`（Requirement 8.4）
    let Some(at) = req
        .at
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    else {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_SELECTOR",
            "missing required parameter at",
        )
        .with_detail(json!({ "params": ["at"] })));
    };
    if aios_database::history::time_resolve::parse_instant_text(at).is_none() {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_SELECTOR",
            format!("at 必须匹配 YYYY-MM-DD[T| ]HH:mm[:ss[.fff]][Z|±HH:MM]，收到 {at:?}"),
        )
        .with_detail(json!({ "params": ["at"] })));
    }
    let dbnum = parse_dbnum_param(req.dbnum.as_deref())?;
    let refno_text = req
        .refno
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let Some(refno_text) = refno_text else {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_FIELD",
            "missing required parameter refno",
        )
        .with_detail(json!({ "field": "refno" })));
    };
    let refno = aios_database::model::service::parse_refno(refno_text).map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!("{error:#}"),
        )
    })?;
    let at = at.to_string();
    let (sesno, session_time) =
        tokio::task::spawn_blocking(move || resolve_node_time(dbnum, refno, scope, &at))
            .await
            .map_err(|error| {
                ApiError::coded(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    format!("时间点解析线程异常退出: {error}"),
                )
            })??;
    Ok(Json(
        json!({ "sesno": sesno, "session_time": session_time }),
    ))
}

/// 取节点版本表全表（> 5000 行按 `since_sesno` 翻页）再按链序规则解析时间点。
pub(crate) fn resolve_node_time(
    dbnum: u32,
    refno: e3d_io::refno::RefNo,
    scope: aios_database::history::node_diff_summary::DiffScope,
    at: &str,
) -> Result<(u32, String), ApiError> {
    let rows = node_version_rows(dbnum, refno, scope)?;
    let instants: Vec<aios_database::history::time_resolve::VersionInstant> = rows
        .iter()
        .map(|row| aios_database::history::time_resolve::VersionInstant {
            sesno: row.sesno,
            session_time: row.session_time.clone(),
        })
        .collect();
    match aios_database::history::time_resolve::resolve_at_rows(&instants, at) {
        Ok(resolved) => Ok(resolved),
        // 与实时几何路由共用同一张映射（Property 32：两条路由的时间解析一致）。
        Err(error) => Err(resolve_error(
            error,
            if matches!(
                error,
                aios_database::history::time_resolve::ResolveError::InvalidFormat
            ) {
                Some(format!("at 不合法: {at:?}"))
            } else {
                None
            },
        )),
    }
}

/// 把时间点解析失败搬成 HTTP 错误：状态与错误码取
pub(crate) fn resolve_error(
    error: aios_database::history::time_resolve::ResolveError,
    message: Option<String>,
) -> ApiError {
    use aios_database::history::realtime as rh;
    let status = StatusCode::from_u16(rh::resolve_error_status(error))
        .unwrap_or(StatusCode::UNPROCESSABLE_ENTITY);
    let api = ApiError::coded(
        status,
        rh::resolve_error_code(error),
        message.unwrap_or_else(|| match error {
            aios_database::history::time_resolve::ResolveError::InvalidFormat => {
                "at 不符合 YYYY-MM-DD[T| ]HH:mm[:ss[.fff]][Z|±HH:MM]".to_string()
            }
            aios_database::history::time_resolve::ResolveError::BeforeOldest => {
                "时间点早于该节点全部带时间的会话".to_string()
            }
            aios_database::history::time_resolve::ResolveError::NoResolvable => {
                "该节点的版本表里没有任何带 Session_Time 的行".to_string()
            }
        }),
    );
    if matches!(
        error,
        aios_database::history::time_resolve::ResolveError::InvalidFormat
    ) {
        api.with_detail(json!({ "params": ["at"] }))
    } else {
        api
    }
}

/// 节点版本表全表：一次最多 5000 行，截断时按 `since_sesno` 续取。
pub(crate) fn node_version_rows(
    dbnum: u32,
    refno: e3d_io::refno::RefNo,
    scope: aios_database::history::node_diff_summary::DiffScope,
) -> Result<Vec<aios_database::history::node_versions::NodeVersion>, ApiError> {
    const PAGE: usize = 5000;
    let mut all = Vec::new();
    let mut since: Option<u32> = None;
    loop {
        let report =
            aios_database::history::node_versions::node_versions(dbnum, refno, scope, since, Some(PAGE))
                .map_err(node_versions_error)?;
        let last = report.versions.last().map(|row| row.sesno);
        let truncated = report.truncated;
        all.extend(report.versions);
        match (truncated, last) {
            (true, Some(sesno)) => since = Some(sesno),
            _ => break,
        }
    }
    Ok(all)
}

/// `node/versions` 的错误映射：`REFNO_NOT_FOUND` 在这条路由上叫 `NODE_NOT_FOUND`（Requirement 8.5）。
pub(crate) fn node_versions_error(error: aios_database::history::unit_versions::UnitVersionsError) -> ApiError {
    if error.code == "REFNO_NOT_FOUND" {
        return ApiError::coded(StatusCode::NOT_FOUND, "NODE_NOT_FOUND", error.message);
    }
    unit_versions_error(error)
}

/// `dbnum` 查询参数的裁决：缺 → 400 `INVALID_FIELD`（`detail.field = "dbnum"`）；
/// 不是正整数 → 同样 `INVALID_FIELD`。与 `model/history/geometry` 的 `validate_fields` 同一口径，
pub(crate) fn parse_dbnum_param(raw: Option<&str>) -> Result<u32, ApiError> {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_FIELD",
            "missing required parameter dbnum",
        )
        .with_detail(json!({ "field": "dbnum" })));
    };
    match text.parse::<u32>() {
        Ok(value) if value > 0 => Ok(value),
        _ => Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_FIELD",
            format!("dbnum must be a positive integer, got {text:?}"),
        )
        .with_detail(json!({ "field": "dbnum" }))),
    }
}

/// 正整数查询参数（`sesno`）：缺 → `Ok(None)`（调用方决定报什么码）；给了但不是正整数 →
/// 400 `INVALID_FIELD`。
pub(crate) fn parse_positive_u32_param(
    raw: Option<&str>,
    field: &'static str,
) -> Result<Option<u32>, ApiError> {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    match text.parse::<u32>() {
        Ok(value) if value > 0 => Ok(Some(value)),
        _ => Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_FIELD",
            format!("{field} must be a positive integer, got {text:?}"),
        )
        .with_detail(json!({ "field": field }))),
    }
}

/// `GET /api/v1/element/attributes-at` 的查询串（Requirement 6.13）。
/// 字段全用 `Option<String>` 原样收下，缺字段与非法值由 handler 自己裁决：
#[derive(Debug, Default, Deserialize)]
pub struct AttributesAtReq {
    pub manifest_revision: Option<String>,
    #[serde(flatten)]
    pub identity: ProjectReq,
    pub dbnum: Option<String>,
    /// `a/b` 或 `a_b`
    pub refno: Option<String>,
    pub sesno: Option<String>,
}

/// GET /api/v1/element/attributes-at — 某构件在某会话下的属性，不要快照句柄（Requirement 6.13）。
/// 与 `POST model/history/query tool=attributes` 同一个渲染器（[`read_attributes_at`]），
/// 区别是不经过快照回执：调用方只要 `(dbnum, refno, sesno)`。体与 `tool=attributes` 同形，
/// 错误：refno 格式错 / 不属于 `dbnum` → 400 `INVALID_REFNO`；会话不在链上 → 404
pub(crate) async fn element_attributes_at(
    State(state): State<HistoryReadState>,
    Query(req): Query<AttributesAtReq>,
) -> Result<Json<Value>, ApiError> {
    state.validate(&req.identity)?;
    let dbnum = parse_dbnum_param(req.dbnum.as_deref())?;
    let refno_text = req
        .refno
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let Some(refno_text) = refno_text else {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_FIELD",
            "missing required parameter refno",
        )
        .with_detail(json!({ "field": "refno" })));
    };
    let refno = aios_database::model::service::parse_refno(refno_text).map_err(|error| {
        ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!("{error:#}"),
        )
    })?;
    if refno.dbno() != dbnum {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_REFNO",
            format!(
                "refno {} 属于 dbnum {}，不是请求的 dbnum {}",
                refno_text,
                refno.dbno(),
                dbnum
            ),
        ));
    }
    let Some(sesno) = parse_positive_u32_param(req.sesno.as_deref(), "sesno")? else {
        return Err(ApiError::coded(
            StatusCode::BAD_REQUEST,
            "INVALID_FIELD",
            "missing required parameter sesno",
        )
        .with_detail(json!({ "field": "sesno" })));
    };
    let service = state
        .element_attributes
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let started = std::time::Instant::now();
    let outcome = tokio::task::spawn_blocking(move || {
        let source_file = aios_database::history::historical_model::source_service()
            .and_then(|service| service.source_file(dbnum).map(std::path::Path::to_path_buf))
            .map_err(|error| {
                aios_database::history::historical_model::HistoricalModelError::new(
                    "SOURCE_NOT_FOUND",
                    format!("{error:#}"),
                )
            })?;
        let check = || {
            if let Some(revision) = req.manifest_revision.as_deref() {
                aios_database::history::history_manifest::check_revision(&source_file, revision)
                    .map_err(|e| aios_database::history::historical_model::HistoricalModelError::new(e.code, e.message))?;
            }
            Ok::<_, aios_database::history::historical_model::HistoricalModelError>(())
        };
        check()?;
        let data = aios_database::history::historical_model::read_attributes_at(
            &service, &source_file, dbnum, sesno, refno, None,
        )?;
        check()?;
        Ok(data)
    })
    .await
    .map_err(|error| {
        ApiError::coded(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            format!("属性读取线程异常退出: {error}"),
        )
    })?
    .map_err(historical_error)?;
    let refno_text = format!("{}/{}", refno.word0, refno.word1);
    Ok(Json(match outcome {
        Some(response) => json!({
            "dbnum": dbnum,
            "sesno": sesno,
            "refno": refno_text,
            "exists": true,
            "noun": response.noun,
            "complete": response.complete,
            "attributes": response.attributes,
            "diagnostics": response.diagnostics,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        }),
        None => json!({
            "dbnum": dbnum,
            "sesno": sesno,
            "refno": refno_text,
            "exists": false,
            "noun": Value::Null,
            "complete": true,
            "attributes": [],
            "diagnostics": Value::Null,
            "elapsed_ms": started.elapsed().as_millis() as u64,
        }),
    }))
}

/// GET /api/v1/model/history/{snapshot_key}
pub async fn model_history_get(Path(snapshot_key): Path<String>) -> Result<Json<Value>, ApiError> {
    let store = aios_database::history::historical_model::HistoricalModelStore::global()
        .await
        .map_err(ApiError::from_domain)?;
    let value = store
        .snapshot(&snapshot_key)
        .await
        .map_err(ApiError::from_domain)?
        .ok_or_else(|| ApiError::not_found(format!("snapshot 不存在: {snapshot_key}")))?;
    Ok(Json(value))
}

/// POST /api/v1/model/history/query
/// `tool=attributes`（ADR-081 候选条，契约 2026-09-18）另走一条：`arguments.refno`（`a/b`）在快照那个
/// 会话下的属性，与 `element/attributes` 同一个渲染器；文件 I/O 在 `spawn_blocking` 里。
pub async fn model_history_query(
    State(state): State<AppState>,
    Json(req): Json<HistoricalQueryReq>,
) -> Result<Json<Value>, ApiError> {
    let store = aios_database::history::historical_model::HistoricalModelStore::global()
        .await
        .map_err(ApiError::from_domain)?;
    if req.tool == "attributes" {
        let refno = req
            .arguments
            .get("refno")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ApiError::coded(
                    StatusCode::BAD_REQUEST,
                    "INVALID_REFNO",
                    "tool=attributes 需要 arguments.refno（a/b）",
                )
            })?;
        let service = state
            .element_attributes
            .get()
            .await
            .map_err(ApiError::from_domain)?;
        return store
            .attributes_at(&req.snapshot_key, refno, service)
            .await
            .map(Json)
            .map_err(historical_error);
    }
    store
        .query(&req.snapshot_key, &req.tool)
        .await
        .map(Json)
        .map_err(ApiError::from_domain)
}

/// DELETE /api/v1/model/history/{snapshot_key}; shared meshes are retained.
pub async fn model_history_delete(
    Path(snapshot_key): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let store = aios_database::history::historical_model::HistoricalModelStore::global()
        .await
        .map_err(ApiError::from_domain)?;
    store
        .drop_snapshot(&snapshot_key)
        .await
        .map_err(ApiError::from_domain)?;
    Ok(Json(
        json!({"snapshot_key": snapshot_key, "status": "deleted"}),
    ))
}


#[test]
fn replay_queries_share_the_same_scope_and_subtree_default() {
    use aios_database::history::node_diff_summary::DiffScope;
    for (extra, expected) in [
        ("", DiffScope::Subtree),
        ("&scope=subtree", DiffScope::Subtree),
        ("&scope=self", DiffScope::SelfOnly),
        ("&scope=self_only", DiffScope::SelfOnly),
    ] {
        let uri = format!("/?dbnum=8000&refno=24384_46&sesno=711&revision=r{extra}").parse().unwrap();
        let Query(manifest) = Query::<HistoryManifestReq>::try_from_uri(&uri).unwrap();
        let Query(tree) = Query::<HistoryTreeReq>::try_from_uri(&uri).unwrap();
        assert_eq!(manifest.scope, expected);
        assert_eq!(tree.scope, expected);
    }
    let invalid = "/?dbnum=8000&refno=24384_46&sesno=711&revision=r&scope=unknown".parse().unwrap();
    assert!(Query::<HistoryManifestReq>::try_from_uri(&invalid).is_err());
    assert!(Query::<HistoryTreeReq>::try_from_uri(&invalid).is_err());
}
