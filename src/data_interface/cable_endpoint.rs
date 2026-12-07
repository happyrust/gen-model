//! C8 —— direct 窗口规划器的电缆端点 / 路由反向级联（core `change/EVALAT` 规则 F / E 同形）。同库版 2026-09-07，
//! 跨库版 2026-10-01（GitHub #35，见下面「跨库版」一节）。
//! 窗口 S→T 里的变更元素若是 `EQUI` / `ELCONN`（规则 F：`GATREF(ELCXRF)`）或 `CWBRAN`（规则 E：
//! 是 core.dll 伪属性 `DB_PseudoELCXRF_DESI` = `BACKRE{ENDREF, STAREF}` → `DB_PseudoBACKRE` 逐库
//! `takeCables` 同一张表同两个属性。这里点查的正是 e3d-io 读出的那张表
//! - 开关 `model_cable_endpoint_cascade`（`DbOption.toml` / `AIOS_MODEL_CABLE_ENDPOINT_CASCADE`），
//! 2026-10-17（GitHub #35 Phase B + C）：`vendor/e3d-model` 的 `EXTGEO` 电缆路由与跨桥架圆角实体构建已对拍落地，
//! 且规则 E 补齐了桥架附着点（`HATTA` / `TATTA` / `RATTA` / `RNODE`）直接触发与桥架子路径输入（`RPATH` / `POINTR` /

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use aios_core::RefnoEnum;
use e3d_attlib::db1_hash;
use e3d_io::ReadOnlyEngine;
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;
use std::sync::Arc;
use e3d_model::increment::UpdatePlan;

use crate::data_interface::generation_root::{GenerationRoot, refno_from_e3d, refno_to_e3d};
use crate::data_interface::reverse_reference::SourceDb;
use crate::data_interface::structural_connection::{placement_moved_roots, roots_on_owner_chain};

/// 回执里逐库点名的跨库引用者上限，多出来的只报个数。
const FOREIGN_NAMED_LIMIT: usize = 12;

/// 要点查的两张反向表：core `ELCXRF` = `BACKRE{ENDREF, STAREF}`，`LALCAB::takeCables` 同两个。
pub const REFERENCE_ATTRIBUTES: [&str; 2] = ["STAREF", "ENDREF"];

/// 变更元素落在 core 的哪条规则里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    /// 规则 F：`EQUI` / `ELCONN` 变了 → `ELCXRF` = 引用它的电缆端点。
    Endpoint,
    /// 规则 E：`CWBRAN`、桥架附着点（`HATTA` / `TATTA` / `RATTA` / `RNODE` / `ROUTND`）或所属 `CWBRAN`
    /// 子路径（`RPATH` / `POINTR` / 桥架件）变了 → `CLIST` = 路过它的电缆（查路由节点被哪段 `EXTGEO` 引用）。
    Route,
}

/// noun → 规则。别的 noun 给 `None` = 不直接查（桥架子路径输入走 [`is_branch_route_input`] 上卷到所属 `CWBRAN`）。
pub fn rule_for(noun: &str) -> Option<Rule> {
    match noun.trim().to_ascii_uppercase().as_str() {
        "EQUI" | "ELCONN" => Some(Rule::Endpoint),
        "CWBRAN" | "HATTA" | "TATTA" | "RATTA" | "RNODE" | "ROUTND" => Some(Rule::Route),
        _ => None,
    }
}

/// 桥架分支路径输入 noun：自身不直接被 `EXTGEO.STAREF` / `ENDREF` 指向，但改动会改写所属
pub fn is_branch_route_input(noun: &str) -> bool {
    let upper = noun.trim().to_ascii_uppercase();
    matches!(upper.as_str(), "RPATH" | "POINTR") || e3d_model::is_cable_tray_element(&upper)
}

/// 账本里落在规则表里的一个变更元素——零 I/O 粗筛的产物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CascadeSource {
    pub refno: RefNo,
    pub noun: String,
    pub rule: Rule,
}

fn no_model_keys(plan: &UpdatePlan) -> BTreeSet<(u32, u32)> {
    plan.ledger
        .dispositions()
        .iter()
        .filter(|(_, d)| *d == e3d_model::ledger::Disposition::NoModel)
        .map(|(k, _)| *k)
        .collect()
}

/// 从账本挑出要查的变更元素（按 refno 去重，跳过 `NoModel`）。
pub fn sources_from_plan(plan: &UpdatePlan) -> Vec<CascadeSource> {
    let no_model = no_model_keys(plan);
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for entry in plan.ledger.entries() {
        // `NoModel` 是元数据门放行的候选（只动了 DCHC=0 且生成器不读的字段，像 aps250514 3→4
        let key = (entry.refno.word0, entry.refno.word1);
        if no_model.contains(&key) {
            continue;
        }
        let Some(rule) = rule_for(&entry.noun) else {
            continue;
        };
        if !seen.insert(key) {
            continue;
        }
        out.push(CascadeSource { refno: entry.refno, noun: entry.noun.clone(), rule, });
    }
    out
}

/// 从账本挑出要查的变更元素，并将落在 `CWBRAN` 子树内的路径输入（`RPATH` / `POINTR` / 桥架件）
/// 沿 T 端 `owners` 上卷到所属 `CWBRAN` 根（按规则 E 展开整棵分支子树查 `STAREF` / `ENDREF`）；
pub fn sources_from_plan_with_owners(
    plan: &UpdatePlan,
    owners: &BTreeMap<(u32, u32), RefNo>,
    roots_t: &[GenerationRoot],
) -> Vec<CascadeSource> {
    sources_from_plan_with_base_and_target_owners(plan, &BTreeMap::new(), owners, &[], roots_t)
}

fn cwbran_root_keys(roots: &[GenerationRoot]) -> BTreeSet<(u32, u32)> {
    roots
        .iter()
        .filter(|root| root.noun.trim().eq_ignore_ascii_case("CWBRAN"))
        .map(|root| {
            let refno = refno_to_e3d(root.root);
            (refno.word0, refno.word1)
        })
        .collect()
}

/// 双端版 [`sources_from_plan_with_owners`]：T 端之外同时参考 S 端 `base_owners` 与 `roots_s`，
/// 使已删除或改挂的 `RPATH` / `POINTR` / 桥架件也能上卷到所属 S 端 `CWBRAN`，继续查出存活的关联电缆。
pub fn sources_from_plan_with_base_and_target_owners(
    plan: &UpdatePlan,
    base_owners: &BTreeMap<(u32, u32), RefNo>,
    target_owners: &BTreeMap<(u32, u32), RefNo>,
    roots_s: &[GenerationRoot],
    roots_t: &[GenerationRoot],
) -> Vec<CascadeSource> {
    sources_from_plan_with_base_set(
        plan,
        None,
        base_owners,
        target_owners,
        roots_s,
        roots_t,
    )
}

/// 完整双端版：支持在 `ChangeKind::TypeChanged` 时从 `base` 读取 S 端旧类型，
/// 避免 `HATTA`/`POINTR`/`CWBRAN` 改型成普通元件后因新类型不在路由表内而漏掉对端电缆级联。
pub fn sources_from_plan_with_base_set(
    plan: &UpdatePlan,
    base: Option<&Arc<DbSet>>,
    base_owners: &BTreeMap<(u32, u32), RefNo>,
    target_owners: &BTreeMap<(u32, u32), RefNo>,
    roots_s: &[GenerationRoot],
    roots_t: &[GenerationRoot],
) -> Vec<CascadeSource> {
    let no_model = no_model_keys(plan);
    let cwbran_roots_t = cwbran_root_keys(roots_t);
    let cwbran_roots_s = cwbran_root_keys(roots_s);
    fn upsert_cascade_source(
        seen: &mut BTreeMap<(u32, u32), usize>,
        out: &mut Vec<CascadeSource>,
        refno: RefNo,
        noun: &str,
        rule: Rule,
    ) {
        let key = (refno.word0, refno.word1);
        if let Some(&idx) = seen.get(&key) {
            if out[idx].rule == Rule::Endpoint && rule == Rule::Route {
                out[idx].rule = Rule::Route;
                out[idx].noun = noun.to_string();
            }
            return;
        }
        seen.insert(key, out.len());
        out.push(CascadeSource {
            refno,
            noun: noun.to_string(),
            rule,
        });
    }

    let mut seen: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    let mut out = Vec::new();
    let mut push_route_inputs_for_noun = |refno: RefNo, noun: &str| {
        if let Some(rule) = rule_for(noun) {
            upsert_cascade_source(&mut seen, &mut out, refno, noun, rule);
            return;
        }
        if is_branch_route_input(noun) {
            let t_branches = if !cwbran_roots_t.is_empty() {
                roots_on_owner_chain(target_owners, &cwbran_roots_t, refno)
            } else {
                Vec::new()
            };
            let s_branches = if !cwbran_roots_s.is_empty() {
                roots_on_owner_chain(base_owners, &cwbran_roots_s, refno)
            } else {
                Vec::new()
            };
            for branch in t_branches.into_iter().chain(s_branches) {
                upsert_cascade_source(&mut seen, &mut out, branch, "CWBRAN", Rule::Route);
            }
        }
    };
    for entry in plan.ledger.entries() {
        let key = (entry.refno.word0, entry.refno.word1);
        if no_model.contains(&key) {
            continue;
        }
        push_route_inputs_for_noun(entry.refno, &entry.noun);
        if entry.kind == e3d_model::ledger::ChangeKind::TypeChanged {
            if let Some(base_set) = base {
                let el = base_set.element(entry.refno);
                if el.exists().ok() == Some(true) {
                    if let Ok(base_noun) = el.element_type() {
                        push_route_inputs_for_noun(entry.refno, &base_noun);
                    }
                }
            }
        }
    }
    if !target_owners.is_empty() {
        let moved_containers: Vec<RefNo> = placement_moved_roots(plan)
            .into_iter()
            .filter(|(_, noun)| {
                rule_for(noun) != Some(Rule::Route) && !is_branch_route_input(noun)
            })
            .map(|(refno, _)| refno)
            .collect();
        if !moved_containers.is_empty() {
            let children = children_index(target_owners);
            let root_nouns: BTreeMap<(u32, u32), &str> = roots_t
                .iter()
                .map(|root| {
                    let refno = refno_to_e3d(root.root);
                    ((refno.word0, refno.word1), root.noun.as_str())
                })
                .collect();
            let mut visited: BTreeSet<(u32, u32)> = moved_containers
                .iter()
                .map(|refno| (refno.word0, refno.word1))
                .collect();
            let mut frontier = moved_containers;
            for _ in 0..SUBTREE_DEPTH_LIMIT {
                let mut next = Vec::new();
                for parent in &frontier {
                    let Some(kids) = children.get(&(parent.word0, parent.word1)) else {
                        continue;
                    };
                    for &child in kids {
                        let child_key = (child.word0, child.word1);
                        if !visited.insert(child_key) {
                            continue;
                        }
                        if cwbran_roots_t.contains(&child_key) {
                            upsert_cascade_source(&mut seen, &mut out, child, "CWBRAN", Rule::Route);
                            continue;
                        }
                        if seen.get(&child_key).is_some_and(|&idx| out[idx].rule == Rule::Route) {
                            continue;
                        }
                        let desc_noun = root_nouns
                            .get(&child_key)
                            .copied()
                            .unwrap_or("DESCENDANT");
                        upsert_cascade_source(
                            &mut seen,
                            &mut out,
                            child,
                            desc_noun,
                            Rule::Endpoint,
                        );
                        next.push(child);
                    }
                }
                if next.is_empty() {
                    break;
                }
                frontier = next;
            }
        }
    }
    out
}

