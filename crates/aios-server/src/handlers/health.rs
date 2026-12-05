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

pub async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    // 这两个分项同样读库，也在预算内：库里正收大事务时一次无上限的 await 就能
    // 把整个端点吊死（与下面七个分项同一个道理），超时降级为沿用进程内既有
    // 快照并记名。
    let mut degraded: Vec<&'static str> = Vec::new();
    // 存储架构版本未追平时先重读一次库里的记录：重建完成后那条记录才写进去，
    // 一次性缓存会让 `/health` 一直报 `caught_up: false` 直到进程重启，而「重建
    // 有没有生效」正是运维要当场看见的事。已追平则不加库往返。
    if within_health_budget(aios_database::data_interface::storage_version_reconcile::refresh_if_stale())
        .await
        .is_none()
    {
        degraded.push("storage_version_refresh");
    }
    // 升级账：进程重启后第一次 `/health` 时装载；之后每轮顺手做一次完成判定，
    // 让面板在队列仍忙时也能看到 `done` 逐个增长（空闲轮是另一处判定点）。
    if within_health_budget(aios_database::data_interface::storage_upgrade::reconcile_progress())
        .await
        .is_none()
    {
        degraded.push("storage_upgrade_reconcile");
    }
    let (worker_alive, worker_idle_secs) = aios_database::data_interface::batch_worker::worker_liveness();
    let web_options = aios_database::get_db_option_ext();
    let http_bind_addr = crate::runtime_http_api_addr(
        web_options.http_api_addr.as_deref(),
        &web_options.server_release_ip,
    );
    let http_public_addr =
        crate::public_http_addr(&http_bind_addr, web_options.http_public_addr.as_deref());
    let http_addresses = json!({
        "bind_addr": http_bind_addr,
        "public_addr": http_public_addr,
    });
    // 与常驻探活共用一个探活函数：没回的文字是同一套，断连账本里两边的原因对得上。期限用现场的那个，
    // 比常驻的短（见 `LIVE_PROBE_TIMEOUT`）。
    let sul_db_connected = match aios_database::sul_db_link::probe_once(
        &aios_core::SUL_DB,
        aios_database::sul_db_link::LIVE_PROBE_TIMEOUT,
    )
    .await
    {
        Ok(elapsed) => json!({
            "connected": true,
            "ping_ms": elapsed.as_millis() as u64,
        }),
        Err(miss) => {
            aios_database::surreal_retry::record_sul_db_disconnect(&format!(
                "/health 探活 transport failed: {miss}"
            ));
            json!({ "connected": false, "ping_ms": serde_json::Value::Null })
        }
    };
    let (disconnects_total, last_disconnect_at, last_disconnect_error) =
        aios_database::surreal_retry::sul_db_disconnect_snapshot();
    let mut sul_db = sul_db_connected;
    sul_db["disconnects_total"] = json!(disconnects_total);
    sul_db["last_disconnect_at"] = json!(last_disconnect_at);
    sul_db["last_disconnect_error"] = json!(last_disconnect_error);
    // 常驻探活判断开时，这一次现场探活答了也记降级：判定恢复之后，顶层才回到 ok（043 FR-030）。
    let (link_view, link_down) = aios_database::sul_db_link::LinkHandle::process().health_view();
    sul_db["link"] = link_view;
    if link_down {
        degraded.push("sul_db_link");
    }
    // 本服务连的是哪个 SurrealDB（配置的 v_ip:v_port，原样、不解析）。给跨部署
    // 互踩防护用：`aios_db.full_init` 的活服务探测此前只能按 project 一刀切
    // （/health 不报库端点），同名工程的隔离沙箱一律被误伤；有了这个键，探测端
    // 能放行「同工程、不同库」，只拦真共享一个库的（探测端做 localhost↔127.0.0.1
    // 归一，这里不做）。
    // `mem` 报的是 `embedded:mem` 而不是配置里那对 v_ip:v_port：库在进程里，那个地址
    // 根本没被连过。照抄配置会把这一栏变成谎话，而互踩探测正是照它决定「要不要拦」
    // ——一个谁都不共享的进程内库反而会被当成共享库拦下别人。
    //
    // 判据从前是 `has_endpoint()`，与 `is_durable()` 是两个问题（当年 `spawned-mem`
    // 不 durable 却有真端口）。自带存储两档退役之后两个问题合一，这里直接问 durable。
    {
        let db_option = aios_core::get_db_option();
        let mode = aios_database::options::store_mode();
        sul_db["endpoint"] = if mode.is_durable() {
            json!(format!("{}:{}", db_option.v_ip, db_option.v_port))
        } else {
            json!("embedded:mem")
        };
        // mem / rocksdb
        sul_db["medium"] = json!(mode.as_str());
        // 行活不活得过进程重启。只有 rocksdb 为真。
        sul_db["durable"] = json!(mode.is_durable());
    }
    // 调试限定常驻一栏（D7 护栏三的第二个落点）：跛着的服务必须一眼看得出来，
    // 而不是等人从满屏日志里发现「怎么只有一个库在动」。空列表 = 正常全范围。
    let debug_dbnums = aios_database::data_interface::debug_scope::dbnums();
    // 监听限定同栏。它比调试限定更需要常驻：配置里的名单跨重启活着，而「怎么只有
    // 一个库在动」这个问题在面板上问一次就该有答案，来源也要一起给出去。
    let (watch_dbnums, watch_origin) = aios_database::data_interface::watch_scope::resolved();
    let watch_dbnums_origin = (!watch_dbnums.is_empty()).then(|| watch_origin.describe());
    // 模型增量类型限定同栏（`model_incremental_types` / `AIOS_MODEL_INCREMENTAL_TYPES`）。
    // 它收窄的是模型生成而不是数据摄入：库初始化时名单外类型的根不生成（`dbnum_initialize`
    // 是这道门今天唯一的调用点，增量路不扣根）——「HANG 的数据都进来了，模型怎么一直不出」
    // 在面板上问一次就该有答案。空列表 = 不限类型。
    let (model_incremental_types, model_type_origin) =
        aios_database::data_interface::model_type_scope::resolved();
    let model_incremental_types_origin =
        (!model_incremental_types.is_empty()).then(|| model_type_origin.describe());
    let dabacon_tags = aios_database::data_interface::dabacon_tag_summary::health_snapshot();
    let mut core = aios_database::data_interface::mdb_route_directory::active(
        &state.identity.project,
        &state.identity.mdb,
    )
    .map(|directory| directory.health())
    .unwrap_or_else(|| {
        json!({
            "status": "initializing", "route_count": 0, "snapshot_epoch": 0,
            "session_vector": [], "stale_dbnums": [], "failed_dbnums": [],
            "last_targeted_refresh": null,
        })
    });
    let (mut opened, cached_elements) = aios_database::data_interface::mdb_read_store::cache_stats(
        &state.identity.project,
        &state.identity.mdb,
    );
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
    if sul_db.get("connected").and_then(Value::as_bool) == Some(false) {
        let read_through = state.element_attributes.health().await;
        return Json(json!({
            // 库这一次没答：读面就绪也不报 ok（043 FR-030）。巡检、面板、升级自检只看这一格的不少。
            "status": "degraded",
            "core": core,
            "mirror": {
                "status": "degraded",
                "endpoint": sul_db.get("endpoint").cloned().unwrap_or(Value::Null),
                "watermark_mirror_enabled": aios_database::data_interface::dbnum_state::DbnumState::watermark_mirror_enabled(),
                "watermark_mirrored_dbnums": aios_database::data_interface::dbnum_state::DbnumState::mirrored_dbnums(),
                // 层级索引（`tree_idx`）后台对账最近一次对各库的结果：进程内的记录，不问库。
                "tree_idx": aios_database::data_interface::tree_idx::last_reconciles(),
                "spool_depth": read_through.spool_depth,
                "spool_bytes": read_through.spool_bytes,
                "spool_oldest_age_ms": read_through.spool_oldest_age_ms,
                "last_error": sul_db.get("last_disconnect_error").cloned().unwrap_or(Value::Null),
            },
            "features": {
                "room": room_feature_status(false, worker_alive),
                "history": {"status": "degraded", "reason": "mirror unavailable"},
                "operations": {"status": "degraded", "reason": "mirror unavailable"},
            },
            "degraded_sections": degraded
                .iter()
                .cloned()
                .chain(["mirror", "room", "history", "operations"])
                .collect::<Vec<_>>(),
            "blocking_conditions": Vec::<&str>::new(),
            "project": state.identity.project,
            "mdb": state.identity.mdb,
            "namespace": state.identity.namespace,
            "mdb_closure": aios_database::data_interface::mdb_closure::latest()
                .map(|plan| plan.health_json())
                .unwrap_or(Value::Null),
            "dabacon_tags": dabacon_tags.clone(),
            "http": http_addresses.clone(),
            // 读路由只剩 direct（2026-09-08 S4）；键留着给老客户端对形态，值是常量。
            "data_read_mode": "direct",
            "data_face": aios_database::options::data_face().as_str(),
            "read_through": read_through,
            "dbnum_consistency": serde_json::Value::Null,
            "model_scope_regen": aios_database::data_interface::model_scope_regen::health_snapshot(),
            "version": aios_database::build_info::VERSION,
            "build_id": aios_database::build_info::BUILD_ID,
            "e3d_model_build_id": aios_database::build_info::E3D_MODEL_BUILD_ID,
            "e3d_io_build_id": aios_database::build_info::E3D_IO_BUILD_ID,
            "e3d_attlib_build_id": aios_database::build_info::E3D_ATTLIB_BUILD_ID,
            "started_at": aios_database::data_interface::task_registry::process_started_at(),
            "capabilities": model_capabilities(),
            "queue_paused": aios_database::data_interface::batch_scheduler::BatchScheduler::global().is_paused(),
            "startup_autorun": aios_database::options::startup_autorun(),
            "auto_initialize_new_dbnums": aios_database::options::auto_initialize_new_dbnums(),
            "awaiting_manual_initialization": aios_database::data_interface::increment_manager::awaiting_manual_initialization_snapshot(),
            "data_incremental": aios_database::options::data_incremental(),
            "model_incremental": aios_database::options::model_incremental(),
            "room_membership": aios_database::options::room_membership(),
            "auto_work_armed": aios_database::data_interface::batch_scheduler::BatchScheduler::global().is_auto_work_armed(),
            "initialization": aios_database::data_interface::initialization_phase::InitializationCoordinator::global().snapshot(),
            "worker_alive": worker_alive,
            "worker_idle_secs": worker_idle_secs,
            "active_dependency": aios_database::data_interface::task_registry::TaskRegistry::global().active_dependency_snapshot(),
            "idle_round_panic": aios_database::data_interface::batch_worker::idle_round_panic_snapshot(),
            "batch_failures": aios_database::data_interface::batch_worker::batch_failure_snapshot(),
            "whole_library_retries": aios_database::data_interface::batch_worker::whole_library_retry_snapshot(),
            "node_generate_ingest": aios_database::data_interface::node_generate_ingest::health_block(),
            "equip_derived": aios_database::fast_model::cal_model::equip_model::equip_derived_snapshot(),
            "model_root_backoff": aios_database::data_interface::model_root_ledger::backoff_snapshot(),
            "model_catch_up_enqueued_total": aios_database::data_interface::startup_reconcile::model_catch_up_enqueued_total(),
            "model_concurrency": aios_database::data_interface::model_concurrency::snapshot(),
            "geometry_concurrency": aios_database::fast_model::concurrency::snapshot(),
            "runtime_lag": aios_database::runtime_lag::snapshot(),
            "spatial_serial": aios_database::fast_model::spatial_state::spatial_serial_snapshot(),
            // PBS 树重建的状态与最近一次回执：只读进程内那份，不读库，连不上库时一样给。
            "pbs": aios_database::fast_model::pbs_rebuild::health(),
            "sul_db": sul_db,
            "static_assets": state.static_assets,
            "debug_dbnums": debug_dbnums,
            "watch_dbnums": watch_dbnums,
            "watch_dbnums_origin": watch_dbnums_origin,
            "model_incremental_types": model_incremental_types,
            "model_incremental_types_origin": model_incremental_types_origin,
            "in_memory_db": !aios_database::options::store_mode().is_durable(),
            // 架构版本挂在**顶层**：面板与巡检都按 `/health.storage_version` 读，与服务拓扑
            // 无关。放在 `model_cache` 里时面板永远读不到、横幅不会出现（2026-10-29 演练发现）。
            "storage_version": storage_version_health(),
            "model_cache": model_cache_health(false),
            "tree_sources": {
                "direct": true,
                "db": aios_database::options::store_mode().is_durable(),
                "default": "direct",
            },
        }));
    }
    // 以下每一项都读库，因此每一项都过 within_health_budget；超时的记进
    // degraded_sections，绝不让任何一项把整个端点拖住。
    // `window_blocks` / `spatial_reconcile` / `model_update_pending`（含 `_observation`）/
    // `model_drain` 这几格随第二条异步账退了（ADR-072 D5，spec §7 退役格清单）：没有 pending
    // 表、没有空间意图行、没有文件轮次，也就没有死信与页级停滞可报。写库中途死掉的库由
    // `/dbnums` 每行的 `write_state` 说。
    //
    // 双水位是仪表，不是健康闸门：lagging 只做陈述，不进入
    // `blocking_conditions`（ADR-060 M4/M7）。
    let dbnum_consistency = health_census_section(
        within_health_budget(sampled_health_census()).await,
        &mut degraded,
    );
    // 必备数据（Meta 库）启动入库的结论（ADR-110）：只读进程内的账，不读文件、不查库，所以不套预算。
    // 没全部入库是「持久状态本身仍阻断」，记进 blocking_conditions；还在入库（loading）不算。
    let essential_data = aios_database::data_interface::essential_data::health();
    let mut blocking_conditions: Vec<&'static str> = Vec::new();
    if aios_database::data_interface::essential_data::blocks_health(&essential_data) {
        blocking_conditions.push("essential_data");
    }
    let parse_errors = or_degraded(
        "parse_errors",
        within_health_budget(aios_database::data_interface::parse_error::snapshot()).await,
        &mut degraded,
        || None,
    );
    let geom_errors = or_degraded(
        "geom_errors",
        within_health_budget(aios_database::data_interface::geom_error::snapshot()).await,
        &mut degraded,
        || None,
    );
    let spatial_tree = or_degraded(
        "spatial_tree",
        within_health_budget(aios_database::fast_model::aabb_tree::spatial_tree_status()).await,
        &mut degraded,
        || Value::Null,
    );
    // MDB 闭包（ADR-078 D6）：进程内最近一份，不扫盘、不读 SYS。声明落空 / 根不可达 /
    // 主项目没定位 / SYS 读不到都算降级——已定位项目的数据面照常，但缺口要在这里看得见。
    let mdb_closure = aios_database::data_interface::mdb_closure::latest();
    if mdb_closure.as_ref().is_some_and(|plan| plan.is_degraded()) {
        degraded.push("mdb_closure");
    }
    let mdb_closure = mdb_closure
        .map(|plan| plan.health_json())
        .unwrap_or(Value::Null);
    // 房间输入不全（ADR-073 D8–D11）：常驻模型装好了、带缺口——房间边照算，但 `problems`
    // 点名的面板 / 库不在 `model_sesno` 的房间承诺内。与 `mdb_closure` 同一条纪律：数据面与
    // 模型面照常，缺口要在这里一眼可见，`features.room.problems` 给明细。
    if matches!(
        aios_database::fast_model::room_resident::lifecycle(),
        aios_database::fast_model::room_resident::ResidentLifecycle::Degraded { .. }
    ) {
        degraded.push("room");
    }
    // 房间流程退役（t-678）：全量重建的盖章 / 对账那一格随 `room_model` 的 StartupRoomBuild
    // 一族没了，启动对比的 `reference` / `startup_compare` 随 `room_startup` 没了。这一格
    // 只剩常驻房间模型自己的统计——无几何的在册面板按库点名，限定域之外的库单独成一句
    // （第 5 轮 Q20 (a)）。哪些库在限定域里由这里对 `watch_scope` 说。进程内读数，不套预算。
    let room_build = json!({
        "resident": aios_database::fast_model::room_resident::resident_health(
            aios_database::data_interface::watch_scope::admits,
        ),
        "bootstrap": aios_database::data_interface::initialization_phase::InitializationCoordinator::global()
            .snapshot()
            .room_bootstrap,
        // 反向传播停放给别的库的根级工作项（ADR-073 D13，U3 b 档）：`{dbnum: {entries, elements, oldest_age_ms,
        // segments}}`，进程内读数；`{}` = 谁也不欠谁。停放物由那个库的下一个任务消费、成功后清空。
        "parked": aios_database::data_interface::room_reverse::parked_health(),
        // 欠账点名（issue #57）：库上整库对齐代号与常驻代号不等（含从没盖过、或盖章后按别代写过根）
        // 的库。不读 stderr 就能看见「是哪几间库欠着整库房间重算」；`null` = 这一面不作数
        // （开关关着 / 非落盘 / 常驻没装上），别拿它当零欠账。
        "alignment_debt": aios_database::data_interface::room_recompute::alignment_debt_health().await,
        // 欠账清扫器（issue #153 / #165）最近一次 tick：
        // `{in_flight, last_tick_at, last_swept, skipped, last_panic, failures}`。
        // 看 `last_swept[].scope` 区分 `whole_library` / `skipped` / `backoff`；
        // `failures` 反映连续补失败次数与剩余退避拍数。
        "debt_sweep": aios_database::data_interface::room_recompute::debt_sweep_health(),
        // 最近一次「重新初始化房间模型」的回执（Spec 036 FR-041）：进行中的、做完的、没做成的都在这一格，
        // 清理 / 生成 / 重算三段各自的数与失败原因；重启后从 `room_build:main` 读回。`null` = 从没跑过。
        "reinit": aios_database::fast_model::room_reinit::health(),
    });
    let read_through = match within_health_budget(state.element_attributes.health()).await {
        Some(health) => health,
        None => {
            degraded.push("read_through");
            aios_database::data_interface::element_attributes::ReadThroughHealth::default()
        }
    };
    Json(json!({
        // 有分项没在预算内答完就不是 ok：库半死不活时这个字段是唯一一眼可见的
        // 信号，剩下的看 degraded_sections。
        "status": health_status(&degraded, &blocking_conditions),
        "core": core,
        "mirror": {
            "status": "ready",
            "endpoint": sul_db.get("endpoint").cloned().unwrap_or(Value::Null),
            "watermark_mirror_enabled": aios_database::data_interface::dbnum_state::DbnumState::watermark_mirror_enabled(),
            "watermark_mirrored_dbnums": aios_database::data_interface::dbnum_state::DbnumState::mirrored_dbnums(),
            // 层级索引（`tree_idx`）后台对账最近一次对各库的结果：进程内的记录，不问库。
            "tree_idx": aios_database::data_interface::tree_idx::last_reconciles(),
            "spool_depth": read_through.spool_depth,
            "spool_bytes": read_through.spool_bytes,
            "spool_oldest_age_ms": read_through.spool_oldest_age_ms,
            "last_error": sul_db.get("last_disconnect_error").cloned().unwrap_or(Value::Null),
            "last_success": chrono::Utc::now().to_rfc3339(),
        },
        "features": {
            "room": room_feature_status(true, worker_alive),
            "history": {"status": "available"},
            "operations": {"status": "available"},
        },
        // 空数组 = 八个读库分项全部按时答完。非空 = 这些分项的值是降级值，
        // 不是现场真相（`null` 在这里可能是「超时」而不是「表空」）。
        "degraded_sections": degraded,
        // 非空表示查询虽然答上来了，但持久状态本身仍阻断收敛。它与
        // degraded_sections（查询失败/超时）严格分开，避免把真死信误报成读库故障。
        "blocking_conditions": blocking_conditions,
        // 必备数据库有没有入到启动时文件的最新会话：结论（off / loading / ready / failed）、原因与逐库状态。
        "essential_data": essential_data,
        "project": state.identity.project,
        "mdb": state.identity.mdb,
        "namespace": state.identity.namespace,
        "mdb_closure": mdb_closure,
        "dabacon_tags": dabacon_tags,
        "http": http_addresses,
        // 数据面读路由只剩 direct（legacy db 读路由 2026-09-08 随 refactor plan S4 退役）。
        // 键保留：plant-ui M1 拿 `data_read_mode == "direct"` 配 `worker_alive` 判形态，
        // 老客户端还在读它；值从此是常量。
        "data_read_mode": "direct",
        // 数据面形态（2026-09-05 起默认 read-through）：`pe` / `ATT_*` 行是摄入来的还是
        // 随模型生成写透的。客户端拿它决定「查空」怎么说话——读透下缺行 = 还没读到，
        // 摄入下缺行 = 还在灌；`applied_sesno` 在读透下恒 0，不是落后。
        "data_face": aios_database::options::data_face().as_str(),
        "read_through": read_through,
        "version": aios_database::build_info::VERSION,
        "build_id": aios_database::build_info::BUILD_ID,
        // GitHub #73：部署后核「换了哪一版 vendor」看这三格；它们也是生成器指纹的前三段。
        "e3d_model_build_id": aios_database::build_info::E3D_MODEL_BUILD_ID,
        "e3d_io_build_id": aios_database::build_info::E3D_IO_BUILD_ID,
        "e3d_attlib_build_id": aios_database::build_info::E3D_ATTLIB_BUILD_ID,
        "started_at": aios_database::data_interface::task_registry::process_started_at(),
        "capabilities": model_capabilities(),
        "queue_paused": aios_database::data_interface::batch_scheduler::BatchScheduler::global().is_paused(),
        // 冷启动开关（默认 true）与它此刻的姿态。「服务活着、队列有货、就是不动」
        // 有三种完全不同的成因：运维按了暂停（queue_paused）、冷启动还没被真实增量
        // 上弦（auto_work_armed=false，队列里那些行在 /queue 上是 held）、或者 worker
        // 真的死了（worker_alive）。少了中间这个字段，前两种在接口上分不出来。
        "startup_autorun": aios_database::options::startup_autorun(),
        "auto_initialize_new_dbnums": aios_database::options::auto_initialize_new_dbnums(),
        // 初始化准入门最近一轮重扫拦下的库（进程内快照，不读库）。「服务健康、队列
        // 空、新库就是不动」少了这一格只能翻 sweep 日志；逐库真值（按水位现算）在
        // /dbnums 的 awaiting_manual_initialization。开关打开或没有新库时是空数组。
        "awaiting_manual_initialization": aios_database::data_interface::increment_manager::awaiting_manual_initialization_snapshot(),
        // 两段增量的最终生效值（含环境变量覆盖）。房间归属随生成根同步计算，
        // 不再是一条可独立关闭的阶段。
        "data_incremental": aios_database::options::data_incremental(),
        "model_incremental": aios_database::options::model_incremental(),
        // 房间归属计算的开关（默认 false，ADR-073 D1 逐根房间归属那一步）。关着时生成根
        // 与 model_sesno 照常推进，只跳过房间边重算；重新打开不自动补历史欠账。这个字段让
        // 客户端知道「模型一致」是否包含房间归属。
        "room_membership": aios_database::options::room_membership(),
        "storage_version": storage_version_health(),
        // PBS 树重建（`fast_model::pbs_rebuild`）：部署面板的 PBS 卡片按 `/health.pbs` 读状态与阶段；只读进程内回执，不读库。
        "pbs": aios_database::fast_model::pbs_rebuild::health(),
        "model_cache": model_cache_health(true),
        // 本项目此刻生效的最小交付单元名词表。客户端要按元素归并生成根时只能靠它
        // ——`delivery_unit_types` 能整体替换默认值、`append_delivery_unit_types`
        // 能扩充，硬编码那四个默认名词在改过配置的项目上会静默算错。进程内
        // OnceLock，不读库，因此不套 within_health_budget。
        "delivery_unit_types": aios_database::data_interface::generation_root::configured_delivery_unit_types(),
        "auto_work_armed": aios_database::data_interface::batch_scheduler::BatchScheduler::global().is_auto_work_armed(),
        "initialization": aios_database::data_interface::initialization_phase::InitializationCoordinator::global().snapshot(),
        // direct 形态自 2026-09-02 起也起 worker（只不起 watcher），这里一律报真值。
        // 客户端（plant-ui M1）把 `data_read_mode == "direct"` 且本字段为 `null` 判成
        // 「服务不消化执行请求」并灰掉执行入口——老版本服务端就是那个形状。
        "worker_alive": worker_alive,
        "worker_idle_secs": worker_idle_secs,
        // 数据批次内部最昂贵、过去完全不可见的 CATA 依赖阶段。字段为空表示当前
        // 没有依赖闭包在跑；非空时携带任务、文件、计数与 300s 停滞截止时间。
        "active_dependency": aios_database::data_interface::task_registry::TaskRegistry::global()
            .active_dependency_snapshot(),
        // 解析错误清单（表空是 null）。模型生成侧的失败有 pending 行的 last_error
        // 与死信计数，解析侧此前只有一句会滚走的 warn——`element_parse_skipped` 之后
        // 元素按 cache-miss 静默跳过，事后没有任何查询能说出它是谁。
        "parse_errors": parse_errors,
        // 布尔降级清单（表空是 null）。载不进 manifold 的网格现在跳过这一件继续跑，
        // 于是 `model_update_pending` 那一行不再产生——少了这本账，「这个件的洞没
        // 切」就只剩控制台上一句会滚走的话。
        "geom_errors": geom_errors,
        // 空闲轮 panic 账本（从没 panic 过是 null）。`parked: true` = 同一句 panic
        // 连撞到上限、空闲轮已停跑，房间收敛与范围重扫一并暂停——旗子还立着、心跳
        // 也在跳，少了这个字段，外面看到的是一个「健康但什么都不收敛」的服务。
        "idle_round_panic": aios_database::data_interface::batch_worker::idle_round_panic_snapshot(),
        // 数据批次连败账本（从没失败过是 null）。`parked: true` = 该 dbnum 同右端
        // 连败到上限、重扫已停止自动重跑——水位差还在但没人再追，只有新会话或
        // 人工执行会解开；不摆出来的话它与「一直没增量」在外面看不出区别。
        "batch_failures": aios_database::data_interface::batch_worker::batch_failure_snapshot(),
        // 整库模型重排（模型水位从没盖过的库，每次重试都重算全库）连着失败了几次、上限多少；到上限的库同时
        // 出现在上面那一格里（`cause = whole_library_retry_limit`）。`null` = 没有这种失败。
        "whole_library_retries": aios_database::data_interface::batch_worker::whole_library_retry_snapshot(),
        // 节点生成带出入库（Spec 041）：开关、此刻带着节点标记在跑 / 在等的库、队列暂停而有放行的批次在跑时的说明、
        // 最近几次判定。只读进程内状态。
        "node_generate_ingest": aios_database::data_interface::node_generate_ingest::health_block(),
        // 任务内设备派生量重算的最近一次回执（GitHub #88；进程内，不读库）。`null` = 本进程还没在任务里
        // 重算过；`deferred_total` 非零 = 有设备 / 阀门因为到期留着旧派生量，要靠手动 `update_cal_equip` 回补。
        "equip_derived": aios_database::fast_model::cal_model::equip_model::equip_derived_snapshot(),
        // 模型根失败退避（GitHub #72 / ADR-090 D1；进程内账本，不读库）。`null` = 没有根在退避；否则
        // `backing_off` 是总数、`samples` 点名最快到期的几根。退避中的根仍算「还在赶」、仍拦水位，只是这会儿不重算。
        "model_root_backoff": aios_database::data_interface::model_root_ledger::backoff_snapshot(),
        // 稳态模型补偿累计入队数（WP-E / ADR-090 D1）：周期对账拍上「数据追平、模型落后」
        // 的库补了几条 ModelOnly。0 = 还没补过（追平的库不算）。
        "model_catch_up_enqueued_total": aios_database::data_interface::startup_reconcile::model_catch_up_enqueued_total(),
        // 运行期目录版本核对的最近一次回执（H1，2026-09-08；进程内，不读库）。摄入形态下
        // 目录库不进数据批次，目录换了版只有这一条路让模型面知道：sweep 看见目录文件会话
        // 前移 / 周期对账那一拍 / `/update/execute`。`null` = 本进程还没跑过运行期核对
        // （启动那一次在 `initialization.startup.reconcile`）；`stale_catalogue_dbnums` 非空
        // 且 `catalogue_cascade_degraded` 为真 = 前移了却没能精确反查，看 `catalogue_cascade`。
        "catalogue_reconcile": aios_database::data_interface::model_coverage::catalogue_reconcile_snapshot(),
        // 运行期生成器身份核对的最近一次回执（GitHub #73；`/update/execute` 触发，启动那一次在
        // `initialization.startup.reconcile.generator_stale_dbnums`）。`null` = 本进程还没跑过；`stale` 非空 =
        // 有库的几何是别的版本 e3d-model 算的，`enqueued` 是已排整库重排的那几个。
        "generator_reconcile": aios_database::data_interface::generator_reconcile::snapshot(),
        "model_concurrency": aios_database::data_interface::model_concurrency::snapshot(),
        "geometry_concurrency": aios_database::fast_model::concurrency::snapshot(),
        // tokio 调度延迟（specs/033 T003）：定时器「该醒」与「真醒」的差。CPU 密集段
        // 占住 worker 时它先涨，而此前这件事只有「/health 感觉有点卡」这种印象。
        // `sampling: false` = 采样任务没起来，与「延迟为 0」不是一回事。
        "runtime_lag": aios_database::runtime_lag::snapshot(),
        "spatial_serial": aios_database::fast_model::spatial_state::spatial_serial_snapshot(),
        "sul_db": sul_db,
        // `window_blocks` / `spatial_reconcile` / `model_update_pending` /
        // `model_update_pending_observation` 四格随第二条异步账退了（ADR-072 D5，spec §7）：
        // 数据侧确定性失败跨重启的那一份在 `logs/batch-failures-*.jsonl`（`batch_failures`
        // 是进程内那一份）；写库中途死掉的库看 `/dbnums` 每行的 `write_state`。
        "dbnum_consistency": dbnum_consistency,
        "dbnum_consistency_observation": health_census_observation(),
        // 强制范围重生成（先删后生成）还没补回来的范围（issue #59，进程内登记表，不读库）：`pending`
        // 非零 = 有范围被先删了、还没生成回来或还没确认落盘；`samples` 点名并带最近一次失败摘要，
        // `resume` 是启动续跑走到哪了。与两枚水位一样是仪表，不进 degraded / blocking。
        "model_scope_regen": aios_database::data_interface::model_scope_regen::health_snapshot(),
        // 空间树状态机 + 文件/库指纹（现读现比）+ 本次启动的装载裁决
        // （reused / replayed / rebuilt / migrated / degraded / preloaded）。
        // 十五键契约钉在 aabb_tree 的渲染器旁（台账 G-02 契约迁移）。
        // drift=true 而 spatial_reconcile 又无 pending，说明树在静默漂移——正是
        // 启动判据要在下次重启拦下的那类状态，这里让它运行中就可见。
        "spatial_tree": spatial_tree,
        // 结构面板枚举失败时随水位原子置位；只有成功的全量房间重建会清除。
        "room_build": room_build,
        // 静态资源是可选能力（spec §7）：false = 目录缺失、/assets 在 404，
        // REST/WS 不受影响。没有这个字段，降级只在启动日志里出现一次。
        "static_assets": state.static_assets,
        // 非空 = 本进程被 `--debug-dbnum` 圈住了，只处理这几个库的数据批次。
        "debug_dbnums": debug_dbnums,
        // 非空 = 本进程的增量监听范围被 `watch_dbnums` / `--watch-dbnum` 收窄了；
        // `watch_dbnums_origin` 说清是配置写的还是这次命令行给的。
        "watch_dbnums": watch_dbnums,
        "watch_dbnums_origin": watch_dbnums_origin,
        // 非空 = 本进程库初始化时只生成这些类型的生成根（`model_incremental_types`
        // / `AIOS_MODEL_INCREMENTAL_TYPES`），其余类型的根不生成；数据增量与增量路的
        // 模型生成不受影响。`model_incremental_types_origin` 说清是配置写的还是环境变量给的。
        "model_incremental_types": model_incremental_types,
        "model_incremental_types_origin": model_incremental_types_origin,
        // true = 持久层不落盘，库随进程消失（`mem`）。
        // 这一栏必须在场：看见数据「不见了」的人得能一眼分清是没写进去还是根本没落盘。
        // 它只说落盘：端点与介质由 `sul_db.endpoint` 与 `sul_db.medium` 回答（自带存储
        // 两档退役之后两个答案恰好一致，但别把这一栏当成端点判据来读）。老客户端只认得
        // 这一栏，所以留着。
        "in_memory_db": !aios_database::options::store_mode().is_durable(),
        "tree_sources": {
            "direct": true,
            "db": aios_database::options::store_mode().is_durable(),
            "default": "direct",
        },
    }))
}

