//! Real admission decision over local state; no process singleton or database.

use super::*;

#[test]
fn room_rebuild_regression_second_request_rejected_during_edge_recompute() {
    let state = RwLock::new(ResidentCoordinatorState {
        lifecycle: ResidentLifecycle::Ready { generation: "g1".into(), completed_at: "fixture".into(), },
        ..ResidentCoordinatorState::default()
    });
    assert!(super::try_begin_rebuild_in(&state).is_some());
    assert_eq!(
        state.read().expect("local fixture lock").progress.phase,
        "clear",
        "an admitted request starts its own progress frame"
    );
    assert!(
        super::try_begin_rebuild_in(&state).is_none(),
        "control: a duplicate request is rejected while Loading"
    );

    // run_rooms_rebuild publishes Ready before its per-dbnum edge loop, and holds the
    state.write().expect("local fixture lock").lifecycle = ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    };
    let flight = super::start_edge_recompute_in(&state, 2);
    state.write().expect("local fixture lock").progress.dbnums_done = 1;
    let second_admitted = super::try_begin_rebuild_in(&state).is_some();
    assert!(!second_admitted, "second rebuild must remain rejected until the first per-dbnum edge loop ends");
    {
        let guard = state.read().expect("local fixture lock");
        let in_flight = &guard.progress;
        assert_eq!(in_flight.phase, "edge-recompute", "a rejected request must not reset in-flight progress");
        assert_eq!(in_flight.dbnums_done, 1);
        assert_eq!(in_flight.dbnums_total, 2);
        assert!(
            matches!(guard.lifecycle, ResidentLifecycle::Ready { .. }),
            "a rejected request must not flip the lifecycle back to Loading"
        );
    }

    // staying at edge-recompute must not lock later rebuilds out forever.
    state.write().expect("local fixture lock").progress.dbnums_done = 2;
    drop(flight);
    assert!(
        super::try_begin_rebuild_in(&state).is_some(),
        "once the edge loop has finished, the next rebuild is admitted again"
    );
}

/// （`refresh_before_task` → `initialize_file_backed_at_startup` → `mark_loading("mesh-warm")`）；
#[test]
fn room_rebuild_regression_a_generation_swap_must_not_reopen_the_edge_loop_gate() {
    let state = RwLock::new(ResidentCoordinatorState {
        lifecycle: ResidentLifecycle::Ready { generation: "g1".into(), completed_at: "fixture".into(), },
        ..ResidentCoordinatorState::default()
    });
    assert!(super::try_begin_rebuild_in(&state).is_some());
    // （照 `run_rooms_rebuild` 的顺序）。
    state.write().expect("local fixture lock").lifecycle = ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    };
    let flight = super::start_edge_recompute_in(&state, 3);
    state.write().expect("local fixture lock").progress.dbnums_done = 1;
    assert!(super::try_begin_rebuild_in(&state).is_none(), "control: 第三段在飞时，第二趟不许进");

    // 并发：任务开工前对齐发现 composite 变了 → 换代装载 → `mark_loading("mesh-warm")`
    super::reset_progress_in(&state, "mesh-warm");
    assert_eq!(state.read().expect("local fixture lock").progress.phase, "mesh-warm", "换代确实把展示帧换走了——这一段模拟的就是它");
    assert!(super::try_begin_rebuild_in(&state).is_none(), "第一趟的逐库循环还在飞：换代清零展示帧不许把准入闸打开（#53 两趟交错的老面孔）");
    drop(flight);
    assert!(super::try_begin_rebuild_in(&state).is_some(), "收工即放：逐库循环跑完那一刻闸重开，换代清零过展示帧也不影响");
}

/// 展示帧会**如实停在死的地方**（`phase` 还写着 `edge-recompute`、计数停在半路）——这是
/// `POST /api/v1/rooms/rebuild` 都 409「正在重建中」，直到进程重启。
/// 「在飞」只有一个所有权明确的判据：`edge_recompute_in_flight`，由守卫持有、Drop 放下。
#[test]
fn room_rebuild_regression_a_frame_frozen_by_a_panicked_loop_is_not_a_lifetime_sentence() {
    let state = RwLock::new(ResidentCoordinatorState {
        lifecycle: ResidentLifecycle::Ready { generation: "g1".into(), completed_at: "fixture".into(), },
        progress: ResidentProgress {
            phase: "edge-recompute".into(),
            dbnums_done: 1,
            dbnums_total: 3,
            ..ResidentProgress::default()
        },
        ..ResidentCoordinatorState::default()
    });
    assert!(super::try_begin_rebuild_in(&state).is_some(), "帧停在「死在哪一步」是如实、不是判据：准入只读「在飞」那一格，重建口不许被它焊死");
}

