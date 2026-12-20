use super::*;
use crate::test_support::StubAttrs;
use aios_core::RefU64;
use serde::Deserialize;
use std::collections::HashMap;

fn bbox(refno: u64, noun: &str, min: [f32; 3], max: [f32; 3]) -> Item {
    Item { refno: RefU64(refno), noun: noun.to_string(), aabb: Aabb::new(min.into(), max.into()), bran_hint: None }
}

fn attrs() -> StubAttrs { StubAttrs::default() }

fn entries_of(items: &[Item]) -> Vec<Item> { items.to_vec() }

#[test]
fn pipe_too_close_to_wall_is_violation() {
    let rules = select_rules(Some(&["layout-001".to_string()])).0;
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "WALL", [90.0, 0.0, 0.0], [100.0, 10.0, 10.0]),
    ]);
    let result = evaluate(rules[0], &entries, &HashMap::new(), &attrs());
    assert_eq!(result.violation_total, 1);
    assert!((result.violations[0].measured_mm - 80.0).abs() < 1e-3);
}

#[test]
fn pipe_far_from_wall_passes() {
    let rules = select_rules(Some(&["layout-001".to_string()])).0;
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "WALL", [200.0, 0.0, 0.0], [210.0, 10.0, 10.0]),
    ]);
    let result = evaluate(rules[0], &entries, &HashMap::new(), &attrs());
    assert_eq!(result.violation_total, 0);
}

#[test]
fn pipe_pipe_excludes_same_bran_and_dedups() {
    let rules = select_rules(Some(&["layout-005".to_string()])).0;
    let bran_a = RefU64(9000);
    let bran_b = RefU64(9001);
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), bran_a);
    stub.brans.insert(RefU64(2), bran_a);
    stub.brans.insert(RefU64(3), bran_b);
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
        bbox(3, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
    ]);
    let result = evaluate(rules[0], &entries, &HashMap::new(), &stub);
    assert_eq!(result.violation_total, 2);
}

#[test]
fn unknown_rule_id_is_reported() {
    let (rules, unknown) = select_rules(Some(&["nope".to_string()]));
    assert!(rules.is_empty());
    assert_eq!(unknown, vec!["nope".to_string()]);
}

#[test]
fn empty_selection_runs_all_builtin() {
    let (rules, unknown) = select_rules(None);
    assert_eq!(rules.len(), RULES.len());
    assert!(unknown.is_empty());
}

#[test]
fn same_bran_touching_neighbor_does_not_mask_cross_bran_violation() {
    let rules = select_rules(Some(&["layout-005".to_string()])).0;
    let bran_a = RefU64(9000);
    let bran_b = RefU64(9001);
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), bran_a);
    stub.brans.insert(RefU64(2), bran_a);
    stub.brans.insert(RefU64(3), bran_b);
    let entries = entries_of(&[
        bbox(1, "ELBO", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "TUBE", [10.0, 0.0, 0.0], [20.0, 10.0, 10.0]),
        bbox(3, "TUBE", [0.0, 30.0, 0.0], [10.0, 40.0, 10.0]),
    ]);
    let result = evaluate(rules[0], &entries, &HashMap::new(), &stub);
    assert!(
        result.violations.iter().any(|v| {
            (v.source.refno == RefU64(1) && v.target.refno == RefU64(3))
                || (v.source.refno == RefU64(3) && v.target.refno == RefU64(1))
        }),
        "item 1 与跨 BRAN item 3（20mm < 50mm）必须检出，不能被 0mm 的同 BRAN 邻件 2 掩盖"
    );
}

#[test]
fn tube_union_target_excludes_its_own_bran_members() {
    let rules = select_rules(Some(&["layout-005".to_string()])).0;
    let bran_a = RefU64(9000);
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), bran_a);
    let entries = entries_of(&[bbox(1, "ELBO", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0])]);
    let mut tubes = HashMap::new();
    tubes.insert(bran_a, Aabb::new([0.0, 0.0, 0.0].into(), [50.0, 10.0, 10.0].into()));
    let result = evaluate(rules[0], &entries, &tubes, &stub);
    assert_eq!(result.violation_total, 0, "成员与其所属 BRAN 的 TUBI 并集盒属于同一管道，不应误报违规");
}

#[test]
fn hyd_001_1_bare_pipe_to_neighbor_flange_strict_gt_25mm() {
    let rule = select_rules(Some(&["hyd-001-1".to_string()])).0[0];
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), RefU64(9000));
    stub.brans.insert(RefU64(2), RefU64(9001));
    stub.brans.insert(RefU64(3), RefU64(9001));
    stub.attrs.insert((RefU64(1), "INSU"), "0".into());
    let eq_entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "FLAN", [35.0, 0.0, 0.0], [45.0, 10.0, 10.0]),
    ]);
    let eq_res = evaluate(rule, &eq_entries, &HashMap::new(), &stub);
    assert_eq!(eq_res.violation_total, 1);
    assert!((eq_res.violations[0].measured_mm - 25.0).abs() < 1e-3);
    assert_eq!(eq_res.violations[0].highlight_refnos.len(), 2);
    let ok_entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(3, "FLANGE", [40.0, 0.0, 0.0], [50.0, 10.0, 10.0]),
    ]);
    assert_eq!(evaluate(rule, &ok_entries, &HashMap::new(), &stub).violation_total, 0);
}

#[test]
fn hyd_001_2_insulation_expands_pipe_outer_surface_against_structure() {
    let rule = select_rules(Some(&["hyd-001-2".to_string()])).0[0];
    let bran_a = RefU64(9000);
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), bran_a);
    // 裸管距墙 120 mm（本可通过 >100 mm），但 BRAN 继承 30 mm 隔热层 → 有效净距 90 mm → 违规
    stub.attrs.insert((bran_a, "INSU"), "30mm".to_string());
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "COLU", [130.0, 0.0, 0.0], [150.0, 10.0, 10.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.violation_total, 1);
    assert!((res.violations[0].measured_mm - 90.0).abs() < 1e-3);

    // 无隔热层时 120 mm > 100 mm → 通过
    assert_eq!(evaluate(rule, &entries, &HashMap::new(), &attrs()).violation_total, 0);
}

#[test]
fn hyd_001_3_flange_to_structure_gt_50mm() {
    let rule = select_rules(Some(&["hyd-001-3".to_string()])).0[0];
    let bad = entries_of(&[
        bbox(1, "FLAN", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "BEAM", [60.0, 0.0, 0.0], [80.0, 10.0, 10.0]),
    ]);
    assert_eq!(evaluate(rule, &bad, &HashMap::new(), &attrs()).violation_total, 1);
    let ok = entries_of(&[
        bbox(1, "FLAN", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "BEAM", [61.0, 0.0, 0.0], [80.0, 10.0, 10.0]),
    ]);
    assert_eq!(evaluate(rule, &ok, &HashMap::new(), &attrs()).violation_total, 0);
}

#[test]
fn hyd_001_4_and_hyd_001_5_separate_bare_and_insulated_pipes() {
    let bare_rule = select_rules(Some(&["hyd-001-4".to_string()])).0[0];
    let insu_rule = select_rules(Some(&["hyd-001-5".to_string()])).0[0];
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), RefU64(9000));
    stub.brans.insert(RefU64(2), RefU64(9001));
    stub.attrs.insert((RefU64(1), "INSU"), "25".to_string());
    stub.attrs.insert((RefU64(2), "INSU"), "15".to_string());
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "TUBE", [90.0, 0.0, 0.0], [100.0, 10.0, 10.0]),
    ]);
    // hyd-001-4 只看裸管：两管均带隔热层，源集为 0，不误报
    let bare_res = evaluate(bare_rule, &entries, &HashMap::new(), &stub);
    assert_eq!(bare_res.source_items, 0);
    assert_eq!(bare_res.violation_total, 0);

    // hyd-001-5 看有隔热层管外表面净距：40 mm ≤ 50 mm → 1 条去重违规
    let insu_res = evaluate(insu_rule, &entries, &HashMap::new(), &stub);
    assert_eq!(insu_res.violation_total, 1);
    assert!((insu_res.violations[0].measured_mm - 40.0).abs() < 1e-3);
}

#[test]
fn hyd_002_1_and_hyd_002_2_weld_clearances_to_support_and_wall_floor() {
    let sup_rule = select_rules(Some(&["hyd-002-1".to_string()])).0[0];
    let wf_rule = select_rules(Some(&["hyd-002-2".to_string()])).0[0];
    let sup_entries = entries_of(&[
        bbox(1, "WELD", [0.0, 0.0, 0.0], [5.0, 5.0, 5.0]),
        bbox(2, "SUPP", [40.0, 0.0, 0.0], [50.0, 5.0, 5.0]), // 35 mm < 50 mm → 违规
        bbox(3, "WELD", [200.0, 0.0, 0.0], [205.0, 5.0, 5.0]),
        bbox(4, "HANG", [255.0, 0.0, 0.0], [265.0, 5.0, 5.0]), // 50 mm ≥ 50 mm → 通过
    ]);
    let sup_res = evaluate(sup_rule, &sup_entries, &HashMap::new(), &attrs());
    assert_eq!(sup_res.violation_total, 1);
    assert_eq!(sup_res.violations[0].source.refno, RefU64(1));
    let wf_entries = entries_of(&[
        bbox(1, "WELD", [0.0, 0.0, 0.0], [5.0, 5.0, 5.0]),
        bbox(2, "FLOOR", [80.0, 0.0, 0.0], [100.0, 5.0, 5.0]), // 75 mm < 100 mm → 违规
        bbox(3, "WELD", [300.0, 0.0, 0.0], [305.0, 5.0, 5.0]),
        bbox(4, "WALL", [405.0, 0.0, 0.0], [420.0, 5.0, 5.0]), // 100 mm ≥ 100 mm → 通过
    ]);
    let wf_res = evaluate(wf_rule, &wf_entries, &HashMap::new(), &attrs());
    assert_eq!(wf_res.violation_total, 1);
    assert_eq!(wf_res.violations[0].source.refno, RefU64(1));
    assert_eq!(wf_res.violations[0].target.refno, RefU64(2));
}

#[test]
fn parse_insulation_mm_handles_valid_and_invalid_values() {
    assert_eq!(parse_insulation_mm("30"), Some(30.0));
    assert_eq!(parse_insulation_mm(" 45.5mm "), Some(45.5));
    assert_eq!(parse_insulation_mm("0"), None);
    assert_eq!(parse_insulation_mm("NONE"), None);
    assert_eq!(parse_insulation_mm(""), None);
}

#[test]
fn hyd_003_1_valve_handwheel_clearance_strict_gt_100mm_and_deduped() {
    let rule = select_rules(Some(&["hyd-003-1".to_string()])).0[0];
    let bad = entries_of(&[
        bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(2, "VALV", [150.0, 0.0, 0.0], [200.0, 50.0, 50.0]), // 恰好 100 mm → 严格 ＞100 违规，去重 1 条
    ]);
    let res = evaluate(rule, &bad, &HashMap::new(), &attrs());
    assert_eq!(res.violation_total, 1);
    assert!((res.violations[0].measured_mm - 100.0).abs() < 1e-3);
    let ok = entries_of(&[
        bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(2, "VALV", [151.0, 0.0, 0.0], [200.0, 50.0, 50.0]), // 101 mm → 通过
    ]);
    assert_eq!(evaluate(rule, &ok, &HashMap::new(), &attrs()).violation_total, 0);
}

