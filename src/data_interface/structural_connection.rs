//! C2 —— direct 窗口规划器的结构连接正向级联（core `change/EVALAT` 规则 K → `ADSTCH` 同形）。
//! 窗口 S→T 里的变更元素若是持连接属性的结构 noun，**正向**读它身上的连接属性
//! （`SCTN` / `GENSEC` / `STWALL` / `WALL` 的 `JOIS` / `JOIE`；`PJOI` / `SJOI` / `SUBJ` / `FIXING`
//! 的 `CREF`；`CMPF` 的 `CFRA`），逐个到对端读回指属性（`CREF` ↔ `JOIS` / `JOIE`、`CFRA` ↔ `PFRE`），
//! **等于自己才算一条边**；再把对端 owner 链上落在 `roots_T` 里的生成根并进 `touched`，于是
//! 10 个库 12 个「只改一端」的窗口。
//! - 读属性走 [`DbElement::get_ref`]（noun 模板解隐式区）——`JOIS` / `JOIE` / `CREF` 都在定长槽位，
//!   缺口边 100% 在 `STRU` 下，这里照样加上；owner 链读挂时保守放行；
//! - 开关 `model_structural_connection_cascade`（`DbOption.toml` /
//! **跨库对端（GitHub #33，2026-09-22 探针 `live_probe_cross_db_structural_connection_edges`）：读得到、上卷不到。**
//! 生产的 `DbSet@T` 由 `E3dModelService::build_set` 造，MDB 全部 DESI 都注册（窗口那个库钉 T、其余钉当前 pin），
//! 所以对端落在别的 DESI 库时 `backref_holds` 照样读到、回指照样核对——AvevaPlantSample 98 个 DESI 库里 12 条跨库边
//! （`FIXING.CREF ↔ GENSEC.JOIE`，250104↔250112 / 250108↔250110 / 250558↔250564 / 250560↔250562）12/12 `Some(true)`。
//! （`WindowRootSources::collect` 只扫 `file`），对端的根（对端库自己的索引能找到，12/12）**一个都进不了 `touched`**。
//! 要覆盖它得有跨 dbnum 的工作交接——对端的根属于另一个库的任务，本窗的计划装不下它。**2026-10-01 落地（#34 前置 2）**：
//! **几何上显了一半（2026-09-28 起）**：e3d-model 第 4 阶段的 GENSEC 一支已落地（`d510253` 起 GENSEC 两端扣 `JOIS` /
//! `JOIE` 关节 FIXING 名下 TMPL 的负体，v0.1.31 `d3355a8` 收口），同时 e3d-model 自己的 `plan_update` 补了同库关节级联
//! （`increment::joint_consumer_of`：FIXING 进计划集 → 指着它的 GENSEC 一并重建；`b820a4a` 的 `joint_fixings_of` 管反方向）。
//! 所以同库 FIXING ↔ GENSEC 这一类，开关关着对端根也已在 `regen` 里（`aps250110_0001` 29→30 两态都是 258 根，见
//! `tests::live`）。**SCTN 那一支 2026-10-23 落地**（e3d-model `28d0402`，计划 §3 C2 ★0907）：带目录正体、标架有样本的
//! SJOI 自成单元，法兰端板的负体切梁端，`plan_update` 的同库关节级联也推广到 SJOI ↔ SCTN——`aps7200_0001` 3→4
//! 只有负体的 SJOI / PJOI（`/MDS/FT54` 的端关节那一族）自己不画、却照样切认领它的型钢；改它、改它模板里的负体、
//! 把螺栓孔打在挂着它的立杆上，直属 `FITT`、`CMFI` 名下的 `SBFI` 同理（`elmodl::member_chain_sources`）。这条边是
//! 属主链、不经 `CREF` / `JOIS` / `JOIE`，件与宿主又总在同一个根里，本开关从来管不到；`plan_update` 多了一条腿
//! `increment::member_chain_host_of`，排在关节级联之后——改关节、或改被关节接着的梁（关节被反向带出来），宿主都被
//! 点名，与 GENSEC 那边的 `datum_fixing_host_of` 对称。仍只有本开关补得上的同库形状是 `SCOJ` / `PCOJ` / `SUBJ` → SCTN（语料里没有带几何源的）、
//! e3d-model 对 `CREF` 指到别的库的关节只记一条 note（`JointConsumer::OtherDatabase`）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aios_core::RefnoEnum;
use e3d_io::db_element::{DbElement, DbElementError, DbSet};
use e3d_io::refno::RefNo;
use e3d_model::increment::UpdatePlan;
use e3d_model::ledger::{ChangeKind, Disposition, LedgerEntry};

use crate::data_interface::generation_root::{GenerationRoot, refno_from_e3d, refno_to_e3d};

/// owner 链上溯的步数上限（与 `window_root_plan` 里其它链走法同值）。
const OWNER_CHAIN_LIMIT: usize = 256;

/// 移动容器展开子孙时的深度上限（与 `cable_endpoint` 同型环保护，同时覆盖深层 STRU/FRMW/SBFR/SNOD 嵌套）。
const SUBTREE_DESCENDANT_DEPTH_LIMIT: usize = 32;

/// 回执里逐条点名的跨库边上限（与删除覆盖账 `delete_coverage_gap_warning` 同值），多出来的只报条数。
const CROSS_DB_NAMED_LIMIT: usize = 12;

/// 持连接属性的结构 noun → 要正向读的属性。
pub fn forward_attributes(noun: &str) -> &'static [&'static str] {
    match noun.trim().to_ascii_uppercase().as_str() {
        "SCTN" | "GENSEC" | "STWALL" | "WALL" => &["JOIS", "JOIE"],
        "PJOI" | "SJOI" | "SUBJ" | "FIXING" | "SCOJ" | "PCOJ" => &["CREF"],
        "CMPF" | "PFIT" => &["CFRA"],
        "COFI" => &["PFRE"],
        _ => &[],
    }
}

/// 正向属性 → 对端必须回指的属性（`ADSTCH` 的双向核对）。
pub fn back_pointers(attr: &str) -> &'static [&'static str] {
    match attr.trim().to_ascii_uppercase().as_str() {
        "CREF" => &["JOIS", "JOIE"],
        "JOIS" | "JOIE" => &["CREF"],
        "CFRA" => &["PFRE"],
        "PFRE" => &["CFRA"],
        _ => &[],
    }
}

/// 读边时看的是窗口的哪一端。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WindowSide {
    Base,
    Target,
}

/// 从一个变更元素正向读出来的一条连接边——I/O 的产物；判定只看它的字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionEdge {
    pub side: WindowSide,
    pub source: RefNo,
    pub source_noun: String,
    pub attribute: &'static str,
    pub target: RefNo,
    /// 对端的回指属性里有一个等于 `source`。`Some(false)` = 对端在、但没有指回来
    /// （含对端 noun 根本没有回指属性）；`None` = 对端不存在或读挂。
    pub backref: Option<bool>,
    /// `source` 的 owner 链上有 `STRU`（core 规则 K 的 `CGETEL(STRU)`）。`None` = 链读挂。
    pub under_stru: Option<bool>,
}

impl ConnectionEdge {
    /// core 会不会为这条边做 `ADSTCH`：回指成立，且 `STRU` 门放行（链读挂保守放行）。
    pub fn cascades(&self) -> bool { self.backref == Some(true) && self.under_stru != Some(false) }
}

/// 读边的产物与账。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionEdges {
    pub edges: Vec<ConnectionEdge>,
    /// 账本 noun 落在结构表里、真去读了的 (元素, 端) 数。
    pub sources_read: usize,
    /// 读 source 本身就挂了的 (元素, 端) 数。
    pub unreadable_sources: usize,
}

/// 账本 `AttributesModified` 明细是否触及字典位姿类属性（DCHC = 3：`POS` / `ORI` / `BFORI`）。
fn detail_touches_placement_attr(detail: &str) -> bool {
    let raw = detail.strip_suffix(" 变了").unwrap_or(detail);
    raw.split(" / ")
        .map(str::trim)
        .any(|attr| crate::data_interface::model_impact::raw_dchc_code(attr) == Some(3))
}

/// 账本中被元数据门或规划器判为 `NoModel` 的元素键集合。
pub(crate) fn no_model_keys(plan: &UpdatePlan) -> BTreeSet<(u32, u32)> {
    plan.ledger
        .dispositions()
        .iter()
        .filter_map(|&(key, disposition)| (disposition == Disposition::NoModel).then_some(key))
        .collect()
}

/// 这条账本改动会不会带动其子孙的世界位姿变化（对齐 `Core3D.dll::change/ADSTCH` `0x1022D774` 的 `XTREE` 与 `ElementDiff::placement_input_changed`）。
pub(crate) fn entry_moves_subtree_placement(
    plan: &UpdatePlan,
    entry: &LedgerEntry,
    no_model: &BTreeSet<(u32, u32)>,
) -> bool {
    if entry.noun.trim().eq_ignore_ascii_case("WORL") {
        return false;
    }
    let key = (entry.refno.word0, entry.refno.word1);
    if no_model.contains(&key) {
        return false;
    }
    if plan.ledger.placement_only().contains(&key) {
        return true;
    }
    match entry.kind {
        ChangeKind::Reparented | ChangeKind::TypeChanged | ChangeKind::OpaqueRecordChange => true,
        ChangeKind::AttributesModified => detail_touches_placement_attr(&entry.detail),
        ChangeKind::Created
        | ChangeKind::Deleted
        | ChangeKind::MembersChanged
        | ChangeKind::Unresolved => false,
    }
}

/// 本窗中会带动子孙世界位姿变化的源元素（按 refno 去重，保持账本出现序）。
pub(crate) fn placement_moved_roots(plan: &UpdatePlan) -> Vec<(RefNo, String)> {
    let no_model = no_model_keys(plan);
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for entry in plan.ledger.entries() {
        if !entry_moves_subtree_placement(plan, entry, &no_model) {
            continue;
        }
        if seen.insert((entry.refno.word0, entry.refno.word1)) {
            out.push((entry.refno, entry.noun.clone()));
        }
    }
    out
}

/// 由 T 端 `owners` 索引倒排出的直接子成员表（只在确实存在位姿漂移源时惰性构造）。
pub(crate) fn children_index_from_owners(owners: &BTreeMap<(u32, u32), RefNo>) -> BTreeMap<(u32, u32), Vec<RefNo>> {
    let mut out: BTreeMap<(u32, u32), Vec<RefNo>> = BTreeMap::new();
    for (&(word0, word1), owner) in owners {
        let key = (owner.word0, owner.word1);
        if !owner.is_valid() || key == (word0, word1) {
            continue;
        }
        out.entry(key).or_default().push(RefNo::new(word0, word1));
    }
    out
}

