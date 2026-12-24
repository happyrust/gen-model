//! L2 回放夹具（`docs/plans/2026-10-25-incremental-update-automated-test-suite-plan.md` §3.1 / §5.2）：
//! 把录好的会话链按 SAVEWORK 逐步「就地」喂给**真的**监听器 / 调度器 / worker / 水位 / 任务表，不要 E3D。
//! 每条用例（`cases/*.json`）一套进程：先在随机回环端口起一台一次性的 `bin/surreal.exe`（rocksdb 在运行目录里，
//! 与 `l3_suite` 同款），再从仓根 `DbOption.toml` 派生一份配置（`project_path` → 影子工程根、`watch_dbnums` 只圈用例
//! 的库、`auto_initialize_new_dbnums = true`、`v_ip` / `v_port` 指向那台 surreal、随机 HTTP 端口），以 `AIOS_STORE_MODE=rocksdb`
//! + `AIOS_DATA_FACE=ingest` 起本仓的 `aios-database.exe`（**摄入形态**——批次 / 水位 / 任务都在这一面；`mem` 存储走的是
//! 读透形态，没有水位，不是本夹具要测的那一层），等该库从会话 S 初始化到三水位相等，然后逐步
//! `db_session_fixture replay-step` → 等 `applied == file_latest == model == to` → 按用例断言（O2 库上行 / O3 回执与水位）。
//! 前置（每条回放用例独立 `#[test] #[ignore]`；缺任一条真跑时显式 `panic!`，不再静默通过）：
//!   `ams000` 硬链接，被回放的 DESI 留空）；
//! - 仓根 `DbOption.toml`（本机开发配置，模板 / 资产路径从它来）。
//! - 仅编译与自测（CI / 无影子根）：`forge test --test increment_replay`（真实回放用例显式记 `ignored`）；
//! - 本机全量回放：`forge test --test increment_replay -- --include-ignored --skip remote:: --nocapture --test-threads=1`；
//! - 只跑单条：`forge test --test increment_replay <test_name> -- --include-ignored --nocapture`
//!   （亦兼容旧环境变量 `AIOS_REPLAY_CASE=<name>`）。

mod assertions;
mod auth;
mod catalogue_seed;
mod case;
mod harness;
mod local_parity;
mod queue;
#[cfg(target_os = "macos")]
mod remote;
mod seed_cache;
mod special;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::Value;

use crate::assertions::{
    assert_catalogue_reconcile, assert_companion_tasks, assert_operator_surface,
    assert_rebuild_parity, assert_room_edges, assert_step, assert_task_history,
    check_increment_budget, check_rvm_compare, compare_with_stash, health_and_log_problems,
    parse_plan_totals, records_differ, restart_parity, room_tables_differ,
};
use crate::case::{
    Case, Step, check_companions, companion_args, companion_of, fresh_init_step_problems,
    known_red_allowed, load_cases, unknown_keys, watch_list,
};
use crate::harness::continuous;
use crate::harness::{
    Env, RoomRow, RoomTables, Service, data_batch_still_closing_for_intent,
    data_batch_still_closing_from_tasks, default_poll_env_enabled, derive_config,
    effective_service_env, environment, fast_poll_allowed_for_case, free_port, is_meta_db_type,
    jsonl_contains_batch_park, latest_terminal_task_id_from_tasks, record_step_applied, repo,
    run_fixture_tool, source_args,
};

/// `rooms_equal_fresh_init` 的一笔待办：哪一步之后记下的（主库的会话、各伙伴库当时所在的会话），和当时的三张房间表。
struct FreshRoomCheck {
    to: u32,
    companions: BTreeMap<u32, u32>,
    tables: RoomTables,
}

const ROOM_TABLE_TOLERANCE: f64 = 0.05;

static SHADOW_BACKUP_SEQ: AtomicUsize = AtomicUsize::new(0);

/// 在回放用例修改影子根里的某个库文件前先备份既有原件（通常是到源工程的只读硬链接），
/// 并在 `Drop`（含提前失败 / panic）时清理写出文件、恢复原件硬链接，避免污染后续用例或遗留缺文件状态。
struct ShadowFileRestoreGuard {
    original: PathBuf,
    backup: Option<PathBuf>,
}

impl ShadowFileRestoreGuard {
    fn guard(project_root: &Path, relative: &str) -> Self {
        assert_no_reparse_parent(project_root, relative);
        let original = project_root.join(relative);
        let backup = if original.is_file() {
            let file_name = original
                .file_name()
                .and_then(|n| n.to_str())
                .expect("shadow db filename");
            let seq = SHADOW_BACKUP_SEQ.fetch_add(1, Ordering::Relaxed);
            let backup_path = original.with_file_name(format!(
                "{file_name}.replay-backup-{}-{seq}",
                std::process::id()
            ));
            if backup_path.exists() {
                let _ = fs::remove_file(&backup_path);
            }
            fs::rename(&original, &backup_path).unwrap_or_else(|e| {
                panic!(
                    "备份 {} 到 {} 失败：{e}",
                    original.display(),
                    backup_path.display()
                )
            });
            Some(backup_path)
        } else {
            None
        };
        Self { original, backup }
    }
}

impl Drop for ShadowFileRestoreGuard {
    fn drop(&mut self) {
        let mut errs = Vec::new();
        if self.original.exists() {
            if let Err(e) = fs::remove_file(&self.original) {
                errs.push(format!("remove {}: {e}", self.original.display()));
            }
        }
        if let Some(backup) = &self.backup {
            if backup.exists() {
                if let Err(e) = fs::rename(backup, &self.original) {
                    errs.push(format!(
                        "rename {} -> {}: {e}",
                        backup.display(),
                        self.original.display()
                    ));
                }
            }
        }
        if !errs.is_empty() {
            let msg = format!("ShadowFileRestoreGuard 清理/恢复失败：{}", errs.join("; "));
            eprintln!("{msg}");
            if !std::thread::panicking() {
                panic!("{msg}");
            }
        }
    }
}

