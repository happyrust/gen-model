//! 模型增量更新边界场景离线契约测试集（零 E3D / 零外部影子根依赖，CI 必绿）。
//!
//! 补齐 `docs/specs/incr-gen-audit-aux/increment-change-types.md` 与
//! `docs/specs/incr-gen-audit-aux/test-coverage.md` 中高风险漏算、误算或过度重建边界：
//! - CT-S4：删后同名重建按 refno 区分身份，不按名称混淆；
//! - CT-A1 vs CT-A2：元数据门（含 WNOEVT / GPREF / 戳）与 DCHC=0 生成器读取属性分流及混合属性升级；
//! - CT-S3：同窗新建→修改→删除折抵（Cancelled）与祖先删除向下吸收后代；
//! - CT-A3：刚体前移便宜路（POS/ORI）vs BFORI / 非刚体属性 / 点容器 / 排除条件 / 重放幂等闸；
//! - CT-W3 / CT-C4：仅戳会计会话 30% 比例护栏净扣、无几何入口门与非 DESI 批次队列隔离；
//! - CT-S6：成员增删与纯重排（primaryList 门控 + ChangeBucket 分配）；
//! - C2 / R2 / R17–R20：XGEOMETRY 进出边界、多根去重与带环反向引用级联；
//! - CT-S5：跨交付单元改挂双端归根与删除覆盖缺口审计。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use aios_core::pdms_types::{RefU64, RefU64Vec};
use aios_core::{NamedAttrValue, RefnoEnum};
use aios_database::data_interface::{
    batch_queue::{self, BatchIntent, BatchState, DataBatch, Enqueued},
    ele_data::EleData,
    ele_ops::{ChildrenDelta, EleOperationData, EleOperationDetail, ModifiedElement, classify_children_delta},
    generation_root::{
        GenerationRoot, GenerationRootKind, resolve_delivery_unit_types,
    },
    initialization_phase::DataPhase,
    manual_update::{
        NetChangeDetail, NetOp, OwnerNode, OwnershipSnapshot, build_unit_rollup,
        merge_net_change_details_with, propagate_deletes_to_descendants, under_xgeometry,
        xgeometry_gates,
    },
    model_impact::{
        AttributeEffect, ChangeBucket, NoModelTier, OperationImpact, attribute_is_cache_stamp,
        attribute_is_curated_metadata, attribute_is_group_member_pointer,
        attribute_is_metadata_only, attribute_no_event, classify_attribute_effect,
        classify_operation_effects, classify_operation_impact, gated_children_delta,
        generation_reads_attribute, is_loop_container_noun, metadata_only_tier,
        noun_is_no_geometry_model_entry, primary_list_hint, raw_dchc_code, user_change_buckets,
    },
    model_update_plan::ModelWorkAction,
    rigid_motion::{
        CandidateKind, RepublishGate, TransformAnchor, WindowCandidate, classify_transform_roots,
        nearest_anchor, pure_translation, republish_gate, republish_records, translate_bounds,
    },
    window_root_plan::{
        PersistedRoot, RemovedUnit, WindowImpact, delete_coverage_gap_warning, plan_window_roots,
        uncovered_removed_units,
    },
};
use aios_database::fast_model::model_memory_store::{
    ProjectedGeometry, ProjectedShape, packed_refno,
};
use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
use glam::{DMat4, DVec3};

fn ref_u64(n: u32) -> RefU64 {
    RefU64::from_two_nums(24384, n)
}

fn id(n: u32) -> RefnoEnum {
    RefnoEnum::from(ref_u64(n))
}

fn default_units() -> Vec<String> {
    resolve_delivery_unit_types(&[])
}

fn equi_root(n: u32, name: &str) -> GenerationRoot {
    GenerationRoot {
        root: id(n),
        noun: "EQUI".into(),
        name: name.into(),
        kind: GenerationRootKind::DeliveryUnit,
    }
}

fn persisted_root(n: u32, noun: &str) -> PersistedRoot {
    PersistedRoot {
        refno: id(n),
        noun: noun.into(),
    }
}

fn add_op(refno: u32, owner: u32, name: &str, sesno: u32) -> EleOperationData {
    let mut ele = EleData::default();
    ele.refno = ref_u64(refno);
    ele.owner = ref_u64(owner);
    ele.name = name.into();
    EleOperationData::new(ref_u64(refno), sesno, EleOperationDetail::Add(ele))
}

fn delete_op(refno: u32, sesno: u32) -> EleOperationData {
    EleOperationData::new(ref_u64(refno), sesno, EleOperationDetail::Deleted)
}

fn modify_attrs_op(
    refno: u32,
    noun: &str,
    attrs: &[(&str, NamedAttrValue, NamedAttrValue)],
    sesno: u32,
) -> EleOperationData {
    let mut modified_attrs = HashMap::new();
    for (name, old_val, new_val) in attrs {
        modified_attrs.insert((*name).to_string(), (old_val.clone(), new_val.clone()));
    }
    let modified = ModifiedElement {
        current_data: EleData::default(),
        added_attrs: HashMap::new(),
        deleted_attrs: HashMap::new(),
        modified_attrs,
        added_explicit_attrs: HashMap::new(),
        deleted_explicit_attrs: HashMap::new(),
        modified_explicit_attrs: HashMap::new(),
        added_uda_attrs: HashMap::new(),
        deleted_uda_attrs: HashMap::new(),
        modified_uda_attrs: HashMap::new(),
        noun: noun.to_string(),
        children_changed: None,
    };
    EleOperationData::new(ref_u64(refno), sesno, EleOperationDetail::Modified(modified))
}

fn modify_uda_op(refno: u32, noun: &str, uda_id: i32, sesno: u32) -> EleOperationData {
    let mut modified_uda_attrs = HashMap::new();
    modified_uda_attrs.insert(
        uda_id,
        (
            NamedAttrValue::StringType("v1".into()),
            NamedAttrValue::StringType("v2".into()),
        ),
    );
    let modified = ModifiedElement {
        current_data: EleData::default(),
        added_attrs: HashMap::new(),
        deleted_attrs: HashMap::new(),
        modified_attrs: HashMap::new(),
        added_explicit_attrs: HashMap::new(),
        deleted_explicit_attrs: HashMap::new(),
        modified_explicit_attrs: HashMap::new(),
        added_uda_attrs: HashMap::new(),
        deleted_uda_attrs: HashMap::new(),
        modified_uda_attrs,
        noun: noun.to_string(),
        children_changed: None,
    };
    EleOperationData::new(ref_u64(refno), sesno, EleOperationDetail::Modified(modified))
}

fn modify_children_op(
    refno: u32,
    noun: &str,
    old_children: &[u32],
    new_children: &[u32],
    sesno: u32,
) -> EleOperationData {
    let modified = ModifiedElement {
        current_data: EleData::default(),
        added_attrs: HashMap::new(),
        deleted_attrs: HashMap::new(),
        modified_attrs: HashMap::new(),
        added_explicit_attrs: HashMap::new(),
        deleted_explicit_attrs: HashMap::new(),
        modified_explicit_attrs: HashMap::new(),
        added_uda_attrs: HashMap::new(),
        deleted_uda_attrs: HashMap::new(),
        modified_uda_attrs: HashMap::new(),
        noun: noun.to_string(),
        children_changed: Some((
            RefU64Vec(old_children.iter().copied().map(ref_u64).collect()),
            RefU64Vec(new_children.iter().copied().map(ref_u64).collect()),
        )),
    };
    EleOperationData::new(ref_u64(refno), sesno, EleOperationDetail::Modified(modified))
}

fn owner_node(owner: Option<u32>, noun: &str, name: &str) -> OwnerNode {
    OwnerNode {
        owner: owner.map(id),
        noun: noun.into(),
        name: name.into(),
    }
}

fn clean_impact(touched: &[u32]) -> WindowImpact {
    WindowImpact {
        touched: touched.iter().copied().map(id).collect(),
        closure_complete: true,
        cascade_degraded: None,
        unresolved: 0,
        candidates: touched.len(),
        cache_stamp: 0,
        index_keys: 200,
    }
}