/// GET /api/v1/trace — 取进程内的增量链路追踪环形缓存。
///
/// 之所以要有它：任务终态不落库，服务一拆栈证据就全没了。2026-08-17 的两次
/// live 轮次都因此无法复核（计划 §2）。缓存溢出时 `dropped` 会如实说出丢了几条。
pub async fn trace(Query(query): Query<TraceQuery>) -> Json<serde_json::Value> {
    Json(aios_database::data_interface::debug_scope::snapshot(
        query.dbnum,
        query.limit.unwrap_or(0),
    ))
}

#[derive(Debug, Deserialize)]
pub struct TraceQuery {
    pub dbnum: Option<u32>,
    pub limit: Option<usize>,
}

/// GET /api/v1/error-log — 落盘错误事件的统一时间线。
///
/// 合并 `logs/` 下两个文件族：批次失败与 park（`batch-failures-*.jsonl`）、队列
/// 停滞（`queue-stalls-*.jsonl`）。合并是这个端点的全部意义——8191 批次失败与
/// 30999 队列停滞是同一件事的两端，分成两个文件看，人得自己在脑子里按时刻并一遍。
///
/// 与 `/api/v1/tasks` 的分工：那边的回执更全（整份 `DataBatchTaskResult`），但它
/// 活在进程内存里，重启即清空——而人发现「怎么一直不动」时，往往已经重启过一次
/// 了。这个端点读磁盘，所以面板在重启之后仍答得出「上一次为什么失败」。
///
/// `limit` 缺省 40、上限 200：一条记录带全部 warnings，净窗口的口径标注一条就上
/// 百字，放开了会把单响应体积契约撑破。
pub async fn error_log(
    State(state): State<AppState>,
    Query(query): Query<ErrorLogQuery>,
) -> Json<serde_json::Value> {
    let kinds = query
        .kind
        .as_deref()
        .map(|kind| vec![kind])
        .unwrap_or_default();
    let project = query.project_filter(&state);
    Json(aios_database::data_interface::batch_failure_log::recent(
        &kinds,
        project.as_deref(),
        query.dbnum,
        query.limit.unwrap_or(40).min(200),
    ))
}

