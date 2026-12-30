#![recursion_limit = "256"]
//! Web 服务（REST + WebSocket），面向前端提供触发生成与增量更新信息。
//! 设计与评审结论见 `docs/specs/web-service-api.md`：
//!   `0.0.0.0:9099`；

pub use aios_database::events;
/// 失败或异常数据库的原始二进制 Hex 诊断端点（`/api/v1/db-hex`）。
pub mod db_hex;
/// E3D DRAFT（`PADD`）二维图纸服务（`/api/v1/draft/*`）。
pub mod draft;
/// 分组写侧（GPWL / GPSET / GPITEM）：`/api/v1/group/write`。
mod group_write;
mod write_batch;
mod room_assignments;
mod site_access;
#[cfg(test)]
mod replay_server;
mod scene_stream;
mod room_overview;
pub mod handlers;
pub mod history_archive;
mod update_work;
/// MBD 管道尺寸标注端点（`/api/mbd/v2/pipe/{refno}`，前端契约路径，不在 `/api/v1` 下）。
pub mod mbd;
/// 一次取一批网格（`POST /api/v1/meshes/batch`，spec §4.11.4）：一个键一帧的二进制流。
pub(crate) mod mesh_batch;
pub mod mesh_glb;
/// 显示用粗网格回填（ADR-096）：`/api/v1/mesh-lod1/backfill`。
mod mesh_lod1;
/// 独立 3D 线框查询（`POST /api/v1/model/lines`）：支持 JSON 与 8 字节对齐 `PML1` 二进制流。
pub mod model_lines;
/// 节点模型状态与生成预检（`GET /api/v1/node/model-status`，spec §4.5.3，ADR-099）：只读、不落库。
pub(crate) mod node_model_status;
pub use node_model_status::node_model_status_for_manager;
/// PBS 树（`/api/v1/pbs/*`）：全量重建与逐层读取（计划 `.planning/2026-11-25-pbs-tree`）。
pub(crate) mod pbs;
/// 部署面板「项目管理」页（`/api/v1/project/meta*`，ADR-108）：Meta 库状态、元素一页、批量人工重新解析。
pub(crate) mod project_meta;
mod tree_index_api;
/// 型材 PLINE 线端点（`POST /api/v1/element/plines`），plant3d-web 测量拾取层 Pline 过滤器的来源。
pub mod plines;
/// 构件目录 P 点集端点（`POST /api/v1/element/ptset`），plant3d-web 测量捕捉的 P-Point 来源。
pub mod ptset;
/// 三维校审域（`/api/review/*`、`/api/users/*`、`/api/auth/*`），自 plant-model-gen 移植；
/// 契约路径由 plant3d-web 写死，不在 `/api/v1` 下（`docs/plans/2026-09-12-review-backend-port-plan.md`）。
pub mod review;
/// 构件 → 房间归属（`GET /api/v1/element/rooms`）：把归属口径收到服务端一处，
/// 客户端不再自己拼 `room_relate` 图查询。
pub(crate) mod room_membership_api;
mod rvm_check;
mod increment_verifications;
/// 配置向导接口（`/api/v1/setup/*`）与「设置模式」最小启动臂。
pub mod setup;
/// 异地协同控制面（`/api/v1/collab/*`，Spec 046）。没有 `collab_relay` 时这些路径整组不存在。
#[cfg(feature = "collab_relay")]
pub mod collab;
#[cfg(feature = "collab_relay")]
mod collab_archives;
mod ws;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use tower_http::compression::CompressionLayer;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;

use aios_database::model_domain::direct_tree::DirectTreeProvider;
use aios_database::e3d_direct::element_attributes::ElementAttributeProvider;
use aios_database::store_ops::task_registry::TaskRegistry;
use aios_database::runtime_exec::db_manager_host::AiosDBManager;
use aios_database::query_service::{QueryError, QueryService};

const DEFAULT_HTTP_API_ADDR: &str = "0.0.0.0:9099";

/// HTTP 监听地址的兼容解析。
/// 缺失而让 Web task 立即成功返回——read-through 主流程会随之正常退出，看起来既不像
pub(crate) fn effective_http_api_addr(configured: Option<&str>, server_release_ip: &str) -> String {
    configured
        .map(str::trim)
        .filter(|addr| !addr.is_empty())
        .or_else(|| {
            let legacy = server_release_ip.trim();
            (!legacy.is_empty()).then_some(legacy)
        })
        .unwrap_or(DEFAULT_HTTP_API_ADDR)
        .to_owned()
}

static BOUND_HTTP_ADDR: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

pub(crate) fn runtime_http_api_addr(configured: Option<&str>, legacy: &str) -> String {
    BOUND_HTTP_ADDR
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| effective_http_api_addr(configured, legacy))
}

/// Keep the successful socket open: probing and rebinding would race another process.
async fn bind_http_address(addr: &str, automatic: bool) -> anyhow::Result<tokio::net::TcpListener> {
    match setup::bind_with_handoff(addr).await {
        Ok(listener) => Ok(listener),
        Err(error)
            if automatic
                && error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::AddrInUse) =>
        {
            let mut endpoint = tokio::net::lookup_host(addr)
                .await?
                .next()
                .ok_or_else(|| anyhow::anyhow!("HTTP address has no resolved endpoint: {addr}"))?;
            endpoint.set_port(0);
            let listener = tokio::net::TcpListener::bind(endpoint).await?;
            println!(
                "HTTP 默认端口 {addr} 已占用，自动选择 {}",
                listener.local_addr()?
            );
            Ok(listener)
        }
        Err(error) => Err(error),
    }
}

/// 治理写接口仅允许本机回环（127.0.0.1 / ::1）调用，防止公网端口绕过 deploy-agent 鉴权直接篡改规则包。
async fn require_loopback_for_writes(
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Result<Response, ApiError> {
    if request.method() == axum::http::Method::GET || request.method() == axum::http::Method::HEAD {
        return Ok(next.run(request).await);
    }
    let is_loopback = match peer.ip() {
        std::net::IpAddr::V4(ip) => ip.is_loopback(),
        std::net::IpAddr::V6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    };
    if is_loopback {
        Ok(next.run(request).await)
    } else {
        Err(ApiError::coded(
            StatusCode::FORBIDDEN,
            "rule_check.loopback_only",
            "规则包写入接口只接受本机回环调用（请经 deploy-agent 鉴权代理访问）",
        ))
    }
}

/// The immutable project identity served by this process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceIdentity {
    pub project: String,
    pub mdb: String,
    pub namespace: String,
}

impl ServiceIdentity {
    pub fn new(project: impl Into<String>, mdb: &str, namespace: impl Into<String>) -> Self {
        Self {
            project: project.into().trim().to_owned(),
            mdb: aios_core::helper::to_e3d_name(mdb.trim()).into_owned(),
            namespace: namespace.into().trim().to_owned(),
        }
    }

    /// Missing values preserve the legacy “use server defaults” contract.
    pub fn validate(
        &self,
        project: Option<&str>,
        mdb: Option<&str>,
        namespace: Option<&str>,
    ) -> Result<(), ApiError> {
        let requested_mdb =
            mdb.map(|value| aios_core::helper::to_e3d_name(value.trim()).into_owned());
        for (label, requested, expected) in [
            ("project", project.map(str::trim), self.project.as_str()),
            ("mdb", requested_mdb.as_deref(), self.mdb.as_str()),
            (
                "namespace",
                namespace.map(str::trim),
                self.namespace.as_str(),
            ),
        ] {
            if let Some(requested) = requested
                && requested != expected
            {
                return Err(ApiError::identity_mismatch(format!(
                    "请求的 {label}={requested} 与模型服务 {label}={expected} 不一致"
                )));
            }
        }
        Ok(())
    }
}

struct AbortChangeWorker(tokio::task::JoinHandle<()>);

impl Drop for AbortChangeWorker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn change_index(
    identity: &ServiceIdentity,
) -> Option<aios_database::history::increment_view::index::ChangeIndex> {
    if !matches!(
        aios_database::options::store_mode(),
        aios_database::options::StoreMode::RocksDb
    ) {
        return None;
    }
    Some(
        aios_database::history::increment_view::index::ChangeIndex::new(
            aios_core::SUL_DB.clone(),
            &identity.project,
            &identity.mdb,
            &identity.namespace,
        ),
    )
}

/// 各 handler 共享的服务状态。
#[derive(Clone)]
pub struct AppState {
    pub(crate) update_work: update_work::UpdateWork,
    pub mgr: Arc<AiosDBManager>,
    pub increment: Arc<aios_database::runtime_exec::increment_host::IncrementHost>,
    pub tasks: &'static TaskRegistry,
    pub identity: ServiceIdentity,
    /// 启动时资源目录是否存在（spec §4.1 的 `static_assets`）。缺失不是故障：
    /// `/assets` 返回 404，REST/WS 照常，这个旗子让 `/health` 能把降级说出来。
    pub static_assets: bool,
    /// 前端静态根（磁盘副本优先的那个目录）。
    pub ui_root: PathBuf,
    /// 运行期模型资源根。浏览器包里的 `/assets` 请求仍优先从这里取，以便模型网格
    pub asset_root: PathBuf,
    pub queries: Arc<QueryService>,
    /// e3d-io backed tree reader. It stays lazy until a tree endpoint is used.
    pub direct_tree: DirectTreeProvider,
    /// Complete file-side attributes and their bounded compatibility-backup queue.
    pub element_attributes: ElementAttributeProvider,
    pub draft_project: draft::DraftProjectProvider,
}

impl axum::extract::FromRef<AppState> for ServiceIdentity {
    fn from_ref(state: &AppState) -> Self {
        state.identity.clone()
    }
}

impl axum::extract::FromRef<AppState> for draft::DraftProjectProvider {
    fn from_ref(state: &AppState) -> Self {
        state.draft_project.clone()
    }
}

/// 统一错误响应：`{ "code": ..., "message": ..., "detail": null }`（spec §3）。
#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub detail: Option<serde_json::Value>,
}