#[test]
fn hyd_004_1_sprinkler_cpk00492_to_wall_filters_by_item_code() {
    let rule = select_rules(Some(&["hyd-004-1".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/SPR-CPK00492-01".to_string());
    stub.attrs.insert((RefU64(2), "SPREF"), "/SPEC/cpk00492".to_string());
    stub.names.insert(RefU64(3), "/OTHER-INST-01".to_string());
    let entries = entries_of(&[
        bbox(1, "INST", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]), // 距墙 60 mm < 100 → 违规
        bbox(2, "PCOM", [0.0, 200.0, 0.0], [20.0, 220.0, 20.0]), // 距墙 120 mm ≥ 100 → 通过
        bbox(3, "INST", [60.0, 400.0, 0.0], [80.0, 420.0, 20.0]), // 非喷头 → 过滤掉
        bbox(10, "WALL", [80.0, -50.0, 0.0], [100.0, 100.0, 3000.0]),
        bbox(11, "WALL", [140.0, 150.0, 0.0], [160.0, 300.0, 3000.0]),
        bbox(12, "WALL", [100.0, 350.0, 0.0], [120.0, 450.0, 3000.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.source_items, 2);
    assert_eq!(res.violation_total, 1);
    assert_eq!(res.violations[0].source.refno, RefU64(1));
    assert!((res.violations[0].measured_mm - 60.0).abs() < 1e-3);
}

#[test]
fn hyd_004_2_sprinkler_to_upper_slab_checks_both_75_and_150_bounds() {
    let rule = select_rules(Some(&["hyd-004-2".to_string()])).0[0];
    let mut stub = attrs();
    for id in [1u64, 2, 3] {
        stub.names.insert(RefU64(id), format!("/CPK00492-{id}"));
    }
    // 上层楼板底 z = 3000，厚度 200（3000..3200）
    // 喷头 2 顶 z = 2900 → 距板底 100 mm ∈ [75, 150]（通过）
    let entries = entries_of(&[
        bbox(1, "INST", [0.0, 0.0, 2900.0], [50.0, 50.0, 2950.0]),
        bbox(2, "INST", [200.0, 0.0, 2850.0], [250.0, 50.0, 2900.0]),
        bbox(3, "INST", [400.0, 0.0, 2730.0], [450.0, 50.0, 2780.0]),
        bbox(10, "FLOOR", [-100.0, -100.0, 3000.0], [600.0, 200.0, 3200.0]),
        bbox(11, "FLOOR", [-100.0, -100.0, 0.0], [600.0, 200.0, 200.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.violation_total, 2);
    assert_eq!(res.violations[0].source.refno, RefU64(1));
    assert!((res.violations[0].measured_mm - 50.0).abs() < 1e-3);
    assert!((res.violations[0].margin_mm - (-25.0)).abs() < 1e-3);
    assert_eq!(res.violations[1].source.refno, RefU64(3));
    assert!((res.violations[1].measured_mm - 220.0).abs() < 1e-3);
    assert!((res.violations[1].margin_mm - 70.0).abs() < 1e-3);
}

#[test]
fn hyd_005_pipe_to_lower_floor_top_ignores_upper_ceiling_and_non_overlapping_slab() {
    let rule = select_rules(Some(&["hyd-005".to_string()])).0[0];
    // 下方楼板顶 z = 1000（800..1000），上方楼板底 z = 1350（1350..1550）
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 1150.0], [100.0, 50.0, 1200.0]),
        bbox(2, "TUBE", [200.0, 0.0, 1220.0], [300.0, 50.0, 1300.0]),
        bbox(3, "TUBE", [800.0, 0.0, 1050.0], [900.0, 50.0, 1100.0]),
        bbox(10, "FLOOR", [-100.0, -100.0, 800.0], [500.0, 200.0, 1000.0]),
        bbox(11, "FLOOR", [-100.0, -100.0, 1350.0], [500.0, 200.0, 1550.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &attrs());
    assert_eq!(res.violation_total, 1);
    assert_eq!(res.violations[0].source.refno, RefU64(1));
    assert_eq!(res.violations[0].target.refno, RefU64(10));
    assert!((res.violations[0].measured_mm - 150.0).abs() < 1e-3);
}

#[test]
fn hvac_005_battery_exhaust_grille_e_to_upper_slab_lte_100mm() {
    let rule = select_rules(Some(&["hvac-005".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1DVL-GRIL-E01".to_string());
    stub.names.insert(RefU64(2), "/1DVL-GRIL-E02".to_string());
    // 送风口名不含 E，即使 SPREF 含 "SPEC" 也不得误匹配
    stub.names.insert(RefU64(3), "/1DVL-GRIL-S01".to_string());
    stub.attrs.insert((RefU64(3), "SPREF"), "/SPEC/GRIL-SUPPLY".to_string());
    let entries = entries_of(&[
        bbox(1, "GRIL", [0.0, 0.0, 2820.0], [100.0, 100.0, 2920.0]), // 距上板底 80 mm ≤ 100 → 通过
        bbox(2, "GRIL", [200.0, 0.0, 2750.0], [300.0, 100.0, 2850.0]), // 距上板底 150 mm > 100 → 违规
        bbox(3, "GRIL", [400.0, 0.0, 2700.0], [500.0, 100.0, 2800.0]), // 非排风口 → 过滤
        bbox(10, "FLOOR", [-100.0, -100.0, 3000.0], [600.0, 200.0, 3200.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.source_items, 2);
    assert_eq!(res.violation_total, 1);
    assert_eq!(res.violations[0].source.refno, RefU64(2));
    assert!((res.violations[0].measured_mm - 150.0).abs() < 1e-3);
}

#[test]
fn hvac_007_fire_damper_wall_distance_accepts_175_and_225_flags_others() {
    let rule = select_rules(Some(&["hvac-007".to_string()])).0[0];
    let entries = entries_of(&[
        bbox(1, "DAMP", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]), // 距墙 175 mm → 通过
        bbox(10, "WALL", [225.0, -50.0, 0.0], [250.0, 100.0, 1000.0]),
        bbox(2, "DAMP", [0.0, 500.0, 0.0], [50.0, 550.0, 50.0]), // 距墙 225 mm → 通过
        bbox(11, "WALL", [275.0, 450.0, 0.0], [300.0, 600.0, 1000.0]),
        bbox(3, "DAMP", [0.0, 1000.0, 0.0], [50.0, 1050.0, 50.0]), // 距墙 200 mm ≠ 175/225 → 违规
        bbox(12, "WALL", [250.0, 950.0, 0.0], [275.0, 1100.0, 1000.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &attrs());
    assert_eq!(res.violation_total, 1);
    assert_eq!(res.violations[0].source.refno, RefU64(3));
    assert!((res.violations[0].measured_mm - 200.0).abs() < 1e-3);
}

#[test]
fn hvac_009_and_hvac_010_clearances_to_openings() {
    let damp_rule = select_rules(Some(&["hvac-009".to_string()])).0[0];
    let pipe_rule = select_rules(Some(&["hvac-010".to_string()])).0[0];
    let damp_entries = entries_of(&[
        bbox(1, "DAMP", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(2, "HOLE", [170.0, 0.0, 0.0], [200.0, 50.0, 50.0]), // 120 mm < 150 → 违规
        bbox(3, "DAMP", [0.0, 400.0, 0.0], [50.0, 450.0, 50.0]),
        bbox(4, "HOLE", [210.0, 400.0, 0.0], [240.0, 450.0, 50.0]), // 160 mm ≥ 150 → 通过
    ]);
    let damp_res = evaluate(damp_rule, &damp_entries, &HashMap::new(), &attrs());
    assert_eq!(damp_res.violation_total, 1);
    assert_eq!(damp_res.violations[0].source.refno, RefU64(1));
    let duct_entries = entries_of(&[
        bbox(1, "STRT", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(2, "OPEN", [130.0, 0.0, 0.0], [160.0, 50.0, 50.0]), // 80 mm < 100 → 违规
        bbox(3, "TUBE", [0.0, 400.0, 0.0], [50.0, 450.0, 50.0]),
        bbox(4, "OPEN", [160.0, 400.0, 0.0], [190.0, 450.0, 50.0]), // 110 mm ≥ 100 → 通过
    ]);
    let duct_res = evaluate(pipe_rule, &duct_entries, &HashMap::new(), &attrs());
    assert_eq!(duct_res.violation_total, 1);
    assert_eq!(duct_res.violations[0].source.refno, RefU64(1));
}

#[test]
fn hvac_012_014_015_fan_and_actuator_clearances_against_any_other_item() {
    let fan_rule = select_rules(Some(&["hvac-012".to_string()])).0[0];
    let vaf_rule = select_rules(Some(&["hvac-014".to_string()])).0[0];
    let vai_rule = select_rules(Some(&["hvac-015".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1DVL-ZV001".to_string());
    stub.names.insert(RefU64(2), "/1DVL-PUMP01".to_string()); // 非风机，过滤
    stub.names.insert(RefU64(3), "/1DVL-VAF-01".to_string());
    stub.names.insert(RefU64(4), "/1DVL-VAI-01".to_string());
    stub.brans.insert(RefU64(3), RefU64(8000));
    stub.brans.insert(RefU64(20), RefU64(8000)); // 与 VAF 同 BRAN 的风管，不误报
    let fan_entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 0.0], [200.0, 200.0, 200.0]),
        bbox(2, "EQUI", [0.0, 2000.0, 0.0], [200.0, 2200.0, 200.0]),
        bbox(10, "CTRAY", [800.0, 0.0, 0.0], [850.0, 200.0, 200.0]), // 距风机 600 mm < 800 → 违规
        bbox(11, "CTRAY", [300.0, 2000.0, 0.0], [350.0, 2200.0, 200.0]), // 距非风机 100 mm，不应触发
    ]);
    let fan_res = evaluate(fan_rule, &fan_entries, &HashMap::new(), &stub);
    assert_eq!(fan_res.source_items, 1);
    assert_eq!(fan_res.violation_total, 1);
    assert_eq!(fan_res.violations[0].target.refno, RefU64(10));
    let vaf_entries = entries_of(&[
        bbox(3, "DAMP", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
        bbox(20, "STRT", [100.0, 0.0, 0.0], [300.0, 100.0, 100.0]), // 同 BRAN 紧挨着（0 mm）→ 排除
        bbox(21, "COLU", [0.0, 350.0, 0.0], [100.0, 450.0, 100.0]), // 跨物项 250 mm < 350 → 违规
    ]);
    let vaf_res = evaluate(vaf_rule, &vaf_entries, &HashMap::new(), &stub);
    assert_eq!(vaf_res.violation_total, 1);
    assert_eq!(vaf_res.violations[0].target.refno, RefU64(21));
    let vai_entries = entries_of(&[
        bbox(4, "VALV", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
        bbox(22, "WALL", [0.0, 650.0, 0.0], [100.0, 750.0, 100.0]), // 550 mm < 700 → 违规
    ]);
    let vai_res = evaluate(vai_rule, &vai_entries, &HashMap::new(), &stub);
    assert_eq!(vai_res.violation_total, 1);
    assert_eq!(vai_res.violations[0].target.refno, RefU64(22));
}

#[test]
fn hvac_001_to_004_duct_flange_and_damper_clearances() {
    let r1 = select_rules(Some(&["hvac-001".to_string()])).0[0];
    let r2 = select_rules(Some(&["hvac-002".to_string()])).0[0];
    let r3 = select_rules(Some(&["hvac-003".to_string()])).0[0];
    let r4 = select_rules(Some(&["hvac-004".to_string()])).0[0];
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), RefU64(7000));
    stub.brans.insert(RefU64(2), RefU64(7001));
    stub.brans.insert(RefU64(3), RefU64(7000));

    // hvac-001: (1,3) 同 BRAN 0 mm 排除；(1,2) 与 (3,2) 跨 BRAN 净距均为 80 mm < 100 → 2 条去重违规
    let duct_entries = entries_of(&[
        bbox(1, "STRT", [0.0, 0.0, 0.0], [100.0, 50.0, 50.0]),
        bbox(3, "STRT", [100.0, 0.0, 0.0], [200.0, 50.0, 50.0]),
        bbox(2, "STRT", [0.0, 130.0, 0.0], [100.0, 180.0, 50.0]),
    ]);
    let r1_res = evaluate(r1, &duct_entries, &HashMap::new(), &stub);
    assert_eq!(r1_res.violation_total, 2);
    assert!(
        !r1_res.violations.iter().any(|v| {
            (v.source.refno == RefU64(1) && v.target.refno == RefU64(3))
                || (v.source.refno == RefU64(3) && v.target.refno == RefU64(1))
        }),
        "同 BRAN 邻段 (1,3) 不得报违规"
    );

    // hvac-002: 法兰距墙 40 mm < 50 违规，50 mm 通过
    let fl_wall = entries_of(&[
        bbox(1, "FLAN", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
        bbox(10, "WALL", [60.0, 0.0, 0.0], [80.0, 20.0, 20.0]),
    ]);
    assert_eq!(evaluate(r2, &fl_wall, &HashMap::new(), &attrs()).violation_total, 1);

    // hvac-003: 两法兰跨 BRAN 净距 20 mm < 25 违规（去重 1 条）
    let fl_fl = entries_of(&[
        bbox(1, "FLAN", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
        bbox(2, "FLANGE", [40.0, 0.0, 0.0], [60.0, 20.0, 20.0]),
    ]);
    assert_eq!(evaluate(r3, &fl_fl, &HashMap::new(), &stub).violation_total, 1);

    // hvac-004: 风阀距他物 70 mm < 100 违规，同 BRAN 风管排除
    let damp_entries = entries_of(&[
        bbox(1, "DAMP", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(3, "STRT", [50.0, 0.0, 0.0], [150.0, 50.0, 50.0]),
        bbox(20, "BEAM", [0.0, 120.0, 0.0], [50.0, 170.0, 50.0]),
    ]);
    let r4_res = evaluate(r4, &damp_entries, &HashMap::new(), &stub);
    assert_eq!(r4_res.violation_total, 1);
    assert_eq!(r4_res.violations[0].target.refno, RefU64(20));
}

#[test]
fn elec_062_cable_tray_flags_only_bare_high_temp_pipes_within_1000mm() {
    let rule = select_rules(Some(&["elec-062".to_string()])).0[0];
    let mut stub = attrs();
    stub.attrs.insert((RefU64(10), "INSU"), "0".into());
    stub.attrs.insert((RefU64(12), "INSU"), "0".into());
    // 管 10：无保温 + TEMP 85℃（继承自 BRAN），距桥架 600 mm < 1000 → 违规
    stub.brans.insert(RefU64(10), RefU64(9100));
    stub.attrs.insert((RefU64(9100), "TEMP"), "85℃".to_string());
    stub.attrs.insert((RefU64(11), "TEMP"), "90".to_string());
    stub.attrs.insert((RefU64(11), "INSU"), "40".to_string());
    stub.attrs.insert((RefU64(12), "TEMP"), "40C".to_string());
    let entries = entries_of(&[
        bbox(1, "CTRAY", [0.0, 0.0, 0.0], [100.0, 100.0, 50.0]),
        bbox(10, "TUBE", [700.0, 0.0, 0.0], [750.0, 100.0, 50.0]),
        bbox(11, "TUBE", [200.0, 0.0, 0.0], [250.0, 100.0, 50.0]),
        bbox(12, "TUBE", [150.0, 0.0, 0.0], [180.0, 100.0, 50.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.target_items, 1);
    assert_eq!(res.violation_total, 1);
    assert_eq!(res.violations[0].target.refno, RefU64(10));
    assert!((res.violations[0].measured_mm - 600.0).abs() < 1e-3);
}

#[test]
fn elec_039_and_elec_041_penetration_zzzl_clearance_and_height() {
    let clr_rule = select_rules(Some(&["elec-039".to_string()])).0[0];
    let hgt_rule = select_rules(Some(&["elec-041".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1RRA-ZZZL-001".to_string());
    stub.names.insert(RefU64(2), "/1RRA-ZZZL-002".to_string());

    // elec-039: 贯穿件 1 贴着穿过的 WALL（0 mm，应排除），旁边 500 mm 有 PIPE（<800 mm → 违规）
    let clr_entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 1200.0], [200.0, 200.0, 1400.0]),
        bbox(2, "EQUI", [0.0, 3000.0, 1800.0], [200.0, 3200.0, 2000.0]),
        bbox(10, "WALL", [-50.0, -50.0, 0.0], [250.0, 3500.0, 3000.0]),
        bbox(11, "TUBE", [700.0, 0.0, 1200.0], [750.0, 200.0, 1400.0]),
    ]);
    let clr_res = evaluate(clr_rule, &clr_entries, &HashMap::new(), &stub);
    assert_eq!(clr_res.violation_total, 1);
    assert_eq!(clr_res.violations[0].source.refno, RefU64(1));
    assert_eq!(clr_res.violations[0].target.refno, RefU64(11));

    // elec-041: 贯穿件 1 底 z=1200 距楼板顶 z=200 为 1000 mm < 1500 → 违规
    let hgt_entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 1200.0], [200.0, 200.0, 1400.0]),
        bbox(2, "EQUI", [0.0, 3000.0, 1800.0], [200.0, 3200.0, 2000.0]),
        bbox(20, "FLOOR", [-100.0, -100.0, 0.0], [500.0, 3500.0, 200.0]),
    ]);
    let hgt_res = evaluate(hgt_rule, &hgt_entries, &HashMap::new(), &stub);
    assert_eq!(hgt_res.violation_total, 1);
    assert_eq!(hgt_res.violations[0].source.refno, RefU64(1));
    assert!((hgt_res.violations[0].measured_mm - 1000.0).abs() < 1e-3);
}

#[test]
fn layout_002_003_004_flange_valve_and_pipe_upper_slab_clearances() {
    let r2 = select_rules(Some(&["layout-002".to_string()])).0[0];
    let r3 = select_rules(Some(&["layout-003".to_string()])).0[0];
    let r4 = select_rules(Some(&["layout-004".to_string()])).0[0];
    let fl_entries = entries_of(&[
        bbox(1, "FLAN", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
        bbox(10, "COLU", [60.0, 0.0, 0.0], [80.0, 20.0, 20.0]), // 40 mm < 50 → 违规
    ]);
    assert_eq!(evaluate(r2, &fl_entries, &HashMap::new(), &attrs()).violation_total, 1);
    let valv_entries = entries_of(&[
        bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(10, "WALL", [130.0, 0.0, 0.0], [150.0, 50.0, 50.0]), // 80 mm < 100 → 违规
    ]);
    assert_eq!(evaluate(r3, &valv_entries, &HashMap::new(), &attrs()).violation_total, 1);

    // layout-004: 管道顶 z=2750 距上板底 z=3000 为 250 mm < 300 → 违规；另一管顶 z=2650 为 350 mm ≥ 300 → 通过
    let pipe_slab = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 2650.0], [100.0, 50.0, 2750.0]),
        bbox(2, "TUBE", [200.0, 0.0, 2550.0], [300.0, 50.0, 2650.0]),
        bbox(10, "FLOOR", [-100.0, -100.0, 3000.0], [500.0, 200.0, 3200.0]),
    ]);
    let r4_res = evaluate(r4, &pipe_slab, &HashMap::new(), &attrs());
    assert_eq!(r4_res.violation_total, 1);
    assert_eq!(r4_res.violations[0].source.refno, RefU64(1));
}

#[test]
fn layout_006_007_008_kd_flange_valve_overhead_and_parallel_valves() {
    let r6 = select_rules(Some(&["layout-006".to_string()])).0[0];
    let r7 = select_rules(Some(&["layout-007".to_string()])).0[0];
    let r8 = select_rules(Some(&["layout-008".to_string()])).0[0];
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), RefU64(9000));
    stub.brans.insert(RefU64(2), RefU64(9000));
    stub.brans.insert(RefU64(3), RefU64(9000));
    stub.brans.insert(RefU64(10), RefU64(9001));
    stub.names.insert(RefU64(2), "/1PIPE-PCOM-KD01".to_string()); // PCOM 含 KD → 算法兰
    stub.names.insert(RefU64(3), "/1PIPE-PCOM-MISC".to_string()); // PCOM 不含 KD → 过滤
    let f_entries = entries_of(&[
        bbox(1, "FLAN", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
        bbox(2, "PCOM", [0.0, 100.0, 0.0], [20.0, 120.0, 20.0]),
        bbox(3, "PCOM", [0.0, 200.0, 0.0], [20.0, 220.0, 20.0]),
        bbox(10, "TUBE", [35.0, -10.0, 0.0], [55.0, 230.0, 20.0]), // 距 1/2/3 均为 15 mm < 25
    ]);
    let r6_res = evaluate(r6, &f_entries, &HashMap::new(), &stub);
    assert_eq!(r6_res.source_items, 2); // 1 (FLAN) 与 2 (KD PCOM)，3 被排除
    assert_eq!(r6_res.violation_total, 2);

    // layout-007: 阀门上方 60 mm 处有梁 (<100 → 违规)
    let v_up = entries_of(&[
        bbox(1, "VALV", [0.0, 0.0, 1000.0], [100.0, 100.0, 1100.0]),
        bbox(20, "BEAM", [0.0, 0.0, 1160.0], [100.0, 100.0, 1300.0]),
    ]);
    assert_eq!(evaluate(r7, &v_up, &HashMap::new(), &stub).violation_total, 1);

    // layout-008: 跨管两平行阀门相距 80 mm < 100 → 去重 1 条违规
    let v_pair = entries_of(&[
        bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(10, "VALV", [130.0, 0.0, 0.0], [180.0, 50.0, 50.0]),
    ]);
    assert_eq!(evaluate(r8, &v_pair, &HashMap::new(), &stub).violation_total, 1);
}

#[test]
fn elec_007_and_elec_008_cable_tray_ceiling_bottom_to_bottom_and_wall() {
    let r7 = select_rules(Some(&["elec-007".to_string()])).0[0];
    let r8 = select_rules(Some(&["elec-008".to_string()])).0[0];

    // elec-007: 上层楼板底 z=3000；
    let tray_slab = entries_of(&[
        bbox(1, "CTRAY", [0.0, 0.0, 2750.0], [200.0, 100.0, 2850.0]),
        bbox(2, "CTRAY", [300.0, 0.0, 2650.0], [500.0, 100.0, 2750.0]),
        bbox(10, "FLOOR", [-100.0, -100.0, 3000.0], [600.0, 200.0, 3200.0]),
    ]);
    let r7_res = evaluate(r7, &tray_slab, &HashMap::new(), &attrs());
    assert_eq!(r7_res.violation_total, 1);
    assert_eq!(r7_res.violations[0].source.refno, RefU64(1));
    assert!((r7_res.violations[0].measured_mm - 250.0).abs() < 1e-3);

    // elec-008: 桥架侧边距墙 30 mm < 50 违规，60 mm 通过
    let tray_wall = entries_of(&[
        bbox(1, "CTRAY", [0.0, 0.0, 0.0], [100.0, 100.0, 50.0]),
        bbox(10, "WALL", [130.0, -50.0, 0.0], [150.0, 150.0, 3000.0]),
        bbox(2, "CTRAY", [0.0, 500.0, 0.0], [100.0, 600.0, 50.0]),
        bbox(11, "WALL", [160.0, 450.0, 0.0], [180.0, 650.0, 3000.0]),
    ]);
    let r8_res = evaluate(r8, &tray_wall, &HashMap::new(), &attrs());
    assert_eq!(r8_res.violation_total, 1);
    assert_eq!(r8_res.violations[0].source.refno, RefU64(1));
}

#[test]
fn inst_013_to_016_sensor_and_switches_wall_or_upper_slab_ignores_lower_floor() {
    let cases = [
        ("inst-013", "MZ", 200.0f32, 320.0f32),
        ("inst-014", "SZ", 200.0f32, 260.0f32),
        ("inst-015", "SD", 250.0f32, 310.0f32),
        ("inst-016", "ST", 250.0f32, 310.0f32),
    ];
    for (rule_id, kw, bad_gap, ok_gap) in cases {
        let rule = select_rules(Some(&[rule_id.to_string()])).0[0];
        let mut stub = attrs();
        stub.names.insert(RefU64(1), format!("/1HVAC-{kw}01"));
        stub.names.insert(RefU64(2), format!("/1HVAC-{kw}02"));
        stub.names.insert(RefU64(3), "/1HVAC-OTHER03".to_string()); // 非关键字应过滤
        stub.names.insert(RefU64(4), format!("/1HVAC-{kw}04"));
        let entries = entries_of(&[
            // 1: 距墙 bad_gap → 违规
            bbox(1, "EQUI", [0.0, 0.0, 1000.0], [50.0, 50.0, 1050.0]),
            bbox(10, "WALL", [50.0 + bad_gap, -50.0, 0.0], [70.0 + bad_gap, 150.0, 3000.0]),
            // 2: 距墙 ok_gap 且下方仅 100 mm 有地面楼板（下方楼板不计入上层楼板底）→ 通过
            bbox(2, "EQUI", [1000.0, 0.0, 1000.0], [1050.0, 50.0, 1050.0]),
            bbox(11, "WALL", [1050.0 + ok_gap, -50.0, 0.0], [1070.0 + ok_gap, 150.0, 3000.0]),
            bbox(12, "FLOOR", [900.0, -100.0, 800.0], [1200.0, 200.0, 900.0]),
            bbox(3, "EQUI", [0.0, 500.0, 1000.0], [50.0, 550.0, 1050.0]),
            bbox(13, "WALL", [60.0, 450.0, 0.0], [80.0, 600.0, 3000.0]),
            bbox(4, "EQUI", [2000.0, 0.0, 2500.0], [2050.0, 50.0, 2550.0]),
            bbox(14, "FLOOR", [1900.0, -100.0, 2550.0 + bad_gap], [2200.0, 200.0, 2750.0 + bad_gap]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.source_items, 3, "{rule_id} 应只命中含 {kw} 的 3 个设备");
        assert_eq!(res.violation_total, 2, "{rule_id} 应报 1(近墙) 与 4(近上层板底)");
        let src_ids: HashSet<RefU64> = res.violations.iter().map(|v| v.source.refno).collect();
        assert!(src_ids.contains(&RefU64(1)));
        assert!(src_ids.contains(&RefU64(4)));
    }
}

#[test]
fn inst_017_capillary_temp_switch_inst_st_to_wall_or_upper_slab() {
    let rule = select_rules(Some(&["inst-017".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1HVAC-ST01".to_string());
    stub.names.insert(RefU64(2), "/1HVAC-ST02".to_string());
    stub.names.insert(RefU64(3), "/1HVAC-ST03".to_string()); // EQUI 不属于 inst-017 (INST)
    let entries = entries_of(&[
        bbox(1, "INST", [0.0, 0.0, 1000.0], [40.0, 40.0, 1040.0]),
        bbox(10, "WALL", [160.0, -50.0, 0.0], [180.0, 150.0, 3000.0]), // 120 mm < 150 → 违规
        bbox(2, "INST", [500.0, 0.0, 1000.0], [540.0, 40.0, 1040.0]),
        bbox(11, "WALL", [700.0, -50.0, 0.0], [720.0, 150.0, 3000.0]), // 160 mm ≥ 150 → 通过
        bbox(3, "EQUI", [1000.0, 0.0, 1000.0], [1040.0, 40.0, 1040.0]),
        bbox(12, "WALL", [1050.0, -50.0, 0.0], [1070.0, 150.0, 3000.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.source_items, 2);
    assert_eq!(res.violation_total, 1);
    assert_eq!(res.violations[0].source.refno, RefU64(1));
}

#[test]
fn inst_018_duct_temp_sensor_mt_dynamic_insertion_depth_plus_50mm() {
    let rule = select_rules(Some(&["inst-018".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1HVAC-MT01".to_string());
    stub.names.insert(RefU64(2), "/1HVAC-MT02".to_string());
    stub.names.insert(RefU64(3), "/1HVAC-MT03".to_string());
    stub.names.insert(RefU64(4), "/1HVAC-MT04".to_string());
    stub.attrs.insert((RefU64(1), "INSDEPTH"), "250mm".to_string());
    stub.attrs.insert((RefU64(2), "INSDEPTH"), "250".to_string());
    let entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 1000.0], [50.0, 50.0, 1050.0]),
        bbox(10, "WALL", [330.0, -50.0, 0.0], [350.0, 150.0, 3000.0]), // 280 < 300 → 违规
        bbox(2, "EQUI", [1000.0, 0.0, 1000.0], [1050.0, 50.0, 1050.0]),
        bbox(11, "WALL", [1360.0, -50.0, 0.0], [1380.0, 150.0, 3000.0]), // 310 ≥ 300 → 通过
        bbox(3, "EQUI", [2000.0, 0.0, 1000.0], [2200.0, 50.0, 1050.0]),  // 轴长 200 → 阈值 250
        bbox(12, "WALL", [2440.0, -50.0, 0.0], [2460.0, 150.0, 3000.0]), // 240 < 250 → 违规
        bbox(4, "EQUI", [3000.0, 0.0, 1000.0], [3200.0, 50.0, 1050.0]),  // 轴长 200 → 阈值 250
        bbox(13, "WALL", [3460.0, -50.0, 0.0], [3480.0, 150.0, 3000.0]), // 260 ≥ 250 → 通过
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.violation_total, 2);
    let v3 = res
        .violations
        .iter()
        .find(|v| v.source.refno == RefU64(3))
        .unwrap();
    let v1 = res
        .violations
        .iter()
        .find(|v| v.source.refno == RefU64(1))
        .unwrap();
    assert!((v1.threshold_mm - 300.0).abs() < 1e-3);
    assert!((v1.measured_mm - 280.0).abs() < 1e-3);
    assert!((v3.threshold_mm - 250.0).abs() < 1e-3);
    assert!((v3.measured_mm - 240.0).abs() < 1e-3);
}

#[test]
fn inst_019_r134a_leak_detector_mz_height_above_floor_lte_500mm() {
    let rule = select_rules(Some(&["inst-019".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1R134A-MZ01".to_string());
    stub.names.insert(RefU64(2), "/1R134A-MZ02".to_string());
    let entries = entries_of(&[
        // 1: 距地面 400 mm ≤ 500 → 通过
        bbox(1, "EQUI", [0.0, 0.0, 400.0], [50.0, 50.0, 450.0]),
        bbox(2, "EQUI", [300.0, 0.0, 800.0], [350.0, 50.0, 850.0]),
        // 地面楼板（顶面 z=0）与上层天花板（底面 z=3000，应被忽略）
        bbox(10, "FLOOR", [-100.0, -100.0, -200.0], [500.0, 200.0, 0.0]),
        bbox(11, "FLOOR", [-100.0, -100.0, 3000.0], [500.0, 200.0, 3200.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.violation_total, 1);
    assert_eq!(res.violations[0].source.refno, RefU64(2));
    assert!((res.violations[0].measured_mm - 800.0).abs() < 1e-3);
}

#[test]
fn layout_019_actuator_valve_and_remote_yc_clearance_200mm() {
    let rule = select_rules(Some(&["layout-019".to_string()])).0[0];
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), RefU64(8100));
    stub.brans.insert(RefU64(10), RefU64(8100)); // 与阀门同 BRAN 紧挨着的管，应排除
    stub.names.insert(RefU64(2), "/1VALV-YC-01".to_string()); // QUIP 远传 -YC
    stub.names.insert(RefU64(3), "/1VALV-YC-02".to_string()); // EQUI 远传 -YC
    stub.names.insert(RefU64(4), "/1PUMP-01".to_string()); // 普通设备无 -YC → 过滤
    let entries = entries_of(&[
        // 1: VALV 紧贴同 BRAN 管（排除），距柱 150 mm < 200 → 违规
        bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(10, "TUBE", [50.0, 0.0, 0.0], [200.0, 50.0, 50.0]),
        bbox(11, "COLU", [0.0, 200.0, 0.0], [50.0, 250.0, 50.0]),
        // 2: QUIP 名含 -YC，距墙 120 mm < 200 → 违规
        bbox(2, "QUIP", [1000.0, 0.0, 0.0], [1050.0, 50.0, 50.0]),
        bbox(12, "WALL", [1170.0, -50.0, 0.0], [1190.0, 100.0, 3000.0]),
        // 3: EQUI 名含 -YC，距墙 220 mm ≥ 200 → 通过
        bbox(3, "EQUI", [2000.0, 0.0, 0.0], [2050.0, 50.0, 50.0]),
        bbox(13, "WALL", [2270.0, -50.0, 0.0], [2290.0, 100.0, 3000.0]),
        // 4: 普通 EQUI 无 -YC，即使距墙 50 mm 也不参与
        bbox(4, "EQUI", [3000.0, 0.0, 0.0], [3050.0, 50.0, 50.0]),
        bbox(14, "WALL", [3100.0, -50.0, 0.0], [3120.0, 100.0, 3000.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.source_items, 3);
    assert_eq!(res.violation_total, 2);
    let src_ids: HashSet<RefU64> = res.violations.iter().map(|v| v.source.refno).collect();
    assert!(src_ids.contains(&RefU64(1)));
    assert!(src_ids.contains(&RefU64(2)));
}

#[test]
fn layout_022_to_025_olet_instrument_nozzle_directed_space_and_dynamic_l1() {
    let r22 = select_rules(Some(&["layout-022".to_string()])).0[0];
    let r23 = select_rules(Some(&["layout-023".to_string()])).0[0];
    let r24 = select_rules(Some(&["layout-024".to_string()])).0[0];
    let r25 = select_rules(Some(&["layout-025".to_string()])).0[0];
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), RefU64(8200));
    stub.brans.insert(RefU64(10), RefU64(8200)); // 同 BRAN 主管，应排除
    stub.attrs.insert((RefU64(1), ":YKSX"), "1RCP001LT".to_string());
    stub.attrs.insert((RefU64(1), "L1"), "200mm".to_string());
    stub.attrs.insert((RefU64(1), "P1"), "0,0,1000".to_string());
    stub.attrs.insert((RefU64(1), "P2"), "100,0,1000".to_string());
    stub.attrs.insert((RefU64(2), ":YKSX"), "1RCP002LT".to_string());
    stub.attrs.insert((RefU64(2), "L1"), "200".to_string());
    stub.attrs.insert((RefU64(2), "P1"), "0,1000,1000".to_string());
    stub.attrs.insert((RefU64(2), "P2"), "100,1000,1000".to_string());

    // OLET 4: ST 温度开关管座（无冒号 YKSX），45° 斜向 P1→P2，INSDEPTH=100 → 阈值 267 mm
    stub.attrs.insert((RefU64(4), "YKSX"), "1RCP004ST".to_string());
    stub.attrs.insert((RefU64(4), "INSDEPTH"), "100".to_string());
    stub.attrs.insert((RefU64(4), "P1"), "0,0,0".to_string());
    stub.attrs.insert((RefU64(4), "P2"), "100,0,100".to_string());

    // OLET 5/6: YT 试验仪表管座，缺省 L1 回退包围盒最大轴长 100 → 阈值 100 + 277 = 377 mm，默认 +Z
    stub.attrs.insert((RefU64(5), ":YKSX"), "1RCP005YT".to_string());
    stub.attrs.insert((RefU64(6), ":YKSX"), "1RCP006YT".to_string());

    // 1) LT（layout-022 / layout-023）
    let lt_entries = entries_of(&[
        bbox(1, "OLET", [0.0, 0.0, 1000.0], [50.0, 50.0, 1050.0]),
        bbox(10, "TUBE", [-20.0, 0.0, 1000.0], [0.0, 50.0, 1050.0]), // 同 BRAN 贴背面 → 排除
        bbox(11, "BEAM", [0.0, 0.0, 1150.0], [50.0, 50.0, 1250.0]), // 正上方 +Z 仅 100 mm，但不在 +X 走廊内 → 忽略
        bbox(12, "WALL", [-100.0, 0.0, 1000.0], [-50.0, 50.0, 1050.0]), // 背面 -X → 忽略
        bbox(13, "COLU", [350.0, 0.0, 1000.0], [400.0, 50.0, 1050.0]), // 前方 +X 距 300 mm < 367 → 违规
        bbox(2, "OLET", [0.0, 1000.0, 1000.0], [50.0, 1050.0, 1050.0]),
        bbox(14, "COLU", [450.0, 1000.0, 1000.0], [500.0, 1050.0, 1050.0]), // 前方 +X 距 400 mm ≥ 367 → 通过
        bbox(3, "OLET", [0.0, 2000.0, 1000.0], [50.0, 2050.0, 1050.0]),
        bbox(15, "COLU", [60.0, 2000.0, 1000.0], [100.0, 2050.0, 1050.0]), // 非仪表管座 → 过滤
        bbox(4, "OLET", [0.0, 3000.0, 0.0], [20.0, 3020.0, 20.0]),         // ST 不属于 LT
    ]);
    for lt_rule in [r22, r23] {
        let res = evaluate(lt_rule, &lt_entries, &HashMap::new(), &stub);
        assert_eq!(res.source_items, 2);
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].source.refno, RefU64(1));
        assert_eq!(res.violations[0].target.refno, RefU64(13));
        assert!((res.violations[0].measured_mm - 300.0).abs() < 1e-3);
        assert!((res.violations[0].threshold_mm - 367.0).abs() < 1e-3);
    }

    // 2) ST（layout-024）：45° 斜向净距 100*√2 ≈ 141.42 mm < 267 mm → 违规
    let st_entries = entries_of(&[
        bbox(4, "OLET", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
        bbox(20, "BEAM", [120.0, 0.0, 120.0], [140.0, 20.0, 140.0]),
        bbox(1, "OLET", [0.0, 500.0, 0.0], [20.0, 520.0, 20.0]), // LT 不属于 ST
    ]);
    let st_res = evaluate(r24, &st_entries, &HashMap::new(), &stub);
    assert_eq!(st_res.source_items, 1);
    assert_eq!(st_res.violation_total, 1);
    assert!((st_res.violations[0].measured_mm - 141.42136).abs() < 0.05);
    assert!((st_res.violations[0].threshold_mm - 267.0).abs() < 1e-3);

    // 3) YT（layout-025）：缺省 L1 回退包围盒最大轴长 100 → 阈值 100 + 277 = 377 mm，默认 +Z
    let yt_entries = entries_of(&[
        bbox(5, "OLET", [0.0, 0.0, 1000.0], [50.0, 50.0, 1100.0]), // 轴长 100，上方 350 mm < 377 → 违规
        bbox(30, "FLOOR", [-50.0, -50.0, 1450.0], [100.0, 100.0, 1600.0]),
        bbox(6, "OLET", [500.0, 0.0, 1000.0], [550.0, 50.0, 1100.0]), // 上方 400 mm ≥ 377 → 通过
        bbox(31, "FLOOR", [450.0, -50.0, 1500.0], [600.0, 100.0, 1650.0]),
    ]);
    let yt_res = evaluate(r25, &yt_entries, &HashMap::new(), &stub);
    assert_eq!(yt_res.source_items, 2);
    assert_eq!(yt_res.violation_total, 1);
    assert_eq!(yt_res.violations[0].source.refno, RefU64(5));
    assert!((yt_res.violations[0].measured_mm - 350.0).abs() < 1e-3);
    assert!((yt_res.violations[0].threshold_mm - 377.0).abs() < 1e-3);
}

#[test]
fn elec_001_and_elec_002_cable_tray_parallel_and_crossing_insulated_pipes() {
    let r1 = select_rules(Some(&["elec-001".to_string()])).0[0];
    let r2 = select_rules(Some(&["elec-002".to_string()])).0[0];
    let mut stub = attrs();
    // 管 10：平行高温保温管（INSU=50, TEMP=120℃），外表面距桥架 1 为 250 mm < 500 → elec-001 违规
    stub.attrs.insert((RefU64(10), "INSU"), "50mm".to_string());
    stub.attrs.insert((RefU64(10), "TEMP"), "120℃".to_string());
    // 管 11：平行低温保温管（TEMP=40℃ < 60℃）→ 不属高温管，elec-001 忽略
    stub.attrs.insert((RefU64(11), "INSU"), "50".to_string());
    stub.attrs.insert((RefU64(11), "TEMP"), "40".to_string());
    // 管 12：正交（90° > 5°）高温保温管，在桥架 1 上方外表面竖向净距 200 mm → elec-001 忽略、elec-002 违规
    stub.attrs.insert((RefU64(12), "INSU"), "50".to_string());
    stub.attrs.insert((RefU64(12), "TEMP"), "120".to_string());
    stub.attrs.insert((RefU64(13), "INSU"), "50".to_string());
    stub.attrs.insert((RefU64(13), "TEMP"), "120".to_string());
    // 管 14：正交保温管，在桥架 2 下方外表面竖向净距 350 mm ≥ 300 → elec-002 通过
    stub.attrs.insert((RefU64(14), "INSU"), "50".to_string());
    let entries = entries_of(&[
        bbox(1, "FTUB", [0.0, 0.0, 1000.0], [2000.0, 200.0, 1100.0]),
        bbox(10, "TUBE", [0.0, 500.0, 1000.0], [2000.0, 600.0, 1100.0]), // 扩 50 后 y=450..650 → 距 250 mm
        bbox(11, "TUBE", [0.0, -250.0, 1000.0], [2000.0, -150.0, 1100.0]),
        bbox(12, "TUBE", [900.0, -500.0, 1350.0], [1000.0, 700.0, 1450.0]), // 扩 50 后 z=1300..1500 → 上方净距 200 mm
        bbox(2, "FTUB", [0.0, 5000.0, 1000.0], [2000.0, 5200.0, 1100.0]),
        bbox(13, "TUBE", [0.0, 5800.0, 1000.0], [2000.0, 5900.0, 1100.0]), // 扩 50 后 y=5750 → 距 550 mm
        bbox(14, "TUBE", [900.0, 4500.0, 500.0], [1000.0, 5700.0, 600.0]), // 扩 50 后 z=450..650 → 下方净距 350 mm
    ]);
    let r1_res = evaluate(r1, &entries, &HashMap::new(), &stub);
    assert_eq!(r1_res.violation_total, 1);
    assert_eq!(r1_res.violations[0].source.refno, RefU64(1));
    assert_eq!(r1_res.violations[0].target.refno, RefU64(10));
    assert!((r1_res.violations[0].measured_mm - 250.0).abs() < 1e-3);
    let r2_res = evaluate(r2, &entries, &HashMap::new(), &stub);
    assert_eq!(r2_res.violation_total, 1);
    assert_eq!(r2_res.violations[0].source.refno, RefU64(1));
    assert_eq!(r2_res.violations[0].target.refno, RefU64(12));
    assert!((r2_res.violations[0].measured_mm - 200.0).abs() < 1e-3);
}

#[test]
fn elec_005_and_elec_006_cable_tray_crossing_vertical_and_parallel_side() {
    let r5 = select_rules(Some(&["elec-005".to_string()])).0[0];
    let r6 = select_rules(Some(&["elec-006".to_string()])).0[0];
    let mut stub = attrs();
    for id in 1u64..=8 {
        stub.brans.insert(RefU64(id), RefU64(9500 + id));
    }

    // elec-005: 桥架 1(X) 与正交桥架 2(Y) 顶到底净距 60 mm < 100 → 去重 1 条违规；
    //           正交桥架 3(Y) 净距 120 mm ≥ 100 → 通过；
    stub.brans.insert(RefU64(9), RefU64(9509));
    let cross_entries = entries_of(&[
        bbox(1, "CTRAY", [0.0, 0.0, 1000.0], [2000.0, 200.0, 1100.0]),
        bbox(2, "CTRAY", [400.0, -500.0, 1160.0], [600.0, 700.0, 1260.0]),
        bbox(3, "CTRAY", [1400.0, -500.0, 1220.0], [1600.0, 700.0, 1320.0]),
        bbox(4, "CTRAY", [3000.0, 0.0, 1000.0], [5000.0, 200.0, 1100.0]),
        bbox(9, "CTRAY", [3000.0, 0.0, 1140.0], [5000.0, 200.0, 1240.0]),
    ]);
    let r5_res = evaluate(r5, &cross_entries, &HashMap::new(), &stub);
    assert_eq!(r5_res.violation_total, 1);
    assert!((r5_res.violations[0].measured_mm - 60.0).abs() < 1e-3);

    // elec-006: 桥架 5 与并排平行桥架 6 侧边净距 70 mm < 100 → 去重 1 条违规；
    let side_entries = entries_of(&[
        bbox(5, "FTUB", [0.0, 0.0, 1000.0], [2000.0, 200.0, 1100.0]),
        bbox(6, "FTUB", [0.0, 270.0, 1000.0], [2000.0, 470.0, 1100.0]),
        bbox(7, "FTUB", [2050.0, 0.0, 1000.0], [4000.0, 200.0, 1100.0]),
        bbox(8, "FTUB", [0.0, 0.0, 1200.0], [2000.0, 200.0, 1300.0]),
    ]);
    let r6_res = evaluate(r6, &side_entries, &HashMap::new(), &stub);
    assert_eq!(r6_res.violation_total, 1);
    assert!((r6_res.violations[0].measured_mm - 70.0).abs() < 1e-3);
}

#[test]
fn elec_017_018_019_b35_switchgear_cabinet_elevation_wall_faces_and_spacing() {
    let r17 = select_rules(Some(&["elec-017".to_string()])).0[0];
    let r18 = select_rules(Some(&["elec-018".to_string()])).0[0];
    let r19 = select_rules(Some(&["elec-019".to_string()])).0[0];
    let rb35 = select_rules(Some(&["elec-b35".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1LHA001RD".to_string());
    stub.names.insert(RefU64(2), "/1LHA002DL".to_string());
    stub.names.insert(RefU64(3), "/1LHA003TB".to_string());
    stub.names.insert(RefU64(4), "/1PUMP-01".to_string()); // 非 RD/DL/TB 结尾 → 过滤
    stub.attrs.insert((RefU64(1), "FRONT_DIR"), "+Y".to_string());
    stub.attrs.insert((RefU64(2), "FRONT_DIR"), "+Y".to_string());

    // elec-017: 地板顶 z=0；柜 1 底 z=10 通过；柜 2 底 z=0 过低违规；柜 3 底 z=35 过高违规
    let elev_entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 10.0], [800.0, 600.0, 2210.0]),
        bbox(2, "EQUI", [1500.0, 0.0, 0.0], [2300.0, 600.0, 2200.0]),
        bbox(3, "EQUI", [3000.0, 0.0, 35.0], [3800.0, 600.0, 2235.0]),
        bbox(4, "EQUI", [4500.0, 0.0, 0.0], [5000.0, 500.0, 1000.0]),
        bbox(10, "FLOOR", [-500.0, -500.0, -200.0], [6000.0, 2000.0, 0.0]),
    ]);
    let r17_res = evaluate(r17, &elev_entries, &HashMap::new(), &stub);
    assert_eq!(r17_res.source_items, 3);
    assert_eq!(r17_res.violation_total, 2);
    let bad17: HashSet<RefU64> = r17_res.violations.iter().map(|v| v.source.refno).collect();
    assert!(bad17.contains(&RefU64(2)));
    assert!(bad17.contains(&RefU64(3)));

    // elec-018（柜后 -Y）与 elec-019（侧面 ±X）：
    let wall_entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 10.0], [1000.0, 600.0, 2210.0]),
        bbox(20, "WALL", [-100.0, -250.0, 0.0], [1100.0, -150.0, 3000.0]), // 后墙 150 mm
        bbox(21, "WALL", [1180.0, -100.0, 0.0], [1280.0, 700.0, 3000.0]),  // 侧墙 180 mm
        bbox(2, "EQUI", [5000.0, 0.0, 10.0], [6000.0, 600.0, 2210.0]),
        bbox(22, "WALL", [4900.0, -350.0, 0.0], [6100.0, -250.0, 3000.0]), // 后墙 250 mm
        bbox(23, "WALL", [6450.0, -100.0, 0.0], [6550.0, 700.0, 3000.0]),  // 侧墙 450 mm
    ]);
    let r18_res = evaluate(r18, &wall_entries, &HashMap::new(), &stub);
    assert_eq!(r18_res.violation_total, 1);
    assert_eq!(r18_res.violations[0].source.refno, RefU64(1));
    assert_eq!(r18_res.violations[0].target.refno, RefU64(20));
    let r19_res = evaluate(r19, &wall_entries, &HashMap::new(), &stub);
    assert_eq!(r19_res.violation_total, 1);
    assert_eq!(r19_res.violations[0].source.refno, RefU64(1));
    assert_eq!(r19_res.violations[0].target.refno, RefU64(21));

    // elec-b35: 柜 1(0..800) 与同排紧邻柜 2(850..1650，距 50 mm ≤200) 视为同排并柜不遮挡；
    //           柜 2 与独立柜 3(2200..3000，距 550 mm ∈ (200,800)) → 必须报去重 1 条违规；
    //           柜 5(4000..4800，距柜 3 为 1000 mm ≥800) → 通过
    stub.names.insert(RefU64(5), "/1LHA005RD".to_string());
    let space_entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 10.0], [800.0, 600.0, 2210.0]),
        bbox(2, "EQUI", [850.0, 0.0, 10.0], [1650.0, 600.0, 2210.0]),
        bbox(3, "EQUI", [2200.0, 0.0, 10.0], [3000.0, 600.0, 2210.0]),
        bbox(5, "EQUI", [4000.0, 0.0, 10.0], [4800.0, 600.0, 2210.0]),
    ]);
    let rb35_res = evaluate(rb35, &space_entries, &HashMap::new(), &stub);
    assert_eq!(rb35_res.violation_total, 1);
    assert!((rb35_res.violations[0].measured_mm - 550.0).abs() < 1e-3);
}

#[test]
fn elec_024_battery_bank_excludes_electrical_flags_process_equipment_within_750mm() {
    let rule = select_rules(Some(&["elec-024".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1LBA-BT01".to_string());
    stub.specs.insert(RefU64(1), 2); // 电气
    stub.names.insert(RefU64(10), "/1LBA-PNL01".to_string());
    stub.specs.insert(RefU64(10), 2); // 电气设备 → 排除
    stub.names.insert(RefU64(11), "/1RCP-PUMP01".to_string());
    stub.specs.insert(RefU64(11), 1); // 管道工艺设备，距 500 mm < 750 → 违规
    stub.names.insert(RefU64(12), "/1HVAC-TANK02".to_string());
    stub.specs.insert(RefU64(12), 4); // 通风设备，距 800 mm ≥ 750 → 通过
    let entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 0.0], [1000.0, 400.0, 1200.0]),
        bbox(10, "EQUI", [1200.0, 0.0, 0.0], [1500.0, 400.0, 1200.0]),
        bbox(11, "EQUI", [0.0, 900.0, 0.0], [500.0, 1300.0, 1200.0]),
        bbox(12, "EQUI", [0.0, -1200.0, 0.0], [500.0, -800.0, 1200.0]),
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.source_items, 1);
    assert_eq!(res.target_items, 2); // 排除 1 与 10（均为电气专业）
    assert_eq!(res.violation_total, 1);
    assert_eq!(res.violations[0].target.refno, RefU64(11));
    assert!((res.violations[0].measured_mm - 500.0).abs() < 1e-3);
}

fn set_itub_hierarchy(stub: &mut StubAttrs, id: u64, bran: u64, pipe: u64, pipe_name: &str) {
    stub.brans.insert(RefU64(id), RefU64(bran));
    stub.ancestors.insert((RefU64(bran), "SITE"), (RefU64(70001), "/1RRA-INSTHB".to_string()));
    stub.ancestors.insert((RefU64(bran), "ZONE"), (RefU64(70002), "/1RCP-ITUB".to_string()));
    stub.ancestors.insert((RefU64(bran), "PIPE"), (RefU64(pipe), pipe_name.to_string()));
}

#[test]
fn inst_001_and_inst_005_high_energy_pipe_clearances_to_instrument_and_itub() {
    let r1 = select_rules(Some(&["inst-001".to_string()])).0[0];
    let r5 = select_rules(Some(&["inst-005".to_string()])).0[0];
    let mut stub = attrs();
    // 仪表 1：INSTHB SITE 下 INST，距高能管 10 为 2000 mm < 3000 → 违规
    stub.ancestors.insert((RefU64(1), "SITE"), (RefU64(70001), "/1RRA-INSTHB".to_string()));
    // 仪表 2：ZONE 名含 INST 的 EQUI，距高能管 10 为 3500 mm ≥ 3000 → 通过
    stub.ancestors.insert((RefU64(2), "ZONE"), (RefU64(70003), "/1RRA-INST-01".to_string()));
    // 普通设备 3（非 INSTHB/INST）：距高能管仅 500 mm 也不参与
    stub.brans.insert(RefU64(10), RefU64(910));
    stub.attrs.insert((RefU64(910), "BORE"), "DN50".to_string());
    stub.attrs.insert((RefU64(910), "press"), "2.5MPa".to_string());
    stub.brans.insert(RefU64(11), RefU64(911));
    stub.attrs.insert((RefU64(911), "HBOR"), "40".to_string());
    stub.attrs.insert((RefU64(911), "TEMP"), "150℃".to_string());
    stub.attrs.insert((RefU64(12), "BORE"), "20".to_string());
    stub.attrs.insert((RefU64(12), "TEMP"), "200".to_string());
    stub.attrs.insert((RefU64(13), "BORE"), "50".to_string());
    stub.attrs.insert((RefU64(13), "press"), "15bar".to_string());
    stub.attrs.insert((RefU64(13), "TEMP"), "80".to_string());
    let r1_entries = entries_of(&[
        bbox(1, "INST", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(2, "EQUI", [0.0, 3550.0, 0.0], [50.0, 3600.0, 50.0]),
        bbox(3, "EQUI", [1500.0, 0.0, 0.0], [1550.0, 50.0, 50.0]),
        bbox(10, "TUBE", [2050.0, 0.0, 0.0], [2150.0, 50.0, 50.0]),
        bbox(12, "TUBE", [100.0, 0.0, 0.0], [120.0, 50.0, 50.0]),
        bbox(13, "TUBE", [200.0, 0.0, 0.0], [250.0, 50.0, 50.0]),
    ]);
    let r1_res = evaluate(r1, &r1_entries, &HashMap::new(), &stub);
    assert_eq!(r1_res.source_items, 2);
    assert_eq!(r1_res.target_items, 1); // 仅管 10 为高能管
    assert_eq!(r1_res.violation_total, 1);
    assert_eq!(r1_res.violations[0].source.refno, RefU64(1));
    assert!((r1_res.violations[0].measured_mm - 2000.0).abs() < 1e-3);

    // inst-005: 仪表管 20 距高能管 11 为 350 mm < 500 → 违规；仪表管 21 距 600 mm ≥ 500 → 通过
    set_itub_hierarchy(&mut stub, 20, 920, 820, "/1RCP-ITUB-1A");
    set_itub_hierarchy(&mut stub, 21, 921, 821, "/1RCP-ITUB-2B");
    let r5_entries = entries_of(&[
        bbox(20, "TUBE", [0.0, 0.0, 0.0], [100.0, 20.0, 20.0]),
        bbox(21, "TUBE", [0.0, 970.0, 0.0], [100.0, 990.0, 20.0]),
        bbox(11, "TUBE", [0.0, 370.0, 0.0], [100.0, 420.0, 20.0]),
        bbox(12, "TUBE", [0.0, 50.0, 0.0], [100.0, 70.0, 20.0]), // DN20 非高能 → 排除
    ]);
    let r5_res = evaluate(r5, &r5_entries, &HashMap::new(), &stub);
    assert_eq!(r5_res.source_items, 2);
    assert_eq!(r5_res.target_items, 1);
    assert_eq!(r5_res.violation_total, 1);
    assert_eq!(r5_res.violations[0].source.refno, RefU64(20));
    assert!((r5_res.violations[0].measured_mm - 350.0).abs() < 1e-3);
}

#[test]
fn inst_002_safety_class_1e_and_nc_instruments_1000mm() {
    let rule = select_rules(Some(&["inst-002".to_string()])).0[0];
    let mut stub = attrs();
    stub.attrs.insert((RefU64(1), ":FUNCTION"), "1E".to_string());
    stub.attrs.insert((RefU64(2), ":FUNCTION"), "1E".to_string());
    stub.attrs.insert((RefU64(3), ":FUNCTION"), "NC".to_string());
    stub.attrs.insert((RefU64(4), "FUNCTION"), "NC".to_string());
    let entries = entries_of(&[
        bbox(1, "INST", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(2, "INST", [250.0, 0.0, 0.0], [300.0, 50.0, 50.0]), // 同为 1E，距 200 mm → 不违规
        bbox(3, "EQUI", [750.0, 0.0, 0.0], [800.0, 50.0, 50.0]), // NC 距 1 为 700 mm、距 2 为 450 mm → 2 条违规
        bbox(4, "EQUI", [3000.0, 0.0, 0.0], [3050.0, 50.0, 50.0]), // NC 远距 → 通过
    ]);
    let res = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(res.source_items, 2);
    assert_eq!(res.target_items, 2);
    assert_eq!(res.violation_total, 2);
}

#[test]
fn inst_004_and_inst_007_itub_safety_groups_and_separate_supports() {
    let r4 = select_rules(Some(&["inst-004".to_string()])).0[0];
    let r7 = select_rules(Some(&["inst-007".to_string()])).0[0];
    let mut stub = attrs();
    // 管 1/2 属同安全列 1A 且共用支架 SUPP-100（相距仅 10 mm，不得遮挡管 3！）
    set_itub_hierarchy(&mut stub, 1, 901, 801, "/1RCP-ITUB-1A");
    set_itub_hierarchy(&mut stub, 2, 902, 802, "/1RCP-ITUB-1A");
    stub.attrs.insert((RefU64(901), ":NPHSasr"), "SUPP-100".to_string());
    stub.attrs.insert((RefU64(902), ":NPHSasr"), "SUPP-100".to_string());
    // 管 3 属不同安全列 2B 且独立支架 SUPP-200，距管 2 为 20 mm（同时触发 #4 <500 与 #7 <30）
    set_itub_hierarchy(&mut stub, 3, 903, 803, "/1RCP-ITUB-2B");
    stub.attrs.insert((RefU64(903), ":NPHSasr"), "SUPP-200".to_string());
    // 管 4 属不同安全列 3C 且独立支架 SUPP-300，距管 3 为 600 mm（均通过）
    set_itub_hierarchy(&mut stub, 4, 904, 804, "/1RCP-ITUB-3C");
    stub.attrs.insert((RefU64(904), ":NPHSasr"), "SUPP-300".to_string());
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [500.0, 20.0, 20.0]),
        bbox(2, "TUBE", [0.0, 30.0, 0.0], [500.0, 50.0, 20.0]), // 距 1 为 10 mm
        bbox(3, "TUBE", [0.0, 70.0, 0.0], [500.0, 90.0, 20.0]), // 距 2 为 20 mm，距 1 为 50 mm
        bbox(4, "TUBE", [0.0, 690.0, 0.0], [500.0, 710.0, 20.0]), // 距 3 为 600 mm
    ]);

    // inst-004: 同列 (1,2) 排除且不遮挡跨列 (1,3)/(2,3)；去重后 (1,3) 与 (2,3) 2 条违规
    let r4_res = evaluate(r4, &entries, &HashMap::new(), &stub);
    assert_eq!(r4_res.violation_total, 2);
    assert!(
        !r4_res
            .violations
            .iter()
            .any(|v| { v.source.refno == RefU64(1) && v.target.refno == RefU64(2) }),
        "同安全列 (1,2) 不得报违规"
    );

    // inst-007: 共用支架 (1,2) 排除且不遮挡独立支架 (2,3)（20 mm < 30）；(1,3) 为 50 mm ≥ 30 通过 → 仅 1 条违规
    let r7_res = evaluate(r7, &entries, &HashMap::new(), &stub);
    assert_eq!(r7_res.violation_total, 1);
    assert!((r7_res.violations[0].measured_mm - 20.0).abs() < 1e-3);
}

#[test]
fn inst_008_and_inst_021_insulated_itub_along_wall_non_penetrating_and_reserved_space() {
    let r8 = select_rules(Some(&["inst-008".to_string()])).0[0];
    let r21 = select_rules(Some(&["inst-021".to_string()])).0[0];
    let mut stub = attrs();
    set_itub_hierarchy(&mut stub, 1, 931, 831, "/1RCP-ITUB-1A");
    stub.attrs.insert((RefU64(931), "INSU"), "40".to_string());
    set_itub_hierarchy(&mut stub, 2, 932, 832, "/1RCP-ITUB-1A");
    stub.attrs.insert((RefU64(932), "INSU"), "40".to_string());
    set_itub_hierarchy(&mut stub, 3, 933, 833, "/1RCP-ITUB-1A");
    stub.attrs.insert((RefU64(933), "INSU"), "40".to_string());
    set_itub_hierarchy(&mut stub, 4, 934, 834, "/1RCP-ITUB-1A");
    let wall_entries = entries_of(&[
        bbox(10, "WALL", [0.0, -500.0, 0.0], [200.0, 3000.0, 3000.0]),
        bbox(1, "TUBE", [330.0, 0.0, 1000.0], [350.0, 500.0, 1020.0]), // 扩 40 后 min.x=290 → 距墙 90 mm
        bbox(2, "TUBE", [-100.0, 1000.0, 1000.0], [400.0, 1020.0, 1020.0]), // 穿墙
        bbox(3, "TUBE", [390.0, 2000.0, 1000.0], [410.0, 2500.0, 1020.0]), // 扩 40 后 min.x=350 → 距墙 150 mm
        bbox(4, "TUBE", [220.0, 2600.0, 1000.0], [240.0, 2800.0, 1020.0]), // 裸管
    ]);
    let r8_res = evaluate(r8, &wall_entries, &HashMap::new(), &stub);
    assert_eq!(r8_res.source_items, 3);
    assert_eq!(r8_res.violation_total, 1);
    assert_eq!(r8_res.violations[0].source.refno, RefU64(1));
    assert!((r8_res.violations[0].measured_mm - 90.0).abs() < 1e-3);

    // inst-021: 保温管 1 外扩 40 后距柱 20 为 40 mm < 60 → 违规；管 3 距柱 21 为 80 mm ≥ 60 → 通过
    let resv_entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 1000.0], [20.0, 500.0, 1020.0]), // 扩 40 后 max.x=60
        bbox(20, "COLU", [100.0, 0.0, 0.0], [200.0, 500.0, 3000.0]), // 距 40 mm < 60
        bbox(3, "TUBE", [1000.0, 0.0, 1000.0], [1020.0, 500.0, 1020.0]), // 扩 40 后 max.x=1060
        bbox(21, "COLU", [1140.0, 0.0, 0.0], [1240.0, 500.0, 3000.0]), // 距 80 mm ≥ 60
        bbox(4, "TUBE", [2000.0, 0.0, 1000.0], [2020.0, 500.0, 1020.0]), // 裸管
        bbox(22, "COLU", [2030.0, 0.0, 0.0], [2100.0, 500.0, 3000.0]),
    ]);
    let r21_res = evaluate(r21, &resv_entries, &HashMap::new(), &stub);
    assert_eq!(r21_res.violation_total, 1);
    assert_eq!(r21_res.violations[0].source.refno, RefU64(1));
    assert!((r21_res.violations[0].measured_mm - 40.0).abs() < 1e-3);
}

#[test]
fn inst_009_inst_010_inst_012_itub_to_insulated_equi_process_pipe_and_other_itub() {
    let r9 = select_rules(Some(&["inst-009".to_string()])).0[0];
    let r10 = select_rules(Some(&["inst-010".to_string()])).0[0];
    let r12 = select_rules(Some(&["inst-012".to_string()])).0[0];
    let mut stub = attrs();
    set_itub_hierarchy(&mut stub, 1, 941, 840, "/1RCP-ITUB-PAIR");
    set_itub_hierarchy(&mut stub, 2, 942, 840, "/1RCP-ITUB-PAIR");
    stub.attrs.insert((RefU64(941), "INSU"), "40".to_string());
    stub.attrs.insert((RefU64(942), "INSU"), "40".to_string());
    set_itub_hierarchy(&mut stub, 3, 943, 841, "/1RCP-ITUB-SOLO");
    stub.attrs.insert((RefU64(943), "INSU"), "40".to_string());
    stub.attrs.insert((RefU64(10), "INSU"), "50".to_string());
    stub.brans.insert(RefU64(20), RefU64(950));
    stub.attrs.insert((RefU64(950), "INSU"), "50".to_string());

    // inst-009: 仪表管 1 距保温设备 10 外表面 450 mm < 600 → 违规；裸设备 11 距 100 mm 排除
    let e9 = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [100.0, 20.0, 20.0]),
        bbox(10, "EQUI", [0.0, 520.0, 0.0], [100.0, 720.0, 200.0]), // 扩 50 后 min.y=470 → 距 450 mm
        bbox(11, "EQUI", [0.0, -200.0, 0.0], [100.0, -100.0, 200.0]),
    ]);
    let r9_res = evaluate(r9, &e9, &HashMap::new(), &stub);
    assert_eq!(r9_res.target_items, 1);
    assert_eq!(r9_res.violation_total, 1);
    assert!((r9_res.violations[0].measured_mm - 450.0).abs() < 1e-3);

    // inst-010: 仪表管 1 距保温工艺管 20 外表面 200 mm < 300 → 违规；
    let e10 = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [100.0, 20.0, 20.0]),
        bbox(2, "TUBE", [0.0, -150.0, 0.0], [100.0, -130.0, 20.0]),
        bbox(20, "TUBE", [0.0, 270.0, 0.0], [100.0, 320.0, 20.0]), // 扩 50 后 min.y=220 → 距 1 为 200 mm，距 2 为 350 mm
    ]);
    let r10_res = evaluate(r10, &e10, &HashMap::new(), &stub);
    assert_eq!(r10_res.target_items, 1);
    assert_eq!(r10_res.violation_total, 1);
    assert_eq!(r10_res.violations[0].source.refno, RefU64(1));
    assert_eq!(r10_res.violations[0].target.refno, RefU64(20));

    // inst-012: 1/2 同 PIPE 成对（外表面距 20 mm）排除且不遮挡独立管 3；
    let e12 = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [500.0, 20.0, 20.0]), // 扩 40 后 y=-40..60
        bbox(2, "TUBE", [0.0, 120.0, 0.0], [500.0, 140.0, 20.0]), // 扩 40 后 y=80..180（距 1 仅 20 mm，同 PIPE 排除）
        bbox(3, "TUBE", [0.0, 300.0, 0.0], [500.0, 320.0, 20.0]), // 扩 40 后 y=260..360（距 2 为 80 mm < 120）
    ]);
    let r12_res = evaluate(r12, &e12, &HashMap::new(), &stub);
    assert_eq!(r12_res.violation_total, 1);
    assert!((r12_res.violations[0].measured_mm - 80.0).abs() < 1e-3);
}

#[test]
fn hvac_011_ahu_front_and_layout_012_liquid_root_valve_height() {
    let r11 = select_rules(Some(&["hvac-011".to_string()])).0[0];
    let r12 = select_rules(Some(&["layout-012".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1HVAC-AHU-01".into());
    stub.attrs.insert((RefU64(1), "FRONT_DIR"), "+Y".into());
    let ahu_entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 0.0], [2000.0, 1000.0, 2000.0]),
        bbox(10, "WALL", [0.0, -500.0, 0.0], [2000.0, -300.0, 3000.0]), // 背面 300 mm → 忽略
        bbox(11, "COLU", [500.0, 2500.0, 0.0], [800.0, 2800.0, 3000.0]), // 正面 1500 < 2000 → 违规
    ]);
    let r11_res = evaluate(r11, &ahu_entries, &HashMap::new(), &stub);
    assert_eq!(r11_res.violation_total, 1);
    assert_eq!(r11_res.violations[0].target.refno, RefU64(11));

    // layout-012: 液体根阀 20（YKSX 非空 + WATER）距地面 800 < 1000 → 违规；
    //             气体根阀 21（GAS）距地 500 → 非液体忽略；液体根阀 22 距地 1200 → 通过
    stub.attrs.insert((RefU64(20), ":YKSX"), "1RCP001MP".into());
    stub.attrs.insert((RefU64(20), ":ZD_FLUID"), "WATER".into());
    stub.attrs.insert((RefU64(21), ":YKSX"), "1RCP002MP".into());
    stub.attrs.insert((RefU64(21), ":ZD_FLUID"), "GAS".into());
    stub.attrs.insert((RefU64(22), ":YKSX"), "1RCP003MP".into());
    stub.attrs.insert((RefU64(22), ":ZD_FLUID"), "冷凝液".into());
    let v_entries = entries_of(&[
        bbox(20, "VALV", [0.0, 0.0, 800.0], [50.0, 50.0, 850.0]),
        bbox(21, "VALV", [200.0, 0.0, 500.0], [250.0, 50.0, 550.0]),
        bbox(22, "VALV", [400.0, 0.0, 1200.0], [450.0, 50.0, 1250.0]),
        bbox(30, "FLOOR", [-100.0, -100.0, -200.0], [600.0, 200.0, 0.0]),
    ]);
    let r12_res = evaluate(r12, &v_entries, &HashMap::new(), &stub);
    assert_eq!(r12_res.source_items, 2);
    assert_eq!(r12_res.violation_total, 1);
    assert_eq!(r12_res.violations[0].source.refno, RefU64(20));
}

#[test]
fn inst_006_unrelated_equipment_and_inst_011_paired_itub_max_60mm() {
    let r6 = select_rules(Some(&["inst-006".to_string()])).0[0];
    let r11 = select_rules(Some(&["inst-011".to_string()])).0[0];
    let mut stub = attrs();
    // 成对引压管 1/2：同 PIPE 860，且均有 HREF 连工艺管 100
    set_itub_hierarchy(&mut stub, 1, 961, 860, "/1RCP-ITUB-DP");
    set_itub_hierarchy(&mut stub, 2, 962, 860, "/1RCP-ITUB-DP");
    stub.attrs.insert((RefU64(961), "HREF"), RefU64(100).to_pdms_str());
    stub.attrs.insert((RefU64(962), "HREF"), RefU64(100).to_pdms_str());
    stub.attrs.insert((RefU64(961), ":NPHSasr"), RefU64(101).to_pdms_str());
    // 另一对引压管 3/4：同 PIPE 861，间距 40 mm ≤ 60 → inst-011 通过
    set_itub_hierarchy(&mut stub, 3, 963, 861, "/1RCP-ITUB-DP2");
    set_itub_hierarchy(&mut stub, 4, 964, 861, "/1RCP-ITUB-DP2");
    stub.attrs.insert((RefU64(963), "HREF"), RefU64(100).to_pdms_str());
    stub.attrs.insert((RefU64(964), "HREF"), RefU64(100).to_pdms_str());

    // inst-006: 管 1 贴着被测工艺管 100（HREF 排除）与自身支架 101（:NPHSasr 排除），但距无关设备 102 仅 30 mm < 50 → 违规
    let e6 = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [500.0, 20.0, 20.0]),
        bbox(100, "TUBE", [0.0, -25.0, 0.0], [500.0, -5.0, 20.0]), // 被测管 5 mm → 排除
        bbox(101, "SUPP", [200.0, 20.0, 0.0], [220.0, 40.0, 20.0]), // 自身支架 0 mm → 排除
        bbox(102, "EQUI", [0.0, 50.0, 0.0], [100.0, 150.0, 100.0]), // 无关设备 30 mm < 50 → 违规
    ]);
    let r6_res = evaluate(r6, &e6, &HashMap::new(), &stub);
    assert_eq!(r6_res.violation_total, 1);
    assert_eq!(r6_res.violations[0].target.refno, RefU64(102));

    // inst-011: 成对 1/2 间距 120 mm > 60 → 去重 1 条违规；成对 3/4 间距 40 mm ≤ 60 → 通过
    let e11 = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [500.0, 20.0, 20.0]),
        bbox(2, "TUBE", [0.0, 140.0, 0.0], [500.0, 160.0, 20.0]),
        bbox(3, "TUBE", [0.0, 2000.0, 0.0], [500.0, 2020.0, 20.0]),
        bbox(4, "TUBE", [0.0, 2060.0, 0.0], [500.0, 2080.0, 20.0]),
    ]);
    let r11_res = evaluate(r11, &e11, &HashMap::new(), &stub);
    assert_eq!(r11_res.violation_total, 1);
    assert!((r11_res.violations[0].measured_mm - 120.0).abs() < 1e-3);
}

