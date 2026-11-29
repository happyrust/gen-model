//! Real admission decision over local state; no process singleton or database.

use super::*;

#[test]
fn room_rebuild_regression_second_request_rejected_during_edge_recompute() {
    let lifecycle = RwLock::new(ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    });
    let progress = RwLock::new(ResidentProgress::default());
    assert!(super::try_begin_rebuild_in(&lifecycle, &progress).is_some());
    assert_eq!(
        progress.read().expect("local fixture lock").phase,
        "clear",
        "an admitted request starts its own progress frame"
    );
    assert!(
        super::try_begin_rebuild_in(&lifecycle, &progress).is_none(),
        "control: a duplicate request is rejected while Loading"
    );

    // run_rooms_rebuild publishes Ready before its per-dbnum edge loop, and holds the
    // flight guard for the whole third stage (2026-10-15: the guard owns that cell).
    *lifecycle.write().expect("local fixture lock") = ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    };
    let flight = super::start_edge_recompute_in(&progress, 2);
    progress.write().expect("local fixture lock").dbnums_done = 1;
    let second_admitted = super::try_begin_rebuild_in(&lifecycle, &progress).is_some();
    assert!(
        !second_admitted,
        "second rebuild must remain rejected until the first per-dbnum edge loop ends"
    );
    let in_flight = progress.read().expect("local fixture lock");
    assert_eq!(
        in_flight.phase, "edge-recompute",
        "a rejected request must not reset in-flight progress"
    );
    assert_eq!(in_flight.dbnums_done, 1);
    assert_eq!(in_flight.dbnums_total, 2);
    drop(in_flight);
    assert!(
        matches!(
            *lifecycle.read().expect("local fixture lock"),
            ResidentLifecycle::Ready { .. }
        ),
        "a rejected request must not flip the lifecycle back to Loading"
    );

    // The loop finishing is what reopens the gate; the last progress frame
    // staying at edge-recompute must not lock later rebuilds out forever.
    progress.write().expect("local fixture lock").dbnums_done = 2;
    drop(flight);
    assert!(
        super::try_begin_rebuild_in(&lifecycle, &progress).is_some(),
        "once the edge loop has finished, the next rebuild is admitted again"
    );
}

/// 第三段在飞的那段时间里，**任务开工前对齐的换代**会把展示帧清零重写成别的相位
/// （`refresh_before_task` → `initialize_file_backed_at_startup` → `mark_loading("mesh-warm")`）；
/// 那一趟跑在 `Ready` 下，生命周期挡不住它（这正是 #53 那条「只看生命周期会漏守」的另一面）。
/// 准入闸若只看 `phase` 与逐库计数，换代一过闸就开：第二趟「重新生成房间」踩着第一趟的逐库循环
/// 进来，两趟交错清边、互相覆盖盖章。**「在飞」不是展示**——清零展示帧不许把这个事实抹掉。
#[test]
fn room_rebuild_regression_a_generation_swap_must_not_reopen_the_edge_loop_gate() {
    let lifecycle = RwLock::new(ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    });
    let progress = RwLock::new(ResidentProgress::default());
    assert!(super::try_begin_rebuild_in(&lifecycle, &progress).is_some());
    // 第一趟进了第三段：守卫开工（相位 / 库数 / 在飞一次就位），生命周期已翻回 `Ready`
    // （照 `run_rooms_rebuild` 的顺序）。
    *lifecycle.write().expect("local fixture lock") = ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    };
    let flight = super::start_edge_recompute_in(&progress, 3);
    progress.write().expect("local fixture lock").dbnums_done = 1;
    assert!(
        super::try_begin_rebuild_in(&lifecycle, &progress).is_none(),
        "control: 第三段在飞时，第二趟不许进"
    );

    // 并发：任务开工前对齐发现 composite 变了 → 换代装载 → `mark_loading("mesh-warm")`
    // （`reset_progress_in` 就是它清零展示帧的那一步，这里如实照走）。
    super::reset_progress_in(&progress, "mesh-warm");
    assert_eq!(
        progress.read().expect("local fixture lock").phase,
        "mesh-warm",
        "换代确实把展示帧换走了——这一段模拟的就是它"
    );
    assert!(
        super::try_begin_rebuild_in(&lifecycle, &progress).is_none(),
        "第一趟的逐库循环还在飞：换代清零展示帧不许把准入闸打开（#53 两趟交错的老面孔）"
    );

    // 收工方向也得对：守卫落下（`Drop` 就是生产的收工那一步），闸会重开——不许被这一格焊死。
    drop(flight);
    assert!(
        super::try_begin_rebuild_in(&lifecycle, &progress).is_some(),
        "收工即放：逐库循环跑完那一刻闸重开，换代清零过展示帧也不影响"
    );
}

