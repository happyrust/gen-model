use super::*;
use super::super::*;


/// GitHub #159：窗口规划的耗时行要带「几个成员读不动」这两个数。它们此前根本不存在——
/// 成员问不出会话被 `.ok()` 吞掉，现场只看得见「这次反查没找到引用者」，看不出
/// 是几个库根本没参与。这一行同时进 stdout 与 `out.warnings`，所以两个计数要在这里。
#[test]
fn the_timing_line_names_how_many_members_could_not_be_read() {
    let clean = WindowSourceTimings::default();
    assert!(
        clean.line().ends_with("unreadable=[m0 d0]"),
        "{}",
        clean.line()
    );

    let degraded = WindowSourceTimings {
        unreadable_members: 3,
        unreadable_dbs: 2,
        ..WindowSourceTimings::default()
    };
    let line = degraded.line();
    assert!(line.ends_with("unreadable=[m3 d2]"), "{line}");
    assert!(line.contains("cache="), "旧字段一个都不能丢: {line}");
    assert!(line.contains("cascades="), "旧字段一个都不能丢: {line}");
}


#[test]
fn xgeometry_observation_uses_the_correct_window_side() {
    assert_eq!(
        xgeometry_gate_observed(true, false, None, Some(true)),
        Some(true),
        "created elements use the target side"
    );
    assert_eq!(
        xgeometry_gate_observed(false, true, Some(true), None),
        Some(true),
        "deleted elements use the base side"
    );
    assert_eq!(
        xgeometry_gate_observed(false, false, Some(true), Some(false)),
        Some(false),
        "a move across the boundary must pass through"
    );
    assert_eq!(
        xgeometry_gate_observed(false, false, Some(true), Some(true)),
        Some(true),
        "an element inside XGEOM on both sides is observed"
    );
    assert_eq!(
        xgeometry_gate_observed(false, false, None, Some(true)),
        None,
        "an unreadable side stays diagnostic instead of becoming a gate"
    );
}


#[test]
fn nested_root_observation_counts_roots_and_repeated_subtree_coverage() {
    let roots = vec![
        root(1, "BRAN", GenerationRootKind::DeliveryUnit),
        root(2, "AIDTEX", GenerationRootKind::Normal),
    ];
    let e3d = |id| refno_to_e3d(r(id));
    let owners = BTreeMap::from([
        ((e3d(1).word0, e3d(1).word1), e3d(1)),
        ((e3d(2).word0, e3d(2).word1), e3d(1)),
        ((e3d(3).word0, e3d(3).word1), e3d(2)),
        ((e3d(4).word0, e3d(4).word1), e3d(1)),
    ]);

    assert_eq!(nested_root_observation(&roots, &owners), (1, 2));
}