#[derive(Debug, Deserialize)]
pub struct ErrorLogQuery {
    /// 记录的 `event` 值：`batch_failure` / `batch_park` / `queue_stall`。
    pub kind: Option<String>,
    pub dbnum: Option<u32>,
    pub limit: Option<usize>,
    /// 缺省 = 只看本服务登录的项目；`all` = 不筛；其余值 = 指定项目。
    pub project: Option<String>,
}

impl ErrorLogQuery {
    /// 默认只给本服务这个项目的记录：这本账落在进程工作目录下、跨配置改动活着，
    /// 同一个目录先后跑过两个 `project_name` 时，`?dbnum=8191` 会把上一份配置留下
    /// 的记录一并端出来——而库号空间只在项目内唯一（ISSUE-025 §五 5a）。服务自己
    /// 知道它登录的是哪个项目，这件事不该问人；要看全部显式 `?project=all`。
    fn project_filter(&self, state: &AppState) -> Option<String> {
        match self.project.as_deref() {
            Some("all") => None,
            Some(explicit) => Some(explicit.to_string()),
            None => Some(state.identity.project.clone()),
        }
    }
}

/// GET /api/v1/batch-failures — 只读同名那一族（`batch-failures-*.jsonl`）。
///
/// 与 [`error_log`] 的分界就是名字本身：这条只回答「批次失败与 park」，那条把队列
/// 停滞也并进同一条时间线。留着窄的这条，是因为「给我这个库的失败记录」是个独立
/// 且高频的问题，让调用方自己去 `error-log` 上拼两个 `kind` 是把口径推给了调用方。
pub async fn batch_failures(
    State(state): State<AppState>,
    Query(query): Query<ErrorLogQuery>,
) -> Json<serde_json::Value> {
    let project = query.project_filter(&state);
    Json(aios_database::data_interface::batch_failure_log::recent(
        &["batch_failure", "batch_park"],
        project.as_deref(),
        query.dbnum,
        query.limit.unwrap_or(20).min(200),
    ))
}

