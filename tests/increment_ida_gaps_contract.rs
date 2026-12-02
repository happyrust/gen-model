//! 结合 ida-bridge（Core3D.dll / core.dll）实证补齐的增量更新离线契约测试套件。
//!
//! 零 E3D / 零外部影子根依赖，CI 必绿。逐一覆盖此前 `increment_cases.json` 登记表中
//! 尚缺 CI 挂接的全部 10 类适用变更类型（`CT-S7 / A12 / A13 / C3 / D2 / D5 / D6 / D7 / D11 / W7`），
//! 并钉死本轮逆向审计发现的刚体排除、新接建体器现算标架与 `UpdatePlan::foreign_targets` 跨库交接边界。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use aios_core::pdms_types::RefU64;
use aios_core::{NamedAttrValue, RefnoEnum};
use aios_database::data_interface::{
    batch_queue::{self, BatchIntent, DataBatch, Enqueued},
    cable_endpoint::{
        CableEndpointCascade, CascadeSource, ForeignReferrers, REFERENCE_ATTRIBUTES, ReferrerEdge,
        ReferrerEdges, Rule, is_branch_route_input, query_points, rule_for,
        sources_from_plan_with_owners,
    },
    cross_db_handoff::{elements_by_dbnum, fold_elements_to_roots},
    dbnum_state::{FileAnomaly, check_file_against_state},
    ele_data::EleData,
    ele_ops::{EleOperationData, EleOperationDetail, ModifiedElement},
    generation_root::{GenerationRoot, GenerationRootKind},
    initialization_phase::DataPhase,
    model_impact::{
        AttributeEffect, NoModelTier, OperationImpact, attribute_is_group_member_pointer,
        attribute_is_metadata_only, classify_attribute_effect, classify_operation_impact,
        generation_reads_attribute, metadata_only_tier, primary_list_hint, raw_dchc_code,
    },
    reverse_reference::{
        DESIGN_CASCADE_ATTRIBUTES, DESIGN_CASCADE_TARGET_READS, DesignReferenceCascade,
        DesignReferrerEdge, DesignReferrerEdges, ReferenceRead, reference_reads_differ,
    },
    rigid_motion::{CandidateKind, WindowCandidate, classify_transform_roots},
    structural_connection::{
        ConnectionEdge, ConnectionEdges, StructuralConnectionCascade, WindowSide, back_pointers,
        forward_attributes,
    },
    window_root_plan::{
        PersistedRoot, WindowImpact, anchor_lineage_exclusion, anchor_noun_exclusion,
        plan_window_roots,
    },
};
use e3d_io::refno::RefNo;
use e3d_model::element_diff::ElementDiff;
use e3d_model::increment::{ForeignTarget, ForeignTargetKind, UpdatePlan};
use e3d_model::ledger::{ChangeLedger, Disposition};
use glam::{DMat4, DVec3};

fn ref_u64(db_w0: u32, w1: u32) -> RefU64 {
    RefU64::from_two_nums(db_w0, w1)
}

fn id(db_w0: u32, w1: u32) -> RefnoEnum {
    RefnoEnum::from(ref_u64(db_w0, w1))
}

fn root(db_w0: u32, w1: u32, noun: &str) -> GenerationRoot {
    GenerationRoot {
        root: id(db_w0, w1),
        noun: noun.to_string(),
        name: format!("/{noun}-{w1}"),
        kind: GenerationRootKind::DeliveryUnit,
    }
}

