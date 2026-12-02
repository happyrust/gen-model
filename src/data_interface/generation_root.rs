//! Shared generation-root policy for automatic and manual incremental updates.
//!
//! A model-affecting element resolves to the nearest minimum delivery unit
//! (MDU) when one exists. Otherwise it uses the established significant-owner
//! granularity. SITE/ZONE/WORL are hierarchy containers only and are never
//! generation roots or fallback units.
//!
//! The MDU type set is project configuration, not a compile-time constant:
//! `delivery_unit_types` in `DbOption.toml` replaces
//! [`DEFAULT_DELIVERY_UNIT_TYPES`] outright, while `append_delivery_unit_types`
//! extends it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use aios_core::{RefU64, RefnoEnum};
use anyhow::Context;
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use serde::{Deserialize, Serialize};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::data_interface::helper::ReadVia;
use crate::data_interface::model_impact::is_loop_container_noun;

/// Guard malformed owner cycles and unexpectedly deep hierarchies.
pub const MAX_ANCESTOR_DEPTH: usize = 32;

/// Default minimum delivery-unit types, used when the project does not
/// configure its own set. Projects may replace this list entirely via
/// `delivery_unit_types` or extend it via `append_delivery_unit_types`.
pub const DEFAULT_DELIVERY_UNIT_TYPES: &[&str] = &["BRAN", "HANG", "SUPPO", "EQUI"];

/// Hierarchy containers that must never become generation roots.
pub const COARSE_HIERARCHY_NOUNS: &[&str] = &["WORL", "WORLD", "SITE", "ZONE"];
/// Known component nouns that are never valid minimum delivery units.
pub const NON_DELIVERY_UNIT_NOUNS: &[&str] = &["FTUB"];

/// Core3D 自己的粒度判据，P0 从 live E3D 3.1 的 `DB_Noun::getField` 导出
/// （证据 `docs/evidence/2026-08-28-core-noun-granularity-export.md`）。
const CORE_NOUN_GRANULARITY_SNAPSHOT_JSON: &str =
    include_str!("../../tests/fixtures/core-noun-granularity-e3d31.json");

#[derive(Deserialize)]
struct GranularityFieldSnapshot {
    nouns: HashMap<String, bool>,
}

#[derive(Deserialize)]
struct GranularityFieldsSnapshot {
    significant: GranularityFieldSnapshot,
    primitive_a: GranularityFieldSnapshot,
    primitive_b: GranularityFieldSnapshot,
    toplevel: GranularityFieldSnapshot,
}

#[derive(Deserialize)]
struct GranularitySnapshot {
    fields: GranularityFieldsSnapshot,
}

/// 两位分开存，不合成（R0-2）：`0xA103E` 的搭档跨版本会换——2.10 配的是
/// `0xA18B8`，那个 id 在 3.1 里根本不存在。合成成一个 `primitive` 布尔，
/// 换版本重导时就看不出是哪一位变了。
#[derive(Debug, Default)]
struct CoreNounGranularity {
    significant: HashMap<String, bool>,
    primitive_a: HashMap<String, bool>,
    primitive_b: HashMap<String, bool>,
    /// 字典的 `toplevel`（661628）。**这是另一侧的粒度位，今天没有任何判定读它。**
    ///
    /// `significant` 是 DRAFT 局部更新（`PartialUpdateDesiMgr`）的块判据；
    /// 3D 绘制侧（`DES_DrawList` 的 TOPF 家族）用的是这一个，且**一次都不读
    /// `significant`**。两张表差得不小（211 / 127 / 交集 93），而我们的产物是 3D 模型
    /// 却在用前者选根——导进来是为了让这笔账问得出来，不是为了改判定。
    /// 取证 `docs/evidence/2026-09-04-ida-core3d-partial-update-recheck.md` §4.1，
    /// 对账 `docs/evidence/2026-09-04-noun-toplevel-reconciliation.md`。
    toplevel: HashMap<String, bool>,
}

/// 快照的覆盖面，供运维确认位表确实装进了这个进程。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreGranularityCoverage {
    /// 快照登记的 noun 总数。
    pub nouns: usize,
    /// `significant` 为真的 noun 数。
    pub significant: usize,
    /// `primitive_a ∨ primitive_b` 为真的 noun 数。
    pub primitive: usize,
    /// `toplevel` 为真的 noun 数。**不参与任何判定**，见 [`core_toplevel_bit`]。
    pub toplevel: usize,
}

/// 解析失败按「整张表都不认识」处理：每个 noun 都落到保守分支，判定链的行为
/// 与位表引入之前一字不差。快照本身由
/// `core_noun_granularity_snapshot_is_complete_and_self_consistent` 钉住，
/// 所以坏掉的 fixture 在 CI 里响，不在生产里悄悄改判。
fn core_noun_granularity() -> &'static CoreNounGranularity {
    static INSTANCE: OnceLock<CoreNounGranularity> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        match serde_json::from_str::<GranularitySnapshot>(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON) {
            Ok(snapshot) => CoreNounGranularity {
                significant: snapshot.fields.significant.nouns,
                primitive_a: snapshot.fields.primitive_a.nouns,
                primitive_b: snapshot.fields.primitive_b.nouns,
                toplevel: snapshot.fields.toplevel.nouns,
            },
            Err(error) => {
                log::error!("core noun 粒度位表解析失败，全部 noun 按保守处理: {error}");
                CoreNounGranularity::default()
            }
        }
    })
}

pub(crate) fn normalized_noun(noun: &str) -> String {
    noun.trim().to_ascii_uppercase()
}

fn normalize_noun_cow(noun: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = noun.trim();
    if trimmed.bytes().all(|b| !b.is_ascii_lowercase()) {
        std::borrow::Cow::Borrowed(trimmed)
    } else {
        std::borrow::Cow::Owned(trimmed.to_ascii_uppercase())
    }
}

/// 快照里登记的 `significant` 原值；`None` 表示这个 noun 不在快照里。
///
/// 与 [`noun_is_significant`] 是两件事：这里的 `Some(false)` 是「core 说不显著」，
/// `None` 是「我们没导到它」。C0-2 要求这两者分开断言。
pub fn core_significant_bit(noun: &str) -> Option<bool> {
    core_noun_granularity()
        .significant
        .get(normalize_noun_cow(noun).as_ref())
        .copied()
}

/// 快照里登记的 `toplevel`（661628）原值；`None` 表示这个 noun 不在快照里。
///
/// **只读查询，判定链一行不读它。** 它是 Core3D **3D 绘制侧**（`DES_DrawList` 的
/// TOPF 家族）的粒度位，与 `significant`（DRAFT 局部更新侧）是两套：211 / 127 /
/// 交集 93。这里没有配套的 `noun_is_toplevel()` 是有意的——加了那个名字，
/// 下一个人就会把它当判据用，而两套口径能不能换、怎么换，是
/// `docs/evidence/2026-09-04-noun-toplevel-reconciliation.md` 还没判完的事。
pub fn core_toplevel_bit(noun: &str) -> Option<bool> {
    core_noun_granularity()
        .toplevel
        .get(&normalized_noun(noun))
        .copied()
}

/// 快照里登记的两个 primitive 位原值 `(primitive_a, primitive_b)`。
pub fn core_primitive_bits(noun: &str) -> Option<(bool, bool)> {
    let table = core_noun_granularity();
    let noun = normalized_noun(noun);
    let a = table.primitive_a.get(&noun).copied()?;
    let b = table.primitive_b.get(&noun).copied()?;
    Some((a, b))
}

/// core 眼里这个 noun 是不是一个「块」。
///
/// 快照外的 noun 保守返回 `true`，与 `primary_list_hint` 同口径：多当一次生成根
/// 是多做，判错成「不显著」是漏画。
pub fn noun_is_significant(noun: &str) -> bool {
    core_significant_bit(noun).unwrap_or(true)
}

/// core 的 `IsPrimitive`：**两位取或**（证据 §4）。
///
/// 不能改读字典的 `primitive`——它只等于 `primitive_a`，会漏掉整个结构族
/// （`GENSEC` `SCTN` `WALL` `FLOOR` `PANE` … 27 个 noun，P1 §3.2）。
pub fn noun_is_primitive(noun: &str) -> bool {
    core_primitive_bits(noun).is_none_or(|(a, b)| a || b)
}

