use super::*;
use super::super::*;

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

#[cfg(test)]
#[test]
fn assert_refresh_candidate_snapshot_contract() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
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
    assert_eq!(lines[BATCH_WARNINGS_LOGGED], "[WARN] 数据批次告警 dbnum=5101: 另有 2 条，见任务回执");
    let batch = pin_slice(
        &concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs")),
        "async fn execute_frozen_batch(",
        "\npub(crate) fn batch_warning_lines(",
    );
    let summary = batch.find("数据批次 阶段耗时").expect("summary line");
    let spelled = batch.find("batch_warning_lines(job.dbnum, &result.warnings)").expect("批次收尾要把告警原文打出来");
    assert!(summary < spelled, "原文跟在汇总行后面");
}

#[test]
fn closing_an_initialization_aligns_the_unit_counts_instead_of_adding() {
    let unit = |status| ModelUnitResult { dbnum: 7997, ..super::unit("24384/3", status) };
    let registry = TaskRegistry::default();
    registry.insert_queued_batch("T-init", "P", 7997, "DESI", 1, None, 2, None);
    registry.set_unit_totals("T-init", 3);
    registry.set_units_done("T-init", 3);
    registry.set_units_failed("T-init", 1);
    registry.set_unit_totals("T-init", 0);
    let entry = registry.get("T-init").expect("task row");
    assert_eq!((entry.total_units, entry.units_done), (Some(3), Some(3)));
    let units = [unit(UnitGenStatus::Generated), unit(UnitGenStatus::Failed), unit(UnitGenStatus::Generated),];
    align_initialization_units(&registry, "T-init", &units);
    let entry = registry.get("T-init").expect("task row");
    assert_eq!((entry.total_units, entry.units_done, entry.units_failed), (Some(3), Some(3), Some(1)));
    let fresh = TaskRegistry::default();
    fresh.insert_queued_batch("T-quiet", "P", 7997, "DESI", 1, None, 2, None);
    align_initialization_units(&fresh, "T-quiet", &units[..1]);
    let entry = fresh.get("T-quiet").expect("task row");
    assert_eq!((entry.total_units, entry.units_done, entry.units_failed), (Some(1), Some(1), None));
}

#[test]
fn the_batch_side_barrier_needs_the_frozen_end_a_clean_batch_and_every_unit() {
    let unit = |status| ModelUnitResult { noun: "PANE".into(), ..super::unit("24384/3", status) };
    assert!(batch_round_complete(Some(42), 42, ManualUpdateStatus::Success, &[unit(UnitGenStatus::Generated)]));
    assert!(
        !batch_round_complete(Some(41), 42, ManualUpdateStatus::Success, &[unit(UnitGenStatus::Generated)]),
        "没追平冻结右端不算完成"
    );
    assert!(
        !batch_round_complete(Some(42), 42, ManualUpdateStatus::Partial, &[unit(UnitGenStatus::Generated)]),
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

/// 而「未触根到 T 仍有效」在 ADR-079 之后没有别的载体——`gen_root` 退役了，库里一行都不改，
#[test]
fn a_window_with_no_model_work_still_stamps_the_model_watermark() {
    use aios_increment::task_end::{RoomGenerationStamp, TaskEnd, TaskModelOutcome};
use crate::runtime_exec::task_end::{render_task_end_tail};
    use crate::model::write_behind::RootsFlushOutcome;
    assert!(batch_round_complete(Some(42), 42, ManualUpdateStatus::Success, &[]), "regen 为空的窗口也是一轮完整的追平");
    let flush = RootsFlushOutcome::default();
    assert!(flush.all_acked(), "空的刷盘判决就是全 ACK");
    let outcome = model_outcome_of(&flush, None, RoomGenerationStamp::Untouched);
    assert_eq!(
        outcome,
        TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Untouched,
        },
        "没有根要等，模型半边就是全成"
    );
    let sql = render_task_end_tail(&TaskEnd {
        dbnum: 8000,
        target_sesno: 26,
        data: None,
        target_time: None,
        model: Some(outcome),
        model_base_sesno: None,
    });
    assert!(sql.contains("model_sesno = math::max([model_sesno ?: 0, 26])"), "零根重生成 ≠ 水位不动: {sql}");
    assert!(sql.contains("WHERE (applied_sesno ?: 0) >= 26"), "前移仍受数据水位闸约束（M2）: {sql}");
}

#[tokio::test]
async fn disabled_window_keeps_a_model_gap_but_an_executed_empty_window_can_settle() {
    use aios_increment::reconcile::startup_model_recovery_plan;
    use aios_increment::task_end::{RoomGenerationStamp, TaskEnd};
    use crate::runtime_exec::table_parity::fresh_mem_db;

    let db = fresh_mem_db("model_stage", "window").await.unwrap();
    for enabled in [false, true] {
        db.query("UPSERT dbnum_watermark:8000 SET applied_sesno=727, model_sesno=726, model_generator='previous';
                  UPSERT dbnum_write_state:8000 SET status='writing';")
            .await.unwrap().check().unwrap();
        let deferred = model_phase_is_deferred(enabled, true);
        let complete = batch_round_complete(Some(727), 727, ManualUpdateStatus::Success, &[]);
        let execution = ModelPhase::for_window(false, deferred);
        let model = (complete && execution.awaits_durable("DESI")).then(|| {
            model_outcome_of(&Default::default(), None, RoomGenerationStamp::Untouched)
        });
        let end = TaskEnd {
            dbnum: 8000, target_sesno: 727, target_time: None, data: None,
            model, model_base_sesno: Some(726),
        };
        let receipt = crate::runtime_exec::task_end::commit_task_end_on(&db, &end).await.unwrap();
        let mut result = db.query("SELECT VALUE applied_sesno FROM dbnum_watermark:8000;
            SELECT VALUE model_sesno FROM dbnum_watermark:8000;
            SELECT VALUE status FROM dbnum_write_state:8000;
            SELECT VALUE model_generator FROM dbnum_watermark:8000;")
            .await.unwrap().check().unwrap();
        let applied: Vec<i32> = result.take(0).unwrap();
        let watermarks: Vec<i32> = result.take(1).unwrap();
        let markers: Vec<String> = result.take(2).unwrap();
        assert_eq!(applied, [727]);
        assert_eq!(markers, ["finished"]);
        assert_eq!(watermarks, [if enabled {727} else {726}], "deferred={deferred}");
        assert_eq!(receipt.model_sesno, enabled.then_some(727));
        assert_eq!(startup_model_recovery_plan(applied[0], watermarks[0])
            .map(|plan| plan.model_start_sesno), (!enabled).then_some(726));
        if !enabled {
            let generator: Vec<String> = result.take(3).unwrap();
            assert_eq!(generator, ["previous"]);
        }
    }
}

#[test]
fn room_membership_off_does_not_block_desi_model_settlement() {
    assert!(batch_round_complete(Some(42), 42, ManualUpdateStatus::Success, &[]), "房间开关关闭不改变模型任务自己的完成判据");
    let production = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"))
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes tests").0;
    assert!(!production.contains("room_membership_allows_model_settlement"), "房间开关不得重新成为 model_sesno 的收尾门");
    assert!(!production.contains("房间归属未参与根事务，本轮拒绝推进模型水位"), "关闭房间不能再把成功的模型任务降成 Partial");
}

/// ADR-076 D2 / D5（增量路计划 S2）：持久档不再把水位交给 write-behind 代盖——任务先等自己那批根
#[test]
fn the_task_stamps_model_sesno_only_after_its_roots_are_durable() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let tail = source
        .split_once("let flush = if result.model_phase.awaits_durable(&job.db_type)")
        .expect("DESI durable barrier")
        .1
        .split_once("// 最终任务回执的双水位判决")
        .expect("settlement boundary").0;
    let (barrier, closing) = tail
        .split_once("registry.set_stage(&job.task_id, \"task_end\")")
        .expect("closing tail follows the barrier");
    assert!(barrier.contains("await_units_durable("), "任务先等本批根刷盘: {barrier}");
    assert!(barrier.contains("\"durable_pending\""));
    assert!(!barrier.contains("commit_task_end_on("), "等完之前不许写库: {barrier}");
    assert_contains_all(closing, &["commit_task_end_on(", "model: model_outcome"]);
    for retired in [
        "enqueue_model_watermark_write_behind",
        "request_settlement",
        "store_mode().is_durable()",
        "so the next increment need not wait",
    ] {
        assert!(!tail.contains(retired), "持久 / 非持久二分已消失，`{retired}` 不许回来: {tail}");
    }
}

/// 从前栅栏整个躲在 `round_complete` 后面——write-behind 里判死的根没人放弃、不逐出投影、不进账本，
/// 运行过模型阶段的 DESI 任务即使被截窗也等，跳过与初始化自收尾均不等。
#[test]
fn the_durable_barrier_applies_whenever_the_model_half_ran_not_only_on_catch_up() {
    assert!(!ModelPhase::Skipped.awaits_durable("DESI"));
    assert!(ModelPhase::Executed.awaits_durable("DESI"));
    assert!(ModelPhase::Executed.awaits_durable("desi"));
    assert!(!ModelPhase::ClosedByInitialization.awaits_durable("DESI"), "初始化双 lane 编排自己收尾，这里不再等");
    for deferred in [true, false] {
        let init = ModelPhase::for_window(true, deferred);
        assert_eq!(init, ModelPhase::ClosedByInitialization);
        assert!(!init.awaits_durable("DESI"));
    }
    for other in ["CATA", "SYST", "DICT", "PROP", ""] {
        assert!(!ModelPhase::Executed.awaits_durable(other), "{other:?} 没有模型半边可等");
    }
}

/// 同一条的源码钉：栅栏在 `round_complete` 之外，盖水位的那一段在 `round_complete` 之内。
#[test]
fn the_durable_barrier_is_outside_the_catch_up_gate_and_the_stamp_is_inside() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("async fn execute_frozen_batch(")
        .expect("execute_frozen_batch exists")
        .1
        .split_once("// 最终任务回执的双水位判决")
        .expect("W1 marker").0;
    let (before_barrier, from_barrier) = body
        .split_once("let flush = if result.model_phase.awaits_durable(&job.db_type)")
        .expect("the barrier is gated by the pure predicate");
    assert!(before_barrier.contains("let round_complete = batch_round_complete("), "追平判据算在栅栏之前，栅栏却不拿它当条件: {before_barrier}");
    let (barrier, after_barrier) = from_barrier
        .split_once("if let Some(flush) = flush.as_ref().filter(|_| round_complete)")
        .expect("the stamp block is gated by round_complete");
    assert!(barrier.contains("await_units_durable("), "栅栏本体在追平门之前: {barrier}");
    assert!(barrier.contains("abandon_undurable_roots("), "判死 / 用尽的根在追平门之前就放弃、记账: {barrier}");
    assert!(!barrier.contains("round_complete"), "栅栏不许再问追平: {barrier}");
    assert!(!barrier.contains("model_outcome = Some("), "栅栏里不盖水位: {barrier}");
    let stamp = after_barrier
        .split_once("registry.set_stage(&job.task_id, \"task_end\")")
        .expect("closing tail follows the stamp block").0;
    assert!(stamp.contains("model_outcome = Some("), "盖水位的结论只在追平那一窗算: {stamp}");
    assert!(!stamp.contains("await_units_durable("), "追平门里不再有第二道栅栏: {stamp}");
    assert_eq!(body.matches("await_units_durable(").count(), 1, "整个执行体只有一道栅栏: {body}");
}

/// ADR-076 D5：`model_sesno` 只有任务一个写者——write-behind 与适配层都不再碰收尾事务。
#[test]
fn nothing_outside_the_task_writes_model_sesno() {
    for (name, source) in [
        ("model_write_behind.rs", include_str!("../../../model/write_behind.rs")),
        ("model_db_adapter.rs", include_str!("../../../model/db_adapter.rs")),
    ] {
        let production = source
            .split_once("#[cfg(test)]")
            .map_or(source, |(production, _)| production);
        for forbidden in [
            "commit_task_end_on",
            "request_settlement",
            "enqueue_model_watermark_write_behind",
        ] {
            assert!(!production.contains(forbidden), "{name} 不许出现 `{forbidden}`：水位是任务收尾那一笔的");
        }
    }
}

/// 增量路计划 D3：判死的根记进 `dead_roots`、对应单元记 Failed 带 `durable flush:`，收尾那一笔
#[test]
fn an_abandoned_root_leaves_the_task_partial_the_watermark_unstamped_and_the_marker_finished() {
    use aios_increment::task_end::{RoomGenerationStamp, TaskEnd, TaskModelOutcome};
use crate::runtime_exec::task_end::{render_task_end_tail};
    use crate::model::write_behind::RootsFlushOutcome;
    use e3d_io::refno::RefNo;
    let blocked = RefNo::new(8000, 7);
    let fine = RefNo::new(8000, 8);
    let flush = RootsFlushOutcome {
        acked: vec![fine],
        blocked: vec![(blocked, "room calculator unavailable".into())],
        exhausted: Vec::new(),
    };
    let stamps = Some(std::collections::BTreeMap::from([(7000, 13)]));
    let outcome = model_outcome_of(&flush, stamps.clone(), RoomGenerationStamp::Aligned("gen-not-stamped".to_owned()));
    assert_eq!(
        outcome,
        TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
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
    let mut units = vec![unit("8000/7", UnitGenStatus::Generated), unit("8000/8", UnitGenStatus::Generated),];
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
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: false,
            dead_roots: 0,
            catalogue_sessions: None,
            room_generation: RoomGenerationStamp::Untouched,
        },
        "预算用尽的放弃但不算死"
    );
    assert_eq!(
        model_outcome_of(
            &RootsFlushOutcome { acked: vec![fine, blocked],..Default::default() },
            stamps.clone(),
            RoomGenerationStamp::Aligned("efd4ebe1".to_owned()),
        ),
        TaskModelOutcome {
            whole_library: false,
            catalogue_observations: Default::default(),
            all_roots_ok: true,
            dead_roots: 0,
            catalogue_sessions: stamps,
            room_generation: RoomGenerationStamp::Aligned("efd4ebe1".to_owned()),
        },
        "全 ACK 才盖，落款与 durable 侧房间就绪承诺随之"
    );
    assert_eq!(generated_roots(&units), vec![fine], "只等生成成功的根");
}

