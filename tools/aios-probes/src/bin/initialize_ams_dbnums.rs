//! Establish per-dbnum design baselines for the project configured in the current working
//! directory's `DbOption.toml` (`project_name`), the way the service's own initialization does:
//! schema first, then the project's SYS metadata (SYST / COMM / MISC / GLB / GLOB → DICT) for
//! every library that has no watermark yet, then the requested design dbnums.
//! 2026-09-07：SYS 元数据不再是一道单独的引导（`bin/sync_sys_only` / `database::bootstrap_sys_metadata`
//! 退役）。它是初始化的一部分——服务启动的首轮重扫把 SYS 库当普通库入队首载、之后 watcher 按会话
//! 增量追；这个工具走同一条 `initialize_dbnum_baseline`，只是不起服务。DESI 的 `ATT_UDA` 要 DICT
//! 先落（`UdaKeyMap`），所以 SYS 这一步排在设计库之前，且不可跳过。
//! RocksDB、收尾一笔盖两枚水位——与 dbnum 任务那条路同一个编排（`dbnum_initialize::initialize`）。
//! cargo run --release --bin initialize_ams_dbnums -- --with-model 8000
use aios_database::runtime_exec::dbnum_initialize::ModelHalf;
use aios_database::runtime_exec::db_manager_host::AiosDBManager;

fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    aios_database::process_diagnostics::prefer_space_efficient_malloc()?;
    run()
}

