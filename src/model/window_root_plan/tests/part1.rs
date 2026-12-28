use super::*;
use super::super::*;

#[test]
fn the_timing_line_names_how_many_members_could_not_be_read() {
    let clean = WindowSourceTimings::default();
    assert!(clean.line().ends_with("unreadable=[m0 d0]"), "{}", clean.line());
    let degraded = WindowSourceTimings { unreadable_members: 3, unreadable_dbs: 2,..WindowSourceTimings::default() };
    let line = degraded.line();
    assert!(line.ends_with("unreadable=[m3 d2]"), "{line}");
    assert!(line.contains("cache="), "旧字段一个都不能丢: {line}");
    assert!(line.contains("cascades="), "旧字段一个都不能丢: {line}");
}

#[test]
fn cable_endpoint_degradation_propagates_to_impact_and_unreadable_members_count() {
    use crate::model_domain::cable_endpoint::CableEndpointCascade;
    use crate::model_domain::reverse_reference::{DesignReferenceCascade, SourceDb};
    use crate::model_domain::structural_connection::StructuralConnectionCascade;

    let clean_design = DesignReferenceCascade::default();
    let mut failed_cable = CableEndpointCascade {
        enabled: true,
        engine_unavailable: true,
        query_failures: 2,
        ..CableEndpointCascade::default()
    };
    failed_cable.foreign.query_failures = 1;
    failed_cable
        .foreign
        .unreadable_members
        .insert(250164, "locked".into());
    failed_cable
        .foreign
        .unreadable_members
        .insert(250170, "locked".into());

    let combined_cable_only = combine_cascade_degraded_reasons(&clean_design, &failed_cable, &[], &[])
        .expect("C8 失败必须触发整窗退化");
    assert!(
        combined_cable_only.contains("T 端引擎")
            && combined_cable_only.contains("250164"),
        "{combined_cable_only}"
    );

    let mut degraded_design = DesignReferenceCascade::default();
    degraded_design.degraded = Some("P4 超预算".into());
    let combined_both = combine_cascade_degraded_reasons(&degraded_design, &failed_cable, &[], &[])
        .expect("P4 + C8 双退化应拼接原因");
    assert!(
        combined_both.starts_with("P4 超预算；") && combined_both.contains("T 端引擎"),
        "{combined_both}"
    );

    // 250164 已在 design_dbs 中以 sesno: None 计入，不重复计数；250170 为额外打开失败计数
    let dbs = vec![SourceDb {
        dbnum: 250164,
        db_type: "DESI".into(),
        file: std::path::PathBuf::from("250164"),
        sesno: None,
    }];
    let structural = StructuralConnectionCascade {
        unreadable_sources: 3,
        ..StructuralConnectionCascade::default()
    };
    assert_eq!(
        count_unreadable_cascade_members(&dbs, &structural, &failed_cable),
        // 1 (250164 unresolved) + 3 (structural) + 1 (engine_unavailable) + 2 (local query_failures) + 1 (foreign query_failures) + 1 (extra 250170)
        9
    );
}

