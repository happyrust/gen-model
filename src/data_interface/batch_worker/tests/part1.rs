use super::*;
use super::super::*;

#[cfg(test)]
#[test]
fn assert_refresh_candidate_snapshot_contract() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn refresh_candidate(")
        .expect("refresh_candidate")
        .1
        .split_once("pub(crate) async fn publish_success")
        .map(|(body, _)| body)
        .unwrap_or(source);
    assert!(body.contains("FrozenSource::capture(&job.path)"));
    assert!(body.contains("frozen: Some(frozen)"));
}


/// 汇总行后面跟告警原文：行首 `[WARN]`，最多 [`BATCH_WARNINGS_LOGGED`] 条，多的报个数；没告警不出行。
#[test]
fn batch_warnings_are_spelled_out_after_the_summary_line() {
    assert!(batch_warning_lines(5101, &[]).is_empty());
    assert_eq!(
        batch_warning_lines(5101, &["写入标记未收口 dbnum=5101".to_owned()]),
        ["[WARN] 数据批次告警 dbnum=5101: 写入标记未收口 dbnum=5101"]
    );
    let many: Vec<String> = (1..=7).map(|n| format!("第 {n} 条")).collect();
    let lines = batch_warning_lines(5101, &many);
    assert_eq!(lines.len(), BATCH_WARNINGS_LOGGED + 1);
    assert!(lines.iter().all(|line| line.starts_with("[WARN] ")));
    assert_eq!(
        lines[BATCH_WARNINGS_LOGGED],
        "[WARN] 数据批次告警 dbnum=5101: 另有 2 条，见任务回执"
    );

    let batch = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch")
        .1
        .split_once("\npub(crate) fn batch_warning_lines(")
        .expect("helper follows")
        .0;
    let summary = batch.find("数据批次 阶段耗时").expect("summary line");
    let spelled = batch
        .find("batch_warning_lines(job.dbnum, &result.warnings)")
        .expect("批次收尾要把告警原文打出来");
    assert!(summary < spelled, "原文跟在汇总行后面");
}


/// 初始化收尾只对齐、不加一：采样器跑着时已经抄进任务行的完成数不会再被算一遍（spec 041 T405）。
#[test]
fn closing_an_initialization_aligns_the_unit_counts_instead_of_adding() {
    let unit = |status| ModelUnitResult {
        dbnum: 7997,
        root_refno: "24384/3".into(),
        noun: "EQUI".into(),
        status,
        attempts: 1,
        message: None,
        old_owner: None,
        new_owner: None,
        kind: crate::data_interface::manual_update::UnitKind::Regen,
        transform_fallback_reason: None,
        unit_fallback_reason: None,
        rooms_before: None,
        rooms_after: None,
        geometry_before: None,
        geometry_after: None,
        geometry_diff: None,
    };
    let registry = TaskRegistry::default();
    registry.insert_queued_batch("T-init", "P", 7997, "DESI", 1, None, 2, None);
    registry.set_unit_totals("T-init", 3);
    registry.set_units_done("T-init", 3);
    registry.set_units_failed("T-init", 1);
    // 收尾段本窗工作单是空的（`run_unit_worklist` 开头那句）：分母不被打回 0。
    registry.set_unit_totals("T-init", 0);
    let entry = registry.get("T-init").expect("task row");
    assert_eq!((entry.total_units, entry.units_done), (Some(3), Some(3)));

    let units = [
        unit(UnitGenStatus::Generated),
        unit(UnitGenStatus::Failed),
        unit(UnitGenStatus::Generated),
    ];
    align_initialization_units(&registry, "T-init", &units);

    let entry = registry.get("T-init").expect("task row");
    assert_eq!(
        (entry.total_units, entry.units_done, entry.units_failed),
        (Some(3), Some(3), Some(1))
    );

    let fresh = TaskRegistry::default();
    fresh.insert_queued_batch("T-quiet", "P", 7997, "DESI", 1, None, 2, None);
    align_initialization_units(&fresh, "T-quiet", &units[..1]);
    let entry = fresh.get("T-quiet").expect("task row");
    assert_eq!(
        (entry.total_units, entry.units_done, entry.units_failed),
        (Some(1), Some(1), None)
    );
}


/// 完成屏障批次侧：三件事同时成立才算这一轮跑完了。任何一件不成立都不发布——
/// 这正是 F-C 的起点，不是缺陷。
#[test]
fn the_batch_side_barrier_needs_the_frozen_end_a_clean_batch_and_every_unit() {
    let unit = |status| ModelUnitResult {
        dbnum: 8000,
        root_refno: "24384/3".into(),
        noun: "PANE".into(),
        status,
        attempts: 1,
        message: None,
        old_owner: None,
        new_owner: None,
        kind: crate::data_interface::manual_update::UnitKind::Regen,
        transform_fallback_reason: None,
        unit_fallback_reason: None,
        rooms_before: None,
        rooms_after: None,
        geometry_before: None,
        geometry_after: None,
        geometry_diff: None,
    };
    assert!(batch_round_complete(
        Some(42),
        42,
        ManualUpdateStatus::Success,
        &[unit(UnitGenStatus::Generated)]
    ));
    assert!(
        !batch_round_complete(
            Some(41),
            42,
            ManualUpdateStatus::Success,
            &[unit(UnitGenStatus::Generated)]
        ),
        "没追平冻结右端不算完成"
    );
    assert!(
        !batch_round_complete(
            Some(42),
            42,
            ManualUpdateStatus::Partial,
            &[unit(UnitGenStatus::Generated)]
        ),
        "批次本身不干净不算完成"
    );
    assert!(
        !batch_round_complete(
            Some(42),
            42,
            ManualUpdateStatus::Success,
            &[unit(UnitGenStatus::Generated), unit(UnitGenStatus::Failed)]
        ),
        "一根失败单元就把这一轮留在 collecting"
    );
}


/// 零模型工作量的窗口照样盖 `model_sesno`：选根全落在 `advance` / `lazy` 时一根都不重生成，
/// 而「未触根到 T 仍有效」在 ADR-079 之后没有别的载体——`gen_root` 退役了，库里一行都不改，
/// 全靠这一枚水位承诺。整条链由两处空集真接起来，任一处被加上 `!is_empty()` 之类的守卫，
/// 凭证前移就静默失效：两枚水位一直分叉，启动核对每次都排一条什么都不做的 ModelOnly，
/// 而现有测试一个都不会红。
#[test]
fn a_window_with_no_model_work_still_stamps_the_model_watermark() {
    use crate::data_interface::task_end::{
        RoomGenerationStamp, TaskEnd, TaskModelOutcome, render_task_end_tail,
    };
    use crate::fast_model::model_write_behind::RootsFlushOutcome;

    // 空集真其一：没有交付单元 = 每个单元都生成了。
    assert!(
        batch_round_complete(Some(42), 42, ManualUpdateStatus::Success, &[]),
        "regen 为空的窗口也是一轮完整的追平"
    );
    // 空集真其二：一根都没点名 = 一根都没放弃。
    let flush = RootsFlushOutcome::default();
    assert!(flush.all_acked(), "空的刷盘判决就是全 ACK");
    let outcome = model_outcome_of(&flush, None, RoomGenerationStamp::Untouched);
    assert_eq!(
        outcome,
        TaskModelOutcome {
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Untouched,
        },
        "没有根要等，模型半边就是全成"
    );
    // 两处接起来：收尾那一笔照盖水位，且走的还是 M2 那条带数据闸的语句。
    let sql = render_task_end_tail(&TaskEnd {
        dbnum: 8000,
        target_sesno: 26,
        data: None,
        target_time: None,
        model: Some(outcome),
        model_base_sesno: None,
    });
    assert!(
        sql.contains("model_sesno = math::max([model_sesno ?: 0, 26])"),
        "零根重生成 ≠ 水位不动: {sql}"
    );
    assert!(
        sql.contains("WHERE (applied_sesno ?: 0) >= 26"),
        "前移仍受数据水位闸约束（M2）: {sql}"
    );
}


#[test]
fn room_membership_off_does_not_block_desi_model_settlement() {
    let _off = crate::options::RoomMembershipOverride::set(false);
    assert!(
        batch_round_complete(Some(42), 42, ManualUpdateStatus::Success, &[]),
        "房间开关关闭不改变模型任务自己的完成判据"
    );
    let production = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes tests")
        .0;
    assert!(
        !production.contains("room_membership_allows_model_settlement"),
        "房间开关不得重新成为 model_sesno 的收尾门"
    );
    assert!(
        !production.contains("房间归属未参与根事务，本轮拒绝推进模型水位"),
        "关闭房间不能再把成功的模型任务降成 Partial"
    );
}


/// ADR-076 D2 / D5（增量路计划 S2）：持久档不再把水位交给 write-behind 代盖——任务先等自己那批根
/// 的 durable ACK，再在收尾那一笔里连 `finished` 一起盖 `model_sesno`。持久 / 非持久
/// 的二分消失：非持久档的根从不登记，栅栏立刻放行，两档同一段代码。
#[test]
fn the_task_stamps_model_sesno_only_after_its_roots_are_durable() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let tail = source
        .split_once(
            "let flush = if model_half_awaits_durable(initialization_closed_task, &job.db_type)",
        )
        .expect("DESI durable barrier")
        .1
        .split_once("// ── 写入标记的兜底收口")
        .expect("settlement boundary")
        .0;
    let (barrier, closing) = tail
        .split_once("registry.set_stage(&job.task_id, \"task_end\")")
        .expect("closing tail follows the barrier");

    assert!(
        barrier.contains("await_units_durable("),
        "任务先等本批根刷盘: {barrier}"
    );
    assert!(barrier.contains("\"durable_pending\""));
    assert!(
        !barrier.contains("commit_task_end_on("),
        "等完之前不许写库: {barrier}"
    );
    assert!(
        closing.contains("commit_task_end_on("),
        "等完才是收尾那一笔: {closing}"
    );
    assert!(
        closing.contains("model: model_outcome"),
        "收尾一笔 = model_sesno + finished，少了 `model: model_outcome`: {closing}"
    );
    for retired in [
        "enqueue_model_watermark_write_behind",
        "request_settlement",
        "store_mode().is_durable()",
        "so the next increment need not wait",
    ] {
        assert!(
            !tail.contains(retired),
            "持久 / 非持久二分已消失，`{retired}` 不许回来: {tail}"
        );
    }
}


/// 2026-09-18 审核 P1：durable 栅栏不问追平。截断窗口（预算拆窗、余量排回队列）照样跑模型半边，
/// 从前栅栏整个躲在 `round_complete` 后面——write-behind 里判死的根没人放弃、不逐出投影、不进账本，
/// 余量批以 committed_end 为 S、只等自己那批根，追平就盖 `model_sesno = T`，durable 侧旧行静默陈旧。
/// 谓词那一半：DESI 且收尾没被初始化编排接管就等，与追平、任务状态、单元清单都无关。
#[test]
fn the_durable_barrier_applies_whenever_the_model_half_ran_not_only_on_catch_up() {
    assert!(model_half_awaits_durable(false, "DESI"));
    assert!(model_half_awaits_durable(false, "desi"));
    assert!(
        !model_half_awaits_durable(true, "DESI"),
        "初始化双 lane 编排自己收尾，这里不再等"
    );
    for other in ["CATA", "SYST", "DICT", "PROP", ""] {
        assert!(
            !model_half_awaits_durable(false, other),
            "{other:?} 没有模型半边可等"
        );
    }
}