impl ApiError {
    fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            detail: None,
        }
    }

    #[must_use]
    pub fn with_detail(mut self, detail: serde_json::Value) -> Self {
        self.detail = Some(detail);
        self
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::coded(StatusCode::BAD_REQUEST, "bad_request", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::coded(StatusCode::NOT_FOUND, "not_found", message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::coded(StatusCode::CONFLICT, "conflict", message)
    }

    pub fn initialization_not_ready(message: impl Into<String>) -> Self {
        Self::coded(StatusCode::CONFLICT, "initialization_not_ready", message)
    }

    pub fn service_unavailable(code: &'static str, message: impl Into<String>) -> Self {
        Self::coded(StatusCode::SERVICE_UNAVAILABLE, code, message)
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self::coded(StatusCode::GATEWAY_TIMEOUT, "timeout", message)
    }

    /// 容器（WORL / SITE / ZONE）不能做生成根。单列一个 code 是给客户端用的：
    /// 它拿到这条该展开一层、对子节点逐个 generate，而不是把这次生成当成失败。
    pub fn container(message: impl Into<String>) -> Self {
        Self::coded(StatusCode::UNPROCESSABLE_ENTITY, "container", message)
    }

    /// 分组（GPWL / GPSET）只登记成员、不拥有模型：清理和 `force` 重新生成（先清后生成）都不对它做——
    pub fn group_scope(message: impl Into<String>) -> Self {
        Self::coded(StatusCode::UNPROCESSABLE_ENTITY, "group_scope", message)
    }

    /// 请求本身没错，是数据的前置条件不满足。
    pub fn precondition(message: impl Into<String>) -> Self {
        Self::coded(StatusCode::UNPROCESSABLE_ENTITY, "precondition", message)
    }

    pub fn identity_mismatch(message: impl Into<String>) -> Self {
        Self::coded(
            StatusCode::UNPROCESSABLE_ENTITY,
            "identity_mismatch",
            message,
        )
    }

    pub fn from_query(error: QueryError) -> Self {
        let (status, code) = match error.code {
            "INVALID_ARGUMENT" => (StatusCode::BAD_REQUEST, "invalid_argument"),
            "NOT_FOUND" => (StatusCode::NOT_FOUND, "not_found"),
            "UPDATING" => (StatusCode::CONFLICT, "updating"),
            "NO_RENDERABLE_GEOMETRY" => {
                (StatusCode::UNPROCESSABLE_ENTITY, "no_renderable_geometry")
            }
            "ATTR_NOT_APPLICABLE" => (StatusCode::UNPROCESSABLE_ENTITY, "attr_not_applicable"),
            "CHAIN_INCOMPLETE" => (StatusCode::UNPROCESSABLE_ENTITY, "chain_incomplete"),
            "DB_UNAVAILABLE" => (StatusCode::SERVICE_UNAVAILABLE, "db_unavailable"),
            // 直读源（文件 / 直连树）暂时看不见：与 `DB_UNAVAILABLE` 同一档 503，不再落进 500「internal」。
            "SOURCE_UNAVAILABLE" => (StatusCode::SERVICE_UNAVAILABLE, "source_unavailable"),
            "E3D_SESSION_FAILED" => (StatusCode::SERVICE_UNAVAILABLE, "e3d_session_failed"),
            "TIMEOUT" => (StatusCode::GATEWAY_TIMEOUT, "timeout"),
            "PARSE_ERROR" => (StatusCode::INTERNAL_SERVER_ERROR, "parse_error"),
            _ => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        };
        Self::coded(status, code, error.message)
    }

    /// 领域层 `anyhow::Error` 的统一映射：元素不存在归为 404，其余 500。
    /// 「不存在」有三种：库里索引不到这个 refno（`NoSuchElement`）；refno 解出的 dbnum 在本
    pub fn from_domain(error: anyhow::Error) -> Self {
        Self::from_domain_with_ingest(error, |_| {
            aios_increment::DbnumIngestState::DataFaceInitializing { phase: None }
        })
    }

    pub fn from_domain_on(
        increment: &aios_database::runtime_exec::increment_host::IncrementHost,
        error: anyhow::Error,
    ) -> Self {
        Self::from_domain_with_ingest(error, |dbnum| increment.dbnum_ingest_state(dbnum))
    }

    fn from_domain_with_ingest(
        error: anyhow::Error,
        ingest_lookup: impl FnOnce(u32) -> aios_increment::DbnumIngestState,
    ) -> Self {
        let message = format!("{error:#}");
        if error
            .downcast_ref::<aios_database::model::memory_store::OverlayRejected>()
            .is_some()
        {
            Self::service_unavailable("overlay_rejected", message)
        } else if is_missing_element(&error) {
            Self::not_found(message)
        } else if let Some(classified) = error
            .downcast_ref::<aios_database::e3d_direct::direct_store::DirectStoreError>()
            .and_then(|error| dependency_unavailable(error, &message, ingest_lookup))
        {
            classified
        } else if let Some(db_tree_error) =
            error.downcast_ref::<aios_database::runtime_exec::db_tree::DbTreeError>()
        {
            match db_tree_error {
                aios_database::runtime_exec::db_tree::DbTreeError::NotDurable => {
                    Self::precondition(message)
                }
                aios_database::runtime_exec::db_tree::DbTreeError::NotFound(_) => {
                    Self::not_found(message)
                }
            }
        } else if error
            .downcast_ref::<aios_database::runtime_exec::model_rebuild::ModelFullRebuildDisabled>()
            .is_some()
        {
            // 配置性拒绝：请求没错，是这台进程按配置不提供这个能力。落 500 会让
            // 与 rooms_rebuild 对「本进程没有这个能力」用的码保持一致。
            Self::coded(StatusCode::CONFLICT, "unsupported", message)
        } else {
            Self::coded(StatusCode::INTERNAL_SERVER_ERROR, "internal", message)
        }
    }
}

/// 「这个元素在本 MDB 里不存在」的三种领域错误（[`ApiError::from_domain`] 据此回 404）。单列出来是给要在业务里
pub(crate) fn is_missing_element(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<aios_database::e3d_direct::direct_store::DirectStoreError>(),
        Some(
            aios_database::e3d_direct::direct_store::DirectStoreError::NoSuchElement { .. }
                | aios_database::e3d_direct::direct_store::DirectStoreError::DbNotInMdb { .. }
                | aios_database::e3d_direct::direct_store::DirectStoreError::InvalidRefNo { .. }
        )
    )
}

/// 跨库依赖取不到时，把「等一等就有」和「等不来」分开。
/// 一个 DESI 库要读它依赖的 CATA；那个 CATA 还在入库、文件根本不在、或者路径上那份
/// `detail.dbnum` 点名那个库，客户端不必从 `message` 里抠数字；`detail.ingest` 是
fn dependency_unavailable(
    error: &aios_database::e3d_direct::direct_store::DirectStoreError,
    message: &str,
    ingest_lookup: impl FnOnce(u32) -> aios_increment::DbnumIngestState,
) -> Option<ApiError> {
    use aios_database::e3d_direct::direct_store::DirectStoreError;
    use aios_increment::DbnumIngestState;

    let detail = |dbnum: i32, ingest: Option<&DbnumIngestState>| serde_json::json!({ "dbnum": dbnum, "ingest": ingest });
    match error {
        DirectStoreError::NoFileForDbnum { dbnum } => {
            let ingest = ingest_lookup(*dbnum as u32);
            Some(
                match ingest {
                    DbnumIngestState::Settled => ApiError::coded(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "dependency_file_missing",
                        message,
                    ),
                    _ => ApiError::service_unavailable("dependency_db_initializing", message),
                }
                .with_detail(detail(*dbnum, Some(&ingest))),
            )
        }
        // 文件在，但它自报的库号不是这个：重试多少次都是同一份文件。
        DirectStoreError::DbNumberMismatch {
            dbnum,
            actual,
            file,
        } => Some(
            ApiError::coded(
                StatusCode::UNPROCESSABLE_ENTITY,
                "dependency_file_mismatch",
                message,
            )
            .with_detail(serde_json::json!({
                "dbnum": dbnum,
                "actual_dbnum": actual,
                "file": file.display().to_string(),
            })),
        ),
        // 开库 / 读库失败：可能是文件被占、损坏或权限，交给客户端重试一次再说。
        DirectStoreError::Session { dbnum, .. } => Some(
            ApiError::service_unavailable("dependency_db_unreadable", message)
                .with_detail(detail(*dbnum, None)),
        ),
        _ => None,
    }
}

/// 这几个 503 是「等一等再来」，值得给客户端一个退避时长；别的 503 是「现在不行」，
const RETRY_AFTER_CODES: [&str; 5] = [
    "update_scans_busy",
    "overlay_rejected",
    "dependency_db_initializing",
    "dependency_db_unreadable",
    "SOURCE_CHANGED",
];

/// 浏览器端要读的响应头（实时历史几何 + 忙拒绝）。
const SCRUB_EXPOSED_HEADERS: [header::HeaderName; 4] = [
    header::ETAG,
    header::RETRY_AFTER,
    header::HeaderName::from_static("x-sesno"),
    header::HeaderName::from_static("x-session-time"),
];

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let retry_after = (self.status == StatusCode::SERVICE_UNAVAILABLE
            && RETRY_AFTER_CODES.contains(&self.code))
            || (self.status == StatusCode::CONFLICT && self.code == "room_init_loading");
        let body = serde_json::json!({
            "code": self.code,
            "message": self.message,
            "detail": self.detail,
        });
        let mut response = (self.status, axum::Json(body)).into_response();
        if retry_after {
            response.headers_mut().insert(
                axum::http::header::RETRY_AFTER,
                HeaderValue::from_static("2"),
            );
        }
        response
    }
}

/// 按有效地址启动 Web 服务；新键缺失时兼容旧键，再缺失则提供本机默认访问。
pub async fn serve_if_configured(mgr: Arc<AiosDBManager>) -> anyhow::Result<()> {
    serve_configured(mgr, None).await
}

/// Return only after bind succeeds. A bind error reaches startup before it can
pub async fn start_configured(
    mgr: Arc<AiosDBManager>,
) -> anyhow::Result<tokio::task::JoinHandle<anyhow::Result<()>>> {
    let (ready, bound) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(serve_configured(mgr, Some(ready)));
    if bound.await.is_err() {
        task.await??;
        anyhow::bail!("HTTP service exited before binding");
    }
    Ok(task)
}

async fn serve_configured(
    mgr: Arc<AiosDBManager>,
    ready: Option<tokio::sync::oneshot::Sender<()>>,
) -> anyhow::Result<()> {
    let ext = aios_database::get_db_option_ext();
    let addr = effective_http_api_addr(ext.http_api_addr.as_deref(), &ext.server_release_ip);
    if ext
        .http_api_addr
        .as_deref()
        .is_none_or(|configured| configured.trim().is_empty())
    {
        if ext.server_release_ip.trim().is_empty() {
            println!("http_api_addr 未配置且 server_release_ip 为空，使用默认本机监听 {addr}");
        } else {
            println!("http_api_addr 未配置，兼容使用 server_release_ip 监听 {addr}");
        }
    }
    let automatic = ext
        .http_api_addr
        .as_deref()
        .is_none_or(|value| value.trim().is_empty());
    let listener = bind_http_address(&addr, automatic).await?;
    let addr = listener.local_addr()?.to_string();
    let public_addr = public_http_addr(&addr, ext.http_public_addr.as_deref());
    serve_with_ready(
        mgr,
        &addr,
        &public_addr,
        ext.http_api_cors.clone(),
        ready,
        Some(listener),
    )
    .await
}