/// CT-S4（删后同名重建）：旧 refno 删除 + 新 refno 同名新建，必须按 refno 区分身份，
/// 不得按名称合并或互相抵消；交付单元汇总与窗口工作项同时保留旧根的 DeleteCleanup 与新根的 RegenRoot。
#[test]
fn ct_s4_delete_and_same_name_recreate_distinguishes_by_refno_not_name() {
    const ZONE: u32 = 1;
    const OLD_EQUI: u32 = 100;
    const OLD_BOX: u32 = 101;
    const NEW_EQUI: u32 = 200;
    const SIBLING_EQUI: u32 = 300;
    const SHARED_NAME: &str = "/PUMP-101";

    let mut range_eles: BTreeMap<u32, Vec<EleOperationData>> = BTreeMap::new();
    range_eles.insert(10, vec![delete_op(OLD_EQUI, 10)]);
    range_eles.insert(11, vec![add_op(NEW_EQUI, ZONE, SHARED_NAME, 11)]);

    let details = merge_net_change_details_with(&range_eles, true);
    assert_eq!(
        details.len(),
        2,
        "delete + same-name recreate must keep two distinct refnos: {details:?}"
    );
    let by_ref: HashMap<RefnoEnum, NetChangeDetail> =
        details.iter().copied().map(|d| (d.refno, d)).collect();
    assert_eq!(
        by_ref[&id(OLD_EQUI)].net,
        NetOp::Deleted,
        "old refno must remain Deleted: {by_ref:?}"
    );
    assert!(by_ref[&id(OLD_EQUI)].model_affecting);
    assert_eq!(
        by_ref[&id(NEW_EQUI)].net,
        NetOp::Added,
        "new refno must remain Added: {by_ref:?}"
    );
    assert!(by_ref[&id(NEW_EQUI)].model_affecting);

    // 属主图：两台设备同名但 refno 不同。
    let mut snap = OwnershipSnapshot::default();
    snap.base.insert(id(ZONE), owner_node(None, "ZONE", "/Z1"));
    snap.base
        .insert(id(OLD_EQUI), owner_node(Some(ZONE), "EQUI", SHARED_NAME));
    snap.base
        .insert(id(SIBLING_EQUI), owner_node(Some(ZONE), "EQUI", "/PUMP-102"));
    snap.overlay
        .insert(id(NEW_EQUI), owner_node(Some(ZONE), "EQUI", SHARED_NAME));
    snap.deleted_post.insert(id(OLD_EQUI));

    let (units, no_gen, _warnings) = build_unit_rollup(&snap, &details, &default_units());
    assert_eq!(no_gen, 0, "both equipment units must resolve: {units:?}");
    assert_eq!(
        units.len(),
        2,
        "rollup must emit separate summaries for deleted old refno and added new refno: {units:?}"
    );
    let old_summary = units
        .iter()
        .find(|u| u.root_refno == "24384/100")
        .unwrap_or_else(|| panic!("missing old EQUI summary: {units:?}"));
    let new_summary = units
        .iter()
        .find(|u| u.root_refno == "24384/200")
        .unwrap_or_else(|| panic!("missing new EQUI summary: {units:?}"));
    assert_eq!(old_summary.name, SHARED_NAME);
    assert_eq!(old_summary.deleted, 1);
    assert!(old_summary.will_generate);
    assert_eq!(new_summary.name, SHARED_NAME);
    assert_eq!(new_summary.added, 1);
    assert!(new_summary.will_generate);

    // 窗口根规划：S 端有 OLD_EQUI + SIBLING，T 端有 NEW_EQUI + SIBLING。
    let roots_s = vec![
        persisted_root(OLD_EQUI, "EQUI"),
        persisted_root(SIBLING_EQUI, "EQUI"),
    ];
    let roots_t = vec![
        equi_root(NEW_EQUI, SHARED_NAME),
        equi_root(SIBLING_EQUI, "/PUMP-102"),
    ];
    let plan = plan_window_roots(&roots_t, &roots_s, &clean_impact(&[OLD_EQUI, NEW_EQUI]));
    assert_eq!(plan.delete, vec![persisted_root(OLD_EQUI, "EQUI")]);
    assert_eq!(plan.regen, vec![equi_root(NEW_EQUI, SHARED_NAME)]);
    assert_eq!(plan.advance, vec![id(SIBLING_EQUI)]);

    let work = plan.work_items(8000, "DESI", 11);
    assert_eq!(work.len(), 2, "must schedule both regen and cleanup: {work:?}");
    assert!(
        work.iter()
            .any(|w| w.action == ModelWorkAction::RegenRoot && w.target_refno == "24384/200"),
        "new refno must get RegenRoot: {work:?}"
    );
    assert!(
        work.iter()
            .any(|w| w.action == ModelWorkAction::DeleteCleanup && w.target_refno == "24384/100"),
        "old refno must get DeleteCleanup: {work:?}"
    );

    // 旧设备下的旧 BOX 必须被旧根的 DeleteCleanup 盖住，不会报孤儿缺口。
    let removed = vec![RemovedUnit {
        refno: id(OLD_BOX),
        noun: "BOX".into(),
        ancestors_s: vec![id(OLD_EQUI), id(ZONE)],
    }];
    let gap = uncovered_removed_units(&removed, &plan.delete, &plan.regen);
    assert!(
        gap.is_empty(),
        "old box under deleted old EQUI must be covered by DeleteCleanup: {gap:?}"
    );
}