#[test]
fn xgeometry_observation_uses_the_correct_window_side() {
    assert_eq!(xgeometry_gate_observed(true, false, None, Some(true)), Some(true), "created elements use the target side");
    assert_eq!(xgeometry_gate_observed(false, true, Some(true), None), Some(true), "deleted elements use the base side");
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
    let roots = vec![root(1, "BRAN", GenerationRootKind::DeliveryUnit), root(2, "AIDTEX", GenerationRootKind::Normal),];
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
#[test]
fn candidates_split_into_regen_delete_advance_and_lazy() {
    let roots_t = vec![
        root(5, "BRAN", GenerationRootKind::DeliveryUnit),
        root(8, "EQUI", GenerationRootKind::DeliveryUnit),
        root(9, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let roots_s = vec![persisted(5, "BRAN"), persisted(7, "BRAN"), persisted(8, "EQUI"),];
    let plan = plan_window_roots(&roots_t, &roots_s, &impact(&[5, 7]));
    assert_eq!(ids(&plan.regen), vec![r(5)]);
    assert_eq!(plan.delete, vec![persisted(7, "BRAN")]);
    assert_eq!(plan.advance, vec![r(8)]);
    assert_eq!(ids(&plan.lazy), vec![r(9)]);
    assert_eq!(plan.degraded, None);
}

#[test]
fn a_touched_new_root_is_regenerated_not_lazy() {
    let roots_t = vec![root(9, "BRAN", GenerationRootKind::DeliveryUnit)];
    let plan = plan_window_roots(&roots_t, &[], &impact(&[9]));
    assert_eq!(ids(&plan.regen), vec![r(9)]);
    assert!(plan.lazy.is_empty());
    assert!(plan.advance.is_empty());
}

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
#[test]
fn a_removed_unit_with_no_cleanup_root_above_it_is_named() {
    let box_s5 = removed(26481, "BOX", &[26480, 24775, 24774]);
    let gap = uncovered_removed_units(&[box_s5.clone()], &[], &[]);
    assert_eq!(gap, vec![r(26481)]);
    let ftub = removed(9, "FTUB", &[7, 5]);
    let gap = uncovered_removed_units(&[ftub.clone(), box_s5.clone()], &[persisted(7, "BRAN")], &[]);
    assert_eq!(gap, vec![r(26481)]);
    let line = delete_coverage_gap_warning(8000, &[r(26481)], &[box_s5.clone()], 952, 952, 0, 0);
    assert!(
        line.starts_with("dbnum=8000: delete-coverage gap — ")
            && line.contains("removes 1 model unit(s)")
            && line.contains("24384/26481 BOX")
            && line.ends_with("(roots_S=952 roots_T=952 delete=0 regen=0 remove=1)"),
        "{line}"
    );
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
    assert!(uncovered_removed_units(&[ftub.clone()], &[], &[root(7, "BRAN", GenerationRootKind::DeliveryUnit)]).is_empty());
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

#[test]
fn the_window_planner_reports_delete_coverage_gaps() {
    let body = include_str!("../../window_root_plan.rs")
        .split_once("pub(crate) async fn build_model_update_plan_from_window(")
        .expect("window planner exists")
        .1
        .split_once("// ---- 未触根的「前移」：只剩回执（ADR-079）----")
        .expect("window planner boundary").0;
    let buckets = body.find("plan_window_roots(&sources.roots_t, &roots_s, &impact)").expect("root buckets are planned");
    let carried = body.find("carry_unsettled_generation(").expect("unsettled roots are carried into regen");
    let gap = body
        .find("uncovered_removed_units(&sources.removed_units, &plan.delete, &plan.regen)")
        .expect("coverage gap is computed from the removed units and the delete / regen buckets");
    let warning = body.find("delete_coverage_gap_warning(").expect("coverage gap is reported as a warning");
    let folded = body.find("into_model_update_plan(").expect("plan is folded into ModelUpdatePlan");
    assert!(
        buckets < carried && carried < gap && gap < warning && warning < folded,
        "coverage gap must be compared after bucketing / carrying and reported before folding: {body}"
    );
    let collect = include_str!("../../window_root_plan.rs")
        .split_once("    pub fn collect(")
        .expect("collect exists").1.split_once("    fn directly_touched(").expect("collect boundary").0;
    assert!(
        collect.contains("collect_removed_units(&plan, base)"),
        "removed units and their S-side owner chains are gathered in collect: {collect}"
    );
}

#[test]
fn guards_degrade_credential_advance_into_regenerating_every_persisted_root() {
    let roots_t = vec![
        root(5, "BRAN", GenerationRootKind::DeliveryUnit),
        root(8, "EQUI", GenerationRootKind::DeliveryUnit),
        root(9, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let roots_s = vec![persisted(5, "BRAN"), persisted(7, "BRAN"), persisted(8, "EQUI"),];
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
        assert!(reason.contains(label.trim_end_matches("_wide")), "{label}: {reason}");
    }
}

#[test]
fn the_candidate_ratio_guard_is_strictly_greater_than() {
    let mut at_limit = impact(&[]);
    at_limit.candidates = 300;
    at_limit.index_keys = 1000;
    assert_eq!(at_limit.degraded_reason(), None);
    at_limit.candidates = 301;
    assert!(at_limit.degraded_reason().is_some());
    let empty = WindowImpact { closure_complete: true,..Default::default() };
    assert_eq!(empty.degraded_reason(), None);
}

/// ams7997 52→53 的形状：7328 候选里 2167 只 `SPAMAP`，index_keys 19975 → 毛数 7328 > 5993 退化，
#[test]
fn the_candidate_ratio_guard_nets_out_stamp_only_candidates() {
    let mut window = impact(&[]);
    window.candidates = 7328;
    window.index_keys = 19975;
    let gross = window.degraded_reason().expect("毛数 7328 > 5993 退化");
    assert!(gross.contains("too many candidates: 7328 > 30% of 19975 index keys"), "{gross}");
    assert!(!gross.contains("stamp-only"), "没有戳就别提戳：{gross}");
    window.cache_stamp = 2167;
    assert_eq!(window.net_candidates(), 5161);
    assert_eq!(window.degraded_reason(), None, "净数 5161 ≤ 5993 不退化");
    window.cache_stamp = 1000;
    let net = window.degraded_reason().expect("净数 6328 > 5993 仍退化");
    assert!(
        net.contains("too many candidates: 6328 (7328 indexed minus 1000 stamp-only) > 30% of 19975 index keys"),
        "{net}"
    );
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

/// gen_root 行），按 `(action, target)` 排序；`advance` / `lazy` 不产生工作项。
#[test]
fn work_items_carry_only_regen_and_delete() {
    let plan = WindowRootPlan {
        regen: vec![root(8, "EQUI", GenerationRootKind::DeliveryUnit), root(5, "BRAN", GenerationRootKind::DeliveryUnit),],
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
    use crate::model_domain::model_root_ledger as ledger;
    let dbnum = 980_001;
    ledger::forget_dbnum(dbnum);
    let roots_s = vec![persisted(1, "BRAN"), persisted(2, "EQUI"), persisted(3, "BRAN"),];
    assert_eq!(settled_base_roots(dbnum, &roots_s), BTreeSet::from([r(1), r(2), r(3)]), "账本为空（重启后的常态）：S 端每个根都由模型水位承诺为安定");
    ledger::record_failed(dbnum, r(2), "EQUI", 25, "boom");
    ledger::record_refused(dbnum, r(3), "BRAN", 25, "no root");
    assert_eq!(settled_base_roots(dbnum, &roots_s), BTreeSet::from([r(1), r(3)]), "失败的根不安定；永久放弃的根不拦（它不会被重排，也不该被当成在飞）");
    ledger::record_generated(dbnum, r(2), "EQUI", 26);
    assert_eq!(settled_base_roots(dbnum, &roots_s), BTreeSet::from([r(1), r(2), r(3)]));
    ledger::forget_dbnum(dbnum);
}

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
    assert_eq!(ids(&plan.regen), vec![r(8), r(9)], "7 在 T 端已不是根，随 delete 走");
    assert_eq!(plan.advance, vec![r(5)]);
    assert!(plan.lazy.is_empty());
    assert_eq!(plan.delete, vec![persisted(7, "BRAN")]);
}

#[test]
fn recovery_does_not_resurrect_a_failed_root_deleted_at_the_target() {
    let item = |dbnum, action| ModelWorkItem {
        dbnum, action, db_type: "DESI".into(), source_end_sesno: 43,
        target_refno: r(7).to_pdms_str(), noun: "EQUI".into(),
    };
    let retry = item(8000, ModelWorkAction::RegenRoot);
    let removed = item(8000, ModelWorkAction::DeleteCleanup);
    let other = item(7997, ModelWorkAction::RegenRoot);
    for reverse in [true, false] {
        let mut items = vec![
            retry.clone(), removed.clone(), other.clone(), removed.clone(),
            item(8000, ModelWorkAction::Transform),
        ];
        if reverse { items.reverse(); }
        normalize_recovery_items(&mut items);
        assert_eq!(items, vec![other.clone(), removed.clone()]);
    }
    let mut same_session = vec![retry.clone(), retry.clone()];
    normalize_recovery_items(&mut same_session);
    assert_eq!(same_session, [retry]);
}

#[test]
fn the_startup_window_base_is_the_model_watermark() {
    assert_eq!(startup_window_base(None, 30), None, "从没盖过章：整库重排");
    assert_eq!(startup_window_base(Some(0), 30), None, "清零过：整库重排");
    assert_eq!(startup_window_base(Some(30), 30), None, "已追平：不开窗");
    assert_eq!(startup_window_base(Some(31), 30), None, "水位高于文件（回退中）：不开窗");
    assert_eq!(startup_window_base(Some(12), 30), Some(12));
}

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
    assert_eq!(out.credential_advance_degraded.as_deref(), Some("unresolved=2"), "退化原因要以结构化字段随计划走，回执不从 warnings 文本反解析");
    assert!(out.units.is_empty() && out.design_refnos.is_empty());
}

#[test]
fn file_set_builds_stay_inside_the_blocking_planning_task() {
    let body = include_str!("../../window_root_plan.rs")
        .split_once("pub(crate) async fn build_model_update_plan_from_window(")
        .expect("window planner exists")
        .1
        .split_once("// ---- 未触根的「前移」：只剩回执（ADR-079）----")
        .expect("window planner boundary").0;
    let blocking = body.find("tokio::task::spawn_blocking(move ||").expect("blocking task exists");
    let builds = body.find("service.build_set(dbnum, Some(base_sesno))").expect("base file set is built");
    assert!(
        blocking < builds && !body[..blocking].contains("service.build_set("),
        "synchronous DbSet construction must not block the async executor: {body}"
    );
}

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
                .expect("window planner boundary").0,
        ),
        (
            "startup window",
            include_str!("../../window_root_plan.rs")
                .split_once("pub async fn reconcile_startup_window(")
                .expect("startup window exists").1.split_once("#[cfg(test)]").expect("startup window boundary").0,
        ),
    ] {
        for banned in ["shadow_collector", "parity", "collect_window("] {
            assert!(!body.contains(banned), "{label} 又开了第二条收集 / 对拍臂（{banned}）: {body}");
        }
    }
    let startup = include_str!("../../window_root_plan.rs")
        .split_once("pub async fn reconcile_startup_window(").expect("startup window exists").1;
    assert!(
        startup.contains("build_model_update_plan_from_window(dbnum, db_type, base, target_sesno)"),
        "启动复核与稳态窗口共用同一条规划入口: {startup}"
    );
}

#[test]
fn preview_and_execution_share_the_effective_planner_dispatch() {
    let execution = include_str!("../../../runtime_exec/increment_pipeline.rs");
    let preview = include_str!("../../../runtime_exec/manual_update.rs")
        .split_once("async fn preview_one_dbnum(")
        .expect("preview entry exists")
        .1
        .split_once("/// 手动触发 = 扫描 + 入队")
        .expect("preview boundary exists").0;
    for (label, body) in [("execution", execution), ("preview", preview)] {
        assert!(body.contains("build_effective_model_update_plan("), "{label} must use the shared planner dispatch");
    }
}

/// 开窗失败不许静默：退到「全部根按过期重排」，而且要在 `degraded` 里说出原因。
#[test]
fn startup_window_fallback_regenerates_every_target_root_and_says_why() {
    let body = include_str!("../../window_root_plan.rs")
        .split_once("pub async fn reconcile_startup_window(")
        .expect("startup window exists").1.split_once("#[cfg(test)]").expect("startup window boundary").0;
    assert!(
        body.contains("全部根按过期重排（DbSet@T 枚举）")
            && body.contains("if never_caught_up || fell_back"),
        "fallback must regenerate every target root and record the reason: {body}"
    );
    // 左端只从模型水位取；这条路上不许长回任何一句 `gen_root` 读。
    assert!(!body.contains("gen_root") && body.contains("startup_window_base(model_sesno"), "{body}");
    // 退化兜底必须清理陈旧根、并把跨库元素带出给执行体交接（规划器自己不调用 hand_off）。
    assert!(
        body.contains("collect_fallback_stale_delete_targets")
            && body.contains("ModelWorkAction::DeleteCleanup")
            && body.contains("report.cross_db_elements = plan.cross_db_elements")
            && !body.contains("cross_db_handoff::hand_off("),
        "startup window must surface cross_db_elements and fallback delete cleanup: {body}"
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
    assert_eq!((ran.requested, ran.advanced, ran.degraded.as_deref()), (3, 3, None), "库里没有行要改（ADR-079）：名单上的根全部由水位承诺到 T");
    assert_eq!(
        serde_json::to_value(&ran).unwrap(),
        serde_json::json!({ "requested": 3, "advanced": 3 }),
        "正常时 degraded 不出现"
    );
    let degraded_plan = ModelUpdatePlan { credential_advance_degraded: Some("unresolved=2".into()),..Default::default() };
    let degraded = CredentialAdvanceReceipt::from_plan(&degraded_plan).expect("退化也要出声");
    assert_eq!((degraded.requested, degraded.advanced, degraded.degraded.as_deref()), (0, 0, Some("unresolved=2")));
    assert_eq!(CredentialAdvanceReceipt::from_plan(&ModelUpdatePlan::default()), None, "老规划器与 CATA / SYST 窗口没有这一格");

    // 客户端老服务端兼容：没有 `degraded` 键也解得开。
    let decoded: CredentialAdvanceReceipt =
        serde_json::from_str(r#"{"requested":1,"advanced":1}"#).unwrap();
    assert_eq!(decoded.degraded, None);
}

#[test]
fn model_update_plan_without_credential_advance_deserializes_to_empty() {
    let json = r#"{"work_items":[],"warnings":[]}"#;
    let plan: ModelUpdatePlan = serde_json::from_str(json).unwrap();
    assert!(plan.credential_advance.is_empty());
}

#[test]
fn unchanged_window_carries_unsettled_generation_into_regen() {
    let roots = [1, 2, 3, 4, 6]
        .into_iter()
        .map(|id| root(id, "BRAN", GenerationRootKind::DeliveryUnit))
        .collect::<Vec<_>>();
    let old = (1..=6).map(|id| persisted(id, "BRAN")).collect::<Vec<_>>();
    let mut plan = plan_window_roots(&roots, &old, &impact(&[]));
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
    let mut untouched = plan_window_roots(&roots, &old, &impact(&[]));
    carry_unsettled_generation(&BTreeSet::new(), &roots, &mut untouched);
    assert!(untouched.regen.is_empty());
    assert_eq!(untouched.advance, vec![r(1), r(2), r(3), r(4), r(6)]);
}

#[test]
fn old_unsettled_roots_are_cleaned_once_and_only_surviving_roots_are_retried() {
    let roots = [1, 8].map(|id| root(id, "BRAN", GenerationRootKind::DeliveryUnit));
    let old = [persisted(1, "BRAN"), persisted(2, "BRAN")];
    let mut plan = plan_window_roots(&roots, &old, &impact(&[]));
    let unsettled = [1, 2, 7].into_iter().map(r).collect();
    for _ in 0..2 {
        carry_unsettled_generation(&unsettled, &roots, &mut plan);
    }
    assert_eq!(plan.delete.iter().map(|item| item.refno).collect::<Vec<_>>(), vec![r(2), r(7)]);
    assert_eq!(plan.regen.iter().filter(|item| item.root == r(1)).count(), 1);
    assert!(plan.regen.iter().all(|item| item.root != r(2) && item.root != r(7)));
    assert!(!plan.advance.contains(&r(1)));
}

#[test]
fn transform_units_are_a_regen_subset_carrying_their_anchors() {
    use crate::model_domain::rigid_motion::TransformAnchor;
    let plan = WindowRootPlan {
        regen: vec![root(5, "BRAN", GenerationRootKind::DeliveryUnit), root(8, "EQUI", GenerationRootKind::DeliveryUnit),],
        ..Default::default()
    };
    let mut transform = BTreeMap::new();
    transform.insert(
        r(5),
        vec![TransformAnchor { refno: r(3), delta: glam::DMat4::from_translation(glam::DVec3::new(1.0, 0.0, 0.0)), }],
    );
    transform.insert(
        r(9),
        vec![TransformAnchor { refno: r(2), delta: glam::DMat4::IDENTITY, }],
    );
    let classification = TransformClassification { transform, rejected: Vec::new(), };
    let units = transform_units_for(&plan, &classification, 40);
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].root_refno, r(5).to_pdms_str());
    assert_eq!(units[0].noun, "BRAN");
    assert_eq!(units[0].source_start_sesno, 40, "算 Δ 的窗口基线 S 随提示走，执行体的重放闸要拿它对回执");
    assert_eq!(units[0].anchors.len(), 1);
    assert_eq!(units[0].anchors[0].refno, r(3).to_pdms_str());
}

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
    assert_eq!(no_model_candidates(&ledger), BTreeSet::from([(24384, 1), (24384, 5)]));
    assert!(no_model_candidates(&ChangeLedger::new()).is_empty());
}

/// 层级：ZONE 1 ─┬─ EQUI 10（根）─── BOX 11
///          ZONE 2 ─── EQUI 30（根）─── SUBE 31；EQUI 40（根，S 端有、T 端删了 BOX 41）
#[test]
fn no_model_only_roots_need_every_one_of_the_five_conditions() {
    use crate::model_domain::rigid_motion::{CandidateKind, WindowCandidate};
    let candidate =
        |id: u32, kind: CandidateKind, chain_t: &[u32], chain_s: &[u32]| WindowCandidate {
            refno: r(id),
            kind,
            chain_t: chain_t.iter().map(|n| r(*n)).collect(),
            chain_s: chain_s.iter().map(|n| r(*n)).collect(),
        };
    let no_model = |id: u32, chain_t: &[u32]| {
        candidate(id, CandidateKind::NoModel("AttributesModified: CACHID 变了".into()), chain_t, &[])
    };
    let other = |id: u32, chain_t: &[u32], chain_s: &[u32]| {
        candidate(id, CandidateKind::Other("AttributesModified: DIAM 变了".into()), chain_t, chain_s)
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
        no_model(31, &[30, 2]),
        other(2, &[], &[]),
        // EQUI 40：只戳的 SUBE 之外还删了 BOX 41（只在 S 端链上）—— 靠 chain_s 归因，不合格。
        no_model(42, &[40, 2]),
        other(41, &[], &[40, 2]),
    ];
    let out = classify_no_model_only_roots(&regen, &settled, &direct, &BTreeSet::new(), None, None, &candidates);
    assert_eq!(out.roots, set(&[10, 30]), "{:?}", out.rejected);
    let rejected = out.rejected.into_iter().collect::<BTreeMap<_, _>>();
    assert!(rejected[&r(21)].contains("24384/22"), "{}", rejected[&r(21)]);
    assert!(rejected[&r(21)].contains("DIAM"), "{}", rejected[&r(21)]);
    assert!(rejected[&r(40)].contains("24384/41"), "{}", rejected[&r(40)]);
    let out = classify_no_model_only_roots(&regen, &settled, &direct, &set(&[10]), None, None, &candidates);
    assert_eq!(out.roots, set(&[30]));
    assert!(
        out.rejected
            .iter()
            .any(|(root, reason)| *root == r(10) && reason.contains("cascade expansion")),
        "{:?}",
        out.rejected
    );
    let out = classify_no_model_only_roots(&regen, &set(&[10]), &set(&[30]), &BTreeSet::new(), None, None, &candidates);
    assert!(out.roots.is_empty(), "{:?}", out.roots);
    let rejected = out.rejected.into_iter().collect::<BTreeMap<_, _>>();
    assert!(rejected[&r(10)].contains("not directly hit"), "{}", rejected[&r(10)]);
    assert!(rejected[&r(30)].contains("not a settled"), "{}", rejected[&r(30)]);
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
        CandidateKind::Anchor { delta: glam::DMat4::IDENTITY, rigid: Ok(()), },
        &[10, 1],
        &[],
    );
    let out = classify_no_model_only_roots(&regen[..1], &settled, &direct, &BTreeSet::new(), None, None, &[anchor]);
    assert!(out.roots.is_empty());
    assert!(out.rejected[0].1.contains("placement-only"), "{}", out.rejected[0].1);
}