/// `POST /api/v1/rooms/rebuild` 都 409「正在重建中」，直到进程重启。
#[test]
fn room_rebuild_regression_a_panicking_edge_loop_must_not_shut_the_gate_forever() {
    let state = RwLock::new(ResidentCoordinatorState {
        lifecycle: ResidentLifecycle::Ready { generation: "g1".into(), completed_at: "fixture".into(), },
        ..ResidentCoordinatorState::default()
    });
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _flight = super::start_edge_recompute_in(&state, 2);
        state.write().expect("local fixture lock").progress.dbnums_done = 1;
        panic!("逐库房间边重算里 panic（库给了个坏答案）");
    }));
    assert!(unwound.is_err(), "control: panic 确实发生了");
    {
        let guard = state.read().expect("local fixture lock");
        let frame = &guard.progress;
        assert!(!frame.edge_recompute_in_flight, "展开路径也要放下「在飞」：放开只有守卫 Drop 一条路");
        assert_eq!(frame.phase, "edge-recompute", "展示帧照旧停在那一趟（如实写着死在哪一步，这不是判据）");
        assert_eq!(frame.dbnums_done, 1);
        assert_eq!(frame.dbnums_total, 2);
    }
    assert!(super::try_begin_rebuild_in(&state).is_some(), "闸重开：下一枚重建请求不许再被 409 焊死");
}

#[test]
fn room_reinit_gate_hands_back_the_displaced_frame_and_restoring_it_is_exact() {
    let before_lifecycle = ResidentLifecycle::Degraded {
        generation: "g7".into(),
        problems: vec!["dbnum=6003 stage=source reason=missing-desi-file".into()],
    };
    let before_progress = ResidentProgress {
        phase: "mesh-warm".into(),
        started_at: "2026-11-18T08:00:00+08:00".into(),
        files_done: 9,
        files_total: 9,
        meshes_done: 40,
        meshes_total: 41,
        meshes_failed: 1,
        ..ResidentProgress::default()
    };
    let state = RwLock::new(ResidentCoordinatorState {
        lifecycle: before_lifecycle.clone(),
        progress: before_progress.clone(),
        ..ResidentCoordinatorState::default()
    });
    let displaced = super::try_begin_rebuild_in(&state).expect("就绪 / 有缺口都许进");
    assert!(
        matches!(
            &state.read().expect("local fixture lock").lifecycle,
            ResidentLifecycle::Loading { phase, .. } if phase == "clear"
        ),
        "起步阶段是清理"
    );
    let frame = state.read().expect("local fixture lock").progress.clone();
    assert_eq!(frame.phase, "clear");
    assert_eq!((frame.files_total, frame.meshes_total), (0, 0), "占门开的是一帧新的");
    super::restore_displaced_in(&state, displaced);
    assert_eq!(state.read().expect("local fixture lock").lifecycle, before_lifecycle);
    assert_eq!(state.read().expect("local fixture lock").progress, before_progress);
    assert!(super::try_begin_rebuild_in(&state).is_some(), "放回之后可以再触发");
}

#[test]
fn room_reinit_restoring_the_displaced_frame_never_touches_the_flight_cell() {
    let state = RwLock::new(ResidentCoordinatorState {
        lifecycle: ResidentLifecycle::Ready { generation: "g1".into(), completed_at: "fixture".into(), },
        ..ResidentCoordinatorState::default()
    });
    let displaced = super::try_begin_rebuild_in(&state).expect("admitted");
    let flight = super::start_edge_recompute_in(&state, 1);
    super::restore_displaced_in(&state, displaced);
    assert!(state.read().expect("local fixture lock").progress.edge_recompute_in_flight, "守卫还活着：放回的旧帧不许把这一格抹掉");
    drop(flight);
    assert!(!state.read().expect("local fixture lock").progress.edge_recompute_in_flight);
}