/// CT-A1 vs CT-A2（元数据门与 DCHC=0 生成器读取属性分流）：
/// - 纯元数据（NAME/DESC/PURP/FUNC/LCHKDA）、WNOEVT 事件门属性、分组成员指针 GPREF 与戳（CACHID/SPAMAP）放行；
/// - DCHC=0 但生成器实际读取的属性（DIR/FILL/GTYP/COMPRE/PKEY/UKEY/VXREF）必须阻断放行并触发 Regen；
/// - 混合属性（元数据 + 读属性 或 元数据 + UDA）整体升级为 Regen；
/// - 关闭 metadata_gate 开关后，纯元数据也必须回退为 model_affecting = true。
#[test]
fn ct_a1_and_ct_a2_metadata_gate_blocks_dchc0_generator_read_attrs_and_mixed_changes() {
    let s_old = NamedAttrValue::StringType("old".into());
    let s_new = NamedAttrValue::StringType("new".into());

    // 1. CT-A1 老名单元数据：DCHC=0 且生成器不读 → MetadataOnly + Skip。
    for attr in ["NAME", "DESC", "PURP", "FUNC", "LCHKDA"] {
        assert_eq!(raw_dchc_code(attr), Some(0), "{attr} DCHC must be 0");
        assert!(!generation_reads_attribute(attr), "{attr} must not be read");
        assert!(attribute_is_curated_metadata(attr), "{attr} must be curated");
        assert!(attribute_is_metadata_only(attr), "{attr} must pass gate");
        assert_eq!(
            metadata_only_tier([attr]),
            Some(NoModelTier::MetadataOnly),
            "{attr} tier mismatch"
        );
        let op = modify_attrs_op(10, "EQUI", &[(attr, s_old.clone(), s_new.clone())], 20);
        assert_eq!(
            classify_operation_impact(&op),
            OperationImpact::Skip,
            "{attr} alone must skip model work"
        );
    }

    // 2. WNOEVT 事件门（DCHC 之前短路）与 GPREF 分组指针与缓存戳。
    for wnoevt in ["DPOSCA", "EVITCA", "EXTEMP", "TEMPLI"] {
        assert!(attribute_no_event(wnoevt), "{wnoevt} must have WNOEVT");
        assert!(attribute_is_metadata_only(wnoevt), "{wnoevt} must short-circuit");
        let op = modify_attrs_op(10, "BOX", &[(wnoevt, s_old.clone(), s_new.clone())], 20);
        assert_eq!(classify_operation_impact(&op), OperationImpact::Skip);
    }
    assert!(attribute_is_group_member_pointer("GPREF"));
    assert!(attribute_is_metadata_only("GPREF"));
    assert_eq!(
        classify_operation_impact(&modify_attrs_op(
            10,
            "GPITEM",
            &[("GPREF", NamedAttrValue::RefU64Type(ref_u64(1)), NamedAttrValue::RefU64Type(ref_u64(2)))],
            20
        )),
        OperationImpact::Skip
    );
    for stamp in ["CACHID", "SPAMAP"] {
        assert!(attribute_is_cache_stamp(stamp), "{stamp} must be cache stamp");
        assert!(attribute_is_metadata_only(stamp), "{stamp} must pass gate");
    }
    assert_eq!(
        metadata_only_tier(["CACHID", "SPAMAP"]),
        Some(NoModelTier::CacheStamp),
        "stamp-only changes must classify as CacheStamp"
    );
    assert_eq!(
        metadata_only_tier(["NAME", "CACHID"]),
        Some(NoModelTier::MetadataOnly),
        "stamp alongside curated metadata must preserve MetadataOnly tier"
    );

    // 3. CT-A2：字典 DCHC=0，但生成器读取集合包含它们 → 不可放行，必须触发 Regen。
    for attr in ["DIR", "FILL", "GTYP", "COMPRE", "PKEY", "UKEY", "VXREF"] {
        assert_eq!(
            raw_dchc_code(attr),
            Some(0),
            "CT-A2 precondition failed: {attr} expected DCHC=0"
        );
        assert!(
            generation_reads_attribute(attr),
            "CT-A2 precondition failed: {attr} must be in generation_read_set"
        );
        assert!(
            !attribute_is_metadata_only(attr),
            "{attr} is read by generator and must NOT pass metadata gate"
        );
        assert_eq!(
            metadata_only_tier([attr]),
            None,
            "{attr} must not receive any NoModelTier"
        );
        let op = modify_attrs_op(11, "ANCI", &[(attr, s_old.clone(), s_new.clone())], 21);
        assert_eq!(
            classify_operation_impact(&op),
            OperationImpact::Regen,
            "CT-A2 {attr} must trigger Regen"
        );
    }

    // 4. 混合属性（纯元数据 + CT-A2 读属性，或纯元数据 + UDA）→ 整体升级为 Regen。
    assert_eq!(metadata_only_tier(["NAME", "DESC", "COMPRE"]), None);
    let mixed = modify_attrs_op(
        12,
        "ANCI",
        &[
            ("NAME", s_old.clone(), s_new.clone()),
            ("CACHID", s_old.clone(), s_new.clone()),
            ("COMPRE", s_old.clone(), s_new.clone()),
        ],
        22,
    );
    assert_eq!(
        classify_operation_impact(&mixed),
        OperationImpact::Regen,
        "metadata mixed with generator-read COMPRE must upgrade to Regen"
    );
    let uda_op = modify_uda_op(13, "BOX", 99_001, 22);
    assert_eq!(
        classify_operation_impact(&uda_op),
        OperationImpact::Regen,
        "UDA modification must conservatively trigger Regen"
    );

    // 5. 元数据门开关对比：开着放行 NAME，关着时 NAME 也算 model_affecting；COMPRE 无论开关都 model_affecting。
    let mut range = BTreeMap::new();
    range.insert(
        23,
        vec![
            modify_attrs_op(14, "EQUI", &[("NAME", s_old.clone(), s_new.clone())], 23),
            modify_attrs_op(15, "ANCI", &[("COMPRE", s_old, s_new)], 23),
        ],
    );
    let gate_on = merge_net_change_details_with(&range, true);
    let gate_off = merge_net_change_details_with(&range, false);
    assert!(
        !gate_on.iter().find(|d| d.refno == id(14)).unwrap().model_affecting,
        "NAME with gate on must not affect model: {gate_on:?}"
    );
    assert!(
        gate_on.iter().find(|d| d.refno == id(15)).unwrap().model_affecting,
        "COMPRE with gate on must still affect model: {gate_on:?}"
    );
    assert!(
        gate_off.iter().find(|d| d.refno == id(14)).unwrap().model_affecting,
        "NAME with gate off must affect model: {gate_off:?}"
    );
}

/// CT-S3（同窗新建→修改→删除折抵）：同一窗口内创建并修改后又删除的构件必须折叠为
/// `NetOp::Cancelled` 且 `model_affecting = false`，不在交付单元汇总里产生幽灵重生成或清理。
#[test]
fn ct_s3_same_window_create_modify_delete_cancels_without_ghost_work() {
    const ZONE: u32 = 1;
    const EQUI: u32 = 500;
    const EPHEMERAL_BOX: u32 = 501;

    let mut range = BTreeMap::new();
    range.insert(10, vec![add_op(EPHEMERAL_BOX, EQUI, "/TEMP-BOX", 10)]);
    range.insert(
        11,
        vec![modify_attrs_op(
            EPHEMERAL_BOX,
            "BOX",
            &[(
                "XLEN",
                NamedAttrValue::F32Type(100.0),
                NamedAttrValue::F32Type(500.0),
            )],
            11,
        )],
    );
    range.insert(12, vec![delete_op(EPHEMERAL_BOX, 12)]);

    let details = merge_net_change_details_with(&range, true);
    assert_eq!(details.len(), 1, "single refno expected: {details:?}");
    assert_eq!(details[0].refno, id(EPHEMERAL_BOX));
    assert_eq!(
        details[0].net,
        NetOp::Cancelled,
        "Add -> Modify -> Delete in same window must fold to Cancelled: {details:?}"
    );
    assert!(
        !details[0].model_affecting,
        "Cancelled element must never be model_affecting: {details:?}"
    );

    let mut snap = OwnershipSnapshot::default();
    snap.base.insert(id(ZONE), owner_node(None, "ZONE", "/Z"));
    snap.base
        .insert(id(EQUI), owner_node(Some(ZONE), "EQUI", "/EQ-1"));
    snap.deleted_post.insert(id(EPHEMERAL_BOX));

    let (units, no_gen, warnings) = build_unit_rollup(&snap, &details, &default_units());
    assert!(
        units.is_empty(),
        "Cancelled child must not schedule ghost unit regen: {units:?}"
    );
    assert_eq!(no_gen, 0, "Cancelled element must not count as no_generation");
    assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
}

/// CT-S3（祖先删除吸收后代）：父设备在晚会话被删时，
/// - 原已存在且在本窗早会话被改过的子件 → 转为 `Deleted`（需清理持久行）；
/// - 同窗早会话新建的子件 → 转为 `Cancelled`（从未落库，不产生幽灵清理）；
/// - 兄弟设备的子件不受影响；窗口规划层只产出一项父级 `DeleteCleanup`。
#[test]
fn ct_s3_ancestor_deletion_propagates_to_modified_and_cancels_newly_added_descendants() {
    const ZONE: u32 = 1;
    const EQUI_DEL: u32 = 600;
    const SUBE_DEL: u32 = 601;
    const EXISTING_BOX: u32 = 602;
    const NEW_CYLI: u32 = 603;
    const EQUI_KEEP: u32 = 700;
    const BOX_KEEP: u32 = 701;

    let mut range = BTreeMap::new();
    range.insert(
        10,
        vec![
            modify_attrs_op(
                EXISTING_BOX,
                "BOX",
                &[(
                    "XLEN",
                    NamedAttrValue::F32Type(100.0),
                    NamedAttrValue::F32Type(250.0),
                )],
                10,
            ),
            add_op(NEW_CYLI, SUBE_DEL, "/NEW-CYLI", 10),
            modify_attrs_op(
                BOX_KEEP,
                "BOX",
                &[(
                    "YLEN",
                    NamedAttrValue::F32Type(100.0),
                    NamedAttrValue::F32Type(300.0),
                )],
                10,
            ),
        ],
    );
    range.insert(11, vec![delete_op(EQUI_DEL, 11)]);

    let mut details = merge_net_change_details_with(&range, true);
    let owners: HashMap<RefnoEnum, RefnoEnum> = HashMap::from([
        (id(EQUI_DEL), id(ZONE)),
        (id(SUBE_DEL), id(EQUI_DEL)),
        (id(EXISTING_BOX), id(SUBE_DEL)),
        (id(NEW_CYLI), id(SUBE_DEL)),
        (id(EQUI_KEEP), id(ZONE)),
        (id(BOX_KEEP), id(EQUI_KEEP)),
    ]);

    let propagated = propagate_deletes_to_descendants(&mut details, |r| owners.get(&r).copied());
    assert_eq!(
        propagated, 2,
        "exactly EXISTING_BOX and NEW_CYLI must be rewritten by ancestor delete: {details:?}"
    );

    let by_ref: HashMap<RefnoEnum, NetChangeDetail> =
        details.iter().copied().map(|d| (d.refno, d)).collect();
    assert_eq!(by_ref[&id(EQUI_DEL)].net, NetOp::Deleted);
    assert_eq!(
        by_ref[&id(EXISTING_BOX)].net,
        NetOp::Deleted,
        "pre-existing modified grandchild under deleted EQUI must become Deleted"
    );
    assert!(by_ref[&id(EXISTING_BOX)].model_affecting);
    assert_eq!(
        by_ref[&id(NEW_CYLI)].net,
        NetOp::Cancelled,
        "newly added grandchild under deleted EQUI must become Cancelled"
    );
    assert!(
        !by_ref[&id(NEW_CYLI)].model_affecting,
        "cancelled grandchild must not remain model_affecting"
    );
    assert_eq!(
        by_ref[&id(BOX_KEEP)].net,
        NetOp::Modified,
        "sibling equipment child must remain Modified"
    );

    // 窗口根规划：被删父根合并为一条 DeleteCleanup，存活兄弟根为 RegenRoot。
    let plan = plan_window_roots(
        &[equi_root(EQUI_KEEP, "/EQ-KEEP")],
        &[
            persisted_root(EQUI_DEL, "EQUI"),
            persisted_root(EQUI_KEEP, "EQUI"),
        ],
        &clean_impact(&[EQUI_DEL, EQUI_KEEP]),
    );
    assert_eq!(plan.delete, vec![persisted_root(EQUI_DEL, "EQUI")]);
    assert_eq!(plan.regen, vec![equi_root(EQUI_KEEP, "/EQ-KEEP")]);
    let work = plan.work_items(8000, "DESI", 11);
    assert_eq!(work.len(), 2, "one RegenRoot + one DeleteCleanup: {work:?}");
    let removed = vec![RemovedUnit {
        refno: id(EXISTING_BOX),
        noun: "BOX".into(),
        ancestors_s: vec![id(SUBE_DEL), id(EQUI_DEL), id(ZONE)],
    }];
    assert!(
        uncovered_removed_units(&removed, &plan.delete, &plan.regen).is_empty(),
        "grandchild BOX must be covered by EQUI_DEL DeleteCleanup"
    );
}