#[test]
fn only_a_task_that_speaks_for_the_whole_library_stamps_the_durable_room_generation() {
    use aios_increment::task_end::RoomGenerationStamp;
    let now = || Ok(Some("efd4ebe1".to_owned()));
    let blocked = || Err(anyhow::anyhow!("blocked"));
    assert_eq!(room_generation_stamp_of(now(), LibraryRoomClaim::None), RoomGenerationStamp::Untouched);
    for now in [now(), Ok(Some("ffff0000".to_owned())), blocked()] {
        assert_eq!(
            room_generation_stamp_of(now, LibraryRoomClaim::Recomputed("efd4ebe1")),
            RoomGenerationStamp::Aligned("efd4ebe1".to_owned()),
            "边是重算那台算的，盖它的代号"
        );
    }
    assert_eq!(
        room_generation_stamp_of(
            now(),
            LibraryRoomClaim::Rebuilt { started_at: Some("efd4ebe1"), },
        ),
        RoomGenerationStamp::Aligned("efd4ebe1".to_owned())
    );
    assert_eq!(
        room_generation_stamp_of(
            now(),
            LibraryRoomClaim::Rebuilt { started_at: Some("00aa11bb"), },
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
            LibraryRoomClaim::Rebuilt { started_at: Some("efd4ebe1"), },
        ),
        RoomGenerationStamp::Untouched,
        "此刻取不到就不盖，不拿空字串冒充一代"
    );
    for claim in [
        LibraryRoomClaim::None,
        LibraryRoomClaim::Recomputed("efd4ebe1"),
        LibraryRoomClaim::Rebuilt { started_at: Some("efd4ebe1"), },
    ] {
        assert_eq!(room_generation_stamp_of(Ok(None), claim), RoomGenerationStamp::Cleared, "{claim:?}");
    }

    // 源码钉：两路的代号各有出处——整库重算的载荷来自 `rooms.resident_generation()`，整库重排的
    let source = worker_production();
    assert!(
        source.contains("RoomRecomputeVerdict::WholeLibrary(rooms.resident_generation().to_string())"),
        "整库重算的结论带着重算那台计算器的代号"
    );
    let model_only = source.split_once("async fn execute_model_only_body(").expect("ModelOnly 执行体").1;
    let refresh = model_only.find("refresh_reference_at(job.dbnum,").expect("开工前对齐");
    let recorded = model_only.find("let room_generation_at_start =").expect("对齐之后记一次代号");
    assert!(refresh < recorded && recorded < model_only.find("run_unit_worklist(").unwrap(), "开工代号在对齐之后、生成之前记下");
    assert!(source.contains("result.room_generation_at_start.as_deref()"), "收尾从回执里取开工代号来比");
}

#[test]
fn a_partial_coverage_recompute_keeps_the_watermark_but_never_claims_library_alignment() {
    use RoomRecomputeVerdict::*;
    for (verdict, rooms_ok, speaks) in [
        (WholeLibrary("efd4ebe1".to_owned()), true, Some("efd4ebe1")),
        (Targeted("efd4ebe1".to_owned()), true, Some("efd4ebe1")),
        (PartialCoverage, true, None),
        (Disabled, true, None),
        (Failed, false, None),
    ] {
        assert_eq!(verdict.rooms_ok(), rooms_ok, "{verdict:?}");
        assert_eq!(verdict.library_generation(), speaks, "只有整库那一档说得了对齐到哪一代——重算那台计算器的代号: {verdict:?}");
    }
    let none: Option<RoomRecomputeVerdict> = None;
    assert!(none.as_ref().is_none_or(RoomRecomputeVerdict::rooms_ok));
    assert!(none.as_ref().and_then(RoomRecomputeVerdict::library_generation).is_none());
    use e3d_io::refno::RefNo;
    let a = RefNo::new(8000, 1);
    let b = RefNo::new(8000, 2);
    let c = RefNo::new(8000, 3);
    assert_eq!(room_recompute_uncovered(Some(&[a, b]), &[b, a]), Some(vec![]), "投影里有 DbSet@T 的每一根 = 整库（顺序无关）");
    assert_eq!(room_recompute_uncovered(Some(&[a, b, c]), &[a]), Some(vec![b, c]), "没覆盖到的按 DbSet@T 序点名");
    assert_eq!(room_recompute_uncovered(Some(&[]), &[]), Some(vec![]), "空库：没有根要覆盖，整库成立");
    assert_eq!(room_recompute_uncovered(None, &[a]), None, "根清单枚举不出来 = 覆盖面未知，调用方按不全处理");
}

