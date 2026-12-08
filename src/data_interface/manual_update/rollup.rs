use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use dashmap::{DashMap, mapref::entry::Entry};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use walkdir::WalkDir;

use aios_core::pdms_types::RefU64;
use aios_core::{NamedAttrMap, NamedAttrValue, RefnoEnum, SUL_DB};
use surrealdb::sql::Thing;

use crate::data_interface::db_file_header::DbBasicInfo;

use crate::data_interface::increment_host::{ManualEnqueueOptions, ManualEnqueueReceipt, ShadowedCandidate};
use crate::data_interface::batch_worker::TaskEnv;
use crate::data_interface::dbnum_state::{
    DbnumState, FileAnomaly, FileObservation, check_file_against_state, escape_surql_str,
};
use crate::data_interface::ele_ops::{EleOperationData, EleOperationDetail};
use crate::data_interface::pe_hierarchy::pe_thing_to_refno;
use crate::data_interface::increment_manager::{
    INGEST_MAX_DEPTH, ScanGate, duplicate_dbnums, in_scope_with, is_candidate_db_file,
};
use crate::data_interface::increment_pipeline::IncrementPipeline;
use crate::data_interface::model_impact::{
    AttributeEffect, OperationImpact, attribute_is_reference, classify_attribute_effect,
    classify_operation_impact, owner_change,
};
use crate::data_interface::model_type_scope;
use crate::data_interface::model_update_plan::{ModelUpdatePlan, ModelWorkAction, ModelWorkItem};
use crate::data_interface::node_generate_ingest::{
    NodeEnqueueLedger, NodeEnqueueOutcome, Reason as IngestReason,
};
use crate::data_interface::project_paths::resolve_project_root;
use crate::data_interface::rigid_motion::{TransformAnchorWire, TransformUnit};
use crate::data_interface::sesno_range::{COLD_START_DB_TYPES, SesnoRangeResolver};
use crate::data_interface::tidb_manager::AiosDBManager;
use crate::data_interface::update_scope::UpdateScope;

use super::{BaselineNodeRow, DbnumPreview, Exclusion, MAX_ANCESTOR_DEPTH, configured_delivery_unit_types, emit, resolve_delivery_unit_types};

/// One incoming element operation kind within a session (drops `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncomingKind {
    Add,
    Modify,
    Delete,
}

impl IncomingKind {
    pub(crate) fn from_op(op: &EleOperationData) -> Option<Self> {
        match &op.detail {
            EleOperationDetail::Add(_) => Some(Self::Add),
            EleOperationDetail::Modified(_) => Some(Self::Modify),
            EleOperationDetail::Deleted => Some(Self::Delete),
            EleOperationDetail::None => None,
        }
    }
}

/// Net operation for one `refno` after merging all its ops across the whole
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetOp {
    Added,
    Modified,
    Deleted,
    /// Add-then-delete within the window: no net model change (session detail
    Cancelled,
}

/// Fold one incoming op into the running net op for a `refno` (pure).
pub fn fold_net_op(prev: Option<NetOp>, incoming: IncomingKind) -> NetOp {
    use IncomingKind::*;
    use NetOp::*;
    let Some(prev) = prev else {
        return match incoming {
            Add => Added,
            Modify => Modified,
            Delete => Deleted,
        };
    };
    match (prev, incoming) {
        (Added, Add) => Added,
        (Added, Modify) => Added,
        (Added, Delete) => Cancelled,
        (Modified, Add) => Modified,
        (Modified, Modify) => Modified,
        (Modified, Delete) => Deleted,
        (Deleted, Add) => Added,
        (Deleted, Modify) => Modified,
        (Deleted, Delete) => Deleted,
        (Cancelled, Add) => Added,
        (Cancelled, Modify) => Modified,
        (Cancelled, Delete) => Cancelled,
    }
}

/// Net change for one `refno` after merging the whole window.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetChange {
    pub refno: String,
    pub net: NetOp,
    /// `true` when this net change should trigger model (re)generation.
    pub model_affecting: bool,
}

/// Net change of one `refno` with its identity kept for graph resolution.
/// Internal richer form of [`NetChange`]: the delivery-unit rollup needs
/// the actual [`RefnoEnum`] to walk the ownership graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetChangeDetail {
    pub refno: RefnoEnum,
    pub net: NetOp,
    pub model_affecting: bool,
}

/// Merge per-session ops into per-`refno` net change details (ordered by `sesno`).
pub fn merge_net_change_details(
    range_eles: &std::collections::BTreeMap<u32, Vec<EleOperationData>>,
) -> Vec<NetChangeDetail> {
    merge_net_change_details_with(
        range_eles,
        crate::options::model_skip_metadata_only_changes(),
    )
}

/// Merge per-session ops into per-`refno` net change details (ordered by `sesno`).
/// [`classify_operation_impact`]; a cancelled element is never model-affecting.
/// `model_affecting` 报的是**执行侧会不会为它排模型工作**，所以它得跟着 direct 窗口
/// （`model_impact::attribute_is_metadata_only`）；门关上时规划器对任何一次属性变化都整根重算，
/// 旋钮可读（`model_skip_unread_attribute_changes` 已于 2026-09-17 退役）。
pub fn merge_net_change_details_with(
    range_eles: &std::collections::BTreeMap<u32, Vec<EleOperationData>>,
    metadata_gate: bool,
) -> Vec<NetChangeDetail> {
    // refno -> (net op, any contributing op affected the model)
    let mut acc: IndexMap<RefU64, (NetOp, bool)> = IndexMap::new();
    for ops in range_eles.values() {
        for op in ops {
            let Some(kind) = IncomingKind::from_op(op) else {
                continue;
            };
            let affected = match classify_operation_impact(op) {
                OperationImpact::Skip => !metadata_gate,
                OperationImpact::Regen | OperationImpact::TransformOnly => true,
            };
            match acc.get_mut(&op.refno) {
                Some(entry) => {
                    entry.0 = fold_net_op(Some(entry.0), kind);
                    entry.1 = entry.1 || affected;
                }
                None => {
                    acc.insert(op.refno, (fold_net_op(None, kind), affected));
                }
            }
        }
    }

    acc.into_iter()
        .map(|(refno, (net, any_affected))| NetChangeDetail {
            refno: RefnoEnum::from(refno),
            net,
            model_affecting: net != NetOp::Cancelled && any_affected,
        })
        .collect()
}

/// owner 链上溯的跳数上限。数据异常造出环时靠它收敛，取值与祖先预载的 9 跳预算
pub(crate) const DELETE_PROPAGATION_HOP_CAP: usize = 32;

/// 把删除沿 owner 链**往下**传：父没了，整支就是删除，历史会话里对子节点的修改
pub fn propagate_deletes_to_descendants(
    details: &mut [NetChangeDetail],
    owner_of: impl Fn(RefnoEnum) -> Option<RefnoEnum>,
) -> usize {
    // 后态里已经不存在的那些：`Deleted` 是删掉的，`Cancelled` 是窗口内建了又删的，
    let gone: HashSet<RefnoEnum> = details
        .iter()
        .filter(|detail| matches!(detail.net, NetOp::Deleted | NetOp::Cancelled))
        .map(|detail| detail.refno)
        .collect();
    if gone.is_empty() {
        return 0;
    }

    let mut changed = 0;
    for detail in details.iter_mut() {
        if gone.contains(&detail.refno) {
            continue;
        }
        let mut cursor = detail.refno;
        for _ in 0..DELETE_PROPAGATION_HOP_CAP {
            let Some(owner) = owner_of(cursor) else {
                break;
            };
            if gone.contains(&owner) {
                let folded = fold_net_op(Some(detail.net), IncomingKind::Delete);
                if folded != detail.net {
                    detail.net = folded;
                    // 删除不需要「这次改动影响不影响模型」那套判断：要做的事情是
                    detail.model_affecting = folded == NetOp::Deleted;
                    changed += 1;
                }
                break;
            }
            cursor = owner;
        }
    }
    changed
}

/// Serializable form of [`merge_net_change_details`] (kept for API stability).
pub fn merge_net_changes(
    range_eles: &std::collections::BTreeMap<u32, Vec<EleOperationData>>,
) -> Vec<NetChange> {
    merge_net_change_details(range_eles)
        .into_iter()
        .map(|d| NetChange {
            refno: d.refno.to_pdms_str(),
            net: d.net,
            model_affecting: d.model_affecting,
        })
        .collect()
}

// Minimal delivery unit resolution (spec §最小交付单元, plan 阶段 3)