fn early_return_step_problems(case: &Case) -> Vec<String> {
    let mut problems = Vec::new();
    let mut stashed: BTreeMap<u32, BTreeSet<&str>> = BTreeMap::new();
    if let Some(init) = &case.init {
        if init.records_equal_to_step.is_some() || !init.records_translation.is_empty() {
            problems.push("init 没有更早的记录可用于 records_equal_to_step 或 records_translation".into());
        }
        for (present, name) in [
            (init.restart_queued_rebuild, "restart_queued_rebuild"),
            (init.restart_with_model_disabled, "restart_with_model_disabled"),
            (init.rebuild_review.is_some(), "rebuild_review"),
            (init.recover_room_reference, "recover_room_reference"),
            (init.merge_rebuild.is_some(), "merge_rebuild"),
            (init.expect_startup_model_base.is_some(), "expect_startup_model_base"),
            (init.restart_model_stage.is_some(), "restart_model_stage"),
            (init.seed_model_sesno_while_down.is_some(), "seed_model_sesno_while_down"),
            (init.kill_on_log.is_some(), "kill_on_log"),
            (init.restart.is_some(), "restart"),
        ] {
            if present {
                problems.push(format!("init 不会执行 {name}，请放在 steps 中"));
            }
        }
        stashed.insert(case.start, init.stash_records.iter().map(String::as_str).collect());
    }
    for (index, step) in case.steps.iter().enumerate() {
        let label = format!("用例 {} 步 → {}", case.name, step.to);
        if let Some(fault) = step.rebuild_review {
            let invalid_target = match fault {
                case::RebuildReview::Replaced => step.to != case.start,
                case::RebuildReview::Rollback => step.to >= case.start,
            };
            if invalid_target || !step.restart_queued_rebuild || step.restart_with_model_disabled
                || !step.expect_in_sync.is_empty() || index != 0 || case.steps.len() != 1
            {
                problems.push(format!("{label}: 重建核对必须单独执行，不能等待水位追平"));
            }
        }
        if (step.restart_queued_rebuild && (!step.hold_primary || step.no_wait || step.push_while_down ||
            step.rollback_before_rebuild.is_some() || step.interrupt_model_rebuild || step.restart_model_stage.is_some()))
            || (step.restart_with_model_disabled && !step.restart_queued_rebuild)
            || (step.recover_room_reference && (step.hold_primary || step.no_wait || step.push_while_down
                || step.race.is_some() || step.merge_rebuild.is_some() || step.expect_model_sesno_stay.is_some())) {
            problems.push(format!("{label}: 重启或房间补偿步骤组合冲突"));
        }
        if let Some(floor) = step.seed_model_sesno_while_down
            && (!step.hold_primary || step.fail_roots.is_empty() || step.push_while_down
                || step.clear_fail_injection || floor > step.to)
        {
            problems.push(format!("{label}: seed_model_sesno_while_down 需在主库不动的故障注入重启时设置，且不能高于目标会话"));
        }
        if step.expect_failed_roots.is_some() && (step.no_wait || step.hold_primary || step.expect_batch_parked) {
            problems.push(format!("{label}: expect_failed_roots 需要能读取主库任务回执"));
        }
        if step.no_wait && step.expect_model_generator.is_some() {
            problems.push(format!("{label}: no_wait 不会检查 expect_model_generator"));
        }
        if let Some(base) = step.expect_startup_model_base
            && (!step.hold_primary || !(step.clear_fail_injection || step.restart_model_stage == Some(true))
                || !step.fail_roots.is_empty() || step.no_wait || step.expect_batch_parked
                || base >= step.to || step.expect_in_sync.get(&case.dbnum) != Some(&step.to))
        {
            problems.push(format!("{label}: expect_startup_model_base 需在清除故障或启用模型后冷启动，主库不动，起点低于目标且 expect_in_sync 包含主库目标"));
        }
        if step.rollback_before_rebuild.is_some() != step.expect_rebuild_roots.is_some()
            || step.rollback_before_rebuild.is_some_and(|back| back >= step.to || !step.hold_primary)
            || (step.interrupt_model_rebuild && (!step.hold_primary || step.rollback_before_rebuild.is_some()))
        {
            problems.push(format!("{label}: 整库重算场景需要主库保持在目标会话且指定正确的回退与根数"));
        }
        if step.expect_deferred_model.is_some_and(|base| step.restart_model_stage != Some(false)
            || !step.hold_primary || base >= step.to || !step.expect_in_sync.is_empty())
        {
            problems.push(format!("{label}: expect_deferred_model 需要关闭模型冷启动并保留模型缺口"));
        }
        if step.pause_at_finish && (step.merge_rebuild.is_none() || step.expect_model_sesno_stay.is_none()
            || !case.steps.get(index + 1).is_some_and(|next| {
                next.hold_primary && next.clear_fail_injection && next.expect_startup_model_base == Some(0)
            }))
        {
            problems.push(format!("{label}: pause_at_finish 需要合并重算、水位断言和紧随其后的整库恢复步"));
        }
        if step.merge_rebuild.is_some() && (step.hold_primary || step.no_wait || step.push_while_down
            || step.half.is_some() || step.race.is_some() || step.kill_on_log.is_some()
            || step.rollback || step.expect_batch_parked)
        {
            problems.push(format!("{label}: merge_rebuild 需要完整的在线主库同步步"));
        }
        if step.kill_on_log.is_some() && (step.no_wait || step.hold_primary || step.race.is_some()
            || step.expect_model_sesno_stay.is_some() || step.expect_batch_parked)
        {
            problems.push(format!("{label}: kill_on_log 需要等待主库恢复完成"));
        }
        if step.restart_model_stage.is_some() && (step.push_while_down || !step.fail_roots.is_empty()
            || step.clear_fail_injection || step.no_wait
            || (step.hold_primary && step.expect_startup_model_base.is_none() && step.expect_deferred_model.is_none()))
        {
            problems.push(format!("{label}: restart_model_stage 需要独立的主库同步步"));
        }
        if let Some(at) = step.records_equal_to_step {
            let roots = stashed.get(&at);
            if roots.is_none_or(BTreeSet::is_empty) {
                problems.push(format!("{label}: sesno {at} 没有先前的 stash_records"));
            }
            for root in step.records_translation.keys() {
                if !roots.is_some_and(|set| set.contains(root.as_str())) {
                    problems.push(format!("{label}: sesno {at} 没有根 {root} 的平移基线"));
                }
            }
        } else if !step.records_translation.is_empty() {
            problems.push(format!("{label}: records_translation 须指定 records_equal_to_step"));
        }
        if step.restart.as_ref().is_some_and(|restart| restart.cold_read_only && restart.records_equal.is_empty()) {
            problems.push(format!("{label}: cold_read_only 须指定要对拍的 records_equal"));
        }
        if !step.no_wait && !step.expect_batch_parked && step.expect_model_sesno_stay.is_none() {
            let at = step.race.as_ref().map_or(step.to, |race| race.next);
            stashed.entry(at).or_default().extend(step.stash_records.iter().map(String::as_str));
        }
        if !step.expect_catalogue_stamp_gt.is_empty() && step.expect_catalogue_stamp_only.is_empty()
        {
            problems.push(format!(
                "{label}: expect_catalogue_stamp_gt 须搭配非空 expect_catalogue_stamp_only 才会执行"
            ));
        }
        if step.no_wait {
            for (present, name) in [
                (!step.expect_in_sync.is_empty(), "expect_in_sync"),
                (step.hold_primary, "hold_primary"),
                (step.race.is_some(), "race"),
                (step.expect_model_sesno_stay.is_some(), "expect_model_sesno_stay"),
                (step.expect_batch_parked, "expect_batch_parked"),
                (!step.records_present.is_empty(), "records_present"),
                (!step.records_absent.is_empty(), "records_absent"),
                (!step.room_edges.is_empty(), "room_edges"),
                (!step.rooms_unchanged.is_empty(), "rooms_unchanged"),
                (!step.rooms_changed.is_empty(), "rooms_changed"),
                (!step.geometry_moved.is_empty(), "geometry_moved"),
                (!step.geometry_counts.is_empty(), "geometry_counts"),
                (!step.geometry_sample.is_empty(), "geometry_sample"),
                (!step.aabb_shift.is_empty(), "aabb_shift"),
                (step.unit_count.is_some(), "unit_count"),
                (!step.unit_kinds.is_empty(), "unit_kinds"),
                (!step.units_absent.is_empty(), "units_absent"),
                (!step.generate_prime.is_empty(), "generate_prime"),
                (!step.generate_already_available.is_empty(), "generate_already_available"),
                (step.restart.is_some(), "restart"),
                (step.history_root.is_some(), "history_root"),
                (step.rooms_equal_fresh_init, "rooms_equal_fresh_init"),
                (!step.companion_tasks.is_empty(), "companion_tasks"),
                (step.records_equal_to_step.is_some(), "records_equal_to_step"),
                (!step.stash_records.is_empty(), "stash_records"),
                (step.rvm_compare.is_some(), "rvm_compare"),
                (step.task_state.is_some(), "task_state"),
                (!step.log_must_not_contain.is_empty(), "log_must_not_contain"),
                (!step.datacenter_deletes.is_empty(), "datacenter_deletes"),
                (step.expect_intent.is_some(), "expect_intent"),
                (step.expect_reinit_trigger.is_some(), "expect_reinit_trigger"),
                (!step.plan_totals.is_empty(), "plan_totals"),
                (!step.warnings_contain.is_empty(), "warnings_contain"),
                (!step.warnings_absent.is_empty(), "warnings_absent"),
                (!step.expect_catalogue_out_of_scope_behind.is_empty(), "expect_catalogue_out_of_scope_behind"),
                (!step.expect_catalogue_stamp_only.is_empty(), "expect_catalogue_stamp_only"),
                (!step.expect_catalogue_stamp_gt.is_empty(), "expect_catalogue_stamp_gt"),
                (step.expect_batch_failure_cleared, "expect_batch_failure_cleared"),
            ] {
                if present {
                    problems.push(format!("{label}: no_wait 会早退，不会校验 {name}"));
                }
            }
            continue;
        }
        if step.hold_primary && !step.expect_batch_parked {
            for (present, name) in [
                (step.race.is_some(), "race"),
                (step.expect_model_sesno_stay.is_some(), "expect_model_sesno_stay"),
                (!step.records_present.is_empty(), "records_present"),
                (!step.records_absent.is_empty(), "records_absent"),
                (!step.room_edges.is_empty(), "room_edges"),
                (!step.rooms_unchanged.is_empty(), "rooms_unchanged"),
                (!step.rooms_changed.is_empty(), "rooms_changed"),
                (!step.geometry_moved.is_empty(), "geometry_moved"),
                (!step.geometry_counts.is_empty(), "geometry_counts"),
                (!step.geometry_sample.is_empty(), "geometry_sample"),
                (!step.aabb_shift.is_empty(), "aabb_shift"),
                (step.unit_count.is_some(), "unit_count"),
                (!step.unit_kinds.is_empty(), "unit_kinds"),
                (!step.units_absent.is_empty(), "units_absent"),
                (!step.generate_prime.is_empty(), "generate_prime"),
                (!step.generate_already_available.is_empty(), "generate_already_available"),
                (step.restart.is_some(), "restart"),
                (step.history_root.is_some(), "history_root"),
                (step.rooms_equal_fresh_init, "rooms_equal_fresh_init"),
                (step.expect_intent.is_some(), "expect_intent"),
                (step.expect_reinit_trigger.is_some(), "expect_reinit_trigger"),
                (!step.plan_totals.is_empty(), "plan_totals"),
                (!step.warnings_contain.is_empty(), "warnings_contain"),
                (!step.warnings_absent.is_empty(), "warnings_absent"),
                (step.task_state.is_some(), "task_state"),
                (!step.log_must_not_contain.is_empty(), "log_must_not_contain"),
                (!step.datacenter_deletes.is_empty(), "datacenter_deletes"),
                (step.expect_batch_failure_cleared, "expect_batch_failure_cleared"),
            ] {
                if present {
                    problems.push(format!("{label}: hold_primary 会早退，不会校验 {name}"));
                }
            }
            continue;
        }
        if step.race.is_some() {
            for (present, name) in [
                (step.expect_model_sesno_stay.is_some(), "expect_model_sesno_stay"),
                (step.expect_batch_parked, "expect_batch_parked"),
                (!step.companion_tasks.is_empty(), "companion_tasks"),
                (!step.room_edges.is_empty(), "room_edges"),
                (step.restart.is_some(), "restart"),
                (step.history_root.is_some(), "history_root"),
                (step.rooms_equal_fresh_init, "rooms_equal_fresh_init"),
                (step.records_equal_to_step.is_some(), "records_equal_to_step"),
                (step.expect_batch_failure_cleared, "expect_batch_failure_cleared"),
            ] {
                if present {
                    problems.push(format!("{label}: race 会早退，不会校验 {name}"));
                }
            }
            continue;
        }
        if step.expect_model_sesno_stay.is_some() {
            for (present, name) in [
                (step.expect_batch_parked, "expect_batch_parked"),
                (!step.room_edges.is_empty(), "room_edges"),
                (!step.companion_tasks.is_empty(), "companion_tasks"),
                (step.records_equal_to_step.is_some(), "records_equal_to_step"),
                (!step.stash_records.is_empty(), "stash_records"),
                (step.restart.is_some(), "restart"),
                (step.history_root.is_some(), "history_root"),
                (step.rooms_equal_fresh_init, "rooms_equal_fresh_init"),
                (step.expect_batch_failure_cleared, "expect_batch_failure_cleared"),
            ] {
                if present {
                    problems.push(format!("{label}: expect_model_sesno_stay 会早退，不会校验 {name}"));
                }
            }
            continue;
        }
        if step.expect_batch_parked {
            for (present, name) in [
                (!step.records_present.is_empty(), "records_present"),
                (!step.records_absent.is_empty(), "records_absent"),
                (!step.room_edges.is_empty(), "room_edges"),
                (!step.rooms_unchanged.is_empty(), "rooms_unchanged"),
                (!step.rooms_changed.is_empty(), "rooms_changed"),
                (!step.geometry_moved.is_empty(), "geometry_moved"),
                (!step.geometry_counts.is_empty(), "geometry_counts"),
                (!step.geometry_sample.is_empty(), "geometry_sample"),
                (!step.aabb_shift.is_empty(), "aabb_shift"),
                (step.unit_count.is_some(), "unit_count"),
                (!step.unit_kinds.is_empty(), "unit_kinds"),
                (!step.units_absent.is_empty(), "units_absent"),
                (!step.generate_prime.is_empty(), "generate_prime"),
                (!step.generate_already_available.is_empty(), "generate_already_available"),
                (step.restart.is_some(), "restart"),
                (step.history_root.is_some(), "history_root"),
                (step.rooms_equal_fresh_init, "rooms_equal_fresh_init"),
                (!step.companion_tasks.is_empty(), "companion_tasks"),
                (step.records_equal_to_step.is_some(), "records_equal_to_step"),
                (!step.stash_records.is_empty(), "stash_records"),
                (step.rvm_compare.is_some(), "rvm_compare"),
                (step.task_state.is_some(), "task_state"),
                (!step.log_must_not_contain.is_empty(), "log_must_not_contain"),
                (!step.datacenter_deletes.is_empty(), "datacenter_deletes"),
                (step.expect_intent.is_some(), "expect_intent"),
                (step.expect_reinit_trigger.is_some(), "expect_reinit_trigger"),
                (!step.plan_totals.is_empty(), "plan_totals"),
                (!step.warnings_contain.is_empty(), "warnings_contain"),
                (!step.warnings_absent.is_empty(), "warnings_absent"),
                (!step.expect_catalogue_out_of_scope_behind.is_empty(), "expect_catalogue_out_of_scope_behind"),
                (!step.expect_catalogue_stamp_only.is_empty(), "expect_catalogue_stamp_only"),
                (!step.expect_catalogue_stamp_gt.is_empty(), "expect_catalogue_stamp_gt"),
                (step.expect_batch_failure_cleared, "expect_batch_failure_cleared"),
            ] {
                if present {
                    problems.push(format!("{label}: expect_batch_parked 会早退，不会校验 {name}"));
                }
            }
        }
    }
    problems
}