#[test]
fn d10_refuses_to_classify_unless_all_three_cascades_are_on() {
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
    assert!(classify.contains("self.no_model_only_cascades_off().as_deref()"), "分桶必须吃级联开关态");
    let collect = body("pub fn collect(");
    for switch in [
        "crate::options::model_structural_connection_cascade()",
        "crate::options::model_cable_endpoint_cascade()",
        "crate::options::model_design_reference_cascade()",
    ] {
        assert!(collect.contains(switch), "候选表为单元级收集时必须要求 {switch}");
    }
}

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
    assert_eq!(top_level_member(&owners, &worls, RefNo::new(1, 99)), RefNo::new(1, 99), "不在表里的元素停在自己");
}

/// （见 `scan_index` 的根集定义），`top_level_member` 必须停在 X，不能走到 O。
#[test]
fn top_level_member_stops_when_owner_is_not_indexed() {
    let dangling = RefNo::new(9, 9);
    let top = RefNo::new(1, 10);
    let child = RefNo::new(1, 20);
    let owners: BTreeMap<(u32, u32), RefNo> = BTreeMap::from([((1, 10), dangling), ((1, 20), top)]);
    let worls: BTreeSet<(u32, u32)> = BTreeSet::new();
    assert_eq!(top_level_member(&owners, &worls, top), top, "属主悬空的根停在自己");
    assert_eq!(top_level_member(&owners, &worls, child), top, "子孙归到悬空属主下面那一级");
}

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
        owners: Arc::new(BTreeMap::from([((1, 10), RefNo::new(1, 1)), ((1, 11), RefNo::new(1, 1)),])),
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

#[test]
fn root_set_cache_retains_recent_sessions_per_file_and_evicts_past_cap() {
    let file = Path::new("issue462-multi-sesno-cache-test");
    let dbnum = 68_000_002;
    let index = SourceIndex {
        db_type: "DESI".to_string(),
        dbnum,
        roots: vec![RefNo::new(1, 1)],
        owners: Arc::new(BTreeMap::from([((1, 10), RefNo::new(1, 1))])),
        locations: Arc::new(BTreeMap::new()),
        noun_hashes: Arc::new(HashMap::new()),
    };
    let unit_types = vec!["EQUI".to_string()];
    let r726 = Arc::new(vec![root(726, "EQUI", GenerationRootKind::DeliveryUnit)]);
    let r727 = Arc::new(vec![root(727, "EQUI", GenerationRootKind::DeliveryUnit)]);
    let r728 = Arc::new(vec![root(728, "EQUI", GenerationRootKind::DeliveryUnit)]);
    let r729 = Arc::new(vec![root(729, "EQUI", GenerationRootKind::DeliveryUnit)]);
    let r730 = Arc::new(vec![root(730, "EQUI", GenerationRootKind::DeliveryUnit)]);

    remember_root_set(dbnum, file, 726, &unit_types, &index, r726.clone());
    remember_root_set(dbnum, file, 727, &unit_types, &index, r727.clone());
    // Must still hit 726 when 727 failed freeze verify and retries 726 -> 728.
    assert_eq!(cached_root_set(dbnum, file, 726, &unit_types, &index), Some(r726.clone()));
    assert_eq!(cached_root_set(dbnum, file, 727, &unit_types, &index), Some(r727));

    remember_root_set(dbnum, file, 728, &unit_types, &index, r728);
    remember_root_set(dbnum, file, 729, &unit_types, &index, r729);
    // Cap is 4; inserting 730 must evict the oldest (726) while keeping 727..=730.
    remember_root_set(dbnum, file, 730, &unit_types, &index, r730.clone());
    assert!(cached_root_set(dbnum, file, 726, &unit_types, &index).is_none());
    assert_eq!(cached_root_set(dbnum, file, 730, &unit_types, &index), Some(r730));
}

#[test]
fn persisted_root_set_cache_round_trips_validates_shape_and_prunes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_dir = dir.path().join("project");
    std::fs::create_dir_all(&db_dir).expect("mkdir");
    let db_file = db_dir.join("ams7997_0001");
    std::fs::write(&db_file, b"seed-bytes-v1").expect("write mock db");
    let cache_dir = dir.path().join("root_set_cache");

    let dbnum = 7997;
    let index = SourceIndex {
        db_type: "DESI".to_string(),
        dbnum,
        roots: vec![RefNo::new(16189, 0)],
        owners: Arc::new(BTreeMap::from([((1, 10), RefNo::new(16189, 0))])),
        locations: Arc::new(BTreeMap::new()),
        noun_hashes: Arc::new(HashMap::new()),
    };
    let unit_types = vec!["EQUI".to_string(), "BRAN".to_string()];
    let roots = vec![
        root(10, "EQUI", GenerationRootKind::DeliveryUnit),
        root(20, "PIPE", GenerationRootKind::Normal),
    ];

    for ses in [440_u32, 441, 442, 443, 444] {
        save_persisted_root_set_in_dir(&cache_dir, dbnum, &db_file, ses, &unit_types, &crate::model::root_set_cache::RootIndexKey::from(&index), &roots);
    }

    // Pruned to 4 files (440 dropped, 441..=444 retained).
    assert!(!root_set_disk_path(&cache_dir, dbnum, 440).exists());
    assert!(root_set_disk_path(&cache_dir, dbnum, 444).exists());

    let loaded = load_persisted_root_set_from_dir(&cache_dir, dbnum, &db_file, 443, &unit_types, &crate::model::root_set_cache::RootIndexKey::from(&index))
        .expect("must load matching persisted root set");
    assert_eq!(loaded.as_ref(), &roots);

    // Appending newer session bytes to the same file keeps historical session valid.
    std::fs::write(&db_file, b"seed-bytes-v1-plus-new-session").expect("append mock db");
    let loaded_after_append =
        load_persisted_root_set_from_dir(&cache_dir, dbnum, &db_file, 443, &unit_types, &crate::model::root_set_cache::RootIndexKey::from(&index))
            .expect("append-only session growth must keep cached historical sesno");
    assert_eq!(loaded_after_append.as_ref(), &roots);

    // Mismatched unit_types, owners_len, locations digest, or shrunken file must miss fail-closed.
    assert!(load_persisted_root_set_from_dir(&cache_dir, dbnum, &db_file, 443, &["EQUI".into()], &crate::model::root_set_cache::RootIndexKey::from(&index)).is_none());
    let mut wider = index.clone();
    wider.owners = Arc::new(BTreeMap::from([((1, 10), RefNo::new(16189, 0)), ((1, 11), RefNo::new(16189, 0))]));
    assert!(load_persisted_root_set_from_dir(&cache_dir, dbnum, &db_file, 443, &unit_types, &crate::model::root_set_cache::RootIndexKey::from(&wider)).is_none());
    let mut rewritten = index.clone();
    rewritten.locations = Arc::new(BTreeMap::from([((1, 10), (99, 12))]));
    assert!(load_persisted_root_set_from_dir(&cache_dir, dbnum, &db_file, 443, &unit_types, &crate::model::root_set_cache::RootIndexKey::from(&rewritten)).is_none());
    std::fs::write(&db_file, b"short").expect("truncate file");
    assert!(load_persisted_root_set_from_dir(&cache_dir, dbnum, &db_file, 443, &unit_types, &crate::model::root_set_cache::RootIndexKey::from(&index)).is_none());
}

/// （C2 / C8 / P4）的目标根时，`impact.touched.difference(&direct)` 会把它漏掉；`WindowRootSources::rigid_motion`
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
        closure: AffectedClosure { refnos: BTreeSet::from([(24384, 1), (24384, 10), (24384, 20)]), unreadable: Vec::new(), },
        target_owners: Default::default(),
        index_keys: 100,
        xgeometry_observed: 0,
        xgeometry_unreadable: 0,
        nested_roots: 0,
        duplicate_coverage_elements: 0,
        structural_connection: Default::default(),
        cable_endpoint: Default::default(),
        design_reference: Default::default(),
        changes: Default::default(),
        cache_stamp_refnos: BTreeSet::new(),
        type_changed_base_room_nouns: Vec::new(),
        panel_descendant_room_changes: Vec::new(),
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
    let make_sources = || {
        let mut sources = make_sources();
        sources.design_reference.enabled = true;
        sources
    };
    let baseline = make_sources();
    let impact = baseline.impact(&roots_s);
    let out = baseline.rigid_motion(&roots_s, &settled, &impact);
    assert_eq!(out.transform.keys().copied().collect::<Vec<_>>(), vec![r(10), r(20)]);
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
            impact.touched.difference(&sources.directly_touched(&roots_s)).count(),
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