#[test]
fn unresolved_hits_that_no_longer_exist_at_the_target_are_ignored_and_the_rest_block_the_targeted_path()
 {
    use aios_core::{RefU64, RefnoEnum};
    use e3d_io::refno::RefNo;
    let refno = |id: u32| RefnoEnum::from(RefU64::from_two_nums(24383, id));
    let e3d = |id: u32| RefNo::new(24383, id);
    let (stuck, ignored) = split_unresolved_by_existence(&[refno(10), refno(20), refno(10), refno(30)], &[e3d(20), e3d(99)]);
    assert_eq!(stuck, vec![refno(10), refno(30)], "还在 T 上的按候选序、去重");
    assert_eq!(ignored, vec![refno(20)], "已不存在的忽略；gone 里多出来的不算候选");
    let (stuck, ignored) = split_unresolved_by_existence(&[refno(10), refno(20)], &[e3d(10), e3d(20)]);
    assert!(stuck.is_empty(), "一个都不在 T 上：定向照走");
    assert_eq!(ignored, vec![refno(10), refno(20)]);
    assert_eq!(split_unresolved_by_existence(&[], &[e3d(10)]), (Vec::new(), Vec::new()));
    let targeted = include_str!("../../../room/recompute.rs")
        .split_once("pub(crate) async fn recompute_targeted_for_library(")
        .expect("共享定向执行体")
        .1
        .split_once("\n}\r\n")
        .or_else(|| {
            include_str!("../../../room/recompute.rs")
                .split_once("pub(crate) async fn recompute_targeted_for_library(")
                .expect("共享定向执行体")
                .1
                .split_once("\n}\n")
        })
        .expect("end").0;
    let ask = targeted.find("window_root_plan::missing_at_target(").expect("先问 DbSet@T 上还在不在");
    let split = targeted.find("split_unresolved_by_existence(&unresolved, &gone)").expect("再分两半");
    let stuck_gate = targeted.find("if !stuck.is_empty() {").expect("只有还在 T 上的才拦");
    let recompute = targeted.find("recompute_dbnum_room_edges(").expect("重算");
    assert!(ask < split && split < stuck_gate && stuck_gate < recompute, "问 → 分 → 拦 → 重算，顺序不能乱: {targeted}");
    assert!(
        !targeted.contains("if !affected.unresolved.is_empty() {")
            && !targeted.contains("if !parked_unresolved.is_empty() {"),
        "不再对「折不出根」一刀切退整库: {targeted}"
    );
}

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
        (refno(20), vec![refno(600), refno(999)]),
        (refno(30), Vec::new()),
    ]);
    let (still_stuck, out_of_scope) = split_stuck_by_ancestry(
        &[refno(10), refno(20), refno(30), refno(40)],
        &ancestors,
        &[e3d(600), e3d(777)],
    );
    assert_eq!(out_of_scope, vec![refno(10)], "祖先都在、没有一级是根：范围之外，忽略");
    assert_eq!(still_stuck, vec![refno(20), refno(30), refno(40)], "链陈旧 / 链空 / 没有链的（40 不在表里）都说不了，仍卡住");
    assert_eq!(split_stuck_by_ancestry(&[], &ancestors, &[]), (Vec::new(), Vec::new()));
    let targeted = include_str!("../../../room/recompute.rs")
        .split_once("pub(crate) async fn recompute_targeted_for_library(")
        .expect("共享定向执行体")
        .1
        .split_once("\n}\r\n")
        .or_else(|| {
            include_str!("../../../room/recompute.rs")
                .split_once("pub(crate) async fn recompute_targeted_for_library(")
                .expect("共享定向执行体")
                .1
                .split_once("\n}\n")
        })
        .expect("end").0;
    let stuck_gate = targeted.find("if !stuck.is_empty() {").expect("还在 T 上的才往下问");
    let asked = targeted[stuck_gate..]
        .find("window_root_plan::missing_at_target(")
        .map(|at| stuck_gate + at)
        .expect("stuck 非空才问祖先链上的每一级还在不在");
    let split = targeted.find("split_stuck_by_ancestry(&stuck, &unresolved_ancestors, &gone_ancestors)").expect("再分一层");
    let still_gate = targeted.find("if !still_stuck.is_empty() {").expect("只有链陈旧 / 链空的才拦");
    let recompute = targeted.find("recompute_dbnum_room_edges(").expect("重算");
    assert!(
        stuck_gate < asked && asked < split && split < still_gate && still_gate < recompute,
        "拦 → 问祖先 → 分 → 只拦说不了的 → 重算，顺序不能乱: {targeted}"
    );
    assert!(
        targeted[still_gate..recompute].contains("return TargetedRecomputeOutcome::FallbackToWholeLibrary {"),
        "说不了的才退整库"
    );
    assert!(
        !targeted[stuck_gate..still_gate]
            .contains("return TargetedRecomputeOutcome::FallbackToWholeLibrary {")
            || targeted[stuck_gate..still_gate].contains("又查不出它们的祖先还在不在"),
        "stuck 非空本身不再退整库——只有问不出来（读文件失败）才退: {targeted}"
    );
}

/// 目录与房间落款必须看实际执行的模型范围。
#[test]
fn the_whole_library_eligibility_is_decided_in_one_place() {
    let source = worker_production();
    for (intent, floor, full) in [
        (BatchIntent::ApplyWindow, None, false),
        (BatchIntent::ApplyWindow, Some(0), true),
        (BatchIntent::ApplyWindow, Some(20), false),
        (BatchIntent::ModelOnly, None, true),
        (BatchIntent::ModelOnly, Some(0), true),
        (BatchIntent::ModelOnly, Some(20), false),
        (BatchIntent::Reinitialize, Some(0), true),
        (BatchIntent::Reinitialize, None, false),
    ] {
        assert_eq!(intent.requests_full_model(floor), full);
    }
    for caller in ["fn task_catalogue_stamps", "fn task_room_generation_stamp"] {
        let body = source
            .split_once(caller)
            .unwrap_or_else(|| panic!("{caller} exists"))
            .1;
        let body = &body[..body.find("\n}\n").unwrap_or(body.len())];
        assert!(body.contains("ModelPhase::WholeLibrary"), "{caller} 要看实际执行范围：{body}");
    }
}

#[test]
fn an_abandoned_root_is_evicted_from_the_projection_and_marked_failed_in_the_ledger() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let helper = pin_slice(&source, "async fn abandon_undurable_roots(", "\n}\n");
    for needle in [
        "abandon_roots(",
        "drop_cached_root(",
        "mark_generation_failed(",
        "FailureEvidence::Circumstance",
        "ManualUpdateStatus::Partial",
    ] {
        assert!(helper.contains(needle), "放弃的根少了一步 `{needle}`: {helper}");
    }
    assert_eq!(DURABLE_FLUSH_BUDGET.max_attempts_per_root, MAX_ATTEMPTS, "预算沿用进程内连败账的上限");
    assert_eq!(DURABLE_FLUSH_BUDGET.deadline, Duration::from_secs(600));
}

#[test]
fn an_abandoned_root_loses_its_stale_model_in_the_window_it_dies() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let task = source.split_once("async fn execute_frozen_batch(").expect("task").1;
    let abandon = task.find("abandon_undurable_roots(job.dbnum, &flush, &mut result)").expect("刷盘放弃");
    let retire = task.find("retire_newly_abandoned_roots(mgr, &mut result).await").expect("判死撤旧模型");
    let end = task.find("commit_task_end_on(").expect("收尾那一笔");
    assert!(abandon < retire && retire < end);
    let guard = task[..retire]
        .rfind("if flush.is_some() {").expect("只在模型半边跑过的任务里撤");
    assert!(abandon < guard);
    let retire = pin_slice(&source, "async fn retire_newly_abandoned_roots(", "\n}\n");
    assert!(retire.contains("service.delete_model_subtree(root)"));
    let helper = pin_slice(&source, "async fn retire_refused_roots<Fut>(", "\n}\n");
    let refused = helper.find("is_refused()").expect("只撤判死的");
    let delete = helper.find("delete(root).await").expect("调用清理模型");
    let restore = helper.find("ledger::restore(dbnum, root, entry)").expect("撤完记回已放弃");
    assert!(refused < delete && delete < restore, "{helper}");
}

#[test]
fn backing_off_roots_skip_generation_without_pushing_their_backoff_further() {
    use crate::model_domain::model_root_ledger as ledger;
    let dbnum = 994_101;
    ledger::forget_dbnum(dbnum);
    mark_generation_failed(dbnum, "24384/7", "BRAN", 726, "manifold boolean failed", FailureEvidence::RootFault);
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
    assert!(newer.is_empty(), "窗口右端前进 = 数据又变了，退避中也立刻重算");
    let (deferred, due) = split_backing_off_units(vec![task("24384/7", 726), task("24384/8", 726)], Instant::now());
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred[0].0.root_refno, "24384/7");
    assert_eq!(
        due.iter()
            .map(|task| task.root_refno.as_str())
            .collect::<Vec<_>>(),
        vec!["24384/8"]
    );
    let message = backoff_message(&deferred[0].1);
    assert!(message.contains("backing off") && message.contains("manifold boolean failed"), "{message}");
    assert_eq!(ledger::entry(dbnum, root).unwrap(), before, "挑拣不改账本");
    ledger::forget_dbnum(dbnum);
    let source = worker_production();
    let worklist = source.split_once("async fn run_unit_worklist(").expect("worklist").1;
    let split = worklist.find("split_backing_off_units(worklist").expect("退避挑拣");
    let snapshot = worklist.find("unit_room_snapshot::snapshot_on(").expect("房间「前」");
    assert!(split < snapshot, "退避的根不拍快照、不进生成器");
    assert!(!worklist[split..snapshot].contains("mark_generation_failed("), "退避跳过不算又一次失败");
}