fn run_case(env: &Env, case: &Case, continuous_updates: bool, comparison: RoomComparison) {
    let run_dir = repo().join("output/increment-replay").join(format!(
        "{}-{}",
        case.name,
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    fs::create_dir_all(&run_dir).expect("run dir");
    eprintln!(
        "== 用例 {}（{}）运行目录 {}",
        case.name,
        case.registry.join(" "),
        run_dir.display()
    );

    // 这条用例的工程目录要在影子工程根里（缺省 AMS；别的工程要用以它为主造出来的那一份影子根）。
    if !case.unknown_keys.is_empty() {
        let allow_unknown = std::env::var("AIOS_REPLAY_ALLOW_UNKNOWN_KEYS").unwrap_or_default();
        assert!(
            matches!(allow_unknown.trim(), "1" | "true" | "TRUE"),
            "用例 {} 有回放程序不认识的键（想当注释就以下划线开头；调试临时放行设 AIOS_REPLAY_ALLOW_UNKNOWN_KEYS=1）：{:?}",
            case.name,
            case.unknown_keys
        );
    }
    let project_dir_name = case
        .project
        .as_ref()
        .map_or("AvevaMarineSample", |spec| spec.name.as_str());
    assert!(
        env.project_root.join(project_dir_name).is_dir(),
        "影子工程根 {} 下没有 {project_dir_name}（用例 {} 的工程）",
        env.project_root.display(),
        case.name
    );

    // 1. 工作文件到会话 S。主库与全部伙伴库写入前统一用 ShadowFileRestoreGuard 备份既有硬链接，并在 Drop 时复原。
    let mut _shadow_guards: Vec<ShadowFileRestoreGuard> = Vec::with_capacity(1 + case.companions.len());
    _shadow_guards.push(ShadowFileRestoreGuard::guard(&env.project_root, &case.db_file));
    let work = clear_for_replay_init(&env.project_root, &case.db_file);
    let source = source_args(case, &run_dir);
    let mut init = vec!["replay-init".to_string()];
    init.extend(source.iter().cloned());
    init.extend([
        "--to".to_string(),
        case.start.to_string(),
        "--out".to_string(),
        work.to_string_lossy().into_owned(),
    ]);
    let report = run_fixture_tool(&env.fixture_exe, &init);
    eprintln!("  replay-init → {report}");
    let mut companion_paths: Vec<(u32, String, u32, bool, PathBuf)> =
        Vec::with_capacity(case.companions.len());
    for companion in &case.companions {
        _shadow_guards.push(ShadowFileRestoreGuard::guard(
            &env.project_root,
            &companion.db_file,
        ));
        let path = clear_for_replay_init(&env.project_root, &companion.db_file);
        let mut args = vec!["replay-init".to_string()];
        args.extend(companion_args(companion));
        args.extend([
            "--to".to_string(),
            companion.start.to_string(),
            "--out".to_string(),
            path.to_string_lossy().into_owned(),
        ]);
        let report = run_fixture_tool(&env.fixture_exe, &args);
        eprintln!("  replay-init 伙伴库 {} → {report}", companion.dbnum);
        companion_paths.push((
            companion.dbnum,
            companion.db_file.clone(),
            companion.start,
            companion.non_desi,
            path,
        ));
    }

    let port = free_port();
    let surreal_port = free_port();
    let derived_config_path = run_dir.join("DbOption.toml");
    derive_config(
        &env.base_config,
        &derived_config_path,
        &env.project_root,
        port,
        surreal_port,
        &watch_list(case),
        case.project.as_ref(),
        &case.config_overrides,
    );
    if !case.config_overrides.is_empty() {
        eprintln!(
            "== 用例 {} 改了派生配置（不是产品缺省）：{:?}",
            case.name, case.config_overrides
        );
    }

    let poll_requested = default_poll_env_enabled();
    let poll_allowed = fast_poll_allowed_for_case(case);
    let fast_poll_effective = poll_requested && poll_allowed;
    let startup_cal_equip = seed_cache::startup_cal_equip_enabled();
    let service_env = effective_service_env(case, poll_requested, startup_cal_equip);
    eprintln!(
        "  [replay-opts] seed_cache={} (env={}, case={}) fast_poll={} (env={}, case_allowed={}) startup_cal_equip={}",
        seed_cache::enabled() && seed_cache::is_case_structurally_cacheable(case),
        seed_cache::enabled(),
        seed_cache::is_case_structurally_cacheable(case),
        fast_poll_effective,
        poll_requested,
        poll_allowed,
        startup_cal_equip,
    );

    let cache_dir = seed_cache::cache_root(&repo());
    let mut seed_key: Option<String> = None;
    let mut seed_hit = false;
    if seed_cache::is_case_cacheable(case) {
        match fs::read_to_string(&derived_config_path) {
            Ok(derived_text) => {
                let mut work_files: Vec<(u32, &str, u32, bool, &Path)> =
                    Vec::with_capacity(1 + companion_paths.len());
                work_files.push((
                    case.dbnum,
                    case.db_file.as_str(),
                    case.start,
                    false,
                    work.as_path(),
                ));
                for (dbnum, db_file, start, non_desi, path) in &companion_paths {
                    work_files.push((*dbnum, db_file.as_str(), *start, *non_desi, path.as_path()));
                }
                match seed_cache::compute_seed_key(
                    case,
                    &env.project_root,
                    &work_files,
                    &derived_text,
                    &harness::resolve_surreal_scripts_dir(&repo()),
                    &env.server_exe,
                    &env.surreal_exe,
                ) {
                    Ok(key) => {
                        seed_hit = seed_cache::restore_seed(&cache_dir, &key, &run_dir);
                        if seed_hit {
                            eprintln!("  [seed-cache] 命中起点快照 key={key}");
                        }
                        seed_key = Some(key);
                    }
                    Err(err) => {
                        eprintln!(
                            "  [seed-cache] 计算起点指纹失败（跳过缓存直接冷启动）：{err}"
                        );
                    }
                }
            }
            Err(err) => {
                eprintln!("  [seed-cache] 读取派生配置失败（跳过缓存直接冷启动）：{err}");
            }
        }
    }

    let mut service = Service::start(env, &run_dir, port, surreal_port, &service_env);
    service.wait_for_health("startup", "180 s 内 /health 没有起来");
    service.preflight_site(case);
    let samples = continuous_updates.then(|| continuous::sample(&service, &run_dir));
    // 三库冷启动按独占通道串行，初次摄入和 6772 根生成须在发压前收敛。
    let init_timeout = Duration::from_secs(if continuous_updates { 1200 } else { 600 });
    service.wait_in_sync(case.dbnum, case.start, init_timeout, "init");
    for companion in &case.companions {
        if companion.non_desi {
            eprintln!(
                "  [init] 非 DESI 伙伴库 {} 已就位在会话 {}（跳过 DESI 三水位等待）",
                companion.dbnum, companion.start
            );
            continue;
        }
        service.wait_in_sync(
            companion.dbnum,
            companion.start,
            init_timeout,
            &format!("init 伙伴库 {}", companion.dbnum),
        );
    }
    if let Some(key) = &seed_key
        && !seed_hit
    {
        service.wait_startup_settled(Duration::from_secs(600), "seed-cache");
        service.shutdown_for_snapshot();
        match seed_cache::save_seed(&cache_dir, key, &run_dir) {
            Ok(()) => eprintln!("  [seed-cache] 已保存起点快照 key={key}"),
            Err(err) => eprintln!("  [seed-cache] 保存起点快照失败（跳过缓存继续）：{err}"),
        }
        service.resume_after_snapshot("seed-cache");
        service.wait_startup_settled(Duration::from_secs(180), "seed-cache-resume");
    } else if seed_hit {
        service.wait_startup_settled(Duration::from_secs(180), "seed-cache-hit");
    }
    // 启动复核和周期复核都能消费旧目录落款，只有周期复核会发布这里要验的健康快照。
    if !case.seed.is_empty() && case.init.as_ref().is_some_and(|init| {
        !init.expect_catalogue_stamp_only.is_empty()
            || !init.expect_catalogue_out_of_scope_behind.is_empty()
    }) {
        service.wait_startup_reconcile(Duration::from_secs(600), "预置目录落款");
    }
    if case.init.iter().chain(&case.steps).any(|step| step.expect_model_generator.is_some()) {
        service.initial_generator = service.model_generator(case.dbnum);
    }
    for sql in &case.seed {
        let rows = service.store_rows(sql);
        eprintln!("  [seed] {sql} → {} 行", rows.len());
    }
    let mut stash: BTreeMap<(u32, String), Vec<Value>> = BTreeMap::new();
    let stash_after = |service: &Service,
                       stash: &mut BTreeMap<(u32, String), Vec<Value>>,
                       at: u32,
                       step: &Step,
                       what: &str| {
        for root in &step.stash_records {
            let (source, items) = service
                .records_items(root)
                .unwrap_or_else(|| panic!("[{what}] 根 {root} 不在索引里，存不了"));
            eprintln!(
                "  [{what}] 存下根 {root} 的 {} 行（source={source}）",
                items.len()
            );
            stash.insert((at, root.clone()), items);
        }
    };
    if let Some(init_checks) = &case.init {
        assert_step(&mut service, case, init_checks, "init");
        // `init` 里的 `stash_records` 按起点会话存：给后面「改了又改回去」的对拍当基线。
        stash_after(&service, &mut stash, case.start, init_checks, "init");
    }

    // 步时刻序号（INC-I04）：每次 fixture 写盘完成后记 steps.jsonl，主库与伙伴库共用一支计数器。
    let step_seq = std::cell::Cell::new(0u64);
    let replay_step = |to: u32, half: Option<&str>, rollback: bool| {
        let mut args = vec!["replay-step".to_string()];
        args.extend(source.iter().cloned());
        args.extend([
            "--work".to_string(),
            work.to_string_lossy().into_owned(),
            "--to".to_string(),
            to.to_string(),
        ]);
        if let Some(half) = half {
            args.extend(["--half".to_string(), half.to_string()]);
        }
        if rollback {
            args.push("--rollback".to_string());
        }
        let report = run_fixture_tool(&env.fixture_exe, &args);
        step_seq.set(step_seq.get() + 1);
        record_step_applied(&run_dir, step_seq.get(), case.dbnum, &report);
        eprintln!("  replay-step → {report}");
    };
    // `rooms_equal_fresh_init`：伙伴库此刻各在哪个会话（从起点起，跟着 `companion_to` 走），和记下来等链尾对拍的房间表。
    let mut companion_at: BTreeMap<u32, u32> = case
        .companions
        .iter()
        .map(|companion| (companion.dbnum, companion.start))
        .collect();
    let mut fresh_room_checks: Vec<FreshRoomCheck> = Vec::new();
    let mut load = continuous_updates.then(|| continuous::Load::start(&service, watch_list(case)));
    let mut paused_at_finish = false;
    for step in &case.steps {
        if let Some(load) = &mut load {
            load.assert_running(&service);
        }
        if step.known_red && !known_red_allowed(&case.name) {
            eprintln!("== 跳过 {} 的这一步（known_red）：{step:?}", case.name);
            break;
        }
        service.remember_deletion_members(&step.records_absent);
        let previous_startup_tasks = step.expect_startup_model_base.map(|_| service.task_ids(case.dbnum));
        if let Some(enabled) = step.restart_model_stage {
            service.restart_model_stage(enabled);
        }
        if let Some(base) = step.expect_deferred_model {
            service.assert_deferred_model(case.dbnum, step.to, base);
        }
        if let Some(back) = step.rollback_before_rebuild {
            service.wait_startup_settled(Duration::from_secs(600), "回退前");
            service.mark_log();
            assert_eq!(service.post("queue/pause", serde_json::json!({}))["paused"], true);
            replay_step(back, None, true);
            let task = service.wait_queued_rollback(case.dbnum, back);
            replay_step(step.to, None, false);
            let receipt = service.post(&format!("dbnums/{}/model/rebuild", case.dbnum), serde_json::json!({}));
            assert_eq!(receipt["task_id"], task);
            assert_eq!(service.post("queue/resume", serde_json::json!({}))["paused"], false);
            service.assert_recovered_rebuild(&task, step.to, step.expect_rebuild_roots.unwrap());
        }
        if step.restart_queued_rebuild {
            service.wait_startup_settled(Duration::from_secs(600), "排队重建前");
            service.restart_queued_rebuild(case.dbnum, step, || match step.rebuild_review {
                Some(case::RebuildReview::Replaced) => {
                    // Copy before replacing so the old and new files cannot reuse an identity.
                    // Output and the shadow project can be on different volumes.
                    let mut replacement = tempfile::NamedTempFile::new_in(work.parent().unwrap()).unwrap();
                    std::io::copy(&mut fs::File::open(&work).unwrap(), &mut replacement).unwrap();
                    replacement.persist(&work).unwrap();
                }
                Some(case::RebuildReview::Rollback) => replay_step(step.to, None, true),
                None if step.to != case.start => replay_step(step.to, None, false),
                None => {}
            });
        }
        if step.recover_room_reference {
            service.wait_startup_settled(Duration::from_secs(600), "参照故障前");
            service.hold_room_reference(case.dbnum);
        }
        if step.interrupt_model_rebuild {
            service.wait_startup_settled(Duration::from_secs(600), "模型中断前");
            service.interrupt_model_write(case.dbnum, step.to);
        }
        let fail_roots_change: Option<(Option<String>, &str)> = if !step.fail_roots.is_empty() {
            Some((Some(step.fail_roots.join(",")), "失败注入"))
        } else if step.clear_fail_injection {
            Some((None, "清钩子"))
        } else {
            None
        };
        let defer_fail_roots = !step.hold_primary && step.push_while_down;
        if !defer_fail_roots {
            if let Some((roots, what)) = &fail_roots_change {
                if let Some(floor) = step.seed_model_sesno_while_down {
                    service.wait_startup_settled(Duration::from_secs(600), what);
                    service.stop(what);
                    service.seed_model_gap(case.dbnum, step.to, floor);
                    service.set_fail_roots(roots.clone());
                    service.start_again(what);
                } else {
                    if paused_at_finish {
                        assert!(step.clear_fail_injection, "收尾暂停后必须清除故障并重启");
                        service.restart_after_paused_failure(what);
                        paused_at_finish = false;
                    } else {
                        service.restart_with_fail_roots(roots.clone(), what);
                    }
                }
            }
        }
        if step.merge_rebuild.is_some() && !step.seed.is_empty() {
            service.wait_startup_settled(Duration::from_secs(600), "合并前准备");
        }
        for sql in &step.seed {
            let rows = service.store_rows(sql);
            eprintln!("  [seed → {}] {sql} → {} 行", step.to, rows.len());
        }
        // 防止非 DESI 伙伴库刚一落盘就被监听器抢跑触发级联而漏捉。
        let tasks_before: BTreeMap<u32, std::collections::BTreeSet<String>> = step
            .companion_tasks
            .iter()
            .map(|expect| (expect.dbnum, service.task_ids(expect.dbnum)))
            .collect();
        let before_rollback = step.rollback.then(|| service.task_ids(case.dbnum));
        service.mark_log();
        for (&dbnum, &to) in &step.companion_to {
            let companion = companion_of(case, dbnum);
            let mut args = vec!["replay-step".to_string()];
            args.extend(companion_args(companion));
            args.extend([
                "--work".to_string(),
                env.project_root
                    .join(&companion.db_file)
                    .to_string_lossy()
                    .into_owned(),
                "--to".to_string(),
                to.to_string(),
            ]);
            let report = run_fixture_tool(&env.fixture_exe, &args);
            step_seq.set(step_seq.get() + 1);
            record_step_applied(&run_dir, step_seq.get(), dbnum, &report);
            eprintln!("  replay-step 伙伴库 {dbnum} → {report}");
            companion_at.insert(dbnum, to);
        }
        if !step.hold_primary {
            if step.push_while_down {
                let what = fail_roots_change
                    .as_ref()
                    .map(|(_, what)| *what)
                    .unwrap_or("停机期间推文件");
                service.stop(what);
                if let Some((roots, _)) = fail_roots_change {
                    service.set_fail_roots(roots);
                }
                replay_step(step.to, step.half.as_deref(), step.rollback);
                service.start_again(what);
            } else if let Some(order) = step.merge_rebuild {
                service.mark_log();
                service.replay_with_rebuild(case.dbnum, step.to, order, || {
                    replay_step(step.to, None, false);
                });
                if step.pause_at_finish {
                    let needle = format!("dbnum {} 右端 {} 收尾后按 AIOS_TEST_DELAY_BEFORE_REGISTRY_FINISH", case.dbnum, step.to);
                    let timeout = Duration::from_secs(step.timeout_secs.unwrap_or(180));
                    service.wait_for_log_after_mark(&needle, timeout, "等待原任务持久收尾")
                        .expect("未进入收尾钩，不能验证正常恢复");
                    let paused = service.post("queue/pause", serde_json::json!({}));
                    assert_eq!(paused["paused"], true);
                    let queue = service.get("queue").expect("暂停后读取运行行");
                    assert!(queue["rows"].as_array().unwrap().iter().any(|row|
                        row["dbnum"] == case.dbnum && row["state"] == "running"
                            && row["intent"] == "apply_window" && row["end_sesno"] == step.to
                    ), "暂停时原任务已离开运行槽: {queue}");
                }
            } else {
                replay_step(step.to, step.half.as_deref(), step.rollback);
            }
            if let Some(needle) = &step.kill_on_log {
                let line = service
                    .wait_for_log_after_mark(needle, Duration::from_secs(180), "kill_on_log")
                    .unwrap_or_else(|| {
                        panic!(
                            "[step → {}] 180 s 内日志里没出现「{needle}」，杀不到一半的位置；日志 {}",
                            step.to,
                            service.stdout_path.display()
                        )
                    });
                eprintln!("  [kill_on_log] {line}");
                service.assert_write_state(case.dbnum, step.to, "writing", "apply_window");
                service.stop("一窗做到一半杀进程");
                service.assert_write_state(case.dbnum, step.to, "writing", "apply_window");
                service.start_again("未完成写入恢复");
            }
        }
        if step.no_wait {
            if continuous_updates {
                std::thread::sleep(Duration::from_millis(750));
            }
            continue;
        }
        let step_timeout = Duration::from_secs(step.timeout_secs.unwrap_or(180));
        for (&dbnum, &sesno) in &step.expect_in_sync {
            let what = format!("step → 库 {dbnum} 到 {sesno}");
            service.wait_in_sync(dbnum, sesno, step_timeout, &what);
        }
        if step.hold_primary && !step.expect_batch_parked {
            // 主库不动的步：不等主库 DESI 水位，但照常核 `/health`、日志、目录对账（stamp_only / out_of_scope）、
            // 非 DESI 伙伴库触发的级联任务（`companion_tasks`）、行对拍（`records_equal_to_step`）与 RVM 表面对拍。
            let companion_suffix = if step.companion_to.is_empty() {
                String::new()
            } else {
                let parts: Vec<String> = step
                    .companion_to
                    .iter()
                    .map(|(db, to)| format!("c{db}-{to}"))
                    .collect();
                format!("-{}", parts.join("_"))
            };
            let what = format!("step（主库不动）→ {}{companion_suffix}", step.to);
            if let Some((base, previous_ids)) = step.expect_startup_model_base.zip(previous_startup_tasks) {
                // 房间库启动时会先补齐差分。三水位相等时生成器复核可能尚未开始。
                service.wait_startup_settled(step_timeout, &what);
                let task = service.latest_terminal_task_for_intent(case.dbnum, step.to, Some("model_only"))
                    .unwrap_or_else(|| panic!("[{what}] 缺少模型恢复任务"));
                let id = task["task_id"].as_str().expect("模型恢复任务缺少任务号");
                assert!(!previous_ids.contains(id), "[{what}] 命中了重启前的旧任务 {id}");
                assert_eq!(task["detail"]["model_start_sesno"], base, "[{what}] 启动模型任务起点不符");
                assert_eq!(task["state"], "succeeded", "[{what}] 模型恢复失败");
                eprintln!("  [{what}] 模型恢复任务 {id} 起点 {base}，终点 {}，已成功", step.to);
            }
            let mut problems = health_and_log_problems(&mut service, case.dbnum, step, &what);
            assert_catalogue_reconcile(&mut service, step, &what);
            if !step.companion_tasks.is_empty() {
                assert_companion_tasks(
                    &mut service,
                    &step.companion_tasks,
                    &tasks_before,
                    &stash,
                    &what,
                );
            }
            if let Some(at) = step.records_equal_to_step {
                compare_with_stash(&service, &stash, at, step.records_equal_tolerance, &step.records_translation, &what);
            }
            let rvm_label = format!("{}{companion_suffix}", step.to);
            if let Some(reason) = check_rvm_compare(&mut service, step, &rvm_label, &what) {
                problems.push(reason);
            }
            assert!(
                problems.is_empty(),
                "[{what}] 断言不过：\n{}\n日志 {}",
                problems.join("\n"),
                service.stdout_path.display()
            );
            stash_after(&service, &mut stash, step.to, step, &what);
            continue;
        }
        if let Some(race) = &step.race {
            let needle = format!("[测试钩] 窗口右端 {}：", step.to);
            let line = service.wait_for_log_line(&needle, Duration::from_secs(120), "race");
            eprintln!("  [race] {line}");
            eprintln!(
                "  [race] 批次 {} 已冻结、正在等，现在写入 {}（先页后头）",
                step.to, race.next
            );
            replay_step(race.next, Some("pages"), false);
            replay_step(race.next, Some("header"), false);
            let what = format!("step → {} 被 {} 追上", step.to, race.next);
            service.wait_in_sync(case.dbnum, race.next, Duration::from_secs(240), &what);
            assert_step(&mut service, case, step, &what);
            stash_after(&service, &mut stash, race.next, step, &what);
            continue;
        }
        let what = if step.rollback {
            format!("step 回退 → {}", step.to)
        } else {
            format!("step → {}", step.to)
        };
        let timeout = Duration::from_secs(step.timeout_secs.unwrap_or(180));
        if let Some(stay) = step.expect_model_sesno_stay {
            let intent = step.expect_intent.as_deref();
            let task = service
                .wait_terminal_task_for_intent(case.dbnum, step.to, intent, timeout, &what)
                .unwrap_or_else(|| {
                    panic!(
                        "[{what}] {timeout:?} 内 dbnum {} 右端 {}（intent={intent:?}）的 data_batch 任务没有落终态；日志 {}",
                        case.dbnum,
                        step.to,
                        service.stdout_path.display()
                    )
                });
            let task_id = task.get("task_id").and_then(Value::as_str).unwrap_or("");
            let task_state = task.get("state").and_then(Value::as_str).unwrap_or("");
            let row = service
                .dbnum_row(case.dbnum)
                .unwrap_or_else(|| panic!("[{what}] /dbnums 里没有 dbnum {} 这一行", case.dbnum));
            let get = |key: &str| row.get(key).and_then(Value::as_i64);
            let (applied, latest, model) = (
                get("applied_sesno"),
                get("file_latest_sesno"),
                get("model_sesno"),
            );
            assert!(
                applied == Some(i64::from(step.to)) && latest == Some(i64::from(step.to)),
                "[{what}] 数据半边应追平到 {}：applied={applied:?} file_latest={latest:?}（model={model:?}）；任务 {task_id}",
                step.to,
            );
            assert!(
                model == Some(stay as i64),
                "[{what}] 模型未完成却推进水位：model_sesno={model:?}，期望仍停在 {stay}（applied={applied:?} file_latest={latest:?}）；任务 {task_id}",
            );
            eprintln!(
                "  [{what}] 任务 {task_id} 落终态 {task_state}，applied/file_latest={}、model_sesno 停在 {stay}",
                step.to,
            );
            assert_step(&mut service, case, step, &what);
            if step.pause_at_finish {
                let queue = service.get("queue").expect("读取暂停队列");
                assert_eq!(queue["paused"], true);
                assert!(!queue["rows"].as_array().unwrap().iter().any(|row|
                    row["dbnum"] == case.dbnum && row["state"] == "running"
                ), "后继任务已抢跑: {queue}");
                service.assert_write_state(case.dbnum, step.to, "finished", "apply_window");
                paused_at_finish = true;
            }
            continue;
        }
        if step.expect_batch_parked {
            let entry = service.wait_batch_parked(case.dbnum, step.to, timeout, &what);
            let streak = entry.get("streak").and_then(Value::as_u64).unwrap_or(0);
            let line = service
                .wait_for_log_after_mark("本轮不自动重跑", timeout, &what)
                .unwrap_or_else(|| {
                    panic!(
                        "[{what}] {timeout:?} 内本步开始后的日志未出现「本轮不自动重跑」；日志 {}",
                        service.stdout_path.display()
                    )
                });
            assert!(
                line.contains(&format!("dbnum={}", case.dbnum)),
                "[{what}] 停跑日志不是这个库的：{line}"
            );
            let problems = health_and_log_problems(&mut service, case.dbnum, step, &what);
            assert!(
                problems.is_empty(),
                "[{what}] 停跑步 /health 或日志断言不过：\n{}\n日志 {}",
                problems.join("\n"),
                service.stdout_path.display()
            );
            assert!(
                service.batch_failure_ledger_has_park(case.dbnum, step.to),
                "[{what}] logs/batch-failures-*.jsonl 缺少 dbnum={} end_sesno={} 的 batch_park 记录；目录 {}",
                case.dbnum,
                step.to,
                run_dir.display()
            );
            let again = service
                .batch_failure(case.dbnum)
                .unwrap_or_else(|| panic!("[{what}] 重扫已经声明不再自动重跑，连败账却消失了"));
            let streak_after = again.get("streak").and_then(Value::as_u64).unwrap_or(0);
            assert_eq!(
                streak_after, streak,
                "[{what}] 触顶后重扫仍把这个库再跑了一次：streak {streak} → {streak_after}"
            );
            let row = service.dbnum_row(case.dbnum).or_else(|| service.watermark_row(case.dbnum))
                .unwrap_or_else(|| panic!("[{what}] 没有 dbnum {} 的水位行", case.dbnum));
            let applied = row.get("applied_sesno").and_then(Value::as_i64);
            assert!(
                applied.is_some_and(|applied| applied < step.to as i64),
                "[{what}] 数据批次失败不该推进 applied_sesno：applied={applied:?}，窗口右端 {}",
                step.to
            );
            eprintln!("  [{what}] 重扫已跳过（{line}），streak 仍是 {streak}，applied={applied:?}，park 账本已落盘");
            continue;
        }
        service.wait_in_sync(case.dbnum, step.to, timeout, &what);
        if step.kill_on_log.is_some() {
            // 队列任务是 Reinitialize，清库后 baseline_ingest 按 Initialize 写最终标记。
            service.assert_write_state(case.dbnum, step.to, "finished", "initialize");
        }
        if step.expect_batch_failure_cleared {
            let _ = service.wait_terminal_task(case.dbnum, step.to, Duration::from_secs(15), &what);
            let left = service.batch_failure(case.dbnum);
            assert!(
                left.is_none(),
                "[{what}] 右端前进后 dbnum {} 的连败账还在：{left:?}",
                case.dbnum
            );
            eprintln!("  [{what}] 连败账已清");
        }
        if let Some(at) = step.records_equal_to_step {
            compare_with_stash(&service, &stash, at, step.records_equal_tolerance, &step.records_translation, &what);
        }
        assert_step(&mut service, case, step, &what);
        if step.recover_room_reference {
            service.recover_room_reference(case.dbnum,step.to);
        }
        if let Some(before) = &before_rollback {
            service.assert_single_rollback(case.dbnum, step.to, before);
        }
        if !step.companion_tasks.is_empty() {
            assert_companion_tasks(
                &mut service,
                &step.companion_tasks,
                &tasks_before,
                &stash,
                &what,
            );
        }
        if !step.room_edges.is_empty() {
            assert_room_edges(&service, step, &what);
        }
        stash_after(&service, &mut stash, step.to, step, &what);
        if let Some(restart) = &step.restart {
            restart_parity(
                &mut service,
                case,
                step.to,
                restart,
                &format!("{what} 重启"),
            );
        }
        if step.history_root.is_some() {
            assert_task_history(&service, case, step, &what);
        }
        if step.rooms_equal_fresh_init {
            service.wait_rooms_settled(timeout, &what);
            let tables = service.room_tables();
            eprintln!(
                "  [{what}] 记下三张房间表（{}），整条链跑完后与全新初始化对拍",
                room_table_sizes(&tables)
            );
            fresh_room_checks.push(FreshRoomCheck {
                to: step.to,
                companions: companion_at.clone(),
                tables,
            });
        }
    }
    if let Some(load) = load {
        load.finish(&mut service);
        let last = case.steps.last().expect("continuous steps");
        service.wait_in_sync(case.dbnum, last.to, Duration::from_secs(60), "drained");
        for (dbnum, to) in companion_at {
            service.wait_in_sync(dbnum, to, Duration::from_secs(60), "drained");
        }
    }
    if let Some(samples) = samples {
        continuous::stop_samples(&service, samples);
    }
    if !case.rebuild_edges_equal.is_empty() || !case.rebuild_records_equal.is_empty() {
        assert_rebuild_parity(&mut service, case, "rebuild 对拍");
    }
    // 人工执行会扫全项目并可能把非 DESI 库入队，放在全部步骤之后，避开正在跑的窗。
    if case.probe_execute {
        assert_operator_surface(&service, case);
    }
    // 服务随 Drop 按句柄杀掉；工作文件留在终态，下一条用例 init 前删掉重写（`clear_for_replay_init`）。
    drop(service);
    for check in &fresh_room_checks {
        assert_rooms_equal_fresh_init(env, case, &run_dir, check, comparison);
    }
    // 全新初始化使用单独的运行目录。先完成业务对拍，最后只检查原增量进程的耗时。
    if case.budget_gate {
        check_increment_budget(&run_dir, case);
    }
}

fn room_table_sizes(tables: &RoomTables) -> String {
    tables
        .iter()
        .map(|(table, rows)| format!("{table} {} 行", rows.len()))
        .collect::<Vec<_>>()
        .join("、")
}

/// `rooms_equal_fresh_init`：把工作文件重置到那一步的时刻，另起一台空库的后端从零初始化，等房间收敛后读三张房间表，
/// 与增量那台当时记下的逐行对拍（`room_tables_differ`）。
/// 这一台的派生配置、监听名单、额外环境变量与增量那台相同；用例的 `seed` 不重放（那是给目录落款这类前置状态用的，
fn assert_rooms_equal_fresh_init(
    env: &Env,
    case: &Case,
    run_dir: &Path,
    check: &FreshRoomCheck,
    comparison: RoomComparison,
) {
    let what = format!("全新初始化对拍 @ {}", check.to);
    let name = run_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("run");
    let fresh_dir = run_dir.with_file_name(format!("{name}-fresh-{}", check.to));
    fs::create_dir_all(&fresh_dir).expect("fresh run dir");
    eprintln!(
        "  [{what}] 另起一台空库的后端从零初始化，运行目录 {}",
        fresh_dir.display()
    );

    let work = clear_for_replay_init(&env.project_root, &case.db_file);
    let mut init = vec!["replay-init".to_string()];
    init.extend(source_args(case, &fresh_dir));
    init.extend([
        "--to".to_string(),
        check.to.to_string(),
        "--out".to_string(),
        work.to_string_lossy().into_owned(),
    ]);
    let report = run_fixture_tool(&env.fixture_exe, &init);
    eprintln!("  [{what}] replay-init → {report}");
    for companion in &case.companions {
        let at = check.companions[&companion.dbnum];
        let path = clear_for_replay_init(&env.project_root, &companion.db_file);
        let mut args = vec!["replay-init".to_string()];
        args.extend(companion_args(companion));
        args.extend([
            "--to".to_string(),
            at.to_string(),
            "--out".to_string(),
            path.to_string_lossy().into_owned(),
        ]);
        let report = run_fixture_tool(&env.fixture_exe, &args);
        eprintln!(
            "  [{what}] replay-init 伙伴库 {} → {report}",
            companion.dbnum
        );
    }

    let port = free_port();
    let surreal_port = free_port();
    derive_config(
        &env.base_config,
        &fresh_dir.join("DbOption.toml"),
        &env.project_root,
        port,
        surreal_port,
        &watch_list(case),
        case.project.as_ref(),
        &case.config_overrides,
    );
    let service_env = effective_service_env(
        case,
        default_poll_env_enabled(),
        seed_cache::startup_cal_equip_enabled(),
    );
    let mut service = Service::start(env, &fresh_dir, port, surreal_port, &service_env);
    service.wait_for_health(&what, "180 s 内 /health 没有起来");
    service.wait_in_sync(case.dbnum, check.to, Duration::from_secs(600), &what);
    for companion in &case.companions {
        if companion.non_desi {
            continue;
        }
        service.wait_in_sync(
            companion.dbnum,
            check.companions[&companion.dbnum],
            Duration::from_secs(600),
            &format!("{what} 伙伴库 {}", companion.dbnum),
        );
    }
    service.wait_rooms_settled(Duration::from_secs(300), &what);
    let fresh = service.room_tables();
    let fresh_log = service.stdout_path.clone();
    let problems = room_tables_differ(&check.tables, &fresh, ROOM_TABLE_TOLERANCE);
    assert!(
        problems.is_empty(),
        "[{what}] 增量跑出来的房间表和全新初始化的不一样（主库 {} 在会话 {}，伙伴库 {:?}）：\n{}\n全新初始化那一台的日志 {}",
        case.dbnum,
        check.to,
        check.companions,
        problems.join("\n"),
        fresh_log.display()
    );
    eprintln!(
        "  [{what}] 三张房间表与全新初始化逐行相同（{}）",
        room_table_sizes(&fresh)
    );
    if comparison == RoomComparison::FreshOnly {
        eprintln!("  [{what}] 仅核对增量与空库初始化，未请求受控重建");
        return;
    }
    let prior = service.get("health").unwrap()["room_build"]["reinit"]["started_at"].clone();
    let receipt = service.post("rooms/rebuild", serde_json::json!({}));
    assert_eq!(receipt["status"], "accepted", "{receipt}");
    let started = std::time::Instant::now();
    loop {
        service.assert_alive(&what);
        let health=service.get("health").unwrap_or(Value::Null);
        let reinit=&health["room_build"]["reinit"];
        if reinit["started_at"].is_string() && reinit["started_at"]!=prior && reinit["finished_at"].is_string() {
            assert_eq!(reinit["state"],"succeeded","{reinit}");
            assert_eq!(reinit["clear_committed"],true,"{reinit}");
            break;
        }
        assert!(started.elapsed()<Duration::from_secs(600),"未等到重新初始化回执 {reinit}");
        std::thread::sleep(Duration::from_millis(500));
    }
    service.wait_rooms_settled(Duration::from_secs(300), &what);
    let rebuilt = service.room_tables();
    drop(service);
    for table in ["room_relate","room_panel_relate","room_panel_anchor"] {
        let ids=|rows:&RoomTables|rows[table].iter().map(|x|x.identity.clone()).collect::<BTreeSet<_>>();
        let a=ids(&check.tables);
        let b=ids(&rebuilt);
        eprintln!("  [{what}] {table} 增量={} 重建={} 仅增量={} 仅重建={}",
            check.tables[table].len(),rebuilt[table].len(),a.difference(&b).count(),b.difference(&a).count());
    }
    if check.to == 1941 {
        let member_edges = |tables: &RoomTables| tables["room_relate"].iter()
            .filter(|row| row.identity.contains("24384_103789")).count();
        let counts = [member_edges(&check.tables), member_edges(&fresh), member_edges(&rebuilt)];
        eprintln!("  [{what}] 24384/103789 增量、全新初始化、重新生成房间的边数 {counts:?}");
        assert_eq!(counts, [6, 6, 6], "1941 的目标成员必须恰好恢复 6 条关系");
    }
    let differences=room_tables_differ(&check.tables,&rebuilt,ROOM_TABLE_TOLERANCE);
    assert!(differences.is_empty(),"[{what}] 增量与房间重建不一致 {differences:?}");
}

fn assert_no_reparse_parent(project_root: &Path, relative: &str) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        let path = project_root.join(relative);
        let mut dir = project_root.to_path_buf();
        let parents = Path::new(relative)
            .parent()
            .into_iter()
            .flat_map(|p| p.components());
        for component in parents {
            dir.push(component);
            if let Ok(meta) = fs::symlink_metadata(&dir) {
                assert!(
                    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                    "{} 是 junction / 符号链接，往 {} 做 replay-init 等于写真工程；把这个库列进影子根的 -Replayed（scripts/replay/New-ShadowProjectRoot.ps1）",
                    dir.display(),
                    path.display()
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (project_root, relative);
    }
}

/// init 前把影子根里 `relative` 这个路径上的东西删掉（不碰原件），回完整路径。
/// `replay-init` 对已有文件是就地覆写；影子根里凡是没列进 `-Replayed` 的库都是到真工程原件的硬链接，覆写会写穿过去。
/// 先删掉这一个链接，让 `replay-init` 写出独立的新文件（服务此时还没起、surreal 每条用例新建，没有要保的 `StableFileId`）。
fn clear_for_replay_init(project_root: &Path, relative: &str) -> PathBuf {
    assert_no_reparse_parent(project_root, relative);
    let path = project_root.join(relative);
    if path.exists() {
        fs::remove_file(&path).unwrap_or_else(|e| panic!("删 {}: {e}", path.display()));
    }
    path
}

/// 兼容旧习惯 `AIOS_REPLAY_CASE=<name>`（去掉 `.json` 或带 `.json` 都认）：
/// - 设了却不对应任何已声明用例 → 返回 `Err(...)`，由调用方显式 `panic!`（拼错名字不静默放行）。
fn should_run_replay_case(
    file: &str,
    only: Option<&str>,
    declared: &[&str],
) -> Result<bool, String> {
    let Some(only) = only.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(true);
    };
    let matches_file = |candidate: &str| {
        candidate == only || candidate.strip_suffix(".json") == Some(only)
    };
    if !declared.iter().any(|candidate| matches_file(candidate)) {
        return Err(format!(
            "AIOS_REPLAY_CASE={only} 不对应任何已声明回放用例（也可直接用 `forge test --test increment_replay <test_name> -- --include-ignored` 跑单条）"
        ));
    }
    Ok(matches_file(file))
}

fn load_named_case(file: &str) -> Case {
    let path = repo().join("tests/increment_replay/cases").join(file);
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("读回放用例 {} 失败：{e}", path.display()));
    let mut case: Case = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("用例 {} 解不开：{e}", path.display()));
    check_companions(&case);
    let misplaced = fresh_init_step_problems(&case);
    assert!(
        misplaced.is_empty(),
        "用例 {} 的 rooms_equal_fresh_init 写错了地方：\n{}",
        case.name,
        misplaced.join("\n")
    );
    let original: Value = serde_json::from_str(&text).expect("刚解过一遍");
    let known = serde_json::to_value(&case).expect("用例结构能序列化");
    unknown_keys(&original, &known, "", &mut case.unknown_keys);
    case.unknown_keys.sort();
    let early_problems = early_return_step_problems(&case);
    assert!(
        early_problems.is_empty(),
        "用例 {} 存在会被早退分支跳过的断言格：\n{}",
        case.name,
        early_problems.join("\n")
    );
    case
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RoomComparison {
    FreshAndRebuilt,
    FreshOnly,
}

fn run_named(file: &str, continuous_updates: bool) {
    run_named_comparison(file, continuous_updates, RoomComparison::FreshAndRebuilt);
}

/// 独立验证增量与空库初始化的三张房间表。标准回放仍须另行完成受控重建。
#[test]
#[ignore = "需要隔离工程、独立 RocksDB 和房间会话夹具，串行运行"]
fn room_structure_readonly_parity() {
    run_named_comparison("ams8000-room-structure-chain.json", false, RoomComparison::FreshOnly);
}

fn run_named_comparison(file: &str, continuous_updates: bool, comparison: RoomComparison) {
    let env = environment().unwrap_or_else(|reason| {
        panic!(
            "无法运行回放用例 {file}：{reason}\n\
             请先设置 AIOS_REPLAY_PROJECT_ROOT（影子工程根，见 scripts/replay/New-ShadowProjectRoot.ps1），\
             再用 `forge test --test increment_replay -- --include-ignored --skip remote:: --test-threads=1`\
             （单条：`forge test --test increment_replay <test_name> -- --include-ignored`）运行。"
        )
    });
    let only = std::env::var("AIOS_REPLAY_CASE").ok();
    match should_run_replay_case(file, only.as_deref(), DECLARED) {
        Ok(true) => {}
        Ok(false) => {
            let wanted = only.as_deref().unwrap_or("");
            eprintln!(
                "== 跳过用例 {file}：已设 AIOS_REPLAY_CASE={wanted}（推荐直接运行 `forge test --test increment_replay <test_name> -- --include-ignored` 跑单条）"
            );
            return;
        }
        Err(message) => panic!("{message}"),
    }
    let mut case = load_named_case(file);
    catalogue_seed::resolve(&mut case, &env.project_root)
        .unwrap_or_else(|e| panic!("用例 {file} 目录预置失败: {e}"));
    if case.known_red && !known_red_allowed(&case.name) {
        eprintln!(
            "== 跳过用例 {}：规格已钉、产品未修（`known_red`）。要看真红：set AIOS_REPLAY_INCLUDE_KNOWN_RED=1，\
             或 set AIOS_REPLAY_CASE={}",
            case.name, case.name
        );
        return;
    }
    if continuous_updates {
        // 预留 Windows 下 fresh 对拍目录与模型产物临时文件的路径长度。
        case.name = case.name.replace("ams8000-stress-", "load-");
    }
    run_case(&env, &case, continuous_updates, comparison);
}

macro_rules! replay_cases {
    ($($test:ident => $file:literal),* $(,)?) => {
        $(
            #[test]
            #[ignore = "需要 AIOS_REPLAY_PROJECT_ROOT；本机用 -- --include-ignored --test-threads=1 运行"]
            fn $test() {
                run_named($file, false);
            }
        )*
        const DECLARED: &[&str] = &[$($file),*];
    };
}

replay_cases! {
    replay_ams7741_merge_window => "ams7741-merge-window.json",
    replay_ams7997_plan_chain => "ams7997-plan-chain.json",
    replay_ams8000_catalogue_out_of_scope => "ams8000-catalogue-out-of-scope.json",
    replay_ams8000_catalogue_stamp_only => "ams8000-catalogue-stamp-only.json",
    replay_ams8000_equi_data_fail_park => "ams8000-equi-data-fail-park.json",
    replay_ams8000_equi_fail_inject => "ams8000-equi-fail-inject.json",
    replay_ams8000_model_stage_restart => "ams8000-model-stage-restart.json",
    replay_ams8000_rollback_recovered_merged_rebuild => "ams8000-rollback-recovered-merged-rebuild.json",
    replay_ams8000_room_model_disabled_restart => "ams8000-room-model-disabled-restart.json",
    replay_ams8000_rebuild_restart => "ams8000-rebuild-restart.json",
    replay_ams8000_rebuild_advance => "ams8000-rebuild-advance.json",
    replay_ams8000_rebuild_paused => "ams8000-rebuild-paused.json",
    replay_ams8000_rebuild_replaced => "ams8000-rebuild-replaced.json",
    replay_ams8000_rebuild_rollback => "ams8000-rebuild-rollback.json",
    replay_ams8000_room_pending_restart => "ams8000-room-pending-restart.json",
    replay_ams8000_interrupted_model_write => "ams8000-interrupted-model-write.json",
    replay_ams8000_interrupted_write => "ams8000-interrupted-write.json",
    replay_ams8000_merged_rebuild => "ams8000-merged-rebuild.json",
    replay_ams8000_merged_rebuild_failure => "ams8000-merged-rebuild-failure.json",
    replay_ams8000_equi_move_chain => "ams8000-equi-move-chain.json",
    replay_ams8000_equi_room_cross => "ams8000-equi-room-cross.json",
    replay_ams8000_equi_rotate_chain => "ams8000-equi-rotate-chain.json",
    replay_ams8000_room_structure_chain => "ams8000-room-structure-chain.json",
    replay_ams8000_same_dbnum_queue_merge => "ams8000-same-dbnum-queue-merge.json",
    replay_ams8000_stress_freeze_race_rollback_storm => "ams8000-stress-freeze-race-rollback-storm.json",
    replay_ams8000_stress_multi_db_concurrent_burst => "ams8000-stress-multi-db-concurrent-burst.json",
    replay_ams8000_stress_room_structure_burst_merge => "ams8000-stress-room-structure-burst-merge.json",
    replay_ams8000_two_db_park_isolation => "ams8000-two-db-park-isolation.json",
    replay_amssys_sys_batch => "amssys-sys-batch.json",
    replay_db8000_two_delete => "db8000-two-delete.json",
    replay_t4_whole_library_retry_limit => "t4-whole-library-retry-limit.json",
}

/// 宏声明的 `DECLARED` 名单必须与磁盘上 `tests/increment_replay/cases/*.json` 一一对应：
#[test]
fn declared_replay_cases_match_cases_directory() {
    let dir = repo().join("tests/increment_replay/cases");
    let mut on_disk = BTreeSet::new();
    for entry in fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .flatten()
    {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_else(|| panic!("非 UTF-8 文件名：{}", path.display()))
                .to_string();
            let case = load_named_case(&file_name);
            assert!(
                case.unknown_keys.is_empty(),
                "用例文件 {file_name} 含未识别键：{:?}",
                case.unknown_keys
            );
            let stem = file_name.strip_suffix(".json").unwrap_or(&file_name);
            assert_eq!(
                case.name, stem,
                "用例文件 {file_name} 的 name={:?} 与文件名不对应",
                case.name
            );
            on_disk.insert(file_name);
        }
    }

    let mut declared = BTreeSet::new();
    let mut duplicates = Vec::new();
    for &file in DECLARED {
        if !declared.insert(file.to_string()) {
            duplicates.push(file);
        }
    }
    assert!(
        duplicates.is_empty(),
        "replay_cases! 宏里重复声明了用例：{duplicates:?}"
    );

    let missing: Vec<_> = on_disk.difference(&declared).cloned().collect();
    let extra: Vec<_> = declared.difference(&on_disk).cloned().collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "replay_cases! 的 DECLARED 与 tests/increment_replay/cases/*.json 不一致：\n\
         磁盘有但宏未声明：{missing:?}\n\
         宏已声明但磁盘没有：{extra:?}"
    );
}

