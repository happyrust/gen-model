use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use aios_database::runtime_exec::increment_host::IncrementHost;
#[cfg(test)]
pub(crate) use aios_database::runtime_exec::runtime_status::{
    HealthCensusCache, health_census_section, health_status,
};

use crate::{ApiError, AppState};
use super::*;

/// `plant-ui/web/public` 的发布包。资源保持在相邻的 plant-ui 工作树中，由
/// `build-wasm.ps1` 生成；`include_bytes!` 使最终的 aios-database 不再依赖该目录。
pub(crate) struct EmbeddedWebAsset {
    pub(crate) path: &'static str,
    pub(crate) content_type: &'static str,
    pub(crate) bytes: &'static [u8],
}

pub(crate) const PLANT_UI_WEB: &[EmbeddedWebAsset] = &[
    EmbeddedWebAsset {
        path: "index.html",
        content_type: "text/html; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/index.html"),
    },
    EmbeddedWebAsset {
        path: "config.example.json",
        content_type: "application/json; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/config.example.json"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant.js"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant.d.ts",
        content_type: "text/plain; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant.d.ts"),
    },
    EmbeddedWebAsset {
        path: "pkg/first-frame.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/first-frame.js"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant-webgl2.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant-webgl2.js"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant-webgl2.d.ts",
        content_type: "text/plain; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant-webgl2.d.ts"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant-webgpu.js",
        content_type: "text/javascript; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant-webgpu.js"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant-webgpu.d.ts",
        content_type: "text/plain; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant-webgpu.d.ts"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant-webgpu_bg.wasm",
        content_type: "application/wasm",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant-webgpu_bg.wasm"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant-webgpu_bg.wasm.d.ts",
        content_type: "text/plain; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant-webgpu_bg.wasm.d.ts"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant_bg.wasm",
        content_type: "application/wasm",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant_bg.wasm"),
    },
    EmbeddedWebAsset {
        path: "pkg/rs-plant_bg.wasm.d.ts",
        content_type: "text/plain; charset=utf-8",
        bytes: include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant_bg.wasm.d.ts"),
    },
    EmbeddedWebAsset {
        path: "assets/fonts/AlibabaPuHuiTi-2-55-Regular.ttf",
        content_type: "font/ttf",
        bytes: include_bytes!(
            "../../../../../plant-ui/web/public/assets/fonts/AlibabaPuHuiTi-2-55-Regular.ttf"
        ),
    },
    EmbeddedWebAsset {
        path: "assets/fonts/AlibabaPuHuiTi-2-65-Medium.ttf",
        content_type: "font/ttf",
        bytes: include_bytes!(
            "../../../../../plant-ui/web/public/assets/fonts/AlibabaPuHuiTi-2-65-Medium.ttf"
        ),
    },
    EmbeddedWebAsset {
        path: "assets/fonts/AlibabaPuHuiTi-2-75-SemiBold.ttf",
        content_type: "font/ttf",
        bytes: include_bytes!(
            "../../../../../plant-ui/web/public/assets/fonts/AlibabaPuHuiTi-2-75-SemiBold.ttf"
        ),
    },
    EmbeddedWebAsset {
        path: "assets/textures/viewport-placeholder.jpg",
        content_type: "image/jpeg",
        bytes: include_bytes!(
            "../../../../../plant-ui/web/public/assets/textures/viewport-placeholder.jpg"
        ),
    },
];

pub(crate) fn web_content_type(path: &str) -> &'static str {
    PLANT_UI_WEB
        .iter()
        .find(|asset| asset.path == path)
        .map(|asset| asset.content_type)
        .unwrap_or_else(|| match path.rsplit('.').next() {
            Some("json") => "application/json; charset=utf-8",
            Some("ron") => "text/plain; charset=utf-8",
            Some("mesh") => "application/octet-stream",
            // 磁盘副本里的脚本与 wasm 不在内嵌清单里（如 virtual-hole/ 的 Worker 资源），
            // 扩展名兜底必须给对：浏览器拒收 application/octet-stream 的 module Worker 脚本，
            Some("js" | "mjs") => "text/javascript; charset=utf-8",
            Some("wasm") => "application/wasm",
            _ => "application/octet-stream",
        })
}