/// One affected minimal delivery unit (spec §预览结构).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryUnitSummary {
    /// Delivery-unit root as `a/b` pdms string.
    pub root_refno: String,
    /// Matched delivery type (`BRAN`/`HANG`/…).
    pub noun: String,
    pub name: String,
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
    /// Elements that moved into / out of this unit within the window.
    pub moved_in: u32,
    pub moved_out: u32,
    /// Reverse-cascade hits (ADR-003 workflow B): a change ELSEWHERE (a shared
    /// catalogue/spec element or a connected element such as a NOZZ) whose
    /// though nothing inside it changed directly. Deduped by referrer.
    #[serde(default)]
    pub cascaded: u32,
    /// Deduped changes mapped here that trigger model (re)generation.
    pub model_affecting: u32,
    /// `true` when the execute phase will (re)generate this unit.
    pub will_generate: bool,
    /// 这个单元自己没变，是**祖先动了**：某个属主的纯位姿变更让它的隐含直管段作废，
    #[serde(default)]
    pub owner_moved: bool,
    /// Delivery-unit root's OWNER (parent) in the PRE-update state (`a/b`), if
    #[serde(default)]
    pub old_owner: Option<String>,
    /// Delivery-unit root's OWNER (parent) in the POST-update state (`a/b`), if
    #[serde(default)]
    pub new_owner: Option<String>,
}

/// Net change statistics grouped by the nearest owning ZONE. ZONE is a
/// reporting bucket only; it never becomes an incremental data boundary or a
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ZoneSummary {
    /// Empty for the explicit "ZONE 归属未知" bucket.
    pub zone_refno: String,
    pub name: String,
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
    pub moved_in: u32,
    pub moved_out: u32,
    pub model_affecting: u32,
    /// Affected model roots belonging to this ZONE in either the pre- or
    pub units: Vec<DeliveryUnitSummary>,
}

/// Net change statistics grouped by the nearest owning SITE（ADR-020 第 1 项，
/// S2-G 预览树的顶层语言）。与 [`ZoneSummary`] 同一套分桶引擎：SITE 是选取入口
/// 与报告口径，**不是执行范围**——执行边界仍是（dbnum, 会话号区间）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SiteSummary {
    /// Empty for the explicit "SITE 归属未知" bucket（解析不出 SITE 祖先的变化）.
    pub site_refno: String,
    pub name: String,
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
    pub moved_in: u32,
    pub moved_out: u32,
    pub model_affecting: u32,
    /// Affected model roots belonging to this SITE in either the pre- or
    pub units: Vec<DeliveryUnitSummary>,
}

/// One node of the ownership graph used for delivery-unit resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnerNode {
    /// `None` ends the chain (top element or owner not recorded).
    pub owner: Option<RefnoEnum>,
    pub noun: String,
    pub name: String,
}

/// Pre/post ownership snapshot for the pending window.
/// OWNER coverage graph from the window ops: the post-update owner/noun of every
#[derive(Debug, Clone, Default)]
pub struct OwnershipSnapshot {
    pub base: HashMap<RefnoEnum, OwnerNode>,
    pub overlay: HashMap<RefnoEnum, OwnerNode>,
    pub deleted_post: HashSet<RefnoEnum>,
    /// ADR-003 reverse-reference index: `referenced_refno → [referrer_refnos]`,
    /// the reversal of forward reference attributes (`SPRE`/`CATR`/`HREF`/`TREF`/
    pub ref_reversal: HashMap<RefnoEnum, Vec<RefnoEnum>>,
}

impl OwnershipSnapshot {
    /// Node visible in the pre (`post = false`) or post (`post = true`) state.
    pub fn node(&self, refno: RefnoEnum, post: bool) -> Option<&OwnerNode> {
        if post {
            if self.deleted_post.contains(&refno) {
                return None;
            }
            if let Some(node) = self.overlay.get(&refno) {
                return Some(node);
            }
        }
        self.base.get(&refno)
    }
}

/// 核对表 R2：元素自身或任一祖先是 XGEOMETRY 时，core 一律不让它进局部更新
pub fn under_xgeometry(snap: &OwnershipSnapshot, refno: RefnoEnum, post: bool) -> bool {
    resolve_report_ancestor(snap, refno, post, "XGEOM").is_some()
}

/// `candidates` 里被 XGEOMETRY 门挡下的那些（[`under_xgeometry`]）。
pub fn xgeometry_gates(
    snap: &OwnershipSnapshot,
    candidates: &HashSet<RefnoEnum>,
) -> HashSet<RefnoEnum> {
    candidates
        .iter()
        .copied()
        .filter(|&refno| {
            match (
                snap.node(refno, false).is_some(),
                snap.node(refno, true).is_some(),
            ) {
                (false, true) => under_xgeometry(snap, refno, true),
                (true, false) => under_xgeometry(snap, refno, false),
                (true, true) => {
                    under_xgeometry(snap, refno, false) && under_xgeometry(snap, refno, true)
                }
                (false, false) => false,
            }
        })
        .collect()
}

/// Nearest self-or-ancestor whose noun equals `noun`（报告分桶用，大小写不敏感）。
pub(crate) fn resolve_report_ancestor(
    snap: &OwnershipSnapshot,
    refno: RefnoEnum,
    post: bool,
    noun: &str,
) -> Option<(RefnoEnum, String)> {
    let mut cur = refno;
    let mut seen = HashSet::new();
    for _ in 0..MAX_ANCESTOR_DEPTH {
        if !seen.insert(cur) {
            return None;
        }
        let node = snap.node(cur, post)?;
        if node.noun.trim().eq_ignore_ascii_case(noun) {
            return Some((cur, node.name.clone()));
        }
        match node.owner {
            Some(owner) if owner != cur => cur = owner,
            _ => return None,
        }
    }
    None
}

/// 报告分桶的中间形态：ZONE 与 SITE 共用同一套引擎（ADR-020「`ZoneSummary`
#[derive(Default)]
pub(crate) struct ReportBucket {
    pub(crate) refno: String,
    pub(crate) name: String,
    pub(crate) added: u32,
    pub(crate) modified: u32,
    pub(crate) deleted: u32,
    pub(crate) moved_in: u32,
    pub(crate) moved_out: u32,
    pub(crate) model_affecting: u32,
    pub(crate) units: Vec<DeliveryUnitSummary>,
    pub(crate) unit_roots: HashSet<String>,
}

pub(crate) fn bucket_key(bucket: &Option<(RefnoEnum, String)>) -> String {
    bucket
        .as_ref()
        .map(|(refno, _)| refno.to_pdms_str())
        .unwrap_or_default()
}

pub(crate) fn bucket_accumulator<'a>(
    buckets: &'a mut BTreeMap<String, ReportBucket>,
    bucket: Option<(RefnoEnum, String)>,
    unknown_label: &str,
) -> &'a mut ReportBucket {
    let key = bucket_key(&bucket);
    buckets.entry(key.clone()).or_insert_with(|| ReportBucket {
        refno: key,
        name: bucket
            .map(|(_, name)| name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| unknown_label.to_string()),
        ..Default::default()
    })
}

/// Pure per-noun report rollup. Counts are deduplicated net changes over the
/// Buckets are keyed / sorted by the ancestor's pdms refno string; the empty
pub(crate) fn build_report_rollup(
    snap: &OwnershipSnapshot,
    details: &[NetChangeDetail],
    units: &[DeliveryUnitSummary],
    noun: &str,
    unknown_label: &str,
) -> Vec<ReportBucket> {
    let mut buckets: BTreeMap<String, ReportBucket> = BTreeMap::new();

    for change in details {
        if change.net == NetOp::Cancelled {
            continue;
        }
        let old_bucket = resolve_report_ancestor(snap, change.refno, false, noun);
        let new_bucket = resolve_report_ancestor(snap, change.refno, true, noun);
        match change.net {
            NetOp::Added => {
                let acc = bucket_accumulator(&mut buckets, new_bucket, unknown_label);
                acc.added += 1;
                acc.model_affecting += u32::from(change.model_affecting);
            }
            NetOp::Deleted => {
                let acc = bucket_accumulator(&mut buckets, old_bucket, unknown_label);
                acc.deleted += 1;
                acc.model_affecting += u32::from(change.model_affecting);
            }
            NetOp::Modified if bucket_key(&old_bucket) == bucket_key(&new_bucket) => {
                let acc =
                    bucket_accumulator(&mut buckets, new_bucket.or(old_bucket), unknown_label);
                acc.modified += 1;
                acc.model_affecting += u32::from(change.model_affecting);
            }
            NetOp::Modified => {
                let old = bucket_accumulator(&mut buckets, old_bucket, unknown_label);
                old.modified += 1;
                old.moved_out += 1;
                old.model_affecting += u32::from(change.model_affecting);
                let new = bucket_accumulator(&mut buckets, new_bucket, unknown_label);
                new.modified += 1;
                new.moved_in += 1;
                new.model_affecting += u32::from(change.model_affecting);
            }
            NetOp::Cancelled => {}
        }
    }

    for unit in units {
        let root = RefnoEnum::from(unit.root_refno.as_str());
        let mut unit_buckets = vec![
            resolve_report_ancestor(snap, root, false, noun),
            resolve_report_ancestor(snap, root, true, noun),
        ];
        unit_buckets.sort_by_key(bucket_key);
        unit_buckets.dedup_by_key(|bucket| bucket_key(bucket));
        for bucket in unit_buckets {
            let acc = bucket_accumulator(&mut buckets, bucket, unknown_label);
            if acc.unit_roots.insert(unit.root_refno.clone()) {
                acc.units.push(unit.clone());
            }
        }
    }

    buckets
        .into_values()
        .map(|mut acc| {
            acc.units.sort_by(|a, b| a.root_refno.cmp(&b.root_refno));
            acc
        })
        .collect()
}

