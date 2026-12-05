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

/// 每个读库分项各自的上限。
///
/// 库一断，SDK 会把查询挂在自动重连上永不返回——此前只有 `sul_db` 探活那一句
/// 有 2 秒上限，后面七个分项一个都没有，于是 2026-08-20 那次 SurrealDB 崩溃把
/// 整个 /health 一起拖没了声音：`worker_alive`、`worker_idle_secs`、队列姿态、
/// 断连账本这些**进程内**字段明明都还在，却因为某个读库 await 永远回不来而
/// 一个都送不出去，外面只剩「端点挂死」这一个无信息量的现象。
pub(crate) const HEALTH_SECTION_BUDGET: Duration = Duration::from_secs(2);

/// 给一个读库分项套上 [`HEALTH_SECTION_BUDGET`]；超时返回 `None`，由调用点落到
/// 它自己那份降级形状，并把分项名记进 `degraded_sections`。
pub(crate) async fn within_health_budget<T>(section: impl std::future::Future<Output = T>) -> Option<T> {
    tokio::time::timeout(HEALTH_SECTION_BUDGET, section)
        .await
        .ok()
}

/// 超时分项的记名器：`None` 就记一笔并把降级值交回去。
///
/// 记名是必需的而不是锦上添花——`parse_errors` / `geom_errors` 的「表空」与
/// `spatial_tree` 的「读不到」都渲染成 `null`，没有这份名单，超时与真的空表在
/// 接口上长得一模一样。
pub(crate) fn or_degraded<T>(
    section: &'static str,
    value: Option<T>,
    degraded: &mut Vec<&'static str>,
    fallback: impl FnOnce() -> T,
) -> T {
    match value {
        Some(value) => value,
        None => {
            degraded.push(section);
            fallback()
        }
    }
}

pub(crate) fn health_budget_exceeded(section: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{section}读取超过 {} 秒（/health 分项上限）",
        HEALTH_SECTION_BUDGET.as_secs_f64()
    )
}