#[tokio::main]
async fn run() -> anyhow::Result<()> {
    let mut with_model = false;
    let mut idle_seconds = 0u64;
    let mut detail = false;
    let mut record_tasks = false;
    #[cfg(target_os = "macos")]
    let mut relief = false;
    let mut dbnums = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--with-model" => with_model = true,
            "--memory-detail" => detail = true,
            "--record-tasks" => record_tasks = true,
            #[cfg(target_os = "macos")]
            "--pressure-relief" => relief = true,
            arg if arg.starts_with("--idle-seconds=") => idle_seconds = arg[15..].parse()?,
            other => dbnums.push(other.parse::<u32>()?),
        }
    }
    anyhow::ensure!(!dbnums.is_empty(), "usage: initialize_ams_dbnums [--with-model] [--memory-detail] [--record-tasks] [--idle-seconds=N] <dbnum>...");

    // 两条 lane 排空时各打一行账（`persist lane drained: …`）；初始化编排的收尾一行走 println。
    let log_config = simplelog::ConfigBuilder::new()
        .add_filter_allow_str("aios_database::memory_accounting")
        .add_filter_allow_str("aios_database::store_ops::persist_writer")
        .add_filter_allow_str("aios_database::runtime_exec::dbnum_initialize").set_time_format_rfc3339().build();
    let _ = simplelog::TermLogger::init(
        simplelog::LevelFilter::Info,
        log_config,
        simplelog::TerminalMode::Stderr,
        simplelog::ColorChoice::Never,
    );

    aios_database::attach_store_connected().await?;
    // 与 `run_cli` 的 schema 段同一套 DEFINE（函数 + 索引）：空店上没有它们，基线的计数与
    aios_database::runtime_exec::schema_install::init_schema_on(&aios_core::SUL_DB).await?;
    if with_model {
        // 模型面的谓词全靠 `idx_*_anc`；全新库上没人替它建。语句自带 `IF NOT EXISTS`。
        aios_core::SUL_DB.query(aios_database::model::inst_relate::INST_RELATE_INDEX_SQL).await?.check()?;
    }
    let project = aios_core::get_db_option().project_name.clone();
    let manager = AiosDBManager::init_form_config().await?;

    let manual = aios_database::runtime_exec::manual_update::ManualUpdateService::new(&manager);
    for sys in manual.initialize_project_sys_metadata(&project).await? {
        match sys.elements {
            Some(elements) => println!(
                "SYSMETA|{project}|{}|{}|ok|{elements}",
                sys.dbnum, sys.db_type
            ),
            None => println!(
                "SYSMETA|{project}|{}|{}|skipped|already_initialized",
                sys.dbnum, sys.db_type
            ),
        }
    }

    if with_model {
        // 与服务启动保持一致。未准备房间参照时属性仍可入库，但模型根会全部失败。
        aios_database::attach_room_resident_prepared(&manager.increment).await;
    }
    let model = if with_model {
        ModelHalf::Generate
    } else {
        ModelHalf::Skip
    };
    let mut incomplete_models = Vec::new();
    let mut failures = 0usize;
    for dbnum in dbnums {
        let _memory = aios_database::DbnumResourceScope::start(dbnum);
        let started = std::time::Instant::now();
        match manual
            .initialize_project_dbnum(&project, dbnum, model)
            .await
        {
            Ok(outcome) if with_model => {
                let generated = outcome
                    .units
                    .iter()
                    .filter(|unit| {
                        unit.status
                            == aios_database::runtime_exec::manual_update::UnitGenStatus::Generated
                    })
                    .count();
                let status = if !with_model || outcome.model_progress.model_scope.is_none()
                    || (generated == outcome.units.len() && outcome.model_stamped)
                {
                    "ok"
                } else {
                    incomplete_models.push(dbnum);
                    "partial"
                };
                println!(
                    "INIT|{project}|{dbnum}|{status}|elements={}|roots={}|generated={generated}|failed={}|model_sesno_stamped={}|wall_ms={}|attr_tx={}|attr_bytes={}|attr_conflicts={}|attr_timeouts={}|attr_ms={}|model_tx={}|model_bytes={}|model_conflicts={}|model_timeouts={}|model_ms={}",
                    outcome.elements,
                    outcome.units.len(),
                    outcome.units.len() - generated,
                    outcome.model_stamped,
                    started.elapsed().as_millis(),
                    outcome.attribute_writer.transactions,
                    outcome.attribute_writer.bytes,
                    outcome.attribute_writer.conflict_retries,
                    outcome.attribute_writer.timeouts,
                    outcome.attribute_writer.elapsed_ms,
                    outcome.model_writer.transactions,
                    outcome.model_writer.bytes,
                    outcome.model_writer.conflict_retries,
                    outcome.model_writer.timeouts,
                    outcome.model_writer.elapsed_ms,
                );
                if generated != outcome.units.len()
                    || (!outcome.units.is_empty() && !outcome.model_stamped)
                {
                    failures += 1;
                }
                if record_tasks {
                    use aios_database::store_ops::task_registry::{TaskRegistry, TaskState};
                    let registry = TaskRegistry::global();
                    let id = TaskRegistry::new_task_id("probe");
                    registry.insert_queued_batch(&id, &project, dbnum, "PROBE", 0, None, 0, None);
                    registry.mark_started(&id);
                    let state = if generated == outcome.units.len() { TaskState::Succeeded } else { TaskState::Partial };
                    let result = serde_json::json!({"units": outcome.units, "warnings": outcome.warnings});
                    registry.finish(&id, state, result.clone());
                    anyhow::ensure!(registry.get(&id).and_then(|t| t.result).as_ref() == Some(&result));
                    let archived = aios_database::store_ops::task_history_log::TaskHistory::global();
                    anyhow::ensure!(archived.get(&id).is_some_and(|v| v["result"] == result));
                    println!("REGISTRY|{dbnum}|round_trip_units={}", outcome.units.len());
                }
                for warning in &outcome.warnings {
                    println!("INIT|{project}|{dbnum}|warning|{warning}");
                }
            }
            Ok(outcome) => {
                println!("BASELINE|{project}|{dbnum}|ok|{}", outcome.elements);
            }
            Err(error) => {
                failures += 1;
                println!("BASELINE|{project}|{dbnum}|failed|{error:#}");
            }
        }
        drop(_memory);
        if detail {
            let health = aios_database::runtime_exec::runtime_status::model_cache_health(true);
            for key in ["cata_closure_cache", "window_plan_cache", "canonical_mesh_cache", "verified_mesh_cache",
                        "overlay", "resident_rooms", "mdb_read_store", "released_inputs_still_live"] {
                if let Some(value) = health.get(key) {
                    println!("CACHE|{dbnum}|{key}|{value}");
                }
            }
        }
        #[cfg(target_os = "macos")]
        if relief {
            unsafe extern "C" {
                fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
            }
            // 只在探针对照组请求系统尽量归还空闲页。
            let returned = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
            let (rss, private) = aios_database::process_diagnostics::process_memory();
            println!("RELIEF|{dbnum}|returned={returned}|rss_bytes={rss}|private_bytes={private}");
        }
    }
    if idle_seconds > 0 {
        tokio::time::sleep(std::time::Duration::from_secs(idle_seconds)).await;
        let (rss, private) = aios_database::process_diagnostics::process_memory();
        println!("IDLE|seconds={idle_seconds}|rss_bytes={rss}|private_bytes={private}");
    }
    anyhow::ensure!(failures == 0, "{failures} dbnum baseline(s) failed");
    anyhow::ensure!(incomplete_models.is_empty(), "以下库的模型未完整提交 {incomplete_models:?}");
    Ok(())
}