/// 在 `addr` 上启动服务并阻塞运行（正常情况下不返回）。
pub async fn serve(
    mgr: Arc<AiosDBManager>,
    addr: &str,
    public_addr: &str,
    cors_origins: Option<Vec<String>>,
) -> anyhow::Result<()> {
    serve_with_ready(mgr, addr, public_addr, cors_origins, None, None).await
}

async fn serve_with_ready(
    mgr: Arc<AiosDBManager>,
    addr: &str,
    public_addr: &str,
    cors_origins: Option<Vec<String>>,
    ready: Option<tokio::sync::oneshot::Sender<()>>,
    bound_listener: Option<tokio::net::TcpListener>,
) -> anyhow::Result<()> {
    aios_database::init_host_bridges();
    review::ensure_host_hooks();
    let listener = match bound_listener {
        Some(listener) => listener,
        None => setup::bind_with_handoff(addr).await?,
    };
    *BOUND_HTTP_ADDR
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(listener.local_addr()?.to_string());
    let db_option = aios_core::get_db_option();
    let ui_root = PathBuf::from(
        std::env::var("PLANT_UI_WEB_ROOT").unwrap_or_else(|_| "../plant-ui/web".into()),
    );
    let asset_root = resolve_asset_root();
    // 静态前端资源是可选能力（spec §7）：目录缺失只告警一次，静态路径返回 404，
    // REST/WS 照常启动，不得因此终止服务。这里曾经是 `anyhow::bail!`，而
    let static_assets = asset_root.is_dir();
    if static_assets {
        println!(
            "Web 资产目录：{}（其内容通过 /assets 公开）",
            asset_root.display()
        );
    } else {
        let message = format!(
            "Web 资产目录不存在或不是目录：{}（/assets 将返回 404，REST/WS 照常启动；\
             可用 PLANT_ASSET_ROOT 指定）",
            asset_root.display()
        );
        log::warn!("{message}");
        println!("[warn] {message}");
    }
    // 校审数据的落点在挂路由之前先判一次（ADR-075 / 判据 A9）：介质活不过重启时整个
    let review_persistence = review::db::review_persistence();
    let review_attachments_dir = aios_database::options::review_attachments_dir();
    match &review_persistence {
        review::db::ReviewPersistence::Ready { .. } => {
            println!("{}", review_persistence.startup_line());
            println!(
                "  校审附件目录：{}（经 {REVIEW_ATTACHMENTS_URL_PREFIX}/ 公开）",
                review_attachments_dir.display()
            );
            prepare_review_attachments_dir(&asset_root, &review_attachments_dir);
        }
        review::db::ReviewPersistence::Refused(refusal) => {
            let banner = refusal.banner();
            log::error!("{banner}");
            println!("{banner}");
        }
    }

    let identity = ServiceIdentity::new(
        db_option.project_name.clone(),
        &db_option.mdb_name,
        db_option.surreal_ns.clone(),
    );
    let queries = Arc::new(
        QueryService::for_identity(&std::env::current_dir()?, &identity.project, &identity.mdb)?
            .with_increment(mgr.increment.clone()),
    );
    let direct_tree = DirectTreeProvider::new(identity.project.clone(), identity.mdb.clone());
    let element_attributes =
        ElementAttributeProvider::new(identity.project.clone(), identity.mdb.clone());
    let increment = mgr.increment.clone();
    let tasks = increment.tasks();
    let draft_project = draft::DraftProjectProvider::new(identity.project.clone(), identity.mdb.clone());
    let state = AppState {
        update_work: Default::default(),
        mgr,
        increment,
        tasks,
        identity,
        static_assets,
        ui_root: ui_root.clone(),
        asset_root: asset_root.clone(),
        queries,
        direct_tree,
        element_attributes,
        draft_project,
    };
    let change_index = change_index(&state.identity);
    let _change_worker = change_index.clone().map(|index| {
        let host = state.increment.clone();
        let task = tokio::spawn(aios_database::history::increment_view::index::run(
            index,
            move || host.is_paused(),
        ));
        AbortChangeWorker(task)
    });
    // 强制范围重生成的未完成留痕（issue #59）：就绪之后以 `force = false` 续跑上一进程没补齐的范围。
    // 解根与 `/model/generate` 共用这份懒建的 `direct_tree`，不另起一份骨架。
    tokio::spawn(aios_database::runtime_exec::model_scope_regen::resume_pending(
        state.mgr.clone(),
        state.direct_tree.clone(),
    ));
    // 周边管道查询的直管段索引：就绪后在后台读一遍库，之后定时重读（`spatial_tube_index`）。
    aios_database::spatial::tube_index::ensure_started();
    // 房间欠账清扫器（issue #153）：就绪后按 tick 补「没新会话就一直不更新」的那批库。
    // 放在这里而不是 `main`：它要用常驻参照（`frozen_room_calculator`）与任务锁，
    // 两者都在 `AppState` 就绪之后才有意义。非落盘形态下它自己会跳（`owed_dbnums_in_scope` 回 `None`）。
    aios_database::room::recompute::ensure_debt_sweep_started(Arc::clone(
        &state.increment,
    ));

    tokio::spawn(handlers::watch_clearance(state.clone()));
    let app = Router::new()
        .merge(increment_verifications::routes(&state))
        .route("/api/v1/health", get(handlers::health))
        .route("/api/v1/rooms/overview", get(room_overview::get_overview))
        .route("/api/v1/rooms/assignments/preview", post(room_assignments::preview))
        .route("/api/v1/rooms/assignments/apply", post(room_assignments::apply))
        .route("/api/v1/rooms/assignments/revert", post(room_assignments::revert))
        .route("/api/v1/rooms/assignments/review", post(room_assignments::review))
        .route("/api/v1/rooms/assignments/history", get(room_assignments::history))
        .route("/api/v1/rooms/assignments/resolve", post(room_assignments::resolve))
        .route("/api/v1/site-access/check", post(site_access::check))
        .route("/api/v1/model/write-batch", post(write_batch::models))
        .route("/api/v1/update/execute-batch", post(write_batch::updates))
        .route("/api/v1/update/preview", post(handlers::update_preview))
        .route("/api/v1/update/execute", post(handlers::update_execute))
        // `/update/pending-units`（含 `/retry`）随 pending 表退了（ADR-072 D5，spec §7 退役格清单）。
        .route("/api/v1/tasks", get(handlers::tasks_list))
        .route("/api/v1/tasks/{id}", get(handlers::task_get))
        .route("/api/v1/rvm-check/defaults", get(rvm_check::defaults))
        .route("/api/v1/rvm-check/preflight", post(rvm_check::preflight))
        .route("/api/v1/rvm-check/runs", post(rvm_check::start_run))
        .route("/api/v1/rvm-check/runs/{id}", get(rvm_check::get_run))
        .route(
            "/api/v1/mesh-lod1/backfill",
            post(mesh_lod1::backfill_start),
        )
        // 分组写侧（GPWL / GPSET / GPITEM）：一批 op 后台落库，202 回 `task_id`，进度看 `/tasks/{id}`。
        .route("/api/v1/group/write", post(group_write::group_write_start))
        .route(
            "/api/v1/mesh-lod1/backfill/{id}",
            get(mesh_lod1::backfill_get),
        )
        .route(
            "/api/v1/rvm-check/runs/{id}/files/{name}",
            get(rvm_check::get_file),
        )
        // 库里的比对结果（`rvm_check_run` / `rvm_check_mismatch`，页面与批量命令都写）。
        .route("/api/v1/rvm-check/history", get(rvm_check::history))
        .route("/api/v1/rvm-check/rollup", get(rvm_check::rollup))
        .route("/api/v1/rvm-check/mismatches", get(rvm_check::mismatches))
        .route("/api/v1/rvm-check/reasons", get(rvm_check::reasons))
        // 构件级结果（`rvm_check_element`）：一个带几何的构件一行，记录 id 由 refno 得出。
        .route("/api/v1/rvm-check/elements", get(rvm_check::elements))
        .route(
            "/api/v1/rvm-check/element-grades",
            get(rvm_check::element_grades),
        )
        .route("/api/v1/tasks/{id}/changes", get(handlers::task_changes))
        .route(
            "/api/v1/model/subtree",
            delete(handlers::model_delete_subtree),
        )
        .route("/api/v1/model/generate", post(handlers::model_generate))
        // 旧名，别名一版（ADR-086 D4）；handler 打 deprecated。
        .route("/api/v1/model/ensure", post(handlers::model_ensure))
        .route("/api/v1/model/records", post(handlers::model_records))
        .route("/api/v1/model/colour-facts", post(handlers::colour_facts))
        .route("/api/v1/scene/manifest", post(scene_stream::manifest))
        .route(
            "/api/v1/scene/instances/batch",
            post(scene_stream::instances),
        )
        .route("/api/v1/model/lines", post(model_lines::model_lines))
        .route(
            "/api/v1/element/attributes",
            post(handlers::element_attributes),
        )
        .route("/api/v1/element/ensure", post(handlers::element_ensure))
        // 构件目录 P 点集（E3D PTSET）：直读 dabacon，不经投影；语义见 `web_service::ptset`。
        .route("/api/v1/element/ptset", post(ptset::element_ptset))
        // 型材 PLINE 线（E3D `PLSTART / PLEND pline`）：复用建型材实体的截面链；语义见 `web_service::plines`。
        .route("/api/v1/element/plines", post(plines::element_plines))
        .route(
            "/api/v1/model/history/generate",
            post(handlers::model_history_generate),
        )
        // 实时历史几何（spec `model-version-timeline-scrub`）：只读、不建任务、不写投影存储；
        // 支持 `If-None-Match` → 304，忙时 503 + `Retry-After`。语义见 `history::realtime`。
        .route(
            "/api/v1/model/history/geometry",
            get(handlers::model_history_geometry),
        )
        .route(
            "/api/v1/model/history/geometry/batch",
            post(handlers::model_history_geometry_batch),
        )
        .route(
            "/api/v1/model/history/query",
            post(handlers::model_history_query),
        )
        .route(
            "/api/v1/model/history/{snapshot_key}",
            get(handlers::model_history_get).delete(handlers::model_history_delete),
        )
        // 最小交付单元的模型版本表（ADR-081）：从会话链按需算、不落库；只读 GET，plant3d-web 版本对比的
        .route("/api/v1/model/versions", get(handlers::model_versions))
        // 单个构件的模型版本表：同一条会话链、只认它自己，回执并排给所属单元那一列与
        .route("/api/v1/element/versions", get(handlers::element_versions))
        // 节点版本视图（plant3d-web ADR 0066）的两条：属性变化时间线（谁在哪一版改了什么，会话 user /
        .route(
            "/api/v1/element/attribute-history",
            get(handlers::element_attribute_history),
        )
        // 同一节 ADR 0066 的第四条：节点 A / B 两版之间的属性净差——两个会话各钉一个集、同一个渲染器两端各出一次字，
        .route(
            "/api/v1/element/attribute-diff",
            get(handlers::element_attribute_diff),
        )
        .route(
            "/api/v1/node/diff-summary",
            get(handlers::node_diff_summary),
        )
        // 名称口径（ADR-098）：同一个库里按 NAME 配对构件、不看参考号。只读、按需算、不落库。
        .route("/api/v1/increment-view", get(handlers::increment_view).layer(axum::Extension(change_index)))
        .route("/api/v1/name-diff", get(handlers::name_diff))
        // 任意节点按对比范围折叠的版本表（同一节 ADR 0066 的第三条）：容器「所有子节点」下的时间线只有它能列，
        .route("/api/v1/node/versions", get(handlers::node_versions))
        .route("/api/v1/node/history-manifest", get(handlers::node_history_manifest))
        .route("/api/v1/node/history-level", get(handlers::node_history_level))
        .route("/api/v1/node/history-tree", get(handlers::node_history_tree))
        // 时间点解析（spec `model-version-timeline-scrub` Requirement 8）：把 `at` 按链序规则
        .route(
            "/api/v1/node/versions/resolve",
            get(handlers::node_versions_resolve),
        )
        // 节点模型状态与生成预检（spec §4.5.3，ADR-099）：生成过没有、是不是最新、要生成多少。按需算的派生量——
        .route(
            "/api/v1/node/model-status",
            get(node_model_status::node_model_status),
        )
        // 人确认后带出节点所属库（Spec 041，ADR-103）：与生成预检同一份判定与只读检查，走到底才扫描入队。
        .route(
            "/api/v1/node/data-ingest",
            post(node_model_status::node_data_ingest),
        )
        // 构件属性时点查询（Requirement 6.13）：与 `model/history/query tool=attributes` 同一个
        .route(
            "/api/v1/element/attributes-at",
            get(handlers::element_attributes_at),
        )
        .route(
            "/api/v1/dbnums/{dbnum}/model",
            delete(handlers::dbnum_model_delete),
        )
        .route(
            "/api/v1/dbnums/{dbnum}/model/rebuild",
            post(handlers::dbnum_model_rebuild),
        )
        // 「重新生成房间」（全库）：清掉两张房间边表 + 换代常驻参照模型 + 逐库整库重算。
        // 202 立即返回，进度看 /health.room_build.resident.progress。
        .route("/api/v1/rooms/rebuild", post(handlers::rooms_rebuild))
        // 房间计算复核（`room_audit` 开关）：读复核账 / 对一个库补跑整库复核（202）。
        .route("/api/v1/rooms/audit", get(handlers::rooms_audit_get))
        .route("/api/v1/rooms/audit/run", post(handlers::rooms_audit_run))
        .route("/api/v1/rooms/audit/runs", get(handlers::audit_history))
        .route("/api/v1/rooms/audit/runs/{id}", get(handlers::audit_detail))
        .route("/api/v1/rooms/audit/runs/{id}/findings", get(handlers::audit_findings))
        .route("/api/v1/rooms/audit/runs/{id}/cancel", post(handlers::audit_cancel))
        .route("/api/v1/rooms/audit/runs/{id}/repair-plan", get(handlers::audit_repair_plan))
        .route("/api/v1/rooms/audit/runs/{id}/repair", post(handlers::audit_repair))
        .route("/api/v1/rooms/audit/runs/{id}/diff", get(handlers::audit_diff))
        // PBS 树：全量重建（202，进度看 /health.pbs）+ 逐层读取。重建进行中读接口回空并带 rebuilding。
        .route("/api/v1/pbs/rebuild", post(pbs::pbs_rebuild))
        .route("/api/v1/pbs/roots", get(pbs::pbs_roots))
        .route("/api/v1/pbs/children", get(pbs::pbs_children))
        .route("/api/v1/pbs/ancestors", get(pbs::pbs_ancestors))
        .route("/api/v1/pbs/refnos", get(pbs::pbs_refnos))
        // 运行期读取 / 热更新房间认定规则（不重启进程；改完后点「重新初始化房间模型」生效）。
        .route(
            "/api/v1/rooms/rule",
            get(handlers::rooms_rule_get).put(handlers::rooms_rule_put),
        )
        // 只读预览：按传入的房间筛选与提取规则试跑，返回候选/命中统计与房间号样本，不改动数据库与现行规则。
        .route(
            "/api/v1/rooms/rule/preview",
            post(handlers::rooms_rule_preview),
        )
        .route(
            "/api/v1/dbnums/{dbnum}/model/ensure",
            post(handlers::dbnum_model_ensure),
        )
        .route(
            "/api/v1/dbnums/{dbnum}/model/roots",
            get(handlers::dbnum_model_roots),
        )
        .route("/api/v1/query", post(handlers::query))
        // 构件 → 房间归属（spec §4.13.8）。归属口径（强度排序、子层聚合、面板在册与否）收到服务端一处：
        // 客户端自己拼 `room_relate` 图查询要靠 `pe` 记录和 `pe_owner` 边，平表化库里这两张表空或
        .route("/api/v1/element/rooms", get(handlers::element_rooms))
        .route("/api/v1/search", get(handlers::search))
        .route("/api/v1/tree/roots", get(handlers::tree_roots))
        .route("/api/v1/draft/sheets", get(draft::draft_sheets_list))
        .route("/api/v1/draft/sheets/{refno}", get(draft::draft_sheet_detail))
        .route("/api/v1/draft/sheets/{refno}/svg", get(draft::draft_sheet_svg))
        .route(
            "/api/v1/draft/sheets/{refno}/thumbnail",
            get(draft::draft_sheet_thumbnail),
        )
        .route("/api/v1/tree/children", get(handlers::tree_children))
        .route("/api/v1/tree/nouns", get(handlers::tree_nouns))
        .route("/api/v1/tree/ancestors", get(handlers::tree_ancestors))
        // 空间邻近查询（spec §4.13）：只读进程内 `GLOBAL_AABB_TREE`，十条都是 GET（`centerline` 只读库、
        // `surface-clearance` 只读库 + 磁盘网格、`rooms` 只读常驻房间模型，都不碰树；`nearby/tree` 与
        // `rooms/{refno}/tree` 是同一条流水线折成房间层级树，plant3d-web ADR 0068；`nearby/branches` 把候选
        // 折成所属 BRAN 根、再并进当前投影里的隐式管身，§4.13.7）。
        .route("/api/v1/spatial/nearby", get(handlers::spatial_nearby))
        .route(
            "/api/v1/spatial/nearby/branches",
            get(handlers::spatial_nearby_branches),
        )
        .route(
            "/api/v1/spatial/nearby/refnos",
            get(handlers::spatial_nearby_refnos),
        )
        .route(
            "/api/v1/spatial/nearby/tree",
            get(handlers::spatial_nearby_tree),
        )
        .route(
            "/api/v1/spatial/negative-nouns",
            get(handlers::spatial_negative_nouns),
        )
        .route("/api/v1/spatial/rooms", get(handlers::spatial_rooms))
        .route(
            "/api/v1/spatial/rooms/{refno}/tree",
            get(handlers::spatial_room_tree),
        )
        .route(
            "/api/v1/spatial/nearest-clearance",
            get(handlers::spatial_nearest_clearance),
        )
        .route(
            "/api/v1/spatial/centerline",
            get(handlers::spatial_centerline),
        )
        .route(
            "/api/v1/spatial/surface-clearance",
            get(handlers::spatial_surface_clearance),
        )
        .route(
            "/api/v1/spatial/point-to-surface",
            get(handlers::spatial_point_to_surface),
        )
        .route(
            "/api/v1/spatial/pipe-clearance",
            get(handlers::spatial_pipe_clearance),
        )
        .route("/api/v1/spatial/branch-structure-clearance", post(handlers::spatial_branch_structure))
        .route(
            "/api/v1/spatial/support-position",
            get(handlers::spatial_support_position),
        )
        .route(
            "/api/v1/spatial/support-panel",
            get(handlers::spatial_support_panel),
        )
        .route(
            "/api/v1/spatial/support-panel-offset",
            get(handlers::spatial_support_panel_offset),
        )
        .route(
            "/api/v1/spatial/pcla-component",
            get(handlers::spatial_pcla_component),
        )
        .route(
            "/api/v1/spatial/support-span",
            get(handlers::spatial_support_span),
        )
        .route("/api/v1/spatial/clearance-preview", post(handlers::clearance_preview))
        .route("/api/v1/spatial/clearance-capabilities", get(handlers::clearance_capabilities))
        .route("/api/v1/spatial/envelope-clearance", post(handlers::spatial_envelope))
        // 规则校验（GitHub #175）：表驱动规则的批量净距评测；`rules` 只出目录，`run` 跑评测。
        .route("/api/v1/rule-check/rules", get(handlers::rule_check_rules))
        .route("/api/v1/rule-check/run", get(handlers::rule_check_run))
        .route("/api/v1/rule-check/quick-run", post(handlers::rule_check_quick_run))
        // BRAN 拓扑链自检视图（GitHub #176）与 BRAN 规则评测（GitHub #320 / #314）。
        .route(
            "/api/v1/rule-check/bran/chain",
            get(handlers::rule_check_bran_chain),
        )
        .route(
            "/api/v1/rule-check/bran/rules",
            get(handlers::rule_check_bran_rules),
        )
        .route(
            "/api/v1/rule-check/bran/run",
            get(handlers::rule_check_bran_run),
        )
        .route(
            "/api/v1/rule-check/bran/run-all",
            get(handlers::rule_check_bran_run_all),
        )
        // 房间语义自检（GitHub #177）与房间语义规则评测（GitHub #250–#273）。
        .route("/api/v1/rule-check/rooms", get(handlers::rule_check_rooms))
        .route(
            "/api/v1/rule-check/rooms/rules",
            get(handlers::rule_check_room_rules),
        )
        .route(
            "/api/v1/rule-check/rooms/run",
            get(handlers::rule_check_room_run),
        )
        // 属性/命名/通道/桥架序列/火灾分区规则评测（GitHub #191–#284）。
        .route(
            "/api/v1/rule-check/attrs/rules",
            get(handlers::rule_check_attr_rules),
        )
        .route(
            "/api/v1/rule-check/attrs/run",
            get(handlers::rule_check_attr_run),
        )
        // 数据就绪自检与统一异步 CheckRun（GitHub #513 M3-1）。
        .route(
            "/api/v1/rule-check/readiness-audit",
            get(handlers::rule_check_readiness_audit),
        )
        .route(
            "/api/v1/rule-check/runs",
            get(handlers::rule_check_list_runs).post(handlers::rule_check_create_run),
        )
        .route(
            "/api/v1/rule-check/run-delta",
            post(handlers::rule_check_run_delta),
        )
        .route(
            "/api/v1/rule-check/runs/{run_id}",
            get(handlers::rule_check_get_run),
        )
        .route(
            "/api/v1/rule-check/runs/{run_id}/report",
            get(handlers::rule_check_report),
        )
        .route(
            "/api/v1/rule-check/runs/{run_id}/findings",
            get(handlers::rule_check_get_run_findings),
        )
        .route(
            "/api/v1/rule-check/runs/{run_id}/cancel",
            post(handlers::rule_check_cancel_run),
        )
        // 项目级版本化规则包治理（GitHub #513 M2-3）：读开放，写接口仅接受本机回环调用（由 deploy-agent 鉴权代理）。
        .merge(
            Router::new()
                .route(
                    "/api/v1/rule-check/rule-pack",
                    get(handlers::rule_check_get_rule_pack).put(handlers::rule_check_save_rule_pack),
                )
                .route(
                    "/api/v1/rule-check/rule-pack/revisions",
                    get(handlers::rule_check_list_rule_pack_revisions),
                )
                .route(
                    "/api/v1/rule-check/rule-pack/rollback",
                    post(handlers::rule_check_rollback_rule_pack),
                )
                .layer(middleware::from_fn(require_loopback_for_writes)),
        )
        // 豁免库与三维校审 3D 视点交接：复用 review_auth_middleware JWT 鉴权（GitHub #513 M2-2 / M2-4）。
        .merge(
            Router::new()
                .route(
                    "/api/v1/rule-check/waivers",
                    get(handlers::rule_check_list_waivers).post(handlers::rule_check_upsert_waiver),
                )
                .route(
                    "/api/v1/rule-check/waivers/{fingerprint}",
                    get(handlers::rule_check_get_waiver),
                )
                .route(
                    "/api/v1/rule-check/waivers/{fingerprint}/transition",
                    post(handlers::rule_check_transition_waiver),
                )
                .route(
                    "/api/v1/rule-check/findings/{run_id}/{seq}/create-review-issue",
                    post(handlers::rule_check_create_review_issue),
                )
                .layer(middleware::from_fn_with_state(
                    review::auth::REVIEW_AUTH_CONFIG.clone(),
                    review::auth::review_auth_middleware,
                )),
        )
        // 单位网格的 GLB 形态。与下面 `/assets` 的 ServeDir 是同一份 `.mesh` 的两种口径：
        // 那条给 plant-ui（原生读 rkyv），这条给浏览器（只认 glTF）。
        .route("/api/v1/meshes/{file}", get(handlers::mesh_glb))
        // 一次取一批网格（spec §4.11.4）：请求带一组键，响应是一个键一帧的二进制流。静态段 `batch`
        .route("/api/v1/meshes/batch", post(mesh_batch::meshes_batch))
        // 交付删除记录（`datacenter_delete`，plant-ui #1）的对外口：只读分页、每行附 `published`，
        // 不带 `instance_code`、不删行（spec §4.14；鉴权同本组其余 `/api/v1` 路由）。
        .route(
            "/api/v1/datacenter/deletes",
            get(handlers::datacenter_deletes),
        )
        // 同一张表按 SITE → ZONE 计数（模型中心「待删除节点」页签，spec §4.14.1）；单元一级仍走上一条。
        .route(
            "/api/v1/datacenter/deletes/tree",
            get(handlers::datacenter_delete_tree),
        )
        .route("/api/v1/dbnums", get(handlers::dbnums))
        .route(
            "/api/v1/dbnums/{dbnum}/data",
            delete(handlers::dbnum_fast_delete),
        )
        // 人工「重新解析」（2026-09-10 重新计算契约 C3）：排一条整库重建批次，清库在 worker
        .route(
            "/api/v1/dbnums/{dbnum}/data/reinitialize",
            post(handlers::dbnum_data_reinitialize),
        )
        .route(
            "/api/v1/dbnums/{dbnum}/data/above/{watermark}",
            get(handlers::dbnum_prune_above_preview),
        )
        // 层级索引表 `tree_idx`（ADR-114）：一条只读对拍，一条现在就对一遍账。都不碰 `pe`、`pe_owner` 和水位。
        .route(
            "/api/v1/dbnums/{dbnum}/tree-index",
            get(tree_index_api::dbnum_tree_index_check),
        )
        .route(
            "/api/v1/dbnums/{dbnum}/tree-index/reconcile",
            post(tree_index_api::dbnum_tree_index_reconcile),
        )
        // 部署面板「项目管理」页（ADR-108）：两条只读、一条批量人工重新解析（与上面单库那条同一条路）。
        .route("/api/v1/project/meta", get(project_meta::project_meta))
        .route(
            "/api/v1/project/meta/reinitialize",
            post(project_meta::project_meta_reinitialize),
        )
        .route(
            "/api/v1/project/meta/{dbnum}/elements",
            get(project_meta::project_meta_elements),
        )
        .route("/api/v1/trace", get(handlers::trace))
        // 落盘错误事件。`/tasks` 那份回执更全但活不过重启，这两条读 logs/，
        .route("/api/v1/batch-failures", get(handlers::batch_failures))
        .route("/api/v1/db-hex", get(db_hex::db_hex))
        .route("/api/v1/error-log", get(handlers::error_log))
        .route("/api/v1/queue", get(handlers::queue_snapshot))
        .route("/api/v1/queue/pause", post(handlers::queue_pause))
        .route("/api/v1/queue/resume", post(handlers::queue_resume))
        .route("/api/v1/ws", get(ws::ws_handler))
        // MBD 管道尺寸标注：路径是 plant3d-web `mbdV2Api.ts` 写死的契约（不在 /api/v1 下），
        .route("/api/mbd/v2/pipe/{refno}", get(mbd::mbd_v2_pipe))
        // 全标注类型的统一端点（plant3d-web#103 M7）：任意元素按 `[mbd_type_rules]` 判型、取归属对象，
        .route("/api/mbd/v2/object/{refno}", get(mbd::mbd_v2_object))
        .route("/api/mbd/v2/objects", post(mbd::mbd_v2_objects))
        .route("/api/mbd/v2/object/{refno}/preview", post(mbd::mbd_v2_preview))
        // 三维校审域：同样是 plant3d-web 写死的契约路径（reviewApi.ts），响应沿用旧端
        .merge(match &review_persistence {
            review::db::ReviewPersistence::Ready { .. } => review::router().layer(axum::Extension(review::integration::RuleModelIdentity {
                project: state.identity.project.clone(),
                mdb: state.identity.mdb.clone(),
                namespace: state.identity.namespace.clone(),
            })).nest_service(
                REVIEW_ATTACHMENTS_URL_PREFIX,
                review_attachments_service(&review_attachments_dir),
            ),
            review::db::ReviewPersistence::Refused(refusal) => review::db::refusal_router(refusal),
        })
        // 首页及完整 plant-ui WASM 包均由 plant_ui_web 提供；磁盘副本仍优先。
        // API 路由都在 fallback 之前注册，不会被静态处理吞掉。
        .route("/", get(handlers::plant_ui_web))
        .fallback(get(handlers::plant_ui_web));
    let app = history_archive::install(app, &state)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            site_access::guard,
        ))
        .layer(CompressionLayer::new())
        .layer(build_cors(cors_origins))
        .layer(TraceLayer::new_for_http())
        .with_state(state);
    // setup API（`/api/v1/setup/*`：配置读写 / 探测 / 重启）带自己的小状态，正常模式在这里
    // 合进来；设置模式（lib.rs 最小启动臂）单独用它成军。回环闸在 handler 内按对端判。
    let bound_port = addr
        .parse::<std::net::SocketAddr>()
        .ok()
        .map(|parsed| parsed.port());
    let app = app.merge(setup::router(setup::SetupCtx::new(
        "normal",
        ui_root.clone(),
        bound_port,
    )));
    // 协同控制面只在正常启动臂上挂。设置模式不起中继、也不挂这组路由。
    #[cfg(feature = "collab_relay")]
    let app = {
        let ctx = collab::CollabCtx::from_process();
        ctx.relay.spawn_resume();
        app.merge(collab::router(ctx))
    };

    // 交接窗口内重试绑定：restart 口的父进程还有零点几秒才交出端口。
    if let Some(ready) = ready {
        let _ = ready.send(());
    }
    let ui_url = plant_ui_url(public_addr);
    println!("plant-ui 网页: {ui_url}");
    maybe_open_plant_ui(&ui_url);
    println!(
        "Web 服务已启动: 监听 http://{addr}/api/v1；对外 http://{public_addr}/api/v1 \
         （http_api_addr / http_public_addr）"
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}