/// POST /api/v1/query — the fixed read-only MCP query contract over HTTP.
pub async fn query(
    State(state): State<AppState>,
    Json(request): Json<QueryReq>,
) -> Result<Json<aios_database::query_service::QueryResponse>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    state
        .queries
        .execute(&request.tool, request.arguments)
        .await
        .map(Json)
        .map_err(ApiError::from_query)
}

#[derive(Debug, Default, Deserialize)]
pub struct TreeReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    #[serde(default)]
    pub refno: Option<String>,
    /// `/tree/roots` 的根 noun 过滤（`SITE,APPLDW`、分组入口 `GPWL`）；缺省 `SITE`。见 [`requested_root_nouns`]。
    #[serde(default)]
    pub nouns: Option<String>,
    /// `/tree/children` 的视图：`1` / `true` 回解析视图（GPWL / GPSET 的 GPITEM 换成 `GPREF` 指向的
    /// 设计元素），缺省回存储视图。见 [`tree_resolved_view`]。
    #[serde(default)]
    pub resolved: Option<String>,
    /// 模型树数据源：`direct`（默认，e3d-io 直读项目数据）或 `db`（SurrealDB 查询接口）。
    #[serde(default)]
    pub source: Option<String>,
}

/// `resolved=`：缺省 / 空 / `0` / `false` 是存储视图，`1` / `true` 是解析视图；别的值 400，
/// 不猜——猜错了前端会把存储视图当解析视图显示。
pub(crate) fn tree_resolved_view(request: &TreeReq) -> Result<bool, ApiError> {
    match request.resolved.as_deref().map(str::trim) {
        None | Some("" | "0") => Ok(false),
        Some("1") => Ok(true),
        Some(value) if value.eq_ignore_ascii_case("false") => Ok(false),
        Some(value) if value.eq_ignore_ascii_case("true") => Ok(true),
        Some(value) => Err(ApiError::bad_request(format!(
            "resolved 只接受 1 / 0 / true / false: {value}"
        ))),
    }
}