/// `AIOS_REPLAY_CASE` 兼容过滤：空串放行全部、命中单条只放那条、拼错名字直接报错。不要回放环境。
#[test]
fn replay_case_filter_selects_declared_cases_and_rejects_unknown_names() {
    let declared = &["db8000-two-delete.json", "amssys-sys-batch.json"];
    assert_eq!(
        should_run_replay_case("db8000-two-delete.json", None, declared),
        Ok(true)
    );
    assert_eq!(
        should_run_replay_case("db8000-two-delete.json", Some("  "), declared),
        Ok(true)
    );
    assert_eq!(
        should_run_replay_case("db8000-two-delete.json", Some("db8000-two-delete"), declared),
        Ok(true)
    );
    assert_eq!(
        should_run_replay_case("db8000-two-delete.json", Some("amssys-sys-batch"), declared),
        Ok(false)
    );
    assert!(
        should_run_replay_case("db8000-two-delete.json", Some("no-such-case"), declared).is_err()
    );
}

/// init 前的清场只拆影子根里那一个路径：硬链接被删、原件字节不动、路径不在也不报错。不要回放环境。
#[test]
fn clearing_for_replay_init_detaches_the_link_without_touching_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("original");
    fs::write(&original, b"the real project file").unwrap();
    let root = dir.path().join("shadow");
    fs::create_dir_all(root.join("AvevaMarineSample/ams000")).unwrap();
    let relative = "AvevaMarineSample/ams000/ams8000_0001";
    fs::hard_link(&original, root.join(relative)).unwrap();

    let cleared = clear_for_replay_init(&root, relative);
    assert_eq!(cleared, root.join(relative));
    assert!(!cleared.exists(), "链接该被删掉，给 replay-init 写独立文件");
    assert_eq!(fs::read(&original).unwrap(), b"the real project file");
    assert_eq!(clear_for_replay_init(&root, relative), cleared);
}

