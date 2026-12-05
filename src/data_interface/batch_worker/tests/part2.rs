use super::*;
use super::super::*;


/// 次数账本身：同右端连着数；右端前进（有人存了新会话）从 1 重数；清账归零。到上限转成 park 之后与数据批次
/// 失败是同一本账——右端前进一起作废、清账一起清；`/health` 两格都看得出是到上限停的。
#[test]
fn the_whole_library_retry_count_lives_and_dies_with_the_failure_ledger() {
    let mut ledger = BatchFailureLedger::default();
    let fail = |ledger: &mut BatchFailureLedger, end_sesno: i32| {
        ledger.record_whole_library_failure(7997, end_sesno, "3 根生成失败", "t", 3)
    };

    assert_eq!(
        fail(&mut ledger, 1139),
        WholeLibraryRun {
            failed_runs: 1,
            limit: 3
        }
    );
    assert!(
        ledger.parked_streak(7997, 1139).is_none() && ledger.failure_snapshot().is_none(),
        "没到上限：没停，稳态补偿照常重排"
    );
    let second = fail(&mut ledger, 1139);
    assert!(second.failed_runs == 2 && !second.capped());
    let waiting = ledger.whole_library_snapshot().expect("次数账");
    assert_eq!(waiting["7997"]["failed_runs"], 2);
    assert_eq!(waiting["7997"]["limit"], 3);
    assert_eq!(waiting["7997"]["capped"], false);

    let third = fail(&mut ledger, 1139);
    assert!(third.failed_runs == 3 && third.capped(), "第 3 次到上限");
    // 到上限：记进同一本失败账，原因另记。
    ledger.record_caused(
        7997,
        1139,
        "整库模型重排已连续失败 3 次",
        "t",
        ParkCause::WholeLibraryRetryLimit,
        DATA_BATCH_PARK_AFTER,
    );
    let parked = ledger.parked_streak(7997, 1139).expect("到上限：停下等人");
    assert_eq!(parked.cause, ParkCause::WholeLibraryRetryLimit);
    assert_eq!((parked.streak, parked.end_sesno), (1, 1139));
    let health = ledger
        .failure_snapshot()
        .expect("停着的库在 batch_failures 里");
    assert_eq!(health["7997"]["cause"], "whole_library_retry_limit");
    assert_eq!(health["7997"]["parked"], true);
    assert!(
        health["7997"]["unblock"]
            .to_string()
            .contains("/model/rebuild"),
        "{health}"
    );
    let retries = ledger.whole_library_snapshot().expect("次数账");
    assert_eq!(retries["7997"]["failed_runs"], 3);
    assert_eq!(retries["7997"]["capped"], true);
    assert_eq!(retries["7997"]["end_sesno"], 1139);
    assert!(ledger.parked_streak(8000, 1139).is_none(), "别的库不受影响");

    // 解除一：清账（人工整库重排成了 / 人工执行）——两栏一起清，再败从 1 数起。
    ledger.clear(7997);
    assert!(ledger.parked_streak(7997, 1139).is_none());
    assert!(ledger.failure_snapshot().is_none() && ledger.whole_library_snapshot().is_none());
    assert_eq!(
        fail(&mut ledger, 1139).failed_runs,
        1,
        "解除后能再跑，次数从头数"
    );

    // 解除二：右端前进（有人存了新会话）。停着时，重扫那一问顺带把两栏一起作废……
    fail(&mut ledger, 1139);
    assert!(fail(&mut ledger, 1139).capped());
    ledger.record_caused(
        7997,
        1139,
        "到上限",
        "t",
        ParkCause::WholeLibraryRetryLimit,
        DATA_BATCH_PARK_AFTER,
    );
    assert!(ledger.parked_streak(7997, 1139).is_some());
    assert!(
        ledger.parked_streak(7997, 1140).is_none(),
        "右端前进：旧账作废"
    );
    assert!(
        ledger.whole_library_snapshot().is_none(),
        "次数那一栏一起作废"
    );
    // ……还没停着时（次数没到上限），下一次记数自己从 1 重数。
    fail(&mut ledger, 1140);
    assert_eq!(fail(&mut ledger, 1140).failed_runs, 2);
    assert_eq!(
        fail(&mut ledger, 1141).failed_runs,
        1,
        "右端前进的失败按新一轮从 1 数"
    );
}


/// 上限接到稳态补偿的入队判定上，三段：到上限前照常重试、到上限停、解除后能再跑。
/// 库 996_301 的模型水位从没盖过（`model_sesno = 0`）、数据追平在 1139：稳态补偿排的是整库重排（起点 0）。
/// 退避那道闸不在这条测试里（当它已到期）；停不停只看失败账。
#[tokio::test]
async fn the_steady_catch_up_stops_at_the_whole_library_retry_limit_and_runs_again_once_released()
 {
    use crate::data_interface::startup_reconcile::steady_catch_up_plan;
    use DataFailureBooking::{Record, Untouched};
    // 失败账是进程全局的：用自己的 dbnum，别和别的测试互清。
    let dbnum = 996_301;
    reset_batch_failure(dbnum);
    let key = dbnum.to_string();
    let enqueues = |file_latest: i32| {
        steady_catch_up_plan(
            file_latest,
            0,
            file_latest,
            false,
            false,
            batch_failure_parked(dbnum, file_latest).is_some(),
        )
        .map(|plan| plan.model_start_sesno)
    };

    assert_eq!(enqueues(1139), Some(0), "没失败过：排整库重排（起点 0）");

    // 到上限前照常重试。
    assert_eq!(
        settle_whole_library_failure(dbnum, 1139, 3).await,
        Untouched
    );
    assert_eq!(enqueues(1139), Some(0), "第 1 次失败后照常重排");
    assert_eq!(
        settle_whole_library_failure(dbnum, 1139, 3).await,
        Untouched
    );
    assert_eq!(enqueues(1139), Some(0), "第 2 次失败后照常重排");
    assert!(
        batch_failure_snapshot().is_none_or(|health| health.get(key.as_str()).is_none()),
        "没到上限：不在「已经停了」那一格里"
    );
    let retries = whole_library_retry_snapshot().expect("次数账");
    assert_eq!(retries[key.as_str()]["failed_runs"], 2);
    assert_eq!(retries[key.as_str()]["capped"], false);

    // 到上限停。
    assert_eq!(settle_whole_library_failure(dbnum, 1139, 3).await, Record);
    assert_eq!(enqueues(1139), None, "第 3 次失败：到上限，不再排");
    assert_eq!(enqueues(1139), None, "下一个对账周期再问，还是不排");
    let health = batch_failure_snapshot().expect("停着");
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
    let retries = whole_library_retry_snapshot().expect("次数账");
    assert_eq!(retries[key.as_str()]["failed_runs"], 3);
    assert_eq!(retries[key.as_str()]["capped"], true);

    // 解除后能再跑（一）：清账——人工整库重排成了走的是 `Clear` 那一臂；人工执行对数据已追平的库走
    // release_batch_failure（下一条测试），清的是同一页，这里用 reset_batch_failure 代它。
    reset_batch_failure(dbnum);
    assert_eq!(enqueues(1139), Some(0), "清账后稳态补偿又排");
    assert_eq!(
        settle_whole_library_failure(dbnum, 1139, 3).await,
        Untouched,
        "次数从头数：这是第 1 次"
    );

    // 解除后能再跑（二）：再败到上限，这回有人存了新会话（右端到 1140）；数据窗口应用完，稳态补偿照常排。
    assert_eq!(
        settle_whole_library_failure(dbnum, 1139, 3).await,
        Untouched
    );
    assert_eq!(settle_whole_library_failure(dbnum, 1139, 3).await, Record);
    assert_eq!(enqueues(1139), None);
    assert_eq!(enqueues(1140), Some(0), "右端前进：旧账作废");
    assert_eq!(
        settle_whole_library_failure(dbnum, 1140, 3).await,
        Untouched,
        "新一轮从 1 数"
    );

    // 上限 0 = 不限：败多少次都不因为次数停。
    reset_batch_failure(dbnum);
    for _ in 0..8 {
        assert_eq!(
            settle_whole_library_failure(dbnum, 1140, 0).await,
            Untouched
        );
    }
    assert_eq!(enqueues(1140), Some(0));
    reset_batch_failure(dbnum);
}


/// 人工执行对「数据已是最新」的库清账（2026-11-12）：清的是失败账那一页连同整库重排的次数，并说得出清之前
/// 账上有什么（回执要用）；两栏都没有它时什么都不做。三种模型侧的情形各走一遍：次数在数还没停、到上限停了、
/// 失败的根全部判死停了。
#[tokio::test]
async fn releasing_a_library_clears_both_columns_and_says_what_was_there() {
    use DataFailureBooking::{Record, Untouched};
    // 失败账是进程全局的：用自己的 dbnum。
    let dbnum = 996_302;
    let key = dbnum.to_string();
    reset_batch_failure(dbnum);
    assert_eq!(release_batch_failure(dbnum), None, "账上没有它：什么都不做");

    // 整库重排败了一次，还没到上限：没停，只有次数那一栏。
    assert_eq!(
        settle_whole_library_failure(dbnum, 1139, 3).await,
        Untouched
    );
    assert_eq!(
        release_batch_failure(dbnum),
        Some(ReleasedBatchFailure {
            cause: None,
            streak: 0,
            parked: false,
            whole_library_failed_runs: 1,
        })
    );
    assert!(
        whole_library_retry_snapshot().is_none_or(|runs| runs.get(key.as_str()).is_none()),
        "次数清了"
    );

    // 到上限停了：两栏都在，一起清；清完那道闸就开了，次数从头数。
    for _ in 0..2 {
        assert_eq!(
            settle_whole_library_failure(dbnum, 1139, 3).await,
            Untouched
        );
    }
    assert_eq!(settle_whole_library_failure(dbnum, 1139, 3).await, Record);
    assert_eq!(
        release_batch_failure(dbnum),
        Some(ReleasedBatchFailure {
            cause: Some(ParkCause::WholeLibraryRetryLimit),
            streak: 1,
            parked: true,
            whole_library_failed_runs: 3,
        })
    );
    assert!(batch_failure_parked(dbnum, 1139).is_none(), "停跑解除");
    assert!(
        batch_failure_snapshot().is_none_or(|health| health.get(key.as_str()).is_none()),
        "/health.batch_failures 里没有它了"
    );
    assert_eq!(release_batch_failure(dbnum), None, "清过了，再清没有");
    assert_eq!(
        settle_whole_library_failure(dbnum, 1139, 3).await,
        Untouched,
        "次数从头数：这是第 1 次"
    );
    reset_batch_failure(dbnum);

    // 失败的根全部判死停的那一种：没有次数那一栏。
    ParkCause::ModelOnly.record_for_tests(dbnum, 1139, "2 根生成失败（都已判死）");
    assert!(batch_failure_parked(dbnum, 1139).is_some());
    assert_eq!(
        release_batch_failure(dbnum),
        Some(ReleasedBatchFailure {
            cause: Some(ParkCause::ModelOnly),
            streak: 1,
            parked: true,
            whole_library_failed_runs: 0,
        })
    );
    assert!(batch_failure_parked(dbnum, 1139).is_none());
}


