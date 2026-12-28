use super::*;
use super::super::*;
use crate::runtime_exec::batch_failure_log::REASON_FROM_UNITS;

#[cfg(test)]
fn pin_slice<'a>(src: &'a str, start: &str, end: &str) -> &'a str {
    src.split_once(start).unwrap_or_else(|| panic!("missing start `{start}`")).1
        .split_once(end).unwrap_or_else(|| panic!("missing end `{end}`")).0
}

#[cfg(test)]
fn assert_contains_all(body: &str, needles: &[&str]) {
    for n in needles { assert!(body.contains(n), "missing `{n}` in:\n{body}"); }
}

#[cfg(test)]
fn assert_absent_all(body: &str, needles: &[&str]) {
    for n in needles { assert!(!body.contains(n), "unexpected `{n}` in:\n{body}"); }
}

#[cfg(test)]
fn worker_production() -> String {
    [
        include_str!("../../task_context.rs"),
        include_str!("../../increment_host.rs"),
        include_str!("../../../../crates/aios-increment/src/failure.rs"),
        include_str!("../runner.rs"),
        include_str!("../../batch_worker.rs"),
    ]
    .into_iter()
    .map(|src| src.split_once("\n#[cfg(test)]").map_or(src, |(prod, _)| prod))
    .collect::<Vec<_>>()
    .join("\n")
}

/// 一份只有终态与消息的批次回执：原因拼装只读这两格，别的格子摆成中性值就行。
#[cfg(test)]
fn batch(status: BatchStatus, message: &str) -> DataBatchResult {
    DataBatchResult {
        dbnum: 7997,
        db_type: "DESI".into(),
        file_path: String::new(),
        start_sesno: 0,
        end_sesno: 0,
        start_sesno_time: None,
        end_sesno_time: None,
        status,
        message: Some(message.into()),
        merged_sesnos: Vec::new(),
        merged_sesno_times: Vec::new(),
        changed_elements: 0,
        added_elements: 0,
        modified_elements: 0,
        deleted_elements: 0,
        credential_advance: None,
        model_base_sesno: None,
    }
}
#[test]
fn the_whole_library_retry_count_lives_and_dies_with_the_failure_ledger() {
    let mut ledger = BatchFailureLedger::default();
    let fail = |ledger: &mut BatchFailureLedger, end_sesno: i32| {
        ledger.record_whole_library_failure(7997, end_sesno, "3 根生成失败", "t", 3)
    };
    assert_eq!(
        fail(&mut ledger, 1139),
        WholeLibraryRun { failed_runs: 1, limit: 3 }
    );
    assert!(ledger.parked_streak(7997, 1139).is_none() && ledger.failure_snapshot(Instant::now()).is_none(), "没到上限：没停，稳态补偿照常重排");
    let second = fail(&mut ledger, 1139);
    assert!(second.failed_runs == 2 && !second.capped());
    let waiting = ledger.whole_library_snapshot().expect("次数账");
    assert_eq!(waiting["7997"]["failed_runs"], 2);
    assert_eq!(waiting["7997"]["limit"], 3);
    assert_eq!(waiting["7997"]["capped"], false);
    let third = fail(&mut ledger, 1139);
    assert!(third.failed_runs == 3 && third.capped(), "第 3 次到上限");
    // 到上限：记进同一本失败账，原因另记。
    ledger.record_caused(7997, 1139, "整库模型重排已连续失败 3 次", "t", ParkCause::WholeLibraryRetryLimit, DATA_BATCH_PARK_AFTER);
    let parked = ledger.parked_streak(7997, 1139).expect("到上限：停下等人");
    assert_eq!(parked.cause, ParkCause::WholeLibraryRetryLimit);
    assert_eq!((parked.streak, parked.end_sesno), (1, 1139));
    let health = ledger.failure_snapshot(Instant::now()).expect("停着的库在 batch_failures 里");
    assert_eq!(health["7997"]["cause"], "whole_library_retry_limit");
    assert_eq!(health["7997"]["parked"], true);
    assert!(health["7997"]["unblock"].to_string().contains("/model/rebuild"), "{health}");
    let retries = ledger.whole_library_snapshot().expect("次数账");
    assert_eq!(retries["7997"]["failed_runs"], 3);
    assert_eq!(retries["7997"]["capped"], true);
    assert_eq!(retries["7997"]["end_sesno"], 1139);
    assert!(ledger.parked_streak(8000, 1139).is_none(), "别的库不受影响");
    ledger.clear(7997);
    assert!(ledger.parked_streak(7997, 1139).is_none());
    assert!(ledger.failure_snapshot(Instant::now()).is_none() && ledger.whole_library_snapshot().is_none());
    assert_eq!(fail(&mut ledger, 1139).failed_runs, 1, "解除后能再跑，次数从头数");
    fail(&mut ledger, 1139);
    assert!(fail(&mut ledger, 1139).capped());
    ledger.record_caused(7997, 1139, "到上限", "t", ParkCause::WholeLibraryRetryLimit, DATA_BATCH_PARK_AFTER);
    assert!(ledger.parked_streak(7997, 1139).is_some());
    assert!(ledger.parked_streak(7997, 1140).is_none(), "右端前进：旧账作废");
    assert!(ledger.whole_library_snapshot().is_none(), "次数那一栏一起作废");
    fail(&mut ledger, 1140);
    assert_eq!(fail(&mut ledger, 1140).failed_runs, 2);
    assert_eq!(fail(&mut ledger, 1141).failed_runs, 1, "右端前进的失败按新一轮从 1 数");
}

/// 库 996_301 的模型水位从没盖过（`model_sesno = 0`）、数据追平在 1139：稳态补偿排的是整库重排（起点 0）。
/// 退避那道闸不在这条测试里（当它已到期）；停不停只看失败账。
#[tokio::test]
async fn the_steady_catch_up_stops_at_the_whole_library_retry_limit_and_runs_again_once_released()
 {
    use crate::runtime_exec::increment_host::{DataPhase, IncrementHost};
    use crate::runtime_exec::startup_reconcile::steady_catch_up_plan;
    use DataFailureBooking::{Record, Untouched};
    let increment = IncrementHost::for_tests();
    let dbnum = 996_301;
    increment.reset_batch_failure(dbnum);
    let key = dbnum.to_string();
    let enqueues = |file_latest: i32| {
        steady_catch_up_plan(
            file_latest,
            0,
            file_latest,
            false,
            false,
            increment.batch_failure_parked(dbnum, file_latest).is_some(),
        )
        .map(|plan| plan.model_start_sesno)
    };
    assert_eq!(enqueues(1139), Some(0), "没失败过：排整库重排（起点 0）");
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Untouched);
    assert_eq!(enqueues(1139), Some(0), "第 1 次失败后照常重排");
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Untouched);
    assert_eq!(enqueues(1139), Some(0), "第 2 次失败后照常重排");
    assert!(
        increment.batch_failure_snapshot().is_none_or(|health| health.get(key.as_str()).is_none()),
        "没到上限：不在「已经停了」那一格里"
    );
    let retries = increment.whole_library_retry_snapshot().expect("次数账");
    assert_eq!(retries[key.as_str()]["failed_runs"], 2);
    assert_eq!(retries[key.as_str()]["capped"], false);
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Record);
    assert_eq!(enqueues(1139), None, "第 3 次失败：到上限，不再排");
    assert_eq!(enqueues(1139), None, "下一个对账周期再问，还是不排");
    let health = increment.batch_failure_snapshot().expect("停着");
    let entry = &health[key.as_str()];
    assert_eq!(entry["cause"], "whole_library_retry_limit");
    assert_eq!(entry["parked"], true);
    let reason = entry["reason"].as_str().expect("reason");
    assert!(
        reason.contains("整库模型重排已连续失败 3 次")
            && reason.contains("model_whole_library_retry_limit")
            && reason.contains(&format!("POST /api/v1/dbnums/{dbnum}/model/rebuild")),
        "停下来的那句话要说清是到上限停的、怎么解除: {reason}"
    );
    let retries = increment.whole_library_retry_snapshot().expect("次数账");
    assert_eq!(retries[key.as_str()]["failed_runs"], 3);
    assert_eq!(retries[key.as_str()]["capped"], true);
    increment.reset_batch_failure(dbnum);
    assert_eq!(enqueues(1139), Some(0), "清账后稳态补偿又排");
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Untouched, "次数从头数：这是第 1 次");
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Untouched);
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Record);
    assert_eq!(enqueues(1139), None);
    assert_eq!(enqueues(1140), Some(0), "右端前进：旧账作废");
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1140, 3).await, Untouched, "新一轮从 1 数");
    increment.reset_batch_failure(dbnum);
    for _ in 0..8 {
        assert_eq!(settle_whole_library_failure(&increment, dbnum, 1140, 0).await, Untouched);
    }
    assert_eq!(enqueues(1140), Some(0));
    increment.reset_batch_failure(dbnum);
}

/// 人工执行对「数据已是最新」的库清账（2026-11-12）：清的是失败账那一页连同整库重排的次数，并说得出清之前
#[tokio::test]
async fn releasing_a_library_clears_both_columns_and_says_what_was_there() {
    use crate::runtime_exec::increment_host::{DataPhase, IncrementHost};
    use DataFailureBooking::{Record, Untouched};
    let increment = IncrementHost::for_tests();
    let dbnum = 996_302;
    let key = dbnum.to_string();
    increment.reset_batch_failure(dbnum);
    assert_eq!(increment.release_batch_failure(dbnum), None, "账上没有它：什么都不做");
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Untouched);
    assert_eq!(
        increment.release_batch_failure(dbnum),
        Some(ReleasedBatchFailure { cause: None, streak: 0, parked: false, whole_library_failed_runs: 1, })
    );
    assert!(
        increment.whole_library_retry_snapshot().is_none_or(|runs| runs.get(key.as_str()).is_none()),
        "次数清了"
    );
    for _ in 0..2 {
        assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Untouched);
    }
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Record);
    assert_eq!(
        increment.release_batch_failure(dbnum),
        Some(ReleasedBatchFailure {
            cause: Some(ParkCause::WholeLibraryRetryLimit),
            streak: 1,
            parked: true,
            whole_library_failed_runs: 3,
        })
    );
    assert!(increment.batch_failure_parked(dbnum, 1139).is_none(), "停跑解除");
    assert!(
        increment.batch_failure_snapshot().is_none_or(|health| health.get(key.as_str()).is_none()),
        "/health.batch_failures 里没有它了"
    );
    assert_eq!(increment.release_batch_failure(dbnum), None, "清过了，再清没有");
    assert_eq!(settle_whole_library_failure(&increment, dbnum, 1139, 3).await, Untouched, "次数从头数：这是第 1 次");
    increment.reset_batch_failure(dbnum);
    increment.record_batch_failure(
        dbnum,
        1139,
        "2 根生成失败（都已判死）",
        ParkCause::ModelOnly,
        DataPhase::Design,
    );
    assert!(increment.batch_failure_parked(dbnum, 1139).is_some());
    assert_eq!(
        increment.release_batch_failure(dbnum),
        Some(ReleasedBatchFailure {
            cause: Some(ParkCause::ModelOnly),
            streak: 1,
            parked: true,
            whole_library_failed_runs: 0,
        })
    );
    assert!(increment.batch_failure_parked(dbnum, 1139).is_none());
}

/// [`data_batch_failure_blocker`] 出去——手拼一条 `PhaseBlocker::new(..).with_dbnum(..)` 就是挡整相
/// （那一条挂上协调器之后的行为钉在 `initialization_phase` 的
/// `a_failed_data_batch_blocks_only_its_own_dbnum`）。
#[test]
fn both_data_batch_failure_exits_raise_the_dbnum_scoped_blocker() {
    use crate::runtime_exec::increment_host::DataPhase;
    let blocker = data_batch_failure_blocker(DataPhase::Design, 7997, "AMS", "task-1", "boom");
    assert!(!blocker.blocks_whole_phase(), "只挡本库");
    assert_eq!(blocker.dbnum, Some(7997));
    assert!(blocker.blocks(DataPhase::Design, Some(7997)));
    assert!(!blocker.blocks(DataPhase::Design, Some(8000)));
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let isolated = pin_slice(&source, "async fn run_one_batch_isolated(", "fn injected_data_batch_failure(");
    let settled = pin_slice(&source, "async fn run_one_batch(", "pub(crate) use crate::e3d_direct::primitives::{ExplicitFlag");
    for (name, body) in [
        ("run_one_batch_isolated", isolated),
        ("run_one_batch", settled),
    ] {
        assert!(body.contains("data_batch_failure_blocker("), "{name} 的失败阻断要经 data_batch_failure_blocker: {body}");
        assert!(!body.contains("PhaseBlocker::new("), "{name} 不许手拼阶段阻断: {body}");
    }
}

/// 切换保留、值只剩 `direct`，2026-09-10 随 ADR-071 S7 一并删掉（plant-ui / ops.html /
/// spec 都不读它）；翻自 `emergency_direct_mode_is_visible_and_does_not_warn_for_baselines`。
/// 「应急直写已启用」告警都不得再出现——留一个读环境变量的口子就是留一条没人
#[test]
fn the_direct_increment_switch_family_stays_retired() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let production = source
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules").0;
    // 钉的是字符串字面量（读环境变量只能这么写），doc 里带反引号提一句历史不算。
    assert!(
        !production.contains("\"GEN_MODEL_DIRECT_INCREMENT\"")
            && !production.contains("fn direct_increment_enabled")
            && !production.contains("fn use_staged_increment_window")
            && !production.contains("fn increment_mode("),
        "直写开关族已随 kv-mem 暂存退役，不得回来"
    );
    assert!(
        !production.contains("\"direct_emergency\"") && !production.contains("\"staged\""),
        "增量模式没有第二个值"
    );
    let health = include_str!("../../../../crates/aios-server/src/handlers/health.rs");
    assert!(
        !health.contains("\"increment_mode\""),
        "/health 不再有 increment_mode 这一格（只剩 direct 的字段没有信息量）"
    );
    // 曾钉「直写模式强制空间树重建」（aabb_tree.rs 引用本模块的
    // direct_increment_enabled）。启动改走分层指纹判据（2026-08-11 方案）后
}