/// Pure ZONE report rollup. Counts are deduplicated net changes over the fixed
pub fn build_zone_rollup(
    snap: &OwnershipSnapshot,
    details: &[NetChangeDetail],
    units: &[DeliveryUnitSummary],
) -> Vec<ZoneSummary> {
    build_report_rollup(snap, details, units, "ZONE", "ZONE 归属未知")
        .into_iter()
        .map(|bucket| ZoneSummary {
            zone_refno: bucket.refno,
            name: bucket.name,
            added: bucket.added,
            modified: bucket.modified,
            deleted: bucket.deleted,
            moved_in: bucket.moved_in,
            moved_out: bucket.moved_out,
            model_affecting: bucket.model_affecting,
            units: bucket.units,
        })
        .collect()
}

/// Pure SITE report rollup（ADR-020 第 1 项）——与 ZONE 同引擎，只换名词与
pub fn build_site_rollup(
    snap: &OwnershipSnapshot,
    details: &[NetChangeDetail],
    units: &[DeliveryUnitSummary],
) -> Vec<SiteSummary> {
    build_report_rollup(snap, details, units, "SITE", "SITE 归属未知")
        .into_iter()
        .map(|bucket| SiteSummary {
            site_refno: bucket.refno,
            name: bucket.name,
            added: bucket.added,
            modified: bucket.modified,
            deleted: bucket.deleted,
            moved_in: bucket.moved_in,
            moved_out: bucket.moved_out,
            model_affecting: bucket.model_affecting,
            units: bucket.units,
        })
        .collect()
}

/// Nearest self-or-ancestor whose noun is one of `unit_types` (upper-cased set
/// from [`resolve_delivery_unit_types`]). Walking bottom-up guarantees nested
/// `None` when nothing matches before the chain ends.
pub fn resolve_delivery_unit(
    snap: &OwnershipSnapshot,
    refno: RefnoEnum,
    unit_types: &[String],
    post: bool,
) -> Option<(RefnoEnum, String, String)> {
    let mut cur = refno;
    let mut seen: HashSet<RefnoEnum> = HashSet::new();
    for _ in 0..MAX_ANCESTOR_DEPTH {
        if !seen.insert(cur) {
            return None;
        }
        let node = snap.node(cur, post)?;
        let noun = node.noun.trim().to_ascii_uppercase();
        if unit_types.iter().any(|t| t == &noun) {
            return Some((cur, noun, node.name.clone()));
        }
        match node.owner {
            Some(owner) if owner != cur => cur = owner,
            _ => return None,
        }
    }
    None
}

/// A resolved delivery unit for one change in one state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedUnit {
    pub root: RefnoEnum,
    pub noun: String,
    pub name: String,
    pub kind: crate::data_interface::generation_root::GenerationRootKind,
}

/// Resolve the minimal delivery unit of one change in one state.
/// `None` means no delivery-unit ancestor matched (the change sits above every
/// delivery unit, or the ownership chain is broken) — the model-generation skip
pub fn resolve_change_unit(
    snap: &OwnershipSnapshot,
    refno: RefnoEnum,
    unit_types: &[String],
    post: bool,
) -> Option<ResolvedUnit> {
    crate::data_interface::generation_root::resolve_element_generation_root(
        refno,
        unit_types,
        |candidate| {
            snap.node(candidate, post).map(|node| {
                crate::data_interface::generation_root::GenerationNode {
                    owner: node.owner,
                    noun: node.noun.clone(),
                    name: node.name.clone(),
                }
            })
        },
    )
    .map(|root| ResolvedUnit {
        root: root.root,
        noun: root.noun,
        name: root.name,
        kind: root.kind,
    })
}

pub(crate) fn direct_root_allowed(
    snap: &OwnershipSnapshot,
    change: &NetChangeDetail,
    unit: &ResolvedUnit,
) -> bool {
    use crate::data_interface::generation_root::GenerationRootKind;

    // A changed catalogue/spec normal root is only an intermediate when it has
    // itself. Ordinary normal-granularity design roots still run directly.
    unit.kind == GenerationRootKind::DeliveryUnit
        || snap
            .ref_reversal
            .get(&change.refno)
            .map_or(true, Vec::is_empty)
}

pub(crate) fn valid_refno(refno: RefnoEnum) -> Option<RefnoEnum> {
    refno.is_valid().then_some(refno)
}

/// Build the post-state OWNER coverage graph + net-deleted set from the pending
pub fn build_owner_overlay(
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
) -> (HashMap<RefnoEnum, OwnerNode>, HashSet<RefnoEnum>) {
    let mut overlay: HashMap<RefnoEnum, OwnerNode> = HashMap::new();
    let mut deleted: HashSet<RefnoEnum> = HashSet::new();

    for ops in range_eles.values() {
        for op in ops {
            let refno = RefnoEnum::from(op.refno);
            match &op.detail {
                EleOperationDetail::Add(ele) => {
                    deleted.remove(&refno);
                    let owner = valid_refno(RefnoEnum::from(ele.owner))
                        .or_else(|| valid_refno(ele.att_map().get_owner()));
                    overlay.insert(
                        refno,
                        OwnerNode {
                            owner,
                            noun: ele.att_map().get_type(),
                            name: ele.name.clone(),
                        },
                    );
                }
                EleOperationDetail::Modified(modified) => {
                    deleted.remove(&refno);
                    // Post owner: prefer the element's own current data, then an
                    let (_, new_owner) = owner_change(op);
                    let owner = valid_refno(RefnoEnum::from(modified.current_data.owner))
                        .or(new_owner)
                        .or_else(|| valid_refno(modified.current_data.att_map().get_owner()));
                    if let Some(owner) = owner {
                        overlay.insert(
                            refno,
                            OwnerNode {
                                owner: Some(owner),
                                noun: modified.noun.clone(),
                                name: modified.current_data.name.clone(),
                            },
                        );
                    }
                }
                EleOperationDetail::Deleted => {
                    overlay.remove(&refno);
                    deleted.insert(refno);
                }
                EleOperationDetail::None => {}
            }
        }
    }

    (overlay, deleted)
}

// ADR-003 workflow B1: forward-reference reversal (reverse-cascade index build)
// Pure core only. The persist path (increment_pipeline) will call

/// Every element refno one attribute value points at (single ref or ref-list).
pub(crate) fn value_ref_targets(value: &NamedAttrValue) -> Vec<RefnoEnum> {
    match value {
        NamedAttrValue::RefU64Type(r) => vec![RefnoEnum::from(*r)],
        NamedAttrValue::RefnoEnumType(r) => vec![*r],
        NamedAttrValue::RefU64Array(arr) => arr.iter().copied().collect(),
        _ => Vec::new(),
    }
}

/// 建边资格：该属性携带的 element 引用是否写入反向索引。
pub(crate) fn reference_edge_eligible(name: &str) -> bool {
    if attribute_is_reference(name) {
        return crate::data_interface::model_impact::normalize_attribute_name(name) != "OWNER";
    }
    classify_attribute_effect(name) == AttributeEffect::DependencyCascade
}

/// Post-state reversible element references of one attr map (deduped,
/// self-excluded, valid only).
pub fn reference_cascade_targets(att: &NamedAttrMap, referrer: RefnoEnum) -> Vec<RefnoEnum> {
    let mut out: Vec<RefnoEnum> = Vec::new();
    for (name, value) in att.map.iter() {
        if !reference_edge_eligible(name) {
            continue;
        }
        for target in value_ref_targets(value) {
            if target.is_valid() && target != referrer && !out.contains(&target) {
                out.push(target);
            }
        }
    }
    out
}

/// One changed element's contribution to the ADR-003 reverse-reference index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReverseRefEdges {
    /// The changed element that carries the forward references (the referrer).
    pub referrer: RefnoEnum,
    /// Post-state referenced targets — the elements this referrer points at
    pub referenced: Vec<RefnoEnum>,
    /// `true` when the referrer was deleted → drop all its outgoing edges.
    pub purge: bool,
}

/// Extract the reverse-reference edges from one element operation (ADR-003 B1, pure).
/// referrer's outgoing edges; None is a no-op. The DB adapter turns each edge
pub fn extract_reverse_ref_edges(op: &EleOperationData) -> ReverseRefEdges {
    let referrer = RefnoEnum::from(op.refno);
    let referenced = match &op.detail {
        EleOperationDetail::Add(ele) => reference_cascade_targets(ele.att_map(), referrer),
        EleOperationDetail::Modified(m) => {
            reference_cascade_targets(m.current_data.att_map(), referrer)
        }
        EleOperationDetail::Deleted | EleOperationDetail::None => Vec::new(),
    };
    ReverseRefEdges {
        referrer,
        referenced,
        purge: matches!(op.detail, EleOperationDetail::Deleted),
    }
}