/// 同一条的源码钉：栅栏在 `round_complete` 之外，盖水位的那一段在 `round_complete` 之内。
#[test]
fn the_durable_barrier_is_outside_the_catch_up_gate_and_the_stamp_is_inside() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch exists")
        .1
        .split_once("// ── 写入标记的兜底收口")
        .expect("W1 marker")
        .0;
    let (before_barrier, from_barrier) = body
        .split_once("let flush = if model_half_awaits_durable(initialization_closed_task, &job.db_type)")
        .expect("the barrier is gated by the pure predicate");
    assert!(
        before_barrier.contains("let round_complete = work_round_complete;"),
        "追平判据算在栅栏之前，栅栏却不拿它当条件: {before_barrier}"
    );
    let (barrier, after_barrier) = from_barrier
        .split_once("if let Some(flush) = flush.as_ref().filter(|_| round_complete)")
        .expect("the stamp block is gated by round_complete");
    assert!(
        barrier.contains("await_units_durable("),
        "栅栏本体在追平门之前: {barrier}"
    );
    assert!(
        barrier.contains("abandon_undurable_roots("),
        "判死 / 用尽的根在追平门之前就放弃、记账: {barrier}"
    );
    assert!(
        !barrier.contains("round_complete"),
        "栅栏不许再问追平: {barrier}"
    );
    assert!(
        !barrier.contains("model_outcome = Some("),
        "栅栏里不盖水位: {barrier}"
    );
    let stamp = after_barrier
        .split_once("registry.set_stage(&job.task_id, \"task_end\")")
        .expect("closing tail follows the stamp block")
        .0;
    assert!(
        stamp.contains("model_outcome = Some("),
        "盖水位的结论只在追平那一窗算: {stamp}"
    );
    assert!(
        !stamp.contains("await_units_durable("),
        "追平门里不再有第二道栅栏: {stamp}"
    );
    assert_eq!(
        body.matches("await_units_durable(").count(),
        1,
        "整个执行体只有一道栅栏: {body}"
    );
}


/// ADR-076 D5（增量路计划 D4）：一个任务只调一次 `commit_task_end_on`，没有中途那一笔。
/// 兜底那一笔（W1）只在收尾失败时才走，是同一件事的重试，不是第二个写点。
#[test]
fn commit_task_end_is_called_once_per_task() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch exists")
        .1
        .split_once("async fn execute_model_only_body(")
        .expect("execute_frozen_batch end")
        .0;
    let (before, fallback) = body
        .split_once("// ── 写入标记的兜底收口")
        .expect("W1 marker");
    assert_eq!(
        before.matches("commit_task_end_on(").count(),
        1,
        "收尾之前恰一处写点: {before}"
    );
    assert_eq!(
        fallback.matches("commit_task_end_on(").count(),
        1,
        "兜底恰一处: {fallback}"
    );
    assert!(
        fallback.contains("if !write_marker_closed"),
        "兜底只在收尾那一笔没落时才走: {fallback}"
    );
    let mid_task = before
        .split_once("registry.set_stage(&job.task_id, \"task_end\")")
        .expect("task_end stage")
        .0;
    assert_eq!(
        mid_task.matches("commit_task_end_on(").count(),
        0,
        "收尾这一笔恒宣告写完，task_end 阶段之前不许有写点: {mid_task}"
    );
}


/// ADR-076 D5：`model_sesno` 只有任务一个写者——write-behind 与适配层都不再碰收尾事务。
#[test]
fn nothing_outside_the_task_writes_model_sesno() {
    for (name, source) in [
        (
            "model_write_behind.rs",
            include_str!("../../../fast_model/model_write_behind.rs"),
        ),
        (
            "model_db_adapter.rs",
            include_str!("../../../fast_model/model_db_adapter.rs"),
        ),
    ] {
        let production = source
            .split_once("#[cfg(test)]")
            .map_or(source, |(production, _)| production);
        for forbidden in [
            "commit_task_end_on",
            "request_settlement",
            "enqueue_model_watermark_write_behind",
        ] {
            assert!(
                !production.contains(forbidden),
                "{name} 不许出现 `{forbidden}`：水位是任务收尾那一笔的"
            );
        }
    }
}


/// 增量路计划 D3：判死的根记进 `dead_roots`、对应单元记 Failed 带 `durable flush:`，收尾那一笔
/// 不盖 `model_sesno` 但照收标记；预算用尽的同样放弃、同样不盖，但不算死。全 ACK 才盖。
#[test]
fn an_abandoned_root_leaves_the_task_partial_the_watermark_unstamped_and_the_marker_finished() {
    use crate::data_interface::task_end::{
        RoomGenerationStamp, TaskEnd, TaskModelOutcome, render_task_end_tail,
    };
    use crate::fast_model::model_write_behind::RootsFlushOutcome;
    use e3d_io::refno::RefNo;

    let blocked = RefNo::new(8000, 7);
    let fine = RefNo::new(8000, 8);
    let flush = RootsFlushOutcome {
        acked: vec![fine],
        blocked: vec![(blocked, "room calculator unavailable".into())],
        exhausted: Vec::new(),
    };
    let stamps = Some(std::collections::BTreeMap::from([(7000, 13)]));
    let outcome = model_outcome_of(
        &flush,
        stamps.clone(),
        RoomGenerationStamp::Aligned("gen-not-stamped".to_owned()),
    );
    assert_eq!(
        outcome,
        TaskModelOutcome {
            all_roots_ok: false,
            dead_roots: 1,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Untouched,
        },
        "一根没成，库级目录落款与 durable 侧房间就绪承诺都不盖（ADR-079 / ADR-073 D14）"
    );
    let sql = render_task_end_tail(&TaskEnd {
        dbnum: 8000,
        target_sesno: 26,
        data: None,
        target_time: None,
        model: Some(outcome),
        model_base_sesno: None,
    });
    assert!(!sql.contains("model_sesno = math::max"), "水位不盖: {sql}");
    assert!(sql.contains("status = 'finished'"), "标记照收: {sql}");
    assert!(sql.contains("model_dead_roots = 1"), "{sql}");

    let mut units = vec![
        unit("8000/7", UnitGenStatus::Generated),
        unit("8000/8", UnitGenStatus::Generated),
    ];
    let failed = mark_units_undurable(&flush_verdicts(&flush), &mut units);
    assert_eq!(units[0].status, UnitGenStatus::Failed);
    assert!(
        units[0]
            .message
            .as_deref()
            .is_some_and(|message| message.starts_with("durable flush:")
                && message.contains("room calculator unavailable")),
        "{:?}",
        units[0].message
    );
    assert_eq!(units[1].status, UnitGenStatus::Generated);
    assert_eq!(units[1].message, None);
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].0, "8000/7");
    assert_eq!(failed[0].1, "EQUI");

    let exhausted = RootsFlushOutcome {
        acked: Vec::new(),
        blocked: Vec::new(),
        exhausted: vec![(blocked, "5 attempts used up: timeout".into())],
    };
    assert_eq!(
        model_outcome_of(&exhausted, None, RoomGenerationStamp::Untouched),
        TaskModelOutcome {
            all_roots_ok: false,
            dead_roots: 0,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Untouched,
        },
        "预算用尽的放弃但不算死"
    );
    assert_eq!(
        model_outcome_of(
            &RootsFlushOutcome {
                acked: vec![fine, blocked],
                ..Default::default()
            },
            stamps.clone(),
            RoomGenerationStamp::Aligned("efd4ebe1".to_owned()),
        ),
        TaskModelOutcome {
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: stamps,
            room_generation: RoomGenerationStamp::Aligned("efd4ebe1".to_owned()),
        },
        "全 ACK 才盖，落款与 durable 侧房间就绪承诺随之"
    );
    assert_eq!(generated_roots(&units), vec![fine], "只等生成成功的根");
}


/// ADR-073 D14：durable 侧的房间就绪承诺只有能替**整库**说话的任务才盖——本任务跑过整库房间
/// 重算，或是整库重排的 ModelOnly。普通增量窗口只重算被触到的根，面板那一侧没动过的根的边仍是
/// 上一代算的，盖了就是替它们说了谎；开关关着要**清空**那一格，不是原样留着替旧边说话。
/// **盖的是边真正用的那一代**（审核 P2-3）：整库重算拿重算那台计算器的代号，此刻常驻是哪一代无关；
/// 整库重排拿开工对齐后记下的代号、与此刻相同才盖，中途换过代 / 开工没记下 / 此刻取不到都不盖。
#[test]
fn only_a_task_that_speaks_for_the_whole_library_stamps_the_durable_room_generation() {
    use crate::data_interface::task_end::RoomGenerationStamp;

    let now = || Ok(Some("efd4ebe1".to_owned()));
    let blocked = || Err(anyhow::anyhow!("blocked"));
    // 普通增量窗口：说不了整库的话，那一格原样。
    assert_eq!(
        room_generation_stamp_of(now(), LibraryRoomClaim::None),
        RoomGenerationStamp::Untouched
    );
    // 整库房间重算：盖重算那台计算器的代号——此刻常驻已经换到别的代、甚至取不到，都不影响。
    for now in [now(), Ok(Some("ffff0000".to_owned())), blocked()] {
        assert_eq!(
            room_generation_stamp_of(now, LibraryRoomClaim::Recomputed("efd4ebe1")),
            RoomGenerationStamp::Aligned("efd4ebe1".to_owned()),
            "边是重算那台算的，盖它的代号"
        );
    }
    // 整库重排的 ModelOnly：开工那一代 == 此刻 → 每次刷盘冻的都是这一代，盖；否则不盖。
    assert_eq!(
        room_generation_stamp_of(
            now(),
            LibraryRoomClaim::Rebuilt {
                started_at: Some("efd4ebe1"),
            },
        ),
        RoomGenerationStamp::Aligned("efd4ebe1".to_owned())
    );
    assert_eq!(
        room_generation_stamp_of(
            now(),
            LibraryRoomClaim::Rebuilt {
                started_at: Some("00aa11bb"),
            },
        ),
        RoomGenerationStamp::Untouched,
        "任务中途换过代：各批根的边不是同一代算的，不拿新代号冒充"
    );
    assert_eq!(
        room_generation_stamp_of(now(), LibraryRoomClaim::Rebuilt { started_at: None }),
        RoomGenerationStamp::Untouched,
        "开工没记下代号，收尾无从比对"
    );
    assert_eq!(
        room_generation_stamp_of(
            blocked(),
            LibraryRoomClaim::Rebuilt {
                started_at: Some("efd4ebe1"),
            },
        ),
        RoomGenerationStamp::Untouched,
        "此刻取不到就不盖，不拿空字串冒充一代"
    );
    // 开关关着：三种任务都清空——`model_sesno` 这一版只承诺几何（ADR-073 2026-09-11 修订）。
    for claim in [
        LibraryRoomClaim::None,
        LibraryRoomClaim::Recomputed("efd4ebe1"),
        LibraryRoomClaim::Rebuilt {
            started_at: Some("efd4ebe1"),
        },
    ] {
        assert_eq!(
            room_generation_stamp_of(Ok(None), claim),
            RoomGenerationStamp::Cleared,
            "{claim:?}"
        );
    }

    // 源码钉：两路的代号各有出处——整库重算的载荷来自 `rooms.resident_generation()`，整库重排的
    // 开工代号在 ModelOnly 执行体里紧跟开工前对齐记下，收尾从回执里取；收尾不再拿此刻的代号直接盖。
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    assert!(
        source.contains(
            "RoomRecomputeVerdict::WholeLibrary(rooms.resident_generation().to_string())"
        ),
        "整库重算的结论带着重算那台计算器的代号"
    );
    let model_only = source
        .split_once("async fn execute_model_only_body(")
        .expect("ModelOnly 执行体")
        .1;
    let refresh = model_only
        .find("refresh_room_reference_before_task(job.dbnum)")
        .expect("开工前对齐");
    let recorded = model_only
        .find("let room_generation_at_start =")
        .expect("对齐之后记一次代号");
    assert!(
        refresh < recorded && recorded < model_only.find("run_unit_worklist(").unwrap(),
        "开工代号在对齐之后、生成之前记下"
    );
    assert!(
        source.contains("result.room_generation_at_start.as_deref()"),
        "收尾从回执里取开工代号来比"
    );
}


