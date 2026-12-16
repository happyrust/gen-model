//! Shared generation-root policy for automatic and manual incremental updates.
//! A model-affecting element resolves to the nearest minimum delivery unit
//! granularity. SITE/ZONE/WORL are hierarchy containers only and are never
//! The MDU type set is project configuration, not a compile-time constant:
//! `delivery_unit_types` in `DbOption.toml` replaces

use aios_surreal_compat::TakeSerde;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use aios_core::{RefU64, RefnoEnum};
use anyhow::Context;
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
pub use e3d_model::roots::{
    COARSE_HIERARCHY_NOUNS, CoreGranularityCoverage, DEFAULT_DELIVERY_UNIT_TYPES,
    GenerationRootKind, MAX_ANCESTOR_DEPTH, NON_DELIVERY_UNIT_NOUNS,
    core_noun_granularity_coverage, core_primitive_bits, core_significant_bit, core_toplevel_bit,
    is_coarse_hierarchy_noun, is_component_only_noun, is_delivery_unit_noun, noun_is_primitive,
    noun_is_significant,
};
use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::store_ops::pe_hierarchy::{ReadVia, read_in_order};
use crate::e3d_direct::primitives::is_loop_container_noun;

#[cfg(test)]
const CORE_NOUN_GRANULARITY_SNAPSHOT_JSON: &str =
    include_str!("../../tests/fixtures/core-noun-granularity-e3d31.json");

#[cfg(test)]
#[derive(Deserialize)]
struct GranularityFieldSnapshot {
    nouns: HashMap<String, bool>,
}

#[cfg(test)]
#[derive(Deserialize)]
struct GranularityFieldsSnapshot {
    significant: GranularityFieldSnapshot,
    primitive_a: GranularityFieldSnapshot,
    primitive_b: GranularityFieldSnapshot,
    toplevel: GranularityFieldSnapshot,
}

#[cfg(test)]
#[derive(Deserialize)]
struct GranularitySnapshot {
    fields: GranularityFieldsSnapshot,
}

pub(crate) fn normalized_noun(noun: &str) -> String { e3d_model::roots::normalized_noun(noun) }

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GenerationNode {
    pub owner: Option<RefnoEnum>,
    pub noun: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationRoot {
    pub root: RefnoEnum,
    pub noun: String,
    pub name: String,
    pub kind: GenerationRootKind,
}

/// Append trimmed, upper-cased, de-duplicated nouns to `out`.
/// the configuration says. Rejected entries are returned so the caller can
/// report a misconfiguration instead of silently narrowing the set.
fn extend_unit_types<'a>(out: &mut Vec<String>, raw_types: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut rejected = Vec::new();
    for raw in raw_types {
        let noun = raw.trim().to_ascii_uppercase();
        if noun.is_empty() || out.iter().any(|candidate| candidate == &noun) {
            continue;
        }
        if is_coarse_hierarchy_noun(&noun) || NON_DELIVERY_UNIT_NOUNS.contains(&noun.as_str()) {
            rejected.push(noun);
            continue;
        }
        out.push(noun);
    }
    rejected
}

/// Defaults ∪ configured additions.
pub fn resolve_delivery_unit_types(appended: &[String]) -> Vec<String> {
    resolve_delivery_unit_types_from_config(None, appended)
}

/// Resolve the effective delivery-unit type set from project configuration.
/// `configured` (`delivery_unit_types`) replaces the defaults outright when
/// ignored once `configured` is present.
pub fn resolve_delivery_unit_types_from_config(configured: Option<&[String]>, appended: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let rejected = match configured {
        Some(configured) => extend_unit_types(&mut out, configured),
        None => {
            out.extend(
                DEFAULT_DELIVERY_UNIT_TYPES
                    .iter()
                    .map(|noun| noun.to_string()),
            );
            extend_unit_types(&mut out, appended)
        }
    };
    if !rejected.is_empty() {
        log::warn!("最小交付单元配置忽略了非交付类型 {:?}", rejected);
    }
    out
}

/// Effective delivery-unit types for the running project.
/// Cached: the underlying `DbOption.toml` is read once per process, matching
/// `aios_core::get_db_option()`.
pub fn configured_delivery_unit_types() -> Vec<String> {
    static INSTANCE: OnceLock<Vec<String>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            let ext = crate::options::get_db_option_ext();
            let types = resolve_delivery_unit_types_from_config(
                ext.delivery_unit_types.as_deref(),
                ext.append_delivery_unit_types.as_deref().unwrap_or(&[]),
            );
            println!("最小交付单元类型: {:?}", types);
            types
        })
        .clone()
}

fn collect_chain(
    start: RefnoEnum,
    mut lookup: impl FnMut(RefnoEnum) -> Option<GenerationNode>,
) -> Option<Vec<(RefnoEnum, GenerationNode)>> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut current = start;

    for _ in 0..MAX_ANCESTOR_DEPTH {
        if !seen.insert(current) {
            return None;
        }
        let Some(node) = lookup(current) else {
            break;
        };
        let owner = node.owner.filter(|owner| *owner != current);
        let stop = owner.is_none() || is_coarse_hierarchy_noun(&node.noun);
        chain.push((current, node));
        if stop {
            break;
        }
        current = owner.expect("checked above");
    }
    Some(chain)
}

fn delivery_root(chain: &[(RefnoEnum, GenerationNode)], unit_types: &[String]) -> Option<GenerationRoot> {
    chain
        .iter()
        .find(|(_, node)| is_delivery_unit_noun(&node.noun, unit_types))
        .map(|(root, node)| GenerationRoot {
            root: *root,
            noun: node.noun.trim().to_ascii_uppercase(),
            name: node.name.clone(),
            kind: GenerationRootKind::DeliveryUnit,
        })
}

fn normal_root(root: RefnoEnum, node: &GenerationNode) -> GenerationRoot {
    GenerationRoot {
        root,
        noun: node.noun.trim().to_ascii_uppercase(),
        name: node.name.clone(),
        kind: GenerationRootKind::Normal,
    }
}

fn significant_point_container_is_its_own_root_with(
    noun: &str,
    significant_over_point: bool,
    significant_bit: impl Fn(&str) -> Option<bool>,
) -> bool {
    significant_over_point
        && is_loop_container_noun(noun)
        && significant_bit(noun) == Some(true)
}

/// T2b / Core3D R9：字典判 point 容器、core 位表却**明确**判显著的 noun，开关
fn significant_point_container_is_its_own_root(noun: &str, significant_bit: impl Fn(&str) -> Option<bool>) -> bool {
    significant_point_container_is_its_own_root_with(
        noun,
        crate::options::model_significant_over_point(),
        significant_bit,
    )
}

/// Resolve a changed element:
/// 3. if the owner is SITE/ZONE/WORL (or missing), the element itself;
pub fn resolve_element_generation_root(
    refno: RefnoEnum,
    unit_types: &[String],
    lookup: impl FnMut(RefnoEnum) -> Option<GenerationNode>,
) -> Option<GenerationRoot> {
    resolve_element_generation_root_with_significant_over_point(
        refno,
        unit_types,
        crate::options::model_significant_over_point(),
        lookup,
    )
}

pub(crate) fn resolve_element_generation_root_with_significant_over_point(
    refno: RefnoEnum,
    unit_types: &[String],
    significant_over_point: bool,
    lookup: impl FnMut(RefnoEnum) -> Option<GenerationNode>,
) -> Option<GenerationRoot> {
    let chain = collect_chain(refno, lookup)?;
    if let Some(root) = delivery_root(&chain, unit_types) {
        return Some(root);
    }

    let (self_refno, self_node) = chain.first()?;
    if significant_point_container_is_its_own_root_with(
        &self_node.noun,
        significant_over_point,
        core_significant_bit,
    ) {
        return Some(normal_root(*self_refno, self_node));
    }
    if is_coarse_hierarchy_noun(&self_node.noun) {
        return None;
    }

    for (owner_refno, owner_node) in chain.iter().skip(1) {
        if is_loop_container_noun(&owner_node.noun) || is_component_only_noun(&owner_node.noun) {
            continue;
        }
        if is_coarse_hierarchy_noun(&owner_node.noun) {
            return (!is_loop_container_noun(&self_node.noun))
                .then(|| normal_root(*self_refno, self_node));
        }
        return Some(normal_root(*owner_refno, owner_node));
    }

    (!is_loop_container_noun(&self_node.noun)).then(|| normal_root(*self_refno, self_node))
}

/// Resolve an old/new OWNER reference. The owner itself is the normal
/// granularity candidate (after crossing loop containers), while an enclosing
pub fn resolve_owner_generation_root(
    owner: RefnoEnum,
    unit_types: &[String],
    lookup: impl FnMut(RefnoEnum) -> Option<GenerationNode>,
) -> Option<GenerationRoot> {
    let chain = collect_chain(owner, lookup)?;
    if let Some(root) = delivery_root(&chain, unit_types) {
        return Some(root);
    }

    chain
        .iter()
        .find(|(_, node)| {
            !is_loop_container_noun(&node.noun) && !is_component_only_noun(&node.noun)
        })
        .and_then(|(root, node)| {
            (!is_coarse_hierarchy_noun(&node.noun)).then(|| normal_root(*root, node))
        })
}

async fn load_live_chain(start: RefnoEnum) -> anyhow::Result<Vec<(RefnoEnum, GenerationNode)>> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut current = start;

    for _ in 0..MAX_ANCESTOR_DEPTH {
        if !seen.insert(current) {
            anyhow::bail!("owner chain contains a cycle at {current}");
        }
        let Some(pe) = aios_core::get_pe(current).await? else {
            break;
        };
        let owner = (pe.owner.is_valid() && pe.owner != current).then_some(pe.owner);
        let stop = owner.is_none() || is_coarse_hierarchy_noun(&pe.noun);
        chain.push((
            current,
            GenerationNode { owner, noun: pe.noun, name: pe.name, },
        ));
        if stop {
            break;
        }
        current = owner.expect("checked above");
    }
    Ok(chain)
}