#[test]
fn elec_009_020_021_040_061_remaining_electrical_clearances() {
    let r9 = select_rules(Some(&["elec-009".to_string()])).0[0];
    let r20 = select_rules(Some(&["elec-020".to_string()])).0[0];
    let r21 = select_rules(Some(&["elec-021".to_string()])).0[0];
    let r40 = select_rules(Some(&["elec-040".to_string()])).0[0];
    let r61 = select_rules(Some(&["elec-061".to_string()])).0[0];
    let mut stub = attrs();
    // elec-009: SITE 含 ELEC、ZONE 以 -EQUI 结尾；斜上方桥架高差 200 < 300 → 违规
    stub.ancestors.insert((RefU64(1), "SITE"), (RefU64(801), "/1ELEC-SITE".into()));
    stub.ancestors.insert((RefU64(1), "ZONE"), (RefU64(802), "/1LHA-EQUI".into()));
    let e9 = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 0.0], [800.0, 600.0, 2200.0]),
        bbox(10, "CTRAY", [1000.0, 0.0, 2400.0], [1300.0, 600.0, 2500.0]), // 斜上方 X 偏 200≤500，Z 差 200<300
    ]);
    assert_eq!(evaluate(r9, &e9, &HashMap::new(), &stub).violation_total, 1);

    // elec-020: TB 柜侧面距墙 350 ≤ 400 → 违规；450 > 400 → 通过
    stub.names.insert(RefU64(2), "/1LHA001TB".into());
    stub.attrs.insert((RefU64(2), "FRONT_DIR"), "+Y".into());
    let e20 = entries_of(&[
        bbox(2, "EQUI", [0.0, 0.0, 0.0], [800.0, 600.0, 2200.0]),
        bbox(20, "WALL", [1150.0, -100.0, 0.0], [1250.0, 700.0, 3000.0]), // 侧距 350
    ]);
    assert_eq!(evaluate(r20, &e20, &HashMap::new(), &stub).violation_total, 1);

    // elec-021: 挂墙式配电箱（ELEC/CASE/CR），DOORWIDTH=500 → 需 1100 mm；前方 900 mm 违规
    stub.ancestors.insert((RefU64(3), "SITE"), (RefU64(801), "/1ELEC-SITE".into()));
    stub.ancestors.insert((RefU64(3), "ZONE"), (RefU64(803), "/1LHA-CASE".into()));
    stub.names.insert(RefU64(3), "/1BOX-CR01".into());
    stub.attrs.insert((RefU64(3), "FRONT_DIR"), "+Y".into());
    stub.attrs.insert((RefU64(3), "DOORWIDTH"), "500".into());
    let e21 = entries_of(&[
        bbox(3, "EQUI", [0.0, 0.0, 1200.0], [500.0, 250.0, 1800.0]),
        bbox(30, "COLU", [0.0, 1150.0, 0.0], [500.0, 1450.0, 3000.0]), // 前距 900 < 1100
    ]);
    let r21_res = evaluate(r21, &e21, &HashMap::new(), &stub);
    assert_eq!(r21_res.violation_total, 1);
    assert!((r21_res.violations[0].threshold_mm - 1100.0).abs() < 1e-3);

    // elec-040: 贯穿件 ZZZL 侧方 600 mm 有管道 (<800 违规)，紧贴所穿 WALL 排除
    stub.names.insert(RefU64(4), "/1RRA-ZZZL-01".into());
    stub.attrs.insert((RefU64(4), "FRONT_DIR"), "+Y".into());
    let e40 = entries_of(&[
        bbox(4, "EQUI", [0.0, 0.0, 1200.0], [200.0, 200.0, 1400.0]),
        bbox(40, "WALL", [-50.0, -50.0, 0.0], [250.0, 250.0, 3000.0]),
        bbox(41, "TUBE", [800.0, 0.0, 1200.0], [850.0, 200.0, 1400.0]), // 侧距 600 < 800
    ]);
    assert_eq!(evaluate(r40, &e40, &HashMap::new(), &stub).violation_total, 1);

    // elec-061: 楼板 EE 孔洞外扩 100 正下方 600 mm 有工艺管（非电气 → 违规），下方 200 mm 有电气桥架（spec=2 排除）
    stub.names.insert(RefU64(5), "/1FLOOR-HOLE-EE01".into());
    stub.specs.insert(RefU64(50), 2); // 电气桥架
    stub.specs.insert(RefU64(51), 1); // 非电气管道
    let e61 = entries_of(&[
        bbox(5, "HOLE", [0.0, 0.0, 3000.0], [600.0, 400.0, 3200.0]),
        bbox(50, "CTRAY", [0.0, 0.0, 2700.0], [600.0, 400.0, 2800.0]), // 电气排除
        bbox(51, "TUBE", [650.0, 0.0, 2300.0], [750.0, 400.0, 2400.0]), // 外扩 100 命中，距 600 < 1000
    ]);
    let r61_res = evaluate(r61, &e61, &HashMap::new(), &stub);
    assert_eq!(r61_res.violation_total, 1);
    assert_eq!(r61_res.violations[0].target.refno, RefU64(51));
}