/// ADR-094 D1：数据批次失败的阻断只挡肇事库。失败收口与 panic 隔离壳两处都得经
/// [`data_batch_failure_blocker`] 出去——手拼一条 `PhaseBlocker::new(..).with_dbnum(..)` 就是挡整相
/// （那一条挂上协调器之后的行为钉在 `initialization_phase` 的
/// `a_failed_data_batch_blocks_only_its_own_dbnum`）。
#[test]
fn both_data_batch_failure_exits_raise_the_dbnum_scoped_blocker() {
    use crate::data_interface::initialization_phase::DataPhase;
    let blocker = data_batch_failure_blocker(DataPhase::Design, 7997, "AMS", "task-1", "boom");
    assert!(!blocker.blocks_whole_phase(), "只挡本库");
    assert_eq!(blocker.dbnum, Some(7997));
    assert!(blocker.blocks(DataPhase::Design, Some(7997)));
    assert!(!blocker.blocks(DataPhase::Design, Some(8000)));

    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let isolated = source
        .split_once("async fn run_one_batch_isolated(")
        .expect("run_one_batch_isolated 必须存在")
        .1
        .split_once("fn injected_data_batch_failure(")
        .expect("隔离壳之后是 injected_data_batch_failure")
        .0;
    let settled = source
        .split_once("async fn run_one_batch(")
        .expect("run_one_batch 必须存在")
        .1
        .split_once("pub(crate) enum ExplicitFlag")
        .expect("run_one_batch 之后是 ExplicitFlag")
        .0;
    for (name, body) in [
        ("run_one_batch_isolated", isolated),
        ("run_one_batch", settled),
    ] {
        assert!(
            body.contains("data_batch_failure_blocker("),
            "{name} 的失败阻断要经 data_batch_failure_blocker: {body}"
        );
        assert!(
            !body.contains("PhaseBlocker::new("),
            "{name} 不许手拼阶段阻断: {body}"
        );
    }
}


/// 稳态增量只有直写一条路径（ADR-056 P1）。`/health.increment_mode` 那一格曾为监控
/// 切换保留、值只剩 `direct`，2026-09-10 随 ADR-071 S7 一并删掉（plant-ui / ops.html /
/// spec 都不读它）；翻自 `emergency_direct_mode_is_visible_and_does_not_warn_for_baselines`。
///
/// `GEN_MODEL_DIRECT_INCREMENT` 随暂存一起退役（D6）：环境入口、开关解析与
/// 「应急直写已启用」告警都不得再出现——留一个读环境变量的口子就是留一条没人
/// 测的第二路径。
#[test]
fn the_direct_increment_switch_family_stays_retired() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let production = source
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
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
    // 该联动不再需要：直写崩溃丢失落入「指纹失配且无待重放意图」自动重建，
    // 由 aabb_tree::tests::startup_layers_fingerprint_replay_then_rebuild 钉住。
}


/// 执行体与单元生成侧都没有暂存分叉（ADR-056 P1；接替被删的
/// `the_root_lock_closes_before_anything_is_copied_into_staging` /
/// `mutation_roots_resolve_against_the_pre_window_persistent_state` /
/// `staged_settlement_also_clears_pending_rows_this_database_never_recorded` /
/// `staged_fresh_units_join_batch_and_settle_only_in_finalize_tail`——删掉的每条
/// 分叉都换成一条「不含」断言，不是删测试；原则 III）。
///
/// 直写路径的模型前置一律走持久层 durable pending（`drain_non_regen_report` /
/// `drain_post_regen_aabb_report`），生成一律根级 `generate_roots`（D3），收口一律
/// `settle_regen_work` / `clear_regen_work_batch`。任何一处重新按 `active_staging_writes`
/// 分叉，就是第二条模型路径悄悄回来。
#[test]
fn execute_frozen_batch_body_has_no_staging_fork() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let production = source
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;

    let body = production
        .split_once("async fn execute_frozen_batch_body(")
        .expect("batch body")
        .1
        .split_once("fn batch_regen_is_allowed(")
        .expect("batch body boundary")
        .0;
    for forbidden in [
        "active_staging_writes",
        "staging::",
        "let staged",
        "active_staged_finalize_plan",
        "prepare_required_dependencies",
        "post_regen_aabb_targets",
    ] {
        assert!(
            !body.contains(forbidden),
            "执行体不得再有 `{forbidden}`（ADR-056 P1）: {body}"
        );
    }
    // 直写路径的模型前置与补刷就地执行（ADR-072 D5）：计划随 `execute_one_dbnum` 交回，
    // 不再写 pending 行再由本任务领回来。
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
        assert!(
            !body.contains(retired),
            "pending 消费不得回来 `{retired}`: {body}"
        );
    }

    let units = production
        .split_once("\npub(crate) fn unit_joins_regen_batch(")
        .expect("unit generation side")
        .1
        .split_once("\npub(crate) fn render_batch_finished_line")
        .expect("unit generation boundary")
        .0;
    for forbidden in [
        "active_staging_writes",
        "staging::",
        "let staged",
        "source_window",
        "apply_window(",
        "staged_settlement_revision",
        "hold_staged_generation_root",
    ] {
        assert!(
            !units.contains(forbidden),
            "单元生成侧不得再有 `{forbidden}`（ADR-056 P1）: {units}"
        );
    }
    assert!(
        units.contains("ModelRefreshPolicy::generate_roots_report("),
        "批量重生成必须消费逐根结果，不能把部分失败折成整批错误: {units}"
    );
    // 判不画的管身不是失败（E3D 同样不画），所以它只会从 `tubes_not_drawn` 这一路
    // 出来；不挂进 warnings，整条线索就只剩 failed=0，回执上再也看不见少了哪一节管。
    assert!(
        units.contains("report.tubes_not_drawn.as_deref()") && units.contains("warnings.push("),
        "生成成功但少产了管身时，回执上必须留下点名账: {units}"
    );
    assert!(
        units.contains("crate::options::model_regen_execution_group().max(1)")
            && units.contains("batchable.by_ref().take(group_size)"),
        "初始化工作单也必须按有界 execution group 生成: {units}"
    );
    // 没有 pending 行要收口了（ADR-072 D5）：成败直接进本任务的单元清单。
    for retired in [
        "clear_regen_work_batch",
        "settle_regen_work",
        "task.revision",
    ] {
        assert!(
            !units.contains(retired),
            "pending 收口不得回来 `{retired}`: {units}"
        );
    }
    assert!(!units.contains("回退逐根重试以定位问题根"));

    for gone in [
        "fn hold_staged_model_mutation_roots",
        "fn roots_touched_since",
        "fn staged_settlement_revision",
        "fn staged_commit_metrics",
        "LAST_STAGED_COMMIT",
    ] {
        assert!(
            !production.contains(gone),
            "`{gone}` 随暂存分叉一起退役，不得回来"
        );
    }
}


/// ADR-080 实施约束 7：两条便宜路的优先序定死在代码里、不靠调用顺序碰运气——刚体前移在前、
/// 单元级发布在中、整根重算在后；单元级分流只认 `unit_publish` 提示，回退的单元清掉提示交回
/// 整根重算并记原因（D8：回退不静默），走成的记 `Unit` 回执，落库走与刚体路同一条 `persist_republished_roots`。
#[test]
fn transform_precedes_unit_publish_precedes_regen_in_the_worklist() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn run_unit_worklist(")
        .expect("run_unit_worklist")
        .1
        .split_once("fn render_batch_finished_line<")
        .expect("run_unit_worklist end")
        .0;
    let transform = body
        .find("run_rigid_motion_units(")
        .expect("rigid-motion stage");
    let unit = body
        .find("run_unit_publish_units(")
        .expect("unit-level publish stage");
    let regen = body.find("generate_roots_report(").expect("regen stage");
    assert!(
        transform < unit && unit < regen,
        "顺序必须是 transform → unit → regen（实施约束 7）"
    );
    assert!(
        body.contains(".partition(|task| task.unit_publish.is_some())"),
        "单元级分流只认 unit_publish 提示"
    );
    assert!(
        body.contains("result.unit_fallback_reason = Some(reason.clone());"),
        "回退原因要落到回执上"
    );

    let stage = source
        .split_once("async fn run_unit_publish_units(")
        .expect("unit stage")
        .1
        .split_once("async fn run_unit_worklist(")
        .expect("unit stage end")
        .0;
    assert!(
        stage.contains(
            "republish_roots_by_unit_delta_from_window(dbnum, base_sesno, sesno as u32, &units)"
        ),
        "单元级执行体以本窗的基线 S 与目标 T 被叫到"
    );
    assert!(stage.contains("kind: UnitKind::Unit,"));
    assert!(
        stage.contains("task.unit_publish = None;"),
        "回退的单元清掉提示再交回整根重算"
    );
    assert!(
        stage.contains(
            "persist_republished_roots(env, dbnum, &landed_roots, task_rooms.as_deref())"
        ),
        "落库与刚体路同一条，且共用本任务那台房间计算器"
    );
    assert!(
        !stage.contains("records_of_root(") && !stage.contains("manifest_hash("),
        "分流层不读投影、不自己算章"
    );
}