pub async fn resolve_live_element_generation_root(
    refno: RefnoEnum,
    unit_types: &[String],
) -> anyhow::Result<Option<GenerationRoot>> {
    let chain = load_live_chain(refno).await?;
    Ok(resolve_element_generation_root(
        refno,
        unit_types,
        |candidate| {
            chain
                .iter()
                .find(|(node_refno, _)| *node_refno == candidate)
                .map(|(_, node)| node.clone())
        },
    ))
}

/// 按**指定库**批量解析生成根，整批共用一份 owner 链缓存。
/// 解析阶段的删除与修改都渲染成 `UPDATE pe:…`，而 `UPDATE` 命不中记录就是空操作，
/// 暂存库起点又是空的——这两类目标在窗口内查无此行，归属会静默解析成 `None`。
pub async fn resolve_generation_roots_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    Ok(
        resolve_generation_roots_with_targets_on(db, refnos, unit_types)
            .await?
            .into_iter()
            .map(|(_, root)| root)
            .collect(),
    )
}

/// 与 [`resolve_generation_roots_on`] 相同，但保留“输入元素 → 生成根”配对。
/// 房间面板补偿需要把多个缺失 PANE 合并到同一个生成根，同时在生成完成后逐块验证；
pub async fn resolve_generation_roots_with_targets_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    unit_types: &[String],
) -> anyhow::Result<Vec<(RefnoEnum, GenerationRoot)>> {
    resolve_generation_roots_with_targets_via(ReadVia::Connection(db), refnos, unit_types).await
}

/// [`resolve_generation_roots_on`] 的持久层大批量版：整块预读 `pe` 那一步在块多时分到写道上读
pub(crate) async fn resolve_generation_roots_durable(
    refnos: &[RefnoEnum],
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    Ok(
        resolve_generation_roots_with_targets_via(ReadVia::Durable, refnos, unit_types)
            .await?
            .into_iter()
            .map(|(_, root)| root)
            .collect(),
    )
}

async fn resolve_generation_roots_with_targets_via(
    via: ReadVia<'_>,
    refnos: &[RefnoEnum],
    unit_types: &[String],
) -> anyhow::Result<Vec<(RefnoEnum, GenerationRoot)>> {
    let db = via.connection();
    let mut nodes: HashMap<RefnoEnum, Option<GenerationNode>> = HashMap::new();
    if refnos.len() >= PRELOAD_NODES_AT {
        match resolve_generation_roots_from_tree_idx(via, refnos, unit_types).await {
            Ok(Some(resolved)) => return Ok(resolved),
            Ok(None) => {}
            Err(error) => {
                log::warn!("[tree_idx] 批量解生成根出错，改走 pe 预读: {error:#}");
            }
        }
        preload_nodes(via, refnos, &mut nodes).await;
    }
    let mut roots = Vec::new();
    for &refno in refnos {
        load_chain_into(db, refno, &mut nodes).await?;
        let resolved = resolve_element_generation_root(refno, unit_types, |candidate| {
            nodes.get(&candidate).cloned().flatten()
        });
        if let Some(root) = resolved {
            roots.push((refno, root));
        }
    }
    Ok(roots)
}

fn resolve_element_generation_root_from_nodes<'a>(
    start: RefU64,
    nodes: &'a HashMap<RefU64, (Option<RefU64>, String)>,
    unit_types: &[String],
    chain: &mut Vec<(RefU64, &'a str)>,
) -> Option<(RefU64, &'a str, GenerationRootKind)> {
    chain.clear();
    let mut current = start;
    for _ in 0..MAX_ANCESTOR_DEPTH {
        if chain.iter().any(|(visited, _)| *visited == current) {
            return None;
        }
        let Some((owner, noun)) = nodes.get(&current) else {
            break;
        };
        let owner = owner.filter(|&o| o != current);
        let stop = owner.is_none() || is_coarse_hierarchy_noun(noun);
        chain.push((current, noun.as_str()));
        if stop {
            break;
        }
        current = owner.expect("checked above");
    }

    if let Some(&(root, noun)) = chain
        .iter()
        .find(|(_, noun)| is_delivery_unit_noun(noun, unit_types))
    {
        return Some((root, noun, GenerationRootKind::DeliveryUnit));
    }

    let &(self_refno, self_noun) = chain.first()?;
    if significant_point_container_is_its_own_root(self_noun, core_significant_bit) {
        return Some((self_refno, self_noun, GenerationRootKind::Normal));
    }
    if is_coarse_hierarchy_noun(self_noun) {
        return None;
    }

    for &(owner_refno, owner_noun) in chain.iter().skip(1) {
        if is_loop_container_noun(owner_noun) || is_component_only_noun(owner_noun) {
            continue;
        }
        if is_coarse_hierarchy_noun(owner_noun) {
            return (!is_loop_container_noun(self_noun)).then_some((
                self_refno,
                self_noun,
                GenerationRootKind::Normal,
            ));
        }
        return Some((owner_refno, owner_noun, GenerationRootKind::Normal));
    }

    (!is_loop_container_noun(self_noun)).then_some((self_refno, self_noun, GenerationRootKind::Normal))
}

/// 仅解出覆盖 `refnos` 的去重后生成根 `RefnoEnum`（保首次出现序），不回读 `pe.name`。
pub(crate) fn resolve_generation_root_refnos_from_nodes(
    refnos: &[RefnoEnum],
    nodes: &HashMap<RefU64, (Option<RefU64>, String)>,
    unit_types: &[String],
) -> Vec<RefnoEnum> {
    let mut chain = Vec::with_capacity(MAX_ANCESTOR_DEPTH);
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    for &refno in refnos {
        if let Some((root, _, _)) = resolve_element_generation_root_from_nodes(
            refno.refno(),
            nodes,
            unit_types,
            &mut chain,
        ) {
            if seen.insert(root) {
                roots.push(RefnoEnum::from(root));
            }
        }
    }
    roots
}

/// 用已构造好的 `(owner, noun)` 图批量解生成根并仅对唯一根回读 `pe.name`。
pub(crate) async fn resolve_generation_roots_from_nodes(
    via: ReadVia<'_>,
    refnos: &[RefnoEnum],
    nodes: &HashMap<RefU64, (Option<RefU64>, String)>,
    unit_types: &[String],
) -> anyhow::Result<Vec<(RefnoEnum, GenerationRoot)>> {
    let mut chain = Vec::with_capacity(MAX_ANCESTOR_DEPTH);
    let mut resolved = Vec::with_capacity(refnos.len());
    let mut root_keys_set = HashSet::new();
    for &refno in refnos {
        if let Some((root_u64, noun, kind)) = resolve_element_generation_root_from_nodes(
            refno.refno(),
            nodes,
            unit_types,
            &mut chain,
        ) {
            let root = RefnoEnum::from(root_u64);
            root_keys_set.insert(root);
            resolved.push((
                refno,
                GenerationRoot { root, noun: normalized_noun(noun), name: String::new(), kind, },
            ));
        }
    }
    if resolved.is_empty() {
        return Ok(resolved);
    }

    let mut unique_roots: Vec<RefnoEnum> = root_keys_set.into_iter().collect();
    unique_roots.sort_by_key(|r| r.refno().0);
    let statements = unique_roots
        .chunks(PRELOAD_NODES_BATCH)
        .map(|chunk| {
            let keys = chunk.iter().map(RefnoEnum::to_pe_key).collect::<Vec<_>>().join(",");
            format!("SELECT VALUE [id, name ?? ''] FROM [{keys}];")
        })
        .collect::<Vec<_>>();
    let mut names: HashMap<RefnoEnum, String> = HashMap::with_capacity(unique_roots.len());
    read_in_order(via, statements, |_, response| {
        let mut resp = response?.check()?;
        for (id, name) in resp.take_serde::<Vec<(aios_surreal_compat::Thing, String)>>(0)? {
            let refno = RefnoEnum::from(id);
            if refno.is_valid() {
                names.insert(refno, name);
            }
        }
        Ok(())
    })
    .await?;

    for (_, root) in &mut resolved {
        if let Some(name) = names.get(&root.root) {
            root.name = name.clone();
        }
    }
    Ok(resolved)
}

async fn resolve_generation_roots_from_tree_idx(
    via: ReadVia<'_>,
    refnos: &[RefnoEnum],
    unit_types: &[String],
) -> anyhow::Result<Option<Vec<(RefnoEnum, GenerationRoot)>>> {
    let Some(index_nodes) =
        crate::store_ops::pe_hierarchy::resolve_nodes_for_generation_roots_on(via.connection(), refnos).await?
    else {
        return Ok(None);
    };
    let resolved = resolve_generation_roots_from_nodes(via, refnos, &index_nodes, unit_types).await?;
    Ok(Some(resolved))
}

/// 一次要解析的元素到这个数才整块预读：少的时候逐条读，多半只读得到几个祖先。
const PRELOAD_NODES_AT: usize = 64;
/// 整块预读一块读多少个 `pe`。同时在飞几块、块多时分到哪几条连接上，由 `store_ops::read_via::read_in_order` 定。
const PRELOAD_NODES_BATCH: usize = 256;