#[test]
fn unit_publish_cascade_targets_are_the_regen_roots_some_open_cascade_points_at() {
    let roots_s = vec![persisted(10, "FRMW"), persisted(20, "FRMW"), persisted(30, "FRMW"),];
    let roots_t = vec![
        root(10, "FRMW", GenerationRootKind::Normal),
        root(20, "FRMW", GenerationRootKind::Normal),
        root(30, "FRMW", GenerationRootKind::Normal),
    ];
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
        closure: AffectedClosure { refnos: BTreeSet::from([(24384, 10), (24384, 20)]), unreadable: Vec::new(), },
        target_owners: Default::default(),
        index_keys: 100,
        xgeometry_observed: 0,
        xgeometry_unreadable: 0,
        nested_roots: 0,
        duplicate_coverage_elements: 0,
        structural_connection: Default::default(),
        cable_endpoint: Default::default(),
        design_reference: Default::default(),
        changes: Default::default(),
        cache_stamp_refnos: BTreeSet::new(),
        type_changed_base_room_nouns: Vec::new(),
        panel_descendant_room_changes: Vec::new(),
        timings: Default::default(),
        rigid: Default::default(),
        removed_units: Vec::new(),
    };
    let targets_of = |sources: &WindowRootSources| {
        let impact = sources.impact(&roots_s);
        let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
        sources.unit_publish_cascade_targets(&plan)
    };
    assert!(targets_of(&make_sources()).is_empty());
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
        assert_eq!(targets_of(&sources), vec![r(20).to_pdms_str()], "{label}: 根 20 既被直接命中、又是级联目标");
    }

    let mut sources = make_sources();
    sources.structural_connection.enabled = true;
    sources.structural_connection.far_end_roots.insert(r(30));
    sources.design_reference.enabled = true;
    sources.design_reference.referrer_roots.insert(r(10));
    assert_eq!(targets_of(&sources), vec![r(10).to_pdms_str(), r(30).to_pdms_str()], "按 regen（= roots_T）的顺序");
    let mut sources = make_sources();
    sources.structural_connection.enabled = false;
    sources.structural_connection.far_end_roots.insert(r(20));
    assert!(targets_of(&sources).is_empty(), "C2 关着：只有它认得的依赖不在名单里，这条规则罩不住");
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
        closure: AffectedClosure { refnos: BTreeSet::new(), unreadable: Vec::new(), },
        target_owners: Default::default(),
        index_keys: 0,
        xgeometry_observed: 0,
        xgeometry_unreadable: 0,
        nested_roots: 0,
        duplicate_coverage_elements: 0,
        structural_connection: Default::default(),
        cable_endpoint: Default::default(),
        design_reference: Default::default(),
        changes: Default::default(),
        cache_stamp_refnos: BTreeSet::new(),
        type_changed_base_room_nouns: Vec::new(),
        panel_descendant_room_changes: Vec::new(),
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
        crate::model::cross_db_handoff::elements_by_dbnum(sources.cross_db_cascade_elements()),
        BTreeMap::from([(8001, vec![support.to_string()])])
    );
    let foreign_beam = e3d_io::RefNo::new(24385, 99);
    sources.plan.foreign_targets.push(e3d_model::ForeignTarget {
        source: e3d_io::RefNo::new(24384, 12),
        target: foreign_beam,
        kind: e3d_model::ForeignTargetKind::JointBeam,
    });
    assert_eq!(
        crate::model::cross_db_handoff::elements_by_dbnum(sources.cross_db_cascade_elements()),
        BTreeMap::from([(8001, vec![support.to_string(), foreign_beam.to_string()])])
    );
    let planner = include_str!("../../window_root_plan.rs").replace("\r\n", "\n");
    let planner = planner
        .split_once("\n#[cfg(test)]\nmod tests")
        .expect("planner production half").0;
    assert!(
        planner.contains(
            "out.cross_db_elements = crate::model::cross_db_handoff::elements_by_dbnum(\n        sources.cross_db_cascade_elements(),\n    );"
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

/// 「基线 `None` ⇒ 提示 `None` ⇒ 分桶为空 ⇒ 执行体不叫」传下去，所以钉四处，缺一处就红：
/// ① 规划器（本文件）：`unit_publish_base_sesno` 只从 `model_unit_level_publish() ∧ 没退化` 得出，D10 名单
/// ② 提示（`manual_update.rs`）：生产代码里 `UnitPublishHint` 只在 `collect_unit_tasks` 里、且只在
///    `unit_publish_base_sesno.map(…)` 之下构造；合并工作单只搬已有的提示。行为也核一遍：基线 `None` 时
/// ③ 分流（`batch_worker.rs`）：`run_unit_worklist` 按 `unit_publish.is_some()` 分桶，桶空不叫
#[test]
fn switching_unit_level_publish_off_leaves_no_hint_and_never_reaches_the_executor() {
    // 三个文件行尾不一（本文件 CRLF），先归一；只看 `#[cfg(test)]` 之前的生产半边。
    let planner = include_str!("../../window_root_plan.rs").replace("\r\n", "\n");
    let planner = planner
        .split_once("\n#[cfg(test)]\nmod tests")
        .expect("planner production half").0;
    let hints = concat!(
        include_str!("../../../model_domain/unit_rollup.rs"),
        "\n",
        include_str!("../../../runtime_exec/batch_types.rs"),
        "\n",
        include_str!("../../../runtime_exec/manual_update/rollup.rs"),
        "\n",
        include_str!("../../../runtime_exec/manual_update/types.rs"),
        "\n",
        include_str!("../../../runtime_exec/manual_update.rs"),
    )
    .replace("\r\n", "\n");
    let hints = hints
        .split_once("\n#[cfg(test)]\nmod ")
        .expect("manual_update production half").0;
    let worker = [
        include_str!("../../../runtime_exec/task_context.rs"),
        include_str!("../../../runtime_exec/increment_host.rs"),
        include_str!("../../../../crates/aios-increment/src/failure.rs"),
        include_str!("../../../runtime_exec/batch_worker/runner.rs"),
        include_str!("../../../runtime_exec/batch_worker.rs"),
    ]
    .into_iter()
    .map(|src| src.split_once("\n#[cfg(test)]").map_or(src, |(prod, _)| prod))
    .collect::<Vec<_>>()
    .join("\n")
    .replace("\r\n", "\n");
    let worker = worker.as_str();
    // 顶层 fn 的正文：从签名起到第一个列 0 的 `}`。
    let top_level_fn = |source: &str, start: &str| -> String {
        let rest = source.split_once(start).expect(start).1;
        rest[..rest.find("\n}\n").expect("fn end")].to_owned()
    };
    let build = top_level_fn(planner, "pub(crate) async fn build_model_update_plan_from_window(");
    assert!(
        build.contains(
            "let unit_publish_base_sesno = (crate::options::model_unit_level_publish()\n        \
             && plan.degraded.is_none())\n    .then_some(base_sesno);"
        ),
        "基线只在开关开着且本窗没退化时带上"
    );
    assert!(build.contains("let unit_publish_no_model_only_roots = if unit_publish_base_sesno.is_some() {"), "D10 名单只在基线在时算");
    assert!(
        build.contains("out.unit_publish_base_sesno = unit_publish_base_sesno;")
            && build.contains("out.unit_publish_no_model_only_roots = unit_publish_no_model_only_roots;"),
        "两格原样搬进计划"
    );
    assert_eq!(planner.matches("unit_publish_base_sesno =").count(), 2, "本文件生产代码里给基线赋值的只有 `let` 与搬进计划那两处");
    assert_eq!(planner.matches(".unit_publish_no_model_only_roots =").count(), 1, "D10 名单只在搬进计划时赋一次");
    let collect = {
        let rest = planner.split_once("    pub fn collect(").expect("collect").1;
        &rest[..rest.find("\n    }\n").expect("collect end")]
    };
    assert!(collect.contains("let unit_level_enabled = crate::options::model_unit_level_publish()"), "为单元级收候选表也要开关开着");

    // ② 提示：生产代码里只有 `collect_unit_tasks` 在基线之下造 `UnitPublishHint`。
    assert_eq!(
        hints.matches("UnitPublishHint {").count()
            - hints.matches("pub struct UnitPublishHint {").count(),
        1,
        "生产代码里构造 UnitPublishHint 的只许有 collect_unit_tasks 一处（另一处是它的定义）"
    );
    assert!(
        hints.contains("unit_publish: unit_publish_base_sesno.map(|source_start_sesno| UnitPublishHint {"),
        "那一处必须挂在基线的 map 之下"
    );
    assert!(hints.contains("existing.unit_publish = None;"), "合并工作单遇到冲突必须撤销提示");
    let unit = DeliveryUnitSummary {
        root_refno: r(6).to_pdms_str(),
        noun: "BRAN".into(),
        will_generate: true,
        ..Default::default()
    };
    let named = vec![unit.root_refno.clone()];
    let off = crate::runtime_exec::manual_update::collect_unit_tasks(
        std::slice::from_ref(&unit),
        &[],
        7997,
        42,
        None,
        &named,
        &[],
    );
    assert_eq!(off.len(), 1);
    assert!(off[0].unit_publish.is_none(), "基线 None：D10 名单上的根也不带提示");
    let on = crate::runtime_exec::manual_update::collect_unit_tasks(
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
            Some(crate::runtime_exec::manual_update::UnitPublishHint { source_start_sesno: 41, no_model_only: true, })
        ),
        "基线 Some 才带提示——这条守卫不是空转"
    );
    assert!(
        build.contains(
            "let unit_publish_cascade_target_roots = if unit_publish_base_sesno.is_some() {"
        ) && build.contains("sources.unit_publish_cascade_targets(&plan)"),
        "级联目标根的名单只在基线在时、从三条级联的目标集算"
    );
    assert!(build.contains("out.unit_publish_cascade_target_roots = unit_publish_cascade_target_roots;"), "名单原样搬进计划");
    assert_eq!(planner.matches(".unit_publish_cascade_target_roots =").count(), 1, "级联目标根的名单只在搬进计划时赋一次");
    // 直接比较基线相同、只有级联名单不同的任务结果。
    let withheld = crate::runtime_exec::manual_update::collect_unit_tasks(
        std::slice::from_ref(&unit),
        &[],
        7997,
        42,
        Some(41),
        &[],
        &named,
    );
    assert!(withheld[0].unit_publish.is_none(), "级联目标名单上的根，基线在也不带提示");
    let worklist = top_level_fn(worker, "async fn run_unit_worklist(");
    let partition = worklist.find(".partition(|task| task.unit_publish.is_some());").expect("按 unit_publish 提示分桶");
    let guard = worklist.find("if !unit_tasks.is_empty() {").expect("桶空不进单元路");
    let call = worklist.find("run_unit_publish_units(").expect("单元路分流");
    assert!(partition < guard && guard < call, "分桶 → 判空 → 才叫 run_unit_publish_units，顺序不能乱");
    assert_eq!(worker.matches("run_unit_publish_units(").count(), 2, "run_unit_publish_units 只有定义与 run_unit_worklist 里那一次调用");
    assert_eq!(
        worker.matches("republish_roots_by_unit_delta_from_window(").count(),
        1,
        "单元级执行体的生产调用点只有 run_unit_publish_units 里那一处"
    );
    let stage = top_level_fn(worker, "async fn run_unit_publish_units(");
    assert!(stage.contains("republish_roots_by_unit_delta_from_window("), "那一处就在 run_unit_publish_units 里");
}

/// D1-a（开发计划 2026-09-15 S2 / ADR-066 D1 规则 3 补条）：P23 的 noun 自己挪位不算刚体锚点——
/// [`anchor_noun_exclusion`] 给 `Err`，原因带 `placement-derived`；三种形状（锚点即根 `HRPOST`、
#[test]
fn a_placement_derived_anchor_never_qualifies_for_rigid_motion() {
    use crate::model_domain::rigid_motion::{ CandidateKind, WindowCandidate, classify_transform_roots, };
    let refno = RefNo::new(24384, 7);
    for noun in ["HRPOST", "DOOR", "CTSUPP", "hrpost", " door "] {
        let reason = anchor_noun_exclusion(refno, noun).expect_err(noun);
        assert!(reason.contains("placement-derived") && reason.contains("P23"), "{noun}: {reason}");
    }
    for noun in [
        "EQUI", "BOX", "ZONE", "SCTN", "PANE", "WALL", "HANDRA", "BRAN", "PLOPEN", "FIXING",
    ] {
        assert_eq!(anchor_noun_exclusion(refno, noun), Ok(()), "{noun}");
    }
    assert!(anchor_noun_exclusion(refno, "CTSTRA").expect_err("CTSTRA").contains("cable tray"));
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
        &[anchor(10, "HRPOST", &[1]), anchor(21, "DOOR", &[20, 1]), anchor(30, "CTSUPP", &[1]), anchor(40, "EQUI", &[1]),],
        true,
    );
    assert_eq!(out.transform.keys().copied().collect::<Vec<_>>(), vec![r(40)], "只有普通设备的挪位走便宜路");
    let rejected: BTreeMap<RefnoEnum, String> = out.rejected.iter().cloned().collect();
    assert_eq!(rejected.keys().copied().collect::<Vec<_>>(), vec![r(10), r(20), r(30)]);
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
/// 必须被 `anchor_noun_exclusion` 拒绝、不得走刚体便宜路；非 P23 正向对照 `HANDRA` 照旧放行。
#[test]
fn evalat_force_rebuild_nouns_never_qualify_for_rigid_motion_while_handra_passes() {
    use crate::model_domain::rigid_motion::{ CandidateKind, WindowCandidate, classify_transform_roots, };
    let refno = RefNo::new(24384, 9);
    for noun in EVALAT_FORCE_REBUILD_NOUNS {
        let reason = anchor_noun_exclusion(refno, noun).expect_err(noun);
        assert!(reason.contains("EVALAT") && reason.contains("0x1022C679") && reason.contains(noun), "{noun}: {reason}");
        let lower = format!(" {} ", noun.to_ascii_lowercase());
        assert!(anchor_noun_exclusion(refno, &lower).is_err(), "{lower}");
    }
    assert_eq!(anchor_noun_exclusion(refno, "HANDRA"), Ok(()));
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
    assert_eq!(rejected.keys().copied().collect::<Vec<_>>(), vec![r(10), r(20), r(30), r(31), r(40)]);
    for (root_id, expected_noun) in [
        (10, "POHE"),
        (20, "POLYHE"),
        (30, "STRTWR"),
        (31, "STRTWR"),
        (40, "AIDGRO"),
    ] {
        let reason = &rejected[&r(root_id)];
        assert!(reason.contains("0x1022C679") && reason.contains(expected_noun), "root {root_id}: {reason}");
    }
}

/// NBOX 在 BOX 下（负体，noun 自己就判得出）、PLOPEN 在 PANE 下（非单元 + 属主消费成员，也命中规则 M）、
/// regen、原因原样进 `rejected`；同一批里 BOX 在 EQUI 下（单元在纯容器下）照旧走便宜路。
#[test]
fn a_consumed_member_anchor_regenerates_its_owner_unit() {
    use crate::model_domain::rigid_motion::{ CandidateKind, WindowCandidate, classify_transform_roots, };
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
    for (noun, owner) in [
        ("BOX", "TMPL"),
        ("NOZZ", "EQUI"),
        ("CTRAY", "CWAY"),
        ("FIXING", "SCTN"),
        ("SUBE", "EQUI"),
        ("ELCONN", "EQUI"),
        ("ZONE", "SITE"),
    ] {
        assert_eq!(anchor_owner_exclusion(refno, noun, r(1), owner), Ok(()), "{noun} under {owner}");
    }
    for noun in ["PANE", "GENSEC", "SCTN", "BPANEL", "sctn"] {
        assert!(is_structural_member_rule_m(noun), "{noun}");
    }
    for noun in ["WALL", "STWALL", "FLOOR", "EQUI", "ZONE", "STRU", "FRMW"] {
        assert!(!is_structural_member_rule_m(noun), "{noun}");
    }
    let reason = anchor_lineage_exclusion(refno, "FIXING", &lineage(&[(30, "SCTN"), (3, "FRMW"), (1, "STRU")]))
    .expect_err("FIXING under SCTN");
    assert!(reason.contains("structural member SCTN") && reason.contains("rule M"), "{reason}");
    // PAVE 在 PLOO（gb 0）在 PANE 下：老的「gb==1 容器之下」接不住，现在由 noun 自己那条接住。
    let reason = anchor_lineage_exclusion(refno, "PAVE", &lineage(&[(20, "PLOO"), (2, "PANE"), (1, "ZONE")]))
    .expect_err("PAVE under PLOO");
    assert!(reason.contains("profile/path data"), "{reason}");
    assert_eq!(anchor_lineage_exclusion(refno, "SCTN", &lineage(&[(3, "FRMW"), (1, "STRU")])), Ok(()));
    assert_eq!(anchor_lineage_exclusion(refno, "PANE", &lineage(&[(1, "ZONE")])), Ok(()));

    // 层级：ZONE 1 ─┬─ BOX 10（根）─── NBOX 11（挪位）
    //               ├─ PANE 20（根）─── PLOPEN 21（挪位）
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
    assert_eq!(out.transform.keys().copied().collect::<Vec<_>>(), vec![r(40)], "只有单元在纯容器下的挪位走便宜路");
    let rejected: BTreeMap<RefnoEnum, String> = out.rejected.iter().cloned().collect();
    let shapes = [(10, 11, "negative geometry"), (20, 21, "consumes its members"), (30, 31, "structural member SCTN"),];
    for (root_id, anchor_id, expect) in shapes {
        let reason = &rejected[&r(root_id)];
        assert!(reason.contains(expect) && reason.contains(&r(anchor_id).to_pdms_str()), "root {root_id}: {reason}");
    }
}

/// BOX 在 EQUI / SUBE 下、TMPL 在 ZONE 下同样放行。
#[test]
fn a_pure_container_anchor_still_qualifies() {
    use crate::model_domain::rigid_motion::{ CandidateKind, WindowCandidate, classify_transform_roots, };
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
        assert_eq!(anchor_lineage_exclusion(refno, noun, &lineage(&chain)), Ok(()), "{noun} under {chain:?}");
    }

    // 层级：ZONE 1（挪位）─┬─ EQUI 10（根）─── BOX 11
    //                      └─ PANE 20（根）
    let zone = WindowCandidate {
        refno: r(1),
        kind: CandidateKind::Anchor {
            delta: glam::DMat4::from_translation(glam::DVec3::new(0.0, 100.0, 0.0)),
            rigid: anchor_lineage_exclusion(RefNo::new(24384, 1), "ZONE", &lineage(&[(2, "SITE")])),
        },
        chain_t: vec![r(2)],
        chain_s: Vec::new(),
    };
    let roots = vec![root(10, "EQUI", GenerationRootKind::DeliveryUnit), root(20, "PANE", GenerationRootKind::DeliveryUnit),];
    let root_ancestors: BTreeMap<RefnoEnum, Vec<RefnoEnum>> = [10u32, 20]
        .iter()
        .map(|id| (r(*id), vec![r(1), r(2)]))
        .collect();
    let all: BTreeSet<RefnoEnum> = [r(10), r(20)].into_iter().collect();
    let out = classify_transform_roots(&roots, &root_ancestors, &all, &all, &BTreeSet::new(), None, &[zone], true);
    assert_eq!(out.rejected, Vec::new());
    assert_eq!(out.transform.keys().copied().collect::<Vec<_>>(), vec![r(10), r(20)], "挪 ZONE：名下两个安定根都随同一个锚点前移");
    for anchors in out.transform.values() {
        assert_eq!(anchors.len(), 1);
        assert_eq!(anchors[0].refno, r(1));
    }
}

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
    let mut cutter = facts_with(&[]);
    cutter.host_cutters.push((anchor, "FIXING"));
    let wall_datum = chain(&[(201, "PLDATU"), (202, "JLDATU"), (203, "WALL"), (204, "STRU"),]);
    let reason = anchor_subtree_exclusion(anchor, &wall_datum, &cutter).unwrap_err();
    assert!(reason.contains("host cutter owner WALL"), "{reason}");
    let above_the_wall = chain(&[(204, "STRU"), (205, "SITE")]);
    assert_eq!(anchor_subtree_exclusion(anchor, &above_the_wall, &cutter), Ok(()));
    // 锚点与墙之间隔着一只 FIXING：e3d-model 的收刀停在那只 FIXING，锚点这一支不归墙。
    let behind_a_fixing = chain(&[(208, "FIXING"), (203, "WALL")]);
    assert_eq!(anchor_subtree_exclusion(anchor, &behind_a_fixing, &cutter), Ok(()));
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
    assert_eq!(anchor_subtree_exclusion(anchor, &gensec_datum, &plain), Ok(()));
    let frame = chain(&[(204, "STRU"), (205, "SITE")]);
    let (beam, fixing) = (RefNo::new(24381, 300), RefNo::new(24381, 301));
    let mut leaving = facts_with(&[beam]);
    leaving.beam_joints.push((beam, "JOIE", fixing));
    let reason = anchor_subtree_exclusion(anchor, &frame, &leaving).unwrap_err();
    assert!(reason.contains("structural connection") && reason.contains("JOIE"), "{reason}");
    let mut consumed = facts_with(&[fixing]);
    consumed.joint_consumers.push((fixing, beam));
    let reason = anchor_subtree_exclusion(anchor, &frame, &consumed).unwrap_err();
    assert!(reason.contains("structural connection"), "{reason}");
    let mut closed = facts_with(&[beam, fixing]);
    closed.beam_joints.push((beam, "JOIE", fixing));
    closed.joint_consumers.push((fixing, beam));
    assert_eq!(anchor_subtree_exclusion(anchor, &frame, &closed), Ok(()));
    let elsewhere = RefNo::new(24384, 301);
    assert_ne!(anchor.dbno(), elsewhere.dbno(), "夹具前提：两个 refno 不同库");
    let mut cross_db = facts_with(&[beam]);
    cross_db.inside.insert((elsewhere.word0, elsewhere.word1));
    cross_db.beam_joints.push((beam, "JOIS", elsewhere));
    let reason = anchor_subtree_exclusion(anchor, &frame, &cross_db).unwrap_err();
    assert!(reason.contains("structural connection"), "{reason}");
    let mut truncated = facts_with(&[]);
    truncated.truncated = true;
    let reason = anchor_subtree_exclusion(anchor, &frame, &truncated).unwrap_err();
    assert!(reason.contains("not vetted"), "{reason}");
}