#[test]
fn unknown_case_keys_are_reported_with_their_path() {
    let text = serde_json::json!({
        "name": "typo",
        "_doc": "注释不算",
        "dbnum": 8000,
        "db_file": "AvevaMarineSample/ams000/ams8000_0001",
        "start": 1,
        "fixure_dir": "拼错了",
        "init": { "to": 1, "unit_coun": 0 },
        "steps": [
            { "to": 2, "_leg": "注释", "unit_kinds": { "24384/1": "regen" }, "warnings_not_contain": ["x"] },
            { "to": 3, "★companion_task": { "dbnum": 250104 }, "plan_totals": { "regen": 1 },
              "datacenter_deletes": [{ "refno": "24384/2", "reasn": "deleted" }] }
        ]
    });
    let case: Case = serde_json::from_value(text.clone()).expect("多出来的键不挡解析");
    let known = serde_json::to_value(&case).unwrap();
    let mut unknown = Vec::new();
    unknown_keys(&text, &known, "", &mut unknown);
    unknown.sort();
    assert_eq!(
        unknown,
        vec![
            "fixure_dir".to_string(),
            "init.unit_coun".to_string(),
            "steps[1].datacenter_deletes[0].reasn".to_string(),
            "steps[1].★companion_task".to_string(),
        ]
    );
}