/// 把 `refnos` 自己的 `pe` 行整块读进 `nodes`，省掉 [`load_chain_into`] 里逐个元素的那一次往返。
/// 一棵大子树的元素互为祖先，逐个读就是「每个元素一次往返」：7997 最大的 SITE 有 75,969 个元素，
async fn preload_nodes(
    via: ReadVia<'_>,
    refnos: &[RefnoEnum],
    nodes: &mut HashMap<RefnoEnum, Option<GenerationNode>>,
) {
    let statements = refnos
        .chunks(PRELOAD_NODES_BATCH)
        .map(|chunk| {
            let keys = chunk.iter().map(RefnoEnum::to_pe_key).collect::<Vec<_>>().join(",");
            format!("SELECT VALUE id FROM [{keys}]; SELECT * OMIT id FROM [{keys}];")
        })
        .collect::<Vec<_>>();
    let read = read_in_order(via, statements, |_, response| {
        let loaded = response
            .map_err(anyhow::Error::from)
            .and_then(|mut response| {
                let ids = response.take::<Vec<aios_surreal_compat::Thing>>(0)?;
                let rows = response.take_serde::<Vec<aios_core::pe::SPdmsElement>>(1)?;
                Ok((ids, rows))
            });
        let (ids, rows) = match loaded {
            Ok(chunk) => chunk,
            Err(error) => {
                log::debug!("[生成根] 整块预读 pe 失败，这一块退回逐个读: {error:#}");
                return Ok(());
            }
        };
        if ids.len() != rows.len() {
            return Ok(());
        }
        for (id, pe) in ids.into_iter().zip(rows) {
            let refno = RefnoEnum::from(id);
            if !refno.is_valid() || pe.refno != refno {
                continue;
            }
            nodes.entry(refno).or_insert_with(|| {
                Some(GenerationNode {
                    owner: (pe.owner.is_valid() && pe.owner != refno).then_some(pe.owner),
                    noun: pe.noun,
                    name: pe.name,
                })
            });
        }
        Ok(())
    })
    .await;
    if let Err(error) = read {
        log::debug!("[生成根] 整块预读 pe 没读完，没读到的退回逐个读: {error:#}");
    }
}

/// 把 `start` 到根的整条 owner 链读进 `nodes`；已缓存的祖先不再查库。
async fn load_chain_into(
    db: &Surreal<Any>,
    start: RefnoEnum,
    nodes: &mut HashMap<RefnoEnum, Option<GenerationNode>>,
) -> anyhow::Result<()> {
    let mut current = start;
    let mut seen = HashSet::new();

    for _ in 0..MAX_ANCESTOR_DEPTH {
        if !seen.insert(current) {
            anyhow::bail!("owner chain contains a cycle at {current}");
        }
        let node = match nodes.get(&current) {
            Some(cached) => cached.clone(),
            None => {
                let node = aios_core::get_pe_on(db, current)
                    .await?
                    .map(|pe| GenerationNode {
                        owner: (pe.owner.is_valid() && pe.owner != current).then_some(pe.owner),
                        noun: pe.noun,
                        name: pe.name,
                    });
                nodes.insert(current, node.clone());
                node
            }
        };
        let Some(node) = node else { return Ok(()) };
        if is_coarse_hierarchy_noun(&node.noun) {
            return Ok(());
        }
        let Some(owner) = node.owner else {
            return Ok(());
        };
        current = owner;
    }
    Ok(())
}

pub async fn resolve_live_owner_generation_root(
    owner: RefnoEnum,
    unit_types: &[String],
) -> anyhow::Result<Option<GenerationRoot>> {
    let chain = load_live_chain(owner).await?;
    Ok(resolve_owner_generation_root(
        owner,
        unit_types,
        |candidate| {
            chain
                .iter()
                .find(|(node_refno, _)| *node_refno == candidate)
                .map(|(_, node)| node.clone())
        },
    ))
}

// 子树枚举：一个根（通常是 WORL）之下的全部生成根，读文件不读 `pe`（ADR-056 N7）。

/// 枚举器眼里的一个元素：noun、文件里存的 NAME、按**存储原序**的直接成员。
/// 取数适配各自负责把 direct attmap（`TYPE` / `NAME` / `members`）或 e3d-io
/// `DbElement`（`element_type` / `stored_name` / `member_refnos`）投影成这个形状；
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubtreeElement {
    pub noun: String,
    pub name: String,
    /// 成员原序是语义的一部分（BRAN 的成员序就是管路走向），不排序不去重。
    pub members: Vec<RefnoEnum>,
}

/// `root` 子树（含它自己）里的全部生成根，按存储成员序前序排列。
/// 口径与 direct 模式 `/model/ensure` 一直用的那段一致：交付单元优先，进了交付单元
/// 这是 direct 按需选根（`DirectStore` 适配，`direct_tree.rs`）与增量规划器文件侧
/// 根枚举（[`enumerate_generation_roots`]，e3d-io `DbSet` 适配）**共用的唯一一段遍历**。
fn root_from_e3d(root: e3d_model::roots::GenerationRoot) -> GenerationRoot {
    GenerationRoot { root: refno_from_e3d(root.root), noun: root.noun, name: root.name, kind: root.kind, }
}

pub fn enumerate_generation_roots_in_subtree(
    root: RefnoEnum,
    unit_types: &[String],
    mut lookup: impl FnMut(RefnoEnum) -> anyhow::Result<SubtreeElement>,
) -> anyhow::Result<Vec<GenerationRoot>> {
    e3d_model::roots::enumerate_generation_roots_in_subtree(
        refno_to_e3d(root),
        unit_types,
        |refno| {
            let elem = lookup(refno_from_e3d(refno))?;
            Ok(e3d_model::roots::SubtreeElement {
                noun: elem.noun,
                name: elem.name,
                members: elem.members.into_iter().map(refno_to_e3d).collect(),
            })
        },
    )
    .map(|roots| roots.into_iter().map(root_from_e3d).collect())
}

pub(crate) fn enumerate_from_seeds(
    seeds: impl IntoIterator<Item = (RefnoEnum, bool)>,
    unit_types: &[String],
    mut claim: impl FnMut(RefnoEnum) -> bool,
    mut lookup: impl FnMut(RefnoEnum) -> anyhow::Result<SubtreeElement>,
) -> anyhow::Result<Vec<GenerationRoot>> {
    e3d_model::roots::enumerate_from_seeds(
        seeds
            .into_iter()
            .map(|(refno, inside)| (refno_to_e3d(refno), inside)),
        unit_types,
        |refno| claim(refno_from_e3d(refno)),
        |refno| {
            let elem = lookup(refno_from_e3d(refno))?;
            Ok(e3d_model::roots::SubtreeElement {
                noun: elem.noun,
                name: elem.name,
                members: elem.members.into_iter().map(refno_to_e3d).collect(),
            })
        },
    )
    .map(|roots| roots.into_iter().map(root_from_e3d).collect())
}

/// e3d-io `RefNo` → `RefnoEnum`（两个 u32 字拼成一个 u64）。
pub fn refno_from_e3d(refno: RefNo) -> RefnoEnum { RefnoEnum::from(RefU64::from_two_nums(refno.word0, refno.word1)) }

/// `RefnoEnum` → e3d-io `RefNo`；会话引用（`SesRef`）只取它的 refno 部分。
pub(crate) fn refno_to_e3d(refno: RefnoEnum) -> RefNo {
    let raw = refno.refno().0;
    RefNo::new((raw >> 32) as u32, raw as u32)
}

pub fn subtree_element_from_set(set: &std::sync::Arc<DbSet>, refno: RefnoEnum) -> anyhow::Result<SubtreeElement> {
    let elem = e3d_model::roots::subtree_element_from_set(set, refno_to_e3d(refno))?;
    Ok(SubtreeElement {
        noun: elem.noun,
        name: elem.name,
        members: elem.members.into_iter().map(refno_from_e3d).collect(),
    })
}

pub fn enumerate_generation_roots(
    set: &std::sync::Arc<DbSet>,
    roots: &[RefNo],
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    e3d_model::roots::enumerate_generation_roots(set, roots, unit_types)
        .map(|items| items.into_iter().map(root_from_e3d).collect())
}

/// `pe` 持久层重建的本库生成根清单（issue #56，2026-10-19）。
/// 树顶 = `owner` 缺失 / 无效（`pe:0_0`）/ 指向库外 / 自指的元素。属主在别库的
pub async fn enumerate_durable_generation_roots(
    dbnum: u32,
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    enumerate_durable_generation_roots_on(&aios_core::SUL_DB, dbnum, unit_types).await
}

async fn enumerate_durable_generation_roots_on(
    db: &Surreal<Any>,
    dbnum: u32,
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    use std::str::FromStr;
    #[derive(Debug, Deserialize)]
    struct PeRow {
        refno: String,
        noun: Option<String>,
        owner: Option<String>,
    }
    let mut resp = db
        .query(format!(
            "SELECT record::id(id) AS refno, noun, \
             IF type::is_record(owner) {{ record::id(owner) }} ELSE {{ NONE }} AS owner \
             FROM pe WHERE dbnum = {dbnum}"
        ))
        .await?.check()?;
    let rows: Vec<PeRow> = resp.take_serde(0)?;
    let rows = rows
        .iter()
        .filter_map(|row| {
            let refno = RefU64::from_str(&row.refno).ok().map(RefnoEnum::from)?;
            let owner = row
                .owner
                .as_deref()
                .and_then(|raw| RefU64::from_str(raw).ok())
                .map(RefnoEnum::from);
            Some((refno, row.noun.clone().unwrap_or_default(), owner))
        })
        .collect::<Vec<_>>();
    durable_roots_from_pe_rows(&rows, unit_types)
}