#[test]
fn subtree_exclusion_rejects_sctn_joints_cofi_and_fitting_host_cutters() {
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
    let frame = chain(&[(204, "STRU"), (205, "SITE")]);
    let sctn = RefNo::new(24381, 400);
    let sjoi = RefNo::new(24381, 401);
    let pjoi = RefNo::new(24381, 402);

    let mut sctn_leaving = facts_with(&[sctn]);
    sctn_leaving.beam_joints.push((sctn, "JOIS", sjoi));
    let reason = anchor_subtree_exclusion(anchor, &frame, &sctn_leaving).unwrap_err();
    assert!(reason.contains("structural connection") && reason.contains("JOIS"), "{reason}");

    let mut sjoi_leaving = facts_with(&[sjoi]);
    sjoi_leaving.joint_consumers.push((sjoi, sctn));
    let reason = anchor_subtree_exclusion(anchor, &frame, &sjoi_leaving).unwrap_err();
    assert!(reason.contains("structural connection"), "{reason}");

    let mut pjoi_leaving = facts_with(&[pjoi]);
    pjoi_leaving.joint_consumers.push((pjoi, sctn));
    let reason = anchor_subtree_exclusion(anchor, &frame, &pjoi_leaving).unwrap_err();
    assert!(reason.contains("structural connection"), "{reason}");

    let mut sctn_closed = facts_with(&[sctn, sjoi, pjoi]);
    sctn_closed.beam_joints.push((sctn, "JOIS", sjoi));
    sctn_closed.beam_joints.push((sctn, "JOIE", pjoi));
    sctn_closed.joint_consumers.push((sjoi, sctn));
    sctn_closed.joint_consumers.push((pjoi, sctn));
    assert_eq!(anchor_subtree_exclusion(anchor, &frame, &sctn_closed), Ok(()));

    let cmpf = RefNo::new(24381, 500);
    let cofi = RefNo::new(24381, 501);
    let mut cmpf_leaving = facts_with(&[cmpf]);
    cmpf_leaving.cofi_links.push((cmpf, "CFRA", cofi));
    let reason = anchor_subtree_exclusion(anchor, &frame, &cmpf_leaving).unwrap_err();
    assert!(reason.contains("structural connection") && reason.contains("CFRA"), "{reason}");

    let mut cofi_closed = facts_with(&[cmpf, cofi]);
    cofi_closed.cofi_links.push((cmpf, "CFRA", cofi));
    cofi_closed.cofi_links.push((cofi, "PFRE", cmpf));
    assert_eq!(anchor_subtree_exclusion(anchor, &frame, &cofi_closed), Ok(()));

    for (cutter_noun, host_noun) in [
        ("FITT", "STWALL"),
        ("CMFI", "STWALL"),
        ("SBFI", "STWALL"),
        ("PFIT", "FLOOR"),
        ("CMPF", "FLOOR"),
        ("SBFI", "FLOOR"),
        ("COFI", "FLOOR"),
    ] {
        let mut cutter = facts_with(&[]);
        cutter.fitting_cutters.push((anchor, cutter_noun, host_noun));
        let under_host = chain(&[(201, host_noun), (204, "STRU")]);
        let reason = anchor_subtree_exclusion(anchor, &under_host, &cutter).unwrap_err();
        assert!(reason.contains(host_noun), "{cutter_noun} under {host_noun}: {reason}");
        assert_eq!(anchor_subtree_exclusion(anchor, &frame, &cutter), Ok(()));
    }
}