/// 收集所有因祖先位姿漂移（容器 `POS`/`ORI`/改挂/类型变/opaque）而世界坐标改变的**严格子孙**。
pub(crate) fn placement_moved_descendants(plan: &UpdatePlan, owners: &BTreeMap<(u32, u32), RefNo>) -> Vec<RefNo> {
    if owners.is_empty() {
        return Vec::new();
    }
    let moved_roots = placement_moved_roots(plan);
    if moved_roots.is_empty() {
        return Vec::new();
    }
    let children = children_index_from_owners(owners);
    let mut visited: BTreeSet<(u32, u32)> = moved_roots
        .iter()
        .map(|(refno, _)| (refno.word0, refno.word1))
        .collect();
    let mut frontier: Vec<RefNo> = moved_roots.into_iter().map(|(refno, _)| refno).collect();
    let mut out = Vec::new();
    for _ in 0..SUBTREE_DESCENDANT_DEPTH_LIMIT {
        let mut next = Vec::new();
        for parent in &frontier {
            let Some(kids) = children.get(&(parent.word0, parent.word1)) else {
                continue;
            };
            for &child in kids {
                if visited.insert((child.word0, child.word1)) {
                    out.push(child);
                    next.push(child);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    out
}

/// I/O：从账本挑结构 noun 的变更元素，正向读连接属性，到对端核对回指。
pub fn read_connection_edges(plan: &UpdatePlan, base: &Arc<DbSet>, target: &Arc<DbSet>) -> ConnectionEdges {
    read_connection_edges_with_owners(plan, base, target, &BTreeMap::new())
}

/// 读账本结构源的连接边（同时展开位姿漂移容器下的 T 端结构子孙）。
pub fn read_connection_edges_with_owners(
    plan: &UpdatePlan,
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    owners: &BTreeMap<(u32, u32), RefNo>,
) -> ConnectionEdges {
    let mut out = ConnectionEdges::default();
    let mut seen = BTreeSet::new();
    let mut edge_index: BTreeMap<(u32, u32, &'static str, u32, u32), usize> = BTreeMap::new();
    let mut raw_edges = Vec::new();
    for entry in plan.ledger.entries() {
        let sides: &[WindowSide] = match entry.kind {
            ChangeKind::Deleted => &[WindowSide::Base],
            ChangeKind::AttributesModified
            | ChangeKind::TypeChanged
            | ChangeKind::OpaqueRecordChange => &[WindowSide::Base, WindowSide::Target],
            _ => &[WindowSide::Target],
        };
        if entry.kind != ChangeKind::TypeChanged && forward_attributes(&entry.noun).is_empty() {
            continue;
        }
        for &side in sides {
            if !seen.insert((entry.refno.word0, entry.refno.word1, side)) {
                continue;
            }
            let set = match side {
                WindowSide::Base => base,
                WindowSide::Target => target,
            };
            raw_edges.clear();
            match read_edges_of(set, entry.refno, side, &mut raw_edges) {
                Ok(_) => out.sources_read += 1,
                Err(_) => out.unreadable_sources += 1,
            }
            for edge in raw_edges.drain(..) {
                push_deduped_edge(&mut out.edges, &mut edge_index, edge);
            }
        }
    }
    for descendant in placement_moved_descendants(plan, owners) {
        if !seen.insert((descendant.word0, descendant.word1, WindowSide::Target)) {
            continue;
        }
        raw_edges.clear();
        match read_edges_of(target, descendant, WindowSide::Target, &mut raw_edges) {
            Ok(true) => out.sources_read += 1,
            Ok(false) => {}
            Err(_) => out.unreadable_sources += 1,
        }
        for edge in raw_edges.drain(..) {
            push_deduped_edge(&mut out.edges, &mut edge_index, edge);
        }
    }
    out
}

fn push_deduped_edge(
    edges: &mut Vec<ConnectionEdge>,
    index: &mut BTreeMap<(u32, u32, &'static str, u32, u32), usize>,
    edge: ConnectionEdge,
) {
    let key = (
        edge.source.word0,
        edge.source.word1,
        edge.attribute,
        edge.target.word0,
        edge.target.word1,
    );
    let rank = |e: &ConnectionEdge| (e.cascades(), e.backref == Some(true), e.side == WindowSide::Target);
    if let Some(&existing_idx) = index.get(&key) {
        if rank(&edge) > rank(&edges[existing_idx]) {
            edges[existing_idx] = edge;
        }
    } else {
        index.insert(key, edges.len());
        edges.push(edge);
    }
}

fn read_ref_targets(element: &DbElement, attribute: &str) -> Result<Vec<RefNo>, DbElementError> {
    if attribute == "CFRA" {
        Ok(element
            .get_ref_array(attribute)?
            .unwrap_or_default()
            .into_iter()
            .filter(RefNo::is_valid)
            .collect())
    } else {
        Ok(element.get_ref(attribute)?.into_iter().collect())
    }
}

fn read_edges_of(
    set: &Arc<DbSet>,
    refno: RefNo,
    side: WindowSide,
    edges: &mut Vec<ConnectionEdge>,
) -> Result<bool, DbElementError> {
    let element = set.element(refno);
    if !element.exists()? {
        return Ok(false);
    }
    let noun = element.element_type()?;
    let attributes = forward_attributes(&noun);
    if attributes.is_empty() {
        return Ok(false);
    }
    let under_stru = under_stru(&element);
    for &attribute in attributes {
        if !element.has_attribute(attribute)? {
            continue;
        }
        if attribute == "PFRE" {
            let mut cursor = refno;
            let mut visited = BTreeSet::from([(refno.word0, refno.word1)]);
            for _ in 0..8 {
                let Some(peer) = set.element(cursor).get_ref("PFRE")? else {
                    break;
                };
                if peer.dbno() != refno.dbno() {
                    edges.push(ConnectionEdge {
                        side,
                        source: refno,
                        source_noun: noun.clone(),
                        attribute,
                        target: peer,
                        backref: backref_holds(set, peer, attribute, cursor),
                        under_stru,
                    });
                    break;
                }
                let peer_el = set.element(peer);
                if !peer_el.exists()? {
                    edges.push(ConnectionEdge {
                        side,
                        source: refno,
                        source_noun: noun.clone(),
                        attribute,
                        target: peer,
                        backref: None,
                        under_stru,
                    });
                    break;
                }
                if peer_el.element_type()? == "COFI" {
                    if !visited.insert((peer.word0, peer.word1)) {
                        break;
                    }
                    cursor = peer;
                    continue;
                }
                edges.push(ConnectionEdge {
                    side,
                    source: refno,
                    source_noun: noun.clone(),
                    attribute,
                    target: peer,
                    backref: backref_holds(set, peer, attribute, cursor),
                    under_stru,
                });
                break;
            }
            continue;
        }
        for target in read_ref_targets(&element, attribute)? {
            let backref = backref_holds(set, target, attribute, refno);
            edges.push(ConnectionEdge {
                side,
                source: refno,
                source_noun: noun.clone(),
                attribute,
                target,
                backref,
                under_stru,
            });
        }
    }
    Ok(true)
}

/// 对端的回指属性里有没有一个等于 `source`。`None` = 对端不存在或读挂。
fn backref_holds(set: &Arc<DbSet>, target: RefNo, attribute: &str, source: RefNo) -> Option<bool> {
    let element = set.element(target);
    if !element.exists().ok()? {
        return None;
    }
    for &back in back_pointers(attribute) {
        if !element.has_attribute(back).ok()? {
            continue;
        }
        if read_ref_targets(&element, back).ok()?.contains(&source) {
            return Some(true);
        }
    }
    Some(false)
}

/// `element` 的 owner 链上有没有 `STRU`。`None` = 链读挂或成环。
fn under_stru(element: &DbElement) -> Option<bool> {
    let mut seen = BTreeSet::new();
    seen.insert((element.refno().word0, element.refno().word1));
    let mut cursor = element.owner().ok()?;
    for _ in 0..OWNER_CHAIN_LIMIT {
        let Some(owner) = cursor else {
            return Some(false);
        };
        if !seen.insert((owner.refno().word0, owner.refno().word1)) {
            return None;
        }
        if owner.element_type().ok()?.eq_ignore_ascii_case("STRU") {
            return Some(true);
        }
        cursor = owner.owner().ok()?;
    }
    None
}

/// 纯函数：`start` 的 owner 链上（含自身）落在 `roots` 里的全部根，自下而上。
pub fn roots_on_owner_chain(
    owners: &BTreeMap<(u32, u32), RefNo>,
    roots: &BTreeSet<(u32, u32)>,
    start: RefNo,
) -> Vec<RefNo> {
    let mut out = Vec::new();
    let mut current = (start.word0, start.word1);
    let mut seen = BTreeSet::new();
    for _ in 0..OWNER_CHAIN_LIMIT {
        if !seen.insert(current) {
            break;
        }
        if roots.contains(&current) {
            out.push(RefNo::new(current.0, current.1));
        }
        let Some(owner) = owners.get(&current) else {
            break;
        };
        let owner_key = (owner.word0, owner.word1);
        if !owner.is_valid() || owner_key == current {
            break;
        }
        current = owner_key;
    }
    out
}

/// 一窗的结构连接级联：账 + 要并进 `touched` 的对端根。挂在 `WindowRootSources` 上。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StructuralConnectionCascade {
    /// 开关态。`false` = 一次文件读都没发生，[`Self::expand_touched`] 不动 `touched`。
    pub enabled: bool,
    pub sources_read: usize,
    pub unreadable_sources: usize,
    pub edges: usize,
    pub backref_ok: usize,
    pub backref_mismatch: usize,
    pub backref_unreadable: usize,
    /// 回指成立但 src 不在 `STRU` 下（core 规则 K 不触发）。
    pub gated_by_stru: usize,
    /// 会级联的**同库**边里，对端在 T 端 owner 链上找不到任何生成根（对端已删 / 无根族）。
    pub far_end_without_root: usize,
    /// 会级联的边里，对端落在**别的库**（[`RefNo::dbno`] 与源不同）：它的根属于另一个库的任务，本窗的计划装不下，
    pub far_end_cross_db: Vec<CrossDbFarEnd>,
    /// 要并进 `touched` 的对端根（都在 `roots_T` 里）。
    pub far_end_roots: BTreeSet<RefnoEnum>,
}

/// 一条会级联、但对端在别的库的结构连接边（[`StructuralConnectionCascade::far_end_cross_db`] 的一行）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossDbFarEnd {
    pub source: RefNo,
    pub source_noun: String,
    pub attribute: &'static str,
    pub target: RefNo,
}

impl std::fmt::Display for CrossDbFarEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} {}.{} -> {} (dbnum {})",
            self.source_noun,
            self.source,
            self.attribute,
            self.target,
            self.target.dbno()
        )
    }
}