fn modified_op(
    db_w0: u32,
    w1: u32,
    noun: &str,
    attrs: &[&str],
) -> EleOperationData {
    let mut modified_attrs = HashMap::new();
    for attr in attrs {
        modified_attrs.insert(
            (*attr).to_string(),
            (
                NamedAttrValue::IntegerType(1),
                NamedAttrValue::IntegerType(2),
            ),
        );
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
    EleOperationData::new(ref_u64(db_w0, w1), 10, EleOperationDetail::Modified(modified))
}

/// CT-S7（core.dll `DB_Element::changeTypeTo@0x5928b70 -> sub_5CB8300` + 字典 `CHANGE` 字段 `76272573`）：
/// 1. 从仓内 E3D 3.1 权威字典快照 `resource/dict/noun_caps.json` 核实核心合法 `CHANGETYPE TO` 分组
///    （`PIPE <-> HVAC`、`PANE/FLOOR/GWALL/SCREED`、`GENSEC <-> WALL`、`SCTN <-> STWALL`、
///    `BEND/ELBO/FLEX`、`TEE/OLET`、`ELFITT/FPFITT/HVACFI/INFITT`），并证实 `BOX` 与 `CYLI` 不同组
///    （对应实机 `(2,704)` 拒转）；
/// 2. 钉死真实合法类型变更（`ElementDiff.type_changed = Some(...)`）即使 `attributes` 为空，
///    也绝不落入元数据放行或刚体便宜路，并能正确触发交付根重算或旧根清理。
#[test]
fn ct_s7_dictionary_change_groups_and_type_changed_planning_contract() {
    let caps_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resource/dict/noun_caps.json");
    let raw = std::fs::read_to_string(&caps_path).expect("读取字典快照 noun_caps.json");
    let entries: Vec<serde_json::Value> =
        serde_json::from_str(&raw).expect("解析 noun_caps.json");

    // 按 core.dll DB_Noun::ReadData(0x58d6d20) 语义：change_type 为 0 时默认等于自身 noun_hash
    let mut effective_change_type: HashMap<String, u64> = HashMap::new();
    for entry in &entries {
        let name = entry["noun_name"].as_str().expect("noun_name").to_string();
        let noun_hash = entry["noun_hash"].as_u64().expect("noun_hash");
        let chg = entry["change_type"].as_u64().unwrap_or(0);
        effective_change_type.insert(name, if chg == 0 { noun_hash } else { chg });
    }

    // 核实 E3D 3.1 真实允许 CHANGETYPE TO 的代表性同组对
    for (from, to) in [
        ("PIPE", "HVAC"),
        ("PANE", "FLOOR"),
        ("PANE", "GWALL"),
        ("FLOOR", "SCREED"),
        ("GENSEC", "WALL"),
        ("SCTN", "STWALL"),
        ("BEND", "ELBO"),
        ("TEE", "OLET"),
        ("VALV", "FILT"),
        ("ELFITT", "FPFITT"),
        ("ATTA", "HVFLAN"),
        ("SUPPO", "REST"),
    ] {
        assert_eq!(
            effective_change_type.get(from),
            effective_change_type.get(to),
            "{from} 与 {to} 应在 E3D 3.1 字典中同属一个 CHANGE 分组"
        );
    }
    // 实机已证被拒的对：BOX 与 CYLI 的 CHANGE 分组不同
    assert_ne!(
        effective_change_type.get("BOX"),
        effective_change_type.get("CYLI"),
        "BOX 与 CYLI 不允许 CHANGETYPE TO（实机报错 (2,704)）"
    );

    // 真实合法互转场景：PIPE -> HVAC（隐含管身口径切换）与 PANE -> GWALL（房间与开洞口径切换）
    for (old_noun, new_noun) in [
        ("PIPE", "HVAC"),
        ("PANE", "GWALL"),
        ("GENSEC", "WALL"),
        ("SCTN", "STWALL"),
        ("ELBO", "BEND"),
    ] {
        let diff = ElementDiff {
            refno: RefNo::new(24384, 101).to_string(),
            noun: new_noun.to_string(),
            type_changed: Some((old_noun.to_string(), new_noun.to_string())),
            owner_changed: None,
            members: None,
            attributes: Vec::new(),
            opaque: false,
        };
        assert!(
            !diff.is_placement_only(),
            "{old_noun} -> {new_noun} 绝不能走刚体便宜路"
        );
        assert!(
            diff.placement_input_changed(),
            "{old_noun} -> {new_noun} 必须触发子树级联重算"
        );
    }

    // 窗口根规划：交付根 PANE -> GWALL 触发 RegenRoot，不落入 advance/delete
    let roots_t = vec![root(24384, 200, "GWALL"), root(24384, 201, "EQUI")];
    let roots_s = vec![
        PersistedRoot {
            refno: id(24384, 200),
            noun: "PANE".to_string(),
        },
        PersistedRoot {
            refno: id(24384, 201),
            noun: "EQUI".to_string(),
        },
    ];
    let impact = WindowImpact {
        touched: BTreeSet::from([id(24384, 200)]),
        closure_complete: true,
        candidates: 1,
        index_keys: 100,
        ..WindowImpact::default()
    };
    let plan = plan_window_roots(&roots_t, &roots_s, &impact);
    assert_eq!(plan.regen.len(), 1);
    assert_eq!(plan.regen[0].root, id(24384, 200));
    assert_eq!(plan.regen[0].noun, "GWALL");
    assert_eq!(plan.advance.len(), 1);
    assert_eq!(plan.advance[0], id(24384, 201));
    assert!(plan.delete.is_empty());
}

/// CT-A12（core.dll `DB_Element::dabGetRule@0x5cd1a68 -> sub_5AAB4D0(-attr_id)` + `e3d-io catalogue_pml.rs`）：
/// 规则在 Dabacon 显式属性流里以属性 hash 的二进制补码负数（`0xFFF...`）存放，
/// `diff_element` 会将其记作伪名属性 `#FFF...` 或未物化 `opaque`。
/// 钉死两种形态都拿不到元数据门两票、无法进入刚体便宜路，始终保守升级为 Regen。
#[test]
fn ct_a12_negated_attr_rule_pseudo_name_and_opaque_never_skip_or_rigid() {
    // 示例：Px (0x00081E89) 补码负数 0xFFF7E177、Pz (0x00081EBF) 补码负数 0xFFF7E141
    for pseudo_rule_attr in ["#FFF7E177", "#FFF7E141", "#FFFF0001"] {
        assert_eq!(raw_dchc_code(pseudo_rule_attr), None);
        assert!(
            !attribute_is_metadata_only(pseudo_rule_attr),
            "补码负数规则伪名 {pseudo_rule_attr} 绝不能被元数据门放行"
        );
        assert_eq!(
            classify_attribute_effect(pseudo_rule_attr),
            AttributeEffect::Unknown
        );

        let op = modified_op(24384, 301, "BOX", &[pseudo_rule_attr]);
        assert_eq!(
            classify_operation_impact(&op),
            OperationImpact::Regen,
            "显式规则伪名变更必须保守走 Regen"
        );
        assert_eq!(metadata_only_tier([pseudo_rule_attr]), None);
    }

    // 规则字节落在未解码区（opaque = true）：绝不满足 is_placement_only 且必须触发级联
    let opaque_rule_diff = ElementDiff {
        refno: RefNo::new(24384, 302).to_string(),
        noun: "BOX".to_string(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: Vec::new(),
        opaque: true,
    };
    assert!(!opaque_rule_diff.is_placement_only());
    assert!(opaque_rule_diff.placement_input_changed());
}

/// CT-A13（core.dll `DB_Noun::primaryList@0x58da260` 读字典字段 `PRMLST=297853135`）：
/// 1. 具名次级列表/分组引用属性 `GPREF`（DCHC=0 且生成器不读）走元数据门放行，不进入刚体便宜路；
/// 2. 无主列表（`primaryList == false`）的名词（如 `GPITEM`、`ROD`、`TP`）不会触发主成员表差分，
///    而带主列表的容器（`EQUI`、`BRAN`、`ZONE`）照常开启成员差分。
#[test]
fn ct_a13_secondary_list_primary_list_gate_and_gpref_contract() {
    // GPREF 是隐式分组成员指针，字典与运行库 schema 均不收它（raw_dchc_code == None），
    // 通过专门的分组成员指针门 attribute_is_group_member_pointer 短路放行，不触发几何重算或刚体路径。
    assert_eq!(raw_dchc_code("GPREF"), None);
    assert!(attribute_is_group_member_pointer("GPREF"));
    assert!(!generation_reads_attribute("GPREF"));
    assert!(attribute_is_metadata_only("GPREF"));
    assert_eq!(
        metadata_only_tier(["GPREF"]),
        Some(NoModelTier::UnreadAttribute)
    );
    let op_gpref = modified_op(24384, 310, "GPITEM", &["GPREF"]);
    assert_eq!(
        classify_operation_impact(&op_gpref),
        OperationImpact::Skip,
        "仅改 GPITEM.GPREF 属于纯数据变更，不触发几何重算或刚体路径"
    );

    // 验证 primaryList 门控对主列表容器与非主列表名词的区分
    assert!(primary_list_hint("EQUI"));
    assert!(primary_list_hint("BRAN"));
    assert!(!primary_list_hint("GPITEM"));
    assert!(!primary_list_hint("ROD"));
    assert!(!primary_list_hint("TP"));
}

/// CT-D2（Core3D `UPGRPH@0x1022EAEE` 23 个 P23 名词 + `EVALAT@0x1022C679` 入口 13 类与多面体族）：
/// 钉死所有位姿派生/强制重建名词（尤其本轮审出的 `WLOPEN` 挂在 `NonGraphic` `WLFEAT` 下、
/// `BPOPEN`、`PLOPEN` 挂在 `PLFEAT` 下、`APOLYH`、`GRDM`）在仅改 `POS/ORI` 时 100% 拒绝刚体便宜路。
#[test]
fn ct_d2_p23_and_evalat_force_rebuild_nouns_including_wlopen_reject_rigid_path() {
    let refno = RefNo::new(24384, 401);
    // 1) 23 个 P23 位姿派生名词全部在 noun 级拒绝
    assert_eq!(e3d_model::category::PLACEMENT_DERIVED_NOUNS.len(), 23);
    for noun in e3d_model::category::PLACEMENT_DERIVED_NOUNS {
        let err = anchor_noun_exclusion(refno, noun)
            .expect_err(&format!("P23 名词 {noun} 必须拒绝刚体便宜路"));
        assert!(err.contains("P23"), "{noun}: {err}");
    }

    // 2) Core3D EVALAT 入口强制 cls=4 与 Polyhedron 孪生名词全部在 noun 级拒绝
    for noun in [
        "WLOPEN", "BPOPEN", "POHE", "POLYHE", "APOLYH", "GRDM", "FLRLAY", "STRTWR", "AIDGRO",
        "AIDLIN", "AIDARC", "AIDCIR", "AIDPOI", "AIDTEX",
    ] {
        let err = anchor_noun_exclusion(refno, noun)
            .expect_err(&format!("EVALAT 强制重建名词 {noun} 必须拒绝刚体便宜路"));
        assert!(err.contains("EVALAT"), "{noun}: {err}");
    }

    // 3) 真实层级还原：CTWALL -> WLFEAT(NonGraphic) -> WLOPEN 与 PANE -> PLFEAT(NonGraphic) -> PLOPEN
    let wlopen_lineage = vec![
        (id(24384, 410), "WLFEAT".to_string()),
        (id(24384, 411), "CTWALL".to_string()),
        (id(24384, 1), "ZONE".to_string()),
    ];
    let wlopen_res = anchor_lineage_exclusion(refno, "WLOPEN", &wlopen_lineage);
    assert!(wlopen_res.is_err(), "WLOPEN 挂在 NonGraphic WLFEAT 下不得穿透刚体排除");

    let plopen_lineage = vec![
        (id(24384, 420), "PLFEAT".to_string()),
        (id(24384, 421), "PANE".to_string()),
        (id(24384, 1), "ZONE".to_string()),
    ];
    let plopen_res = anchor_lineage_exclusion(refno, "PLOPEN", &plopen_lineage);
    assert!(plopen_res.is_err(), "PLOPEN 挂在 NonGraphic PLFEAT 下不得穿透刚体排除");

    // 4) 端到端进入 classify_transform_roots：WLOPEN 与普通 EQUI 并列，WLOPEN 进 rejected、EQUI 进 transform
    let roots = vec![root(24384, 411, "CTWALL"), root(24384, 450, "EQUI")];
    let root_ancestors = BTreeMap::from([
        (id(24384, 411), vec![id(24384, 1)]),
        (id(24384, 450), vec![id(24384, 1)]),
    ]);
    let all: BTreeSet<RefnoEnum> = [id(24384, 411), id(24384, 450)].into_iter().collect();
    let candidates = vec![
        WindowCandidate {
            refno: id(24384, 401),
            kind: CandidateKind::Anchor {
                delta: DMat4::from_translation(DVec3::new(100.0, 0.0, 0.0)),
                rigid: wlopen_res,
            },
            chain_t: vec![id(24384, 410), id(24384, 411), id(24384, 1)],
            chain_s: Vec::new(),
        },
        WindowCandidate {
            refno: id(24384, 450),
            kind: CandidateKind::Anchor {
                delta: DMat4::from_translation(DVec3::new(100.0, 0.0, 0.0)),
                rigid: anchor_lineage_exclusion(
                    RefNo::new(24384, 450),
                    "EQUI",
                    &[(id(24384, 1), "ZONE".to_string())],
                ),
            },
            chain_t: vec![id(24384, 1)],
            chain_s: Vec::new(),
        },
    ];
    let classified = classify_transform_roots(
        &roots,
        &root_ancestors,
        &all,
        &all,
        &BTreeSet::new(),
        None,
        &candidates,
        true,
    );
    assert_eq!(
        classified.transform.keys().copied().collect::<Vec<_>>(),
        vec![id(24384, 450)]
    );
    assert_eq!(classified.rejected.len(), 1);
    assert_eq!(classified.rejected[0].0, id(24384, 411));
}

/// CT-D5（Core3D `ADSTCH@0x1022D774` + `EVALRF@0x1022DCAC` + `RECON0@0x1025F521` 结构连接级联）：
/// 验证 `CREF <-> JOIS/JOIE` 与 `CFRA <-> PFRE` 双向核对表、STRU 门控、回指失配拒级联、
/// 同库对端并入 touched 与跨库对端记入 `far_end_cross_db`。
#[test]
fn ct_d5_structural_connection_bidirectional_cascade_and_cross_db_recording() {
    // 核对 Core3D ADSTCH 双向属性配对表
    assert_eq!(forward_attributes("SCTN"), &["JOIS", "JOIE"]);
    assert_eq!(forward_attributes("GENSEC"), &["JOIS", "JOIE"]);
    assert_eq!(forward_attributes("SJOI"), &["CREF"]);
    assert_eq!(forward_attributes("PJOI"), &["CREF"]);
    assert_eq!(forward_attributes("FIXING"), &["CREF"]);
    assert_eq!(back_pointers("CREF"), &["JOIS", "JOIE"]);
    assert_eq!(back_pointers("JOIS"), &["CREF"]);
    assert_eq!(back_pointers("JOIE"), &["CREF"]);
    assert_eq!(back_pointers("CFRA"), &["PFRE"]);
    assert_eq!(back_pointers("PFRE"), &["CFRA"]);

    let local_sctn = RefNo::new(24384, 510);
    let local_sjoi = RefNo::new(24384, 520);
    let mismatched_sjoi = RefNo::new(24384, 521);
    let outside_stru_sjoi = RefNo::new(24384, 522);
    let foreign_beam = RefNo::new(24385, 530);

    let edges = ConnectionEdges {
        edges: vec![
            // 同库回指成立且在 STRU 内 -> 命中级联
            ConnectionEdge {
                side: WindowSide::Target,
                source: local_sjoi,
                source_noun: "SJOI".to_string(),
                attribute: "CREF",
                target: local_sctn,
                backref: Some(true),
                under_stru: Some(true),
            },
            // 回指不成立 -> 不级联
            ConnectionEdge {
                side: WindowSide::Target,
                source: mismatched_sjoi,
                source_noun: "SJOI".to_string(),
                attribute: "CREF",
                target: RefNo::new(24384, 511),
                backref: Some(false),
                under_stru: Some(true),
            },
            // 不在 STRU 下（Core3D CGETEL(STRU) 门挡下）-> 不级联
            ConnectionEdge {
                side: WindowSide::Target,
                source: outside_stru_sjoi,
                source_noun: "PJOI".to_string(),
                attribute: "CREF",
                target: RefNo::new(24384, 512),
                backref: Some(true),
                under_stru: Some(false),
            },
            // 跨库对端（24384 -> 24385）-> 进 far_end_cross_db 交给跨库交接
            ConnectionEdge {
                side: WindowSide::Target,
                source: RefNo::new(24384, 523),
                source_noun: "FIXING".to_string(),
                attribute: "CREF",
                target: foreign_beam,
                backref: Some(true),
                under_stru: Some(true),
            },
        ],
        sources_read: 4,
        unreadable_sources: 0,
    };

    let cascade = StructuralConnectionCascade::from_edges(&edges, |target| {
        if target == local_sctn {
            vec![RefNo::new(24384, 500)]
        } else {
            vec![]
        }
    });
    assert!(cascade.enabled);
    assert_eq!(cascade.backref_ok, 3);
    assert_eq!(cascade.backref_mismatch, 1);
    assert_eq!(cascade.far_end_roots, BTreeSet::from([id(24384, 500)]));
    assert_eq!(cascade.far_end_cross_db.len(), 1);
    assert_eq!(cascade.far_end_cross_db[0].target, foreign_beam);

    let mut touched = BTreeSet::new();
    assert_eq!(cascade.expand_touched(&mut touched), 1);
    assert!(touched.contains(&id(24384, 500)));
}

/// CT-D6（Core3D `EVALAT` 规则 E/F：`CLIST` / `ELCXRF` -> `STAREF` / `ENDREF` 反向表）：
/// 覆盖端点源（`EQUI/ELCONN`）、桥架子路径上卷（`CWBRAN -> RPATH -> POINTR`）、
/// 元数据门放行条目不误触发、以及同库/跨库电缆引用者汇总。
#[test]
fn ct_d6_cable_endpoint_and_cwbran_pointr_route_cascade_contract() {
    assert_eq!(REFERENCE_ATTRIBUTES, ["STAREF", "ENDREF"]);
    assert_eq!(rule_for("EQUI"), Some(Rule::Endpoint));
    assert_eq!(rule_for("ELCONN"), Some(Rule::Endpoint));
    for route_noun in ["CWBRAN", "HATTA", "TATTA", "RATTA", "RNODE"] {
        assert_eq!(rule_for(route_noun), Some(Rule::Route));
    }
    assert!(is_branch_route_input("RPATH"));
    assert!(is_branch_route_input("POINTR"));
    assert!(is_branch_route_input("CTSTRA"));

    let cwbran = RefNo::new(24384, 600);
    let rpath = RefNo::new(24384, 601);
    let pointr = RefNo::new(24384, 602);
    let rnode = RefNo::new(24384, 603);
    let equi_skipped = RefNo::new(24384, 610);
    let cable_local = RefNo::new(24384, 620);
    let cable_foreign = RefNo::new(24385, 630);

    let owners: BTreeMap<(u32, u32), RefNo> = [
        ((24384, 600), cwbran),
        ((24384, 601), cwbran),
        ((24384, 602), rpath),
        ((24384, 603), cwbran),
        ((24384, 610), equi_skipped),
    ]
    .into_iter()
    .collect();
    let roots_t = vec![root(24384, 600, "CWBRAN"), root(24384, 610, "EQUI")];

    let mut ledger = ChangeLedger::new();
    // CWBRAN 下 POINTR 改 POS -> 上卷成 CWBRAN 路由源
    ledger.record(
        pointr,
        &ElementDiff {
            refno: pointr.to_string(),
            noun: "POINTR".to_string(),
            type_changed: None,
            owner_changed: None,
            members: None,
            attributes: vec!["POS".to_string()],
            opaque: false,
        },
    );
    ledger.dispose(pointr, Disposition::RolledUp);
    // EQUI 仅改 NAME（NoModel）-> 不应进电缆级联源
    ledger.record(
        equi_skipped,
        &ElementDiff {
            refno: equi_skipped.to_string(),
            noun: "EQUI".to_string(),
            type_changed: None,
            owner_changed: None,
            members: None,
            attributes: vec!["NAME".to_string()],
            opaque: false,
        },
    );
    ledger.dispose(equi_skipped, Disposition::NoModel);

    let plan = UpdatePlan {
        ledger,
        ..UpdatePlan::default()
    };
    let sources = sources_from_plan_with_owners(&plan, &owners, &roots_t);
    assert_eq!(
        sources,
        vec![CascadeSource {
            refno: cwbran,
            noun: "CWBRAN".to_string(),
            rule: Rule::Route,
        }]
    );

    // 规则 E 点查键覆盖 CWBRAN 自身及其全部子树（含 RNODE）
    let keys = query_points(&sources[0], |p| {
        if p == cwbran {
            vec![rpath, rnode]
        } else if p == rpath {
            vec![pointr]
        } else {
            vec![]
        }
    });
    assert!(keys.contains(&cwbran) && keys.contains(&rnode) && keys.contains(&pointr));

    // 同库电缆并入 referrer_roots，跨库电缆进 foreign_referrer_elements
    let edges = ReferrerEdges {
        edges: vec![ReferrerEdge {
            source: cwbran,
            rule: Rule::Route,
            target: rnode,
            attribute: "STAREF",
            referrer: cable_local,
        }],
        sources: 1,
        queries: 8,
        query_failures: 0,
        tables_present: BTreeSet::from(["STAREF", "ENDREF"]),
    };
    let mut cascade = CableEndpointCascade::from_edges(&sources, &edges, |r| vec![r]);
    cascade.foreign = ForeignReferrers {
        members_queried: 1,
        queries: 2,
        referrers: BTreeMap::from([(
            8001,
            BTreeSet::from([(cable_foreign.word0, cable_foreign.word1)]),
        )]),
        ..ForeignReferrers::default()
    };
    assert_eq!(cascade.referrer_roots, BTreeSet::from([id(24384, 620)]));
    assert_eq!(
        cascade.foreign_referrer_elements().collect::<Vec<_>>(),
        vec![cable_foreign]
    );
}

/// CT-D7（现算标架与 e3d-model Wave 3–8 新建体器宿主）：
/// 覆盖老宿主（`GENSEC`/`SCTN`/`PANE`/`BPANEL`）与新接宿主（`CTWALL`/`RBRAN`/`SLADDR`/`FLRCOV`/`CLNPNG`），
/// 确认剖面/路径数据与宿主下子件均拒绝走刚体便宜路，避免宿主裁剪/偏移/标架失真。
#[test]
fn ct_d7_computed_frame_and_new_wave_hosts_exclude_child_rigid_motion() {
    let refno = RefNo::new(24384, 700);
    // 1) 剖面 / 路径数据与脊线控制点 POINSP（Core3D EVALAT 规则 S）本身在 noun 级一律排除
    for profile_noun in ["SPINE", "POINSP", "CURVE", "RPATH", "POINTR", "PLOO", "PAVE"] {
        let err = anchor_noun_exclusion(refno, profile_noun)
            .expect_err(&format!("{profile_noun} 属于剖面/路径数据，必须排除刚体"));
        assert!(err.contains("profile/path data"), "{profile_noun}: {err}");
    }
    // 真实层级还原：WALL -> SPINE(gb=0, ProfileData) -> POINSP 挪位必须拒绝刚体便宜路
    let poinsp_err = anchor_lineage_exclusion(
        refno,
        "POINSP",
        &[
            (id(24384, 705), "SPINE".to_string()),
            (id(24384, 706), "WALL".to_string()),
        ],
    )
    .expect_err("WALL -> SPINE -> POINSP 挪位必须排除刚体");
    assert!(poinsp_err.contains("POINSP"), "{poinsp_err}");

    // 2) 新老现算标架宿主作为严格祖先时，子件单独挪位一律拒绝刚体
    for (child, host) in [
        ("FIXING", "GENSEC"),
        ("FIXING", "SCTN"),
        ("WLPANE", "CTWALL"),
        ("WLJOIN", "CTWALL"),
        ("WLPROF", "CTWALL"),
        ("RSEG", "RBRAN"),
        ("GENSEC", "SLADDR"),
        ("BOX", "FLRCOV"),
        ("BOX", "CLNPNG"),
    ] {
        let err = anchor_lineage_exclusion(
            refno,
            child,
            &[
                (id(24384, 710), host.to_string()),
                (id(24384, 1), "ZONE".to_string()),
            ],
        )
        .expect_err(&format!("{child} 挂在 {host} 之下时必须拒绝刚体便宜路"));
        assert!(
            err.contains(host),
            "{child} under {host} 拒绝原因应指出宿主: {err}"
        );
    }

    // 3) 非 P23 宿主自身在纯容器 ZONE 下整根平移不受子件排除误伤；
    //    FLRCOV 本身属 Core3D UPGRPH P23 名单，自身也必须拒绝刚体。
    for host in ["CTWALL", "RBRAN", "SLADDR", "CLNPNG", "GENSEC", "SCTN"] {
        assert_eq!(
            anchor_lineage_exclusion(refno, host, &[(id(24384, 1), "ZONE".to_string())]),
            Ok(()),
            "宿主 {host} 自身整根挪位允许刚体评估"
        );
    }
    assert!(
        anchor_lineage_exclusion(refno, "FLRCOV", &[(id(24384, 1), "ZONE".to_string())])
            .unwrap_err()
            .contains("P23")
    );
}

/// CT-D11（GitHub #143 支撑件管外径 `COMPRE -> LSTU/HSTU` 条件级联）：
/// 1. 验证 `DESIGN_CASCADE_TARGET_READS` 与 `DESIGN_CASCADE_ATTRIBUTES` 契约；
/// 2. 被支撑管件 `LSTU/HSTU` 变更时，同库支撑件进 `referrer_roots`，跨库支撑件进 `handoff_referrers`；
/// 3. 被支撑管件仅改位置/名称（`LSTU/HSTU` 两端相等）时，支撑件不误触发重算。
#[test]
fn ct_d11_support_compre_conditional_cascade_tracks_lstu_hstu_and_cross_db() {
    assert_eq!(DESIGN_CASCADE_ATTRIBUTES, ["POSREF"]);
    assert_eq!(DESIGN_CASCADE_TARGET_READS, [("COMPRE", &["LSTU", "HSTU"][..])]);
    assert!(!attribute_is_metadata_only("COMPRE"));
    assert!(generation_reads_attribute("COMPRE"));

    // 两端引用读值对照：相等不算变，不等或任一端不可读按变算
    let spco_a = RefNo::new(15000, 10);
    let spco_b = RefNo::new(15000, 20);
    assert!(!reference_reads_differ(
        &[ReferenceRead::Target(spco_a), ReferenceRead::Absent],
        &[ReferenceRead::Target(spco_a), ReferenceRead::Absent],
    ));
    assert!(reference_reads_differ(
        &[ReferenceRead::Target(spco_a), ReferenceRead::Absent],
        &[ReferenceRead::Target(spco_b), ReferenceRead::Absent],
    ));
    assert!(reference_reads_differ(
        &[ReferenceRead::Target(spco_a)],
        &[ReferenceRead::Unreadable],
    ));

    let pipe_changed = RefNo::new(24384, 801);
    let pipe_moved_only = RefNo::new(24384, 802);
    let support_local = RefNo::new(24384, 810);
    let support_foreign = RefNo::new(24385, 820);
    let support_untouched = RefNo::new(24384, 811);

    let edges = DesignReferrerEdges {
        edges: vec![
            DesignReferrerEdge {
                target: pipe_changed,
                attribute: "COMPRE".to_string(),
                referrer: support_local,
            },
            DesignReferrerEdge {
                target: pipe_changed,
                attribute: "COMPRE".to_string(),
                referrer: support_foreign,
            },
            DesignReferrerEdge {
                target: pipe_moved_only,
                attribute: "COMPRE".to_string(),
                referrer: support_untouched,
            },
        ],
        sources: 2,
        queries: 6,
        ..DesignReferrerEdges::default()
    };

    let cascade = DesignReferenceCascade::from_edges_with(
        &edges,
        8000,
        |referrer| {
            if referrer == support_local {
                vec![RefNo::new(24384, 800)]
            } else {
                vec![]
            }
        },
        |target, attrs| {
            assert_eq!(attrs, &["LSTU", "HSTU"]);
            target == pipe_changed
        },
    );
    assert_eq!(cascade.referrer_roots, BTreeSet::from([id(24384, 800)]));
    assert_eq!(
        cascade.handoff_referrer_elements().collect::<Vec<_>>(),
        vec![support_foreign]
    );
    assert!(
        !cascade.referrer_roots.contains(&id(24384, 811)),
        "被支撑管件仅挪位/改名时支撑件不应重算"
    );
}

/// CT-C3（跨库远端联动与 `cross_db_handoff` 折根，含本轮新接通的 `UpdatePlan::foreign_targets`）：
/// 钉死跨库关节梁（`JointBeam`）、跨库面板开孔（`CrossPanelCofi`）、跨库支管对端（`BranchConnection`）
/// 与跨库电缆/支撑件全部按库号归组、去重，并能在目标库 T 端索引上准确折成目标根与未归根诊断清单。
#[test]
fn ct_c3_cross_db_foreign_targets_grouping_and_root_folding_contract() {
    let db8001_beam = RefNo::new(24385, 10);
    let db8001_olet = RefNo::new(24385, 20);
    let db8002_cofi = RefNo::new(24386, 30);
    let db8001_dangling = RefNo::new(24385, 99);

    let foreign_targets = vec![
        ForeignTarget {
            kind: ForeignTargetKind::JointBeam,
            source: RefNo::new(24384, 1),
            target: db8001_beam,
        },
        ForeignTarget {
            kind: ForeignTargetKind::BranchConnection,
            source: RefNo::new(24384, 2),
            target: db8001_olet,
        },
        ForeignTarget {
            kind: ForeignTargetKind::CrossPanelCofi,
            source: RefNo::new(24384, 3),
            target: db8002_cofi,
        },
        // 重复项用于验证去重
        ForeignTarget {
            kind: ForeignTargetKind::JointBeam,
            source: RefNo::new(24384, 4),
            target: db8001_beam,
        },
    ];

    let grouped = elements_by_dbnum(foreign_targets.iter().map(|t| t.target));
    assert_eq!(
        grouped,
        BTreeMap::from([
            (8001, vec![db8001_beam.to_string(), db8001_olet.to_string()]),
            (8002, vec![db8002_cofi.to_string()]),
        ])
    );

    // 模拟在目标库 8001 的 T 端索引上折根：beam -> STRU 根，olet -> PIPE 根，dangling -> 无根
    let root_stru = RefNo::new(24385, 1000);
    let root_pipe = RefNo::new(24385, 2000);
    let owners_8001: BTreeMap<(u32, u32), RefNo> = [
        ((24385, 10), root_stru),
        ((24385, 20), root_pipe),
        ((24385, 1000), root_stru),
        ((24385, 2000), root_pipe),
    ]
    .into_iter()
    .collect();
    let roots_8001 = vec![root(24385, 1000, "STRU"), root(24385, 2000, "PIPE")];
    let folded = fold_elements_to_roots(
        &owners_8001,
        &roots_8001,
        &[db8001_beam, db8001_olet, db8001_dangling],
    );
    assert_eq!(folded.roots.len(), 2);
    assert_eq!(folded.roots[0].refno, "24385/1000");
    assert_eq!(folded.roots[1].refno, "24385/2000");
    assert_eq!(folded.unresolved, vec![db8001_dangling.to_string()]);
}

/// CT-W7（core.dll `DB_DB::internalFlushWithoutOrGlobal@0x5908050` / `DBFlushAllowed@0x5ccd010` op=1）：
/// - 正常本地/Global Flush（opcode 400/402）在主库末尾追加会话（单调前移），文件身份校验无异常，走普通增量窗口；
/// - Extract 文件替代母库（同名约定后缀 `_NNNN`）或迁目录被识别为合法身份延续，不误阻断；
/// - Flush 失败回滚（`db_undo_failed_flush` 408 / `dbx_rewind_owning_ext` 428）若导致主库最新会话号倒退，
///   必判 `FileAnomaly::Rollback` 并要求 `Reinitialize` 整库重建，队列吞并该库未跑增量窗。
#[test]
fn ct_w7_extract_flush_monotonic_advance_and_rewind_rollback_reinit_contract() {
    // ADR-028 命名规则：母库文件无 _NNNN 后缀（ams8000），其 Extract 文件带 _NNNN 后缀（ams8000_0001）
    let main_db = r"D:\proj\ams000\ams8000";
    let extract_db = r"D:\proj\ams000\ams8000_0001";

    // 1) 正常 Flush 追加会话（100 -> 101）：无异常，按普通增量前进
    assert_eq!(
        check_file_against_state(Some("DESI"), Some(main_db), 100, "DESI", main_db, 101),
        None
    );

    // 2) 母库与它的 extract 之间切换（ADR-028）：只要会话单调不倒退，判合法路径迁移且不阻断
    let ext_mig = check_file_against_state(
        Some("DESI"),
        Some(main_db),
        100,
        "DESI",
        extract_db,
        102,
    );
    assert!(
        matches!(ext_mig, Some(FileAnomaly::PathMigrated { .. })),
        "母库切换到其 extract 应判 PathMigrated: {ext_mig:?}"
    );
    assert!(!ext_mig.as_ref().unwrap().blocks());

    // 3) Flush 失败回滚（db_undo_failed_flush / dbx_rewind_owning_ext）导致主库会话倒退（102 -> 99）：
    //    必判 Rollback、阻断普通增量并要求 Reinitialize
    let rewound = check_file_against_state(Some("DESI"), Some(main_db), 102, "DESI", main_db, 99);
    assert!(
        matches!(
            rewound,
            Some(FileAnomaly::Rollback {
                file_latest_sesno: 99,
                applied_sesno: 102,
                ..
            })
        ),
        "主库会话倒退必须判 Rollback: {rewound:?}"
    );
    let anomaly = rewound.unwrap();
    assert!(anomaly.blocks());
    assert!(anomaly.requires_reinit());

    // 4) Reinitialize 批次入队必须吞并同库尚未执行的普通增量窗口，并保留其他库队列隔离
    let mut pending: Vec<DataBatch> = Vec::new();
    assert_eq!(
        batch_queue::enqueue(
            &mut pending,
            8000,
            "DESI",
            100,
            102,
            100,
            None,
            false,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Design,
            1,
        ),
        Enqueued::New
    );
    assert_eq!(
        batch_queue::enqueue(
            &mut pending,
            7997,
            "DESI",
            49,
            51,
            49,
            None,
            false,
            BatchIntent::ApplyWindow,
            false,
            DataPhase::Design,
            1,
        ),
        Enqueued::New
    );
    let enqueued = batch_queue::enqueue(
        &mut pending,
        8000,
        "DESI",
        102,
        99,
        102,
        Some(0),
        false,
        BatchIntent::Reinitialize,
        false,
        DataPhase::Design,
        2,
    );
    assert!(
        matches!(enqueued, Enqueued::Merged | Enqueued::New),
        "回退后 Reinitialize 应成功入队并接管 8000: {enqueued:?}"
    );
    let b8000: Vec<&DataBatch> = pending.iter().filter(|b| b.dbnum == 8000).collect();
    assert_eq!(b8000.len(), 1);
    assert_eq!(b8000[0].intent, BatchIntent::Reinitialize);
    assert_eq!(b8000[0].end_sesno, 99);
    // 7997 队列完全隔离不受波及
    let b7997: Vec<&DataBatch> = pending.iter().filter(|b| b.dbnum == 7997).collect();
    assert_eq!(b7997.len(), 1);
    assert_eq!(b7997[0].intent, BatchIntent::ApplyWindow);
}