/// `the_root_lock_closes_before_anything_is_copied_into_staging` /
/// `settle_regen_work` / `clear_regen_work_batch`。任何一处重新按 `active_staging_writes`
#[test]
fn execute_frozen_batch_body_has_no_staging_fork() {
    let production = worker_production();
    let body = pin_slice(&production, "async fn execute_frozen_batch_body(", "fn batch_regen_is_allowed(");
    for forbidden in [
        "active_staging_writes",
        "staging::",
        "let staged",
        "active_staged_finalize_plan",
        "prepare_required_dependencies",
        "post_regen_aabb_targets",
    ] {
        assert!(!body.contains(forbidden), "执行体不得再有 `{forbidden}`（ADR-056 P1）: {body}");
    }
    // 直写路径的模型前置与补刷就地执行（ADR-072 D5）：计划随 `execute_one_dbnum` 交回，
    assert!(
        body.contains("run_model_side_actions(env, mgr, &side_actions)")
            && body.contains("refresh_post_regen_aabbs_for(&side_actions)"),
        "模型前置 / 补刷必须就地执行任务手里的计划: {body}"
    );
    for retired in [
        "drain_non_regen_report",
        "drain_post_regen_aabb_report",
        "load_pending_model_units_for_retry",
    ] {
        assert!(!body.contains(retired), "pending 消费不得回来 `{retired}`: {body}");
    }

    let units = pin_slice(&production, "\npub(crate) fn unit_joins_regen_batch(", "\npub(crate) fn render_batch_finished_line");
    for forbidden in [
        "active_staging_writes",
        "staging::",
        "let staged",
        "source_window",
        "apply_window(",
        "staged_settlement_revision",
        "hold_staged_generation_root",
    ] {
        assert!(!units.contains(forbidden), "单元生成侧不得再有 `{forbidden}`（ADR-056 P1）: {units}");
    }
    assert!(units.contains("ModelRefreshPolicy::generate_roots_report("), "批量重生成必须消费逐根结果，不能把部分失败折成整批错误: {units}");
    assert!(
        units.contains("report.tubes_not_drawn.as_deref()") && units.contains("warnings.push("),
        "生成成功但少产了管身时，回执上必须留下点名账: {units}"
    );
    assert!(
        units.contains("crate::options::model_regen_execution_group().max(1)")
            && units.contains("batchable.by_ref().take(group_size)"),
        "初始化工作单也必须按有界 execution group 生成: {units}"
    );
    for retired in [
        "clear_regen_work_batch",
        "settle_regen_work",
        "task.revision",
    ] {
        assert!(!units.contains(retired), "pending 收口不得回来 `{retired}`: {units}");
    }
    assert!(!units.contains("回退逐根重试以定位问题根"));
    for gone in [
        "fn hold_staged_model_mutation_roots",
        "fn roots_touched_since",
        "fn staged_settlement_revision",
        "fn staged_commit_metrics",
        "LAST_STAGED_COMMIT",
    ] {
        assert!(!production.contains(gone), "`{gone}` 随暂存分叉一起退役，不得回来");
    }
}

#[test]
fn transform_precedes_unit_publish_precedes_regen_in_the_worklist() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn run_unit_worklist(", "fn render_batch_finished_line<");
    let transform = body.find("run_rigid_motion_units(").expect("rigid-motion stage");
    let unit = body.find("run_unit_publish_units(").expect("unit-level publish stage");
    let regen = body.find("generate_roots_report(").expect("regen stage");
    assert!(transform < unit && unit < regen, "顺序必须是 transform → unit → regen（实施约束 7）");
    assert!(body.contains(".partition(|task| task.unit_publish.is_some())"), "单元级分流只认 unit_publish 提示");
    assert!(body.contains("result.unit_fallback_reason = Some(reason.clone());"), "回退原因要落到回执上");
    let stage = pin_slice(&source, "async fn run_unit_publish_units(", "async fn run_unit_worklist(");
    assert_contains_all(stage, &[
        "republish_roots_by_unit_delta_from_window(dbnum, base_sesno, sesno as u32, &units)",
        "kind: UnitKind::Unit,",
        "task.unit_publish = None;",
        "persist_republished_roots(env, dbnum, &landed_roots, task_rooms.as_deref())",
    ]);
    assert!(!stage.contains("records_of_root(") && !stage.contains("manifest_hash("), "分流层不读投影、不自己算章");
}

/// 批量重生成与逐根重试都把 `task_rooms` 传给生成，函数体里不许自己再 `frozen_room_calculator()`。
#[test]
fn the_unit_worklist_uses_the_task_room_calculator_and_fails_fast_when_it_is_unavailable() {
    let source = worker_production();
    let body = source.split_once("async fn run_unit_worklist(").expect("worklist").1;
    let end = body
        .find("\n}\r\n")
        .or_else(|| body.find("\n}\n"))
        .expect("函数总有结尾");
    let body = &body[..end];
    let unavailable = body.find("rooms.unavailable()").expect("冻不出在入口判");
    let marked = body[unavailable..].find("mark_generation_failed(").expect("每根账本记同一句原因");
    let call = &body[unavailable + marked..];
    let call = &call[..call.find(");").expect("调用收尾")];
    assert!(call.contains("reason,") && call.contains("FailureEvidence::Circumstance"), "冻不出计算器是任务的事，不攒这根的连败: {call}");
    let transform = body.find("run_rigid_motion_units(").expect("rigid-motion stage");
    assert!(unavailable < transform && unavailable + marked < transform, "冻不出的判死早于三路分流: {body}");
    assert!(body.contains("return (results, true);"), "判死后 settlement_failed = true 直接返回");
    let take = body.find("let task_rooms = rooms.frozen().cloned();").expect("只从执行体传进来的那台取");
    assert!(unavailable < take && take < transform);
    let regen = body.find("generate_roots_report(").expect("regen stage");
    let regen_call = &body[regen..regen + body[regen..].find(".await").expect("调用有尽头")];
    assert!(regen_call.contains("task_rooms.clone()"), "批量重生成把本任务那一台传给 generate_roots_report: {regen_call}");
    assert_eq!(body.matches("task_rooms.clone()").count(), 2, "批量重生成与逐根重试各传一次: {body}");
    assert!(!body.contains("frozen_room_calculator()"), "单元工作单不许自己冻计算器（一任务一台）");
    let single = source.split_once("async fn run_single_unit(").expect("single unit").1;
    let single_end = single
        .find("\n}\r\n")
        .or_else(|| single.find("\n}\n"))
        .expect("函数总有结尾");
    let single = &single[..single_end];
    assert!(single.contains("generate_unit_model_with_rooms(mgr, &task.root_refno, rooms)"), "逐根重试同样用任务那一台: {single}");
    let cheap_paths = pin_slice(&source, "async fn persist_republished_roots(", "async fn run_unit_worklist(");
    assert!(
        !cheap_paths.contains("frozen_room_calculator()"),
        "刚体前移 / 单元级发布 / persist_republished_roots 都共用任务那一台，不许自己再冻计算器: {cheap_paths}"
    );
    assert_eq!(
        cheap_paths.matches("persist_republished_roots(env, dbnum, &landed_roots, task_rooms.as_deref())").count(),
        2,
        "刚体前移与单元级发布两处落库都把本任务那一台房间计算器传给 persist_republished_roots: {cheap_paths}"
    );
}

/// GitHub #71：单元回执的房间「后」要在任务等到 durable ACK 之后拍。刚体前移 / 单元级发布的房间边由 write-behind
/// 刷盘时重算落库，`run_unit_worklist` 收尾那一刻库上还是旧边——那里只许拍「前」；「后」由 `snapshot_rooms_after`
#[test]
fn the_rooms_after_snapshot_is_taken_after_the_durable_fence() {
    let source = worker_production();
    let worklist = pin_slice(&source, "async fn run_unit_worklist(", "fn render_batch_finished_line<");
    assert_eq!(worklist.matches("unit_room_snapshot::snapshot_on(").count(), 1, "单元工作单里只拍房间的「前」");
    assert!(!worklist.contains("rooms_after ="), "「后」不在单元工作单收尾时拍（#71）");
    let body = source.split_once("async fn execute_frozen_batch(").expect("execute_frozen_batch").1;
    let fence = body.find("await_units_durable(registry, job, &result.units)").expect("栅栏");
    let recompute = body.find("run_room_recompute(").expect("房间重算");
    let after = body.find("snapshot_rooms_after(env, &mut result.units)").expect("刷盘后拍「后」");
    let task_end = body.find("commit_task_end_on(").expect("收尾那一笔");
    assert!(fence < recompute && recompute < after && after < task_end, "顺序必须是 栅栏 → 房间重算 → 拍「后」 → 收尾那一笔");
    let helper = source.split_once("async fn snapshot_rooms_after(").expect("helper").1;
    let helper = &helper[..helper
        .find("\n}\r\n")
        .or_else(|| helper.find("\n}\n"))
        .expect("函数总有结尾")];
    assert!(
        helper.contains("filter(|unit| unit.rooms_before.is_some())")
            && helper.contains("unit.rooms_before = None;"),
        "只给拍过「前」的根拍「后」，拍不到就把「前」也摘掉——两格同生共死"
    );
}

/// 以前它们沿用 `durable_pending`、没有进度：7997 整库 ModelOnly 的面板停在「刷盘 6772/6772」，看着像
#[test]
fn the_stages_after_the_durable_fence_report_themselves_and_equip_derived_has_a_budget() {
    let source = worker_production();
    let body = source.split_once("async fn execute_frozen_batch(").expect("execute_frozen_batch").1;
    let fence = body.find("await_units_durable(registry, job, &result.units)").expect("栅栏");
    let rooms_after_stage = body
        .find("registry.set_stage(&job.task_id, \"rooms_after\")")
        .expect("拍「后」有自己的阶段名");
    let rooms_after = body.find("snapshot_rooms_after(env, &mut result.units)").expect("拍「后」");
    let equip = body.find("refresh_equip_derived(registry, job, &mut result)").expect("设备派生量拿得到登记表与任务");
    let task_end = body.find("commit_task_end_on(").expect("收尾那一笔");
    assert!(
        fence < rooms_after_stage
            && rooms_after_stage < rooms_after
            && rooms_after < equip
            && equip < task_end,
        "顺序必须是 栅栏 → 换阶段名 rooms_after → 拍「后」 → 设备派生量 → 收尾那一笔"
    );
    let helper = pin_slice(&source, "async fn refresh_equip_derived(", "\npub(crate) fn equip_derived_budget(");
    assert_contains_all(helper, &[
        "registry.set_stage(&job.task_id, \"equip_derived\")",
        "deadline: Some(started + budget)",
    ]);
    assert!(
        helper.contains("\"equip_derived\",") && helper.contains("beat();"),
        "每算完一个目标喊一次进度、打一次心跳"
    );
    assert!(helper.contains("result.model_phase == ModelPhase::WholeLibrary"), "整库 ModelOnly 按整库口径算");
    assert!(helper.contains("note_equip_derived_run(run)"), "每一轮都记进 /health.equip_derived");
}

#[test]
fn only_fresh_parseable_units_join_the_batch() {
    assert!(unit_joins_regen_batch(&unit_task(0, "16777216/5")));
    assert!(!unit_joins_regen_batch(&unit_task(1, "16777216/5")));
    assert!(!unit_joins_regen_batch(&unit_task(0, "not-a-refno")));
}

#[test]
fn forced_regen_overrides_both_hints_and_deletion_wins_across_all_sources() {
    use crate::model::cross_db_handoff::FoldedRoots;
    use crate::model_domain::rigid_motion::TransformUnit;
    use crate::runtime_exec::manual_update::UnitPublishHint;
    use aios_increment::RegenRoot;

    let root = "16777216/5";
    let plain = unit_task(0, root);
    let hinted = UnitTask {
        transform: Some(TransformUnit {
            root_refno: root.into(), noun: "BRAN".into(), source_start_sesno: 41, anchors: vec![],
        }),
        unit_publish: Some(UnitPublishHint { source_start_sesno: 41, no_model_only: true }),
        old_owner: Some("16777216/1".into()),
        ..plain.clone()
    };
    let peer = UnitTask { dbnum: 8192, ..hinted.clone() };
    let explicit = RegenRoot { refno: root.into(), noun: "BRAN".into() };
    let delete = ModelWorkItem {
        dbnum: plain.dbnum, db_type: "DESI".into(), source_end_sesno: 42,
        action: ModelWorkAction::DeleteCleanup, target_refno: root.into(), noun: "BRAN".into(),
    };
    for origin in ["ordinary", "explicit", "cascade", "handoff"] {
        let mut job = test_window(plain.dbnum);
        job.end_sesno = 42;
        let mut cascade = Vec::new();
        let mut handoff = FoldedRoots::default();
        match origin {
            "explicit" => job.regen_roots.push(explicit.clone()),
            "cascade" => cascade.push(plain.clone()),
            "handoff" => handoff.roots.push(explicit.clone()),
            _ => {}
        }
        for reversed in [false, true] {
            let mut units = vec![hinted.clone(), hinted.clone(), peer.clone()];
            if reversed { units.reverse(); }
            let run = |actions: &[ModelWorkItem]| task_worklist(
                &job, 42, units.clone(), cascade.clone(), actions, Some(handoff.clone()), &mut vec![],
            );
            let work = run(&[]);
            assert_eq!(work.len(), 2);
            assert_eq!(work[0].old_owner, hinted.old_owner);
            assert_eq!(work[0].transform.is_some(), origin == "ordinary", "{origin}");
            assert_eq!(work[0].unit_publish.is_some(), origin == "ordinary", "{origin}");
            assert_eq!(work[1], peer);
            let mut conflicting = vec![plain.clone(), hinted.clone()];
            if reversed { conflicting.reverse(); }
            let merged = task_worklist(&job, 42, conflicting, vec![], &[], None, &mut vec![]);
            assert_eq!(merged.len(), 1);
            assert!(merged[0].transform.is_none() && merged[0].unit_publish.is_none());
            assert_eq!(merged[0].old_owner, hinted.old_owner);
            assert_eq!(run(std::slice::from_ref(&delete)), vec![peer.clone()], "{origin}");
        }
    }
}

fn test_window(dbnum: u32) -> FrozenBatch {
    FrozenBatch {
        task_id: "test-window".into(), project: "P".into(), dbnum, db_type: "DESI".into(),
        phase: DataPhase::Design, epoch_id: 0, intent: BatchIntent::ApplyWindow,
        model_start_sesno: None, path: "test-desi".into(), file_name: "test-desi".into(),
        start_sesno: 42, end_sesno: 43, previous_observed_sesno: 41, frozen_source_token: None,
        reinit_cause: None, regen_roots: vec![], catalogue_stamps: Default::default(),
    }
}