#[test]
fn a_generation_failure_is_recorded_in_the_process_ledger_not_in_a_table() {
    use crate::model_domain::model_root_ledger as ledger;
    let dbnum = 994_100;
    ledger::forget_dbnum(dbnum);
    mark_generation_failed(dbnum, "24384/7", "BRAN", 726, "manifold boolean failed", FailureEvidence::RootFault);
    mark_generation_failed(dbnum, "garbage", "EQUI", 726, "ignored", FailureEvidence::RootFault);
    let census = ledger::census(dbnum);
    assert_eq!((census.chasing, census.abandoned, census.settled), (1, 0, 0));
    let root = ledger::parse_root("24384/7").unwrap();
    assert_eq!(ledger::chasing_roots(dbnum), std::collections::BTreeSet::from([root]));
    let entry = ledger::entry(dbnum, root).unwrap();
    assert_eq!(entry.status_label(), "failed");
    assert_eq!(entry.error(), Some("manifold boolean failed"));
    assert_eq!(entry.noun, "BRAN");
    assert_eq!(entry.source_end_sesno, 726, "失败记账写这一窗的右端，不再恒为 0");
    ledger::forget_dbnum(dbnum);
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let production = source
        .split(concat!("#[cfg(test)]\n", "mod tests"))
        .next().expect("production half");
    assert!(!production.contains("type::thing('gen_root'") && !production.contains("gen_root:"), "任务执行体不许再写逐根凭证行（ADR-079）");
}

#[test]
fn only_the_roots_own_generation_errors_count_towards_the_death_line() {
    use crate::model_domain::model_root_ledger as ledger;
    let dbnum = 994_102;
    ledger::forget_dbnum(dbnum);
    for _ in 0..ledger::DEAD_ROOT_STREAK * 2 {
        mark_generation_failed(dbnum, "24384/7", "BRAN", 726, "房间计算器冻不出", FailureEvidence::Circumstance);
    }
    for _ in 0..ledger::DEAD_ROOT_STREAK {
        mark_generation_failed(dbnum, "24384/8", "BRAN", 726, "manifold boolean failed", FailureEvidence::RootFault);
    }
    let census = ledger::census(dbnum);
    assert_eq!((census.chasing, census.abandoned), (1, 1));
    let entry = |root: &str| ledger::entry(dbnum, ledger::parse_root(root).unwrap()).unwrap();
    assert!(entry("24384/7").is_chasing());
    assert!(entry("24384/8").is_refused());
    ledger::forget_dbnum(dbnum);
    let busy = anyhow::Error::new(
        crate::runtime_exec::on_demand_model::ModelGenerationInProgress { root_refno: "24384/7".into(), },
    )
    .context("generate root 24384/7");
    let increment = IncrementHost::for_tests();
    assert_eq!(FailureEvidence::of(&increment, &busy), FailureEvidence::Circumstance);
    assert_eq!(FailureEvidence::of(&increment, &anyhow::anyhow!("manifold boolean failed")), FailureEvidence::RootFault);
}

#[test]
fn generation_paths_tell_the_ledger_whose_fault_a_failure_is() {
    let production = worker_production();
    assert!(production.contains("FailureEvidence::of(&mgr.increment, cause)"));
    let group = production.split_once("let whole_batch_failed = report.is_err();").expect("整批失败先记下").1;
    let group = &group[..group.find("ManualUpdateEvent::ModelUnitFinished").expect("逐根收尾")];
    assert!(group.contains("reported.is_some() && !whole_batch_failed"), "{group}");
}

#[test]
fn task_receipt_exposes_the_final_model_verdict_and_caught_up_time() {
    let mut receipt = model_receipt_fixture();
    receipt.remainder_task_id = Some("next".into());
    let json = serde_json::to_value(&receipt).expect("task receipt serializes");
    assert!(json.get("model_execution").is_none());
    let handoff = runner::model_request_receipt(&mut receipt);
    assert_eq!(handoff["model_request_outcome"], "handed_off");
    assert_eq!(handoff["model_successor_task_id"], "next");
    receipt.remainder_task_id = None;
    let skipped = runner::model_request_receipt(&mut receipt);
    assert_eq!(skipped["model_request_outcome"], "not_executed");
    assert_eq!(receipt.status, ManualUpdateStatus::Partial);
    receipt.status = ManualUpdateStatus::Success;
    receipt.model_phase = ModelPhase::WholeLibrary;
    receipt.model_execution = ModelExecution { planned: Some(Default::default()), stamped: true, ..Default::default() };
    receipt.model_progress = ModelWork { executed: true, ..Default::default() }
        .evaluate(ModelScope::WholeLibrary, true, true);
    let empty = runner::model_request_receipt(&mut receipt);
    assert_eq!(empty["model_request_outcome"], "covered");
    receipt.model_execution.planned = Some(frozen_plan(1));
    let missing = runner::model_request_receipt(&mut receipt);
    assert_eq!(missing["model_request_outcome"], "partial");
    assert_eq!(receipt.status, ManualUpdateStatus::Partial);
    assert_eq!(json["model_verdict"], "in_sync");
    assert_eq!(json["remainder_task_id"], "next");
    assert_eq!(json["model_caught_up_at"], "2026-09-05T17:01:43Z");
    assert!(json.get("room_calculator").is_none() && json.get("room_recompute").is_none(), "执行体内部的接力（计算器、重算请求）不进回执: {json}");
}

#[test]
fn unknown_plan_is_not_an_empty_window_and_missing_roots_block_the_stamp() {
    let mut result = model_receipt_fixture();
    result.model_phase = ModelPhase::WholeLibrary;
    result.check_model_plan();
    assert_eq!(result.status, ManualUpdateStatus::Partial);
    assert_eq!(runner::model_request_receipt(&mut result)["model_request_outcome"], "partial");

    result.units = (1..=952)
        .map(|id| super::unit(&format!("24384/{id}"), UnitGenStatus::Generated))
        .collect();
    result.model_execution.planned = Some(frozen_plan(953));
    result.status = ManualUpdateStatus::Success;
    result.check_model_plan();
    assert!(!batch_round_complete(Some(727), 727, result.status, &result.units));
    let missing = runner::model_request_receipt(&mut result);
    assert_eq!(missing["model_roots_planned"], 953);
    assert_eq!(missing["model_roots_succeeded"], 952);
    assert_eq!(missing["model_request_outcome"], "partial");

    result.units.push(super::unit("24384/953", UnitGenStatus::Generated));
    result.model_progress = ModelWork { executed: true, planned: 953, generated: 953, ..Default::default() }
        .evaluate(ModelScope::WholeLibrary, true, true);
    result.status = ManualUpdateStatus::Success;
    result.check_model_plan();
    assert_eq!(result.status, ManualUpdateStatus::Success);
    assert_eq!(runner::model_request_receipt(&mut result)["model_request_outcome"], "partial");
    result.status = ManualUpdateStatus::Success;
    result.model_execution.stamped = true;
    assert_eq!(runner::model_request_receipt(&mut result)["model_request_outcome"], "covered");
    result.units[0].status = UnitGenStatus::Failed;
    let failed = runner::model_request_receipt(&mut result);
    assert_eq!(failed["model_roots_succeeded"], 952);
    assert_eq!(failed["model_request_outcome"], "partial");
}

/// 相位完成还没看清楚）；环境变量改名后旧名仍被沿用并**报告**出来——静默忽略
#[test]
fn the_session_budget_is_the_configured_value_and_honours_the_legacy_name_loudly() {
    assert_eq!(window_session_budget_from(None, None), (None, false));
    assert_eq!(window_session_budget_from(Some("0"), None), (None, false));
    assert_eq!(window_session_budget_from(Some(" 3 "), None), (Some(3), false));
    assert_eq!(window_session_budget_from(Some("abc"), None), (None, false));
    assert_eq!(window_session_budget_from(None, Some("5")), (Some(5), true));
    assert_eq!(window_session_budget_from(Some("2"), Some("5")), (Some(2), false));
    assert_eq!(window_session_budget_from(None, Some("0")), (None, false));
    assert_eq!(effective_window_session_budget(990_001, 1), None);
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let production = source
        .split_once("\n#[cfg(test)]")
        .expect("production code precedes the test modules").0;
    assert!(
        !production.contains("static NARROWED_WINDOW_BUDGET")
            && !production.contains("fn narrow_window_session_budget"),
        "触顶收窄随 kv-mem 暂存一起退役（ADR-056），不得重新出现"
    );
}