pub(crate) fn embedded_web_asset(path: &str) -> Option<&'static EmbeddedWebAsset> {
    PLANT_UI_WEB.iter().find(|asset| asset.path == path)
}

pub(crate) fn web_response(content_type: &'static str, body: impl Into<Body>) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body.into(),
    )
        .into_response()
}

/// 盘上没有 `web/config.json` 时浏览器拿到的那份。db 段的账号口令只给本机来源：服务出厂监听 `0.0.0.0`，
/// 原样发出去等于把库账号交给同网段每一台机器。两个键留着、值给空串——plant-ui 的 `BrowserDb`
/// 两格必填，缺键整份启动配置解析失败。
pub(crate) fn browser_config(
    option: &aios_core::options::DbOption,
    include_credentials: bool,
) -> serde_json::Value {
    let (username, password) = if include_credentials {
        (option.v_user.as_str(), option.v_password.as_str())
    } else {
        ("", "")
    };
    json!({
        "db": {
            "host": option.v_ip,
            "port": option.v_port,
            "secure": false,
            "namespace": option.surreal_ns,
            "database": option.project_name,
            "mdb": option.mdb_name,
            "username": username,
            "password": password,
        },
        // index.html maps this legacy default to window.location.origin.
        "model_api_url": "http://127.0.0.1:8022",
        "data_api_url": "",
    })
}

/// 只认 `ConnectInfo` 里的回环地址（IPv4 映射的 `::ffff:127.0.0.1` 也算）；拿不到来源按非本机处理。
pub(crate) fn is_local_peer(request: &axum::extract::Request) -> bool {
    request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|info| info.0.ip().to_canonical().is_loopback())
}

/// Fallback for the browser build. A supplied `PLANT_UI_WEB_ROOT` keeps the old
pub(crate) fn disk_web_asset_path(
    ui_root: &std::path::Path,
    asset_root: &std::path::Path,
    path: &str,
) -> Option<std::path::PathBuf> {
    if path == "assets/config/e3d.project.ron" && !ui_root.join("index.html").is_file() {
        return None;
    }
    Some(if let Some(asset_path) = path.strip_prefix("assets/") {
        asset_root.join(asset_path)
    } else {
        ui_root.join(path)
    })
}

pub(crate) const PLANT_UI_WASM_PATH: &str = "pkg/rs-plant_bg.wasm";
pub(crate) const PLANT_UI_WEBGPU_PATH: &str = "pkg/rs-plant-webgpu_bg.wasm";

/// 与内嵌 `rs-plant_bg.wasm` 同源构建的 brotli 预压缩副本（`build-wasm.ps1` 生成）。
pub(crate) const PLANT_UI_WASM_BR: &[u8] =
    include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant_bg.wasm.br");
pub(crate) const PLANT_UI_WEBGPU_BR: &[u8] =
    include_bytes!("../../../../../plant-ui/web/public/pkg/rs-plant-webgpu_bg.wasm.br");

/// `Accept-Encoding` 是否接受 `br`：按逗号拆分，只看 q 参数，`q=0` 或解析不出的 q 视为不接受。
pub(crate) fn accepts_brotli(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|item| {
            let mut parts = item.split(';');
            if !parts.next().unwrap_or("").trim().eq_ignore_ascii_case("br") {
                return false;
            }
            parts.all(|param| match param.split_once('=') {
                Some((key, q)) if key.trim().eq_ignore_ascii_case("q") => {
                    q.trim().parse::<f32>().is_ok_and(|q| q > 0.0)
                }
                _ => true,
            })
        })
}