/// 整库房间重算的结论分两句答（2026-09-17）：`Failed` 才拖水位；只有 `WholeLibrary` 说得了「整库对齐到这一代」。
/// `PartialCoverage`——`DbSet@T` 的根清单枚举不出来（覆盖面未知，不在投影里的根这一轮没靶子回读）——水位照盖、
/// 对齐代号不盖，电平型触发让下一个任务再点一次；盖了就是替没算过的根说话，正是 D14 要挡的事。
#[test]
fn a_partial_coverage_recompute_keeps_the_watermark_but_never_claims_library_alignment() {
    use RoomRecomputeVerdict::*;
    for (verdict, rooms_ok, speaks) in [
        (WholeLibrary("efd4ebe1".to_owned()), true, Some("efd4ebe1")),
        // 定向（反向传播）：命中根全算齐 = 库上每条边都与这一代一致，与整库同样盖得上。
        (Targeted("efd4ebe1".to_owned()), true, Some("efd4ebe1")),
        (PartialCoverage, true, None),
        (Disabled, true, None),
        (Failed, false, None),
    ] {
        assert_eq!(verdict.rooms_ok(), rooms_ok, "{verdict:?}");
        assert_eq!(
            verdict.library_generation(),
            speaks,
            "只有整库那一档说得了对齐到哪一代——重算那台计算器的代号: {verdict:?}"
        );
    }
    // 没跑（没触发）= 水位不受房间那一半影响、也说不了整库。
    let none: Option<RoomRecomputeVerdict> = None;
    assert!(none.as_ref().is_none_or(RoomRecomputeVerdict::rooms_ok));
    assert!(
        none.as_ref()
            .and_then(RoomRecomputeVerdict::library_generation)
            .is_none()
    );

    use e3d_io::refno::RefNo;
    let a = RefNo::new(8000, 1);
    let b = RefNo::new(8000, 2);
    let c = RefNo::new(8000, 3);
    assert_eq!(
        room_recompute_uncovered(Some(&[a, b]), &[b, a]),
        Some(vec![]),
        "投影里有 DbSet@T 的每一根 = 整库（顺序无关）"
    );
    assert_eq!(
        room_recompute_uncovered(Some(&[a, b, c]), &[a]),
        Some(vec![b, c]),
        "没覆盖到的按 DbSet@T 序点名"
    );
    assert_eq!(
        room_recompute_uncovered(Some(&[]), &[]),
        Some(vec![]),
        "空库：没有根要覆盖，整库成立"
    );
    assert_eq!(
        room_recompute_uncovered(None, &[a]),
        None,
        "根清单枚举不出来 = 覆盖面未知，调用方按不全处理"
    );
}


/// 反查折不出根的元素按「在 `DbSet@T` 上还在不在」分两半（审核 M2，2026-09-19）：已不存在的忽略（本窗删掉的残留，没有边
/// 要维护）、还在的才是「反查不完整」；顺序照候选、去重；一个都不在 T 上 → `stuck` 空，调用方不退整库。
#[test]
fn unresolved_hits_that_no_longer_exist_at_the_target_are_ignored_and_the_rest_block_the_targeted_path()
 {
    use aios_core::{RefU64, RefnoEnum};
    use e3d_io::refno::RefNo;
    let refno = |id: u32| RefnoEnum::from(RefU64::from_two_nums(24383, id));
    let e3d = |id: u32| RefNo::new(24383, id);
    let (stuck, ignored) = split_unresolved_by_existence(
        &[refno(10), refno(20), refno(10), refno(30)],
        &[e3d(20), e3d(99)],
    );
    assert_eq!(
        stuck,
        vec![refno(10), refno(30)],
        "还在 T 上的按候选序、去重"
    );
    assert_eq!(
        ignored,
        vec![refno(20)],
        "已不存在的忽略；gone 里多出来的不算候选"
    );
    let (stuck, ignored) =
        split_unresolved_by_existence(&[refno(10), refno(20)], &[e3d(10), e3d(20)]);
    assert!(stuck.is_empty(), "一个都不在 T 上：定向照走");
    assert_eq!(ignored, vec![refno(10), refno(20)]);
    assert_eq!(
        split_unresolved_by_existence(&[], &[e3d(10)]),
        (Vec::new(), Vec::new())
    );

    // 源码钉：定向路先问 `missing_at_target` 再判，只有 `stuck` 非空才退整库；问不出来（读文件失败）
    // 也退整库——不把「不知道」当「不在」。
    let targeted = include_str!("../../room_recompute.rs")
        .split_once("pub(crate) async fn recompute_targeted_for_library(")
        .expect("共享定向执行体")
        .1
        .split_once("\n}\r\n")
        .or_else(|| {
            include_str!("../../room_recompute.rs")
                .split_once("pub(crate) async fn recompute_targeted_for_library(")
                .expect("共享定向执行体")
                .1
                .split_once("\n}\n")
        })
        .expect("end")
        .0;
    let ask = targeted
        .find("window_root_plan::missing_at_target(")
        .expect("先问 DbSet@T 上还在不在");
    let split = targeted
        .find("split_unresolved_by_existence(&unresolved, &gone)")
        .expect("再分两半");
    let stuck_gate = targeted
        .find("if !stuck.is_empty() {")
        .expect("只有还在 T 上的才拦");
    let recompute = targeted.find("recompute_dbnum_room_edges(").expect("重算");
    assert!(
        ask < split && split < stuck_gate && stuck_gate < recompute,
        "问 → 分 → 拦 → 重算，顺序不能乱: {targeted}"
    );
    assert!(
        !targeted.contains("if !affected.unresolved.is_empty() {")
            && !targeted.contains("if !parked_unresolved.is_empty() {"),
        "不再对「折不出根」一刀切退整库: {targeted}"
    );
}


/// 还在 `DbSet@T` 上却折不出根的再分一层（M2-S，2026-09-19）：祖先链非空且每一级都还在 = 链现行、它的根本就不在生成范围
/// （`model_type_scope` 之外 / 历史遗留），整库也不算它，忽略；链空 / 有一级已不在 T 上（改过属主，链陈旧）= 说不了，仍卡住。
/// 顺序照 `stuck`。源码钉：`stuck` 非空才问祖先、再分、只有 `still_stuck` 非空才 `return None`。
#[test]
fn stuck_hits_whose_whole_ancestor_chain_still_exists_are_out_of_scope_and_ignored() {
    use aios_core::{RefU64, RefnoEnum};
    use e3d_io::refno::RefNo;
    use std::collections::BTreeMap;
    let refno = |id: u32| RefnoEnum::from(RefU64::from_two_nums(24383, id));
    let e3d = |id: u32| RefNo::new(24383, id);
    let ancestors = BTreeMap::from([
        // 链完整、每一级都在：范围之外的根（999 不是生成根）。
        (refno(10), vec![refno(500), refno(999)]),
        // 链上有一级（600）已不在 T 上：改过属主，链陈旧。
        (refno(20), vec![refno(600), refno(999)]),
        // 链空：没取到。
        (refno(30), Vec::new()),
    ]);
    let (still_stuck, out_of_scope) = split_stuck_by_ancestry(
        &[refno(10), refno(20), refno(30), refno(40)],
        &ancestors,
        &[e3d(600), e3d(777)],
    );
    assert_eq!(
        out_of_scope,
        vec![refno(10)],
        "祖先都在、没有一级是根：范围之外，忽略"
    );
    assert_eq!(
        still_stuck,
        vec![refno(20), refno(30), refno(40)],
        "链陈旧 / 链空 / 没有链的（40 不在表里）都说不了，仍卡住"
    );
    assert_eq!(
        split_stuck_by_ancestry(&[], &ancestors, &[]),
        (Vec::new(), Vec::new())
    );

    let targeted = include_str!("../../room_recompute.rs")
        .split_once("pub(crate) async fn recompute_targeted_for_library(")
        .expect("共享定向执行体")
        .1
        .split_once("\n}\r\n")
        .or_else(|| {
            include_str!("../../room_recompute.rs")
                .split_once("pub(crate) async fn recompute_targeted_for_library(")
                .expect("共享定向执行体")
                .1
                .split_once("\n}\n")
        })
        .expect("end")
        .0;
    let stuck_gate = targeted
        .find("if !stuck.is_empty() {")
        .expect("还在 T 上的才往下问");
    let asked = targeted[stuck_gate..]
        .find("window_root_plan::missing_at_target(")
        .map(|at| stuck_gate + at)
        .expect("stuck 非空才问祖先链上的每一级还在不在");
    let split = targeted
        .find("split_stuck_by_ancestry(&stuck, &unresolved_ancestors, &gone_ancestors)")
        .expect("再分一层");
    let still_gate = targeted
        .find("if !still_stuck.is_empty() {")
        .expect("只有链陈旧 / 链空的才拦");
    let recompute = targeted.find("recompute_dbnum_room_edges(").expect("重算");
    assert!(
        stuck_gate < asked && asked < split && split < still_gate && still_gate < recompute,
        "拦 → 问祖先 → 分 → 只拦说不了的 → 重算，顺序不能乱: {targeted}"
    );
    assert!(
        targeted[still_gate..recompute]
            .contains("return TargetedRecomputeOutcome::FallbackToWholeLibrary {"),
        "说不了的才退整库"
    );
    assert!(
        !targeted[stuck_gate..still_gate]
            .contains("return TargetedRecomputeOutcome::FallbackToWholeLibrary {")
            || targeted[stuck_gate..still_gate].contains("又查不出它们的祖先还在不在"),
        "stuck 非空本身不再退整库——只有问不出来（读文件失败）才退: {targeted}"
    );
}


/// 资格判定只有一处：库级目录落款与 durable 侧房间就绪承诺共用 [`whole_library_model_only`]，
/// 两边不许各写一遍「起点为 0 的 ModelOnly」——写岔了就会出现「落款盖了、房间代号没盖」这种
/// 半截承诺，而它在库上看不出来。
#[test]
fn the_whole_library_eligibility_is_decided_in_one_place() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    assert_eq!(
        source.matches("model_start_sesno.is_none_or").count(),
        1,
        "「起点为 0 的 ModelOnly」这句判据只许有一处定义"
    );
    for caller in ["fn task_catalogue_stamps", "fn task_room_generation_stamp"] {
        let body = source
            .split_once(caller)
            .unwrap_or_else(|| panic!("{caller} exists"))
            .1;
        let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
        assert!(
            body.contains("whole_library_model_only"),
            "{caller} 要走同一句资格判定：{body}"
        );
    }
}