/// MDB、元件库次序换成它的，退役的 `included_projects` 和注释掉的行不动。不要回放环境。
#[test]
fn derived_config_follows_the_case_project() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.toml");
    let text = "project_path = \"D:/formal\"\nincluded_projects = []\n\
                catalogue_project_priority = [\"AvevaMarineSample\", \"AvevaCatalogue\", \"ZDJ\"]\n\
                mdb_name = \"ALL\"\nproject_name = \"AvevaMarineSample\"\nproject_code = 1516\n\
                surreal_ns = 1516\n# project_name = \"commented\"\nhttp_api_addr = \"0.0.0.0:1\"\n\
                watch_dbnums = [1]\nauto_initialize_new_dbnums = false\nv_ip = \"10.0.0.1\"\nv_port = 1\n";
    fs::write(&base, text).unwrap();
    let root = dir.path().join("shadow");

    let plain = dir.path().join("plain.toml");
    derive_config(
        &base,
        &plain,
        &root,
        4321,
        5432,
        &[8000],
        None,
        &BTreeMap::new(),
    );
    let plain = fs::read_to_string(&plain).unwrap();
    for line in [
        "project_name = \"AvevaMarineSample\"",
        "project_code = 1516",
        "surreal_ns = 1516",
        "mdb_name = \"ALL\"",
        "catalogue_project_priority = [\"AvevaMarineSample\", \"AvevaCatalogue\", \"ZDJ\"]",
        "http_api_addr = \"127.0.0.1:4321\"",
        "watch_dbnums = [8000]",
        "auto_initialize_new_dbnums = true",
        "v_ip = \"127.0.0.1\"",
        "v_port = 5432",
    ] {
        assert!(
            plain.lines().any(|have| have == line),
            "缺 {line}：\n{plain}"
        );
    }

    let spec: Case = serde_json::from_value(serde_json::json!({
        "name": "aps-shape",
        "dbnum": 7166,
        "db_file": "AvevaPlantSample/aps000/aps7166_0001",
        "project": { "name": "AvevaPlantSample", "code": 2501, "mdb": "SDNF" },
        "start": 7,
        "steps": []
    }))
    .expect("用例解得开");
    let other = dir.path().join("other.toml");
    derive_config(
        &base,
        &other,
        &root,
        4321,
        5432,
        &[7166],
        spec.project.as_ref(),
        &BTreeMap::from([("data_tx_max_write_rows".to_string(), Value::from(50000))]),
    );
    let other = fs::read_to_string(&other).unwrap();
    assert!(
        other
            .lines()
            .any(|have| have == "data_tx_max_write_rows = 50000"),
        "用例点名的事务上限要进派生配置：\n{other}"
    );
    for line in [
        "project_name = \"AvevaPlantSample\"",
        "project_code = 2501",
        "surreal_ns = 2501",
        "mdb_name = \"SDNF\"",
        "catalogue_project_priority = [\"AvevaPlantSample\", \"AvevaCatalogue\"]",
        "included_projects = []",
        "# project_name = \"commented\"",
        "watch_dbnums = [7166]",
    ] {
        assert!(
            other.lines().any(|have| have == line),
            "缺 {line}：\n{other}"
        );
    }
    assert!(!other.contains("AvevaMarineSample"), "{other}");
}

#[test]
fn cases_without_companions_keep_the_single_dbnum_shape() {
    for case in load_cases() {
        if !case.companions.is_empty() {
            continue;
        }
        let before = if case.watch_dbnums.is_empty() {
            vec![case.dbnum]
        } else {
            case.watch_dbnums.clone()
        };
        assert_eq!(watch_list(&case), before, "{}", case.name);
        assert!(
            case.init
                .iter()
                .chain(&case.steps)
                .all(|step| step.companion_to.is_empty()
                    && step.expect_in_sync.keys().all(|dbnum| *dbnum == case.dbnum)),
            "{} 没有伙伴库却推动或等待了其他库",
            case.name
        );
    }
}

#[test]
fn records_compare_rotations_up_to_sign() {
    let record = |rotation: [f64; 4], x: f64| {
        serde_json::json!({
            "refno": "24384_24776",
            "world_trans": { "translation": [x, 0.0, 0.0], "rotation": rotation, "scale": [1.0, 1.0, 1.0] },
        })
    };
    let half = std::f64::consts::FRAC_1_SQRT_2;
    let q = [0.0, 0.0, half, half];
    let minus_q = [0.0, 0.0, -half, -half];
    assert!(records_differ(&[record(q, 10.0)], &[record(minus_q, 10.0)], 1e-6).is_none());
    assert!(
        records_differ(
            &[record([0.0, 0.0, 1.0, 0.0], 10.0)],
            &[record([0.0, 0.0, -1.0, 0.0], 10.0)],
            1e-6
        )
        .is_none()
    );
    // （ams8000-equi-rotate-chain 的 736：转后 Y is W 5 S and Z is D，q ≈ ±(0.737, -0.676, 0, 0)）。
    assert!(
        records_differ(
            &[record([0.737, -0.676, 0.0, 3e-7], 10.0)],
            &[record([-0.737, 0.676, 0.0, 2e-7], 10.0)],
            1e-6
        )
        .is_none()
    );
    assert!(
        records_differ(
            &[record(q, 10.0)],
            &[record([0.0, 0.0, 0.0, 1.0], 10.0)],
            1e-6
        )
        .is_some()
    );
    assert!(records_differ(&[record(q, 10.0)], &[record(minus_q, 11.0)], 1e-6).is_some());
}

/// 被测服务的 CWD 必须是运行目录，不能是仓根：服务按进程 CWD 取单实例锁（`.gen-model.instance.lock`，Windows 上
/// deny-share 打开），仓根那把锁常被本机常驻开发服务（监听 0.0.0.0:8022）持有，每条用例都会在 `stage=instance-lock`
/// 而 `aios_core` 连库时按 CWD 相对路径 `resource/surreal` 装函数脚本，目录不在就 `Failed to define common functions …
#[test]
fn the_service_under_test_runs_from_the_run_directory_with_staged_surql_scripts() {
    let source = include_str!("harness.rs");
    let spawn = source
        .split_once("fn spawn_server(")
        .expect("spawn_server 还在")
        .1
        .split_once("\nimpl Service {")
        .expect("spawn_server 后面紧跟 impl Service")
        .0;
    assert!(
        spawn.contains(".current_dir(run_dir)"),
        "被测服务的 CWD 要是运行目录:\n{spawn}"
    );
    assert!(
        !spawn.contains(".current_dir(repo())"),
        "被测服务不许拿仓根当 CWD（与常驻服务抢单实例锁、往仓根写 dblog / accel_tree）:\n{spawn}"
    );
    // 两段定位、不写死可见性：先切到 `impl Service {`，再在其后找 `fn start(`（加不加 pub 都行）；
    // 收口锚点 `fn restart_with_fail_roots(` 同样不带缩进与 pub。
    let start = source
        .split_once("impl Service {")
        .and_then(|(_, rest)| rest.split_once("fn start("))
        .expect("Service::start 还在")
        .1
        .split_once("fn restart_with_fail_roots(")
        .expect("start 后面紧跟 restart_with_fail_roots")
        .0;
    let stage = start
        .find("stage_surreal_scripts(")
        .expect("start 要先把 surql 脚本拷进运行目录");
    let spawn_call = start.find("spawn_server(").expect("start 调 spawn_server");
    assert!(
        stage < spawn_call,
        "脚本要在 spawn 之前就位，不然服务连库就失败:\n{start}"
    );
}

#[test]
fn plan_totals_line_parses_into_numbers() {
    let line = "window 1262→1264: candidates=3 (+1 ~2 -0) rolled_up=0 unchanged=1 no_model=1 \
                (metadata_only=1 unread_attribute=0 cache_stamp=0) unresolved=0 cascades=1 units regen=2 \
                remove=0 derived=0";
    let totals = parse_plan_totals(line).expect("是规划那一行");
    let get = |key: &str| totals.get(key).copied();
    assert_eq!(get("candidates"), Some(3));
    assert_eq!(
        (get("added"), get("modified"), get("deleted")),
        (Some(1), Some(2), Some(0))
    );
    assert_eq!(get("metadata_only"), Some(1));
    assert_eq!(get("cascades"), Some(1));
    assert_eq!(
        (get("regen"), get("remove"), get("derived")),
        (Some(2), Some(0), Some(0))
    );
    assert!(parse_plan_totals("别的告警，不是规划那一行").is_none());

    let receipt = "dbnum=8000: dbnum=8000: window 1543→1544 roots_T=1024 roots_S=1024 touched=1 regen=1 \
                   delete=0 advance=1023 lazy=0 | window 1543→1544: candidates=2 (+0 ~1 -1) rolled_up=1 \
                   unchanged=0 no_model=1 (metadata_only=0 unread_attribute=0 cache_stamp=0) unresolved=0 \
                   cascades=0 units regen=0 remove=1 derived=0";
    let totals = parse_plan_totals(receipt).expect("是规划那一行");
    let get = |key: &str| totals.get(key).copied();
    assert_eq!((get("regen"), get("remove")), (Some(0), Some(1)));
    assert_eq!(
        (
            get("root_regen"),
            get("root_delete"),
            get("root_advance"),
            get("root_lazy")
        ),
        (Some(1), Some(0), Some(1023), Some(0))
    );
    assert_eq!((get("roots_T"), get("touched")), (Some(1024), Some(1)));
    assert_eq!((get("candidates"), get("deleted")), (Some(2), Some(1)));
    assert_eq!(get("dbnum"), None);
}

/// 新录的链用的那几格解得开：本机终稿 `source_file`、别的工程 `project`、步一级的 `seed`，以及落到件上的期望
#[test]
fn cases_accept_a_local_final_file_and_unit_level_expectations() {
    let case: Case = serde_json::from_value(serde_json::json!({
        "name": "shape-only",
        "dbnum": 7998,
        "db_file": "AvevaMarineSample/ams000/ams7998_0001",
        "source_file": "output/increment-suite/finals/ams7998_0001",
        "project": { "name": "AvevaPlantSample", "code": 2501 },
        "start": 10,
        "steps": [{
            "to": 11,
            "seed": ["RETURN 1"],
            "units_absent": ["24382/9"],
            "warnings_contain": ["window"],
            "warnings_absent": ["not handed off"],
            "plan_totals": { "regen": 1, "cascades": 0 },
            "geometry_counts": { "24382/5": { "added": 1, "removed": 1 } },
            "geometry_sample": { "24382/5": ["24382/6", "24382_7"] },
            "companion_tasks": [
                { "dbnum": 8000, "intent_contains": "model", "units_exactly": ["24384/1"], "aabb_min_shift": { "24384/1": [0.0, 0.0, 25.4] } },
                { "dbnum": 8000, "absent": true }
            ],
            "datacenter_deletes": [
                { "refno": "24382/7", "reason": "deleted", "sesno": 11 },
                { "refno": "24382/8", "present": false }
            ]
        }]
    }))
    .expect("用例解得开");
    assert_eq!(
        case.source_file.as_deref(),
        Some("output/increment-suite/finals/ams7998_0001")
    );
    let project = case.project.as_ref().expect("写了工程");
    assert_eq!(
        (project.name.as_str(), project.code, project.mdb.as_str()),
        ("AvevaPlantSample", 2501, "ALL")
    );
    assert!(project.catalogue_project_priority.is_empty());
    let step = &case.steps[0];
    assert_eq!(step.geometry_sample["24382/5"].len(), 2);
    assert_eq!(step.companion_tasks.len(), 2);
    assert_eq!(
        step.companion_tasks[0].aabb_min_shift["24384/1"],
        [0.0, 0.0, 25.4]
    );
    assert!(step.companion_tasks[1].absent && !step.companion_tasks[0].absent);
    assert_eq!(step.seed.len(), 1);
    assert_eq!(step.plan_totals.get("regen"), Some(&1));
    assert_eq!(step.geometry_counts["24382/5"].added, Some(1));
    assert_eq!(step.geometry_counts["24382/5"].moved, None);
    assert!(step.datacenter_deletes[0].present);
    assert!(!step.datacenter_deletes[1].present);
    assert_eq!(step.datacenter_deletes[0].sesno, Some(11));
}