/// CT-A3（操作级刚体便宜路 vs 强制重生成边界）：
/// - 纯 POS / ORI（以及夹带元数据/戳）在普通设计构件上落 `TransformOnly`；
/// - `BFORI` 虽然字典 DCHC=3，但刻意不进刚体便宜路，必须归入 `DirectGeometry` 并落 `Regen`；
/// - POS 混入 `DESP` / `SPRE` / `XLEN` 时整体退回 `Regen`；
/// - 点/环/标架容器（`PAVE` / `VERT` / `PLOO` / `POINTR` / `JLDATU`）改 `POS` 必须退回 `Regen`。
#[test]
fn ct_a3_operation_impact_separates_pos_ori_from_bfori_geometry_attrs_and_point_containers() {
    let pos_old = NamedAttrValue::F32VecType(vec![0.0, 0.0, 0.0]);
    let pos_new = NamedAttrValue::F32VecType(vec![500.0, 0.0, 0.0]);
    let s_old = NamedAttrValue::StringType("a".into());
    let s_new = NamedAttrValue::StringType("b".into());

    // 1. 纯 POS / ORI / POS+ORI+NAME+CACHID → TransformOnly。
    for attrs in [
        vec![("POS", pos_old.clone(), pos_new.clone())],
        vec![("ORI", pos_old.clone(), pos_new.clone())],
        vec![
            ("POS", pos_old.clone(), pos_new.clone()),
            ("ORI", pos_old.clone(), pos_new.clone()),
            ("NAME", s_old.clone(), s_new.clone()),
            ("CACHID", s_old.clone(), s_new.clone()),
        ],
    ] {
        let op = modify_attrs_op(20, "EQUI", &attrs, 30);
        assert_eq!(
            classify_operation_impact(&op),
            OperationImpact::TransformOnly,
            "pure placement attrs {attrs:?} on EQUI must classify as TransformOnly"
        );
    }

    // 2. BFORI：DCHC=3 但不进便宜路 → 保持未登记（Unknown）并保守回退 Regen。
    assert_eq!(raw_dchc_code("BFORI"), Some(3));
    let bfori_effect = classify_attribute_effect("BFORI");
    assert_ne!(
        bfori_effect,
        AttributeEffect::TransformOnly,
        "BFORI must stay out of TransformOnly, got {bfori_effect:?}"
    );
    assert_eq!(
        bfori_effect,
        AttributeEffect::Unknown,
        "BFORI is deliberately unregistered in effect tables so it degrades conservatively to Regen"
    );
    let bfori_op = modify_attrs_op(21, "BOX", &[("BFORI", pos_old.clone(), pos_new.clone())], 30);
    assert_eq!(
        classify_operation_impact(&bfori_op),
        OperationImpact::Regen,
        "BFORI must fall back to Regen"
    );

    // 3. POS 夹带非刚体属性（DESP / SPRE / XLEN）→ Regen。
    for extra in ["DESP", "SPRE", "XLEN"] {
        let op = modify_attrs_op(
            22,
            "ELBO",
            &[
                ("POS", pos_old.clone(), pos_new.clone()),
                (extra, s_old.clone(), s_new.clone()),
            ],
            30,
        );
        assert_eq!(
            classify_operation_impact(&op),
            OperationImpact::Regen,
            "POS combined with {extra} must fall back to Regen"
        );
    }

    // 4. 点/环/标架容器改 POS：局部坐标是属主网格输入，绝不走 TransformOnly。
    for noun in ["PAVE", "VERT", "PLOO", "POINTR", "JLDATU"] {
        assert!(
            is_loop_container_noun(noun),
            "{noun} must be recognized as loop/point container"
        );
        let op = modify_attrs_op(23, noun, &[("POS", pos_old.clone(), pos_new.clone())], 30);
        assert_eq!(
            classify_operation_impact(&op),
            OperationImpact::Regen,
            "POS on point/loop container {noun} must trigger Regen, not TransformOnly"
        );
    }
}

