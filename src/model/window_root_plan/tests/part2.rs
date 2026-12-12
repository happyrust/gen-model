use super::*;
use super::super::*;

/// 的第一票由 e3d-model 戳表给，放行不改档，只有戳跳了记 `CacheStamp`。
#[test]
fn a_change_is_metadata_only_when_every_attribute_is_data_only_and_nothing_structural_moved() {
    use e3d_model::element_diff::MemberDelta;
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "ELBO".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    assert_eq!(change_metadata_tier(&diff(&["NAME"])), Some(NoModelTier::MetadataOnly));
    assert_eq!(change_metadata_tier(&diff(&["DESC", "NAME", "PURP", "FUNC", "LCHKDA"])), Some(NoModelTier::MetadataOnly));
    assert!(change_is_metadata_only(&diff(&["NAME"])));
    assert_eq!(change_metadata_tier(&diff(&["DUTY"])), Some(NoModelTier::UnreadAttribute));
    assert_eq!(change_metadata_tier(&diff(&["SCREF"])), Some(NoModelTier::UnreadAttribute));
    assert_eq!(change_metadata_tier(&diff(&["HREF"])), None);
    assert_eq!(change_metadata_tier(&diff(&["DUTY", "NAME"])), Some(NoModelTier::UnreadAttribute));
    assert_eq!(change_metadata_tier(&diff(&["DIR"])), None);
    assert_eq!(change_metadata_tier(&diff(&["NAME", "DIR"])), None);
    assert!(change_metadata_tier(&diff(&["NAME", "DIAM"])).is_none());
    assert!(change_metadata_tier(&diff(&["NAME", "POS"])).is_none());
    assert!(change_metadata_tier(&diff(&["NAME", "SPRE"])).is_none());
    assert_eq!(change_metadata_tier(&diff(&["CACHID"])), Some(NoModelTier::CacheStamp));
    assert_eq!(change_metadata_tier(&diff(&["NAME", "CACHID"])), Some(NoModelTier::MetadataOnly));
    assert!(change_metadata_tier(&diff(&["POS", "CACHID"])).is_none());
    assert!(!change_is_metadata_only(&diff(&["UDA:42"])));
    assert_eq!(change_metadata_tier(&diff(&[])), None);
    let mut typed = diff(&["NAME"]);
    typed.type_changed = Some(("BRAN".into(), "ELBO".into()));
    assert!(change_metadata_tier(&typed).is_none());
    let mut reparented = diff(&["NAME"]);
    reparented.owner_changed = Some((Some("24384/2".into()), Some("24384/3".into())));
    assert!(change_metadata_tier(&reparented).is_none());
    let mut members = diff(&["NAME"]);
    members.members = Some(MemberDelta { added: vec![], removed: vec![], reordered: true, });
    assert!(change_metadata_tier(&members).is_none());
    let mut opaque = diff(&["NAME"]);
    opaque.opaque = true;
    assert!(change_metadata_tier(&opaque).is_none());
}

#[test]
fn only_unstamped_metadata_only_changes_stop_seeding_the_closure() {
    use e3d_model::element_diff::MemberDelta;
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24382/1074".into(),
        noun: "EQUI".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    assert!(metadata_only_change_seeds_no_root(&diff(&["NAME"])));
    assert!(metadata_only_change_seeds_no_root(&diff(&["NAME", "DESC"])));
    assert!(metadata_only_change_seeds_no_root(&diff(&["DUTY"])));
    assert!(metadata_only_change_seeds_no_root(&diff(&["NAME", "DUTY"])));
    // 戳：单独跳是第三档，夹在放行属性里也照旧做种子。名单只有 e3d-model 那一份。
    for stamp in e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES
        .iter()
        .copied()
    {
        assert!(!metadata_only_change_seeds_no_root(&diff(&[stamp])), "{stamp}");
        assert!(!metadata_only_change_seeds_no_root(&diff(&["NAME", stamp])), "{stamp}");
        assert!(!metadata_only_change_seeds_no_root(&diff(&["DUTY", stamp])), "{stamp}");
    }
    assert!(!metadata_only_change_seeds_no_root(&diff(&["DIAM"])));
    assert!(!metadata_only_change_seeds_no_root(&diff(&["POS"])));
    assert!(!metadata_only_change_seeds_no_root(&diff(&["NAME", "DIR"])));
    assert!(!metadata_only_change_seeds_no_root(&diff(&["UDA:42"])));
    assert!(!metadata_only_change_seeds_no_root(&diff(&[])));
    let mut typed = diff(&["NAME"]);
    typed.type_changed = Some(("EQUI".into(), "SUBE".into()));
    assert!(!metadata_only_change_seeds_no_root(&typed));
    let mut reparented = diff(&["NAME"]);
    reparented.owner_changed = Some((Some("24382/1".into()), Some("24382/2".into())));
    assert!(!metadata_only_change_seeds_no_root(&reparented));
    let mut members = diff(&["NAME"]);
    members.members = Some(MemberDelta { added: vec![], removed: vec![], reordered: true, });
    assert!(!metadata_only_change_seeds_no_root(&members));
    let mut opaque = diff(&["NAME"]);
    opaque.opaque = true;
    assert!(!metadata_only_change_seeds_no_root(&opaque));
}