impl StructuralConnectionCascade {
    /// 开关关：零 I/O、零改动。
    pub fn off() -> Self { Self::default() }

    /// 纯函数：从读出的边折出对端根集。`root_chain(对端)` 给对端 owner 链上的根
    pub fn from_edges(edges: &ConnectionEdges, mut root_chain: impl FnMut(RefNo) -> Vec<RefNo>) -> Self {
        let mut out = Self {
            enabled: true,
            sources_read: edges.sources_read,
            unreadable_sources: edges.unreadable_sources,
            edges: edges.edges.len(),
            ..Self::default()
        };
        let mut seen_cross_db = BTreeSet::new();
        for edge in &edges.edges {
            match edge.backref {
                Some(true) => out.backref_ok += 1,
                Some(false) => out.backref_mismatch += 1,
                None => out.backref_unreadable += 1,
            }
            if edge.backref == Some(true) && edge.under_stru == Some(false) {
                out.gated_by_stru += 1;
            }
            if !edge.cascades() {
                continue;
            }
            // 跨库对端：本窗的 owner 索引与 `roots_T` 只有窗口那一个库，查了也是空（#33），所以不查，单独记账。
            if edge.target.dbno() != edge.source.dbno() {
                if seen_cross_db.insert((
                    edge.source.word0,
                    edge.source.word1,
                    edge.attribute,
                    edge.target.word0,
                    edge.target.word1,
                )) {
                    out.far_end_cross_db.push(CrossDbFarEnd {
                        source: edge.source,
                        source_noun: edge.source_noun.clone(),
                        attribute: edge.attribute,
                        target: edge.target,
                    });
                }
                continue;
            }
            let roots = root_chain(edge.target);
            if roots.is_empty() {
                out.far_end_without_root += 1;
            }
            out.far_end_roots.extend(roots.into_iter().map(refno_from_e3d));
        }
        out
    }

    /// I/O 版：读边，再按 T 端 owner 索引与 `roots_T` 把对端映射成根。
    pub fn collect(
        plan: &UpdatePlan,
        base: &Arc<DbSet>,
        target: &Arc<DbSet>,
        owners: &BTreeMap<(u32, u32), RefNo>,
        roots_t: &[GenerationRoot],
    ) -> Self {
        let edges = read_connection_edges_with_owners(plan, base, target, owners);
        let root_keys: BTreeSet<(u32, u32)> = roots_t
            .iter()
            .map(|root| {
                let refno = refno_to_e3d(root.root);
                (refno.word0, refno.word1)
            })
            .collect();
        Self::from_edges(&edges, |far_end| {
            roots_on_owner_chain(owners, &root_keys, far_end)
        })
    }

    /// 把对端根并进 `touched`，回新增的个数。开关关 = 不动。
    pub fn expand_touched(&self, touched: &mut BTreeSet<RefnoEnum>) -> usize {
        if !self.enabled {
            return 0;
        }
        self.far_end_roots
            .iter()
            .filter(|root| touched.insert(**root))
            .count()
    }

