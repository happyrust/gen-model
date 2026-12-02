//! CT-A12 / CT-A13 / CT-A5 / CT-D7 的离线契约。
//!
//! 不连库、不起 E3D。构造真实的 [`ElementDiff`]、属性操作和分组树，走字典、元数据门、
//! 刚体便宜路判据和分组成员解析。`A13-gpitem-gpref-vs-sitem` 的 AMS TTY 没有跑过，这里不补会话号。
//!
//! 跑法：`cargo test --test increment_longtail_ct_contracts`。

use std::collections::HashMap;

use aios_core::{NamedAttrMap, NamedAttrValue, RefU64, RefU64Vec};
use aios_database::data_interface::direct_store::DirectStoreError;
use aios_database::data_interface::direct_tree::TreeStore;
use aios_database::data_interface::ele_ops::{
    ChildrenDelta, EleOperationData, EleOperationDetail, ModifiedElement,
};
use aios_database::data_interface::group_membership::{
    resolved_members_on, ResolvedMember, GROUP_ITEM_NOUN,
};
use aios_database::data_interface::model_impact::{
    attribute_is_group_member_pointer, attribute_is_metadata_only, classify_operation_impact,
    gated_children_delta, generation_reads_attribute, is_loop_container_noun,
    metadata_only_tier, noun_is_no_geometry_model_entry, primary_list_hint, raw_dchc_code,
    OperationImpact,
};
use e3d_model::category::{self, Category};
use e3d_model::element_diff::ElementDiff;
use e3d_model::increment::NoModelTier;

fn r(high: u32, low: u32) -> RefU64 {
    RefU64::from_two_nums(high, low)
}

fn diff(noun: &str, attributes: &[&str], opaque: bool) -> ElementDiff {
    ElementDiff {
        refno: "24384/1".to_string(),
        noun: noun.to_string(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| (*name).to_string()).collect(),
        opaque,
    }
}

fn modified(noun: &str, attrs: &[&str]) -> EleOperationData {
    let mut modified_attrs = HashMap::new();
    for name in attrs {
        modified_attrs.insert(
            (*name).to_string(),
            (
                NamedAttrValue::StringType("old".into()),
                NamedAttrValue::StringType("new".into()),
            ),
        );
    }
    EleOperationData::new(
        r(8000, 1),
        1,
        EleOperationDetail::Modified(ModifiedElement {
            current_data: Default::default(),
            added_attrs: Default::default(),
            deleted_attrs: Default::default(),
            modified_attrs,
            added_explicit_attrs: Default::default(),
            deleted_explicit_attrs: Default::default(),
            modified_explicit_attrs: Default::default(),
            added_uda_attrs: Default::default(),
            deleted_uda_attrs: Default::default(),
            modified_uda_attrs: Default::default(),
            noun: noun.to_string(),
            children_changed: None,
        }),
    )
}

fn assert_not_metadata_and_regens(noun: &str, name: &str) {
    assert!(
        !attribute_is_metadata_only(name),
        "{noun}.{name} 被元数据门放行了"
    );
    assert!(
        metadata_only_tier([name]).is_none(),
        "{noun}.{name} 整组被当成可跳过"
    );
    assert_eq!(
        classify_operation_impact(&modified(noun, &[name])),
        OperationImpact::Regen,
        "{noun}.{name} 没有进入重算"
    );
    let change = diff(noun, &[name], false);
    assert!(
        !change.is_placement_only(),
        "{noun}.{name} 被当成只动了摆放，会走刚体便宜路"
    );
}

/// 规则字节落在显式区时，`diff_element` 按 `#%08X` 点名（`element_diff::changed_attributes`），
/// 不写进 `opaque`。这把伪名不在字典里、生成器也不读，两票都拿不到，不能当元数据跳过。
#[test]
fn ct_a12_pseudo_name_rule_bytes_are_not_metadata_and_regenerate() {
    // A12-attr-rule-set 的 L3 记录把 RULE SET XLEN 记成了这一枚哈希。
    const RULE_HASH: &str = "#FFF3A00C";
    assert!(raw_dchc_code(RULE_HASH).is_none(), "伪名没有字典票");
    assert!(!generation_reads_attribute(RULE_HASH));
    assert_not_metadata_and_regens("BOX", RULE_HASH);

    let named = diff("BOX", &[RULE_HASH], false);
    assert!(!named.opaque);
    assert!(!named.is_unchanged());

    // 规则若同时改了被它守着的几何值，XLEN 自己也得重算，不能被元数据门吃掉。
    assert_eq!(raw_dchc_code("XLEN"), Some(4));
    assert_not_metadata_and_regens("BOX", "XLEN");

    // 对照：真正的业务元数据仍然跳过。门没有把所有具名属性都收成重算。
    assert!(attribute_is_metadata_only("NAME"));
    assert_eq!(
        metadata_only_tier(["NAME"]),
        Some(NoModelTier::MetadataOnly)
    );
    assert_eq!(
        classify_operation_impact(&modified("BOX", &["NAME"])),
        OperationImpact::Skip
    );
}