/// 非 DESI 伙伴库（如目录库 CATA 5052）：不进 `watch_list`，`strict_keys` 认识 `non_desi`，
#[test]
fn non_desi_companions_skip_watch_list_and_allow_primary_tasks_when_held() {
    let raw = serde_json::json!({
        "name": "nondesi-cata-shape",
        "dbnum": 8000,
        "db_file": "AvevaMarineSample/ams000/ams8000_0001",
        "source_file": "runs/ams8000.final",
        "start": 1174,
        "companions": [
            {
                "dbnum": 5052,
                "db_file": "AvevaMarineSample/ams000/ams5052_0001",
                "source_file": "runs/ams5052.final",
                "start": 191,
                "non_desi": true
            }
        ],
        "steps": [
            {
                "to": 1174,
                "hold_primary": true,
                "companion_to": { "5052": 192 },
                "companion_tasks": [
                    { "dbnum": 8000, "intent_contains": "model_only", "units_exactly": ["24384/34393"] }
                ]
            },
            {
                "to": 1174,
                "hold_primary": true,
                "companion_to": { "5052": 193 },
                "expect_catalogue_stamp_only": [8000],
                "companion_tasks": [
                    { "dbnum": 8000, "absent": true }
                ]
            }
        ]
    });
    let case: Case = serde_json::from_value(raw.clone()).expect("非 DESI 伙伴库用例解得开");
    assert!(case.companions[0].non_desi);
    assert_eq!(watch_list(&case), vec![8000]);
    check_companions(&case);
    let known = serde_json::to_value(&case).expect("能序列化回 JSON");
    let mut unknown = Vec::new();
    unknown_keys(&raw, &known, "", &mut unknown);
    assert!(unknown.is_empty(), "strict_keys 不应误报：{unknown:?}");
}

#[test]
#[should_panic(expected = "expect_in_sync")]
fn expect_in_sync_rejects_non_desi_companion() {
    let case: Case = serde_json::from_value(serde_json::json!({
        "name": "bad-nondesi-sync",
        "dbnum": 8000,
        "db_file": "AvevaMarineSample/ams000/ams8000_0001",
        "source_file": "runs/ams8000.final",
        "start": 1174,
        "companions": [{
            "dbnum": 5052,
            "db_file": "AvevaMarineSample/ams000/ams5052_0001",
            "source_file": "runs/ams5052.final",
            "start": 191,
            "non_desi": true
        }],
        "steps": [{
            "to": 1174,
            "hold_primary": true,
            "companion_to": { "5052": 192 },
            "expect_in_sync": { "5052": 192 }
        }]
    }))
    .expect("JSON 解得开");
    check_companions(&case);
}

#[test]
fn data_batch_still_closing_handles_syst_window_rollback_and_reconcile_requeue() {
    let task = |dbnum: u64, end_sesno: u64, state: &str| {
        serde_json::json!({
            "kind": "data_batch",
            "dbnum": dbnum,
            "end_sesno": end_sesno,
            "state": state,
        })
    };

    // 1. SYST 写完水位但在 mdb_reload / task_end 阶段仍为 running → 需继续等待收尾
    assert!(data_batch_still_closing_from_tasks(
        &[task(8191, 1456, "running")],
        8191,
        1456
    ));
    assert!(data_batch_still_closing_from_tasks(
        &[task(8000, 729, "running"), task(8000, 729, "succeeded")],
        8000,
        729
    ));
    // 3. 仅有 queued 且尚无任何终态任务 → 须等待
    assert!(data_batch_still_closing_from_tasks(
        &[task(8191, 1456, "queued")],
        8191,
        1456
    ));
    // 4. 2026-10-27 场景：已有终态任务、仅对账轮随后新排了一条 queued → 不拦
    assert!(!data_batch_still_closing_from_tasks(
        &[task(8000, 728, "queued"), task(8000, 728, "succeeded")],
        8000,
        728
    ));
    assert!(!data_batch_still_closing_from_tasks(
        &[task(8191, 1456, "succeeded")],
        8191,
        1456
    ));
    assert!(!data_batch_still_closing_from_tasks(&[], 8000, 730));
    assert!(!data_batch_still_closing_from_tasks(
        &[task(8000, 725, "running"), task(8191, 1455, "running")],
        8191,
        1456
    ));

    for meta in ["SYST", "syst", "DICT", "COMM", "MISC", "GLB", "GLOB"] {
        assert!(is_meta_db_type(meta), "{meta} 应判为 meta 库");
    }
    for non_meta in ["DESI", "CATA", "PADD", ""] {
        assert!(!is_meta_db_type(non_meta), "{non_meta} 不应判为 meta 库");
    }
}

#[test]
fn intent_filter_isolates_apply_window_from_followup_model_only_rebuild() {
    let task = |task_id: &str, dbnum: u64, end_sesno: u64, state: &str, intent: &str| {
        serde_json::json!({
            "task_id": task_id,
            "kind": "data_batch",
            "dbnum": dbnum,
            "end_sesno": end_sesno,
            "state": state,
            "detail": { "intent": intent },
        })
    };

    let mixed_running = [
        task("t-model", 8000, 726, "running", "model_only"),
        task("t-apply", 8000, 726, "partial", "apply_window"),
    ];
    assert!(data_batch_still_closing_for_intent(&mixed_running, 8000, 726, None));
    assert!(!data_batch_still_closing_for_intent(
        &mixed_running,
        8000,
        726,
        Some("apply_window")
    ));
    assert_eq!(
        latest_terminal_task_id_from_tasks(&mixed_running, 8000, 726, Some("apply_window"))
            .as_deref(),
        Some("t-apply")
    );

    let mixed_finished = [
        task("t-model", 8000, 726, "succeeded", "model_only"),
        task("t-apply", 8000, 726, "partial", "apply_window"),
    ];
    assert_eq!(
        latest_terminal_task_id_from_tasks(&mixed_finished, 8000, 726, Some("apply_window"))
            .as_deref(),
        Some("t-apply")
    );

    let apply_running = [task("t-apply", 8000, 726, "running", "apply_window")];
    assert!(data_batch_still_closing_for_intent(
        &apply_running,
        8000,
        726,
        Some("apply_window")
    ));

    let rollback_running = [
        task("t-reinit", 8000, 728, "running", "reinitialize"),
        task("t-apply", 8000, 728, "succeeded", "apply_window"),
    ];
    assert!(data_batch_still_closing_for_intent(
        &rollback_running,
        8000,
        728,
        Some("reinitialize")
    ));
}

/// `rooms_equal_fresh_init` 的比法：两台服务各自算出来的浮点尾数不算差别；多一行、少一行、数真的变了、一边有数一边空、
#[test]
fn room_tables_compare_by_identity_and_numbers_within_tolerance() {
    let row = |identity: &str, numbers: &[Option<f64>]| RoomRow {
        identity: identity.to_string(),
        numbers: numbers.to_vec(),
    };
    let tables = |relate: Vec<RoomRow>, anchor: Vec<RoomRow>| -> RoomTables {
        BTreeMap::from([("room_relate", relate), ("room_panel_anchor", anchor)])
    };
    let base = || {
        tables(
            vec![
                row("面板 a → 成员 m1", &[Some(120.0)]),
                row("面板 a → 成员 m2", &[Some(75.5)]),
            ],
            vec![row("面板 a 房间 r", &[Some(6430.0), Some(6730.0)])],
        )
    };
    assert!(room_tables_differ(&base(), &base(), 0.05).is_empty());

    let noisy = tables(
        vec![
            row("面板 a → 成员 m1", &[Some(120.004)]),
            row("面板 a → 成员 m2", &[Some(75.496)]),
        ],
        vec![row("面板 a 房间 r", &[Some(6430.0001), Some(6729.9999)])],
    );
    assert!(room_tables_differ(&base(), &noisy, 0.05).is_empty());

    let mut stale = base();
    stale
        .get_mut("room_relate")
        .expect("有这张表")
        .push(row("面板 b → 成员 m1", &[Some(10.0)]));
    let problems = room_tables_differ(&stale, &base(), 0.05).join("\n");
    assert!(
        problems.contains("只在增量那边 1 行") && problems.contains("面板 b → 成员 m1"),
        "{problems}"
    );
    assert!(!problems.contains("room_panel_anchor"), "{problems}");
    let problems = room_tables_differ(&base(), &stale, 0.05).join("\n");
    assert!(
        problems.contains("只在全新初始化那边 1 行") && problems.contains("面板 b → 成员 m1"),
        "{problems}"
    );

    let moved = tables(
        base()["room_relate"].clone(),
        vec![row("面板 a 房间 r", &[Some(6230.0), Some(6530.0)])],
    );
    let problems = room_tables_differ(&base(), &moved, 0.05).join("\n");
    assert!(
        problems.contains("room_panel_anchor") && problems.contains("数对不上 1 行"),
        "{problems}"
    );
    assert!(!problems.contains("room_relate"), "{problems}");

    let hollow = tables(
        base()["room_relate"].clone(),
        vec![row("面板 a 房间 r", &[None, Some(6730.0)])],
    );
    assert!(!room_tables_differ(&base(), &hollow, 0.05).is_empty());

    let mut doubled = base();
    doubled
        .get_mut("room_relate")
        .expect("有这张表")
        .push(row("面板 a → 成员 m1", &[Some(120.0)]));
    let problems = room_tables_differ(&doubled, &base(), 0.05).join("\n");
    assert!(
        problems.contains("增量 2 行、全新初始化 1 行"),
        "{problems}"
    );

    let mut missing = base();
    missing.remove("room_panel_anchor");
    let problems = room_tables_differ(&missing, &base(), 0.05).join("\n");
    assert!(
        problems.contains("room_panel_anchor：增量 0 行、全新初始化 1 行"),
        "{problems}"
    );
}

/// `rooms_equal_fresh_init` 只能写在「库停在 `to`」的步上：`init` 上、不等主库水位的步上写了，装载用例时就报出来——
#[test]
fn fresh_init_comparison_is_refused_where_the_store_does_not_land_on_the_step() {
    let case = |init: Value, step: Value| -> Case {
        serde_json::from_value(serde_json::json!({
            "name": "shape-only",
            "dbnum": 8000,
            "db_file": "AvevaMarineSample/ams000/ams8000_0001",
            "source_file": "output/increment-suite/finals/ams8000_0001",
            "start": 10,
            "init": init,
            "steps": [step]
        }))
        .expect("用例解得开")
    };
    let plain_init = serde_json::json!({ "to": 10 });
    let allowed = case(
        plain_init.clone(),
        serde_json::json!({ "to": 11, "rooms_equal_fresh_init": true, "rollback": true }),
    );
    assert!(fresh_init_step_problems(&allowed).is_empty());
    let not_asked = case(
        plain_init.clone(),
        serde_json::json!({ "to": 11, "no_wait": true }),
    );
    assert!(fresh_init_step_problems(&not_asked).is_empty());

    let on_init = case(
        serde_json::json!({ "to": 10, "rooms_equal_fresh_init": true }),
        serde_json::json!({ "to": 11 }),
    );
    let problems = fresh_init_step_problems(&on_init);
    assert!(
        problems.len() == 1 && problems[0].contains("init"),
        "{problems:?}"
    );

    for (field, value) in [
        ("no_wait", serde_json::json!(true)),
        ("hold_primary", serde_json::json!(true)),
        ("half", serde_json::json!("front")),
        ("expect_model_sesno_stay", serde_json::json!(10)),
        ("expect_batch_parked", serde_json::json!(true)),
        ("race", serde_json::json!({ "next": 12 })),
    ] {
        let mut step = serde_json::json!({ "to": 11, "rooms_equal_fresh_init": true });
        step[field] = value;
        let problems = fresh_init_step_problems(&case(plain_init.clone(), step));
        assert!(
            problems.len() == 1 && problems[0].contains(field) && problems[0].contains("→ 11"),
            "{field}: {problems:?}"
        );
    }
}