pub(crate) fn tree_refno(request: &TreeReq) -> Result<RefU64, ApiError> {
    let raw = request
        .refno
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("缺少 refno"))?;
    RefU64::from_str(raw).map_err(|_| {
        ApiError::bad_request(format!(
            "refno 格式非法（应为 a/b，如 24381/100677）: {raw}"
        ))
    })
}

/// 树节点外包一格 `dbnum`。
///
/// `EleTreeNode` 是 aios_core 的类型，plant-ui 用 serde 原样解它，所以不在类型上加字段
/// ——在 JSON 层外包一格，多余字段旧消费者照旧忽略。浏览器端（plant3d-web）的缓存、
/// 可见性、选中全按 dbnum 分桶，而 refno 的前半段只是 ref0，不是库号（见
/// `CONTEXT.md`「Ref0 库归属」）；库号只有服务端的骨架答得出来。
pub(crate) fn tree_nodes_with_dbnum(
    service: &aios_database::data_interface::direct_tree::DirectTreeService,
    nodes: Vec<aios_core::pdms_types::EleTreeNode>,
) -> Result<Vec<Value>, ApiError> {
    nodes
        .into_iter()
        .map(|node| tree_node_value(&node, service.dbnum_of(node.refno.refno())))
        .collect()
}

pub(crate) fn db_tree_nodes_to_json(
    rows: Vec<aios_database::data_interface::db_tree::DbTreeNode>,
) -> Result<Vec<Value>, ApiError> {
    rows.into_iter()
        .map(|row| tree_node_value(&row.node, row.dbnum))
        .collect()
}