/// 源码钉（一任务一台，ADR-073 D1 / D12，B/T1）：单元工作单只用执行体传进来的那台房间计算器——
/// 冻不出（`Unavailable`）在入口就把全部单元按 D2 记失败、账本记同一句，早于刚体 / 单元 / 整根三路；
/// 批量重生成与逐根重试都把 `task_rooms` 传给生成，函数体里不许自己再 `frozen_room_calculator()`。
#[test]
fn the_unit_worklist_uses_the_task_room_calculator_and_fails_fast_when_it_is_unavailable() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    let body = source
        .split_once("async fn run_unit_worklist(")
        .expect("worklist")
        .1;
    let end = body
        .find("\n}\r\n")
        .or_else(|| body.find("\n}\n"))
        .expect("函数总有结尾");
    let body = &body[..end];
    let unavailable = body.find("rooms.unavailable()").expect("冻不出在入口判");
    let marked = body[unavailable..]
        .find("mark_generation_failed(")
        .expect("每根账本记同一句原因");
    let call = &body[unavailable + marked..];
    let call = &call[..call.find(");").expect("调用收尾")];
    assert!(
        call.contains("reason,") && call.contains("FailureEvidence::Circumstance"),
        "冻不出计算器是任务的事，不攒这根的连败: {call}"
    );
    let transform = body
        .find("run_rigid_motion_units(")
        .expect("rigid-motion stage");
    assert!(
        unavailable < transform && unavailable + marked < transform,
        "冻不出的判死早于三路分流: {body}"
    );
    assert!(
        body.contains("return (results, true);"),
        "判死后 settlement_failed = true 直接返回"
    );
    let take = body
        .find("let task_rooms = rooms.frozen().cloned();")
        .expect("只从执行体传进来的那台取");
    assert!(unavailable < take && take < transform);
    let regen = body.find("generate_roots_report(").expect("regen stage");
    let regen_call = &body[regen..regen + body[regen..].find(".await").expect("调用有尽头")];
    assert!(
        regen_call.contains("task_rooms.clone()"),
        "批量重生成把本任务那一台传给 generate_roots_report: {regen_call}"
    );
    assert_eq!(
        body.matches("task_rooms.clone()").count(),
        2,
        "批量重生成与逐根重试各传一次: {body}"
    );
    assert!(
        !body.contains("frozen_room_calculator()"),
        "单元工作单不许自己冻计算器（一任务一台）"
    );
    let single = source
        .split_once("async fn run_single_unit(")
        .expect("single unit")
        .1;
    let single_end = single
        .find("\n}\r\n")
        .or_else(|| single.find("\n}\n"))
        .expect("函数总有结尾");
    let single = &single[..single_end];
    assert!(
        single.contains("generate_unit_model_with_rooms(mgr, &task.root_refno, rooms)"),
        "逐根重试同样用任务那一台: {single}"
    );
    let cheap_paths = source
        .split_once("async fn persist_republished_roots(")
        .expect("cheap-path persist")
        .1
        .split_once("async fn run_unit_worklist(")
        .expect("cheap-path stages end")
        .0;
    assert!(
        !cheap_paths.contains("frozen_room_calculator()"),
        "刚体前移 / 单元级发布 / persist_republished_roots 都共用任务那一台，不许自己再冻计算器: {cheap_paths}"
    );
    assert_eq!(
        cheap_paths
            .matches(
                "persist_republished_roots(env, dbnum, &landed_roots, task_rooms.as_deref())"
            )
            .count(),
        2,
        "刚体前移与单元级发布两处落库都把本任务那一台房间计算器传给 persist_republished_roots: {cheap_paths}"
    );
}


/// GitHub #71：单元回执的房间「后」要在任务等到 durable ACK 之后拍。刚体前移 / 单元级发布的房间边由 write-behind
/// 刷盘时重算落库，`run_unit_worklist` 收尾那一刻库上还是旧边——那里只许拍「前」；「后」由 `snapshot_rooms_after`
/// 在 `execute_frozen_batch` 的栅栏（`await_units_durable`）与房间重算之后、收尾那一笔之前补，拍不到就连「前」一起摘。
#[test]
fn the_rooms_after_snapshot_is_taken_after_the_durable_fence() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    let worklist = source
        .split_once("async fn run_unit_worklist(")
        .expect("worklist")
        .1
        .split_once("fn render_batch_finished_line<")
        .expect("worklist end")
        .0;
    assert_eq!(
        worklist.matches("unit_room_snapshot::snapshot_on(").count(),
        1,
        "单元工作单里只拍房间的「前」"
    );
    assert!(
        !worklist.contains("rooms_after ="),
        "「后」不在单元工作单收尾时拍（#71）"
    );
    let body = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch")
        .1;
    let fence = body
        .find("await_units_durable(registry, job, &result.units)")
        .expect("栅栏");
    let recompute = body.find("run_room_recompute(").expect("房间重算");
    let after = body
        .find("snapshot_rooms_after(env, &mut result.units)")
        .expect("刷盘后拍「后」");
    let task_end = body.find("commit_task_end_on(").expect("收尾那一笔");
    assert!(
        fence < recompute && recompute < after && after < task_end,
        "顺序必须是 栅栏 → 房间重算 → 拍「后」 → 收尾那一笔"
    );
    let helper = source
        .split_once("async fn snapshot_rooms_after(")
        .expect("helper")
        .1;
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


/// GitHub #88：栅栏之后的两段（拍房间「后」、设备派生量）各有阶段名，设备派生量带期限、进度与心跳。
/// 以前它们沿用 `durable_pending`、没有进度：7997 整库 ModelOnly 的面板停在「刷盘 6772/6772」，看着像
/// 栅栏卡死，实际卡在设备派生量，20 分钟以上没有任何信号，后面排队的任务一起挂住。
#[test]
fn the_stages_after_the_durable_fence_report_themselves_and_equip_derived_has_a_budget() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    let body = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch")
        .1;
    let fence = body
        .find("await_units_durable(registry, job, &result.units)")
        .expect("栅栏");
    let rooms_after_stage = body
        .find("registry.set_stage(&job.task_id, \"rooms_after\")")
        .expect("拍「后」有自己的阶段名");
    let rooms_after = body
        .find("snapshot_rooms_after(env, &mut result.units)")
        .expect("拍「后」");
    let equip = body
        .find("refresh_equip_derived(registry, job, &mut result)")
        .expect("设备派生量拿得到登记表与任务");
    let task_end = body.find("commit_task_end_on(").expect("收尾那一笔");
    assert!(
        fence < rooms_after_stage
            && rooms_after_stage < rooms_after
            && rooms_after < equip
            && equip < task_end,
        "顺序必须是 栅栏 → 换阶段名 rooms_after → 拍「后」 → 设备派生量 → 收尾那一笔"
    );
    let helper = source
        .split_once("async fn refresh_equip_derived(")
        .expect("helper")
        .1
        .split_once("\npub(crate) fn equip_derived_budget(")
        .expect("helper end")
        .0;
    assert!(
        helper.contains("registry.set_stage(&job.task_id, \"equip_derived\")"),
        "设备派生量有自己的阶段名"
    );
    assert!(
        helper.contains("deadline: Some(started + budget)"),
        "设备派生量带期限"
    );
    assert!(
        helper.contains("\"equip_derived\",") && helper.contains("beat();"),
        "每算完一个目标喊一次进度、打一次心跳"
    );
    assert!(
        helper.contains("whole_library_model_only(job)"),
        "整库 ModelOnly 按整库口径算"
    );
    assert!(
        helper.contains("note_equip_derived_run(run)"),
        "每一轮都记进 /health.equip_derived"
    );
}


/// 并进批量重生成的只有「首次尝试 + 可解析 refno」的单元；失败过的走逐根路径，
/// 让它的错误自己说出口。「带 durable revision」那一格随 pending 表退了（ADR-072 D5）。
#[test]
fn only_fresh_parseable_units_join_the_batch() {
    assert!(unit_joins_regen_batch(&unit_task(0, "16777216/5")));
    assert!(!unit_joins_regen_batch(&unit_task(1, "16777216/5")));
    assert!(!unit_joins_regen_batch(&unit_task(0, "not-a-refno")));
}


/// 几路来的交付单元并成一张工作单：同根只留一条、`source_end_sesno` 取最新、属主与
/// 刚体前移提示由带着它们的那一条补上；输出按 `(dbnum, root)` 升序。
#[test]
fn the_worklist_merges_units_by_root_and_keeps_the_richest_state() {
    let planner = UnitTask {
        source_end_sesno: 40,
        ..unit_task(0, "16777216/5")
    };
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
    assert_eq!(
        merged[1].new_owner.as_deref(),
        Some("16777216/2"),
        "本窗解出来的属主补进规划器那条空白"
    );
}