/// One `referrer → referenced` graph edge, keyed by a deterministic composite id
/// so re-emitting the same edge is idempotent. Same shape as the `pe_owner`
/// edges written by `cata_closure` / `ele_ops::pe_owner_edge`.
pub(crate) fn render_ref_rev_edge(referrer: &str, referenced: RefnoEnum) -> String {
    let referenced = referenced.to_pe_key();
    format!("{{ id: ref_rev:[{referrer}, {referenced}], in: {referrer}, out: {referenced} }}")
}

/// Render the per-window reverse-index maintenance statements (ADR-003 B1-emit, pure).
/// `ref_rev` is a graph edge table (`in` = referrer, `out` = referenced), so per
/// changed element (skipping `None`) `DELETE <ele>->ref_rev` clears its stale
/// 前面，整窗口的边攒成一条 `INSERT RELATION IGNORE INTO ref_rev [..]`**——边 id 是
/// block the data batch or the applied watermark (a missing edge only means a
/// possibly-missed cascade, self-healed on the next touch or a full rebuild).
pub fn build_reverse_index_statements(
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
) -> Vec<String> {
    let mut stmts = Vec::new();
    let mut rows = Vec::new();
    for ops in range_eles.values() {
        for op in ops {
            if matches!(op.detail, EleOperationDetail::None) {
                continue; // a no-op must not touch the element's edges
            }
            let edges = extract_reverse_ref_edges(op);
            let referrer = edges.referrer.to_pe_key();
            stmts.push(format!("DELETE {referrer}->ref_rev;"));
            if edges.purge || edges.referenced.is_empty() {
                continue; // deleted, or genuinely no references now → cleared only
            }
            rows.extend(
                edges
                    .referenced
                    .iter()
                    .map(|t| render_ref_rev_edge(&referrer, *t)),
            );
        }
    }
    // 一条语句最多这么多边：整窗口几万条边攒成一条会是 MB 级报文，按 2000 一条切、仍是批量。
    const REF_REV_ROWS_PER_INSERT: usize = 2000;
    for chunk in rows.chunks(REF_REV_ROWS_PER_INSERT) {
        stmts.push(format!(
            "INSERT RELATION IGNORE INTO ref_rev [{}];",
            chunk.join(", ")
        ));
    }
    stmts
}

/// Result of a full `ref_rev` rebuild from the current live `pe → noun-table`
/// records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReverseIndexRebuildReport {
    /// Non-deleted `pe` rows captured at rebuild start.
    pub candidate_elements: usize,
    /// Noun-table rows whose `REFNO` points at an absent common `pe` row.
    pub orphan_noun_elements: usize,
    /// Noun-table attribute records successfully loaded.
    pub scanned_elements: usize,
    /// Elements which contributed at least one dependency edge.
    pub indexed_referrers: usize,
    /// Total deduplicated `(referrer, referenced)` edges installed.
    pub inserted_edges: usize,
}

/// Extract all reverse-reference rows represented by complete current-state
/// attribute maps. This is the pure seam shared by the live full rebuild and
pub fn collect_reverse_index_rows<'a>(
    attmaps: impl IntoIterator<Item = &'a NamedAttrMap>,
) -> Vec<(RefnoEnum, RefnoEnum)> {
    let mut rows = Vec::new();
    for att in attmaps {
        let Some(referrer) = att.get_refno().filter(|r| r.is_valid()) else {
            continue;
        };
        rows.extend(
            reference_cascade_targets(att, referrer)
                .into_iter()
                .map(|referenced| (referrer, referenced)),
        );
    }
    rows
}