#[test]
fn layout_013_gas_root_valve_and_elec_003_004_011_tray_vertical_clearances() {
    let r13 = select_rules(Some(&["layout-013".to_string()])).0[0];
    let r3 = select_rules(Some(&["elec-003".to_string()])).0[0];
    let r4 = select_rules(Some(&["elec-004".to_string()])).0[0];
    let r11 = select_rules(Some(&["elec-011".to_string()])).0[0];
    let mut stub = attrs();
    // layout-013: 气体根阀 1 距上板底 1500 < 2000 → 违规；2 距 2200 → 通过；液体根阀 3 排除
    stub.attrs.insert((RefU64(1), ":YKSX"), "1RCP001MP".into());
    stub.attrs.insert((RefU64(1), ":ZD_FLUID"), "GAS".into());
    stub.attrs.insert((RefU64(2), ":YKSX"), "1RCP002MP".into());
    stub.attrs.insert((RefU64(2), ":ZD_FLUID"), "蒸汽".into());
    stub.attrs.insert((RefU64(3), ":YKSX"), "1RCP003MP".into());
    stub.attrs.insert((RefU64(3), ":ZD_FLUID"), "WATER".into());
    let g_entries = entries_of(&[
        bbox(1, "VALV", [0.0, 0.0, 1450.0], [50.0, 50.0, 1500.0]),
        bbox(2, "VALV", [300.0, 0.0, 750.0], [350.0, 50.0, 800.0]),
        bbox(3, "VALV", [600.0, 0.0, 2500.0], [650.0, 50.0, 2550.0]),
        bbox(10, "FLOOR", [-100.0, -100.0, 3000.0], [800.0, 200.0, 3200.0]),
    ]);
    let r13_res = evaluate(r13, &g_entries, &HashMap::new(), &stub);
    assert_eq!(r13_res.source_items, 2);
    assert_eq!(r13_res.violation_total, 1);
    assert_eq!(r13_res.violations[0].source.refno, RefU64(1));

    // elec-003 (MV/LV 底到底 ≥250) & elec-004 (C/M 底到底 ≥200)
    for id in 20u64..=23 {
        stub.brans.insert(RefU64(id), RefU64(9800 + id));
    }
    stub.names.insert(RefU64(20), "/MV-CO-01".into());
    stub.names.insert(RefU64(21), "/LV-CO-02".into());
    stub.names.insert(RefU64(22), "/C-YE-01".into());
    stub.names.insert(RefU64(23), "/M-YE-02".into());
    let tray_entries = entries_of(&[
        bbox(20, "CTRAY", [0.0, 0.0, 1000.0], [1000.0, 300.0, 1100.0]),
        bbox(21, "CTRAY", [0.0, 0.0, 1200.0], [1000.0, 300.0, 1300.0]), // 底到底 200 < 250 → 003 违规
        bbox(22, "CTRAY", [2000.0, 0.0, 1000.0], [3000.0, 300.0, 1100.0]),
        bbox(23, "CTRAY", [2000.0, 0.0, 1150.0], [3000.0, 300.0, 1250.0]), // 底到底 150 < 200 → 004 违规
    ]);
    assert_eq!(evaluate(r3, &tray_entries, &HashMap::new(), &stub).violation_total, 1);
    assert_eq!(evaluate(r4, &tray_entries, &HashMap::new(), &stub).violation_total, 1);

    // elec-011: 桥架底 z=2300 距 PATH BOX 顶 z=2200 仅 100 < 200 → 违规
    stub.ancestors.insert((RefU64(30), "SITE"), (RefU64(9900), "/1SITE-PATH".into()));
    let path_entries = entries_of(&[
        bbox(20, "CTRAY", [0.0, 0.0, 2300.0], [1000.0, 300.0, 2400.0]),
        bbox(30, "BOX", [0.0, 0.0, 0.0], [1000.0, 800.0, 2200.0]),
    ]);
    assert_eq!(evaluate(r11, &path_entries, &HashMap::new(), &stub).violation_total, 1);
}