pub(crate) fn public_http_addr(bind_addr: &str, configured: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|addr| !addr.is_empty() && addr.parse::<std::net::SocketAddr>().is_ok())
        .map(str::to_owned)
        .unwrap_or_else(|| setup::browser_facing(bind_addr))
}

fn plant_ui_url(public_addr: &str) -> String {
    format!("http://{public_addr}/")
}

const OPEN_BROWSER_ENV: &str = "AIOS_OPEN_BROWSER";

fn parse_open_browser(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn packaged_runtime_layout(root: &Path) -> bool {
    root.join("DbOption.toml").is_file() && root.join("web/pkg/rs-plant_bg.wasm").is_file()
}

fn should_open_plant_ui() -> bool {
    if let Ok(value) = std::env::var(OPEN_BROWSER_ENV)
        && let Some(enabled) = parse_open_browser(&value)
    {
        return enabled;
    }
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .is_some_and(|root| packaged_runtime_layout(&root))
}

/// 打包后的 Windows 运行包直接启动 `aios-database.exe` 时，默认拉起 plant-ui。
/// 开发构建与服务器部署不在包布局里，默认不打开；显式
pub(crate) fn maybe_open_plant_ui(url: &str) {
    if !should_open_plant_ui() {
        return;
    }
    let url = url.to_owned();
    let _ = std::thread::Builder::new()
        .name("open-plant-ui".into())
        .spawn(move || {
            // listener 已经绑定，但 axum::serve 还差一次调度；稍等再交给浏览器。
            std::thread::sleep(std::time::Duration::from_millis(350));
            if let Err(error) = open_system_browser(&url) {
                eprintln!("[warn] 无法自动打开 plant-ui（{url}）：{error}");
            }
        });
}

#[cfg(target_os = "windows")]
fn open_system_browser(url: &str) -> std::io::Result<()> {
    std::process::Command::new("cmd.exe")
        .args(["/C", "start", "", url])
        .spawn()
        .map(|_| ())
}

#[cfg(target_os = "macos")]
fn open_system_browser(url: &str) -> std::io::Result<()> {
    std::process::Command::new("open")
        .arg(url)
        .spawn()
        .map(|_| ())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn open_system_browser(url: &str) -> std::io::Result<()> {
    std::process::Command::new("xdg-open")
        .arg(url)
        .spawn()
        .map(|_| ())
}

fn resolve_asset_root() -> PathBuf {
    // 解析规则住在 `options` 里：校审附件目录（`options::review_attachments_dir`）要跟
    // `/assets` 指向同一个根，两处各写一遍迟早会分家——那种分家的症状是附件传得上去、
    aios_database::options::asset_root()
}

/// 校审附件的静态 URL 前缀。plant3d-web 写死了它，落库的 `download_url` 里也带着它
/// （旧端 `web_server/mod.rs:1434`），**逐字不可变**，因此是常量不是配置项。
const REVIEW_ATTACHMENTS_URL_PREFIX: &str = "/files/review_attachments";

/// 附件目录不存在就先建出来，让「上传前先下载一次」这种顺序也拿得到 404 而不是 500。
/// 只在资源根已经存在时建：资源根缺失本身是一种降级（`static_assets = false`，`/health`
fn prepare_review_attachments_dir(asset_root: &Path, attachments_dir: &Path) {
    if attachments_dir.is_dir() {
        return;
    }
    if !asset_root.is_dir() && attachments_dir.starts_with(asset_root) {
        log::warn!(
            "校审附件目录 {} 的上级资源目录不存在，先不创建；首次上传时由上传路径自己建",
            attachments_dir.display()
        );
        return;
    }
    if let Err(error) = std::fs::create_dir_all(attachments_dir) {
        log::warn!(
            "创建校审附件目录 {} 失败（上传时会再试一次）：{error}",
            attachments_dir.display()
        );
    }
}

/// `/files/review_attachments/*` 的静态服务。
/// 形态照抄旧端（`web_server/mod.rs:1433-1437`）：`ServeDir` 外面压一层响应头中间件。
/// 那一层不是装饰——`ServeDir` 只认磁盘文件名，而磁盘文件名是 `att-<uuid>.<ext>`，
fn review_attachments_service(dir: &Path) -> Router {
    Router::new()
        .fallback_service(ServeDir::new(dir))
        .layer(middleware::from_fn(attachment_response_headers))
}

/// 附件响应头：恒定 `nosniff`，成功时按查询串补 `Content-Disposition`（旧端
/// `attachment_response_headers_middleware`）。
async fn attachment_response_headers(
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    let uri = request.uri().clone();
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );

    if response.status().is_success() {
        let stored_name = uri.path().rsplit('/').next().unwrap_or_default();
        if !stored_name.is_empty() {
            let disposition =
                build_attachment_content_disposition(stored_name, uri.query().unwrap_or_default());
            if let Ok(value) = HeaderValue::from_str(&disposition) {
                response
                    .headers_mut()
                    .insert(header::CONTENT_DISPOSITION, value);
            }
        }
    }

    response
}

/// 附件显示名长度上限（字符数）；超长的一律回退到磁盘文件名。
const ATTACHMENT_DISPLAY_NAME_MAX_CHARS: usize = 120;

/// `ServeDir` 会忽略查询串，这里自行取出并做百分号解码（`+` 按表单编码约定还原为空格）。
fn attachment_query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        if name != key {
            return None;
        }
        urlencoding::decode(&value.replace('+', " "))
            .ok()
            .map(|decoded| decoded.into_owned())
    })
}