/// 稳态与基线批次走同一条执行路径（ADR-056 P1；翻自
/// `steady_state_batches_default_to_kv_mem_staging`）：执行入口只剩收口预检、
/// 路由追踪、执行体调用与余量重排，没有按 `start_sesno` 分叉的第二条路径。
#[test]
fn steady_state_batches_take_the_direct_path() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let executor = source
        .split_once("async fn execute_frozen_batch(")
        .expect("batch executor")
        .1
        .split_once("\npub(crate) fn window_remainder_batch(")
        .expect("executor boundary")
        .0;
    assert!(
        !executor.contains("job.start_sesno > 1"),
        "执行入口不得再按 start_sesno 分叉出第二条路径: {executor}"
    );
    assert!(
        executor.contains("\"route\": \"direct\""),
        "冻结点路由追踪只剩 direct 一个值: {executor}"
    );
    let preflight = executor
        .find("desi_finalize_preflight_on(env.db)")
        .expect("DESI 收口预检仍在执行入口");
    let body = executor
        .find("execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings).await")
        .expect("执行体调用");
    assert!(preflight < body, "预检必须先于执行体: {executor}");
}


/// issue #12：完成行必须自带「哪次增量（sesno 窗口）+ 什么时候完成（墙钟）」。
///
/// 此前完成行只有 dbnum / task / 状态，全程只报耗时毫秒：在 E3D 里 SAVEWORK
/// 的人对着控制台，分不清屏幕上这批日志对应哪次保存，也无从判断自己这次
/// 增量有没有被检测到。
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

    // 调用点也得守住：run_one_batch 的收尾必须经这个渲染器出去，退回手写
    // println 会把窗口或墙钟悄悄丢掉。
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn run_one_batch(")
        .expect("run_one_batch 必须存在")
        .1
        .split_once("pub(crate) enum ExplicitFlag")
        .expect("run_one_batch 之后是 ExplicitFlag")
        .0;
    assert!(
        body.contains("render_batch_finished_line("),
        "完成行必须经 render_batch_finished_line 渲染: {body}"
    );
}


/// GitHub #69：完成行后面紧跟分步账——一步一格、顺序即执行顺序，被挤掉的步数与没走完的步都要说。
#[test]
fn the_steps_line_lists_every_step_in_order() {
    let step = |name: &str, ms: u64, ok: bool| crate::data_interface::task_registry::TaskStep {
        name: name.to_string(),
        at: "2026-10-25T15:31:09+08:00".to_string(),
        ms,
        ok,
    };
    assert_eq!(
        render_batch_steps_line(
            8191,
            "db-20261025-153109-000003",
            &[
                step("data_parse", 27, true),
                step("room_reference", 9800, true),
                step("task_end", 14, false),
            ],
            0
        ),
        "[增量] 分步耗时 task=db-20261025-153109-000003 dbnum=8191 data_parse=27ms room_reference=9800ms task_end=14ms(未走完)"
    );
    assert_eq!(
        render_batch_steps_line(8191, "t", &[step("commit", 5, true)], 2),
        "[增量] 分步耗时 task=t dbnum=8191 前2步被挤掉 commit=5ms"
    );
    assert_eq!(
        render_batch_steps_line(8191, "t", &[], 0),
        "[增量] 分步耗时 task=t dbnum=8191 无阶段记录"
    );

    // 调用点：分步账必须紧跟在完成行之后（同一段 run_one_batch 收尾）。
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn run_one_batch(")
        .expect("run_one_batch 必须存在")
        .1
        .split_once("pub(crate) enum ExplicitFlag")
        .expect("run_one_batch 之后是 ExplicitFlag")
        .0;
    let finished = body.find("render_batch_finished_line(").expect("完成行");
    let steps = body.find("render_batch_steps_line(").expect("分步账行");
    assert!(finished < steps, "分步账必须紧跟在完成行之后");
}


/// 失败批次必须在控制台上自己说出原因。
///
/// 回退到「见本批回执」就等于要求现场能打 HTTP——2026-08-27 的 SYST 8191
/// 现场恰恰不能：屏幕上阶段行齐全、`状态=failed` 也在，唯独没有那一句，而
/// 收集口十几个硬失败出口只能靠那一句分辨。
#[test]
fn a_failed_batch_says_why_on_the_console() {
    // 收集口硬失败的真实形状：`manual_update` 的 `读取增量数据失败: {e}` 套
    // `NetWindowError` 的 `dabacon 窗口在 {阶段} 阶段不完整: {source:#}`，内层
    // 是那个出口自己的原话（这条取 `collect_net_window` 的冻结会话校验）。8191
    // 那次的原话没有任何人拿到过——本次改动要的正是下次能拿到，所以这里钉的是
    // 格式，不冒充一句现场记录。
    let lines = render_failure_reason_lines(
        8191,
        "db-20260827-114844-000000",
        Some(
            "读取增量数据失败: dabacon 窗口在 冻结会话校验 阶段不完整: \
             窗口终点 37 与快照冻结会话 36 不一致",
        ),
        &[],
        &[],
    );
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains("来源=result.batch.message") && lines[0].contains("冻结会话校验"),
        "{:?}",
        lines[0]
    );

    // batch 缺席（冻结重扫就失败）：回落到 warnings，并且说清这一句的出处——
    // 两个来源的权威性不一样，混成一句会让人把口径标注当成错误。
    let fallback = render_failure_reason_lines(
        8191,
        "t",
        None,
        &[],
        &["冻结批次重扫失败: 文件身份与冻结 token 不一致".to_string()],
    );
    assert!(fallback[0].contains("warnings.last()"), "{:?}", fallback[0]);
    assert!(fallback[0].contains("文件身份"), "{:?}", fallback[0]);

    // 一条都没有仍要留一行：静默失败比错误的原因更难查。
    let empty = render_failure_reason_lines(8191, "t", None, &[], &[]);
    assert_eq!(empty.len(), 1);
    assert!(empty[0].contains("引擎缺陷"), "{:?}", empty[0]);
}


/// GitHub #154：只跑模型的任务没有数据批次的消息，根失败、还在按退避重试时告警里也没有这件事——
/// 「为什么败」只在单元清单里。摘要点名前三根（根、noun、错误原话），多的报个数；同一句错误不重复抄；
/// 一根失败的都没有就没有摘要。
#[test]
fn failed_roots_are_summarised_by_root_and_error() {
    let failed = |root: &str, noun: &str, message: Option<&str>| ModelUnitResult {
        noun: noun.into(),
        message: message.map(str::to_string),
        ..unit(root, UnitGenStatus::Failed)
    };

    assert_eq!(failed_roots_summary(&[]), None);
    assert_eq!(
        failed_roots_summary(&[unit("24384/1", UnitGenStatus::Generated)]),
        None,
        "都生成成了：没有摘要"
    );

    // 现场那个形状：整库重排里一根失败，其余都成了。
    let one = [
        unit("24384/1", UnitGenStatus::Generated),
        failed("24384/7", "EQUI", Some("manifold boolean failed")),
        unit("24384/9", UnitGenStatus::Generated),
    ];
    assert_eq!(
        failed_roots_summary(&one).as_deref(),
        Some("1 根没生成成：24384/7（EQUI）：manifold boolean failed")
    );

    // 多了：点名前三根，其余报个数；与上一根同一句错误的不重复抄。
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
    assert!(
        !failed_roots_summary(&many[..3]).unwrap().contains("另有"),
        "正好三根时不该冒出「另有 0 根」"
    );

    // 错误原话太长就截断并留记号；换行压成一行（控制台那一行不许被撑成几行）；没有 noun、没留下错误的
    // 也说得出来。
    let long = "e".repeat(FAILED_ROOT_ERROR_CHARS + 50);
    let odd = [
        failed("24384/7", "", Some(long.as_str())),
        failed("24384/8", "BRAN", Some("第一行\n  第二行")),
        failed("24384/9", "BRAN", None),
    ];
    let summary = failed_roots_summary(&odd).unwrap();
    assert!(
        summary.contains(&format!(
            "24384/7：{}…；",
            "e".repeat(FAILED_ROOT_ERROR_CHARS)
        )),
        "{summary}"
    );
    assert!(
        summary.contains("24384/8（BRAN）：第一行 第二行；"),
        "{summary}"
    );
    assert!(
        summary.ends_with("24384/9（BRAN）：没有留下错误信息"),
        "{summary}"
    );
    assert!(!summary.contains('\n'), "{summary}");
}