#[test]
fn elec_014_016_transformers_and_elec_025_embedded_plate_clearances() {
    let r14 = select_rules(Some(&["elec-014".to_string()])).0[0];
    let r16 = select_rules(Some(&["elec-016".to_string()])).0[0];
    let r25 = select_rules(Some(&["elec-025".to_string()])).0[0];
    let mut stub = attrs();
    stub.names.insert(RefU64(1), "/1LHA001TR".into());
    stub.names.insert(RefU64(2), "/1LHA002TR".into());
    stub.names.insert(RefU64(3), "/1ELEC-EMBED-01".into());
    let entries = entries_of(&[
        bbox(1, "EQUI", [0.0, 0.0, 0.0], [1000.0, 1000.0, 2000.0]),
        bbox(2, "EQUI", [1600.0, 0.0, 0.0], [2600.0, 1000.0, 2000.0]), // 两变压器距 600 < 800 → 016 违规
        bbox(10, "WALL", [-600.0, -500.0, 0.0], [-500.0, 1500.0, 3000.0]), // 距 1 为 500 < 800 → 014 违规
        bbox(3, "PANE", [5000.0, 0.0, 1000.0], [5200.0, 200.0, 1020.0]),
        bbox(11, "HOLE", [5300.0, 0.0, 1000.0], [5500.0, 200.0, 1020.0]), // 距埋件 100 < 150 → 025 违规
    ]);
    assert_eq!(evaluate(r14, &entries, &HashMap::new(), &stub).violation_total, 1);
    assert_eq!(evaluate(r16, &entries, &HashMap::new(), &stub).violation_total, 1);
    assert_eq!(evaluate(r25, &entries, &HashMap::new(), &stub).violation_total, 1);
}

fn rule_by_id(id: &str) -> &'static RuleSpec { RULES.iter().find(|r| r.id == id).expect("builtin rule") }

fn cand(refno: u64, noun: &str, measured: f32) -> Candidate {
    Candidate { refno: RefU64(refno), noun: noun.to_string(), measured, pad_mm: 0.0, same_owner_branch_junction: false, }
}

fn finding(refno: u64, threshold_mm: f64, candidates: Vec<Candidate>) -> Finding {
    Finding {
        source_refno: RefU64(refno),
        source_noun: "ELBO".to_string(),
        source_pad_mm: 0.0,
        threshold_mm,
        candidates,
    }
}

fn raw_of(id: &str, findings: Vec<Finding>) -> RawRuleResult {
    RawRuleResult {
        unknown_layers: 0,
        reused_sources: 0,
        measured_sources: findings.len(),
        unmeasured: 0,
        rule: *rule_by_id(id),
        source_items: findings.len(),
        target_items: 0,
        findings,
    }
}

fn exact_of(pairs: &[(u64, u64, precise::ExactOutcome)]) -> precise::ExactMap {
    pairs
        .iter()
        .map(|&(source, target, outcome)| {
            ((precise::Side::of(RefU64(source), "ELBO"), precise::Side::of(RefU64(target), "PANE")), outcome)
        })
        .collect()
}

#[test]
fn precise_refinable_covers_min_clearance_rules_only() {
    assert!(precise_refinable(rule_by_id("layout-001")));
    assert!(precise_refinable(rule_by_id("hyd-001-2")));
    assert!(precise_refinable(rule_by_id("layout-004")));
    assert!(!precise_refinable(rule_by_id("hvac-005")), "Lte 上限规则不复核");
    assert!(!precise_refinable(rule_by_id("elec-009")), "斜上方取高差的口径不复核");
    assert!(
        rules_catalog()
            .iter()
            .any(|row| row.id == "layout-001" && row.precise_refinable)
    );
}

#[test]
fn evaluate_raw_precise_keeps_every_failing_candidate_in_order() {
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "WALL", [60.0, 0.0, 0.0], [70.0, 10.0, 10.0]),
        bbox(3, "PANE", [-5_000.0, -5_000.0, -5_000.0], [5_000.0, 5_000.0, 5_000.0]),
        bbox(4, "WALL", [80.0, 50.0, 0.0], [90.0, 60.0, 10.0]),
    ]);
    let rule = rule_by_id("layout-001");
    let aabb = evaluate_raw(rule, &entries, &HashMap::new(), &HashMap::new(), &attrs(), false);
    assert_eq!(aabb.findings.len(), 1);
    let nearest: Vec<u64> = aabb.findings[0].candidates.iter().map(|c| c.refno.0).collect();
    assert_eq!(nearest, vec![3], "缺省口径只留最近的一个");
    let all = evaluate_raw(rule, &entries, &HashMap::new(), &HashMap::new(), &attrs(), true);
    let failing: Vec<u64> = all.findings[0].candidates.iter().map(|c| c.refno.0).collect();
    assert_eq!(failing, vec![3, 2, 4], "精确口径留下全部不过阈值的候选，按 AABB 实测升序");
}

#[test]
fn precise_clears_false_positive_when_exact_distance_passes() {
    let raw = raw_of("layout-001", vec![finding(1, 100.0, vec![cand(3, "PANE", 0.0)])]);
    let exact = exact_of(&[(1, 3, precise::ExactOutcome::Beyond(101.0))]);
    let result = finalize(raw, Some(&exact));
    assert_eq!(result.violation_total, 0);
    let stats = result.precise.expect("precise stats");
    assert!(stats.refinable);
    assert_eq!((stats.aabb_findings, stats.candidates, stats.exact, stats.cleared), (1, 1, 1, 1));
}

#[test]
fn precise_falls_through_to_next_candidate_and_reports_exact_value() {
    let raw = raw_of("layout-001", vec![finding(1, 100.0, vec![cand(3, "PANE", 0.0), cand(2, "WALL", 30.0)])]);
    let exact = exact_of(&[
        (1, 3, precise::ExactOutcome::distance(1_060.0)),
        (1, 2, precise::ExactOutcome::distance(40.0)),
    ]);
    let result = finalize(raw, Some(&exact));
    assert_eq!(result.violation_total, 1);
    let violation = &result.violations[0];
    assert_eq!(violation.target.refno.0, 2);
    assert!((violation.measured_mm - 40.0).abs() < 1e-3);
    assert!((violation.margin_mm + 60.0).abs() < 1e-3);
    assert_eq!(violation.accuracy, ACCURACY_EXACT_SURFACE);
    assert_eq!(violation.exact_surface_mm, Some(40.0));
}

#[test]
fn precise_keeps_aabb_violation_when_mesh_is_unavailable() {
    let raw = raw_of("layout-001", vec![finding(1, 100.0, vec![cand(3, "PANE", 0.0)])]);
    let result = finalize(raw, Some(&precise::ExactMap::new()));
    assert_eq!(result.violation_total, 1);
    assert_eq!(result.violations[0].accuracy, ACCURACY_AABB);
    assert_eq!(result.violations[0].exact_surface_mm, None);
    assert_eq!(result.precise.expect("precise stats").unavailable, 1);
}