/// D3 的副作用在源码上钉住：放弃 = 摘队列 + 逐出投影 + 账本记失败（ADR-079）+ Partial，四件一起。
#[test]
fn an_abandoned_root_is_evicted_from_the_projection_and_marked_failed_in_the_ledger() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let helper = source
        .split_once("async fn abandon_undurable_roots(")
        .expect("D3 helper")
        .1
        .split_once("\n}\n")
        .expect("helper end")
        .0;
    for needle in [
        "abandon_roots(",
        "drop_cached_root(",
        "mark_generation_failed(",
        "FailureEvidence::Circumstance",
        "ManualUpdateStatus::Partial",
    ] {
        assert!(
            helper.contains(needle),
            "放弃的根少了一步 `{needle}`: {helper}"
        );
    }
    assert_eq!(
        DURABLE_FLUSH_BUDGET.max_attempts_per_root, MAX_ATTEMPTS,
        "预算沿用进程内连败账的上限"
    );
    assert_eq!(DURABLE_FLUSH_BUDGET.deadline, Duration::from_secs(600));
}


/// ISSUE-029：判死那一窗撤掉旧模型——在本任务的根刷完、放弃完之后，收尾那一笔之前，只在模型半边
/// 跑过的任务里做；只撤账本上已放弃的根，撤法是「清理模型」那一条，撤完把「已放弃」记回去。
#[test]
fn an_abandoned_root_loses_its_stale_model_in_the_window_it_dies() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let task = source
        .split_once("async fn execute_frozen_batch(")
        .expect("task")
        .1;
    let abandon = task
        .find("abandon_undurable_roots(job.dbnum, &flush, &mut result)")
        .expect("刷盘放弃");
    let retire = task
        .find("retire_newly_abandoned_roots(mgr, &mut result).await")
        .expect("判死撤旧模型");
    let end = task.find("commit_task_end_on(").expect("收尾那一笔");
    assert!(abandon < retire && retire < end);
    let guard = task[..retire]
        .rfind("if model_half_awaits_durable(initialization_closed_task, &job.db_type) {")
        .expect("只在模型半边跑过的任务里撤");
    assert!(abandon < guard);

    let helper = source
        .split_once("async fn retire_newly_abandoned_roots(")
        .expect("helper")
        .1
        .split_once("\n}\n")
        .expect("helper end")
        .0;
    let refused = helper.find("is_refused()").expect("只撤判死的");
    let delete = helper
        .find("mgr.delete_model_subtree(root).await")
        .expect("「清理模型」那一条撤法");
    let restore = helper
        .find("ledger::restore(dbnum, root, entry)")
        .expect("撤完记回已放弃");
    assert!(refused < delete && delete < restore, "{helper}");
}


/// GitHub #72：退避中的根这一轮不进生成器、不拍快照，单元记失败（这一窗不判追平，水位不盖）；
/// 挑拣不改账本，退避不往后推；不在退避里的根照常生成。
#[test]
fn backing_off_roots_skip_generation_without_pushing_their_backoff_further() {
    use crate::data_interface::model_root_ledger as ledger;
    let dbnum = 994_101;
    ledger::forget_dbnum(dbnum);
    mark_generation_failed(
        dbnum,
        "24384/7",
        "BRAN",
        726,
        "manifold boolean failed",
        FailureEvidence::RootFault,
    );
    let root = ledger::parse_root("24384/7").unwrap();
    let before = ledger::entry(dbnum, root).unwrap();
    let task = |refno: &str, end: i32| UnitTask {
        dbnum,
        root_refno: refno.into(),
        noun: "BRAN".into(),
        source_end_sesno: end,
        attempts: 0,
        old_owner: None,
        new_owner: None,
        transform: None,
        unit_publish: None,
    };
    let (newer, _) = split_backing_off_units(vec![task("24384/7", 727)], Instant::now());
    assert!(
        newer.is_empty(),
        "窗口右端前进 = 数据又变了，退避中也立刻重算"
    );
    let (deferred, due) = split_backing_off_units(
        vec![task("24384/7", 726), task("24384/8", 726)],
        Instant::now(),
    );
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred[0].0.root_refno, "24384/7");
    assert_eq!(
        due.iter()
            .map(|task| task.root_refno.as_str())
            .collect::<Vec<_>>(),
        vec!["24384/8"]
    );
    let message = backoff_message(&deferred[0].1);
    assert!(
        message.contains("backing off") && message.contains("manifold boolean failed"),
        "{message}"
    );
    assert_eq!(ledger::entry(dbnum, root).unwrap(), before, "挑拣不改账本");
    ledger::forget_dbnum(dbnum);

    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    let worklist = source
        .split_once("async fn run_unit_worklist(")
        .expect("worklist")
        .1;
    let split = worklist
        .find("split_backing_off_units(worklist")
        .expect("退避挑拣");
    let snapshot = worklist
        .find("unit_room_snapshot::snapshot_on(")
        .expect("房间「前」");
    assert!(split < snapshot, "退避的根不拍快照、不进生成器");
    assert!(
        !worklist[split..snapshot].contains("mark_generation_failed("),
        "退避跳过不算又一次失败"
    );
}


/// ADR-079：生成失败只进进程内账本——记 `failed`（拦水位、下一窗重排），带原话；
/// 库里一行都不写；解析不出来的 refno 不记。
#[test]
fn a_generation_failure_is_recorded_in_the_process_ledger_not_in_a_table() {
    use crate::data_interface::model_root_ledger as ledger;
    let dbnum = 994_100;
    ledger::forget_dbnum(dbnum);
    mark_generation_failed(
        dbnum,
        "24384/7",
        "BRAN",
        726,
        "manifold boolean failed",
        FailureEvidence::RootFault,
    );
    mark_generation_failed(
        dbnum,
        "garbage",
        "EQUI",
        726,
        "ignored",
        FailureEvidence::RootFault,
    );
    let census = ledger::census(dbnum);
    assert_eq!(
        (census.chasing, census.abandoned, census.settled),
        (1, 0, 0)
    );
    let root = ledger::parse_root("24384/7").unwrap();
    assert_eq!(
        ledger::chasing_roots(dbnum),
        std::collections::BTreeSet::from([root])
    );
    let entry = ledger::entry(dbnum, root).unwrap();
    assert_eq!(entry.status_label(), "failed");
    assert_eq!(entry.error(), Some("manifold boolean failed"));
    assert_eq!(entry.noun, "BRAN");
    assert_eq!(
        entry.source_end_sesno, 726,
        "失败记账写这一窗的右端，不再恒为 0"
    );
    ledger::forget_dbnum(dbnum);

    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let production = source
        .split(concat!("#[cfg(test)]\n", "mod tests"))
        .next()
        .expect("production half");
    assert!(
        !production.contains("type::thing('gen_root'") && !production.contains("gen_root:"),
        "任务执行体不许再写逐根凭证行（ADR-079）"
    );
}


/// ISSUE-029 只数这根自己的错：同一句 `RootFault` 连败到线判死，`Circumstance`（刷盘、房间、整批、
/// 可重试）再多次也只是「还在赶」——一阵基础设施故障不许把整批根判死、再让水位替它们担保。
#[test]
fn only_the_roots_own_generation_errors_count_towards_the_death_line() {
    use crate::data_interface::model_root_ledger as ledger;
    // 与 `backing_off_roots_skip_generation…` 共用 994_101 时两个并发测试互清账本（flake）。
    let dbnum = 994_102;
    ledger::forget_dbnum(dbnum);
    for _ in 0..ledger::DEAD_ROOT_STREAK * 2 {
        mark_generation_failed(
            dbnum,
            "24384/7",
            "BRAN",
            726,
            "房间计算器冻不出",
            FailureEvidence::Circumstance,
        );
    }
    for _ in 0..ledger::DEAD_ROOT_STREAK {
        mark_generation_failed(
            dbnum,
            "24384/8",
            "BRAN",
            726,
            "manifold boolean failed",
            FailureEvidence::RootFault,
        );
    }
    let census = ledger::census(dbnum);
    assert_eq!((census.chasing, census.abandoned), (1, 1));
    let entry = |root: &str| ledger::entry(dbnum, ledger::parse_root(root).unwrap()).unwrap();
    assert!(entry("24384/7").is_chasing());
    assert!(entry("24384/8").is_refused());
    ledger::forget_dbnum(dbnum);

    let busy = anyhow::Error::new(
        crate::data_interface::on_demand_model::ModelGenerationInProgress {
            root_refno: "24384/7".into(),
        },
    )
    .context("generate root 24384/7");
    assert_eq!(FailureEvidence::of(&busy), FailureEvidence::Circumstance);
    assert_eq!(
        FailureEvidence::of(&anyhow::anyhow!("manifold boolean failed")),
        FailureEvidence::RootFault
    );
}


/// 源码钉：逐根生成按错误分型给证据；分组重生成只认生成器逐根点名的错，整批报错与「没回结果」
/// 都不算这根的。
#[test]
fn generation_paths_tell_the_ledger_whose_fault_a_failure_is() {
    let production = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    assert!(production.contains("FailureEvidence::of(cause)"));
    let group = production
        .split_once("let whole_batch_failed = report.is_err();")
        .expect("整批失败先记下")
        .1;
    let group = &group[..group
        .find("ManualUpdateEvent::ModelUnitFinished")
        .expect("逐根收尾")];
    assert!(
        group.contains("reported.is_some() && !whole_batch_failed"),
        "{group}"
    );
}


#[test]
fn task_receipt_exposes_the_final_model_verdict_and_caught_up_time() {
    let receipt = DataBatchTaskResult {
        project: "AvevaMarineSample".into(),
        status: ManualUpdateStatus::Success,
        batch: None,
        units: Vec::new(),
        warnings: Vec::new(),
        model_verdict: Some("in_sync".into()),
        model_caught_up_at: Some("2026-09-05T17:01:43Z".into()),
        initialization_closed_task: false,
        room_recompute: None,
        room_generation_at_start: None,
        room_calculator: None,
    };
    let json = serde_json::to_value(receipt).expect("task receipt serializes");
    assert_eq!(json["model_verdict"], "in_sync");
    assert_eq!(json["model_caught_up_at"], "2026-09-05T17:01:43Z");
    assert!(
        json.get("room_calculator").is_none() && json.get("room_recompute").is_none(),
        "执行体内部的接力（计算器、重算请求）不进回执: {json}"
    );
}


/// 预算式定窗只剩「配置值」一档（ADR-056：触顶收窄随暂存资源状态机退役）。
///
/// 相位纪元批次一律不截短（拆窗方案 Q2：phase totals 按批次记账，截断批次算不算
/// 相位完成还没看清楚）；环境变量改名后旧名仍被沿用并**报告**出来——静默忽略
/// 一条已生效的配置就是把预算悄悄放回无限（原则 III）。
#[test]
fn the_session_budget_is_the_configured_value_and_honours_the_legacy_name_loudly() {
    assert_eq!(window_session_budget_from(None, None), (None, false));
    assert_eq!(window_session_budget_from(Some("0"), None), (None, false));
    assert_eq!(
        window_session_budget_from(Some(" 3 "), None),
        (Some(3), false)
    );
    assert_eq!(window_session_budget_from(Some("abc"), None), (None, false));
    // 只设旧名：沿用其值，并说明用的是旧名。
    assert_eq!(window_session_budget_from(None, Some("5")), (Some(5), true));
    // 新旧同设：新名优先，旧名不再算「被沿用」。
    assert_eq!(
        window_session_budget_from(Some("2"), Some("5")),
        (Some(2), false)
    );
    // 旧名给了个废值：既不生效也不告警。
    assert_eq!(window_session_budget_from(None, Some("0")), (None, false));

    // 相位纪元批次不参与定窗，与配置无关。
    assert_eq!(effective_window_session_budget(990_001, 1), None);

    // 源码钉：收窄状态机不得回来。
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let production = source
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules")
        .0;
    assert!(
        !production.contains("static NARROWED_WINDOW_BUDGET")
            && !production.contains("fn narrow_window_session_budget"),
        "触顶收窄随 kv-mem 暂存一起退役（ADR-056），不得重新出现"
    );
}