/// GitHub #154：只跑模型的任务根失败时，控制台的失败原因行说的是哪个根、什么错，出处写明是单元清单；
/// 「引擎缺陷」那一句只留给真的什么都没有的时候。落盘记录与控制台念同一句（同一个函数）。
#[test]
fn a_model_only_failure_names_the_failed_roots_instead_of_blaming_the_engine() {
    // 回放用例 `t4-whole-library-retry-limit` 第三次失败的形状：测试钩让指定的根必败，别的根都成了，
    // 告警是空的——此前这一行是「来源=无 … 引擎缺陷」。
    let units = [
        unit("24384/1", UnitGenStatus::Generated),
        ModelUnitResult {
            message: Some("AIOS_TEST_FAIL_ROOTS".into()),
            ..unit("24384/7", UnitGenStatus::Failed)
        },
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

    // 同一条用例前两次失败的形状：回执里带着别的根的生成标注（现场是几十条「未产管」）。此前原因行取的是
    // 其中最后一条——把一条管段标注说成了失败原因。有失败的根时它不抢这一句，照旧列在伴随告警里。
    let noted = ["dbnum=7997: 未产管=1（misaligned=1：24384/22593#0）".to_string()];
    let lines = render_failure_reason_lines(7997, "t", None, &units, &noted);
    assert!(
        lines[0].contains("来源=result.units") && lines[0].contains("24384/7（EQUI）"),
        "{lines:?}"
    );
    assert!(
        lines[1].contains("伴随告警") && lines[1].contains("未产管=1"),
        "{lines:?}"
    );

    // 数据批次自己的原话仍排第一；单元都成了的失败照旧取告警的最后一条。
    let (reason, from) = failure_reason(Some("读取增量数据失败: boom"), &units, &noted);
    assert_eq!(
        (reason.as_str(), from),
        ("读取增量数据失败: boom", "result.batch.message")
    );
    let (reason, from) = failure_reason(None, &units[..1], &noted);
    assert!(
        from.starts_with("warnings.last()") && reason.contains("未产管=1"),
        "{reason} / {from}"
    );
    let (reason, from) = failure_reason(None, &units, &[]);
    assert_eq!(
        (reason.as_str(), from),
        (
            "1 根没生成成：24384/7（EQUI）：AIOS_TEST_FAIL_ROOTS",
            "result.units（没生成成的根）"
        )
    );
}


/// GitHub #154：整库重排连败到上限停下时，失败账上的那句话（`/health.batch_failures.<dbnum>.reason`、
/// 阶段阻断、落盘记录）要带出最近一次败在哪个根、什么错——此前「最近一次」后面恒是兜底话
/// 「数据批次未完整收口」。没到上限的那几次，次数账（`/health.whole_library_retries`）的那一句同样点名。
#[tokio::test]
async fn the_whole_library_stop_says_which_root_failed_and_why() {
    use crate::data_interface::batch_queue::BatchIntent::ModelOnly;
    // 失败账是进程全局的：用自己的 dbnum，别和别的测试互清。
    let dbnum = 996_311;
    reset_batch_failure(dbnum);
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
    // 只跑模型的任务：根失败、还在按退避重试，告警是空的。
    let sentence = ledger_failure_sentence(dbnum, ModelOnly, &units, &[]);
    assert_eq!(
        sentence,
        "1 根没生成成：24384/7（BRAN）：db 7004 会话 3 的索引里没有 15196/40431"
    );

    for failed_runs in 1..=2 {
        let run = note_whole_library_failure_with_limit(dbnum, 1139, &sentence, 3);
        assert!(run.failed_runs == failed_runs && !run.capped());
    }
    let retries = whole_library_retry_snapshot().expect("次数账");
    assert_eq!(
        retries[key.as_str()]["reason"],
        sentence.as_str(),
        "还在自动重试的那几次也点名"
    );

    let run = note_whole_library_failure_with_limit(dbnum, 1139, &sentence, 3);
    let (booking, cause) = capped_booking(DataFailureBooking::Untouched, ModelOnly, Some(&run));
    assert_eq!(
        (booking, cause),
        (
            DataFailureBooking::Record,
            ParkCause::WholeLibraryRetryLimit
        )
    );
    let message = whole_library_cap_message(dbnum, run, &sentence);
    note_batch_failure(
        dbnum,
        1139,
        &message,
        cause,
        crate::data_interface::initialization_phase::DataPhase::Design,
    )
    .await;

    let health = batch_failure_snapshot().expect("停着");
    let reason = health[key.as_str()]["reason"].as_str().expect("reason");
    assert!(
        reason.contains(
            "最近一次：1 根没生成成：24384/7（BRAN）：db 7004 会话 3 的索引里没有 15196/40431。解除："
        ),
        "停下来的那句话要带出哪个根、什么错: {reason}"
    );
    assert!(!reason.contains("数据批次未完整收口"), "{reason}");
    reset_batch_failure(dbnum);

    // 有失败的根时，排在后面的不相干告警不抢这一句。
    let noted = ["读取批次终态的双水位判决失败（不影响已提交数据）: timeout".to_string()];
    assert_eq!(
        ledger_failure_sentence(dbnum, ModelOnly, &units, &noted),
        sentence
    );
    // 一根失败的都没有（败在规划、收尾那一笔）：照旧取告警的最后一条；两样都没有才是兜底话。
    let planning = ["模型恢复规划失败: boom".to_string()];
    assert_eq!(
        ledger_failure_sentence(dbnum, ModelOnly, &units[..1], &planning),
        "模型恢复规划失败: boom"
    );
    assert_eq!(
        ledger_failure_sentence(dbnum, ModelOnly, &[], &[]),
        format!("dbnum={dbnum} 数据批次未完整收口")
    );
    // 带数据窗口的任务记进失败账是因为数据窗口没收口：不看单元清单，口径与此前逐字相同。
    use crate::data_interface::batch_queue::BatchIntent::ApplyWindow;
    let data = ["读取增量数据失败: boom".to_string()];
    assert_eq!(
        ledger_failure_sentence(dbnum, ApplyWindow, &units, &data),
        "读取增量数据失败: boom"
    );
    assert_eq!(
        ledger_failure_sentence(dbnum, ApplyWindow, &units, &[]),
        format!("dbnum={dbnum} 数据批次未完整收口")
    );
}


/// 上面三条只有接在 `run_one_batch` 的收口上才算数：失败账的那句话、控制台的原因行、落盘记录，三处都把
/// 本任务的单元清单递进去。
#[test]
fn run_one_batch_hands_the_unit_list_to_all_three_failure_sentences() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn run_one_batch(")
        .expect("run_one_batch 必须存在")
        .1
        .split_once("pub(crate) enum ExplicitFlag")
        .expect("run_one_batch 之后是 ExplicitFlag")
        .0;
    assert!(
        body.contains(
            "ledger_failure_sentence(job.dbnum, job.intent, &result.units, &result.warnings);"
        ),
        "失败账上那句话先看单元清单: {body}"
    );
    let console = body
        .split_once("for line in render_failure_reason_lines(")
        .expect("控制台的原因行")
        .1
        .split_once(") {")
        .expect("实参表有结尾")
        .0;
    assert!(console.contains("&result.units,"), "{console}");
    assert!(
        body.contains("failure_reason(batch_message, &result.units, &result.warnings);"),
        "落盘记录与控制台念同一句: {body}"
    );
}


/// 告警截断：净窗口口径标注一条上百字，整串打出来会把上方的阶段行冲掉，
/// 而阶段行正是判断死在哪一步的依据。截断了就必须报剩余条数与取全的地方。
#[test]
fn accompanying_warnings_are_truncated_but_still_report_the_rest() {
    let warnings = (0..5).map(|i| format!("w{i}")).collect::<Vec<_>>();
    let lines = render_failure_reason_lines(8191, "t", Some("boom"), &[], &warnings);
    assert_eq!(lines.len(), 1 + 3 + 1, "原因 1 行 + 前 3 条 + 剩余提示");
    assert!(lines.last().unwrap().contains("另有 2 条"), "{lines:?}");
    assert!(
        lines.last().unwrap().contains("/api/v1/tasks/t"),
        "截断了就得指出去哪儿取全: {lines:?}"
    );

    let exact = render_failure_reason_lines(8191, "t", Some("boom"), &[], &warnings[..3]);
    assert_eq!(exact.len(), 4, "正好三条时不该冒出「另有 0 条」");
}


/// 调用点守卫：完成行之后必须跟原因行，且成功批次不加料。
///
/// 这条同时钉死那句旧文案——「失败原因见本批回执」与「原因就在下一行」不能
/// 同时为真，留着它就是把人往拿不到的地方指。
#[test]
fn the_finished_line_is_followed_by_the_reason_and_only_for_failures() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn run_one_batch(")
        .expect("run_one_batch 必须存在")
        .1
        .split_once("pub(crate) enum ExplicitFlag")
        .expect("run_one_batch 之后是 ExplicitFlag")
        .0;

    let finished = body
        .find("render_batch_finished_line(")
        .expect("完成行必须在");
    let reason = body
        .find("render_failure_reason_lines(")
        .expect("原因行必须在");
    assert!(finished < reason, "原因行要紧跟完成行之后: {body}");
    assert!(
        body.contains("matches!(state, TaskState::Failed | TaskState::Partial)"),
        "成功批次不得追加原因行: {body}"
    );
    // 未收口那一行必须指向就地打印的原因，而不是把人打发去取回执。断言只圈
    // 那一条 println 的实参——整文件扫描会被讲这段历史的注释自己绊倒。
    let unsettled = source
        .split_once("数据批次未收口")
        .expect("未收口分支必须在")
        .1
        .split_once(");")
        .expect("println 有结尾")
        .0;
    assert!(
        unsettled.contains("原因见下方") && !unsettled.contains("见本批回执"),
        "未收口那一行得指向下方的原因行: {unsettled}"
    );
}


/// 上百个根整串打出来会把前后的阶段行冲掉，截断后仍要报出总量。
#[test]
fn long_root_lists_are_truncated_but_still_report_the_total() {
    let roots = (0..10).map(|i| format!("=1/{i}")).collect::<Vec<_>>();
    assert_eq!(render_roots(&roots[..2]), "=1/0, =1/1");
    assert_eq!(
        render_roots(&roots[..8]),
        "=1/0, =1/1, =1/2, =1/3, =1/4, =1/5, =1/6, =1/7",
        "正好一屏时不该冒出「另有 0 个」"
    );
    assert!(render_roots(&roots).ends_with("…另有 2 个"));
}


/// 接住 panic 之后要能说出「哪儿炸了」。取不出载荷时也得给一句话——任务终态里
/// 只写「panicked」，等于让排查的人回头去 stderr 里大海捞针。
#[test]
fn panic_payloads_become_a_readable_sentence() {
    assert_eq!(panic_message(&"边界越界"), "边界越界");
    assert_eq!(
        panic_message(&String::from("dbnum=7997 解析失败")),
        "dbnum=7997 解析失败"
    );
    // `panic_any` 能扔任意类型，这条路必须有话说而不是空串。
    assert!(!panic_message(&42u8).is_empty());
}


/// 无 live 目标的早退分支必须保持安静，也不得在这里跑探针。
/// 空闲轮必须同时受暂停与上弦两道门管。
///
/// 它们挡的是同一侧但理由不同：`paused` 是运维说「别动数据」，上弦门是
/// `startup_autorun=false` 下「还没人动过这个项目」。只判 `paused` 的话，
/// 冷启动的服务照样会在启动后第一个空闲轮里开始啃持久积压（现场是 2580 个
/// 房间重算目标），而那恰恰是这个默认要避免的事。
///
/// 第三道门是连撞 panic 的停跑（[`IdlePanicLedger`]），它必须**带着复活路径**
/// 一起待在这段循环里：只停不复活的话，一次确定性 panic 就等于永久停摆。
#[test]
fn the_idle_round_needs_both_the_pause_and_the_arming_gate() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn run_batch_worker(")
        .expect("run_batch_worker 必须存在")
        .1
        .split_once("/// 跑一个可能 panic 的阶段")
        .expect("worker 主循环之后是 isolate_panic")
        .0;

    assert!(
        body.contains("!scheduler.is_paused() && scheduler.is_auto_work_armed()"),
        "空闲轮的门必须同时判暂停与上弦: {body}"
    );
    assert!(
        body.contains("&& !parked"),
        "同一句 panic 连撞到上限必须停跑空闲轮: {body}"
    );
    assert!(
        body.contains("idle_panic_ledger().clear_streak()"),
        "停跑必须带复活路径，否则一次确定性 panic 就是永久停摆: {body}"
    );
}


/// 放行的 Meta 行跑完（暂停中的首载 ADR-107、人工重新初始化 ADR-108、启动必做 ADR-110），初始化停在「等重扫」。
/// 空闲轮这一圈不跑时——队列暂停着、进程没上弦（`startup_autorun = false`）、空闲轮连撞 panic 停跑，三种都算
/// ——换阶段的那一轮重扫照做，否则启动卡在「等 Meta → Design 数据清单」；空闲轮在跑时不另做一遍（重扫是
/// 它自己的第一步）；没人要重扫就歇着。
#[test]
fn the_phase_rescan_still_runs_when_the_idle_round_does_not() {
    use LapAfterDrain::{IdleRound, PhaseRescan, Rest};
    // 空闲轮在跑：另外两个条件是什么都不另做重扫。
    for node_rows_wait in [false, true] {
        for rescan_requested in [false, true] {
            assert_eq!(
                lap_after_drain(true, node_rows_wait, rescan_requested),
                IdleRound,
                "空闲轮在跑时不重复做重扫（{node_rows_wait} / {rescan_requested}）"
            );
        }
    }
    // 空闲轮不跑：协调器要重扫就做，不问是因为暂停、没上弦还是停跑。
    assert_eq!(lap_after_drain(false, false, true), PhaseRescan);
    // 三种情形逐个列：空闲轮开没开按主循环里那一句的写法合成（下面钉着那一句）。
    for (what, paused, armed, parked) in [
        ("队列暂停着", true, true, false),
        ("进程没上弦（startup_autorun = false）", false, false, false),
        ("空闲轮连撞 panic 停跑", false, true, true),
        ("三样都占", true, false, true),
    ] {
        let idle_round_open = !paused && armed && !parked;
        assert_eq!(
            lap_after_drain(idle_round_open, false, true),
            PhaseRescan,
            "{what}：协调器要重扫时照做"
        );
        assert_eq!(
            lap_after_drain(idle_round_open, false, false),
            Rest,
            "{what}：协调器没要重扫就不做"
        );
    }
    assert_eq!(
        lap_after_drain(!false && true && !false, false, true),
        IdleRound,
        "三道门都开着：跑空闲轮，重扫是它自己的第一步"
    );
    // 暂停中有节点带出的行在等（Spec 041）：同一个条件。
    assert_eq!(lap_after_drain(false, true, false), PhaseRescan);
    assert_eq!(lap_after_drain(false, true, true), PhaseRescan);
    // 没人要重扫：歇着，等下一次唤醒。
    assert_eq!(lap_after_drain(false, false, false), Rest);

    // 接线：主循环把三道门、节点行、协调器的重扫请求交给这个判定；重扫请求只看不取（取走留给重扫本身），
    // 而且不再挂在「暂停」上——没上弦的站点启动时也要换阶段。
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let main_loop = source
        .split_once("async fn run_batch_worker(")
        .expect("run_batch_worker 必须存在")
        .1
        .split_once("/// 队列排空之后，worker 这一圈做什么")
        .expect("worker 主循环之后是 LapAfterDrain")
        .0;
    let call = main_loop
        .split_once("lap_after_drain(")
        .expect("主循环用这个判定")
        .1
        .split_once(");")
        .expect("调用收口")
        .0;
    assert!(
        call.contains("idle_round_open")
            && call.contains("scheduler.node_rows_wait_under_pause()")
            && call.contains(".rescan_requested()"),
        "三个条件都要交进去: {call}"
    );
    assert!(
        main_loop.contains(
            "let idle_round_open = !scheduler.is_paused() && scheduler.is_auto_work_armed() && !parked;"
        ),
        "空闲轮开没开 = 没暂停、已上弦、没停跑: {main_loop}"
    );
    assert!(
        !main_loop.contains("take_rescan_requested"),
        "主循环只看不取: {main_loop}"
    );
    assert!(
        !main_loop.contains("scheduler.is_paused()\n            &&"),
        "换阶段重扫不再只认暂停: {main_loop}"
    );
    assert_eq!(
        main_loop
            .matches("isolate_panic(rescan_for_phase_or_scope(&mgr))")
            .count(),
        1,
        "空闲轮之外的换阶段重扫只写一处"
    );
}


/// Spec 041：队列暂停时节点带出的行也要走得动。换阶段靠重扫，主循环在「暂停且有带标记的行在等」时
/// 调与空闲轮同一个重扫函数（重扫只写一份）；截断窗口的余量行继承标记。
#[test]
fn node_rows_keep_moving_under_pause() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let main_loop = source
        .split_once("async fn run_batch_worker(")
        .expect("run_batch_worker 必须存在")
        .1
        .split_once("/// 跑一个可能 panic 的阶段")
        .expect("worker 主循环之后是 isolate_panic")
        .0;
    assert!(
        main_loop.contains("scheduler.node_rows_wait_under_pause()")
            && main_loop.contains("isolate_panic(rescan_for_phase_or_scope(&mgr))"),
        "暂停且有带标记的行在等时也要做阶段重扫: {main_loop}"
    );
    assert_eq!(
        lap_after_drain(false, true, false),
        LapAfterDrain::PhaseRescan,
        "暂停且有带标记的行在等：做换阶段重扫"
    );

    let idle = source
        .split_once("async fn idle_round(")
        .expect("idle round")
        .1
        .split_once("/// 一个空闲轮消化完这一页之后的处置")
        .expect("idle round boundary")
        .0;
    assert!(idle.contains("rescan_for_phase_or_scope(mgr).await;"), "空闲轮第一步");
    assert!(
        !idle.contains("take_rescan_requested"),
        "重扫只在共用函数里写一份: {idle}"
    );

    let requeue = source
        .split_once("fn requeue_window_remainder(")
        .expect("余量回排")
        .1
        .split_once("\npub(crate) fn failed_window_result(")
        .expect("余量回排之后是 failed_window_result")
        .0;
    let enqueue = requeue.find(".enqueue(registry, &found, false)").expect("余量入队");
    let inherit = requeue
        .find("inherit_node_origin(registry, job.dbnum)")
        .expect("余量行继承标记");
    assert!(enqueue < inherit, "先排回余量，再把标记带给它");
}


