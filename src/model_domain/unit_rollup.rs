//! 交付单元归并的内核：把一段会话区间里的元素操作折成净变更，沿属主链归到交付单元，连同引用反查带出的那一圈。
//!
//! 规划（[`super::model_update_plan`]）与手动更新预览（`runtime_exec::manual_update`）共用这一份，所以住在模型域；
//! 手动更新那边只留编排、落库与状态汇报，并把这里的名字原样再导出。

use aios_surreal_compat::TakeSerde;
use std::collections::{BTreeMap, HashMap, HashSet};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use aios_core::RefnoEnum;
use aios_core::pdms_types::RefU64;
use aios_surreal_compat::Thing;

use crate::e3d_direct::ele_ops::{EleOperationData, EleOperationDetail};
use crate::e3d_direct::primitives::pe_thing_to_refno;
use crate::model_domain::generation_root::configured_delivery_unit_types;
use crate::model_domain::model_impact::{OperationImpact, classify_operation_impact, owner_change};

/// Max owner-chain depth to walk when resolving delivery units. PDMS
/// hierarchies (WORLD/SITE/ZONE/…/leaf) are shallow; this only guards cycles.
pub(crate) const MAX_ANCESTOR_DEPTH: usize = 32;

#[derive(Deserialize)]
pub(crate) struct BaselineNodeRow {
    pub(crate) id: Thing,
    #[serde(default)]
    pub(crate) owner: Option<Thing>,
    pub(crate) noun: String,
    #[serde(default)]
    pub(crate) name: String,
}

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

/// A resolved delivery unit for one change in one state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedUnit {
    pub root: RefnoEnum,
    pub noun: String,
    pub name: String,
    pub kind: crate::model_domain::generation_root::GenerationRootKind,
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
    crate::model_domain::generation_root::resolve_element_generation_root(
        refno,
        unit_types,
        |candidate| {
            snap.node(candidate, post).map(|node| {
                crate::model_domain::generation_root::GenerationNode {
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
    use crate::model_domain::generation_root::GenerationRootKind;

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
        let rows: Vec<Row> = response.take_serde(0)?;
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
            .take_serde::<Vec<BaselineNodeRow>>(0)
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
                            == crate::model_domain::generation_root::GenerationRootKind::DeliveryUnit =>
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