/// 截断窗口的余量不是一次新的观察（ADR-017 拆窗·源码钉的行为半边）。
///
/// `file_latest_sesno` 与 `previous_observed_sesno` 必须原样沿用冻结批次：
/// 前者要进水位表与身份异常分类，改小它，「文件里最新是第几个会话」就是假的，
/// 会话号回退这类异常会被顺手掩掉；后者是并入名单的基线，再现读只会得到
/// 「基线 = 右端」、名单恒空。左端 = 刚提交的水位，由调度器按 applied+1 排。
#[test]
fn a_window_remainder_is_a_continuation_not_a_fresh_observation() {
    use crate::data_interface::batch_scheduler::FrozenBatch;
    use std::path::PathBuf;
    let job = FrozenBatch {
        model_start_sesno: None,
        phase: crate::data_interface::initialization_phase::DataPhase::Design,
        epoch_id: 7,
        task_id: "t-remainder".into(),
        project: "P".into(),
        dbnum: 7997,
        db_type: "DESI".into(),
        intent: crate::data_interface::batch_queue::BatchIntent::ApplyWindow,
        path: PathBuf::from("D:/project/desi"),
        file_name: "desi".into(),
        start_sesno: 40,
        end_sesno: 90,
        previous_observed_sesno: 39,
        frozen_source_token: Some("round-token".into()),
        reinit_requested: false,
        regen_roots: Vec::new(),
        catalogue_stamps: std::collections::BTreeMap::new(),
    };
    let found = window_remainder_batch(&job, 60, 90);
    assert_eq!(found.applied_sesno, 60, "左端 = 刚提交的水位");
    assert_eq!(found.file_latest_sesno, 90, "右端沿用冻结的文件真实值");
    assert_eq!(
        found.previous_observed_sesno, 39,
        "并入基线沿用冻结那份，余量不是新观察"
    );
    assert_eq!(
        (found.dbnum, found.epoch_id, found.intent, found.phase),
        (job.dbnum, job.epoch_id, job.intent, job.phase),
        "身份字段全部取自冻结批次"
    );
}


/// 预算式定窗在直写路径上的两处接线（源码钉；ADR-056 P1 从暂存提交路径翻过来）。
///
/// ① 预算必须经 `effective_window_session_budget` 流进 `execute_one_dbnum`——
/// 上界只约束应用窗口的右端，不许绕过它去改 `cand.file_latest_sesno`；
/// ② 执行体返回后，数据批次已应用且没追平文件最新时必须**立刻**重排余量，
/// 不等下一轮重扫；判定只看数据批次终态（`BatchStatus::Applied`），模型成败不参与。
#[test]
fn the_session_budget_is_wired_into_execute_and_remainder_requeue() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));

    let body = source
        .split_once("async fn execute_frozen_batch_body(")
        .expect("batch body")
        .1;
    assert!(
        body.contains("effective_window_session_budget(job.dbnum, job.epoch_id)"),
        "预算必须从 effective_window_session_budget 流进 execute_one_dbnum"
    );

    let executor = source
        .split_once("async fn execute_frozen_batch(")
        .expect("batch executor")
        .1
        .split_once("\npub(crate) fn window_remainder_batch(")
        .expect("executor boundary")
        .0;
    let body_call = executor
        .find("execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings).await")
        .expect("执行体调用");
    let tail = &executor[body_call..];
    let applied_only = tail
        .find(".filter(|batch| batch.status == BatchStatus::Applied)")
        .expect("余量判定只看已应用的数据批次");
    let caught_up = tail
        .find("committed_end_sesno < file_latest_sesno")
        .expect("提交后必须判断追平与否");
    let requeue = tail
        .find("requeue_window_remainder(")
        .expect("没追平必须立刻重排余量");
    assert!(
        applied_only < caught_up && caught_up < requeue,
        "重排必须由「已应用且未追平」分流: {tail}"
    );
    assert!(
        !executor.contains("create_window") && !executor.contains("active_staging_writes"),
        "执行入口不得再开暂存窗口（ADR-056）: {executor}"
    );
}


/// 出队前没有「提交后空间收敛」那道门了（ADR-072 D4）：空间树在 `persist_roots_batched`
/// 落完那一刻就地收敛，库里没有 pending 的空间意图行可等——门回来一个即红。
#[test]
fn dequeue_has_no_pending_spatial_gate() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("pub async fn drain_queue_until_empty(")
        .expect("queue drain must exist")
        .1
        .split_once("/// [`run_one_batch`]")
        .expect("queue drain must end before the isolation wrapper")
        .0;
    for needle in [
        "reconcile_spatial_pending",
        "SideEffectCompensator",
        "has_pending_spatial_work",
    ] {
        assert!(
            !body.contains(needle),
            "出队门不得再等空间意图行 `{needle}`: {body}"
        );
    }
    assert!(body.contains("next_dispatch(registry"), "dispatch call");
    // 并发派发（ADR-011 2026-08-09 修订）：独占判定必须传给调度器而不是派发后再补救。
    assert!(
        body.contains("batch_needs_exclusive_lane(&batch.db_type, batch.start_sesno)"),
        "独占车道判定必须在出队时生效: {body}"
    );
}


#[test]
fn data_stage_gate_precedes_every_shared_queue_dequeue() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("pub async fn drain_queue_until_empty(")
        .expect("queue drain must exist")
        .1
        .split_once("/// [`run_one_batch`]")
        .expect("queue drain boundary")
        .0;
    let gate = body
        .find("if !crate::options::data_incremental()")
        .expect("共享 drain 必须检查数据阶段开关");
    let dequeue = body.find("next_dispatch(registry").expect("dispatch call");
    assert!(gate < dequeue, "数据阶段门必须早于任何出队: {body}");
}


#[test]
fn model_stage_gate_covers_batch_and_idle_consumers() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let execute = source
        .split_once("async fn execute_frozen_batch_body(")
        .expect("batch body")
        .1
        .split_once("fn batch_regen_is_allowed(")
        .expect("batch body boundary")
        .0;
    assert!(
        execute.contains(
            "let defer_model_phase = model_phase_is_deferred(model_incremental, applied);"
        ),
        "模型阶段只由开关与本 Task 的数据提交结果控制"
    );
    assert!(!execute.contains("job.epoch_id > 0"));
    // 直写路径上 `applied` 就是尾事务已提交（ADR-056 N1/N2）：让位那一行如实报
    // 「水位已推进」；模型计划不再落库（ADR-072 D5），所以也不许再说「durable 落定」
    // 或暂存时代的「写回」——那会让人去等一个不存在的阶段。
    assert!(
        execute.contains("水位已推进；model_incremental=false")
            && execute.contains("本窗模型工作不执行")
            && !execute.contains("durable 落定")
            && !execute.contains("写回成功后推进"),
        "让位行必须按直写路径如实宣告水位与模型工作的去向: {execute}"
    );

    let idle = source
        .split_once("async fn idle_round(")
        .expect("idle round")
        .1
        .split_once("/// 一个空闲轮消化完这一页之后的处置")
        .expect("idle round boundary")
        .0;
    assert!(
        idle.contains(
            "crate::options::model_incremental() && initialization.model_generation_allowed()"
        ),
        "空闲模型门"
    );
    // 第二条异步账退了（ADR-072 D5）：空闲轮没有模型积压可消化。
    for needle in [
        "drain_data_phases_disposition",
        "has_pending_data_work",
        "model_pending_status",
        "republish_settled_file_rounds",
    ] {
        assert!(
            !idle.contains(needle),
            "空闲轮不得再消化 pending 积压 `{needle}`: {idle}"
        );
    }
    assert!(
        idle.contains("let model_became_ready = crate::options::model_incremental()"),
        "模型关闭时不得把下游房间门标为 ready"
    );
}


/// ADR-073 D3 的开工写点：标记必须落在第一笔写库**之前**；上一次崩溃留下的
/// `writing` 先被读出并把 effective job 转为整库重建，禁止按 sesno 局部回滚。
#[test]
fn the_write_marker_lands_before_the_first_write_and_after_the_rollback() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch exists")
        .1
        .split_once("async fn execute_model_only_body(")
        .expect("execute_frozen_batch end")
        .0;
    let at = |needle: &str| {
        body.find(needle)
            .unwrap_or_else(|| panic!("缺 {needle}\n{body}"))
    };
    let recovery_read = at("write_state::load_on(env.db, job.dbnum).await");
    let recovery_intent = at("write_state::recovery_batch_intent(marker.intent)");
    let mark = at("write_state::mark_writing_on(");
    let body_call =
        at("execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings)");
    let model_only =
        at("execute_model_only_body(env, mgr, registry, job, cand, progress, warnings)");
    assert!(
        recovery_read < recovery_intent && recovery_intent < mark,
        "先裁决整库恢复、再落标记: {body}"
    );
    assert!(
        !body.contains("rollback_if_writing") && !body.contains("rollback_to_watermark"),
        "执行体不得再走按会话局部回滚: {body}"
    );
    assert!(
        mark < body_call && mark < model_only,
        "标记必须早于任何执行体（第一笔写库）: {body}"
    );
    // 标记读取失败 / 新标记落不下去都不许接着写库。
    let after_recovery_read = &body[recovery_read..mark];
    assert!(
        after_recovery_read.contains("return failed_window_result("),
        "恢复裁决失败必须早退，不许在半应用的库上再写一层: {after_recovery_read}"
    );
    // 收口只有两处：正常收尾那一笔，和函数末尾的兜底那一笔（W1）。
    assert_eq!(
        body.matches("commit_task_end_on(").count(),
        2,
        "收口写点恰好两处（收尾 + 兜底），一个任务只写一次 task_end: {body}"
    );
}


/// `(intent, S)` 三档：`ApplyWindow` 取「闭区间左端 − 1」，`ModelOnly` 取起点模型水位，
/// `Reinitialize` 恒 0。S 只许偏小不许偏大——偏小多删痕迹、重放补齐；偏大留下够不着的残留。
#[test]
fn the_write_marker_window_never_overstates_the_start_sesno() {
    use crate::data_interface::batch_queue::BatchIntent;
    use crate::data_interface::write_state::WriteIntent;

    let job = |intent: BatchIntent, start_sesno: i32, model_start: Option<i32>| FrozenBatch {
        task_id: "t".into(),
        project: "p".into(),
        dbnum: 7997,
        db_type: "DESI".into(),
        phase: crate::data_interface::initialization_phase::DataPhase::Design,
        epoch_id: 0,
        intent,
        model_start_sesno: model_start,
        path: std::path::PathBuf::from("ams7997_0001"),
        file_name: "ams7997_0001".into(),
        start_sesno,
        end_sesno: 63,
        previous_observed_sesno: 0,
        frozen_source_token: None,
        reinit_requested: false,
        regen_roots: Vec::new(),
        catalogue_stamps: std::collections::BTreeMap::new(),
    };

    assert_eq!(
        write_marker_window(&job(BatchIntent::ApplyWindow, 42, None)),
        (WriteIntent::ApplyWindow, 41),
        "闭区间左端 = 水位 + 1，所以 S = 左端 − 1"
    );
    assert_eq!(
        write_marker_window(&job(BatchIntent::ApplyWindow, 1, None)),
        (WriteIntent::ApplyWindow, 0),
        "空库的第一窗退回 0"
    );
    assert_eq!(
        write_marker_window(&job(BatchIntent::ApplyWindow, 0, None)),
        (WriteIntent::ApplyWindow, 0),
        "左端 0 不许算出负数"
    );
    assert_eq!(
        write_marker_window(&job(BatchIntent::ModelOnly, 42, Some(20))),
        (WriteIntent::ModelOnly, 20),
        "ModelOnly 的起点是模型水位"
    );
    assert_eq!(
        write_marker_window(&job(BatchIntent::ModelOnly, 42, None)),
        (WriteIntent::ModelOnly, 0)
    );
    assert_eq!(
        write_marker_window(&job(BatchIntent::Reinitialize, 42, Some(20))),
        (WriteIntent::Reinitialize, 0),
        "整库重建没有 S 版本可退"
    );
}