/// 展示帧不是判据（2026-10-15，第三处未闭面的收口）：逐库循环 / 收尾里 panic 展开时，那一趟的
/// 展示帧会**如实停在死的地方**（`phase` 还写着 `edge-recompute`、计数停在半路）——这是
/// 「`current_stage` 是唯一说得出死在哪一步的字段」的同一条口径，也是设计。但准入闸不许把它读成
/// 「还在飞」：那一帧没人会再去改（下一趟重建正是被它挡在门外的那个），于是每一枚
/// `POST /api/v1/rooms/rebuild` 都 409「正在重建中」，直到进程重启。
/// 「在飞」只有一个所有权明确的判据：`edge_recompute_in_flight`，由守卫持有、Drop 放下。
#[test]
fn room_rebuild_regression_a_frame_frozen_by_a_panicked_loop_is_not_a_lifetime_sentence() {
    let lifecycle = RwLock::new(ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    });
    // 上一趟在第三段里炸了 / 被展开带走了：帧如实停在中途，「在飞」那一格没人立着。
    let progress = RwLock::new(ResidentProgress {
        phase: "edge-recompute".into(),
        dbnums_done: 1,
        dbnums_total: 3,
        ..ResidentProgress::default()
    });
    assert!(
        super::try_begin_rebuild_in(&lifecycle, &progress).is_some(),
        "帧停在「死在哪一步」是如实、不是判据：准入只读「在飞」那一格，重建口不许被它焊死"
    );
}

/// 守卫的展开路（2026-10-15，第三处未闭面的收口）：逐库循环 / 收尾里 panic 展开时，「在飞」
/// 那一格必须跟着守卫一起落下。手工成对的那次「放」在展开的路上根本走不到，此后每一枚
/// `POST /api/v1/rooms/rebuild` 都 409「正在重建中」，直到进程重启。
#[test]
fn room_rebuild_regression_a_panicking_edge_loop_must_not_shut_the_gate_forever() {
    let lifecycle = RwLock::new(ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    });
    let progress = RwLock::new(ResidentProgress::default());
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _flight = super::start_edge_recompute_in(&progress, 2);
        // 循环跑到一半（第二个库还没算完），重算本体 panic 展开。
        progress.write().expect("local fixture lock").dbnums_done = 1;
        panic!("逐库房间边重算里 panic（库给了个坏答案）");
    }));
    assert!(unwound.is_err(), "control: panic 确实发生了");
    let frame = progress.read().expect("local fixture lock");
    assert!(
        !frame.edge_recompute_in_flight,
        "展开路径也要放下「在飞」：放开只有守卫 Drop 一条路"
    );
    assert_eq!(
        frame.phase, "edge-recompute",
        "展示帧照旧停在那一趟（如实写着死在哪一步，这不是判据）"
    );
    assert_eq!(frame.dbnums_done, 1);
    assert_eq!(frame.dbnums_total, 2);
    drop(frame);
    assert!(
        super::try_begin_rebuild_in(&lifecycle, &progress).is_some(),
        "闸重开：下一枚重建请求不许再被 409 焊死"
    );
}