/// GitHub #333：设计引用级联（如 `POSREF`）命中的同库下游根中，若落到 `CWBRAN`（规则 E）
pub fn secondary_sources_from_roots(
    hit_roots: &BTreeSet<RefnoEnum>,
    owners: &BTreeMap<(u32, u32), RefNo>,
    roots_t: &[GenerationRoot],
) -> Vec<CascadeSource> {
    if hit_roots.is_empty() {
        return Vec::new();
    }
    let root_nouns: BTreeMap<(u32, u32), &str> = roots_t
        .iter()
        .map(|root| {
            let refno = refno_to_e3d(root.root);
            ((refno.word0, refno.word1), root.noun.as_str())
        })
        .collect();
    let cwbran_roots: BTreeSet<(u32, u32)> = roots_t
        .iter()
        .filter(|root| root.noun.trim().eq_ignore_ascii_case("CWBRAN"))
        .map(|root| {
            let refno = refno_to_e3d(root.root);
            (refno.word0, refno.word1)
        })
        .collect();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut endpoint_containers = Vec::new();
    for &hit in hit_roots {
        let refno = refno_to_e3d(hit);
        let key = (refno.word0, refno.word1);
        let Some(&noun) = root_nouns.get(&key) else {
            continue;
        };
        let Some(rule) = rule_for(noun) else {
            continue;
        };
        if seen.insert(key) {
            out.push(CascadeSource { refno, noun: noun.to_string(), rule, });
            if rule == Rule::Endpoint {
                endpoint_containers.push(refno);
            }
        }
    }
    // 对被 POSREF 命中的 EQUI 等端点容器沿 owners 展开子孙（覆盖其下 ELCONN），遇到嵌套 CWBRAN 改按 Rule::Route 收口。
    if !endpoint_containers.is_empty() && !owners.is_empty() {
        let children = children_index(owners);
        let mut visited: BTreeSet<(u32, u32)> = endpoint_containers
            .iter()
            .map(|refno| (refno.word0, refno.word1))
            .collect();
        let mut frontier = endpoint_containers;
        for _ in 0..SUBTREE_DEPTH_LIMIT {
            let mut next = Vec::new();
            for parent in &frontier {
                let Some(kids) = children.get(&(parent.word0, parent.word1)) else {
                    continue;
                };
                for &child in kids {
                    let child_key = (child.word0, child.word1);
                    if !visited.insert(child_key) {
                        continue;
                    }
                    if cwbran_roots.contains(&child_key) {
                        if seen.insert(child_key) {
                            out.push(CascadeSource { refno: child, noun: "CWBRAN".to_string(), rule: Rule::Route, });
                        }
                        continue;
                    }
                    if seen.insert(child_key) {
                        out.push(CascadeSource {
                            refno: child,
                            noun: root_nouns.get(&child_key).copied().unwrap_or("DESCENDANT").to_string(),
                            rule: Rule::Endpoint,
                        });
                    }
                    next.push(child);
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
    }
    out
}

/// 子树遍历的深度上限（`CWBRAN` 下最多两三层：`CTSTRA` → `RNODE` → `RATTA`；超过就是成环 / 坏数据）。
const SUBTREE_DEPTH_LIMIT: usize = 16;

/// 一个变更元素要在表里点查的键：规则 F 是它自己；规则 E 是 `CWBRAN` 自己加它**整棵子树**
pub fn query_points(source: &CascadeSource, children: impl Fn(RefNo) -> Vec<RefNo>) -> Vec<RefNo> {
    let mut out = vec![source.refno];
    if source.rule != Rule::Route {
        return out;
    }
    let mut seen: BTreeSet<(u32, u32)> = [(source.refno.word0, source.refno.word1)].into_iter().collect();
    let mut frontier = vec![source.refno];
    for _ in 0..SUBTREE_DEPTH_LIMIT {
        let mut next = Vec::new();
        for parent in &frontier {
            for child in children(*parent) {
                if seen.insert((child.word0, child.word1)) {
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

/// 一条反向边——表的产物；判定只看它的字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferrerEdge {
    pub source: RefNo,
    pub rule: Rule,
    /// 表里被查的键（规则 F = `source`；规则 E = `source` 或它子树里的元素）。
    pub target: RefNo,
    pub attribute: &'static str,
    /// `referrer.attribute == target` 的那个元素（`CABLE` 或它的 `EXTGEO` 段）。
    pub referrer: RefNo,
}

/// 点查的产物与账。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReferrerEdges {
    pub edges: Vec<ReferrerEdge>,
    pub sources: usize,
    /// (键, 属性) 点查次数。
    pub queries: usize,
    /// 表读挂的点查次数（表在、读不动；表不在算空，不算挂）。
    pub query_failures: usize,
    /// T 端会话里 `STAREF` / `ENDREF` 两张表各在不在。
    pub tables_present: BTreeSet<&'static str>,
}

/// T 端索引的直接成员表（子树遍历用），只在窗口里真有 `CWBRAN` 改动时才建（一次 O(索引)）。
fn children_index(owners: &BTreeMap<(u32, u32), RefNo>) -> BTreeMap<(u32, u32), Vec<RefNo>> {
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

/// 双端合并的子节点表（`target_owners ∪ base_owners`），使已删 `CWBRAN` 子树内的路由节点
/// 也能在规则 E 下展开点查（去重、确定序）。
fn merged_children_index(
    base_owners: &BTreeMap<(u32, u32), RefNo>,
    target_owners: &BTreeMap<(u32, u32), RefNo>,
) -> BTreeMap<(u32, u32), Vec<RefNo>> {
    if base_owners.is_empty() {
        return children_index(target_owners);
    }
    let mut out: BTreeMap<(u32, u32), BTreeSet<(u32, u32)>> = BTreeMap::new();
    for (&(word0, word1), owner) in target_owners.iter().chain(base_owners.iter()) {
        let key = (owner.word0, owner.word1);
        if !owner.is_valid() || key == (word0, word1) {
            continue;
        }
        out.entry(key).or_default().insert((word0, word1));
    }
    out.into_iter()
        .map(|(owner, children)| {
            (
                owner,
                children
                    .into_iter()
                    .map(|(w0, w1)| RefNo::new(w0, w1))
                    .collect(),
            )
        })
        .collect()
}

/// I/O：对每个变更元素的每个键，点查 T 端文件的 `STAREF` / `ENDREF` 反向表。
pub fn read_referrer_edges(
    sources: &[CascadeSource],
    engine: &mut ReadOnlyEngine,
    owners: &BTreeMap<(u32, u32), RefNo>,
) -> ReferrerEdges {
    read_referrer_edges_with_base_owners(sources, engine, &BTreeMap::new(), owners)
}

/// 双端 owner 版 [`read_referrer_edges`]：对规则 E 源按 `base_owners ∪ target_owners` 合并子树展开。
pub fn read_referrer_edges_with_base_owners(
    sources: &[CascadeSource],
    engine: &mut ReadOnlyEngine,
    base_owners: &BTreeMap<(u32, u32), RefNo>,
    target_owners: &BTreeMap<(u32, u32), RefNo>,
) -> ReferrerEdges {
    let mut out = ReferrerEdges { sources: sources.len(),..ReferrerEdges::default() };
    if sources.is_empty() {
        return out;
    }
    let table_hashes: BTreeSet<u32> = engine
        .tables()
        .iter()
        .map(|table| table.name_hash)
        .collect();
    for attribute in REFERENCE_ATTRIBUTES {
        if table_hashes.contains(&db1_hash(attribute)) {
            out.tables_present.insert(attribute);
        }
    }
    let children = if sources.iter().any(|source| source.rule == Rule::Route) {
        merged_children_index(base_owners, target_owners)
    } else {
        BTreeMap::new()
    };
    for source in sources {
        let points = query_points(source, |parent| {
            children
                .get(&(parent.word0, parent.word1))
                .cloned()
                .unwrap_or_default()
        });
        for target in points {
            for attribute in REFERENCE_ATTRIBUTES {
                if !out.tables_present.contains(&attribute) {
                    continue;
                }
                out.queries += 1;
                match engine.referrers_of(db1_hash(attribute), target) {
                    Ok(referrers) => {
                        for referrer in referrers {
                            if !referrer.is_valid() {
                                continue;
                            }
                            out.edges.push(ReferrerEdge {
                                source: source.refno,
                                rule: source.rule,
                                target,
                                attribute,
                                referrer,
                            });
                        }
                    }
                    Err(_) => out.query_failures += 1,
                }
            }
        }
    }
    out
}

/// 跨库版点查的账（[`CableEndpointCascade::foreign`]）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForeignReferrers {
    /// 真点查过的成员库数（开得了、两张表至少有一张）。
    pub members_queried: usize,
    /// (键, 属性) 点查次数，各成员相加。
    pub queries: usize,
    /// 表在、读挂了的点查次数。
    pub query_failures: usize,
    /// 打不开的成员库 → 原因。**不是**「这个库没有引用者」，是未知；回执点名。
    pub unreadable_members: BTreeMap<u32, String>,
    /// 引用者所在库 → 引用者（`CABLE` 或它的 `EXTGEO` 段），去重。
    pub referrers: BTreeMap<u32, BTreeSet<(u32, u32)>>,
}

impl ForeignReferrers {
    /// 跨库引用者总数。
    pub fn referrer_count(&self) -> usize { self.referrers.values().map(BTreeSet::len).sum() }
}

/// I/O（跨库版，GitHub #35）：同一批变更元素的同一批键（规则 E 的子树取自**本库** T 端 owner 索引——路由节点在本库），
pub fn read_foreign_referrers(
    sources: &[CascadeSource],
    owners: &BTreeMap<(u32, u32), RefNo>,
    own_dbnum: u32,
    members: &[SourceDb],
) -> ForeignReferrers {
    read_foreign_referrers_with_base_owners(
        sources,
        &BTreeMap::new(),
        owners,
        own_dbnum,
        members,
    )
}

/// 双端 owner 版 [`read_foreign_referrers`]：规则 E 子树取 `base_owners ∪ target_owners`。
pub fn read_foreign_referrers_with_base_owners(
    sources: &[CascadeSource],
    base_owners: &BTreeMap<(u32, u32), RefNo>,
    target_owners: &BTreeMap<(u32, u32), RefNo>,
    own_dbnum: u32,
    members: &[SourceDb],
) -> ForeignReferrers {
    let mut out = ForeignReferrers::default();
    if sources.is_empty() {
        return out;
    }
    // 远端共享上一轮实测：逐成员开引擎 + 点查全串行是跨库级联的大头。按成员并行
    use rayon::prelude::*;
    let candidates: Vec<&SourceDb> = members
        .iter()
        .filter(|member| member.db_type.eq_ignore_ascii_case("DESI") && member.dbnum != own_dbnum)
        .collect();
    let results: Vec<ForeignReferrers> = candidates
        .into_par_iter()
        .map(|member| {
            let mut local = ForeignReferrers::default();
            let opened = match member.sesno {
                Some(sesno) => ReadOnlyEngine::open_at(&member.file, sesno),
                None => ReadOnlyEngine::open(&member.file),
            };
            let mut engine = match opened {
                Ok(engine) => engine,
                Err(error) => {
                    local.unreadable_members.insert(member.dbnum, format!("{error:#}"));
                    return local;
                }
            };
            let edges = read_referrer_edges_with_base_owners(
                sources,
                &mut engine,
                base_owners,
                target_owners,
            );
            if edges.tables_present.is_empty() {
                return local;
            }
            local.members_queried += 1;
            local.queries += edges.queries;
            local.query_failures += edges.query_failures;
            for edge in edges.edges {
                local
                    .referrers
                    .entry(edge.referrer.dbno()).or_default().insert((edge.referrer.word0, edge.referrer.word1));
            }
            local
        })
        .collect();
    for local in results {
        out.members_queried += local.members_queried;
        out.queries += local.queries;
        out.query_failures += local.query_failures;
        out.unreadable_members.extend(local.unreadable_members);
        for (dbnum, referrers) in local.referrers {
            out.referrers.entry(dbnum).or_default().extend(referrers);
        }
    }
    out
}

/// 一窗的电缆端点 / 路由级联：账 + 要并进 `touched` 的引用者根。挂在 `WindowRootSources` 上。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CableEndpointCascade {
    /// 开关态。`false` = 没开引擎、没查表，[`Self::expand_touched`] 不动 `touched`。
    pub enabled: bool,
    /// T 端引擎开不了（同一个文件 `scan_index` 刚开过，几乎不会发生；发生了就记账、不级联）。
    pub engine_unavailable: bool,
    pub sources: usize,
    pub endpoint_sources: usize,
    pub route_sources: usize,
    pub queries: usize,
    pub query_failures: usize,
    /// T 端会话里 `STAREF` / `ENDREF` 两张表在几张（0–2）。
    pub tables_present: usize,
    pub edges: usize,
    /// 引用者在 T 端 owner 链上找不到任何生成根（悬空表项 / 无根族）的边数。
    pub referrer_without_root: usize,
    /// 要并进 `touched` 的引用者根（都在 `roots_T` 里）。
    pub referrer_roots: BTreeSet<RefnoEnum>,
    /// 跨库版（GitHub #35）：MDB 其余设计成员表里的引用者。本窗不上卷，随计划交给跨库交接。
    pub foreign: ForeignReferrers,
}

impl CableEndpointCascade {
    /// 跨库版（GitHub #35）：在同库版的结果上补 MDB 其余设计成员的点查（[`read_foreign_referrers`]）。
    pub fn with_foreign_members(
        self,
        plan: &UpdatePlan,
        owners: &BTreeMap<(u32, u32), RefNo>,
        roots_t: &[GenerationRoot],
        own_dbnum: u32,
        members: &[SourceDb],
    ) -> Self {
        self.with_foreign_members_with_base(
            plan,
            &BTreeMap::new(),
            owners,
            &[],
            roots_t,
            own_dbnum,
            members,
        )
    }

    /// 双端 owner / root 版的跨库点查。
    #[allow(clippy::too_many_arguments)]
    pub fn with_foreign_members_with_base(
        self,
        plan: &UpdatePlan,
        base_owners: &BTreeMap<(u32, u32), RefNo>,
        target_owners: &BTreeMap<(u32, u32), RefNo>,
        roots_s: &[GenerationRoot],
        roots_t: &[GenerationRoot],
        own_dbnum: u32,
        members: &[SourceDb],
    ) -> Self {
        if !self.enabled || members.is_empty() {
            return self;
        }
        let sources = sources_from_plan_with_base_and_target_owners(
            plan,
            base_owners,
            target_owners,
            roots_s,
            roots_t,
        );
        self.with_foreign_members_for_sources_with_base(
            &sources,
            base_owners,
            target_owners,
            own_dbnum,
            members,
        )
    }

    /// 给定源列表的跨库版点查（供主通道与 #333 二次传播通道共用）。
    pub fn with_foreign_members_for_sources(
        self,
        sources: &[CascadeSource],
        owners: &BTreeMap<(u32, u32), RefNo>,
        own_dbnum: u32,
        members: &[SourceDb],
    ) -> Self {
        self.with_foreign_members_for_sources_with_base(
            sources,
            &BTreeMap::new(),
            owners,
            own_dbnum,
            members,
        )
    }

    /// 双端 owner 版的给定源跨库点查。
    pub fn with_foreign_members_for_sources_with_base(
        mut self,
        sources: &[CascadeSource],
        base_owners: &BTreeMap<(u32, u32), RefNo>,
        target_owners: &BTreeMap<(u32, u32), RefNo>,
        own_dbnum: u32,
        members: &[SourceDb],
    ) -> Self {
        if !self.enabled || members.is_empty() || sources.is_empty() {
            return self;
        }
        self.foreign = read_foreign_referrers_with_base_owners(
            sources,
            base_owners,
            target_owners,
            own_dbnum,
            members,
        );
        self
    }

    /// C8 失败退化原因：本库打不开 T 端引擎 / 本库点查读挂 / 跨库设计成员打不开或点查读挂。
    pub fn degraded_reason(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let mut reasons = Vec::new();
        if self.engine_unavailable {
            reasons.push("电缆级联打不开本库 T 端引擎（同库电缆引用者未知）".to_string());
        }
        if self.query_failures > 0 {
            reasons.push(format!("电缆级联同库 {} 次点查读挂", self.query_failures));
        }
        if !self.foreign.unreadable_members.is_empty() {
            reasons.push(format!(
                "电缆级联跨库 MDB 设计成员 {:?} 打不开（跨库电缆引用者未知）",
                self.foreign
                    .unreadable_members
                    .keys()
                    .collect::<Vec<_>>()
            ));
        }
        if self.foreign.query_failures > 0 {
            reasons.push(format!(
                "电缆级联跨库 {} 次点查读挂",
                self.foreign.query_failures
            ));
        }
        (!reasons.is_empty()).then(|| reasons.join("；"))
    }

    /// 合并二次传播（GitHub #333）的结果：计数相加、根集与跨库引用者取并集。
    pub fn absorb(&mut self, other: Self) {
        if !other.enabled {
            return;
        }
        self.enabled = true;
        self.engine_unavailable |= other.engine_unavailable;
        self.sources += other.sources;
        self.endpoint_sources += other.endpoint_sources;
        self.route_sources += other.route_sources;
        self.queries += other.queries;
        self.query_failures += other.query_failures;
        self.tables_present = self.tables_present.max(other.tables_present);
        self.edges += other.edges;
        self.referrer_without_root += other.referrer_without_root;
        self.referrer_roots.extend(other.referrer_roots);
        self.foreign.members_queried = self.foreign.members_queried.max(other.foreign.members_queried);
        self.foreign.queries += other.foreign.queries;
        self.foreign.query_failures += other.foreign.query_failures;
        self.foreign.unreadable_members.extend(other.foreign.unreadable_members);
        for (dbnum, referrers) in other.foreign.referrers {
            self.foreign.referrers.entry(dbnum).or_default().extend(referrers);
        }
    }

    /// 跨库引用者（跨库交接的输入，[`crate::data_interface::cross_db_handoff::elements_by_dbnum`]）。
    pub fn foreign_referrer_elements(&self) -> impl Iterator<Item = RefNo> + '_ {
        self.foreign
            .referrers
            .values()
            .flatten()
            .map(|&(word0, word1)| RefNo::new(word0, word1))
    }
    /// 开关关：零 I/O、零改动。
    pub fn off() -> Self { Self::default() }

    /// 纯函数：从点查出的边折出引用者根集。`root_chain(引用者)` 给它 owner 链上的根
    pub fn from_edges(
        sources: &[CascadeSource],
        edges: &ReferrerEdges,
        mut root_chain: impl FnMut(RefNo) -> Vec<RefNo>,
    ) -> Self {
        let mut out = Self {
            enabled: true,
            sources: edges.sources,
            endpoint_sources: sources
                .iter()
                .filter(|source| source.rule == Rule::Endpoint)
                .count(),
            route_sources: sources
                .iter()
                .filter(|source| source.rule == Rule::Route)
                .count(),
            queries: edges.queries,
            query_failures: edges.query_failures,
            tables_present: edges.tables_present.len(),
            edges: edges.edges.len(),
            ..Self::default()
        };
        for edge in &edges.edges {
            let roots = root_chain(edge.referrer);
            if roots.is_empty() {
                out.referrer_without_root += 1;
            }
            out.referrer_roots.extend(roots.into_iter().map(refno_from_e3d));
        }
        out
    }

    /// I/O 版（给定变更元素）：开 T 端引擎点查，再按 T 端 owner 索引与 `roots_T` 把引用者映射成根。
    pub fn from_sources(
        sources: &[CascadeSource],
        file: &Path,
        target_sesno: u32,
        owners: &BTreeMap<(u32, u32), RefNo>,
        roots_t: &[GenerationRoot],
    ) -> Self {
        Self::from_sources_with_base(
            sources,
            file,
            target_sesno,
            &BTreeMap::new(),
            owners,
            roots_t,
        )
    }

    /// 双端 owner 版 [`Self::from_sources`]：规则 E 子树按 `base_owners ∪ target_owners` 展开点查，
    /// 存活引用者仍按 `target_owners` 上卷至 `roots_t`。
    pub fn from_sources_with_base(
        sources: &[CascadeSource],
        file: &Path,
        target_sesno: u32,
        base_owners: &BTreeMap<(u32, u32), RefNo>,
        target_owners: &BTreeMap<(u32, u32), RefNo>,
        roots_t: &[GenerationRoot],
    ) -> Self {
        if sources.is_empty() {
            return Self { enabled: true,..Self::default() };
        }
        let mut engine = match ReadOnlyEngine::open_at(file, target_sesno) {
            Ok(engine) => engine,
            Err(_) => {
                return Self { enabled: true, engine_unavailable: true, sources: sources.len(),..Self::default() };
            }
        };
        let edges = read_referrer_edges_with_base_owners(
            sources,
            &mut engine,
            base_owners,
            target_owners,
        );
        let root_keys: BTreeSet<(u32, u32)> = roots_t
            .iter()
            .map(|root| {
                let refno = refno_to_e3d(root.root);
                (refno.word0, refno.word1)
            })
            .collect();
        Self::from_edges(sources, &edges, |referrer| {
            roots_on_owner_chain(target_owners, &root_keys, referrer)
        })
    }

    /// I/O 版（从账本粗筛 + `CWBRAN` 子路径输入上卷）。
    pub fn collect(
        plan: &UpdatePlan,
        file: &Path,
        target_sesno: u32,
        owners: &BTreeMap<(u32, u32), RefNo>,
        roots_t: &[GenerationRoot],
    ) -> Self {
        Self::collect_with_base(
            plan,
            file,
            target_sesno,
            &BTreeMap::new(),
            owners,
            &[],
            roots_t,
        )
    }

    /// 双端 owner / root 版 [`Self::collect`]。
    pub fn collect_with_base(
        plan: &UpdatePlan,
        file: &Path,
        target_sesno: u32,
        base_owners: &BTreeMap<(u32, u32), RefNo>,
        target_owners: &BTreeMap<(u32, u32), RefNo>,
        roots_s: &[GenerationRoot],
        roots_t: &[GenerationRoot],
    ) -> Self {
        let sources = sources_from_plan_with_base_and_target_owners(
            plan,
            base_owners,
            target_owners,
            roots_s,
            roots_t,
        );
        Self::from_sources_with_base(
            &sources,
            file,
            target_sesno,
            base_owners,
            target_owners,
            roots_t,
        )
    }

    /// 把引用者根并进 `touched`，回新增的个数。开关关 = 不动。
    pub fn expand_touched(&self, touched: &mut BTreeSet<RefnoEnum>) -> usize {
        if !self.enabled {
            return 0;
        }
        self.referrer_roots
            .iter()
            .filter(|root| touched.insert(**root))
            .count()
    }

    /// 回执里的一行观测。
    pub fn summary_line(&self, dbnum: u32) -> String {
        if !self.enabled {
            return format!(
                "dbnum={dbnum}: cable-endpoint cascade off — touched unchanged \
                 (model_cable_endpoint_cascade=false)"
            );
        }
        let mut line = format!(
            "dbnum={dbnum}: cable-endpoint cascade on (same-db) — sources={} (endpoint={} route={}) \
             tables_present={} queries={} query_failures={} engine_unavailable={} edges={} \
             referrer_without_root={} referrer_roots={}",
            self.sources,
            self.endpoint_sources,
            self.route_sources,
            self.tables_present,
            self.queries,
            self.query_failures,
            self.engine_unavailable,
            self.edges,
            self.referrer_without_root,
            self.referrer_roots.len()
        );
        let foreign = &self.foreign;
        if foreign.members_queried > 0
            || !foreign.unreadable_members.is_empty()
            || !foreign.referrers.is_empty()
        {
            let named: Vec<String> = foreign
                .referrers
                .iter()
                .flat_map(|(db, keys)| {
                    keys.iter().map(move |&(word0, word1)| {
                        format!("{} (dbnum {db})", RefNo::new(word0, word1))
                    })
                })
                .take(FOREIGN_NAMED_LIMIT).collect();
            let more = foreign.referrer_count().saturating_sub(FOREIGN_NAMED_LIMIT);
            line.push_str(&format!(
                "; cross-db (GitHub #35) — members_queried={} queries={} query_failures={} \
                 unreadable_members={:?} referrers={} handed off to their own dbnum's task: [{}]{}",
                foreign.members_queried,
                foreign.queries,
                foreign.query_failures,
                foreign.unreadable_members.keys().collect::<Vec<_>>(),
                foreign.referrer_count(),
                named.join(", "),
                if more > 0 {
                    format!(" (+{more} more)")
                } else {
                    String::new()
                }
            ));
        }
        if let Some(reason) = self.degraded_reason() {
            line.push_str(&format!("；判不了：{reason}（放弃凭证前移）"));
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

    const DB: u32 = 23584;

    fn r(id: u32) -> RefNo { RefNo::new(DB, id) }

    fn e(id: u32) -> RefnoEnum { RefnoEnum::from(RefU64::from_two_nums(DB, id)) }

    fn set(ids: &[u32]) -> BTreeSet<RefnoEnum> { ids.iter().map(|id| e(*id)).collect() }

    fn root(id: u32, noun: &str) -> GenerationRoot {
        GenerationRoot { root: e(id), noun: noun.into(), name: format!("/N{id}"), kind: GenerationRootKind::Normal, }
    }

    fn equi(id: u32) -> CascadeSource {
        CascadeSource { refno: r(id), noun: "EQUI".into(), rule: Rule::Endpoint, }
    }

    fn cwbran(id: u32) -> CascadeSource {
        CascadeSource { refno: r(id), noun: "CWBRAN".into(), rule: Rule::Route, }
    }

    fn endpoint_edges(referrers: &[u32]) -> ReferrerEdges {
        ReferrerEdges {
            edges: referrers
                .iter()
                .map(|id| ReferrerEdge {
                    source: r(1),
                    rule: Rule::Endpoint,
                    target: r(1),
                    attribute: "STAREF",
                    referrer: r(*id),
                })
                .collect(),
            sources: 1,
            queries: 2,
            query_failures: 0,
            tables_present: ["STAREF", "ENDREF"].into_iter().collect(),
        }
    }

    fn chain(referrer: RefNo) -> Vec<RefNo> {
        match referrer.word1 {
            1 | 31 => vec![r(1)],
            2 | 21 => vec![r(2)],
            _ => vec![],
        }
    }

    fn regen_with(cascade: &CableEndpointCascade) -> Vec<RefnoEnum> {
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
        let roots_t = vec![root(1, "EQUI"), root(2, "CABLE")];
        plan_window_roots(&roots_t, &[], &impact)
            .regen
            .iter()
            .map(|root| root.root)
            .collect()
    }

    #[test]
    fn a_referrer_in_the_table_pulls_the_cable_root_into_regen() {
        let cascade = CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[2]), chain);
        assert_eq!(cascade.edges, 1);
        assert_eq!(cascade.endpoint_sources, 1);
        assert_eq!(cascade.referrer_roots, set(&[2]));
        assert_eq!(regen_with(&cascade), vec![e(1), e(2)]);
    }

    #[test]
    fn no_referrer_adds_nothing() {
        let cascade = CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[]), chain);
        assert_eq!(cascade.queries, 2);
        assert!(cascade.referrer_roots.is_empty());
        assert_eq!(regen_with(&cascade), vec![e(1)]);
    }

    #[test]
    fn the_switch_off_leaves_touched_untouched() {
        let cascade = CableEndpointCascade::off();
        assert!(!cascade.enabled);
        let mut touched = set(&[1]);
        assert_eq!(cascade.expand_touched(&mut touched), 0);
        assert_eq!(touched, set(&[1]));
        assert_eq!(regen_with(&cascade), vec![e(1)]);
    }

    #[test]
    fn a_referrer_is_mapped_through_its_owner_chain() {
        let via_segment = CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[21]), chain);
        assert_eq!(via_segment.referrer_roots, set(&[2]));
        let same_root = CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[31]), chain);
        assert_eq!(same_root.referrer_roots, set(&[1]));
        assert_eq!(regen_with(&same_root), vec![e(1)]);
        let dangling = CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[41]), chain);
        assert_eq!(dangling.referrer_without_root, 1);
        assert!(dangling.referrer_roots.is_empty());
    }

    #[test]
    fn route_sources_query_their_whole_subtree() {
        let members = |parent: RefNo| -> Vec<RefNo> {
            match parent.word1 {
                100 => vec![r(101), r(102)],
                101 => vec![r(103)],
                103 => vec![r(100)], // 坏数据：指回顶
                _ => vec![],
            }
        };
        assert_eq!(query_points(&cwbran(100), members), vec![r(100), r(101), r(102), r(103)]);
        assert_eq!(query_points(&equi(100), members), vec![r(100)]);
        let owners: BTreeMap<(u32, u32), RefNo> = [
            ((DB, 100), r(100)),
            ((DB, 101), r(100)),
            ((DB, 102), r(100)),
            ((DB, 103), r(101)),
        ]
        .into_iter().collect();
        let children = children_index(&owners);
        assert_eq!(children.get(&(DB, 100)), Some(&vec![r(101), r(102)]));
        assert_eq!(children.get(&(DB, 101)), Some(&vec![r(103)]));
        assert!(!children.contains_key(&(DB, 103)));
    }

    /// 桥架子路径输入（RPATH / POINTR / 桥架件）由 `is_branch_route_input` 识别并沿 owner 链上卷到所属 CWBRAN。
    #[test]
    fn the_noun_table_is_exactly_the_two_core_rules() {
        assert_eq!(rule_for("EQUI"), Some(Rule::Endpoint));
        assert_eq!(rule_for("ELCONN"), Some(Rule::Endpoint));
        for route_noun in [" cwbran ", "HATTA", "TATTA", "RATTA", "RNODE", "ROUTND", " routnd "] {
            assert_eq!(rule_for(route_noun), Some(Rule::Route), "{route_noun}");
        }
        for noun in ["CABLE", "EXTGEO", "SUBE", "CWAY", "SCTN", "BRAN", ""] {
            assert_eq!(rule_for(noun), None, "{noun}");
        }
        assert!(is_branch_route_input("RPATH"));
        assert!(is_branch_route_input(" pointr "));
        assert!(is_branch_route_input("CTSTRA"));
        assert!(!is_branch_route_input("EXTGEO"));
        assert!(!is_branch_route_input("CABLE"));
        assert_eq!(REFERENCE_ATTRIBUTES, ["STAREF", "ENDREF"]);
    }

    /// 桥架子路径输入（`RPATH` / `POINTR`）落在 `CWBRAN` 子树内时，上卷到所属 `CWBRAN` 作为 `Rule::Route` 源；
    #[test]
    fn rpath_and_pointr_under_cwbran_fold_to_owning_cwbran_route_source() {
        use e3d_model::element_diff::ElementDiff;
        use e3d_model::increment::{IncrementReport, UpdatePlan};
        use e3d_model::ledger::{ChangeLedger, Disposition};
        let mod_diff = |refno: RefNo, noun: &str| ElementDiff {
            refno: refno.to_string(),
            noun: noun.into(),
            type_changed: None,
            owner_changed: None,
            members: None,
            attributes: vec!["POS".into()],
            opaque: false,
        };

        // 100 = CWBRAN 根 -> 101 = RPATH -> 102 = POINTR；103 = HATTA（同在 CWBRAN 下）
        // 200 = CABLE 根 -> 201 = RPATH -> 202 = POINTR
        let owners: BTreeMap<(u32, u32), RefNo> = [
            ((DB, 100), r(100)),
            ((DB, 101), r(100)),
            ((DB, 102), r(101)),
            ((DB, 103), r(100)),
            ((DB, 200), r(200)),
            ((DB, 201), r(200)),
            ((DB, 202), r(201)),
            ((DB, 300), r(300)),
            ((DB, 301), r(300)),
        ]
        .into_iter().collect();
        let roots_t = vec![root(100, "CWBRAN"), root(200, "CABLE"), root(300, "CWBRAN")];
        let mut ledger = ChangeLedger::default();
        // CWBRAN 100 下的 POINTR 102 改了位置（RolledUp）
        ledger.record(r(102), &mod_diff(r(102), "POINTR"));
        ledger.dispose(r(102), Disposition::RolledUp);
        // CABLE 200 下的 POINTR 202 改了位置（RolledUp）：不属于 CWBRAN，不应触发桥架级联
        ledger.record(r(202), &mod_diff(r(202), "POINTR"));
        ledger.dispose(r(202), Disposition::RolledUp);
        // CWBRAN 300 及其 RPATH 301 只改了 NoModel 元数据：不应触发级联
        ledger.record(r(300), &mod_diff(r(300), "CWBRAN"));
        ledger.dispose(r(300), Disposition::NoModel);
        ledger.record(r(301), &mod_diff(r(301), "RPATH"));
        ledger.dispose(r(301), Disposition::NoModel);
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
        let sources = sources_from_plan_with_owners(&plan, &owners, &roots_t);
        assert_eq!(sources, vec![cwbran(100)]);
        let children = children_index(&owners);
        let points = query_points(&sources[0], |p| {
            children
                .get(&(p.word0, p.word1))
                .cloned()
                .unwrap_or_default()
        });
        assert!(points.contains(&r(103)), "上卷到 CWBRAN 100 后，query_points 必须覆盖同分支下的附着点 HATTA 103: {points:?}");
    }

    #[test]
    fn moving_zone_or_equi_expands_descendant_elconn_and_cwbran_sources() {
        use e3d_model::element_diff::{ElementDiff, MemberDelta};
        use e3d_model::increment::{IncrementReport, UpdatePlan};
        use e3d_model::ledger::{ChangeLedger, Disposition};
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
        let owners: BTreeMap<(u32, u32), RefNo> = [
            ((DB, 10), r(10)),
            ((DB, 11), r(10)),
            ((DB, 12), r(11)),
            ((DB, 20), r(10)),
            ((DB, 21), r(20)),
            ((DB, 22), r(21)),
        ]
        .into_iter().collect();
        let roots_t = vec![root(11, "EQUI"), root(21, "CWBRAN")];
        let mut ledger = ChangeLedger::default();
        ledger.record(r(10), &attr_diff(r(10), "ZONE", &["POS"]));
        ledger.dispose(r(10), Disposition::RolledUp);
        let sources = sources_from_plan_with_owners(&make_plan(ledger), &owners, &roots_t);
        assert!(sources.contains(&equi(11)), "应覆盖子 EQUI 11: {sources:?}");
        assert!(
            sources
                .iter()
                .any(|s| s.refno == r(12) && s.rule == Rule::Endpoint),
            "应覆盖孙级 ELCONN 12: {sources:?}"
        );
        assert!(sources.contains(&cwbran(21)), "应覆盖子级 CWBRAN 21（Rule::Route）: {sources:?}");
        assert!(
            !sources.iter().any(|s| s.refno == r(22)),
            "CWBRAN 21 下的 HATTA 22 由 Rule::Route 的 query_points 覆盖，不该重复拆为 Endpoint: {sources:?}"
        );
        let mut ledger = ChangeLedger::default();
        ledger.record(r(11), &attr_diff(r(11), "EQUI", &["POS"]));
        ledger.dispose(r(11), Disposition::RolledUp);
        let sources = sources_from_plan_with_owners(&make_plan(ledger), &owners, &roots_t);
        assert!(sources.contains(&equi(11)));
        assert!(
            sources
                .iter()
                .any(|s| s.refno == r(12) && s.rule == Rule::Endpoint),
            "移动 EQUI 必须展开子级 ELCONN 12: {sources:?}"
        );
        let mut ledger = ChangeLedger::default();
        ledger.record(r(10), &attr_diff(r(10), "ZONE", &["NAME"]));
        ledger.dispose(r(10), Disposition::NoModel);
        assert!(sources_from_plan_with_owners(&make_plan(ledger), &owners, &roots_t).is_empty(), "NoModel 元数据改动不得展开子孙");
        let mut ledger = ChangeLedger::default();
        ledger.record(
            r(10),
            &ElementDiff {
                refno: r(10).to_string(),
                noun: "ZONE".into(),
                type_changed: None,
                owner_changed: None,
                members: Some(MemberDelta { added: vec![r(99).to_string()], removed: vec![], reordered: false, }),
                attributes: vec![],
                opaque: false,
            },
        );
        ledger.dispose(r(10), Disposition::RolledUp);
        assert!(
            sources_from_plan_with_owners(&make_plan(ledger), &owners, &roots_t).is_empty(),
            "仅增删 ZONE 成员不得把既有兄弟 EQUI/CWBRAN 拉进级联"
        );
    }

    #[test]
    fn the_summary_line_tells_the_switch_state_apart() {
        assert!(CableEndpointCascade::off().summary_line(7200).contains("cascade off"));
        let on = CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[2]), chain);
        let line = on.summary_line(7200);
        assert!(line.contains("cascade on") && line.contains("referrer_roots=1"), "{line}");
        assert!(!line.contains("cross-db"), "没查过别的库就不出跨库那一段: {line}");
    }

    fn word0_of(dbno: u32) -> u32 { (dbno & 0x1FFF) | ((dbno & 0x3E000) << 13) | (1 << 13) }

    #[test]
    fn the_cross_db_lookup_opens_only_the_other_design_members_and_names_the_unreadable_ones() {
        assert_eq!(r(1).dbno(), 7200, "测试库号");
        let member = |dbnum: u32, db_type: &str| SourceDb {
            dbnum,
            db_type: db_type.into(),
            file: std::path::PathBuf::from(format!(r"Z:\gm35\{dbnum}_0001")),
            sesno: None,
        };
        let members = [member(7200, "DESI"), member(250152, "DESI"), member(7351, "CATA"),];
        assert_eq!(
            read_foreign_referrers(&[], &BTreeMap::new(), 7200, &members),
            ForeignReferrers::default(),
            "没有要查的键，一个成员库都不开"
        );
        let foreign = read_foreign_referrers(&[equi(1)], &BTreeMap::new(), 7200, &members);
        assert_eq!(foreign.unreadable_members.keys().copied().collect::<Vec<_>>(), vec![250152], "只开别的设计成员：本库与 CATA 不开");
        assert_eq!(foreign.members_queried, 0);
        assert!(foreign.referrers.is_empty());
        assert_eq!(foreign.referrer_count(), 0);
    }

    #[test]
    fn cross_db_referrers_are_named_and_handed_off_instead_of_rolled_up() {
        let cable = RefNo::new(word0_of(250176), 55);
        let segment = RefNo::new(word0_of(250176), 61);
        assert_eq!(cable.dbno(), 250176);
        let mut cascade = CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[]), chain);
        cascade.foreign = ForeignReferrers {
            members_queried: 2,
            queries: 4,
            query_failures: 0,
            unreadable_members: BTreeMap::from([(250164, "locked".to_string())]),
            referrers: BTreeMap::from([(
                250176,
                BTreeSet::from([(cable.word0, cable.word1), (segment.word0, segment.word1)]),
            )]),
        };
        let mut touched = set(&[1]);
        assert_eq!(cascade.expand_touched(&mut touched), 0, "跨库引用者不并进本窗");
        assert_eq!(regen_with(&cascade), vec![e(1)]);
        let line = cascade.summary_line(7200);
        assert!(
            line.contains("cross-db (GitHub #35)")
                && line.contains("referrers=2")
                && line.contains("(dbnum 250176)")
                && line.contains("250164"),
            "{line}"
        );
        assert_eq!(
            crate::data_interface::cross_db_handoff::elements_by_dbnum(cascade.foreign_referrer_elements()),
            BTreeMap::from([(250176, vec![cable.to_string(), segment.to_string()])])
        );
    }

    #[test]
    fn secondary_sources_from_design_reference_roots_picks_cwbran_and_equi_elconn_only() {
        let mut owners = BTreeMap::new();
        owners.insert((r(301).word0, r(301).word1), r(300));
        owners.insert((r(401).word0, r(401).word1), r(400));
        let roots_t = vec![root(300, "CWBRAN"), root(400, "EQUI"), root(500, "STRU"),];
        let hits = set(&[300, 400, 500]);
        let sources = secondary_sources_from_roots(&hits, &owners, &roots_t);
        assert!(
            sources
                .iter()
                .any(|s| s.refno == r(300) && s.rule == Rule::Route),
            "POSREF 命中的 CWBRAN 必须作为 Rule::Route 二次源: {sources:?}"
        );
        assert!(
            sources
                .iter()
                .any(|s| s.refno == r(400) && s.rule == Rule::Endpoint),
            "POSREF 命中的 EQUI 必须作为 Rule::Endpoint 二次源: {sources:?}"
        );
        assert!(
            sources
                .iter()
                .any(|s| s.refno == r(401) && s.rule == Rule::Endpoint),
            "POSREF 命中的 EQUI 下的 ELCONN 子孙必须展开进入二次源: {sources:?}"
        );
        assert!(
            !sources.iter().any(|s| s.refno == r(500)),
            "无关根 STRU 不应进入电缆二次源: {sources:?}"
        );
    }

    #[test]
    fn absorb_merges_secondary_cable_cascade_roots_counts_and_foreign() {
        let mut primary =
            CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[10]), |refno| {
                vec![refno]
            });
        let mut secondary =
            CableEndpointCascade::from_edges(&[cwbran(2)], &endpoint_edges(&[20]), |refno| {
                vec![refno]
            });
        let foreign_cable = RefNo::new(word0_of(250176), 77);
        secondary.foreign = ForeignReferrers {
            members_queried: 1,
            queries: 3,
            query_failures: 0,
            unreadable_members: BTreeMap::new(),
            referrers: BTreeMap::from([(250176, BTreeSet::from([(foreign_cable.word0, foreign_cable.word1)]))]),
        };
        primary.absorb(secondary);
        assert_eq!(primary.sources, 2);
        assert_eq!(primary.endpoint_sources, 1);
        assert_eq!(primary.route_sources, 1);
        assert_eq!(primary.referrer_roots, set(&[10, 20]));
        assert_eq!(primary.foreign.referrer_count(), 1);
        assert_eq!(primary.foreign.queries, 3);
    }

    #[test]
    fn deleted_and_reparented_route_inputs_roll_up_via_base_and_target_owners() {
        use e3d_model::element_diff::ElementDiff;
        use e3d_model::increment::{IncrementReport, UpdatePlan};
        use e3d_model::ledger::{ChangeLedger, Disposition};

        let del_diff = |refno: RefNo, noun: &str| ElementDiff {
            refno: refno.to_string(),
            noun: noun.into(),
            type_changed: None,
            owner_changed: None,
            members: None,
            attributes: vec![],
            opaque: true,
        };
        let move_diff = |refno: RefNo, noun: &str| ElementDiff {
            refno: refno.to_string(),
            noun: noun.into(),
            type_changed: None,
            owner_changed: Some((Some(r(100).to_string()), Some(r(200).to_string()))),
            members: None,
            attributes: vec![],
            opaque: false,
        };

        // S side: CWBRAN 100 owns deleted RPATH 101 -> POINTR 102, plus reparented CTSTRA 103
        let base_owners: BTreeMap<(u32, u32), RefNo> = [
            ((DB, 100), r(100)),
            ((DB, 101), r(100)),
            ((DB, 102), r(101)),
            ((DB, 103), r(100)),
            ((DB, 200), r(200)),
        ]
        .into_iter()
        .collect();
        // T side: CWBRAN 100 & 101/102 removed; CTSTRA 103 moved under surviving CWBRAN 200
        let target_owners: BTreeMap<(u32, u32), RefNo> =
            [((DB, 200), r(200)), ((DB, 103), r(200))]
                .into_iter()
                .collect();
        let roots_s = vec![root(100, "CWBRAN"), root(200, "CWBRAN")];
        let roots_t = vec![root(200, "CWBRAN")];

        let mut ledger = ChangeLedger::default();
        ledger.record(r(102), &del_diff(r(102), "POINTR"));
        ledger.dispose(r(102), Disposition::RolledUp);
        ledger.record(r(103), &move_diff(r(103), "CTSTRA"));
        ledger.dispose(r(103), Disposition::RolledUp);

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

        // Single-side T-only lookup only finds T-side CWBRAN 200, missing S-side CWBRAN 100.
        let t_only = sources_from_plan_with_owners(&plan, &target_owners, &roots_t);
        assert_eq!(t_only.len(), 1);
        assert_eq!(t_only[0].refno, r(200));

        // Dual-side lookup catches BOTH deleted S-side CWBRAN 100 and surviving T-side CWBRAN 200.
        let dual = sources_from_plan_with_base_and_target_owners(
            &plan,
            &base_owners,
            &target_owners,
            &roots_s,
            &roots_t,
        );
        let found: Vec<(RefNo, Rule)> = dual.into_iter().map(|s| (s.refno, s.rule)).collect();
        assert_eq!(found, vec![(r(100), Rule::Route), (r(200), Rule::Route)]);
    }

    #[test]
    fn type_changed_hatta_and_pointr_recover_base_noun_route_sources() {
        use e3d_attlib::db1_hash;
        use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
        use e3d_io::record::template::TemplateProvider;
        use e3d_io::write::RecordDraft;
        use e3d_io::write::record::pack_offset;
        use e3d_model::element_diff::ElementDiff;
        use e3d_model::increment::{IncrementReport, UpdatePlan};
        use e3d_model::ledger::{ChangeLedger, Disposition};

        const SOURCE_DB: u32 = 8000;
        const PAGE_WORDS: usize = 1024;
        const PAGE_BYTES: usize = PAGE_WORDS * 4;
        let bref = |n: u32| RefNo::new(SOURCE_DB | (1 << 13), n);
        let put = |page: &mut [u8], offset: usize, value: u32| {
            page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        };
        let binaries = e3d_io::bundled_schema_root().join("e3d31/binaries");
        let mut provider =
            TemplateProvider::open(binaries.join("desvir.dat"), Some(db1_hash("DESI"))).expect("DESI template");
        let mut draft_of = |n: u32, noun: &str, owner: RefNo, members: &[u32]| {
            let template = provider.template_for(db1_hash(noun)).unwrap().unwrap();
            let mut d = RecordDraft::from_template(bref(n), owner, template).unwrap();
            for &m in members {
                d.push_member(bref(m));
            }
            d
        };
        let drafts = vec![
            draft_of(1, "WORL", RefNo::new(0, 0), &[100, 101]),
            draft_of(2, "DBMETA", RefNo::new(0, 0), &[3]),
            draft_of(3, "DBMDAT", bref(2), &[]),
            draft_of(4, "MNUM", RefNo::new(0, 0), &[]),
            draft_of(100, "CWBRAN", bref(1), &[102]),
            draft_of(101, "HATTA", bref(1), &[]),
            draft_of(102, "POINTR", bref(100), &[]),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        let base_file = dir.path().join("ams8000_0001_base");
        let count = drafts.len();
        let mut pages = vec![vec![0u8; PAGE_BYTES]; 3 + count];
        for (offset, value) in [
            (0x08, SOURCE_DB),
            (0x20, db1_hash("DESI")),
            (0x28, 1),
            (0x2c, 1),
            (0x30, 1),
            (0x34, PAGE_WORDS as u32),
            (0x38, bref(1).word0),
            (0x3c, bref(1).word1),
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
        for (i, value) in [5, 13_387_743, 0, 2, 2, 0, free as u32].into_iter().enumerate() {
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
        std::fs::write(&base_file, pages.concat()).expect("write base");
        let base_set = Arc::new(DbSet::with_attlib_file(binaries.join("attlib.dat")).expect("attlib"));
        base_set
            .add_db(DbFilePin {
                file: base_file,
                template: template_file_for(&binaries, "DESI").expect("DESI template"),
                db_type: Some("DESI".into()),
                sesno: Some(1),
            })
            .expect("pin DESI");

        let type_diff = |refno: RefNo, from_noun: &str, to_noun: &str| ElementDiff {
            refno: refno.to_string(),
            noun: to_noun.into(),
            type_changed: Some((from_noun.into(), to_noun.into())),
            owner_changed: None,
            members: None,
            attributes: vec![],
            opaque: true,
        };
        let mut ledger = ChangeLedger::default();
        ledger.record(bref(101), &type_diff(bref(101), "HATTA", "BOX"));
        ledger.dispose(bref(101), Disposition::RolledUp);
        ledger.record(bref(102), &type_diff(bref(102), "POINTR", "BOX"));
        ledger.dispose(bref(102), Disposition::RolledUp);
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
        let key_w0 = bref(100).word0;
        let base_owners = BTreeMap::from([
            ((key_w0, 100), bref(100)),
            ((key_w0, 102), bref(100)),
        ]);
        let target_owners = BTreeMap::from([((key_w0, 100), bref(100))]);
        let roots_s = vec![GenerationRoot {
            root: refno_from_e3d(bref(100)),
            noun: "CWBRAN".into(),
            kind: crate::data_interface::generation_root::GenerationRootKind::DeliveryUnit,
            name: String::new(),
        }];
        let sources = sources_from_plan_with_base_set(
            &plan,
            Some(&base_set),
            &base_owners,
            &target_owners,
            &roots_s,
            &roots_s,
        );
        let found: BTreeSet<(RefNo, Rule)> = sources.into_iter().map(|s| (s.refno, s.rule)).collect();
        assert!(found.contains(&(bref(101), Rule::Route)), "{found:?}");
        assert!(found.contains(&(bref(100), Rule::Route)), "{found:?}");
    }

    #[test]
    fn type_changed_cwbran_to_equi_keeps_both_endpoint_and_route_rules() {
        use e3d_attlib::db1_hash;
        use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
        use e3d_io::record::template::TemplateProvider;
        use e3d_io::write::RecordDraft;
        use e3d_io::write::record::pack_offset;
        use e3d_model::element_diff::ElementDiff;
        use e3d_model::increment::{IncrementReport, UpdatePlan};
        use e3d_model::ledger::{ChangeLedger, Disposition};

        const SOURCE_DB: u32 = 8000;
        const PAGE_WORDS: usize = 1024;
        const PAGE_BYTES: usize = PAGE_WORDS * 4;
        let bref = |n: u32| RefNo::new(SOURCE_DB | (1 << 13), n);
        let put = |page: &mut [u8], offset: usize, value: u32| {
            page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        };
        let binaries = e3d_io::bundled_schema_root().join("e3d31/binaries");
        let mut provider =
            TemplateProvider::open(binaries.join("desvir.dat"), Some(db1_hash("DESI"))).expect("DESI template");
        let mut draft_of = |n: u32, noun: &str, owner: RefNo, members: &[u32]| {
            let template = provider.template_for(db1_hash(noun)).unwrap().unwrap();
            let mut d = RecordDraft::from_template(bref(n), owner, template).unwrap();
            for &m in members {
                d.push_member(bref(m));
            }
            d
        };
        let drafts = vec![
            draft_of(1, "WORL", RefNo::new(0, 0), &[100]),
            draft_of(2, "DBMETA", RefNo::new(0, 0), &[3]),
            draft_of(3, "DBMDAT", bref(2), &[]),
            draft_of(4, "MNUM", RefNo::new(0, 0), &[]),
            draft_of(100, "CWBRAN", bref(1), &[]),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        let base_file = dir.path().join("ams8000_0001_cwbran_base");
        let count = drafts.len();
        let mut pages = vec![vec![0u8; PAGE_BYTES]; 3 + count];
        for (offset, value) in [
            (0x08, SOURCE_DB),
            (0x20, db1_hash("DESI")),
            (0x28, 1),
            (0x2c, 1),
            (0x30, 1),
            (0x34, PAGE_WORDS as u32),
            (0x38, bref(1).word0),
            (0x3c, bref(1).word1),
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
        for (i, value) in [5, 13_387_743, 0, 2, 2, 0, free as u32].into_iter().enumerate() {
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
        std::fs::write(&base_file, pages.concat()).expect("write base");
        let base_set = Arc::new(DbSet::with_attlib_file(binaries.join("attlib.dat")).expect("attlib"));
        base_set
            .add_db(DbFilePin {
                file: base_file,
                template: template_file_for(&binaries, "DESI").expect("DESI template"),
                db_type: Some("DESI".into()),
                sesno: Some(1),
            })
            .expect("pin DESI");

        let mut ledger = ChangeLedger::default();
        ledger.record(
            bref(100),
            &ElementDiff {
                refno: bref(100).to_string(),
                noun: "EQUI".into(),
                type_changed: Some(("CWBRAN".into(), "EQUI".into())),
                owner_changed: None,
                members: None,
                attributes: vec![],
                opaque: true,
            },
        );
        ledger.dispose(bref(100), Disposition::RolledUp);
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
        let sources = sources_from_plan_with_base_set(
            &plan,
            Some(&base_set),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &[],
            &[],
        );
        let found: Vec<(RefNo, Rule)> = sources.into_iter().map(|s| (s.refno, s.rule)).collect();
        assert_eq!(found, vec![(bref(100), Rule::Route)]);

        // 移动容器 BFS 遇到已有 Rule::Route 源的后代时，不得再塞入重复 Endpoint 源。
        let mut bfs_ledger = ChangeLedger::default();
        bfs_ledger.record(
            bref(101),
            &ElementDiff {
                refno: bref(101).to_string(),
                noun: "HATTA".into(),
                type_changed: None,
                owner_changed: None,
                members: None,
                attributes: vec!["POS".into()],
                opaque: false,
            },
        );
        bfs_ledger.dispose(bref(101), Disposition::RolledUp);
        bfs_ledger.record(
            bref(1),
            &ElementDiff {
                refno: bref(1).to_string(),
                noun: "WORL".into(),
                type_changed: None,
                owner_changed: None,
                members: None,
                attributes: vec!["POS".into()],
                opaque: false,
            },
        );
        bfs_ledger.dispose(bref(1), Disposition::RolledUp);
        let bfs_owners = BTreeMap::from([
            ((bref(1).word0, bref(1).word1), bref(1)),
            ((bref(101).word0, bref(101).word1), bref(1)),
        ]);
        let bfs_plan = UpdatePlan {
            regenerate: BTreeSet::new(),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            ledger: bfs_ledger,
            full_rebuild: None,
            foreign_targets: Vec::new(),
            touched_cable_anchors: Vec::new(),
            report: IncrementReport::default(),
        };
        let bfs_sources = sources_from_plan_with_base_set(
            &bfs_plan,
            Some(&base_set),
            &BTreeMap::new(),
            &bfs_owners,
            &[],
            &[],
        );
        let bfs_101: Vec<Rule> = bfs_sources
            .iter()
            .filter(|s| s.refno == bref(101))
            .map(|s| s.rule)
            .collect();
        assert_eq!(bfs_101, vec![Rule::Route], "{bfs_sources:?}");
    }

    #[test]
    fn merged_children_index_includes_deleted_cwbran_nodes_without_duplicates() {
        // S side: CWBRAN 100 -> shared 101, deleted RNODE 102, deleted ROUTND 103 (under 102)
        let base_owners: BTreeMap<(u32, u32), RefNo> = [
            ((DB, 100), r(100)),
            ((DB, 101), r(100)),
            ((DB, 102), r(100)),
            ((DB, 103), r(102)),
        ]
        .into_iter()
        .collect();
        // T side: CWBRAN 100 keeps 101 and adds new HATTA 104
        let target_owners: BTreeMap<(u32, u32), RefNo> =
            [((DB, 100), r(100)), ((DB, 101), r(100)), ((DB, 104), r(100))]
                .into_iter()
                .collect();

        let children = merged_children_index(&base_owners, &target_owners);
        let points = query_points(&cwbran(100), |parent| {
            children
                .get(&(parent.word0, parent.word1))
                .cloned()
                .unwrap_or_default()
        });
        assert_eq!(points, vec![r(100), r(101), r(102), r(104), r(103)]);
    }

    #[test]
    fn degraded_reason_covers_engine_query_and_foreign_failures_and_halts_advance() {
        assert_eq!(CableEndpointCascade::off().degraded_reason(), None);

        let clean = CableEndpointCascade::from_edges(&[equi(1)], &endpoint_edges(&[]), chain);
        assert_eq!(clean.degraded_reason(), None);

        let mut engine_down = clean.clone();
        engine_down.engine_unavailable = true;
        assert!(engine_down.degraded_reason().is_some());
        assert!(engine_down.summary_line(DB).contains("放弃凭证前移"));

        let mut local_fail = clean.clone();
        local_fail.query_failures = 2;
        assert!(local_fail.degraded_reason().is_some());

        let mut foreign_fail = clean.clone();
        foreign_fail.foreign.query_failures = 1;
        foreign_fail
            .foreign
            .unreadable_members
            .insert(250164, "locked".into());
        let reason = foreign_fail
            .degraded_reason()
            .expect("foreign failure degrades cascade");
        assert!(reason.contains("250164") && reason.contains("1 次点查读挂"), "{reason}");

        // Feeding degraded_reason into WindowImpact halts settled-root advancement.
        let impact = WindowImpact {
            touched: set(&[1]),
            closure_complete: true,
            cascade_degraded: engine_down.degraded_reason(),
            unresolved: 0,
            candidates: 1,
            cache_stamp: 0,
            index_keys: 1000,
        };
        let roots_t = vec![root(1, "EQUI"), root(2, "CABLE")];
        let roots_s = vec![crate::data_interface::window_root_plan::PersistedRoot {
            refno: e(2),
            noun: "CABLE".into(),
        }];
        let plan = plan_window_roots(&roots_t, &roots_s, &impact);
        assert!(plan.advance.is_empty());
        assert_eq!(
            plan.regen.iter().map(|r| r.root).collect::<Vec<_>>(),
            vec![e(1), e(2)]
        );
    }

    #[cfg(test)]
    mod live {
        use std::path::{Path, PathBuf};
        use std::sync::Arc;
        use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
        use e3d_io::session::SessionSelector;
        use super::*;
        use crate::data_interface::direct_store::DirectSchema;
        use crate::data_interface::generation_root::{ enumerate_generation_roots, resolve_delivery_unit_types, };
        use crate::data_interface::window_root_plan::{PersistedRoot, WindowRootSources};
        use crate::fast_model::e3d_model_service::scan_index;
        fn zdj7200() -> PathBuf {
            PathBuf::from(
                std::env::var("AIOS_ZDJ7200_FILE")
                    .unwrap_or_else(|_| r"D:\AVEVA\Projects\E3D3.1\ZDJ\ZDJ000\zdj7200_0001".into()),
            )
        }

        /// 这些用例读的是本机安装的 E3D 样例库（DESI），CI 上没有。以前靠 `#[ignore]`
        /// 「文件不在 → 打一行 skip 后 return；文件在 → 继续，失败就是真失败」，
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

        /// zdj7200_0001 最新会话：六根 `CABLE` 的 `STAREF` / `ENDREF` 指着同库的 `EQUI`（普查
        /// （默认 zdj7200_0001）+ `AIOS_E3D_TEMPLATE_DIR`。
        #[test]
        fn live_zdj7200_an_equi_or_cwbran_source_pulls_its_cable_roots_in() {
            let file = zdj7200();
            if !corpus_ready("zdj7200 的电缆根", &[file.as_path()]) {
                return;
            }
            let schema = DirectSchema::open_from_env().expect("E3D template directory");
            let unit_types = resolve_delivery_unit_types(&[]);
            let sesno = ReadOnlyEngine::open(&file).expect("open zdj7200").session().sesno;
            let index = scan_index(&file, Some(sesno)).expect("scan index");
            let set = open(&schema, &file, sesno);
            let roots_t = enumerate_generation_roots(&set, &index.roots, &unit_types).expect("enumerate roots");
            let root_noun: BTreeMap<RefnoEnum, String> = roots_t
                .iter()
                .map(|root| (root.root, root.noun.clone()))
                .collect();
            let cables: Vec<RefNo> = roots_t
                .iter()
                .filter(|root| root.noun.eq_ignore_ascii_case("CABLE"))
                .map(|root| refno_to_e3d(root.root))
                .collect();
            assert_eq!(cables.len(), 6, "zdj7200 该有六根电缆：{cables:?}");
            let mut equi_targets: BTreeMap<(u32, u32), BTreeSet<(u32, u32)>> = BTreeMap::new();
            for cable in &cables {
                let element = set.element(*cable);
                for attribute in REFERENCE_ATTRIBUTES {
                    if let Ok(Some(target)) = element.get_ref(attribute) {
                        equi_targets.entry((target.word0, target.word1)).or_default().insert((cable.word0, cable.word1));
                    }
                }
            }
            let (equi, expected_cables) = equi_targets
                .iter()
                .max_by_key(|(_, cables)| cables.len())
                .map(|(equi, cables)| (RefNo::new(equi.0, equi.1), cables.clone()))
                .expect("电缆总得接在什么上");
            assert_eq!(set.element(equi).element_type().expect("noun"), "EQUI", "六根电缆的端点在这套语料里是 EQUI");
            let source = CascadeSource { refno: equi, noun: "EQUI".into(), rule: Rule::Endpoint, };
            let cascade = CableEndpointCascade::from_sources(&[source], &file, sesno, &index.owners, &roots_t);
            println!("EQUI {}/{}: {}", equi.word0, equi.word1, cascade.summary_line(7200));
            assert_eq!(cascade.tables_present, 2, "zdj7200 有 STAREF 与 ENDREF 两张表");
            assert_eq!(cascade.query_failures, 0);
            assert!(!cascade.engine_unavailable);
            let expected: BTreeSet<RefnoEnum> = expected_cables
                .iter()
                .map(|cable| refno_from_e3d(RefNo::new(cable.0, cable.1)))
                .collect();
            assert_eq!(cascade.referrer_roots, expected, "接在 EQUI 上的电缆根必须一根不多一根不少");
            assert!(expected.len() >= 5, "普查里那台 EQUI 接着 5 根电缆");
            let branches: Vec<CascadeSource> = roots_t
                .iter()
                .filter(|root| root.noun.eq_ignore_ascii_case("CWBRAN"))
                .map(|root| CascadeSource {
                    refno: refno_to_e3d(root.root),
                    noun: "CWBRAN".into(),
                    rule: Rule::Route,
                })
                .collect();
            assert!(!branches.is_empty(), "zdj7200 有 CWBRAN");
            let route = CableEndpointCascade::from_sources(&branches, &file, sesno, &index.owners, &roots_t);
            println!("CWBRAN×{}: {}", branches.len(), route.summary_line(7200));
            assert!(route.edges > 0, "EXTGEO.STAREF/ENDREF 指着这些分支的路由节点");
            assert!(!route.referrer_roots.is_empty());
            for root in &route.referrer_roots {
                assert_eq!(root_noun.get(root).map(String::as_str), Some("CABLE"), "规则 E 只该拉进电缆根：{}", root.to_pdms_str());
            }
            let cable_set: BTreeSet<RefnoEnum> = cables.iter().map(|c| refno_from_e3d(*c)).collect();
            assert!(route.referrer_roots.is_subset(&cable_set));
        }

        /// zdj7200_0001 会话链上每一步，以及 C2 的验收窗口 `aps7200_0001` 3→4：开关两态 `regen`
        #[test]
        fn live_existing_windows_are_identical_with_the_cascade_on_and_off() {
            let aps =
                PathBuf::from(std::env::var("AIOS_APS_PROJECT_DIR").unwrap_or_else(|_| {
                    r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000".into()
                }));
            let zdj = zdj7200();
            if !corpus_ready(
                "zdj7200 / aps000 的两态逐字对拍",
                &[zdj.as_path(), aps.join("aps7200_0001").as_path()],
            ) {
                return;
            }
            let schema = DirectSchema::open_from_env().expect("E3D template directory");
            let unit_types = resolve_delivery_unit_types(&[]);
            let mut windows: Vec<(PathBuf, u32, u32)> = vec![
                (aps.join("aps7200_0001"), 3, 4),
                (aps.join("aps250514_0001"), 3, 4),
            ];
            for name in ["aps250176_0001", "aps250179_0001"] {
                let path = aps.join(name);
                if let Ok(mut eng) = ReadOnlyEngine::open(&path) {
                    if let Ok(sessions) = eng.sessions() {
                        let mut sesnos: Vec<u32> = sessions.iter().map(|s| s.session_id).collect();
                        sesnos.sort_unstable();
                        sesnos.dedup();
                        if !sesnos.is_empty() {
                            if let Ok(steps) = eng.diff_steps(
                                SessionSelector::Exact(sesnos[0]),
                                SessionSelector::Latest,
                            ) {
                                for step in &steps {
                                    windows.push((path.clone(), step.from.sesno, step.to.sesno));
                                }
                            }
                        }
                    }
                }
            }
            let zdj = zdj7200();
            let mut engine = ReadOnlyEngine::open(&zdj).expect("open zdj7200");
            let mut sesnos: Vec<u32> = engine
                .sessions()
                .expect("sessions")
                .iter()
                .map(|session| session.session_id)
                .collect();
            sesnos.sort_unstable();
            sesnos.dedup();
            let steps = engine.diff_steps(SessionSelector::Exact(sesnos[0]), SessionSelector::Latest).expect("diff steps");
            for step in &steps {
                windows.push((zdj.clone(), step.from.sesno, step.to.sesno));
            }
            drop(engine);
            for (file, base_sesno, target_sesno) in windows {
                let (base, target) = (open(&schema, &file, base_sesno), open(&schema, &file, target_sesno));
                let base_index = scan_index(&file, Some(base_sesno)).expect("scan base index");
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
                        .with_cable(on);
                    let sources = WindowRootSources::collect_with_policy(
                        &file,
                        base_sesno,
                        target_sesno,
                        &base,
                        &target,
                        &unit_types,
                        &[],
                        policy,
                    )
                    .expect("collect");
                    let impact = sources.impact(&roots_s);
                    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
                    let regen: Vec<RefnoEnum> = plan.regen.iter().map(|root| root.root).collect();
                    (sources.cable_endpoint, regen)
                };
                let ((on, regen_on), (off, regen_off)) = (run(true), run(false));
                println!(
                    "{} {base_sesno}→{target_sesno}: {} | regen_on={} regen_off={}",
                    file.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    on.summary_line(7200),
                    regen_on.len(),
                    regen_off.len()
                );
                assert!(on.enabled && !off.enabled);
                assert_eq!(regen_on, regen_off, "{} {base_sesno}→{target_sesno}: 两态 regen 必须逐字相同", file.display());
            }
        }

        /// 只读文件：`AIOS_APS_PROJECT_DIR`（默认 `D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000`）+ `AIOS_E3D_TEMPLATE_DIR`。
        #[test]
        fn live_aps_a_cross_db_endpoint_finds_its_cable_in_the_other_library() {
            use crate::data_interface::db_file_header::DbFileHeader;
            let dir =
                PathBuf::from(std::env::var("AIOS_APS_PROJECT_DIR").unwrap_or_else(|_| {
                    r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000".into()
                }));
            if !corpus_ready("aps000 的跨库电缆端点", &[dir.as_path()]) {
                return;
            }
            let schema = DirectSchema::open_from_env().expect("E3D template directory");
            let unit_types = resolve_delivery_unit_types(&[]);
            let mut desi: Vec<(u32, PathBuf, u32)> = std::fs::read_dir(&dir)
                .expect("read project dir")
                .filter_map(|entry| entry.ok().map(|entry| entry.path()))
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

            // MDB 同款：全部 DESI 钉最新放进一份 DbSet，正向读得到跨库的端点。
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
                roots: Vec<GenerationRoot>,
            }
            let mut libs: BTreeMap<u32, Lib> = BTreeMap::new();
            for (dbnum, path, sesno) in &desi {
                let index = scan_index(path, Some(*sesno)).expect("scan index");
                let roots = enumerate_generation_roots(&all, &index.roots, &unit_types).expect("enumerate roots");
                libs.insert(
                    *dbnum,
                    Lib { owners: index.owners.clone(), roots, },
                );
            }
            let mut edges: Vec<(RefNo, &'static str, RefNo)> = Vec::new();
            for (dbnum, lib) in &libs {
                for root in lib
                    .roots
                    .iter()
                    .filter(|root| root.noun.eq_ignore_ascii_case("CABLE"))
                {
                    let cable = refno_to_e3d(root.root);
                    let element = all.element(cable);
                    for attribute in REFERENCE_ATTRIBUTES {
                        let Ok(Some(target)) = element.get_ref(attribute) else {
                            continue;
                        };
                        if target.is_valid()
                            && target.dbno() != *dbnum
                            && libs.contains_key(&target.dbno())
                        {
                            edges.push((cable, attribute, target));
                        }
                    }
                }
            }
            println!("[#35] {} 个 DESI 库；跨库电缆端点边 {} 条（目标库在目录里的）", desi.len(), edges.len());
            assert!(!edges.is_empty(), "C6 普查说 APS 有跨库端点边——一条都没找到，先看语料是否换过");
            let members: Vec<SourceDb> = desi
                .iter()
                .map(|(dbnum, path, sesno)| SourceDb {
                    dbnum: *dbnum,
                    db_type: "DESI".into(),
                    file: path.clone(),
                    sesno: Some(*sesno),
                })
                .collect();
            let mut checked = 0usize;
            for (cable, attribute, target) in edges.iter().take(8) {
                let own = target.dbno();
                let noun = all.element(*target).element_type().unwrap_or_default();
                let Some(rule) = rule_for(&noun) else {
                    println!("[#35] skip {cable}.{attribute} -> {target}: 端点 noun `{noun}` 不在规则 F 里");
                    continue;
                };
                let source = CascadeSource { refno: *target, noun: noun.clone(), rule, };
                let foreign = read_foreign_referrers(&[source], &libs[&own].owners, own, &members);
                let cable_db = cable.dbno();
                let found: Vec<RefNo> = foreign
                    .referrers
                    .get(&cable_db)
                    .map(|keys| {
                        keys.iter()
                            .map(|&(word0, word1)| RefNo::new(word0, word1))
                            .collect()
                    })
                    .unwrap_or_default();
                let folded = crate::data_interface::cross_db_handoff::fold_elements_to_roots(
                    &libs[&cable_db].owners,
                    &libs[&cable_db].roots,
                    &found,
                );
                println!(
                    "[#35] 假定 {noun} {target}（dbnum {own}）变了：members_queried={} queries={} \
                     unreadable={:?} 引用者 {:?} → 折回电缆库 {cable_db} 的根 {:?}",
                    foreign.members_queried,
                    foreign.queries,
                    foreign.unreadable_members.keys().collect::<Vec<_>>(),
                    foreign.referrers,
                    folded.roots
                );
                assert!(foreign.unreadable_members.is_empty(), "目录里的设计库都该开得了：{:?}", foreign.unreadable_members);
                assert!(!foreign.referrers.contains_key(&own), "本库的表不在跨库版里查");
                assert!(
                    folded
                        .roots
                        .iter()
                        .any(|root| root.refno == refno_from_e3d(*cable).to_pdms_str()),
                    "{cable}.{attribute} -> {target}：跨库点查必须查回这根电缆的根，实得 {:?}",
                    folded.roots
                );
                checked += 1;
            }
            assert!(checked > 0, "前 8 条跨库端点边的端点都不在规则 F 里");
            let mut route_edges: Vec<(RefNo, RefNo, &'static str, RefNo)> = Vec::new();
            for (dbnum, lib) in &libs {
                for root in lib
                    .roots
                    .iter()
                    .filter(|root| root.noun.eq_ignore_ascii_case("CABLE"))
                {
                    let cable = refno_to_e3d(root.root);
                    let Ok(cable_members) = all.element(cable).members() else {
                        continue;
                    };
                    for member in cable_members {
                        if !member
                            .element_type()
                            .is_ok_and(|t| t.eq_ignore_ascii_case("RPATH"))
                        {
                            continue;
                        }
                        let Ok(rpath_members) = member.members() else {
                            continue;
                        };
                        for seg in rpath_members {
                            if !seg
                                .element_type()
                                .is_ok_and(|t| t.eq_ignore_ascii_case("EXTGEO"))
                            {
                                continue;
                            }
                            let extgeo = seg.refno();
                            for attribute in REFERENCE_ATTRIBUTES {
                                let Ok(Some(target)) = seg.get_ref(attribute) else {
                                    continue;
                                };
                                if target.is_valid()
                                    && target.dbno() != *dbnum
                                    && libs.contains_key(&target.dbno())
                                {
                                    route_edges.push((cable, extgeo, attribute, target));
                                }
                            }
                        }
                    }
                }
            }
            println!("[#35] 跨库 EXTGEO 路由边 {} 条（目标库在目录里的）", route_edges.len());
            assert!(!route_edges.is_empty(), "C6 普查说 APS 有 152 条跨库 EXTGEO 路由边——一条都没找到");
            let mut route_checked = 0usize;
            for (cable, extgeo, attribute, target) in route_edges.iter().take(8) {
                let own = target.dbno();
                let noun = all.element(*target).element_type().unwrap_or_default();
                let rule = rule_for(&noun).unwrap_or_else(|| {
                    panic!("{extgeo}.{attribute} -> {target}：附着点 noun `{noun}` 必须在规则 E 里")
                });
                assert_eq!(rule, Rule::Route);
                let source = CascadeSource { refno: *target, noun: noun.clone(), rule, };
                let foreign = read_foreign_referrers(&[source], &libs[&own].owners, own, &members);
                let cable_db = cable.dbno();
                let found: Vec<RefNo> = foreign
                    .referrers
                    .get(&cable_db)
                    .map(|keys| {
                        keys.iter()
                            .map(|&(word0, word1)| RefNo::new(word0, word1))
                            .collect()
                    })
                    .unwrap_or_default();
                assert!(found.contains(extgeo), "假定附着点 {noun} {target} 改动：跨库点查必须直接命中 {extgeo}，实得 {found:?}");
                let folded = crate::data_interface::cross_db_handoff::fold_elements_to_roots(
                    &libs[&cable_db].owners,
                    &libs[&cable_db].roots,
                    &found,
                );
                assert!(
                    folded
                        .roots
                        .iter()
                        .any(|root| root.refno == refno_from_e3d(*cable).to_pdms_str()),
                    "{extgeo}.{attribute} -> {target}：EXTGEO 必须沿 owner 链折回电缆根 {cable}，实得 {:?}",
                    folded.roots
                );

                // (2) 所属 CWBRAN 下的 RPATH 改动 → sources_from_plan_with_owners 上卷到 CWBRAN →
                let cwbran_keys: BTreeSet<(u32, u32)> = libs[&own]
                    .roots
                    .iter()
                    .filter(|r| r.noun.eq_ignore_ascii_case("CWBRAN"))
                    .map(|r| {
                        let er = refno_to_e3d(r.root);
                        (er.word0, er.word1)
                    })
                    .collect();
                let cwbran_owners = roots_on_owner_chain(&libs[&own].owners, &cwbran_keys, *target);
                assert!(!cwbran_owners.is_empty(), "附着点 {target} 在 dbnum {own} 必须挂在某个 CWBRAN 根名下");
                let cwbran = cwbran_owners[0];
                let rpath = all
                    .element(cwbran)
                    .members()
                    .expect("cwbran members")
                    .into_iter()
                    .find(|m| {
                        m.element_type()
                            .is_ok_and(|t| t.eq_ignore_ascii_case("RPATH"))
                    })
                    .expect("CWBRAN 必有 RPATH").refno();
                let mut ledger = e3d_model::ledger::ChangeLedger::default();
                ledger.record(
                    rpath,
                    &e3d_model::element_diff::ElementDiff {
                        refno: rpath.to_string(),
                        noun: "RPATH".into(),
                        type_changed: None,
                        owner_changed: None,
                        members: None,
                        attributes: vec!["POS".into()],
                        opaque: false,
                    },
                );
                ledger.dispose(rpath, e3d_model::ledger::Disposition::RolledUp);
                let plan = e3d_model::increment::UpdatePlan {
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
                let branch_sources = sources_from_plan_with_owners(&plan, &libs[&own].owners, &libs[&own].roots);
                assert_eq!(
                    branch_sources,
                    vec![CascadeSource { refno: cwbran, noun: "CWBRAN".into(), rule: Rule::Route, }]
                );
                let branch_foreign = read_foreign_referrers(&branch_sources, &libs[&own].owners, own, &members);
                let branch_found: Vec<RefNo> = branch_foreign
                    .referrers
                    .get(&cable_db)
                    .map(|keys| {
                        keys.iter()
                            .map(|&(word0, word1)| RefNo::new(word0, word1))
                            .collect()
                    })
                    .unwrap_or_default();
                let branch_folded = crate::data_interface::cross_db_handoff::fold_elements_to_roots(
                    &libs[&cable_db].owners,
                    &libs[&cable_db].roots,
                    &branch_found,
                );
                println!(
                    "[#35] 假定 CWBRAN {cwbran} 的 RPATH {rpath}（dbnum {own}）变了：queries={}                      引用者数={} → 折回电缆库 {cable_db} 的根数={}",
                    branch_foreign.queries,
                    branch_found.len(),
                    branch_folded.roots.len()
                );
                assert!(
                    branch_folded
                        .roots
                        .iter()
                        .any(|root| root.refno == refno_from_e3d(*cable).to_pdms_str()),
                    "RPATH {rpath} (under CWBRAN {cwbran}) 改动后，跨库级联必须查回电缆根 {cable}"
                );
                route_checked += 1;
            }
            assert!(route_checked > 0, "跨库 EXTGEO 路由边至少应核验 1 条");
        }

        /// 九个钉死窗口（`window_root_plan::tests::live_ams8000_pinned_windows_land_in_the_expected_buckets`
        /// `AIOS_PROJAMS_GEOMETRY_FILE`（默认 ams8000_0001）+ `AIOS_E3D_TEMPLATE_DIR`。
        #[test]
        fn live_ams8000_nine_pinned_windows_are_identical_with_the_cascade_on_and_off() {
            let file = PathBuf::from(std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(
                |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into(),
            ));
            if !corpus_ready("ams8000 的九个钉死窗口", &[file.as_path()]) {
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
            let unit_types = resolve_delivery_unit_types(&[]);
            for (base_sesno, target_sesno) in windows {
                let (base, target) = (open(&schema, &file, base_sesno), open(&schema, &file, target_sesno));
                let base_index = scan_index(&file, Some(base_sesno)).expect("scan base index");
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
                        .with_cable(on);
                    let sources = WindowRootSources::collect_with_policy(
                        &file,
                        base_sesno,
                        target_sesno,
                        &base,
                        &target,
                        &unit_types,
                        &[],
                        policy,
                    )
                    .expect("collect");
                    let impact = sources.impact(&roots_s);
                    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
                    let regen: Vec<RefnoEnum> = plan.regen.iter().map(|root| root.root).collect();
                    (sources.cable_endpoint, regen)
                };
                let ((on, regen_on), (_, regen_off)) = (run(true), run(false));
                println!(
                    "ams8000 {base_sesno}→{target_sesno}: {} | regen_on={} regen_off={}",
                    on.summary_line(8000),
                    regen_on.len(),
                    regen_off.len()
                );
                assert_eq!(regen_on, regen_off, "ams8000 {base_sesno}→{target_sesno}: 两态 regen 必须逐字相同");
            }
        }
    }
}