/// 数据批次一律独占车道（ADR-056 / spec 035 D10-A）。
///
/// ADR-011 2026-08-09 修订放开的并发只论证过「稳态 DESI 暂存窗口」；暂存退役后稳态
/// 增量直写持久层，与今天的应急直写同形，而直写批次从来串行。放开是 D10-B 的事
/// （先把尾事务与提交后空间收敛改在 `DATA_COMMIT_SERIAL` 下），不许在这里悄悄回来。
#[test]
fn every_data_batch_takes_the_exclusive_lane() {
    for (db_type, start_sesno) in [
        ("DESI", 42),
        ("desi", 42),
        ("DESI", 1),
        ("SYST", 42),
        ("CATA", 42),
    ] {
        assert!(
            batch_needs_exclusive_lane(db_type, start_sesno),
            "{db_type} start={start_sesno} 必须独占（D10-A）"
        );
    }
    // 判定入口形状不变：派发器仍把 db_type / start_sesno 交给同一处谓词（ADR-011）。
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    assert!(
        source.contains("batch_needs_exclusive_lane(&batch.db_type, batch.start_sesno)"),
        "独占判定必须仍由派发器在出队时调用"
    );
}


/// SYST 批次落库后必须先重读 MDB 声明并重做成员绑定（ADR-085 D2），再让空闲轮重扫。
///
/// 漏掉重读，新加进 MDB 的库要等重启才进得了执行范围，现场只表现为「这个库怎么不更新」
/// ——issue #10 那种查不出所以然的形状。2026-09-15 ~ 09-29 就是这样：这里作废的是一份
/// 早就没人读的范围缓存，声明本身从启动起就没换过。顺序反了，重扫看到的还是旧声明。
///
/// SYST 派生（TEAM_DATA 镜像）已于 2026-09-07 退役，它的补偿队列于 2026-09-10 随非空间副作用
/// 队列一起删除（ADR-071 D9，d-300）：SYST 批次落库后只剩「重读声明 + 让空闲轮重扫」。
#[test]
fn a_syst_batch_rereads_the_mdb_declaration_without_booking_a_derived_sync() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let executor = source
        .split_once("async fn execute_frozen_batch(")
        .expect("batch executor")
        .1
        .split_once("\npub(crate) fn window_remainder_batch(")
        .expect("executor boundary")
        .0;
    let direct = source
        .split_once("async fn execute_frozen_batch_body(")
        .expect("direct batch body")
        .1
        .split_once("fn batch_regen_is_allowed(")
        .expect("direct body boundary")
        .0;

    assert!(
        !direct.contains("enqueue_syst(") && !direct.contains("SideEffectCompensator::drain("),
        "非空间补偿队列已退役（ADR-071 D9，d-300）：直写路径不得再排 SYST 派生作业或 drain 补偿队列"
    );
    let reload = direct
        .find("mdb_membership::reload_declaration_and_rebind(")
        .expect("直写路径必须在 SYST 落库后重读 MDB 声明（ADR-085 D2）");
    let dirty = direct
        .find("SCOPE_DIRTY.store(true, Ordering::SeqCst)")
        .expect("直写路径必须让空闲轮重扫：新进范围的库没有自己的文件事件");
    assert!(reload < dirty, "先重读声明、再置重扫位：重扫要看到新声明");
    assert!(
        !source.contains(concat!("invalidate_", "scope_cache")),
        "执行范围缓存已退役（ADR-085 D4）"
    );
    assert!(
        !executor.contains("enqueue_syst("),
        "执行入口也不得再有 SYST 派生入队点: {executor}"
    );
}


/// 失败账的三条出路：第一次失败即停自动重跑、右端前进复活、人工执行清零。
#[test]
fn the_batch_failure_ledger_parks_at_the_cap_and_revives_on_new_sessions() {
    let cap = DATA_BATCH_PARK_AFTER;
    let mut ledger = BatchFailureLedger::default();

    assert_eq!(
        ledger.record(7997, 1034, "injected failure", "t"),
        1,
        "第一次失败"
    );
    let parked = ledger
        .parked_streak(7997, 1034)
        .expect("第一次失败且右端未前进：停自动重跑");
    assert_eq!(parked.streak, cap);
    assert_eq!(parked.end_sesno, 1034);
    assert_eq!(parked.last_reason, "injected failure");
    assert!(
        ledger.parked_streak(8000, 1034).is_none(),
        "没失败过的库不受影响"
    );

    assert!(ledger.parked_streak(7997, 1035).is_none());
    assert_eq!(
        ledger.record(7997, 1035, "injected failure", "t"),
        1,
        "复活后从 1 重新数，这一次自己就停"
    );
    assert!(ledger.parked_streak(7997, 1035).is_some());

    ledger.clear(7997);
    assert!(ledger.parked_streak(7997, 1035).is_none(), "人工执行清零");
}


/// 数据失败钩只命中点名的 `(dbnum, 右端)`。别的库即使会话号碰巧相同也不该被误伤。
#[test]
fn the_data_fail_hook_matches_only_the_named_dbnum_and_end() {
    assert!(data_end_is_injected("8000:726", 8000, 726));
    assert!(!data_end_is_injected("8000:726", 7999, 726));
    assert!(!data_end_is_injected("8000:726", 8000, 727));
    assert!(data_end_is_injected(" 8000:726 , 7997:1 ", 7997, 1));
    assert!(!data_end_is_injected("", 8000, 726));
}


/// 数据侧失败到上限就宣布停跑。设计库的上限是 1：失败一次就停，没有「未达上限继续自动重试」那一臂；必备数据库
/// （Meta 相，ADR-110）的上限是 3，前两次说的是「还会自动重试几次」，见
/// `meta_batches_park_on_the_third_failure_and_design_batches_on_the_first`。
///
/// 持久的 `window_block` 行随 `staging/attempts.rs` 退了（ADR-072 D5），跨重启的那一份
/// 是 `logs/batch-failures-*.jsonl`。
#[test]
fn only_a_capped_out_data_failure_announces_the_park() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn note_batch_failure(")
        .expect("note_batch_failure")
        .1
        .split_once("\npub(crate) struct WorkerLiveGuard;")
        .expect("note_batch_failure boundary")
        .0;
    assert!(
        body.contains("重扫不再自动重跑该库"),
        "失败一次就必须把停跑喊到控制台: {body}"
    );
    assert!(
        !body.contains("达上限后重扫停止自动重跑"),
        "数据批次不再留自动重试次数: {body}"
    );
    assert!(
        !body.contains("record_window_block_at") && !body.contains("staging::attempts"),
        "window_block 终态行已随 attempts.rs 退役，不得回来: {body}"
    );
    // 还会自动重试的那一臂只给没到上限的数据批次失败，上限按相取；约重试也只在这一臂里。
    let retry_arm = body
        .split_once("ParkCause::DataBatch if streak < park_after => {")
        .expect("没到上限的那一臂")
        .1
        .split_once("ParkCause::DataBatch => format!(")
        .expect("到上限的那一臂排在后面")
        .0;
    assert!(
        retry_arm.contains("essential_data::note_failed(dbnum, streak);")
            && retry_arm.contains("还会自动重试")
            && !retry_arm.contains("重扫不再自动重跑该库"),
        "没到上限：约一轮重试，说还会重试几次，不说停跑: {retry_arm}"
    );
    // 记账与退避在同一把锁里做完（中间不留「没停、也没退避」的空当），而且排在约重扫之前：约的那一轮扫到它时，
    // 账本上的退避一定已经到期。
    let booking = body
        .split_once("let (streak, wait) = {")
        .expect("记账那一块")
        .1
        .split_once("\n    };")
        .expect("记账那一块收口")
        .0;
    assert!(
        booking.contains("let mut ledger = batch_failure_ledger();")
            && booking.contains("ledger.record_caused(")
            && booking.contains("ledger.hold_until(dbnum, Instant::now() + wait);")
            && booking.matches("batch_failure_ledger()").count() == 1,
        "记账与退避用同一把锁: {booking}"
    );
    let hold = body
        .find("ledger.hold_until(dbnum, Instant::now() + wait);")
        .expect("账本上记下退避到期的时刻");
    let note = body
        .find("essential_data::note_failed(dbnum, streak);")
        .expect("约重扫");
    assert!(hold < note, "先记账本上的退避，后约重扫: {body}");
    assert!(
        body.contains("ParkCause::DataBatch => data_batch_park_after(phase),"),
        "数据批次失败的上限按相取: {body}"
    );
    assert_eq!(
        body.matches("essential_data::note_failed(").count(),
        1,
        "到了上限不再约重试: {body}"
    );
}