#[test]
fn precise_subtracts_insulation_pads_and_keeps_strict_gt() {
    // hyd-001-2：Gt 100，源按 INSU 外扩 50 mm。精确距 150 → 净距 100，严格大于不成立，仍违规。
    let mut insulated = finding(1, 100.0, vec![cand(3, "PANE", 0.0)]);
    insulated.source_pad_mm = 50.0;
    let kept = finalize(
        raw_of("hyd-001-2", vec![insulated.clone()]),
        Some(&exact_of(&[(1, 3, precise::ExactOutcome::distance(150.0))])),
    );
    assert_eq!(kept.violation_total, 1);
    assert!((kept.violations[0].measured_mm - 100.0).abs() < 1e-3);
    let cleared = finalize(
        raw_of("hyd-001-2", vec![insulated]),
        Some(&exact_of(&[(1, 3, precise::ExactOutcome::distance(150.5))])),
    );
    assert_eq!(cleared.violation_total, 0);
}

#[test]
fn precise_vertical_metric_only_clears_and_keeps_its_own_measure() {
    // layout-004 竖向净空：精确外表面距只用来剔除，保留的违规仍报 AABB 竖向实测。
    let kept = finalize(
        raw_of("layout-004", vec![finding(1, 300.0, vec![cand(3, "PANE", 120.0)])]),
        Some(&exact_of(&[(1, 3, precise::ExactOutcome::distance(150.0))])),
    );
    assert_eq!(kept.violation_total, 1);
    assert!((kept.violations[0].measured_mm - 120.0).abs() < 1e-3);
    assert_eq!(kept.violations[0].accuracy, ACCURACY_AABB);
    assert_eq!(kept.violations[0].exact_surface_mm, Some(150.0));
    let cleared = finalize(
        raw_of("layout-004", vec![finding(1, 300.0, vec![cand(3, "PANE", 120.0)])]),
        Some(&exact_of(&[(1, 3, precise::ExactOutcome::Beyond(301.0))])),
    );
    assert_eq!(cleared.violation_total, 0);
}

#[test]
fn precise_leaves_non_refinable_rules_untouched() {
    let result = finalize(
        raw_of("hvac-005", vec![finding(1, 100.0, vec![cand(3, "PANE", 400.0)])]),
        Some(&exact_of(&[(1, 3, precise::ExactOutcome::Beyond(101.0))])),
    );
    assert_eq!(result.violation_total, 1);
    assert_eq!(result.violations[0].accuracy, ACCURACY_AABB);
    let stats = result.precise.expect("precise stats");
    assert!(!stats.refinable);
    assert_eq!(stats.candidates, 0);
}

#[test]
fn precise_dedups_pairs_after_refinement() {
    // layout-005 互检：(1,2) 与 (2,1) 归并成一对无序请求，复核后只报一条，且 aabb = cleared + dedup_merged + kept。
    let raws = vec![raw_of(
        "layout-005",
        vec![finding(1, 50.0, vec![cand(2, "TUBE", 0.0)]), finding(2, 50.0, vec![cand(1, "TUBE", 0.0)]),],
    )];
    let (requests, capped) = collect_precise_requests(&raws, 100);
    assert_eq!(requests.len(), 1, "双向互检归并为单一无序候选对");
    assert!(capped.is_empty());
    let exact = exact_of(&[(1, 2, precise::ExactOutcome::distance(10.0))]);
    let result = finalize(raws.into_iter().next().unwrap(), Some(&exact));
    assert_eq!(result.violation_total, 1);
    assert_eq!(result.violations[0].accuracy, ACCURACY_EXACT_SURFACE);
    let stats = result.precise.expect("precise stats");
    assert_eq!((stats.aabb_findings, stats.cleared, stats.dedup_merged, stats.kept), (2, 0, 1, 1));
}

#[test]
fn dedup_pairs_preserves_secondary_violation_when_nearest_pair_already_reported() {
    let rule = rule_by_id("layout-005");
    let mut stub = attrs();
    for (item, bran) in [(1, 9001), (2, 9002), (4, 9004), (5, 9005)] {
        stub.brans.insert(RefU64(item), RefU64(bran));
    }
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),   // 距 1 为 10 mm
        bbox(4, "TUBE", [45.0, 0.0, 0.0], [55.0, 10.0, 10.0]),   // 距 2 为 15 mm，距 1 为 35 mm (<50)
        bbox(5, "TUBE", [60.0, 0.0, 0.0], [70.0, 10.0, 10.0]),   // 距 4 为 5 mm
    ]);
    let result = evaluate(rule, &entries, &HashMap::new(), &stub);
    let reported_pairs: HashSet<(u64, u64)> = result
        .violations
        .iter()
        .map(|v| {
            let (a, b) = (v.source.refno.0, v.target.refno.0);
            if a < b { (a, b) } else { (b, a) }
        })
        .collect();
    assert!(reported_pairs.contains(&(1, 2)));
    assert!(reported_pairs.contains(&(4, 5)));
    assert!(reported_pairs.contains(&(2, 4)), "次近违规 (2,4) 不应被 (2,1) 反向去重吞掉");
}

#[test]
fn site_zone_scope_narrows_only_source_items_and_keeps_external_targets() {
    use std::str::FromStr;
    let mut stub = attrs();
    let site_in = RefU64::from_str("24381_100").unwrap();
    let zone_in = RefU64::from_str("24381_200").unwrap();
    let equi_bad = RefU64::from_str("24381_999").unwrap();
    stub.nouns.insert(site_in, "SITE".into());
    stub.nouns.insert(zone_in, "ZONE".into());
    stub.nouns.insert(equi_bad, "EQUI".into());
    stub.brans.insert(RefU64(1), RefU64(9001));
    stub.brans.insert(RefU64(2), RefU64(9002));
    stub.brans.insert(RefU64(3), RefU64(9003));
    stub.ancestors.insert((RefU64(1), "ZONE"), (zone_in, "/Z-IN".into()));
    stub.ancestors.insert((RefU64(2), "ZONE"), (RefU64(201), "/Z-OUT".into()));
    stub.ancestors.insert((RefU64(3), "SITE"), (RefU64(101), "/S-OUT".into()));
    let parsed = parse_scope_refnos(Some("24381_200, 24381/999")).unwrap().unwrap();
    let scope = resolve_site_zone_scope(&parsed, &stub);
    assert_eq!(scope.applied, vec![zone_in.to_pdms_str()]);
    assert_eq!(scope.warnings.len(), 1, "非 SITE/ZONE 节点产生告警");
    assert!(parse_scope_refnos(Some("not-a-refno")).is_err());
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
        bbox(3, "TUBE", [500.0, 0.0, 0.0], [510.0, 10.0, 10.0]),
        bbox(4, "WALL", [520.0, 0.0, 0.0], [530.0, 10.0, 10.0]), // 范围外的墙靠近范围外的管 3
        bbox(5, "WALL", [30.0, 0.0, 0.0], [40.0, 10.0, 10.0]),   // 范围外的墙靠近范围内的管 1（距 20 < 100）
    ]);

    // 1) layout-001（管对墙）：只评测 ZONE 200 内的管 1，范围外的墙 5 照常参与比对；范围外的管 3 不报
    let raw_wall = evaluate_raw_scoped(
        rule_by_id("layout-001"),
        &entries,
        &HashMap::new(),
        &HashMap::new(),
        &stub,
        false,
        Some(&scope),
        &ScopeNamingConfig::default(),
    );
    let wall_res = finalize(raw_wall, None);
    assert_eq!(wall_res.source_items, 1);
    assert_eq!(wall_res.violation_total, 1);
    assert_eq!(wall_res.violations[0].source.refno, RefU64(1));
    assert_eq!(wall_res.violations[0].target.refno, RefU64(5));

    // 2) layout-005（SameAsSource 管对管）：源收窄为管 1，但范围外的邻管 2 仍在目标集里，边界碰撞照报
    let raw_pipe = evaluate_raw_scoped(
        rule_by_id("layout-005"),
        &entries,
        &HashMap::new(),
        &HashMap::new(),
        &stub,
        false,
        Some(&scope),
        &ScopeNamingConfig::default(),
    );
    let pipe_res = finalize(raw_pipe, None);
    assert_eq!(pipe_res.source_items, 1);
    assert_eq!(pipe_res.target_items, 3);
    assert_eq!(pipe_res.violation_total, 1);
    assert_eq!(pipe_res.violations[0].target.refno, RefU64(2));
}

#[test]
fn same_pipe_branch_fitting_junction_touching_is_exempt_while_parallel_run_still_reports() {
    let rule = rule_by_id("layout-005");
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), RefU64(9001));
    stub.brans.insert(RefU64(2), RefU64(9002));
    stub.brans.insert(RefU64(3), RefU64(9003));
    stub.ancestors.insert((RefU64(9001), "PIPE"), (RefU64(5000), "/P-A".into()));
    stub.ancestors.insert((RefU64(9002), "PIPE"), (RefU64(5000), "/P-A".into()));
    stub.ancestors.insert((RefU64(9003), "PIPE"), (RefU64(5001), "/P-B".into()));
    let entries_touch = entries_of(&[
        bbox(1, "TEE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "TUBE", [10.5, 0.0, 0.0], [20.0, 10.0, 10.0]),
        bbox(3, "TUBE", [-50.0, 0.0, 0.0], [-40.0, 10.0, 10.0]),
    ]);
    let res_touch = evaluate(rule, &entries_touch, &HashMap::new(), &stub);
    assert_eq!(res_touch.violation_total, 1);
    let mut pair = [res_touch.violations[0].source.refno.0, res_touch.violations[0].target.refno.0,];
    pair.sort_unstable();
    assert_eq!(pair, [1, 3], "同 PIPE 分支件相碰免报，异 PIPE 真违规照报");
    let entries_parallel = entries_of(&[
        bbox(1, "TEE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "TUBE", [40.0, 0.0, 0.0], [50.0, 10.0, 10.0]),
    ]);
    assert_eq!(evaluate(rule, &entries_parallel, &HashMap::new(), &stub).violation_total, 1);
    let entries_overlap_aabb = entries_of(&[
        bbox(1, "TEE", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
        bbox(2, "TUBE", [15.0, 0.0, 0.0], [35.0, 20.0, 20.0]),
    ]);
    let raw_precise = evaluate_raw(rule, &entries_overlap_aabb, &HashMap::new(), &HashMap::new(), &stub, true);
    for outcome in [precise::ExactOutcome::Unavailable, precise::ExactOutcome::Capped] {
        let map = [(
            precise::canonical_pair(
                precise::Side::of(RefU64(1), "TEE"),
                precise::Side::of(RefU64(2), "TUBE"),
            ),
            outcome,
        )]
        .into_iter()
        .collect();
        let pending = finalize(raw_precise.clone(), Some(&map));
        assert_eq!(pending.precise.unwrap().cleared, 0);
        assert_eq!(pending.assessment.verdict, coverage::Verdict::Partial);
        assert_eq!(pending.pending_reviews.len(), 1);
        assert_eq!(pending.violation_total, 0);
    }
    let exact_parallel: precise::ExactMap = [(
        precise::canonical_pair(precise::Side::of(RefU64(1), "TEE"), precise::Side::of(RefU64(2), "TUBE")),
        precise::ExactOutcome::distance(30.0),
    )]
    .into_iter().collect();
    let refined_parallel = finalize(raw_precise.clone(), Some(&exact_parallel));
    assert_eq!(refined_parallel.violation_total, 1, "精确距 30 mm > 1 mm，不能因 AABB=0 被误免");
    let exact_touch: precise::ExactMap = [(
        precise::canonical_pair(precise::Side::of(RefU64(1), "TEE"), precise::Side::of(RefU64(2), "TUBE")),
        precise::ExactOutcome::distance(0.0),
    )]
    .into_iter().collect();
    let refined_touch = finalize(raw_precise, Some(&exact_touch));
    assert_eq!(refined_touch.violation_total, 0, "精确距 0 mm ≤ 1 mm，免报");
}

#[test]
fn partial_refinement_prioritizes_tightest_pairs_and_tracks_capped_candidates() {
    let raws = vec![raw_of(
        "layout-001",
        vec![
            finding(1, 100.0, vec![cand(10, "PANE", 40.0)]),
            finding(2, 100.0, vec![cand(11, "PANE", 0.0)]),
            finding(3, 100.0, vec![cand(12, "PANE", 80.0)]),
        ],
    )];
    let (requests, capped) = collect_precise_requests(&raws, 2);
    assert_eq!(requests.len(), 2);
    assert_eq!(capped.len(), 1);
    assert_eq!(capped[0], precise::canonical_pair(
        precise::Side::of(RefU64(3), "ELBO"),
        precise::Side::of(RefU64(12), "PANE"),
    ));
    let mut map = exact_of(&[
        (2, 11, precise::ExactOutcome::Beyond(101.0)),
        (1, 10, precise::ExactOutcome::distance(55.0)),
    ]);
    for pair in capped {
        map.insert(pair, precise::ExactOutcome::Capped);
    }
    let result = finalize(raws.into_iter().next().unwrap(), Some(&map));
    let stats = result.precise.expect("precise stats");
    assert_eq!((stats.aabb_findings, stats.exact, stats.capped, stats.cleared, stats.kept), (3, 2, 1, 1, 2));
}

#[test]
fn aabb_mode_omits_precise_stats() {
    let result = finalize(raw_of("layout-001", vec![finding(1, 100.0, vec![cand(3, "PANE", 0.0)])]), None);
    assert!(result.precise.is_none());
    assert_eq!(result.violation_total, 1);
    assert_eq!(result.violations[0].accuracy, ACCURACY_AABB);
}

fn linked_pipes() -> StubAttrs {
    let mut stub = attrs();
    stub.brans.insert(RefU64(1), RefU64(9000));
    stub.brans.insert(RefU64(3), RefU64(9001));
    stub.brans.insert(RefU64(4), RefU64(9002));
    stub
}

#[test]
fn bran_head_linked_to_the_other_bran_is_not_a_clearance_violation() {
    // layout-005：支管 BRAN 9001 的 HREF 指向主管 BRAN 9000，接口处两件相距 10 mm < 50 不算违规。
    let rule = rule_by_id("layout-005");
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(3, "ELBO", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
    ]);
    let mut stub = linked_pipes();
    assert_eq!(evaluate(rule, &entries, &HashMap::new(), &stub).violation_total, 1);
    stub.attrs.insert((RefU64(9001), "HREF"), RefU64(9000).to_pdms_str());
    assert_eq!(evaluate(rule, &entries, &HashMap::new(), &stub).violation_total, 0);
}

#[test]
fn bran_tail_linked_to_the_other_element_is_not_a_clearance_violation() {
    let rule = rule_by_id("layout-005");
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(3, "ELBO", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
    ]);
    let mut stub = linked_pipes();
    stub.attrs.insert((RefU64(9000), "TREF"), RefU64(3).to_pdms_str());
    assert_eq!(evaluate(rule, &entries, &HashMap::new(), &stub).violation_total, 0);
}

#[test]
fn linked_neighbor_does_not_mask_an_unlinked_violation() {
    let rule = rule_by_id("layout-005");
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(3, "ELBO", [10.0, 0.0, 0.0], [20.0, 10.0, 10.0]),
        bbox(4, "TUBE", [-50.0, 0.0, 0.0], [-40.0, 10.0, 10.0]),
    ]);
    let mut stub = linked_pipes();
    stub.attrs.insert((RefU64(9001), "HREF"), RefU64(9000).to_pdms_str());
    let result = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(result.violation_total, 1);
    let mut pair = [result.violations[0].source.refno.0, result.violations[0].target.refno.0];
    pair.sort_unstable();
    assert_eq!(pair, [1, 4]);
    let raw = evaluate_raw(rule, &entries, &HashMap::new(), &HashMap::new(), &stub, true);
    let from_1: Vec<u64> = raw
        .findings
        .iter()
        .filter(|f| f.source_refno.0 == 1)
        .flat_map(|f| f.candidates.iter().map(|c| c.refno.0))
        .collect();
    assert_eq!(from_1, vec![4], "精确口径圈候选时同样排除相连件");
}