/// `pe` 行（refno / noun / owner）→ 根清单：[`enumerate_durable_generation_roots`]
/// 的纯函数部分。行序无关；`members` 按 `owner` 反查装回。属主缺失 / 指向表外 /
fn durable_roots_from_pe_rows(
    rows: &[(RefnoEnum, String, Option<RefnoEnum>)],
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    let mut elements: HashMap<RefnoEnum, SubtreeElement> = HashMap::with_capacity(rows.len());
    let mut owners: HashMap<RefnoEnum, RefnoEnum> = HashMap::with_capacity(rows.len());
    for (refno, noun, owner) in rows {
        elements.entry(*refno).or_insert_with(|| SubtreeElement {
            noun: noun.clone(),
            name: String::new(),
            members: Vec::new(),
        });
        if let Some(owner) = owner.filter(|owner| owner.is_valid() && owner != refno) {
            owners.insert(*refno, owner);
        }
    }
    // 成员按 `pe` 行序装回（`owners` 是 HashMap、迭代序不定）：输出顺序确定即可，
    for (refno, _, _) in rows {
        if let Some(owner) = owners.get(refno) {
            if let Some(parent) = elements.get_mut(owner) {
                parent.members.push(*refno);
            }
        }
    }
    let mut tops: Vec<RefnoEnum> = elements
        .keys()
        .filter(|refno| {
            owners
                .get(refno)
                .is_none_or(|owner| !elements.contains_key(owner))
        })
        .copied().collect();
    tops.sort_by_key(|refno| refno.refno().0);
    let mut out = Vec::new();
    for top in tops {
        out.extend(enumerate_generation_roots_in_subtree(
            top,
            unit_types,
            |refno| {
                elements
                    .get(&refno)
                    .cloned()
                    .with_context(|| format!("pe row for {refno} missing from durable root plan"))
            },
        )?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::pdms_types::RefU64;
    use std::collections::HashMap;

    fn r(id: u32) -> RefnoEnum { RefU64::from_two_nums(24381, id).into() }

    fn owned(types: &[&str]) -> Vec<String> { types.iter().map(|noun| noun.to_string()).collect() }

    fn granularity_field(snapshot: &serde_json::Value, name: &str) -> serde_json::Value {
        snapshot["fields"][name].clone()
    }

    fn nouns_where_true(field: &serde_json::Value) -> HashSet<String> {
        field["nouns"]
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, value)| value.as_bool() == Some(true))
            .map(|(noun, _)| noun.clone())
            .collect()
    }

    /// in `model_impact.rs`: the counts have to add up, `unknown` may not leak into
    #[test]
    fn core_noun_granularity_snapshot_is_complete_and_self_consistent() {
        let snapshot: serde_json::Value = serde_json::from_str(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON).unwrap();
        assert_eq!(snapshot["schema"], 3);
        assert_eq!(snapshot["core_sha256"], "668783707a924c343759e99e8676fa8482d14987f4d83f10a83246001a7f5c18");
        assert_eq!(snapshot["count"], 1931);

        // `toplevel` carries `None`: it came from the offline dictionary, not from
        let expected = [
            ("significant", 90536458u64, Some(0), 127usize),
            ("primitive_a", 659518, Some(0), 347),
            ("primitive_b", 196958940, Some(0), 112),
            ("toplevel", 661628, None, 211),
        ];
        assert_eq!(snapshot["fields"].as_object().unwrap().len(), expected.len());
        for (name, field_id, field_type, true_count) in expected {
            let field = granularity_field(&snapshot, name);
            assert_eq!(field["field_id"], field_id, "{name} field id");
            match field_type {
                Some(value) => assert_eq!(field["field_type"], value, "{name} field type"),
                None => assert!(field["field_type"].is_null(), "{name} field type"),
            }
            assert_eq!(field["resolved_count"], 1931, "{name} resolved");
            assert_eq!(field["unknown_count"], 0, "{name} unknown");
            assert_eq!(field["not_found_count"], 0, "{name} nouns not found");
            assert_eq!(field["true_count"], true_count, "{name} true count");
            assert_eq!(field["false_count"], 1931 - true_count, "{name} false count");
            assert!(
                field["non_binary_values"].as_array().unwrap().is_empty(),
                "{name} is a bool field and must not carry non-binary values"
            );
            let nouns = field["nouns"].as_object().unwrap();
            assert_eq!(nouns.len(), 1931, "{name} resolved map");
            assert_eq!(
                nouns
                    .values()
                    .filter(|value| value.as_bool() == Some(true))
                    .count(),
                true_count,
                "{name} true entries"
            );
            for row in field["unknown"].as_array().unwrap() {
                let noun = row["noun"].as_str().unwrap();
                assert!(!nouns.contains_key(noun), "{name}: unknown leaked: {noun}");
            }
        }
        assert_eq!(granularity_field(&snapshot, "toplevel")["provenance"], "offline-dict");
        assert_eq!(snapshot["toplevel_source_sha256"], "c57f941f6562d82672788d93f9a080796ef3f48189a5ef2a7d00e07a83fa47fa");
        for name in ["significant", "primitive_a", "primitive_b"] {
            assert!(granularity_field(&snapshot, name)["provenance"].is_null(), "{name} 是 live 通道导的，不该带 provenance 标记");
        }
    }

    /// nouns - 27 of them on this snapshot.
    #[test]
    fn the_two_primitive_bits_are_not_redundant() {
        let snapshot: serde_json::Value = serde_json::from_str(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON).unwrap();
        let primitive_a = nouns_where_true(&granularity_field(&snapshot, "primitive_a"));
        let primitive_b = nouns_where_true(&granularity_field(&snapshot, "primitive_b"));
        assert!(!primitive_b.is_subset(&primitive_a));
        assert_eq!(primitive_a.union(&primitive_b).count(), 374);
    }

    /// already make: core calls three of our four default MDU types significant
    #[test]
    fn core_disagrees_with_our_default_delivery_units_on_suppo_alone() {
        let snapshot: serde_json::Value = serde_json::from_str(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON).unwrap();
        let significant = nouns_where_true(&granularity_field(&snapshot, "significant"));
        let disagreements: Vec<&str> = DEFAULT_DELIVERY_UNIT_TYPES
            .iter()
            .copied()
            .filter(|noun| !significant.contains(*noun))
            .collect();
        assert_eq!(disagreements, vec!["SUPPO"]);

        // The other direction is the real scope question for P2: core has two
        // orders of magnitude more significant nouns than we have MDU types.
        assert_eq!(significant.len(), 127);
        for noun in COARSE_HIERARCHY_NOUNS {
            assert!(!significant.contains(*noun), "core would make the hierarchy container {noun} a generation root");
        }
    }

    #[test]
    fn core_bits_are_queryable_and_unknown_nouns_stay_conservative() {
        assert_eq!(core_significant_bit("EQUI"), Some(true));
        assert!(noun_is_significant("EQUI"));
        assert_eq!(core_significant_bit("SUPPO"), Some(false));
        assert!(!noun_is_significant("SUPPO"));
        assert_eq!(core_significant_bit("FOOB"), None);
        assert!(noun_is_significant("FOOB"));
        assert_eq!(core_primitive_bits("FOOB"), None);
        assert!(noun_is_primitive("FOOB"));
        assert_eq!(core_significant_bit(" equi "), Some(true));
        assert_eq!(core_primitive_bits("nozz"), Some((true, false)));
    }

    #[test]
    fn is_primitive_ors_both_bits_and_keeps_them_separate() {
        assert_eq!(core_primitive_bits("GENSEC"), Some((false, true)));
        assert!(noun_is_primitive("GENSEC"));
        assert_eq!(core_primitive_bits("NOZZ"), Some((true, false)));
        assert!(noun_is_primitive("NOZZ"));
        assert_eq!(core_primitive_bits("ZONE"), Some((false, false)));
        assert!(!noun_is_primitive("ZONE"));
        let snapshot: serde_json::Value = serde_json::from_str(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON).unwrap();
        let primitive_a = nouns_where_true(&granularity_field(&snapshot, "primitive_a"));
        let b_only: Vec<String> = nouns_where_true(&granularity_field(&snapshot, "primitive_b"))
            .into_iter()
            .filter(|noun| !primitive_a.contains(noun))
            .collect();
        assert_eq!(b_only.len(), 27);
        assert!(b_only.iter().all(|noun| noun_is_primitive(noun)));
    }

    #[test]
    fn the_granularity_snapshot_is_loaded_into_the_process() {
        assert_eq!(
            core_noun_granularity_coverage(),
            CoreGranularityCoverage { nouns: 1931, significant: 127, primitive: 374, toplevel: 211, }
        );
    }

    #[test]
    fn absent_config_uses_defaults_plus_appended() {
        assert_eq!(resolve_delivery_unit_types_from_config(None, &[]), owned(&["BRAN", "HANG", "SUPPO", "EQUI"]));
        assert_eq!(
            resolve_delivery_unit_types_from_config(None, &owned(&[" pipe ", "BRAN", ""])),
            owned(&["BRAN", "HANG", "SUPPO", "EQUI", "PIPE"])
        );
    }

    #[test]
    fn configured_types_replace_defaults_and_ignore_appended() {
        assert_eq!(
            resolve_delivery_unit_types_from_config(Some(&owned(&["equi", " pipe ", "EQUI"])), &owned(&["HANG"])),
            owned(&["EQUI", "PIPE"])
        );
    }

    #[test]
    fn explicitly_empty_config_disables_delivery_units() {
        assert!(resolve_delivery_unit_types_from_config(Some(&[]), &owned(&["PIPE"])).is_empty());
    }

    #[test]
    fn invalid_delivery_types_are_rejected_from_any_config() {
        assert!(!is_delivery_unit_noun("FTUB", &owned(&["FTUB"])));
        assert_eq!(
            resolve_delivery_unit_types_from_config(Some(&owned(&["ZONE", "SITE", "FTUB", "EQUI"])), &[]),
            owned(&["EQUI"])
        );
        assert_eq!(
            resolve_delivery_unit_types_from_config(None, &owned(&["worl", "WORLD"])),
            owned(&["BRAN", "HANG", "SUPPO", "EQUI"])
        );
    }

    #[test]
    fn components_resolve_to_their_nearest_delivery_unit() {
        let nodes = HashMap::from([
            (
                r(3),
                GenerationNode { owner: None, noun: "ZONE".into(), name: String::new(), },
            ),
            (
                r(5),
                GenerationNode { owner: Some(r(3)), noun: "BRAN".into(), name: String::new(), },
            ),
            (
                r(6),
                GenerationNode { owner: Some(r(5)), noun: "FTUB".into(), name: String::new(), },
            ),
            (
                r(7),
                GenerationNode { owner: Some(r(6)), noun: "TUBE".into(), name: String::new(), },
            ),
            (
                r(8),
                GenerationNode { owner: Some(r(3)), noun: "EQUI".into(), name: String::new(), },
            ),
            (
                r(9),
                GenerationNode { owner: Some(r(8)), noun: "NOZZ".into(), name: String::new(), },
            ),
        ]);
        let units = resolve_delivery_unit_types(&[]);
        let resolve = |refno| {
            resolve_element_generation_root(refno, &units, |id| nodes.get(&id).cloned())
                .map(|root| (root.root, root.noun))
        };
        assert_eq!(resolve(r(6)), Some((r(5), "BRAN".into())));
        assert_eq!(resolve(r(7)), Some((r(5), "BRAN".into())));
        assert_eq!(resolve(r(8)), Some((r(8), "EQUI".into())));
        assert_eq!(resolve(r(9)), Some((r(8), "EQUI".into())));
        assert_eq!(resolve(r(3)), None);
    }

    /// 不是交付单元根，ZONE 永不成根。形状按 7997 `HVAC → BRAN 24381/100817 →
    #[test]
    fn hvac_components_resolve_to_their_branch_and_hvac_is_never_a_delivery_unit() {
        let node = |owner: Option<u32>, noun: &str| GenerationNode {
            owner: owner.map(r),
            noun: noun.into(),
            name: String::new(),
        };
        let nodes = HashMap::from([
            (r(1), node(None, "ZONE")),
            (r(2), node(Some(1), "HVAC")),
            (r(3), node(Some(2), "BRAN")),
            (r(4), node(Some(3), "STRT")),
            (r(5), node(Some(3), "DAMP")),
            (r(6), node(Some(3), "TRNS")),
            (r(7), node(Some(3), "BATT")),
            (r(8), node(Some(3), "BEND")),
        ]);
        let units = resolve_delivery_unit_types(&[]);
        let resolve = |refno| {
            resolve_element_generation_root(refno, &units, |id| nodes.get(&id).cloned())
                .map(|root| (root.root, root.noun, root.kind))
        };
        for member in [r(4), r(5), r(6), r(7), r(8)] {
            assert_eq!(
                resolve(member),
                Some((r(3), "BRAN".into(), GenerationRootKind::DeliveryUnit)),
                "{member} must roll up to the BRAN delivery unit"
            );
        }
        assert!(!is_delivery_unit_noun("HVAC", &units));
        assert_eq!(resolve(r(2)), Some((r(2), "HVAC".into(), GenerationRootKind::Normal)));
        assert_eq!(resolve(r(1)), None, "ZONE 是层级容器，永不成根");
    }

    /// 显著 noun，但它在 EQUI 之下——交付单元压过显著位，子件仍归 EQUI。形状按 8000
    /// `ZONE → EQUI → {BOX, CYLI, NOZZ, SUBE → BOX}`，与 `tests/equi_increment.rs` 同源。
    #[test]
    fn equipment_sub_elements_resolve_to_their_equipment_delivery_unit() {
        let node = |owner: Option<u32>, noun: &str| GenerationNode {
            owner: owner.map(r),
            noun: noun.into(),
            name: String::new(),
        };
        let nodes = HashMap::from([
            (r(1), node(None, "ZONE")),
            (r(2), node(Some(1), "EQUI")),
            (r(3), node(Some(2), "BOX")),
            (r(4), node(Some(2), "CYLI")),
            (r(5), node(Some(2), "NOZZ")),
            (r(6), node(Some(2), "SUBE")),
            (r(7), node(Some(6), "BOX")),
        ]);
        let units = resolve_delivery_unit_types(&[]);
        assert!(is_delivery_unit_noun("EQUI", &units), "EQUI 是默认 MDU");
        let resolve = |refno| {
            resolve_element_generation_root(refno, &units, |id| nodes.get(&id).cloned())
                .map(|root| (root.root, root.noun, root.kind))
        };
        for member in [r(3), r(4), r(5), r(6), r(7)] {
            assert_eq!(
                resolve(member),
                Some((r(2), "EQUI".into(), GenerationRootKind::DeliveryUnit)),
                "{member} must roll up to the EQUI delivery unit"
            );
        }
        assert_eq!(resolve(r(2)), Some((r(2), "EQUI".into(), GenerationRootKind::DeliveryUnit)));
        assert_eq!(resolve(r(1)), None, "ZONE 是层级容器，永不成根");
    }

    /// 电缆桥架 `ZONE → CWAY → CWBRAN → {CTMTRL → CTSTRA → CTRAY, RPATH → POINTR}`（U-T1）。
    /// core 位表里只有 `CWBRAN` 显著，`CTMTRL / CTSTRA / CTRAY / RPATH / POINTR` 都不显著，
    /// 得到的根互不相交。路径侧不一样：`RPATH` 是点容器（noun 能力表 `point = true`），
    /// 归根时被跨过，`POINTR` / `RPATH` 直接落到 `CWBRAN`。把 `CWBRAN` 配进
    #[test]
    fn cable_tray_members_only_share_a_root_when_cwbran_is_a_delivery_unit() {
        let members: HashMap<RefnoEnum, (&str, Option<RefnoEnum>, Vec<RefnoEnum>)> =
            HashMap::from([
                (r(1), ("ZONE", None, vec![r(2)])),
                (r(2), ("CWAY", Some(r(1)), vec![r(3)])),
                (r(3), ("CWBRAN", Some(r(2)), vec![r(4), r(7)])),
                (r(4), ("CTMTRL", Some(r(3)), vec![r(5)])),
                (r(5), ("CTSTRA", Some(r(4)), vec![r(6)])),
                (r(6), ("CTRAY", Some(r(5)), vec![])),
                (r(7), ("RPATH", Some(r(3)), vec![r(8)])),
                (r(8), ("POINTR", Some(r(7)), vec![])),
            ]);
        assert!(is_loop_container_noun("RPATH"), "test premise: RPATH is a point container in the noun capability table");
        for noun in ["CWAY", "CTMTRL", "CTSTRA", "CTRAY", "RPATH", "POINTR"] {
            assert_eq!(core_significant_bit(noun), Some(false), "test premise: {noun}");
        }
        assert_eq!(core_significant_bit("CWBRAN"), Some(true));
        let node = |refno| {
            members.get(&refno).map(|(noun, owner, _)| GenerationNode {
                owner: *owner,
                noun: (*noun).into(),
                name: String::new(),
            })
        };
        let subtree = |refno| {
            members
                .get(&refno)
                .map(|(noun, _, members)| SubtreeElement {
                    noun: (*noun).into(),
                    name: String::new(),
                    members: members.clone(),
                })
                .ok_or_else(|| anyhow::anyhow!("no element {refno}"))
        };
        let resolve = |refno, units: &[String]| {
            resolve_element_generation_root(refno, units, node)
                .map(|root| (root.root, root.noun, root.kind))
        };
        let enumerate = |units: &[String]| {
            enumerate_generation_roots_in_subtree(r(1), units, subtree)
                .unwrap()
                .into_iter()
                .map(|root| (root.root, root.noun, root.kind))
                .collect::<Vec<_>>()
        };
        let defaults = resolve_delivery_unit_types(&[]);
        assert!(!defaults.iter().any(|noun| noun == "CWBRAN"));
        assert_eq!(resolve(r(6), &defaults), Some((r(5), "CTSTRA".into(), GenerationRootKind::Normal)));
        assert_eq!(resolve(r(5), &defaults), Some((r(4), "CTMTRL".into(), GenerationRootKind::Normal)));
        // 路径侧跨过点容器 RPATH：POINTR 与 RPATH 自身都落到 CWBRAN（恰好在枚举根集里）。
        for member in [r(7), r(8)] {
            assert_eq!(
                resolve(member, &defaults),
                Some((r(3), "CWBRAN".into(), GenerationRootKind::Normal)),
                "{member} must cross the RPATH point container"
            );
        }
        assert_eq!(enumerate(&defaults), vec![(r(3), "CWBRAN".into(), GenerationRootKind::Normal)]);
        let with_cwbran = resolve_delivery_unit_types(&owned(&["CWBRAN"]));
        for member in [r(4), r(5), r(6), r(7), r(8)] {
            assert_eq!(
                resolve(member, &with_cwbran),
                Some((r(3), "CWBRAN".into(), GenerationRootKind::DeliveryUnit)),
                "{member} must roll up to the CWBRAN delivery unit"
            );
        }
        assert_eq!(enumerate(&with_cwbran), vec![(r(3), "CWBRAN".into(), GenerationRootKind::DeliveryUnit)]);
        assert_eq!(resolve(r(1), &with_cwbran), None);
        assert!(
            !enumerate(&with_cwbran)
                .iter()
                .any(|(root, _, _)| *root == r(2))
        );
    }

    #[test]
    fn ftub_is_never_a_normal_generation_root() {
        let nodes = HashMap::from([
            (
                r(5),
                GenerationNode { owner: Some(r(3)), noun: "BRAN".into(), name: String::new(), },
            ),
            (
                r(6),
                GenerationNode { owner: Some(r(5)), noun: "FTUB".into(), name: String::new(), },
            ),
            (
                r(7),
                GenerationNode { owner: Some(r(6)), noun: "TUBE".into(), name: String::new(), },
            ),
        ]);
        let resolve = |refno| {
            resolve_element_generation_root(refno, &[], |id| nodes.get(&id).cloned())
                .map(|root| (root.root, root.noun, root.kind))
        };
        assert_eq!(resolve(r(7)), Some((r(5), "BRAN".into(), GenerationRootKind::Normal)));
        assert_eq!(
            resolve_owner_generation_root(r(6), &[], |id| nodes.get(&id).cloned())
                .map(|root| (root.root, root.noun, root.kind)),
            Some((r(5), "BRAN".into(), GenerationRootKind::Normal))
        );
    }

    #[test]
    fn structural_children_resolve_to_renderable_parent() {
        let nodes = HashMap::from([
            (
                r(0),
                GenerationNode { owner: Some(r(2)), noun: "PAVE".into(), name: String::new(), },
            ),
            (
                r(1),
                GenerationNode { owner: Some(r(2)), noun: "VERT".into(), name: String::new(), },
            ),
            (
                r(2),
                GenerationNode { owner: Some(r(3)), noun: "PLOO".into(), name: String::new(), },
            ),
            (
                r(3),
                GenerationNode { owner: Some(r(4)), noun: "FLOOR".into(), name: String::new(), },
            ),
            (
                r(4),
                GenerationNode { owner: None, noun: "CFLOOR".into(), name: "/TEST-FLOOR".into(), },
            ),
            (
                r(5),
                GenerationNode { owner: Some(r(6)), noun: "WALL".into(), name: String::new(), },
            ),
            (
                r(6),
                GenerationNode { owner: None, noun: "CWALL".into(), name: "/TEST-WALL".into(), },
            ),
            (
                r(7),
                GenerationNode { owner: Some(r(8)), noun: "SPINE".into(), name: String::new(), },
            ),
            (
                r(8),
                GenerationNode { owner: Some(r(9)), noun: "GENSEC".into(), name: "/TEST-GENSEC".into(), },
            ),
            (
                r(9),
                GenerationNode { owner: Some(r(10)), noun: "FRMW".into(), name: String::new(), },
            ),
            (
                r(10),
                GenerationNode { owner: None, noun: "SUPPO".into(), name: "/TEST-SUPPO".into(), },
            ),
            (
                r(11),
                GenerationNode { owner: Some(r(12)), noun: "PLDATU".into(), name: String::new(), },
            ),
            (
                r(12),
                GenerationNode { owner: Some(r(5)), noun: "JLDATU".into(), name: String::new(), },
            ),
        ]);
        let units = resolve_delivery_unit_types(&[]);
        let pave_root = resolve_element_generation_root(r(0), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((pave_root.root, pave_root.noun.as_str()), (r(3), "FLOOR"));
        let vertex_root = resolve_element_generation_root(r(1), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((vertex_root.root, vertex_root.noun.as_str()), (r(3), "FLOOR"));
        let floor_root = resolve_element_generation_root(r(3), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((floor_root.root, floor_root.noun.as_str()), (r(4), "CFLOOR"));
        let wall_root = resolve_element_generation_root(r(5), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((wall_root.root, wall_root.noun.as_str()), (r(6), "CWALL"));
        let gensec_root = resolve_element_generation_root(r(8), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((gensec_root.root, gensec_root.noun.as_str()), (r(10), "SUPPO"));
        let spine_root = resolve_element_generation_root(r(7), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((spine_root.root, spine_root.noun.as_str()), (r(10), "SUPPO"));
        let datum_root = resolve_element_generation_root(r(11), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((datum_root.root, datum_root.noun.as_str()), (r(5), "WALL"));
    }

    #[test]
    fn significant_over_point_only_promotes_aidtex_when_enabled() {
        let nodes = HashMap::from([
            (
                r(1),
                GenerationNode { owner: Some(r(2)), noun: "AIDTEX".into(), name: "/AID-TEXT".into(), },
            ),
            (
                r(2),
                GenerationNode { owner: Some(r(3)), noun: "ZONE".into(), name: "/ZONE".into(), },
            ),
            (
                r(3),
                GenerationNode {
                    owner: None,
                    noun: "WORL".into(),
                    name: "/*".into(),
                },
            ),
        ]);
        assert!(
            resolve_element_generation_root_with_significant_over_point(
                r(1),
                &[],
                false,
                |id| nodes.get(&id).cloned()
            )
            .is_none(),
            "the compatibility-off path keeps point containers out of the root set"
        );
        let root = resolve_element_generation_root_with_significant_over_point(
            r(1),
            &[],
            true,
            |id| nodes.get(&id).cloned(),
        )
        .expect("the significant bit promotes AIDTEX");
        assert_eq!((root.root, root.noun.as_str()), (r(1), "AIDTEX"));
    }

    fn owner_chain(nodes: &[(u32, Option<u32>, &str)]) -> HashMap<RefnoEnum, GenerationNode> {
        nodes
            .iter()
            .map(|(id, owner, noun)| {
                (
                    r(*id),
                    GenerationNode { owner: owner.map(r), noun: (*noun).into(), name: format!("/{noun}-{id}"), },
                )
            })
            .collect()
    }

    fn resolve_in(
        nodes: &HashMap<RefnoEnum, GenerationNode>,
        refno: RefnoEnum,
        unit_types: &[String],
        significant_over_point: bool,
    ) -> Option<(RefnoEnum, String, GenerationRootKind)> {
        resolve_element_generation_root_with_significant_over_point(
            refno,
            unit_types,
            significant_over_point,
            |id| nodes.get(&id).cloned(),
        )
        .map(|root| (root.root, root.noun, root.kind))
    }

    fn resolve_both_states(
        nodes: &HashMap<RefnoEnum, GenerationNode>,
        refno: RefnoEnum,
    ) -> (
        Option<(RefnoEnum, String, GenerationRootKind)>,
        Option<(RefnoEnum, String, GenerationRootKind)>,
    ) {
        (
            resolve_in(nodes, refno, &[], false),
            resolve_in(nodes, refno, &[], true),
        )
    }

    #[test]
    fn significant_bit_resolves_to_itself_and_to_nearest_significant_owner() {
        let aid = owner_chain(&[(1, Some(2), "AIDTEX"), (2, Some(3), "ZONE"), (3, None, "WORL"),]);
        assert_eq!(core_significant_bit("AIDTEX"), Some(true));
        assert_eq!(
            resolve_in(&aid, r(1), &[], true),
            Some((r(1), "AIDTEX".into(), GenerationRootKind::Normal)),
            "a core-significant point container is its own root"
        );
        let equi = owner_chain(&[(9, Some(8), "BOX"), (8, Some(3), "EQUI"), (3, None, "ZONE")]);
        assert_eq!(core_significant_bit("BOX"), Some(false));
        assert_eq!(core_significant_bit("EQUI"), Some(true));
        assert_eq!(
            resolve_in(&equi, r(9), &[], true),
            Some((r(8), "EQUI".into(), GenerationRootKind::Normal)),
            "a primitive rolls up to its nearest significant owner"
        );
        assert_eq!(
            resolve_in(&equi, r(8), &[], true),
            Some((r(8), "EQUI".into(), GenerationRootKind::Normal)),
            "SignificantOwner includes the element itself (R14)"
        );
    }

    #[test]
    fn delivery_unit_outranks_the_significant_bit() {
        let nodes = owner_chain(&[(1, Some(8), "AIDTEX"), (9, Some(8), "NOZZ"), (8, Some(3), "EQUI"), (3, None, "ZONE"),]);
        let units = owned(&["EQUI"]);
        assert_eq!(resolve_in(&nodes, r(1), &units, true), Some((r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit)));
        assert_eq!(resolve_in(&nodes, r(9), &units, true), Some((r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit)));
        assert_eq!(
            resolve_in(&nodes, r(1), &[], true),
            Some((r(1), "AIDTEX".into(), GenerationRootKind::Normal)),
            "without an MDU the significant bit decides"
        );
    }

    /// 名单兜底的 LOOP/PLOO/VERT/PAVE 与三个 *DATU 全在快照里），所以第二段直接钉 T2b 谓词：
    /// 位表答 `None` 时不抬根——这正是不能用保守取真的 `noun_is_significant` 的原因。
    #[test]
    fn unknown_noun_falls_back_to_the_hand_written_list() {
        assert_eq!(core_significant_bit("FOOB"), None);
        assert!(
            noun_is_significant("FOOB"),
            "the conservative query says true for unknown nouns — which is why T2b must not use it"
        );
        for nodes in [
            owner_chain(&[(1, Some(2), "FOOB"), (2, Some(3), "ZONE"), (3, None, "WORL"),]),
            owner_chain(&[(1, Some(8), "FOOB"), (8, Some(3), "EQUI"), (3, None, "ZONE"),]),
        ] {
            let (off, on) = resolve_both_states(&nodes, r(1));
            assert_eq!(off, on, "an unknown noun must resolve identically in both states");
            assert!(off.is_some(), "the hand-written list still gives it a root");
        }
        assert!(is_loop_container_noun("AIDTEX"));
        assert!(significant_point_container_is_its_own_root_with("AIDTEX", true, core_significant_bit));
        assert!(
            !significant_point_container_is_its_own_root_with("AIDTEX", true, |_| None),
            "outside the snapshot: never promoted, even with the switch on"
        );
        assert!(!significant_point_container_is_its_own_root_with(
            "AIDTEX",
            true,
            |_| Some(false)
        ));
        assert!(
            !significant_point_container_is_its_own_root_with("BOX", true, |_| Some(true)),
            "the override only touches point containers"
        );
    }

    #[test]
    fn the_significant_over_point_override_only_moves_aidtex() {
        let mut point_nouns = crate::noun_dict::default_noun_capabilities().point_nouns();
        assert_eq!(point_nouns.len(), 44, "dabacon point capability drifted");
        point_nouns.extend(["JLDATU", "PLDATU", "ENDATU"].map(String::from));
        let mut moved = std::collections::BTreeSet::new();
        for noun in &point_nouns {
            assert!(is_loop_container_noun(noun), "{noun} must classify as a point container");
            for nodes in [
                owner_chain(&[(1, Some(2), noun), (2, Some(3), "ZONE"), (3, None, "WORL")]),
                owner_chain(&[(1, Some(8), noun), (8, Some(3), "EQUI"), (3, None, "ZONE")]),
            ] {
                let (off, on) = resolve_both_states(&nodes, r(1));
                if off != on {
                    moved.insert(noun.clone());
                }
            }
        }
        assert_eq!(moved, std::collections::BTreeSet::from(["AIDTEX".to_string()]), "the switch may move exactly one noun");
        let significant_points: Vec<&String> = point_nouns
            .iter()
            .filter(|noun| core_significant_bit(noun) == Some(true))
            .collect();
        assert_eq!(
            significant_points,
            vec![&"AIDTEX".to_string()],
            "the bit table agrees: AIDTEX is the only core-significant point container"
        );
    }

    /// direct 文件窗口那一侧（`enumerate_generation_roots_in_subtree`）**不看**这个开关：
    #[test]
    fn direct_enumeration_already_lists_aidtex_under_zone_as_exactly_one_root() {
        let nodes = tree(&[
            (1, "WORL", "/*", &[2]),
            (2, "ZONE", "/Z", &[3, 4]),
            (3, "AIDTEX", "/AID-TEXT", &[]),
            (4, "PTSE", "/PTSE", &[]),
        ]);
        let roots = enumerate_generation_roots_in_subtree(r(1), &[], lookup_in(&nodes)).expect("enumerate");
        assert_eq!(
            keys(&roots),
            vec![(r(3), "AIDTEX".to_string(), GenerationRootKind::Normal)],
            "AIDTEX is a root, the non-significant point container PTSE is not"
        );
    }

    // ---- 子树枚举（P2-1 / N7：文件枚举根集，不经 `fn::sync_gen_roots`） ----

    /// `(refno, noun, name, members)` 摆成一棵内存树。`FOOB` 不在 core 位表里，按
    fn tree(nodes: &[(u32, &str, &str, &[u32])]) -> HashMap<RefnoEnum, SubtreeElement> {
        nodes
            .iter()
            .map(|(id, noun, name, members)| {
                (
                    r(*id),
                    SubtreeElement {
                        noun: noun.to_string(),
                        name: name.to_string(),
                        members: members.iter().map(|m| r(*m)).collect(),
                    },
                )
            })
            .collect()
    }

    fn lookup_in(
        graph: &HashMap<RefnoEnum, SubtreeElement>,
    ) -> impl FnMut(RefnoEnum) -> anyhow::Result<SubtreeElement> + '_ {
        move |refno| {
            graph
                .get(&refno)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("missing {refno}"))
        }
    }

    fn keys(roots: &[GenerationRoot]) -> Vec<(RefnoEnum, String, GenerationRootKind)> {
        roots
            .iter()
            .map(|root| (root.root, root.noun.clone(), root.kind))
            .collect()
    }

    #[test]
    fn enumeration_prefers_delivery_units_and_falls_back_to_significant_nouns_outside_them() {
        let graph = tree(&[
            (1, "WORL", "", &[2]),
            (2, "SITE", "/SITE", &[3]),
            (3, "ZONE", "/ZONE", &[5, 8, 30]),
            (5, "BRAN", "/B1", &[6, 20]),
            (6, "FTUB", "", &[7]),
            (7, "TUBE", "", &[]),
            (20, "FOOB", "/INSIDE-BRAN", &[]),
            (8, "equi ", " /E1 ", &[9]),
            (9, "FOOB", "/INSIDE-EQUI", &[]),
            (30, "FOOB", "/OUTER", &[31]),
            (31, "FOOB", "/INNER", &[]),
        ]);
        assert_eq!(core_significant_bit("FOOB"), None, "test premise: FOOB is off the bit table");
        let units = resolve_delivery_unit_types(&[]);
        let roots = enumerate_generation_roots_in_subtree(r(1), &units, lookup_in(&graph)).unwrap();
        assert_eq!(
            keys(&roots),
            vec![
                (r(5), "BRAN".into(), GenerationRootKind::DeliveryUnit),
                (r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit),
                (r(30), "FOOB".into(), GenerationRootKind::Normal),
                (r(31), "FOOB".into(), GenerationRootKind::Normal),
            ]
        );
        // noun 归一化成大写、name 去掉两端空白——与 direct tree 的读法一字不差。
        assert_eq!(roots[1].name, "/E1");
        let roots = enumerate_generation_roots_in_subtree(r(3), &[], lookup_in(&graph)).unwrap();
        assert_eq!(
            keys(&roots),
            vec![
                (r(5), "BRAN".into(), GenerationRootKind::Normal),
                (r(20), "FOOB".into(), GenerationRootKind::Normal),
                (r(8), "EQUI".into(), GenerationRootKind::Normal),
                (r(9), "FOOB".into(), GenerationRootKind::Normal),
                (r(30), "FOOB".into(), GenerationRootKind::Normal),
                (r(31), "FOOB".into(), GenerationRootKind::Normal),
            ]
        );
    }

    #[tokio::test]
    async fn missing_null_and_invalid_owners_do_not_hide_durable_roots() -> anyhow::Result<()> {
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("test").use_db("generation_roots").await?;
        db.query(
            "CREATE pe:⟨24381_1⟩ SET dbnum=7, noun='BRAN';
             CREATE pe:⟨24381_2⟩ SET dbnum=7, noun='BRAN', owner=NULL;
             CREATE pe:⟨24381_3⟩ SET dbnum=7, noun='BRAN', owner='invalid';
             CREATE pe:⟨24381_4⟩ SET dbnum=7, noun='FTUB', owner=pe:⟨24381_1⟩;
             CREATE pe:⟨24381_5⟩ SET dbnum=8, noun='BRAN';"
        ).await?.check()?;
        let roots = enumerate_durable_generation_roots_on(&db, 7, &resolve_delivery_unit_types(&[])).await?;
        assert_eq!(keys(&roots), (1..=3)
            .map(|n| (r(n), "BRAN".into(), GenerationRootKind::DeliveryUnit))
            .collect::<Vec<_>>());
        Ok(())
    }

    /// 按 owner 反查成员，处理缺失、跨库及自指的属主。
    #[test]
    fn durable_rows_rebuild_the_same_root_set_as_file_enumeration() {
        // 与 enumeration_prefers_delivery_units_and_falls_back_to_significant_nouns_outside_them
        // 同一棵树（members 反转成 owner），另加两个表外 / 自指属主的顶。
        let rows: Vec<(RefnoEnum, String, Option<RefnoEnum>)> = vec![
            (r(1), "WORL".into(), None),
            (r(2), "SITE".into(), Some(r(1))),
            (r(3), "ZONE".into(), Some(r(2))),
            (r(5), "BRAN".into(), Some(r(3))),
            (r(6), "FTUB".into(), Some(r(5))),
            (r(7), "TUBE".into(), Some(r(6))),
            (r(20), "FOOB".into(), Some(r(5))),
            (r(8), "equi ".into(), Some(r(3))),
            (r(9), "FOOB".into(), Some(r(8))),
            (r(30), "FOOB".into(), Some(r(3))),
            (r(31), "FOOB".into(), Some(r(30))),
            (r(40), "BRAN".into(), Some(r(999))),
            (r(41), "BRAN".into(), Some(r(41))),
            (r(50), "".into(), Some(r(3))),
        ];
        assert_eq!(core_significant_bit("FOOB"), None, "test premise: FOOB is off the bit table");
        let roots = durable_roots_from_pe_rows(&rows, &resolve_delivery_unit_types(&[])).unwrap();
        assert_eq!(
            keys(&roots),
            vec![
                (r(5), "BRAN".into(), GenerationRootKind::DeliveryUnit),
                (r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit),
                (r(30), "FOOB".into(), GenerationRootKind::Normal),
                (r(31), "FOOB".into(), GenerationRootKind::Normal),
                (r(50), "".into(), GenerationRootKind::Normal),
                (r(40), "BRAN".into(), GenerationRootKind::DeliveryUnit),
                (r(41), "BRAN".into(), GenerationRootKind::DeliveryUnit),
            ]
        );
        assert!(durable_roots_from_pe_rows(&[], &resolve_delivery_unit_types(&[])).unwrap().is_empty());
    }

    #[test]
    fn enumeration_includes_the_requested_root_itself() {
        let graph = tree(&[(5, "BRAN", "/B1", &[6]), (6, "FOOB", "", &[])]);
        let roots = enumerate_generation_roots_in_subtree(r(5), &resolve_delivery_unit_types(&[]), lookup_in(&graph))
        .unwrap();
        assert_eq!(keys(&roots), vec![(r(5), "BRAN".into(), GenerationRootKind::DeliveryUnit)]);
    }

    /// 它会被判成根。容器守卫必须压住它：位表缺项或整表加载失败时，SITE/ZONE/WORL
    #[test]
    fn enumeration_never_returns_hierarchy_containers() {
        assert_eq!(core_significant_bit("WORLD"), None, "test premise: WORLD is off the bit table");
        assert!(noun_is_significant("WORLD"), "test premise: unknown nouns read as significant");
        let graph = tree(&[(1, "WORLD", "", &[2]), (2, "SITE", "", &[3]), (3, "ZONE", "", &[8]), (8, "EQUI", "/E1", &[]),]);
        let roots = enumerate_generation_roots_in_subtree(r(1), &resolve_delivery_unit_types(&[]), lookup_in(&graph))
        .unwrap();
        assert_eq!(keys(&roots), vec![(r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit)]);
    }

    #[test]
    fn enumeration_visits_each_element_once_despite_duplicates_and_cycles() {
        let graph = tree(&[(3, "ZONE", "", &[8, 8, 30]), (8, "EQUI", "/E1", &[]), (30, "FOOB", "/LOOPY", &[3, 30]),]);
        let mut calls = Vec::new();
        let mut lookup = lookup_in(&graph);
        let roots = enumerate_generation_roots_in_subtree(
            r(3),
            &resolve_delivery_unit_types(&[]),
            |refno| {
                calls.push(refno);
                lookup(refno)
            },
        )
        .unwrap();
        assert_eq!(
            keys(&roots),
            vec![(r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit), (r(30), "FOOB".into(), GenerationRootKind::Normal),]
        );
        assert_eq!(calls, vec![r(3), r(8), r(30)]);
    }

    #[test]
    fn enumeration_propagates_lookup_errors() {
        let graph = tree(&[(3, "ZONE", "", &[8]), (8, "EQUI", "/E1", &[])]);
        let error = enumerate_generation_roots_in_subtree(
            r(3),
            &resolve_delivery_unit_types(&[]),
            |refno| {
                if refno == r(8) {
                    anyhow::bail!("page read failed for {refno}")
                }
                lookup_in(&graph)(refno)
            },
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("page read failed"), "{error:#}");
    }

    /// direct 模式 `/model/ensure` 的选根与增量的文件枚举必须是**同一段遍历**：
    /// `direct_tree.rs` 只准做 `DirectStore` 的取数适配，不准再养一份自己的 DFS。
    #[test]
    fn direct_tree_root_enumeration_is_the_shared_traversal() {
        let source = include_str!("direct_tree.rs");
        let body = source
            .split_once("pub fn generation_roots_in_subtree(")
            .expect("direct tree keeps its generation-root entry")
            .1.split_once("pub fn ancestors(").expect("ancestors follows generation roots").0;
        assert!(
            body.contains("generation_roots_in_subtree_on("),
            "the service method must delegate to the store-level adapter: {body}"
        );
        assert!(
            body.contains("resolve_element_generation_root("),
            "a direct leaf must resolve its generation root through the file-side owner chain: {body}"
        );
        let adapter = source.split_once("pub fn generation_roots_in_subtree_on(").expect("store-level adapter exists").1;
        assert!(
            adapter.contains("enumerate_generation_roots_in_subtree("),
            "the adapter must call the shared traversal: {adapter}"
        );
        assert!(
            !body.contains("inside_delivery") && !adapter.contains("inside_delivery"),
            "no second DFS allowed in direct_tree.rs"
        );
    }

    async fn mem_db() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem:// 需要 kv-mem feature");
        db.use_ns("generation_root").use_db("preload").await.unwrap();
        crate::store_ops::embedded_surql::define_test_tables(&db).await;
        db
    }

    fn pe_row(refno: RefnoEnum, owner: RefnoEnum, noun: &str, name: &str) -> String {
        let pe = aios_core::pe::SPdmsElement {
            refno,
            owner,
            name: name.to_owned(),
            noun: noun.to_owned(),
            dbnum: 7997,
            sesno: 1,
            ..Default::default()
        };
        format!(
            "INSERT INTO pe {};\n",
            pe.gen_sur_json(Some(refno.to_pe_key()))
        )
    }

    #[tokio::test]
    async fn preloaded_nodes_match_the_one_by_one_reads() {
        let db = mem_db().await;
        let site = r(1);
        let zone = r(2);
        let mut sql = pe_row(site, RefnoEnum::default(), "SITE", "/SITE");
        sql += &pe_row(zone, site, "ZONE", "/ZONE");
        let mut refnos = vec![site, zone];
        for index in 0..70u32 {
            let equi = r(1000 + index * 2);
            let part = r(1001 + index * 2);
            sql += &pe_row(equi, zone, "EQUI", &format!("/E{index}"));
            sql += &pe_row(part, equi, "BOX", "");
            refnos.extend([equi, part]);
        }
        let crooked = r(9000);
        sql += &pe_row(crooked, zone, "EQUI", "/CROOKED");
        sql += &format!(
            "UPDATE {} SET refno = {};\n",
            crooked.to_pe_key(),
            r(1000).refno().to_table_key("EQUI")
        );
        let missing = r(9001);
        refnos.extend([crooked, missing]);
        db.query(sql).await.unwrap().check().unwrap();
        assert!(refnos.len() >= PRELOAD_NODES_AT);
        let mut one_by_one = HashMap::new();
        for &refno in &refnos {
            load_chain_into(&db, refno, &mut one_by_one).await.unwrap();
        }
        let mut warm = HashMap::new();
        preload_nodes(ReadVia::Connection(&db), &refnos, &mut warm).await;
        assert!(!warm.contains_key(&crooked) && !warm.contains_key(&missing), "对不上的行与缺行都留给逐个读");
        assert_eq!(warm.len(), refnos.len() - 2, "其余的元素都预读到了");
        for (refno, node) in &warm {
            assert!(node.is_some(), "预读不记缺行: {refno}");
            assert_eq!(one_by_one.get(refno), Some(node), "{refno}");
        }
        let unit_types = owned(DEFAULT_DELIVERY_UNIT_TYPES);
        let resolved = resolve_generation_roots_with_targets_on(&db, &refnos, &unit_types).await.unwrap();
        let expected = refnos
            .iter()
            .filter_map(|&refno| {
                resolve_element_generation_root(refno, &unit_types, |candidate| {
                    one_by_one.get(&candidate).cloned().flatten()
                })
                .map(|root| (refno, root))
            })
            .collect::<Vec<_>>();
        assert_eq!(resolved, expected, "预读过与逐个读，解出来的根一样");
        assert!(
            resolved
                .iter()
                .filter(|(_, root)| root.noun == "EQUI")
                .count()
                >= 140,
            "EQUI 与它名下的成员都解到 EQUI: {resolved:?}"
        );
    }

    #[tokio::test]
    async fn tree_idx_generation_root_resolution_matches_pe_walk_including_names() {
        let db = mem_db().await;
        let world = r(0);
        let site = r(1);
        let zone = r(2);
        let mut sql = pe_row(world, RefnoEnum::default(), "WORL", "/WORL");
        sql += &pe_row(site, world, "SITE", "/SITE");
        sql += &pe_row(zone, site, "ZONE", "/ZONE");
        let mut refnos = vec![site, zone];
        for index in 0..40u32 {
            let equi = r(2000 + index * 2);
            let part = r(2001 + index * 2);
            sql += &pe_row(equi, zone, "EQUI", &format!("/EQ-{index}"));
            sql += &pe_row(part, equi, "BOX", &format!("/BOX-{index}"));
            refnos.extend([equi, part]);
        }
        let standalone_box = r(3001);
        sql += &pe_row(standalone_box, zone, "BOX", "/STANDALONE-BOX");
        refnos.push(standalone_box);
        db.query(sql).await.unwrap().check().unwrap();
        assert!(refnos.len() >= PRELOAD_NODES_AT);
        let unit_types = owned(DEFAULT_DELIVERY_UNIT_TYPES);
        let baseline = resolve_generation_roots_with_targets_on(&db, &refnos, &unit_types).await.unwrap();
        db.query("UPSERT dbnum_watermark:7997 SET dbnum = 7997, db_type = 'DESI', applied_sesno = 5, sesno = 5;")
        .await.unwrap().check().unwrap();
        assert!(matches!(
            crate::store_ops::tree_idx::reconcile_dbnum_on(&db, 7997).await.unwrap(),
            crate::store_ops::tree_idx::Reconciled::Done(_)
        ));
        assert!(crate::store_ops::tree_idx::ready_on(&db, 7997).await.unwrap());
        assert!(
            crate::store_ops::pe_hierarchy::resolve_nodes_for_generation_roots_on(&db, &refnos)
                .await
                .unwrap()
                .is_some()
        );
        let indexed = resolve_generation_roots_with_targets_on(&db, &refnos, &unit_types).await.unwrap();
        assert_eq!(indexed, baseline, "tree_idx 解根必须与 pe 链路（含名称）逐条一致");
        assert!(
            indexed.iter().any(|(target, root)| *target == standalone_box
                && root.root == standalone_box
                && root.name == "/STANDALONE-BOX")
        );
        assert!(
            indexed
                .iter()
                .any(|(target, root)| *target == r(2001) && root.root == r(2000) && root.name == "/EQ-0")
        );
    }

    #[tokio::test]
    async fn zero_clone_nodes_resolver_matches_pe_walk_across_mdu_loop_component_and_coarse() {
        let db = mem_db().await;
        let world = r(0);
        let site = r(1);
        let zone = r(2);
        let equi = r(10);
        let eq_box = r(11);
        let bran = r(20);
        let ftub = r(21);
        let gensec = r(30);
        let spine = r(31);
        let point_node = r(32);
        let frmw = r(40);
        let pane = r(41);
        let ploo = r(42);
        let pave = r(43);
        let sql = [
            pe_row(world, RefnoEnum::default(), "WORL", "/W"),
            pe_row(site, world, "SITE", "/S"),
            pe_row(zone, site, "ZONE", "/Z"),
            pe_row(equi, zone, "EQUI", "/EQ"),
            pe_row(eq_box, equi, "BOX", "/B"),
            pe_row(bran, zone, "BRAN", "/BR"),
            pe_row(ftub, bran, "FTUB", "/FT"),
            pe_row(gensec, zone, "GENSEC", "/GS"),
            pe_row(spine, gensec, "SPINE", "/SP"),
            pe_row(point_node, spine, "POINSP", "/PT"),
            pe_row(frmw, zone, "FRMW", "/FW"),
            pe_row(pane, frmw, "PANE", "/PN"),
            pe_row(ploo, pane, "PLOO", "/PL"),
            pe_row(pave, ploo, "PAVE", "/PV"),
        ]
        .join("");
        db.query(sql).await.unwrap().check().unwrap();
        db.query("UPSERT dbnum_watermark:7997 SET dbnum = 7997, db_type = 'DESI', applied_sesno = 5, sesno = 5;")
        .await.unwrap().check().unwrap();
        assert!(matches!(
            crate::store_ops::tree_idx::reconcile_dbnum_on(&db, 7997).await.unwrap(),
            crate::store_ops::tree_idx::Reconciled::Done(_)
        ));
        let ctx = crate::store_ops::pe_hierarchy::subtree_with_generation_context_on(&db, site.refno())
            .await.unwrap().expect("site tree_idx context");
        let mut refnos: Vec<RefnoEnum> = ctx.subtree.iter().copied().map(RefnoEnum::from).collect();
        refnos.sort_by_cached_key(RefnoEnum::to_string);
        let unit_types = owned(DEFAULT_DELIVERY_UNIT_TYPES);
        let mut expected_roots = Vec::new();
        let mut expected_seen = HashSet::new();
        for &refno in &refnos {
            if let Some(root) = resolve_element_generation_root(refno, &unit_types, |candidate| {
                ctx.nodes
                    .get(&candidate.refno())
                    .map(|(owner, noun)| GenerationNode {
                        owner: owner.map(RefnoEnum::from),
                        noun: noun.clone(),
                        name: String::new(),
                    })
            }) {
                if expected_seen.insert(root.root) {
                    expected_roots.push(root.root);
                }
            }
        }
        let fast_roots = resolve_generation_root_refnos_from_nodes(&refnos, &ctx.nodes, &unit_types);
        assert_eq!(fast_roots, expected_roots);
        let with_names = resolve_generation_roots_from_nodes(ReadVia::Connection(&db), &refnos, &ctx.nodes, &unit_types)
        .await.unwrap();
        let mut with_names_dedup = Vec::new();
        let mut seen = HashSet::new();
        for (_, root) in with_names {
            if seen.insert(root.root) {
                with_names_dedup.push(root.root);
            }
        }
        assert_eq!(with_names_dedup, expected_roots);
    }
}