/// 避免服务先带着 `ams8000=725, model_sesno=0` 冷启时 `room-dbnums` 先把 `1..=725` 补齐而与推 726 竞态。
#[test]
fn t4_whole_library_retry_limit_step_726_updates_fail_roots_atomically_while_down() {
    let raw: Value = serde_json::from_str(include_str!(
        "cases/t4-whole-library-retry-limit.json"
    ))
    .expect("t4-whole-library-retry-limit.json 解析失败");
    assert!(raw.get("seed").is_none(), "在线改水位会和启动核对竞争");
    assert_eq!(raw["steps"][0]["seed_model_sesno_while_down"], 0);
    assert_eq!(raw["steps"][0]["hold_primary"], true);
    let step_726 = raw["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["to"] == 726))
        .expect("steps 中找不到 to=726");
    assert_eq!(step_726["clear_fail_injection"].as_bool(), Some(true));
    assert_eq!(step_726["push_while_down"].as_bool(), Some(true));
    assert_ne!(step_726.get("hold_primary").and_then(Value::as_bool), Some(true));

    let source = include_str!("main.rs");
    let defer_guard = source
        .split_once("let defer_fail_roots =")
        .and_then(|(_, rest)| rest.split_once("for sql in &step.seed"))
        .expect("defer_fail_roots 守卫段还在")
        .0;
    let guard_at = defer_guard
        .find("if !defer_fail_roots")
        .expect("!defer_fail_roots 条件");
    let restart_at = defer_guard
        .find("service.restart_with_fail_roots(")
        .expect("restart_with_fail_roots 调用");
    assert!(
        guard_at < restart_at,
        "push_while_down 必须由 !defer_fail_roots 挡住预重启:\n{defer_guard}"
    );

    let branch = source
        .split_once("if step.push_while_down {")
        .and_then(|(_, rest)| rest.split_once("} else {"))
        .expect("push_while_down 分支还在")
        .0;
    let stop_at = branch.find("service.stop(").expect("stop");
    let set_at = branch.find("service.set_fail_roots(").expect("set_fail_roots");
    let replay_at = branch.find("replay_step(").expect("replay_step");
    let start_at = branch.find("service.start_again(").expect("start_again");
    assert!(
        stop_at < set_at && set_at < replay_at && replay_at < start_at,
        "push_while_down 必须按 stop -> set_fail_roots -> replay_step -> start_again 执行:\n{branch}"
    );
}

#[test]
fn records_differ_caps_rotation_and_scale_tolerance_independently_of_translation() {
    let base = vec![serde_json::json!({
        "refno": "24384/24776",
        "translation": [100.0, 200.0, 300.0],
        "rotation": [0.0, 0.0, 0.0, 1.0],
        "scale": [1.0, 1.0, 1.0],
    })];
    let ok_shifted = vec![serde_json::json!({
        "refno": "24384/24776",
        "translation": [100.4, 200.0, 300.0],
        "rotation": [0.0, 0.0, 0.0, 1.0],
        "scale": [1.005, 1.0, 1.0],
    })];
    assert_eq!(records_differ(&base, &ok_shifted, 0.5), None);

    let bad_rotation = vec![serde_json::json!({
        "refno": "24384/24776",
        "translation": [100.0, 200.0, 300.0],
        "rotation": [0.0, 0.0, 0.2, 0.9798],
        "scale": [1.0, 1.0, 1.0],
    })];
    assert!(
        records_differ(&base, &bad_rotation, 0.5).is_some(),
        "即使大容差为 0.5，rotation 也不得放行 0.2 分量偏差"
    );

    let bad_scale = vec![serde_json::json!({
        "refno": "24384/24776",
        "translation": [100.0, 200.0, 300.0],
        "rotation": [0.0, 0.0, 0.0, 1.0],
        "scale": [1.1, 1.0, 1.0],
    })];
    assert!(
        records_differ(&base, &bad_scale, 0.5).is_some(),
        "即使大容差为 0.5，scale 也不得放行 0.1 缩放偏差"
    );
}

#[test]
fn early_return_step_problems_flags_silently_ignored_fields() {
    let make_case = |step: Value| -> Case {
        serde_json::from_value(serde_json::json!({
            "name": "dummy",
            "dbnum": 8000,
            "db_file": "AvevaMarineSample/ams000/ams8000_0001",
            "start": 1,
            "steps": [step]
        }))
        .expect("dummy case")
    };

    let hold_bad = make_case(serde_json::json!({
        "to": 2, "hold_primary": true, "records_present": ["1/1"]
    }));
    let hold_msgs = early_return_step_problems(&hold_bad);
    assert!(hold_msgs.iter().any(|m| m.contains("records_present")), "{hold_msgs:?}");

    let missing_restart = make_case(serde_json::json!({
        "to": 2, "hold_primary": true, "expect_startup_model_base": 0, "expect_in_sync": {"8000": 2}
    }));
    assert!(early_return_step_problems(&missing_restart).iter().any(|m| m.contains("expect_startup_model_base")));
    let mut resume = missing_restart;
    resume.steps[0].restart_model_stage = Some(true);
    resume.steps[0].expect_startup_model_base = Some(1);
    assert!(early_return_step_problems(&resume).is_empty());
    resume.steps[0].expect_in_sync.clear();
    assert!(early_return_step_problems(&resume).iter().any(|m| m.contains("expect_startup_model_base")));

    let park_bad = make_case(serde_json::json!({
        "to": 2, "expect_batch_parked": true, "task_state": "failed"
    }));
    let park_msgs = early_return_step_problems(&park_bad);
    assert!(park_msgs.iter().any(|m| m.contains("task_state")), "{park_msgs:?}");

    let stay_bad = make_case(serde_json::json!({
        "to": 2, "expect_model_sesno_stay": 1, "room_edges": { "1/1": { "present": ["R1"] } }
    }));
    let stay_msgs = early_return_step_problems(&stay_bad);
    assert!(stay_msgs.iter().any(|m| m.contains("room_edges")), "{stay_msgs:?}");

    let race_bad = make_case(serde_json::json!({
        "to": 2, "race": { "next": 3 }, "restart": { "records_equal": ["1/1"] }
    }));
    let race_msgs = early_return_step_problems(&race_bad);
    assert!(race_msgs.iter().any(|m| m.contains("restart")), "{race_msgs:?}");

    let no_wait_bad = make_case(serde_json::json!({
        "to": 2, "no_wait": true, "task_state": "succeeded"
    }));
    let no_wait_msgs = early_return_step_problems(&no_wait_bad);
    assert!(no_wait_msgs.iter().any(|m| m.contains("no_wait") && m.contains("task_state")), "{no_wait_msgs:?}");

    let stamp_gt_bad = make_case(serde_json::json!({
        "to": 2, "expect_catalogue_stamp_gt": { "7000": 273 }
    }));
    let stamp_gt_msgs = early_return_step_problems(&stamp_gt_bad);
    assert!(stamp_gt_msgs.iter().any(|m| m.contains("expect_catalogue_stamp_gt")), "{stamp_gt_msgs:?}");

    let no_baseline = make_case(serde_json::json!({
        "to": 2, "records_translation": {"1/1": [0, 0, 500]}
    }));
    assert!(early_return_step_problems(&no_baseline).iter().any(|m| m.contains("records_translation")));
    let live_seed = make_case(serde_json::json!({
        "to": 2, "seed_model_sesno_while_down": 0, "fail_roots": ["1/2"]
    }));
    assert!(early_return_step_problems(&live_seed).iter().any(|m| m.contains("seed_model_sesno_while_down")));

    let mut invalid = make_case(serde_json::json!({
        "to": 2, "records_equal_to_step": 2, "records_translation": {"1/1": [0, 0, 500]},
        "stash_records": ["1/1"], "restart": {"cold_read_only": true, "records_equal": []}
    }));
    invalid.init = Some(serde_json::from_value(serde_json::json!({
        "to": 1, "merge_rebuild": "model_first", "restart_model_stage": false,
        "kill_on_log": "writing", "stash_records": ["1/2"]
    })).unwrap());
    let errors = early_return_step_problems(&invalid);
    for expected in ["merge_rebuild", "restart_model_stage", "kill_on_log", "stash_records", "cold_read_only"] {
        assert!(errors.iter().any(|m| m.contains(expected)), "{errors:?}");
    }
    invalid.steps[0].records_equal_to_step = Some(1);
    let errors = early_return_step_problems(&invalid);
    assert!(errors.iter().any(|m| m.contains("1/1 的平移基线")), "{errors:?}");
}

#[test]
fn recovery_compares_geometry_identity_and_persistent_source() {
    let record = |z: f64| serde_json::json!({
        "refno": "24384_24777",
        "world_trans": {"translation": [1, 2, z], "scale": [1, 1, 1]},
        "world_aabb": {"mins": [0, 1, z - 1.0], "maxs": [2, 3, z + 1.0]}
    });
    let base = [record(0.0)];
    let shift = [0.0, 0.0, 500.0];
    let compare = |now: &[Value]| assertions::translated_records_differ(&base, now, shift, 0.5);
    assert_eq!(compare(&[record(500.0)]), None);
    assert!(compare(&base).is_some());
    assert!(compare(&[]).is_some());
    assert!(assertions::translated_records_differ(&[], &[], shift, 0.5).is_some());
    for field in ["/world_trans/translation/2", "/world_aabb/mins/2", "/world_aabb/maxs/2"] {
        let mut stale = record(500.0);
        *stale.pointer_mut(field).unwrap() = base[0].pointer(field).unwrap().clone();
        assert!(compare(&[stale]).is_some(), "{field}");
    }
    let mut wrong = record(500.0);
    wrong["refno"] = "24384_24779".into();
    assert!(compare(&[wrong]).is_some());
    assert!(assertions::is_durable_record_source("model-database"));
    assert!(assertions::is_durable_record_source("model-memory+rocksdb-fallback"));
    for source in ["", "unknown", "model-memory", "rocksdb+memory-overlay"] {
        assert!(!assertions::is_durable_record_source(source));
    }
}

#[test]
fn park_threshold_is_not_just_a_nonzero_streak() {
    assert_eq!(harness::expected_park_streak("DESI"), 1);
    assert_eq!(harness::expected_park_streak("CATA"), 1);
    assert_eq!(harness::expected_park_streak("SYST"), 3);
    assert_eq!(harness::expected_park_streak("dict"), 3);
}

#[tokio::test]
async fn orphaned_model_and_room_rows_are_visible_without_an_owner_chain() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("replay").use_db("deleted_members").await.unwrap();
    let members = BTreeSet::from(["24384_24778".to_owned(), "24384_24779".to_owned()]);
    let query = harness::previous_member_sql(&members);
    db.query("CREATE inst_relate:old SET in=pe:24384_24779, out=inst_info:old;
              CREATE room_relate:old SET in=pe:24384_8, out=pe:24384_24779;
              CREATE inst_relate:other SET in=pe:24384_24780, out=inst_info:other;")
        .await.unwrap().check().unwrap();
    let mut residue = db.query(&query).await.unwrap().check().unwrap();
    assert_eq!(residue.take::<Vec<String>>(0).unwrap(), ["inst_relate:old"]);
    assert_eq!(residue.take::<Vec<String>>(1).unwrap(), ["room_relate:old"]);
    db.query("DELETE inst_relate:old; DELETE room_relate:old;").await.unwrap().check().unwrap();
    let mut cleaned = db.query(&query).await.unwrap().check().unwrap();
    for i in 0..2 {
        assert!(cleaned.take::<Vec<String>>(i).unwrap().is_empty());
    }
}

#[test]
fn subtree_children_sql_uses_inst_relate_in_and_pe_owner() {
    let sql = harness::build_subtree_children_sql(&["24384_24776".to_string()]);
    assert!(sql.contains("SELECT VALUE record::id(in) FROM inst_relate WHERE anc CONTAINSANY"), "{sql}");
    assert!(!sql.contains("record::id(out)"), "{sql}");
    assert!(sql.contains("type::thing('pe', '24384_24776')<-pe_owner"), "{sql}");
    assert_eq!(harness::normalize_pe_member_id("pe:24384/24777"), Some("24384_24777".to_string()));
    assert_eq!(harness::normalize_pe_member_id("deadbeef_bad"), None);
}

#[test]
#[should_panic(expected = "伙伴库文件")]
fn check_companions_rejects_duplicate_db_file_paths() {
    let dup: Case = serde_json::from_value(serde_json::json!({
        "name": "dup-file",
        "dbnum": 8000,
        "db_file": "AvevaMarineSample/ams000/ams8000_0001",
        "companions": [
            { "dbnum": 7997, "db_file": "AvevaMarineSample\\ams000\\ams8000_0001", "start": 1 }
        ],
        "start": 1,
        "steps": []
    }))
    .expect("dup case");
    case::check_companions(&dup);
}

#[test]
fn shadow_file_restore_guard_restores_hardlink_and_cleans_new_file_on_drop_and_panic() {
    let base = std::env::temp_dir().join(format!("gen-model-shadow-restore-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let root = base.join("shadow");
    let src_dir = base.join("src");
    fs::create_dir_all(root.join("AvevaMarineSample/ams000")).unwrap();
    fs::create_dir_all(&src_dir).unwrap();

    let source_db = src_dir.join("ams7997_0001");
    fs::write(&source_db, b"original-db-bytes").unwrap();
    let shadow_db = root.join("AvevaMarineSample/ams000/ams7997_0001");
    fs::hard_link(&source_db, &shadow_db).unwrap();

    let result = std::panic::catch_unwind(|| {
        let _guard = ShadowFileRestoreGuard::guard(&root, "AvevaMarineSample/ams000/ams7997_0001");
        assert!(!shadow_db.exists());
        fs::write(&shadow_db, b"mutated-standalone-db").unwrap();
        panic!("simulated step assertion failure");
    });
    assert!(result.is_err());
    assert_eq!(fs::read(&shadow_db).unwrap(), b"original-db-bytes");
    assert_eq!(fs::read(&source_db).unwrap(), b"original-db-bytes");

    let ephemeral_rel = "AvevaMarineSample/ams000/ams8000_0001";
    let ephemeral_path = root.join(ephemeral_rel);
    {
        let _guard = ShadowFileRestoreGuard::guard(&root, ephemeral_rel);
        fs::write(&ephemeral_path, b"ephemeral-replay-file").unwrap();
        assert!(ephemeral_path.exists());
    }
    assert!(!ephemeral_path.exists(), "原不存在的文件应在 Drop 时被清理");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn jsonl_contains_batch_park_matches_expected_record() {
    let park_sample = concat!(
        r#"{"event":"batch_failure","dbnum":8000,"end_sesno":726,"parked":false,"auto_retry_left":1}"#, "\n",
        r#"{"event":"batch_park","dbnum":8000,"end_sesno":726,"auto_retry":false}"#, "\n",
        r#"{"event":"batch_park","dbnum":7997,"end_sesno":444,"auto_retry":true}"#, "\n"
    );
    assert!(jsonl_contains_batch_park(park_sample, 8000, 726));
    assert!(!jsonl_contains_batch_park(park_sample, 8000, 727));
    assert!(!jsonl_contains_batch_park(park_sample, 7997, 444));

    let failure_parked_sample = concat!(
        r#"{"event":"batch_failure","dbnum":8000,"end_sesno":726,"parked":true,"auto_retry_left":0}"#, "\n",
        r#"{"event":"batch_failure","dbnum":7997,"end_sesno":444,"parked":true,"auto_retry_left":1}"#, "\n"
    );
    assert!(jsonl_contains_batch_park(failure_parked_sample, 8000, 726));
    assert!(!jsonl_contains_batch_park(failure_parked_sample, 7997, 444));
}