    /// 回执里的一行观测。
    pub fn summary_line(&self, dbnum: u32) -> String {
        if !self.enabled {
            return format!(
                "dbnum={dbnum}: structural-connection cascade off — touched unchanged \
                 (model_structural_connection_cascade=false)"
            );
        }
        let mut line = format!(
            "dbnum={dbnum}: structural-connection cascade on — sources_read={} \
             unreadable_sources={} edges={} backref_ok={} backref_mismatch={} \
             backref_unreadable={} gated_by_stru={} far_end_without_root={} \
             far_end_cross_db={} far_end_roots={}",
            self.sources_read,
            self.unreadable_sources,
            self.edges,
            self.backref_ok,
            self.backref_mismatch,
            self.backref_unreadable,
            self.gated_by_stru,
            self.far_end_without_root,
            self.far_end_cross_db.len(),
            self.far_end_roots.len()
        );
        if !self.far_end_cross_db.is_empty() {
            let named: Vec<String> = self
                .far_end_cross_db.iter().take(CROSS_DB_NAMED_LIMIT).map(ToString::to_string).collect();
            let more = self.far_end_cross_db.len().saturating_sub(CROSS_DB_NAMED_LIMIT);
            line.push_str(&format!(
                "; cross-db far ends not rolled up here — their roots belong to another dbnum's task \
                 and are handed off to it after the window lands (GitHub #34): [{}]{}",
                named.join(", "),
                if more > 0 {
                    format!(" (+{more} more)")
                } else {
                    String::new()
                }
            ));
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_interface::generation_root::GenerationRootKind;
    use crate::data_interface::window_root_plan::{WindowImpact, plan_window_roots};
    use aios_core::RefU64;

    const DB: u32 = 24384;

    fn r(id: u32) -> RefNo { RefNo::new(DB, id) }

    fn e(id: u32) -> RefnoEnum { RefnoEnum::from(RefU64::from_two_nums(DB, id)) }

    fn set(ids: &[u32]) -> BTreeSet<RefnoEnum> { ids.iter().map(|id| e(*id)).collect() }

    fn root(id: u32, noun: &str) -> GenerationRoot {
        GenerationRoot { root: e(id), noun: noun.into(), name: format!("/N{id}"), kind: GenerationRootKind::Normal, }
    }

    fn edge(backref: Option<bool>, under_stru: Option<bool>) -> ConnectionEdges {
        ConnectionEdges {
            edges: vec![ConnectionEdge {
                side: WindowSide::Target,
                source: r(11),
                source_noun: "SCTN".into(),
                attribute: "JOIS",
                target: r(21),
                backref,
                under_stru,
            }],
            sources_read: 1,
            unreadable_sources: 0,
        }
    }

    fn chain(far_end: RefNo) -> Vec<RefNo> {
        match far_end.word1 {
            11 | 31 => vec![r(1)],
            21 => vec![r(2)],
            _ => vec![],
        }
    }

    fn regen_with(cascade: &StructuralConnectionCascade) -> Vec<RefnoEnum> {
        let mut touched = set(&[1]);
        cascade.expand_touched(&mut touched);
        let impact = WindowImpact {
            touched,
            closure_complete: true,
            cascade_degraded: None,
            unresolved: 0,
            candidates: 1,
            cache_stamp: 0,
            index_keys: 1000,
        };
        let roots_t = vec![root(1, "FRMW"), root(2, "FRMW")];
        plan_window_roots(&roots_t, &[], &impact)
            .regen
            .iter()
            .map(|root| root.root)
            .collect()
    }

    #[test]
    fn a_backref_that_holds_pulls_the_far_end_root_into_regen() {
        let cascade = StructuralConnectionCascade::from_edges(&edge(Some(true), Some(true)), chain);
        assert_eq!(cascade.backref_ok, 1);
        assert_eq!(cascade.far_end_roots, set(&[2]));
        assert_eq!(regen_with(&cascade), vec![e(1), e(2)]);
    }

    #[test]
    fn a_backref_that_does_not_hold_adds_nothing() {
        let cascade = StructuralConnectionCascade::from_edges(&edge(Some(false), Some(true)), chain);
        assert_eq!(cascade.backref_mismatch, 1);
        assert!(cascade.far_end_roots.is_empty());
        assert_eq!(regen_with(&cascade), vec![e(1)]);
    }

    #[test]
    fn the_switch_off_leaves_touched_untouched() {
        let cascade = StructuralConnectionCascade::off();
        assert!(!cascade.enabled);
        let mut touched = set(&[1]);
        assert_eq!(cascade.expand_touched(&mut touched), 0);
        assert_eq!(touched, set(&[1]));
        assert_eq!(regen_with(&cascade), vec![e(1)]);
    }

    /// 对端读不出（不存在 / 读挂）不算成立——宁漏勿错的方向是「不多算」，因为多算的根会
    #[test]
    fn an_unreadable_far_end_is_not_a_backref() {
        let cascade = StructuralConnectionCascade::from_edges(&edge(None, Some(true)), chain);
        assert_eq!(cascade.backref_unreadable, 1);
        assert!(cascade.far_end_roots.is_empty());
    }

    #[test]
    fn the_stru_gate_blocks_only_a_source_known_to_be_outside_stru() {
        let gated = StructuralConnectionCascade::from_edges(&edge(Some(true), Some(false)), chain);
        assert_eq!(gated.gated_by_stru, 1);
        assert!(gated.far_end_roots.is_empty());
        let unknown = StructuralConnectionCascade::from_edges(&edge(Some(true), None), chain);
        assert_eq!(unknown.gated_by_stru, 0);
        assert_eq!(unknown.far_end_roots, set(&[2]));
    }

    #[test]
    fn a_far_end_under_the_same_root_or_under_no_root_adds_no_new_root() {
        let mut same_root = edge(Some(true), Some(true));
        same_root.edges[0].target = r(31);
        let cascade = StructuralConnectionCascade::from_edges(&same_root, chain);
        assert_eq!(cascade.far_end_roots, set(&[1]));
        assert_eq!(regen_with(&cascade), vec![e(1)]);
        let mut no_root = edge(Some(true), Some(true));
        no_root.edges[0].target = r(41);
        let cascade = StructuralConnectionCascade::from_edges(&no_root, chain);
        assert_eq!(cascade.far_end_without_root, 1);
        assert!(cascade.far_end_cross_db.is_empty());
        assert!(cascade.far_end_roots.is_empty());
    }

    #[test]
    fn placement_moved_container_expands_descendants_while_metadata_and_members_do_not() {
        use e3d_model::element_diff::{ElementDiff, MemberDelta};
        use e3d_model::increment::IncrementReport;
        use e3d_model::ledger::ChangeLedger;
        let make_plan = |ledger: ChangeLedger| UpdatePlan {
            regenerate: BTreeSet::new(),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            ledger,
            full_rebuild: None,
            foreign_targets: Vec::new(),
            touched_cable_anchors: Vec::new(),
            report: IncrementReport::default(),
        };
        let attr_diff = |refno: RefNo, noun: &str, attrs: &[&str]| ElementDiff {
            refno: refno.to_string(),
            noun: noun.into(),
            type_changed: None,
            owner_changed: None,
            members: None,
            attributes: attrs.iter().map(|s| (*s).to_string()).collect(),
            opaque: false,
        };

        //          -> 20 (ZONE) -> 21 (FRMW) -> 22 (GENSEC)
        let owners: BTreeMap<(u32, u32), RefNo> = [
            ((DB, 1), r(1)),
            ((DB, 10), r(1)),
            ((DB, 11), r(10)),
            ((DB, 12), r(11)),
            ((DB, 13), r(12)),
            ((DB, 14), r(13)),
            ((DB, 20), r(1)),
            ((DB, 21), r(20)),
            ((DB, 22), r(21)),
        ]
        .into_iter().collect();
        assert!(detail_touches_placement_attr("POS 变了"));
        assert!(detail_touches_placement_attr("ORI 变了"));
        assert!(detail_touches_placement_attr("DESC / BFORI 变了"));
        assert!(detail_touches_placement_attr("pos"));
        assert!(!detail_touches_placement_attr("NAME / DESC 变了"));
        assert!(!detail_touches_placement_attr("DESP 变了"));
        assert!(!detail_touches_placement_attr(""));
        let mut ledger = ChangeLedger::default();
        ledger.record(r(10), &attr_diff(r(10), "STRU", &["POS"]));
        ledger.dispose(r(10), Disposition::RolledUp);
        let desc = placement_moved_descendants(&make_plan(ledger), &owners);
        assert_eq!(desc, vec![r(11), r(12), r(13), r(14)]);
        let mut ledger = ChangeLedger::default();
        ledger.record(
            r(21),
            &ElementDiff {
                refno: r(21).to_string(),
                noun: "FRMW".into(),
                type_changed: None,
                owner_changed: Some((Some(r(10).to_string()), Some(r(20).to_string()))),
                members: None,
                attributes: vec!["DESC".into()],
                opaque: false,
            },
        );
        ledger.dispose(r(21), Disposition::RolledUp);
        let desc = placement_moved_descendants(&make_plan(ledger), &owners);
        assert_eq!(desc, vec![r(22)]);
        let mut ledger = ChangeLedger::default();
        ledger.record(r(20), &attr_diff(r(20), "ZONE", &["ORI", "DESC"]));
        ledger.dispose(r(20), Disposition::RolledUp);
        let desc = placement_moved_descendants(&make_plan(ledger), &owners);
        assert_eq!(desc, vec![r(21), r(22)]);
        let mut ledger = ChangeLedger::default();
        ledger.record(r(20), &attr_diff(r(20), "ZONE", &["BFORI"]));
        ledger.dispose(r(20), Disposition::RolledUp);
        let desc = placement_moved_descendants(&make_plan(ledger), &owners);
        assert_eq!(desc, vec![r(21), r(22)]);
        let mut ledger = ChangeLedger::default();
        ledger.record(r(10), &attr_diff(r(10), "STRU", &["NAME"]));
        ledger.dispose(r(10), Disposition::NoModel);
        ledger.record(
            r(20),
            &ElementDiff {
                refno: r(20).to_string(),
                noun: "ZONE".into(),
                type_changed: None,
                owner_changed: None,
                members: Some(MemberDelta { added: vec![r(99).to_string()], removed: vec![], reordered: false, }),
                attributes: vec![],
                opaque: false,
            },
        );
        ledger.dispose(r(20), Disposition::RolledUp);
        ledger.record(r(1), &attr_diff(r(1), "WORL", &["POS"]));
        ledger.dispose(r(1), Disposition::RolledUp);
        assert!(placement_moved_descendants(&make_plan(ledger), &owners).is_empty(), "元数据 / 仅成员表 / WORL 不得展开子孙");
        let cyclic: BTreeMap<(u32, u32), RefNo> = [((DB, 30), r(31)), ((DB, 31), r(30))].into_iter().collect();
        let mut ledger = ChangeLedger::default();
        ledger.record(r(30), &attr_diff(r(30), "STRU", &["POS"]));
        ledger.dispose(r(30), Disposition::RolledUp);
        assert_eq!(placement_moved_descendants(&make_plan(ledger), &cyclic), vec![r(31)]);
    }

    #[test]
    fn a_cross_db_far_end_is_counted_and_named_but_not_rolled_up() {
        // word0 24384 → dbno 8000（源 A 所在的库），24383 → dbno 7999。
        let other = RefNo::new(24383, 21);
        assert_eq!((r(11).dbno(), other.dbno()), (8000, 7999));
        let mut cross = edge(Some(true), Some(true));
        cross.edges[0].target = other;
        let mut consulted = Vec::new();
        let cascade = StructuralConnectionCascade::from_edges(&cross, |far_end| {
            consulted.push(far_end);
            chain(far_end)
        });
        assert!(consulted.is_empty(), "跨库对端不该拿本窗的根链去查：{consulted:?}");
        assert_eq!(cascade.backref_ok, 1);
        assert_eq!(cascade.far_end_without_root, 0);
        assert_eq!(
            cascade.far_end_cross_db,
            vec![CrossDbFarEnd { source: r(11), source_noun: "SCTN".into(), attribute: "JOIS", target: other, }]
        );
        assert!(cascade.far_end_roots.is_empty());
        assert_eq!(regen_with(&cascade), vec![e(1)]);
        let line = cascade.summary_line(8000);
        assert!(
            line.contains("far_end_cross_db=1")
                && line.contains("SCTN 24384/11.JOIS -> 24383/21 (dbnum 7999)"),
            "{line}"
        );

        // 同一个库换了 extent（word0 + 0x2000，库号不变）仍是同库：照旧查根链。
        let next_extent = RefNo::new(24384 + 0x2000, 21);
        assert_eq!(next_extent.dbno(), 8000);
        let mut same_db = edge(Some(true), Some(true));
        same_db.edges[0].target = next_extent;
        let cascade = StructuralConnectionCascade::from_edges(&same_db, |_| vec![r(2)]);
        assert!(cascade.far_end_cross_db.is_empty());
        assert_eq!(cascade.far_end_roots, set(&[2]));
        let many = ConnectionEdges {
            edges: (0..13)
                .map(|i| ConnectionEdge {
                    target: RefNo::new(24383, 100 + i),
                    ..cross.edges[0].clone()
                })
                .collect(),
            sources_read: 13,
            unreadable_sources: 0,
        };
        let line = StructuralConnectionCascade::from_edges(&many, chain).summary_line(8000);
        assert!(line.contains("far_end_cross_db=13") && line.ends_with("(+1 more)"), "{line}");
        assert_eq!(line.matches(" -> ").count(), 12, "{line}");
    }

    #[test]
    fn every_nested_root_above_the_far_end_is_collected() {
        let owners: BTreeMap<(u32, u32), RefNo> = [
            ((DB, 100), r(100)), // STRU：owner 是自己 = 顶
            ((DB, 110), r(100)), // FRMW
            ((DB, 111), r(110)), // SBFR
            ((DB, 112), r(111)), // SCTN
            ((DB, 200), r(200)), // 别的顶
        ]
        .into_iter().collect();
        let roots: BTreeSet<(u32, u32)> = [(DB, 100), (DB, 110), (DB, 111), (DB, 200)].into_iter().collect();
        assert_eq!(roots_on_owner_chain(&owners, &roots, r(112)), vec![r(111), r(110), r(100)]);
        assert_eq!(roots_on_owner_chain(&owners, &roots, r(111)), vec![r(111), r(110), r(100)]);
        assert!(roots_on_owner_chain(&owners, &roots, r(999)).is_empty());
    }

    #[test]
    fn the_noun_table_is_exactly_the_c1_boundary_and_back_pointers_are_symmetric() {
        for noun in ["SCTN", "GENSEC", "STWALL", "WALL"] {
            assert_eq!(forward_attributes(noun), &["JOIS", "JOIE"], "{noun}");
        }
        for noun in ["PJOI", "SJOI", "SUBJ", "FIXING", "SCOJ", "PCOJ"] {
            assert_eq!(forward_attributes(noun), &["CREF"], "{noun}");
        }
        for noun in ["CMPF", "PFIT"] {
            assert_eq!(forward_attributes(noun), &["CFRA"], "{noun}");
        }
        assert_eq!(forward_attributes("COFI"), &["PFRE"]);
        assert_eq!(forward_attributes(" sctn "), &["JOIS", "JOIE"], "大小写与空白不敏感");
        for noun in ["PANE", "BPANEL", "BRAN", "EQUI", "STRU", "FRMW", ""] {
            assert!(forward_attributes(noun).is_empty(), "{noun} 不持连接属性");
        }
        for forward in ["CREF", "JOIS", "JOIE", "CFRA", "PFRE"] {
            for &back in back_pointers(forward) {
                assert!(back_pointers(back).contains(&forward), "{forward} → {back} 应当能指回来");
            }
        }
        assert!(back_pointers("HREF").is_empty());
    }

    #[test]
    fn structural_edges_handle_cfra_cofi_hops_and_base_side_attribute_clears() {
        use e3d_attlib::db1_hash;
        use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
        use e3d_io::record::descriptor::DescriptorValue;
        use e3d_io::record::template::TemplateProvider;
        use e3d_io::record::text::TextFormat;
        use e3d_io::write::RecordDraft;
        use e3d_io::write::record::pack_offset;
        use e3d_model::element_diff::ElementDiff;
        use e3d_model::increment::{IncrementReport, UpdatePlan};
        use e3d_model::ledger::{ChangeLedger, Disposition};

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

        let mut build_db = |file: &std::path::Path, clear_sctn_jois: bool| {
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
            let sctn_attrs: Vec<(&str, DescriptorValue)> = if clear_sctn_jois {
                vec![("JOIE", DescriptorValue::RefNo(rref(21)))]
            } else {
                vec![
                    ("JOIS", DescriptorValue::RefNo(rref(20))),
                    ("JOIE", DescriptorValue::RefNo(rref(21))),
                ]
            };
            let drafts = vec![
                draft_of(1, "WORL", RefNo::new(0, 0), &[5], &[]),
                draft_of(2, "DBMETA", RefNo::new(0, 0), &[3], &[]),
                draft_of(3, "DBMDAT", rref(2), &[], &[]),
                draft_of(4, "MNUM", RefNo::new(0, 0), &[], &[]),
                draft_of(5, "STRU", rref(1), &[10, 20, 21, 30, 40, 41], &[]),
                draft_of(10, "SCTN", rref(5), &[], &sctn_attrs),
                draft_of(20, "SJOI", rref(5), &[], &[("CREF", DescriptorValue::RefNo(rref(10)))]),
                draft_of(21, "PJOI", rref(5), &[], &[("CREF", DescriptorValue::RefNo(rref(10)))]),
                draft_of(30, "CMPF", rref(5), &[], &[("CFRA", DescriptorValue::RefNoArray(vec![rref(40)]))]),
                draft_of(40, "COFI", rref(5), &[], &[("PFRE", DescriptorValue::RefNo(rref(30)))]),
                draft_of(41, "COFI", rref(5), &[], &[("PFRE", DescriptorValue::RefNo(rref(40)))]),
            ];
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
            std::fs::write(file, pages.concat()).expect("write db");
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let base_file = dir.path().join("ams8000_0001_base");
        let target_file = dir.path().join("ams8000_0001_target");
        build_db(&base_file, false);
        build_db(&target_file, true);

        let attlib = binaries.join("attlib.dat");
        let template = template_file_for(&binaries, "DESI").expect("DESI template");
        let open_set = |file: &std::path::Path| {
            let set = Arc::new(DbSet::with_attlib_file(&attlib).expect("attlib"));
            set.add_db(DbFilePin {
                file: file.to_path_buf(),
                template: template.clone(),
                db_type: Some("DESI".into()),
                sesno: Some(1),
            })
            .expect("pin DESI");
            set
        };
        let base = open_set(&base_file);
        let target = open_set(&target_file);

        let attr_diff = |refno: RefNo, noun: &str| ElementDiff {
            refno: refno.to_string(),
            noun: noun.into(),
            type_changed: None,
            owner_changed: None,
            members: None,
            attributes: vec!["DESC".into()],
            opaque: false,
        };
        let mut ledger = ChangeLedger::default();
        for (refno, noun) in [
            (rref(10), "SCTN"),
            (rref(30), "CMPF"),
            (rref(41), "COFI"),
        ] {
            ledger.record(refno, &attr_diff(refno, noun));
            ledger.dispose(refno, Disposition::RolledUp);
        }
        let plan = UpdatePlan {
            regenerate: BTreeSet::new(),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            ledger,
            full_rebuild: None,
            foreign_targets: Vec::new(),
            touched_cable_anchors: Vec::new(),
            report: IncrementReport::default(),
        };

        let edges = read_connection_edges(&plan, &base, &target);
        assert_eq!(edges.unreadable_sources, 0);
        // SCTN.JOIS (cleared on target, retained from Base) + SCTN.JOIE (deduped to 1)
        // + CMPF.CFRA -> COFI 40 + 2-hop COFI 41 -> COFI 40 -> CMPF 30
        assert!(
            edges.edges.iter().any(|e| e.source == rref(10) && e.attribute == "JOIS" && e.target == rref(20) && e.cascades()),
            "{:?}",
            edges.edges
        );
        assert_eq!(
            edges.edges.iter().filter(|e| e.source == rref(10) && e.attribute == "JOIE" && e.target == rref(21)).count(),
            1,
            "unchanged JOIE edge must be deduplicated across Base and Target"
        );
        assert!(
            edges.edges.iter().any(|e| e.source == rref(30) && e.attribute == "CFRA" && e.target == rref(40) && e.cascades()),
            "{:?}",
            edges.edges
        );
        assert!(
            edges.edges.iter().any(|e| e.source == rref(41) && e.attribute == "PFRE" && e.target == rref(30) && e.cascades()),
            "{:?}",
            edges.edges
        );
    }

    #[test]
    fn the_summary_line_tells_the_switch_state_apart() {
        assert!(StructuralConnectionCascade::off().summary_line(8000).contains("cascade off"));
        let on = StructuralConnectionCascade::from_edges(&edge(Some(true), Some(true)), chain);
        let line = on.summary_line(8000);
        assert!(
            line.contains("cascade on")
                && line.contains("far_end_cross_db=0")
                && line.contains("far_end_roots=1")
                && !line.contains("cross-db far ends"),
            "{line}"
        );
    }

    #[cfg(test)]
    mod live {
        use std::path::{Path, PathBuf};
        use e3d_io::db_element::{DbFilePin, template_file_for};
        use super::*;
        use crate::data_interface::direct_store::DirectSchema;
        use crate::data_interface::generation_root::{ enumerate_generation_roots, resolve_delivery_unit_types, };
        use crate::data_interface::window_root_plan::{PersistedRoot, WindowRootSources};
        use crate::fast_model::e3d_model_service::scan_index;

        /// 这些用例读本机安装的 E3D 样例库（DESI），CI 上没有。以前靠 `#[ignore]`
        /// 「文件不在 → 打一行 skip 后 return；文件在 → 继续，失败就是真失败」。
        /// 返回 `false` 表示应当跳过（调用方直接 `return`）。
        fn corpus_ready(what: &str, paths: &[&Path]) -> bool {
            for path in paths {
                if !path.exists() {
                    eprintln!("skip {what}: 语料不在本机（{}）——装了 E3D 样例库的机器上这条会真跑", path.display());
                    return false;
                }
            }
            true
        }
        fn open(schema: &DirectSchema, file: &Path, sesno: u32) -> Arc<DbSet> {
            let set = Arc::new(DbSet::with_attlib_file(schema.template_dir().join("attlib.dat")).expect("attlib"));
            set.add_db(DbFilePin {
                file: file.to_path_buf(),
                template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
                db_type: Some("DESI".into()),
                sesno: Some(sesno),
            })
            .expect("pin DESI");
            set
        }
        fn regen_both_ways(
            schema: &DirectSchema,
            file: &Path,
            base_sesno: u32,
            target_sesno: u32,
        ) -> (
            (StructuralConnectionCascade, Vec<RefnoEnum>),
            (StructuralConnectionCascade, Vec<RefnoEnum>),
        ) {
            let unit_types = resolve_delivery_unit_types(&[]);
            let (base, target) = (open(schema, file, base_sesno), open(schema, file, target_sesno));
            let base_index = scan_index(file, Some(base_sesno)).expect("scan base index");
            let roots_s: Vec<PersistedRoot> =
                enumerate_generation_roots(&base, &base_index.roots, &unit_types)
                    .expect("enumerate base roots")
                    .into_iter()
                    .map(|root| PersistedRoot {
                        refno: root.root,
                        noun: root.noun,
                    })
                    .collect();
            let run = |on: bool| {
                let policy = crate::data_interface::window_root_plan::WindowCollectPolicy::from_options()
                    .with_structural(on);
                let sources = WindowRootSources::collect_with_policy(
                    file,
                    base_sesno,
                    target_sesno,
                    &base,
                    &target,
                    &unit_types,
                    &[],
                    policy,
                )
                .expect("collect");
                assert!(sources.closure.is_complete(), "{:?}", sources.closure.unreadable);
                let impact = sources.impact(&roots_s);
                let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
                let regen: Vec<RefnoEnum> = plan.regen.iter().map(|root| root.root).collect();
                (sources.structural_connection, regen)
            };
            (run(true), run(false))
        }

        /// C1 §2.3 推荐的两个验收窗口：`aps7200_0001` 3→4（94 个 `SJOI` 单独改，`CREF` 指的
        /// `SCTN` 不在同一根下）、`aps250110_0001` 29→30（193 个 `FIXING` 单独改 → `GENSEC`）。
        /// 开关关着对端根进不进 `regen`（表的最后一列）：两窗现在都钉成「关着已全覆盖」——e3d-model 的同库关节级联
        /// - FIXING → GENSEC（aps250110）：e3d-model `plan_update` 自己的同库关节级联（`increment::joint_consumer_of`，
        ///   `d510253`）把指着变更 FIXING 的 GENSEC 放进计划集、成了闭包种子（09-07 关 251 / 开 258，09-30 起两态都是 258）；
        /// - `SJOI` → SCTN（aps7200）：2026-10-23 起同一条级联推广到 SJOI ↔ SCTN（e3d-model `28d0402`），关 6 / 开 8 →
        ///   两态都是 8。这里的 `DbSet` 没挂目录库，读不出目录链的 SJOI 按目录件算（`category::is_catalogue_joint` 的
        /// 只读文件：`AIOS_APS_PROJECT_DIR`（默认 `D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000`）+
        #[test]
        fn live_aps_one_ended_windows_pull_the_far_end_roots_into_regen() {
            let dir =
                PathBuf::from(std::env::var("AIOS_APS_PROJECT_DIR").unwrap_or_else(|_| {
                    r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000".into()
                }));
            if !corpus_ready(
                "aps 的两个单端窗口",
                &[dir.join("aps7200_0001").as_path(), dir.join("aps250110_0001").as_path(),],
            ) {
                return;
            }
            let schema = DirectSchema::open_from_env().expect("E3D template directory");
            let table = [
                ("aps7200_0001", 3u32, 4u32, "SJOI", 94usize, true),
                ("aps250110_0001", 29, 30, "FIXING", 193, true),
            ];
            for (name, base_sesno, target_sesno, noun, census_edges, covered_when_off) in table {
                let file = dir.join(name);
                let ((on, regen_on), (off, regen_off)) = regen_both_ways(&schema, &file, base_sesno, target_sesno);
                println!(
                    "{name} {base_sesno}→{target_sesno}: on={} | regen_on={} regen_off={}",
                    on.summary_line(0),
                    regen_on.len(),
                    regen_off.len()
                );
                assert!(on.enabled && !off.enabled);
                assert!(on.backref_ok >= census_edges, "{name}: 普查数出 {census_edges} 条 {noun} 回指成立的边，这里只读到 {}", on.backref_ok);
                assert!(!on.far_end_roots.is_empty(), "{name}: 对端根集不该为空");
                for root in &on.far_end_roots {
                    assert!(regen_on.contains(root), "{name}: 对端根 {} 该在 regen 里", root.to_pdms_str());
                }
                assert!(on.far_end_cross_db.is_empty(), "{name}: 这一窗的边都在本库，跨库账该是空的：{:?}", on.far_end_cross_db);
                assert!(off.far_end_roots.is_empty(), "{name}: 开关关不该读边");
                let off_set: BTreeSet<RefnoEnum> = regen_off.iter().copied().collect();
                assert!(
                    regen_on
                        .iter()
                        .all(|root| off_set.contains(root) || on.far_end_roots.contains(root)),
                    "{name}: 开关开只能多出对端根"
                );
                if covered_when_off {
                    let missing: Vec<String> = on
                        .far_end_roots
                        .iter()
                        .filter(|root| !off_set.contains(root))
                        .map(|root| root.to_pdms_str())
                        .collect();
                    assert!(missing.is_empty(), "{name}: e3d-model 的同库关节级联该让开关关着也盖住全部对端根，缺 {missing:?}");
                    let on_set: BTreeSet<RefnoEnum> = regen_on.iter().copied().collect();
                    assert_eq!(on_set, off_set, "{name}: 对端根关着已全在，开关开不该再多出根（on={} off={}）", regen_on.len(), regen_off.len());
                } else {
                    assert!(
                        regen_on.len() > regen_off.len(),
                        "{name}: 这是「只改一端」的窗口，开关开必须多出至少一根（on={} off={}）",
                        regen_on.len(),
                        regen_off.len()
                    );
                }
            }
        }

        /// 探针（GitHub #33）：**对端落在另一个 DESI 库时，这条级联读得到吗、上卷得到吗？**
        /// 扫一个项目目录里全部 DESI 库的最新会话，找持连接属性的结构 noun 里 `get_ref` 指向
        /// - 「读到 / 读不到」：在一份**MDB 同款**的 `DbSet`（全部 DESI 都 `add_db`，与生产 `build_set` 同形）
        ///   上跑 `backref_holds`——`Some(true)` = 读到且回指成立；`None` = 对端所在库没注册 / 读挂；
        ///   `WindowRootSources::collect` 里传的那两样（都只有窗口那一个文件），对端在别的库时 `owners.get`
        ///   第一步就是 `None`，预期**空**；
        /// `AIOS_APS_PROJECT_DIR`（默认 `D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000`）+ `AIOS_E3D_TEMPLATE_DIR`。
        #[test]
        fn live_probe_cross_db_structural_connection_edges() {
            use crate::data_interface::db_file_header::DbFileHeader;
            let dir =
                PathBuf::from(std::env::var("AIOS_APS_PROJECT_DIR").unwrap_or_else(|_| {
                    r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000".into()
                }));
            if !corpus_ready("aps000 的跨库结构连接边", &[dir.as_path()]) {
                return;
            }
            let schema = DirectSchema::open_from_env().expect("E3D template directory");
            let unit_types = resolve_delivery_unit_types(&[]);

            // 目录里的 DESI 库：按文件头认，不按名字猜。
            let mut desi: Vec<(u32, PathBuf, u32)> = std::fs::read_dir(&dir)
                .expect("read project dir")
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|path| path.is_file())
                .filter_map(|path| {
                    let header = DbFileHeader::read(&path).ok()?;
                    header
                        .db_type
                        .eq_ignore_ascii_case("DESI")
                        .then(|| (header.dbnum as u32, path, header.latest_sesno()))
                })
                .collect();
            desi.sort();
            desi.dedup_by_key(|(dbnum, _, _)| *dbnum);
            assert!(!desi.is_empty(), "{} 下没有 DESI 库文件", dir.display());
            println!(
                "[probe #33] {} 个 DESI 库：{:?}",
                desi.len(),
                desi.iter().map(|d| d.0).collect::<Vec<_>>()
            );

            // MDB 同款的一份 DbSet：全部 DESI 钉最新（生产 build_set 只把窗口那个库钉在 T，其余钉当前 pin）。
            let all = Arc::new(DbSet::with_attlib_file(schema.template_dir().join("attlib.dat")).expect("attlib"));
            for (_, path, sesno) in &desi {
                all.add_db(DbFilePin {
                    file: path.clone(),
                    template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
                    db_type: Some("DESI".into()),
                    sesno: Some(*sesno),
                })
                .expect("pin DESI");
            }
            struct Lib {
                owners: Arc<BTreeMap<(u32, u32), RefNo>>,
                roots: BTreeSet<(u32, u32)>,
                root_list: Vec<GenerationRoot>,
                elements: Vec<RefNo>,
            }
            let mut libs: BTreeMap<u32, Lib> = BTreeMap::new();
            for (dbnum, path, sesno) in &desi {
                let index = scan_index(path, Some(*sesno)).expect("scan index");
                let root_list = enumerate_generation_roots(&all, &index.roots, &unit_types).expect("enumerate roots");
                let roots = root_list
                    .iter()
                    .map(|root| {
                        let refno = refno_to_e3d(root.root);
                        (refno.word0, refno.word1)
                    })
                    .collect();
                let elements = index
                    .owners
                    .keys()
                    .map(|&(word0, word1)| RefNo::new(word0, word1))
                    .collect();
                libs.insert(
                    *dbnum,
                    Lib { owners: index.owners.clone(), roots, root_list, elements, },
                );
            }
            struct Edge {
                source: RefNo,
                noun: String,
                attribute: &'static str,
                target: RefNo,
            }
            let mut cross: Vec<Edge> = Vec::new();
            let mut same_db = 0usize;
            let mut sources_seen = 0usize;
            for (dbnum, lib) in &libs {
                for refno in &lib.elements {
                    let element = all.element(*refno);
                    let Ok(noun) = element.element_type() else {
                        continue;
                    };
                    let attributes = forward_attributes(&noun);
                    if attributes.is_empty() {
                        continue;
                    }
                    sources_seen += 1;
                    for &attribute in attributes {
                        if !element.has_attribute(attribute).unwrap_or(false) {
                            continue;
                        }
                        let Ok(Some(target)) = element.get_ref(attribute) else {
                            continue;
                        };
                        if !target.is_valid() {
                            continue;
                        }
                        if target.dbno() == *dbnum {
                            same_db += 1;
                        } else {
                            cross.push(Edge { source: *refno, noun: noun.clone(), attribute, target, });
                        }
                    }
                }
            }
            let mut by_pair: BTreeMap<(u32, u32), usize> = BTreeMap::new();
            for edge in &cross {
                *by_pair.entry((edge.source.dbno(), edge.target.dbno())).or_default() += 1;
            }
            println!(
                "[probe #33] 结构 noun 元素 {sources_seen} 个；同库边 {same_db} 条；跨库边 {} 条，按 (源库 → 目标库)：{by_pair:?}",
                cross.len()
            );
            if cross.is_empty() {
                println!("[probe #33] 语料里没有跨库的结构连接边——「读得到 / 上卷不到」在这份语料上无从判别，结论只能从代码形状说");
                return;
            }
            let mut readable = 0usize;
            let mut backref_ok = 0usize;
            let mut production_found = 0usize;
            let mut far_end_lib_found = 0usize;
            let mut target_lib_missing = 0usize;
            for (i, edge) in cross.iter().enumerate() {
                let backref = backref_holds(&all, edge.target, edge.attribute, edge.source);
                if backref.is_some() {
                    readable += 1;
                }
                if backref == Some(true) {
                    backref_ok += 1;
                }
                let src_lib = &libs[&edge.source.dbno()];
                let production = roots_on_owner_chain(&src_lib.owners, &src_lib.roots, edge.target);
                if !production.is_empty() {
                    production_found += 1;
                }
                let far_end = match libs.get(&edge.target.dbno()) {
                    Some(lib) => roots_on_owner_chain(&lib.owners, &lib.roots, edge.target),
                    None => {
                        target_lib_missing += 1;
                        Vec::new()
                    }
                };
                if !far_end.is_empty() {
                    far_end_lib_found += 1;
                }
                if i < 20 {
                    println!(
                        "[probe #33] {} {} .{} → {} | backref={backref:?} | 生产口径上卷={:?} | 对端库自己的根={:?}",
                        edge.noun,
                        edge.source,
                        edge.attribute,
                        edge.target,
                        production.iter().map(|r| r.to_string()).collect::<Vec<_>>(),
                        far_end.iter().map(|r| r.to_string()).collect::<Vec<_>>()
                    );
                }
            }
            println!(
                "[probe #33] 跨库边 {} 条：读到 {readable}（回指成立 {backref_ok}）；生产口径上卷到根 {production_found}；\
                 对端库自己能找到根 {far_end_lib_found}；目标库不在目录里 {target_lib_missing}",
                cross.len()
            );
            assert_eq!(readable + target_lib_missing, cross.len(), "对端库在 DbSet 里就该读得到——读不到的那些不是「库没注册」就是数据问题，逐条看上面的打印");
            assert_eq!(production_found, 0, "生产口径（源库 owner 索引 + 源库 roots_T）对跨库对端本该一根都找不到；找到了说明形状变了，更新 #33 的结论");
            let edges = ConnectionEdges {
                edges: cross
                    .iter()
                    .map(|edge| ConnectionEdge {
                        side: WindowSide::Target,
                        source: edge.source,
                        source_noun: edge.noun.clone(),
                        attribute: edge.attribute,
                        target: edge.target,
                        backref: backref_holds(&all, edge.target, edge.attribute, edge.source),
                        under_stru: under_stru(&all.element(edge.source)),
                    })
                    .collect(),
                sources_read: cross.len(),
                unreadable_sources: 0,
            };
            let cascading = edges.edges.iter().filter(|edge| edge.cascades()).count();
            let mut consulted = 0usize;
            let accounted = StructuralConnectionCascade::from_edges(&edges, |_| {
                consulted += 1;
                Vec::new()
            });
            println!("[probe #33] 拆账后（{cascading} 条会级联）：{}", accounted.summary_line(0));
            assert_eq!(consulted, 0, "跨库对端不该拿本窗的根链去查");
            assert_eq!(accounted.far_end_cross_db.len(), cascading);
            assert_eq!(accounted.far_end_without_root, 0);
            assert!(accounted.far_end_roots.is_empty());
            use crate::data_interface::cross_db_handoff::{ elements_by_dbnum, fold_elements_to_roots, parse_refno, };
            let handoff = elements_by_dbnum(
                accounted
                    .far_end_cross_db
                    .iter()
                    .map(|far_end| far_end.target),
            );
            let mut handed_roots = 0usize;
            for (dbnum, refnos) in &handoff {
                let Some(lib) = libs.get(dbnum) else {
                    println!("[probe #34] dbnum {dbnum} 不在目录里，交接会在 latest_source_version 那一步点名");
                    continue;
                };
                let elements: Vec<RefNo> = refnos.iter().filter_map(|text| parse_refno(text)).collect();
                assert_eq!(elements.len(), refnos.len(), "名单拼得回 refno");
                let folded = fold_elements_to_roots(&lib.owners, &lib.root_list, &elements);
                println!(
                    "[probe #34] 交给 dbnum {dbnum}：{} 个对端 → {} 个根 {:?}；折不出 {:?}",
                    elements.len(),
                    folded.roots.len(),
                    folded
                        .roots
                        .iter()
                        .map(|root| format!("{} {}", root.refno, root.noun))
                        .collect::<Vec<_>>(),
                    folded.unresolved
                );
                assert!(folded.unresolved.is_empty(), "对端库自己能找到根（#33 量过 12/12），交接也必须折得出：{:?}", folded.unresolved);
                let expected: BTreeSet<String> = elements
                    .iter()
                    .flat_map(|element| roots_on_owner_chain(&lib.owners, &lib.roots, *element))
                    .map(|root| refno_from_e3d(root).to_pdms_str())
                    .collect();
                let got: BTreeSet<String> = folded.roots.iter().map(|root| root.refno.clone()).collect();
                assert_eq!(got, expected, "交接折根与同库对端同一口径");
                handed_roots += folded.roots.len();
            }
            println!("[probe #34] 跨库交接：{} 个对端库、{handed_roots} 个根", handoff.len());
            assert!(
                cascading == 0 || handed_roots > 0,
                "有会级联的跨库边就该交得出根"
            );
        }

        /// 九个钉死窗口（`window_root_plan::tests::live_ams8000_pinned_windows_land_in_the_expected_buckets`
        /// `AIOS_PROJAMS_GEOMETRY_FILE`（默认 ams8000_0001）+ `AIOS_E3D_TEMPLATE_DIR`。
        #[test]
        fn live_ams8000_nine_pinned_windows_are_identical_with_the_cascade_on_and_off() {
            let file = PathBuf::from(std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(
                |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into(),
            ));
            if !corpus_ready("ams8000 的九个钉死窗口（结构连接）", &[file.as_path()]) {
                return;
            }
            let schema = DirectSchema::open_from_env().expect("E3D template directory");
            let windows = [
                (255u32, 256u32),
                (195, 196),
                (45, 46),
                (24, 26),
                (266, 267),
                (267, 268),
                (268, 269),
                (269, 270),
                (270, 271),
            ];
            for (base_sesno, target_sesno) in windows {
                let ((on, regen_on), (_, regen_off)) = regen_both_ways(&schema, &file, base_sesno, target_sesno);
                println!(
                    "ams8000 {base_sesno}→{target_sesno}: {} | regen_on={} regen_off={}",
                    on.summary_line(8000),
                    regen_on.len(),
                    regen_off.len()
                );
                assert_eq!(regen_on, regen_off, "ams8000 {base_sesno}→{target_sesno}: 两态 regen 必须逐字相同");
            }
        }

        // e3d-model 这两个月把关节负体接上了：GENSEC 扣 FIXING 的（09-28），SCTN 扣 SJOI / PJOI 的（10-15 起；
        const APS_PROJECT_DIR: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000";
        const AMS_PROJECT_DIR: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000";
        fn project_dir(env: &str, default: &str) -> PathBuf {
            PathBuf::from(std::env::var(env).unwrap_or_else(|_| default.into()))
        }
        struct Site {
            set: Arc<DbSet>,
            owners: Arc<BTreeMap<(u32, u32), RefNo>>,
            roots_t: Vec<GenerationRoot>,
            root_keys: BTreeSet<(u32, u32)>,
        }
        fn site(schema: &DirectSchema, file: &Path, sesno: u32) -> Site {
            let set = open(schema, file, sesno);
            let index = scan_index(file, Some(sesno)).expect("scan index");
            let roots_t =
                enumerate_generation_roots(&set, &index.roots, &resolve_delivery_unit_types(&[])).expect("enumerate roots");
            let root_keys = roots_t
                .iter()
                .map(|root| {
                    let refno = refno_to_e3d(root.root);
                    (refno.word0, refno.word1)
                })
                .collect();
            Site { set, owners: index.owners.clone(), roots_t, root_keys, }
        }
        fn root_chain(site: &Site, element: RefNo) -> Vec<RefnoEnum> {
            roots_on_owner_chain(&site.owners, &site.root_keys, element)
                .into_iter()
                .map(refno_from_e3d)
                .collect()
        }
        fn cascading_edges(site: &Site) -> Vec<ConnectionEdge> {
            let mut edges = Vec::new();
            for &(word0, word1) in site.owners.keys() {
                let _ = read_edges_of(&site.set, RefNo::new(word0, word1), WindowSide::Target, &mut edges);
            }
            edges.retain(|edge| edge.cascades() || edge.target.dbno() != edge.source.dbno());
            edges
        }

        /// 与 `WindowRootSources::collect` 同一个开关分支、与 `impact` 同一次 `expand_touched`。`touched` 按构造全在
        fn regen_if_changed(
            site: &Site,
            source: RefNo,
            noun: &str,
        ) -> (
            StructuralConnectionCascade,
            BTreeSet<RefnoEnum>,
            BTreeSet<RefnoEnum>,
        ) {
            let mut ledger = e3d_model::ledger::ChangeLedger::default();
            ledger.record(
                source,
                &e3d_model::element_diff::ElementDiff {
                    refno: source.to_string(),
                    noun: noun.into(),
                    type_changed: None,
                    owner_changed: None,
                    members: None,
                    attributes: vec!["POS".into()],
                    opaque: false,
                },
            );
            ledger.dispose(source, e3d_model::ledger::Disposition::RolledUp);
            let plan = UpdatePlan {
                regenerate: BTreeSet::new(),
                remove: BTreeSet::new(),
                regenerate_derived: BTreeSet::new(),
                derived_stale: BTreeSet::new(),
                regenerate_marks: BTreeSet::new(),
                remove_marks: BTreeSet::new(),
                ledger,
                full_rebuild: None,
                foreign_targets: Vec::new(),
                touched_cable_anchors: Vec::new(),
                report: e3d_model::increment::IncrementReport::default(),
            };
            let direct: BTreeSet<RefnoEnum> = root_chain(site, source).into_iter().collect();
            let run = |on: bool| {
                let cascade = if on {
                    StructuralConnectionCascade::collect(&plan, &site.set, &site.set, &site.owners, &site.roots_t)
                } else {
                    StructuralConnectionCascade::off()
                };
                let mut touched = direct.clone();
                cascade.expand_touched(&mut touched);
                (cascade, touched)
            };
            let (on, regen_on) = run(true);
            let (off, regen_off) = run(false);
            assert!(on.enabled && !off.enabled);
            (on, regen_on, regen_off)
        }

        #[derive(Debug, Default, Clone, PartialEq, Eq)]
        struct EdgeAccount {
            edges: usize,
            uncovered_when_off: usize,
            disjoint_when_off: usize,
            added_roots: usize,
            added_roots_max: usize,
            elements_off: usize,
            elements_added: usize,
        }

        /// 是梁（`SCTN` / `GENSEC` / `STWALL` / `WALL` 的 `JOIS` / `JOIE`）就是「梁变了 → 它的关节」。
        /// （e3d-model `plan_update` 自己的同库关节级联只管 FIXING ↔ GENSEC 与带目录正体的 SJOI ↔ SCTN，而且它在
        /// - `aps7200_0001`：钢结构，关节与梁常在不同的根下——`PJOI` / `SJOI` 两族都有只靠开关的边；
        /// - `aps7324_0001`：MDS 支架（`/MDS/FT54…` 那 48 根杆所在的库之一）——关节与被切的杆同在一个 FRMW 根下，
        /// - `ams251183_0001`：正式后端所在工程（AMS）里跨根边最多的库；
        /// - `ams8000_0001`：正式后端监听的库，1244 条边全部同根。
        /// 只读文件：`AIOS_APS_PROJECT_DIR` / `AIOS_AMS_PROJECT_DIR`（缺省本机样例工程）+ `AIOS_E3D_TEMPLATE_DIR`。
        #[test]
        fn live_a_changed_joint_pulls_its_beam_into_regen_and_a_changed_beam_pulls_its_joints() {
            let aps = project_dir("AIOS_APS_PROJECT_DIR", APS_PROJECT_DIR);
            let ams = project_dir("AIOS_AMS_PROJECT_DIR", AMS_PROJECT_DIR);
            let files = [
                (aps.join("aps7200_0001"), 11u32),
                (aps.join("aps7324_0001"), 1366),
                (aps.join("aps7350_0001"), 211),
                (ams.join("ams251183_0001"), 15),
                (ams.join("ams8000_0001"), 1143),
            ];
            let paths: Vec<&Path> = files.iter().map(|(file, _)| file.as_path()).collect();
            if !corpus_ready("关节 ↔ 梁的假定源", &paths) {
                return;
            }
            let expected: &[(&str, &str, usize, usize, usize)] = &[
                ("aps7200_0001", "CMPF.CFRA->COFI", 1, 0, 0),
                ("aps7200_0001", "COFI.PFRE->CMPF", 1, 0, 0),
                ("aps7200_0001", "PJOI.CREF->SCTN", 22, 20, 0),
                ("aps7200_0001", "PJOI.CREF->STWALL", 18, 0, 0),
                ("aps7200_0001", "PJOI.CREF->WALL", 2, 0, 0),
                ("aps7200_0001", "SCTN.JOIE->PJOI", 1, 0, 0),
                ("aps7200_0001", "SCTN.JOIE->SJOI", 104, 64, 8),
                ("aps7200_0001", "SCTN.JOIS->PJOI", 21, 18, 0),
                ("aps7200_0001", "SCTN.JOIS->SJOI", 96, 66, 10),
                ("aps7200_0001", "SJOI.CREF->SCTN", 200, 130, 18),
                ("aps7200_0001", "STWALL.JOIE->PJOI", 9, 0, 0),
                ("aps7200_0001", "STWALL.JOIS->PJOI", 9, 0, 0),
                ("aps7200_0001", "WALL.JOIE->PJOI", 1, 0, 0),
                ("aps7200_0001", "WALL.JOIS->PJOI", 1, 0, 0),
                ("aps7324_0001", "FIXING.CREF->GENSEC", 322, 0, 0),
                ("aps7324_0001", "GENSEC.JOIE->FIXING", 181, 0, 0),
                ("aps7324_0001", "GENSEC.JOIS->FIXING", 141, 0, 0),
                ("aps7324_0001", "PJOI.CREF->SCTN", 60, 0, 0),
                ("aps7324_0001", "SCTN.JOIE->PJOI", 60, 0, 0),
                ("aps7324_0001", "SCTN.JOIE->SJOI", 91, 0, 0),
                ("aps7324_0001", "SCTN.JOIS->SJOI", 144, 0, 0),
                ("aps7324_0001", "SJOI.CREF->SCTN", 235, 0, 0),
                ("aps7350_0001", "FIXING.CREF->GENSEC", 326, 0, 0),
                ("aps7350_0001", "GENSEC.JOIE->FIXING", 181, 0, 0),
                ("aps7350_0001", "GENSEC.JOIS->FIXING", 145, 0, 0),
                ("aps7350_0001", "PJOI.CREF->SCTN", 60, 0, 0),
                ("aps7350_0001", "SCTN.JOIE->PJOI", 60, 0, 0),
                ("aps7350_0001", "SCTN.JOIE->SJOI", 91, 0, 0),
                ("aps7350_0001", "SCTN.JOIS->SJOI", 142, 0, 0),
                ("aps7350_0001", "SJOI.CREF->SCTN", 233, 0, 0),
                ("ams251183_0001", "PJOI.CREF->SCTN", 449, 4, 0),
                ("ams251183_0001", "SCTN.JOIE->PJOI", 349, 135, 0),
                ("ams251183_0001", "SCTN.JOIE->SJOI", 2, 0, 0),
                ("ams251183_0001", "SCTN.JOIS->PJOI", 100, 75, 0),
                ("ams251183_0001", "SCTN.JOIS->SJOI", 4, 0, 0),
                ("ams251183_0001", "SJOI.CREF->SCTN", 6, 0, 0),
                ("ams8000_0001", "PJOI.CREF->SCTN", 248, 0, 0),
                ("ams8000_0001", "SCTN.JOIE->PJOI", 124, 0, 0),
                ("ams8000_0001", "SCTN.JOIS->PJOI", 124, 0, 0),
                ("ams8000_0001", "SCTN.JOIS->SUBJ", 374, 0, 0),
                ("ams8000_0001", "SUBJ.CREF->SCTN", 374, 0, 0),
            ];
            let schema = DirectSchema::open_from_env().expect("E3D template directory");
            let mut measured: Vec<(String, String, EdgeAccount)> = Vec::new();
            for (file, sesno) in &files {
                let name = file
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let site = site(&schema, file, *sesno);
                let edges = cascading_edges(&site);
                let mut population: BTreeMap<RefnoEnum, usize> = BTreeMap::new();
                for &(word0, word1) in site.owners.keys() {
                    if let Some(nearest) = root_chain(&site, RefNo::new(word0, word1))
                        .into_iter()
                        .next()
                    {
                        *population.entry(nearest).or_default() += 1;
                    }
                }
                let weigh = |roots: &BTreeSet<RefnoEnum>| -> usize {
                    roots
                        .iter()
                        .map(|root| population.get(root).copied().unwrap_or(0))
                        .sum()
                };
                let mut accounts: BTreeMap<String, EdgeAccount> = BTreeMap::new();
                let mut cross_db = 0usize;
                for edge in &edges {
                    if edge.target.dbno() != edge.source.dbno() {
                        cross_db += 1;
                        println!(
                            "[#34]   跨库：{} {}.{} -> {}（dbnum {}）",
                            edge.source_noun,
                            edge.source,
                            edge.attribute,
                            edge.target,
                            edge.target.dbno()
                        );
                        continue;
                    }
                    let far_noun = site
                        .set
                        .element(edge.target)
                        .element_type()
                        .unwrap_or_else(|_| "?".into());
                    let label = format!("{}.{}->{far_noun}", edge.source_noun, edge.attribute);
                    let (on, regen_on, regen_off) = regen_if_changed(&site, edge.source, &edge.source_noun);
                    let own: BTreeSet<RefnoEnum> = root_chain(&site, edge.source).into_iter().collect();
                    let far = root_chain(&site, edge.target);
                    assert_eq!(regen_off, own, "{name} {label} {}: 开关关着 regen 只该有变更元素自己链上的根", edge.source);
                    assert!(on.backref_ok >= 1, "{name} {label} {}: 开着该读到这条边", edge.source);
                    for root in &far {
                        assert!(
                            regen_on.contains(root),
                            "{name} {label} {} -> {}: 对端链上的根 {} 该在 regen 里",
                            edge.source,
                            edge.target,
                            root.to_pdms_str()
                        );
                    }
                    assert!(
                        regen_on
                            .iter()
                            .all(|root| regen_off.contains(root) || on.far_end_roots.contains(root)),
                        "{name} {label} {}: 开关开只能多出对端根",
                        edge.source
                    );
                    let uncovered = far
                        .first()
                        .is_some_and(|nearest| !regen_off.contains(nearest));
                    let disjoint = !far.is_empty() && far.iter().all(|root| !regen_off.contains(root));
                    let added: BTreeSet<RefnoEnum> = regen_on.difference(&regen_off).copied().collect();
                    let account = accounts.entry(label.clone()).or_default();
                    account.edges += 1;
                    account.uncovered_when_off += usize::from(uncovered);
                    account.disjoint_when_off += usize::from(disjoint);
                    account.added_roots += added.len();
                    account.added_roots_max = account.added_roots_max.max(added.len());
                    account.elements_off += weigh(&regen_off);
                    account.elements_added += weigh(&added);
                    if (uncovered && account.uncovered_when_off <= 2)
                        || (disjoint && account.disjoint_when_off <= 2)
                    {
                        println!(
                            "[#34]   例：{name} {label} {} -> {}{}：变更端的根 {:?}，对端的根 {:?}",
                            edge.source,
                            edge.target,
                            if disjoint {
                                "（根链无交集）"
                            } else {
                                ""
                            },
                            own.iter()
                                .map(|root| root.to_pdms_str())
                                .collect::<Vec<_>>(),
                            far.iter()
                                .map(|root| root.to_pdms_str())
                                .collect::<Vec<_>>()
                        );
                    }
                }
                println!(
                    "[#34] {name}@{sesno}: 元素 {} 根 {} 会级联的边 {}（另有跨库 {cross_db} 条不在这条门里）",
                    site.owners.len(),
                    site.roots_t.len(),
                    edges.len() - cross_db
                );
                for (label, account) in &accounts {
                    println!(
                        "[#34]   (\"{name}\", \"{label}\", {}, {}, {}),",
                        account.edges, account.uncovered_when_off, account.disjoint_when_off
                    );
                    println!(
                        "[#34]   量：{name} {label}: 逐边假定单独改，开着多出的根合计 {}（单条边最多 {}）；\
                         名下元素 关着 {} / 多出 {}",
                        account.added_roots,
                        account.added_roots_max,
                        account.elements_off,
                        account.elements_added
                    );
                    measured.push((name.clone(), label.clone(), account.clone()));
                }
            }
            let measured: Vec<(&str, &str, usize, usize, usize)> = measured
                .iter()
                .map(|(name, label, account)| {
                    (name.as_str(), label.as_str(), account.edges, account.uncovered_when_off, account.disjoint_when_off)
                })
                .collect();
            assert_eq!(measured, expected, "关节 ↔ 梁的账变了：库文件多了会话，或根枚举 / 结构表的口径动了——核一遍再改表");
        }
        fn window_degraded(schema: &DirectSchema, file: &Path, base_sesno: u32, target_sesno: u32) -> Option<String> {
            let unit_types = resolve_delivery_unit_types(&[]);
            let (base, target) = (open(schema, file, base_sesno), open(schema, file, target_sesno));
            let base_index = scan_index(file, Some(base_sesno)).expect("scan base index");
            let roots_s: Vec<PersistedRoot> =
                enumerate_generation_roots(&base, &base_index.roots, &unit_types)
                    .expect("enumerate base roots")
                    .into_iter()
                    .map(|root| PersistedRoot {
                        refno: root.root,
                        noun: root.noun,
                    })
                    .collect();
            let policy = crate::data_interface::window_root_plan::WindowCollectPolicy::from_options()
                .with_structural(false);
            let sources = WindowRootSources::collect_with_policy(
                file,
                base_sesno,
                target_sesno,
                &base,
                &target,
                &unit_types,
                &[],
                policy,
            )
            .expect("collect");
            sources.impact(&roots_s).degraded_reason()
        }

        /// 语料（AMS + APS 两个工程，2026-11-11 的 `cross_root_reference_census`）里这种形状、又没有退化的窗只有
        /// `aps250209_0001` 15→16 与 16→17：`GENSEC.JOIS` / `JOIE` → FIXING，跨根单端边 86 / 35 条。另一个方向
        /// `aps250110_0001` 29→30；`aps250108_0001` 15→16、`aps250112_0001` 18→19 也是 FIXING 单独改，但整窗退化
        #[test]
        fn live_aps_windows_where_only_the_beam_changed_pull_the_joint_roots_into_regen() {
            let dir = project_dir("AIOS_APS_PROJECT_DIR", APS_PROJECT_DIR);
            let file = dir.join("aps250209_0001");
            if !corpus_ready("aps250209 的梁端单独改动窗口", &[file.as_path()]) {
                return;
            }
            let schema = DirectSchema::open_from_env().expect("E3D template directory");
            // (S, T, 普查的「只改 GENSEC 一端」的跨根边数)
            let table = [(15u32, 16u32, 86usize), (16, 17, 35)];
            for (base_sesno, target_sesno, census_edges) in table {
                let label = format!("aps250209_0001 {base_sesno}→{target_sesno}");
                assert_eq!(
                    window_degraded(&schema, &file, base_sesno, target_sesno),
                    None,
                    "{label}: 这一窗不该退化——退化的窗两态必然相同，放在这里就成了空转"
                );
                let ((on, regen_on), (off, regen_off)) = regen_both_ways(&schema, &file, base_sesno, target_sesno);
                let on_set: BTreeSet<RefnoEnum> = regen_on.iter().copied().collect();
                let off_set: BTreeSet<RefnoEnum> = regen_off.iter().copied().collect();
                println!(
                    "[#34] {label}（单独改 GENSEC）: {} | regen_on={} regen_off={}",
                    on.summary_line(0),
                    regen_on.len(),
                    regen_off.len()
                );
                assert!(on.enabled && !off.enabled);
                assert!(
                    on.backref_ok >= census_edges,
                    "{label}: 普查数出 {census_edges} 条只改 GENSEC 一端的跨根边，这里只读到 {}",
                    on.backref_ok
                );
                assert!(!on.far_end_roots.is_empty(), "{label}: 对端根集不该为空");
                for root in &on.far_end_roots {
                    assert!(on_set.contains(root), "{label}: 关节的根 {} 该在 regen 里", root.to_pdms_str());
                }
                assert!(on.far_end_cross_db.is_empty(), "{label}: 这一窗的边都在本库：{:?}", on.far_end_cross_db);
                assert!(off.far_end_roots.is_empty(), "{label}: 开关关不该读边");
                assert_eq!(on_set, off_set, "{label}: 开关关着关节的根也已全在 regen 里，两态集合该相等");
            }
        }
    }
}