/// `file_latest_sesno` 与 `previous_observed_sesno` 必须原样沿用冻结批次：
#[test]
fn a_window_remainder_is_a_continuation_not_a_fresh_observation() {
    use crate::runtime_exec::increment_host::{BatchIntent, DataPhase, FrozenBatch};
    use std::path::PathBuf;
    let job = FrozenBatch {
        model_start_sesno: None,
        phase: DataPhase::Design,
        epoch_id: 7,
        task_id: "t-remainder".into(),
        project: "P".into(),
        dbnum: 7997,
        db_type: "DESI".into(),
        intent: BatchIntent::ApplyWindow,
        path: PathBuf::from("D:/project/desi"),
        file_name: "desi".into(),
        start_sesno: 40,
        end_sesno: 90,
        previous_observed_sesno: 39,
        frozen_source_token: Some("round-token".into()),
        reinit_cause: None,
        regen_roots: Vec::new(),
        catalogue_stamps: std::collections::BTreeMap::new(),
    };
    let found = window_remainder_batch(&job, 60, 90);
    assert_eq!(found.applied_sesno, 60, "左端 = 刚提交的水位");
    assert_eq!(found.file_latest_sesno, 90, "右端沿用冻结的文件真实值");
    assert_eq!(found.previous_observed_sesno, 39, "并入基线沿用冻结那份，余量不是新观察");
    assert_eq!(
        (found.dbnum, found.epoch_id, found.intent, found.phase),
        (job.dbnum, job.epoch_id, job.intent, job.phase),
        "身份字段全部取自冻结批次"
    );

    let host = IncrementHost::new(
        crate::runtime_exec::increment_host::ControlPlaneConfig {
            startup_autorun: true,
            ..Default::default()
        },
        crate::sul_db_link::LinkHandle::always_open_for_tests(),
        Box::leak(Box::new(TaskRegistry::default())),
    );
    let mut first = window_remainder_batch(&job, 39, 90);
    first.epoch_id = 0;
    let _ = host.enqueue(&first, false);
    let running = host.freeze_next().expect("first slice");
    host.record_batch_failure(
        running.dbnum, 90, "still running",
        crate::runtime_exec::increment_host::ParkCause::ModelOnly, running.phase,
    );
    assert!(crate::runtime_exec::manual_update::release_model_retry(&host, running.dbnum).is_none());
    assert!(host.peek_batch_failure(running.dbnum, 90).is_some());
    host.reset_batch_failure(running.dbnum);
    let next = requeue_window_remainder(&host, &running, 60, 90).expect("successor");
    assert_ne!(running.task_id, next);
    host.finish(running.dbnum);
    let resumed = host.freeze_next().expect("second slice");
    assert_eq!(resumed.task_id, next);
    assert_eq!((resumed.start_sesno, resumed.end_sesno), (61, 90));
    host.finish(resumed.dbnum);
}

/// ① 预算必须经 `effective_window_session_budget` 流进 `execute_one_dbnum`——
#[test]
fn the_session_budget_is_wired_into_execute_and_remainder_requeue() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source.split_once("async fn execute_frozen_batch_body(").expect("batch body").1;
    assert!(
        body.contains("effective_window_session_budget(job.dbnum, job.epoch_id)"),
        "预算必须从 effective_window_session_budget 流进 execute_one_dbnum"
    );
    let executor = pin_slice(&source, "async fn execute_frozen_batch(", "\npub(crate) fn window_remainder_batch(");
    let body_call = executor
        .find("execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings,").expect("执行体调用");
    let tail = &executor[body_call..];
    let applied_only = tail.find(".filter(|batch| batch.status == BatchStatus::Applied)").expect("余量判定只看已应用的数据批次");
    let caught_up = tail.find("committed_end_sesno < file_latest_sesno").expect("提交后必须判断追平与否");
    let requeue = tail.find("requeue_window_remainder(").expect("没追平必须立刻重排余量");
    assert!(applied_only < caught_up && caught_up < requeue, "重排必须由「已应用且未追平」分流: {tail}");
    assert!(
        !executor.contains("create_window") && !executor.contains("active_staging_writes"),
        "执行入口不得再开暂存窗口（ADR-056）: {executor}"
    );
}

#[test]
fn dequeue_has_no_pending_spatial_gate() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("pub async fn drain_queue_until_empty(")
        .expect("queue drain must exist")
        .1
        .split_once("/// [`run_one_batch`]")
        .expect("queue drain must end before the isolation wrapper").0;
    for needle in [
        "reconcile_spatial_pending",
        "SideEffectCompensator",
        "has_pending_spatial_work",
    ] {
        assert!(!body.contains(needle), "出队门不得再等空间意图行 `{needle}`: {body}");
    }
    assert!(body.contains("increment.next_dispatch("), "dispatch call");
    assert!(body.contains("batch_needs_exclusive_lane(&batch.db_type, batch.start_sesno)"), "独占车道判定必须在出队时生效: {body}");
}

#[test]
fn data_stage_gate_precedes_every_shared_queue_dequeue() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = source
        .split_once("pub async fn drain_queue_until_empty(")
        .expect("queue drain must exist")
        .1
        .split_once("/// [`run_one_batch`]")
        .expect("queue drain boundary").0;
    let gate = body.find("if !crate::options::data_incremental()").expect("共享 drain 必须检查数据阶段开关");
    let dequeue = body.find("increment.next_dispatch(").expect("dispatch call");
    assert!(gate < dequeue, "数据阶段门必须早于任何出队: {body}");
}

#[test]
fn model_stage_gate_covers_batch_and_idle_consumers() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let execute = pin_slice(&source, "async fn execute_frozen_batch_body(", "fn batch_regen_is_allowed(");
    assert!(
        execute.contains("model_phase_is_deferred(model_incremental, applied) || truncated_rebuild"),
        "整库重算还必须等到最后一段"
    );
    assert!(!execute.contains("job.epoch_id > 0"));
    // 「水位已推进」；模型计划不再落库（ADR-072 D5），所以也不许再说「durable 落定」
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
        .expect("idle round boundary").0;
    assert!(idle.contains("crate::options::model_incremental() && mgr.increment.model_generation_allowed()"), "空闲模型门");
    for needle in [
        "drain_data_phases_disposition",
        "has_pending_data_work",
        "model_pending_status",
        "republish_settled_file_rounds",
    ] {
        assert!(!idle.contains(needle), "空闲轮不得再消化 pending 积压 `{needle}`: {idle}");
    }
    assert!(idle.contains("let model_became_ready = crate::options::model_incremental()"), "模型关闭时不得把下游房间门标为 ready");
}

#[test]
fn the_write_marker_lands_before_the_first_write_and_after_the_rollback() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn execute_frozen_batch(", "async fn execute_model_only_body(");
    let at = |needle: &str| {
        body.find(needle)
            .unwrap_or_else(|| panic!("缺 {needle}\n{body}"))
    };
    let recovery_read = at("aios_increment::write_state::load_on(env.db, job.dbnum).await");
    let recovery_intent = at("effective_job.verify_write_state(prior_marker.as_ref())");
    let checkpoint = at("aios_increment::write_state::begin_window_on(");
    let mark = at("aios_increment::write_state::mark_writing_on(");
    assert!(recovery_intent < checkpoint && checkpoint < mark);
    let body_call = at("execute_frozen_batch_body(env, mgr, registry, job, cand, progress, warnings,");
    let model_only = at("execute_model_only_body(env, mgr, registry, job, cand, progress, warnings, Vec::new())");
    assert!(recovery_read < recovery_intent && recovery_intent < mark, "先裁决整库恢复、再落标记: {body}");
    assert!(!body.contains("rollback_if_writing") && !body.contains("rollback_to_watermark"), "执行体不得再走按会话局部回滚: {body}");
    assert!(mark < body_call && mark < model_only, "标记必须早于任何执行体（第一笔写库）: {body}");
    let after_recovery_read = &body[recovery_read..mark];
    assert!(after_recovery_read.contains("return failed_window_result("), "恢复裁决失败必须早退，不许在半应用的库上再写一层: {after_recovery_read}");
    assert_eq!(body.matches("commit_task_end_on(").count(), 1, "主提交和兜底共用一个写入入口: {body}");
}

/// `Reinitialize` 恒 0。S 只许偏小不许偏大——偏小多删痕迹、重放补齐；偏大留下够不着的残留。
#[test]
fn the_write_marker_window_never_overstates_the_start_sesno() {
    use crate::runtime_exec::increment_host::{BatchIntent, DataPhase};
    use aios_increment::write_state::WriteIntent;
    let job = |intent: BatchIntent, start_sesno: i32, model_start: Option<i32>| FrozenBatch {
        task_id: "t".into(),
        project: "p".into(),
        dbnum: 7997,
        db_type: "DESI".into(),
        phase: DataPhase::Design,
        epoch_id: 0,
        intent,
        model_start_sesno: model_start,
        path: std::path::PathBuf::from("ams7997_0001"),
        file_name: "ams7997_0001".into(),
        start_sesno,
        end_sesno: 63,
        previous_observed_sesno: 0,
        frozen_source_token: None,
        reinit_cause: None,
        regen_roots: Vec::new(),
        catalogue_stamps: std::collections::BTreeMap::new(),
    };
    assert_eq!(
        write_marker_window(&job(BatchIntent::ApplyWindow, 42, None)),
        (WriteIntent::ApplyWindow, 41),
        "闭区间左端 = 水位 + 1，所以 S = 左端 − 1"
    );
    let mut covered = job(BatchIntent::ApplyWindow, 1, None);
    covered.db_type = "DESI".into();
    assert!(plain_data_window(&covered));
    covered.model_start_sesno = Some(0);
    assert!(!plain_data_window(&covered));
    covered.model_start_sesno = Some(725);
    assert!(!plain_data_window(&covered));
    assert!(!plain_data_window(&job(BatchIntent::Reinitialize, 1, None)));
    assert!(!plain_data_window(&job(BatchIntent::ModelOnly, 1, None)));
    assert_eq!(write_marker_window(&job(BatchIntent::ApplyWindow, 1, None)), (WriteIntent::ApplyWindow, 0), "空库的第一窗退回 0");
    assert_eq!(write_marker_window(&job(BatchIntent::ApplyWindow, 0, None)), (WriteIntent::ApplyWindow, 0), "左端 0 不许算出负数");
    assert_eq!(
        write_marker_window(&job(BatchIntent::ModelOnly, 42, Some(20))),
        (WriteIntent::ModelOnly, 20),
        "ModelOnly 的起点是模型水位"
    );
    assert_eq!(write_marker_window(&job(BatchIntent::ModelOnly, 42, None)), (WriteIntent::ModelOnly, 0));
    assert_eq!(
        write_marker_window(&job(BatchIntent::Reinitialize, 42, Some(20))),
        (WriteIntent::Reinitialize, 0),
        "整库重建没有 S 版本可退"
    );
}

/// ADR-011 2026-08-09 修订放开的并发只论证过「稳态 DESI 暂存窗口」；暂存退役后稳态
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
        assert!(batch_needs_exclusive_lane(db_type, start_sesno), "{db_type} start={start_sesno} 必须独占（D10-A）");
    }
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    assert!(source.contains("batch_needs_exclusive_lane(&batch.db_type, batch.start_sesno)"), "独占判定必须仍由派发器在出队时调用");
}