/// ADR-110：必备数据库（Meta 相）的数据批次前两次失败不停自动重跑——重扫照样排它——第 3 次才停；成功一次清零，
/// 右端前进从 1 数起。设计库、目录库照旧第 1 次就停。上限随记账存下，判停与 `/health` 不必再问这个库是哪一相的。
#[test]
fn meta_batches_park_on_the_third_failure_and_design_batches_on_the_first() {
    use crate::data_interface::initialization_phase::DataPhase;
    assert_eq!(data_batch_park_after(DataPhase::Meta), 3);
    assert_eq!(
        data_batch_park_after(DataPhase::Meta),
        crate::data_interface::essential_data::PARK_AFTER,
        "与必备数据那本账的重试次数是同一个数"
    );
    assert_eq!(data_batch_park_after(DataPhase::Catalogue), DATA_BATCH_PARK_AFTER);
    assert_eq!(data_batch_park_after(DataPhase::Design), DATA_BATCH_PARK_AFTER);
    assert_eq!(DATA_BATCH_PARK_AFTER, 1, "设计库照旧失败一次就停");

    let meta = data_batch_park_after(DataPhase::Meta);
    let mut ledger = BatchFailureLedger::default();
    let fail = |ledger: &mut BatchFailureLedger, end: i32| {
        ledger.record_caused(8191, end, "文件被占用", "t", ParkCause::DataBatch, meta)
    };
    assert_eq!(fail(&mut ledger, 1512), 1);
    assert!(
        ledger.parked_streak(8191, 1512).is_none(),
        "第 1 次失败：不停，重扫照样排它"
    );
    let peek = ledger.peek(8191, 1512).expect("账上有它");
    assert_eq!((peek.streak, peek.parked, peek.park_after), (1, false, 3));

    // 退避：记了「10 秒后才重试」，到期之前发现轮不排它；没记退避、到期了、文件长出新会话，都放行。
    let t0 = Instant::now();
    assert!(ledger.backoff(8191, 1512, t0).is_none(), "没记退避：不拦");
    ledger.hold_until(8191, t0 + Duration::from_secs(10));
    let backoff = ledger
        .backoff(8191, 1512, t0 + Duration::from_secs(4))
        .expect("退避没到期：这一轮不排");
    assert_eq!(
        (backoff.streak, backoff.park_after, backoff.left),
        (1, 3, Duration::from_secs(6))
    );
    assert_eq!(backoff.last_reason, "文件被占用");
    assert!(
        ledger.backoff(8191, 1513, t0).is_none(),
        "文件长出新会话：当场跑，不等退避"
    );
    assert!(
        ledger.backoff(8191, 1512, t0 + Duration::from_secs(10)).is_none(),
        "到期：放行"
    );
    let health = ledger.failure_snapshot().expect("账上有它");
    assert!(
        health["8191"]["retry_in_secs"].as_u64().is_some_and(|secs| secs <= 10),
        "/health 说得出离自动重试还有几秒: {health}"
    );
    ledger.hold_until(9999, t0 + Duration::from_secs(10));
    assert!(!ledger.entries.contains_key(&9999), "账上没有的库不凭空多一页");

    assert_eq!(fail(&mut ledger, 1512), 2);
    assert!(ledger.parked_streak(8191, 1512).is_none(), "第 2 次失败：还不停");
    assert!(
        ledger.backoff(8191, 1512, t0).is_none(),
        "记新的一次失败：上一次的退避作废，由记账的人重新填"
    );
    let health = ledger.failure_snapshot().expect("账上有它");
    assert_eq!(health["8191"]["parked"], false);
    assert_eq!(health["8191"]["park_after"], 3);
    assert_eq!(health["8191"]["auto_retry_left"], 1);

    assert_eq!(fail(&mut ledger, 1512), 3);
    let parked = ledger.parked_streak(8191, 1512).expect("第 3 次失败：停");
    assert_eq!((parked.streak, parked.park_after), (3, 3));
    assert!(parked.first_notice, "停的那一刻是首报");
    assert_eq!(parked.last_reason, "文件被占用");
    let health = ledger.failure_snapshot().expect("账上有它");
    assert_eq!(health["8191"]["parked"], true);
    assert_eq!(health["8191"]["auto_retry_left"], 0);
    // 已经停跑的不算退避（那是 park，另一条路报）。
    ledger.hold_until(8191, t0 + Duration::from_secs(3600));
    assert!(ledger.backoff(8191, 1512, t0).is_none());
    assert!(ledger.failure_snapshot().expect("账上有它")["8191"]["retry_in_secs"].is_null());

    // 成功一次清零：之后再失败从 1 数起，又有两次自动重试。
    ledger.clear(8191);
    assert_eq!(fail(&mut ledger, 1512), 1);
    assert!(ledger.parked_streak(8191, 1512).is_none());
    // 右端前进（有人存了新会话）同样从 1 数起。
    assert_eq!(fail(&mut ledger, 1512), 2);
    assert_eq!(fail(&mut ledger, 1513), 1);
    assert!(ledger.parked_streak(8191, 1513).is_none());

    // 设计库照旧：第 1 次就停。
    ledger.record_caused(
        7997,
        40,
        "解析失败",
        "t",
        ParkCause::DataBatch,
        data_batch_park_after(DataPhase::Design),
    );
    let design = ledger.parked_streak(7997, 40).expect("设计库第 1 次失败就停");
    assert_eq!((design.streak, design.park_after), (1, 1));
}


/// ADR-110：必备数据库的自动重试在等时，worker 这一圈不睡过它的到期时刻，平时照旧按兜底间隔醒；到期时主循环借
/// 「范围刷新重扫」那一位补一轮整面重扫——空闲轮不跑（暂停、没上弦、停跑）时也做。
#[test]
fn the_worker_wakes_up_for_a_due_essential_retry_and_sweeps() {
    assert_eq!(lap_sleep(None), IDLE_WAKE);
    assert_eq!(lap_sleep(Some(Duration::from_secs(10))), Duration::from_secs(10));
    assert_eq!(lap_sleep(Some(Duration::ZERO)), Duration::ZERO, "已经到期：不睡");
    assert_eq!(
        lap_sleep(Some(Duration::from_secs(300))),
        IDLE_WAKE,
        "不比兜底间隔睡得更久"
    );

    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let main_loop = source
        .split_once("async fn run_batch_worker(")
        .expect("run_batch_worker 必须存在")
        .1
        .split_once("/// 队列排空之后，worker 这一圈做什么")
        .expect("worker 主循环之后是 LapAfterDrain")
        .0;
    let due = main_loop
        .find("let retry_due = crate::data_interface::essential_data::take_due_retry();")
        .expect("主循环每圈问一次重试到期没有");
    let dirty = main_loop
        .find("SCOPE_DIRTY.store(true, Ordering::SeqCst);")
        .expect("到期借范围刷新重扫那一位：空闲轮在跑时由它的第一步去扫");
    let lap = main_loop.find("lap_after_drain(").expect("这一圈做什么的判定");
    assert!(due < dirty && dirty < lap, "先问到期、置重扫位，再判这一圈做什么");
    let call = main_loop[lap..]
        .split_once(");")
        .expect("调用收口")
        .0;
    assert!(
        call.contains("retry_due"),
        "到期也算「要重扫」：空闲轮不跑时照样做: {call}"
    );
    assert!(
        main_loop.contains("lap_sleep(")
            && main_loop.contains("crate::data_interface::essential_data::retry_wait()"),
        "这一圈睡多久要看离下一次重试还有多久: {main_loop}"
    );
    assert!(
        !main_loop.contains("wait_for_work(IDLE_WAKE)"),
        "不再固定睡一个兜底间隔: {main_loop}"
    );
    // 到期的那一轮重扫做完（或没做成）要收口：不收的话重扫一旦 panic，「正在重试」就一直挂着，启动那一步等到上限。
    let done = main_loop
        .find("crate::data_interface::essential_data::retry_lap_done();")
        .expect("到期的那一轮重扫做完要收口");
    let sleep = main_loop.find("lap_sleep(").expect("这一圈睡多久");
    assert!(lap < done && done < sleep, "收口排在这一圈的活之后、睡之前");
}


/// 「不再自动重跑」每次 park 只报一遍。
///
/// 重扫每个对账周期（默认 300s）都会再问一次，而答案在解除之前恒为是：不去重
/// 的话一个坏库一天往 `logs/` 灌近 300 行同一句话，真正要看的那条失败原因会被
/// 冲得找不着。另一半是复活之后要能重新报——右端前进是一次全新的 park 机会，
/// 沿用旧标记就会让第二次 park 悄无声息。
#[test]
fn a_park_announces_itself_once_per_episode() {
    let cap = DATA_BATCH_PARK_AFTER;
    let mut ledger = BatchFailureLedger::default();
    for _ in 0..cap {
        ledger.record(7997, 1034, "injected failure", "t");
    }

    assert!(
        ledger.parked_streak(7997, 1034).expect("park").first_notice,
        "第一次问必须是首报"
    );
    for _ in 0..3 {
        assert!(
            !ledger.parked_streak(7997, 1034).expect("park").first_notice,
            "同一次 park 只首报一遍"
        );
    }

    // 右端前进后重新连败到上限：这是新一轮 park，必须重新报一次。
    for _ in 0..cap {
        ledger.record(7997, 1040, "injected failure", "t");
    }
    assert!(
        ledger.parked_streak(7997, 1040).expect("park").first_notice,
        "复活后再 park 是新一轮，不能沿用旧标记"
    );
}


/// Spec 041：窥视与巡检同一条规矩，但账与「首次告知」都不动。
#[test]
fn peeking_at_the_failure_ledger_changes_nothing() {
    let mut ledger = BatchFailureLedger::default();
    assert!(ledger.peek(7997, 1034).is_none());
    for _ in 0..DATA_BATCH_PARK_AFTER {
        ledger.record(7997, 1034, "injected failure", "t");
    }

    for _ in 0..3 {
        let peek = ledger.peek(7997, 1034).expect("账上有这个库");
        assert!(peek.parked);
        assert_eq!(peek.last_reason, "injected failure");
        assert_eq!(peek.cause, ParkCause::DataBatch);
    }
    let newer = ledger.peek(7997, 1040).expect("右端前进也还是那一页");
    assert!(!newer.parked, "失败之后文件又有新会话的不算停");
    assert!(
        ledger.peek(7997, 1034).is_some(),
        "窥视不清账（巡检的 parked_streak 在右端前进时才清）"
    );
    assert!(
        ledger.parked_streak(7997, 1034).expect("park").first_notice,
        "窥视不消耗「首次告知」"
    );
}


/// 失败中途右端前进过一次：record 自己也要把旧账作废重数，
/// 不能把新窗口的第一次失败接在旧窗口的次数后面。
#[test]
fn a_failure_on_a_newer_end_restarts_the_streak() {
    let mut ledger = BatchFailureLedger::default();
    ledger.record(7997, 1034, "old window", "t");
    assert!(ledger.parked_streak(7997, 1034).is_some());
    assert_eq!(
        ledger.record(7997, 1040, "new window", "t"),
        1,
        "右端前进的失败按新一轮从 1 数"
    );
    let parked = ledger
        .parked_streak(7997, 1040)
        .expect("新窗口自己的第一次失败即停，不继承旧次数");
    assert_eq!(parked.streak, 1);
    assert_eq!(parked.last_reason, "new window");
}


/// mark_failed 的判据是数据窗口本身，不是任务终态标签（回退到旧写法
/// `matches!(state, Failed | Partial)` 就会红）：
/// 数据 Applied 而模型侧失败的 Partial 不得把数据阶段拉 Blocked——
/// 模型失败在进程内的生成根账本里，数据侧没有要重放的东西；
/// 反过来数据批次 Failed 折成的 Partial（有单元成功）必须照旧阻断。
#[test]
fn only_an_unsettled_data_window_blocks_the_data_phase() {
    use TaskState::*;

    // 数据窗口失败：无论终态标签是什么都阻断。
    assert!(batch_failure_blocks_data_phase(
        Failed,
        Some(BatchStatus::Failed)
    ));
    assert!(batch_failure_blocks_data_phase(
        Partial,
        Some(BatchStatus::Failed)
    ));

    // 数据已收口，失败在模型/副作用侧：不阻断。
    assert!(!batch_failure_blocks_data_phase(
        Partial,
        Some(BatchStatus::Applied)
    ));
    assert!(!batch_failure_blocks_data_phase(
        Failed,
        Some(BatchStatus::Applied)
    ));
    assert!(!batch_failure_blocks_data_phase(
        Partial,
        Some(BatchStatus::Skipped)
    ));

    // 没跑到数据步（冻结重扫失败、收口预检失败）：保守阻断。
    assert!(batch_failure_blocks_data_phase(Failed, None));
    assert!(batch_failure_blocks_data_phase(Partial, None));
}