/// 位表的覆盖面（观测用，不参与判定）。
pub fn core_noun_granularity_coverage() -> CoreGranularityCoverage {
    let table = core_noun_granularity();
    CoreGranularityCoverage {
        nouns: table.significant.len(),
        significant: table.significant.values().filter(|bit| **bit).count(),
        primitive: table
            .primitive_a
            .iter()
            .filter(|(noun, a)| **a || table.primitive_b.get(*noun).copied().unwrap_or(false))
            .count(),
        toplevel: table.toplevel.values().filter(|bit| **bit).count(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GenerationRootKind {
    #[default]
    DeliveryUnit,
    Normal,
}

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

pub fn is_coarse_hierarchy_noun(noun: &str) -> bool {
    let noun = normalize_noun_cow(noun);
    COARSE_HIERARCHY_NOUNS.contains(&noun.as_ref())
}

pub fn is_delivery_unit_noun(noun: &str, unit_types: &[String]) -> bool {
    let noun = normalize_noun_cow(noun);
    if NON_DELIVERY_UNIT_NOUNS.contains(&noun.as_ref()) {
        return false;
    }
    unit_types.iter().any(|candidate| candidate == noun.as_ref())
}

fn is_component_only_noun(noun: &str) -> bool {
    let noun = normalize_noun_cow(noun);
    NON_DELIVERY_UNIT_NOUNS.contains(&noun.as_ref())
}

/// Append trimmed, upper-cased, de-duplicated nouns to `out`.
///
/// Hierarchy containers and known component-only nouns are dropped whatever
/// the configuration says. Rejected entries are returned so the caller can
/// report a misconfiguration instead of silently narrowing the set.
fn extend_unit_types<'a>(
    out: &mut Vec<String>,
    raw_types: impl IntoIterator<Item = &'a String>,
) -> Vec<String> {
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
///
/// `configured` (`delivery_unit_types`) replaces the defaults outright when
/// present — including an explicitly empty array, which means "no delivery
/// units, every change uses normal granularity". `appended`
/// (`append_delivery_unit_types`) only applies to the default set and is
/// ignored once `configured` is present.
pub fn resolve_delivery_unit_types_from_config(
    configured: Option<&[String]>,
    appended: &[String],
) -> Vec<String> {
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
///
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

fn delivery_root(
    chain: &[(RefnoEnum, GenerationNode)],
    unit_types: &[String],
) -> Option<GenerationRoot> {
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

/// T2b / Core3D R9：字典判 point 容器、core 位表却**明确**判显著的 noun，开关
/// `model_significant_over_point` 开着时自己就是生成根（E3D 3.1 快照里只有 `AIDTEX`，
/// `the_significant_over_point_override_only_moves_aidtex` 钉着「恰好一个」）。
///
/// 判据是 `significant_bit(noun) == Some(true)`，**不是** [`noun_is_significant`]：后者对快照外的
/// noun 保守取真，开关开着时会把一个没导到的 point noun 抬成根——「未知 noun 走名单兜底」
/// 这条边界（C1-3）就被改了。今天快照 unknown = 0，两种写法行为相同；换版本重导那天才分开。
/// `significant_bit` 作参数只为让 C1-3 能构造「快照外」那一态，生产调用方传 [`core_significant_bit`]。
fn significant_point_container_is_its_own_root(
    noun: &str,
    significant_bit: impl Fn(&str) -> Option<bool>,
) -> bool {
    crate::options::model_significant_over_point()
        && is_loop_container_noun(noun)
        && significant_bit(noun) == Some(true)
}

/// Resolve a changed element:
/// 1. nearest MDU self/ancestor;
/// 2. otherwise its significant owner, crossing loop containers;
/// 3. if the owner is SITE/ZONE/WORL (or missing), the element itself;
/// 4. hierarchy/loop containers themselves are never fallback roots — except a
///    core-significant point container behind `model_significant_over_point` (T2b).
pub fn resolve_element_generation_root(
    refno: RefnoEnum,
    unit_types: &[String],
    lookup: impl FnMut(RefnoEnum) -> Option<GenerationNode>,
) -> Option<GenerationRoot> {
    let chain = collect_chain(refno, lookup)?;
    if let Some(root) = delivery_root(&chain, unit_types) {
        return Some(root);
    }

    let (self_refno, self_node) = chain.first()?;
    if significant_point_container_is_its_own_root(&self_node.noun, core_significant_bit) {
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
/// MDU still takes precedence.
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
            GenerationNode {
                owner,
                noun: pe.noun,
                name: pe.name,
            },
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
///
/// 暂存窗口里的锁范围解析必须走这条路而不是 [`resolve_live_element_generation_root`]：
/// 解析阶段的删除与修改都渲染成 `UPDATE pe:…`，而 `UPDATE` 命不中记录就是空操作，
/// 暂存库起点又是空的——这两类目标在窗口内查无此行，归属会静默解析成 `None`。
/// 窗口前的归属只有持久层说了算。
///
/// 兄弟节点共享祖先，缓存把一棵子树的链遍历从「每个节点一整条链」压回「每个祖先一次」。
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
///
/// 房间面板补偿需要把多个缺失 PANE 合并到同一个生成根，同时在生成完成后逐块验证；
/// 只返回根会丢掉这层对应关系。
pub async fn resolve_generation_roots_with_targets_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    unit_types: &[String],
) -> anyhow::Result<Vec<(RefnoEnum, GenerationRoot)>> {
    resolve_generation_roots_with_targets_via(ReadVia::Connection(db), refnos, unit_types).await
}

/// [`resolve_generation_roots_on`] 的持久层大批量版：整块预读 `pe` 那一步在块多时分到写道上读
/// （[`ReadVia::Durable`]），逐条补读照旧在共享连接上。页面上对一个范围删模型、生成模型开头解生成根用它
/// ——一个 SITE 几万个元素，这一步原来全挤在共享连接上。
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

    (!is_loop_container_noun(self_noun)).then_some((
        self_refno,
        self_noun,
        GenerationRootKind::Normal,
    ))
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
                GenerationRoot {
                    root,
                    noun: normalized_noun(noun),
                    name: String::new(),
                    kind,
                },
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
            let keys = chunk
                .iter()
                .map(RefnoEnum::to_pe_key)
                .collect::<Vec<_>>()
                .join(",");
            format!("SELECT VALUE [id, name ?? ''] FROM [{keys}];")
        })
        .collect::<Vec<_>>();
    let mut names: HashMap<RefnoEnum, String> = HashMap::with_capacity(unique_roots.len());
    crate::data_interface::helper::read_in_order(via, statements, |_, response| {
        let mut resp = response?.check()?;
        for (id, name) in resp.take::<Vec<(surrealdb::sql::Thing, String)>>(0)? {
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
        super::tree_idx::resolve_nodes_for_generation_roots_on(via.connection(), refnos).await?
    else {
        return Ok(None);
    };
    let resolved = resolve_generation_roots_from_nodes(via, refnos, &index_nodes, unit_types).await?;
    Ok(Some(resolved))
}

/// 一次要解析的元素到这个数才整块预读：少的时候逐条读，多半只读得到几个祖先。
const PRELOAD_NODES_AT: usize = 64;
/// 整块预读一块读多少个 `pe`。同时在飞几块、块多时分到哪几条连接上，由 `helper::read_in_order` 定。
const PRELOAD_NODES_BATCH: usize = 256;

/// 把 `refnos` 自己的 `pe` 行整块读进 `nodes`，省掉 [`load_chain_into`] 里逐个元素的那一次往返。
///
/// 一棵大子树的元素互为祖先，逐个读就是「每个元素一次往返」：7997 最大的 SITE 有 75,969 个元素，
/// 光这一步 12.5 s（2026-12-01 实测）。整块读一块 256 个，各块一起发出去、按发出的顺序收。
///
/// **只是预热，不改判定**：读回来的是与 [`aios_core::get_pe_on`] 同一份投影（`* OMIT id`）、同一个
/// `SPdmsElement`。一行只有在「id 列与行上的 `refno` 对得上」时才进缓存；哪一块读不动、条数对不上、
/// 或者哪一行对不上，就当没预读过，那些元素照旧由 [`load_chain_into`] 逐个读、逐个报错。
/// 库里没有的元素不进缓存（不在这里记「缺行」），同样留给逐个读去认。
async fn preload_nodes(
    via: ReadVia<'_>,
    refnos: &[RefnoEnum],
    nodes: &mut HashMap<RefnoEnum, Option<GenerationNode>>,
) {
    let statements = refnos
        .chunks(PRELOAD_NODES_BATCH)
        .map(|chunk| {
            let keys = chunk
                .iter()
                .map(RefnoEnum::to_pe_key)
                .collect::<Vec<_>>()
                .join(",");
            format!("SELECT VALUE id FROM [{keys}]; SELECT * OMIT id FROM [{keys}];")
        })
        .collect::<Vec<_>>();
    let read = crate::data_interface::helper::read_in_order(via, statements, |_, response| {
        let loaded = response
            .map_err(anyhow::Error::from)
            .and_then(|mut response| {
                let ids = response.take::<Vec<surrealdb::sql::Thing>>(0)?;
                let rows = response.take::<Vec<aios_core::pe::SPdmsElement>>(1)?;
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
///
/// 终止条件与 [`collect_chain`] 逐条对齐（缺行 / 无 owner / 粗层级容器 / 深度上限），
/// 否则缓存里会缺掉纯函数要读的那一节。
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

// ---------------------------------------------------------------------------
// 子树枚举：一个根（通常是 WORL）之下的全部生成根，读文件不读 `pe`（ADR-056 N7）。
// ---------------------------------------------------------------------------

/// 枚举器眼里的一个元素：noun、文件里存的 NAME、按**存储原序**的直接成员。
///
/// 取数适配各自负责把 direct attmap（`TYPE` / `NAME` / `members`）或 e3d-io
/// `DbElement`（`element_type` / `stored_name` / `member_refnos`）投影成这个形状；
/// 遍历本身只认这三格。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SubtreeElement {
    pub noun: String,
    pub name: String,
    /// 成员原序是语义的一部分（BRAN 的成员序就是管路走向），不排序不去重。
    pub members: Vec<RefnoEnum>,
}

/// `root` 子树（含它自己）里的全部生成根，按存储成员序前序排列。
///
/// 口径与 direct 模式 `/model/ensure` 一直用的那段一致：交付单元优先，进了交付单元
/// 之下就不再出根；交付单元之外 Core3D 判显著的 noun 兜底成根，并继续向下走（显著
/// 节点名下的显著节点也是根）。层级容器（WORL / SITE / ZONE）永远不是根——位表里
/// 它们本来就不显著，这里再守一道是为了 `WORLD` 这类不在位表里的别名，以及位表
/// 加载失败时「未知即显著」的保守分支不会把容器变成根。
///
/// 这是 direct 按需选根（`DirectStore` 适配，`direct_tree.rs`）与增量规划器文件侧
/// 根枚举（[`enumerate_generation_roots`]，e3d-io `DbSet` 适配）**共用的唯一一段遍历**。
/// 每个元素恰好 lookup 一次；成员表重复项与成环只算一次。读不到元素整体报错，
/// 不静默漏根。
pub fn enumerate_generation_roots_in_subtree(
    root: RefnoEnum,
    unit_types: &[String],
    lookup: impl FnMut(RefnoEnum) -> anyhow::Result<SubtreeElement>,
) -> anyhow::Result<Vec<GenerationRoot>> {
    let mut seen = HashSet::new();
    enumerate_from_seeds(
        [(root, false)],
        unit_types,
        |refno| seen.insert(refno),
        lookup,
    )
}

/// DFS 核：种子栈与去重判据可注入——串行调用给本地 `HashSet`；并行调用（按成员切
/// 单元的枚举）给共享 claim，先 claim 后读、claim 不过连子树一起跳过，与原 `seen`
/// 语义逐字一致。`inside_delivery` 为种子元组的第二分量。
pub(crate) fn enumerate_from_seeds(
    seeds: impl IntoIterator<Item = (RefnoEnum, bool)>,
    unit_types: &[String],
    mut claim: impl FnMut(RefnoEnum) -> bool,
    mut lookup: impl FnMut(RefnoEnum) -> anyhow::Result<SubtreeElement>,
) -> anyhow::Result<Vec<GenerationRoot>> {
    let mut out = Vec::new();
    let mut stack: Vec<(RefnoEnum, bool)> = seeds.into_iter().collect();
    while let Some((current, inside_delivery)) = stack.pop() {
        if !claim(current) {
            continue;
        }
        let element = lookup(current)?;
        let noun = normalized_noun(&element.noun);
        // SAVEWORK creates a separate DBMETA → DBMDAT bookkeeping tree. These
        // are database records, not unknown design nouns: the conservative
        // significant-bit fallback must not turn every save into model work.
        // The recorded P/H/E windows exercise this through the real collector.
        if matches!(noun.as_str(), "DBMETA" | "DBMDAT") {
            continue;
        }
        let delivery = is_delivery_unit_noun(&noun, unit_types);
        if delivery
            || (!inside_delivery && !is_coarse_hierarchy_noun(&noun) && noun_is_significant(&noun))
        {
            out.push(GenerationRoot {
                root: current,
                noun: noun.clone(),
                name: element.name.trim().to_string(),
                kind: if delivery {
                    GenerationRootKind::DeliveryUnit
                } else {
                    GenerationRootKind::Normal
                },
            });
        }
        let next_inside = inside_delivery || delivery;
        stack.extend(
            element
                .members
                .into_iter()
                .rev()
                .map(|member| (member, next_inside)),
        );
    }
    Ok(out)
}

/// e3d-io `RefNo` → `RefnoEnum`（两个 u32 字拼成一个 u64）。
pub(crate) fn refno_from_e3d(refno: RefNo) -> RefnoEnum {
    RefnoEnum::from(RefU64::from_two_nums(refno.word0, refno.word1))
}

/// `RefnoEnum` → e3d-io `RefNo`；会话引用（`SesRef`）只取它的 refno 部分。
pub(crate) fn refno_to_e3d(refno: RefnoEnum) -> RefNo {
    let raw = refno.refno().0;
    RefNo::new((raw >> 32) as u32, raw as u32)
}

/// e3d-io 取数适配：noun 由记录 noun hash 反查，NAME 取文件原文（没存就空），成员按
/// 记录里的原序。库未注册、元素不存在都按错误上抛。
pub fn subtree_element_from_set(
    set: &Arc<DbSet>,
    refno: RefnoEnum,
) -> anyhow::Result<SubtreeElement> {
    let element = set.element(refno_to_e3d(refno));
    let noun = element
        .element_type()
        .with_context(|| format!("read TYPE of {refno} from e3d-io"))?;
    let name = element
        .stored_name()
        .with_context(|| format!("read NAME of {refno} from e3d-io"))?
        .unwrap_or_default();
    let members = element
        .member_refnos()
        .with_context(|| format!("read members of {refno} from e3d-io"))?
        .into_iter()
        .map(refno_from_e3d)
        .collect();
    Ok(SubtreeElement {
        noun,
        name,
        members,
    })
}

/// 给定若干顶层元素（通常是一个库的 WORL 根，即 `scan_index(...).roots`），在 `DbSet`
/// 钉住的会话上枚举它们之下的全部生成根。
///
/// 这就是 `fn::sync_gen_roots` 的文件侧替身（ADR-056 F10 / N7）：一行 SurrealDB 都不读，
/// 从未跑过数据增量、`pe` 零行的库也能得出根集。返回顺序 = `roots` 顺序 × 各自子树的
/// 存储成员序前序。
pub fn enumerate_generation_roots(
    set: &Arc<DbSet>,
    roots: &[RefNo],
    unit_types: &[String],
) -> anyhow::Result<Vec<GenerationRoot>> {
    let mut out = Vec::new();
    for &root in roots {
        out.extend(enumerate_generation_roots_in_subtree(
            refno_from_e3d(root),
            unit_types,
            |refno| subtree_element_from_set(set, refno),
        )?);
    }
    Ok(out)
}

/// `pe` 持久层重建的本库生成根清单（issue #56，2026-10-19）。
///
/// [`enumerate_generation_roots`] 要 E3D 源文件（`DbSet@T`）——部署包不带工程文件、
/// 只带库的数据节点上文件侧枚举走不通。持久层元素（`pe` 的 `noun` / `owner`）里同一棵
/// 层级树还在：拿 `owner` 反查出成员表，跑 [`enumerate_generation_roots_in_subtree`]
/// 同一段遍历——判据逐字不变（交付单元是根、单元之内不再出根、显著 noun 各成根、
/// 层级容器永不为根），成员序只影响输出顺序、不影响根的集合，零几何行的根照样在
/// 清单里。与文件侧的口径差只有一处：根集是「库上此刻的元素」而不是「文件此刻的
/// 元素」。
///
/// 树顶 = `owner` 缺失 / 无效（`pe:0_0`）/ 指向库外 / 自指的元素。属主在别库的
/// 元素从它自己起枚举——它的祖先一侧天然是层级容器，对根集没有影响。refno 解析
/// 不了的行跳过：一行坏最多漏一根，整体报错会让整库房间永远无法对齐。
pub async fn enumerate_durable_generation_roots(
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
    let mut resp = aios_core::SUL_DB
        .query(format!(
            "SELECT record::id(id) AS refno, noun, record::id(owner) AS owner \
             FROM pe WHERE dbnum = {dbnum}"
        ))
        .await?
        .check()?;
    let rows: Vec<PeRow> = resp.take(0)?;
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
/// 自指的元素按树顶处理——`scan_index(..).roots` 的持久侧替身。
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
    // 根集与序无关。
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
        .copied()
        .collect();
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

    fn r(id: u32) -> RefnoEnum {
        RefU64::from_two_nums(24381, id).into()
    }

    fn owned(types: &[&str]) -> Vec<String> {
        types.iter().map(|noun| noun.to_string()).collect()
    }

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

    /// Same regimen as `core_primary_list_snapshot_is_complete_and_self_consistent`
    /// in `model_impact.rs`: the counts have to add up, `unknown` may not leak into
    /// the resolved map, and the core.dll the numbers came from is pinned.
    #[test]
    fn core_noun_granularity_snapshot_is_complete_and_self_consistent() {
        let snapshot: serde_json::Value =
            serde_json::from_str(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON).unwrap();
        assert_eq!(snapshot["schema"], 3);
        assert_eq!(
            snapshot["core_sha256"],
            "668783707a924c343759e99e8676fa8482d14987f4d83f10a83246001a7f5c18"
        );
        assert_eq!(snapshot["count"], 1931);

        // (field, id, fieldType, true_count). fieldType is core's own verdict via
        // `DB_Noun::fieldType`; 0 is the bool overload. It is recorded because
        // reading a field through the wrong overload is silent, not an error.
        // `toplevel` carries `None`: it came from the offline dictionary, not from
        // that live channel, and claiming a fieldType we never measured is the same
        // silent-wrong-overload hazard the column exists to catch.
        let expected = [
            ("significant", 90536458u64, Some(0), 127usize),
            ("primitive_a", 659518, Some(0), 347),
            ("primitive_b", 196958940, Some(0), 112),
            ("toplevel", 661628, None, 211),
        ];
        assert_eq!(
            snapshot["fields"].as_object().unwrap().len(),
            expected.len()
        );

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
            assert_eq!(
                field["false_count"],
                1931 - true_count,
                "{name} false count"
            );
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

        // 渠道要分得开：三个位是 live `getField` 导的，`toplevel` 是离线字典解析的。
        // 混成一句「都是 core 说的」，下一次有人拿它当同等强度的证据用。
        assert_eq!(
            granularity_field(&snapshot, "toplevel")["provenance"],
            "offline-dict"
        );
        assert_eq!(
            snapshot["toplevel_source_sha256"],
            "c57f941f6562d82672788d93f9a080796ef3f48189a5ef2a7d00e07a83fa47fa"
        );
        for name in ["significant", "primitive_a", "primitive_b"] {
            assert!(
                granularity_field(&snapshot, name)["provenance"].is_null(),
                "{name} 是 live 通道导的，不该带 provenance 标记"
            );
        }
    }

    /// `IsPrimitive` reads two fields and ors them (evidence section 4). Neither
    /// bit contains the other, so collapsing the pair into one lookup would lose
    /// nouns - 27 of them on this snapshot.
    #[test]
    fn the_two_primitive_bits_are_not_redundant() {
        let snapshot: serde_json::Value =
            serde_json::from_str(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON).unwrap();
        let primitive_a = nouns_where_true(&granularity_field(&snapshot, "primitive_a"));
        let primitive_b = nouns_where_true(&granularity_field(&snapshot, "primitive_b"));
        assert!(!primitive_b.is_subset(&primitive_a));
        assert_eq!(primitive_a.union(&primitive_b).count(), 374);
    }

    /// The reconciliation P1 exists to do, reduced to the one comparison we can
    /// already make: core calls three of our four default MDU types significant
    /// and does not call `SUPPO` significant. Pinned so that a snapshot refresh
    /// that changes the answer shows up as a failure rather than as a silent
    /// premise change under the parity plan.
    #[test]
    fn core_disagrees_with_our_default_delivery_units_on_suppo_alone() {
        let snapshot: serde_json::Value =
            serde_json::from_str(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON).unwrap();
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
            assert!(
                !significant.contains(*noun),
                "core would make the hierarchy container {noun} a generation root"
            );
        }
    }

    /// T2a：位表进生产。判定链还不读它，所以这里断言的全部是查询本身——
    /// 尤其是「登记为假」与「不在快照里」必须给出相反的答案（C0-2）。
    #[test]
    fn core_bits_are_queryable_and_unknown_nouns_stay_conservative() {
        assert_eq!(core_significant_bit("EQUI"), Some(true));
        assert!(noun_is_significant("EQUI"));

        // core 说不显著。这一条是 `SUPPO`——我们唯一与 core 不同判的 MDU。
        assert_eq!(core_significant_bit("SUPPO"), Some(false));
        assert!(!noun_is_significant("SUPPO"));

        // 快照外的 noun：没有原值，但保守当作显著。
        assert_eq!(core_significant_bit("FOOB"), None);
        assert!(noun_is_significant("FOOB"));
        assert_eq!(core_primitive_bits("FOOB"), None);
        assert!(noun_is_primitive("FOOB"));

        // 输入按 noun 字段原样来，可能带空白和小写。
        assert_eq!(core_significant_bit(" equi "), Some(true));
        assert_eq!(core_primitive_bits("nozz"), Some((true, false)));
    }

    /// `IsPrimitive` 取两位的或。改读字典的 `primitive`（= `primitive_a`）
    /// 会把整个结构族判成非图元——R12 上卷实现的那一刻就是真漏。
    #[test]
    fn is_primitive_ors_both_bits_and_keeps_them_separate() {
        assert_eq!(core_primitive_bits("GENSEC"), Some((false, true)));
        assert!(noun_is_primitive("GENSEC"));
        assert_eq!(core_primitive_bits("NOZZ"), Some((true, false)));
        assert!(noun_is_primitive("NOZZ"));
        assert_eq!(core_primitive_bits("ZONE"), Some((false, false)));
        assert!(!noun_is_primitive("ZONE"));

        let snapshot: serde_json::Value =
            serde_json::from_str(CORE_NOUN_GRANULARITY_SNAPSHOT_JSON).unwrap();
        let primitive_a = nouns_where_true(&granularity_field(&snapshot, "primitive_a"));
        let b_only: Vec<String> = nouns_where_true(&granularity_field(&snapshot, "primitive_b"))
            .into_iter()
            .filter(|noun| !primitive_a.contains(noun))
            .collect();
        assert_eq!(b_only.len(), 27);
        assert!(b_only.iter().all(|noun| noun_is_primitive(noun)));
    }

    /// 位表确实装进了这个进程——三个计数与快照自洽测试里的数字对得上。
    /// 解析失败的兜底会让这三个数变成 0，所以这条同时是那条兜底的守卫。
    #[test]
    fn the_granularity_snapshot_is_loaded_into_the_process() {
        assert_eq!(
            core_noun_granularity_coverage(),
            CoreGranularityCoverage {
                nouns: 1931,
                significant: 127,
                primitive: 374,
                toplevel: 211,
            }
        );
    }

    #[test]
    fn absent_config_uses_defaults_plus_appended() {
        assert_eq!(
            resolve_delivery_unit_types_from_config(None, &[]),
            owned(&["BRAN", "HANG", "SUPPO", "EQUI"])
        );
        assert_eq!(
            resolve_delivery_unit_types_from_config(None, &owned(&[" pipe ", "BRAN", ""])),
            owned(&["BRAN", "HANG", "SUPPO", "EQUI", "PIPE"])
        );
    }

    #[test]
    fn configured_types_replace_defaults_and_ignore_appended() {
        assert_eq!(
            resolve_delivery_unit_types_from_config(
                Some(&owned(&["equi", " pipe ", "EQUI"])),
                &owned(&["HANG"])
            ),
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
            resolve_delivery_unit_types_from_config(
                Some(&owned(&["ZONE", "SITE", "FTUB", "EQUI"])),
                &[]
            ),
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
                GenerationNode {
                    owner: None,
                    noun: "ZONE".into(),
                    name: String::new(),
                },
            ),
            (
                r(5),
                GenerationNode {
                    owner: Some(r(3)),
                    noun: "BRAN".into(),
                    name: String::new(),
                },
            ),
            (
                r(6),
                GenerationNode {
                    owner: Some(r(5)),
                    noun: "FTUB".into(),
                    name: String::new(),
                },
            ),
            (
                r(7),
                GenerationNode {
                    owner: Some(r(6)),
                    noun: "TUBE".into(),
                    name: String::new(),
                },
            ),
            (
                r(8),
                GenerationNode {
                    owner: Some(r(3)),
                    noun: "EQUI".into(),
                    name: String::new(),
                },
            ),
            (
                r(9),
                GenerationNode {
                    owner: Some(r(8)),
                    noun: "NOZZ".into(),
                    name: String::new(),
                },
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

    /// U-H3：通风构件归到最近的 BRAN 交付单元；HVAC 容器自身像 PIPE 一样落自身（Normal）、
    /// 不是交付单元根，ZONE 永不成根。形状按 7997 `HVAC → BRAN 24381/100817 →
    /// {STRT, DAMP, TRNS, BATT, BEND}`——与 `tests/hvac_bran_increment.rs` 同源，这里钉 change-time 路。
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
        // HVAC 自身：落自身、Normal——不是交付单元，也不进窗口根集（与 PIPE 同形）。
        assert!(!is_delivery_unit_noun("HVAC", &units));
        assert_eq!(
            resolve(r(2)),
            Some((r(2), "HVAC".into(), GenerationRootKind::Normal))
        );
        assert_eq!(resolve(r(1)), None, "ZONE 是层级容器，永不成根");
    }

    /// U-E2：设备子件归到最近的 EQUI 交付单元；EQUI 本身即 MDU（自成根）。SUBE 虽是 core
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
        assert_eq!(
            resolve(r(2)),
            Some((r(2), "EQUI".into(), GenerationRootKind::DeliveryUnit))
        );
        assert_eq!(resolve(r(1)), None, "ZONE 是层级容器，永不成根");
    }

    /// 电缆桥架 `ZONE → CWAY → CWBRAN → {CTMTRL → CTSTRA → CTRAY, RPATH → POINTR}`（U-T1）。
    ///
    /// core 位表里只有 `CWBRAN` 显著，`CTMTRL / CTSTRA / CTRAY / RPATH / POINTR` 都不显著，
    /// 而默认交付单元集又不含 `CWBRAN`：于是 change-time 路（[`resolve_element_generation_root`]，
    /// 显著属主 = 直接属主）把托盘的变化归到 `CTSTRA`，文件侧枚举
    /// （[`enumerate_generation_roots_in_subtree`]）却只出 `CWBRAN`——同一只托盘在两条路上
    /// 得到的根互不相交。路径侧不一样：`RPATH` 是点容器（noun 能力表 `point = true`），
    /// 归根时被跨过，`POINTR` / `RPATH` 直接落到 `CWBRAN`。把 `CWBRAN` 配进
    /// `append_delivery_unit_types` 之后两条路全部合上。
    /// 前半段钉的是现状，后半段是契约；改归根规则时两段要一起改。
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
        assert!(
            is_loop_container_noun("RPATH"),
            "test premise: RPATH is a point container in the noun capability table"
        );
        for noun in ["CWAY", "CTMTRL", "CTSTRA", "CTRAY", "RPATH", "POINTR"] {
            assert_eq!(
                core_significant_bit(noun),
                Some(false),
                "test premise: {noun}"
            );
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

        // 现状：默认交付单元集下，托盘归到直接属主，枚举只认 CWBRAN。
        let defaults = resolve_delivery_unit_types(&[]);
        assert!(!defaults.iter().any(|noun| noun == "CWBRAN"));
        assert_eq!(
            resolve(r(6), &defaults),
            Some((r(5), "CTSTRA".into(), GenerationRootKind::Normal))
        );
        assert_eq!(
            resolve(r(5), &defaults),
            Some((r(4), "CTMTRL".into(), GenerationRootKind::Normal))
        );
        // 路径侧跨过点容器 RPATH：POINTR 与 RPATH 自身都落到 CWBRAN（恰好在枚举根集里）。
        for member in [r(7), r(8)] {
            assert_eq!(
                resolve(member, &defaults),
                Some((r(3), "CWBRAN".into(), GenerationRootKind::Normal)),
                "{member} must cross the RPATH point container"
            );
        }
        assert_eq!(
            enumerate(&defaults),
            vec![(r(3), "CWBRAN".into(), GenerationRootKind::Normal)]
        );

        // 契约：CWBRAN 配成交付单元后，托盘 / 直段 / 材料容器 / 路径 / 路径点全部归到 CWBRAN，
        // 枚举也只出它。
        let with_cwbran = resolve_delivery_unit_types(&owned(&["CWBRAN"]));
        for member in [r(4), r(5), r(6), r(7), r(8)] {
            assert_eq!(
                resolve(member, &with_cwbran),
                Some((r(3), "CWBRAN".into(), GenerationRootKind::DeliveryUnit)),
                "{member} must roll up to the CWBRAN delivery unit"
            );
        }
        assert_eq!(
            enumerate(&with_cwbran),
            vec![(r(3), "CWBRAN".into(), GenerationRootKind::DeliveryUnit)]
        );
        // CWAY 与 ZONE 从头到尾都不是根集成员。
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
                GenerationNode {
                    owner: Some(r(3)),
                    noun: "BRAN".into(),
                    name: String::new(),
                },
            ),
            (
                r(6),
                GenerationNode {
                    owner: Some(r(5)),
                    noun: "FTUB".into(),
                    name: String::new(),
                },
            ),
            (
                r(7),
                GenerationNode {
                    owner: Some(r(6)),
                    noun: "TUBE".into(),
                    name: String::new(),
                },
            ),
        ]);

        let resolve = |refno| {
            resolve_element_generation_root(refno, &[], |id| nodes.get(&id).cloned())
                .map(|root| (root.root, root.noun, root.kind))
        };

        assert_eq!(
            resolve(r(7)),
            Some((r(5), "BRAN".into(), GenerationRootKind::Normal))
        );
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
                GenerationNode {
                    owner: Some(r(2)),
                    noun: "PAVE".into(),
                    name: String::new(),
                },
            ),
            (
                r(1),
                GenerationNode {
                    owner: Some(r(2)),
                    noun: "VERT".into(),
                    name: String::new(),
                },
            ),
            (
                r(2),
                GenerationNode {
                    owner: Some(r(3)),
                    noun: "PLOO".into(),
                    name: String::new(),
                },
            ),
            (
                r(3),
                GenerationNode {
                    owner: Some(r(4)),
                    noun: "FLOOR".into(),
                    name: String::new(),
                },
            ),
            (
                r(4),
                GenerationNode {
                    owner: None,
                    noun: "CFLOOR".into(),
                    name: "/TEST-FLOOR".into(),
                },
            ),
            (
                r(5),
                GenerationNode {
                    owner: Some(r(6)),
                    noun: "WALL".into(),
                    name: String::new(),
                },
            ),
            (
                r(6),
                GenerationNode {
                    owner: None,
                    noun: "CWALL".into(),
                    name: "/TEST-WALL".into(),
                },
            ),
            (
                r(7),
                GenerationNode {
                    owner: Some(r(8)),
                    noun: "SPINE".into(),
                    name: String::new(),
                },
            ),
            (
                r(8),
                GenerationNode {
                    owner: Some(r(9)),
                    noun: "GENSEC".into(),
                    name: "/TEST-GENSEC".into(),
                },
            ),
            (
                r(9),
                GenerationNode {
                    owner: Some(r(10)),
                    noun: "FRMW".into(),
                    name: String::new(),
                },
            ),
            (
                r(10),
                GenerationNode {
                    owner: None,
                    noun: "SUPPO".into(),
                    name: "/TEST-SUPPO".into(),
                },
            ),
            (
                r(11),
                GenerationNode {
                    owner: Some(r(12)),
                    noun: "PLDATU".into(),
                    name: String::new(),
                },
            ),
            (
                r(12),
                GenerationNode {
                    owner: Some(r(5)),
                    noun: "JLDATU".into(),
                    name: String::new(),
                },
            ),
        ]);
        let units = resolve_delivery_unit_types(&[]);

        let pave_root =
            resolve_element_generation_root(r(0), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((pave_root.root, pave_root.noun.as_str()), (r(3), "FLOOR"));

        let vertex_root =
            resolve_element_generation_root(r(1), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!(
            (vertex_root.root, vertex_root.noun.as_str()),
            (r(3), "FLOOR")
        );

        let floor_root =
            resolve_element_generation_root(r(3), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!(
            (floor_root.root, floor_root.noun.as_str()),
            (r(4), "CFLOOR")
        );

        let wall_root =
            resolve_element_generation_root(r(5), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((wall_root.root, wall_root.noun.as_str()), (r(6), "CWALL"));

        let gensec_root =
            resolve_element_generation_root(r(8), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!(
            (gensec_root.root, gensec_root.noun.as_str()),
            (r(10), "SUPPO")
        );

        let spine_root =
            resolve_element_generation_root(r(7), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!(
            (spine_root.root, spine_root.noun.as_str()),
            (r(10), "SUPPO")
        );

        let datum_root =
            resolve_element_generation_root(r(11), &units, |id| nodes.get(&id).cloned()).unwrap();
        assert_eq!((datum_root.root, datum_root.noun.as_str()), (r(5), "WALL"));
    }

    #[test]
    fn significant_over_point_only_promotes_aidtex_when_enabled() {
        let nodes = HashMap::from([
            (
                r(1),
                GenerationNode {
                    owner: Some(r(2)),
                    noun: "AIDTEX".into(),
                    name: "/AID-TEXT".into(),
                },
            ),
            (
                r(2),
                GenerationNode {
                    owner: Some(r(3)),
                    noun: "ZONE".into(),
                    name: "/ZONE".into(),
                },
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

        {
            let _override = crate::options::SignificantOverPointOverride::set(false);
            assert!(
                resolve_element_generation_root(r(1), &[], |id| nodes.get(&id).cloned()).is_none(),
                "the compatibility-off path keeps point containers out of the root set"
            );
        }
        {
            let _override = crate::options::SignificantOverPointOverride::set(true);
            let root = resolve_element_generation_root(r(1), &[], |id| nodes.get(&id).cloned())
                .expect("the significant bit promotes AIDTEX");
            assert_eq!((root.root, root.noun.as_str()), (r(1), "AIDTEX"));
        }
    }

    // ---- T2b 契约（用例集 C1-1 / C1-2 / C1-3 + 「恰好只差 AIDTEX」） ----

    /// `(refno, owner, noun)` 摆成一条 owner 链，省掉每条用例里的 `GenerationNode` 样板。
    fn owner_chain(nodes: &[(u32, Option<u32>, &str)]) -> HashMap<RefnoEnum, GenerationNode> {
        nodes
            .iter()
            .map(|(id, owner, noun)| {
                (
                    r(*id),
                    GenerationNode {
                        owner: owner.map(r),
                        noun: (*noun).into(),
                        name: format!("/{noun}-{id}"),
                    },
                )
            })
            .collect()
    }

    fn resolve_in(
        nodes: &HashMap<RefnoEnum, GenerationNode>,
        refno: RefnoEnum,
        unit_types: &[String],
    ) -> Option<(RefnoEnum, String, GenerationRootKind)> {
        resolve_element_generation_root(refno, unit_types, |id| nodes.get(&id).cloned())
            .map(|root| (root.root, root.noun, root.kind))
    }

    /// 同一形状在开关两态下各解一次。
    fn resolve_both_states(
        nodes: &HashMap<RefnoEnum, GenerationNode>,
        refno: RefnoEnum,
    ) -> (
        Option<(RefnoEnum, String, GenerationRootKind)>,
        Option<(RefnoEnum, String, GenerationRootKind)>,
    ) {
        let off = {
            let _off = crate::options::SignificantOverPointOverride::set(false);
            resolve_in(nodes, refno, &[])
        };
        let on = {
            let _on = crate::options::SignificantOverPointOverride::set(true);
            resolve_in(nodes, refno, &[])
        };
        (off, on)
    }

    /// C1-1（R9 / R14）：位表说 `AIDTEX` 显著，开关开着它就是自己的根——**含自身**；
    /// 一个 primitive 的根是最近的显著 owner，且那个 owner 在 core 位表里确实显著（位表当 oracle）。
    #[test]
    fn significant_bit_resolves_to_itself_and_to_nearest_significant_owner() {
        let _on = crate::options::SignificantOverPointOverride::set(true);

        let aid = owner_chain(&[
            (1, Some(2), "AIDTEX"),
            (2, Some(3), "ZONE"),
            (3, None, "WORL"),
        ]);
        assert_eq!(core_significant_bit("AIDTEX"), Some(true));
        assert_eq!(
            resolve_in(&aid, r(1), &[]),
            Some((r(1), "AIDTEX".into(), GenerationRootKind::Normal)),
            "a core-significant point container is its own root"
        );

        let equi = owner_chain(&[(9, Some(8), "BOX"), (8, Some(3), "EQUI"), (3, None, "ZONE")]);
        assert_eq!(core_significant_bit("BOX"), Some(false));
        assert_eq!(core_significant_bit("EQUI"), Some(true));
        assert_eq!(
            resolve_in(&equi, r(9), &[]),
            Some((r(8), "EQUI".into(), GenerationRootKind::Normal)),
            "a primitive rolls up to its nearest significant owner"
        );
        assert_eq!(
            resolve_in(&equi, r(8), &[]),
            Some((r(8), "EQUI".into(), GenerationRootKind::Normal)),
            "SignificantOwner includes the element itself (R14)"
        );
    }

    /// C1-2（R9）：MDU 是项目交付语义，压过位表——`AIDTEX` 位表显著、开关开着，挂在 EQUI（MDU）下
    /// 仍归到 EQUI 且 kind 是 DeliveryUnit；拿掉 MDU 配置，位表那一层才说话。
    #[test]
    fn delivery_unit_outranks_the_significant_bit() {
        let _on = crate::options::SignificantOverPointOverride::set(true);
        let nodes = owner_chain(&[
            (1, Some(8), "AIDTEX"),
            (9, Some(8), "NOZZ"),
            (8, Some(3), "EQUI"),
            (3, None, "ZONE"),
        ]);
        let units = owned(&["EQUI"]);
        assert_eq!(
            resolve_in(&nodes, r(1), &units),
            Some((r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit))
        );
        assert_eq!(
            resolve_in(&nodes, r(9), &units),
            Some((r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit))
        );
        assert_eq!(
            resolve_in(&nodes, r(1), &[]),
            Some((r(1), "AIDTEX".into(), GenerationRootKind::Normal)),
            "without an MDU the significant bit decides"
        );
    }

    /// C1-3（R9）：位表未知的 noun 走名单兜底，**开关开着也一样**。
    ///
    /// 「字典判 point、快照却没导到」这一态今天用真 noun 构造不出来（1931 个 noun unknown = 0；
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
            owner_chain(&[
                (1, Some(2), "FOOB"),
                (2, Some(3), "ZONE"),
                (3, None, "WORL"),
            ]),
            owner_chain(&[
                (1, Some(8), "FOOB"),
                (8, Some(3), "EQUI"),
                (3, None, "ZONE"),
            ]),
        ] {
            let (off, on) = resolve_both_states(&nodes, r(1));
            assert_eq!(
                off, on,
                "an unknown noun must resolve identically in both states"
            );
            assert!(off.is_some(), "the hand-written list still gives it a root");
        }

        let _on = crate::options::SignificantOverPointOverride::set(true);
        assert!(is_loop_container_noun("AIDTEX"));
        assert!(significant_point_container_is_its_own_root(
            "AIDTEX",
            core_significant_bit
        ));
        assert!(
            !significant_point_container_is_its_own_root("AIDTEX", |_| None),
            "outside the snapshot: never promoted, even with the switch on"
        );
        assert!(!significant_point_container_is_its_own_root(
            "AIDTEX",
            |_| Some(false)
        ));
        assert!(
            !significant_point_container_is_its_own_root("BOX", |_| Some(true)),
            "the override only touches point containers"
        );
    }

    /// R9 / T2b 的「恰好一个」：44 个字典 point noun 加三个 `*DATU` 逐个在两种形状下跑，
    /// 开关开与关的结果对称差**恰好 = {AIDTEX}**。换版本重导后位表若多翻转一个 noun，这条先红。
    #[test]
    fn the_significant_over_point_override_only_moves_aidtex() {
        let mut point_nouns = crate::noun_dict::default_noun_capabilities().point_nouns();
        assert_eq!(point_nouns.len(), 44, "dabacon point capability drifted");
        point_nouns.extend(["JLDATU", "PLDATU", "ENDATU"].map(String::from));

        let mut moved = std::collections::BTreeSet::new();
        for noun in &point_nouns {
            assert!(
                is_loop_container_noun(noun),
                "{noun} must classify as a point container"
            );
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
        assert_eq!(
            moved,
            std::collections::BTreeSet::from(["AIDTEX".to_string()]),
            "the switch may move exactly one noun"
        );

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
    /// 它按 `noun_is_significant` 枚举，`AIDTEX` 直接挂 ZONE 下本来就是恰好一个 Normal 根。
    /// P1 判出的「AIDTEX 零工作项」只发生在旧 PE 路径（`resolve_element_generation_root`）。
    #[test]
    fn direct_enumeration_already_lists_aidtex_under_zone_as_exactly_one_root() {
        let nodes = tree(&[
            (1, "WORL", "/*", &[2]),
            (2, "ZONE", "/Z", &[3, 4]),
            (3, "AIDTEX", "/AID-TEXT", &[]),
            (4, "PTSE", "/PTSE", &[]),
        ]);
        for on in [false, true] {
            let _guard = crate::options::SignificantOverPointOverride::set(on);
            let roots = enumerate_generation_roots_in_subtree(r(1), &[], lookup_in(&nodes))
                .expect("enumerate");
            assert_eq!(
                keys(&roots),
                vec![(r(3), "AIDTEX".to_string(), GenerationRootKind::Normal)],
                "switch={on}: AIDTEX is a root, the non-significant point container PTSE is not"
            );
        }
    }

    // ---- 子树枚举（P2-1 / N7：文件枚举根集，不经 `fn::sync_gen_roots`） ----

    /// `(refno, noun, name, members)` 摆成一棵内存树。`FOOB` 不在 core 位表里，按
    /// `core_bits_are_queryable_and_unknown_nouns_stay_conservative` 的口径保守判显著，
    /// 正好用来扮演「非交付单元的显著 noun」。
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

    /// 与 `DirectTreeService::generation_roots_in_subtree` 同一口径：交付单元优先且其
    /// 子树不再出根；交付单元之外显著 noun 兜底，并继续向下走（显著节点的显著子节点
    /// 也是根）；容器不出根。结果按存储成员序前序排列。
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
        assert_eq!(
            core_significant_bit("FOOB"),
            None,
            "test premise: FOOB is off the bit table"
        );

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

        // 没有交付单元时同一棵树退到显著 noun：EQUI 仍是根（core 判显著），
        // 但它名下的 FOOB 现在也出根，因为不再有「交付单元之内」这层压制。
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

    /// issue #56：持久侧 `pe` 行（refno / noun / owner）重建的根集，与上面同一棵
    /// members 树的文件侧枚举逐根相同——`owner` 反查装成员、属主缺失 / 指向表外 /
    /// 自指的元素自己当树顶。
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
            // 属主不在本库元素表里（跨库属主）：自己就是顶，从它起枚举。
            (r(40), "BRAN".into(), Some(r(999))),
            // 自指属主：按无属主处理，不当环、不丢根。
            (r(41), "BRAN".into(), Some(r(41))),
            // 无 noun 的行：归一化后空串，「未知即显著」兜底把它抬成根——与文件侧
            // 同一个保守判据（多当一次根是多做，不是漏画）。
            (r(50), "".into(), Some(r(3))),
        ];
        assert_eq!(
            core_significant_bit("FOOB"),
            None,
            "test premise: FOOB is off the bit table"
        );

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
        // 空表 = 空根集（本库还没有任何元素），不是错。
        assert!(
            durable_roots_from_pe_rows(&[], &resolve_delivery_unit_types(&[]))
                .unwrap()
                .is_empty()
        );
    }

    /// 起点本身也参与判定：从一个 BRAN 起枚举，答案就是它自己。
    #[test]
    fn enumeration_includes_the_requested_root_itself() {
        let graph = tree(&[(5, "BRAN", "/B1", &[6]), (6, "FOOB", "", &[])]);
        let roots = enumerate_generation_roots_in_subtree(
            r(5),
            &resolve_delivery_unit_types(&[]),
            lookup_in(&graph),
        )
        .unwrap();
        assert_eq!(
            keys(&roots),
            vec![(r(5), "BRAN".into(), GenerationRootKind::DeliveryUnit)]
        );
    }

    /// `WORLD` 是 `COARSE_HIERARCHY_NOUNS` 里的别名，不在 core 位表里——按「未知即显著」
    /// 它会被判成根。容器守卫必须压住它：位表缺项或整表加载失败时，SITE/ZONE/WORL
    /// 也不能变成生成根。
    #[test]
    fn enumeration_never_returns_hierarchy_containers() {
        assert_eq!(
            core_significant_bit("WORLD"),
            None,
            "test premise: WORLD is off the bit table"
        );
        assert!(
            noun_is_significant("WORLD"),
            "test premise: unknown nouns read as significant"
        );
        let graph = tree(&[
            (1, "WORLD", "", &[2]),
            (2, "SITE", "", &[3]),
            (3, "ZONE", "", &[8]),
            (8, "EQUI", "/E1", &[]),
        ]);
        let roots = enumerate_generation_roots_in_subtree(
            r(1),
            &resolve_delivery_unit_types(&[]),
            lookup_in(&graph),
        )
        .unwrap();
        assert_eq!(
            keys(&roots),
            vec![(r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit)]
        );
    }

    /// 成员表里的重复项与 owner 成环都只算一次，且**不再查第二遍**——每个元素恰好一次
    /// lookup，这是文件枚举在几十万元素的库上能跑的前提。
    #[test]
    fn enumeration_visits_each_element_once_despite_duplicates_and_cycles() {
        let graph = tree(&[
            (3, "ZONE", "", &[8, 8, 30]),
            (8, "EQUI", "/E1", &[]),
            (30, "FOOB", "/LOOPY", &[3, 30]),
        ]);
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
            vec![
                (r(8), "EQUI".into(), GenerationRootKind::DeliveryUnit),
                (r(30), "FOOB".into(), GenerationRootKind::Normal),
            ]
        );
        assert_eq!(calls, vec![r(3), r(8), r(30)]);
    }

    /// 读不到一个元素不是「它不是根」，是这一次枚举整体失败——静默漏根就是漏画。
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
        assert!(
            format!("{error:#}").contains("page read failed"),
            "{error:#}"
        );
    }

    /// direct 模式 `/model/ensure` 的选根与增量的文件枚举必须是**同一段遍历**：
    /// `direct_tree.rs` 只准做 `DirectStore` 的取数适配，不准再养一份自己的 DFS。
    #[test]
    fn direct_tree_root_enumeration_is_the_shared_traversal() {
        let source = include_str!("direct_tree.rs");
        let body = source
            .split_once("pub fn generation_roots_in_subtree(")
            .expect("direct tree keeps its generation-root entry")
            .1
            .split_once("pub fn ancestors(")
            .expect("ancestors follows generation roots")
            .0;
        assert!(
            body.contains("generation_roots_in_subtree_on("),
            "the service method must delegate to the store-level adapter: {body}"
        );
        assert!(
            body.contains("resolve_element_generation_root("),
            "a direct leaf must resolve its generation root through the file-side owner chain: {body}"
        );
        let adapter = source
            .split_once("pub fn generation_roots_in_subtree_on(")
            .expect("store-level adapter exists")
            .1;
        assert!(
            adapter.contains("enumerate_generation_roots_in_subtree("),
            "the adapter must call the shared traversal: {adapter}"
        );
        assert!(
            !body.contains("inside_delivery") && !adapter.contains("inside_delivery"),
            "no second DFS allowed in direct_tree.rs"
        );
    }

    /// P2-1 对拍：同一 DESI 文件、同一会话，e3d-io `DbSet` 枚举出的生成根集必须与
    /// direct 模式 `/model/ensure` 走的 `DirectStore` 枚举逐条相同（refno / noun / name /
    /// kind 与前序）。两边共用同一段遍历，所以这里对的是两个取数适配——`element_type` /
    /// `stored_name` / `member_refnos` 对上 direct attmap 的 `TYPE` / `NAME` / `members`。
    ///
    /// 只跑单库：`AIOS_PROJAMS_GEOMETRY_FILE`（默认 ams8000_0001）+ `AIOS_E3D_TEMPLATE_DIR`。
    #[test]
    #[ignore = "manual live: needs a real E3D DESI file and the E3D template directory"]
    fn live_dbset_enumeration_matches_direct_store_enumeration() {
        use std::path::PathBuf;
        use std::sync::Arc;

        use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
        use e3d_io::engine::ReadOnlyEngine;

        use crate::data_interface::cata_closure::InMemoryCataLocator;
        use crate::data_interface::direct_store::{DbPin, DirectSchema, DirectStore};
        use crate::data_interface::direct_tree::generation_roots_in_subtree_on;
        use crate::fast_model::e3d_model_service::scan_index;

        let file = PathBuf::from(std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(
            |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into(),
        ));
        let schema = Arc::new(DirectSchema::open_from_env().expect("E3D template directory"));
        let mut engine = ReadOnlyEngine::open(&file).expect("open DESI file");
        let sesno = engine.session().sesno;
        let dbnum = engine.descriptor().db_mark;
        let unit_types = resolve_delivery_unit_types(&[]);

        // direct 侧：单库 store，ref0 归属从同一文件的索引建，钉同一会话。
        let affiliations: HashMap<u32, u32> = engine
            .indexed_refnos()
            .expect("indexed refnos")
            .into_iter()
            .map(|(refno, _, _)| (refno.word0, dbnum))
            .collect();
        let locator = Arc::new(InMemoryCataLocator::from_parts(
            affiliations,
            HashMap::from([(
                dbnum,
                ("DESI".to_string(), "live".to_string(), file.clone()),
            )]),
        ));
        let store = DirectStore::new(schema.clone(), locator);
        store.pin(DbPin {
            dbnum: dbnum as i32,
            db_type: "DESI".into(),
            file: file.clone(),
            sesno: Some(sesno),
        });
        let mut worlds = store
            .indexes(dbnum as i32)
            .expect("direct indexes")
            .refnos_of_noun("WORL", Some(true));
        worlds.sort();
        let mut direct = Vec::new();
        for world in worlds {
            direct.extend(
                generation_roots_in_subtree_on(&store, world, &unit_types)
                    .expect("direct store enumeration"),
            );
        }

        // e3d 侧：`DbSet` 钉同一会话，WORL 根取自 `scan_index`（生产 `generation_roots_of` 同源）。
        let set = Arc::new(
            DbSet::with_attlib_file(schema.template_dir().join("attlib.dat")).expect("attlib"),
        );
        set.add_db(DbFilePin {
            file: file.clone(),
            template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .expect("pin DESI in DbSet");
        let index = scan_index(&file, Some(sesno)).expect("scan index");
        let mut top = index.roots.clone();
        top.sort_by_key(|refno| (refno.word0, refno.word1));
        let e3d = enumerate_generation_roots(&set, &top, &unit_types).expect("DbSet enumeration");

        assert!(
            !direct.is_empty(),
            "direct side found no generation roots in {}",
            file.display()
        );
        let describe = |roots: &[GenerationRoot]| {
            roots
                .iter()
                .map(|root| {
                    format!(
                        "{} {} {:?} {}",
                        root.root.to_pdms_str(),
                        root.noun,
                        root.kind,
                        root.name
                    )
                })
                .collect::<Vec<_>>()
        };
        let (direct_rows, e3d_rows) = (describe(&direct), describe(&e3d));
        let only_direct: Vec<_> = direct_rows
            .iter()
            .filter(|row| !e3d_rows.contains(row))
            .collect();
        let only_e3d: Vec<_> = e3d_rows
            .iter()
            .filter(|row| !direct_rows.contains(row))
            .collect();
        assert!(
            only_direct.is_empty() && only_e3d.is_empty(),
            "root sets differ at sesno {sesno}: only_direct={only_direct:#?} only_e3d={only_e3d:#?}"
        );
        assert_eq!(
            direct_rows, e3d_rows,
            "pre-order differs although the sets agree"
        );
        println!(
            "parity ok: {} generation roots from {} WORL root(s) at sesno {sesno}",
            e3d.len(),
            top.len()
        );
    }

    /// 探针（GitHub #44）：**`TMPL`（设计侧的目录模板实例壳）底下的元素上卷到哪个生成根？**
    ///
    /// core 的口径：`UPGRPH` 对 `topNoun == TMPL` 的元素整件 `REPELE`；`nounlib/LPRMTV` 把「属主是 `TMPL`」
    /// 的元素一律当图元。位表快照（`core-noun-granularity-e3d31.json`）里 `TMPL` `significant=true`、
    /// `toplevel=true`，所以文件侧枚举（[`enumerate_generation_roots_in_subtree`]）在交付单元之外把它
    /// 收成根、继续向下；它的成员（`BOX` / `NBOX` / `NCYL` / `PANE` …）位表里都不显著 → 不成根 → 归 `TMPL`。
    /// 本探针在真库上核这三件事：
    /// 1. 交付单元之外的每个 `TMPL` 都在根集里；交付单元之内的 `TMPL` 归那个交付单元（core 整件 `TMPL`，我们整台
    ///    EQUI，多算不漏算）；
    /// 2. `TMPL` 的成员没有一个自己成根（除非它自己显著——打印出来看）；
    /// 3. 变更元素的解析口径 [`resolve_element_generation_root`] 对每个 `TMPL` 成员给出的根，与枚举口径
    ///    「沿 owner 链向上第一个根」一致——两套口径在 `TMPL` 上不许各说一套。
    ///
    /// 顺带打印 `TMPL` 的属主链形状与成员 noun 直方图（看有没有 `TMPWL` 这类位表外的容器）。
    /// 只读文件：`AIOS_APS_PROJECT_DIR`（默认 AvevaPlantSample `aps000`）、`AIOS_AMS_PROJECT_DIR`
    /// （默认 AvevaMarineSample `ams000`）+ `AIOS_E3D_TEMPLATE_DIR`。
    #[test]
    #[ignore = "manual live: needs project directories of DESI files and the E3D template directory"]
    fn live_probe_tmpl_members_roll_up_to_the_tmpl_root() {
        use std::collections::BTreeMap;
        use std::path::PathBuf;
        use std::sync::Arc;

        use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};

        use crate::data_interface::db_file_header::DbFileHeader;
        use crate::data_interface::direct_store::DirectSchema;
        use crate::fast_model::e3d_model_service::scan_index;

        let dirs = [
            std::env::var("AIOS_APS_PROJECT_DIR")
                .unwrap_or_else(|_| r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000".into()),
            std::env::var("AIOS_AMS_PROJECT_DIR")
                .unwrap_or_else(|_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000".into()),
        ];
        let schema = DirectSchema::open_from_env().expect("E3D template directory");
        let unit_types = resolve_delivery_unit_types(&[]);

        let mut tmpl_total = 0usize;
        let mut tmpl_outside_delivery = 0usize;
        let mut tmpl_inside_delivery = 0usize;
        let mut tmpl_root_ok = 0usize;
        let mut members_total = 0usize;
        let mut members_that_are_roots: Vec<String> = Vec::new();
        let mut resolver_disagreements: Vec<String> = Vec::new();
        let mut owner_shapes: BTreeMap<String, usize> = BTreeMap::new();
        let mut member_nouns: BTreeMap<String, usize> = BTreeMap::new();
        let mut libs_with_tmpl: Vec<u32> = Vec::new();

        for dir in dirs.iter().map(PathBuf::from) {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                println!("[probe #44] 跳过不存在的目录 {}", dir.display());
                continue;
            };
            let mut desi: Vec<(u32, PathBuf, u32)> = entries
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
            println!("[probe #44] {}：{} 个 DESI 库", dir.display(), desi.len());

            for (dbnum, file, sesno) in desi {
                let set = Arc::new(
                    DbSet::with_attlib_file(schema.template_dir().join("attlib.dat"))
                        .expect("attlib"),
                );
                set.add_db(DbFilePin {
                    file: file.clone(),
                    template: template_file_for(schema.template_dir(), "DESI")
                        .expect("DESI template"),
                    db_type: Some("DESI".into()),
                    sesno: Some(sesno),
                })
                .expect("pin DESI");
                let index = scan_index(&file, Some(sesno)).expect("scan index");
                let roots: HashMap<RefnoEnum, GenerationRootKind> =
                    enumerate_generation_roots(&set, &index.roots, &unit_types)
                        .expect("enumerate roots")
                        .into_iter()
                        .map(|root| (root.root, root.kind))
                        .collect();

                // 变更元素解析口径的取数适配：owner / noun / name 全从 DbSet 读。
                let lookup = |refno: RefnoEnum| -> Option<GenerationNode> {
                    let element = set.element(refno_to_e3d(refno));
                    if !element.exists().ok()? {
                        return None;
                    }
                    let owner = element
                        .owner()
                        .ok()?
                        .map(|owner| refno_from_e3d(owner.refno()))
                        .filter(|owner| *owner != refno);
                    Some(GenerationNode {
                        owner,
                        noun: element.element_type().ok()?,
                        name: element.stored_name().ok()?.unwrap_or_default(),
                    })
                };
                // 枚举口径下一个元素归哪个根：沿 owner 链向上（含自身）第一个落在根集里的。
                let nearest_root = |refno: RefnoEnum| -> Option<RefnoEnum> {
                    let mut current = refno;
                    for _ in 0..MAX_ANCESTOR_DEPTH {
                        if roots.contains_key(&current) {
                            return Some(current);
                        }
                        let key = {
                            let e = refno_to_e3d(current);
                            (e.word0, e.word1)
                        };
                        let owner = index.owners.get(&key)?;
                        if !owner.is_valid() {
                            return None;
                        }
                        let next = refno_from_e3d(*owner);
                        if next == current {
                            return None;
                        }
                        current = next;
                    }
                    None
                };

                let mut lib_has_tmpl = false;
                for (&(word0, word1), _) in index.owners.iter() {
                    let refno = refno_from_e3d(RefNo::new(word0, word1));
                    let element = set.element(RefNo::new(word0, word1));
                    let Ok(noun) = element.element_type() else {
                        continue;
                    };
                    if noun != "TMPL" {
                        continue;
                    }
                    lib_has_tmpl = true;
                    tmpl_total += 1;

                    // 属主链形状：TMPL ← 属主 noun ← … 直到 WORL / 链顶。
                    let mut shape = vec!["TMPL".to_string()];
                    let mut inside_delivery = false;
                    let mut cursor = element.owner().ok().flatten();
                    let mut hops = 0;
                    while let Some(owner) = cursor {
                        let owner_noun = owner.element_type().unwrap_or_else(|_| "?".into());
                        if is_delivery_unit_noun(&owner_noun, &unit_types) {
                            inside_delivery = true;
                        }
                        shape.push(owner_noun);
                        hops += 1;
                        if hops > MAX_ANCESTOR_DEPTH {
                            break;
                        }
                        cursor = owner.owner().ok().flatten();
                    }
                    *owner_shapes.entry(shape.join(" ← ")).or_default() += 1;

                    if inside_delivery {
                        tmpl_inside_delivery += 1;
                    } else {
                        tmpl_outside_delivery += 1;
                        if roots.contains_key(&refno) {
                            tmpl_root_ok += 1;
                        } else {
                            println!(
                                "[probe #44] ✗ dbnum {dbnum} TMPL {} 在交付单元之外却不是根（链 {}）",
                                refno.to_pdms_str(),
                                shape.join(" ← ")
                            );
                        }
                    }

                    // 成员：noun 直方图、是否自己成根、两套口径是否一致。
                    for member in element.member_refnos().unwrap_or_default() {
                        members_total += 1;
                        let member_refno = refno_from_e3d(member);
                        let member_noun = set
                            .element(member)
                            .element_type()
                            .unwrap_or_else(|_| "?".into());
                        *member_nouns.entry(member_noun.clone()).or_default() += 1;
                        if roots.contains_key(&member_refno) {
                            members_that_are_roots.push(format!(
                                "{} {member_noun} (significant={:?})",
                                member_refno.to_pdms_str(),
                                core_significant_bit(&member_noun)
                            ));
                        }
                        let resolved =
                            resolve_element_generation_root(member_refno, &unit_types, &lookup)
                                .map(|root| root.root);
                        let enumerated = nearest_root(member_refno);
                        if resolved != enumerated {
                            resolver_disagreements.push(format!(
                                "{} {member_noun}: resolve={:?} enumerate={:?}",
                                member_refno.to_pdms_str(),
                                resolved.map(|r| r.to_pdms_str()),
                                enumerated.map(|r| r.to_pdms_str())
                            ));
                        }
                    }
                }
                if lib_has_tmpl {
                    libs_with_tmpl.push(dbnum);
                }
            }
        }

        println!(
            "[probe #44] TMPL {tmpl_total} 个（交付单元之外 {tmpl_outside_delivery}，其中是根 {tmpl_root_ok}；\
             交付单元之内 {tmpl_inside_delivery}），出现在 {} 个库 {libs_with_tmpl:?}",
            libs_with_tmpl.len()
        );
        println!("[probe #44] 属主链形状：{owner_shapes:#?}");
        println!(
            "[probe #44] 成员 {members_total} 个，noun 直方图：{member_nouns:?}；成员自己成根的 {} 个：{:?}",
            members_that_are_roots.len(),
            members_that_are_roots.iter().take(10).collect::<Vec<_>>()
        );
        println!(
            "[probe #44] 两套口径不一致的成员 {} 个：{:?}",
            resolver_disagreements.len(),
            resolver_disagreements.iter().take(10).collect::<Vec<_>>()
        );
        if tmpl_total == 0 {
            println!("[probe #44] 语料里没有 TMPL——结论只能从位表与代码形状说");
            return;
        }
        assert_eq!(
            tmpl_root_ok, tmpl_outside_delivery,
            "交付单元之外的 TMPL 必须每个都是根（位表 significant=true）"
        );
        assert!(
            resolver_disagreements.is_empty(),
            "变更元素解析口径与枚举口径在 TMPL 成员上各说一套：{resolver_disagreements:?}"
        );
        for row in &members_that_are_roots {
            assert!(
                row.contains("significant=Some(true)"),
                "不显著的 TMPL 成员不该自己成根：{row}"
            );
        }
    }

    async fn mem_db() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem:// 需要 kv-mem feature");
        db.use_ns("generation_root")
            .use_db("preload")
            .await
            .unwrap();
        db
    }

    /// 与解析入库同一份行形状（`SPdmsElement::gen_sur_json`）。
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

    /// 整块预读只是预热（2026-12-01 方案 A2）：读进缓存的节点必须与逐个读的一模一样，解出来的根也一样。
    /// 库里没有的元素、id 与行上 `refno` 对不上的行都不进缓存，留给逐个读去认。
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
        // 行在，但行上的 `refno` 指着别的元素：不许按那个 `refno` 进缓存。
        let crooked = r(9000);
        sql += &pe_row(crooked, zone, "EQUI", "/CROOKED");
        sql += &format!(
            "UPDATE {} SET refno = {};\n",
            crooked.to_pe_key(),
            r(1000).refno().to_table_key("EQUI")
        );
        // 库里没有的元素。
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
        assert!(
            !warm.contains_key(&crooked) && !warm.contains_key(&missing),
            "对不上的行与缺行都留给逐个读"
        );
        assert_eq!(warm.len(), refnos.len() - 2, "其余的元素都预读到了");
        for (refno, node) in &warm {
            assert!(node.is_some(), "预读不记缺行: {refno}");
            assert_eq!(one_by_one.get(refno), Some(node), "{refno}");
        }

        let unit_types = owned(DEFAULT_DELIVERY_UNIT_TYPES);
        let resolved = resolve_generation_roots_with_targets_on(&db, &refnos, &unit_types)
            .await
            .unwrap();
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
        // 没有 tree_idx 时走 pe 链
        let baseline = resolve_generation_roots_with_targets_on(&db, &refnos, &unit_types)
            .await
            .unwrap();

        // 灌入水位并按 pe 对账生成 tree_idx
        db.query(
            "UPSERT dbnum_watermark:7997 SET dbnum = 7997, db_type = 'DESI', applied_sesno = 5, sesno = 5;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        assert!(matches!(
            crate::data_interface::tree_idx::reconcile_dbnum_on(&db, 7997)
                .await
                .unwrap(),
            crate::data_interface::tree_idx::Reconciled::Done(_)
        ));
        assert!(crate::data_interface::tree_idx::ready_on(&db, 7997).await.unwrap());
        assert!(
            crate::data_interface::tree_idx::resolve_nodes_for_generation_roots_on(&db, &refnos)
                .await
                .unwrap()
                .is_some()
        );

        let indexed = resolve_generation_roots_with_targets_on(&db, &refnos, &unit_types)
            .await
            .unwrap();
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
        db.query(
            "UPSERT dbnum_watermark:7997 SET dbnum = 7997, db_type = 'DESI', applied_sesno = 5, sesno = 5;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        assert!(matches!(
            crate::data_interface::tree_idx::reconcile_dbnum_on(&db, 7997)
                .await
                .unwrap(),
            crate::data_interface::tree_idx::Reconciled::Done(_)
        ));

        let ctx = crate::data_interface::tree_idx::subtree_with_generation_context_on(&db, site.refno())
            .await
            .unwrap()
            .expect("site tree_idx context");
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

        let with_names = resolve_generation_roots_from_nodes(
            ReadVia::Connection(&db),
            &refnos,
            &ctx.nodes,
            &unit_types,
        )
        .await
        .unwrap();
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