/// 规则字节落在未解码区时，`diff_element` 的形状是：点不出属性名、`opaque = true`。
/// 元数据门要求能点名（空名单回 `None`），便宜路也拒 `opaque`，所以不会漏建。
#[test]
fn ct_a12_opaque_rule_bytes_stay_conservative() {
    assert!(metadata_only_tier(Vec::<&str>::new()).is_none());
    let opaque = diff("BOX", &[], true);
    assert!(opaque.opaque);
    assert!(!opaque.is_placement_only());
    assert!(opaque.placement_input_changed(), "指不出改了哪一项，级联必须算变了");
    assert_eq!(
        classify_operation_impact(&modified("BOX", &[])),
        OperationImpact::Regen,
        "操作层一个属性名都没有时按未知处理，重算"
    );
}

/// SITEM 与 GPREF 在 gen-model 里是同一个槽：解析只读 GPITEM 的 `GPREF`，没有 `SITEM` 属性。
#[test]
fn ct_a13_sitem_and_gpref_are_the_same_gpref_slot() {
    let mut store = GroupStore::default();
    let gpwl = r(8000, 10);
    let gpset_sitem = r(8000, 11);
    let gpset_gpref = r(8000, 12);
    let item_sitem = r(8000, 13);
    let item_gpref = r(8000, 14);
    let eq1 = r(8000, 21);
    let eq2 = r(8000, 22);
    store.add(gpwl, "GPWL", &[gpset_sitem, gpset_gpref]);
    store.add(gpset_sitem, "GPSET", &[item_sitem]);
    store.add(gpset_gpref, "GPSET", &[item_gpref]);
    store.item(item_sitem, Some(eq1));
    store.item(item_gpref, Some(eq2));
    store.add(eq1, "EQUI", &[]);
    store.add(eq2, "EQUI", &[]);

    let sitem = resolved_members_on(&store, gpset_sitem).unwrap();
    let gpref = resolved_members_on(&store, gpset_gpref).unwrap();
    assert_eq!(
        sitem.members,
        vec![ResolvedMember::Reference {
            via: item_sitem,
            target: eq1,
        }]
    );
    assert_eq!(
        gpref.members,
        vec![ResolvedMember::Reference {
            via: item_gpref,
            target: eq2,
        }]
    );
    assert!(sitem.unresolved.is_empty() && gpref.unresolved.is_empty());
    assert_eq!(GROUP_ITEM_NOUN, "GPITEM");
    assert!(
        !attribute_is_group_member_pointer("SITEM"),
        "SITEM 不是属性名，命令写进去的是 GPREF"
    );
    assert!(attribute_is_group_member_pointer("GPREF"));
}

/// 具名 `GPREF` 走元数据门，不进刚体便宜路；GPITEM 的主成员表是关的，所以这次变更不是成员差分。
/// 未解码（一个属性名都没有）则保守重算。GROU 的次级列表同样不产生成员事件。
#[test]
fn ct_a13_gpref_metadata_gate_and_secondary_list_do_not_look_like_geometry() {
    assert!(attribute_is_metadata_only("GPREF"));
    assert_eq!(
        metadata_only_tier(["GPREF"]),
        Some(NoModelTier::UnreadAttribute)
    );
    assert_eq!(
        classify_operation_impact(&modified("GPITEM", &["GPREF"])),
        OperationImpact::Skip
    );
    assert!(!diff("GPITEM", &["GPREF"], false).is_placement_only());

    assert!(!primary_list_hint("GPITEM"));
    assert!(!primary_list_hint("GROU"));
    assert!(primary_list_hint("GPSET"));
    assert!(primary_list_hint("GPWL"));
    let old = RefU64Vec(vec![]);
    let new = RefU64Vec(vec![r(8000, 2)]);
    assert!(gated_children_delta("GPITEM", &old, &new).is_none());
    assert!(gated_children_delta("GROU", &old, &new).is_none());
    assert_eq!(
        gated_children_delta("GPSET", &old, &new),
        Some(ChildrenDelta::MemberChanged),
        "GPSET 的主成员表开着：增删 GPITEM 是成员事件，不是次级列表"
    );

    for noun in ["GPWL", "GPSET", "GPITEM"] {
        assert!(
            noun_is_no_geometry_model_entry(noun),
            "{noun} 不该被当成几何生成根"
        );
    }

    let opaque = diff("GPITEM", &[], true);
    assert!(opaque.opaque && !opaque.is_placement_only());
    assert_eq!(
        classify_operation_impact(&modified("GPITEM", &[])),
        OperationImpact::Regen,
        "GPREF 若没被解成具名属性，不能当元数据放掉"
    );
}