#[tokio::test(start_paused = true)]
async fn pressure_interruption_retries_dispatch_before_idle_or_phase_rescan() {
    let blocked = runner::DrainReport { ran: 1, pressure_blocked: true };
    let empty = runner::DrainReport::default();
    let wake = tokio::sync::Notify::new();
    let start = tokio::time::Instant::now();
    // 已经恢复，无需等待下一次压力变化，直接重试派发。
    assert!(blocked.retry_before_maintenance(true, wake.notified()).await);
    assert!(!empty.retry_before_maintenance(true, wake.notified()).await);
    assert_eq!(start.elapsed(), Duration::ZERO);

    // 即便派发时没遇到高压，在维护前升压也必须拦住两种重扫。
    let mut wait = Box::pin(empty.retry_before_maintenance(false, wake.notified()));
    assert!(futures::poll!(&mut wait).is_pending());
    wake.notify_one();
    assert!(wait.await);
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert!(blocked.retry_before_maintenance(false, wake.notified()).await);
    assert_eq!(start.elapsed(), IDLE_WAKE);
}

#[test]
fn split_windows_consume_reinit_once_and_force_explicit_roots_at_the_frozen_end() {
    use aios_increment::{RegenRoot, ReinitCause};
    use aios_increment::discovery::{ReinitWipeDecision, reinit_wipe_decision};

    let host = IncrementHost::new(
        ControlPlaneConfig { startup_autorun: true, ..Default::default() },
        crate::sul_db_link::LinkHandle::always_open_for_tests(),
        Box::leak(Box::new(TaskRegistry::default())),
    );
    let mut first = window_remainder_batch(&test_window(8191), 0, 46);
    first.intent = BatchIntent::Reinitialize;
    first.reinit_requested = true;
    first.model_start_sesno = Some(40);
    first.regen_roots = vec![RegenRoot { refno: "16777216/5".into(), noun: "BRAN".into() }];
    first.catalogue_stamps.insert(7000, 12);
    let _ = host.enqueue(&first, false);
    let mut job = host.freeze_next().unwrap();
    assert_eq!(job.reinit_cause, Some(ReinitCause::Manual));
    for end in [42, 44] {
        let ordinary = unit_task(0, "16777216/3");
        let units = task_worklist(&job, end, vec![ordinary.clone()], vec![], &[], None, &mut vec![]);
        assert_eq!(units, [ordinary]);
        let id = requeue_window_remainder(&host, &job, end, 46).unwrap();
        host.finish(job.dbnum);
        job = host.freeze_next().unwrap();
        assert_eq!(job.task_id, id);
        assert_eq!(job.intent, BatchIntent::ApplyWindow);
        assert_eq!(job.reinit_cause, None);
        assert_eq!(reinit_wipe_decision(job.reinit_cause, None, false), ReinitWipeDecision::Proceed);
        assert_eq!((job.start_sesno, job.end_sesno), (end + 1, 46));
        assert_eq!(job.model_start_sesno, Some(40));
        assert_eq!(job.catalogue_stamps, first.catalogue_stamps);
        assert_eq!(job.regen_roots, first.regen_roots);
    }
    let work = task_worklist(&job, 46, vec![], vec![], &[], None, &mut vec![]);
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].root_refno, "16777216/5");
    assert_eq!(work[0].source_end_sesno, 46);
    assert_eq!(task_catalogue_stamps(&job, ModelPhase::Executed, &[], &Default::default()), None);
    let generated = unit(&work[0].root_refno, UnitGenStatus::Generated);
    assert_eq!(task_catalogue_stamps(&job, ModelPhase::Executed, &[generated], &Default::default()), Some(first.catalogue_stamps));
    host.finish(job.dbnum);
}

#[test]
fn continuation_does_not_cancel_a_new_manual_reinit() {
    let host = IncrementHost::new(
        ControlPlaneConfig { startup_autorun: true, ..Default::default() },
        crate::sul_db_link::LinkHandle::always_open_for_tests(),
        Box::leak(Box::new(TaskRegistry::default())),
    );
    let mut first = window_remainder_batch(&test_window(8191), 41, 45);
    let _ = host.enqueue(&first, false);
    let running = host.freeze_next().unwrap();
    first.intent = BatchIntent::Reinitialize;
    first.reinit_requested = true;
    let requested = host.enqueue(&first, false).info.task_id;
    assert_eq!(requeue_window_remainder(&host, &running, 42, 45), Some(requested.clone()));
    host.finish(running.dbnum);
    let next = host.freeze_next().unwrap();
    assert_eq!(next.task_id, requested);
    assert_eq!(next.intent, BatchIntent::Reinitialize);
    assert_eq!(next.reinit_cause, Some(aios_increment::ReinitCause::Manual));
    host.finish(next.dbnum);
}

#[test]
fn republish_errors_settle_only_from_final_regeneration_results() {
    use crate::model_domain::rigid_motion::TransformUnit;
    use crate::runtime_exec::manual_update::UnitPublishHint;
    for operation in ["刚体前移", "单元级发布"] {
        let roots = vec!["16777216/3".to_string(), "16777216/5".to_string()];
        let mut warnings = vec![];
        let mut failures = republish_failures(
            8191, operation, roots.clone(), Err(anyhow::anyhow!("injected")), &mut warnings,
        );
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(operation));
        let mut reasons = std::collections::HashMap::new();
        let mut receipts = vec![];
        for root in &roots {
            let task = UnitTask {
                transform: Some(TransformUnit {
                    root_refno: root.clone(), noun: "BRAN".into(), source_start_sesno: 41, anchors: vec![],
                }),
                unit_publish: Some(UnitPublishHint { source_start_sesno: 41, no_model_only: true }),
                ..unit_task(0, root)
            };
            let retry = retry_by_regeneration(task, failures.remove(root).unwrap(), &mut reasons);
            assert!(retry.transform.is_none() && retry.unit_publish.is_none());
            assert!(reasons[root].contains("injected"));
            assert!(worklist_failed(roots.len(), &receipts));
            receipts.push(unit(root, UnitGenStatus::Generated));
        }
        assert!(!worklist_failed(roots.len(), &receipts));
        assert!(batch_round_complete(Some(42), 42, ManualUpdateStatus::Success, &receipts));
        receipts[1].status = UnitGenStatus::Failed;
        assert!(worklist_failed(roots.len(), &receipts));
        assert!(!batch_round_complete(Some(42), 42, ManualUpdateStatus::Success, &receipts));
        let partial = [(roots[0].clone(), "first failed".into())].into_iter().collect();
        let failures = republish_failures(8191, operation, roots, Ok(partial), &mut warnings);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures["16777216/3"], "first failed");
    }
}

#[test]
fn a_frozen_file_must_still_belong_to_the_queued_database() {
    let job = test_window(8000);
    assert!(check_frozen_identity(&job, 8000, "desi").is_ok());
    assert!(check_frozen_identity(&job, 8001, "DESI").is_err());
    assert!(check_frozen_identity(&job, 8000, "CATA").is_err());
}

#[test]
fn merged_rebuild_waits_for_final_data_and_includes_untouched_roots() {
    use aios_increment::RegenRoot;
    let mut job = test_window(7997);
    let mut data = batch(BatchStatus::Applied, "");
    data.end_sesno = 43;
    data.model_base_sesno = Some(0);
    let replay = |job: &FrozenBatch, batch: Option<&DataBatchResult>, target| {
        model_replay_after_window(job, batch, batch.is_none(), false, true, target)
    };
    assert_eq!(replay(&job, Some(&data), 43), None, "水位 0 不等于整库请求");
    assert_eq!(replay(&job, None, 43), None);
    job.model_start_sesno = Some(41);
    data.model_base_sesno = Some(41);
    assert_eq!(replay(&job, Some(&data), 43), None);
    assert_eq!(replay(&job, None, 43), Some(41), "数据已追平仍要补模型");
    job.model_start_sesno = Some(0);
    assert_eq!(replay(&job, None, 43), Some(0));
    assert_eq!(replay(&job, Some(&data), 43), Some(0));
    assert_eq!(replay(&job, Some(&data), 44), None, "预算截断");
    for status in [BatchStatus::Skipped, BatchStatus::Failed] {
        data.status = status;
        assert_eq!(replay(&job, Some(&data), 43), None);
    }
    let item = |action, root: &str| ModelWorkItem {
        dbnum: 7997, db_type: "DESI".into(), source_end_sesno: 43, action,
        target_refno: root.into(), noun: "EQUI".into(),
    };
    let a = "24381/10";
    let b = "24381/20";
    let gone = "24381/30";
    let deleted = item(ModelWorkAction::DeleteCleanup, gone);
    let post = item(ModelWorkAction::PostRegenAabb, a);
    let (roots, side) = model_replay_work(
        vec![item(ModelWorkAction::RegenRoot, a), item(ModelWorkAction::RegenRoot, b), deleted.clone()],
        vec![
            item(ModelWorkAction::Transform, a), item(ModelWorkAction::Transform, gone),
            item(ModelWorkAction::DeleteCleanup, b), deleted.clone(), post.clone(),
        ],
    );
    assert_eq!(side, [deleted, post]);
    job.regen_roots.push(RegenRoot { refno: gone.into(), noun: "EQUI".into() });
    let units = task_worklist(&job, 43, roots.iter().map(unit_task_from_regen_item).collect(),
        vec![], &side, None, &mut vec![]);
    assert_eq!(units.iter().map(|u| u.root_refno.as_str()).collect::<Vec<_>>(), [a, b]);
}

/// 普通合并保留更丰富的提示，输出按 `(dbnum, root)` 升序。
#[test]
fn the_worklist_merges_units_by_root_and_keeps_the_richest_state() {
    let planner = UnitTask { source_end_sesno: 40,..unit_task(0, "16777216/5") };
    let fresh = UnitTask {
        old_owner: Some("16777216/1".into()),
        new_owner: Some("16777216/2".into()),
        ..unit_task(0, "16777216/5")
    };
    let other = unit_task(0, "16777216/3");
    let merged = merge_unit_worklist(vec![planner, other, fresh]);
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[0].root_refno, "16777216/3");
    assert_eq!(merged[1].root_refno, "16777216/5");
    assert_eq!(merged[1].source_end_sesno, 42, "同根取最新的目标会话");
    assert_eq!(merged[1].new_owner.as_deref(), Some("16777216/2"), "本窗解出来的属主补进规划器那条空白");
}

/// `steady_state_batches_default_to_kv_mem_staging`）：执行入口只剩收口预检、
#[test]
fn steady_state_batches_take_the_direct_path() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let executor = pin_slice(&source, "async fn execute_frozen_batch(", "\npub(crate) fn window_remainder_batch(");
    assert!(!executor.contains("job.start_sesno > 1"), "执行入口不得再按 start_sesno 分叉出第二条路径: {executor}");
    assert!(
        executor.contains("\"route\": \"direct\""),
        "冻结点路由追踪只剩 direct 一个值: {executor}"
    );
    let preflight = executor.find("desi_finalize_preflight_on(env.db)").expect("DESI 收口预检仍在执行入口");
    let body = executor
        .find("execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings,").expect("执行体调用");
    assert!(preflight < body, "预检必须先于执行体: {executor}");
}