/// GET /api/v1/tree/roots[?nouns=SITE,APPLDW] — roots decoded from DESI files by e3d-io or queried from SurrealDB (`?source=db`).
///
/// 库的 WORLD 直接成员里有两类生成根：`SITE` 与 `APPLDW`，构件集合互不重叠、合起来才是整库
/// （`docs/guides/rvm-check-batch.md`）。缺省只给 `SITE`，保持模型树等既有调用方的形状；
/// 要整库口径得显式点名 `?nouns=SITE,APPLDW`（`rvm-check` 的批量根枚举就是这个口径）。
///
/// 逐库读 WORL 成员表是文件 I/O，放 `spawn_blocking`。
pub async fn tree_roots(
    State(state): State<AppState>,
    Query(request): Query<TreeReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let source = aios_database::data_interface::db_tree::TreeSource::parse(request.source.as_deref())
        .map_err(ApiError::bad_request)?;
    let nouns = requested_root_nouns(request.nouns.as_deref())?;
    if source == aios_database::data_interface::db_tree::TreeSource::Db {
        aios_database::data_interface::db_tree::ensure_db_tree_available()
            .map_err(|error| ApiError::from_domain(error.into()))?;
        let extra = aios_database::options::extra_element_dbnums();
        let rows = aios_database::data_interface::db_tree::db_tree_roots_on(
            &aios_core::SUL_DB,
            &state.identity.mdb,
            &nouns,
            &extra,
        )
        .await
        .map_err(ApiError::from_domain)?;
        let nodes = db_tree_nodes_to_json(rows)?;
        return Ok(Json(json!({
            "source": "db",
            "project": state.identity.project,
            "mdb": state.identity.mdb,
            "nouns": nouns,
            "nodes": nodes,
        })));
    }
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let worker = service.clone();
    let nouns_for_scan = nouns.clone();
    let nodes = tokio::task::spawn_blocking(move || {
        let nouns = nouns_for_scan
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        worker.roots_of_nouns(&nouns)
    })
    .await
    .map_err(|error| ApiError::from_domain(anyhow::anyhow!("tree roots 任务异常结束: {error}")))?
    .map_err(ApiError::from_domain)?;
    let nodes = tree_nodes_with_dbnum(&service, nodes)?;
    Ok(Json(json!({
        "source": "direct",
        "project": service.project(),
        "mdb": service.mdb(),
        "nouns": nouns,
        "nodes": nodes,
    })))
}

/// `/tree/roots` 的 `nouns=` 过滤：缺省 `["SITE"]`，接受 `SITE` / `APPLDW` / `GPWL`（大小写不敏感）。
///
/// 只放这三类 WORLD 直接成员：`SITE` / `APPLDW` 是生成根；`GPWL` 是分组（GPSET）的入口，只供树导航，
/// 自己不是生成根。其余 noun 出现在 WORLD 下属于数据异常，静默放过会让「整库」这个词失去意义。
pub(crate) fn requested_root_nouns(raw: Option<&str>) -> Result<Vec<String>, ApiError> {
    let Some(raw) = raw else {
        return Ok(vec!["SITE".to_string()]);
    };
    let mut out = Vec::new();
    for noun in raw
        .split(',')
        .map(str::trim)
        .filter(|noun| !noun.is_empty())
    {
        let upper = noun.to_ascii_uppercase();
        if upper != "SITE" && upper != "APPLDW" && upper != "GPWL" {
            return Err(ApiError::bad_request(format!(
                "nouns 只接受 SITE / APPLDW（WORLD 直接成员里的生成根）与 GPWL（分组入口）: {noun}"
            )));
        }
        if !out.contains(&upper) {
            out.push(upper);
        }
    }
    if out.is_empty() {
        return Err(ApiError::bad_request(
            "nouns 不能为空；要整库口径请写 nouns=SITE,APPLDW".to_string(),
        ));
    }
    Ok(out)
}

/// GET /api/v1/tree/children?refno=a/b — exact stored member order.
///
/// 逐成员解析元素记录是文件 I/O（大成员表更明显），放 `spawn_blocking`。
pub async fn tree_children(
    State(state): State<AppState>,
    Query(request): Query<TreeReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let source = aios_database::data_interface::db_tree::TreeSource::parse(request.source.as_deref())
        .map_err(ApiError::bad_request)?;
    let parent = tree_refno(&request)?;
    let resolved = tree_resolved_view(&request)?;
    if source == aios_database::data_interface::db_tree::TreeSource::Db {
        aios_database::data_interface::db_tree::ensure_db_tree_available()
            .map_err(|error| ApiError::from_domain(error.into()))?;
        let rows = aios_database::data_interface::db_tree::db_tree_children_on(&aios_core::SUL_DB, parent)
            .await
            .map_err(ApiError::from_domain)?;
        let nodes = db_tree_nodes_to_json(rows)?;
        return Ok(Json(json!({
            "source": "db",
            "parent": RefnoEnum::from(parent).to_pdms_str(),
            "view": "stored",
            "nodes": nodes,
        })));
    }
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    if resolved {
        return tree_children_resolved(service, parent).await;
    }
    let worker = service.clone();
    let nodes = tokio::task::spawn_blocking(move || worker.children(parent))
        .await
        .map_err(|error| {
            ApiError::from_domain(anyhow::anyhow!("tree children 任务异常结束: {error}"))
        })?
        .map_err(ApiError::from_domain)?;
    let nodes = tree_nodes_with_dbnum(&service, nodes)?;
    Ok(Json(json!({
        "source": "direct",
        "parent": RefnoEnum::from(parent).to_pdms_str(),
        "view": "stored",
        "nodes": nodes,
    })))
}