/// HPOS / TPOS 是字典 DCHC 1 / 2。HREF / TREF 在字典里是 DCHC 0，但生成器读它们，
/// 元数据门第二票不过。四项都不是摆放属性，不能走刚体便宜路；BRAN 会派生隐式管段，必须重算。
#[test]
fn ct_a5_head_and_tail_connections_regenerate_the_route() {
    assert_eq!(raw_dchc_code("HPOS"), Some(1));
    assert_eq!(raw_dchc_code("TPOS"), Some(2));
    assert_eq!(raw_dchc_code("HREF"), Some(0));
    assert_eq!(raw_dchc_code("TREF"), Some(0));
    assert!(generation_reads_attribute("HREF"));
    assert!(generation_reads_attribute("TREF"));

    for name in ["HPOS", "TPOS", "HREF", "TREF"] {
        assert_not_metadata_and_regens("BRAN", name);
    }
    assert!(
        category::is_derived_unit("BRAN"),
        "BRAN 是路由容器，增量上卷问的就是这一个门"
    );
    assert!(!category::is_derived_unit("PIPE"));
    assert!(!category::is_derived_unit("EQUI"));

    // 纯 POS 才会被差分层当成只动了摆放。头尾连接属性混进去之后便宜路必须关掉。
    assert!(diff("BRAN", &["POS"], false).is_placement_only());
    assert!(!diff("BRAN", &["POS", "HPOS"], false).is_placement_only());
    assert!(!diff("BRAN", &["POS", "HREF"], false).is_placement_only());
}

/// 现算标架的输入不走刚体便宜路。剖面 / 路径数据被属主吃进网格；
/// 宿主 GENSEC / WALL / SCTN / STWALL 自己是会消费成员的模型单元。
#[test]
fn ct_d7_computed_frame_inputs_exclude_the_rigid_path() {
    for noun in ["SPINE", "PLOO", "PAVE", "LOOP", "CURVE"] {
        assert_eq!(
            category::classify(noun),
            Category::ProfileData,
            "{noun} 应是属主消费的路径数据"
        );
        assert!(!category::is_model_unit(noun), "{noun} 自己不是一件模型");
        assert!(
            matches!(category::classify(noun), Category::ProfileData),
            "{noun} 在刚体排除里走 ProfileData 那一臂"
        );
    }
    for noun in ["GENSEC", "WALL", "SCTN", "STWALL"] {
        assert!(category::is_model_unit(noun), "{noun} 是宿主模型单元");
        assert!(
            category::classify(noun).consumes_members(),
            "{noun} 消费名下的标架 / 剖面，改那些输入要重建宿主"
        );
    }

    assert_eq!(raw_dchc_code("YDIR"), Some(4));
    assert_eq!(raw_dchc_code("POSS"), Some(4));
    assert_eq!(raw_dchc_code("POSE"), Some(4));
    assert_eq!(raw_dchc_code("CPOS"), Some(4));
    assert_not_metadata_and_regens("SPINE", "YDIR");
    assert_not_metadata_and_regens("SCTN", "POSS");
    assert_not_metadata_and_regens("STWALL", "POSE");
    assert_not_metadata_and_regens("CURVE", "CPOS");

    assert!(is_loop_container_noun("PLOO"));
    assert!(is_loop_container_noun("LOOP"));
    // 差分层只看属性名是不是 POS，所以环上的 POS 仍报「只动了摆放」。
    // 操作层认得环容器，把这一格改判成重算，便宜路在计划之前就关掉。
    for noun in ["PLOO", "LOOP"] {
        assert!(diff(noun, &["POS"], false).is_placement_only());
        assert_eq!(
            classify_operation_impact(&modified(noun, &["POS"])),
            OperationImpact::Regen,
            "{noun} 的 POS 是属主网格的输入，不是刚体平移"
        );
    }
}

#[derive(Default)]
struct GroupStore {
    elements: HashMap<RefU64, (&'static str, Vec<RefU64>, Option<RefU64>)>,
}

impl GroupStore {
    fn add(&mut self, refno: RefU64, noun: &'static str, members: &[RefU64]) {
        self.elements.insert(refno, (noun, members.to_vec(), None));
    }

    fn item(&mut self, refno: RefU64, gpref: Option<RefU64>) {
        self.elements
            .insert(refno, (GROUP_ITEM_NOUN, Vec::new(), gpref));
    }

    fn missing(&self, refno: RefU64) -> DirectStoreError {
        DirectStoreError::NoSuchElement {
            refno: refno.to_string(),
            dbnum: (refno.0 >> 32) as i32,
            sesno: None,
        }
    }
}

impl TreeStore for GroupStore {
    fn named_attmap(&self, refno: RefU64) -> Result<NamedAttrMap, DirectStoreError> {
        let (noun, _, gpref) = self.elements.get(&refno).ok_or_else(|| self.missing(refno))?;
        let mut attrs = NamedAttrMap::default();
        attrs
            .map
            .insert("TYPE".into(), NamedAttrValue::StringType((*noun).to_string()));
        if let Some(target) = gpref {
            attrs
                .map
                .insert("GPREF".into(), NamedAttrValue::RefU64Type(*target));
        }
        Ok(attrs)
    }

    fn members(&self, refno: RefU64) -> Result<Vec<RefU64>, DirectStoreError> {
        self.elements
            .get(&refno)
            .map(|(_, members, _)| members.clone())
            .ok_or_else(|| self.missing(refno))
    }
}