/// SYST 批次落库后必须先重读 MDB 声明并重做成员绑定（ADR-085 D2），再让空闲轮重扫。
#[test]
fn a_syst_batch_rereads_the_mdb_declaration_without_booking_a_derived_sync() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let executor = pin_slice(&source, "async fn execute_frozen_batch(", "\npub(crate) fn window_remainder_batch(");
    let direct = pin_slice(&source, "async fn execute_frozen_batch_body(", "fn batch_regen_is_allowed(");
    assert!(
        !direct.contains("enqueue_syst(") && !direct.contains("SideEffectCompensator::drain("),
        "非空间补偿队列已退役（ADR-071 D9，d-300）：直写路径不得再排 SYST 派生作业或 drain 补偿队列"
    );
    let reload = direct
        .find("mdb_membership::reload_declaration_and_rebind(").expect("直写路径必须在 SYST 落库后重读 MDB 声明（ADR-085 D2）");
    let dirty = direct.find("SCOPE_DIRTY.store(true, Ordering::SeqCst)").expect("直写路径必须让空闲轮重扫：新进范围的库没有自己的文件事件");
    assert!(reload < dirty, "先重读声明、再置重扫位：重扫要看到新声明");
    assert!(!source.contains(concat!("invalidate_", "scope_cache")), "执行范围缓存已退役（ADR-085 D4）");
    assert!(!executor.contains("enqueue_syst("), "执行入口也不得再有 SYST 派生入队点: {executor}");
}