#[test]
fn room_reinit_reassert_takes_over_whatever_a_finishing_refresh_left_behind() {
    let state = RwLock::new(ResidentCoordinatorState {
        lifecycle: ResidentLifecycle::Ready { generation: "g1".into(), completed_at: "fixture".into(), },
        ..ResidentCoordinatorState::default()
    });
    let at_gate = super::try_begin_rebuild_in(&state).expect("admitted");
    let kept = super::reassert_rebuild_loading_in(&state, at_gate.clone());
    assert_eq!(kept, at_gate, "没人改写：沿用占门时那一份");
    super::reset_progress_in(&state, "mesh-warm");
    state.write().expect("local fixture lock").progress.meshes_total = 12;
    let installed_by_refresh = ResidentLifecycle::Ready { generation: "g2".into(), completed_at: "fixture".into(), };
    state.write().expect("local fixture lock").lifecycle = installed_by_refresh.clone();
    let displaced = super::reassert_rebuild_loading_in(&state, at_gate.clone());
    assert_ne!(displaced, at_gate, "被改写过：以当下为准");
    assert!(
        matches!(
            &state.read().expect("local fixture lock").lifecycle,
            ResidentLifecycle::Loading { phase, .. } if phase == "clear"
        ),
        "「初始化中 · 清理」立回来了"
    );
    assert_eq!(state.read().expect("local fixture lock").progress.phase, "clear");
    super::restore_displaced_in(&state, displaced);
    assert_eq!(state.read().expect("local fixture lock").lifecycle, installed_by_refresh, "中止时放回的是刚装上的那一代");
    let frame = state.read().expect("local fixture lock").progress.clone();
    assert_eq!((frame.phase.as_str(), frame.meshes_total), ("mesh-warm", 12));
}

/// 就落在前一趟的逐库重算中间。凭据放下（后台任务走完）才重开；没过闸的那一次什么都不许改。
#[test]
fn room_reinit_a_second_trigger_is_refused_until_the_first_ticket_is_dropped() {
    let scope = TestLifecycleScope::enter();
    let frame_before = super::progress();
    let ready = |generation: &str| ResidentLifecycle::Ready {
        generation: generation.to_owned(),
        completed_at: "fixture".to_owned(),
    };
    scope.set(ready("g-old"));
    assert!(!super::rebuild_in_progress());
    let mut ticket = super::try_begin_rebuild().expect("就绪、没有重算在飞：占得到");
    assert!(super::rebuild_in_progress());
    assert!(matches!(
        super::lifecycle(),
        ResidentLifecycle::Loading { .. }
    ));
    scope.set(ready("g-refreshed"));
    assert!(super::try_begin_rebuild().is_none(), "前一趟还没走完：生命周期看着是就绪，也不放第二趟进");
    assert_eq!(super::lifecycle(), ready("g-refreshed"), "没过闸的那一次不改生命周期");
    assert!(super::rebuild_in_progress(), "没过闸的那一次不许把前一趟的独占放掉");
    ticket.reassert_loading();
    assert!(matches!(
        super::lifecycle(),
        ResidentLifecycle::Loading { .. }
    ));
    ticket.restore_displaced();
    assert_eq!(super::lifecycle(), ready("g-refreshed"));
    assert!(super::rebuild_in_progress(), "放回状态不放独占：后台任务还没走完");
    drop(ticket);
    assert!(!super::rebuild_in_progress());
    let again = super::try_begin_rebuild().expect("前一趟走完，重开");
    drop(again);
    scope.set(ResidentLifecycle::Loading { phase: "mesh-warm".to_owned(), started_at: "fixture".to_owned(), });
    assert!(super::try_begin_rebuild().is_none());
    assert!(!super::rebuild_in_progress(), "没占到门，独占不许留着");
    super::coordinator_state_slot().write().unwrap_or_else(PoisonError::into_inner).progress = frame_before;
}

/// 生命周期（启动装上的模型就是补齐要用的那一份）。反过来，一趟重新初始化持着独占时，启动补齐取不到，让位。
#[test]
fn room_reinit_startup_completion_shares_the_exclusive_with_the_manual_trigger() {
    let scope = TestLifecycleScope::enter();
    let frame_before = super::progress();
    let ready = || ResidentLifecycle::Ready {
        generation: "g-startup".to_owned(),
        completed_at: "fixture".to_owned(),
    };
    scope.set(ready());
    assert!(!super::rebuild_in_progress());
    let resumed = super::try_resume_rebuild().expect("没有别的一趟在做：取得到");
    assert!(super::rebuild_in_progress(), "补齐期间经接口触发的生成不接");
    assert_eq!(super::lifecycle(), ready(), "补齐不翻生命周期");
    assert!(super::try_begin_rebuild().is_none(), "补齐期间再触发的那一趟过不了闸");
    assert_eq!(super::lifecycle(), ready(), "没过闸的那一次不改生命周期");
    assert!(super::try_resume_rebuild().is_none(), "独占只有一份");
    assert!(super::rebuild_in_progress(), "没取到的那一次不许把持着的独占放掉");
    drop(resumed);
    assert!(!super::rebuild_in_progress());
    let ticket = super::try_begin_rebuild().expect("补齐放下之后，手动触发过得了闸");
    assert!(super::try_resume_rebuild().is_none(), "一趟重新初始化在做：启动补齐让位");
    drop(ticket);
    assert!(!super::rebuild_in_progress());
    super::coordinator_state_slot().write().unwrap_or_else(PoisonError::into_inner).progress = frame_before;
}