/// `/tree/children?resolved=1`：分组父节点的行换成解析成员（契约见
/// `docs/plans/2026-11-08-gpwl-gpset-group-nodes-dev-plan.md` §2.1）。
///
/// 三种行各有三键口径（`validation-contract.md` VAL-CONTRACT-001/002/003）：主链子节点三键都不出现；
/// GPITEM 解析成员 `via` = 那个 GPITEM、`secondary: true`、`rule: false`；规则成员 `via: null`、
/// `secondary: true`、`rule: true`。`unresolved` 只在有坏槽时出现。新增的 refno 字段与
/// `nodes[].refno` 同一 serde 形状。
pub(crate) async fn tree_children_resolved(
    service: std::sync::Arc<aios_database::data_interface::direct_tree::DirectTreeService>,
    parent: RefU64,
) -> Result<Json<serde_json::Value>, ApiError> {
    let worker = service.clone();
    let layer = tokio::task::spawn_blocking(move || worker.resolved_children(parent))
        .await
        .map_err(|error| {
            ApiError::from_domain(anyhow::anyhow!("tree children 任务异常结束: {error}"))
        })?
        .map_err(ApiError::from_domain)?;
    resolved_children_body(parent, &layer, |refno| service.dbnum_of(refno)).map(Json)
}

/// 坏槽明细的线上形状：每项 `{ via, target, reason }`。
///
/// 三个端点共用这一个函数——`/tree/children?resolved=1`、`/model/generate`、`/model/records`。
/// 同名键 `unresolved` 必须逐字段同形状，客户端才能共用解析（`validation-contract.md`
/// VAL-GEN-004 / VAL-GEN-005）。
///
/// 两条口径已拍定，不要另选：
/// 1. `via` / `target` 用 `RefnoEnum` 的**下划线形**（`"2_15"`），与 `resolved_children_body`
///    的行内 `via` 一致；既有的 `scope_refnos` 保持斜杠形（`"2/15"`）不改，两套写法并存是现状。
/// 2. `reason` 走 `UnresolvedReason::as_str()`。该枚举**没有** `Serialize`/`Display`
///    （`group_membership.rs:71-119` 只有 `Debug, Clone, Copy, PartialEq, Eq`），`as_str()` 是
///    唯一出口，7 个码不得增删、不得自造。
///
/// 空表时由调用方**省略**整个键，不写显式 `[]`（沿用 `resolved_children_body` 的
/// `!is_empty()` 守卫风格）。
pub(crate) fn unresolved_slots_json(
    slots: &[aios_database::data_interface::group_membership::UnresolvedSlot],
) -> Vec<Value> {
    slots
        .iter()
        .map(|slot| {
            json!({
                "via": RefnoEnum::from(slot.via),
                "target": slot.target.map(RefnoEnum::from),
                "reason": slot.reason.as_str(),
            })
        })
        .collect()
}

/// [`tree_children_resolved`] 的回执本体。与取数分开，分组契约的响应快照（`tests/fixtures/group-contract/`）
/// 才能直接喂内存里的一层。
pub(crate) fn resolved_children_body(
    parent: RefU64,
    layer: &aios_database::data_interface::direct_tree::ResolvedChildren,
    dbnum_of: impl Fn(RefU64) -> Option<u32>,
) -> Result<Value, ApiError> {
    let mut nodes = layer
        .nodes
        .iter()
        .map(|row| tree_node_value(&row.node, dbnum_of(row.node.refno.refno())))
        .collect::<Result<Vec<_>, _>>()?;
    for (value, row) in nodes.iter_mut().zip(&layer.nodes) {
        // 三键（`via` / `secondary` / `rule`）按行类型独立决定，不能共用一个守卫：
        // `via == None` 有两种行——主链子节点与规则成员。旧写法
        // `if let (Some(via), Some(object)) = (row.via, ...)` 把两者一起吞掉，于是规则成员
        // 三键全不输出、`rule: true` 永远发不出去（`validation-contract.md` VAL-CONTRACT-003）。
        if !row.rule && row.via.is_none() {
            // 主链子节点：三个键都不出现（是缺失，不是 `null`）。VAL-CONTRACT-001。
            continue;
        }
        let Some(object) = value.as_object_mut() else {
            continue;
        };
        // 规则成员没有经由的 GPITEM，但 `via` 这个键**必须出现**且值为 `null`
        // （AGENTS.md 实现约束 11）。GPITEM 解析成员照旧写那个 GPITEM 的 refno。
        object.insert(
            "via".into(),
            match row.via {
                Some(via) => json!(RefnoEnum::from(via)),
                None => Value::Null,
            },
        );
        object.insert("secondary".into(), json!(true));
        object.insert("rule".into(), json!(row.rule));
    }
    let mut body = json!({
        "source": "direct",
        "parent": RefnoEnum::from(parent).to_pdms_str(),
        "view": "resolved",
        "nodes": nodes,
    });
    if !layer.unresolved.is_empty() {
        body["unresolved"] = Value::Array(unresolved_slots_json(&layer.unresolved));
    }
    Ok(body)
}

/// 树行的线上形状：`EleTreeNode` 原样序列化，再补只有服务端答得出的库号（见 [`tree_nodes_with_dbnum`]）。
pub(crate) fn tree_node_value(
    node: &aios_core::pdms_types::EleTreeNode,
    dbnum: Option<u32>,
) -> Result<Value, ApiError> {
    let mut value =
        serde_json::to_value(node).map_err(|error| ApiError::from_domain(error.into()))?;
    if let Some(object) = value.as_object_mut() {
        object.insert("dbnum".into(), json!(dbnum));
    }
    Ok(value)
}

#[derive(Debug, Default, Deserialize)]
pub struct MeshQuery {
    /// 精度档：缺省 / 0 = 原网格；1 = 显示用粗网格（`mesh_lod1::LOD1_DIR`，生成时开 `AIOS_MESH_LOD1`
    /// 或回填接口写出）。
    pub lod: Option<u8>,
}

/// `?lod=` → 读哪个目录：0 = 网格目录本身，1 = 粗网格子目录（名字带策略版本），其他档位 400。
/// 在读盘之前判：档位不对不该让客户端等一次 404。
pub(crate) fn lod_mesh_dir(
    base: std::path::PathBuf,
    lod: u8,
) -> Result<std::path::PathBuf, ApiError> {
    match lod {
        0 => Ok(base),
        1 => Ok(aios_database::fast_model::mesh_lod1::lod1_dir(&base)),
        other => Err(ApiError::bad_request(format!("lod 只支持 0 或 1: {other}"))),
    }
}