/// GitHub #72 / ADR-090 D1：模型根失败按根退避重试，不 park。`ModelOnly` 的回执恒 `batch: None`，
/// 只按上一条的判据会把「有根没生成成」当成「没跑到数据步」记进数据批次连败账、第一次就停跑——
/// 2026-11-07 `model/rebuild` 注入一根失败（成功 953 / 失败 1）就是这样停住的，稳态补偿从此被 park 闸
/// 挡着，那根再没人重试。只要失败的根里还有一根在按退避重试，数据账就原样不动（不记、也不清）；
/// 一根可重试的都没有（没有逐根的账、或失败根都已判死）才照旧停跑。
#[test]
fn a_model_only_task_with_retriable_root_failures_leaves_the_data_failure_ledger_alone() {
    use crate::data_interface::batch_queue::BatchIntent::{
        ApplyWindow, ModelOnly, Reinitialize,
    };
    use DataFailureBooking::{Clear, Record, Untouched};
    use TaskState::*;

    // 现场那个形状：整库重排里一根失败、它还在赶，任务 partial。
    assert_eq!(data_failure_booking(ModelOnly, Partial, None, 1), Untouched);
    // 好几根都还在赶（房间计算器冻不出、整批都在退避）也一样。
    assert_eq!(
        data_failure_booking(ModelOnly, Partial, None, 954),
        Untouched
    );

    // 一根可重试的都没有，照旧记连败、停跑：冻结重扫 / 规划 / 前置动作失败、根全成了却败在
    // 收尾那一笔（没有逐根的账可托付）；失败的根都已判死（再排一条也只是把它们重算、重败一遍）。
    assert_eq!(data_failure_booking(ModelOnly, Failed, None, 0), Record);
    assert_eq!(data_failure_booking(ModelOnly, Partial, None, 0), Record);
    // 写入标记没落（`failed_window_result`：带一个 Failed 的 batch），有没有可重试的根都是数据失败。
    assert_eq!(
        data_failure_booking(ModelOnly, Failed, Some(BatchStatus::Failed), 0),
        Record
    );
    assert_eq!(
        data_failure_booking(ModelOnly, Partial, Some(BatchStatus::Failed), 3),
        Record
    );

    // 带数据窗口的任务不走这条例外：没跑到数据步就是数据失败，哪怕单元清单里有还在赶的根。
    assert_eq!(data_failure_booking(ApplyWindow, Partial, None, 1), Record);
    assert_eq!(data_failure_booking(Reinitialize, Failed, None, 0), Record);
    // 数据 Applied、模型侧失败的窗口批：数据窗口收口了，清账（上一条测试的口径，不变）。
    assert_eq!(
        data_failure_booking(ApplyWindow, Partial, Some(BatchStatus::Applied), 1),
        Clear
    );
    // 成了的任务清账，`ModelOnly` 也一样（原有行为）。
    assert_eq!(data_failure_booking(ModelOnly, Succeeded, None, 0), Clear);
    assert_eq!(
        data_failure_booking(ApplyWindow, Succeeded, Some(BatchStatus::Applied), 0),
        Clear
    );
}


/// 「可重试的失败根」= 单元没生成成、且生成根账本上还在赶。生成报错与不算这根自己的错的失败
/// （刷盘、房间）都算；退避中没重算的那根账本原样留着，也算；判死的不算——它不退避、不进「还在赶」，
/// 再排多少条 `ModelOnly` 都一样；生成成了的、账本上没有的（根号解析不出来）不算。
#[test]
fn retriable_root_failures_are_the_failed_units_the_ledger_is_still_chasing() {
    use crate::data_interface::model_root_ledger as ledger;
    // 账本是进程全局的：用自己的 dbnum，别和别的测试互清。
    let dbnum = 994_201;
    ledger::forget_dbnum(dbnum);
    let on = |root: &str, status: UnitGenStatus| ModelUnitResult {
        dbnum,
        ..unit(root, status)
    };

    mark_generation_failed(
        dbnum,
        "24384/7",
        "EQUI",
        1139,
        "manifold boolean failed",
        FailureEvidence::RootFault,
    );
    mark_generation_failed(
        dbnum,
        "24384/8",
        "BRAN",
        1139,
        "write-behind exhausted",
        FailureEvidence::Circumstance,
    );
    for _ in 0..ledger::DEAD_ROOT_STREAK {
        mark_generation_failed(
            dbnum,
            "24384/9",
            "BRAN",
            1139,
            "db 7004 会话 3 的索引里没有 15196/40431",
            FailureEvidence::RootFault,
        );
    }
    ledger::record_generated_str(dbnum, "24384/10", "EQUI", 1139);

    let units = [
        on("24384/7", UnitGenStatus::Failed),
        on("24384/8", UnitGenStatus::Failed),
        on("24384/9", UnitGenStatus::Failed),
        on("24384/10", UnitGenStatus::Generated),
        on("not-a-refno", UnitGenStatus::Failed),
    ];
    assert_eq!(
        retriable_root_failures(&units),
        2,
        "7 与 8 还在赶；9 已判死；10 成了；解析不出的不在账本里"
    );
    assert_eq!(
        retriable_root_failures(&units[2..]),
        0,
        "只剩判死的根：没有人会按退避再试它，这种 ModelOnly 照旧停跑"
    );
    // 退避中、这一轮没重算的根：单元记失败、账本那一条原样留着——它仍然算可重试。
    let now = Instant::now();
    let root = ledger::parse_root("24384/7").unwrap();
    assert!(ledger::deferral(dbnum, root, 1139, now).is_some());
    assert_eq!(retriable_root_failures(&units[..1]), 1);

    // 判据接上去：有可重试的根 → 数据账不动；只剩判死的根 → 记连败停跑。
    use crate::data_interface::batch_queue::BatchIntent::ModelOnly;
    assert_eq!(
        data_failure_booking(
            ModelOnly,
            TaskState::Partial,
            None,
            retriable_root_failures(&units)
        ),
        DataFailureBooking::Untouched
    );
    assert_eq!(
        data_failure_booking(
            ModelOnly,
            TaskState::Partial,
            None,
            retriable_root_failures(&units[2..])
        ),
        DataFailureBooking::Record
    );
    ledger::forget_dbnum(dbnum);
}


/// 上面的判据只有接在 `run_one_batch` 的收口上才算数：三种去向由它分派，可重试的根数取自
/// 本任务的单元清单；`Untouched` 那一臂里既不许挂数据阶段阻断、也不许动连败账。
#[test]
fn run_one_batch_books_data_failures_through_the_booking_verdict() {
    let source = concat!(include_str!("../../batch_worker/task_context.rs"), "\n", include_str!("../../batch_worker/failure_ledger.rs"), "\n", include_str!("../../batch_worker/runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn run_one_batch(")
        .expect("run_one_batch 必须存在")
        .1
        .split_once("pub(crate) enum ExplicitFlag")
        .expect("run_one_batch 之后是 ExplicitFlag")
        .0;
    assert!(
        body.contains("let retriable = retriable_root_failures(&result.units);")
            && body.contains(
                "let booking = data_failure_booking(job.intent, state, batch_status, retriable);"
            ),
        "连败账的去向必须由 data_failure_booking 判，可重试的根数取自本任务的单元清单: {body}"
    );
    // 整库重排的次数上限接在它后面：只在「整库重排 + 败在可重试的根上」时记一次，到没到上限由
    // capped_booking 改判；分派的是改判之后的去向。
    let verdict = body
        .split_once("let booking = data_failure_booking(")
        .expect("先判去向")
        .1
        .split_once("match booking {")
        .expect("再按（过了上限那一道的）去向分派")
        .0;
    assert!(
        verdict.contains("booking == DataFailureBooking::Untouched")
            && verdict.contains("&& whole_library_model_only(&job))")
            && verdict.contains(
                ".then(|| note_whole_library_failure(job.dbnum, observed_end_sesno, &last_failure));"
            )
            && verdict.contains(
                "let (booking, park_cause) = capped_booking(booking, job.intent, whole_library_run.as_ref());"
            ),
        "整库重排的次数只在 Untouched 的整库 ModelOnly 上记，去向经 capped_booking 改判: {verdict}"
    );
    let untouched = body
        .split_once("DataFailureBooking::Untouched => {")
        .expect("Untouched 那一臂")
        .1
        .split_once("DataFailureBooking::Clear => {")
        .expect("Untouched 之后是 Clear")
        .0;
    for forbidden in [
        "mark_failed(",
        "note_batch_failure(",
        "batch_failure_ledger()",
    ] {
        assert!(
            !untouched.contains(forbidden),
            "败在可重试的根上的 ModelOnly 不许出现 `{forbidden}`: {untouched}"
        );
    }
}


/// 整库重排的次数上限（2026-11-11 用户定：连续几次失败后停下等人）。模型水位从没盖过的库，稳态补偿每次
/// 重排都是整库；败在还会重试的根上本来不停跑。到上限前去向还是 `Untouched`（照常重试），到上限改判
/// `Record`（停跑，原因另记）；上限 0 = 不限；不是整库重排的任务、别的去向都不受这一道影响。
#[test]
fn a_whole_library_rebuild_keeps_retrying_below_the_limit_and_parks_at_it() {
    use crate::data_interface::batch_queue::BatchIntent::{ApplyWindow, ModelOnly};
    use DataFailureBooking::{Clear, Record, Untouched};
    let run = |failed_runs, limit| WholeLibraryRun { failed_runs, limit };
    let booking = |booking, intent, run: Option<WholeLibraryRun>| {
        capped_booking(booking, intent, run.as_ref())
    };

    // 缺省上限 3：第 1、2 次照常重试，第 3 次停。
    assert_eq!(crate::options::MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT, 3);
    assert_eq!(booking(Untouched, ModelOnly, Some(run(1, 3))).0, Untouched);
    assert_eq!(booking(Untouched, ModelOnly, Some(run(2, 3))).0, Untouched);
    assert_eq!(
        booking(Untouched, ModelOnly, Some(run(3, 3))),
        (Record, ParkCause::WholeLibraryRetryLimit)
    );
    assert_eq!(
        booking(Untouched, ModelOnly, Some(run(4, 3))),
        (Record, ParkCause::WholeLibraryRetryLimit),
        "停着的时候人工重排又败一次：仍停着"
    );
    // 上限 1 = 第一次就停；上限 0 = 不限。
    assert_eq!(booking(Untouched, ModelOnly, Some(run(1, 1))).0, Record);
    assert_eq!(booking(Untouched, ModelOnly, Some(run(99, 0))).0, Untouched);
    assert!(!run(99, 0).capped() && run(3, 3).capped() && !run(2, 3).capped());

    // 不是整库重排（盖过水位的库只重算欠账的根，不记这一栏）：照 ADR-090 D1 不停跑，仍由判死线管。
    assert_eq!(booking(Untouched, ModelOnly, None).0, Untouched);
    // 别的去向不被这一道改写；停跑的原因按任务种类记。
    assert_eq!(
        booking(Record, ModelOnly, None),
        (Record, ParkCause::ModelOnly),
        "失败的根全部判死 / 没有逐根的账可托付：0001 的停法，原因记 model_only"
    );
    assert_eq!(
        booking(Record, ApplyWindow, None),
        (Record, ParkCause::DataBatch)
    );
    assert_eq!(booking(Clear, ModelOnly, None).0, Clear);

    // 三种原因各有自己的词；人工那一条都是 `update/execute`（通用的「再试一次」），模型侧停下来的库另点名整库重排。
    assert_eq!(ParkCause::DataBatch.as_str(), "data_batch");
    assert_eq!(ParkCause::ModelOnly.as_str(), "model_only");
    assert_eq!(
        ParkCause::WholeLibraryRetryLimit.as_str(),
        "whole_library_retry_limit"
    );
    assert!(
        ParkCause::DataBatch
            .unblock()
            .join("")
            .contains("update/execute")
    );
    for cause in [ParkCause::ModelOnly, ParkCause::WholeLibraryRetryLimit] {
        let unblock = cause.unblock().join("");
        assert!(
            unblock.contains("POST /api/v1/update/execute")
                && unblock.contains("/model/rebuild"),
            "{unblock}"
        );
    }
}