/// GitHub #75：窗口规划那一行只印 e3d-model 账的**计划半**。样本是 ams7997 385→387（BRAN `24381/145764` 只改
#[test]
fn the_window_plan_line_carries_the_plan_half_of_the_increment_account_only() {
    let report = IncrementReport {
        base_sesno: 385,
        target_sesno: 387,
        candidates: 2,
        modified: 2,
        rolled_up: 1,
        no_model: BTreeMap::from([("DBMDAT".to_string(), 1)]),
        derived_to_regenerate: 1,
        ..Default::default()
    };
    let line = plan_totals_line(&report);
    assert_eq!(
        line,
        "window 385→387: candidates=2 (+0 ~2 -0) rolled_up=1 unchanged=0 no_model=1 \
         (metadata_only=0 unread_attribute=0 cache_stamp=0) unresolved=0 cascades=0 units regen=0 \
         remove=0 derived=1"
    );
    // 计划半与 e3d-model 那一行的前半段逐字相同：两边说的是同一本账，只是这里不带没跑过的那一半。
    let full = report.totals_line();
    assert!(
        full.starts_with(&line),
        "计划半要与 totals_line 的前半段逐字相同:\n{line}\n{full}"
    );
    let execution_half = &full[line.len()..];
    for field in [
        "regenerated=",
        "skipped=",
        "derived regen=",
        "retired=",
        "tubes +",
    ] {
        assert!(execution_half.contains(field), "e3d-model 那一行的后半段应当还是执行账（{field}）: {execution_half}");
        assert!(!line.contains(field), "计划那一行不带执行账 {field}: {line}");
    }
}

#[test]
fn the_production_window_plan_does_not_print_the_unexecuted_account() {
    let source = include_str!("../../window_root_plan.rs").replace("\r\n", "\n");
    let body = source
        .split_once(concat!("pub(crate) async fn ", "build_model_update_plan_from_window("))
        .expect("窗口计划入口")
        .1.split_once(concat!("pub(crate) fn ", "carry_unsettled_generation(")).expect("carry_unsettled_generation 紧随其后").0;
    assert!(body.contains(concat!("plan_totals_", "line(&sources.plan.report)")), "窗口计划那一行要用计划半");
    assert!(!body.contains(concat!(".totals_", "line()")), "生产的窗口计划不许再印 execute_plan 的执行账（恒为 0）");
}

#[test]
fn the_element_tier_is_the_widest_tier_any_of_its_attributes_needed() {
    use e3d_model::element_diff::MemberDelta;
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "ELBO".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    assert_eq!(change_metadata_tier(&diff(&["NAME", "DESC"])), Some(NoModelTier::MetadataOnly));
    assert_eq!(change_metadata_tier(&diff(&["SUPP"])), Some(NoModelTier::UnreadAttribute));
    assert_eq!(change_metadata_tier(&diff(&["NAME", "SUPP", "ACDATE"])), Some(NoModelTier::UnreadAttribute));
    assert!(change_metadata_tier(&diff(&["SUPP", "DIR"])).is_none());
    assert!(change_metadata_tier(&diff(&["SUPP", "DIAM"])).is_none());
    assert_eq!(change_metadata_tier(&diff(&["SUPP", "CACHID"])), Some(NoModelTier::UnreadAttribute));
    let mut members = diff(&["SUPP"]);
    members.members = Some(MemberDelta { added: vec![], removed: vec![], reordered: true, });
    assert!(change_metadata_tier(&members).is_none());
}