/// 空闲轮消化失败时不能自我唤醒——那会把持续性故障变成热循环。
///
/// `wake()` 是 `Notify::notify_one()`：无等待者时它存下一个 permit，于是主循环
/// 紧接着的 `wait_for_work(IDLE_WAKE)` 立刻返回。失败路径上照发的话，
/// SurrealDB 不可达这类持续故障下，worker 会以查询延迟为周期空转，每圈打一行
/// 「空闲模型积压消化失败」，而 30 秒的 `IDLE_WAKE` 退避形同虚设。
#[test]
fn a_failed_idle_round_backs_off_instead_of_waking_itself() {
    assert!(!wakes_immediately(idle_outcome(true, false, false, 0)));
    assert!(!wakes_immediately(idle_outcome(true, false, true, 3)));
    assert!(!wakes_immediately(idle_outcome(false, true, true, 0)));
    assert!(!wakes_immediately(IdleOutcome::Settled));
    assert!(wakes_immediately(idle_outcome(false, false, true, 0)));

    // 调用点也得守住：`wake()` 只能出现一次，且必须在 `wakes_immediately` 门后。
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn idle_round(")
        .expect("idle_round 必须存在")
        .1
        .split_once("/// 一个空闲轮消化完这一页之后的处置")
        .expect("idle_round 之后是 IdleOutcome 的定义")
        .0;
    assert_eq!(
        body.matches(".wake()").count(),
        1,
        "空闲轮只该有一处唤醒，且归 wakes_immediately 管: {body}"
    );
    assert!(
        body.contains("if wakes_immediately(outcome) {"),
        "唤醒必须由 wakes_immediately 把门: {body}"
    );
}


#[test]
fn failed_non_regen_work_blocks_the_batch_regen_worklist() {
    assert!(batch_regen_is_allowed(false));
    assert!(!batch_regen_is_allowed(true));
}


/// GitHub #69：Meta 批次（SYST 等）没有模型工作，开工前不对齐房间参照、不冻计算器、不查欠账——否则同一次
/// SAVEWORK 连带的 SYST 批次排在设计库窗口前头时，会替设计库付那次常驻房间模型重建（8023 实测 10.4 s）。
/// 三处都得过同一道 `room_half` 门；设计库与目录库照旧走。
#[test]
fn meta_batches_skip_the_room_half() {
    assert!(room_half_applies(false, "DESI"));
    assert!(room_half_applies(false, "ISOD"));
    assert!(room_half_applies(false, "CATA"));
    for meta in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB", "syst"] {
        assert!(!room_half_applies(false, meta), "{meta}");
    }
    assert!(!room_half_applies(true, "DESI"));

    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn execute_frozen_batch_body(")
        .expect("batch body")
        .1
        .split_once("fn batch_regen_is_allowed(")
        .expect("batch body boundary")
        .0;
    let gate = body
        .find("let room_half = room_half_applies(defer_model_phase, &job.db_type);")
        .expect("room_half 门");
    assert_eq!(
        body.matches("if room_half {").count(),
        3,
        "对齐 / 冻计算器 / 查欠账三处都要过 room_half 门"
    );
    for gated in [
        "refresh_room_reference_before_task(job.dbnum)",
        "TaskRoomCalculator::freeze()",
        "durable_alignment(job.dbnum, rooms.generation())",
    ] {
        let at = body.find(gated).unwrap_or_else(|| panic!("{gated}"));
        assert!(at > gate, "{gated} 必须在 room_half 门之后");
    }
}


#[test]
fn committed_dbnum_task_runs_model_phase_inline() {
    assert!(!model_phase_is_deferred(true, true));
    assert!(model_phase_is_deferred(false, true));
    assert!(model_phase_is_deferred(true, false));

    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn execute_frozen_batch_body(")
        .expect("batch body")
        .1
        .split_once("fn batch_regen_is_allowed(")
        .expect("batch body boundary")
        .0;
    assert!(!body.contains("job.epoch_id > 0"));
    let production = source
        .split_once("#[cfg(test)]")
        .map_or(source, |(production, _)| production);
    assert!(!production.contains("initialization_defers_model_phase"));
}


/// issue #16 的护栏钉在源码结构上：DESI 收口预检必须挡在一切执行工作之前——
/// 拖到收口才发现确定性缺失，等于整批白跑后无声卡死，且预检失败必须以 eprintln
/// 打到控制台（log::error 在 enable_log=false 默认配置下整个被丢弃）。
/// 写回滞留那一半随 kv-mem 暂存写回退役（ADR-056 P1）。
#[test]
fn issue16_preflight_and_stall_visibility_are_pinned() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch 必须存在")
        .1
        .split_once("\npub(crate) fn window_remainder_batch(")
        .expect("executor boundary")
        .0;

    let preflight_at = body
        .find("desi_finalize_preflight_on(")
        .expect("DESI 批次执行前必须预检收口硬前置");
    let execute_at = body
        .find("execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings).await")
        .expect("执行体调用必须存在");
    assert!(preflight_at < execute_at, "预检必须先于执行体");

    let preflight_block = &body[preflight_at..execute_at];
    assert!(
        preflight_block.contains("eprintln!(\"{message}\")"),
        "预检失败必须打到控制台（log::error 在 enable_log=false 时会被丢弃）: {preflight_block}"
    );
}


/// 隔离壳的本分：panic 到此为止，换成一句话交给调用方。
///
/// 它兜住的是「一次 panic 让队列永久没有消费者」——`ensure_batch_worker` 的
/// `OnceLock` 保证本进程不会再起第二个 worker，所以这层壳漏一次就是永久停摆。
#[tokio::test]
async fn a_panicking_stage_is_caught_instead_of_unwinding_out() {
    assert_eq!(isolate_panic(async { 7 }).await, Ok(7));

    // 默认 hook 会把这次 panic 打到 stderr，测试输出里出现回溯是预期的。
    let caught = isolate_panic(async { panic!("模型生成炸了") }).await;
    assert_eq!(caught, Err("模型生成炸了".to_string()));

    // 接住之后本任务还活着：worker 主循环正是靠这一点继续取下一条。
    assert_eq!(isolate_panic(async { 8 }).await, Ok(8));
}


/// 同一句 panic 连撞到上限就停跑空闲轮。
///
/// 现场 2026-08-08 那份日志里同一句越界刷了 46 次、间隔正好一个 `IDLE_WAKE`：
/// 确定性 panic 每 30 秒重演一次，而这条路上没有任何计数——队列行那套
/// `MAX_ATTEMPTS` → 死信管不到被 `isolate_panic` 接住的 panic。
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


/// 换一句 panic 是另一个故障，连撞计数从头算；累计数照涨。
#[test]
fn a_different_idle_panic_restarts_the_streak() {
    let mut ledger = IdlePanicLedger::new();
    for _ in 0..MAX_ATTEMPTS {
        ledger.record("index 172 out of range", "t1");
    }
    assert!(ledger.parked());

    assert_eq!(ledger.record("sending into a closed channel", "t2"), 1);
    assert!(!ledger.parked(), "新故障不该继承上一个的连撞计数");
    assert_eq!(
        ledger.first_at.as_deref(),
        Some("t2"),
        "首次时刻跟着新故障走"
    );
}


/// 跑过一个真实批次就复活，但账本上的累计数与最近一次要留着给人看。
///
/// 对齐队列行「来了更新的会话就归零」：停跑的代价是房间收敛与范围重扫一起停，
/// 没有复活路径的话，一次确定性 panic 就等于永久停摆——那正是这个提交在别处
/// 刚拆掉的屏障形状。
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
    assert_eq!(
        ledger.total,
        u64::from(MAX_ATTEMPTS),
        "累计数是给人看的账，不能被复活抹掉"
    );
    assert_eq!(ledger.last_at.as_deref(), Some("t"));
}