/// 占门时换下的那一帧原样交回（Spec 036 FR-005 / D1）：清理提交之前中止，生命周期与进度帧要回到占门之前——
/// 不许把「有缺口」留成「初始化中」，也不许把上一趟留下的展示帧清成空的。放回之后可以再触发。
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
    let lifecycle = RwLock::new(before_lifecycle.clone());
    let progress = RwLock::new(before_progress.clone());

    let displaced =
        super::try_begin_rebuild_in(&lifecycle, &progress).expect("就绪 / 有缺口都许进");
    assert!(
        matches!(
            &*lifecycle.read().expect("local fixture lock"),
            ResidentLifecycle::Loading { phase, .. } if phase == "clear"
        ),
        "起步阶段是清理"
    );
    let frame = progress.read().expect("local fixture lock").clone();
    assert_eq!(frame.phase, "clear");
    assert_eq!(
        (frame.files_total, frame.meshes_total),
        (0, 0),
        "占门开的是一帧新的"
    );

    super::restore_displaced_in(&lifecycle, &progress, displaced);
    assert_eq!(
        *lifecycle.read().expect("local fixture lock"),
        before_lifecycle
    );
    assert_eq!(
        *progress.read().expect("local fixture lock"),
        before_progress
    );
    assert!(
        super::try_begin_rebuild_in(&lifecycle, &progress).is_some(),
        "放回之后可以再触发"
    );
}

/// 放回旧帧不动「在飞」那一格：它不归展示帧管，所有权只在守卫手里（与 `reset_progress_in` 同一条规矩）。
#[test]
fn room_reinit_restoring_the_displaced_frame_never_touches_the_flight_cell() {
    let lifecycle = RwLock::new(ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    });
    let progress = RwLock::new(ResidentProgress::default());
    let displaced = super::try_begin_rebuild_in(&lifecycle, &progress).expect("admitted");
    let flight = super::start_edge_recompute_in(&progress, 1);

    super::restore_displaced_in(&lifecycle, &progress, displaced);
    assert!(
        progress
            .read()
            .expect("local fixture lock")
            .edge_recompute_in_flight,
        "守卫还活着：放回的旧帧不许把这一格抹掉"
    );
    drop(flight);
    assert!(
        !progress
            .read()
            .expect("local fixture lock")
            .edge_recompute_in_flight
    );
}

/// 拿到串行锁之后的重申（Spec 036 S0）。占门与拿到锁之间，已经在重建的那一趟开工前对齐会把生命周期写成
/// 它自己的结局：重申要把「初始化中 · 清理」立回来，并且认那一刻的状态为被换下的那一帧——中止时放回去的
/// 是它（刚装上的那一代），不是占门时记下的旧代。没被改写过（仍是 `Loading`）就沿用占门时那一份。
#[test]
fn room_reinit_reassert_takes_over_whatever_a_finishing_refresh_left_behind() {
    let lifecycle = RwLock::new(ResidentLifecycle::Ready {
        generation: "g1".into(),
        completed_at: "fixture".into(),
    });
    let progress = RwLock::new(ResidentProgress::default());
    let at_gate = super::try_begin_rebuild_in(&lifecycle, &progress).expect("admitted");

    let kept = super::reassert_rebuild_loading_in(&lifecycle, &progress, at_gate.clone());
    assert_eq!(kept, at_gate, "没人改写：沿用占门时那一份");

    // 那一趟对齐收尾：换代装载清零展示帧、装上 g2、生命周期写回就绪。
    super::reset_progress_in(&progress, "mesh-warm");
    progress.write().expect("local fixture lock").meshes_total = 12;
    let installed_by_refresh = ResidentLifecycle::Ready {
        generation: "g2".into(),
        completed_at: "fixture".into(),
    };
    *lifecycle.write().expect("local fixture lock") = installed_by_refresh.clone();

    let displaced = super::reassert_rebuild_loading_in(&lifecycle, &progress, at_gate.clone());
    assert_ne!(displaced, at_gate, "被改写过：以当下为准");
    assert!(
        matches!(
            &*lifecycle.read().expect("local fixture lock"),
            ResidentLifecycle::Loading { phase, .. } if phase == "clear"
        ),
        "「初始化中 · 清理」立回来了"
    );
    assert_eq!(progress.read().expect("local fixture lock").phase, "clear");

    super::restore_displaced_in(&lifecycle, &progress, displaced);
    assert_eq!(
        *lifecycle.read().expect("local fixture lock"),
        installed_by_refresh,
        "中止时放回的是刚装上的那一代"
    );
    let frame = progress.read().expect("local fixture lock").clone();
    assert_eq!(
        (frame.phase.as_str(), frame.meshes_total),
        ("mesh-warm", 12)
    );
}