/// GET /api/v1/meshes/{geo_hash}.glb | {geo_hash}.mesh — 同一份网格的两种线上形态。
///
/// `.glb`：磁盘 `.mesh`（rkyv 归档）现场转 glTF 二进制——浏览器旧口径，plant3d-web
/// 切 `.mesh` 直连后留一个发布周期再收（2026-09-09 拍板）。
/// `.mesh`：原样吐 rkyv 字节，零转换。布局对前端是冻结契约：语料按内容寻址落盘，
/// rkyv 一升级连本服务都读不了旧文件，所以「浏览器解 rkyv 会读歪」的顾虑有界——
/// plant3d-web `parseMeshGeometry.ts` 以金样单测钉住布局（见 `mesh_glb.rs` 模块注释）。
///
/// `geo_hash` 是内容寻址键：同一个键永远是同一份几何，所以两种形态都带 `immutable`
/// 缓存头——前端拉过一次就再也不来了。
///
/// 路径参数必须形如 `{hash}.glb` / `{hash}.mesh`，`hash` 只放行 `[0-9A-Za-z_]`：这既是
/// 键的真实字符集，也是唯一一道目录穿越的门。文件不在回 404 `not_found`（与「refno
/// 不存在」同码，客户端可负缓存）；文件在但编不成三角网格回 422 `precondition`——那是
/// 数据的终局，重发同一个键还是同一个结果（只有 `.glb` 会走到这一步）。
///
/// `?lod=1` 读同一个键的**显示用粗精度副本**（`meshes_dir()/lod1-v1/{geo_hash}.mesh`，
/// `fast_model::mesh_lod1`）。没有就 404：那个键要么太小、要么简化省不下多少、要么还没回填，
/// 前端负缓存后用原网格。粗网格**不是**内容寻址的（文件名借 L0 的键，内容随策略版本变），所以
/// 这一档不给 `immutable`：7 天 `max-age`，ETag 带策略版本（`"{geo_hash}-lod1v1"`）。
pub async fn mesh_glb(
    State(state): State<AppState>,
    Path(file): Path<String>,
    Query(query): Query<MeshQuery>,
) -> Result<axum::response::Response, ApiError> {
    let _ = &state;
    let (stem, raw_mesh) = if let Some(stem) = file.strip_suffix(".glb") {
        (stem, false)
    } else if let Some(stem) = file.strip_suffix(".mesh") {
        (stem, true)
    } else {
        return Err(ApiError::bad_request(format!(
            "网格路径应为 {{geo_hash}}.glb 或 {{geo_hash}}.mesh: {file}"
        )));
    };
    if !crate::mesh_glb::is_valid_geo_hash(stem) {
        return Err(ApiError::bad_request(format!(
            "geo_hash 只允许字母、数字与下划线: {stem}"
        )));
    }
    let lod = query.lod.unwrap_or(0);
    let dir = lod_mesh_dir(aios_database::options::meshes_dir(), lod)?;
    let path = dir.join(format!("{stem}.mesh"));
    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found(if lod == 0 {
                format!("网格 {stem} 不存在")
            } else {
                format!("网格 {stem} 没有粗精度副本")
            }));
        }
        Err(error) => {
            return Err(ApiError::from_domain(anyhow::anyhow!(
                "读取网格 {} 失败: {error}",
                path.display()
            )));
        }
    };
    let (payload, content_type) = if raw_mesh {
        // 原样直发：不解析、不转换。合法性由生成侧保证，前端解析器对不上会自己回退；
        // 这里多解析一遍只会把 404/422 的语义搅浑（文件在就该按字节交付）。
        (bytes, "application/octet-stream")
    } else {
        let stem_owned = stem.to_string();
        let glb = tokio::task::spawn_blocking(move || {
            let mesh = aios_core::shape::pdms_shape::PlantMesh::des_from_bytes(&bytes).map_err(
                |error| anyhow::anyhow!("网格 {stem_owned} 不是合法的 .mesh 归档: {error}"),
            )?;
            crate::mesh_glb::plant_mesh_to_glb(&mesh)
        })
        .await
        .map_err(|error| ApiError::from_domain(anyhow::anyhow!("网格转换任务异常结束: {error}")))?
        .map_err(|error| ApiError::precondition(format!("{error:#}")))?;
        (glb, "model/gltf-binary")
    };
    // 内容寻址的 L0 永不改变，给 `immutable`；粗网格借 L0 的名字、内容随策略版本变，只给 7 天。
    let (cache_control, etag) = if lod == 0 {
        ("public, max-age=31536000, immutable", format!("\"{stem}\""))
    } else {
        (
            "public, max-age=604800",
            format!(
                "\"{stem}-lod1v{}\"",
                aios_database::fast_model::mesh_lod1::LOD1_POLICY_VERSION
            ),
        )
    };
    axum::response::Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, content_type)
        .header(axum::http::header::CACHE_CONTROL, cache_control)
        .header(axum::http::header::ETAG, etag)
        .header(axum::http::header::CONTENT_LENGTH, payload.len())
        .body(axum::body::Body::from(payload))
        .map_err(|error| ApiError::from_domain(anyhow::anyhow!("构造网格响应失败: {error}")))
}

/// GET /api/v1/tree/ancestors?refno=a/b — self first, then OWNER chain.
///
/// 逐级点查元素记录是文件 I/O，放 `spawn_blocking`。
pub async fn tree_ancestors(
    State(state): State<AppState>,
    Query(request): Query<TreeReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    resolve_identity(&state, &request.identity)?;
    let source = aios_database::data_interface::db_tree::TreeSource::parse(request.source.as_deref())
        .map_err(ApiError::bad_request)?;
    let start = tree_refno(&request)?;
    if source == aios_database::data_interface::db_tree::TreeSource::Db {
        aios_database::data_interface::db_tree::ensure_db_tree_available()
            .map_err(|error| ApiError::from_domain(error.into()))?;
        let refnos =
            aios_database::data_interface::db_tree::db_tree_ancestors_on(&aios_core::SUL_DB, start)
                .await
                .map_err(ApiError::from_domain)?;
        return Ok(Json(json!({
            "source": "db",
            "refnos": refnos,
        })));
    }
    let service = state
        .direct_tree
        .get()
        .await
        .map_err(ApiError::from_domain)?;
    let (refnos, secondary_parents) = tokio::task::spawn_blocking(move || {
        let refnos = service.ancestors(start)?;
        let secondary_parents = tree_secondary_parents(
            &refnos,
            |refno| service.secondary_parents(refno),
            |group| service.name_of(group),
        );
        Ok::<_, anyhow::Error>((refnos, secondary_parents))
    })
    .await
    .map_err(|error| {
        ApiError::from_domain(anyhow::anyhow!("tree ancestors 任务异常结束: {error}"))
    })?
    .map_err(ApiError::from_domain)?;
    Ok(Json(tree_ancestors_body(refnos, secondary_parents)))
}

/// [`tree_ancestors`] 的回执本体；`secondary_parents` 为 `None` 时省掉这一格（见 [`tree_secondary_parents`]）。
pub(crate) fn tree_ancestors_body(refnos: Vec<RefnoEnum>, secondary_parents: Option<Vec<Value>>) -> Value {
    let mut body = json!({
        "source": "direct",
        "refnos": refnos,
    });
    if let Some(secondary_parents) = secondary_parents {
        body["secondary_parents"] = Value::Array(secondary_parents);
    }
    body
}

/// `/tree/ancestors` 的 `secondary_parents`：主链上每一级被哪些分组收录。
/// 显式 GPITEM 带 `via`；规则命中另加 `rule: true`，`via` 为 null 且键还在。
/// `group_name` 是分组的 `NAME`（无名回 null），每条多一次记录读——这张表通常只有几条。
///
/// 反查表建不出来时只记一条警告并省掉这格：「定位到树」走的是主链，不能被分组层级里的坏数据
/// 拖垮；省掉而不是回空表，免得前端把「不知道」当成「不在任何分组里」。
///
/// 反查与取名由调用方给：线上是 `DirectTreeService::secondary_parents` / `name_of`，分组契约的响应快照
/// 喂内存里的 `GroupIndex`。
pub(crate) fn tree_secondary_parents<P, N>(
    chain: &[RefnoEnum],
    parents_of: P,
    name_of: N,
) -> Option<Vec<Value>>
where
    P: Fn(RefU64) -> anyhow::Result<Vec<aios_database::data_interface::group_membership::SecondaryParent>>,
    N: Fn(RefU64) -> Option<String>,
{
    let mut out = Vec::new();
    for member in chain {
        let parents = match parents_of(member.refno()) {
            Ok(parents) => parents,
            Err(error) => {
                log::warn!("tree ancestors: 分组反查表不可用，省略 secondary_parents: {error:#}");
                return None;
            }
        };
        for parent in parents {
            let mut row = json!({
                "member": member,
                "group": RefnoEnum::from(parent.group),
                "group_noun": parent.group_noun,
                "group_name": name_of(parent.group),
                "via": parent.via.map(RefnoEnum::from),
            });
            // 显式成员不带 `rule`，旧字段保持。规则行才加这一格。
            if parent.rule {
                row["rule"] = json!(true);
            }
            out.push(row);
        }
    }
    Some(out)
}