pub(crate) fn health_status(
    degraded_sections: &[&'static str],
    blocking_conditions: &[&'static str],
) -> &'static str {
    if degraded_sections.is_empty() && blocking_conditions.is_empty() {
        "ok"
    } else {
        "degraded"
    }
}

pub(crate) fn model_cache_health(store_reachable: bool) -> Value {
    let store = aios_database::fast_model::model_memory_store::ModelMemoryStore::global();
    let (resident_records, resident_roots) = store.current_counts();
    // d-149 观测（ADR-082 D5）：两块此前无界的常驻各给一份**估算**字节——查时现算、回给前端，
    // 不落库、不缓存。overlay 的记录那半是插入 / 删除时随手记的账，回执 / ACK 与每库的元素缓存
    // 在读锁里走一遍（根 / 元素的量级）；上限（0 = 不限）并排给，现场对着 RSS 定数字。
    let overlay = store.overlay_footprint();
    let element_cache = aios_database::fast_model::e3d_model_service::generation_input_cache_footprint();
    // ADR-084：生成输入缓存这一维（库数）——上限 / 现留几库 / 累计逐出；`databases[]` 每条带 `last_used_tick`。
    let generation_inputs = aios_database::fast_model::e3d_model_service::generation_input_cache_limits();
    // 内存控制计划 P4：历史快照那几格——回执表的条数 / 上限 / 累计顶掉，加投影里每格的记录数与估算字节
    // （与 overlay 同一把尺；此前 `/health` 只数 `Current`，这几格看不见）。
    let historical_scopes = store.historical_footprint();
    let historical_store = aios_database::fast_model::historical_model::HistoricalModelStore::try_global()
        .map(|store| store.stats())
        .unwrap_or(aios_database::fast_model::historical_model::HistoricalStoreStats {
            snapshots: 0,
            max_snapshots: aios_database::options::model_historical_snapshots_max(),
            evicted_total: 0,
        });
    let mut health = json!({
        "resident_records": resident_records,
        "resident_roots": resident_roots,
        "overlay": {
            "records": overlay.records,
            "roots": overlay.roots,
            "acks": overlay.acks,
            "approx_bytes": overlay.approx_bytes,
            "receipt_room_bytes": overlay.receipt_room_bytes,
            "max_roots": aios_database::options::model_overlay_max_roots(),
            "evicted_total": store.overlay_evictions_total(),
        },
        "element_cache": {
            "enabled": aios_database::options::model_element_cache(),
            "max_entries": aios_database::options::model_element_cache_max_entries(),
            "parsed_entries": element_cache.iter().map(|db| db.parsed_entries).sum::<usize>(),
            "approx_bytes": element_cache.iter().map(|db| db.approx_bytes).sum::<usize>(),
            "max_dbnums": generation_inputs.max_dbnums,
            "resident_dbnums": generation_inputs.resident_dbnums,
            "evicted_dbnums_total": generation_inputs.evicted_dbnums_total,
            "databases": element_cache,
        },
        "historical": {
            "snapshots": historical_store.snapshots,
            "max_snapshots": historical_store.max_snapshots,
            "evicted_total": historical_store.evicted_total,
            "scopes": historical_scopes.len(),
            "records": historical_scopes.iter().map(|scope| scope.footprint.records).sum::<usize>(),
            "approx_bytes": historical_scopes.iter().map(|scope| scope.footprint.approx_bytes).sum::<usize>(),
            "snapshots_detail": historical_scopes,
        },
    });
    health["write_behind"] = json!(aios_database::fast_model::model_write_behind::snapshot());
    // 算完就释放（方案 2026-12-01 的 D2 / D3）：闲多久放、最近一次放掉了多少、这一段的私有内存峰值。
    health["idle_release"] = json!(aios_database::fast_model::model_idle_release::snapshot());
    // 实时历史几何（spec `model-version-timeline-scrub`）：结果缓存、并发闸与历史输入缓存三项。
    // 只报读数，不参与任何 health gate；`in_flight` 是真正还在占 CPU 的计算数（permit 随闭包
    // 进阻塞线程，计算停下才归还）。实时路径不碰 `HistoricalModelStore`，上面 `historical`
    // 那一分项因此不受影响（Requirement 6.12）。
    health["realtime_history"] = realtime_history_health();
    health["store_reachable"] = json!(store_reachable);
    health["degraded_read_only"] =
        json!(aios_database::options::store_mode().is_durable() && !store_reachable);
    health
}

/// 数据库架构版本这一格（顶层 `/health.storage_version`）。
///
/// `storage_version:current` 那一条记录的三格原样带出来（机器可读，不是散文）。
/// `null` = 启动核对还没跑过，不冒充「已追平」。这一格**不参与**任何 health gate：
/// 一份老库不该把整个进程标成不健康，但它必须能被巡检看见——否则「升级」这件事
/// 永远没人做。
///
/// 必须挂在顶层：运维面板按 `m.h.storage_version` 读，巡检也按这个路径取。
pub(crate) fn storage_version_health() -> Value {
    let upgrade = aios_database::data_interface::storage_upgrade::last_progress();
    match aios_database::data_interface::storage_version_reconcile::last_report() {
        Some(report) => json!({
            "expected": report.expected,
            "stored": report.stored,
            "caught_up": report.is_caught_up(),
            "upgrade_required": !report.is_caught_up(),
            "shape": report.shape,
            "rebuild": report.rebuild,
            "upgrade": match &upgrade {
                Some(progress) => json!({
                    "state": progress.state(),
                    "requested": progress.requested,
                    "done": progress.done.len(),
                    "done_dbnums": progress.done,
                    "failed": progress.failed,
                    "started_at": progress.started_at,
                    "finished_at": progress.finished_at,
                    "full_scope": progress.full_scope,
                    "shared_wipe": progress.shared_wipe,
                }),
                None => json!({ "state": "idle" }),
            },
        }),
        None => Value::Null,
    }
}

/// `/health.model_cache.realtime_history`（design §1.8）。
///
/// `cache_entries` 只数当前指纹下的条目（指纹一变整表清空，Requirement 7.4）；`in_flight` =
/// `limit − available_permits()`；`input_cache` 是只给历史用的生成输入缓存。四项配置都在
/// 启动时夹到范围内（3.1 的 `bounded_setting`），这里直接报生效值。
pub(crate) fn realtime_history_health() -> Value {
    let state = aios_database::fast_model::realtime_history::RealtimeHistoryState::global();
    let stats = state.cache().stats();
    let input = aios_database::fast_model::e3d_model_service::historical_input_stats();
    json!({
        "cache_entries": stats.entries,
        "cache_capacity": stats.capacity,
        "hits_total": stats.hits,
        "misses_total": stats.misses,
        "in_flight": state.gate().in_flight(),
        "concurrency_limit": state.gate().limit(),
        "input_cache": {
            "entries": input.entries,
            "capacity": input.capacity,
        },
        "timeout_secs": state.timeout_secs(),
    })
}

/// `plant-ui/web/public` 的发布包。资源保持在相邻的 plant-ui 工作树中，由
/// `build-wasm.ps1` 生成；`include_bytes!` 使最终的 aios-database 不再依赖该目录。
/// 运行时磁盘副本仍可覆盖这里的编译期快照。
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
            // 虚拟孔洞布尔预览会整页卡死在「计算中」（2026-10-15 浏览器验收发现）。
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
/// disk-first workflow; without it every browser asset comes from the executable.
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
///
/// `started_at` 是进程启动时刻——队列不持久，重启后由重扫重建（ADR-011 §4），
/// 界面靠它说出「服务 xx:xx 重启过，这条队列是按水位重建的」。
///
/// `worker_alive` / `worker_idle_secs` 回答的是「队列还有没有人在消费」。worker
/// 由 `OnceLock` 只启动一次，死了就是永久死了、批次全停在 queued——而在此之前
/// 这个端点会一路报 `status: ok`，外面分不出「大库在慢慢跑」和「消费者没了」。
/// 两个字段要一起看：旗子立着而空转秒数很大 = 卡在长批次上；旗子倒了 = 真死了。
///
/// `sul_db` 回答的是「持久层现在连不连得上、刚才断没断过」。`connected` 来自
/// 现场探活（`RETURN 1`，2 秒超时——WS 死连接上的查询会挂住，不设限 /health
/// 自己就先失联）；断连账本（次数 / 最近时刻 / 最近错误）由写路径与探活失败
/// 共同记账，进程内状态、重启清零。SDK 会自动重连，所以常见形态是
/// `connected: true` 而 `last_disconnect_at` 是几分钟前——「刚才断过一次，
/// 现在好了」正是这份字段组合要说的话。`link` 是常驻探活那一份（[`aios_database::sul_db_link`]）：
/// 它判断开、或这一次现场探活没回，顶层都是 `degraded`。
// Root census reads large generation receipts. It is an observation, never a
// completion barrier. One refresh may run at a time; HTTP cancellation must not
// launch overlapping database scans. All domain decisions retain fresh reads.
#[derive(Default)]
pub(crate) struct HealthCensusCache {
    pub(crate) key: String,
    pub(crate) pending: bool,
    pub(crate) started: Option<std::time::Instant>,
    pub(crate) value: Option<(
        std::time::Instant,
        aios_database::data_interface::dbnum_consistency::ConsistencySummary,
    )>,
    pub(crate) error: Option<String>,
}
static HEALTH_CENSUS: std::sync::LazyLock<std::sync::Mutex<HealthCensusCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HealthCensusCache::default()));