/// 任务在飞锁的接线：`execute_frozen_batch` 在写入标记之前拿锁、持到函数返回。清理撞上它回 busy 的
/// 行为由 `projection_removal_contract` 钉着；整条任务这里跑不起来，只钉「任务确实拿了这把锁、在写库之前」。
#[test]
fn the_task_takes_its_in_flight_lock_before_the_write_marker() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let (_, task) = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch");
    let lock = task
        .find("let _task_in_flight = lock_dbnum_task(job.dbnum).await;")
        .expect("任务在飞锁");
    let marker = task
        .find("write_state::mark_writing_on(")
        .expect("写入标记");
    assert!(lock < marker, "任务在飞锁要在写入标记之前拿");
}


/// GitHub #170：模型水位为 0、数据水位 > 0（含整库重排连败到上限停下之后）来了新会话时，
/// 数据批次的模型窗口必须从数据水位起算，不得去打开库文件里不存在的会话 0；数据批次收口后
/// 由连续性闸保持 `model_sesno = 0`、不清成 `data_batch` 停跑，整库重排交回稳态补偿。
#[tokio::test]
async fn a_new_session_after_the_whole_library_retry_limit_plans_from_the_data_watermark_not_session_zero()
 {
    use crate::data_interface::batch_queue::BatchIntent;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;
    use crate::data_interface::increment_pipeline::model_plan_base_sesno;
    use crate::data_interface::startup_reconcile::{
        startup_model_recovery_plan, steady_catch_up_plan,
    };
    use crate::data_interface::table_parity::{fresh_mem_db, init_schema_on};
    use crate::data_interface::task_end::{
        RoomGenerationStamp, TaskEnd, TaskModelOutcome, commit_task_end_on,
    };
    use crate::data_interface::window_root_plan::{
        PersistedRoot, WindowRootSources, plan_window_roots,
    };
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
    let mut provider =
        TemplateProvider::open(binaries.join("desvir.dat"), Some(db1_hash("DESI")))
            .expect("DESI 模板");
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
            draft
                .set_attribute(template, db1_hash(name), &value, TextFormat::Detect)
                .unwrap();
        }
        if let Some(size) = size {
            for (name, value) in ["XLEN", "YLEN", "ZLEN"].into_iter().zip(size) {
                draft
                    .set_attribute(
                        template,
                        db1_hash(name),
                        &DescriptorValue::Real(value),
                        TextFormat::Detect,
                    )
                    .unwrap();
            }
        }
        draft
    };

    // 造一份会话链从 1 到 2 的真实 dabacon DESI 文件（没有会话 0）。
    let dir = tempfile::tempdir().expect("tempdir");
    let db_file = dir.path().join("ams8000_0001");
    let mut parent = seed_draft(&mut provider, 10, "EQUI", RefNo::new(0, 0), [100.; 3], None);
    parent.push_member(source_ref(11));
    let child = seed_draft(
        &mut provider,
        11,
        "BOX",
        source_ref(10),
        [20., 0., 0.],
        Some([40., 20., 10.]),
    );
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
    let ledger_dbnum = 996_170;
    reset_batch_failure(ledger_dbnum);
    assert_eq!(
        settle_whole_library_failure(ledger_dbnum, 1, 3).await,
        Untouched
    );
    assert_eq!(
        settle_whole_library_failure(ledger_dbnum, 1, 3).await,
        Untouched
    );
    assert_eq!(
        settle_whole_library_failure(ledger_dbnum, 1, 3).await,
        Record
    );
    let parked = batch_failure_parked(ledger_dbnum, 1).expect("整库重排到上限应停跑");
    assert_eq!(parked.cause, ParkCause::WholeLibraryRetryLimit);
    assert!(
        steady_catch_up_plan(1, 0, 1, false, false, true).is_none(),
        "停下之后同一右端不再自动重排"
    );

    // 2. 推入新会话 2（EQUI 10 位移）。
    let mut engine = e3d_io::ReadOnlyEngine::open(&db_file).expect("open session 1");
    let element = engine
        .find_element(source_ref(10))
        .expect("read index")
        .expect("EQUI 10 exists");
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
        &SessionRequest {
            user: "issue170",
            comment: "new session after whole-library retry limit",
            clock: None,
        },
        &[ElementWrite::Update(updated)],
        &[],
    )
    .expect("commit session 2");
    assert_eq!((commit.previous.sesno, commit.written.sesno), (1, 2));

    // 右端前进到 2：旧停跑账作废，进入 2..=2 的数据批次。
    assert!(
        batch_failure_parked(ledger_dbnum, 2).is_none(),
        "新会话推进右端后旧停跑账应清零"
    );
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
    let base = open_at(base_sesno)
        .expect("模型水位为 0、数据水位 > 0 时，数据批次不得去打开不存在的会话 0");
    let target = open_at(target_sesno).expect("打开新会话 2");
    let unit_types = resolve_delivery_unit_types(&[]);
    let sources = WindowRootSources::collect(
        &db_file,
        base_sesno,
        target_sesno,
        &base,
        &target,
        &unit_types,
        &[],
    )
    .expect("从数据水位 1 到新会话 2 的窗口规划应成功");
    assert_eq!(base_sesno, 1, "窗口左端应取数据水位 1");
    let roots_s: Vec<PersistedRoot> = sources.roots_s.clone();
    let impact = sources.impact(&roots_s);
    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
    assert_eq!(
        plan.regen.len(),
        1,
        "本窗改动的 EQUI 正常选根: {:?}",
        plan.regen
    );

    // 3. 数据批次落库后收尾：连续性闸拒盖 model_sesno（仍为 0），任务 Partial 但数据已 Applied，
    //    不记 data_batch 失败，稳态补偿接着排起点 0 的整库 ModelOnly。
    let db = fresh_mem_db("issue170", "after_whole_library_cap")
        .await
        .expect("mem db");
    init_schema_on(&db).await.expect("schema");
    db.query(
        "CREATE dbnum_watermark:8000 SET dbnum = 8000, applied_sesno = 2, model_sesno = 0;",
    )
    .await
    .unwrap()
    .check()
    .unwrap();
    let receipt = commit_task_end_on(
        &db,
        &TaskEnd {
            dbnum: SOURCE_DB,
            target_sesno: target_sesno as i32,
            data: None,
            target_time: None,
            model: Some(TaskModelOutcome {
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: None,
                room_generation: RoomGenerationStamp::Untouched,
            }),
            model_base_sesno: Some(base_sesno as i32),
        },
    )
    .await
    .expect("commit task end");
    assert!(
        receipt.model_watermark_discontinuous,
        "模型水位为 0 时仅跑 1→2 增量窗不得跳盖 model_sesno: {receipt:?}"
    );
    assert_eq!(receipt.model_sesno, Some(0));
    assert_eq!(
        data_failure_booking(
            BatchIntent::ApplyWindow,
            TaskState::Partial,
            Some(BatchStatus::Applied),
            0,
        ),
        Clear,
        "数据已 Applied 的连续性闸 Partial 不记 data_batch 停跑"
    );
    assert_eq!(
        steady_catch_up_plan(
            2,
            0,
            2,
            false,
            false,
            batch_failure_parked(ledger_dbnum, 2).is_some(),
        )
        .map(|recovery| recovery.model_start_sesno),
        Some(0),
        "数据批次完成后稳态补偿继续排起点 0 的整库重排"
    );
    reset_batch_failure(ledger_dbnum);
}


