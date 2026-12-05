use super::*;


fn seq(kinds: &[IncomingKind]) -> NetOp {
    let mut net: Option<NetOp> = None;
    for &k in kinds {
        net = Some(fold_net_op(net, k));
    }
    net.expect("non-empty sequence")
}


// -----------------------------------------------------------------------
// Phase 3: delivery-unit resolution / rollup (plan 阶段 3 最小检查)
// -----------------------------------------------------------------------

fn r(n: u64) -> RefnoEnum {
    RefnoEnum::from(RefU64((1u64 << 32) | n))
}


fn owner_node(owner: Option<RefnoEnum>, noun: &str) -> OwnerNode {
    OwnerNode {
        owner,
        noun: noun.to_string(),
        name: String::new(),
    }
}


/// Base-only snapshot from `(refno, owner, noun)` triples (owner `None` = top).
fn base_snap(edges: &[(u64, Option<u64>, &str)]) -> OwnershipSnapshot {
    let mut base = HashMap::new();
    for &(refno, owner, noun) in edges {
        base.insert(r(refno), owner_node(owner.map(r), noun));
    }
    OwnershipSnapshot {
        base,
        overlay: HashMap::new(),
        deleted_post: HashSet::new(),
        ref_reversal: HashMap::new(),
    }
}


/// `base_snap` plus a reverse-reference index (ADR-003): each
/// `(referenced_refno, &[referrer_refnos])` pair seeds `ref_reversal`.
fn snap_with_refs(
    edges: &[(u64, Option<u64>, &str)],
    refs: &[(u64, &[u64])],
) -> OwnershipSnapshot {
    let mut snap = base_snap(edges);
    for &(referenced, referrers) in refs {
        snap.ref_reversal
            .insert(r(referenced), referrers.iter().map(|&x| r(x)).collect());
    }
    snap
}


fn change(refno: u64, net: NetOp, model_affecting: bool) -> NetChangeDetail {
    NetChangeDetail {
        refno: r(refno),
        net,
        model_affecting,
    }
}


fn default_unit_types() -> Vec<String> {
    resolve_delivery_unit_types(&[])
}


fn unit_of<'a>(units: &'a [DeliveryUnitSummary], refno: u64) -> &'a DeliveryUnitSummary {
    let key = r(refno).to_pdms_str();
    units
        .iter()
        .find(|u| u.root_refno == key)
        .unwrap_or_else(|| panic!("missing unit {key}"))
}


/// Collect the stored edges visible from `frontier`, recording every queried
/// element so a test can assert the loader's query pattern.
fn fake_ref_rev(
    stored: &[(RefnoEnum, RefnoEnum)],
    queried: &mut Vec<RefnoEnum>,
    frontier: HashSet<RefnoEnum>,
) -> Vec<(RefnoEnum, RefnoEnum)> {
    queried.extend(frontier.iter().copied());
    stored
        .iter()
        .copied()
        .filter(|(_, referenced)| frontier.contains(referenced))
        .collect()
}


// -----------------------------------------------------------------------
// ADR-003 B1: reverse-reference extraction (pure core, feeds `ref_reversal`)
// -----------------------------------------------------------------------

/// Build a NamedAttrMap from `(attr_name, target_refno)` element-ref pairs.
fn ref_attmap(entries: &[(&str, RefnoEnum)]) -> NamedAttrMap {
    let mut m = NamedAttrMap::default();
    for &(name, target) in entries {
        m.insert(name.to_string(), NamedAttrValue::RefnoEnumType(target));
    }
    m
}


// -----------------------------------------------------------------------
// Phase 4: manual execution + per-unit pending retry (plan 阶段 4 最小检查)
// -----------------------------------------------------------------------

fn batch(dbnum: u32, status: BatchStatus) -> DataBatchResult {
    DataBatchResult {
        dbnum,
        db_type: "DESI".into(),
        file_path: String::new(),
        start_sesno: 1,
        end_sesno: 2,
        start_sesno_time: None,
        end_sesno_time: None,
        status,
        message: None,
        merged_sesnos: Vec::new(),
        merged_sesno_times: Vec::new(),
        changed_elements: 0,
        added_elements: 0,
        modified_elements: 0,
        deleted_elements: 0,
        credential_advance: None,
        model_base_sesno: None,
    }
}


fn unit_result(root: u64, status: UnitGenStatus) -> ModelUnitResult {
    ModelUnitResult {
        dbnum: 1,
        root_refno: r(root).to_pdms_str(),
        noun: "BRAN".into(),
        status,
        attempts: 1,
        message: None,
        old_owner: None,
        new_owner: None,
        kind: UnitKind::Regen,
        transform_fallback_reason: None,
        unit_fallback_reason: None,
        rooms_before: None,
        rooms_after: None,
        geometry_before: None,
        geometry_after: None,
        geometry_diff: None,
    }
}


fn unit_task(dbnum: u32, root: u64, end_sesno: i32, attempts: u32) -> UnitTask {
    UnitTask {
        dbnum,
        root_refno: r(root).to_pdms_str(),
        noun: "BRAN".into(),
        source_end_sesno: end_sesno,
        attempts,
        old_owner: None,
        new_owner: None,
        transform: None,
        unit_publish: None,
    }
}


async fn mem_db(label: &str) -> surrealdb::Surreal<surrealdb::engine::any::Any> {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("manual_update").use_db(label).await.unwrap();
    db
}


async fn seed(db: &surrealdb::Surreal<surrealdb::engine::any::Any>, sql: &str) {
    db.query(sql).await.unwrap().check().unwrap();
}


/// 指向 `db` 的任务环境：数据面形态由用例给，配置取默认值。
fn mem_env(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    data_face: crate::options::DataFace,
) -> TaskEnv<'_> {
    use crate::fast_model::model_db_adapter::{PersistMedium, PersistTarget};
    static DB_OPTION: std::sync::OnceLock<aios_core::options::DbOption> =
        std::sync::OnceLock::new();
    TaskEnv {
        db,
        store_mode: crate::options::StoreMode::Mem,
        data_face,
        persist: PersistTarget::new(db, PersistMedium::Mem),
        db_option: DB_OPTION.get_or_init(Default::default),
    }
}

mod part1;
mod part2;
mod extra;