impl HealthCensusCache {
    /// 本键下手里的读数。`Ok(None)` = 头一份样本还在采、也没出过错（刚起进程，或监听范围 /
    /// 数据面 / 模型就绪刚变过）；`Err` = 本键下一份都没采成、最近一次采样出了错。
    pub(crate) fn reading(
        &self,
    ) -> anyhow::Result<Option<aios_database::data_interface::dbnum_consistency::ConsistencySummary>> {
        match (&self.value, &self.error) {
            (Some((_, value)), _) => Ok(Some(value.clone())),
            (None, Some(error)) => Err(anyhow::anyhow!(error.clone())),
            (None, None) => Ok(None),
        }
    }
}

pub(crate) async fn sampled_health_census()
-> anyhow::Result<Option<aios_database::data_interface::dbnum_consistency::ConsistencySummary>> {
    let key = format!(
        "{:?}:{}:{}",
        aios_database::data_interface::watch_scope::dbnums(),
        aios_database::options::data_face().as_str(),
        aios_database::data_interface::initialization_phase::InitializationCoordinator::global()
            .snapshot()
            .model_ready
    );
    let mut cache = HEALTH_CENSUS.lock().unwrap();
    if cache.key != key {
        cache.key = key.clone();
        cache.value = None;
        cache.started = None;
        cache.error = None;
    }
    if !cache.pending
        && cache
            .started
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
    {
        cache.pending = true;
        cache.started = Some(std::time::Instant::now());
        tokio::spawn(async move {
            let result =
                aios_database::data_interface::dbnum_consistency::health_summary(&aios_core::SUL_DB).await;
            let mut cache = HEALTH_CENSUS.lock().unwrap();
            cache.pending = false;
            if cache.key == key {
                match result {
                    Ok(value) => {
                        cache.value = Some((std::time::Instant::now(), value));
                        cache.error = None;
                    }
                    Err(error) => {
                        cache.error = Some(format!("{error:#}"));
                    }
                }
            }
        });
    }
    cache.reading()
}