/// 四个去向各来一个：5 被波及且仍是根 → regen；7 在 gen_root 里但 T 端不再是根 → delete；
/// 8 两端都是根且没被波及 → advance；9 是 T 端新根、没被波及 → lazy。
#[test]
fn candidates_split_into_regen_delete_advance_and_lazy() {
    let roots_t = vec![
        root(5, "BRAN", GenerationRootKind::DeliveryUnit),
        root(8, "EQUI", GenerationRootKind::DeliveryUnit),
        root(9, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let roots_s = vec![
        persisted(5, "BRAN"),
        persisted(7, "BRAN"),
        persisted(8, "EQUI"),
    ];
    let plan = plan_window_roots(&roots_t, &roots_s, &impact(&[5, 7]));
    assert_eq!(ids(&plan.regen), vec![r(5)]);
    assert_eq!(plan.delete, vec![persisted(7, "BRAN")]);
    assert_eq!(plan.advance, vec![r(8)]);
    assert_eq!(ids(&plan.lazy), vec![r(9)]);
    assert_eq!(plan.degraded, None);
}


/// 被波及的新根（本窗口新建的 BRAN）也 eager：它在 `roots_T` 且在闭包里。
#[test]
fn a_touched_new_root_is_regenerated_not_lazy() {
    let roots_t = vec![root(9, "BRAN", GenerationRootKind::DeliveryUnit)];
    let plan = plan_window_roots(&roots_t, &[], &impact(&[9]));
    assert_eq!(ids(&plan.regen), vec![r(9)]);
    assert!(plan.lazy.is_empty());
    assert!(plan.advance.is_empty());
}


/// 消失的根不管闭包说什么都要清：`roots_S \ roots_T` 整体 → delete。
#[test]
fn a_persisted_root_missing_at_target_is_deleted_even_if_untouched() {
    let roots_s = vec![persisted(7, "BRAN")];
    let plan = plan_window_roots(&[], &roots_s, &impact(&[]));
    assert_eq!(plan.delete, vec![persisted(7, "BRAN")]);
    assert!(plan.regen.is_empty() && plan.advance.is_empty());
}


/// 覆盖账（2026-09-18 计划 D3）——09-15 S5 那一窗的数：账本 `remove = {BOX 24384/26481}`（几何挂在
/// BOX 上，它的 S 端属主链是 EQUI 26480 → ZONE 24775 → SITE），`8adec7169` 的根规划 `delete = ∅`、
/// `regen = ∅`（`roots_S` 读 `gen_root`，增量新建的 EQUI 不在里面）。那件 BOX 要被点出来，warning
/// 要带上名字与两边的数，让「`remove=1` / `delete=0` 并排躺在同一行里」不再需要人眼去比。
#[test]
fn a_removed_unit_with_no_cleanup_root_above_it_is_named() {
    let box_s5 = removed(26481, "BOX", &[26480, 24775, 24774]);
    let gap = uncovered_removed_units(&[box_s5.clone()], &[], &[]);
    assert_eq!(gap, vec![r(26481)]);

    // 盖住了一件、漏了一件：只点漏的那件，按账本 `remove` 的顺序。
    let ftub = removed(9, "FTUB", &[7, 5]);
    let gap = uncovered_removed_units(
        &[ftub.clone(), box_s5.clone()],
        &[persisted(7, "BRAN")],
        &[],
    );
    assert_eq!(gap, vec![r(26481)]);

    let line =
        delete_coverage_gap_warning(8000, &[r(26481)], &[box_s5.clone()], 952, 952, 0, 0);
    assert!(
        line.starts_with("dbnum=8000: delete-coverage gap — ")
            && line.contains("removes 1 model unit(s)")
            && line.contains("24384/26481 BOX")
            && line.ends_with("(roots_S=952 roots_T=952 delete=0 regen=0 remove=1)"),
        "{line}"
    );

    // 账本没记 noun 的只出 refno；点名有上限：13 件只点 12 件，尾巴说明还有几件。
    let many: Vec<RemovedUnit> = (1..=13).map(|id| removed(id, "", &[])).collect();
    let gap: Vec<RefnoEnum> = many.iter().map(|unit| unit.refno).collect();
    let line = delete_coverage_gap_warning(8000, &gap, &many, 0, 0, 0, 0);
    assert!(
        line.contains("removes 13 model unit(s)")
            && line.contains(": 24384/1, 24384/2,")
            && line.contains("24384/12")
            && !line.contains("24384/13")
            && line.contains("… (+1 more)"),
        "{line}"
    );
}


/// 盖住了就一个字都不说：整根删掉 → 根在 `delete`（单元自身是根、或链上有根都算）；删成员、根还在
/// → 根在 `regen`（269→270 删 FTUB 的形状）；本窗没删东西 → 空。多删几根 / 多重算几根都无妨。
#[test]
fn a_removed_unit_under_a_delete_or_regen_root_raises_no_gap() {
    let box_s5 = removed(26481, "BOX", &[26480, 24775, 24774]);
    let ftub = removed(9, "FTUB", &[7, 5]);
    let bran = removed(7, "BRAN", &[5]);
    // 整根删掉：EQUI 在 delete 桶，BOX 由链盖住；BRAN 自身就是被删的根。
    assert!(
        uncovered_removed_units(
            &[box_s5.clone(), bran.clone(), ftub.clone()],
            &[persisted(26480, "EQUI"), persisted(7, "BRAN")],
            &[]
        )
        .is_empty()
    );
    // 删成员、根还在：BRAN 整根重算。
    assert!(
        uncovered_removed_units(
            &[ftub.clone()],
            &[],
            &[root(7, "BRAN", GenerationRootKind::DeliveryUnit)]
        )
        .is_empty()
    );
    // 多删 / 多重算别的根不影响。
    assert!(
        uncovered_removed_units(
            &[box_s5.clone()],
            &[persisted(26480, "EQUI"), persisted(3, "EQUI")],
            &[root(7, "BRAN", GenerationRootKind::DeliveryUnit)]
        )
        .is_empty()
    );
    assert!(uncovered_removed_units(&[], &[persisted(7, "BRAN")], &[]).is_empty());
    assert!(uncovered_removed_units(&[], &[], &[]).is_empty());
}


/// 源码钉（计划 S1）：比对接在窗口规划器里、排在分桶与 `carry_unsettled_generation` 之后、折成
/// `ModelUpdatePlan` 之前，拿的是账本被删单元（带 S 端属主链）与根规划的 `delete` / `regen` 两桶，
/// 不许换成别的几个数。
#[test]
fn the_window_planner_reports_delete_coverage_gaps() {
    let body = include_str!("../../window_root_plan.rs")
        .split_once("pub(crate) async fn build_model_update_plan_from_window(")
        .expect("window planner exists")
        .1
        .split_once("// ---- 未触根的「前移」：只剩回执（ADR-079）----")
        .expect("window planner boundary")
        .0;
    let buckets = body
        .find("plan_window_roots(&sources.roots_t, &roots_s, &impact)")
        .expect("root buckets are planned");
    let carried = body
        .find("carry_unsettled_generation(")
        .expect("unsettled roots are carried into regen");
    let gap = body
        .find("uncovered_removed_units(&sources.removed_units, &plan.delete, &plan.regen)")
        .expect(
            "coverage gap is computed from the removed units and the delete / regen buckets",
        );
    let warning = body
        .find("delete_coverage_gap_warning(")
        .expect("coverage gap is reported as a warning");
    let folded = body
        .find("into_model_update_plan(")
        .expect("plan is folded into ModelUpdatePlan");
    assert!(
        buckets < carried && carried < gap && gap < warning && warning < folded,
        "coverage gap must be compared after bucketing / carrying and reported before folding: {body}"
    );
    // 属主链在 `collect` 里取（两端 DbSet 在手），规划器不再开文件。
    let collect = include_str!("../../window_root_plan.rs")
        .split_once("    pub fn collect(")
        .expect("collect exists")
        .1
        .split_once("    fn directly_touched(")
        .expect("collect boundary")
        .0;
    assert!(
        collect.contains("collect_removed_units(&plan, base)"),
        "removed units and their S-side owner chains are gathered in collect: {collect}"
    );
}


/// 三条护栏任一触发都退化：`advance` 清空，`roots_S ∩ roots_T` 全部 regen；
/// `delete` 与 `lazy` 不受影响。
#[test]
fn guards_degrade_credential_advance_into_regenerating_every_persisted_root() {
    let roots_t = vec![
        root(5, "BRAN", GenerationRootKind::DeliveryUnit),
        root(8, "EQUI", GenerationRootKind::DeliveryUnit),
        root(9, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let roots_s = vec![
        persisted(5, "BRAN"),
        persisted(7, "BRAN"),
        persisted(8, "EQUI"),
    ];
    let mut unresolved = impact(&[5]);
    unresolved.unresolved = 2;
    let mut incomplete = impact(&[5]);
    incomplete.closure_complete = false;
    let mut too_wide = impact(&[5]);
    too_wide.candidates = 301;

    for (label, degraded) in [
        ("unresolved", unresolved),
        ("incomplete", incomplete),
        ("too_wide", too_wide),
    ] {
        let plan = plan_window_roots(&roots_t, &roots_s, &degraded);
        assert_eq!(ids(&plan.regen), vec![r(5), r(8)], "{label}");
        assert!(plan.advance.is_empty(), "{label}");
        assert_eq!(plan.delete, vec![persisted(7, "BRAN")], "{label}");
        assert_eq!(ids(&plan.lazy), vec![r(9)], "{label}");
        let reason = plan.degraded.expect(label);
        assert!(
            reason.contains(label.trim_end_matches("_wide")),
            "{label}: {reason}"
        );
    }
}


/// 比例护栏是「超过」不是「达到」；空库（0 键 0 候选）不算退化。
#[test]
fn the_candidate_ratio_guard_is_strictly_greater_than() {
    let mut at_limit = impact(&[]);
    at_limit.candidates = 300;
    at_limit.index_keys = 1000;
    assert_eq!(at_limit.degraded_reason(), None);
    at_limit.candidates = 301;
    assert!(at_limit.degraded_reason().is_some());

    let empty = WindowImpact {
        closure_complete: true,
        ..Default::default()
    };
    assert_eq!(empty.degraded_reason(), None);
}


/// 比例护栏的分子是**净候选数**（2026-09-19，Q6 题 B）：只有戳跳了的候选（`cache_stamp`）不计。
/// ams7997 52→53 的形状：7328 候选里 2167 只 `SPAMAP`，index_keys 19975 → 毛数 7328 > 5993 退化，
/// 净数 5161 不退化。`cache_stamp` 为 0 时与之前逐位相同（前一条测试）；净数恰在线上仍是「超过」才退化。
#[test]
fn the_candidate_ratio_guard_nets_out_stamp_only_candidates() {
    let mut window = impact(&[]);
    window.candidates = 7328;
    window.index_keys = 19975;
    let gross = window.degraded_reason().expect("毛数 7328 > 5993 退化");
    assert!(
        gross.contains("too many candidates: 7328 > 30% of 19975 index keys"),
        "{gross}"
    );
    assert!(!gross.contains("stamp-only"), "没有戳就别提戳：{gross}");

    window.cache_stamp = 2167;
    assert_eq!(window.net_candidates(), 5161);
    assert_eq!(window.degraded_reason(), None, "净数 5161 ≤ 5993 不退化");

    // 净掉之后仍超线：原因里把毛数与戳数都写出来，读回执的人对得上账。
    window.cache_stamp = 1000;
    let net = window.degraded_reason().expect("净数 6328 > 5993 仍退化");
    assert!(
        net.contains("too many candidates: 6328 (7328 indexed minus 1000 stamp-only) > 30% of 19975 index keys"),
        "{net}"
    );

    // 「超过」不是「达到」：净数恰好压线不退化。
    window.candidates = 6000;
    window.index_keys = 20000;
    window.cache_stamp = 0;
    assert_eq!(window.degraded_reason(), None);
    window.candidates = 6001;
    assert!(window.degraded_reason().is_some());
    window.cache_stamp = 1;
    assert_eq!(window.degraded_reason(), None);

    // 防御：戳数不可能大于候选数（e3d-model `accounts_for` 钉），真出现也只饱和到 0，不 panic。
    window.candidates = 3;
    window.cache_stamp = 5;
    assert_eq!(window.net_candidates(), 0);
    assert_eq!(window.degraded_reason(), None);
}


/// 工作项：regen → `RegenRoot`（noun 取 T 端）、delete → `DeleteCleanup`（noun 取
/// gen_root 行），按 `(action, target)` 排序；`advance` / `lazy` 不产生工作项。
#[test]
fn work_items_carry_only_regen_and_delete() {
    let plan = WindowRootPlan {
        regen: vec![
            root(8, "EQUI", GenerationRootKind::DeliveryUnit),
            root(5, "BRAN", GenerationRootKind::DeliveryUnit),
        ],
        delete: vec![persisted(7, "HANG")],
        advance: vec![r(1)],
        lazy: vec![root(9, "EQUI", GenerationRootKind::DeliveryUnit)],
        degraded: None,
    };
    let items = plan.work_items(8000, "DESI", 26);
    assert_eq!(
        items
            .iter()
            .map(|item| (item.action, item.target_refno.as_str(), item.noun.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (ModelWorkAction::RegenRoot, "24384/5", "BRAN"),
            (ModelWorkAction::RegenRoot, "24384/8", "EQUI"),
            (ModelWorkAction::DeleteCleanup, "24384/7", "HANG"),
        ]
    );
    assert!(items.iter().all(|item| item.dbnum == 8000
        && item.db_type == "DESI"
        && item.source_end_sesno == 26));
}


/// 「安定」只有一个判据（ADR-079）：S 端根集减去账本里还欠着的根。账本全局，测试用自己的 dbnum。
#[test]
fn settled_base_roots_are_the_base_roots_minus_the_ledgers_chasing_roots() {
    use crate::data_interface::model_root_ledger as ledger;
    let dbnum = 980_001;
    ledger::forget_dbnum(dbnum);
    let roots_s = vec![
        persisted(1, "BRAN"),
        persisted(2, "EQUI"),
        persisted(3, "BRAN"),
    ];
    assert_eq!(
        settled_base_roots(dbnum, &roots_s),
        BTreeSet::from([r(1), r(2), r(3)]),
        "账本为空（重启后的常态）：S 端每个根都由模型水位承诺为安定"
    );
    ledger::record_failed(dbnum, r(2), "EQUI", 25, "boom");
    ledger::record_refused(dbnum, r(3), "BRAN", 25, "no root");
    assert_eq!(
        settled_base_roots(dbnum, &roots_s),
        BTreeSet::from([r(1), r(3)]),
        "失败的根不安定；永久放弃的根不拦（它不会被重排，也不该被当成在飞）"
    );
    ledger::record_generated(dbnum, r(2), "EQUI", 26);
    assert_eq!(
        settled_base_roots(dbnum, &roots_s),
        BTreeSet::from([r(1), r(2), r(3)])
    );
    ledger::forget_dbnum(dbnum);
}


/// 账本里欠着的根并进本窗 regen、从 advance / lazy 里摘掉；T 端已不是根的欠账不进 regen。
#[test]
fn chasing_roots_are_carried_into_regen_and_removed_from_advance_and_lazy() {
    let roots_t = vec![
        root(5, "BRAN", GenerationRootKind::DeliveryUnit),
        root(8, "EQUI", GenerationRootKind::DeliveryUnit),
        root(9, "SUPPO", GenerationRootKind::DeliveryUnit),
    ];
    let mut plan = WindowRootPlan {
        regen: vec![],
        delete: vec![persisted(7, "BRAN")],
        advance: vec![r(5), r(8)],
        lazy: vec![root(9, "SUPPO", GenerationRootKind::DeliveryUnit)],
        degraded: None,
    };
    carry_unsettled_generation(&BTreeSet::from([r(8), r(9), r(7)]), &roots_t, &mut plan);
    assert_eq!(
        ids(&plan.regen),
        vec![r(8), r(9)],
        "7 在 T 端已不是根，随 delete 走"
    );
    assert_eq!(plan.advance, vec![r(5)]);
    assert!(plan.lazy.is_empty());
    assert_eq!(plan.delete, vec![persisted(7, "BRAN")]);
}


/// 左端怎么取（ADR-079）：`model_sesno` 是唯一输入。
#[test]
fn the_startup_window_base_is_the_model_watermark() {
    assert_eq!(startup_window_base(None, 30), None, "从没盖过章：整库重排");
    assert_eq!(startup_window_base(Some(0), 30), None, "清零过：整库重排");
    assert_eq!(startup_window_base(Some(30), 30), None, "已追平：不开窗");
    assert_eq!(
        startup_window_base(Some(31), 30),
        None,
        "水位高于文件（回退中）：不开窗"
    );
    assert_eq!(startup_window_base(Some(12), 30), Some(12));
}


/// 折成 `ModelUpdatePlan`：前移名单落 `credential_advance`，退化原因进 warnings。
#[test]
fn model_update_plan_carries_the_advance_list_and_degradation() {
    let plan = WindowRootPlan {
        regen: vec![root(5, "BRAN", GenerationRootKind::DeliveryUnit)],
        delete: vec![],
        advance: vec![r(8), r(1)],
        lazy: vec![],
        degraded: Some("unresolved=2".into()),
    };
    let out = plan.into_model_update_plan(8000, "DESI", 26, 3, vec!["earlier".into()]);
    assert_eq!(out.work_items.len(), 1);
    assert_eq!(out.credential_advance, vec!["24384/8", "24384/1"]);
    assert_eq!(out.base_roots, Some(3));
    assert_eq!(out.warnings[0], "earlier");
    assert!(
        out.warnings[1].contains("credential_advance_degraded")
            && out.warnings[1].contains("unresolved=2"),
        "{:?}",
        out.warnings
    );
    assert_eq!(
        out.credential_advance_degraded.as_deref(),
        Some("unresolved=2"),
        "退化原因要以结构化字段随计划走，回执不从 warnings 文本反解析"
    );
    assert!(out.units.is_empty() && out.design_refnos.is_empty());
}


#[test]
fn file_set_builds_stay_inside_the_blocking_planning_task() {
    let body = include_str!("../../window_root_plan.rs")
        .split_once("pub(crate) async fn build_model_update_plan_from_window(")
        .expect("window planner exists")
        .1
        .split_once("// ---- 未触根的「前移」：只剩回执（ADR-079）----")
        .expect("window planner boundary")
        .0;
    let blocking = body
        .find("tokio::task::spawn_blocking(move ||")
        .expect("blocking task exists");
    let builds = body
        .find("service.build_set(dbnum, Some(base_sesno))")
        .expect("base file set is built");
    assert!(
        blocking < builds && !body[..blocking].contains("service.build_set("),
        "synchronous DbSet construction must not block the async executor: {body}"
    );
}


/// 窗口规划器只读一遍：T401 的影子收集器（`shadow_collector`，old-pdms-io 对拍的遗物）
/// 2026-09-04 随「对拍以 E3D TTY 为准」删除，这里不许再长回第二条收集臂。
///
/// 理由不是省一次读：那条臂在 old-pdms-io 退役后已经变成同一根索引差分上的两条合成路径
/// 自己比自己，绿也证明不了收集对。收集器对不对由 TTY 判（`net_window_probe --tty`
/// 现场 `Q TYPE`、`Test-TtyNetWindow.ps1` 现场往返），不在生产路上顺带比。
#[test]
fn the_window_planner_carries_no_second_collector_arm() {
    for (label, body) in [
        (
            "window planner",
            include_str!("../../window_root_plan.rs")
                .split_once("pub(crate) async fn build_model_update_plan_from_window(")
                .expect("window planner exists")
                .1
                .split_once("// ---- 未触根的「前移」：只剩回执（ADR-079）----")
                .expect("window planner boundary")
                .0,
        ),
        (
            "startup window",
            include_str!("../../window_root_plan.rs")
                .split_once("pub async fn reconcile_startup_window(")
                .expect("startup window exists")
                .1
                .split_once("#[cfg(test)]")
                .expect("startup window boundary")
                .0,
        ),
    ] {
        for banned in ["shadow_collector", "parity", "collect_window("] {
            assert!(
                !body.contains(banned),
                "{label} 又开了第二条收集 / 对拍臂（{banned}）: {body}"
            );
        }
    }
    let startup = include_str!("../../window_root_plan.rs")
        .split_once("pub async fn reconcile_startup_window(")
        .expect("startup window exists")
        .1;
    assert!(
        startup.contains(
            "build_model_update_plan_from_window(dbnum, db_type, base, target_sesno)"
        ),
        "启动复核与稳态窗口共用同一条规划入口: {startup}"
    );
}


#[test]
fn preview_and_execution_share_the_effective_planner_dispatch() {
    let execution = include_str!("../../increment_pipeline.rs");
    let preview = include_str!("../../manual_update.rs")
        .split_once("async fn preview_one_dbnum(")
        .expect("preview entry exists")
        .1
        .split_once("/// 手动触发 = 扫描 + 入队")
        .expect("preview boundary exists")
        .0;
    for (label, body) in [("execution", execution), ("preview", preview)] {
        assert!(
            body.contains("build_effective_model_update_plan("),
            "{label} must use the shared planner dispatch"
        );
    }
}


/// 开窗失败不许静默：退到「全部根按过期重排」，而且要在 `degraded` 里说出原因。
#[test]
fn startup_window_fallback_regenerates_every_target_root_and_says_why() {
    let body = include_str!("../../window_root_plan.rs")
        .split_once("pub async fn reconcile_startup_window(")
        .expect("startup window exists")
        .1
        .split_once("#[cfg(test)]")
        .expect("startup window boundary")
        .0;
    assert!(
        body.contains("全部根按过期重排（DbSet@T 枚举）")
            && body.contains("if never_caught_up || fell_back"),
        "fallback must regenerate every target root and record the reason: {body}"
    );
    // 左端只从模型水位取；这条路上不许长回任何一句 `gen_root` 读。
    assert!(
        !body.contains("gen_root") && body.contains("startup_window_base(model_sesno"),
        "{body}"
    );
}


/// 回执那一格的三种形状（plant-ui 计划 G3）：名单非空 → `requested = advanced = |名单|`；
/// 规划器退化 → 0/0 + 原因；老规划器 / 非 DESI 窗口 → 整格不出现（JSON 里没有 `credential_advance` 键）。
#[test]
fn credential_advance_receipt_has_three_shapes() {
    let ran = CredentialAdvanceReceipt::from_plan(&ModelUpdatePlan {
        credential_advance: vec!["24384/1".into(), "24384/2".into(), "24384/3".into()],
        ..Default::default()
    })
    .expect("名单非空就有回执");
    assert_eq!(
        (ran.requested, ran.advanced, ran.degraded.as_deref()),
        (3, 3, None),
        "库里没有行要改（ADR-079）：名单上的根全部由水位承诺到 T"
    );
    assert_eq!(
        serde_json::to_value(&ran).unwrap(),
        serde_json::json!({ "requested": 3, "advanced": 3 }),
        "正常时 degraded 不出现"
    );

    let degraded_plan = ModelUpdatePlan {
        credential_advance_degraded: Some("unresolved=2".into()),
        ..Default::default()
    };
    let degraded = CredentialAdvanceReceipt::from_plan(&degraded_plan).expect("退化也要出声");
    assert_eq!(
        (
            degraded.requested,
            degraded.advanced,
            degraded.degraded.as_deref()
        ),
        (0, 0, Some("unresolved=2"))
    );

    assert_eq!(
        CredentialAdvanceReceipt::from_plan(&ModelUpdatePlan::default()),
        None,
        "老规划器与 CATA / SYST 窗口没有这一格"
    );

    // 客户端老服务端兼容：没有 `degraded` 键也解得开。
    let decoded: CredentialAdvanceReceipt =
        serde_json::from_str(r#"{"requested":1,"advanced":1}"#).unwrap();
    assert_eq!(decoded.degraded, None);
}


/// 旧的 durable attempt 行没有 `credential_advance` 字段，反序列化必须给空表。
#[test]
fn model_update_plan_without_credential_advance_deserializes_to_empty() {
    let json = r#"{"work_items":[],"warnings":[]}"#;
    let plan: ModelUpdatePlan = serde_json::from_str(json).unwrap();
    assert!(plan.credential_advance.is_empty());
}


// ---- 欠账随窗重排 ----

/// 上一窗没生成成的根（账本里还欠着）要随本窗重排，即便这一窗的几何闭包没碰到它：
/// 并进 regen、从前移与懒生成名单摘掉；安定的根照旧前移（ADR-079：判据是进程内账本，不是库里的行）。
#[test]
fn unchanged_window_carries_unsettled_generation_into_regen() {
    let roots = [1, 2, 3, 4, 6]
        .into_iter()
        .map(|id| root(id, "BRAN", GenerationRootKind::DeliveryUnit))
        .collect::<Vec<_>>();
    let old = (1..=6).map(|id| persisted(id, "BRAN")).collect::<Vec<_>>();
    let mut plan = plan_window_roots(&roots, &old, &impact(&[]));
    // 1 号根上一窗失败、6 号根半发布：两根都在账本里欠着；其余安定。
    let unsettled: BTreeSet<RefnoEnum> = [1, 6].into_iter().map(r).collect();
    carry_unsettled_generation(&unsettled, &roots, &mut plan);
    assert_eq!(
        plan.regen.iter().map(|root| root.root).collect::<Vec<_>>(),
        vec![r(1), r(6)]
    );
    assert_eq!(plan.advance, vec![r(2), r(3), r(4)]);
    assert_eq!(
        plan.delete
            .iter()
            .map(|root| root.refno)
            .collect::<Vec<_>>(),
        vec![r(5)]
    );
    // 全部安定时什么都不动。
    let mut untouched = plan_window_roots(&roots, &old, &impact(&[]));
    carry_unsettled_generation(&BTreeSet::new(), &roots, &mut untouched);
    assert!(untouched.regen.is_empty());
    assert_eq!(untouched.advance, vec![r(1), r(2), r(3), r(4), r(6)]);
}


/// B7 判据 · 提示装配：`transform_units_for` 只给 `plan.regen` 里、且过了判据（在
/// `classification.transform`）的根发提示——`transform ⊆ regen`。判成 transform 却不在 regen
/// 的根不出现，regen 里没判 transform 的根也不带提示。
#[test]
fn transform_units_are_a_regen_subset_carrying_their_anchors() {
    use crate::data_interface::rigid_motion::TransformAnchor;
    let plan = WindowRootPlan {
        regen: vec![
            root(5, "BRAN", GenerationRootKind::DeliveryUnit),
            root(8, "EQUI", GenerationRootKind::DeliveryUnit),
        ],
        ..Default::default()
    };
    let mut transform = BTreeMap::new();
    transform.insert(
        r(5),
        vec![TransformAnchor {
            refno: r(3),
            delta: glam::DMat4::from_translation(glam::DVec3::new(1.0, 0.0, 0.0)),
        }],
    );
    // r(9) 判成 transform，但不在 plan.regen —— 必须被 `transform ⊆ regen` 挡掉。
    transform.insert(
        r(9),
        vec![TransformAnchor {
            refno: r(2),
            delta: glam::DMat4::IDENTITY,
        }],
    );
    let classification = TransformClassification {
        transform,
        rejected: Vec::new(),
    };
    let units = transform_units_for(&plan, &classification, 40);
    // regen ∩ transform = {5}：只有它出提示；8（regen 无 transform）与 9（transform 非 regen）都不出。
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].root_refno, r(5).to_pdms_str());
    assert_eq!(units[0].noun, "BRAN");
    assert_eq!(
        units[0].source_start_sesno, 40,
        "算 Δ 的窗口基线 S 随提示走，执行体的重放闸要拿它对回执"
    );
    assert_eq!(units[0].anchors.len(), 1);
    assert_eq!(units[0].anchors[0].refno, r(3).to_pdms_str());
}


/// ADR-066 D1 规则 2（2026-09-17 修订）：账本去向折成候选表时，`no_model` 的候选单独成一类
/// （[`CandidateKind::NoModel`]，规划器不数它）。只认「只登记了 `no_model`」的 refno：`RolledUp` /
/// `Unresolved` 的不算，登记了两种去向的（e3d-model `accounts_for` 会判它违约）也不算——宁可挡路。
#[test]
fn no_model_candidates_follow_the_ledger_dispositions() {
    let mut ledger = ChangeLedger::new();
    ledger.dispose(RefNo::new(24384, 1), Disposition::NoModel);
    ledger.dispose(RefNo::new(24384, 2), Disposition::RolledUp);
    ledger.dispose(RefNo::new(24384, 3), Disposition::Unresolved);
    ledger.dispose(RefNo::new(24384, 4), Disposition::NoModel);
    ledger.dispose(RefNo::new(24384, 4), Disposition::RolledUp);
    ledger.dispose(RefNo::new(24384, 5), Disposition::NoModel);
    assert_eq!(
        no_model_candidates(&ledger),
        BTreeSet::from([(24384, 1), (24384, 5)])
    );
    assert!(no_model_candidates(&ChangeLedger::new()).is_empty());
}


/// ADR-080 D10：`regen` 里只被 `no_model` 候选碰到的根才点名——五条缺一不可。
///
/// 层级：ZONE 1 ─┬─ EQUI 10（根）─── BOX 11
///               └─ PIPE 20 ─── BRAN 21（根）─── ELBO 22
///          ZONE 2 ─── EQUI 30（根）─── SUBE 31；EQUI 40（根，S 端有、T 端删了 BOX 41）
#[test]
fn no_model_only_roots_need_every_one_of_the_five_conditions() {
    use crate::data_interface::rigid_motion::{CandidateKind, WindowCandidate};

    let candidate =
        |id: u32, kind: CandidateKind, chain_t: &[u32], chain_s: &[u32]| WindowCandidate {
            refno: r(id),
            kind,
            chain_t: chain_t.iter().map(|n| r(*n)).collect(),
            chain_s: chain_s.iter().map(|n| r(*n)).collect(),
        };
    let no_model = |id: u32, chain_t: &[u32]| {
        candidate(
            id,
            CandidateKind::NoModel("AttributesModified: CACHID 变了".into()),
            chain_t,
            &[],
        )
    };
    let other = |id: u32, chain_t: &[u32], chain_s: &[u32]| {
        candidate(
            id,
            CandidateKind::Other("AttributesModified: DIAM 变了".into()),
            chain_t,
            chain_s,
        )
    };
    let set = |ids: &[u32]| -> BTreeSet<RefnoEnum> { ids.iter().map(|n| r(*n)).collect() };
    let regen = vec![
        root(10, "EQUI", GenerationRootKind::DeliveryUnit),
        root(21, "BRAN", GenerationRootKind::DeliveryUnit),
        root(30, "EQUI", GenerationRootKind::DeliveryUnit),
        root(40, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let settled = set(&[10, 21, 30, 40]);
    let direct = set(&[10, 21, 30, 40]);
    let candidates = vec![
        // EQUI 10：名下只有一个只跳戳的 BOX —— 合格。
        no_model(11, &[10, 1]),
        // BRAN 21：只戳的 ELBO 之外还有一个 Other（ELBO 22 的 DIAM）—— 不合格，点名它。
        no_model(22, &[21, 20, 1]),
        other(22, &[21, 20, 1], &[]),
        // EQUI 30：只戳的 SUBE —— 合格；ZONE 2 自己 `Other`（成员表变了）在根之上，不算。
        no_model(31, &[30, 2]),
        other(2, &[], &[]),
        // EQUI 40：只戳的 SUBE 之外还删了 BOX 41（只在 S 端链上）—— 靠 chain_s 归因，不合格。
        no_model(42, &[40, 2]),
        other(41, &[], &[40, 2]),
    ];

    let out = classify_no_model_only_roots(
        &regen,
        &settled,
        &direct,
        &BTreeSet::new(),
        None,
        None,
        &candidates,
    );
    assert_eq!(out.roots, set(&[10, 30]), "{:?}", out.rejected);
    let rejected = out.rejected.into_iter().collect::<BTreeMap<_, _>>();
    assert!(
        rejected[&r(21)].contains("24384/22"),
        "{}",
        rejected[&r(21)]
    );
    assert!(rejected[&r(21)].contains("DIAM"), "{}", rejected[&r(21)]);
    assert!(
        rejected[&r(40)].contains("24384/41"),
        "{}",
        rejected[&r(40)]
    );

    // 条件 3：级联目标集里的根不合格，哪怕它名下的候选全是 no_model。
    let out = classify_no_model_only_roots(
        &regen,
        &settled,
        &direct,
        &set(&[10]),
        None,
        None,
        &candidates,
    );
    assert_eq!(out.roots, set(&[30]));
    assert!(
        out.rejected
            .iter()
            .any(|(root, reason)| *root == r(10) && reason.contains("cascade expansion")),
        "{:?}",
        out.rejected
    );

    // 条件 2 / 3：没安定的根、闭包没直接命中的根都不合格。
    let out = classify_no_model_only_roots(
        &regen,
        &set(&[10]),
        &set(&[30]),
        &BTreeSet::new(),
        None,
        None,
        &candidates,
    );
    assert!(out.roots.is_empty(), "{:?}", out.roots);
    let rejected = out.rejected.into_iter().collect::<BTreeMap<_, _>>();
    assert!(
        rejected[&r(10)].contains("not directly hit"),
        "{}",
        rejected[&r(10)]
    );
    assert!(
        rejected[&r(30)].contains("not a settled"),
        "{}",
        rejected[&r(30)]
    );

    // 条件 4：一个候选都归不到的根（被恢复 / 目录名单选进来的）不合格。
    let out = classify_no_model_only_roots(
        &regen,
        &settled,
        &direct,
        &BTreeSet::new(),
        None,
        None,
        &[no_model(11, &[10, 1])],
    );
    assert_eq!(out.roots, set(&[10]));
    assert!(
        out.rejected
            .iter()
            .any(|(root, reason)| *root == r(30) && reason.contains("no candidate")),
        "{:?}",
        out.rejected
    );

    // 条件 1：退化窗一根都不合格。
    let out = classify_no_model_only_roots(
        &regen,
        &settled,
        &direct,
        &BTreeSet::new(),
        Some("unresolved=1"),
        None,
        &candidates,
    );
    assert!(out.roots.is_empty());
    assert!(
        out.rejected
            .iter()
            .all(|(_, reason)| reason.contains("degraded"))
    );

    // 前置（用户 0917 拍板）：三条级联有一条关着，整窗一根都不点名，原因点名关着的那条。
    let out = classify_no_model_only_roots(
        &regen,
        &settled,
        &direct,
        &BTreeSet::new(),
        None,
        Some("model_cable_endpoint_cascade"),
        &candidates,
    );
    assert!(out.roots.is_empty(), "{:?}", out.roots);
    assert_eq!(out.rejected.len(), regen.len());
    assert!(
        out.rejected.iter().all(|(_, reason)| {
            reason.contains("cascade(s) off: model_cable_endpoint_cascade")
        }),
        "{:?}",
        out.rejected
    );

    // 只动了摆放的锚点（RolledUp）也不是 no_model：刚体开关关着时它记成 Other，开着时是 Anchor，两种都挡。
    let anchor = candidate(
        11,
        CandidateKind::Anchor {
            delta: glam::DMat4::IDENTITY,
            rigid: Ok(()),
        },
        &[10, 1],
        &[],
    );
    let out = classify_no_model_only_roots(
        &regen[..1],
        &settled,
        &direct,
        &BTreeSet::new(),
        None,
        None,
        &[anchor],
    );
    assert!(out.roots.is_empty());
    assert!(
        out.rejected[0].1.contains("placement-only"),
        "{}",
        out.rejected[0].1
    );
}


/// 源码钉：D10 的前置「级联关着 ⇒ 不分桶」（用户 2026-09-17 拍板）写在三处，缺一处就红——
/// `no_model_only_cascades_off` 看齐三条级联的 `enabled`；`no_model_only` 把它喂给分桶；`collect` 收候选表
/// 时也按三个开关同开才为单元级收（关着连表都不收，与今天逐位相同）。
#[test]
fn d10_refuses_to_classify_unless_all_three_cascades_are_on() {
    // 本文件是 CRLF：先归一成 LF 再按缩进找函数尾。
    let source = include_str!("../../window_root_plan.rs").replace("\r\n", "\n");
    let body = |start: &str| {
        let rest = source.split_once(start).expect(start).1;
        &rest[..rest.find("\n    }\n").expect("fn end")]
    };
    let off = body("fn no_model_only_cascades_off(&self)");
    for field in [
        "self.structural_connection.enabled",
        "self.cable_endpoint.enabled",
        "self.design_reference.enabled",
    ] {
        assert!(off.contains(field), "级联 {field} 没被 D10 的前置看齐");
    }
    let classify = body("pub(crate) fn no_model_only(");
    assert!(
        classify.contains("self.no_model_only_cascades_off().as_deref()"),
        "分桶必须吃级联开关态"
    );
    let collect = body("pub fn collect(");
    for switch in [
        "crate::options::model_structural_connection_cascade()",
        "crate::options::model_cable_endpoint_cascade()",
        "crate::options::model_design_reference_cascade()",
    ] {
        assert!(
            collect.contains(switch),
            "候选表为单元级收集时必须要求 {switch}"
        );
    }
}


/// GitHub #68：顶层成员的上溯停在 WORL 之下；WORL 自己 / 没属主的元素返回自己。
#[test]
fn top_level_member_stops_right_below_the_worl() {
    let worl = RefNo::new(1, 1);
    let site = RefNo::new(1, 10);
    let zone = RefNo::new(1, 20);
    let equi = RefNo::new(1, 30);
    let owners: BTreeMap<(u32, u32), RefNo> = BTreeMap::from([
        ((1, 10), worl),
        ((1, 20), site),
        ((1, 30), zone),
        ((1, 1), worl),
    ]);
    let worls: BTreeSet<(u32, u32)> = BTreeSet::from([(1, 1)]);
    assert_eq!(top_level_member(&owners, &worls, equi), site);
    assert_eq!(top_level_member(&owners, &worls, zone), site);
    assert_eq!(top_level_member(&owners, &worls, site), site);
    assert_eq!(top_level_member(&owners, &worls, worl), worl);
    assert_eq!(
        top_level_member(&owners, &worls, RefNo::new(1, 99)),
        RefNo::new(1, 99),
        "不在表里的元素停在自己"
    );
}


/// 漏根修复：顶层根 X 的属主 O 悬空（不在索引里）时，X 自己就是根集里的顶层根
/// （见 `scan_index` 的根集定义），`top_level_member` 必须停在 X，不能走到 O。
/// 否则 S 端分组键是 O、T 端按 X 找组，X 子树的根在 O 不存在于 T 端时会被静默丢掉。
#[test]
fn top_level_member_stops_when_owner_is_not_indexed() {
    let dangling = RefNo::new(9, 9);
    let top = RefNo::new(1, 10);
    let child = RefNo::new(1, 20);
    let owners: BTreeMap<(u32, u32), RefNo> =
        BTreeMap::from([((1, 10), dangling), ((1, 20), top)]);
    let worls: BTreeSet<(u32, u32)> = BTreeSet::new();
    assert_eq!(top_level_member(&owners, &worls, top), top, "属主悬空的根停在自己");
    assert_eq!(top_level_member(&owners, &worls, child), top, "子孙归到悬空属主下面那一级");
}


/// GitHub #68：根集缓存只认同一文件 + 同一会话 + 同一口径 + 同一索引形状；差一样就是未命中。
#[test]
fn root_set_cache_needs_the_same_session_scope_and_index_shape() {
    let file = Path::new("issue68-root-set-cache-test");
    let dbnum = 68_000_001;
    let index = SourceIndex {
        db_type: "DESI".to_string(),
        dbnum,
        roots: vec![RefNo::new(1, 1)],
        owners: Arc::new(BTreeMap::from([((1, 10), RefNo::new(1, 1))])),
        locations: Arc::new(BTreeMap::new()),
        noun_hashes: Arc::new(HashMap::new()),
    };
    let unit_types = vec!["EQUI".to_string()];
    let roots = Arc::new(vec![root(10, "EQUI", GenerationRootKind::DeliveryUnit)]);
    remember_root_set(dbnum, file, 7, &unit_types, &index, roots.clone());
    assert!(
        cached_root_set(dbnum, file, 7, &unit_types, &index).is_some_and(|hit| hit == roots),
        "同文件同会话同口径同形状必命中"
    );
    assert!(cached_root_set(dbnum, file, 8, &unit_types, &index).is_none());
    assert!(cached_root_set(dbnum, file, 7, &["BRAN".to_string()], &index).is_none());
    let wider = SourceIndex {
        db_type: "DESI".to_string(),
        dbnum,
        roots: vec![RefNo::new(1, 1)],
        owners: Arc::new(BTreeMap::from([
            ((1, 10), RefNo::new(1, 1)),
            ((1, 11), RefNo::new(1, 1)),
        ])),
        locations: Arc::new(BTreeMap::new()),
        noun_hashes: Arc::new(HashMap::new()),
    };
    assert!(cached_root_set(dbnum, file, 7, &unit_types, &wider).is_none());
    let other_worl = SourceIndex {
        db_type: "DESI".to_string(),
        dbnum,
        roots: vec![RefNo::new(1, 2)],
        owners: index.owners.clone(),
        locations: index.locations.clone(),
        noun_hashes: index.noun_hashes.clone(),
    };
    assert!(cached_root_set(dbnum, file, 7, &unit_types, &other_worl).is_none());
    assert!(cached_root_set(dbnum + 1, file, 7, &unit_types, &index).is_none());
}


/// ADR-066 D1 规则 5 回归：一根既被闭包直接命中（如所在 ZONE 挪位或自身纯位姿变动）、又是某条级联
/// （C2 / C8 / P4）的目标根时，`impact.touched.difference(&direct)` 会把它漏掉；`WindowRootSources::rigid_motion`
/// 必须把 [`WindowRootSources::cascaded_roots`] 并进 `expanded`，把这根挡在 `transform` 之外留在 `regen`。
#[test]
fn rigid_motion_excludes_cascaded_roots_even_when_also_directly_touched() {
    let roots_s = vec![persisted(10, "EQUI"), persisted(20, "EQUI")];
    let roots_t = vec![
        root(10, "EQUI", GenerationRootKind::DeliveryUnit),
        root(20, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let settled: BTreeSet<RefnoEnum> = [r(10), r(20)].into_iter().collect();
    let make_sources = || WindowRootSources {
        base_sesno: 1,
        target_sesno: 2,
        roots_s: roots_s.clone(),
        roots_t: roots_t.clone(),
        plan: UpdatePlan {
            regenerate: BTreeSet::new(),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            ledger: ChangeLedger::new(),
            full_rebuild: None,
            foreign_targets: Vec::new(),
            touched_cable_anchors: Vec::new(),
            report: Default::default(),
        },
        closure: AffectedClosure {
            refnos: BTreeSet::from([(24384, 1), (24384, 10), (24384, 20)]),
            unreadable: Vec::new(),
        },
        index_keys: 100,
        xgeometry_observed: 0,
        xgeometry_unreadable: 0,
        nested_roots: 0,
        duplicate_coverage_elements: 0,
        structural_connection: Default::default(),
        cable_endpoint: Default::default(),
        design_reference: Default::default(),
        changes: Default::default(),
        timings: Default::default(),
        rigid: RigidMotionSources {
            enabled: true,
            candidates: vec![WindowCandidate {
                refno: r(1),
                kind: CandidateKind::Anchor {
                    delta: glam::DMat4::from_translation(glam::DVec3::new(10.0, 0.0, 0.0)),
                    rigid: Ok(()),
                },
                chain_t: Vec::new(),
                chain_s: Vec::new(),
            }],
            root_ancestors_t: BTreeMap::from([(r(10), vec![r(1)]), (r(20), vec![r(1)])]),
            notes: Vec::new(),
        },
        removed_units: Vec::new(),
    };
    // 刚体前移要 P4 开着（`rigid_motion_cascade_off`）。这里只看级联的**目标集**，所以 P4 一律开着、目标集默认空。
    let make_sources = || {
        let mut sources = make_sources();
        sources.design_reference.enabled = true;
        sources
    };

    // 基线：没有级联命中时，ZONE 1 名下直接命中的两个根 10、20 都走刚体前移。
    let baseline = make_sources();
    let impact = baseline.impact(&roots_s);
    let out = baseline.rigid_motion(&roots_s, &settled, &impact);
    assert_eq!(
        out.transform.keys().copied().collect::<Vec<_>>(),
        vec![r(10), r(20)]
    );
    assert!(out.rejected.is_empty());

    // C2 / C8 / P4 任一条开启且把 r(10) 列为级联目标根时，哪怕 r(10) 已经在 directly_touched 里
    // （`impact.touched.difference(&direct)` 为空），也必须被挡在 transform 之外。
    for label in ["C2", "C8", "P4"] {
        let mut sources = make_sources();
        match label {
            "C2" => {
                sources.structural_connection.enabled = true;
                sources.structural_connection.far_end_roots.insert(r(10));
            }
            "C8" => {
                sources.cable_endpoint.enabled = true;
                sources.cable_endpoint.referrer_roots.insert(r(10));
            }
            "P4" => {
                sources.design_reference.enabled = true;
                sources.design_reference.referrer_roots.insert(r(10));
            }
            _ => unreachable!(),
        }
        let impact = sources.impact(&roots_s);
        assert_eq!(
            impact
                .touched
                .difference(&sources.directly_touched(&roots_s))
                .count(),
            0,
            "{label}: r(10) 同时在 direct 与 cascaded_roots 里，集合差为空"
        );
        let out = sources.rigid_motion(&roots_s, &settled, &impact);
        assert_eq!(
            out.transform.keys().copied().collect::<Vec<_>>(),
            vec![r(20)],
            "{label}: 被级联命中的 r(10) 必须留在 regen，未被级联命中的 r(20) 照常走 transform"
        );
        assert!(
            out.rejected.iter().any(|(root, reason)| {
                *root == r(10) && reason.contains("cascade expansion (C2 / C8 / P4)")
            }),
            "{label}: {:?}",
            out.rejected
        );
    }

    // P4 关着：整窗不分桶，被波及的两根都带着 P4 的原因留在 regen（同根靠引用定位的元素只被盖戳，挡不回去）。
    let mut p4_off = make_sources();
    p4_off.design_reference.enabled = false;
    let impact = p4_off.impact(&roots_s);
    let out = p4_off.rigid_motion(&roots_s, &settled, &impact);
    assert!(out.transform.is_empty(), "{:?}", out.transform);
    assert_eq!(
        out.rejected
            .iter()
            .map(|(root, _)| *root)
            .collect::<Vec<_>>(),
        vec![r(10), r(20)]
    );
    assert!(
        out.rejected
            .iter()
            .all(|(_, reason)| reason.contains("model_design_reference_cascade")),
        "{:?}",
        out.rejected
    );
}


/// GitHub #144：单元级发布要避开的根 = `plan.regen` 里三条级联（C2 / C8 / P4）的目标，按 `regen` 的顺序；
/// 只认开着的级联。名单是 `regen` 的子集加提示，不是另一个去向。
#[test]
fn unit_publish_cascade_targets_are_the_regen_roots_some_open_cascade_points_at() {
    let roots_s = vec![
        persisted(10, "FRMW"),
        persisted(20, "FRMW"),
        persisted(30, "FRMW"),
    ];
    let roots_t = vec![
        root(10, "FRMW", GenerationRootKind::Normal),
        root(20, "FRMW", GenerationRootKind::Normal),
        root(30, "FRMW", GenerationRootKind::Normal),
    ];
    // 闭包直接命中 10 与 20；30 没被碰到。
    let make_sources = || WindowRootSources {
        base_sesno: 1,
        target_sesno: 2,
        roots_s: roots_s.clone(),
        roots_t: roots_t.clone(),
        plan: UpdatePlan {
            regenerate: BTreeSet::new(),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            ledger: ChangeLedger::new(),
            full_rebuild: None,
            foreign_targets: Vec::new(),
            touched_cable_anchors: Vec::new(),
            report: Default::default(),
        },
        closure: AffectedClosure {
            refnos: BTreeSet::from([(24384, 10), (24384, 20)]),
            unreadable: Vec::new(),
        },
        index_keys: 100,
        xgeometry_observed: 0,
        xgeometry_unreadable: 0,
        nested_roots: 0,
        duplicate_coverage_elements: 0,
        structural_connection: Default::default(),
        cable_endpoint: Default::default(),
        design_reference: Default::default(),
        changes: Default::default(),
        timings: Default::default(),
        rigid: Default::default(),
        removed_units: Vec::new(),
    };
    let targets_of = |sources: &WindowRootSources| {
        let impact = sources.impact(&roots_s);
        let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
        sources.unit_publish_cascade_targets(&plan)
    };

    // 没有级联命中：名单空。
    assert!(targets_of(&make_sources()).is_empty());

    // 三条级联各点一根已在 regen 里的：都点名，按 regen 的顺序。
    for label in ["C2", "C8", "P4"] {
        let mut sources = make_sources();
        match label {
            "C2" => {
                sources.structural_connection.enabled = true;
                sources.structural_connection.far_end_roots.insert(r(20));
            }
            "C8" => {
                sources.cable_endpoint.enabled = true;
                sources.cable_endpoint.referrer_roots.insert(r(20));
            }
            "P4" => {
                sources.design_reference.enabled = true;
                sources.design_reference.referrer_roots.insert(r(20));
            }
            _ => unreachable!(),
        }
        assert_eq!(
            targets_of(&sources),
            vec![r(20).to_pdms_str()],
            "{label}: 根 20 既被直接命中、又是级联目标"
        );
    }

    // 级联把没被直接命中的 30 拉进 regen：它也是目标，照样点名（子计划为空时执行体本来就回退整根，
    // 点不点名结果一样；点名让「级联目标根一律整根重算」这句话不带例外）。
    let mut sources = make_sources();
    sources.structural_connection.enabled = true;
    sources.structural_connection.far_end_roots.insert(r(30));
    sources.design_reference.enabled = true;
    sources.design_reference.referrer_roots.insert(r(10));
    assert_eq!(
        targets_of(&sources),
        vec![r(10).to_pdms_str(), r(30).to_pdms_str()],
        "按 regen（= roots_T）的顺序"
    );

    // 关着的级联不算：目标集里即使有东西也不点名（生产上关着的级联目标集本来就是空的）。
    let mut sources = make_sources();
    sources.structural_connection.enabled = false;
    sources.structural_connection.far_end_roots.insert(r(20));
    assert!(
        targets_of(&sources).is_empty(),
        "C2 关着：只有它认得的依赖不在名单里，这条规则罩不住"
    );
}


/// 跨库交接的输入里有 P4 带条件那一类的跨库引用者（GitHub #143）：被支撑的管件换了规格，别的设计库里经 `COMPRE`
/// 指着它的支撑件随计划点名，与 C2 的跨库对端、C8 的跨库引用者走同一份名单；规划器只放进计划、不排工。
#[test]
fn cross_db_cascade_elements_carry_the_supports_a_changed_component_hands_off() {
    let make_sources = || WindowRootSources {
        base_sesno: 1,
        target_sesno: 2,
        roots_s: Vec::new(),
        roots_t: Vec::new(),
        plan: UpdatePlan {
            regenerate: BTreeSet::new(),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            ledger: ChangeLedger::new(),
            full_rebuild: None,
            foreign_targets: Vec::new(),
            touched_cable_anchors: Vec::new(),
            report: Default::default(),
        },
        closure: AffectedClosure {
            refnos: BTreeSet::new(),
            unreadable: Vec::new(),
        },
        index_keys: 0,
        xgeometry_observed: 0,
        xgeometry_unreadable: 0,
        nested_roots: 0,
        duplicate_coverage_elements: 0,
        structural_connection: Default::default(),
        cable_endpoint: Default::default(),
        design_reference: Default::default(),
        changes: Default::default(),
        timings: Default::default(),
        rigid: Default::default(),
        removed_units: Vec::new(),
    };
    assert_eq!(make_sources().cross_db_cascade_elements().count(), 0);

    // 24385 是库 8001 的 word0；本窗的库是 8000（24384）。
    let support = e3d_io::RefNo::new(24385, 7);
    let mut sources = make_sources();
    sources.design_reference.enabled = true;
    sources.design_reference.handoff_referrers = vec![support];
    assert_eq!(
        crate::data_interface::cross_db_handoff::elements_by_dbnum(
            sources.cross_db_cascade_elements()
        ),
        BTreeMap::from([(8001, vec![support.to_string()])])
    );

    let foreign_beam = e3d_io::RefNo::new(24385, 99);
    sources.plan.foreign_targets.push(e3d_model::ForeignTarget {
        source: e3d_io::RefNo::new(24384, 12),
        target: foreign_beam,
        kind: e3d_model::ForeignTargetKind::JointBeam,
    });
    assert_eq!(
        crate::data_interface::cross_db_handoff::elements_by_dbnum(
            sources.cross_db_cascade_elements()
        ),
        BTreeMap::from([(
            8001,
            vec![support.to_string(), foreign_beam.to_string()]
        )])
    );

    let planner = include_str!("../../window_root_plan.rs").replace("\r\n", "\n");
    let planner = planner
        .split_once("\n#[cfg(test)]\nmod tests")
        .expect("planner production half")
        .0;
    assert!(
        planner.contains(
            "out.cross_db_elements = crate::data_interface::cross_db_handoff::elements_by_dbnum(\n        sources.cross_db_cascade_elements(),\n    );"
        ),
        "规划器把三条级联的跨库元素原样放进计划"
    );
    for producer in [
        ".far_end_cross_db",
        ".chain(self.cable_endpoint.foreign_referrer_elements())",
        ".chain(self.design_reference.handoff_referrer_elements())",
    ] {
        assert!(planner.contains(producer), "{producer}");
    }
}


/// ADR-080 实施约束 9 的守卫：`model_unit_level_publish` 关着时行为必须**逐位**等于今天——计划上没有基线、
/// 没有一个单元带 `unit_publish` 提示、单元级执行体一次都不被叫到。整条链只有规划器一处读开关，往下全靠
/// 「基线 `None` ⇒ 提示 `None` ⇒ 分桶为空 ⇒ 执行体不叫」传下去，所以钉四处，缺一处就红：
/// ① 规划器（本文件）：`unit_publish_base_sesno` 只从 `model_unit_level_publish() ∧ 没退化` 得出，D10 名单
///    只在基线在时算，两格原样搬进 `ModelUpdatePlan`，文件里再没有第二处给它们赋值；`collect` 为单元级收候选表
///    也要开关开。
/// ② 提示（`manual_update.rs`）：生产代码里 `UnitPublishHint` 只在 `collect_unit_tasks` 里、且只在
///    `unit_publish_base_sesno.map(…)` 之下构造；合并工作单只搬已有的提示。行为也核一遍：基线 `None` 时
///    D10 名单上的根也不带提示，基线 `Some` 时才带（免得这条守卫空转）。
/// ③ 分流（`batch_worker.rs`）：`run_unit_worklist` 按 `unit_publish.is_some()` 分桶，桶空不叫
///    `run_unit_publish_units`；`republish_roots_by_unit_delta_from_window` 的生产调用点只有它里面那一处。
#[test]
fn switching_unit_level_publish_off_leaves_no_hint_and_never_reaches_the_executor() {
    // 三个文件行尾不一（本文件 CRLF），先归一；只看 `#[cfg(test)]` 之前的生产半边。
    let planner = include_str!("../../window_root_plan.rs").replace("\r\n", "\n");
    let planner = planner
        .split_once("\n#[cfg(test)]\nmod tests")
        .expect("planner production half")
        .0;
    let hints = concat!(
        include_str!("../../manual_update/rollup.rs"),
        "\n",
        include_str!("../../manual_update/types.rs"),
        "\n",
        include_str!("../../manual_update.rs"),
    )
    .replace("\r\n", "\n");
    let hints = hints
        .split_once("\n#[cfg(test)]\nmod ")
        .expect("manual_update production half")
        .0;
    let worker = concat!(
        include_str!("../../batch_worker/task_context.rs"),
        "\n",
        include_str!("../../batch_worker/failure_ledger.rs"),
        "\n",
        include_str!("../../batch_worker/runner.rs"),
        "\n",
        include_str!("../../batch_worker.rs"),
    )
    .replace("\r\n", "\n");
    let worker = worker
        .split_once("\n#[cfg(test)]\n")
        .expect("batch_worker production half")
        .0;
    // 顶层 fn 的正文：从签名起到第一个列 0 的 `}`。
    let top_level_fn = |source: &str, start: &str| -> String {
        let rest = source.split_once(start).expect(start).1;
        rest[..rest.find("\n}\n").expect("fn end")].to_owned()
    };

    // ① 规划器：基线与 D10 名单都只从开关得出，且只赋值一次。
    let build = top_level_fn(
        planner,
        "pub(crate) async fn build_model_update_plan_from_window(",
    );
    assert!(
        build.contains(
            "let unit_publish_base_sesno = (crate::options::model_unit_level_publish()\n        \
             && plan.degraded.is_none())\n    .then_some(base_sesno);"
        ),
        "基线只在开关开着且本窗没退化时带上"
    );
    assert!(
        build.contains(
            "let unit_publish_no_model_only_roots = if unit_publish_base_sesno.is_some() {"
        ),
        "D10 名单只在基线在时算"
    );
    assert!(
        build.contains("out.unit_publish_base_sesno = unit_publish_base_sesno;")
            && build.contains(
                "out.unit_publish_no_model_only_roots = unit_publish_no_model_only_roots;"
            ),
        "两格原样搬进计划"
    );
    assert_eq!(
        planner.matches("unit_publish_base_sesno =").count(),
        2,
        "本文件生产代码里给基线赋值的只有 `let` 与搬进计划那两处"
    );
    assert_eq!(
        planner
            .matches(".unit_publish_no_model_only_roots =")
            .count(),
        1,
        "D10 名单只在搬进计划时赋一次"
    );
    let collect = {
        let rest = planner
            .split_once("    pub fn collect(")
            .expect("collect")
            .1;
        &rest[..rest.find("\n    }\n").expect("collect end")]
    };
    assert!(
        collect.contains("let unit_level_enabled = crate::options::model_unit_level_publish()"),
        "为单元级收候选表也要开关开着"
    );

    // ② 提示：生产代码里只有 `collect_unit_tasks` 在基线之下造 `UnitPublishHint`。
    assert_eq!(
        hints.matches("UnitPublishHint {").count()
            - hints.matches("pub struct UnitPublishHint {").count(),
        1,
        "生产代码里构造 UnitPublishHint 的只许有 collect_unit_tasks 一处（另一处是它的定义）"
    );
    assert!(
        hints.contains(
            "unit_publish: unit_publish_base_sesno.map(|source_start_sesno| UnitPublishHint {"
        ),
        "那一处必须挂在基线的 map 之下"
    );
    assert!(
        hints.contains("existing.unit_publish = task.unit_publish;"),
        "合并工作单只搬已有的提示，不另造"
    );
    let unit = DeliveryUnitSummary {
        root_refno: r(6).to_pdms_str(),
        noun: "BRAN".into(),
        will_generate: true,
        ..Default::default()
    };
    let named = vec![unit.root_refno.clone()];
    let off = crate::data_interface::manual_update::collect_unit_tasks(
        std::slice::from_ref(&unit),
        &[],
        7997,
        42,
        None,
        &named,
        &[],
    );
    assert_eq!(off.len(), 1);
    assert!(
        off[0].unit_publish.is_none(),
        "基线 None：D10 名单上的根也不带提示"
    );
    let on = crate::data_interface::manual_update::collect_unit_tasks(
        std::slice::from_ref(&unit),
        &[],
        7997,
        42,
        Some(41),
        &named,
        &[],
    );
    assert!(
        matches!(
            on[0].unit_publish,
            Some(crate::data_interface::manual_update::UnitPublishHint {
                source_start_sesno: 41,
                no_model_only: true,
            })
        ),
        "基线 Some 才带提示——这条守卫不是空转"
    );
    // GitHub #144：级联目标根的名单同样只在基线在时算、只赋值一次、原样搬进计划；提示那一处在基线的
    // map 之下、先按名单把这根的基线摘掉。行为也核一遍：名单上的根基线在也不带提示。
    assert!(
        build.contains(
            "let unit_publish_cascade_target_roots = if unit_publish_base_sesno.is_some() {"
        ) && build.contains("sources.unit_publish_cascade_targets(&plan)"),
        "级联目标根的名单只在基线在时、从三条级联的目标集算"
    );
    assert!(
        build.contains(
            "out.unit_publish_cascade_target_roots = unit_publish_cascade_target_roots;"
        ),
        "名单原样搬进计划"
    );
    assert_eq!(
        planner
            .matches(".unit_publish_cascade_target_roots =")
            .count(),
        1,
        "级联目标根的名单只在搬进计划时赋一次"
    );
    // 按去掉空白的文本钉（这一句怎么折行由 rustfmt 定）：先把名单上的根的基线摘掉，再到那一处构造提示。
    let squeezed: String = hints.split_whitespace().collect();
    let withhold = squeezed
        .find("unit_publish_base_sesno.filter(|_|")
        .expect("级联目标根按「没有基线」算");
    assert!(
        squeezed.contains("!cascade_target_roots.iter().any(|root|root==&unit.root_refno)"),
        "摘基线看的是计划带来的级联目标根名单"
    );
    let construct = squeezed
        .find("unit_publish:unit_publish_base_sesno.map(|source_start_sesno|UnitPublishHint{")
        .expect("构造提示的那一处");
    assert!(withhold < construct, "摘基线在构造提示之前");
    let withheld = crate::data_interface::manual_update::collect_unit_tasks(
        std::slice::from_ref(&unit),
        &[],
        7997,
        42,
        Some(41),
        &[],
        &named,
    );
    assert!(
        withheld[0].unit_publish.is_none(),
        "级联目标名单上的根，基线在也不带提示"
    );

    // ③ 分流：按提示分桶，桶空不叫执行体；执行体的生产调用点只有一处。
    let worklist = top_level_fn(worker, "async fn run_unit_worklist(");
    let partition = worklist
        .find(".partition(|task| task.unit_publish.is_some());")
        .expect("按 unit_publish 提示分桶");
    let guard = worklist
        .find("if !unit_tasks.is_empty() {")
        .expect("桶空不进单元路");
    let call = worklist
        .find("run_unit_publish_units(")
        .expect("单元路分流");
    assert!(
        partition < guard && guard < call,
        "分桶 → 判空 → 才叫 run_unit_publish_units，顺序不能乱"
    );
    assert_eq!(
        worker.matches("run_unit_publish_units(").count(),
        2,
        "run_unit_publish_units 只有定义与 run_unit_worklist 里那一次调用"
    );
    assert_eq!(
        worker
            .matches("republish_roots_by_unit_delta_from_window(")
            .count(),
        1,
        "单元级执行体的生产调用点只有 run_unit_publish_units 里那一处"
    );
    let stage = top_level_fn(worker, "async fn run_unit_publish_units(");
    assert!(
        stage.contains("republish_roots_by_unit_delta_from_window("),
        "那一处就在 run_unit_publish_units 里"
    );
}


/// 探针（手动）：钉一窗、开着 `model_transform_cheap_path` 跑一遍**生产同款**选根 + 刚体分桶
/// （`WindowRootSources::collect` → `impact` → `plan_window_roots` → `rigid_motion`），把候选表按类
/// （合格锚点 / 被排除锚点 / `no_model` / `Other`，`Other` 里单列「只 `CACHID`」）与每个被波及根的判决
/// （transform 的锚点 / rejected 的原因）打出来。量的是 ADR-066 D1 规则 2（2026-09-17 修订）之后还剩什么挡路
/// ——计划 §8 Q6「先不动、先量」的那一量：真实编辑里子树被盖 `CACHID` 戳的元素挡不挡这根。
///
/// 只读文件、不碰库、不下断言（结论是语料的性质）。`AIOS_PROJAMS_GEOMETRY_FILE`（默认 ams8000_0001）+
/// `AIOS_TRANSFORM_WINDOW=base:target`（必填）；开关用 `AIOS_MODEL_TRANSFORM_CHEAP_PATH=1` 压过配置，
/// 没开时候选表为空、这里只报一句。`settled` 按「S 时刻每个根都已发布」取 `roots_S` 全集（探针没有进程内账本）。
#[test]
#[ignore = "manual live: AIOS_TRANSFORM_WINDOW=base:target on a real DESI file; needs the E3D template directory"]
fn probe_transform_classification_for_window() {
    use std::path::PathBuf;

    use e3d_io::db_element::{DbFilePin, template_file_for};

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;

    let file = PathBuf::from(std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(
        |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into(),
    ));
    let (base_sesno, target_sesno): (u32, u32) = {
        let window = std::env::var("AIOS_TRANSFORM_WINDOW")
            .expect("AIOS_TRANSFORM_WINDOW=base:target is required");
        let (base, target) = window
            .split_once(':')
            .expect("AIOS_TRANSFORM_WINDOW=base:target");
        (base.parse().expect("base"), target.parse().expect("target"))
    };
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let open = |sesno: u32| -> Arc<DbSet> {
        let set = Arc::new(
            DbSet::with_attlib_file(schema.template_dir().join("attlib.dat")).expect("attlib"),
        );
        set.add_db(DbFilePin {
            file: file.clone(),
            template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .expect("pin DESI");
        set
    };
    let unit_types = resolve_delivery_unit_types(&[]);
    let (base, target) = (open(base_sesno), open(target_sesno));
    let sources = WindowRootSources::collect(
        &file,
        base_sesno,
        target_sesno,
        &base,
        &target,
        &unit_types,
        &[],
    )
    .expect("collect");
    let label = format!(
        "{} {base_sesno}→{target_sesno}",
        file.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("?")
    );
    println!(
        "{label}: switch model_transform_cheap_path={} | {}",
        sources.rigid.enabled,
        sources.plan.report.totals_line()
    );
    if !sources.rigid.enabled {
        println!("{label}: 开关关着，候选表为空——用 AIOS_MODEL_TRANSFORM_CHEAP_PATH=1 再跑");
        return;
    }

    // 候选表按类。`Other` 的字串是 `format!("{kind:?}: {detail}")` 拼的，「只 CACHID」= 唯一一条且是 CACHID 变了
    // ——Q6 落地（2026-09-17）后这一类该走 `no_model`（第三档 `CacheStamp`），单列出来是让回归一眼可见。
    let noun_of = |refno: RefnoEnum| -> String {
        target
            .element(refno_to_e3d(refno))
            .element_type()
            .or_else(|_| base.element(refno_to_e3d(refno)).element_type())
            .unwrap_or_else(|_| "?".into())
    };
    let mut by_class: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for candidate in &sources.rigid.candidates {
        let (class, detail) = match &candidate.kind {
            CandidateKind::Anchor { rigid: Ok(()), .. } => ("锚点·合格", String::new()),
            CandidateKind::Anchor {
                rigid: Err(reason), ..
            } => ("锚点·被排除", reason.clone()),
            CandidateKind::NoModel(detail) => ("no_model（不挡路）", detail.clone()),
            CandidateKind::Other(detail) if detail == "AttributesModified: CACHID 变了" => (
                "Other·只 CACHID（挡路——Q6 落地后不该再出现）",
                detail.clone(),
            ),
            CandidateKind::Other(detail) => ("Other（挡路）", detail.clone()),
        };
        by_class.entry(class).or_default().push(format!(
            "{} {} chain_t={} {}",
            candidate.refno.to_pdms_str(),
            noun_of(candidate.refno),
            candidate.chain_t.len(),
            detail
        ));
    }
    for (class, rows) in &by_class {
        println!("{label}: [{class}] {} 件", rows.len());
        for row in rows.iter().take(30) {
            println!("    {}", row.chars().take(200).collect::<String>());
        }
        if rows.len() > 30 {
            println!("    …（还有 {} 件）", rows.len() - 30);
        }
    }
    for note in &sources.rigid.notes {
        println!("{label}: note: {note}");
    }

    // 生产同款分桶。`settled` = roots_S 全集（探针假设 S 时刻全部已发布）。
    let roots_s = sources.roots_s.clone();
    let settled: BTreeSet<RefnoEnum> = roots_s.iter().map(|root| root.refno).collect();
    let impact = sources.impact(&roots_s);
    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
    let rigid = sources.rigid_motion(&roots_s, &settled, &impact);
    // 覆盖账（计划 D3 / S2）：账本被删单元里 `delete` / `regen` 两桶都没盖住的，生产会为它们出一条 warning。
    let coverage_gap =
        uncovered_removed_units(&sources.removed_units, &plan.delete, &plan.regen);
    println!(
        "{label}: roots_S={} roots_T={} touched={} regen={} delete={} advance={} lazy={} degraded={:?} | transform={} rejected={} | remove={} gap={}{}",
        roots_s.len(),
        sources.roots_t.len(),
        impact.touched.len(),
        plan.regen.len(),
        plan.delete.len(),
        plan.advance.len(),
        plan.lazy.len(),
        plan.degraded,
        rigid.transform.len(),
        rigid.rejected.len(),
        sources.plan.remove.len(),
        coverage_gap.len(),
        if coverage_gap.is_empty() {
            String::new()
        } else {
            format!(
                " {:?}",
                coverage_gap
                    .iter()
                    .map(RefnoEnum::to_pdms_str)
                    .collect::<Vec<_>>()
            )
        }
    );
    for (root, anchors) in &rigid.transform {
        println!(
            "{label}: transform {} {} anchors={:?}",
            root.to_pdms_str(),
            noun_of(*root),
            anchors
                .iter()
                .map(|anchor| anchor.refno.to_pdms_str())
                .collect::<Vec<_>>()
        );
    }
    for (root, reason) in &rigid.rejected {
        println!(
            "{label}: rejected {} {} — {}",
            root.to_pdms_str(),
            noun_of(*root),
            reason.chars().take(300).collect::<String>()
        );
    }
}


/// D1-a（开发计划 2026-09-15 S2 / ADR-066 D1 规则 3 补条）：P23 的 noun 自己挪位不算刚体锚点——
/// [`anchor_noun_exclusion`] 给 `Err`，原因带 `placement-derived`；三种形状（锚点即根 `HRPOST`、
/// 锚点在根之下 `DOOR` 在 `WALL` 下、锚点即根 `CTSUPP` 与旁边正常的 `EQUI` 锚点并列）经
/// `classify_transform_roots` 都把根送回 regen、原因原样进 `rejected`（回执 `transform_fallback_reason`
/// 读的就是它）；普通设备 / 容器 / 型材照旧 `Ok`，桥架件那条原有排除不受影响。
#[test]
fn a_placement_derived_anchor_never_qualifies_for_rigid_motion() {
    use crate::data_interface::rigid_motion::{
        CandidateKind, WindowCandidate, classify_transform_roots,
    };
    let refno = RefNo::new(24384, 7);
    for noun in ["HRPOST", "DOOR", "CTSUPP", "hrpost", " door "] {
        let reason = anchor_noun_exclusion(refno, noun).expect_err(noun);
        assert!(
            reason.contains("placement-derived") && reason.contains("P23"),
            "{noun}: {reason}"
        );
    }
    // 这些 noun 自己不触发排除（`PLOPEN` 的排除在属主那一级，见 S3 那条测试）。
    for noun in [
        "EQUI", "BOX", "ZONE", "SCTN", "PANE", "WALL", "HANDRA", "BRAN", "PLOPEN", "FIXING",
    ] {
        assert_eq!(anchor_noun_exclusion(refno, noun), Ok(()), "{noun}");
    }
    assert!(
        anchor_noun_exclusion(refno, "CTSTRA")
            .expect_err("CTSTRA")
            .contains("cable tray")
    );

    // 层级：ZONE 1 ─┬─ HRPOST 10（根，自己挪位）
    //               ├─ WALL 20（根）─── DOOR 21（挪位）
    //               ├─ CTSUPP 30（根，自己挪位）
    //               └─ EQUI 40（根，自己挪位：正常锚点）
    let anchor = |id: u32, noun: &str, chain_t: &[u32]| WindowCandidate {
        refno: r(id),
        kind: CandidateKind::Anchor {
            delta: glam::DMat4::from_translation(glam::DVec3::new(0.0, 0.0, 5.0)),
            rigid: anchor_noun_exclusion(RefNo::new(24384, id), noun),
        },
        chain_t: chain_t.iter().map(|n| r(*n)).collect(),
        chain_s: Vec::new(),
    };
    let roots = vec![
        root(10, "HRPOST", GenerationRootKind::DeliveryUnit),
        root(20, "WALL", GenerationRootKind::DeliveryUnit),
        root(30, "CTSUPP", GenerationRootKind::DeliveryUnit),
        root(40, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let root_ids = [10u32, 20, 30, 40];
    let root_ancestors: BTreeMap<RefnoEnum, Vec<RefnoEnum>> =
        root_ids.iter().map(|id| (r(*id), vec![r(1)])).collect();
    let all: BTreeSet<RefnoEnum> = root_ids.iter().map(|id| r(*id)).collect();
    let out = classify_transform_roots(
        &roots,
        &root_ancestors,
        &all,
        &all,
        &BTreeSet::new(),
        None,
        &[
            anchor(10, "HRPOST", &[1]),
            anchor(21, "DOOR", &[20, 1]),
            anchor(30, "CTSUPP", &[1]),
            anchor(40, "EQUI", &[1]),
        ],
        true,
    );
    assert_eq!(
        out.transform.keys().copied().collect::<Vec<_>>(),
        vec![r(40)],
        "只有普通设备的挪位走便宜路"
    );
    let rejected: BTreeMap<RefnoEnum, String> = out.rejected.iter().cloned().collect();
    assert_eq!(
        rejected.keys().copied().collect::<Vec<_>>(),
        vec![r(10), r(20), r(30)]
    );
    let shapes = [(10, 10, "HRPOST"), (20, 21, "DOOR"), (30, 30, "CTSUPP")];
    for (root_id, anchor_id, noun) in shapes {
        let reason = &rejected[&r(root_id)];
        assert!(
            reason.contains("placement-derived")
                && reason.contains(noun)
                && reason.contains(&r(anchor_id).to_pdms_str()),
            "root {root_id}: {reason}"
        );
    }

    // 开关关着时这条路整个不存在：没有 transform、也没有 rejected（关着不是拒绝）。
    let off = classify_transform_roots(
        &roots,
        &root_ancestors,
        &all,
        &all,
        &BTreeSet::new(),
        None,
        &[anchor(10, "HRPOST", &[1])],
        false,
    );
    assert!(off.transform.is_empty() && off.rejected.is_empty());
}


/// GitHub #330：Core3D `change/EVALAT`（`0x1022C679`）在进 `UPGRPH` 前强制 `cls=4` 的名词
/// （`POHE` / `POLYHE` / `FLRLAY` / `STRTWR` / `AIDGRO` / `AIDLIN` / `AIDARC` / `AIDCIR` / `AIDPOI` / `AIDTEX`）
/// 必须被 `anchor_noun_exclusion` 拒绝、不得走刚体便宜路；非 P23 正向对照 `HANDRA` 照旧放行。
#[test]
fn evalat_force_rebuild_nouns_never_qualify_for_rigid_motion_while_handra_passes() {
    use crate::data_interface::rigid_motion::{
        CandidateKind, WindowCandidate, classify_transform_roots,
    };
    let refno = RefNo::new(24384, 9);
    for noun in EVALAT_FORCE_REBUILD_NOUNS {
        let reason = anchor_noun_exclusion(refno, noun).expect_err(noun);
        assert!(
            reason.contains("EVALAT") && reason.contains("0x1022C679") && reason.contains(noun),
            "{noun}: {reason}"
        );
        let lower = format!(" {} ", noun.to_ascii_lowercase());
        assert!(anchor_noun_exclusion(refno, &lower).is_err(), "{lower}");
    }
    assert_eq!(anchor_noun_exclusion(refno, "HANDRA"), Ok(()));

    // 覆盖 #330 全部四类真机漏拦截形状（POHE@EQUI、POLYHE@EQUI、STRTWR@STRU、AIDGRO 自身）
    // 与 HANDRA 正向对照：前四类全部进 rejected -> regen，HANDRA 进 transform。
    let anchor = |id: u32, noun: &str, chain_t: &[u32]| WindowCandidate {
        refno: r(id),
        kind: CandidateKind::Anchor {
            delta: glam::DMat4::from_translation(glam::DVec3::new(500.0, 0.0, 0.0)),
            rigid: anchor_noun_exclusion(RefNo::new(24384, id), noun),
        },
        chain_t: chain_t.iter().map(|n| r(*n)).collect(),
        chain_s: Vec::new(),
    };
    let roots = vec![
        root(10, "EQUI", GenerationRootKind::DeliveryUnit),
        root(20, "EQUI", GenerationRootKind::DeliveryUnit),
        root(30, "STRU", GenerationRootKind::DeliveryUnit),
        root(31, "STRTWR", GenerationRootKind::DeliveryUnit),
        root(40, "AIDGRO", GenerationRootKind::DeliveryUnit),
        root(50, "HANDRA", GenerationRootKind::DeliveryUnit),
    ];
    let root_ancestors = BTreeMap::from([
        (r(10), vec![r(1)]),
        (r(20), vec![r(1)]),
        (r(30), vec![r(1)]),
        (r(31), vec![r(30), r(1)]),
        (r(40), vec![r(1)]),
        (r(50), vec![r(1)]),
    ]);
    let all: BTreeSet<RefnoEnum> = [10u32, 20, 30, 31, 40, 50].into_iter().map(r).collect();
    let out = classify_transform_roots(
        &roots,
        &root_ancestors,
        &all,
        &all,
        &BTreeSet::new(),
        None,
        &[
            anchor(11, "POHE", &[10, 1]),
            anchor(21, "POLYHE", &[20, 1]),
            anchor(31, "STRTWR", &[30, 1]),
            anchor(40, "AIDGRO", &[1]),
            anchor(50, "HANDRA", &[1]),
        ],
        true,
    );
    assert_eq!(
        out.transform.keys().copied().collect::<Vec<_>>(),
        vec![r(50)],
        "正向对照 HANDRA 必须保留在 transform 中，其余四类 #330 名词全部退回 regen"
    );
    let rejected: BTreeMap<RefnoEnum, String> = out.rejected.iter().cloned().collect();
    assert_eq!(
        rejected.keys().copied().collect::<Vec<_>>(),
        vec![r(10), r(20), r(30), r(31), r(40)]
    );
    for (root_id, expected_noun) in [
        (10, "POHE"),
        (20, "POLYHE"),
        (30, "STRTWR"),
        (31, "STRTWR"),
        (40, "AIDGRO"),
    ] {
        let reason = &rejected[&r(root_id)];
        assert!(
            reason.contains("0x1022C679") && reason.contains(expected_noun),
            "root {root_id}: {reason}"
        );
    }
}


/// D1-b（开发计划 2026-09-15 S3 / ADR-066 D1 规则 3 第五类）：被属主消费的几何挪位 = 属主重算——
/// NBOX 在 BOX 下（负体，noun 自己就判得出）、PLOPEN 在 PANE 下（非单元 + 属主消费成员，也命中规则 M）、
/// FIXING 在 SCTN 下（FIXING 今天**是**模型单元——2026-09-14 起走目录构件 GMRE 求值——所以只有规则 M 接得住它：
/// 型钢上的附件挪位 = 型钢重建，core 那一票是「重建」）。三形状经 `classify_transform_roots` 都把属主根送回
/// regen、原因原样进 `rejected`；同一批里 BOX 在 EQUI 下（单元在纯容器下）照旧走便宜路。
#[test]
fn a_consumed_member_anchor_regenerates_its_owner_unit() {
    use crate::data_interface::rigid_motion::{
        CandidateKind, WindowCandidate, classify_transform_roots,
    };
    // 先核 category 的口径，别按想象写：FIXING 是单元、TMPL 是图元容器、负体 / 开孔不是单元。
    assert!(e3d_model::category::is_model_unit("FIXING"));
    assert!(!e3d_model::category::is_model_unit("TMPL"));
    assert!(!e3d_model::category::is_model_unit("NBOX"));
    assert!(!e3d_model::category::is_model_unit("PLOPEN"));
    assert!(!e3d_model::category::is_model_unit("PAVE"));
    assert!(e3d_model::category::classify("PANE").consumes_members());
    assert!(e3d_model::category::classify("WALL").consumes_members());
    assert!(e3d_model::category::classify("BPANEL").consumes_members());
    assert!(!e3d_model::category::classify("EQUI").consumes_members());

    let refno = RefNo::new(24384, 7);
    // 族一：noun 自己就判得出的三类。
    for (noun, expect) in [
        ("NBOX", "negative geometry"),
        ("NCYL", "negative geometry"),
        ("NXTR", "negative geometry"),
        ("PAVE", "profile/path data"),
        ("PLOO", "profile/path data"),
        ("POINTR", "profile/path data"),
        ("SPINE", "profile/path data"),
        ("SBOX", "geometry-set member"),
    ] {
        let reason = anchor_noun_exclusion(refno, noun).expect_err(noun);
        assert!(reason.contains(expect), "{noun}: {reason}");
    }
    // 族二：非单元在消费型属主之下。
    for (noun, owner) in [
        ("PLOPEN", "PANE"),
        ("WLOPEN", "WALL"),
        ("BPOPEN", "BPANEL"),
        ("CMPF", "BOX"),
        ("TMPL", "FIXING"),
        ("NO_SUCH_NOUN", "CYLI"),
    ] {
        let reason = anchor_owner_exclusion(refno, noun, r(1), owner).expect_err(noun);
        assert!(reason.contains("consumes its members"), "{noun}: {reason}");
    }
    // 单元在消费型属主下、非单元在纯容器下：都不由这一条排除。
    for (noun, owner) in [
        ("BOX", "TMPL"),
        ("NOZZ", "EQUI"),
        ("CTRAY", "CWAY"),
        ("FIXING", "SCTN"),
        ("SUBE", "EQUI"),
        ("ELCONN", "EQUI"),
        ("ZONE", "SITE"),
    ] {
        assert_eq!(
            anchor_owner_exclusion(refno, noun, r(1), owner),
            Ok(()),
            "{noun} under {owner}"
        );
    }
    // 族三：规则 M 的四个结构件只认严格祖先。
    for noun in ["PANE", "GENSEC", "SCTN", "BPANEL", "sctn"] {
        assert!(is_structural_member_rule_m(noun), "{noun}");
    }
    for noun in ["WALL", "STWALL", "FLOOR", "EQUI", "ZONE", "STRU", "FRMW"] {
        assert!(!is_structural_member_rule_m(noun), "{noun}");
    }
    let reason = anchor_lineage_exclusion(
        refno,
        "FIXING",
        &lineage(&[(30, "SCTN"), (3, "FRMW"), (1, "STRU")]),
    )
    .expect_err("FIXING under SCTN");
    assert!(
        reason.contains("structural member SCTN") && reason.contains("rule M"),
        "{reason}"
    );
    // PAVE 在 PLOO（gb 0）在 PANE 下：老的「gb==1 容器之下」接不住，现在由 noun 自己那条接住。
    let reason = anchor_lineage_exclusion(
        refno,
        "PAVE",
        &lineage(&[(20, "PLOO"), (2, "PANE"), (1, "ZONE")]),
    )
    .expect_err("PAVE under PLOO");
    assert!(reason.contains("profile/path data"), "{reason}");
    // 结构件自己挪位不受规则 M 影响。
    assert_eq!(
        anchor_lineage_exclusion(refno, "SCTN", &lineage(&[(3, "FRMW"), (1, "STRU")])),
        Ok(())
    );
    assert_eq!(
        anchor_lineage_exclusion(refno, "PANE", &lineage(&[(1, "ZONE")])),
        Ok(())
    );

    // 层级：ZONE 1 ─┬─ BOX 10（根）─── NBOX 11（挪位）
    //               ├─ PANE 20（根）─── PLOPEN 21（挪位）
    //               ├─ SCTN 30（根）─── FIXING 31（挪位）
    //               └─ EQUI 40（根）─── BOX 41（挪位：单元在纯容器下，正常锚点）
    let anchor = |id: u32, noun: &str, chain: &[(u32, &str)]| WindowCandidate {
        refno: r(id),
        kind: CandidateKind::Anchor {
            delta: glam::DMat4::from_translation(glam::DVec3::new(1.0, 0.0, 0.0)),
            rigid: anchor_lineage_exclusion(RefNo::new(24384, id), noun, &lineage(chain)),
        },
        chain_t: chain.iter().map(|(n, _)| r(*n)).collect(),
        chain_s: Vec::new(),
    };
    let roots = vec![
        root(10, "BOX", GenerationRootKind::DeliveryUnit),
        root(20, "PANE", GenerationRootKind::DeliveryUnit),
        root(30, "SCTN", GenerationRootKind::DeliveryUnit),
        root(40, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let root_ids = [10u32, 20, 30, 40];
    let root_ancestors: BTreeMap<RefnoEnum, Vec<RefnoEnum>> =
        root_ids.iter().map(|id| (r(*id), vec![r(1)])).collect();
    let all: BTreeSet<RefnoEnum> = root_ids.iter().map(|id| r(*id)).collect();
    let out = classify_transform_roots(
        &roots,
        &root_ancestors,
        &all,
        &all,
        &BTreeSet::new(),
        None,
        &[
            anchor(11, "NBOX", &[(10, "BOX"), (1, "ZONE")]),
            anchor(21, "PLOPEN", &[(20, "PANE"), (1, "ZONE")]),
            anchor(31, "FIXING", &[(30, "SCTN"), (1, "ZONE")]),
            anchor(41, "BOX", &[(40, "EQUI"), (1, "ZONE")]),
        ],
        true,
    );
    assert_eq!(
        out.transform.keys().copied().collect::<Vec<_>>(),
        vec![r(40)],
        "只有单元在纯容器下的挪位走便宜路"
    );
    let rejected: BTreeMap<RefnoEnum, String> = out.rejected.iter().cloned().collect();
    let shapes = [
        (10, 11, "negative geometry"),
        (20, 21, "consumes its members"),
        (30, 31, "structural member SCTN"),
    ];
    for (root_id, anchor_id, expect) in shapes {
        let reason = &rejected[&r(root_id)];
        assert!(
            reason.contains(expect) && reason.contains(&r(anchor_id).to_pdms_str()),
            "root {root_id}: {reason}"
        );
    }
}


/// 纯容器锚点不受 S3 两条影响（计划 S3 验收）：挪 ZONE，名下每个安定根都进 transform；SUBE 在 EQUI 下、
/// BOX 在 EQUI / SUBE 下、TMPL 在 ZONE 下同样放行。
#[test]
fn a_pure_container_anchor_still_qualifies() {
    use crate::data_interface::rigid_motion::{
        CandidateKind, WindowCandidate, classify_transform_roots,
    };
    let refno = RefNo::new(24384, 7);
    for (noun, chain) in [
        ("ZONE", vec![(2, "SITE")]),
        ("SITE", vec![]),
        ("STRU", vec![(1, "ZONE"), (2, "SITE")]),
        ("FRMW", vec![(3, "STRU"), (1, "ZONE")]),
        ("PIPE", vec![(1, "ZONE")]),
        ("EQUI", vec![(1, "ZONE")]),
        ("SUBE", vec![(40, "EQUI"), (1, "ZONE")]),
        ("BOX", vec![(40, "EQUI"), (1, "ZONE")]),
        ("CYLI", vec![(42, "SUBE"), (40, "EQUI"), (1, "ZONE")]),
        ("TMPL", vec![(1, "ZONE")]),
        ("NOZZ", vec![(40, "EQUI"), (1, "ZONE")]),
    ] {
        assert_eq!(
            anchor_lineage_exclusion(refno, noun, &lineage(&chain)),
            Ok(()),
            "{noun} under {chain:?}"
        );
    }

    // 层级：ZONE 1（挪位）─┬─ EQUI 10（根）─── BOX 11
    //                      └─ PANE 20（根）
    let zone = WindowCandidate {
        refno: r(1),
        kind: CandidateKind::Anchor {
            delta: glam::DMat4::from_translation(glam::DVec3::new(0.0, 100.0, 0.0)),
            rigid: anchor_lineage_exclusion(
                RefNo::new(24384, 1),
                "ZONE",
                &lineage(&[(2, "SITE")]),
            ),
        },
        chain_t: vec![r(2)],
        chain_s: Vec::new(),
    };
    let roots = vec![
        root(10, "EQUI", GenerationRootKind::DeliveryUnit),
        root(20, "PANE", GenerationRootKind::DeliveryUnit),
    ];
    let root_ancestors: BTreeMap<RefnoEnum, Vec<RefnoEnum>> = [10u32, 20]
        .iter()
        .map(|id| (r(*id), vec![r(1), r(2)]))
        .collect();
    let all: BTreeSet<RefnoEnum> = [r(10), r(20)].into_iter().collect();
    let out = classify_transform_roots(
        &roots,
        &root_ancestors,
        &all,
        &all,
        &BTreeSet::new(),
        None,
        &[zone],
        true,
    );
    assert_eq!(out.rejected, Vec::new());
    assert_eq!(
        out.transform.keys().copied().collect::<Vec<_>>(),
        vec![r(10), r(20)],
        "挪 ZONE：名下两个安定根都随同一个锚点前移"
    );
    for anchors in out.transform.values() {
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].refno, r(1));
    }
}


/// ADR-066 D1 规则 3 · 2026-09-30 补的三类（GitHub #36）的纯判决：把子树事实表直接喂给
/// [`anchor_subtree_exclusion`]，看原因。读文件收事实的那一半由下面的真库对照钉。
#[test]
fn subtree_exclusion_rejects_host_cutters_wall_datum_frames_and_cross_boundary_joints() {
    let anchor = RefNo::new(24381, 100);
    let chain = |nouns: &[(u32, &str)]| -> Vec<(RefnoEnum, String)> {
        nouns
            .iter()
            .map(|(word1, noun)| (refno_from_e3d(RefNo::new(24381, *word1)), noun.to_string()))
            .collect()
    };
    let facts_with = |extra: &[RefNo]| {
        let mut facts = AnchorSubtreeFacts::default();
        facts.inside.insert((anchor.word0, anchor.word1));
        for refno in extra {
            facts.inside.insert((refno.word0, refno.word1));
        }
        facts
    };

    // 1) 宿主墙上的刀：WALL 在锚点之上，锚点自己是带得齐 DESP 的 FIXING。
    let mut cutter = facts_with(&[]);
    cutter.host_cutters.push((anchor, "FIXING"));
    let wall_datum = chain(&[
        (201, "PLDATU"),
        (202, "JLDATU"),
        (203, "WALL"),
        (204, "STRU"),
    ]);
    let reason = anchor_subtree_exclusion(anchor, &wall_datum, &cutter).unwrap_err();
    assert!(reason.contains("host cutter owner WALL"), "{reason}");
    // 同一把刀、锚点之上没有 WALL（刀连墙一起挪）：不排除。
    let above_the_wall = chain(&[(204, "STRU"), (205, "SITE")]);
    assert_eq!(
        anchor_subtree_exclusion(anchor, &above_the_wall, &cutter),
        Ok(())
    );
    // 锚点与墙之间隔着一只 FIXING：e3d-model 的收刀停在那只 FIXING，锚点这一支不归墙。
    let behind_a_fixing = chain(&[(208, "FIXING"), (203, "WALL")]);
    assert_eq!(
        anchor_subtree_exclusion(anchor, &behind_a_fixing, &cutter),
        Ok(())
    );
    // GWALL 收 SBFI、不收 FIXING。
    let gwall = chain(&[(206, "CMPF"), (207, "GWALL"), (204, "STRU")]);
    assert_eq!(anchor_subtree_exclusion(anchor, &gwall, &cutter), Ok(()));
    let mut sleeve = facts_with(&[]);
    sleeve.host_cutters.push((anchor, "SBFI"));
    let reason = anchor_subtree_exclusion(anchor, &gwall, &sleeve).unwrap_err();
    assert!(reason.contains("host cutter owner GWALL"), "{reason}");

    // 2) WALL datum 的现算标架：没有刀也不刚；GENSEC 名下的 datum 不归这一条（world_matrix 认得，规则 M 在前面挡）。
    let plain = facts_with(&[]);
    let reason = anchor_subtree_exclusion(anchor, &wall_datum, &plain).unwrap_err();
    assert!(reason.contains("implicit datum frame"), "{reason}");
    let gensec_datum = chain(&[(201, "PLDATU"), (202, "JLDATU"), (209, "GENSEC")]);
    assert_eq!(
        anchor_subtree_exclusion(anchor, &gensec_datum, &plain),
        Ok(())
    );

    // 3) 结构连接：梁的关节在子树外 / 子树里的关节被子树外的梁用 / 关节在别的库——都排除；两端都在子树里放行。
    let frame = chain(&[(204, "STRU"), (205, "SITE")]);
    let (beam, fixing) = (RefNo::new(24381, 300), RefNo::new(24381, 301));
    let mut leaving = facts_with(&[beam]);
    leaving.beam_joints.push((beam, "JOIE", fixing));
    let reason = anchor_subtree_exclusion(anchor, &frame, &leaving).unwrap_err();
    assert!(
        reason.contains("structural connection") && reason.contains("JOIE"),
        "{reason}"
    );
    let mut consumed = facts_with(&[fixing]);
    consumed.joint_consumers.push((fixing, beam));
    let reason = anchor_subtree_exclusion(anchor, &frame, &consumed).unwrap_err();
    assert!(reason.contains("structural connection"), "{reason}");
    let mut closed = facts_with(&[beam, fixing]);
    closed.beam_joints.push((beam, "JOIE", fixing));
    closed.joint_consumers.push((fixing, beam));
    assert_eq!(anchor_subtree_exclusion(anchor, &frame, &closed), Ok(()));
    let elsewhere = RefNo::new(24384, 301);
    assert_ne!(
        anchor.dbno(),
        elsewhere.dbno(),
        "夹具前提：两个 refno 不同库"
    );
    let mut cross_db = facts_with(&[beam]);
    cross_db.inside.insert((elsewhere.word0, elsewhere.word1));
    cross_db.beam_joints.push((beam, "JOIS", elsewhere));
    let reason = anchor_subtree_exclusion(anchor, &frame, &cross_db).unwrap_err();
    assert!(reason.contains("structural connection"), "{reason}");

    // 4) 子树大到审不完：不刚。
    let mut truncated = facts_with(&[]);
    truncated.truncated = true;
    let reason = anchor_subtree_exclusion(anchor, &frame, &truncated).unwrap_err();
    assert!(reason.contains("not vetted"), "{reason}");
}


/// 真库对照（`#[ignore]`，手动）：ADR-066 D1 规则 3 在 2026-09-29 补的两类排除，拿真库里的形状当**假想锚点**问
/// [`rigid_anchor`]（S = T = 同一份 `DbSet`，Δ 是单位阵，只看判决）：
///
/// - aps250110：GENSEC 的 `JOIS` / `JOIE` 关节 FIXING 挂在**别的**框架下，挪梁所在的那个框架——梁端头的负体取自
///   不动的 FIXING（e3d-model `elmodl::collect_joint_negatives`），左乘 Δ 的刀口是错的；
/// - ams1112：带 `DESP` 的 FIXING 在 WALL 下（e3d-model #64 起按目录负体在墙上开洞，`collect_wall_fixing_negatives`）、
///   SBFI 在 GWALL 下（`collect_host_cutters` → `sleeve_world_cutter`）——挪刀不挪墙，墙上的洞停在原处。
///
/// 三种形状都必须判 `rigid: Err`，原因分别带 `structural connection` 与 `host cutter owner`；顺带数出语料里这种框架 /
/// 刀有多少个。
#[test]
#[ignore = "manual live: reads aps250110 / ams1112 and the E3D template directory"]
fn live_rigid_anchor_rejects_cross_boundary_joints_and_host_cutters() {
    use std::path::PathBuf;

    use e3d_io::db_element::{DbFilePin, template_file_for};

    use crate::data_interface::direct_store::DirectSchema;

    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let attlib = schema.template_dir().join("attlib.dat");
    let desi = template_file_for(schema.template_dir(), "DESI").expect("DESI template");
    let dirs: Vec<PathBuf> = [
        r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000",
    ]
    .iter()
    .map(PathBuf::from)
    .filter(|dir| dir.is_dir())
    .collect();
    let resolver = Arc::new(
        e3d_model::DirectoryDbResolver::scan(&dirs, schema.template_dir())
            .expect("scan the corpus directories into a dbno → file table"),
    );
    let open = |file: &Path| -> (Arc<DbSet>, Arc<BTreeMap<(u32, u32), RefNo>>) {
        let set = Arc::new(
            DbSet::with_attlib_file_and_resolver(
                &attlib,
                Box::new(ProbeResolver(resolver.clone())),
            )
            .expect("attlib"),
        );
        set.add_db(DbFilePin {
            file: file.to_path_buf(),
            template: desi.clone(),
            db_type: Some("DESI".into()),
            sesno: None,
        })
        .expect("pin the DESI file");
        let index = scan_index(file, None).expect("scan the file index");
        (set, index.owners)
    };
    let verdict = |set: &Arc<DbSet>, owners: &BTreeMap<(u32, u32), RefNo>, anchor: RefNo| {
        match rigid_anchor(set, set, anchor, &owner_chain_t(owners, anchor)) {
            Ok(CandidateKind::Anchor { rigid, .. }) => rigid,
            Ok(other) => Err(format!("not an anchor: {other:?}")),
            Err(error) => Err(format!("unreadable: {error:#}")),
        }
    };
    // 最近的、noun 在名单里的严格祖先（T 端索引）。
    let nearest = |set: &Arc<DbSet>,
                   owners: &BTreeMap<(u32, u32), RefNo>,
                   refno: RefNo,
                   nouns: &[&str]| {
        owner_chain_t(owners, refno)
            .into_iter()
            .map(refno_to_e3d)
            .find(|ancestor| {
                set.element(*ancestor)
                    .element_type()
                    .is_ok_and(|noun| nouns.contains(&noun.as_str()))
            })
    };
    let descends = |owners: &BTreeMap<(u32, u32), RefNo>, refno: RefNo, ancestor: RefNo| {
        (refno.word0, refno.word1) == (ancestor.word0, ancestor.word1)
            || owner_chain_t(owners, refno)
                .into_iter()
                .map(refno_to_e3d)
                .any(|a| (a.word0, a.word1) == (ancestor.word0, ancestor.word1))
    };
    let mut failures = Vec::new();

    // 1) aps250110：梁的关节伸出梁所在的框架。
    let (set, owners_arc) = open(Path::new(
        r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000\aps250110_0001",
    ));
    let owners: &BTreeMap<(u32, u32), RefNo> = &owners_arc;
    let mut joints = 0usize;
    let mut frames: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut leaving: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut first: Option<(RefNo, RefNo, RefNo)> = None;
    for &(word0, word1) in owners.keys() {
        let beam = RefNo::new(word0, word1);
        let element = set.element(beam);
        if !element.element_type().is_ok_and(|noun| noun == "GENSEC") {
            continue;
        }
        let Some(frame) = nearest(&set, owners, beam, &["SBFR", "FRMW", "STRU"]) else {
            continue;
        };
        frames.insert((frame.word0, frame.word1));
        for attribute in ["JOIS", "JOIE"] {
            let Ok(Some(fixing)) = element.get_ref(attribute) else {
                continue;
            };
            if !set
                .element(fixing)
                .element_type()
                .is_ok_and(|noun| noun == "FIXING")
            {
                continue;
            }
            joints += 1;
            if !descends(owners, fixing, frame) {
                leaving.insert((frame.word0, frame.word1));
                first.get_or_insert((frame, beam, fixing));
            }
        }
    }
    println!(
        "aps250110: {joints} GENSEC → FIXING joints; {} of {} framing containers have a joint leaving them",
        leaving.len(),
        frames.len()
    );
    match first {
        Some((frame, beam, fixing)) => {
            let rigid = verdict(&set, owners, frame);
            println!("  frame {frame} (beam {beam} → FIXING {fixing}): {rigid:?}");
            if !rigid
                .as_ref()
                .err()
                .is_some_and(|reason| reason.contains("structural connection"))
            {
                failures.push(format!("frame {frame}: {rigid:?}"));
            }
        }
        None => failures.push("aps250110: no GENSEC joint leaves its frame".to_string()),
    }

    // 2) ams1112：墙上的 FIXING 刀、GWALL 上的 SBFI 套管。
    let (set, owners_arc) = open(Path::new(
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams1112_0001",
    ));
    let owners: &BTreeMap<(u32, u32), RefNo> = &owners_arc;
    for (cutter, host) in [("FIXING", "WALL"), ("SBFI", "GWALL")] {
        let mut count = 0usize;
        let mut sample = None;
        for &(word0, word1) in owners.keys() {
            let refno = RefNo::new(word0, word1);
            let element = set.element(refno);
            if !element.element_type().is_ok_and(|noun| noun == cutter) {
                continue;
            }
            if !element
                .get_double_array("DESP")
                .ok()
                .flatten()
                .is_some_and(|desp| desp.len() >= 10)
            {
                continue;
            }
            if nearest(&set, owners, refno, &[host]).is_none() {
                continue;
            }
            count += 1;
            sample.get_or_insert(refno);
        }
        println!("ams1112: {count} {cutter} with DESP under {host}");
        match sample {
            Some(refno) => {
                let rigid = verdict(&set, owners, refno);
                println!("  {cutter} {refno}: {rigid:?}");
                if !rigid.as_ref().err().is_some_and(|reason| {
                    reason.contains("host cutter owner") && reason.contains(host)
                }) {
                    failures.push(format!("{cutter} {refno} under {host}: {rigid:?}"));
                }
            }
            None => failures.push(format!("ams1112: no {cutter} with DESP under {host}")),
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}


#[test]
fn effective_increment_planner_has_no_legacy_read_route() {
    let source = include_str!("../../window_root_plan.rs");
    let dispatch = source
        .split_once("pub(crate) async fn build_effective_model_update_plan(")
        .expect("effective planner")
        .1
        .split_once("// ---- 未触根的「前移」：只剩回执（ADR-079）----")
        .expect("effective planner boundary")
        .0;
    assert!(!dispatch.contains("direct_read_mode"));
    assert!(dispatch.contains("db_type.eq_ignore_ascii_case(\"DESI\")"));
    assert!(dispatch.contains("db_type.eq_ignore_ascii_case(\"CATA\")"));
    assert!(dispatch.contains("Ok(ModelUpdatePlan::default())"));
}


/// P2-1 真库门：ams8000 上四个钉死的窗口，`roots_S` 取 **base 端**枚举（当作 S 时刻
/// 每个根都已发布），`roots_T` 取 target 端枚举，看四个去向落得对不对。窗口与
/// `docs/evidence/2026-09-02-planner-parity.md` §1 / e3d-model `increment_real.rs` 同一批：
///
/// - 255→256「修改」：PANE `24384/26250` 的 CACHID 变了。它上方 SBFR ⊂ FRMW ⊂ STRU 三个
///   都是 Core3D 显著 noun，按 `generation_roots_in_subtree` 的口径**各自都是根、各自整棵
///   子树生成**，三份 manifest 都含这块 PANE，所以三个根都受波及 → regen 3。对拍文档 §2.3
///   记的 G 侧「1 RegenRoot」是 legacy `resolve_element_generation_root` 的**最近显著属主**
///   口径，两套根口径在嵌套显著结构上本来就不同（见报告：嵌套显著根重叠是待拍的设计点）。
/// - 195→196「EQUI 位姿」：EQUI `24384/26186` POS 变 → 1 根（D7-B 便宜路径本期尚未接）。
/// - 45→46「BOX 改挂」：BOX `24384/25802` 从 EQUI `25801` 挪到 EQUI `25803` → 新根 + 旧根
///   两端都算（ADR-009；旧根 manifest 里还留着这件）→ regen 2。这条一度只出 1：e3d-model
///   `affected_closure` 两端共用早退集把 base 链吞了，已修并在 e3d-model 真库门钉住。
/// - 24→26「删 EQUI 子树」：EQUI `24384/24778` 连同名下 BOX 被删 → 一条 `DeleteCleanup`、
///   零 regen、其余根全部前移。
///
/// **2026-09-02 追加 db8000 BRAN 增删改链五窗**（E3D TTY 驱动，证据
/// `docs/evidence/2026-09-02-db8000-bran-scratch-tty-increment.md`；scratch 支管
/// `/CODEX_DB8000_BRAN_SCRATCH` = `24384/26261`，PIPE `/1RX-345` = `24384/23225`，文件停在 271）：
///
/// - 266→267「增一条支管」：`NEW BRAN` + `COPY`，9 个路由成员一起进来 → 新根 26261 在闭包里
///   → regen 1（首次进 `gen_root`），PIPE 的 `members_changed` **不得**让 PIPE 成根。
/// - 267→268「整条搬」BRAN `BY U 2000`（9 成员 POS 连带）→ regen 1（就是那条 BRAN）。
/// - 268→269「单成员搬」FTUB 4 `BY U 500` → regen 1（成员归到 BRAN 根）。
/// - 269→270「删成员」`DELETE FTUB` → regen 1（成员删了，根还在，整根重算）。
/// - 270→271「删整条」`DELETE BRAN` → regen 0、`DeleteCleanup(26261)`，其余根全部前移。
///
/// 这五窗同时是 `increment_planner_parity` 的 CI 语料（对拍文档 §7）；那边 G 的 legacy
/// `resolve_change_unit` 在腿 1 / 腿 5 各多出一个 `RegenRoot(PIPE)`，这里按 T200 枚举的根口径
/// 不该复现——`regen` 数就是钉它的门。
///
/// e3d-model 的窗口是**两端会话**：legacy `collect_changes(start..=end)` 对应这里的
/// `base = start − 1`、`target = end`——即 ADR-056 实施约束 4「S = 提交前 applied_sesno，
/// 显式传入」。只读文件：`AIOS_PROJAMS_GEOMETRY_FILE`（默认 ams8000_0001）+
/// `AIOS_E3D_TEMPLATE_DIR`。
#[test]
#[ignore = "manual live: needs the real ams8000 DESI file and the E3D template directory"]
fn live_ams8000_pinned_windows_land_in_the_expected_buckets() {
    use std::path::PathBuf;

    use e3d_io::db_element::{DbFilePin, template_file_for};

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;

    let file = PathBuf::from(std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(
        |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into(),
    ));
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let open = |sesno: u32| -> Arc<DbSet> {
        let set = Arc::new(
            DbSet::with_attlib_file(schema.template_dir().join("attlib.dat")).expect("attlib"),
        );
        set.add_db(DbFilePin {
            file: file.clone(),
            template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .expect("pin DESI");
        set
    };
    let unit_types = resolve_delivery_unit_types(&[]);

    struct Expect {
        base: u32,
        target: u32,
        label: &'static str,
        regen: usize,
        delete: Vec<&'static str>,
    }
    let table = [
        Expect {
            base: 255,
            target: 256,
            label: "修改（嵌套显著根 STRU/FRMW/SBFR）",
            regen: 3,
            delete: vec![],
        },
        Expect {
            base: 195,
            target: 196,
            label: "EQUI 位姿",
            regen: 1,
            delete: vec![],
        },
        Expect {
            base: 45,
            target: 46,
            label: "BOX 改挂（新根 + 旧根）",
            regen: 2,
            delete: vec![],
        },
        Expect {
            base: 24,
            target: 26,
            label: "删 EQUI 子树",
            regen: 0,
            delete: vec!["24384/24778"],
        },
        // db8000 BRAN 增删改链（2026-09-02 TTY 驱动）。
        Expect {
            base: 266,
            target: 267,
            label: "BRAN 链·增一条支管（NEW BRAN + COPY，9 成员）",
            regen: 1,
            delete: vec![],
        },
        Expect {
            base: 267,
            target: 268,
            label: "BRAN 链·整条搬 BY U 2000",
            regen: 1,
            delete: vec![],
        },
        Expect {
            base: 268,
            target: 269,
            label: "BRAN 链·FTUB 4 搬 BY U 500",
            regen: 1,
            delete: vec![],
        },
        Expect {
            base: 269,
            target: 270,
            label: "BRAN 链·删 FTUB 4",
            regen: 1,
            delete: vec![],
        },
        Expect {
            base: 270,
            target: 271,
            label: "BRAN 链·删整条支管",
            regen: 0,
            delete: vec!["24384/26261"],
        },
    ];

    for expect in table {
        let (base, target) = (open(expect.base), open(expect.target));
        let sources = WindowRootSources::collect(
            &file,
            expect.base,
            expect.target,
            &base,
            &target,
            &unit_types,
            &[],
        )
        .expect("collect");
        if expect.base == 255 && expect.target == 256 {
            assert!(
                sources.nested_roots >= 2,
                "嵌套显著根窗口必须观测到 FRMW/SBFR 等后代根: {}",
                sources.nested_roots
            );
            assert!(
                sources.duplicate_coverage_elements > 0,
                "嵌套根整棵生成必须产生可量化的重复覆盖"
            );
        }
        assert!(
            sources.closure.is_complete(),
            "{}: {:?}",
            expect.label,
            sources.closure.unreadable
        );

        // S 时刻每个根都已发布：roots_S = base 端枚举。
        let base_index = scan_index(&file, Some(expect.base)).expect("scan base index");
        let roots_s: Vec<PersistedRoot> =
            enumerate_generation_roots(&base, &base_index.roots, &unit_types)
                .expect("enumerate base roots")
                .into_iter()
                .map(|root| PersistedRoot {
                    refno: root.root,
                    noun: root.noun,
                })
                .collect();
        let impact = sources.impact(&roots_s);
        let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
        let coverage_gap =
            uncovered_removed_units(&sources.removed_units, &plan.delete, &plan.regen);
        for entry in sources.plan.ledger.entries() {
            println!(
                "  ledger: {} {} {:?} {}",
                entry.refno, entry.noun, entry.kind, entry.detail
            );
        }
        let describe = |roots: &[GenerationRoot]| {
            roots
                .iter()
                .map(|root| format!("{} {}", root.root.to_pdms_str(), root.noun))
                .collect::<Vec<_>>()
        };
        println!(
            "window {}→{} [{}]: roots_S={} roots_T={} touched={:?} regen={:?} delete={:?} advance={} lazy={:?} degraded={:?} | remove={} gap={:?} | {}",
            expect.base,
            expect.target,
            expect.label,
            roots_s.len(),
            sources.roots_t.len(),
            impact
                .touched
                .iter()
                .map(|refno| refno.to_pdms_str())
                .collect::<Vec<_>>(),
            describe(&plan.regen),
            plan.delete
                .iter()
                .map(|root| format!("{} {}", root.refno.to_pdms_str(), root.noun))
                .collect::<Vec<_>>(),
            plan.advance.len(),
            describe(&plan.lazy),
            plan.degraded,
            sources.plan.remove.len(),
            coverage_gap
                .iter()
                .map(RefnoEnum::to_pdms_str)
                .collect::<Vec<_>>(),
            sources.plan.report.totals_line()
        );

        assert_eq!(plan.degraded, None, "{}", expect.label);
        // 覆盖账（计划 D3 / S2）：账本被删的每个单元，自身或 S 端属主链上得有一级在 `delete` / `regen`
        // 里——24→26 删 EQUI 子树（BOX 由 delete 里的 EQUI 盖住）、269→270 删 FTUB（由 regen 里的 BRAN
        // 盖住）、270→271 删整条支管（成员由 delete 里的 BRAN 盖住）；其余窗口账本没删东西。
        assert!(
            coverage_gap.is_empty(),
            "{}: the change ledger removes {:?} but the root plan does not delete them",
            expect.label,
            coverage_gap
                .iter()
                .map(RefnoEnum::to_pdms_str)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            plan.regen.len(),
            expect.regen,
            "{}: regen {:?}",
            expect.label,
            describe(&plan.regen)
        );
        assert_eq!(
            plan.delete
                .iter()
                .map(|root| root.refno.to_pdms_str())
                .collect::<Vec<_>>(),
            expect.delete,
            "{}",
            expect.label
        );
        // 每个候选根恰好落一个桶：regen + advance + lazy = roots_T；delete = roots_S \ roots_T。
        assert_eq!(
            plan.regen.len() + plan.advance.len() + plan.lazy.len(),
            sources.roots_t.len(),
            "{}",
            expect.label
        );
        let at_target: BTreeSet<RefnoEnum> =
            sources.roots_t.iter().map(|root| root.root).collect();
        assert_eq!(
            plan.delete.len(),
            roots_s
                .iter()
                .filter(|root| !at_target.contains(&root.refno))
                .count(),
            "{}",
            expect.label
        );
        // 被波及的根都在 regen 里，没被波及的持久根都前移了。
        for root in &plan.regen {
            assert!(
                impact.touched.contains(&root.root),
                "{}: {} regen but untouched",
                expect.label,
                root.root
            );
        }
        for refno in &plan.advance {
            assert!(
                !impact.touched.contains(refno),
                "{}: {} advanced but touched",
                expect.label,
                refno
            );
        }
        let items = plan.work_items(8000, "DESI", expect.target as i32);
        assert_eq!(
            items.len(),
            expect.regen + expect.delete.len(),
            "{}: {:?}",
            expect.label,
            items
        );
    }
}