/// 此前完成行只有 dbnum / task / 状态，全程只报耗时毫秒：在 E3D 里 SAVEWORK
#[test]
fn the_finished_line_carries_window_and_wall_clock() {
    use chrono::TimeZone;
    let finished = chrono::Utc.with_ymd_and_hms(2026, 8, 5, 17, 1, 48).unwrap();
    assert_eq!(
        render_batch_finished_line(
            7997,
            "db-20260805-170148-000003",
            "succeeded",
            (73, 73),
            Some("2026-08-05T17:01:45+08:00"),
            (7, 2, 1),
            2130,
            finished,
        ),
        "[增量] 执行完毕 task=db-20260805-170148-000003 dbnum=7997 状态=succeeded \
         保存时间=2026-08-05T17:01:45+08:00 会话区间=73..=73 新增=7 修改=2 删除=1 \
         合计=10 总耗时=2130ms 完成时间=2026-08-05 17:01:48"
    );
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn run_one_batch(", "pub(crate) use crate::e3d_direct::primitives::{ExplicitFlag");
    assert!(body.contains("render_batch_finished_line("), "完成行必须经 render_batch_finished_line 渲染: {body}");
}

#[test]
fn the_steps_line_lists_every_step_in_order() {
    let step = |name: &str, ms: u64, ok: bool| crate::store_ops::task_registry::TaskStep {
        name: name.to_string(),
        at: "2026-10-25T15:31:09+08:00".to_string(),
        ms,
        ok,
    };
    assert_eq!(
        render_batch_steps_line(
            8191,
            "db-20261025-153109-000003",
            &[step("data_parse", 27, true), step("room_reference", 9800, true), step("task_end", 14, false),],
            0
        ),
        "[增量] 分步耗时 task=db-20261025-153109-000003 dbnum=8191 data_parse=27ms room_reference=9800ms task_end=14ms(未走完)"
    );
    assert_eq!(
        render_batch_steps_line(8191, "t", &[step("commit", 5, true)], 2),
        "[增量] 分步耗时 task=t dbnum=8191 前2步被挤掉 commit=5ms"
    );
    assert_eq!(render_batch_steps_line(8191, "t", &[], 0), "[增量] 分步耗时 task=t dbnum=8191 无阶段记录");
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn run_one_batch(", "pub(crate) use crate::e3d_direct::primitives::{ExplicitFlag");
    let finished = body.find("render_batch_finished_line(").expect("完成行");
    let steps = body.find("render_batch_steps_line(").expect("分步账行");
    assert!(finished < steps, "分步账必须紧跟在完成行之后");
}

/// 回退到「见本批回执」就等于要求现场能打 HTTP——2026-08-27 的 SYST 8191
#[test]
fn a_failed_batch_says_why_on_the_console() {
    // 是那个出口自己的原话（这条取 `collect_net_window` 的冻结会话校验）。8191
    let failed = batch(
        BatchStatus::Failed,
        "读取增量数据失败: dabacon 窗口在 冻结会话校验 阶段不完整: \
         窗口终点 37 与快照冻结会话 36 不一致",
    );
    let lines = render_failure_reason_lines(
        8191,
        "db-20260827-114844-000000",
        Some(&failed),
        &[],
        &[],
    );
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("来源=result.batch.message") && lines[0].contains("冻结会话校验"), "{:?}", lines[0]);
    let fallback = render_failure_reason_lines(8191, "t", None, &[], &["冻结批次重扫失败: 文件身份与冻结 token 不一致".to_string()]);
    assert!(fallback[0].contains("warnings.last()"), "{:?}", fallback[0]);
    assert!(fallback[0].contains("文件身份"), "{:?}", fallback[0]);
    let empty = render_failure_reason_lines(8191, "t", None, &[], &[]);
    assert_eq!(empty.len(), 1);
    assert!(empty[0].contains("引擎缺陷"), "{:?}", empty[0]);
}

#[test]
fn failed_roots_are_summarised_by_root_and_error() {
    let failed = |root: &str, noun: &str, message: Option<&str>| ModelUnitResult {
        noun: noun.into(),
        message: message.map(str::to_string),
        ..unit(root, UnitGenStatus::Failed)
    };
    assert_eq!(failed_roots_summary(&[]), None);
    assert_eq!(failed_roots_summary(&[unit("24384/1", UnitGenStatus::Generated)]), None, "都生成成了：没有摘要");
    let one = [
        unit("24384/1", UnitGenStatus::Generated),
        failed("24384/7", "EQUI", Some("manifold boolean failed")),
        unit("24384/9", UnitGenStatus::Generated),
    ];
    assert_eq!(failed_roots_summary(&one).as_deref(), Some("1 根没生成成：24384/7（EQUI）：manifold boolean failed"));
    let many = [
        failed("24384/7", "EQUI", Some("房间计算器冻不出")),
        failed("24384/8", "BRAN", Some("房间计算器冻不出")),
        failed("24384/9", "BRAN", Some("write-behind exhausted")),
        failed("24384/10", "PANE", Some("房间计算器冻不出")),
        failed("24384/11", "PANE", Some("房间计算器冻不出")),
    ];
    assert_eq!(
        failed_roots_summary(&many).as_deref(),
        Some(
            "5 根没生成成：24384/7（EQUI）：房间计算器冻不出；24384/8（BRAN）：同上；\
             24384/9（BRAN）：write-behind exhausted；另有 2 根"
        )
    );
    assert!(!failed_roots_summary(&many[..3]).unwrap().contains("另有"), "正好三根时不该冒出「另有 0 根」");
    let long = "e".repeat(FAILED_ROOT_ERROR_CHARS + 50);
    let odd = [
        failed("24384/7", "", Some(long.as_str())),
        failed("24384/8", "BRAN", Some("第一行\n  第二行")),
        failed("24384/9", "BRAN", None),
    ];
    let summary = failed_roots_summary(&odd).unwrap();
    assert!(summary.contains(&format!("24384/7：{}…；", "e".repeat(FAILED_ROOT_ERROR_CHARS))), "{summary}");
    assert!(summary.contains("24384/8（BRAN）：第一行 第二行；"), "{summary}");
    assert!(summary.ends_with("24384/9（BRAN）：没有留下错误信息"), "{summary}");
    assert!(!summary.contains('\n'), "{summary}");
}

/// 「引擎缺陷」那一句只留给真的什么都没有的时候。落盘记录与控制台念同一句（同一个函数）。
#[test]
fn a_model_only_failure_names_the_failed_roots_instead_of_blaming_the_engine() {
    // 告警是空的——此前这一行是「来源=无 … 引擎缺陷」。
    let units = [
        unit("24384/1", UnitGenStatus::Generated),
        ModelUnitResult { message: Some("AIOS_TEST_FAIL_ROOTS".into()),..unit("24384/7", UnitGenStatus::Failed) },
    ];
    let lines = render_failure_reason_lines(7997, "t", None, &units, &[]);
    assert_eq!(
        lines,
        vec![
            "[增量] 失败原因 task=t dbnum=7997 来源=result.units（没生成成的根） \
             1 根没生成成：24384/7（EQUI）：AIOS_TEST_FAIL_ROOTS"
                .to_string()
        ]
    );

    // 其中最后一条——把一条管段标注说成了失败原因。有失败的根时它不抢这一句，照旧列在伴随告警里。
    let noted = ["dbnum=7997: 未产管=1（misaligned=1：24384/22593#0）".to_string()];
    let lines = render_failure_reason_lines(7997, "t", None, &units, &noted);
    assert!(lines[0].contains("来源=result.units") && lines[0].contains("24384/7（EQUI）"), "{lines:?}");
    assert!(lines[1].contains("伴随告警") && lines[1].contains("未产管=1"), "{lines:?}");
    let failed = batch(BatchStatus::Failed, "读取增量数据失败: boom");
    let (reason, from) = failure_reason(Some(&failed), &units, &noted);
    assert_eq!((reason.as_str(), from), ("读取增量数据失败: boom", "result.batch.message"));
    let (reason, from) = failure_reason(None, &units[..1], &noted);
    assert!(from.starts_with("warnings.last()") && reason.contains("未产管=1"), "{reason} / {from}");
    let (reason, from) = failure_reason(None, &units, &[]);
    assert_eq!((reason.as_str(), from), ("1 根没生成成：24384/7（EQUI）：AIOS_TEST_FAIL_ROOTS", REASON_FROM_UNITS));
}

/// 2026-12-11 现场（dbnum=30511）：属性面落了 353595 个元素，回执写着「整库模型 25 根已直写（失败 2）」，
/// 而失败账与面板只剩这一个数字——回执是计数，是哪两根、各报什么错只在单元清单里。
#[test]
fn an_applied_receipt_names_the_roots_that_failed_behind_it() {
    let receipt =
        "首次按需初始化完成：解析 353595 个元素、整库模型 25 根已直写（失败 2），水位与写入标记一笔收口";
    let applied = batch(BatchStatus::Applied, receipt);
    let units = [
        ModelUnitResult {
            message: Some("manifold boolean failed".into()),
            ..unit("24384/7", UnitGenStatus::Failed)
        },
        ModelUnitResult {
            noun: "STRU".into(),
            message: Some(
                "root 24384/9 renders to 9000000 bytes, over the 8388608 byte transaction cap".into(),
            ),
            ..unit("24384/9", UnitGenStatus::Failed)
        },
        unit("24384/1", UnitGenStatus::Generated),
    ];
    let (reason, from) = failure_reason(Some(&applied), &units, &[]);
    assert_eq!(from, REASON_FROM_UNITS);
    assert!(reason.starts_with("2 根没生成成："), "{reason}");
    assert!(reason.contains("24384/7（EQUI）：manifold boolean failed"), "{reason}");
    assert!(reason.contains("24384/9（STRU）：root 24384/9 renders to 9000000 bytes"), "{reason}");
    assert!(reason.ends_with(&format!("（{receipt}）")), "回执拼在后面，窗口与水位口径不能丢: {reason}");

    // 已应用却没有失败的根：回执本来就是这一句。
    assert_eq!(
        failure_reason(Some(&applied), &units[2..], &[]),
        (receipt.to_string(), "result.batch.message")
    );
    // 批次真败了照旧以那句原话为准——这次只让「已应用的回执」不再抢话。
    let failed = batch(BatchStatus::Failed, "读取增量数据失败: boom");
    assert_eq!(
        failure_reason(Some(&failed), &units, &[]),
        ("读取增量数据失败: boom".to_string(), "result.batch.message")
    );
}
/// GitHub #154：整库重排连败到上限停下时，失败账上的那句话（`/health.batch_failures.<dbnum>.reason`、
/// 「数据批次未完整收口」。没到上限的那几次，次数账（`/health.whole_library_retries`）的那一句同样点名。
#[tokio::test]
async fn the_whole_library_stop_says_which_root_failed_and_why() {
    use crate::runtime_exec::increment_host::BatchIntent::{ApplyWindow, ModelOnly};
    use crate::runtime_exec::increment_host::{DataPhase, IncrementHost};
    let increment = IncrementHost::for_tests();
    let dbnum = 996_311;
    increment.reset_batch_failure(dbnum);
    let key = dbnum.to_string();
    let units = [
        unit("24384/1", UnitGenStatus::Generated),
        ModelUnitResult {
            dbnum,
            noun: "BRAN".into(),
            message: Some("db 7004 会话 3 的索引里没有 15196/40431".into()),
            ..unit("24384/7", UnitGenStatus::Failed)
        },
    ];
    let sentence = ledger_failure_sentence(dbnum, ModelOnly, &units, &[]);
    assert_eq!(sentence, "1 根没生成成：24384/7（BRAN）：db 7004 会话 3 的索引里没有 15196/40431");
    for failed_runs in 1..=2 {
        let run = increment.note_whole_library_failure_with_limit(dbnum, 1139, &sentence, 3);
        assert!(run.failed_runs == failed_runs && !run.capped());
    }
    let retries = increment.whole_library_retry_snapshot().expect("次数账");
    assert_eq!(retries[key.as_str()]["reason"], sentence.as_str(), "还在自动重试的那几次也点名");
    let run = increment.note_whole_library_failure_with_limit(dbnum, 1139, &sentence, 3);
    let (booking, cause) = capped_booking(DataFailureBooking::Untouched, ModelOnly, Some(&run));
    assert_eq!((booking, cause), (DataFailureBooking::Record, ParkCause::WholeLibraryRetryLimit));
    let message = whole_library_cap_message(dbnum, run, &sentence);
    increment.record_batch_failure(dbnum, 1139, &message, cause, DataPhase::Design);
    let health = increment.batch_failure_snapshot().expect("停着");
    let reason = health[key.as_str()]["reason"].as_str().expect("reason");
    assert!(reason.contains("最近一次：1 根没生成成：24384/7（BRAN）：db 7004 会话 3 的索引里没有 15196/40431。解除："), "停下来的那句话要带出哪个根、什么错: {reason}");
    assert!(!reason.contains("数据批次未完整收口"), "{reason}");
    increment.reset_batch_failure(dbnum);
    let noted = ["读取增量数据失败: boom".to_string()];
    let noted_final = ["读取批次终态的双水位判决失败（不影响已提交数据）: timeout".to_string()];
    assert_eq!(ledger_failure_sentence(dbnum, ModelOnly, &units, &noted_final), sentence);
    let planning = ["模型恢复规划失败: boom".to_string()];
    assert_eq!(ledger_failure_sentence(dbnum, ModelOnly, &units[..1], &planning), "模型恢复规划失败: boom");
    assert_eq!(ledger_failure_sentence(dbnum, ModelOnly, &[], &[]), format!("dbnum={dbnum} 数据批次未完整收口"));
    // 带数据窗口的任务记进失败账是因为数据窗口没收口：不看单元清单，口径与此前逐字相同。
    assert_eq!(ledger_failure_sentence(dbnum, ApplyWindow, &units, &noted), "读取增量数据失败: boom");
    assert_eq!(ledger_failure_sentence(dbnum, ApplyWindow, &units, &[]), format!("dbnum={dbnum} 数据批次未完整收口"));
}

/// 上面三条只有接在 `run_one_batch` 的收口上才算数：失败账的那句话、控制台的原因行、落盘记录，三处都把
#[test]
fn run_one_batch_hands_the_unit_list_to_all_three_failure_sentences() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn run_one_batch(", "pub(crate) use crate::e3d_direct::primitives::{ExplicitFlag");
    assert!(
        body.contains("ledger_failure_sentence(job.dbnum, job.intent, &result.units, &result.warnings);"),
        "失败账上那句话先看单元清单: {body}"
    );
    let console = pin_slice(&body, "for line in render_failure_reason_lines(", ") {");
    assert!(console.contains("&result.units,"), "{console}");
    assert!(body.contains("failure_reason(batch, &result.units, &result.warnings);"), "落盘记录与控制台念同一句: {body}");
}

/// 告警截断：净窗口口径标注一条上百字，整串打出来会把上方的阶段行冲掉，
#[test]
fn accompanying_warnings_are_truncated_but_still_report_the_rest() {
    let warnings = (0..5).map(|i| format!("w{i}")).collect::<Vec<_>>();
    let boom = batch(BatchStatus::Failed, "boom");
    let lines = render_failure_reason_lines(8191, "t", Some(&boom), &[], &warnings);
    assert_eq!(lines.len(), 1 + 3 + 1, "原因 1 行 + 前 3 条 + 剩余提示");
    assert!(lines.last().unwrap().contains("另有 2 条"), "{lines:?}");
    assert!(lines.last().unwrap().contains("/api/v1/tasks/t"), "截断了就得指出去哪儿取全: {lines:?}");
    let exact = render_failure_reason_lines(8191, "t", Some(&boom), &[], &warnings[..3]);
    assert_eq!(exact.len(), 4, "正好三条时不该冒出「另有 0 条」");
}

/// 这条同时钉死那句旧文案——「失败原因见本批回执」与「原因就在下一行」不能
#[test]
fn the_finished_line_is_followed_by_the_reason_and_only_for_failures() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn run_one_batch(", "pub(crate) use crate::e3d_direct::primitives::{ExplicitFlag");
    let finished = body.find("render_batch_finished_line(").expect("完成行必须在");
    let reason = body.find("render_failure_reason_lines(").expect("原因行必须在");
    assert!(finished < reason, "原因行要紧跟完成行之后: {body}");
    assert!(body.contains("matches!(state, TaskState::Failed | TaskState::Partial)"), "成功批次不得追加原因行: {body}");
    let unsettled = source.split_once("数据批次未收口").expect("未收口分支必须在").1.split_once(");").expect("println 有结尾").0;
    assert!(unsettled.contains("原因见下方") && !unsettled.contains("见本批回执"), "未收口那一行得指向下方的原因行: {unsettled}");
}

#[test]
fn long_root_lists_are_truncated_but_still_report_the_total() {
    let roots = (0..10).map(|i| format!("=1/{i}")).collect::<Vec<_>>();
    assert_eq!(render_roots(&roots[..2]), "=1/0, =1/1");
    assert_eq!(render_roots(&roots[..8]), "=1/0, =1/1, =1/2, =1/3, =1/4, =1/5, =1/6, =1/7", "正好一屏时不该冒出「另有 0 个」");
    assert!(render_roots(&roots).ends_with("…另有 2 个"));
}

/// 只写「panicked」，等于让排查的人回头去 stderr 里大海捞针。
#[test]
fn panic_payloads_become_a_readable_sentence() {
    assert_eq!(panic_message(&"边界越界"), "边界越界");
    assert_eq!(panic_message(&String::from("dbnum=7997 解析失败")), "dbnum=7997 解析失败");
    assert!(!panic_message(&42u8).is_empty());
}

/// `startup_autorun=false` 下「还没人动过这个项目」。只判 `paused` 的话，
#[test]
fn the_idle_round_needs_both_the_pause_and_the_arming_gate() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn run_batch_worker(")
        .expect("run_batch_worker 必须存在")
        .1
        .split_once("/// 跑一个可能 panic 的阶段")
        .expect("worker 主循环之后是 isolate_panic").0;
    assert!(body.contains("!increment.is_paused() && increment.is_auto_work_armed()"), "空闲轮的门必须同时判暂停与上弦: {body}");
    assert!(body.contains("&& !parked"), "同一句 panic 连撞到上限必须停跑空闲轮: {body}");
    assert!(body.contains("increment.clear_idle_panic_streak()"), "停跑必须带复活路径，否则一次确定性 panic 就是永久停摆: {body}");
}

/// 放行的 Meta 行跑完（暂停中的首载 ADR-107、人工重新初始化 ADR-108、启动必做 ADR-110），初始化停在「等重扫」。
/// 空闲轮这一圈不跑时——队列暂停着、进程没上弦（`startup_autorun = false`）、空闲轮连撞 panic 停跑，三种都算
#[test]
fn the_phase_rescan_still_runs_when_the_idle_round_does_not() {
    use LapAfterDrain::{IdleRound, PhaseRescan, Rest};
    for node_rows_wait in [false, true] {
        for rescan_requested in [false, true] {
            assert_eq!(
                lap_after_drain(true, node_rows_wait, rescan_requested),
                IdleRound,
                "空闲轮在跑时不重复做重扫（{node_rows_wait} / {rescan_requested}）"
            );
        }
    }
    assert_eq!(lap_after_drain(false, false, true), PhaseRescan);
    for (what, paused, armed, parked) in [
        ("队列暂停着", true, true, false),
        ("进程没上弦（startup_autorun = false）", false, false, false),
        ("空闲轮连撞 panic 停跑", false, true, true),
        ("三样都占", true, false, true),
    ] {
        let idle_round_open = !paused && armed && !parked;
        assert_eq!(lap_after_drain(idle_round_open, false, true), PhaseRescan, "{what}：协调器要重扫时照做");
        assert_eq!(lap_after_drain(idle_round_open, false, false), Rest, "{what}：协调器没要重扫就不做");
    }
    assert_eq!(lap_after_drain(!false && true && !false, false, true), IdleRound, "三道门都开着：跑空闲轮，重扫是它自己的第一步");
    assert_eq!(lap_after_drain(false, true, false), PhaseRescan);
    assert_eq!(lap_after_drain(false, true, true), PhaseRescan);
    assert_eq!(lap_after_drain(false, false, false), Rest);
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let main_loop = source
        .split_once("async fn run_batch_worker(")
        .expect("run_batch_worker 必须存在")
        .1
        .split_once("/// 队列排空之后，worker 这一圈做什么")
        .expect("worker 主循环之后是 LapAfterDrain").0;
    let call = main_loop.split_once("lap_after_drain(").expect("主循环用这个判定").1.split_once(");").expect("调用收口").0;
    assert!(
        call.contains("idle_round_open")
            && call.contains("increment.node_rows_wait_under_pause()")
            && call.contains(".rescan_requested()"),
        "三个条件都要交进去: {call}"
    );
    assert!(
        main_loop.contains("!increment.is_paused() && increment.is_auto_work_armed() && !parked"),
        "空闲轮开没开 = 没暂停、已上弦、没停跑: {main_loop}"
    );
    assert_absent_all(main_loop, &["take_rescan_requested", "increment.is_paused()\n            &&"]);
    assert_eq!(main_loop.matches("isolate_panic(rescan_for_phase_or_scope(&mgr))").count(), 1, "空闲轮之外的换阶段重扫只写一处");
}

#[test]
fn node_rows_keep_moving_under_pause() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let main_loop = source
        .split_once("async fn run_batch_worker(")
        .expect("run_batch_worker 必须存在")
        .1
        .split_once("/// 跑一个可能 panic 的阶段")
        .expect("worker 主循环之后是 isolate_panic").0;
    assert!(
        main_loop.contains("increment.node_rows_wait_under_pause()")
            && main_loop.contains("isolate_panic(rescan_for_phase_or_scope(&mgr))"),
        "暂停且有带标记的行在等时也要做阶段重扫: {main_loop}"
    );
    assert_eq!(lap_after_drain(false, true, false), LapAfterDrain::PhaseRescan, "暂停且有带标记的行在等：做换阶段重扫");
    let idle = source
        .split_once("async fn idle_round(")
        .expect("idle round")
        .1
        .split_once("/// 一个空闲轮消化完这一页之后的处置")
        .expect("idle round boundary").0;
    assert!(idle.contains("rescan_for_phase_or_scope(mgr).await;"), "空闲轮第一步");
    assert!(!idle.contains("take_rescan_requested"), "重扫只在共用函数里写一份: {idle}");
    let requeue = pin_slice(&source, "fn requeue_window_remainder(", "\npub(crate) fn failed_window_result(");
    let enqueue = requeue.find(".enqueue_remainder(&job.task_id, &found)").expect("余量入队");
    let inherit = requeue.find("inherit_node_origin(job.dbnum)").expect("余量行继承标记");
    assert!(enqueue < inherit, "先排回余量，再把标记带给它");
}

/// 紧接着的 `wait_for_work(IDLE_WAKE)` 立刻返回。失败路径上照发的话，
#[test]
fn a_failed_idle_round_backs_off_instead_of_waking_itself() {
    assert!(!wakes_immediately(idle_outcome(true, false, false, 0)));
    assert!(!wakes_immediately(idle_outcome(true, false, true, 3)));
    assert!(!wakes_immediately(idle_outcome(false, true, true, 0)));
    assert!(!wakes_immediately(IdleOutcome::Settled));
    assert!(wakes_immediately(idle_outcome(false, false, true, 0)));
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn idle_round(")
        .expect("idle_round 必须存在")
        .1
        .split_once("/// 一个空闲轮消化完这一页之后的处置")
        .expect("idle_round 之后是 IdleOutcome 的定义").0;
    assert_eq!(body.matches(".wake()").count(), 1, "空闲轮只该有一处唤醒，且归 wakes_immediately 管: {body}");
    assert!(body.contains("if wakes_immediately(outcome) {"), "唤醒必须由 wakes_immediately 把门: {body}");
}

#[test]
fn failed_non_regen_work_blocks_the_batch_regen_worklist() {
    assert!(batch_regen_is_allowed(false));
    assert!(!batch_regen_is_allowed(true));
}

/// SAVEWORK 连带的 SYST 批次排在设计库窗口前头时，会替设计库付那次常驻房间模型重建（8023 实测 10.4 s）。
/// 三处都得过同一道 `room_half` 门；设计库与目录库照旧走。
#[tokio::test]
async fn meta_batches_skip_the_room_half() {
    for (deferred, db_type, expected) in [
        (false, "DESI", true),
        (false, "ISOD", true),
        (false, "CATA", true),
        (false, "SYST", false),
        (false, "DICT", false),
        (false, "COMM", false),
        (false, "MISC", false),
        (false, "GLB", false),
        (false, "GLOB", false),
        (false, "syst", false),
        (true, "DESI", false),
        (true, "CATA", false),
    ] {
        let mut calls = 0;
        let result = run_room_half(deferred, db_type, async {
            calls += 1;
        })
        .await;
        assert_eq!(
            calls,
            usize::from(expected),
            "{db_type} deferred={deferred}"
        );
        assert_eq!(result.is_some(), expected);
    }
}

#[test]
fn committed_dbnum_task_runs_model_phase_inline() {
    assert!(!model_phase_is_deferred(true, true));
    assert!(model_phase_is_deferred(false, true));
    assert!(model_phase_is_deferred(true, false));
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn execute_frozen_batch_body(", "fn batch_regen_is_allowed(");
    assert!(!body.contains("job.epoch_id > 0"));
    let production = source
        .split_once("#[cfg(test)]")
        .map_or(source, |(production, _)| production);
    assert!(!production.contains("initialization_defers_model_phase"));
}

/// issue #16 的护栏钉在源码结构上：DESI 收口预检必须挡在一切执行工作之前——
/// 写回滞留那一半随 kv-mem 暂存写回退役（ADR-056 P1）。
#[test]
fn issue16_preflight_and_stall_visibility_are_pinned() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn execute_frozen_batch(", "\npub(crate) fn window_remainder_batch(");
    let preflight_at = body.find("desi_finalize_preflight_on(").expect("DESI 批次执行前必须预检收口硬前置");
    let execute_at = body
        .find("execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings,").expect("执行体调用必须存在");
    assert!(preflight_at < execute_at, "预检必须先于执行体");
    let preflight_block = &body[preflight_at..execute_at];
    assert!(
        preflight_block.contains("eprintln!(\"{message}\")"),
        "预检失败必须打到控制台（log::error 在 enable_log=false 时会被丢弃）: {preflight_block}"
    );
}

#[tokio::test]
async fn a_panicking_stage_is_caught_instead_of_unwinding_out() {
    assert_eq!(isolate_panic(async { 7 }).await, Ok(7));
    let caught = isolate_panic(async { panic!("模型生成炸了") }).await;
    assert_eq!(caught, Err("模型生成炸了".to_string()));
    assert_eq!(isolate_panic(async { 8 }).await, Ok(8));
}

#[test]
fn the_same_idle_panic_parks_the_round_at_the_cap() {
    let cap = MAX_ATTEMPTS;
    let mut ledger = IdlePanicLedger::new();
    for round in 1..cap {
        assert_eq!(ledger.record("index 172 out of range", "t"), round);
        assert!(!ledger.parked(), "第 {round} 轮还不该停跑");
    }
    assert_eq!(ledger.record("index 172 out of range", "t"), cap);
    assert!(ledger.parked(), "连撞 {cap} 轮必须停跑空闲轮");
    assert_eq!(ledger.total, u64::from(cap));
}

#[test]
fn a_different_idle_panic_restarts_the_streak() {
    let mut ledger = IdlePanicLedger::new();
    for _ in 0..MAX_ATTEMPTS {
        ledger.record("index 172 out of range", "t1");
    }
    assert!(ledger.parked());
    assert_eq!(ledger.record("sending into a closed channel", "t2"), 1);
    assert!(!ledger.parked(), "新故障不该继承上一个的连撞计数");
    assert_eq!(ledger.first_at.as_deref(), Some("t2"), "首次时刻跟着新故障走");
}

#[test]
fn real_work_revives_a_parked_idle_round() {
    let mut ledger = IdlePanicLedger::new();
    for _ in 0..MAX_ATTEMPTS {
        ledger.record("index 172 out of range", "t");
    }
    assert!(ledger.parked());
    ledger.clear_streak();
    assert!(!ledger.parked(), "跑过真实批次后必须恢复空闲轮");
    assert_eq!(ledger.streak, 0);
    assert_eq!(ledger.total, u64::from(MAX_ATTEMPTS), "累计数是给人看的账，不能被复活抹掉");
    assert_eq!(ledger.last_at.as_deref(), Some("t"));
}

/// 行为由 `projection_removal_contract` 钉着；整条任务这里跑不起来，只钉「任务确实拿了这把锁、在写库之前」。
#[test]
fn the_task_takes_its_in_flight_lock_before_the_write_marker() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let (_, task) = source.split_once("async fn execute_frozen_batch(").expect("execute_frozen_batch");
    let lock = task.find("let _task_in_flight = lock_dbnum_task(job.dbnum).await;").expect("任务在飞锁");
    let marker = task.find("aios_increment::write_state::mark_writing_on(").expect("写入标记");
    assert!(lock < marker, "任务在飞锁要在写入标记之前拿");
}

/// GitHub #170：模型水位为 0、数据水位 > 0（含整库重排连败到上限停下之后）来了新会话时，
/// 由连续性闸保持 `model_sesno = 0`、不清成 `data_batch` 停跑，整库重排交回稳态补偿。
#[tokio::test]
async fn a_new_session_after_the_whole_library_retry_limit_plans_from_the_data_watermark_not_session_zero()
 {
    use crate::runtime_exec::increment_host::{BatchIntent, IncrementHost};
    use crate::model_domain::generation_root::resolve_delivery_unit_types;
    use crate::runtime_exec::increment_pipeline::model_plan_base_sesno;
    use crate::runtime_exec::startup_reconcile::{ startup_model_recovery_plan, steady_catch_up_plan, };
    use crate::runtime_exec::table_parity::{fresh_mem_db, init_schema_on};
    use aios_increment::task_end::{RoomGenerationStamp, TaskEnd, TaskModelOutcome};
use crate::runtime_exec::task_end::{commit_task_end_on};
    use crate::model::window_root_plan::{ PersistedRoot, WindowRootSources, plan_window_roots, };
    use DataFailureBooking::{Clear, Record, Untouched};
    use e3d_attlib::db1_hash;
    use e3d_io::db_element::{DbFilePin, DbSet};
    use e3d_io::record::descriptor::DescriptorValue;
    use e3d_io::record::template::TemplateProvider;
    use e3d_io::record::text::TextFormat;
    use e3d_io::refno::RefNo;
    use e3d_io::write::record::pack_offset;
    use e3d_io::write::{ElementWrite, RecordDraft, SessionRequest, write_element_session};

    const SOURCE_DB: u32 = 8000;
    const PAGE_WORDS: usize = 1024;
    const PAGE_BYTES: usize = PAGE_WORDS * 4;
    let source_ref = |n: u32| RefNo::new(SOURCE_DB | (1 << 13), n);
    let put = |page: &mut [u8], offset: usize, value: u32| {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let binaries = e3d_io::bundled_schema_root().join("e3d31/binaries");
    assert!(
        binaries.join("attlib.dat").is_file() && binaries.join("desvir.dat").is_file(),
        "缺少随仓 schema 二进制：{}",
        binaries.display()
    );
    let mut provider = TemplateProvider::open(binaries.join("desvir.dat"), Some(db1_hash("DESI"))).expect("DESI 模板");
    let seed_draft = |provider: &mut TemplateProvider,
                      n: u32,
                      noun: &str,
                      owner: RefNo,
                      pos: [f64; 3],
                      size: Option<[f64; 3]>| {
        let template = provider.template_for(db1_hash(noun)).unwrap().unwrap();
        let mut draft = RecordDraft::from_template(source_ref(n), owner, template).unwrap();
        for (name, value) in [
            ("POS", DescriptorValue::RealArray(pos.to_vec())),
            ("ORI", DescriptorValue::RealArray(vec![0.; 3])),
        ] {
            draft.set_attribute(template, db1_hash(name), &value, TextFormat::Detect).unwrap();
        }
        if let Some(size) = size {
            for (name, value) in ["XLEN", "YLEN", "ZLEN"].into_iter().zip(size) {
                draft.set_attribute(template, db1_hash(name), &DescriptorValue::Real(value), TextFormat::Detect).unwrap();
            }
        }
        draft
    };

    // 造一份会话链从 1 到 2 的真实 dabacon DESI 文件（没有会话 0）。
    let dir = tempfile::tempdir().expect("tempdir");
    let db_file = dir.path().join("ams8000_0001");
    let mut parent = seed_draft(&mut provider, 10, "EQUI", RefNo::new(0, 0), [100.; 3], None);
    parent.push_member(source_ref(11));
    let child = seed_draft(&mut provider, 11, "BOX", source_ref(10), [20., 0., 0.], Some([40., 20., 10.]));
    let mut drafts = vec![parent, child];
    for n in [20, 30, 40, 50, 60, 70] {
        drafts.push(seed_draft(
            &mut provider,
            n,
            "EQUI",
            RefNo::new(0, 0),
            [0.; 3],
            None,
        ));
    }
    let count = drafts.len();
    let mut pages = vec![vec![0u8; PAGE_BYTES]; 3 + count];
    for (offset, value) in [
        (0x08, SOURCE_DB),
        (0x20, db1_hash("DESI")),
        (0x28, 1),
        (0x2c, 1),
        (0x30, 1),
        (0x34, PAGE_WORDS as u32),
        (0x38, source_ref(10).word0),
        (0x3c, source_ref(10).word1),
        (0x154, 1),
    ] {
        put(&mut pages[0], offset, value);
    }
    for (offset, value) in [
        (0, 3),
        (4, u32::MAX),
        (0x0c, 1),
        (0x10, u32::MAX),
        (0x14, (pages.len() - 1) as u32),
        (0x18, 1),
        (0x1c, 2),
        (0x20, 1),
    ] {
        put(&mut pages[1], offset, value);
    }
    let free = PAGE_WORDS - 7 - count * 4;
    for (i, value) in [5, 13_387_743, 0, 2, 2, 0, free as u32]
        .into_iter()
        .enumerate()
    {
        put(&mut pages[2], i * 4, value);
    }
    for (i, draft) in drafts.into_iter().enumerate() {
        let page = 3 + i;
        put(&mut pages[page], 0, 7);
        let placed = draft.encode(page as u32, 10, 1);
        pages[page][40..40 + placed.bytes.len()].copy_from_slice(&placed.bytes);
        for (j, value) in [
            placed.refno.word0,
            placed.refno.word1,
            page as u32,
            pack_offset(10, 1),
        ]
        .into_iter()
        .enumerate()
        {
            put(&mut pages[2], (7 + i * 4 + j) * 4, value);
        }
    }
    std::fs::write(&db_file, pages.concat()).expect("write session 1");

    // 1. 数据水位 = 1、模型水位 = 0，整库重排连败 3 次后停下。
    let increment = IncrementHost::for_tests();
    let ledger_dbnum = 996_170;
    increment.reset_batch_failure(ledger_dbnum);
    assert_eq!(settle_whole_library_failure(&increment, ledger_dbnum, 1, 3).await, Untouched);
    assert_eq!(settle_whole_library_failure(&increment, ledger_dbnum, 1, 3).await, Untouched);
    assert_eq!(settle_whole_library_failure(&increment, ledger_dbnum, 1, 3).await, Record);
    let parked = increment.batch_failure_parked(ledger_dbnum, 1).expect("整库重排到上限应停跑");
    assert_eq!(parked.cause, ParkCause::WholeLibraryRetryLimit);
    assert!(steady_catch_up_plan(1, 0, 1, false, false, true).is_none(), "停下之后同一右端不再自动重排");
    let mut engine = e3d_io::ReadOnlyEngine::open(&db_file).expect("open session 1");
    let element = engine.find_element(source_ref(10)).expect("read index").expect("EQUI 10 exists");
    let mut updated = RecordDraft::from_record_bytes(&element.raw_bytes).expect("decode EQUI");
    let equi_template = provider.template_for(db1_hash("EQUI")).unwrap().unwrap();
    updated
        .set_attribute(
            equi_template,
            db1_hash("POS"),
            &DescriptorValue::RealArray(vec![250., 100., 100.]),
            TextFormat::Detect,
        )
        .expect("update POS");
    drop(engine);
    let commit = write_element_session(
        &db_file,
        &SessionRequest { user: "issue170", comment: "new session after whole-library retry limit", clock: None, },
        &[ElementWrite::Update(updated)],
        &[],
    )
    .expect("commit session 2");
    assert_eq!((commit.previous.sesno, commit.written.sesno), (1, 2));
    assert!(increment.batch_failure_parked(ledger_dbnum, 2).is_none(), "新会话推进右端后旧停跑账应清零");
    let applied_sesno = 1;
    let model_sesno = 0;
    let requested_start = 2;
    let target_sesno = 2u32;
    let model_floor = startup_model_recovery_plan(applied_sesno, model_sesno)
        .map(|recovery| recovery.model_start_sesno);
    assert_eq!(model_floor, Some(0));
    let base_sesno = model_plan_base_sesno(requested_start, model_floor);
    let open_at = |sesno: u32| -> anyhow::Result<std::sync::Arc<DbSet>> {
        let set = std::sync::Arc::new(DbSet::with_attlib_file(binaries.join("attlib.dat"))?);
        set.add_db(DbFilePin {
            file: db_file.clone(),
            template: binaries.join("desvir.dat"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })?;
        Ok(set)
    };
    let base = open_at(base_sesno).expect("模型水位为 0、数据水位 > 0 时，数据批次不得去打开不存在的会话 0");
    let target = open_at(target_sesno).expect("打开新会话 2");
    let unit_types = resolve_delivery_unit_types(&[]);
    let sources = WindowRootSources::collect(&db_file, base_sesno, target_sesno, &base, &target, &unit_types, &[])
    .expect("从数据水位 1 到新会话 2 的窗口规划应成功");
    assert_eq!(base_sesno, 1, "窗口左端应取数据水位 1");
    let roots_s: Vec<PersistedRoot> = sources.roots_s.clone();
    let impact = sources.impact(&roots_s);
    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
    assert_eq!(plan.regen.len(), 1, "本窗改动的 EQUI 正常选根: {:?}", plan.regen);
    let db = fresh_mem_db("issue170", "after_whole_library_cap").await.expect("mem db");
    init_schema_on(&db).await.expect("schema");
    db.query("CREATE dbnum_watermark:8000 SET dbnum = 8000, applied_sesno = 2, model_sesno = 0;")
    .await.unwrap().check().unwrap();
    let receipt = commit_task_end_on(
        &db,
        &TaskEnd {
            dbnum: SOURCE_DB,
            target_sesno: target_sesno as i32,
            data: None,
            target_time: None,
            model: Some(TaskModelOutcome {
                whole_library: false,
                catalogue_observations: Default::default(),
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: None,
                room_generation: RoomGenerationStamp::Untouched,
            }),
            model_base_sesno: Some(base_sesno as i32),
        },
    )
    .await.expect("commit task end");
    assert!(receipt.model_watermark_discontinuous, "模型水位为 0 时仅跑 1→2 增量窗不得跳盖 model_sesno: {receipt:?}");
    assert_eq!(receipt.model_sesno, Some(0));
    assert_eq!(
        data_failure_booking(BatchIntent::ApplyWindow, TaskState::Partial, Some(BatchStatus::Applied), 0),
        Clear,
        "数据已 Applied 的连续性闸 Partial 不记 data_batch 停跑"
    );
    assert_eq!(
        steady_catch_up_plan(2, 0, 2, false, false, increment.batch_failure_parked(ledger_dbnum, 2).is_some())
        .map(|recovery| recovery.model_start_sesno),
        Some(0),
        "数据批次完成后稳态补偿继续排起点 0 的整库重排"
    );
    increment.reset_batch_failure(ledger_dbnum);
}

#[tokio::test]
async fn a_task_end_on_a_lost_link_is_not_sent_and_the_marker_stays_writing() {
    use crate::runtime_exec::table_parity::{fresh_mem_db, init_schema_on};
    use aios_increment::task_end::{TaskEnd};
use crate::runtime_exec::task_end::{commit_task_end_on};
    use aios_increment::write_state::{WriteIntent, load_on, mark_writing_on};
    use crate::sul_db_link::{LinkHandle, LinkLost, is_link_lost, on_link};
    use crate::versioned_db::baseline_ingest::{link_lost_stops, stop_without_wipe};

    const DBNUM: u32 = 70_308;
    let db = fresh_mem_db("t308", "link_loss_task_end").await.expect("mem db");
    init_schema_on(&db).await.expect("schema");
    db.query("CREATE dbnum_watermark:70308 SET dbnum = 70308, applied_sesno = 0, model_sesno = 0;")
    .await.unwrap().check().unwrap();
    mark_writing_on(&db, DBNUM, 0, 5, WriteIntent::Initialize).await.expect("mark writing");
    let end = TaskEnd { dbnum: DBNUM, target_sesno: 5, data: None, target_time: None, model: None, model_base_sesno: None, };
    let (link, manual) = LinkHandle::manual(std::time::Duration::ZERO);
    manual.down();
    let error = on_link(&link, "收尾那一笔", commit_task_end_on(&db, &end)).await.expect_err("断着时不发收尾那一笔");
    assert!(is_link_lost(&error), "{error:#}");
    let state = load_on(&db, DBNUM).await.expect("load write state");
    assert!(
        state.is_some_and(|state| state.is_writing()),
        "断着时写入标记仍是 writing"
    );
    assert_eq!(status_after_link_lost_task_end(ManualUpdateStatus::Failed), ManualUpdateStatus::Failed, "停库的任务要报失败");
    assert_eq!(status_after_link_lost_task_end(ManualUpdateStatus::Success), ManualUpdateStatus::Partial);
    let lost = LinkLost::from_status(&link.current(), "element batch");
    let before = link_lost_stops(DBNUM);
    let _ = stop_without_wipe("初始化", "ams70308_0001", DBNUM, lost, "");
    let after = link_lost_stops(DBNUM);
    manual.recovered();
    assert!(link_loss_stopped_batch(false, before, after), "执行体里断库停下过：库已经回来也不收尾");
    assert!(!link_loss_stopped_batch(true, before, after), "初始化编排自己收过任务的不算");
    assert!(!link_loss_stopped_batch(false, after, after), "没停下过照旧收尾");
    on_link(&link, "收尾那一笔", commit_task_end_on(&db, &end)).await.expect("连着时照旧发收尾那一笔");
    let state = load_on(&db, DBNUM).await.expect("load write state");
    assert!(
        state.is_some_and(|state| !state.is_writing()),
        "连着时收成 finished"
    );
}

#[test]
fn the_task_end_writes_race_the_link_and_a_link_loss_stop_skips_them() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn execute_frozen_batch(", "async fn execute_model_only_body(");
    assert!(body.contains("let completion = if stopped_on_link_loss {"));
    assert!(body.find("if stopped_on_link_loss {") < body.find("commit_task_end_on("), "先分走断库停下的批次，再收尾");
    let (stopped, rest) = body
        .split_once("if stopped_on_link_loss {")
        .expect("断库停下的批次单独一支").1.split_once("} else if !initialization_closed_task {").expect("其余照旧收尾");
    assert!(!stopped.contains("commit_task_end_on("), "断库停下的批次不发收尾那一笔: {stopped}");
    let closing = rest.split_once("drop(_task_in_flight);").expect("收尾之后放任务锁").0;
    let calls: Vec<usize> = closing
        .match_indices("commit_task_end_on(")
        .chain(closing.match_indices("dbnum_state::read_on(env.db, job.dbnum)"))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(calls.len(), 2, "主提交与兜底共用写入口，另有判决读: {closing}");
    for at in calls {
        let wrapper = closing[..at].rfind("on_link(").expect("这一笔包在 on_link 里");
        assert!(
            !closing[wrapper..at].contains(';'),
            "这一笔要直接包在 on_link 里: {}",
            &closing[wrapper..at]
        );
    }
    assert!(stopped.contains("TaskCompletion::LinkLost"));
    assert!(closing.contains("completion::finish("));
    assert!(closing.contains("completion.can_read_verdict()"));
}

#[test]
fn completed_apply_window_filters_only_stale_matching_scans() {
    let increment = crate::runtime_exec::increment_host::IncrementHost::for_tests();
    let dbnum = 996_841;
    increment.clear_completed_apply_window(dbnum);
    assert_eq!(increment.apply_window_already_completed(dbnum, 725, 726), None);
    increment.note_completed_apply_window(dbnum, 725, 726);
    assert_eq!(increment.apply_window_already_completed(dbnum, 725, 726), Some(726), "扫描期间刚从 725 推到 726 的过期 ApplyWindow 应当跳过");
    assert_eq!(increment.apply_window_already_completed(dbnum, 725, 727), None, "文件已前移到 727 不得跳过");
    assert_eq!(increment.apply_window_already_completed(dbnum, 0, 726), None, "幽灵水位等从 0 起算的重载窗口不得误判为过期");
    increment.clear_completed_apply_window(dbnum);
    assert_eq!(increment.apply_window_already_completed(dbnum, 725, 726), None);
}

#[test]
fn worker_dispatches_startup_cross_db_handoffs_and_clears_consumed_generation_after_flush() {
    let source = concat!(
        include_str!("../../task_context.rs"),
        "\n",
        include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"),
        "\n",
        include_str!("../runner.rs"),
        "\n",
        include_str!("../../batch_worker.rs"),
    );
    let model_only = source
        .split_once("async fn execute_model_only_body(")
        .expect("execute_model_only_body")
        .1
        .split_once("fn task_worklist(")
        .expect("model_only end")
        .0;
    assert!(
        model_only.contains("cross_db_handoff::hand_off(")
            && model_only.contains("&planned.cross_db_elements"),
        "ModelOnly 执行体必须派发启动规划带出的跨库交接"
    );
    assert!(
        model_only.contains("cross_db_handoff::load_and_fold_pending_on("),
        "ModelOnly 执行体必须消费持久化跨库交接表"
    );

    let batch_exec = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch")
        .1
        .split_once("async fn execute_model_only_body(")
        .expect("execute_frozen_batch end")
        .0;
    let release = batch_exec
        .split_once("drop(_task_in_flight);")
        .expect("release")
        .1;
    assert!(
        release.contains("cross_db_handoff::clear_pending_up_to_on(")
            && release.contains("confirmed_handoff(&result, completion, flush.as_ref(), &retired)"),
        "必须在刷盘 ACK 与写入标记收尾之后按代数 CAS 清理跨库交接"
    );
}

#[test]
fn handoff_clear_requires_a_successful_retirement_for_each_failure() {
    use crate::model_domain::model_root_ledger as ledger;
    use ManualUpdateStatus::{Partial, Success};
    let dbnum = 996_842;
    let generated = ModelUnitResult { dbnum, ..super::unit("24384/1", UnitGenStatus::Generated) };
    let failed = ModelUnitResult { dbnum, ..super::unit("24384/2", UnitGenStatus::Failed) };
    let chasing = ModelUnitResult { dbnum, ..super::unit("24384/3", UnitGenStatus::Failed) };
    let root = ledger::parse_root(&failed.root_refno).unwrap();
    let retired = RetiredRoots::from([(dbnum, root)]);
    let clear = |status, units: &[ModelUnitResult]| {
        handoff_units_settled_for_clear(status, None, units, &retired)
    };
    assert!(clear(Success, &[]));
    assert!(clear(Success, std::slice::from_ref(&generated)));
    assert!(!clear(Partial, &[]));
    assert!(!clear(Partial, std::slice::from_ref(&generated)));
    assert!(!clear(Success, std::slice::from_ref(&failed)));
    assert!(!clear(Partial, &[failed.clone(), chasing]));
    assert!(clear(Partial, &[generated, failed.clone()]));
    assert!(!clear(Partial, &[ModelUnitResult { dbnum: dbnum + 1, ..failed }]));
}

#[tokio::test]
async fn failed_deletion_keeps_handoff_until_retry_and_respects_newer_generation() {
    use crate::model::cross_db_handoff as pending;
    use crate::model_domain::model_root_ledger as ledger;
    use crate::runtime_exec::{
        batch_types::try_generation_root,
        projection_removal::{self, RemovalRequest, TombstoneSink},
    };
    let dbnum = 996_843;
    let name = "24381/4321";
    let root = ledger::parse_root(name).unwrap();
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("test").use_db("retirement").await.unwrap();
    db.query("CREATE inst_relate:old SET src='24381/4321';").await.unwrap().check().unwrap();
    let generation = pending::record_pending_handoff_on(&db, dbnum, 7998, &[name.to_owned()])
        .await.unwrap().unwrap().generation;
    ledger::record_refused(dbnum, root, "EQUI", 26, "fixture");
    let failed = ModelUnitResult { dbnum, ..super::unit(name, UnitGenStatus::Failed) };
    let units = [failed.clone(), failed];
    let mut warnings = Vec::new();
    let applied = batch(BatchStatus::Applied, "ok");
    let allow = |retired: &RetiredRoots| {
        handoff_units_settled_for_clear(ManualUpdateStatus::Partial, Some(&applied), &units, retired)
    };
    let database = &db;
    let delete = |root| async move {
        let _removal = projection_removal::remove_subtree(RemovalRequest {
            subtrees: vec![root],
            lock_roots: vec![],
            tombstone: TombstoneSink::None,
        }).await?;
        database.query("DELETE inst_relate:old;").await?.check()?;
        Ok(())
    };
    let held = try_generation_root(&root.to_pdms_str()).unwrap();
    let retired = retire_refused_roots(&units, &mut warnings, delete).await;
    assert_eq!(warnings.len(), 1, "同一根只删一次");
    assert!(!allow(&retired));
    assert_eq!(pending::load_pending_on(&db, dbnum).await.unwrap().unwrap().generation, generation);
    let rows = db.query("SELECT VALUE src FROM inst_relate:old;").await.unwrap().check()
        .unwrap().take::<Vec<String>>(0).unwrap();
    assert_eq!(rows, [name]);
    drop(held);
    let retired = retire_refused_roots(&units, &mut warnings, delete).await;
    assert!(allow(&retired));
    assert!(ledger::entry(dbnum, root).unwrap().is_refused());
    assert!(db.query("SELECT VALUE src FROM inst_relate:old;").await.unwrap().check()
        .unwrap().take::<Vec<String>>(0).unwrap().is_empty());
    let newer = pending::record_pending_handoff_on(&db, dbnum, 7999, &[name.to_owned()])
        .await.unwrap().unwrap().generation;
    pending::clear_pending_up_to_on(&db, dbnum, generation).await.unwrap();
    assert_eq!(pending::load_pending_on(&db, dbnum).await.unwrap().unwrap().generation, newer);
    pending::clear_pending_up_to_on(&db, dbnum, newer).await.unwrap();
    assert!(pending::load_pending_on(&db, dbnum).await.unwrap().is_none());
    ledger::forget_dbnum(dbnum);
}

#[test]
fn task_catalogue_stamps_merges_explicit_stamps_with_whole_library_collection() {
    use crate::runtime_exec::increment_host::{BatchIntent, DataPhase, FrozenBatch, RegenRoot};
    use crate::model::service::{ModelFileTarget, ModelTarget};
    use crate::model::memory_store::{ModelMemoryStore, ProjectionCommit, RootReceipt};
    use e3d_io::refno::RefNo;

    let dbnum = 9808;
    let whole_root = "24384/98081";
    let explicit_root = "24384/98082";
    let whole_ref = RefNo::new(24384, 98081);
    let store = ModelMemoryStore::global();
    store.try_commit_current(vec![ProjectionCommit {
        receipt: Some((
            whole_ref,
            RootReceipt {
                source_sesno: 10,
                model_target: Some(ModelTarget {
                    project: "P".into(),
                    design: ModelFileTarget {
                        dbnum,
                        db_type: "DESI".into(),
                        file: "db9808".into(),
                        session: 10,
                        digest: String::new(),
                    },
                    catalogue: vec![ModelFileTarget {
                        dbnum: 7000,
                        db_type: "CATA".into(),
                        file: "cata7000".into(),
                        session: 12,
                        digest: String::new(),
                    }],
                    template_attlib_digest: String::new(),
                    generator_fingerprint: String::new(),
                    tessellation_profile: String::new(),
                }),
                manifest_hash: "h".into(),
                geometry_count: 1,
                published_line_count: 0,
                published_via: "regen".into(),
                room: None,
            },
        )),
        ..Default::default()
    }]);

    let mut evidence = crate::model::types::CatalogueEvidence::default();
    let target = store.receipt(crate::model::memory_store::ProjectionScope::Current, whole_ref)
        .unwrap().model_target.unwrap();
    evidence.record(whole_root.into(), &target);
    let mut other = target.clone();
    other.catalogue[0].dbnum = 6890;
    other.catalogue[0].session = 279;
    assert!(evidence.observations([whole_root, explicit_root]).is_none());
    evidence.record(explicit_root.into(), &other);
    let observed = evidence.observations([whole_root, explicit_root]).unwrap();
    let job = FrozenBatch {
        task_id: "db-test-cata".into(),
        project: "P".into(),
        dbnum,
        db_type: "DESI".into(),
        phase: DataPhase::Design,
        epoch_id: 1,
        intent: BatchIntent::ModelOnly,
        model_start_sesno: Some(0),
        path: std::path::PathBuf::from("D:/proj/db9808"),
        file_name: "db9808".into(),
        start_sesno: 1,
        end_sesno: 10,
        previous_observed_sesno: 0,
        frozen_source_token: None,
        reinit_cause: None,
        regen_roots: vec![RegenRoot {
            refno: explicit_root.into(),
            noun: "EQUI".into(),
        }],
        catalogue_stamps: [(5052, 192), (7000, 15)].into_iter().collect(),
    };

    let unit = |root: &str, status: UnitGenStatus| ModelUnitResult {
        dbnum,
        root_refno: root.into(),
        noun: "EQUI".into(),
        status,
        attempts: 1,
        message: None,
        old_owner: None,
        new_owner: None,
        kind: UnitKind::Regen,
        transform_fallback_reason: None,
        unit_fallback_reason: None,
        rooms_before: None,
        rooms_after: None,
        geometry_before: None,
        geometry_after: None,
        geometry_diff: None,
    };

    assert_eq!(
        task_catalogue_stamps(&job, ModelPhase::WholeLibrary, &[unit(whole_root, UnitGenStatus::Generated)], &observed),
        None,
        "显式目录级联根未全部成功时不得盖落款"
    );

    let merged = task_catalogue_stamps(
        &job,
        ModelPhase::WholeLibrary,
        &[
            unit(whole_root, UnitGenStatus::Generated),
            unit(explicit_root, UnitGenStatus::Generated),
        ],
        &observed,
    )
    .expect("整库与显式落款应一并收集并合并");
    assert_eq!(merged.get(&7000), Some(&12), "请求版本 15 不能覆盖生成根实际使用的版本 12");
    assert_eq!(merged.get(&5052), Some(&192));

    let narrow_job = FrozenBatch {
        model_start_sesno: Some(5),
        start_sesno: 6,
        ..job
    };
    let narrow = task_catalogue_stamps(
        &narrow_job,
        ModelPhase::Executed,
        &[
            unit(whole_root, UnitGenStatus::Generated),
            unit(explicit_root, UnitGenStatus::Generated),
        ],
        &observed,
    )
    .expect("窄区间仅保留显式落款");
    assert_eq!(
        narrow,
        std::collections::BTreeMap::from([(5052, 192), (7000, 12)])
    );
    store.drop_cached_root(whole_ref);
    let evicted = task_catalogue_stamps(
        &narrow_job, ModelPhase::WholeLibrary,
        &[unit(whole_root, UnitGenStatus::Generated), unit(explicit_root, UnitGenStatus::Generated)],
        &evidence.observations([whole_root, explicit_root]).unwrap(),
    ).unwrap();
    assert_eq!(evicted.get(&6890), Some(&279));
    assert_eq!(evicted, merged, "逐出不应抬高整库完成落款");
}

#[test]
fn applied_window_sync_bounds_normalizes_initial_load_and_rejects_empty() {
    use crate::runtime_exec::batch_worker::runner::applied_window_sync_bounds;
    use crate::runtime_exec::manual_update::{BatchStatus, DataBatchResult};

    let base = DataBatchResult {
        dbnum: 8000,
        db_type: "DESI".into(),
        file_path: "P/ams8000_0001".into(),
        start_sesno: 0,
        end_sesno: 0,
        start_sesno_time: Some("2026-12-07T18:00:00+08:00".into()),
        end_sesno_time: Some("2026-12-07T18:01:00+08:00".into()),
        status: BatchStatus::Applied,
        message: None,
        merged_sesnos: Vec::new(),
        merged_sesno_times: Vec::new(),
        changed_elements: 0,
        added_elements: 0,
        modified_elements: 0,
        deleted_elements: 0,
        credential_advance: None,
        model_base_sesno: None,
    };
    assert_eq!(applied_window_sync_bounds(&base), None);

    let initial_load = DataBatchResult {
        end_sesno: 728,
        ..base.clone()
    };
    assert_eq!(
        applied_window_sync_bounds(&initial_load),
        Some((1, None, 728, Some("2026-12-07T18:01:00+08:00".into())))
    );

    let apply_window = DataBatchResult {
        start_sesno: 10,
        end_sesno: 728,
        ..base
    };
    assert_eq!(
        applied_window_sync_bounds(&apply_window),
        Some((
            10,
            Some("2026-12-07T18:00:00+08:00".into()),
            728,
            Some("2026-12-07T18:01:00+08:00".into()),
        ))
    );
}

/// The dependency code (the CATA closure) reports through a sink that `e3d_direct::primitives`
/// owns. Unregistered, the reports go nowhere and the stall clock of the task never restarts.
#[test]
fn the_data_task_scope_registers_the_seams_of_the_lower_layers_first() {
    let source = include_str!("../runner.rs");
    let register = source
        .find("register_task_seams();")
        .expect("run_one_batch registers the seams");
    let scope = source.find("ACTIVE_DATA_TASK\n        .scope(").expect("the data task scope");
    assert!(register < scope, "the sink is registered before the task scope is entered");
    register_task_seams();
    assert!(crate::e3d_direct::primitives::dependency_progress_sink_registered());
    assert!(crate::e3d_direct::primitives::active_source_token_registered());
}

#[tokio::test]
async fn only_executed_windows_can_stamp_model_progress_even_with_empty_units() {
    use crate::model::write_behind::RootsFlushOutcome;
    use aios_increment::reconcile::startup_model_recovery_plan;
    use aios_increment::task_end::{RoomGenerationStamp, TaskEnd, commit_task_end_on};

    #[derive(serde::Deserialize)]
    struct Row {
        applied_sesno: i32,
        model_sesno: i32,
        model_generator: String,
    }
    for (enabled, applied, window_end, base, expected_model, expected_generator) in [
        (false, 26, 26, 25, 25, "old"), // 关闭模型，留待恢复
        (true, 26, 26, 25, 26, "old"),  // 增量空窗可推进水位，但不能认证未访问的根
        (true, 26, 26, 0, 26, "new"),   // 整库完成才更新生成器落款
        (true, 25, 26, 0, 25, "old"),   // 整库也受数据水位约束
        (true, 25, 26, 25, 25, "old"),  // 数据水位未到
        (true, 27, 27, 26, 25, "old"),  // 左端不连续
        (true, 25, 25, 25, 25, "old"),  // 截窗
    ] {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("window_end").await.unwrap();
        db.query(format!(
            "CREATE dbnum_watermark:7997 SET applied_sesno={applied}, model_sesno=25, model_generator='old';"
        )).await.unwrap().check().unwrap();
        let phase = ModelPhase::for_window(false, model_phase_is_deferred(enabled, true));
        let latest = window_end.max(26);
        let mut status = ManualUpdateStatus::Success;
        let complete = batch_round_complete(Some(window_end), latest, status, &[]);
        let model = (phase.awaits_durable("DESI") && complete).then(|| {
            let mut outcome = model_outcome_of(&RootsFlushOutcome::default(), None, RoomGenerationStamp::Untouched);
            outcome.whole_library = base == 0;
            outcome
        });
        let end = TaskEnd {
            dbnum: 7997,
            target_sesno: latest,
            data: None,
            target_time: None,
            model,
            model_base_sesno: Some(base),
        };
        let conn = &db;
        let done = completion::finish(end, &mut Default::default(), &mut status, &mut Vec::new(), |end, _| async move {
            commit_task_end_on(conn, &end, "new", 2 * 1024 * 1024, None).await
        }).await;
        let mut result = super::model_receipt_fixture();
        result.status = status;
        result.model_phase = phase;
        result.model_execution.planned = enabled.then_some(Default::default());
        result.model_progress = ModelWork { executed: enabled, ..Default::default() }
            .evaluate(ModelScope::Window, true, true);
        result.model_execution.stamped = done == TaskCompletion::ModelStamped;
        if window_end < latest {
            result.remainder_task_id = Some("successor".into());
        }
        let receipt = runner::model_request_receipt(&mut result);
        let expected_outcome = if !enabled {
            "not_executed"
        } else if window_end < latest {
            assert_eq!(receipt["model_successor_task_id"], "successor");
            "handed_off"
        } else if expected_model == latest {
            "covered"
        } else {
            "partial"
        };
        assert_eq!(receipt["model_request_outcome"], expected_outcome);
        assert_eq!(done == TaskCompletion::ModelStamped, expected_model == latest);
        assert_eq!(done.can_clear_handoff(), !enabled || window_end < latest || expected_model == latest);
        let row = db.query("SELECT * FROM ONLY dbnum_watermark:7997;")
            .await.unwrap().check().unwrap().take::<Option<Row>>(0).unwrap().unwrap();
        assert_eq!((row.applied_sesno, row.model_sesno), (applied, expected_model));
        assert_eq!(row.model_generator, expected_generator);
        if !enabled {
            assert!(startup_model_recovery_plan(row.applied_sesno, row.model_sesno).is_some());
        }
    }
}

#[test]
fn mixed_window_replays_only_on_a_proven_final_data_version() {
    use crate::runtime_exec::manual_update::window_model_floor;
    let mut job = FrozenBatch {
        task_id: "mixed".into(),
        project: "P".into(),
        dbnum: 7997,
        db_type: "DESI".into(),
        phase: DataPhase::Design,
        epoch_id: 1,
        intent: BatchIntent::ApplyWindow,
        model_start_sesno: Some(0),
        path: "P/db7997".into(),
        file_name: "db7997".into(),
        start_sesno: 26,
        end_sesno: 30,
        previous_observed_sesno: 25,
        frozen_source_token: None,
        reinit_cause: None,
        regen_roots: Vec::new(),
        catalogue_stamps: Default::default(),
    };
    let mut applied = batch(BatchStatus::Applied, "ok");
    applied.end_sesno = 30;
    let replay = |job: &FrozenBatch, b: Option<&DataBatchResult>, covered, init, enabled| {
        model_replay_after_window(job, b, covered, init, enabled, 30)
    };
    assert_eq!(replay(&job, Some(&applied), false, false, true), Some(0));
    assert_eq!(replay(&job, Some(&applied), false, true, true), None);
    assert_eq!(replay(&job, Some(&applied), false, false, false), None);
    applied.end_sesno = 29;
    assert_eq!(replay(&job, Some(&applied), false, false, true), None);
    applied.end_sesno = 30;
    for status in [BatchStatus::Failed, BatchStatus::Skipped] {
        let mut other = batch(status, "no");
        other.end_sesno = 30;
        assert_eq!(replay(&job, Some(&other), false, false, true), None);
    }
    assert_eq!(replay(&job, None, false, false, true), None);
    assert_eq!(replay(&job, None, true, false, true), Some(0));
    job.intent = BatchIntent::Reinitialize;
    job.reinit_cause = Some(aios_increment::ReinitCause::Rollback);
    assert_eq!(replay(&job, None, true, false, true), Some(0));
    assert_eq!(replay(&job, Some(&applied), false, true, true), None);
    assert_eq!(replay(&job, None, true, false, false), None);
    job.model_start_sesno = None;
    assert_eq!(replay(&job, None, true, false, true), None);
    job.intent = BatchIntent::ApplyWindow;
    job.model_start_sesno = Some(12);
    applied.model_base_sesno = Some(25);
    assert_eq!(replay(&job, Some(&applied), false, false, true), Some(0));
    applied.model_base_sesno = Some(12);
    assert_eq!(replay(&job, None, true, false, true), Some(12));
    assert_eq!(replay(&job, Some(&applied), false, false, true), None);
    job.model_start_sesno = None;
    assert_eq!(replay(&job, None, true, false, true), None);
    job.catalogue_stamps.insert(6001, 10);
    assert_eq!(replay(&job, None, true, false, true), Some(30));
    let retained = Some(&[11, 12, 25, 30][..]);
    let floor = |recovery, requested| window_model_floor(recovery, requested, retained);
    assert_eq!(floor(Some(11), Some(12)), Some(11));
    assert_eq!(floor(Some(12), Some(11)), Some(11));
    assert_eq!(floor(Some(0), Some(11)), Some(11));
    assert_eq!(floor(Some(12), Some(0)), Some(12));
    assert_eq!(floor(Some(0), None), Some(0));
    assert_eq!(floor(None, Some(0)), None);
}

#[test]
fn a_merged_request_does_not_turn_a_healthy_data_window_into_a_wipe() {
    use crate::runtime_exec::manual_update::window_model_floor;
    use aios_increment::discovery::merged_watermark_wipe_reason;
    let chain = [15, 25, 30];
    let recovery = Some(15);
    let requested = Some(12);
    assert_eq!(window_model_floor(recovery, requested, Some(&chain)), recovery);
    assert_eq!(window_model_floor(recovery, requested, None), recovery);
    assert_eq!(merged_watermark_wipe_reason(&chain, 25, recovery.map(i64::from), 30), None);
    assert!(merged_watermark_wipe_reason(&chain, 25, requested.map(i64::from), 30).is_some());
}

#[test]
fn full_replay_uses_all_target_roots_and_keeps_window_side_actions_exactly_once() {
    use ModelWorkAction::{CascadeExpand, DeleteCleanup, PostRegenAabb, RegenRoot, Transform};
    let item = |action, target: &str| ModelWorkItem {
        dbnum: 7997,
        db_type: "DESI".into(),
        source_end_sesno: 30,
        action,
        target_refno: target.into(),
        noun: "EQUI".into(),
    };
    let roots = vec![item(RegenRoot, "24381/1"), item(RegenRoot, "24381/2")];
    let mut planned = roots.clone();
    planned.push(item(DeleteCleanup, "24381/3"));
    let window = vec![
        item(DeleteCleanup, "24381/3"),
        item(Transform, "24381/4"),
        item(CascadeExpand, "24381/5"),
        item(PostRegenAabb, "24381/4"),
    ];
    let (regen, side) = model_replay_work(planned, window.clone());
    assert_eq!(regen, roots);
    assert_eq!(side.len(), window.len());
    assert!(window.iter().all(|item| side.contains(item)));
    for unit in regen.iter().map(unit_task_from_regen_item) {
        assert!(unit.transform.is_none() && unit.unit_publish.is_none());
    }
}

#[test]
fn initialization_needs_a_complete_model_and_a_durable_stamp_even_for_empty_roots() {
    let mut init = crate::runtime_exec::dbnum_initialize::InitializationOutcome::default();
    init.confirmed_empty = true;
    assert!(!initialization_covers_model(&init));
    init.model = Some(Default::default());
    init.model_stamped = true;
    assert!(!initialization_covers_model(&init));
    init.model.as_mut().unwrap().all_roots_ok = true;
    assert!(initialization_covers_model(&init));
    init.model_stamped = false;
    assert!(!initialization_covers_model(&init));
}

#[test]
fn type_scope_does_not_delete_roots_of_unknown_type() {
    use crate::model_domain::model_type_scope as scope;
    let _lease = scope::test_guard();
    scope::set_types_for_tests(vec!["EQUI".into()], scope::Origin::Config);
    let mut work = ModelWork {
        executed: true,
        ..Default::default()
    };
    let mut names = vec!["EQUI", "BRAN", "", "  "];
    limit_model_work(&mut names, &mut work, |name| Some(*name));
    scope::clear_for_tests();
    assert_eq!(names, vec!["EQUI"]);
    assert_eq!(work.deferred, 3);
    assert_eq!(
        work.evaluate(ModelScope::Window, true, true)
            .model_pending_reason,
        Some(ModelPendingReason::TypeRestricted)
    );
}

#[tokio::test]
async fn explicit_delivery_does_not_imply_library_or_handoff_confirmation() {
    use aios_increment::task_end::{TaskEnd, TaskEndReceipt, TaskModelOutcome};

    for scope in [ModelScope::ExplicitRoots, ModelScope::Window, ModelScope::WholeLibrary] {
        for blocked_by_data in [false, true] {
            let mut result = super::model_receipt_fixture();
            result.model_phase = ModelPhase::Executed;
            result.model_execution.planned = Some(Default::default());
            result.model_progress = ModelWork {
                executed: true,
                ..Default::default()
            }.evaluate(scope, true, true);
            let end = TaskEnd {
                dbnum: 8000,
                data: None,
                target_sesno: 24,
                target_time: None,
                model: Some(TaskModelOutcome { all_roots_ok: true, ..Default::default() }),
                model_base_sesno: Some(24),
            };
            let done = completion::finish(
                end,
                &mut result.model_progress,
                &mut result.status,
                &mut result.warnings,
                |_, _| async move {
                    Ok(TaskEndReceipt {
                        blocked_by_data,
                        model_watermark_discontinuous: !blocked_by_data,
                        model_sesno: (!blocked_by_data).then_some(22),
                        model_watermark_advanced: false,
                    })
                },
            ).await;
            assert!(done.committed());
            assert!(!done.can_clear_handoff());
            assert_eq!(result.model_progress.model_watermark_advanced, Some(false));
            let receipt = runner::model_request_receipt(&mut result);
            if scope == ModelScope::ExplicitRoots {
                assert_eq!(receipt["model_request_outcome"], "covered");
                assert_eq!(result.status, ManualUpdateStatus::Success);
            } else {
                assert_eq!(receipt["model_request_outcome"], "partial");
                assert_eq!(result.status, ManualUpdateStatus::Partial);
            }
        }
    }
}

#[test]
fn only_an_acknowledged_unrestricted_generation_can_clear_a_handoff() {
    use crate::model::cross_db_handoff::FoldedRoots;
    use crate::model::write_behind::RootsFlushOutcome;
    let mut result = super::model_receipt_fixture();
    result.model_phase = ModelPhase::Executed;
    result.model_execution.planned = Some(crate::runtime_exec::batch_types::FrozenModelRoots::new([(8000, "24384/1".into())]));
    result.units.push(super::unit("24384/1", UnitGenStatus::Generated));
    let ack = RootsFlushOutcome {
        acked: vec![e3d_io::RefNo::new(24384, 1)], ..Default::default()
    };
    let empty = RetiredRoots::new();
    let pending = |missing: bool| FoldedRoots {
        roots: vec![crate::runtime_exec::increment_host::RegenRoot { refno: "24384/1".into(), noun: "EQUI".into() }],
        unresolved: if missing { vec!["24384/3".into()] } else { vec![] },
    };
    for missing in [true, false] {
        let mut work = ModelWork { executed: true, planned: 1, generated: 1, ..Default::default() };
        let (consumed, folded) = take_handoff(Some((18, pending(missing), vec![7997])), &mut work);
        assert_eq!(folded.unwrap().roots.len(), 1);
        assert_eq!(consumed, (!missing).then_some(18));
        result.model_progress = work.evaluate(ModelScope::Window, true, true);
        result.consumed_handoff_generation = consumed;
        assert_eq!(confirmed_handoff(&result, TaskCompletion::ModelStamped, Some(&ack), &empty), consumed);
    }
    for end in [TaskCompletion::LinkLost, TaskCompletion::Unconfirmed, TaskCompletion::MarkerOnly,
        TaskCompletion::WatermarkBlocked, TaskCompletion::Committed] {
        assert_eq!(confirmed_handoff(&result, end, Some(&ack), &empty), None);
    }
    assert_eq!(confirmed_handoff(&result, TaskCompletion::ModelStamped, None, &empty), None);
    for acked in [vec![], vec![e3d_io::RefNo::new(24384, 2)], vec![ack.acked[0]; 2]] {
        let mismatch = RootsFlushOutcome { acked, ..Default::default() };
        assert_eq!(confirmed_handoff(&result, TaskCompletion::ModelStamped, Some(&mismatch), &empty), None);
    }
    let mut wrong_db = result.units.clone();
    wrong_db[0].dbnum = 7997;
    assert!(!acknowledges_generated_roots(&wrong_db, &ack));
    wrong_db[0].root_refno = "bad-root".into();
    assert!(!acknowledges_generated_roots(&wrong_db, &RootsFlushOutcome::default()));
    assert!(acknowledges_generated_roots(&[], &RootsFlushOutcome::default()));
    let mut blocked = ack;
    blocked.exhausted.push((e3d_io::RefNo::new(24384,1), "budget".into()));
    assert_eq!(confirmed_handoff(&result, TaskCompletion::ModelStamped, Some(&blocked), &empty), None);
    blocked.exhausted.clear();
    result.model_progress.model_deferred_roots = Some(1);
    assert_eq!(confirmed_handoff(&result, TaskCompletion::ModelStamped, Some(&blocked), &empty), None);
    result.model_progress.model_deferred_roots = Some(0);
    result.remainder_task_id = Some("next".into());
    assert_eq!(confirmed_handoff(&result, TaskCompletion::ModelStamped, Some(&blocked), &empty), None);
    result.remainder_task_id = None;
    result.status = ManualUpdateStatus::Partial;
    result.units[0].status = UnitGenStatus::Failed;
    result.model_progress.model_pending_reason = Some(ModelPendingReason::RootFailure);
    let root = crate::model_domain::model_root_ledger::parse_root("24384/1").unwrap();
    let retired = RetiredRoots::from([(8000, root)]);
    let flushed = RootsFlushOutcome::default();
    assert_eq!(confirmed_handoff(&result, TaskCompletion::Committed, Some(&flushed), &empty), None);
    assert_eq!(confirmed_handoff(&result, TaskCompletion::Committed, Some(&flushed), &retired), Some(18));
}