#[test]
fn equipment_rules_see_equipment_through_member_primitives() {
    // 设备在空间树上没有自己的条目：变压器 /T1-TR 的几何是名下的 CYLI 10 与 BOX 11。
    let rule = rule_by_id("elec-014");
    let gap = (rule.threshold_mm / 2.0) as f32;
    let entries = entries_of(&[
        bbox(10, "CYLI", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(11, "BOX", [10.0, 0.0, 0.0], [20.0, 10.0, 10.0]),
        bbox(2, "WALL", [20.0 + gap, 0.0, 0.0], [30.0 + gap, 10.0, 10.0]),
    ]);
    let mut stub = attrs();
    stub.names.insert(RefU64(100), "/T1-TR".to_string());
    for member in [10, 11] {
        stub.ancestors.insert((RefU64(member), "EQUI"), (RefU64(100), "/T1-TR".to_string()));
    }
    let unions = equipment_unions(&entries, &stub);
    let merged = unions.get(&RefU64(100)).expect("equipment union");
    assert_eq!((merged.mins.x, merged.maxs.x), (0.0, 20.0));
    let result = evaluate(rule, &entries, &HashMap::new(), &stub);
    assert_eq!(result.violation_total, 1);
    assert_eq!(result.violations[0].source.refno.0, 100);
    assert_eq!(result.violations[0].source.noun, "EQUI");
    assert_eq!(result.violations[0].target.refno.0, 2);
}

#[test]
fn equipment_rules_collect_every_noun_so_member_primitives_are_available() {
    assert!(rule_needs_equipment(rule_by_id("elec-014")));
    assert!(!rule_needs_equipment(rule_by_id("layout-001")));
    assert!(all_nouns(&[rule_by_id("elec-014")]).is_none());
    assert!(all_nouns(&[rule_by_id("layout-001")]).is_some());
}

#[test]
fn instrument_tubing_bran_follows_insthb_site_and_itub_zone() {
    let mut stub = attrs();
    stub.ancestors.insert((RefU64(9000), "ZONE"), (RefU64(80), "/1RCP-ITUB".to_string()));
    stub.ancestors.insert((RefU64(9000), "SITE"), (RefU64(81), "/1RCP-INSTHB".to_string()));
    stub.ancestors.insert((RefU64(9001), "ZONE"), (RefU64(82), "/1RCP-PIPE".to_string()));
    assert!(is_instrument_tubing_bran(RefU64(9000), &stub));
    assert!(!is_instrument_tubing_bran(RefU64(9001), &stub));
}

#[test]
fn copy_names_follow_the_e3d_copy_prefix() {
    assert!(is_copy_name("/Copy-of-1RCS384MP-YK/308VP"));
    assert!(is_copy_name("Copy-(2)-of-1RCV0111"));
    assert!(!is_copy_name("/1RCV0111A-60.3-TMC-R58-R230/B1"));
    assert!(!is_copy_name("/Copy-(x)-of-A"));
    assert!(!is_copy_name("/Copy-()-of-A"));
    assert!(!is_copy_name("/Copyright-of-A"));
}

#[test]
fn violations_touching_a_copy_are_tagged_without_changing_the_verdict() {
    let mut stub = attrs();
    stub.ancestors.insert((RefU64(1), "BRAN"), (RefU64(10), "/Copy-(2)-of-1RCV0111A/B1".to_string()));
    stub.ancestors.insert((RefU64(2), "BRAN"), (RefU64(20), "/1RCV0111A/B1".to_string()));
    stub.ancestors.insert((RefU64(5), "PIPE"), (RefU64(50), "/Copy-of-1RCS0064".to_string()));
    stub.names.insert(RefU64(3), "/Copy-of-VALVE-7".to_string());
    let copies = copy_named_refnos(&[RefU64(1), RefU64(2), RefU64(3), RefU64(4), RefU64(5)], &stub);
    assert_eq!(copies, HashSet::from([RefU64(1), RefU64(3), RefU64(5)]));
    let rules = select_rules(Some(&["layout-001".to_string()])).0;
    let entries = entries_of(&[
        bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
        bbox(2, "WALL", [90.0, 0.0, 0.0], [100.0, 10.0, 10.0]),
    ]);
    let mut results = vec![evaluate(rules[0], &entries, &HashMap::new(), &stub)];
    assert!(!results[0].violations[0].copy_named);
    assert!(serde_json::to_value(&results[0].violations[0]).unwrap()["copy_named"].is_null());
    tag_copy_named(&mut results, &copies);
    assert_eq!(results[0].violation_total, 1);
    assert!((results[0].violations[0].measured_mm - 80.0).abs() < 1e-3);
    assert!(results[0].violations[0].copy_named);
    assert_eq!(serde_json::to_value(&results[0].violations[0]).unwrap()["copy_named"], serde_json::Value::Bool(true));
}

#[test]
fn rule_catalog_and_results_expose_exact_and_related_rule_relations() {
    let catalog = rules_catalog();
    let r022 = catalog.iter().find(|r| r.id == "layout-022").unwrap();
    let r023 = catalog.iter().find(|r| r.id == "layout-023").unwrap();
    assert_eq!(
        r022.relation.map(|x| (x.kind, x.peer_id, x.is_secondary)),
        Some(("exact", "layout-023", false))
    );
    assert_eq!(
        r023.relation.map(|x| (x.kind, x.peer_id, x.is_secondary)),
        Some(("exact", "layout-022", true))
    );
    let r001 = catalog.iter().find(|r| r.id == "layout-001").unwrap();
    assert_eq!(
        r001.relation.map(|x| (x.kind, x.peer_id)),
        Some(("related", "hyd-001-2"))
    );
    // 方向相反的 layout-004 与 hyd-005、以及传感器约束相反的 inst-013 与 inst-019 不得标记为等价/关联重报
    assert!(rule_relation_of("layout-004").is_none());
    assert!(rule_relation_of("hyd-005").is_none());
    assert!(rule_relation_of("inst-013").is_none());
    assert!(rule_relation_of("inst-019").is_none());
}

#[test]
fn pipe_and_hvac_flange_rules_do_not_cross_report_between_disciplines() {
    let mut st = attrs();
    st.ancestors.insert((RefU64(1), "PIPE"), (RefU64(500), "/1RCV001".into()));
    st.ancestors.insert((RefU64(2), "HVAC"), (RefU64(600), "/1CAM-HVAC".into()));
    let entries = entries_of(&[
        bbox(1, "FLAN", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
        bbox(2, "SJOI", [0.0, 200.0, 0.0], [50.0, 250.0, 50.0]),
        bbox(10, "WALL", [70.0, -100.0, 0.0], [120.0, 400.0, 500.0]),
    ]);
    let r_layout = select_rules(Some(&["layout-002".to_string()])).0[0];
    let r_hyd = select_rules(Some(&["hyd-001-3".to_string()])).0[0];
    let r_hvac = select_rules(Some(&["hvac-002".to_string()])).0[0];
    let res_layout = evaluate(r_layout, &entries, &HashMap::new(), &st);
    let res_hyd = evaluate(r_hyd, &entries, &HashMap::new(), &st);
    let res_hvac = evaluate(r_hvac, &entries, &HashMap::new(), &st);
    assert_eq!(res_layout.violation_total, 1);
    assert_eq!(res_layout.violations[0].source.refno, RefU64(1));
    assert_eq!(res_hyd.violation_total, 1);
    assert_eq!(res_hyd.violations[0].source.refno, RefU64(1));
    assert_eq!(res_hvac.violation_total, 1);
    assert_eq!(res_hvac.violations[0].source.refno, RefU64(2));
}

#[test]
fn memoized_element_attributes_queries_inner_at_most_once() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountingAttrs {
        names: AtomicUsize,
        attrs: AtomicUsize,
        ancestors: AtomicUsize,
        brans: AtomicUsize,
        ispes: AtomicUsize,
    }
    impl ElementAttributes for CountingAttrs {
        fn dbnum_of(&self, _: RefU64) -> Option<u32> { Some(1) }
        fn name_of(&self, refno: RefU64) -> Option<String> {
            self.names.fetch_add(1, Ordering::Relaxed);
            Some(format!("/ITEM-{}", refno.0))
        }
        fn attr_string_of(&self, _refno: RefU64, key: &str) -> Option<String> {
            self.attrs.fetch_add(1, Ordering::Relaxed);
            (key == "INSU").then(|| "40".to_string())
        }
        fn ancestor_of_noun(&self, _refno: RefU64, noun: &str) -> Option<(RefU64, String)> {
            self.ancestors.fetch_add(1, Ordering::Relaxed);
            (noun == "SITE").then(|| (RefU64(900), "/1RCP-PIPE".to_string()))
        }
        fn branch_root_of(&self, _refno: RefU64) -> Option<RefU64> {
            self.brans.fetch_add(1, Ordering::Relaxed);
            Some(RefU64(800))
        }
        fn resolve_ispe_mm(&self, _: RefU64, _: Option<f64>, _: Option<f64>) -> Option<f32> {
            self.ispes.fetch_add(1, Ordering::Relaxed);
            Some(25.0)
        }
    }
    let inner = Arc::new(CountingAttrs {
        names: AtomicUsize::new(0),
        attrs: AtomicUsize::new(0),
        ancestors: AtomicUsize::new(0),
        brans: AtomicUsize::new(0),
        ispes: AtomicUsize::new(0),
    });
    let memo = MemoizedElementAttributes::new(inner.clone() as Arc<dyn ElementAttributes>);
    for _ in 0..10 {
        assert_eq!(memo.name_of(RefU64(1)).as_deref(), Some("/ITEM-1"));
        assert_eq!(memo.attr_string_of(RefU64(1), "INSU").as_deref(), Some("40"));
        assert_eq!(memo.attr_string_of(RefU64(1), "TEMP"), None);
        assert_eq!(memo.ancestor_of_noun(RefU64(1), "site").map(|x| x.0), Some(RefU64(900)));
        assert_eq!(memo.branch_root_of(RefU64(1)), Some(RefU64(800)));
        assert_eq!(memo.resolve_ispe_mm(RefU64(55), Some(120.0), Some(50.0)), Some(25.0));
    }
    assert_eq!(inner.names.load(Ordering::Relaxed), 1);
    assert_eq!(inner.attrs.load(Ordering::Relaxed), 2);
    assert_eq!(inner.ancestors.load(Ordering::Relaxed), 1);
    assert_eq!(inner.brans.load(Ordering::Relaxed), 1);
    assert_eq!(inner.ispes.load(Ordering::Relaxed), 1);
}

#[test]
fn batch_eval_cache_matches_unmemoized_evaluate_raw_scoped_across_all_rules() {
    let mut st = attrs();
    // SITE 900 含管 1、法兰 2、风管 3、桥架 4；SITE 901 含管 5、设备 100（图元 6）、墙 10、板 11
    for id in [1u64, 2, 3, 4, 200] {
        st.ancestors.insert((RefU64(id), "SITE"), (RefU64(900), "/1CAM-HVACHB".into()));
    }
    for id in [5u64, 6, 10, 11, 100, 201] {
        st.ancestors.insert((RefU64(id), "SITE"), (RefU64(901), "/1RCV-PIPE".into()));
    }
    st.ancestors.insert((RefU64(1), "BRAN"), (RefU64(200), "/B200".into()));
    st.ancestors.insert((RefU64(2), "PIPE"), (RefU64(500), "/P500".into()));
    st.ancestors.insert((RefU64(3), "HVAC"), (RefU64(600), "/H600".into()));
    st.ancestors.insert((RefU64(4), "BRAN"), (RefU64(202), "/MV-TRAY-1".into()));
    st.ancestors.insert((RefU64(5), "BRAN"), (RefU64(201), "/B201".into()));
    st.ancestors.insert((RefU64(6), "EQUI"), (RefU64(100), "/T1-TR".into()));
    st.names.insert(RefU64(100), "/T1-TR".into());
    st.names.insert(RefU64(900), "/1CAM-HVACHB".into());
    st.attrs.insert((RefU64(200), "INSU"), "30".into());
    st.attrs.insert((RefU64(201), "TEMP"), "150".into());
    st.attrs.insert((RefU64(900), "TYPE"), "SITE".into());
    let entries = entries_of(&[
        bbox(1, "ELBO", [0.0, 0.0, 0.0], [40.0, 40.0, 40.0]),
        bbox(2, "FLAN", [60.0, 0.0, 0.0], [90.0, 40.0, 40.0]),
        bbox(3, "DUCT", [0.0, 80.0, 0.0], [50.0, 130.0, 50.0]),
        bbox(4, "FTUB", [0.0, 160.0, 0.0], [50.0, 200.0, 30.0]),
        bbox(5, "TUBE", [10.0, 10.0, 0.0], [50.0, 50.0, 40.0]),
        bbox(6, "BOX", [100.0, 0.0, 0.0], [160.0, 60.0, 80.0]),
        bbox(10, "WALL", [45.0, -50.0, 0.0], [55.0, 250.0, 300.0]),
        bbox(11, "FLOOR", [-50.0, -50.0, 60.0], [250.0, 250.0, 80.0]),
    ]);
    let mut tubes = HashMap::new();
    tubes.insert(RefU64(200), Aabb::new(Point::new(0.0, 0.0, 0.0), Point::new(42.0, 20.0, 20.0)));
    tubes.insert(RefU64(201), Aabb::new(Point::new(20.0, 0.0, 0.0), Point::new(44.0, 20.0, 20.0)));
    let equipment = equipment_unions(&entries, &st);
    let all_rules = select_rules(None).0;
    let scope = SiteZoneScope {
        sites: HashSet::from([RefU64(900)]),
        zones: HashSet::new(),
        applied: vec![RefU64(900).to_pdms_str()],
        warnings: Vec::new(),
    };
    let memo = MemoizedElementAttributes::new(Arc::new(st) as Arc<dyn ElementAttributes>);
    let scope_cfg = ScopeNamingConfig::default();
    for scope_opt in [None, Some(&scope)] {
        for precise_mode in [false, true] {
            let mut batch = BatchEvalCache::new(&entries, &tubes, &equipment, &memo, scope_opt, &scope_cfg);
            for &rule in &all_rules {
                let expected = finalize(
                    evaluate_raw_scoped(rule, &entries, &tubes, &equipment, &memo, precise_mode, scope_opt, &scope_cfg),
                    None,
                );
                let actual = finalize(batch.evaluate_rule(rule, precise_mode), None);
                assert_eq!(
                    serde_json::to_value(&actual).unwrap(),
                    serde_json::to_value(&expected).unwrap(),
                    "rule {} mismatch (scope={}, precise={precise_mode})",
                    rule.id,
                    scope_opt.is_some()
                );
            }
        }
    }
}

#[test]
fn example_rule_check_toml_parses_and_matches_defaults() {
    #[derive(Deserialize)]
    struct FullExampleToml {
        rooms: room_rules::RoomRuleConfig,
        scope_naming: ScopeNamingConfig,
    }
    let raw = include_str!("../../../scripts/templates/rule_check.example.toml");
    let parsed: FullExampleToml = toml::from_str(raw).expect("valid rule_check.example.toml");
    assert_eq!(parsed.scope_naming, ScopeNamingConfig::default());
    let def_rooms = room_rules::RoomRuleConfig::default();
    assert_eq!(parsed.rooms.cabinet_name_suffixes, def_rooms.cabinet_name_suffixes);
    assert_eq!(parsed.rooms.battery_name_keywords, def_rooms.battery_name_keywords);
    assert_eq!(parsed.rooms.transformer_name_suffixes, def_rooms.transformer_name_suffixes);
    assert_eq!(parsed.rooms.electrical_room_keywords, def_rooms.electrical_room_keywords);
}

#[test]
fn h2o_liquid_root_valve_is_not_misclassified_as_gas_and_uses_spsp_fallback() {
    let mut st = attrs();
    st.brans.insert(RefU64(1), RefU64(10));
    st.attrs.insert((RefU64(1), "SPLN"), "1RCP005MP".into());
    st.attrs.insert((RefU64(10), ":MDSComment"), "ZD_FLUID=H2O;YKSX=1RCP005MP".into());
    st.attrs.insert((RefU64(10), "FUNC"), "H2O".into());
    st.attrs.insert((RefU64(10), "DUTY"), "LIQUID-WATER".into());
    st.brans.insert(RefU64(2), RefU64(20));
    st.attrs.insert((RefU64(2), "SPSP"), "YKSX=1RCP003MP;ZD_FLUID=GAS".into());
    st.attrs.insert((RefU64(20), "FUNC"), "GAS".into());
    let entries = entries_of(&[
        bbox(1, "VALV", [0.0, 0.0, 700.0], [200.0, 200.0, 1732.0]),
        bbox(2, "VALV", [500.0, 0.0, 1644.0], [700.0, 200.0, 2000.0]),
        bbox(3, "FLOOR", [-100.0, -100.0, -200.0], [1000.0, 1000.0, 0.0]),
        bbox(4, "FLOOR", [-100.0, -100.0, 3500.0], [1000.0, 1000.0, 3700.0]),
    ]);
    let rule12 = select_rules(Some(&["layout-012".to_string()])).0[0];
    let r12 = evaluate(rule12, &entries, &HashMap::new(), &st);
    assert_eq!(r12.violations.len(), 1);
    assert_eq!(r12.violations[0].source.refno, RefU64(1));
    let rule13 = select_rules(Some(&["layout-013".to_string()])).0[0];
    let r13 = evaluate(rule13, &entries, &HashMap::new(), &st);
    assert_eq!(r13.violations.len(), 1);
    assert_eq!(r13.violations[0].source.refno, RefU64(2));
}

#[test]
fn olet_directed_clearance_resolves_pdms_ori_euler_ori_and_spsp_yksx_tags() {
    let mut st = attrs();
    // OLET 1: lateral +Y via PDMS ORI string, tag via :YKSX (SPLN must no longer be treated as YKSX)
    st.attrs.insert((RefU64(1), ":YKSX"), "1RCP021ST".into());
    st.attrs.insert((RefU64(1), "ORI"), "Y IS E AND Z IS N WRT /*".into());
    st.owners.insert(RefU64(2), RefU64(200));
    st.attrs.insert((RefU64(200), "ORI"), "0,0,90".into());
    st.attrs.insert((RefU64(2), "SPSP"), "YKSX=1RCP022ST".into());
    st.attrs.insert((RefU64(2), "ORI"), "0,90,0".into());
    let entries = entries_of(&[
        bbox(1, "OLET", [0.0, 0.0, 1437.0], [126.0, 108.0, 1563.0]),
        bbox(10, "SCTN", [0.0, 258.0, 1437.0], [126.0, 458.0, 1563.0]),
        bbox(2, "OLET", [1000.0, 0.0, 1437.0], [1126.0, 108.0, 1563.0]),
        bbox(11, "SCTN", [1000.0, 258.0, 1437.0], [1126.0, 458.0, 1563.0]),
    ]);
    let rule24 = select_rules(Some(&["layout-024".to_string()])).0[0];
    let r24 = evaluate(rule24, &entries, &HashMap::new(), &st);
    assert_eq!(r24.violations.len(), 2);
    let refs: Vec<RefU64> = r24.violations.iter().map(|v| v.source.refno).collect();
    assert!(refs.contains(&RefU64(1)));
    assert!(refs.contains(&RefU64(2)));
}

#[test]
fn resolve_cabinet_front_xy_ignores_numeric_euler_ori() {
    let mut st = attrs();
    st.attrs.insert((RefU64(1), "ORI"), "-90,0,0".into());
    st.attrs.insert((RefU64(2), "ORI"), "Y IS E AND Z IS N WRT /*".into());
    let box1 = Aabb::new(Point::new(0.0, 0.0, 0.0), Point::new(1200.0, 600.0, 2000.0));
    assert_eq!(resolve_cabinet_front_xy(&box1, RefU64(1), CABINET_DIR_ATTR_KEYS, &st), [0.0, -1.0]);
    // Explicit PDMS Z IS N string resolves to [0, 1]
    assert_eq!(resolve_cabinet_front_xy(&box1, RefU64(2), CABINET_DIR_ATTR_KEYS, &st), [0.0, 1.0]);
}

#[test]
fn layout_006_catches_e3d_fbli_blind_flange_with_kd_and_skips_non_kd() {
    let mut st = attrs();
    st.names.insert(RefU64(1), "/RC-A-FBLI-KD-TRAP".into());
    st.names.insert(RefU64(2), "/RC-A-PCOM-NOKD-CTRL".into());
    st.brans.insert(RefU64(1), RefU64(10));
    st.brans.insert(RefU64(2), RefU64(10));
    let entries = entries_of(&[
        bbox(1, "FBLI", [0.0, 0.0, 0.0], [40.0, 100.0, 100.0]),
        bbox(2, "PCOM", [300.0, 0.0, 0.0], [340.0, 100.0, 100.0]),
    ]);
    let mut tubes = HashMap::new();
    tubes.insert(RefU64(20), Aabb::new(Point::new(0.0, 115.0, 0.0), Point::new(400.0, 172.0, 100.0)));
    let rule06 = select_rules(Some(&["layout-006".to_string()])).0[0];
    let res = evaluate(rule06, &entries, &tubes, &st);
    let srcs: Vec<RefU64> = res.violations.iter().map(|v| v.source.refno).collect();
    assert!(srcs.contains(&RefU64(1)), "FBLI with KD in name at 15 mm from adjacent TUBI must fail layout-006");
    assert!(!srcs.contains(&RefU64(2)), "PCOM without KD in name must be skipped by layout-006");
}

#[test]
fn layout_008_skips_series_valves_on_same_bran_and_flags_parallel_valves() {
    let mut st = attrs();
    // Series valves on same BRAN 10 (70 mm apart) must NOT fail layout-008
    st.brans.insert(RefU64(1), RefU64(10));
    st.brans.insert(RefU64(2), RefU64(10));
    // Parallel valve on BRAN 20 (70 mm from valve 1) MUST fail layout-008
    st.brans.insert(RefU64(3), RefU64(20));
    let entries = entries_of(&[
        bbox(1, "VALV", [0.0, 0.0, 0.0], [200.0, 200.0, 200.0]),
        bbox(2, "VALV", [290.0, 0.0, 0.0], [490.0, 200.0, 200.0]),
        bbox(3, "VALV", [0.0, 270.0, 0.0], [200.0, 470.0, 200.0]),
    ]);
    let rule08 = select_rules(Some(&["layout-008".to_string()])).0[0];
    let res = evaluate(rule08, &entries, &HashMap::new(), &st);
    assert_eq!(res.violations.len(), 1, "only cross-BRAN parallel pair fails: {:?}", res.violations);
    let pair = (res.violations[0].source.refno, res.violations[0].target.refno);
    assert!(pair == (RefU64(1), RefU64(3)) || pair == (RefU64(3), RefU64(1)));
}

#[test]
fn olet_direction_reads_dir_kv_from_mds_comment_uda() {
    let mut st = attrs();
    st.attrs.insert((RefU64(1), ":MDSComment"), "YKSX=1RCP021ST;DIR=+Y".into());
    let entries = entries_of(&[
        bbox(1, "OLET", [0.0, 0.0, 1437.0], [126.0, 108.0, 1563.0]),
        bbox(10, "SCTN", [0.0, 258.0, 1437.0], [126.0, 458.0, 1563.0]),
    ]);
    let rule24 = select_rules(Some(&["layout-024".to_string()])).0[0];
    let res = evaluate(rule24, &entries, &HashMap::new(), &st);
    assert_eq!(res.violations.len(), 1, "OLET with :MDSComment DIR=+Y must resolve lateral +Y clearance");
}

#[test]
fn layout_019_equi_skips_own_child_primitives_and_checks_external_targets() {
    let mut st = attrs();
    st.names.insert(RefU64(100), "/RC-A-EQUI-ACT-YC-PASS".into());
    st.names.insert(RefU64(200), "/RC-A-EQUI-ACT-YC-FAIL".into());
    st.ancestors.insert((RefU64(101), "EQUI"), (RefU64(100), "/RC-A-EQUI-ACT-YC-PASS".into()));
    st.ancestors.insert((RefU64(201), "EQUI"), (RefU64(200), "/RC-A-EQUI-ACT-YC-FAIL".into()));
    let entries = entries_of(&[
        // PASS EQUI (child BOX [0..400, 0..400, 0..600]) at 300 mm from external SCTN [0..400, 700..800, 0..600]
        bbox(101, "BOX", [0.0, 0.0, 0.0], [400.0, 400.0, 600.0]),
        bbox(110, "SCTN", [0.0, 700.0, 0.0], [400.0, 800.0, 600.0]),
        // FAIL EQUI (child BOX [2000..2400, 0..400, 0..600]) at 150 mm from external SCTN [2000..2400, 550..650, 0..600]
        bbox(201, "BOX", [2000.0, 0.0, 0.0], [2400.0, 400.0, 600.0]),
        bbox(210, "SCTN", [2000.0, 550.0, 0.0], [2400.0, 650.0, 600.0]),
    ]);
    let rule19 = select_rules(Some(&["layout-019".to_string()])).0[0];
    let res = evaluate(rule19, &entries, &HashMap::new(), &st);
    assert_eq!(res.violations.len(), 1, "only the 150 mm EQUI must fail: {:?}", res.violations);
    assert_eq!(res.violations[0].source.refno, RefU64(200));
    assert_eq!(res.violations[0].target.refno, RefU64(210));
    assert!((res.violations[0].measured_mm - 150.0).abs() < 0.1);
}

#[test]
fn resolve_rule_check_config_path_follows_documented_precedence() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("cwd");
    let db_dir = tmp.path().join("db");
    std::fs::create_dir_all(cwd.join("resource")).unwrap();
    std::fs::create_dir_all(&db_dir).unwrap();
    let db_opt = db_dir.join("DbOption.toml");
    let resource_cfg = cwd.join("resource").join("rule_check.toml");
    let cwd_cfg = cwd.join("rule_check.toml");
    let db_cfg = db_dir.join("rule_check.toml");
    std::fs::write(&resource_cfg, "[rooms]\n").unwrap();
    assert_eq!(resolve_rule_check_config_path_from(None, Some(db_opt.as_os_str()), &cwd), (resource_cfg.clone(), false));
    std::fs::write(&cwd_cfg, "[rooms]\n").unwrap();
    assert_eq!(resolve_rule_check_config_path_from(None, Some(db_opt.as_os_str()), &cwd), (cwd_cfg.clone(), false));
    std::fs::write(&db_cfg, "[rooms]\n").unwrap();
    assert_eq!(resolve_rule_check_config_path_from(None, Some(db_opt.as_os_str()), &cwd), (db_cfg.clone(), false));
    let explicit = tmp.path().join("custom.toml");
    assert_eq!(
        resolve_rule_check_config_path_from(Some(explicit.as_os_str()), Some(db_opt.as_os_str()), &cwd),
        (explicit, true)
    );
}