/// `dbnum_consistency` 分项。头一份样本还在采时给 `null` 但不记降级：按库统计是仪表，还没读数
/// 不等于服务有问题，采没采完看 `dbnum_consistency_observation.refreshing`。采样出错、或超过
/// [`HEALTH_SECTION_BUDGET`] 读不出来，才记进 `degraded_sections`。
pub(crate) fn health_census_section(
    reading: Option<
        anyhow::Result<Option<aios_database::data_interface::dbnum_consistency::ConsistencySummary>>,
    >,
    degraded: &mut Vec<&'static str>,
) -> Value {
    match reading {
        Some(Ok(Some(summary))) => json!(summary),
        Some(Ok(None)) => Value::Null,
        Some(Err(_)) | None => {
            degraded.push("dbnum_consistency");
            Value::Null
        }
    }
}

pub(crate) fn health_census_observation() -> Value {
    let cache = HEALTH_CENSUS.lock().unwrap();
    json!({"sample_age_ms":cache.value.as_ref().map(|(t,_)|t.elapsed().as_millis() as u64),
        "refresh_interval_ms":30000,"refreshing":cache.pending,"last_error":cache.error})
}

pub(crate) fn model_capabilities() -> Value {
    json!({
        "dbnum_model_ensure": true,
        "dbnum_model_ready_roots": true,
        "model_lines": true,
        "model_records_batch_max_roots": MAX_MODEL_RECORDS_ROOTS,
        "mesh_formats": ["mesh", "glb"],
        // 打包取网格（spec §4.11.4）：有这两格 = 有 `POST /api/v1/meshes/batch`，数值是它的两条上限。
        "mesh_batch_max_keys": crate::mesh_batch::MAX_MESH_BATCH_KEYS,
        "mesh_batch_max_bytes": crate::mesh_batch::MAX_MESH_BATCH_BYTES,
        // 清几何不带走别的根、别的库共用的东西（GitHub #142，spec §4.1 / §4.5.1）。恒为 true，不是开关：
        // 旧后端没有这一格 = 没修，客户端在那上面发强制重新生成 / 带 purge_meshes 的清理之前要先警告。
        "mesh_purge_keeps_shared": aios_database::data_interface::mesh_purge::KEEPS_SHARED,
        // 节点版本表纳入严格祖先位姿与 OWNER 变更传播（GitHub #323）：供前端与 #325 尾段快算联合决定「取最新」是否改查版本表。
        "node_versions_ancestor_placement": aios_database::fast_model::node_versions::ANCESTOR_PLACEMENT_PROPAGATED,
        "room_complete_publication_ack": true,
        "room_rebuild_executor": if aios_database::options::data_face().is_read_through() {
            "memory"
        } else {
            "durable"
        },
        // 节点版本表 `since_sesno` 走尾段快算与共享窗口差分/尾段缓存（GitHub #325）：
        // 供前端与 #323 祖先传播能力联合判定，「取最新」可精准按节点版本表只重载真改动节点。
        "node_versions_since_fastpath": aios_database::fast_model::node_versions::SINCE_FASTPATH_ENABLED,
    })
}