fn attachment_extension_lower(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
}

/// 解析客户端请求的显示文件名。
fn resolve_attachment_display_name(stored_name: &str, requested: Option<&str>) -> String {
    let Some(raw) = requested else {
        return stored_name.to_string();
    };

    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '/' | '\\' | '"' => '_',
            other => other,
        })
        .collect();
    let cleaned = cleaned.trim();

    if cleaned.is_empty() || cleaned.chars().count() > ATTACHMENT_DISPLAY_NAME_MAX_CHARS {
        return stored_name.to_string();
    }
    if attachment_extension_lower(cleaned) != attachment_extension_lower(stored_name) {
        return stored_name.to_string();
    }

    cleaned.to_string()
}

/// 组装 `Content-Disposition`：ASCII 回退名 + RFC 5987 的 `filename*`，兼顾中文名与老浏览器。
fn build_attachment_content_disposition(stored_name: &str, query: &str) -> String {
    let force_download = matches!(
        attachment_query_param(query, "download").as_deref(),
        Some("1") | Some("true")
    );
    let display_name = resolve_attachment_display_name(
        stored_name,
        attachment_query_param(query, "name").as_deref(),
    );

    let ascii_fallback: String = display_name
        .chars()
        .map(|c| {
            if c == ' ' || (c.is_ascii_graphic() && c != '"' && c != '\\') {
                c
            } else {
                '_'
            }
        })
        .collect();

    format!(
        "{}; filename=\"{}\"; filename*=UTF-8''{}",
        if force_download {
            "attachment"
        } else {
            "inline"
        },
        ascii_fallback,
        urlencoding::encode(&display_name)
    )
}