/// 交给 e3d-model（2026-10-24 起套一层只记 refno → 档的闭包给变化清单，判词仍是它、原样返回），
#[test]
fn the_metadata_gate_is_wired_through_plan_update_with_behind_its_switch() {
    let src = include_str!("../../window_root_plan.rs");
    let collect = src
        .split_once("pub fn collect(")
        .expect("WindowRootSources::collect").1.split_once("pub fn impact(").expect("impact follows collect").0;
    let gate = collect.split_once(concat!("model_skip_metadata_", "only_changes()")).expect("collect 必须问开关").1;
    let on = gate.find(concat!("plan_update_", "with(")).expect("开着走 plan_update_with");
    let predicate = gate
        .find(concat!("change_metadata_", "tier_with_uda(diff, uda_catalog)"))
        .expect("谓词必须是本文件的 change_metadata_tier_with_uda");
    let off = gate.find(concat!("plan_update(", "base, target, &window)")).expect("关着逐位走 plan_update");
    assert!(on < predicate && predicate < off, "开 → 谓词 → 关 的顺序");
    let wrapper = &gate[on..off];
    assert!(
        wrapper.contains("tiers.borrow_mut().insert(key, tier)")
            && wrapper.contains("\n                    tier\n"),
        "闭包只记 refno → 档，判词原样返回: {wrapper}"
    );
    assert!(
        !wrapper.contains("\"NAME\""),
        "不许在闭包里再写一份属性名单"
    );
    let predicate_body = src
        .split_once(concat!("pub(crate) fn ", "change_metadata_tier("))
        .expect("谓词定义").1.split_once("pub(crate) fn owner_chain_t(").expect("owner_chain_t follows predicate").0;
    let impact_src = include_str!("../../../model_domain/model_impact.rs");
    let shared_body = impact_src
        .split_once("pub(crate) fn element_diff_metadata_tier_with_uda(")
        .expect("element_diff_metadata_tier_with_uda definition")
        .1
        .split_once("\n}\n")
        .expect("element_diff_metadata_tier_with_uda closes")
        .0;
    assert!(shared_body.contains("metadata_only_tier_with_uda("), "属性名单与分档只有 model_impact 那一份");
    for structural in ["type_changed", "owner_changed", "members", "opaque"] {
        assert!(shared_body.contains(structural), "谓词必须排除 {structural}");
    }
    assert!(
        !predicate_body.contains("\"NAME\""),
        "不许在这里再写一份属性名单"
    );
    let boolean = predicate_body.split_once(concat!("pub(crate) fn ", "change_is_metadata_only(")).expect("布尔包装").1;
    assert!(
        boolean.contains(concat!("change_metadata_", "tier(diff).is_some()")),
        "change_is_metadata_only 必须是 change_metadata_tier 的包装"
    );
}

/// 探针读法（S4 E3D 造窗 db8000 609→610 的教训）：被属主消费的类相等且 `moved == 0` 报「属主不变量未变」，
/// 别的类照旧报「无判别力」；两种都不算有判别力（`is_powerless`）。
#[test]
fn consumed_by_owner_equal_reads_as_owner_invariants_unchanged() {
    for category in [
        "负体（属主 CSG 消费）",
        "非单元挂在消费成员的属主下",
        "剖面 / 路径数据",
        "几何集成员",
    ] {
        assert!(category_consumed_by_owner(category), "{category}");
    }
    for category in [
        "rigid（合格锚点）",
        "P23 摆放派生 noun",
        "桥架件（位姿是伪属性）",
        "规则 M 结构件之下",
        "路由容器之内",
    ] {
        assert!(!category_consumed_by_owner(category), "{category}");
    }
    let equal_without_records = ParityOutcome::Equal { elements: 1, moved: 0, tubes: 0, };
    let consumed = equal_without_records.summary(true);
    assert!(consumed.contains("属主不变量未变"), "{consumed}");
    assert!(!consumed.contains("无判别力"), "{consumed}");
    let plain = equal_without_records.summary(false);
    assert!(plain.contains("无判别力"), "{plain}");
    assert!(!plain.contains("属主不变量未变"), "{plain}");
    assert!(equal_without_records.is_powerless());
    let equal_with_records = ParityOutcome::Equal { elements: 3, moved: 2, tubes: 0, };
    assert_eq!(equal_with_records.summary(true), equal_with_records.summary(false));
    assert!(!equal_with_records.is_powerless());
}