/// CT-A3（根级刚体分桶排除边界 + 幂等重放闸 + 最近锚点平移前移）：
/// - 安定根仅有刚体锚点 + NoModel 元数据候选 → 进入 `transform`；
/// - 排除类型（rigid=Err）、夹带非锚点改动（Other）、级联扩展根（expanded）、未安定根、退化窗 → 全部拒绝退回 regen；
/// - `republish_gate` 与 `republish_records` 守住「已在 target 不双重搬移」「嵌套锚点只乘最近 Δ」。
#[test]
fn ct_a3_rigid_motion_classifier_and_republish_gate_enforce_all_exclusions_and_idempotency() {
    const ZONE: u32 = 1;
    const ROOT_OK: u32 = 10;
    const ROOT_NON_RIGID: u32 = 20;
    const ROOT_MIXED_OTHER: u32 = 30;
    const ROOT_CASCADE: u32 = 40;
    const ROOT_UNSETTLED: u32 = 50;
    const CHILD_META: u32 = 11;
    const CHILD_BOX_MIXED: u32 = 31;

    let roots_t = vec![
        equi_root(ROOT_OK, "/EQ-OK"),
        equi_root(ROOT_NON_RIGID, "/EQ-P23"),
        equi_root(ROOT_MIXED_OTHER, "/EQ-MIX"),
        equi_root(ROOT_CASCADE, "/EQ-CASC"),
        equi_root(ROOT_UNSETTLED, "/EQ-NEW"),
    ];
    let root_ancestors_t: BTreeMap<RefnoEnum, Vec<RefnoEnum>> = roots_t
        .iter()
        .map(|r| (r.root, vec![id(ZONE)]))
        .collect();
    // ROOT_UNSETTLED 不在 settled 中。
    let settled: BTreeSet<RefnoEnum> = [ROOT_OK, ROOT_NON_RIGID, ROOT_MIXED_OTHER, ROOT_CASCADE]
        .into_iter()
        .map(id)
        .collect();
    let touched: BTreeSet<RefnoEnum> = roots_t.iter().map(|r| r.root).collect();
    let expanded: BTreeSet<RefnoEnum> = [id(ROOT_CASCADE)].into_iter().collect();

    let shift = DMat4::from_translation(DVec3::new(400.0, -50.0, 25.0));
    let candidates = vec![
        // ROOT_OK: 刚体锚点 + NoModel 子件（不挡路）
        WindowCandidate {
            refno: id(ROOT_OK),
            kind: CandidateKind::Anchor {
                delta: shift,
                rigid: Ok(()),
            },
            chain_t: vec![id(ZONE)],
            chain_s: Vec::new(),
        },
        WindowCandidate {
            refno: id(CHILD_META),
            kind: CandidateKind::NoModel("NAME only".into()),
            chain_t: vec![id(ROOT_OK), id(ZONE)],
            chain_s: Vec::new(),
        },
        // ROOT_NON_RIGID: 锚点本身被排除（例如 P23 / 桥架 / 路由容器）
        WindowCandidate {
            refno: id(ROOT_NON_RIGID),
            kind: CandidateKind::Anchor {
                delta: shift,
                rigid: Err("P23 placement-derived noun".into()),
            },
            chain_t: vec![id(ZONE)],
            chain_s: Vec::new(),
        },
        // ROOT_MIXED_OTHER: 根有刚体锚点，但子件改了 DESP（Other）
        WindowCandidate {
            refno: id(ROOT_MIXED_OTHER),
            kind: CandidateKind::Anchor {
                delta: shift,
                rigid: Ok(()),
            },
            chain_t: vec![id(ZONE)],
            chain_s: Vec::new(),
        },
        WindowCandidate {
            refno: id(CHILD_BOX_MIXED),
            kind: CandidateKind::Other("DESP modified".into()),
            chain_t: vec![id(ROOT_MIXED_OTHER), id(ZONE)],
            chain_s: Vec::new(),
        },
        // ROOT_CASCADE & ROOT_UNSETTLED: 都有合法刚体锚点，但受规则 5 / 规则 1 拦截
        WindowCandidate {
            refno: id(ROOT_CASCADE),
            kind: CandidateKind::Anchor {
                delta: shift,
                rigid: Ok(()),
            },
            chain_t: vec![id(ZONE)],
            chain_s: Vec::new(),
        },
        WindowCandidate {
            refno: id(ROOT_UNSETTLED),
            kind: CandidateKind::Anchor {
                delta: shift,
                rigid: Ok(()),
            },
            chain_t: vec![id(ZONE)],
            chain_s: Vec::new(),
        },
    ];

    // 开关关着：transform 与 rejected 都为空。
    let disabled = classify_transform_roots(
        &roots_t,
        &root_ancestors_t,
        &settled,
        &touched,
        &expanded,
        None,
        &candidates,
        false,
    );
    assert!(disabled.transform.is_empty());
    assert!(disabled.rejected.is_empty());

    // 正常窗：仅 ROOT_OK 通过，其余四个全部拒绝并带原因。
    let result = classify_transform_roots(
        &roots_t,
        &root_ancestors_t,
        &settled,
        &touched,
        &expanded,
        None,
        &candidates,
        true,
    );
    assert_eq!(
        result.transform.keys().copied().collect::<Vec<_>>(),
        vec![id(ROOT_OK)],
        "only settled rigid root with NoModel-only companion should pass: {result:?}"
    );
    assert_eq!(result.rejected.len(), 4, "four roots must be rejected: {result:?}");
    let rejected_map: HashMap<RefnoEnum, String> = result.rejected.into_iter().collect();
    assert!(rejected_map[&id(ROOT_NON_RIGID)].contains("P23"));
    assert!(rejected_map[&id(ROOT_MIXED_OTHER)].contains("DESP"));
    assert!(rejected_map[&id(ROOT_CASCADE)].contains("cascade"));
    assert!(rejected_map[&id(ROOT_UNSETTLED)].contains("settled"));

    // 退化窗：连 ROOT_OK 也一并拒绝。
    let degraded = classify_transform_roots(
        &roots_t,
        &root_ancestors_t,
        &settled,
        &touched,
        &expanded,
        Some("too many candidates"),
        &candidates,
        true,
    );
    assert!(degraded.transform.is_empty());
    assert_eq!(degraded.rejected.len(), 5);

    // 重放幂等闸：回执 <= 基线允许前移（含早于基线的记账停驻态），等于目标跳过，夹在中间回退 regen。
    assert_eq!(republish_gate(702, 703, 704), RepublishGate::Proceed);
    assert_eq!(republish_gate(703, 703, 704), RepublishGate::Proceed);
    assert_eq!(
        republish_gate(704, 703, 704),
        RepublishGate::SkipAlreadyAtTarget
    );
    assert_eq!(
        republish_gate(704, 703, 705),
        RepublishGate::FallbackBaselineMismatch
    );
    assert_eq!(
        republish_gate(702, 0, 704),
        RepublishGate::FallbackBaselineMismatch,
        "legacy planned_base_sesno=0 must always fall back"
    );

    // 记录前移：纯平移精算 AABB、嵌套锚点只乘最近锚点、已在 target_sesno 的记录零双重搬移。
    let inner_delta = DMat4::from_translation(DVec3::new(100.0, 0.0, 0.0));
    let outer_delta = DMat4::from_translation(DVec3::new(900.0, 0.0, 0.0));
    assert_eq!(pure_translation(&inner_delta), Some(DVec3::new(100.0, 0.0, 0.0)));
    let anchors = vec![
        TransformAnchor {
            refno: id(ZONE),
            delta: outer_delta,
        },
        TransformAnchor {
            refno: id(ROOT_OK),
            delta: inner_delta,
        },
    ];
    let make_rec = |rid: &str, sesno: u32, ancs: &[u32]| ProjectedGeometry {
        record_id: rid.into(),
        geometry_id: GeometryId::Element {
            refno: RefNo::new(24384, ancs[0]).to_string(),
        },
        source_refno: RefNo::new(24384, ancs[0]),
        dbnum: 8000,
        source_sesno: sesno,
        noun: "BOX".into(),
        mesh_id: format!("m_{rid}"),
        world_transform: DMat4::IDENTITY,
        world_bounds: [[10.0, 20.0, 30.0], [110.0, 120.0, 130.0]],
        ancestors: ancs
            .iter()
            .map(|n| packed_refno(RefNo::new(24384, *n)))
            .collect(),
        shape: ProjectedShape::Baked,
        tube: None,
    };
    let rec_move = make_rec("r_move", 702, &[CHILD_META, ROOT_OK, ZONE]);
    let rec_already_at_target = make_rec("r_done", 704, &[CHILD_META, ROOT_OK, ZONE]);
    assert_eq!(
        nearest_anchor(&rec_move, &anchors).map(|a| a.refno),
        Some(id(ROOT_OK)),
        "nearest_anchor must pick inner ROOT_OK rather than outer ZONE"
    );

    let moved = republish_records(
        vec![rec_move, rec_already_at_target],
        &anchors,
        703,
        704,
        |_rec, _world| panic!("pure translation must not invoke mesh bounds callback"),
    )
    .expect("republish pure translation");
    assert_eq!(moved[0].source_sesno, 704);
    assert_eq!(moved[0].world_transform, inner_delta);
    assert_eq!(
        moved[0].world_bounds,
        translate_bounds([[10.0, 20.0, 30.0], [110.0, 120.0, 130.0]], DVec3::new(100.0, 0.0, 0.0))
    );
    // 已在 target 的记录不得二次平移。
    assert_eq!(moved[1].source_sesno, 704);
    assert_eq!(moved[1].world_transform, DMat4::IDENTITY);
    assert_eq!(moved[1].world_bounds, [[10.0, 20.0, 30.0], [110.0, 120.0, 130.0]]);
}