/// CORS 策略：未配置或包含 `*` 时放开（开发期）；否则按 origin 白名单。
fn build_cors(origins: Option<Vec<String>>) -> CorsLayer {
    match origins {
        None => CorsLayer::permissive().expose_headers(SCRUB_EXPOSED_HEADERS),
        Some(list) if list.iter().any(|o| o == "*") => {
            CorsLayer::permissive().expose_headers(SCRUB_EXPOSED_HEADERS)
        }
        Some(list) => {
            let parsed: Vec<HeaderValue> = list
                .iter()
                .filter_map(|o| o.parse::<HeaderValue>().ok())
                .collect();
            CorsLayer::new()
                .allow_origin(parsed)
                .allow_methods(Any)
                .allow_headers(Any)
                .expose_headers(SCRUB_EXPOSED_HEADERS)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> ServiceIdentity {
        ServiceIdentity::new("AvevaMarineSample", "ALL", "1516")
    }

    #[test]
    fn service_identity_accepts_legacy_defaults_and_canonical_mdb() {
        let identity = identity();

        assert_eq!(identity.mdb, "/ALL");
        assert!(identity.validate(None, None, None).is_ok());
        assert!(
            identity
                .validate(Some("AvevaMarineSample"), Some("ALL"), Some("1516"))
                .is_ok()
        );
    }

    #[test]
    fn a_missing_asset_dir_degrades_instead_of_killing_the_service() {
        let source = include_str!("lib.rs");
        let body = source
            .split_once("async fn serve_with_ready(")
            .expect("serve 必须存在")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("serve 之后是 resolve_asset_root").0;
        assert!(
            !body.contains("bail!("),
            "serve 不得因资源目录缺失终止服务，REST/WS 必须照常启动"
        );
        assert!(
            body.contains("static_assets"),
            "降级必须通过 static_assets 旗子暴露给 /health"
        );
    }

    #[test]
    fn service_identity_rejects_each_explicit_mismatch() {
        let identity = identity();
        for error in [
            identity.validate(Some("OtherProject"), None, None),
            identity.validate(None, Some("/OTHER"), None),
            identity.validate(None, None, Some("9999")),
        ] {
            let error = error.expect_err("explicit mismatch must be rejected");
            assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(error.code, "identity_mismatch");
        }
    }

    #[test]
    fn model_subtree_delete_uses_delete_method_and_query_handler() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        assert!(
            serve.contains(
                ".route(\n            \"/api/v1/model/subtree\",\n            delete(handlers::model_delete_subtree),\n        )"
            ),
            "model subtree cleanup must be a DELETE route: {serve}"
        );
    }

    #[test]
    fn direct_tree_routes_are_read_only_get_endpoints() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        for route in [
            ".route(\"/api/v1/tree/roots\", get(handlers::tree_roots))",
            ".route(\"/api/v1/tree/children\", get(handlers::tree_children))",
            ".route(\"/api/v1/tree/nouns\", get(handlers::tree_nouns))",
            ".route(\"/api/v1/tree/ancestors\", get(handlers::tree_ancestors))",
        ] {
            assert!(
                serve.contains(route),
                "missing direct tree GET route: {route}"
            );
        }
    }

    /// + `surface-clearance`（plant3d-web 2026-09-17 构件到墙计划 §5）+ `rooms`（§4.13.4，plant3d-web ADR 0067）
    /// + `nearby/tree` / `rooms/{refno}/tree`（§4.13.5 / §4.13.6，plant3d-web ADR 0068）
    #[test]
    fn spatial_routes_stay_read_only_with_envelope_and_branch_body_queries() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        // `nearby/branches` 按路径与 handler 两段断言，不钉 `.route(...)` 的单行形态：
        // rustfmt 会把这条折成三行，钉形态会让「只是重排缩进」也报红。
        assert!(
            serve.contains("\"/api/v1/spatial/nearby/branches\"")
                && serve.contains("get(handlers::spatial_nearby_branches)"),
            "missing spatial GET route: nearby/branches"
        );
        for route in [
            ".route(\"/api/v1/spatial/nearby\", get(handlers::spatial_nearby))",
            "\"/api/v1/spatial/nearby/refnos\",\n            get(handlers::spatial_nearby_refnos)",
            "\"/api/v1/spatial/nearby/tree\",\n            get(handlers::spatial_nearby_tree)",
            "\"/api/v1/spatial/negative-nouns\",\n            get(handlers::spatial_negative_nouns)",
            "\"/api/v1/spatial/nearest-clearance\",\n            get(handlers::spatial_nearest_clearance)",
            "\"/api/v1/spatial/centerline\",\n            get(handlers::spatial_centerline)",
            "\"/api/v1/spatial/surface-clearance\",\n            get(handlers::spatial_surface_clearance)",
            "\"/api/v1/spatial/point-to-surface\",\n            get(handlers::spatial_point_to_surface)",
            "\"/api/v1/spatial/pipe-clearance\",\n            get(handlers::spatial_pipe_clearance)",
            ".route(\"/api/v1/spatial/rooms\", get(handlers::spatial_rooms))",
            "\"/api/v1/spatial/rooms/{refno}/tree\",\n            get(handlers::spatial_room_tree)",
        ] {
            assert!(serve.contains(route), "missing spatial GET route: {route}");
        }
        for suffix in ["support-position", "support-panel", "support-panel-offset", "pcla-component", "support-span"] {
            assert!(serve.contains(&format!("\"/api/v1/spatial/{suffix}\"")));
            assert!(serve.contains(&format!("get(handlers::spatial_{})", suffix.replace('-', "_"))));
        }
        // 包络姿态和分批沿线测量使用只读 POST，其余空间端点继续限制为 GET。
        assert!(serve.contains("\"/api/v1/spatial/envelope-clearance\", post(handlers::spatial_envelope)"));
        assert_eq!(serve.matches("post(handlers::spatial_envelope)").count(), 1);
        assert_eq!(serve.matches("post(handlers::spatial_branch_structure)").count(), 1);
        assert!(
            !serve.replace("post(handlers::spatial_envelope)", "").replace("post(handlers::spatial_branch_structure)", "").contains("post(handlers::spatial_")
                && !serve.contains("delete(handlers::spatial_"),
            "spatial routes must stay read-only"
        );
    }

    #[test]
    fn the_ensure_path_is_an_alias_of_generate() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        assert!(
            serve.contains("\"/api/v1/model/generate\", post(handlers::model_generate)"),
            "generate route must exist"
        );
        assert!(
            serve.contains("\"/api/v1/model/ensure\", post(handlers::model_ensure)"),
            "ensure alias must stay for one version"
        );
    }

    #[test]
    fn model_versions_route_is_a_single_read_only_get() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        assert!(
            serve.contains("\"/api/v1/model/versions\", get(handlers::model_versions)"),
            "model versions route must be a plain GET"
        );
        assert_eq!(
            serve.matches("/api/v1/model/versions").count(),
            1,
            "exactly one versions route"
        );
        for forbidden in [
            "/api/v1/model/diff",
            "/api/model-version",
            "compare-readiness",
            "/releases",
        ] {
            assert!(!serve.contains(forbidden), "no {forbidden} route in this service");
        }
    }

    #[test]
    fn node_model_status_is_a_single_read_only_get() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        assert!(
            serve.contains(
                "\"/api/v1/node/model-status\",\n            get(node_model_status::node_model_status),"
            ),
            "node model status must be a plain GET: {serve}"
        );
        assert_eq!(
            serve.matches("/api/v1/node/model-status").count(),
            1,
            "exactly one node model status route"
        );
    }

    #[test]
    fn residue_preview_route_has_no_delete_method() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        let route = serve
            .split_once("\"/api/v1/dbnums/{dbnum}/data/above/{watermark}\",")
            .expect("residue preview route must exist").1.split_once("),").expect("route terminator").0;
        assert!(
            route.contains("get(handlers::dbnum_prune_above_preview"),
            "{route}"
        );
        assert!(
            !route.contains(".delete("),
            "residue route must be read-only: {route}"
        );
    }

    #[test]
    fn mesh_glb_is_a_read_only_get_route_under_api_v1() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        assert!(
            serve.contains(".route(\"/api/v1/meshes/{file}\", get(handlers::mesh_glb))"),
            "missing mesh GLB GET route: {serve}"
        );
    }

    #[test]
    fn mesh_batch_is_a_post_route_beside_the_single_mesh_get() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        let single = serve
            .find(".route(\"/api/v1/meshes/{file}\", get(handlers::mesh_glb))")
            .expect("单个网格的 GET 路由必须还在");
        let batch = serve
            .find(".route(\"/api/v1/meshes/batch\", post(mesh_batch::meshes_batch))")
            .expect("missing mesh batch POST route");
        assert!(single < batch, "打包路由挂在单个路由之后: {serve}");
    }

    #[test]
    fn dbnum_model_ensure_and_roots_use_their_fixed_http_methods() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        assert!(serve.contains(
            "\"/api/v1/dbnums/{dbnum}/model/ensure\",\n            post(handlers::dbnum_model_ensure)"
        ));
        assert!(serve.contains(
            "\"/api/v1/dbnums/{dbnum}/model/roots\",\n            get(handlers::dbnum_model_roots)"
        ));
    }

    #[test]
    fn plant_ui_web_is_the_last_fallback_after_api_routes() {
        let source = include_str!("lib.rs");
        let serve = source
            .split_once("async fn serve_with_ready(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution").0;
        let api = serve
            .find(".route(\"/api/v1/health\", get(handlers::health))")
            .expect("health route must exist");
        let fallback = serve
            .find(".fallback(get(handlers::plant_ui_web))")
            .expect("plant-ui web fallback must exist");
        assert!(api < fallback, "API routes must win over the web fallback");
    }

    #[test]
    fn review_router_is_merged_before_layers_and_the_web_fallback() {
        let serve = serve_body();
        let review = serve
            .find("review::router()")
            .expect("review router must be merged into the app");
        let cors = serve
            .find(".layer(build_cors(cors_origins))")
            .expect("cors layer must exist");
        let fallback = serve
            .find(".fallback(get(handlers::plant_ui_web))")
            .expect("plant-ui web fallback must exist");
        assert!(review < cors, "review router must be merged before the CORS layer");
        assert!(review < fallback, "review router must be merged before the web fallback");
    }

    /// issue #59：服务起来就挂上强制范围重生成的启动续跑，解根用 `AppState` 里那份 `direct_tree`。
    #[test]
    fn serving_starts_the_scope_regeneration_resume_on_the_shared_tree() {
        let serve = serve_body();
        let state_at = serve.find("let state = AppState {").expect("state");
        let resume_at = serve
            .find("model_scope_regen::resume_pending(")
            .expect("resume is spawned");
        assert!(state_at < resume_at, "{serve}");
        assert!(serve.contains("state.direct_tree.clone()"), "{serve}");
    }

    fn serve_body() -> &'static str {
        include_str!("lib.rs")
            .split_once("pub async fn serve(")
            .expect("serve must exist")
            .1
            .split_once("\nfn resolve_asset_root")
            .expect("router must end before asset resolution")
            .0
    }

    #[test]
    fn review_attachments_are_served_under_the_frozen_url_prefix() {
        assert_eq!(REVIEW_ATTACHMENTS_URL_PREFIX, "/files/review_attachments");

        let serve = serve_body();
        let nest = serve
            .find("REVIEW_ATTACHMENTS_URL_PREFIX,")
            .expect("附件 ServeDir 必须挂进主 Router");
        assert!(
            serve.contains("review_attachments_service(&review_attachments_dir)"),
            "附件目录必须来自 options::review_attachments_dir，不许在这里另写一份路径：{serve}"
        );
        assert!(
            serve.contains("aios_database::options::review_attachments_dir()"),
            "附件目录解析只有一个出处：{serve}"
        );
        let cors = serve
            .find(".layer(build_cors(cors_origins))")
            .expect("cors layer must exist");
        assert!(nest < cors, "附件静态服务也要被 CORS 覆盖");
    }

    #[test]
    fn the_review_domain_is_refused_when_the_store_cannot_survive_a_restart() {
        let serve = serve_body();
        assert!(
            serve.contains("let review_persistence = review::db::review_persistence();"),
            "挂路由之前必须先判一次落点：{serve}"
        );
        assert!(
            serve.contains("review::db::ReviewPersistence::Refused(refusal) => review::db::refusal_router(refusal)"),
            "拒绝那一臂必须挂拒绝路由（503 + 原因），不许退化成照常挂业务路由：{serve}"
        );
        assert!(
            serve.contains("log::error!(\"{banner}\")"),
            "拒绝必须进日志，不能只打在 stdout：{serve}"
        );
    }

    #[tokio::test]
    async fn serving_an_attachment_restores_its_display_name_and_blocks_sniffing() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let dir = tempfile::tempdir().expect("temp attachment dir");
        std::fs::write(dir.path().join("att-1.pdf"), b"%PDF-1.7 probe").expect("write fixture");
        let service = review_attachments_service(dir.path());

        let response = service
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/att-1.pdf?name=%E7%8E%B0%E5%9C%BA%E4%BA%91%E7%BA%BF.pdf")
                    .body(Body::empty()).expect("request"),
            )
            .await
            .expect("service answers");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|value| value.to_str().ok()),
            Some("nosniff")
        );
        let disposition = response
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .expect("Content-Disposition");
        assert!(disposition.starts_with("inline;"), "{disposition}");
        assert!(
            disposition.contains("filename*=UTF-8''"),
            "中文名要靠 RFC 5987 那一格带出去：{disposition}"
        );
        let missing = service
            .oneshot(
                Request::builder()
                    .uri("/att-nope.pdf")
                    .body(Body::empty()).expect("request"),
            )
            .await
            .expect("service answers");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    /// 显示名来自查询串，等于来自外部输入：扩展名对不上就回退磁盘名（别让 .pdf 的
    #[test]
    fn the_attachment_display_name_is_sanitised_before_it_reaches_the_header() {
        let disposition = build_attachment_content_disposition("att-1.pdf", "name=%E5%9B%BE.pdf");
        assert!(disposition.starts_with("inline;"), "{disposition}");
        assert!(
            disposition.contains("filename*=UTF-8''%E5%9B%BE.pdf"),
            "{disposition}"
        );

        let forced = build_attachment_content_disposition("att-1.pdf", "download=1&name=a.pdf");
        assert!(forced.starts_with("attachment;"), "{forced}");

        assert_eq!(
            resolve_attachment_display_name("att-1.pdf", Some("payload.exe")),
            "att-1.pdf",
            "扩展名对不上必须回退磁盘名"
        );
        assert_eq!(
            resolve_attachment_display_name("att-1.pdf", Some("  ")),
            "att-1.pdf"
        );
        assert_eq!(
            resolve_attachment_display_name("att-1.pdf", Some(&format!("{}.pdf", "x".repeat(200)))),
            "att-1.pdf"
        );
        assert_eq!(
            resolve_attachment_display_name("att-1.pdf", Some("a/b\\c\".pdf")),
            "a_b_c_.pdf",
            "路径分隔符与引号要被换掉，防响应头注入"
        );
        assert_eq!(
            resolve_attachment_display_name("att-1.pdf", None),
            "att-1.pdf"
        );
    }

    #[test]
    fn public_http_address_is_separate_from_the_bind_address() {
        assert_eq!(
            public_http_addr("0.0.0.0:8022", Some("192.168.1.5:8022")),
            "192.168.1.5:8022"
        );
        assert_eq!(public_http_addr("0.0.0.0:8022", None), "127.0.0.1:8022");
        assert_eq!(
            public_http_addr("0.0.0.0:8022", Some("not-an-address")),
            "127.0.0.1:8022"
        );
        assert_eq!(plant_ui_url("192.168.1.5:8022"), "http://192.168.1.5:8022/");
    }

    #[test]
    fn missing_http_api_address_uses_legacy_then_safe_default() {
        assert_eq!(
            effective_http_api_addr(Some(" 0.0.0.0:8022 "), "127.0.0.1:9099"),
            "0.0.0.0:8022"
        );
        assert_eq!(
            effective_http_api_addr(None, " 192.168.1.9:9099 "),
            "192.168.1.9:9099"
        );
        assert_eq!(effective_http_api_addr(Some("   "), ""), DEFAULT_HTTP_API_ADDR);
    }

    #[tokio::test]
    async fn automatic_http_port_skips_an_occupied_address_without_releasing_the_socket() {
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let requested = occupied.local_addr().unwrap();
        let selected = bind_http_address(&requested.to_string(), true)
            .await
            .unwrap();
        let actual = selected.local_addr().unwrap();
        assert_eq!(actual.ip(), requested.ip());
        assert_ne!(actual.port(), requested.port());
        assert_ne!(actual.port(), 0);
        assert!(tokio::net::TcpListener::bind(actual).await.is_err());
        let connection = tokio::net::TcpStream::connect(actual).await.unwrap();
        let _accepted = selected.accept().await.unwrap();
        drop(connection);
    }

    #[tokio::test]
    async fn explicit_http_port_remains_strict() {
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let error = bind_http_address(&occupied.local_addr().unwrap().to_string(), false)
            .await
            .unwrap_err();
        assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::AddrInUse);
    }

    #[tokio::test]
    async fn automatic_http_binding_does_not_hide_invalid_addresses() {
        assert!(
            bind_http_address("127.0.0.1:not-a-port", true)
                .await
                .is_err()
        );
    }

    #[test]
    fn query_errors_have_stable_http_statuses() {
        for (code, status) in [
            ("INVALID_ARGUMENT", StatusCode::BAD_REQUEST),
            ("NOT_FOUND", StatusCode::NOT_FOUND),
            ("UPDATING", StatusCode::CONFLICT),
            ("ATTR_NOT_APPLICABLE", StatusCode::UNPROCESSABLE_ENTITY),
            ("CHAIN_INCOMPLETE", StatusCode::UNPROCESSABLE_ENTITY),
            ("DB_UNAVAILABLE", StatusCode::SERVICE_UNAVAILABLE),
            ("SOURCE_UNAVAILABLE", StatusCode::SERVICE_UNAVAILABLE),
            ("E3D_SESSION_FAILED", StatusCode::SERVICE_UNAVAILABLE),
            ("TIMEOUT", StatusCode::GATEWAY_TIMEOUT),
            ("PARSE_ERROR", StatusCode::INTERNAL_SERVER_ERROR),
            ("INTERNAL", StatusCode::INTERNAL_SERVER_ERROR),
        ] {
            let error = ApiError::from_query(QueryError {
                code,
                message: "fixture".into(),
            });
            assert_eq!(error.status, status, "{code}");
        }
    }

    #[test]
    fn a_deleted_direct_element_is_not_an_internal_server_error() {
        let error = ApiError::from_domain(anyhow::Error::new(
            aios_database::e3d_direct::direct_store::DirectStoreError::NoSuchElement {
                refno: "24384_26291".into(),
                dbnum: 8000,
                sesno: Some(302),
            },
        ));
        assert_eq!(error.status, StatusCode::NOT_FOUND);
        assert_eq!(error.code, "not_found");
        assert!(error.message.contains("24384_26291"));
    }

    #[test]
    fn overlay_rejection_is_retryable_service_unavailable() {
        let error = ApiError::from_domain(anyhow::Error::new(
            aios_database::model::memory_store::OverlayRejected,
        ));
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.code, "overlay_rejected");
        let response = error.into_response();
        assert_eq!(response.headers().get(axum::http::header::RETRY_AFTER), Some(&HeaderValue::from_static("2")));
    }

    #[test]
    fn settled_dependency_database_missing_is_unprocessable_not_retryable() {
        let host = aios_database::runtime_exec::increment_host::IncrementHost::for_tests();
        host.mark_data_ready_without_manifest();
        let error = ApiError::from_domain_on(
            &host,
            anyhow::Error::new(
                aios_database::e3d_direct::direct_store::DirectStoreError::NoFileForDbnum {
                    dbnum: 6001,
                },
            ),
        );
        assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(error.code, "dependency_file_missing");
    }

    /// `tree/children?refno=1/1`（dbnum 1 不在本 MDB）曾回 500 `internal`：解出的库不在
    #[test]
    fn a_refno_outside_the_mdb_is_not_found_not_an_internal_server_error() {
        let error = ApiError::from_domain(anyhow::Error::new(
            aios_database::e3d_direct::direct_store::DirectStoreError::DbNotInMdb {
                dbnum: 1,
                refno: "1_1".into(),
            },
        ));
        assert_eq!(error.status, StatusCode::NOT_FOUND);
        assert_eq!(error.code, "not_found");
        assert!(error.message.contains("dbnum 1"), "{}", error.message);
    }

    #[test]
    fn only_loading_room_conflicts_suggest_a_retry() {
        for code in ["room_init_loading", "room_init_degraded", "room_init_blocked"] {
            let response = ApiError::coded(StatusCode::CONFLICT, code, "room").into_response();
            assert_eq!(response.status(), StatusCode::CONFLICT);
            let retry = response.headers().get(axum::http::header::RETRY_AFTER);
            if code == "room_init_loading" {
                assert_eq!(retry, Some(&HeaderValue::from_static("2")));
            } else {
                assert!(retry.is_none());
            }
        }
    }

    #[test]
    fn a_dependency_database_still_being_ingested_is_retryable_not_internal() {
        let error = ApiError::from_domain(anyhow::Error::new(
            aios_database::e3d_direct::direct_store::DirectStoreError::NoFileForDbnum { dbnum: 6001 },
        ));
        assert_eq!(error.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.code, "dependency_db_initializing");
        assert_eq!(
            error
                .detail
                .as_ref()
                .and_then(|detail| detail["dbnum"].as_i64()),
            Some(6001),
            "点名是哪个库，客户端不必从 message 里抠数字"
        );
        let response = error.into_response();
        assert_eq!(response.headers().get(axum::http::header::RETRY_AFTER), Some(&HeaderValue::from_static("2")));
    }

    #[test]
    fn version_table_source_changed_maps_to_retryable_503_while_missing_session_stays_404() {
        let changing = handlers::unit_versions_error(
            aios_database::history::unit_versions::UnitVersionsError::new(
                "SOURCE_CHANGED",
                "打开 dbnum 8000 会话 1200 时库文件正在写入，请稍后重试",
            ),
        );
        assert_eq!(changing.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(changing.code, "SOURCE_CHANGED");
        let changing_resp = changing.into_response();
        assert_eq!(changing_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(changing_resp.headers().get(axum::http::header::RETRY_AFTER), Some(&HeaderValue::from_static("2")));
        let missing = handlers::unit_versions_error(
            aios_database::history::unit_versions::UnitVersionsError::new(
                "SESSION_NOT_FOUND",
                "以会话 9999 打开 dbnum 8000 失败: session 9999 not found",
            ),
        );
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        let missing_resp = missing.into_response();
        assert_eq!(missing_resp.status(), StatusCode::NOT_FOUND);
        assert!(missing_resp.headers().get(axum::http::header::RETRY_AFTER).is_none());
    }

    #[test]
    fn a_dependency_file_of_the_wrong_database_is_not_retryable() {
        let error = ApiError::from_domain(anyhow::Error::new(
            aios_database::e3d_direct::direct_store::DirectStoreError::DbNumberMismatch {
                dbnum: 6001,
                actual: 6002,
                file: std::path::PathBuf::from("/p/cata6001"),
            },
        ));
        assert_eq!(error.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(error.code, "dependency_file_mismatch");
        let detail = error.detail.clone().expect("带 detail");
        assert_eq!(detail["dbnum"].as_i64(), Some(6001));
        assert_eq!(detail["actual_dbnum"].as_i64(), Some(6002));
        assert!(error.into_response().headers().get(axum::http::header::RETRY_AFTER).is_none(), "确定性失败不许承诺一个重试时刻");
    }

    #[test]
    fn an_invalid_refno_is_not_found_not_an_internal_server_error() {
        let error = ApiError::from_domain(anyhow::Error::new(
            aios_database::e3d_direct::direct_store::DirectStoreError::InvalidRefNo {
                refno: "0_0".into(),
            },
        ));
        assert_eq!(error.status, StatusCode::NOT_FOUND);
        assert_eq!(error.code, "not_found");
    }

    /// 其余 `DirectStoreError`（文件被换 / 抽取失败 / 锁毒化…）仍是 500：它们不是「不存在」，
    #[test]
    fn other_direct_store_errors_stay_internal() {
        for error in [
            aios_database::e3d_direct::direct_store::DirectStoreError::FileReplaced {
                dbnum: 8000,
                file: std::path::PathBuf::from("ams8000_0001"),
            },
            aios_database::e3d_direct::direct_store::DirectStoreError::Extract {
                refno: "24384_42".into(),
                detail: "unexpected page".into(),
            },
            aios_database::e3d_direct::direct_store::DirectStoreError::Poisoned { slot: "sessions" },
        ] {
            let error = ApiError::from_domain(anyhow::Error::new(error));
            assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(error.code, "internal");
        }
    }

    /// 落 409 `unsupported`，与 rooms_rebuild 同码。
    #[test]
    fn a_disabled_full_rebuild_is_a_409_unsupported_not_a_500() {
        let error = ApiError::from_domain(anyhow::Error::new(
            aios_database::runtime_exec::model_rebuild::ModelFullRebuildDisabled,
        ));
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert_eq!(error.code, "unsupported");
        assert!(
            error.message.contains("model_full_rebuild_enabled=false"),
            "要点名是哪个开关: {}",
            error.message
        );
    }
}

/// 顺序执行 `aios-database` 两阶段引导，并在进入运行时循环前绑定 HTTP 服务端口。
pub async fn run_server(
    overrides: aios_database::runtime_exec::increment_host::IncrementCliOverrides,
) -> anyhow::Result<()> {
    let base = aios_database::bootstrap::prepare_process_bootstrap(
        None,
        overrides,
        setup::handoff_deadline(),
    )?;
    if let Some(reason) = setup::setup_mode_reason(&base.db_option) {
        return setup::run_setup_mode(reason).await;
    }
    let prepared = aios_database::bootstrap::prepare_host_runtime(base).await?;
    let stage = aios_database::bootstrap::startup_step_begin(
        "http",
        if matches!(
            prepared,
            aios_database::bootstrap::PreparedRuntime::ReadThrough(_)
        ) {
            "绑定 HTTP 监听地址并起 Web 服务 enabled=true"
        } else {
            "绑定 HTTP 监听地址并起 Web 服务（bind 失败就地失败）"
        },
    );
    let web_task = start_configured(prepared.manager())
        .await
        .map_err(|error| anyhow::anyhow!("HTTP 服务绑定失败: {error:#}"))?;
    aios_database::bootstrap::startup_step_done("http", stage, "");
    let ext = aios_database::get_db_option_ext();
    let addr = effective_http_api_addr(ext.http_api_addr.as_deref(), &ext.server_release_ip);
    let public = public_http_addr(&addr, ext.http_public_addr.as_deref());
    let banner_line = format!("  HTTP API：http://{public}/api/v1（监听 {addr}）");
    prepared.run(Some(banner_line), Some(web_task)).await
}