/// T308（ADR-104 决定 3）：断着时收尾那一笔不发，写入标记留 writing，已经失败的任务仍报失败；
/// 执行体里断库停下过的批次，库已经回来也认作断库停下；连着时照旧收成 finished。
#[tokio::test]
async fn a_task_end_on_a_lost_link_is_not_sent_and_the_marker_stays_writing() {
    use crate::data_interface::table_parity::{fresh_mem_db, init_schema_on};
    use crate::data_interface::task_end::{TaskEnd, commit_task_end_on};
    use crate::data_interface::write_state::{WriteIntent, load_on, mark_writing_on};
    use crate::sul_db_link::{LinkHandle, LinkLost, is_link_lost, on_link};
    use crate::versioned_db::baseline_ingest::{link_lost_stops, stop_without_wipe};

    const DBNUM: u32 = 70_308;
    let db = fresh_mem_db("t308", "link_loss_task_end")
        .await
        .expect("mem db");
    init_schema_on(&db).await.expect("schema");
    db.query(
        "CREATE dbnum_watermark:70308 SET dbnum = 70308, applied_sesno = 0, model_sesno = 0;",
    )
    .await
    .unwrap()
    .check()
    .unwrap();
    mark_writing_on(&db, DBNUM, 0, 5, WriteIntent::Initialize)
        .await
        .expect("mark writing");
    let end = TaskEnd {
        dbnum: DBNUM,
        target_sesno: 5,
        data: None,
        target_time: None,
        model: None,
        model_base_sesno: None,
    };

    let (link, manual) = LinkHandle::manual(std::time::Duration::ZERO);
    manual.down();
    let error = on_link(&link, "收尾那一笔", commit_task_end_on(&db, &end))
        .await
        .expect_err("断着时不发收尾那一笔");
    assert!(is_link_lost(&error), "{error:#}");
    let state = load_on(&db, DBNUM).await.expect("load write state");
    assert!(
        state.is_some_and(|state| state.is_writing()),
        "断着时写入标记仍是 writing"
    );
    assert_eq!(
        status_after_link_lost_task_end(ManualUpdateStatus::Failed),
        ManualUpdateStatus::Failed,
        "停库的任务要报失败"
    );
    assert_eq!(
        status_after_link_lost_task_end(ManualUpdateStatus::Success),
        ManualUpdateStatus::Partial
    );

    let lost = LinkLost::from_status(&link.current(), "element batch");
    let before = link_lost_stops(DBNUM);
    let _ = stop_without_wipe("初始化", "ams70308_0001", DBNUM, lost, "");
    let after = link_lost_stops(DBNUM);
    manual.recovered();
    assert!(
        link_loss_stopped_batch(false, before, after),
        "执行体里断库停下过：库已经回来也不收尾"
    );
    assert!(
        !link_loss_stopped_batch(true, before, after),
        "初始化编排自己收过任务的不算"
    );
    assert!(
        !link_loss_stopped_batch(false, after, after),
        "没停下过照旧收尾"
    );

    on_link(&link, "收尾那一笔", commit_task_end_on(&db, &end))
        .await
        .expect("连着时照旧发收尾那一笔");
    let state = load_on(&db, DBNUM).await.expect("load write state");
    assert!(
        state.is_some_and(|state| !state.is_writing()),
        "连着时收成 finished"
    );
}


/// T308 源码钉：收尾那几笔（收尾一笔、标记兜底、双水位判决读）各自包在 `on_link` 里；断库停下的批次在
/// 收尾一笔之前就分走；收尾一笔断库没发出去的那一臂把标记记成有意留 writing，兜底与判决读都认它。
#[test]
fn the_task_end_writes_race_the_link_and_a_link_loss_stop_skips_them() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch exists")
        .1
        .split_once("async fn execute_model_only_body(")
        .expect("execute_frozen_batch end")
        .0;
    assert!(
        body.contains("let mut marker_left_writing = stopped_on_link_loss;"),
        "断库停下的批次一开始就有意留 writing"
    );
    assert!(
        body.find("if stopped_on_link_loss {") < body.find("commit_task_end_on("),
        "先分走断库停下的批次，再收尾"
    );
    let (stopped, rest) = body
        .split_once("if stopped_on_link_loss {")
        .expect("断库停下的批次单独一支")
        .1
        .split_once("} else if !initialization_closed_task {")
        .expect("其余照旧收尾");
    assert!(
        !stopped.contains("commit_task_end_on("),
        "断库停下的批次不发收尾那一笔: {stopped}"
    );
    let closing = rest
        .split_once("drop(_task_in_flight);")
        .expect("收尾之后放任务锁")
        .0;
    let calls: Vec<usize> = closing
        .match_indices("commit_task_end_on(")
        .chain(closing.match_indices("DbnumState::read_on(env.db, job.dbnum)"))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(calls.len(), 3, "收尾一笔、兜底、判决读各一处: {closing}");
    for at in calls {
        let wrapper = closing[..at]
            .rfind("on_link(")
            .expect("这一笔包在 on_link 里");
        assert!(
            !closing[wrapper..at].contains(';'),
            "这一笔要直接包在 on_link 里: {}",
            &closing[wrapper..at]
        );
    }
    let lost_arm = closing
        .split_once("Err(error) if crate::sul_db_link::is_link_lost(&error) =>")
        .expect("收尾那一笔断库单独一臂")
        .1
        .split_once("Err(error) =>")
        .expect("别的错误照旧")
        .0;
    assert!(
        lost_arm.contains("marker_left_writing = true;"),
        "{lost_arm}"
    );
    assert!(
        lost_arm.contains("status_after_link_lost_task_end(result.status)"),
        "{lost_arm}"
    );
    let fallback = closing
        .split_once("// ── 写入标记的兜底收口")
        .expect("W1 marker")
        .1;
    let gate = fallback
        .split_once("commit_task_end_on(")
        .expect("兜底那一笔")
        .0;
    assert!(
        gate.contains("if !write_marker_closed") && gate.contains("&& !marker_left_writing"),
        "有意留 writing 的不兜底: {gate}"
    );
    assert!(
        fallback.contains("eq_ignore_ascii_case(\"DESI\") && !marker_left_writing"),
        "有意留 writing 的不读判决: {fallback}"
    );
}


#[test]
fn completed_apply_window_filters_only_stale_matching_scans() {
    let dbnum = 996_841;
    clear_completed_apply_window(dbnum);
    assert_eq!(apply_window_already_completed(dbnum, 725, 726), None);

    note_completed_apply_window(dbnum, 725, 726);
    assert_eq!(
        apply_window_already_completed(dbnum, 725, 726),
        Some(726),
        "扫描期间刚从 725 推到 726 的过期 ApplyWindow 应当跳过"
    );
    assert_eq!(
        apply_window_already_completed(dbnum, 725, 727),
        None,
        "文件已前移到 727 不得跳过"
    );
    assert_eq!(
        apply_window_already_completed(dbnum, 0, 726),
        None,
        "幽灵水位等从 0 起算的重载窗口不得误判为过期"
    );

    clear_completed_apply_window(dbnum);
    assert_eq!(apply_window_already_completed(dbnum, 725, 726), None);
}