/// Staging rows are plain `{ in, out }` records: a staging table cannot hold
pub(crate) fn render_reverse_index_insert(table: &str, rows: &[(RefnoEnum, RefnoEnum)]) -> String {
    let values = rows
        .iter()
        .map(|(referrer, referenced)| {
            format!(
                "{{ in: {}, out: {} }}",
                referrer.to_pe_key(),
                referenced.to_pe_key()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    // `RETURN NONE` 与最终 swap 同一个理由：`INSERT` 默认把插入的每一行回给客户端。
    // 重建要写 61 万条边，不关掉就是一路往客户端回传几十 MB 的无人读取的响应。
    format!("INSERT INTO {table} [{values}] RETURN NONE;")
}

fn thing_to_ref_attr(record: Thing) -> NamedAttrValue {
    if matches!(record.id, surrealdb::sql::Id::Array(_)) {
        NamedAttrValue::RefnoEnumType(record.into())
    } else {
        NamedAttrValue::RefU64Type(record.into())
    }
}

pub(crate) fn decode_reverse_index_attmaps(value: surrealdb::Value) -> anyhow::Result<Vec<NamedAttrMap>> {
    use surrealdb::sql::Value as SurlValue;

    let values: Vec<SurlValue> = value
        .into_inner()
        .try_into()
        .map_err(|e| anyhow::anyhow!("expand reverse-index attribute rows failed: {e}"))?;
    let mut out = Vec::with_capacity(values.len());
    for item in values {
        let SurlValue::Object(obj) = item else {
            continue;
        };
        let mut map = BTreeMap::new();
        for (key, val) in obj.0 {
            match val {
                SurlValue::Thing(record) => {
                    map.insert(key, thing_to_ref_attr(record));
                }
                SurlValue::Array(items) => {
                    let refs: Vec<RefnoEnum> = items
                        .0
                        .into_iter()
                        .filter_map(|entry| match entry {
                            SurlValue::Thing(record) => Some(RefnoEnum::from(record)),
                            _ => None,
                        })
                        .collect();
                    if !refs.is_empty() {
                        map.insert(key, NamedAttrValue::RefU64Array(refs));
                    }
                }
                SurlValue::Strand(text) if key == "TYPE" => {
                    map.insert(key, NamedAttrValue::StringType(text.to_string()));
                }
                _ => {}
            }
        }
        out.push(NamedAttrMap { map });
    }
    Ok(out)
}

pub(crate) async fn insert_reverse_index_stage_rows(
    table: &str,
    rows: &[(RefnoEnum, RefnoEnum)],
    chunk_size: usize,
) -> anyhow::Result<()> {
    for edge_chunk in rows.chunks(chunk_size) {
        if edge_chunk.is_empty() {
            continue;
        }
        SUL_DB
            .query(render_reverse_index_insert(table, edge_chunk))
            .await
            .map_err(|e| anyhow::anyhow!("write reverse-index staging chunk failed: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("write reverse-index staging statement failed: {e}"))?;
    }
    Ok(())
}

/// 只重建这批引用者的出向 `ref_rev` 边——增量维护失败后的定点修复。
/// 形状与 [`build_reverse_index_statements`] 一致：先按元素自身的邻接清掉旧的出向边，
pub async fn repair_reverse_index_for(referrers: &[RefnoEnum]) -> anyhow::Result<()> {
    const CHUNK: usize = 500;
    for chunk in referrers.chunks(CHUNK) {
        let deletes = chunk
            .iter()
            .map(|referrer| format!("DELETE {}->ref_rev;", referrer.to_pe_key()))
            .collect::<Vec<_>>()
            .join("\n");
        SUL_DB
            .query(deletes)
            .await
            .map_err(|e| anyhow::anyhow!("清理待修复引用者的旧边失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("清理待修复引用者的旧边语句失败: {e}"))?;

        let ids = chunk
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(", ");
        let mut response = SUL_DB
            .query(format!("SELECT VALUE refno.* FROM [{ids}] WHERE !deleted;"))
            .await
            .map_err(|e| anyhow::anyhow!("读取待修复引用者的当前属性失败: {e}"))?;
        let value: surrealdb::Value = response
            .take(0)
            .map_err(|e| anyhow::anyhow!("解码待修复引用者的当前属性失败: {e}"))?;
        let rows = collect_reverse_index_rows(&decode_reverse_index_attmaps(value)?);
        if rows.is_empty() {
            continue;
        }

        let values = rows
            .iter()
            .map(|(referrer, referenced)| render_ref_rev_edge(&referrer.to_pe_key(), *referenced))
            .collect::<Vec<_>>()
            .join(", ");
        SUL_DB
            .query(format!("INSERT RELATION INTO ref_rev [{values}];"))
            .await
            .map_err(|e| anyhow::anyhow!("重建引用者的出向边失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("重建引用者的出向边语句失败: {e}"))?;
    }
    Ok(())
}

/// Rebuild the complete reverse-reference index from all current, non-deleted
/// This is intentionally an explicit service operation rather than part of the
/// changes remain covered by [`build_reverse_index_statements`].
pub async fn rebuild_reverse_index() -> anyhow::Result<ReverseIndexRebuildReport> {
    const STAGE_TABLE: &str = "ref_rev_rebuild";
    // 200 而不是 500：每批 `SELECT VALUE refno.*` 的响应在真库上约 120 KB（500 条），
    // WebSocket 客户端累计到第 97 批左右就撞 `receiving from an empty and closed
    const READ_CHUNK: usize = 200;
    const WRITE_CHUNK: usize = 500;

    SUL_DB
        .query(format!("DELETE {STAGE_TABLE};"))
        .await
        .map_err(|e| anyhow::anyhow!("clear reverse-index staging table failed: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("clear reverse-index staging statement failed: {e}"))?;

    let build_result = async {
        // Snapshot the source ids first. Chunked direct-record reads avoid both
        // a giant websocket response and unstable OFFSET pagination.
        let mut response = SUL_DB
            .query("SELECT VALUE id FROM pe WHERE !deleted;")
            .await
            .map_err(|e| anyhow::anyhow!("load reverse-index source ids failed: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("load reverse-index source ids statement failed: {e}"))?;
        let source_ids = response
            .take::<Vec<surrealdb::sql::Thing>>(0)
            .map_err(|e| anyhow::anyhow!("decode reverse-index source ids failed: {e}"))?;
        let source_ids = source_ids
            .into_iter()
            .map(pe_thing_to_refno)
            .collect::<anyhow::Result<Vec<_>>>()?;

        let mut scanned_elements = 0usize;
        let mut orphan_noun_elements = 0usize;
        let mut indexed_referrer_ids = HashSet::new();
        let mut seen_edges = HashSet::new();
        let mut inserted_edges = 0usize;

        for id_chunk in source_ids.chunks(READ_CHUNK) {
            let ids = id_chunk
                .iter()
                .map(RefnoEnum::to_pe_key)
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("SELECT VALUE refno.* FROM [{ids}];");
            let mut response = SUL_DB
                .query(&sql)
                .await
                .map_err(|e| anyhow::anyhow!("load reverse-index attribute chunk failed: {e}"))?;
            let value: surrealdb::Value = response
                .take(0)
                .map_err(|e| anyhow::anyhow!("decode reverse-index attribute chunk failed: {e}"))?;
            let attmaps = decode_reverse_index_attmaps(value)?;
            scanned_elements += attmaps.len();

            let rows = collect_reverse_index_rows(&attmaps)
                .into_iter()
                .filter(|edge| seen_edges.insert(*edge))
                .collect::<Vec<_>>();
            indexed_referrer_ids.extend(rows.iter().map(|(referrer, _)| *referrer));
            inserted_edges += rows.len();
            insert_reverse_index_stage_rows(STAGE_TABLE, &rows, WRITE_CHUNK).await?;
        }

        // Some implicit/structural members exist only in their noun table while
        // their common `pe` row is absent. Scan actual SurrealDB noun tables as
        // a supplement; otherwise genuine consumers such as 11 of the 72 DAMP
        let nouns = crate::data_interface::fast_delete::noun_tables_on(&SUL_DB).await?;
        for noun in nouns {
            if noun == "ATT_UDA" {
                continue;
            }
            let mut start = 0usize;
            loop {
                let sql = format!(
                    "SELECT * FROM {noun} \
                     WHERE type::is::record(REFNO) AND !record::exists(REFNO) \
                     LIMIT {READ_CHUNK} START {start};"
                );
                let mut response = SUL_DB.query(&sql).await.map_err(|e| {
                    anyhow::anyhow!("load orphan noun rows from {noun} failed: {e}")
                })?;
                let value: surrealdb::Value = response.take(0).map_err(|e| {
                    anyhow::anyhow!("decode orphan noun rows from {noun} failed: {e}")
                })?;
                let attmaps = decode_reverse_index_attmaps(value)?;
                if attmaps.is_empty() {
                    break;
                }
                let count = attmaps.len();
                orphan_noun_elements += count;
                scanned_elements += count;
                let rows = collect_reverse_index_rows(&attmaps)
                    .into_iter()
                    .filter(|edge| seen_edges.insert(*edge))
                    .collect::<Vec<_>>();
                indexed_referrer_ids.extend(rows.iter().map(|(referrer, _)| *referrer));
                inserted_edges += rows.len();
                insert_reverse_index_stage_rows(STAGE_TABLE, &rows, WRITE_CHUNK).await?;
                start += count;
            }
        }

        // The composite `ref_rev:[in, out]` id makes the swap deduplicate by
        // `RETURN NONE` 不能省：`INSERT RELATION ... (SELECT ...)` 默认把插入的每一行
        // 客户端却先在 WebSocket 上撞 `receiving from an empty and closed channel`，
        // 610605 行、SPCO 23274_295504 的 75 个引用者全在）。实测 20000 行 2021 KB
        let swap_sql = format!(
            "BEGIN TRANSACTION;\n\
             DELETE ref_rev;\n\
             INSERT RELATION INTO ref_rev \
                 (SELECT type::thing('ref_rev', [in, out]) AS id, in, out FROM {STAGE_TABLE}) \
                 RETURN NONE;\n\
             DELETE {STAGE_TABLE};\n\
             COMMIT TRANSACTION;\n\
             REMOVE INDEX IF EXISTS ref_rev_unique ON TABLE ref_rev;\n\
             REMOVE INDEX IF EXISTS ref_rev_by_referenced ON TABLE ref_rev;\n\
             REMOVE INDEX IF EXISTS ref_rev_by_referrer ON TABLE ref_rev;"
        );
        SUL_DB
            .query(swap_sql)
            .await
            .map_err(|e| anyhow::anyhow!("swap rebuilt reverse index failed: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("swap rebuilt reverse index statement failed: {e}"))?;

        Ok::<_, anyhow::Error>(ReverseIndexRebuildReport {
            candidate_elements: source_ids.len(),
            orphan_noun_elements,
            scanned_elements,
            indexed_referrers: indexed_referrer_ids.len(),
            inserted_edges,
        })
    }
    .await;

    if build_result.is_err() {
        // Best-effort cleanup only; the live table was never touched unless the
        let _ = SUL_DB.query(format!("DELETE {STAGE_TABLE};")).await;
    }
    build_result
}

/// Assemble the `referenced → [referrers]` index consumed by [`build_unit_rollup`]
pub fn assemble_ref_reversal(
    rows: &[(RefnoEnum, RefnoEnum)],
) -> HashMap<RefnoEnum, Vec<RefnoEnum>> {
    let mut map: HashMap<RefnoEnum, Vec<RefnoEnum>> = HashMap::new();
    for &(referrer, referenced) in rows {
        let entry = map.entry(referenced).or_default();
        if !entry.contains(&referrer) {
            entry.push(referrer);
        }
    }
    map
}

/// Fetch the raw `(referrer, referenced)` edges whose `referenced` is one of
/// `seeds`, chunked so a wide window cannot build an oversized statement.
/// Walks the seeds' own incoming `ref_rev` adjacency (`<-ref_rev`) instead of
/// filtering the edge table, so the lookup cost follows the number of matching
/// edges rather than the table size. `array::flatten` is required because a
pub(crate) async fn fetch_ref_rev_edges_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    seeds: &HashSet<RefnoEnum>,
) -> anyhow::Result<Vec<(RefnoEnum, RefnoEnum)>> {
    #[derive(serde::Deserialize)]
    struct Row {
        #[serde(rename = "in")]
        referrer: Thing,
        #[serde(rename = "out")]
        referenced: Thing,
    }
    const QUERY_CHUNK: usize = 500;

    let ids = seeds
        .iter()
        .filter(|r| r.is_valid())
        .map(|r| r.to_pe_key())
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    for chunk in ids.chunks(QUERY_CHUNK) {
        let sql = format!(
            "SELECT in, out FROM array::flatten([{}]<-ref_rev);",
            chunk.join(", ")
        );
        let mut response = db.query(&sql).await?;
        let rows: Vec<Row> = response.take(0)?;
        for row in rows {
            edges.push((
                pe_thing_to_refno(row.referrer)?,
                pe_thing_to_refno(row.referenced)?,
            ));
        }
    }
    Ok(edges)
}

/// 生产侧的反查入口。**读透形态直接报错，不返回空集**（ADR-063 D3）。
/// 那一档不维护 `ref_rev`（`increment_pipeline` 跳过 `maintain_reverse_index`），查出来的
pub(crate) async fn fetch_ref_rev_edges(
    face: crate::options::DataFace,
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    seeds: &HashSet<RefnoEnum>,
) -> anyhow::Result<Vec<(RefnoEnum, RefnoEnum)>> {
    anyhow::ensure!(
        !face.is_read_through(),
        "ref_rev 在读透形态下不维护（ADR-063），不能当反向查询的源；反查请走文件引用表"
    );
    fetch_ref_rev_edges_on(db, seeds).await
}

/// Catalogue/spec reference chains (`TABITE→SPCO→SCOM→BRAN`) are only a few hops
pub(crate) const MAX_REVERSE_CASCADE_HOPS: usize = 8;

/// Stop expanding once this many distinct referrers are known, so one
pub(crate) const MAX_REVERSE_CASCADE_REFERRERS: usize = 50_000;

/// Drive the transitive reverse-reference load over an injectable edge fetcher.
/// Each round asks for the edges of the referrers discovered by the previous
/// (SPCO/SCOM) that carry no delivery unit of their own. `visited` makes cycles
pub(crate) async fn collect_ref_reversal_closure<F, Fut>(
    seeds: &HashSet<RefnoEnum>,
    fetch: F,
) -> anyhow::Result<HashMap<RefnoEnum, Vec<RefnoEnum>>>
where
    F: FnMut(HashSet<RefnoEnum>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Vec<(RefnoEnum, RefnoEnum)>>>,
{
    Ok(collect_ref_reversal_closure_with_limit(
        seeds,
        MAX_REVERSE_CASCADE_REFERRERS,
        Some(MAX_REVERSE_CASCADE_HOPS),
        fetch,
    )
    .await?
    .0)
}

pub(crate) async fn collect_ref_reversal_closure_with_limit<F, Fut>(
    seeds: &HashSet<RefnoEnum>,
    max_referrers: usize,
    max_hops: Option<usize>,
    mut fetch: F,
) -> anyhow::Result<(HashMap<RefnoEnum, Vec<RefnoEnum>>, bool)>
where
    F: FnMut(HashSet<RefnoEnum>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Vec<(RefnoEnum, RefnoEnum)>>>,
{
    let mut edges: Vec<(RefnoEnum, RefnoEnum)> = Vec::new();
    let mut visited: HashSet<RefnoEnum> = seeds.iter().copied().collect();
    let mut frontier: HashSet<RefnoEnum> = seeds.clone();
    let mut referrers = 0usize;
    let mut truncated = false;

    let mut hop = 0usize;
    while !frontier.is_empty() {
        if max_hops.is_some_and(|limit| hop >= limit) {
            truncated = true;
            log::warn!(
                "reverse cascade closure hit the hop cap; deeper referrers are not expanded"
            );
            break;
        }
        let hop_edges = fetch(std::mem::take(&mut frontier)).await?;
        for &(referrer, _) in &hop_edges {
            if visited.insert(referrer) {
                referrers += 1;
                frontier.insert(referrer);
            }
        }
        edges.extend(hop_edges);

        if referrers >= max_referrers {
            truncated = true;
            log::warn!(
                "reverse cascade closure hit the {max_referrers} referrer cap \
                 at hop {hop}; deeper referrers are not expanded"
            );
            break;
        }
        hop += 1;
    }

    Ok((assemble_ref_reversal(&edges), truncated))
}

/// Load the TRANSITIVE `referenced → [referrers]` closure for `seeds`.
pub(crate) async fn load_ref_reversal_closure_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    data_face: crate::options::DataFace,
    seeds: &HashSet<RefnoEnum>,
) -> anyhow::Result<(HashMap<RefnoEnum, Vec<RefnoEnum>>, bool)> {
    collect_ref_reversal_closure_with_limit(
        seeds,
        MAX_REVERSE_CASCADE_REFERRERS,
        Some(MAX_REVERSE_CASCADE_HOPS),
        |frontier| async move { fetch_ref_rev_edges(data_face, db, &frontier).await },
    )
    .await
}

/// Load the pre-update ownership chains for `seeds` from the ACTIVE Surreal
/// Walks `owner` links with memoization; a missing record simply ends its chain
pub(crate) async fn collect_base_graph<F, Fut>(
    seeds: HashSet<RefnoEnum>,
    mut fetch: F,
) -> anyhow::Result<HashMap<RefnoEnum, OwnerNode>>
where
    F: FnMut(HashSet<RefnoEnum>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<Vec<(RefnoEnum, OwnerNode)>>>,
{
    let mut base: HashMap<RefnoEnum, OwnerNode> = HashMap::new();
    let mut queried: HashSet<RefnoEnum> = HashSet::new();
    let mut frontier: HashSet<RefnoEnum> =
        seeds.into_iter().filter(|refno| refno.is_valid()).collect();

    while !frontier.is_empty() {
        let current = std::mem::take(&mut frontier)
            .into_iter()
            .filter(|refno| queried.insert(*refno))
            .collect::<HashSet<_>>();
        if current.is_empty() {
            break;
        }
        for (refno, node) in fetch(current).await? {
            if let Some(owner) = node.owner.filter(|owner| !queried.contains(owner)) {
                frontier.insert(owner);
            }
            base.insert(refno, node);
        }
    }

    Ok(base)
}

pub(crate) async fn fetch_base_graph_nodes_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    frontier: HashSet<RefnoEnum>,
) -> anyhow::Result<Vec<(RefnoEnum, OwnerNode)>> {
    const QUERY_CHUNK: usize = 500;
    let keys = frontier
        .into_iter()
        .filter(|refno| refno.is_valid())
        .map(|refno| refno.to_pe_key())
        .collect::<Vec<_>>();
    let mut nodes = Vec::new();

    for chunk in keys.chunks(QUERY_CHUNK) {
        let mut response = db
            .query(format!(
                "SELECT id, owner, noun, name FROM [{}] WHERE record::exists(id);",
                chunk.join(",")
            ))
            .await
            .map_err(|error| anyhow::anyhow!("读取 PE/OWNER 图失败: {error}"))?
            .check()
            .map_err(|error| anyhow::anyhow!("读取 PE/OWNER 图语句失败: {error}"))?;
        let rows = response
            .take::<Vec<BaselineNodeRow>>(0)
            .map_err(|error| anyhow::anyhow!("解码 PE/OWNER 图失败: {error}"))?;
        for row in rows {
            let refno = pe_thing_to_refno(row.id)?;
            let owner = row
                .owner
                .map(RefnoEnum::from)
                .filter(|owner| owner.is_valid() && *owner != refno);
            nodes.push((
                refno,
                OwnerNode {
                    owner,
                    noun: row.noun,
                    name: row.name,
                },
            ));
        }
    }
    Ok(nodes)
}

pub(crate) async fn fetch_base_graph_nodes(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    frontier: HashSet<RefnoEnum>,
) -> anyhow::Result<Vec<(RefnoEnum, OwnerNode)>> {
    fetch_base_graph_nodes_on(db, frontier).await
}

pub(crate) async fn load_base_graph(
    seeds: HashSet<RefnoEnum>,
) -> anyhow::Result<HashMap<RefnoEnum, OwnerNode>> {
    collect_base_graph(seeds, |frontier| fetch_base_graph_nodes(&SUL_DB, frontier)).await
}

/// 同 [`load_base_graph`]，走的是 `db` 那个库的 PE/OWNER 图。
pub(crate) async fn load_base_graph_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    seeds: HashSet<RefnoEnum>,
) -> anyhow::Result<HashMap<RefnoEnum, OwnerNode>> {
    collect_base_graph(seeds, |frontier| fetch_base_graph_nodes(db, frontier)).await
}

/// Delivery-unit accumulator (internal to [`build_unit_rollup`]).
pub(crate) struct UnitAccum {
    pub(crate) root: RefnoEnum,
    pub(crate) noun: String,
    pub(crate) name: String,
    pub(crate) added: u32,
    pub(crate) modified: u32,
    pub(crate) deleted: u32,
    pub(crate) moved_in: u32,
    pub(crate) moved_out: u32,
    pub(crate) cascaded: u32,
    pub(crate) model_affecting: u32,
    pub(crate) will_generate: bool,
}

impl UnitAccum {
    pub(crate) fn new(unit: &ResolvedUnit) -> Self {
        Self {
            root: unit.root,
            noun: unit.noun.clone(),
            name: unit.name.clone(),
            added: 0,
            modified: 0,
            deleted: 0,
            moved_in: 0,
            moved_out: 0,
            cascaded: 0,
            model_affecting: 0,
            will_generate: false,
        }
    }
}

/// Count one change against one delivery unit (deduped by root over the window).
pub(crate) fn touch_unit(
    units: &mut BTreeMap<String, UnitAccum>,
    unit: &ResolvedUnit,
    model_affecting: bool,
    bump: impl FnOnce(&mut UnitAccum),
) {
    let entry = units
        .entry(unit.root.to_pdms_str())
        .or_insert_with(|| UnitAccum::new(unit));
    bump(entry);
    if model_affecting {
        entry.model_affecting += 1;
        entry.will_generate = true;
    }
}

/// Record a model-affecting change that cannot generate (no delivery unit).
pub(crate) fn record_generation_skip(
    change: &NetChangeDetail,
    no_generation: &mut u32,
    skipped: &mut Vec<String>,
) {
    if !change.model_affecting {
        return;
    }
    *no_generation += 1;
    skipped.push(change.refno.to_pdms_str());
}

pub(crate) fn skip_samples(refnos: &[String]) -> String {
    const SAMPLE_LIMIT: usize = 5;
    let mut sample = refnos
        .iter()
        .take(SAMPLE_LIMIT)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if refnos.len() > SAMPLE_LIMIT {
        sample.push_str(", …");
    }
    sample
}

/// Build the deduped delivery-unit rollup for one `dbnum` window (pure).
/// Rules (spec §最小交付单元 + plan 阶段 3):
/// - no matching delivery type AND no reverse-cascade referrer → the change is
///   counted in `no_generation` + a returned warning, never blocking the data
pub fn build_unit_rollup(
    snap: &OwnershipSnapshot,
    changes: &[NetChangeDetail],
    unit_types: &[String],
) -> (Vec<DeliveryUnitSummary>, u32, Vec<String>) {
    let mut units: BTreeMap<String, UnitAccum> = BTreeMap::new();
    let mut no_generation: u32 = 0;
    let mut skipped: Vec<String> = Vec::new();

    for change in changes {
        // Direct resolution: does the change itself land in a delivery unit?
        let mut direct_hit = false;
        match change.net {
            NetOp::Cancelled => continue,
            NetOp::Added => {
                if let Some(unit) = resolve_change_unit(snap, change.refno, unit_types, true) {
                    if direct_root_allowed(snap, change, &unit) {
                        touch_unit(&mut units, &unit, change.model_affecting, |u| u.added += 1);
                        direct_hit = true;
                    }
                }
            }
            NetOp::Deleted => {
                // 删除使用更新前快照：影响原交付单元。
                if let Some(unit) = resolve_change_unit(snap, change.refno, unit_types, false) {
                    if direct_root_allowed(snap, change, &unit) {
                        touch_unit(&mut units, &unit, change.model_affecting, |u| {
                            u.deleted += 1
                        });
                        direct_hit = true;
                    }
                }
            }
            NetOp::Modified => {
                let unit_pre = resolve_change_unit(snap, change.refno, unit_types, false)
                    .filter(|unit| direct_root_allowed(snap, change, unit));
                let unit_post = resolve_change_unit(snap, change.refno, unit_types, true)
                    .filter(|unit| direct_root_allowed(snap, change, unit));
                let unit_moved = match (&unit_pre, &unit_post) {
                    (Some(pre), Some(post)) => pre.root != post.root,
                    (None, None) => false,
                    _ => true,
                };

                if let Some(unit) = &unit_post {
                    touch_unit(&mut units, unit, change.model_affecting, |u| {
                        u.modified += 1;
                        if unit_moved {
                            u.moved_in += 1;
                        }
                    });
                    direct_hit = true;
                }

                // 移动同时加入原、新交付单元：两端都要重生成。
                if unit_moved {
                    if let Some(unit) = &unit_pre {
                        touch_unit(&mut units, unit, change.model_affecting, |u| {
                            u.moved_out += 1;
                        });
                        direct_hit = true;
                    }
                }
            }
        }

        // ADR-003 反向级联（workflow B + B3 间接引用）：被改动元素若被其它元素正向引用
        let mut cascade_hit = false;
        if change.model_affecting {
            let mut visited: HashSet<RefnoEnum> = HashSet::new();
            visited.insert(change.refno);
            let mut stack: Vec<RefnoEnum> = snap
                .ref_reversal
                .get(&change.refno)
                .cloned()
                .unwrap_or_default();
            while let Some(referrer) = stack.pop() {
                if !visited.insert(referrer) {
                    continue; // 去重 / 防环
                }
                match resolve_change_unit(snap, referrer, unit_types, true)
                    .or_else(|| resolve_change_unit(snap, referrer, unit_types, false))
                {
                    Some(unit)
                        if unit.kind
                            == crate::data_interface::generation_root::GenerationRootKind::DeliveryUnit =>
                    {
                        // 命中交付单元：整单重生成，止步（不再穿过它继续上溯）。
                        touch_unit(&mut units, &unit, true, |u| u.cascaded += 1);
                        cascade_hit = true;
                    }
                    Some(unit) => {
                        if let Some(next) = snap.ref_reversal.get(&referrer) {
                            stack.extend(next.iter().copied());
                        } else {
                            touch_unit(&mut units, &unit, true, |u| u.cascaded += 1);
                            cascade_hit = true;
                        }
                    }
                    None => {
                        // 目录中间体（无交付单元）：继续沿它的引用者传递。
                        if let Some(next) = snap.ref_reversal.get(&referrer) {
                            stack.extend(next.iter().copied());
                        }
                    }
                }
            }
        }

        // 直接命中与级联都没有 → 计入「无法生成」（无 MDU 祖先且无引用者）。
        if !direct_hit && !cascade_hit {
            record_generation_skip(change, &mut no_generation, &mut skipped);
        }
    }

    // The unit root's OWNER (parent) pre/post update: enables the frontend to
    let owner_pdms = |root: RefnoEnum, post: bool| -> Option<String> {
        snap.node(root, post)
            .and_then(|node| node.owner)
            .filter(|owner| owner.is_valid())
            .map(|owner| owner.to_pdms_str())
    };
    let units = units
        .into_values()
        .map(|a| DeliveryUnitSummary {
            root_refno: a.root.to_pdms_str(),
            noun: a.noun,
            name: a.name,
            added: a.added,
            modified: a.modified,
            deleted: a.deleted,
            moved_in: a.moved_in,
            moved_out: a.moved_out,
            cascaded: a.cascaded,
            model_affecting: a.model_affecting,
            will_generate: a.will_generate,
            // rollup 排出来的单元都是自己有变更才在这里，与「祖先动了」互斥。
            owner_moved: false,
            old_owner: owner_pdms(a.root, false),
            new_owner: owner_pdms(a.root, true),
        })
        .collect();

    let mut warnings = Vec::new();
    if !skipped.is_empty() {
        warnings.push(format!(
            "{} 个变更无法解析合法生成根，跳过模型生成（样例: {}）",
            skipped.len(),
            skip_samples(&skipped)
        ));
    }

    (units, no_generation, warnings)
}

/// Resolve the full delivery-unit rollup for one `dbnum` window.
/// Read-only: loads the pre-update PE/OWNER chains from Surreal, overlays the
#[derive(Debug, Default)]
pub(crate) struct ResolvedUnitRollup {
    pub units: Vec<DeliveryUnitSummary>,
    pub no_generation: u32,
    pub warnings: Vec<String>,
    pub cascade_deferred: bool,
    /// `gate_candidates` 里被 XGEOMETRY 门挡下的那些（核对表 R2，[`under_xgeometry`]）。
    pub xgeometry_gated: HashSet<RefnoEnum>,
}

/// `gate_candidates` 是要过 XGEOMETRY 门的那批 refno（位姿目标与删除目标）——它们**不在**
/// （形态决定它维不维护 `ref_rev`，ADR-063 D3）。
pub(crate) async fn resolve_unit_rollup_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    data_face: crate::options::DataFace,
    dbnum: u32,
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    details: &[NetChangeDetail],
    gate_candidates: &HashSet<RefnoEnum>,
) -> anyhow::Result<ResolvedUnitRollup> {
    if details.iter().all(|d| d.net == NetOp::Cancelled) {
        return Ok(ResolvedUnitRollup::default());
    }

    let change_refnos: HashSet<RefnoEnum> = details.iter().map(|d| d.refno).collect();
    let (ref_reversal, cascade_deferred, mut lookup_warnings) =
        match load_ref_reversal_closure_on(db, data_face, &change_refnos).await {
            Ok((ref_reversal, truncated)) => {
                let warnings = truncated
                    .then(|| {
                        format!(
                            "dbnum={dbnum}: reverse-reference closure reached its safety cap; \
                             deferred cascade expansion"
                        )
                    })
                    .into_iter()
                    .collect();
                (ref_reversal, truncated, warnings)
            }
            Err(error) => (
                HashMap::new(),
                true,
                vec![format!(
                    "dbnum={dbnum}: reverse-reference lookup failed; deferred cascade expansion: \
                     {error:#}"
                )],
            ),
        };

    let (units, no_generation, mut warnings, xgeometry_gated) =
        resolve_unit_rollup_with_ref_reversal(
            db,
            dbnum,
            range_eles,
            details,
            ref_reversal,
            gate_candidates,
        )
        .await?;
    warnings.append(&mut lookup_warnings);
    Ok(ResolvedUnitRollup {
        units,
        no_generation,
        warnings,
        cascade_deferred,
        xgeometry_gated,
    })
}

/// 反查闭包已经由调用方算好时的下半段。属主图读 `db` 那个库。
pub(crate) async fn resolve_unit_rollup_with_ref_reversal(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    dbnum: u32,
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    details: &[NetChangeDetail],
    ref_reversal: HashMap<RefnoEnum, Vec<RefnoEnum>>,
    gate_candidates: &HashSet<RefnoEnum>,
) -> anyhow::Result<(
    Vec<DeliveryUnitSummary>,
    u32,
    Vec<String>,
    HashSet<RefnoEnum>,
)> {
    if details.iter().all(|d| d.net == NetOp::Cancelled) {
        return Ok((Vec::new(), 0, Vec::new(), HashSet::new()));
    }

    let change_refnos: HashSet<RefnoEnum> = details.iter().map(|d| d.refno).collect();
    let (overlay, deleted_post) = build_owner_overlay(range_eles);

    let mut seeds: HashSet<RefnoEnum> = change_refnos;
    seeds.extend(overlay.values().filter_map(|node| node.owner));
    // Referrers must be resolvable in the owner graph, else their cascade is lost.
    seeds.extend(ref_reversal.values().flatten().copied());
    // 位姿与删除目标不在 `details` 里（已被掩成 Regen 类），不种进来它们的 owner 链
    seeds.extend(gate_candidates.iter().copied());

    let snap = OwnershipSnapshot {
        base: load_base_graph_on(db, seeds).await.map_err(|error| {
            anyhow::anyhow!("dbnum={dbnum}: owner graph load failed: {error:#}")
        })?,
        overlay,
        deleted_post,
        ref_reversal,
    };

    let xgeometry_gated = xgeometry_gates(&snap, gate_candidates);

    let (units, no_generation, warnings) =
        build_unit_rollup(&snap, details, &configured_delivery_unit_types());
    Ok((
        units,
        no_generation,
        warnings
            .into_iter()
            .map(|w| format!("dbnum={dbnum}: {w}"))
            .collect(),
        xgeometry_gated,
    ))
}

/// ZONE 与 SITE 两份报告分桶共享同一张 pre/post 所有权快照（ADR-020：在既有
pub(crate) async fn resolve_report_rollups(
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    details: &[NetChangeDetail],
    units: &[DeliveryUnitSummary],
) -> anyhow::Result<(Vec<ZoneSummary>, Vec<SiteSummary>)> {
    if details.iter().all(|detail| detail.net == NetOp::Cancelled) {
        return Ok((Vec::new(), Vec::new()));
    }
    let (overlay, deleted_post) = build_owner_overlay(range_eles);
    let mut seeds: HashSet<RefnoEnum> = details.iter().map(|detail| detail.refno).collect();
    seeds.extend(overlay.values().filter_map(|node| node.owner));
    let snap = OwnershipSnapshot {
        base: load_base_graph(seeds).await?,
        overlay,
        deleted_post,
        ref_reversal: HashMap::new(),
    };
    Ok((
        build_zone_rollup(&snap, details, units),
        build_site_rollup(&snap, details, units),
    ))
}

/// Registered dbnums whose db_type is known and is NOT `DESI` (CATA / SYST /
/// DICT / …). Exclusion set on purpose: a row with a missing db_type keeps the
pub(crate) async fn load_non_design_dbnums_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<HashSet<u32>> {
    #[derive(Deserialize)]
    struct Row {
        dbnum: Option<u32>,
    }
    let table = crate::data_interface::dbnum_state::WATERMARK_TABLE;
    let mut response = db
        .query(format!(
            "SELECT dbnum FROM {table} WHERE db_type != NONE AND db_type != '' \
             AND db_type != 'DESI';"
        ))
        .await?
        .check()
        .map_err(|error| anyhow::anyhow!("load non-design dbnums statement failed: {error}"))?;
    let rows: Vec<Row> = response.take(0)?;
    Ok(rows.into_iter().filter_map(|row| row.dbnum).collect())
}

/// 这个引用者算不算「设计侧」的引用者（纯函数）。
/// `dbnum` 为 `None` 表示反查不可得 —— **保守保留**。多规划一次重生成是可控成本；
/// 这个判断过去写成 `non_design_dbnums.contains(&referrer.refno().get_0())`，
/// 拿 Ref0 直接当 dbnum 比。两者不是一回事（`cata_closure::dbnum_of_ref0`
/// 这层专门的反查就是为此而设），于是两个方向都会错：Ref0 撞不上任何非设计 dbnum 时目录
/// 中间体混进来成为永远失败的垃圾根；Ref0 恰好等于某个非 DESI 库的 dbnum 时，
pub(crate) fn referrer_is_design(dbnum: Option<u32>, non_design_dbnums: &HashSet<u32>) -> bool {
    dbnum.is_none_or(|dbnum| !non_design_dbnums.contains(&dbnum))
}

/// 批量取引用者所属的真实库号（`pe.dbnum`）。
/// 查不到记录、或记录上没有这个字段的引用者不出现在返回值里，由
pub(crate) async fn load_referrer_dbnums_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    referrers: &HashSet<RefnoEnum>,
) -> anyhow::Result<HashMap<RefnoEnum, u32>> {
    const QUERY_CHUNK: usize = 500;

    #[derive(Deserialize)]
    struct DbnumRow {
        id: Thing,
        #[serde(default)]
        dbnum: Option<u32>,
    }

    let keys = referrers
        .iter()
        .filter(|refno| refno.is_valid())
        .map(RefnoEnum::to_pe_key)
        .collect::<Vec<_>>();
    let mut by_refno = HashMap::new();

    for chunk in keys.chunks(QUERY_CHUNK) {
        let mut response = db
            .query(format!(
                "SELECT id, dbnum FROM [{}] WHERE record::exists(id);",
                chunk.join(",")
            ))
            .await
            .map_err(|error| anyhow::anyhow!("读取引用者所属库号失败: {error}"))?
            .check()
            .map_err(|error| anyhow::anyhow!("读取引用者所属库号语句失败: {error}"))?;
        for row in response
            .take::<Vec<DbnumRow>>(0)
            .map_err(|error| anyhow::anyhow!("解码引用者所属库号失败: {error}"))?
        {
            if let Some(dbnum) = row.dbnum {
                by_refno.insert(pe_thing_to_refno(row.id)?, dbnum);
            }
        }
    }
    Ok(by_refno)
}

/// Re-expand a deferred reverse-cascade seed against the current graph. The
/// walked through but never rooted: their catalogue owner chain (SELE/SPEC/…)
pub(crate) async fn expand_live_reverse_cascade(
    env: TaskEnv<'_>,
    seed: RefnoEnum,
) -> anyhow::Result<Vec<crate::data_interface::generation_root::GenerationRoot>> {
    use crate::data_interface::generation_root::{
        GenerationNode, configured_delivery_unit_types, resolve_element_generation_root,
    };

    let unit_types = configured_delivery_unit_types();
    let non_design_dbnums = load_non_design_dbnums_on(env.db).await?;
    let (reversal, _) = collect_ref_reversal_closure_with_limit(
        &HashSet::from([seed]),
        usize::MAX,
        None,
        |frontier| async move { fetch_ref_rev_edges(env.data_face, env.db, &frontier).await },
    )
    .await?;
    let referrers = reversal.values().flatten().copied().collect::<HashSet<_>>();
    let graph = load_base_graph_on(env.db, referrers.clone()).await?;
    let referrer_dbnums = load_referrer_dbnums_on(env.db, &referrers).await?;
    let mut unresolved: Vec<String> = Vec::new();
    let mut roots = BTreeMap::new();

    for referrer in &referrers {
        let dbnum = referrer_dbnums.get(referrer).copied();
        if dbnum.is_none() {
            unresolved.push(referrer.to_pdms_str());
        }
        if !referrer_is_design(dbnum, &non_design_dbnums) {
            continue;
        }
        if let Some(root) = resolve_element_generation_root(*referrer, &unit_types, |candidate| {
            graph.get(&candidate).map(|node| GenerationNode {
                owner: node.owner,
                noun: node.noun.clone(),
                name: node.name.clone(),
            })
        }) {
            roots.insert(root.root.to_pdms_str(), root);
        }
    }
    if !unresolved.is_empty() {
        // 保守分支已经生效（这些引用者被保留了），所以这不是失败，是「多算了几次」
        // 的降级通知。但它必须说出来：`pe.dbnum` 大面积缺失意味着有一批库是用旧路径
        let message = format!(
            "反向级联：{} 个引用者查不到所属库号（pe.dbnum 缺失），已按设计侧保守保留；样例: {}",
            unresolved.len(),
            skip_samples(&unresolved)
        );
        log::warn!("{message}");
        println!("{message}");
    }
    // T-P-5（ADR-063 CATA `ref_rev` 收口）：一个引用者都反查不到时，`ref_rev` 里没有这个目录件的
    // 入边——要么它真的没人引用，要么这张引用表是空的 / 没建索引 / 没被解析过。后两种会让级联
    if referrers.is_empty() {
        let message = format!(
            "反向级联：目录件 {} 在 ref_rev 里没有任何入边，本次不展开任何设计根\
             （若这是空索引 / 未解析的库，级联会漏算，请核对 ref_rev）",
            seed.to_pdms_str()
        );
        log::warn!("{message}");
        println!("{message}");
    }
    Ok(roots.into_values().collect())
}