#[test]
fn anchor_subtree_facts_extracts_sctn_joints_cofi_links_and_fitting_cutters() {
    use e3d_attlib::db1_hash;
    use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
    use e3d_io::record::descriptor::DescriptorValue;
    use e3d_io::record::template::TemplateProvider;
    use e3d_io::record::text::TextFormat;
    use e3d_io::write::RecordDraft;
    use e3d_io::write::record::pack_offset;

    const SOURCE_DB: u32 = 8000;
    const PAGE_WORDS: usize = 1024;
    const PAGE_BYTES: usize = PAGE_WORDS * 4;
    let rref = |n: u32| RefNo::new(SOURCE_DB | (1 << 13), n);
    let put = |page: &mut [u8], offset: usize, value: u32| {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let binaries = e3d_io::bundled_schema_root().join("e3d31/binaries");
    let mut provider =
        TemplateProvider::open(binaries.join("desvir.dat"), Some(db1_hash("DESI"))).expect("DESI template");

    let mut drafts = Vec::new();
    let mut draft_of = |n: u32, noun: &str, owner: RefNo, members: &[u32], attrs: &[(&str, DescriptorValue)]| {
        let template = provider.template_for(db1_hash(noun)).unwrap().unwrap();
        let mut d = RecordDraft::from_template(rref(n), owner, template).unwrap();
        for &m in members {
            d.push_member(rref(m));
        }
        for (attr, value) in attrs {
            d.set_attribute(template, db1_hash(attr), value, TextFormat::Detect).unwrap();
        }
        d
    };

    drafts.push(draft_of(1, "WORL", RefNo::new(0, 0), &[10, 20, 30, 40, 41, 50, 51], &[]));
    drafts.push(draft_of(2, "DBMETA", RefNo::new(0, 0), &[3], &[]));
    drafts.push(draft_of(3, "DBMDAT", rref(2), &[], &[]));
    drafts.push(draft_of(4, "MNUM", RefNo::new(0, 0), &[], &[]));

    drafts.push(draft_of(
        10,
        "SCTN",
        rref(1),
        &[22],
        &[
            ("JOIS", DescriptorValue::RefNo(rref(20))),
            ("JOIE", DescriptorValue::RefNo(rref(21))),
        ],
    ));
    drafts.push(draft_of(
        20,
        "SJOI",
        rref(1),
        &[],
        &[("CREF", DescriptorValue::RefNo(rref(10)))],
    ));
    drafts.push(draft_of(
        21,
        "PJOI",
        rref(1),
        &[],
        &[("CREF", DescriptorValue::RefNo(rref(10)))],
    ));
    drafts.push(draft_of(22, "FITT", rref(10), &[], &[]));
    drafts.push(draft_of(
        30,
        "CMPF",
        rref(1),
        &[],
        &[("CFRA", DescriptorValue::RefNoArray(vec![rref(40)]))],
    ));
    drafts.push(draft_of(
        40,
        "COFI",
        rref(1),
        &[],
        &[("PFRE", DescriptorValue::RefNo(rref(30)))],
    ));
    drafts.push(draft_of(
        41,
        "COFI",
        rref(1),
        &[],
        &[("PFRE", DescriptorValue::RefNo(rref(40)))],
    ));
    drafts.push(draft_of(
        50,
        "GENSEC",
        rref(1),
        &[],
        &[("JOIS", DescriptorValue::RefNo(rref(51)))],
    ));
    drafts.push(draft_of(
        51,
        "PJOI",
        rref(1),
        &[],
        &[("CREF", DescriptorValue::RefNo(rref(50)))],
    ));

    let dir = tempfile::tempdir().expect("tempdir");
    let db_file = dir.path().join("ams8000_0001");
    let count = drafts.len();
    let mut pages = vec![vec![0u8; PAGE_BYTES]; 3 + count];
    for (offset, value) in [
        (0x08, SOURCE_DB),
        (0x20, db1_hash("DESI")),
        (0x28, 1),
        (0x2c, 1),
        (0x30, 1),
        (0x34, PAGE_WORDS as u32),
        (0x38, rref(1).word0),
        (0x3c, rref(1).word1),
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

    let set = Arc::new(DbSet::with_attlib_file(binaries.join("attlib.dat")).expect("attlib"));
    set.add_db(DbFilePin {
        file: db_file.clone(),
        template: template_file_for(&binaries, "DESI").expect("DESI template"),
        db_type: Some("DESI".into()),
        sesno: Some(1),
    })
    .expect("pin DESI");

    let sctn_facts = anchor_subtree_facts(&set, rref(10)).expect("sctn facts");
    assert!(sctn_facts.beam_joints.contains(&(rref(10), "JOIS", rref(20))), "{sctn_facts:?}");
    assert!(sctn_facts.beam_joints.contains(&(rref(10), "JOIE", rref(21))), "{sctn_facts:?}");
    assert!(sctn_facts.fitting_cutters.contains(&(rref(22), "FITT", "STWALL")), "{sctn_facts:?}");

    let sjoi_facts = anchor_subtree_facts(&set, rref(20)).expect("sjoi facts");
    assert_eq!(sjoi_facts.joint_consumers, vec![(rref(20), rref(10))]);

    let pjoi_facts = anchor_subtree_facts(&set, rref(21)).expect("pjoi facts");
    assert_eq!(pjoi_facts.joint_consumers, vec![(rref(21), rref(10))]);

    let cmpf_facts = anchor_subtree_facts(&set, rref(30)).expect("cmpf facts");
    assert_eq!(cmpf_facts.cofi_links, vec![(rref(30), "CFRA", rref(40))]);
    assert!(cmpf_facts.fitting_cutters.contains(&(rref(30), "CMPF", "FLOOR")), "{cmpf_facts:?}");

    let cofi_facts = anchor_subtree_facts(&set, rref(40)).expect("cofi facts");
    assert_eq!(cofi_facts.cofi_links, vec![(rref(40), "PFRE", rref(30))]);
    assert!(cofi_facts.fitting_cutters.contains(&(rref(40), "COFI", "FLOOR")), "{cofi_facts:?}");

    let cofi_chain_facts = anchor_subtree_facts(&set, rref(41)).expect("2-hop cofi facts");
    assert!(cofi_chain_facts.cofi_links.contains(&(rref(41), "PFRE", rref(40))), "{cofi_chain_facts:?}");
    assert!(cofi_chain_facts.cofi_links.contains(&(rref(41), "PFRE", rref(30))), "{cofi_chain_facts:?}");

    let gensec_facts = anchor_subtree_facts(&set, rref(50)).expect("gensec pjoi facts");
    assert!(gensec_facts.beam_joints.contains(&(rref(50), "JOIS", rref(51))), "{gensec_facts:?}");

    let gensec_pjoi_facts = anchor_subtree_facts(&set, rref(51)).expect("pjoi gensec consumer");
    assert_eq!(gensec_pjoi_facts.joint_consumers, vec![(rref(51), rref(50))]);
}

#[test]
fn effective_increment_planner_has_no_legacy_read_route() {
    let source = include_str!("../../window_root_plan.rs");
    let dispatch = source
        .split_once("pub(crate) async fn build_effective_model_update_plan(")
        .expect("effective planner")
        .1
        .split_once("// ---- 未触根的「前移」：只剩回执（ADR-079）----")
        .expect("effective planner boundary").0;
    assert!(!dispatch.contains("direct_read_mode"));
    assert!(dispatch.contains("db_type.eq_ignore_ascii_case(\"DESI\")"));
    assert!(dispatch.contains("db_type.eq_ignore_ascii_case(\"CATA\")"));
    assert!(dispatch.contains("Ok(ModelUpdatePlan::default())"));
}

#[test]
fn derived_stale_unreadable_degrades_window_impact() {
    use crate::model_domain::cable_endpoint::CableEndpointCascade;
    use crate::model_domain::reverse_reference::DesignReferenceCascade;

    let design = DesignReferenceCascade::default();
    let cable = CableEndpointCascade::default();
    assert_eq!(combine_cascade_degraded_reasons(&design, &cable, &[], &[]), None);

    let incidents = vec![e3d_model::pipeline::Incident {
        refno: "24384/12".into(),
        noun: "BRAN".into(),
        detail: "unreadable base leave/arrive".into(),
    }];
    let combined = combine_cascade_degraded_reasons(&design, &cable, &incidents, &[])
        .expect("derived_stale_unreadable must degrade window");
    assert!(
        combined.contains("derived_stale_unreadable=1") && combined.contains("BRAN 24384/12"),
        "{combined}"
    );

    let mut impact = WindowImpact {
        closure_complete: true,
        ..Default::default()
    };
    impact.cascade_degraded = Some(combined);
    let reason = impact.degraded_reason().expect("WindowImpact must report degraded");
    assert!(reason.contains("derived_stale_unreadable=1"), "{reason}");
}

#[test]
fn reconcile_uncovered_removed_units_protects_live_roots_degrades_unknown_and_cleans_orphans() {
    // Case 1: 已删 BOX (26481) 的 S 端父根 EQUI (26480) 在 roots_t 中存活（原在 advance/lazy），
    // 不得下发 DeleteCleanup，应将其提升进 regen 并从 advance / lazy 移除。
    let mut plan = WindowRootPlan {
        advance: vec![r(26480), r(99)],
        lazy: vec![root(500, "BRAN", GenerationRootKind::DeliveryUnit)],
        ..Default::default()
    };
    let roots_t = vec![
        root(26480, "EQUI", GenerationRootKind::DeliveryUnit),
        root(500, "BRAN", GenerationRootKind::DeliveryUnit),
        root(99, "EQUI", GenerationRootKind::DeliveryUnit),
    ];
    let roots_s = vec![persisted(26480, "EQUI"), persisted(99, "EQUI")];
    let removed_live = vec![
        removed(26481, "BOX", &[26480, 24775]),
        removed(501, "FTUB", &[500, 24775]),
    ];
    let gap = uncovered_removed_units(&removed_live, &plan.delete, &plan.regen);
    let res = reconcile_uncovered_removed_units(&mut plan, &roots_t, &roots_s, &gap, &removed_live);
    assert_eq!(res.promoted_live_roots, vec![r(26480), r(500)]);
    assert!(res.scheduled_orphan_deletes.is_empty());
    assert!(res.degraded_unknown_ancestry.is_empty());
    assert!(plan.delete.is_empty(), "存活父根下的子件绝不能送入 DeleteCleanup");
    assert_eq!(ids(&plan.regen), vec![r(26480), r(500)]);
    assert_eq!(plan.advance, vec![r(99)]);
    assert!(plan.lazy.is_empty());

    // Case 2: ancestors_s 为空（属主链读挂），不得盲删，必须降级整窗并保留安全推进屏障。
    let mut plan_unknown = WindowRootPlan {
        advance: vec![r(99)],
        ..Default::default()
    };
    let removed_unknown = vec![removed(888, "BOX", &[])];
    let gap_unknown = uncovered_removed_units(&removed_unknown, &plan_unknown.delete, &plan_unknown.regen);
    let res_unknown = reconcile_uncovered_removed_units(
        &mut plan_unknown,
        &roots_t,
        &roots_s,
        &gap_unknown,
        &removed_unknown,
    );
    assert_eq!(res_unknown.degraded_unknown_ancestry, vec![r(888)]);
    assert!(plan_unknown.delete.is_empty());
    assert!(plan_unknown.degraded.as_deref().is_some_and(|s| s.contains("unreadable S-side ancestry")));
    assert!(plan_unknown.advance.is_empty());
    assert_eq!(ids(&plan_unknown.regen), vec![r(26480), r(99)]);

    // Case 3: ancestors_s 非空且均不在 roots_t（确认属主已亡），安全补发去重后的 DeleteCleanup。
    let mut plan_orphan = WindowRootPlan {
        delete: vec![persisted(10, "BRAN")],
        ..Default::default()
    };
    let removed_orphan = vec![
        removed(10, "BRAN", &[5]),
        removed(26481, "BOX", &[26480, 24775]),
    ];
    let roots_t_dead: Vec<GenerationRoot> = Vec::new();
    let gap_orphan = uncovered_removed_units(&removed_orphan, &plan_orphan.delete, &plan_orphan.regen);
    let res_orphan = reconcile_uncovered_removed_units(
        &mut plan_orphan,
        &roots_t_dead,
        &[],
        &gap_orphan,
        &removed_orphan,
    );
    assert_eq!(res_orphan.scheduled_orphan_deletes, vec![r(26481)]);
    let res_orphan_again = reconcile_uncovered_removed_units(
        &mut plan_orphan,
        &roots_t_dead,
        &[],
        &gap_orphan,
        &removed_orphan,
    );
    assert_eq!(res_orphan_again.scheduled_orphan_deletes, vec![r(26481)]);
    assert_eq!(plan_orphan.delete, vec![persisted(10, "BRAN"), persisted(26481, "BOX")]);

    let items = plan_orphan.work_items(8000, "DESI", 120);
    let del_targets: Vec<String> = items
        .into_iter()
        .filter(|it| it.action == ModelWorkAction::DeleteCleanup)
        .map(|it| it.target_refno)
        .collect();
    assert_eq!(del_targets, vec![r(10).to_pdms_str(), r(26481).to_pdms_str()]);
}

#[test]
fn unreadable_plan_notes_degrade_impact_while_foreign_and_cycle_notes_do_not() {
    use crate::model_domain::cable_endpoint::CableEndpointCascade;
    use crate::model_domain::reverse_reference::DesignReferenceCascade;

    for readable_fail in [
        "反向关节级联读挂，关节可能停在旧几何：io",
        "梁在 target 端读不出，端头负体可能停在旧刀口",
        "电缆反向引用表打开失败（dbno=8000）",
        "读取 STAREF/ENDREF 反向引用表失败",
        "电缆锚点 base 端反向引用查询失败",
    ] {
        assert!(is_unreadable_plan_note(readable_fail), "{readable_fail}");
    }
    assert!(!is_unreadable_plan_note("关节的 CREF 指到别的库（24385/9），单库窗重建不了"));
    assert!(!is_unreadable_plan_note("成员表回环（24384/1 子树级联遍历中二次到达），已跳过"));

    let design = DesignReferenceCascade::default();
    let cable = CableEndpointCascade::default();
    let benign_notes = vec![
        e3d_model::pipeline::Incident {
            refno: "24384/9".into(),
            noun: "FIXING".into(),
            detail: "关节的 CREF 指到别的库（24385/9），单库窗重建不了".into(),
        },
        e3d_model::pipeline::Incident {
            refno: "24384/10".into(),
            noun: "EQUI".into(),
            detail: "成员表回环，已跳过".into(),
        },
    ];
    assert_eq!(combine_cascade_degraded_reasons(&design, &cable, &[], &benign_notes), None);

    let bad_notes = vec![e3d_model::pipeline::Incident {
        refno: "24384/15".into(),
        noun: "PANE".into(),
        detail: "墙在 target 端读不出".into(),
    }];
    let combined = combine_cascade_degraded_reasons(&design, &cable, &[], &bad_notes)
        .expect("unreadable plan note must degrade window");
    assert!(combined.contains("plan_notes_unreadable=1") && combined.contains("PANE 24384/15"), "{combined}");
}

#[test]
fn find_pane_ancestor_in_index_distinguishes_pane_descendants_from_equi_and_handles_cycles() {
    let pane_hash = e3d_attlib::db1_hash("PANE");
    let equi_hash = e3d_attlib::db1_hash("EQUI");
    let ploo_hash = e3d_attlib::db1_hash("PLOO");
    let pave_hash = e3d_attlib::db1_hash("PAVE");
    let nbox_hash = e3d_attlib::db1_hash("NBOX");

    let e3d = |id: u32| refno_to_e3d(r(id));
    let k = |id: u32| (e3d(id).word0, e3d(id).word1);
    let idx = crate::model::source_inputs::SourceIndex {
        dbnum: 8000,
        db_type: "DESI".into(),
        roots: Vec::new(),
        owners: Arc::new(BTreeMap::from([
            (k(1), e3d(1)),
            (k(10), e3d(1)),
            (k(11), e3d(10)),
            (k(12), e3d(11)),
            (k(20), e3d(1)),
            (k(21), e3d(20)),
            // 显式制造 2-node 环以验证深度上限 16 安全终止。
            (k(30), e3d(31)),
            (k(31), e3d(30)),
        ])),
        locations: Arc::new(BTreeMap::new()),
        noun_hashes: Arc::new(HashMap::from([
            (k(10), pane_hash),
            (k(11), ploo_hash),
            (k(12), pave_hash),
            (k(20), equi_hash),
            (k(21), nbox_hash),
        ])),
    };

    assert_eq!(find_pane_ancestor_in_index(&idx, e3d(11), pane_hash), Some(e3d(10)));
    assert_eq!(find_pane_ancestor_in_index(&idx, e3d(12), pane_hash), Some(e3d(10)));
    assert_eq!(find_pane_ancestor_in_index(&idx, e3d(21), pane_hash), None);
    assert_eq!(find_pane_ancestor_in_index(&idx, e3d(30), pane_hash), None);
}

#[test]
fn plan_degraded_from_unknown_ancestry_blocks_rigid_motion_and_transform_units() {
    let roots_t = vec![root(10, "EQUI", GenerationRootKind::DeliveryUnit)];
    let roots_s = vec![persisted(10, "EQUI")];
    let settled = BTreeSet::from([r(10)]);
    let removed_unknown = vec![removed(888, "BOX", &[])];
    let sources = WindowRootSources {
        base_sesno: 100,
        target_sesno: 101,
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
            refnos: BTreeSet::from([(24384, 1), (24384, 10)]),
            unreadable: Vec::new(),
        },
        target_owners: Default::default(),
        index_keys: 100,
        xgeometry_observed: 0,
        xgeometry_unreadable: 0,
        nested_roots: 0,
        duplicate_coverage_elements: 0,
        structural_connection: Default::default(),
        cable_endpoint: Default::default(),
        design_reference: crate::model_domain::reverse_reference::DesignReferenceCascade {
            enabled: true,
            ..Default::default()
        },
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
            root_ancestors_t: BTreeMap::from([(r(10), vec![r(1)])]),
            notes: Vec::new(),
        },
        removed_units: removed_unknown.clone(),
        changes: Default::default(),
        cache_stamp_refnos: BTreeSet::new(),
        type_changed_base_room_nouns: Vec::new(),
        panel_descendant_room_changes: Vec::new(),
        timings: Default::default(),
    };
    let impact = sources.impact(&roots_s);
    assert_eq!(impact.degraded_reason(), None);

    let mut plan = plan_window_roots(&roots_t, &roots_s, &impact);
    let gap = uncovered_removed_units(&sources.removed_units, &plan.delete, &plan.regen);
    let res = reconcile_uncovered_removed_units(&mut plan, &roots_t, &roots_s, &gap, &removed_unknown);
    assert_eq!(res.degraded_unknown_ancestry, vec![r(888)]);
    assert!(plan.degraded.is_some());

    // 未传入 plan.degraded 时基线可走刚体前移（验证构造条件真实触发刚体）。
    let non_degraded_rigid = sources.rigid_motion(&roots_s, &settled, &impact);
    assert!(non_degraded_rigid.transform.contains_key(&r(10)));

    // 传入 plan.degraded 后必须全盘拒绝刚体前移，且 transform_units_for 兜底返回空表。
    let degraded_rigid =
        sources.rigid_motion_with_degraded(&roots_s, &settled, &impact, plan.degraded.as_deref());
    assert!(degraded_rigid.transform.is_empty(), "{:?}", degraded_rigid.transform);
    assert!(
        degraded_rigid
            .rejected
            .iter()
            .any(|(refno, reason)| *refno == r(10) && reason.contains("unreadable S-side ancestry")),
        "{:?}",
        degraded_rigid.rejected
    );
    assert!(
        transform_units_for(&plan, &non_degraded_rigid, 100).is_empty(),
        "transform_units_for 入口必须在 plan.degraded 为 Some 时兜底清空刚体提示"
    );
}