fn wasm_response(content_encoding: Option<&'static str>, body: impl Into<Body>) -> Response {
    let mut response = web_response("application/wasm", body);
    let headers = response.headers_mut();
    headers.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    if let Some(encoding) = content_encoding {
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    response
}

/// 磁盘副本优先：磁盘有 `.wasm` 时只配同目录且不早于它的 `.br`，绝不拿内嵌 br 去配磁盘 wasm，
/// 否则两次构建的产物会错配。
pub(crate) fn plant_ui_wasm_response(
    path: &str,
    disk_wasm: Option<&std::path::Path>,
    accept_br: bool,
) -> Response {
    if let Some(wasm_path) = disk_wasm {
        if let Ok(wasm_meta) = std::fs::metadata(wasm_path) {
            if wasm_meta.is_file() {
                if accept_br {
                    let mut br_path = wasm_path.as_os_str().to_owned();
                    br_path.push(".br");
                    let br_path = std::path::PathBuf::from(br_path);
                    let fresh = match (
                        std::fs::metadata(&br_path).and_then(|meta| meta.modified()),
                        wasm_meta.modified(),
                    ) {
                        // brotli 复制源 mtime 时只保留整秒，按秒比较避免把同次构建的 .br 误判为过期。
                        (Ok(br_time), Ok(wasm_time)) => {
                            let secs = |t: std::time::SystemTime| t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                            secs(br_time) >= secs(wasm_time)
                        }
                        _ => false,
                    };
                    if fresh {
                        if let Ok(bytes) = std::fs::read(&br_path) {
                            return wasm_response(Some("br"), bytes);
                        }
                    }
                }
                if let Ok(bytes) = std::fs::read(wasm_path) {
                    return wasm_response(None, bytes);
                }
            }
        }
    }
    if accept_br {
        let bytes = match path {
            PLANT_UI_WEBGPU_PATH => PLANT_UI_WEBGPU_BR,
            _ => PLANT_UI_WASM_BR,
        };
        return wasm_response(Some("br"), bytes);
    }
    let embedded = embedded_web_asset(path).expect("内嵌 plant-ui 必含 wasm");
    wasm_response(None, embedded.bytes)
}

pub async fn plant_ui_web(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    let requested = request.uri().path().trim_start_matches('/');
    let path = if requested.is_empty() {
        "index.html"
    } else {
        requested
    };
    if path.split('/').any(|segment| segment == "..") {
        return StatusCode::NOT_FOUND.into_response();
    }

    if matches!(path, PLANT_UI_WASM_PATH | PLANT_UI_WEBGPU_PATH) {
        let disk = disk_web_asset_path(&state.ui_root, &state.asset_root, path);
        return plant_ui_wasm_response(path, disk.as_deref(), accepts_brotli(request.headers()));
    }
    if let Some(disk_path) = disk_web_asset_path(&state.ui_root, &state.asset_root, path) {
        if let Ok(bytes) = std::fs::read(&disk_path) {
            return web_response(web_content_type(path), bytes);
        }
    }
    if path == "config.json" {
        let config = browser_config(aios_core::get_db_option(), is_local_peer(&request));
        return web_response(
            "application/json; charset=utf-8",
            serde_json::to_vec(&config).expect("plant-ui configuration is serializable"),
        );
    }
    if let Some(asset) = embedded_web_asset(path) {
        return web_response(asset.content_type, asset.bytes);
    }
    StatusCode::NOT_FOUND.into_response()
}

/// GET /api/v1/health
/// `started_at` 是进程启动时刻——队列不持久，重启后由重扫重建（ADR-011 §4），
/// 由 `OnceLock` 只启动一次，死了就是永久死了、批次全停在 queued——而在此之前
/// 它判断开、或这一次现场探活没回，顶层都是 `degraded`。
// Root census reads large generation receipts. It is an observation, never a
pub(crate) fn model_capabilities() -> Value {
    json!({
        "branch_structure_clearance": true,
        "dbnum_model_ensure": true,
        "dbnum_model_ready_roots": true,
        "model_lines": true,
        "model_records_batch_max_roots": MAX_MODEL_RECORDS_ROOTS,
        "colour_facts_version": 2,
        "colour_facts_max_keys": super::MAX_COLOUR_FACTS_KEYS,
        "mesh_formats": ["mesh", "glb"],
        // 打包取网格（spec §4.11.4）：有这两格 = 有 `POST /api/v1/meshes/batch`，数值是它的两条上限。
        "scene_manifest_version": 1,
        "mesh_batch_lod_version": aios_database::model::mesh_lod1::LOD1_POLICY_VERSION,
        "mesh_batch_max_keys": crate::mesh_batch::MAX_MESH_BATCH_KEYS,
        "mesh_batch_max_bytes": crate::mesh_batch::MAX_MESH_BATCH_BYTES,
        // 清几何不带走别的根、别的库共用的东西（GitHub #142，spec §4.1 / §4.5.1）。恒为 true，不是开关：
        "mesh_purge_keeps_shared": aios_database::runtime_exec::mesh_purge::KEEPS_SHARED,
        // 节点版本表纳入严格祖先位姿与 OWNER 变更传播（GitHub #323）：供前端与 #325 尾段快算联合决定「取最新」是否改查版本表。
        "node_versions_ancestor_placement": aios_database::history::node_versions::ANCESTOR_PLACEMENT_PROPAGATED,
        "room_complete_publication_ack": true,
        "room_rebuild_executor": if aios_database::options::data_face().is_read_through() {
            "memory"
        } else {
            "durable"
        },
        // 节点版本表 `since_sesno` 走尾段快算与共享窗口差分/尾段缓存（GitHub #325）：
        "node_versions_since_fastpath": aios_database::history::node_versions::SINCE_FASTPATH_ENABLED,
    })
}

/// 房间初始化硬门（`POST /api/v1/update/execute` 与 `POST /api/v1/setup/complete` 共用）：
/// - `Ready` / `Unsupported` / 房间能力关闭 → 放行；
/// - `Degraded` → `allow_degraded = true` 显式确认后放行，否则 409 `room_init_degraded`；
/// - `Loading`（或启动期 `startup_rooms_pending` 尚未评估）→ 409 `room_init_loading`；
/// - `Blocked` → 409 `room_init_blocked`。
pub(crate) fn check_room_init_gate(
    increment: &IncrementHost,
    allow_degraded: bool,
) -> Result<(), ApiError> {
    check_room_init_gate_with(allow_degraded, increment.startup_rooms_pending())
}

pub(crate) fn check_room_init_gate_with(
    allow_degraded: bool,
    startup_rooms_pending: bool,
) -> Result<(), ApiError> {
    use aios_database::room::resident::{self, ResidentLifecycle, STARTUP_NOT_EVALUATED_SOURCE};

    if !aios_database::options::room_membership() {
        return Ok(());
    }
    match resident::lifecycle() {
        ResidentLifecycle::Ready { .. } | ResidentLifecycle::Unsupported { .. } => Ok(()),
        ResidentLifecycle::Degraded { problems, .. } => {
            if allow_degraded {
                Ok(())
            } else {
                Err(ApiError::coded(
                    StatusCode::CONFLICT,
                    "room_init_degraded",
                    format!(
                        "房间参照模型存在 {} 项缺口，请先重新初始化房间模型或勾选确认已知悉缺口后继续",
                        problems.len()
                    ),
                )
                .with_detail(json!({
                    "status": "degraded",
                    "problems": problems,
                })))
            }
        }
        ResidentLifecycle::Loading { phase, .. } => Err(ApiError::coded(
            StatusCode::CONFLICT,
            "room_init_loading",
            format!("房间参照模型正在初始化（阶段：{phase}），请等待完成后再继续"),
        )
        .with_detail(json!({
            "status": "loading",
            "phase": phase,
            "progress": resident::progress(),
        }))),
        ResidentLifecycle::Disabled { source }
            if source == STARTUP_NOT_EVALUATED_SOURCE && startup_rooms_pending =>
        {
            Err(ApiError::coded(
                StatusCode::CONFLICT,
                "room_init_loading",
                "房间参照模型尚未开始评估，请稍候",
            )
            .with_detail(json!({
                "status": "loading",
                "phase": "startup-pending",
            })))
        }
        ResidentLifecycle::Disabled { .. } => Ok(()),
        ResidentLifecycle::Blocked { problems } => {
            let last_failure = resident::last_failure();
            let reason = last_failure
                .as_ref()
                .map(|failure| failure.reason.clone())
                .or_else(|| problems.first().cloned())
                .unwrap_or_else(|| "房间参照模型初始化失败".to_string());
            Err(ApiError::coded(
                StatusCode::CONFLICT,
                "room_init_blocked",
                format!(
                    "房间参照模型初始化未通过：{reason}。请先修复问题并点击「重新初始化房间模型」"
                ),
            )
            .with_detail(json!({
                "status": "blocked",
                "problems": problems,
                "last_failure": last_failure,
            })))
        }
    }
}

/// 供 `GET /api/v1/setup/state` 返回的房间门禁摘要。
pub(crate) fn room_gate_summary_json_with(mode: &str, startup_rooms_pending: bool) -> Value {
    use aios_database::room::resident::{self, ResidentLifecycle, STARTUP_NOT_EVALUATED_SOURCE};

    let required = aios_database::options::room_membership();
    if mode != "normal" {
        return json!({
            "required": required,
            "status": "pending_setup",
            "passed": false,
            "degraded": false,
            "problems": Vec::<String>::new(),
            "reason": "设置模式下尚未启动房间参照模型评估",
        });
    }
    if !required {
        return json!({
            "required": false,
            "status": "disabled",
            "passed": true,
            "degraded": false,
            "problems": Vec::<String>::new(),
            "reason": aios_database::options::room_membership_off_reason(),
        });
    }
    match resident::lifecycle() {
        ResidentLifecycle::Ready { .. } => json!({
            "required": true,
            "status": "ready",
            "passed": true,
            "degraded": false,
            "problems": Vec::<String>::new(),
            "reason": Value::Null,
        }),
        ResidentLifecycle::Unsupported { reason } => json!({
            "required": false,
            "status": "unsupported",
            "passed": true,
            "degraded": false,
            "problems": Vec::<String>::new(),
            "reason": reason,
        }),
        ResidentLifecycle::Degraded { problems, .. } => {
            let count = problems.len();
            json!({
                "required": true,
                "status": "degraded",
                "passed": false,
                "degraded": true,
                "problems": problems,
                "reason": format!("房间参照模型存在 {count} 项缺口，需重新初始化或确认缺口后继续"),
            })
        }
        ResidentLifecycle::Loading { phase, .. } => json!({
            "required": true,
            "status": "loading",
            "passed": false,
            "degraded": false,
            "problems": Vec::<String>::new(),
            "reason": format!("房间参照模型正在初始化（阶段：{phase}）"),
        }),
        ResidentLifecycle::Blocked { problems } => {
            let reason = resident::last_failure()
                .map(|failure| failure.reason)
                .or_else(|| problems.first().cloned())
                .unwrap_or_else(|| "房间参照模型初始化失败".to_string());
            json!({
                "required": true,
                "status": "blocked",
                "passed": false,
                "degraded": false,
                "problems": problems,
                "reason": reason,
            })
        }
        ResidentLifecycle::Disabled { source } => {
            let startup_pending =
                source == STARTUP_NOT_EVALUATED_SOURCE && startup_rooms_pending;
            if startup_pending {
                json!({
                    "required": true,
                    "status": "loading",
                    "passed": false,
                    "degraded": false,
                    "problems": Vec::<String>::new(),
                    "reason": "房间参照模型尚未开始评估",
                })
            } else {
                json!({
                    "required": false,
                    "status": "disabled",
                    "passed": true,
                    "degraded": false,
                    "problems": Vec::<String>::new(),
                    "reason": source,
                })
            }
        }
    }
}