pub(crate) fn room_feature_status(store_connected: bool, worker_alive: bool) -> Value {
    use aios_database::fast_model::room_resident::ResidentLifecycle;

    if !aios_database::options::room_membership() {
        return json!({"status": "disabled", "reason": aios_database::options::room_membership_off_reason()});
    }
    if !store_connected {
        return json!({"status": "degraded", "reason": "process store unavailable"});
    }
    let initialization =
        aios_database::data_interface::initialization_phase::InitializationCoordinator::global().snapshot();
    // `Degraded`（ADR-073 D8–D11）：模型在、计算器照常冻，只是 `problems` 点名的面板 / 库不在
    // 承诺内——它是 available 的一个分档，不是 unavailable；读者判「房间也一致」要并读 `problems`。
    let (generation, problems) = match aios_database::fast_model::room_resident::lifecycle() {
        ResidentLifecycle::Ready { generation, .. } => (generation, Vec::new()),
        ResidentLifecycle::Degraded {
            generation,
            problems,
        } => (generation, problems),
        ResidentLifecycle::Loading { phase, .. } => {
            return json!({"status": "initializing", "reason": phase});
        }
        ResidentLifecycle::Blocked { problems } => {
            return json!({"status": "unavailable", "reason": "resident blocked", "problems": problems});
        }
        ResidentLifecycle::Unsupported { reason } => {
            return json!({"status": "unavailable", "reason": reason});
        }
        ResidentLifecycle::Disabled { source } => {
            if source == aios_database::fast_model::room_resident::STARTUP_NOT_EVALUATED_SOURCE
                && initialization.startup_rooms_pending
            {
                return json!({"status": "initializing", "reason": "startup-pending"});
            }
            return json!({"status": "unavailable", "reason": source});
        }
    };

    match initialization.room_bootstrap.status {
        "initializing" => {
            return json!({
                "status": "initializing",
                "reason": "startup room bootstrap not settled",
                "generation": generation,
                "room_bootstrap": initialization.room_bootstrap,
            });
        }
        "blocked" | "partial" => {
            return json!({
                "status": "unavailable",
                "reason": format!("room bootstrap {}", initialization.room_bootstrap.status),
                "generation": generation,
                "room_bootstrap": initialization.room_bootstrap,
            });
        }
        _ => {}
    }

    let executor = if aios_database::options::data_face().is_read_through() {
        match initialization.room_bootstrap.status {
            "ready" => "memory",
            "initializing" | "idle" | "" => {
                return json!({
                    "status": "initializing",
                    "reason": "startup room bootstrap not settled",
                    "generation": generation,
                    "room_bootstrap": initialization.room_bootstrap,
                });
            }
            status => {
                return json!({
                    "status": "unavailable",
                    "reason": format!("room bootstrap {status}"),
                    "generation": generation,
                    "room_bootstrap": initialization.room_bootstrap,
                });
            }
        }
    } else if initialization.startup_rooms_pending {
        return json!({
            "status": "initializing",
            "reason": "startup room bootstrap not settled",
            "generation": generation,
            "room_bootstrap": initialization.room_bootstrap,
        });
    } else if worker_alive {
        "durable"
    } else {
        return json!({"status": "unavailable", "reason": "durable room executor unavailable"});
    };
    if problems.is_empty() {
        json!({
            "status": "available",
            "generation": generation,
            "executor": executor,
        })
    } else {
        json!({
            "status": "degraded",
            "reason": "room inputs incomplete: listed panels / libraries are outside the room promise",
            "generation": generation,
            "executor": executor,
            "problems": problems,
        })
    }
}

/// 房间初始化硬门（`POST /api/v1/update/execute` 与 `POST /api/v1/setup/complete` 共用）：
/// - `Ready` / `Unsupported` / 房间能力关闭 → 放行；
/// - `Degraded` → `allow_degraded = true` 显式确认后放行，否则 409 `room_init_degraded`；
/// - `Loading`（或启动期 `startup_rooms_pending` 尚未评估）→ 409 `room_init_loading`；
/// - `Blocked` → 409 `room_init_blocked`。
pub(crate) fn check_room_init_gate(allow_degraded: bool) -> Result<(), ApiError> {
    use aios_database::fast_model::room_resident::{self, ResidentLifecycle, STARTUP_NOT_EVALUATED_SOURCE};

    if !aios_database::options::room_membership() {
        return Ok(());
    }
    match room_resident::lifecycle() {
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
            "progress": room_resident::progress(),
        }))),
        ResidentLifecycle::Disabled { source }
            if source == STARTUP_NOT_EVALUATED_SOURCE
                && aios_database::data_interface::initialization_phase::InitializationCoordinator::global()
                    .startup_rooms_pending() =>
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
            let last_failure = room_resident::last_failure();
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
pub(crate) fn room_gate_summary_json(mode: &str) -> Value {
    use aios_database::fast_model::room_resident::{self, ResidentLifecycle, STARTUP_NOT_EVALUATED_SOURCE};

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
    match room_resident::lifecycle() {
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
            let reason = room_resident::last_failure()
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
            let startup_pending = source == STARTUP_NOT_EVALUATED_SOURCE
                && aios_database::data_interface::initialization_phase::InitializationCoordinator::global()
                    .startup_rooms_pending();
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