#[test]
fn stress_plan_window_roots_5000_roots_mixed_churn() {
    let started = std::time::Instant::now();

    let mut roots_t = Vec::with_capacity(5000);
    let mut roots_s = Vec::with_capacity(5000);
    let mut touched_ids = Vec::with_capacity(2500);

    for id in 1..=4000u32 {
        roots_t.push(root(id, "EQUI", GenerationRootKind::DeliveryUnit));
        roots_s.push(persisted(id, "EQUI"));
        if id <= 1500 {
            touched_ids.push(id);
        }
    }
    for id in 5001..=6000u32 {
        roots_t.push(root(id, "PIPE", GenerationRootKind::DeliveryUnit));
        touched_ids.push(id);
    }
    for id in 10001..=11000u32 {
        roots_s.push(persisted(id, "BRAN"));
    }

    let impact = impact(&touched_ids);
    let plan = plan_window_roots(&roots_t, &roots_s, &impact);

    assert_eq!(plan.regen.len(), 2500, "1500 modified + 1000 created");
    assert_eq!(plan.delete.len(), 1000, "1000 persisted missing at target");
    assert_eq!(plan.advance.len(), 2500, "2500 untouched settled roots");
    assert!(plan.lazy.is_empty());
    assert_eq!(plan.degraded, None);

    let mut removed_units = Vec::with_capacity(2000);
    for idx in 0..1995u32 {
        let anchor = if idx < 1000 { 10001 + idx } else { 1 + (idx - 1000) };
        removed_units.push(removed(30000 + idx, "BOX", &[anchor, 999_999]));
    }
    for orphan_idx in 0..5u32 {
        removed_units.push(removed(40000 + orphan_idx, "BOX", &[1501 + orphan_idx]));
    }

    let gap = uncovered_removed_units(&removed_units, &plan.delete, &plan.regen);
    let expected_gap: Vec<RefnoEnum> = (0..5u32).map(|i| r(40000 + i)).collect();
    assert_eq!(gap, expected_gap);

    let items = plan.work_items(8000, "DESI", 999);
    assert_eq!(items.len(), 3500, "2500 regen + 1000 delete cleanup items");

    let elapsed_ms = started.elapsed().as_millis();
    assert!(
        elapsed_ms < 5000,
        "plan_window_roots 5000-root churn regressed: {elapsed_ms} ms"
    );
    println!(
        "[stress_plan_window_roots_5000_roots_mixed_churn] regen={} delete={} advance={} gap={} elapsed_ms={elapsed_ms}",
        plan.regen.len(),
        plan.delete.len(),
        plan.advance.len(),
        gap.len(),
    );
}