/// CT-W3（仅戳记账会话与 30% 候选比例护栏净扣）：
/// - `CACHID`/`SPAMAP` 整库扫写导致 `candidates` 超过 30%，但净扣 `cache_stamp` 后不超阈，
///   不得退化整库重算，所有未触持久根走 `advance`；
/// - 净候选确实超 30%、`unresolved > 0` 或 `cascade_degraded.is_some()` 时必须退化，
///   持久根全部转 `regen`、未发布根留在 `lazy`；空库（0/0）不误报退化。
#[test]
fn ct_w3_stamp_only_accounting_sweep_is_deducted_from_candidate_ratio_guardrail() {
    let roots_t = vec![
        equi_root(10, "/EQ-A"),
        equi_root(20, "/EQ-B"),
        equi_root(30, "/EQ-UNPUBLISHED"),
    ];
    let roots_s = vec![persisted_root(10, "EQUI"), persisted_root(20, "EQUI")];

    // 1. 450/1000 = 45% > 30%，但其中 440 个是 CACHID/SPAMAP 戳 → 净候选 10（1%）不退化。
    let stamp_sweep = WindowImpact {
        touched: BTreeSet::new(),
        closure_complete: true,
        cascade_degraded: None,
        unresolved: 0,
        candidates: 450,
        cache_stamp: 440,
        index_keys: 1000,
    };
    assert_eq!(stamp_sweep.net_candidates(), 10);
    assert_eq!(
        stamp_sweep.degraded_reason(),
        None,
        "stamp-only sweep must be deducted before checking 30% guardrail"
    );
    let plan = plan_window_roots(&roots_t, &roots_s, &stamp_sweep);
    assert!(plan.regen.is_empty());
    assert_eq!(plan.advance, vec![id(10), id(20)]);
    assert_eq!(plan.lazy, vec![equi_root(30, "/EQ-UNPUBLISHED")]);
    assert!(plan.work_items(8000, "DESI", 50).is_empty());

    // 2. 净候选 350/1000 = 35% > 30% → 退化，持久根转 regen，未发布根留 lazy。
    let true_burst = WindowImpact {
        candidates: 450,
        cache_stamp: 100,
        ..stamp_sweep.clone()
    };
    assert_eq!(true_burst.net_candidates(), 350);
    let reason = true_burst
        .degraded_reason()
        .expect("35% net candidates must degrade");
    assert!(reason.contains("too many candidates"), "reason={reason}");
    assert!(reason.contains("stamp-only"), "reason={reason}");
    let degraded_plan = plan_window_roots(&roots_t, &roots_s, &true_burst);
    assert_eq!(
        degraded_plan.regen,
        vec![equi_root(10, "/EQ-A"), equi_root(20, "/EQ-B")]
    );
    assert!(degraded_plan.advance.is_empty());
    assert_eq!(degraded_plan.lazy, vec![equi_root(30, "/EQ-UNPUBLISHED")]);
    let model_plan = degraded_plan.into_model_update_plan(8000, "DESI", 51, roots_s.len(), vec![]);
    assert!(model_plan.window_planned);
    assert!(model_plan.credential_advance.is_empty());
    assert!(model_plan.credential_advance_degraded.is_some());
    assert_eq!(model_plan.lazy_roots, Some(1));
    assert_eq!(model_plan.base_roots, Some(2));
    assert!(
        model_plan
            .warnings
            .iter()
            .any(|w| w.contains("credential_advance_degraded")),
        "degraded reason must surface in warnings: {:?}",
        model_plan.warnings
    );

    // 3. 空库（0 键 0 候选）不退化；unresolved > 0 与 cascade_degraded 必须退化。
    let empty_db = WindowImpact {
        closure_complete: true,
        ..Default::default()
    };
    assert_eq!(empty_db.degraded_reason(), None);

    let unresolved_impact = WindowImpact {
        closure_complete: true,
        unresolved: 1,
        index_keys: 100,
        ..Default::default()
    };
    assert!(
        unresolved_impact
            .degraded_reason()
            .is_some_and(|r| r.contains("unresolved=1"))
    );

    let cascade_err = WindowImpact {
        closure_complete: true,
        cascade_degraded: Some("reverse lookup budget exceeded".into()),
        index_keys: 100,
        ..Default::default()
    };
    assert!(
        cascade_err
            .degraded_reason()
            .is_some_and(|r| r.contains("design-reference cascade"))
    );
}

/// CT-C4（非 DESI 库阶段路由、无几何模型入口门与批次队列跨库隔离）：
/// - `DataPhase::of_db_type` 将 `SYST/DICT/COMM/MISC/GLB` 归 Meta、`CATA` 归 Catalogue、其余归 Design；
/// - `noun_is_no_geometry_model_entry` 精确过滤分组显示域 noun（`GPWL/GPSET/GPITEM`），不误伤几何/粗层级/未知 noun；
/// - `batch_queue::enqueue` 对非 DESI 与 DESI 库各自隔离排队，`Reinitialize` 只吞并本库排队项、绝不波及它库。
#[test]
fn ct_c4_non_desi_phase_routing_no_geometry_entry_gate_and_reinit_dbnum_isolation() {
    for meta in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB", "syst"] {
        assert_eq!(
            DataPhase::of_db_type(meta),
            DataPhase::Meta,
            "{meta} must route to DataPhase::Meta"
        );
    }
    assert_eq!(DataPhase::of_db_type("CATA"), DataPhase::Catalogue);
    assert_eq!(DataPhase::of_db_type("cata"), DataPhase::Catalogue);
    assert_eq!(DataPhase::of_db_type("DESI"), DataPhase::Design);

    // 无几何入口门：分组显示域 noun 命中，真实几何 / 粗层级 / FTUB / 未知 noun 绝不命中。
    for non_geom in ["GPWL", "GPSET", "GPITEM"] {
        assert!(
            noun_is_no_geometry_model_entry(non_geom),
            "{non_geom} must be classified as no-geometry model entry"
        );
    }
    for keep in ["BOX", "EQUI", "BRAN", "PANE", "ZONE", "WORL", "FTUB", "NO_SUCH_NOUN_XYZ"] {
        assert!(
            !noun_is_no_geometry_model_entry(keep),
            "{keep} must NOT be dropped by no-geometry entry gate"
        );
    }

    // 批次队列：CATA(7001)、SYST(8191) 与 DESI(8000) 互不干扰；对 8000 发 Reinitialize 不影响 7001/8191。
    let mut queue: Vec<DataBatch> = Vec::new();
    assert_eq!(
        batch_queue::enqueue(
            &mut queue,
            7001,
            "CATA",
            10,
            12,
            10,
            None,
            false,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Catalogue,
            1,
        ),
        Enqueued::New
    );
    assert_eq!(
        batch_queue::enqueue(
            &mut queue,
            8191,
            "SYST",
            5,
            6,
            5,
            None,
            false,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Meta,
            1,
        ),
        Enqueued::New
    );
    assert_eq!(
        batch_queue::enqueue(
            &mut queue,
            8000,
            "DESI",
            20,
            22,
            20,
            Some(21),
            true,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Design,
            1,
        ),
        Enqueued::New
    );
    // 同 dbnum 8000 收到真实增量（hold=false）应合并并解除挂起。
    assert_eq!(
        batch_queue::enqueue(
            &mut queue,
            8000,
            "DESI",
            20,
            25,
            22,
            Some(21),
            false,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Design,
            1,
        ),
        Enqueued::Merged
    );
    let desi = queue.iter().find(|b| b.dbnum == 8000).unwrap();
    assert!(!desi.held, "real increment must release held flag");
    assert_eq!(desi.end_sesno, 25);
    assert_eq!(desi.previous_observed_sesno, 20);

    // 对 8000 排 Reinitialize：只提升 8000，CATA(7001) 与 SYST(8191) 保持 ApplyWindow 不变。
    assert_eq!(
        batch_queue::enqueue(
            &mut queue,
            8000,
            "DESI",
            20,
            25,
            25,
            None,
            false,
            BatchIntent::Reinitialize,
            true,
            DataPhase::Design,
            2,
        ),
        Enqueued::Merged
    );
    assert_eq!(queue.len(), 3);
    assert_eq!(
        queue.iter().find(|b| b.dbnum == 8000).unwrap().intent,
        BatchIntent::Reinitialize
    );
    assert_eq!(
        queue.iter().find(|b| b.dbnum == 8000).unwrap().state,
        BatchState::Queued
    );
    assert_eq!(
        queue.iter().find(|b| b.dbnum == 7001).unwrap().intent,
        BatchIntent::ApplyWindow
    );
    assert_eq!(
        queue.iter().find(|b| b.dbnum == 8191).unwrap().intent,
        BatchIntent::ApplyWindow
    );
}