/// 独占跟着凭据走，不跟着生命周期走（Spec 036）。占门之后、后台任务拿到对齐锁之前，一趟早先开始的开工前对齐
/// 收尾会把闸门写的 `Loading` 盖成就绪；那一小段里第二次触发若能过闸，两趟随后一前一后拿锁，后一趟的清理
/// 就落在前一趟的逐库重算中间。凭据放下（后台任务走完）才重开；没过闸的那一次什么都不许改。
///
/// 这一条用的是进程全局的生命周期与独占（独占只有全局那一格），所以拿 `TestLifecycleScope` 串行。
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

    // 早先开始的那一趟开工前对齐收尾，把闸门写的 Loading 盖成了它自己的结局。
    scope.set(ready("g-refreshed"));
    assert!(
        super::try_begin_rebuild().is_none(),
        "前一趟还没走完：生命周期看着是就绪，也不放第二趟进"
    );
    assert_eq!(
        super::lifecycle(),
        ready("g-refreshed"),
        "没过闸的那一次不改生命周期"
    );
    assert!(
        super::rebuild_in_progress(),
        "没过闸的那一次不许把前一趟的独占放掉"
    );

    // 前一趟的后台任务拿到锁：此刻被换下的是对齐刚写的那一帧；清理前中止时放回的也是它。
    ticket.reassert_loading();
    assert!(matches!(
        super::lifecycle(),
        ResidentLifecycle::Loading { .. }
    ));
    ticket.restore_displaced();
    assert_eq!(super::lifecycle(), ready("g-refreshed"));
    assert!(
        super::rebuild_in_progress(),
        "放回状态不放独占：后台任务还没走完"
    );

    drop(ticket);
    assert!(!super::rebuild_in_progress());
    let again = super::try_begin_rebuild().expect("前一趟走完，重开");
    drop(again);

    // 没过闸（装载中）的那一次，独占就地归还。
    scope.set(ResidentLifecycle::Loading {
        phase: "mesh-warm".to_owned(),
        started_at: "fixture".to_owned(),
    });
    assert!(super::try_begin_rebuild().is_none());
    assert!(!super::rebuild_in_progress(), "没占到门，独占不许留着");

    *super::progress_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = frame_before;
}

/// 启动补齐（Spec 036 FR-033）拿的是同一份独占：它持着的时候，再触发的那一趟过不了闸、经接口触发的生成不接；它不翻
/// 生命周期（启动装上的模型就是补齐要用的那一份）。反过来，一趟重新初始化持着独占时，启动补齐取不到，让位。
///
/// 独占只有进程全局那一格，所以拿 `TestLifecycleScope` 串行。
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
    assert!(
        super::try_begin_rebuild().is_none(),
        "补齐期间再触发的那一趟过不了闸"
    );
    assert_eq!(super::lifecycle(), ready(), "没过闸的那一次不改生命周期");
    assert!(super::try_resume_rebuild().is_none(), "独占只有一份");
    assert!(
        super::rebuild_in_progress(),
        "没取到的那一次不许把持着的独占放掉"
    );
    drop(resumed);
    assert!(!super::rebuild_in_progress());

    let ticket = super::try_begin_rebuild().expect("补齐放下之后，手动触发过得了闸");
    assert!(
        super::try_resume_rebuild().is_none(),
        "一趟重新初始化在做：启动补齐让位"
    );
    drop(ticket);
    assert!(!super::rebuild_in_progress());

    *super::progress_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = frame_before;
}
