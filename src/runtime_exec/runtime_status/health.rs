use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::e3d_direct::element_attributes::ReadThroughHealth;
use crate::runtime_exec::dbnum_consistency::ConsistencySummary;
use crate::runtime_exec::increment_host::IncrementHost;

/// 每个读库分项各自的上限。
pub const HEALTH_SECTION_BUDGET: Duration = Duration::from_secs(2);

/// 给一个读库分项套上 [`HEALTH_SECTION_BUDGET`]；超时返回 `None`，由调用点落到
/// 它自己那份降级形状，并把分项名记进 `degraded_sections`。
pub async fn within_health_budget<T>(section: impl Future<Output = T>) -> Option<T> {
    tokio::time::timeout(HEALTH_SECTION_BUDGET, section)
        .await
        .ok()
}

/// 超时分项的记名器：`None` 就记一笔并把降级值交回去。
pub fn or_degraded<T>(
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

/// 普通分项仅在超时时回退，正常返回的 None 不算失败。
async fn health_section<T: Default>(
    name: &'static str,
    reading: impl Future<Output = T>,
    degraded: &mut Vec<&'static str>,
) -> T {
    or_degraded(
        name,
        within_health_budget(reading).await,
        degraded,
        T::default,
    )
}

pub fn health_status(
    degraded_sections: &[&'static str],
    blocking_conditions: &[&'static str],
) -> &'static str {
    if degraded_sections.is_empty() && blocking_conditions.is_empty() {
        "ok"
    } else {
        "degraded"
    }
}

pub fn model_cache_health(store_reachable: bool) -> Value {
    let store = crate::model::memory_store::ModelMemoryStore::global();
    let (resident_records, resident_roots) = store.current_counts();
    let overlay = store.overlay_footprint();
    let element_cache =
        crate::model::service::generation_input_cache_footprint();
    let generation_inputs = crate::model::service::generation_input_cache_limits();
    let element_limit = crate::options::model_element_cache_max_entries();
    let historical_scopes = store.historical_footprint();
    let historical_store =
        crate::history::historical_model::HistoricalModelStore::try_global()
            .map(|store| store.stats())
            .unwrap_or(crate::history::historical_model::HistoricalStoreStats {
                snapshots: 0,
                max_snapshots: crate::options::model_historical_snapshots_max(),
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
            "max_roots": crate::options::model_overlay_max_roots(),
            "evicted_total": store.overlay_evictions_total(),
        },
        "element_cache": {
            "enabled": crate::options::model_element_cache(),
            "max_entries": element_limit,
            "frozen_max_entries": crate::model::service::generation_element_limit(element_limit, true),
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
    health["released_inputs_still_live"] = crate::model::source_inputs::input_liveness();
    health["root_set_cache"] = json!(crate::model::root_set_cache::stats());
    health["memory_budget"] = crate::memory_accounting::budget();
    health["initialization_memory"] = crate::memory_accounting::recent();
    health["element_cache"]["unlimited_dbnums"] = json!(generation_inputs.max_dbnums == 0);
    health["write_behind"] = json!(crate::model::write_behind::snapshot());
    health["canonical_mesh_cache"] =
        json!(crate::model::mesh_store::canonical_plant_mesh_cache_stats());
    health["verified_mesh_cache"] = json!(crate::model::mesh_store::verified_mesh_cache_stats());
    health["telemetry"] = json!(crate::tracing_telemetry::snapshot());
    health["idle_release"] = json!(crate::model::idle_release::snapshot());
    health["realtime_history"] = realtime_history_health();
    let (working_set_bytes, commit_bytes) = crate::process_diagnostics::process_memory();
    health["process_memory"] = json!({
        "working_set_mb": working_set_bytes >> 20,
        "commit_mb": commit_bytes >> 20,
    });
    health["mdb_read_store"] = json!(crate::e3d_direct::mdb_read_store::all_cache_stats());
    health["cata_closure_cache"] = json!(crate::model_domain::cata_closure::health_stats());
    health["window_plan_cache"] = json!(crate::model::service::window_plan_cache_stats());
    health["resident_rooms"] = json!(crate::room::resident::resident_memory_stats());
    health["aabb_tree_entries"] = json!(
        aios_core::room::room::GLOBAL_AABB_TREE
            .try_read()
            .ok()
            .map(|tree| tree.size())
    );
    health["mdb_memory_store_elements"] =
        json!(crate::e3d_direct::mdb_memory_store::resident_element_count());
    health["store_reachable"] = json!(store_reachable);
    health["degraded_read_only"] =
        json!(crate::options::store_mode().is_durable() && !store_reachable);
    health
}

/// 数据库架构版本这一格（顶层 `/health.storage_version`）。
pub fn storage_version_health() -> Value {
    match crate::store_ops::storage_version_reconcile::last_report() {
        Some(report) => json!({
            "expected": report.expected,
            "stored": report.stored,
            "caught_up": report.is_caught_up(),
            "shape": report.shape,
            "rebuild": report.rebuild,
        }),
        None => Value::Null,
    }
}

/// `/health.model_cache.realtime_history`。
pub fn realtime_history_health() -> Value {
    let state = crate::history::realtime::RealtimeHistoryState::global();
    let stats = state.cache().stats();
    let input = crate::model::service::historical_input_stats();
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

#[derive(Default)]
pub struct HealthCensusCache {
    pub key: String,
    pub pending: bool,
    pub started: Option<Instant>,
    pub value: Option<(Instant, ConsistencySummary)>,
    pub error: Option<String>,
}

static HEALTH_CENSUS: LazyLock<Mutex<HealthCensusCache>> =
    LazyLock::new(|| Mutex::new(HealthCensusCache::default()));

impl HealthCensusCache {
    pub fn reading(&self) -> anyhow::Result<Option<ConsistencySummary>> {
        match (&self.value, &self.error) {
            (Some((_, value)), _) => Ok(Some(value.clone())),
            (None, Some(error)) => Err(anyhow::anyhow!(error.clone())),
            (None, None) => Ok(None),
        }
    }
}

pub async fn sampled_health_census(
    increment: &Arc<IncrementHost>,
) -> anyhow::Result<Option<ConsistencySummary>> {
    let key = format!(
        "{:?}:{}:{}",
        increment.watch_dbnums(),
        crate::options::data_face().as_str(),
        increment.initialization_snapshot().model_ready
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
        cache.started = Some(Instant::now());
        let inc = Arc::clone(increment);
        tokio::spawn(async move {
            let result =
                crate::runtime_exec::dbnum_consistency::health_summary(&aios_core::SUL_DB, &inc)
                    .await;
            let mut cache = HEALTH_CENSUS.lock().unwrap();
            cache.pending = false;
            if cache.key == key {
                match result {
                    Ok(value) => {
                        cache.value = Some((Instant::now(), value));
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

pub fn health_census_section(
    reading: Option<anyhow::Result<Option<ConsistencySummary>>>,
    degraded: &mut Vec<&'static str>,
) -> Value {
    json!(optional_reading("dbnum_consistency", reading, degraded))
}

/// 查询失败和超时均降级。未启用、尚未就绪或等待首次采样只返回 null。
fn optional_reading<T>(
    name: &'static str,
    reading: Option<anyhow::Result<Option<T>>>,
    degraded: &mut Vec<&'static str>,
) -> Option<T> {
    or_degraded(name, reading.and_then(Result::ok), degraded, || None)
}

pub fn health_census_observation() -> Value {
    let cache = HEALTH_CENSUS.lock().unwrap();
    json!({
        "sample_age_ms": cache.value.as_ref().map(|(t, _)| t.elapsed().as_millis() as u64),
        "refresh_interval_ms": 30000,
        "refreshing": cache.pending,
        "last_error": cache.error,
    })
}

pub fn room_feature_status(
    increment: &IncrementHost,
    store_connected: bool,
    worker_alive: bool,
) -> Value {
    use crate::room::resident::ResidentLifecycle;

    if !crate::options::room_membership() {
        return json!({
            "status": "disabled",
            "reason": crate::options::room_membership_off_reason(),
        });
    }
    if !store_connected {
        return json!({"status": "degraded", "reason": "process store unavailable"});
    }
    let initialization = increment.initialization_snapshot();
    let (generation, problems) = match crate::room::resident::lifecycle() {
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
            if source == crate::room::resident::STARTUP_NOT_EVALUATED_SOURCE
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

    let executor = if crate::options::data_face().is_read_through() {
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

/// HTTP adapter 向 `/health` 装配层注入的宿主上下文与能力清单。
pub struct HealthHttpContext {
    pub project: String,
    pub mdb: String,
    pub namespace: String,
    pub http_bind_addr: String,
    pub http_public_addr: String,
    pub static_assets: bool,
    pub capabilities: Value,
}

fn core_health_snapshot(project: &str, mdb: &str) -> Value {
    let mut core = crate::e3d_direct::mdb_route_directory::active(project, mdb)
        .map(|directory| directory.health())
        .unwrap_or_else(|| {
            json!({
                "status": "initializing", "route_count": 0, "snapshot_epoch": 0,
                "session_vector": [], "stale_dbnums": [], "failed_dbnums": [],
                "last_targeted_refresh": null,
            })
        });
    let (mut opened, cached_elements) =
        crate::e3d_direct::mdb_read_store::cache_stats(project, mdb);
    opened.sort_unstable();
    core["open_db_count"] = json!(opened.len());
    core["open_dbnums"] = json!(opened);
    core["cached_elements"] = json!(cached_elements);
    let source_reads = e3d_io::read_stats::snapshot();
    core["source_reads"] = json!({
        "database_opens": source_reads.database_opens,
        "scan_calls": source_reads.scan_calls,
        "scanned_elements": source_reads.scanned_elements,
        "index_point_lookups": source_reads.index_point_lookups,
    });
    core
}

/// 只识别明确绑定的本地数据库进程，绝不把命令行、路径或凭据放进健康响应。
fn engine_from_command(cmd: &[std::ffi::OsString]) -> Option<&'static str> {
    let executable = std::path::Path::new(cmd.first()?).file_name()?.to_str()?.to_ascii_lowercase();
    if !(executable == "surreal" || executable == "surreal.exe" || executable.starts_with("surreal-"))
        || cmd.get(1)? != "start"
    {
        return None;
    }
    // 受管启动器将数据源作为最后一个位置参数。跳过标志值，避免把密码等误识别为存储 URI。
    let last = cmd.last()?.to_str()?;
    if cmd.get(cmd.len().checked_sub(2)?)?.to_str()?.starts_with('-') {
        return None;
    }
    if last.starts_with("surrealkv:") {
        Some("surrealkv")
    } else if last.starts_with("rocksdb:") {
        Some("rocksdb")
    } else if matches!(last, "memory" | "mem://") {
        Some("mem")
    } else {
        None
    }
}

fn local_surreal_engine(pid: u32) -> Option<&'static str> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut system = System::new();
    let pid = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    engine_from_command(system.process(pid)?.cmd())
}

async fn observed_engine(mode: crate::options::StoreMode) -> Option<&'static str> {
    if !mode.is_durable() {
        return Some("mem");
    }
    let pid = std::env::var("AIOS_SURREAL_PID").ok()?.parse::<u32>().ok()?;
    if pid == 0 || pid == std::process::id() {
        return None;
    }
    tokio::task::spawn_blocking(move || local_surreal_engine(pid)).await.ok().flatten()
}

async fn probe_sul_db_health() -> Value {
    let mode = crate::options::store_mode();
    let (ping, version, engine) = tokio::join!(
        crate::sul_db_link::probe_once(&aios_core::SUL_DB, crate::sul_db_link::LIVE_PROBE_TIMEOUT),
        within_health_budget(async { aios_core::SUL_DB.version().await.ok() }),
        within_health_budget(observed_engine(mode)),
    );
    let sul_db_connected = match ping {
        Ok(elapsed) => json!({
            "connected": true,
            "ping_ms": elapsed.as_millis() as u64,
        }),
        Err(miss) => {
            crate::surreal_retry::record_sul_db_disconnect(&format!(
                "/health 探活 transport failed: {miss}"
            ));
            json!({ "connected": false, "ping_ms": Value::Null })
        }
    };
    let (disconnects_total, last_disconnect_at, last_disconnect_error) =
        crate::surreal_retry::sul_db_disconnect_snapshot();
    let mut sul_db = sul_db_connected;
    sul_db["disconnects_total"] = json!(disconnects_total);
    sul_db["last_disconnect_at"] = json!(last_disconnect_at);
    sul_db["last_disconnect_error"] = json!(last_disconnect_error);

    let db_option = aios_core::get_db_option();
    let engine = engine.flatten();
    sul_db["version"] = json!(version.flatten().map(|v| v.to_string()));
    sul_db["medium_source"] = json!(crate::options::store_mode_source());
    sul_db["engine"] = json!(engine);
    sul_db["engine_source"] = json!(match (mode.is_durable(), engine) {
        (false, _) => "embedded",
        (true, Some(_)) => "AIOS_SURREAL_PID",
        (true, None) => "unknown",
    });
    sul_db["engine_matches_medium"] = json!(engine.map(|name| name == mode.as_str()));
    sul_db["endpoint"] = if mode.is_durable() {
        json!(format!("{}:{}", db_option.v_ip, db_option.v_port))
    } else {
        json!("embedded:mem")
    };
    sul_db["medium"] = json!(mode.as_str());
    sul_db["durable"] = json!(mode.is_durable());
    sul_db
}

struct BaseHealthPayloadInput<'a> {
    increment: &'a IncrementHost,
    ctx: &'a HealthHttpContext,
    core: Value,
    sul_db: Value,
    read_through: &'a ReadThroughHealth,
    store_reachable: bool,
    worker_alive: bool,
    worker_idle_secs: Option<i64>,
    dabacon_tags: Value,
    http_addresses: Value,
    mdb_closure: Value,
    degraded_sections: Vec<&'static str>,
    blocking_conditions: Vec<&'static str>,
}

fn base_health_payload(input: BaseHealthPayloadInput<'_>) -> Value {
    let BaseHealthPayloadInput {
        increment,
        ctx,
        core,
        sul_db,
        read_through,
        store_reachable,
        worker_alive,
        worker_idle_secs,
        dabacon_tags,
        http_addresses,
        mdb_closure,
        degraded_sections,
        blocking_conditions,
    } = input;
    let debug_dbnums = increment.debug_dbnums();
    let (watch_dbnums, watch_origin) = increment.watch_resolved();
    let watch_dbnums_origin = (!watch_dbnums.is_empty()).then(|| watch_origin.describe());
    let (model_incremental_types, model_type_origin) =
        crate::model_domain::model_type_scope::resolved();
    let model_incremental_types_origin =
        (!model_incremental_types.is_empty()).then(|| model_type_origin.describe());
    let mut mirror = json!({
        "status": if store_reachable { "ready" } else { "degraded" },
        "endpoint": sul_db.get("endpoint").cloned().unwrap_or(Value::Null),
        "watermark_mirror_enabled": crate::store_ops::dbnum_state::watermark_mirror_enabled(),
        "watermark_mirrored_dbnums": crate::store_ops::dbnum_state::mirrored_dbnums(),
        "tree_idx": crate::store_ops::tree_idx::last_reconciles(),
        "spool_depth": read_through.spool_depth,
        "spool_bytes": read_through.spool_bytes,
        "spool_oldest_age_ms": read_through.spool_oldest_age_ms,
        "last_error": sul_db.get("last_disconnect_error").cloned().unwrap_or(Value::Null),
    });
    if store_reachable {
        mirror["last_success"] = json!(chrono::Utc::now().to_rfc3339());
    }
    let features = if store_reachable {
        json!({
            "room": room_feature_status(increment, true, worker_alive),
            "history": {"status": "available"},
            "operations": {"status": "available"},
        })
    } else {
        json!({
            "room": room_feature_status(increment, false, worker_alive),
            "history": {"status": "degraded", "reason": "mirror unavailable"},
            "operations": {"status": "degraded", "reason": "mirror unavailable"},
        })
    };
    json!({
        "status": if store_reachable {
            health_status(&degraded_sections, &blocking_conditions)
        } else {
            "degraded"
        },
        "core": core,
        "mirror": mirror,
        "features": features,
        "degraded_sections": degraded_sections,
        "blocking_conditions": blocking_conditions,
        "project": ctx.project,
        "mdb": ctx.mdb,
        "namespace": ctx.namespace,
        "mdb_closure": mdb_closure,
        "dabacon_tags": dabacon_tags,
        "http": http_addresses,
        "data_read_mode": "direct",
        "data_face": crate::options::data_face().as_str(),
        "read_through": read_through,
        "model_scope_regen": crate::runtime_exec::model_scope_regen::health_snapshot(),
        "version": crate::build_info::VERSION,
        "build_id": crate::build_info::BUILD_ID,
        "e3d_model_build_id": crate::build_info::E3D_MODEL_BUILD_ID,
        "e3d_io_build_id": crate::build_info::E3D_IO_BUILD_ID,
        "e3d_attlib_build_id": crate::build_info::E3D_ATTLIB_BUILD_ID,
        "started_at": crate::store_ops::task_registry::process_started_at(),
        "capabilities": ctx.capabilities,
        "queue_paused": increment.is_paused(),
        "startup_autorun": crate::options::startup_autorun(),
        "auto_initialize_new_dbnums": crate::options::auto_initialize_new_dbnums(),
        "awaiting_manual_initialization": crate::runtime_exec::increment_manager::awaiting_manual_initialization_snapshot(),
        "data_incremental": crate::options::data_incremental(),
        "model_incremental": crate::options::model_incremental(),
        "room_membership": crate::options::room_membership(),
        "auto_work_armed": increment.is_auto_work_armed(),
        "initialization": increment.initialization_snapshot(),
        "worker_alive": worker_alive,
        "worker_idle_secs": worker_idle_secs,
        "active_dependency": increment.tasks().active_dependency_snapshot(),
        "idle_round_panic": increment.idle_round_panic_snapshot(),
        "batch_failures": increment.batch_failure_snapshot(),
        "whole_library_retries": increment.whole_library_retry_snapshot(),
        "node_generate_ingest": crate::runtime_exec::node_generate_ingest::health_block(increment),
        "equip_derived": crate::spatial::cal_model::equip_model::equip_derived_snapshot(),
        "model_root_backoff": crate::model_domain::model_root_ledger::backoff_snapshot(),
        "model_catch_up_enqueued_total": crate::runtime_exec::startup_reconcile::model_catch_up_enqueued_total(),
        "model_concurrency": crate::model_domain::model_concurrency::snapshot(),
        "geometry_concurrency": crate::store_ops::concurrency::snapshot(),
        "runtime_lag": crate::runtime_lag::snapshot(),
        "spatial_serial": crate::spatial::state::spatial_serial_snapshot(),
        "pbs": crate::spatial::pbs_rebuild::health(),
        "sul_db": sul_db,
        "static_assets": ctx.static_assets,
        "debug_dbnums": debug_dbnums,
        "watch_dbnums": watch_dbnums,
        "watch_dbnums_origin": watch_dbnums_origin,
        "model_incremental_types": model_incremental_types,
        "model_incremental_types_origin": model_incremental_types_origin,
        "in_memory_db": !crate::options::store_mode().is_durable(),
        "storage_version": storage_version_health(),
        "model_cache": model_cache_health(store_reachable),
        "tree_sources": {
            "direct": true,
            "db": crate::options::store_mode().is_durable(),
            "default": "direct",
        },
    })
}

/// 统一装配 `GET /api/v1/health` 响应载体。
pub async fn collect_health<F>(
    increment: &Arc<IncrementHost>,
    read_through_health: F,
    ctx: HealthHttpContext,
) -> Value
where
    F: Future<Output = ReadThroughHealth>,
{
    let mut degraded: Vec<&'static str> = Vec::new();
    health_section(
        "storage_version_refresh",
        crate::store_ops::storage_version_reconcile::refresh_if_stale(),
        &mut degraded,
    )
    .await;
    collect_after_probe(
        increment,
        read_through_health,
        ctx,
        probe_sul_db_health().await,
        degraded,
    )
    .await
}

async fn collect_after_probe(
    increment: &Arc<IncrementHost>,
    read_through_health: impl Future<Output = ReadThroughHealth>,
    ctx: HealthHttpContext,
    mut sul_db: Value,
    mut degraded: Vec<&'static str>,
) -> Value {
    let (worker_alive, worker_idle_secs) = crate::runtime_exec::batch_worker::worker_liveness();
    let http_addresses = json!({
        "bind_addr": ctx.http_bind_addr,
        "public_addr": ctx.http_public_addr,
    });
    let (link_view, link_down) = crate::sul_db_link::LinkHandle::process().health_view();
    sul_db["link"] = link_view;
    if link_down {
        degraded.push("sul_db_link");
    }
    let dabacon_tags = aios_e3d_record::dabacon_tag_summary::health_snapshot();
    let core = core_health_snapshot(&ctx.project, &ctx.mdb);

    let read_through = health_section("read_through", read_through_health, &mut degraded).await;
    if sul_db.get("connected").and_then(Value::as_bool) == Some(false) {
        degraded.extend(["mirror", "room", "history", "operations"]);
        let mdb_closure = crate::e3d_direct::mdb_closure::latest()
            .map(|plan| plan.health_json())
            .unwrap_or(Value::Null);
        let mut payload = base_health_payload(BaseHealthPayloadInput {
            increment,
            ctx: &ctx,
            core,
            sul_db,
            read_through: &read_through,
            store_reachable: false,
            worker_alive,
            worker_idle_secs,
            dabacon_tags,
            http_addresses,
            mdb_closure,
            degraded_sections: degraded,
            blocking_conditions: Vec::new(),
        });
        payload["dbnum_consistency"] = Value::Null;
        return payload;
    }

    let dbnum_consistency = health_census_section(
        within_health_budget(sampled_health_census(increment)).await,
        &mut degraded,
    );
    let essential_data = increment.essential_health();
    let mut blocking_conditions: Vec<&'static str> = Vec::new();
    if crate::runtime_exec::increment_host::blocks_health(&essential_data) {
        blocking_conditions.push("essential_data");
    }
    let parse_errors = health_section(
        "parse_errors",
        crate::store_ops::parse_error::snapshot(),
        &mut degraded,
    )
    .await;
    let geom_errors = health_section(
        "geom_errors",
        crate::store_ops::geom_error::snapshot(),
        &mut degraded,
    )
    .await;
    let spatial_tree = health_section(
        "spatial_tree",
        crate::spatial::aabb_tree::spatial_tree_status(),
        &mut degraded,
    )
    .await;
    let mdb_closure_plan = crate::e3d_direct::mdb_closure::latest();
    if mdb_closure_plan
        .as_ref()
        .is_some_and(|plan| plan.is_degraded())
    {
        degraded.push("mdb_closure");
    }
    let mdb_closure = mdb_closure_plan
        .map(|plan| plan.health_json())
        .unwrap_or(Value::Null);
    if matches!(
        crate::room::resident::lifecycle(),
        crate::room::resident::ResidentLifecycle::Degraded { .. }
    ) {
        degraded.push("room");
    }
    let alignment_debt = optional_reading(
        "alignment_debt",
        within_health_budget(crate::room::recompute::try_alignment_debt_health()).await,
        &mut degraded,
    );
    let room_build = json!({
        "resident": crate::room::resident::resident_health(|dbnum| {
            increment.watch_admits(dbnum)
        }),
        "bootstrap": increment.initialization_snapshot().room_bootstrap,
        "parked": crate::room::reverse::parked_health(),
        "alignment_debt": alignment_debt,
        "debt_sweep": crate::room::recompute::debt_sweep_health(),
        "reinit": crate::room::reinit::health(),
    });
    let mut payload = base_health_payload(BaseHealthPayloadInput {
        increment,
        ctx: &ctx,
        core,
        sul_db,
        read_through: &read_through,
        store_reachable: true,
        worker_alive,
        worker_idle_secs,
        dabacon_tags,
        http_addresses,
        mdb_closure,
        degraded_sections: degraded,
        blocking_conditions,
    });
    if let Some(object) = payload.as_object_mut() {
        object.insert("essential_data".into(), json!(essential_data));
        object.insert(
            "delivery_unit_types".into(),
            json!(crate::model_domain::generation_root::configured_delivery_unit_types()),
        );
        object.insert("parse_errors".into(), json!(parse_errors));
        object.insert("geom_errors".into(), json!(geom_errors));
        object.insert(
            "catalogue_reconcile".into(),
            json!(crate::model::coverage::catalogue_reconcile_snapshot()),
        );
        object.insert(
            "generator_reconcile".into(),
            json!(crate::runtime_exec::generator_reconcile::snapshot()),
        );
        object.insert("dbnum_consistency".into(), dbnum_consistency);
        object.insert(
            "dbnum_consistency_observation".into(),
            health_census_observation(),
        );
        object.insert("spatial_tree".into(), spatial_tree);
        object.insert("room_build".into(), room_build);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_detection_requires_a_database_start_command_and_a_known_datastore() {
        let read = |cmd: &[&str]| engine_from_command(&cmd.iter().map(std::ffi::OsString::from).collect::<Vec<_>>());
        assert_eq!(read(&["surreal", "start", "surrealkv://fixture"]), Some("surrealkv"));
        assert_eq!(read(&["surreal.exe", "start", "memory"]), Some("mem"));
        assert_eq!(read(&["surreal-2.1.4-fork", "start", "rocksdb:fixture"]), Some("rocksdb"));
        assert_eq!(read(&["other", "start", "surrealkv://fixture"]), None);
        assert_eq!(read(&["surreal", "export", "memory"]), None);
        assert_eq!(read(&["surreal", "start", "--user", "memory"]), None);
        assert_eq!(read(&["surreal", "start", "file:fixture"]), None);
        assert_eq!(read(&[]), None);
    }

    #[tokio::test]
    async fn embedded_engine_does_not_require_external_process_metadata() {
        assert_eq!(observed_engine(crate::options::StoreMode::Mem).await, Some("mem"));
    }

    #[test]
    fn health_status_only_reports_ok_when_degraded_and_blockers_are_empty() {
        assert_eq!(health_status(&[], &[]), "ok");
        assert_eq!(health_status(&["mirror"], &[]), "degraded");
        assert_eq!(health_status(&[], &["essential_data"]), "degraded");
    }

    fn test_context() -> HealthHttpContext {
        HealthHttpContext {
            project: "AvevaMarineSample".into(),
            mdb: "ALL".into(),
            namespace: "ns".into(),
            http_bind_addr: "127.0.0.1:8080".into(),
            http_public_addr: "127.0.0.1:8080".into(),
            static_assets: true,
            capabilities: json!({"dbnum_model_ensure": true}),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn disconnected_read_through_timeout_keeps_the_fast_path_and_common_fields() {
        let increment = Arc::new(IncrementHost::for_tests());
        let start = tokio::time::Instant::now();
        let payload = collect_after_probe(
            &increment,
            std::future::pending(),
            test_context(),
            json!({"connected": false}),
            vec!["storage_version_refresh"],
        )
        .await;
        assert_eq!(start.elapsed(), HEALTH_SECTION_BUDGET);
        assert_eq!(payload["status"], "degraded");
        assert_eq!(payload["read_through"], json!(ReadThroughHealth::default()));
        assert_eq!(payload.get("dbnum_consistency"), Some(&Value::Null));
        assert!(payload.get("room_build").is_none());
        let sections = payload["degraded_sections"].as_array().unwrap();
        for name in [
            "storage_version_refresh",
            "read_through",
            "mirror",
            "room",
            "history",
            "operations",
        ] {
            assert_eq!(
                sections.iter().filter(|v| v.as_str() == Some(name)).count(),
                1,
                "{name}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn each_section_has_its_own_budget_and_empty_readings_are_valid() {
        let mut degraded = Vec::new();
        let start = tokio::time::Instant::now();
        let reading = health_section(
            "read_through",
            async {
                tokio::time::sleep(HEALTH_SECTION_BUDGET / 2).await;
                ReadThroughHealth {
                    queued: 7,
                    ..Default::default()
                }
            },
            &mut degraded,
        )
        .await;
        assert_eq!(reading.queued, 7);
        let empty = health_section("parse_errors", async { None::<Value> }, &mut degraded).await;
        assert!(empty.is_none() && degraded.is_empty());
        let tree: Value =
            health_section("spatial_tree", std::future::pending(), &mut degraded).await;
        assert!(tree.is_null());
        assert_eq!(
            start.elapsed(),
            HEALTH_SECTION_BUDGET + HEALTH_SECTION_BUDGET / 2
        );
        assert_eq!(degraded, ["spatial_tree"]);
    }

    #[tokio::test(start_paused = true)]
    async fn alignment_debt_preserves_disabled_empty_error_and_timeout_semantics() {
        let mut degraded = Vec::new();
        let read = |value, degraded: &mut Vec<&'static str>| {
            optional_reading::<Value>("alignment_debt", value, degraded)
        };
        assert_eq!(read(Some(Ok(None)), &mut degraded), None);
        let empty = json!({"owed_dbnums": [], "owed_outside_scope": []});
        assert_eq!(
            read(Some(Ok(Some(empty.clone()))), &mut degraded),
            Some(empty)
        );
        assert_eq!(health_status(&degraded, &[]), "ok");
        let timeout = within_health_budget(std::future::pending()).await;
        for failed in [Some(Err(anyhow::anyhow!("watermark read failed"))), timeout] {
            degraded.clear();
            assert_eq!(read(failed, &mut degraded), None);
            assert_eq!(degraded, ["alignment_debt"]);
            assert_eq!(health_status(&degraded, &[]), "degraded");
        }
    }

    #[test]
    fn base_health_payload_shares_common_keys_across_connectivity_states() {
        let increment = IncrementHost::for_tests();
        let ctx = test_context();
        let rt = ReadThroughHealth::default();
        let disconnected = base_health_payload(BaseHealthPayloadInput {
            increment: &increment,
            ctx: &ctx,
            core: json!({}),
            sul_db: json!({"connected": false}),
            read_through: &rt,
            store_reachable: false,
            worker_alive: true,
            worker_idle_secs: None,
            dabacon_tags: json!({}),
            http_addresses: json!({}),
            mdb_closure: Value::Null,
            degraded_sections: vec!["mirror"],
            blocking_conditions: Vec::new(),
        });
        let connected = base_health_payload(BaseHealthPayloadInput {
            increment: &increment,
            ctx: &ctx,
            core: json!({}),
            sul_db: json!({"connected": true}),
            read_through: &rt,
            store_reachable: true,
            worker_alive: true,
            worker_idle_secs: Some(0),
            dabacon_tags: json!({}),
            http_addresses: json!({}),
            mdb_closure: Value::Null,
            degraded_sections: Vec::new(),
            blocking_conditions: Vec::new(),
        });
        assert_eq!(disconnected["status"], "degraded");
        assert_eq!(connected["status"], "ok");
        assert_eq!(
            disconnected.as_object().unwrap().len(),
            connected.as_object().unwrap().len()
        );
        assert!(connected["mirror"].get("last_success").is_some());
        assert!(disconnected["mirror"].get("last_success").is_none());
    }
}