/// CT-S6（成员增删与纯重排 + primaryList 门控 + DB_UserChanges 桶分配）：
/// - `classify_children_delta` 区分无变化、纯换序（Reordered）与成员增删（MemberChanged）；
/// - `BRAN` / `EQUI`（primaryList=true）保留事件标签并写 `ChangeBucket::MemberChanged`；
/// - `TP` / `ROD`（primaryList=false）屏蔽事件标签与 `MemberChanged` 桶，但仍保守触发 `OperationImpact::Regen`；
/// - `Add` 与 `OWNER` 改挂同时产生对应属主端的 `MemberChanged` 桶。
#[test]
fn ct_s6_member_reorder_and_membership_delta_respect_primary_list_gate_and_buckets() {
    let base = RefU64Vec(vec![ref_u64(1), ref_u64(2), ref_u64(3)]);
    let same = RefU64Vec(vec![ref_u64(1), ref_u64(2), ref_u64(3)]);
    let reordered = RefU64Vec(vec![ref_u64(1), ref_u64(3), ref_u64(2)]);
    let added = RefU64Vec(vec![ref_u64(1), ref_u64(2), ref_u64(3), ref_u64(4)]);
    let removed = RefU64Vec(vec![ref_u64(1), ref_u64(3)]);

    assert_eq!(classify_children_delta(&base, &same), ChildrenDelta::None);
    assert_eq!(
        classify_children_delta(&base, &reordered),
        ChildrenDelta::Reordered
    );
    assert_eq!(
        classify_children_delta(&base, &added),
        ChildrenDelta::MemberChanged
    );
    assert_eq!(
        classify_children_delta(&base, &removed),
        ChildrenDelta::MemberChanged
    );

    // primaryList = true（BRAN / EQUI）：保留 Reordered 与 MemberChanged 桶。
    assert!(primary_list_hint("BRAN"));
    assert!(primary_list_hint("EQUI"));
    assert_eq!(
        gated_children_delta("BRAN", &base, &reordered),
        Some(ChildrenDelta::Reordered)
    );
    let bran_reorder = modify_children_op(100, "BRAN", &[1, 2, 3], &[1, 3, 2], 40);
    let bran_eff = classify_operation_effects(&bran_reorder);
    assert_eq!(bran_eff.impact(), OperationImpact::Regen);
    assert_eq!(bran_eff.children_delta, Some(ChildrenDelta::Reordered));
    assert_eq!(
        user_change_buckets(&bran_reorder),
        vec![(ChangeBucket::MemberChanged, id(100))]
    );

    // primaryList = false（TP / ROD）：不报 children_delta 与 MemberChanged 桶，但仍保守触发 Regen。
    for non_primary in ["TP", "ROD"] {
        assert!(!primary_list_hint(non_primary));
        assert_eq!(gated_children_delta(non_primary, &base, &reordered), None);
        let op = modify_children_op(101, non_primary, &[1, 2, 3], &[1, 3, 2], 40);
        let eff = classify_operation_effects(&op);
        assert_eq!(eff.children_delta, None);
        assert_eq!(
            eff.impact(),
            OperationImpact::Regen,
            "non-primaryList {non_primary} children_changed must still conservatively Regen"
        );
        assert!(
            user_change_buckets(&op).is_empty(),
            "non-primaryList {non_primary} must not emit MemberChanged bucket"
        );
    }

    // Add 与 OWNER 改挂的属主桶对称性。
    let created = add_op(201, 100, "/ELBO-1", 41);
    assert_eq!(
        user_change_buckets(&created),
        vec![
            (ChangeBucket::Created, id(201)),
            (ChangeBucket::MemberChanged, id(100)),
        ]
    );
    let reparented = modify_attrs_op(
        201,
        "ELBO",
        &[(
            "OWNER",
            NamedAttrValue::RefU64Type(ref_u64(100)),
            NamedAttrValue::RefU64Type(ref_u64(102)),
        )],
        42,
    );
    assert_eq!(
        user_change_buckets(&reparented),
        vec![
            (ChangeBucket::Moved, id(201)),
            (ChangeBucket::MemberChanged, id(100)),
            (ChangeBucket::MemberChanged, id(102)),
        ]
    );
}

/// C2 / R2 / R17–R20（XGEOMETRY 门边界 + 同根多子件去重 + 含环反向引用传递级联）：
/// - 双态都在 XGEOM 下、或在 XGEOM 内新建/删除 → 被门挡下；
/// - 搬出 XGEOM 或搬进 XGEOM → 绝不可挡（否则漏画或漏擦）；
/// - 同一设备下多个子件与 SUBE 同窗改动折叠为一条交付单元；
/// - `TABITE -> SPCO -> {BRAN_1, BRAN_2}` 带环反向引用传递不死循环、双双级联，纯元数据改动不触发级联。
#[test]
fn c2_r2_xgeometry_gate_and_multi_root_dedup_with_cyclic_reverse_cascade() {
    const ZONE: u32 = 1;
    const XGEOM: u32 = 2;
    const EQUI_A: u32 = 10;
    const SUBE_A: u32 = 11;
    const BOX_A1: u32 = 12;
    const CYLI_A2: u32 = 13;
    const BOX_STAY_X: u32 = 20;
    const BOX_NEW_X: u32 = 21;
    const BOX_DEL_X: u32 = 22;
    const BOX_LEAVE_X: u32 = 23;
    const BOX_ENTER_X: u32 = 24;

    let mut snap = OwnershipSnapshot::default();
    snap.base.insert(id(ZONE), owner_node(None, "ZONE", "/Z"));
    snap.base
        .insert(id(XGEOM), owner_node(Some(ZONE), "XGEOM", "/XG"));
    snap.base
        .insert(id(EQUI_A), owner_node(Some(ZONE), "EQUI", "/EQ-A"));
    snap.base
        .insert(id(SUBE_A), owner_node(Some(EQUI_A), "SUBE", "/SE-A"));
    snap.base
        .insert(id(BOX_A1), owner_node(Some(EQUI_A), "BOX", "/B1"));
    snap.base
        .insert(id(CYLI_A2), owner_node(Some(SUBE_A), "CYLI", "/C2"));

    // XGEOM 五种形态
    snap.base
        .insert(id(BOX_STAY_X), owner_node(Some(XGEOM), "BOX", "/STAY"));
    snap.overlay
        .insert(id(BOX_STAY_X), owner_node(Some(XGEOM), "BOX", "/STAY"));
    snap.overlay
        .insert(id(BOX_NEW_X), owner_node(Some(XGEOM), "BOX", "/NEWX"));
    snap.base
        .insert(id(BOX_DEL_X), owner_node(Some(XGEOM), "BOX", "/DELX"));
    snap.deleted_post.insert(id(BOX_DEL_X));
    snap.base
        .insert(id(BOX_LEAVE_X), owner_node(Some(XGEOM), "BOX", "/LEAVE"));
    snap.overlay
        .insert(id(BOX_LEAVE_X), owner_node(Some(EQUI_A), "BOX", "/LEAVE"));
    snap.base
        .insert(id(BOX_ENTER_X), owner_node(Some(EQUI_A), "BOX", "/ENTER"));
    snap.overlay
        .insert(id(BOX_ENTER_X), owner_node(Some(XGEOM), "BOX", "/ENTER"));

    assert!(under_xgeometry(&snap, id(BOX_STAY_X), false));
    assert!(under_xgeometry(&snap, id(BOX_STAY_X), true));
    assert!(under_xgeometry(&snap, id(BOX_LEAVE_X), false));
    assert!(!under_xgeometry(&snap, id(BOX_LEAVE_X), true));
    assert!(!under_xgeometry(&snap, id(BOX_ENTER_X), false));
    assert!(under_xgeometry(&snap, id(BOX_ENTER_X), true));

    let candidates: HashSet<RefnoEnum> = [
        BOX_STAY_X,
        BOX_NEW_X,
        BOX_DEL_X,
        BOX_LEAVE_X,
        BOX_ENTER_X,
        BOX_A1,
    ]
    .into_iter()
    .map(id)
    .collect();
    let gated = xgeometry_gates(&snap, &candidates);
    assert!(gated.contains(&id(BOX_STAY_X)), "staying in XGEOM must be gated");
    assert!(gated.contains(&id(BOX_NEW_X)), "created in XGEOM must be gated");
    assert!(gated.contains(&id(BOX_DEL_X)), "deleted in XGEOM must be gated");
    assert!(
        !gated.contains(&id(BOX_LEAVE_X)),
        "moving OUT of XGEOM must NOT be gated: {gated:?}"
    );
    assert!(
        !gated.contains(&id(BOX_ENTER_X)),
        "moving INTO XGEOM must NOT be gated: {gated:?}"
    );
    assert!(!gated.contains(&id(BOX_A1)));

    // 多子件去重 + 含环反向引用传递级联：TABITE -> SPCO -> {BRAN_1, BRAN_2}，且 SPCO -> TABITE 成环。
    const TABITE: u32 = 800;
    const SPCO: u32 = 801;
    const BRAN_1: u32 = 810;
    const BRAN_2: u32 = 820;
    const BRAN_UNRELATED: u32 = 830;

    snap.base
        .insert(id(TABITE), owner_node(None, "TABITE", "/T1"));
    snap.base.insert(id(SPCO), owner_node(None, "SPCO", "/S1"));
    snap.base
        .insert(id(BRAN_1), owner_node(Some(ZONE), "BRAN", "/B1"));
    snap.base
        .insert(id(BRAN_2), owner_node(Some(ZONE), "BRAN", "/B2"));
    snap.base
        .insert(id(BRAN_UNRELATED), owner_node(Some(ZONE), "BRAN", "/B3"));
    snap.ref_reversal.insert(id(TABITE), vec![id(SPCO)]);
    snap.ref_reversal
        .insert(id(SPCO), vec![id(TABITE), id(BRAN_1), id(BRAN_2)]);

    let changes = vec![
        NetChangeDetail {
            refno: id(BOX_A1),
            net: NetOp::Modified,
            model_affecting: true,
        },
        NetChangeDetail {
            refno: id(CYLI_A2),
            net: NetOp::Modified,
            model_affecting: true,
        },
        NetChangeDetail {
            refno: id(SUBE_A),
            net: NetOp::Modified,
            model_affecting: true,
        },
        NetChangeDetail {
            refno: id(TABITE),
            net: NetOp::Modified,
            model_affecting: true,
        },
    ];
    let (units, no_gen, _warnings) = build_unit_rollup(&snap, &changes, &default_units());
    assert_eq!(no_gen, 0, "TABITE cascaded to branches so no_generation must be 0");
    assert_eq!(
        units.len(),
        3,
        "expected exactly EQUI_A (deduped) + BRAN_1 + BRAN_2: {units:?}"
    );
    let eq_a = units.iter().find(|u| u.root_refno == "24384/10").unwrap();
    assert_eq!(eq_a.modified, 3, "all three descendants roll up into one EQUI_A");
    assert!(eq_a.will_generate);
    for bran_ref in ["24384/810", "24384/820"] {
        let b = units
            .iter()
            .find(|u| u.root_refno == bran_ref)
            .unwrap_or_else(|| panic!("missing cascaded branch {bran_ref}: {units:?}"));
        assert_eq!(b.cascaded, 1);
        assert!(b.will_generate);
    }
    assert!(
        units.iter().all(|u| u.root_refno != "24384/830"),
        "unrelated BRAN must not be touched: {units:?}"
    );

    // 元数据变更（model_affecting=false）绝不触发反向级联。
    let meta_only_tabite = vec![NetChangeDetail {
        refno: id(TABITE),
        net: NetOp::Modified,
        model_affecting: false,
    }];
    let (meta_units, _, _) = build_unit_rollup(&snap, &meta_only_tabite, &default_units());
    assert!(
        meta_units.is_empty(),
        "non-model-affecting TABITE change must not cascade to branches: {meta_units:?}"
    );
}