/// 失败账的三条出路：第一次失败即停自动重跑、右端前进复活、人工执行清零。
#[test]
fn the_batch_failure_ledger_parks_at_the_cap_and_revives_on_new_sessions() {
    let cap = DATA_BATCH_PARK_AFTER;
    let mut ledger = BatchFailureLedger::default();
    assert_eq!(
        ledger.record_caused(7997, 1034, "injected failure", "t", ParkCause::DataBatch, cap),
        1,
        "第一次失败"
    );
    let parked = ledger.parked_streak(7997, 1034).expect("第一次失败且右端未前进：停自动重跑");
    assert_eq!(parked.streak, cap);
    assert_eq!(parked.end_sesno, 1034);
    assert_eq!(parked.last_reason, "injected failure");
    assert!(ledger.parked_streak(8000, 1034).is_none(), "没失败过的库不受影响");
    assert!(ledger.parked_streak(7997, 1035).is_none());
    assert_eq!(
        ledger.record_caused(7997, 1035, "injected failure", "t", ParkCause::DataBatch, cap),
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

/// （Meta 相，ADR-110）的上限是 3，前两次说的是「还会自动重试几次」，见
/// 持久的 `window_block` 行随 `staging/attempts.rs` 退了（ADR-072 D5），跨重启的那一份
/// 是 `logs/batch-failures-*.jsonl`。
#[test]
fn only_a_capped_out_data_failure_announces_the_park() {
    let failure_src = include_str!("../../../../crates/aios-increment/src/failure.rs");
    let plane_src = include_str!("../../../../crates/aios-increment/src/control_plane.rs");
    let log_fn = pin_slice(
        failure_src,
        "pub fn format_batch_failure_log_message(",
        "\n#[cfg(test)]",
    );
    assert!(log_fn.contains("重扫不再自动重跑该库"), "失败一次就必须把停跑喊到控制台: {log_fn}");
    assert!(!log_fn.contains("达上限后重扫停止自动重跑"), "数据批次不再留自动重试次数: {log_fn}");
    let record_fn = pin_slice(
        plane_src,
        "pub fn record_batch_failure(",
        "\n    pub fn record_failure_barrier(",
    );
    assert!(
        !record_fn.contains("record_window_block_at") && !record_fn.contains("staging::attempts"),
        "window_block 终态行已随 attempts.rs 退役，不得回来: {record_fn}"
    );
    // 还会自动重试的那一臂只给没到上限的数据批次失败，上限按相取；约重试在 control_plane 同一把锁里。
    let retry_arm = pin_slice(log_fn, "ParkCause::DataBatch if streak < park_after =>", "ParkCause::DataBatch => format!(");
    assert!(
        retry_arm.contains("还会自动重试")
            && !retry_arm.contains("重扫不再自动重跑该库"),
        "没到上限：说还会重试几次，不说停跑: {retry_arm}"
    );
    assert!(
        record_fn.contains("let mut inner = self.lock();")
            && record_fn.contains("inner.failures.record_caused(")
            && record_fn.contains("inner.failures.hold_until(dbnum, now + wait);")
            && record_fn.matches("self.lock()").count() == 1,
        "记账与退避用同一把锁: {record_fn}"
    );
    let hold = record_fn.find("inner.failures.hold_until(dbnum, now + wait);").expect("账本上记下退避到期的时刻");
    let note = record_fn.find("inner.essential.note_failed(dbnum, streak, now);").expect("约重扫");
    assert!(hold < note, "先记账本上的退避，后约重扫: {record_fn}");
    assert!(record_fn.contains("ParkCause::DataBatch => failure::data_batch_park_after(phase),"), "数据批次失败的上限按相取: {record_fn}");
}

#[test]
fn meta_batches_park_on_the_third_failure_and_design_batches_on_the_first() {
    use crate::runtime_exec::increment_host::{DataPhase, PARK_AFTER};
    assert_eq!(data_batch_park_after(DataPhase::Meta), 3);
    assert_eq!(
        data_batch_park_after(DataPhase::Meta),
        PARK_AFTER,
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
    assert!(ledger.parked_streak(8191, 1512).is_none(), "第 1 次失败：不停，重扫照样排它");
    let peek = ledger.peek(8191, 1512).expect("账上有它");
    assert_eq!((peek.streak, peek.parked, peek.park_after), (1, false, 3));
    let t0 = Instant::now();
    assert!(ledger.backoff(8191, 1512, t0).is_none(), "没记退避：不拦");
    ledger.hold_until(8191, t0 + Duration::from_secs(10));
    let backoff = ledger.backoff(8191, 1512, t0 + Duration::from_secs(4)).expect("退避没到期：这一轮不排");
    assert_eq!((backoff.streak, backoff.park_after, backoff.left), (1, 3, Duration::from_secs(6)));
    assert_eq!(backoff.last_reason, "文件被占用");
    assert!(ledger.backoff(8191, 1513, t0).is_none(), "文件长出新会话：当场跑，不等退避");
    assert!(ledger.backoff(8191, 1512, t0 + Duration::from_secs(10)).is_none(), "到期：放行");
    let health = ledger.failure_snapshot(t0).expect("账上有它");
    assert!(
        health["8191"]["retry_in_secs"].as_u64().is_some_and(|secs| secs <= 10),
        "/health 说得出离自动重试还有几秒: {health}"
    );
    ledger.hold_until(9999, t0 + Duration::from_secs(10));
    assert!(!ledger.entries.contains_key(&9999), "账上没有的库不凭空多一页");
    assert_eq!(fail(&mut ledger, 1512), 2);
    assert!(ledger.parked_streak(8191, 1512).is_none(), "第 2 次失败：还不停");
    assert!(ledger.backoff(8191, 1512, t0).is_none(), "记新的一次失败：上一次的退避作废，由记账的人重新填");
    let health = ledger.failure_snapshot(t0).expect("账上有它");
    assert_eq!(health["8191"]["parked"], false);
    assert_eq!(health["8191"]["park_after"], 3);
    assert_eq!(health["8191"]["auto_retry_left"], 1);
    assert_eq!(fail(&mut ledger, 1512), 3);
    let parked = ledger.parked_streak(8191, 1512).expect("第 3 次失败：停");
    assert_eq!((parked.streak, parked.park_after), (3, 3));
    assert!(parked.first_notice, "停的那一刻是首报");
    assert_eq!(parked.last_reason, "文件被占用");
    let health = ledger.failure_snapshot(t0).expect("账上有它");
    assert_eq!(health["8191"]["parked"], true);
    assert_eq!(health["8191"]["auto_retry_left"], 0);
    ledger.hold_until(8191, t0 + Duration::from_secs(3600));
    assert!(ledger.backoff(8191, 1512, t0).is_none());
    assert!(ledger.failure_snapshot(t0).expect("账上有它")["8191"]["retry_in_secs"].is_null());
    ledger.clear(8191);
    assert_eq!(fail(&mut ledger, 1512), 1);
    assert!(ledger.parked_streak(8191, 1512).is_none());
    assert_eq!(fail(&mut ledger, 1512), 2);
    assert_eq!(fail(&mut ledger, 1513), 1);
    assert!(ledger.parked_streak(8191, 1513).is_none());
    ledger.record_caused(7997, 40, "解析失败", "t", ParkCause::DataBatch, data_batch_park_after(DataPhase::Design));
    let design = ledger.parked_streak(7997, 40).expect("设计库第 1 次失败就停");
    assert_eq!((design.streak, design.park_after), (1, 1));
}

#[test]
fn the_worker_wakes_up_for_a_due_essential_retry_and_sweeps() {
    assert_eq!(lap_sleep(None), IDLE_WAKE);
    assert_eq!(lap_sleep(Some(Duration::from_secs(10))), Duration::from_secs(10));
    assert_eq!(lap_sleep(Some(Duration::ZERO)), Duration::ZERO, "已经到期：不睡");
    assert_eq!(lap_sleep(Some(Duration::from_secs(300))), IDLE_WAKE, "不比兜底间隔睡得更久");
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let main_loop = source
        .split_once("async fn run_batch_worker(")
        .expect("run_batch_worker 必须存在")
        .1
        .split_once("/// 队列排空之后，worker 这一圈做什么")
        .expect("worker 主循环之后是 LapAfterDrain").0;
    let due = main_loop
        .find("let retry_due = increment.take_essential_due_retry();").expect("主循环每圈问一次重试到期没有");
    let dirty = main_loop.find("SCOPE_DIRTY.store(true, Ordering::SeqCst);").expect("到期借范围刷新重扫那一位：空闲轮在跑时由它的第一步去扫");
    let lap = main_loop.find("lap_after_drain(").expect("这一圈做什么的判定");
    assert!(due < dirty && dirty < lap, "先问到期、置重扫位，再判这一圈做什么");
    let call = main_loop[lap..].split_once(");").expect("调用收口").0;
    assert!(call.contains("retry_due"), "到期也算「要重扫」：空闲轮不跑时照样做: {call}");
    assert!(
        main_loop.contains("lap_sleep(")
            && main_loop.contains("increment.essential_retry_wait()"),
        "这一圈睡多久要看离下一次重试还有多久: {main_loop}"
    );
    assert!(!main_loop.contains("wait_for_work(IDLE_WAKE)"), "不再固定睡一个兜底间隔: {main_loop}");
    let done = main_loop.find("increment.essential_retry_lap_done();").expect("到期的那一轮重扫做完要收口");
    let sleep = main_loop.find("lap_sleep(").expect("这一圈睡多久");
    assert!(lap < done && done < sleep, "收口排在这一圈的活之后、睡之前");
}

#[test]
fn a_park_announces_itself_once_per_episode() {
    let cap = DATA_BATCH_PARK_AFTER;
    let mut ledger = BatchFailureLedger::default();
    for _ in 0..cap {
        ledger.record_caused(7997, 1034, "injected failure", "t", ParkCause::DataBatch, cap);
    }

    assert!(ledger.parked_streak(7997, 1034).expect("park").first_notice, "第一次问必须是首报");
    for _ in 0..3 {
        assert!(!ledger.parked_streak(7997, 1034).expect("park").first_notice, "同一次 park 只首报一遍");
    }

    for _ in 0..cap {
        ledger.record_caused(7997, 1040, "injected failure", "t", ParkCause::DataBatch, cap);
    }
    assert!(ledger.parked_streak(7997, 1040).expect("park").first_notice, "复活后再 park 是新一轮，不能沿用旧标记");
}

#[test]
fn peeking_at_the_failure_ledger_changes_nothing() {
    let mut ledger = BatchFailureLedger::default();
    assert!(ledger.peek(7997, 1034).is_none());
    for _ in 0..DATA_BATCH_PARK_AFTER {
        ledger.record_caused(
            7997,
            1034,
            "injected failure",
            "t",
            ParkCause::DataBatch,
            DATA_BATCH_PARK_AFTER,
        );
    }

    for _ in 0..3 {
        let peek = ledger.peek(7997, 1034).expect("账上有这个库");
        assert!(peek.parked);
        assert_eq!(peek.last_reason, "injected failure");
        assert_eq!(peek.cause, ParkCause::DataBatch);
    }
    let newer = ledger.peek(7997, 1040).expect("右端前进也还是那一页");
    assert!(!newer.parked, "失败之后文件又有新会话的不算停");
    assert!(ledger.peek(7997, 1034).is_some(), "窥视不清账（巡检的 parked_streak 在右端前进时才清）");
    assert!(ledger.parked_streak(7997, 1034).expect("park").first_notice, "窥视不消耗「首次告知」");
}

#[test]
fn a_failure_on_a_newer_end_restarts_the_streak() {
    let mut ledger = BatchFailureLedger::default();
    ledger.record_caused(
        7997,
        1034,
        "old window",
        "t",
        ParkCause::DataBatch,
        DATA_BATCH_PARK_AFTER,
    );
    assert!(ledger.parked_streak(7997, 1034).is_some());
    assert_eq!(
        ledger.record_caused(
            7997,
            1040,
            "new window",
            "t",
            ParkCause::DataBatch,
            DATA_BATCH_PARK_AFTER,
        ),
        1,
        "右端前进的失败按新一轮从 1 数"
    );
    let parked = ledger.parked_streak(7997, 1040).expect("新窗口自己的第一次失败即停，不继承旧次数");
    assert_eq!(parked.streak, 1);
    assert_eq!(parked.last_reason, "new window");
}

/// 数据 Applied 而模型侧失败的 Partial 不得把数据阶段拉 Blocked——
#[test]
fn only_an_unsettled_data_window_blocks_the_data_phase() {
    use TaskState::*;
    assert!(batch_failure_blocks_data_phase(Failed, Some(BatchStatus::Failed)));
    assert!(batch_failure_blocks_data_phase(Partial, Some(BatchStatus::Failed)));
    assert!(!batch_failure_blocks_data_phase(Partial, Some(BatchStatus::Applied)));
    assert!(!batch_failure_blocks_data_phase(Failed, Some(BatchStatus::Applied)));
    assert!(!batch_failure_blocks_data_phase(Partial, Some(BatchStatus::Skipped)));
    assert!(batch_failure_blocks_data_phase(Failed, None));
    assert!(batch_failure_blocks_data_phase(Partial, None));
}

/// GitHub #72 / ADR-090 D1：模型根失败按根退避重试，不 park。`ModelOnly` 的回执恒 `batch: None`，
#[test]
fn a_model_only_task_with_retriable_root_failures_leaves_the_data_failure_ledger_alone() {
    use crate::runtime_exec::increment_host::BatchIntent::{ApplyWindow, ModelOnly, Reinitialize};
    use DataFailureBooking::{Clear, Record, Untouched};
    use TaskState::*;
    assert_eq!(data_failure_booking(ModelOnly, Partial, None, 1), Untouched);
    assert_eq!(data_failure_booking(ModelOnly, Partial, None, 954), Untouched);
    assert_eq!(data_failure_booking(ModelOnly, Failed, None, 0), Record);
    assert_eq!(data_failure_booking(ModelOnly, Partial, None, 0), Record);
    assert_eq!(data_failure_booking(ModelOnly, Failed, Some(BatchStatus::Failed), 0), Record);
    assert_eq!(data_failure_booking(ModelOnly, Partial, Some(BatchStatus::Failed), 3), Record);
    assert_eq!(data_failure_booking(ApplyWindow, Partial, None, 1), Record);
    assert_eq!(data_failure_booking(Reinitialize, Failed, None, 0), Record);
    assert_eq!(data_failure_booking(ApplyWindow, Partial, Some(BatchStatus::Applied), 1), Clear);
    assert_eq!(data_failure_booking(ModelOnly, Succeeded, None, 0), Clear);
    assert_eq!(data_failure_booking(ApplyWindow, Succeeded, Some(BatchStatus::Applied), 0), Clear);
}

#[test]
fn retriable_root_failures_are_the_failed_units_the_ledger_is_still_chasing() {
    use crate::model_domain::model_root_ledger as ledger;
    // 账本是进程全局的：用自己的 dbnum，别和别的测试互清。
    let dbnum = 994_201;
    ledger::forget_dbnum(dbnum);
    let on = |root: &str, status: UnitGenStatus| ModelUnitResult {
        dbnum,
        ..unit(root, status)
    };
    mark_generation_failed(dbnum, "24384/7", "EQUI", 1139, "manifold boolean failed", FailureEvidence::RootFault);
    mark_generation_failed(dbnum, "24384/8", "BRAN", 1139, "write-behind exhausted", FailureEvidence::Circumstance);
    for _ in 0..ledger::DEAD_ROOT_STREAK {
        mark_generation_failed(dbnum, "24384/9", "BRAN", 1139, "db 7004 会话 3 的索引里没有 15196/40431", FailureEvidence::RootFault);
    }
    ledger::record_generated_str(dbnum, "24384/10", "EQUI", 1139);
    let units = [
        on("24384/7", UnitGenStatus::Failed),
        on("24384/8", UnitGenStatus::Failed),
        on("24384/9", UnitGenStatus::Failed),
        on("24384/10", UnitGenStatus::Generated),
        on("not-a-refno", UnitGenStatus::Failed),
    ];
    assert_eq!(retriable_root_failures(&units), 2, "7 与 8 还在赶；9 已判死；10 成了；解析不出的不在账本里");
    assert_eq!(retriable_root_failures(&units[2..]), 0, "只剩判死的根：没有人会按退避再试它，这种 ModelOnly 照旧停跑");
    let now = Instant::now();
    let root = ledger::parse_root("24384/7").unwrap();
    assert!(ledger::deferral(dbnum, root, 1139, now).is_some());
    assert_eq!(retriable_root_failures(&units[..1]), 1);
    use crate::runtime_exec::increment_host::BatchIntent::ModelOnly;
    assert_eq!(
        data_failure_booking(ModelOnly, TaskState::Partial, None, retriable_root_failures(&units)),
        DataFailureBooking::Untouched
    );
    assert_eq!(
        data_failure_booking(ModelOnly, TaskState::Partial, None, retriable_root_failures(&units[2..])),
        DataFailureBooking::Record
    );
    ledger::forget_dbnum(dbnum);
}

#[test]
fn run_one_batch_books_data_failures_through_the_booking_verdict() {
    let source = concat!(include_str!("../../task_context.rs"), "\n", include_str!("../../increment_host.rs"), "\n", include_str!("../../../../crates/aios-increment/src/failure.rs"), "\n", include_str!("../runner.rs"), "\n", include_str!("../../batch_worker.rs"));
    let body = pin_slice(&source, "async fn run_one_batch(", "pub(crate) use crate::e3d_direct::primitives::{ExplicitFlag");
    assert!(
        body.contains("let retriable = retriable_root_failures(&result.units);")
            && body.contains("let booking = if state == TaskState::Yielded")
            && body.contains("data_failure_booking(job.intent, state, batch_status, retriable)"),
        "连败账的去向必须由 data_failure_booking 判，可重试的根数取自本任务的单元清单: {body}"
    );
    let verdict = pin_slice(&body, "let booking = if state == TaskState::Yielded", "match booking {");
    assert!(
        verdict.contains("booking == DataFailureBooking::Untouched")
            && verdict.contains("job.intent == BatchIntent::ModelOnly && job.requests_full_model()")
            && verdict.contains(".note_whole_library_failure(job.dbnum, observed_end_sesno, &last_failure)")
            && verdict.contains(
                "let (booking, park_cause) = capped_booking(booking, job.intent, whole_library_run.as_ref());"
            ),
        "整库重排的次数只在 Untouched 的整库 ModelOnly 上记，去向经 capped_booking 改判: {verdict}"
    );
    let untouched = pin_slice(&body, "DataFailureBooking::Untouched => {", "DataFailureBooking::Clear => {");
    for forbidden in [
        "mark_failed(",
        "record_batch_failure(",
        "record_failure_barrier(",
    ] {
        assert!(!untouched.contains(forbidden), "败在可重试的根上的 ModelOnly 不许出现 `{forbidden}`: {untouched}");
    }
}

#[test]
fn a_whole_library_rebuild_keeps_retrying_below_the_limit_and_parks_at_it() {
    use crate::runtime_exec::increment_host::BatchIntent::{ApplyWindow, ModelOnly};
    use DataFailureBooking::{Clear, Record, Untouched};
    let run = |failed_runs, limit| WholeLibraryRun { failed_runs, limit };
    let booking = |booking, intent, run: Option<WholeLibraryRun>| {
        capped_booking(booking, intent, run.as_ref())
    };
    assert_eq!(crate::options::MODEL_WHOLE_LIBRARY_RETRY_LIMIT_DEFAULT, 3);
    assert_eq!(booking(Untouched, ModelOnly, Some(run(1, 3))).0, Untouched);
    assert_eq!(booking(Untouched, ModelOnly, Some(run(2, 3))).0, Untouched);
    assert_eq!(booking(Untouched, ModelOnly, Some(run(3, 3))), (Record, ParkCause::WholeLibraryRetryLimit));
    assert_eq!(
        booking(Untouched, ModelOnly, Some(run(4, 3))),
        (Record, ParkCause::WholeLibraryRetryLimit),
        "停着的时候人工重排又败一次：仍停着"
    );
    assert_eq!(booking(Untouched, ModelOnly, Some(run(1, 1))).0, Record);
    assert_eq!(booking(Untouched, ModelOnly, Some(run(99, 0))).0, Untouched);
    assert!(!run(99, 0).capped() && run(3, 3).capped() && !run(2, 3).capped());
    assert_eq!(booking(Untouched, ModelOnly, None).0, Untouched);
    assert_eq!(
        booking(Record, ModelOnly, None),
        (Record, ParkCause::ModelOnly),
        "失败的根全部判死 / 没有逐根的账可托付：0001 的停法，原因记 model_only"
    );
    assert_eq!(booking(Record, ApplyWindow, None), (Record, ParkCause::DataBatch));
    assert_eq!(booking(Clear, ModelOnly, None).0, Clear);

    // 三种原因各有自己的词；人工那一条都是 `update/execute`（通用的「再试一次」），模型侧停下来的库另点名整库重排。
    assert_eq!(ParkCause::DataBatch.as_str(), "data_batch");
    assert_eq!(ParkCause::ModelOnly.as_str(), "model_only");
    assert_eq!(ParkCause::WholeLibraryRetryLimit.as_str(), "whole_library_retry_limit");
    assert!(ParkCause::DataBatch.unblock().join("").contains("update/execute"));
    for cause in [ParkCause::ModelOnly, ParkCause::WholeLibraryRetryLimit] {
        let unblock = cause.unblock().join("");
        assert!(unblock.contains("POST /api/v1/update/execute") && unblock.contains("/model/rebuild"), "{unblock}");
    }
}

#[test]
fn frozen_delivery_rejects_duplicate_root_receipts_of_the_expected_length() {
    let mut result = model_receipt_fixture();
    result.model_phase = ModelPhase::Executed;
    result.model_execution.planned = Some(frozen_plan(2));
    result.model_execution.stamped = true;
    result.model_progress = ModelWork {
        executed: true, planned: 2, generated: 2, ..Default::default()
    }.evaluate(ModelScope::Window, true, true);
    result.units = vec![unit("24384/1", UnitGenStatus::Generated); 2];
    result.check_model_plan();
    assert_eq!(result.status, ManualUpdateStatus::Partial);
    assert_eq!(runner::model_request_receipt(&mut result)["model_request_outcome"], "partial");
}

#[test]
fn frozen_delivery_does_not_count_a_disabled_initialization_as_execution() {
    let mut result = model_receipt_fixture();
    result.model_phase = ModelPhase::for_window(true, true);
    result.model_progress = ModelWork::default().evaluate(ModelScope::WholeLibrary, true, true);
    assert!(!result.geometry_completed("DESI"));
    assert_eq!(result.status, ManualUpdateStatus::Success, "仅数据任务允许成功");
    assert_eq!(runner::model_request_receipt(&mut result)["model_request_outcome"], "not_executed");
    assert_eq!(result.status, ManualUpdateStatus::Partial);
}

fn frozen_plan(n: usize) -> crate::runtime_exec::batch_types::FrozenModelRoots {
    crate::runtime_exec::batch_types::FrozenModelRoots::new(
        (1..=n).map(|i| (8000, format!("24384/{i}"))),
    )
}

#[test]
fn frozen_delivery_tracks_identity_and_confirmed_execution_independently_of_room_debt() {
    let mut result = model_receipt_fixture();
    result.model_execution.planned = Some(frozen_plan(2));
    result.model_phase = ModelPhase::Executed;
    result.model_progress = ModelWork {
        executed: true, planned: 2, generated: 2, ..Default::default()
    }.evaluate(ModelScope::Window, true, true);
    result.units = vec![
        unit("24384/2", UnitGenStatus::Generated),
        unit("24384/1", UnitGenStatus::Generated),
    ];
    assert!(!result.geometry_completed("DESI"));
    result.model_execution.stamped = true;
    assert!(result.geometry_completed("DESI"));
    assert!(!result.geometry_completed("CATA"));
    result.units[1].dbnum = 7997;
    assert!(!result.geometry_completed("DESI"));
    result.units[1].dbnum = 8000;
    result.units[1].root_refno = "24384/3".into();
    assert!(!result.geometry_completed("DESI"));
    result.units[1].root_refno = "24384/1".into();
    result.remainder_task_id = Some("successor".into());
    assert!(!result.geometry_completed("DESI"));
    result.remainder_task_id = None;
    result.model_progress = ModelWork {
        executed: true, planned: 2, generated: 2, deferred: 1, ..Default::default()
    }.evaluate(ModelScope::Window, true, true);
    assert!(!result.geometry_completed("DESI"));
}

#[test]
fn parked_room_work_is_released_only_for_the_generation_actually_committed() {
    use crate::room::recompute::RoomRecomputeScope;
    let scope = RoomRecomputeScope::WholeLibrary;
    let cleanup = RoomCleanup::after_recompute(
        &RoomRecomputeVerdict::WholeLibrary("g1".to_owned()), &scope, vec![],
    ).unwrap();
    for completion in [TaskCompletion::Unconfirmed, TaskCompletion::LinkLost,
        TaskCompletion::MarkerOnly, TaskCompletion::WatermarkBlocked, TaskCompletion::Committed] {
        assert!(!cleanup.confirmed(completion, Some("g1"), false));
    }
    assert!(!cleanup.confirmed(TaskCompletion::ModelStamped, Some("g1"), true));
    assert!(!cleanup.confirmed(TaskCompletion::ModelStamped, Some("g2"), false));
    assert!(!cleanup.confirmed(TaskCompletion::ModelStamped, None, false));
    assert!(cleanup.confirmed(TaskCompletion::ModelStamped, Some("g1"), false));
    for verdict in [RoomRecomputeVerdict::PartialCoverage, RoomRecomputeVerdict::Failed,
                    RoomRecomputeVerdict::Disabled] {
        assert!(RoomCleanup::after_recompute(&verdict, &scope, vec![]).is_none());
    }
}