#[test]
fn resolve_yksx_tag_ignores_spln_spool_name() {
    let mut st = attrs();
    st.attrs.insert((RefU64(1), "SPLN"), "1RCP021ST".into());
    assert_eq!(resolve_yksx_tag(RefU64(1), None, &st), None);
    st.attrs.insert((RefU64(2), ":YKSX"), "1RCP021ST".into());
    assert_eq!(resolve_yksx_tag(RefU64(2), None, &st).as_deref(), Some("1RCP021ST"));
}

#[test]
fn negative_openings_excluded_from_any_other_and_except_targets() {
    let mut st = attrs();
    st.names.insert(RefU64(100), "/ACT-YC".into());
    st.ancestors.insert((RefU64(1), "EQUI"), (RefU64(100), "/ACT-YC".into()));
    st.names.insert(RefU64(200), "/1ZZZL001".into());
    st.ancestors.insert((RefU64(10), "EQUI"), (RefU64(200), "/1ZZZL001".into()));

    // Case 1: layout-019 uses TargetSpec::AnyOther (200mm threshold)
    let entries_any = entries_of(&[
        bbox(1, "BOX", [0.0, 0.0, 0.0], [500.0, 500.0, 500.0]),
        bbox(2, "NBOX", [510.0, 0.0, 0.0], [600.0, 500.0, 500.0]),
        bbox(3, "NCYL", [510.0, 0.0, 0.0], [600.0, 500.0, 500.0]),
        bbox(4, "NXTR", [510.0, 0.0, 0.0], [600.0, 500.0, 500.0]),
        bbox(5, "SCTN", [650.0, 0.0, 0.0], [800.0, 500.0, 500.0]),
    ]);
    let rule19 = rule_by_id("layout-019");
    let res19 = evaluate(rule19, &entries_any, &HashMap::new(), &st);
    assert_eq!(res19.violations.len(), 1, "layout-019 must flag SCTN only: {:?}", res19.violations);
    assert_eq!(res19.violations[0].target.refno, RefU64(5));
    let scope_cfg = ScopeNamingConfig::default();
    let tubes = HashMap::new();
    let eq_any = equipment_unions(&entries_any, &st);
    let mut batch_any = BatchEvalCache::new(&entries_any, &tubes, &eq_any, &st, None, &scope_cfg);
    let batch_any_res = finalize(batch_any.evaluate_rule(rule19, false), None);
    assert_eq!(batch_any_res.violations.len(), 1);
    assert_eq!(batch_any_res.violations[0].target.refno, RefU64(5));

    // Case 2: elec-039 uses TargetSpec::AnyOtherExcept(WALL_NOUNS) (800mm threshold)
    let entries_except = entries_of(&[
        bbox(10, "BOX", [2000.0, 0.0, 0.0], [2500.0, 500.0, 500.0]),
        bbox(11, "WALL", [2510.0, 0.0, 0.0], [2600.0, 500.0, 500.0]),
        bbox(12, "NBOX", [2510.0, 0.0, 0.0], [2600.0, 500.0, 500.0]),
        bbox(13, "NCYL", [2510.0, 0.0, 0.0], [2600.0, 500.0, 500.0]),
        bbox(14, "NXTR", [2510.0, 0.0, 0.0], [2600.0, 500.0, 500.0]),
        bbox(15, "SCTN", [2700.0, 0.0, 0.0], [2900.0, 500.0, 500.0]),
    ]);
    let rule39 = rule_by_id("elec-039");
    let res39 = evaluate(rule39, &entries_except, &HashMap::new(), &st);
    assert_eq!(res39.violations.len(), 1, "elec-039 must flag SCTN only: {:?}", res39.violations);
    assert_eq!(res39.violations[0].target.refno, RefU64(15));
    let eq_exc = equipment_unions(&entries_except, &st);
    let mut batch_exc = BatchEvalCache::new(&entries_except, &tubes, &eq_exc, &st, None, &scope_cfg);
    let batch_exc_res = finalize(batch_exc.evaluate_rule(rule39, false), None);
    assert_eq!(batch_exc_res.violations.len(), 1);
    assert_eq!(batch_exc_res.violations[0].target.refno, RefU64(15));
    assert!(!rules_need_negative_openings(&[rule19, rule39]));
    assert!(rules_need_negative_openings(&[rule_by_id("hvac-009")]));
}

#[test]
fn finalize_attaches_oriented_witness_points_and_omits_on_aabb() {
    let aabb_raw = raw_of("layout-001", vec![finding(10, 100.0, vec![cand(2, "WALL", 40.0)])]);
    let aabb_res = finalize(aabb_raw.clone(), None);
    assert_eq!(aabb_res.violation_total, 1);
    assert!(aabb_res.violations[0].witness.is_none());
    let aabb_json = serde_json::to_value(&aabb_res.violations[0]).unwrap();
    assert!(aabb_json.get("witness").is_none());
    let side_small = precise::Side::of(RefU64(2), "WALL");
    let side_large = precise::Side::of(RefU64(10), "TUBE");
    let mut exact = precise::ExactMap::new();
    exact.insert(
        precise::canonical_pair(side_large, side_small),
        precise::ExactOutcome::Distance(precise::ExactHit {
            distance_mm: 42.0,
            witness: Some(precise::ExactWitness {
                source_point: [200.0, 0.0, 0.0],
                target_point: [242.0, 0.0, 0.0],
                intersects: false,
                method: "closest-points",
            }),
        }),
    );
    let refined = finalize(aabb_raw, Some(&exact));
    assert_eq!(refined.violation_total, 1);
    let witness = refined.violations[0].witness.expect("precise violation must include oriented witness");
    assert_eq!(witness.source_point, [242.0, 0.0, 0.0]);
    assert_eq!(witness.target_point, [200.0, 0.0, 0.0]);
    assert!(!witness.intersects);
    assert_eq!(witness.method, "closest-points");

    // Non-surface-distance rule (layout-004 VerticalAbove) keeps accuracy="aabb" and must not
    let vertical_raw = raw_of("layout-004", vec![finding(10, 300.0, vec![cand(2, "FLOOR", 120.0)])]);
    let vertical_res = finalize(vertical_raw, Some(&exact));
    assert_eq!(vertical_res.violation_total, 1);
    assert_eq!(vertical_res.violations[0].accuracy, ACCURACY_AABB);
    assert_eq!(vertical_res.violations[0].exact_surface_mm, Some(42.0));
    assert!(vertical_res.violations[0].witness.is_none());
}

#[tokio::test]
async fn load_spatial_snapshot_and_run_with_host_use_injected_host_without_global_singleton() {
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use crate::host::test_support::InMemoryRuleCheckHost;
    use crate::host::{BoxFuture, RuleCheckHost, SpatialTreeState};
    use crate::types::{DbnumWatermarkSnapshot, RoomPanelMap};

    let host = InMemoryRuleCheckHost {
        tree_status: SpatialTreeState::Loading,
        tube_index: HashMap::from([(
            RefU64(9001),
            Aabb::new([0.0, 0.0, 0.0].into(), [10.0, 10.0, 10.0].into()),
        )]),
        ..Default::default()
    };
    let attrs: Arc<dyn ElementAttributes> = Arc::new(StubAttrs::default());
    let (selected, _) = select_rules(Some(&["layout-001".to_string()]));
    let snapshot = load_spatial_snapshot_with_host(&host, &selected, Arc::clone(&attrs), false).await;
    assert!(!snapshot.ready);
    assert_eq!(snapshot.tree_state, "loading");
    assert!(!snapshot.tube_read_failed);
    assert_eq!(snapshot.tubes.len(), 1);
    assert!(snapshot.warnings.iter().any(|w| w.contains("loading")));

    let resp = run_with_host(
        &host,
        Some(vec!["layout-001".to_string()]),
        Arc::clone(&attrs),
        RunOptions::default(),
    )
    .await;
    assert_eq!(resp.tree_state, "loading");
    assert_eq!(resp.rules_run, 1);
    assert!(resp.results[0].violations.is_empty());

    struct FailingTubeHost;
    impl RuleCheckHost for FailingTubeHost {
        fn spatial_tree_state(&self) -> (String, bool) { ("uninitialized".to_string(), false) }
        fn spatial_tree_status(&self) -> SpatialTreeState { SpatialTreeState::Uninitialized }
        fn read_tube_index(&self) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, Aabb>>> {
            Box::pin(async { anyhow::bail!("injected tube failure") })
        }
        fn load_room_panel_map(&self) -> BoxFuture<'_, anyhow::Result<RoomPanelMap>> {
            Box::pin(async { Ok(RoomPanelMap::default()) })
        }
        fn load_element_rooms(&self, _: &[RefU64]) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, BTreeSet<String>>>> {
            Box::pin(async { Ok(HashMap::new()) })
        }
        fn meshes_dir(&self) -> PathBuf { PathBuf::new() }
        fn build_db_set(&self, _: u32) -> BoxFuture<'_, anyhow::Result<Arc<e3d_io::db_element::DbSet>>> {
            Box::pin(async { anyhow::bail!("unused") })
        }
        fn is_durable_store(&self) -> bool { false }
        fn is_read_through(&self) -> bool { false }
        fn list_dbnum_watermarks(&self) -> BoxFuture<'_, anyhow::Result<Vec<DbnumWatermarkSnapshot>>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    let err_snap = load_spatial_snapshot_with_host(&FailingTubeHost, &selected, attrs, false).await;
    assert!(err_snap.tube_read_failed);
    assert_eq!(err_snap.tree_state, "uninitialized");
    assert!(err_snap.warnings.iter().any(|w| w.contains("injected tube failure")));
}

#[test]
fn required_wall_can_be_outside_the_old_probe() {
    let rule = rule_by_id("hvac-007");
    let damper = bbox(1, "DAMP", [0., 0., 0.], [50., 50., 50.]);
    let absent = evaluate(rule, std::slice::from_ref(&damper), &HashMap::new(), &attrs());
    assert_eq!(absent.assessment.verdict, coverage::Verdict::Uncheckable);
    assert_eq!(absent.assessment.coverage.checked, 0);
    for gap in [175.0f32, 200., 225., 230., 231., 725., 726., 800., 5000.] {
        let entries = [
            damper.clone(),
            bbox(2, "WALL", [gap + 50., -50., 0.], [gap + 100., 100., 1000.]),
        ];
        let result = evaluate(rule, &entries, &HashMap::new(), &attrs());
        assert_eq!(
            result.violation_total,
            usize::from(![175., 225., 230.].contains(&gap)),
            "gap={gap}"
        );
    }
}

#[test]
fn ordered_supports_keep_gaps() {
    use crate::test_support::item;
    let entries: Vec<_> = [(1u64, 0.0f32), (3, 4000.), (4, 6000.)]
        .into_iter()
        .map(|(id, x)| item(id, "SUPP", [x, 0., 0.], [x + 50., 50., 50.]))
        .collect();
    let order = [RefU64(1), RefU64(2), RefU64(3), RefU64(4)];
    let response = attr_rules::evaluate_attrs(
        &room::RoomSemantics::default(),
        &entries,
        Some(&["hvac-006".into()]),
        Some(&order),
        &attrs(),
        &attr_rules::AttrRuleConfig::default(),
    );
    assert_eq!(response.results[0].checked_items, 1);
    assert_eq!(response.results[0].assessment.coverage.unchecked, 2);
    assert_eq!(response.results[0].assessment.verdict, coverage::Verdict::Partial);
    assert_eq!(response.results[0].violation_total, 0);
}

#[test]
fn formal_results_keep_every_finding_and_use_pack_requirements() {
    let mut rule = *rule_by_id("layout-001");
    rule.threshold_mm = 150.;
    let mut entries = vec![bbox(2000, "WALL", [130., 0., 0.], [150., 10., 10.])];
    for id in 1..=501 {
        entries.push(bbox(id, "TUBE", [0., 0., 0.], [10., 10., 10.]));
    }
    let raw = evaluate_raw(&rule, &entries, &HashMap::new(), &HashMap::new(), &attrs(), false);
    let quick = finalize(raw.clone(), None);
    let report = finalize_with_limit(raw, None, usize::MAX);
    assert_eq!(quick.violation_total, 501);
    assert_eq!(quick.violations.len(), 500);
    assert!(quick.truncated);
    assert!(!report.truncated);
    assert_eq!(report.violations.len(), 501);
    assert_eq!(report.assessment.effective_requirement, "≥150 mm");
    let rows = store::normalize_spatial_results("rc-test", &[report], &mut 0);
    assert_eq!(rows.len(), 501);
    assert!(
        rows.iter()
            .all(|f| f.detail.contains("150 mm") && !f.detail.contains("100 mm"))
    );
}

#[test]
fn mutual_rule_ties_are_independent_of_source_and_target_enumeration() {
    let mut raw = raw_of(
        "layout-005",
        vec![
            finding(1, 100., vec![cand(2, "ELBO", 0.), cand(3, "ELBO", 0.)]),
            finding(2, 100., vec![cand(1, "ELBO", 0.), cand(3, "ELBO", 0.)]),
            finding(3, 100., vec![cand(2, "ELBO", 0.), cand(1, "ELBO", 0.)]),
        ],
    );
    let exact = precise::ExactMap::new();
    for mode in [None, Some(&exact)] {
        let expected = finalize(raw.clone(), mode);
        raw.findings.reverse();
        for f in &mut raw.findings {
            f.candidates.reverse();
        }
        let observed = finalize(raw.clone(), mode);
        assert_eq!(
            serde_json::to_value(expected).unwrap(),
            serde_json::to_value(observed).unwrap()
        );
    }
}

#[test]
fn nearest_wall_search_cost_by_distance() {
    let rule = rule_by_id("hvac-007");
    let source = bbox(10, "DAMP", [0., 0., 0.], [50., 50., 50.]);
    let stub = attrs();
    let tubes = HashMap::new();
    for gap in [725.0f32, 726.0, 5000.0] {
        let wall = bbox(20, "WALL", [gap+50., 0., 0.], [gap+100., 100., 1000.]);
        let entries = [source.clone(), wall];
        let started = std::time::Instant::now();
        for _ in 0..1000 {
            let row = evaluate(rule, &entries, &tubes, &stub);
            assert_eq!(row.violations[0].measured_mm, gap);
        }
        eprintln!("nearest wall gap={gap}mm 1000 evaluations {:?}", started.elapsed());
    }
}

#[tokio::test]
async fn absent_openings_are_distinct_from_missing_libraries_and_failed_enumeration() {
    use crate::host::test_support::InMemoryRuleCheckHost;
    struct Missing;
    impl ElementAttributes for Missing {
        fn dbnum_of(&self, _: RefU64) -> Option<u32> { None }
        fn name_of(&self, _: RefU64) -> Option<String> { None }
        fn try_children_of(&self, _: RefU64) -> anyhow::Result<Vec<(RefU64, String)>> {
            anyhow::bail!("unreadable host")
        }
    }
    let host = InMemoryRuleCheckHost::default();
    let bounds = Aabb::new([0.; 3].into(), [100.; 3].into());
    let hosts = vec![(RefU64(1), bounds)];
    let clean = resolve_openings(&host, Arc::new(crate::test_support::StubAttrs::default()), hosts.clone()).await;
    assert!(clean.gaps.is_empty() && clean.entries.is_empty());
    let mut a = crate::test_support::StubAttrs::default();
    a.children.insert(RefU64(1), vec![(RefU64(2), "NBOX".into())]);
    let missing = resolve_openings(&host, Arc::new(a), hosts.clone()).await;
    assert_eq!(missing.gaps["opening_db_unavailable"], 1);
    let failure = resolve_openings(&host, Arc::new(MemoizedElementAttributes::new(Arc::new(Missing))), hosts).await;
    assert_eq!(failure.gaps["opening_children_failed"], 1);
    let mut assessment = coverage::Assessment::new(coverage::Coverage::checked("item", 1), "", 0, 0);
    assessment.mark_opening_gaps(&missing.gaps, 0);
    assert_eq!(assessment.verdict, coverage::Verdict::Uncheckable);
    assert_eq!((assessment.coverage.checked, assessment.coverage.unchecked), (0, 1));
    assessment.mark_opening_gaps(&failure.gaps, 1);
    assert_eq!(assessment.verdict, coverage::Verdict::Violated);
    assert!(assessment.coverage.incomplete());
}

#[test]
fn missing_layer_is_neither_bare_nor_a_passing_insulated_check() {
    let entries = vec![bbox(1,"TUBE",[0.;3],[10.;3]),bbox(2,"TUBE",[90.,0.,0.],[100.,10.,10.])];
    let mut stub=attrs();
    stub.brans.insert(RefU64(1),RefU64(11));
    stub.brans.insert(RefU64(2),RefU64(12));
    for id in ["hyd-001-4","hyd-001-5","layout-005"] {
        let rules = select_rules(Some(&[id.to_string()])).0;
        let check = |stub:&StubAttrs| evaluate_spatial_snapshot_for_test(&rules,&entries,&HashMap::new(),stub,None,&Default::default(),None).remove(0);
        let row=check(&stub);
        assert!(row.assessment.coverage.incomplete(),"{id}");
        assert!(row.assessment.coverage.reasons.contains_key("insulation_unknown"));
        let mut bare=attrs();
        bare.attrs.insert((RefU64(1),"INSU"),"0".to_string());
        bare.attrs.insert((RefU64(2),"INSU"),"NONE".to_string());
        assert!(!check(&bare).assessment.coverage.incomplete());
        bare.attrs.insert((RefU64(2),"ISPE"),"1/88".to_string());
        assert!(check(&bare).assessment.coverage.incomplete());
    }
}