/// CT-S5（跨单元改挂双端统计）与删除覆盖缺口审计（`uncovered_removed_units` + `delete_coverage_gap_warning`）：
/// - 构件跨设备改挂 → 旧设备 `moved_out=1`、新设备 `moved_in=1, modified=1`，两端都 `will_generate`；
/// - 构件在同一设备内改挂到 SUBE → 不记 `moved_in/moved_out`，仅归并成该设备一次 `modified=1`；
/// - 若 `roots_S` 漏了增量新建设备导致其下被删图元既不在 `delete` 也不在 `regen`，覆盖账必须精确点名并告警。
#[test]
fn ct_s5_cross_unit_reparent_and_delete_coverage_gap_audit() {
    const ZONE: u32 = 1;
    const EQUI_A: u32 = 10;
    const SUBE_A: u32 = 11;
    const EQUI_B: u32 = 20;
    const EQUI_C: u32 = 30;
    const BOX_CROSS: u32 = 101;
    const BOX_INTRA: u32 = 102;
    const ORPHAN_EQUI: u32 = 900;
    const ORPHAN_BOX: u32 = 901;

    let mut snap = OwnershipSnapshot::default();
    snap.base.insert(id(ZONE), owner_node(None, "ZONE", "/Z"));
    snap.base
        .insert(id(EQUI_A), owner_node(Some(ZONE), "EQUI", "/EQ-A"));
    snap.base
        .insert(id(SUBE_A), owner_node(Some(EQUI_A), "SUBE", "/SE-A"));
    snap.base
        .insert(id(EQUI_B), owner_node(Some(ZONE), "EQUI", "/EQ-B"));
    snap.base
        .insert(id(EQUI_C), owner_node(Some(ZONE), "EQUI", "/EQ-C"));
    // BOX_CROSS: EQUI_A -> EQUI_B; BOX_INTRA: EQUI_A -> SUBE_A (同属 EQUI_A)
    snap.base
        .insert(id(BOX_CROSS), owner_node(Some(EQUI_A), "BOX", "/BX-CROSS"));
    snap.overlay
        .insert(id(BOX_CROSS), owner_node(Some(EQUI_B), "BOX", "/BX-CROSS"));
    snap.base
        .insert(id(BOX_INTRA), owner_node(Some(EQUI_A), "BOX", "/BX-INTRA"));
    snap.overlay
        .insert(id(BOX_INTRA), owner_node(Some(SUBE_A), "BOX", "/BX-INTRA"));

    let changes = vec![
        NetChangeDetail {
            refno: id(BOX_CROSS),
            net: NetOp::Modified,
            model_affecting: true,
        },
        NetChangeDetail {
            refno: id(BOX_INTRA),
            net: NetOp::Modified,
            model_affecting: true,
        },
    ];
    let (units, no_gen, _) = build_unit_rollup(&snap, &changes, &default_units());
    assert_eq!(no_gen, 0);
    assert_eq!(units.len(), 2, "only EQUI_A and EQUI_B should appear: {units:?}");
    let eq_a = units.iter().find(|u| u.root_refno == "24384/10").unwrap();
    let eq_b = units.iter().find(|u| u.root_refno == "24384/20").unwrap();
    assert_eq!(eq_a.moved_out, 1);
    assert_eq!(eq_a.moved_in, 0);
    assert_eq!(eq_a.modified, 1, "BOX_INTRA stayed inside EQUI_A");
    assert!(eq_a.will_generate);
    assert_eq!(eq_b.moved_in, 1);
    assert_eq!(eq_b.moved_out, 0);
    assert_eq!(eq_b.modified, 1);
    assert!(eq_b.will_generate);

    // 删除覆盖缺口审计：EQUI_A 走 regen 盖住 BOX_INTRA，但漏记在 roots_S 里的 ORPHAN_EQUI 导致 ORPHAN_BOX 无根覆盖。
    let removed = vec![
        RemovedUnit {
            refno: id(BOX_INTRA),
            noun: "BOX".into(),
            ancestors_s: vec![id(EQUI_A), id(ZONE)],
        },
        RemovedUnit {
            refno: id(ORPHAN_BOX),
            noun: "BOX".into(),
            ancestors_s: vec![id(ORPHAN_EQUI), id(ZONE)],
        },
    ];
    let delete = vec![persisted_root(EQUI_C, "EQUI")];
    let regen = vec![equi_root(EQUI_A, "/EQ-A")];
    let gap = uncovered_removed_units(&removed, &delete, &regen);
    assert_eq!(
        gap,
        vec![id(ORPHAN_BOX)],
        "only ORPHAN_BOX must be flagged as uncovered: {gap:?}"
    );
    let warning = delete_coverage_gap_warning(8000, &gap, &removed, 2, 2, delete.len(), regen.len());
    assert!(warning.contains("dbnum=8000"), "warning={warning}");
    assert!(warning.contains("24384/901 BOX"), "warning={warning}");
    assert!(warning.contains("delete-coverage gap"), "warning={warning}");
}