#[test]
fn stress_nested_root_observation_large_hierarchy() {
    let started = std::time::Instant::now();
    let e3d = |id: u32| refno_to_e3d(r(id));
    let mut roots = Vec::with_capacity(4000);
    let mut owners = BTreeMap::new();

    let mut next_id = 1u32;
    for _group in 0..1000u32 {
        let outer_id = next_id;
        next_id += 1;
        roots.push(root(outer_id, "BRAN", GenerationRootKind::DeliveryUnit));
        owners.insert((e3d(outer_id).word0, e3d(outer_id).word1), e3d(outer_id));

        for _child in 0..3u32 {
            let child_id = next_id;
            next_id += 1;
            roots.push(root(child_id, "AIDTEX", GenerationRootKind::Normal));
            owners.insert((e3d(child_id).word0, e3d(child_id).word1), e3d(outer_id));

            for _leaf in 0..2u32 {
                let leaf_id = next_id;
                next_id += 1;
                owners.insert((e3d(leaf_id).word0, e3d(leaf_id).word1), e3d(child_id));
            }
        }
        for _direct_leaf in 0..2u32 {
            let leaf_id = next_id;
            next_id += 1;
            owners.insert((e3d(leaf_id).word0, e3d(leaf_id).word1), e3d(outer_id));
        }
    }

    let (nested_roots, duplicate_coverage_elements) = nested_root_observation(&roots, &owners);
    assert_eq!(nested_roots, 3000, "1000 outer * 3 nested AIDTEX roots");
    assert_eq!(
        duplicate_coverage_elements, 9000,
        "1000 outer * (3 nested AIDTEX + 6 leaf elements) = 9000 doubly covered elements"
    );

    let elapsed_ms = started.elapsed().as_millis();
    assert!(
        elapsed_ms < 5000,
        "nested_root_observation 12k hierarchy regressed: {elapsed_ms} ms"
    );
    println!(
        "[stress_nested_root_observation_large_hierarchy] roots={} owners={} nested_roots={} dup_leaves={} elapsed_ms={elapsed_ms}",
        roots.len(),
        owners.len(),
        nested_roots,
        duplicate_coverage_elements,
    );
}

#[test]
fn frozen_delivery_reparented_root_is_not_a_deleted_subtree() {
    let old = r(2);
    let live = [root(1, "BRAN", GenerationRootKind::DeliveryUnit)];
    let a = refno_to_e3d(old);
    let owners = BTreeMap::from([((a.word0,a.word1), refno_to_e3d(r(1)))]);
    let fallback = collect_fallback_stale_delete_targets(&live, &owners, &[], &[old], &[], &[]);
    assert!(fallback.is_empty());
    let mut plan = WindowRootPlan::default();
    carry_unsettled_generation(&[old].into_iter().collect(), &live, &mut plan);
    let transfers = reconcile_root_transfers(&mut plan, &live, &owners);
    assert_eq!(transfers.moved.get(&old), Some(&r(1)));
    assert!(transfers.unresolved.is_empty());
    assert!(plan.delete.is_empty(), "重挂成员不应按真实删除清理");
    assert!(plan.regen.iter().any(|g| g.root == r(1)), "新根必须覆盖重挂成员");
}

#[test]
fn frozen_delivery_owner_proof_protects_members_and_rejects_cycles_or_broken_chains() {
    let live = [root(1, "BRAN", GenerationRootKind::DeliveryUnit)];
    let old = [persisted(1,"BRAN"), persisted(2,"EQUI"), persisted(3,"BRAN")];
    let key = |n| refno_key(refno_to_e3d(r(n)));
    let owners = BTreeMap::from([
        (key(2), refno_to_e3d(r(4))), (key(4), refno_to_e3d(r(1))),
    ]);
    let mut plan = plan_window_roots(&live, &old, &impact(&[]));
    assert_eq!(plan.advance, [r(1)]);
    let result = reconcile_root_transfers(&mut plan, &live, &owners);
    assert_eq!(result.moved, BTreeMap::from([(r(2), r(1))]));
    assert_eq!(plan.delete, [persisted(3,"BRAN")]);
    assert!(plan.advance.is_empty() && plan.lazy.is_empty());
    assert_eq!(plan.regen, live);

    for bad in [BTreeMap::from([(key(2),refno_to_e3d(r(4)))]),
                BTreeMap::from([(key(2),refno_to_e3d(r(4))), (key(4),refno_to_e3d(r(2)))])] {
        let mut plan = plan_window_roots(&live, &old, &impact(&[]));
        let result = reconcile_root_transfers(&mut plan, &live, &bad);
        assert!(result.unresolved.contains(&r(2)));
        assert!(plan.degraded.is_some());
        assert_eq!(plan.regen, live);
        assert_eq!(plan.delete, [persisted(3,"BRAN")]);
    }
}

#[test]
fn cold_standalone_ownership_matches_warm_and_chasing_transfers() {
    let live = [root(1, "BRAN", GenerationRootKind::DeliveryUnit)];
    let old = refno_to_e3d(r(2));
    let owners = BTreeMap::from([
        (refno_key(old), refno_to_e3d(r(3))),
        (refno_key(refno_to_e3d(r(3))), refno_to_e3d(r(1))),
    ]);
    let cold = fallback_root_transfers(&live, &owners, &[], &[], &[r(2), r(2), r(4)]);
    assert_eq!(cold.moved, BTreeMap::from([(r(2), r(1))]));
    assert!(cold.unresolved.is_empty());
    assert_eq!(cold, fallback_root_transfers(&live, &owners, &[old], &[], &[]));
    assert_eq!(cold, fallback_root_transfers(&live, &owners, &[], &[r(2)], &[]));
}
