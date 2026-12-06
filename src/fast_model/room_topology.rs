//! 房间 → 面板拓扑的**文件侧**来源（ADR-010 房间面在 ADR-056 N7 / ADR-053 direct 读模式下的替身）。
//! legacy 的 `room_model::load_room_panel_groups`（2026-09-08 随 S4 退役）从 SurrealDB 的 noun 表
//! （`FRMW` / `SBFR`）+ `pe_owner` 图读「哪些是房间、房间下有哪些面板」，于是不跑数据解析的部署
//! 与从未解析过的库上是 **0 间房**——`build_room_relations` 打印「0 间房 / 0 块面板」、盖章成功，
//! 房间子系统整体静默不工作。本模块把同一份口径搬到 e3d-io `DbSet` 上，如今是**唯一**来源：
//! - **hd**（`project_hd`）：房间 = `FRMW`，面板 = 它的子与孙里 noun 为 `PANE` 的元素
//!   （legacy SQL 是 `array::flatten([id<-pe_owner<-pe, id<-pe_owner<-pe<-pe_owner<-pe])[?noun='PANE']`
//!   ——孙经**任何**中间 noun，不只 CWALL / CFLOOR；这里逐字照搬）。
//! - **hh**（`project_hh`）：房间 = `SBFR`，面板 = 直接子元素里的 `PANE`。
//! 遍历与 [`enumerate_generation_roots_in_subtree`](crate::data_interface::generation_root)
//! 同一形状：只认 `SubtreeElement{noun, name, members}` 三格，每个元素恰一次 lookup，成员表
//! 留在 [`room_panel_groups`]，与 SQL 侧 `'{kw}' in NAME` / `array::last(string::split(NAME,'-'))`
//! 同义；**空关键字不匹配任何房间**（触发侧 `collect_room_structural_triggers` 同一口径；
//! 一个库一个会话的原始分组（未过关键字）按 `(dbnum, sesno, 层级)` 缓存：会话内容不可变，

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use aios_core::RefnoEnum;
use anyhow::Context;
use e3d_io::db_element::DbSet;
use e3d_io::refno::RefNo;

use crate::data_interface::e3d_collector::open_pinned_set;
use crate::data_interface::generation_root::{
    SubtreeElement, refno_from_e3d, subtree_element_from_set,
};
use crate::fast_model::e3d_model_service::SourceIndex;
use crate::fast_model::room_model::{RoomPanelMap, room_panel_map_from_groups};

/// 房间层级口径：默认按项目在编译期选定，也可通过 `DbOption.toml` 或运行期 `PUT /api/v1/rooms/rule` 覆盖。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RoomHierarchy {
    /// `FRMW` → 子 + 孙 `PANE`。
    Hd,
    /// `SBFR` → 直接子 `PANE`。
    Hh,
    /// 自定义房间节点类型与面板搜索层数。
    Custom {
        room_noun: String,
        panel_depth: usize,
    },
}

impl RoomHierarchy {
    /// 按节点类型与面板层数构造口径；与内置口径一致时归并到内置变体以保持缓存键兼容。
    pub fn from_rule(room_noun: &str, panel_depth: usize) -> Self {
        let noun = room_noun.trim().to_ascii_uppercase();
        let depth = panel_depth.clamp(1, 8);
        match (noun.as_str(), depth) {
            ("FRMW", 2) => Self::Hd,
            ("SBFR", 1) => Self::Hh,
            _ => Self::Custom {
                room_noun: noun,
                panel_depth: depth,
            },
        }
    }

    /// 编译期默认层级口径；两个 project 特性都没开就是 `None`。
    pub fn compile_default() -> Option<Self> {
        #[cfg(feature = "project_hd")]
        return Some(Self::Hd);
        #[cfg(all(feature = "project_hh", not(feature = "project_hd")))]
        return Some(Self::Hh);
        #[cfg(not(any(feature = "project_hd", feature = "project_hh")))]
        None
    }

    /// 当前生效的层级口径（运行期热更新 > `DbOption.toml` > 编译期默认）；两个 project 特性都没开就是 `None`。
    pub fn configured() -> Option<Self> {
        let default = Self::compile_default()?;
        let (noun, depth) = crate::options::effective_room_hierarchy(
            default.room_noun(),
            default.panel_depth(),
        );
        Some(Self::from_rule(&noun, depth))
    }

    pub fn room_noun(&self) -> &str {
        match self {
            Self::Hd => "FRMW",
            Self::Hh => "SBFR",
            Self::Custom { room_noun, .. } => room_noun.as_str(),
        }
    }

    /// 面板离房间节点最多几层。
    pub fn panel_depth(&self) -> usize {
        match self {
            Self::Hd => 2,
            Self::Hh => 1,
            Self::Custom { panel_depth, .. } => *panel_depth,
        }
    }
}

/// 一个房间节点及其名下面板——**未**过关键字与命名校验的原始形态。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoomGroup {
    pub room: RefnoEnum,
    /// 文件里存的 NAME 原文（可能带前导 `/`）。
    pub name: String,
    /// 按层级口径收到的 PANE，存储成员序前序，去重。
    pub panels: Vec<RefnoEnum>,
}

// 发布视图的合成（manifest 合成 / 按清单键物化到库）随 publish 阶段一起退役（ADR-072 D4 / D6）：
// 房间拓扑的消费者只剩常驻房间模型，它从文件侧分组（下面 `load_room_groups_from_files`）与
// 磁盘分片（`room_topology_source`）建，不再有「按清单键选中的那份库里拓扑」；曾为发布路
// 写库的入口（源码钉 `room_topology_has_no_published_view_and_never_queries_the_database`）。

fn normalized_noun(noun: &str) -> String {
    noun.trim().to_ascii_uppercase()
}

/// [`room_groups_from_set`] 的并行读版，同一份分组、同一条 DFS 序：索引已经给出全文件
/// refno，按块摊给 rayon worker；每个 worker **自开**一个同会话的 `DbSet` 再读
/// `{noun, name, members}`——`DbSet` 每库一把 `Mutex`，共享一个池只会把读串行回去。
/// 与串行版一致。INC-I02：7997 实测串行 collect 5.6s（逐元素全解析）是窗侧房间轮的大头。
/// 高于它走 `room_groups_from_file_bounded` 的有界收组而非全量并行。
const ROOM_COLLECT_PARALLEL_MIN_ELEMENTS: usize = 20_000;

fn room_groups_from_file_parallel(
    set: &Arc<DbSet>,
    file: &Path,
    sesno: u32,
    db_type: &str,
    index: &SourceIndex,
    hierarchy: RoomHierarchy,
) -> anyhow::Result<Vec<RoomGroup>> {
    use rayon::prelude::*;

    // 小库走串行：并行版每个分段要付一次 `attlib+add_db`（~50ms），元素少时摊不回来。
    if index.owners.len() < ROOM_COLLECT_PARALLEL_MIN_ELEMENTS {
        return room_groups_from_set(set, &index.roots, hierarchy);
    }
    let schema = crate::data_interface::direct_store::DirectSchema::shared()?;
    let db_type = db_type.to_string();
    let file = file.to_path_buf();
    // `map_init` 按迭代分段各开一个池（文件句柄 + 页缓存各自一份）——不能用 thread_local：
    // 多个文件的收组任务在 rayon 全局池上交错，线程级槽会被另一任务的文件先占。
    let build_local = || -> Arc<DbSet> {
        open_pinned_set(&schema, &file, &db_type, sesno).expect("pin db for room collect")
    };
    let elements: HashMap<RefnoEnum, SubtreeElement> = index
        .owners
        .keys()
        .copied()
        .collect::<Vec<_>>()
        .par_chunks(1024)
        .map_init(build_local, |local, chunk: &[(u32, u32)]| {
            chunk
                .iter()
                .map(|&(word0, word1)| {
                    let e3d = refno_from_e3d(RefNo::new(word0, word1));
                    subtree_element_from_set(local, e3d).map(|element| (e3d, element))
                })
                .collect::<Vec<_>>()
        })
        .flatten()
        .collect::<anyhow::Result<Vec<_>>>()?
        .into_iter()
        .collect();
    let roots: Vec<RefnoEnum> = index.roots.iter().copied().map(refno_from_e3d).collect();
    collect_room_groups(&roots, hierarchy, |refno| {
        elements
            .get(&refno)
            .cloned()
            .map_or_else(|| subtree_element_from_set(set, refno), Ok)
    })
}

/// 有界收组：分组产物只依赖「房间行 + 成员图 ≤`panel_depth` 层」的元素，旧路却读全文件
/// 的 `{noun,name,members}`（7997 ~17 万元素只为 1 079 间房）。这里用 `noun_hash` 挑候选、
/// 与 [`collect_room_groups`] 的等价性靠两条：
/// - **成员解析**：原实现的 `index.get(&member)` 查的是「从文件根 DFS 可达」的行集（含
///   件根`——在 member⇔owner 指针一致的前提（与 `PanelSignatureIndex` 同一条假设）下两
fn room_groups_from_file_bounded(
    set: &Arc<DbSet>,
    file: &Path,
    sesno: u32,
    db_type: &str,
    index: &SourceIndex,
    hierarchy: RoomHierarchy,
) -> anyhow::Result<Vec<RoomGroup>> {
    use rayon::prelude::*;

    let room_noun = hierarchy.room_noun();
    let wanted = e3d_attlib::db1_hash(room_noun);
    let owners = &index.owners;
    // owner 链回到文件根（owner 无效/自指/出索引）即「从根经成员图可达」——member⇔owner
    // 一致假设下的同义判定；环（父链不成根）按不可达处理，与原 DFS 不进索引同果。
    let mut memo: HashMap<(u32, u32), bool> = HashMap::new();
    let mut reachable = |memo: &mut HashMap<(u32, u32), bool>, key: (u32, u32)| -> bool {
        if let Some(&hit) = memo.get(&key) {
            return hit;
        }
        let mut path = Vec::new();
        let mut cursor = key;
        let answer = loop {
            if let Some(&hit) = memo.get(&cursor) {
                break hit;
            }
            let Some(&owner) = owners.get(&cursor) else {
                break false;
            };
            let parent = (owner.word0, owner.word1);
            if parent == cursor || !owner.is_valid() || !owners.contains_key(&parent) {
                break true;
            }
            if path.contains(&cursor) {
                break false;
            }
            path.push(cursor);
            cursor = parent;
        };
        for &step in &path {
            memo.insert(step, answer);
        }
        memo.insert(key, answer);
        answer
    };
    let mut candidates: Vec<(u32, u32)> = index
        .noun_hashes
        .iter()
        .filter(|(_, hash)| **hash == wanted)
        .map(|(&key, _)| key)
        .filter(|&key| reachable(&mut memo, key))
        .collect();
    // HashMap 顺序不定：候选按 refno 定序，组序才有确定性（下游自定序，仍要稳定输出）。
    candidates.sort_unstable();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let schema = crate::data_interface::direct_store::DirectSchema::shared()?;
    let db_type = db_type.to_string();
    let file = file.to_path_buf();
    let build_local = || -> Arc<DbSet> {
        open_pinned_set(&schema, &file, &db_type, sesno).expect("pin db for room collect")
    };
    let read_batch = |refnos: &[(u32, u32)]| -> anyhow::Result<HashMap<RefnoEnum, SubtreeElement>> {
        refnos
            .par_chunks(1024)
            .map_init(build_local, |local, chunk: &[(u32, u32)]| {
                chunk
                    .iter()
                    .map(|&(word0, word1)| {
                        let e3d = refno_from_e3d(RefNo::new(word0, word1));
                        subtree_element_from_set(local, e3d).map(|element| (e3d, element))
                    })
                    .collect::<Vec<_>>()
            })
            .flatten()
            .collect::<anyhow::Result<Vec<_>>>()
            .map(|rows| rows.into_iter().collect())
    };

    // 第 0 层 = 房间行（name/members 要原值）；成员过滤与原 `index.get` 同义：
    // 存在（owners 含键）且根可达；索引外键走共享 `set` 回落（跨库引用，见下方 frontier 循环）。
    let member_key = |refno: RefnoEnum| -> (u32, u32) {
        ((refno.refno().0 >> 32) as u32, refno.refno().0 as u32)
    };
    let mut rows = read_batch(&candidates)?;
    let mut level_refs: BTreeSet<(u32, u32)> = candidates
        .iter()
        .filter_map(|key| rows.get(&refno_from_e3d(RefNo::new(key.0, key.1))))
        .flat_map(|element| element.members.iter().copied())
        .map(member_key)
        .collect();
    for _ in 0..hierarchy.panel_depth() {
        // 锥外成员（owners 无此键 = 跨库引用等）：全量版经共享 `set`（多库 pin）照常读，
        let (outside, inside): (Vec<(u32, u32)>, Vec<(u32, u32)>) = level_refs
            .iter()
            .copied()
            .partition(|key| !owners.contains_key(key));
        let mut batch = read_batch(
            &inside
                .into_iter()
                .filter(|key| reachable(&mut memo, *key))
                .collect::<Vec<_>>(),
        )?;
        for key in outside {
            let e3d = refno_from_e3d(RefNo::new(key.0, key.1));
            let element = subtree_element_from_set(set, e3d)
                .with_context(|| format!("room 收组索引外成员 {e3d}（与全量同语义上抛）"))?;
            batch.insert(e3d, element);
        }
        if batch.is_empty() {
            break;
        }
        let mut next = BTreeSet::new();
        for element in batch.values() {
            next.extend(element.members.iter().map(|m| member_key(*m)));
        }
        rows.extend(batch);
        level_refs = next;
    }

    // 回放原分组循环：index.get 换成锥内 rows（锥外成员与「DFS 没读到」同果），
    // PANE 判与 seen 去重逐字一致；组序按 refno（候选已按索引序收集）。
    let mut groups = Vec::new();
    for key in candidates {
        let room_refno = refno_from_e3d(RefNo::new(key.0, key.1));
        let Some(element) = rows.get(&room_refno) else {
            continue;
        };
        if normalized_noun(&element.noun) != room_noun {
            continue;
        }
        let mut panels = Vec::new();
        let mut seen = HashSet::new();
        let mut frontier: Vec<RefnoEnum> = element.members.clone();
        for _ in 0..hierarchy.panel_depth() {
            let mut next = Vec::new();
            for member in frontier {
                let Some(child) = rows.get(&member) else {
                    continue;
                };
                if normalized_noun(&child.noun) == "PANE" && seen.insert(member) {
                    panels.push(member);
                }
                next.extend(child.members.iter().copied());
            }
            frontier = next;
        }
        groups.push(RoomGroup {
            room: room_refno,
            name: element.name.clone(),
            panels,
        });
    }
    Ok(groups)
}

/// 有界收组要不要同时跑一遍全量收组对拍：与 `AIOS_ROOT_ENUMERATION_PARITY` 同一纪律——
fn room_collect_parity_enabled() -> bool {
    std::env::var_os("AIOS_ROOM_COLLECT_PARITY")
        .map(|value| value != "0")
        .unwrap_or_else(|| cfg!(debug_assertions))
}

/// 遍历 `roots` 之下的全部元素，收出每个房间节点及其面板。纯函数：只靠 `lookup`。
pub(crate) fn collect_room_groups(
    roots: &[RefnoEnum],
    hierarchy: RoomHierarchy,
    mut lookup: impl FnMut(RefnoEnum) -> anyhow::Result<SubtreeElement>,
) -> anyhow::Result<Vec<RoomGroup>> {
    // 先把整棵树读进内存索引（每个元素恰一次 lookup），再从索引里派生分组——面板要读
    let mut index: HashMap<RefnoEnum, SubtreeElement> = HashMap::new();
    let mut order: Vec<RefnoEnum> = Vec::new();
    let mut stack: Vec<RefnoEnum> = roots.iter().rev().copied().collect();
    while let Some(current) = stack.pop() {
        if index.contains_key(&current) {
            continue;
        }
        let element = lookup(current)?;
        stack.extend(element.members.iter().rev().copied());
        order.push(current);
        index.insert(current, element);
    }

    let room_noun = hierarchy.room_noun();
    let mut groups = Vec::new();
    for refno in order {
        let element = &index[&refno];
        if normalized_noun(&element.noun) != room_noun {
            continue;
        }
        let mut panels = Vec::new();
        let mut seen = HashSet::new();
        let mut frontier: Vec<RefnoEnum> = element.members.clone();
        for _ in 0..hierarchy.panel_depth() {
            let mut next = Vec::new();
            for member in frontier {
                let Some(child) = index.get(&member) else {
                    // 成员表指向本次遍历没读到的元素（跨库引用）：不算面板，也不往下走。
                    continue;
                };
                if normalized_noun(&child.noun) == "PANE" && seen.insert(member) {
                    panels.push(member);
                }
                next.extend(child.members.iter().copied());
            }
            frontier = next;
        }
        groups.push(RoomGroup {
            room: refno,
            name: element.name.clone(),
            panels,
        });
    }
    Ok(groups)
}

/// 关键字过滤 + 按提取器提取房间号：空关键字不匹配任何房间；提取器未匹配到的节点不进入结果。
pub(crate) fn room_panel_groups_with_extractor(
    groups: &[RoomGroup],
    room_key_words: &[String],
    extractor: &crate::fast_model::room_model::RoomNumExtractor,
) -> (Vec<(RefnoEnum, String, Vec<RefnoEnum>)>, usize) {
    let mut keyword_hits = 0usize;
    let mut out = Vec::new();
    for group in groups {
        if !room_key_words
            .iter()
            .any(|keyword| !keyword.is_empty() && group.name.contains(keyword.as_str()))
        {
            continue;
        }
        keyword_hits += 1;
        if let Some(room_num) = extractor.extract(&group.name) {
            out.push((group.room, room_num, group.panels.clone()));
        }
    }
    (out, keyword_hits)
}

/// 关键字过滤 + 房间号：与 SQL 侧 `'{kw}' in NAME` 与 `array::last(string::split(NAME, '-'))`
/// 同义，输出正好是 [`room_panel_map_from_groups`] 吃的三元组。空关键字不匹配任何房间。
pub(crate) fn room_panel_groups(
    groups: &[RoomGroup],
    room_key_words: &[String],
) -> Vec<(RefnoEnum, String, Vec<RefnoEnum>)> {
    room_panel_groups_with_extractor(
        groups,
        room_key_words,
        &crate::fast_model::room_model::RoomNumExtractor::default(),
    )
    .0
}

/// e3d-io 适配：在 `set` 钉住的会话上，从若干顶层元素（通常是 `scan_index(...).roots`）
/// 收出全部房间分组。一行 SurrealDB 都不读。
pub(crate) fn room_groups_from_set(
    set: &Arc<DbSet>,
    roots: &[RefNo],
    hierarchy: RoomHierarchy,
) -> anyhow::Result<Vec<RoomGroup>> {
    let roots: Vec<RefnoEnum> = roots.iter().copied().map(refno_from_e3d).collect();
    collect_room_groups(&roots, hierarchy, |refno| {
        subtree_element_from_set(set, refno)
    })
}

/// 文件侧分组缓存**只留两代**（常驻房间模型 P2-b，与 `ResidentRooms` 同一口径）。
/// 「一代」= 一个 `(composite, 层级)`：composite 是这一组文件版本的规范摘要
/// （[`latest_frozen_sources`]），任一 DESI 的会话号变了就是新一代；一代里每个文件各一条
/// （键 `(dbnum, sesno)`，条上带本文件冻结令牌）。此前这张表**从不淘汰**——ams7997 一个
/// 文件的分组是 1 077 组 / 3 937 面板，读透侧每 SAVEWORK 一次就多攒一代，进程活得越久
/// （同 dbnum / sesno / 令牌）从旧代直接命中并提进新代，见 [`cached_groups`]。
const GROUP_CACHE_GENERATIONS: usize = 2;

/// 一代里的一条：本文件的分组，连同它的冻结令牌——跨代提升靠令牌认「同一份文件」，
/// `(dbnum, sesno)` 同号换文件时令牌不同，旧产物提不进新代（与磁盘工件键 W2 同判）。
struct CachedFileGroups {
    token: String,
    groups: Arc<Vec<RoomGroup>>,
}

/// 一代：同一组文件版本下，各文件各自的分组。
struct GroupGeneration {
    ident: (String, RoomHierarchy),
    files: HashMap<(u32, u32), CachedFileGroups>,
}

type GroupCache = Mutex<VecDeque<GroupGeneration>>;

fn group_cache() -> &'static GroupCache {
    static CACHE: OnceLock<GroupCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// 把进程内的分组缓存整个放掉（两代都清），返回放掉了几代。「重新初始化房间模型」用（Spec 036 FR-003）：
/// 之后的装载在内存里一条旧分组都拿不到。只清不写——往队列里写代仍只有 [`insert_groups`] 一处。
pub(crate) fn clear_group_cache() -> usize {
    let mut cache = group_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let generations = cache.len();
    cache.clear();
    generations
}

/// 找或建 `ident` 那一代，把这条并进去；新建代时排到队尾，超出上限的最老一代出局。
/// **全部写入都走这一条**（[`remember_groups`] 与 Q16 提升共用），淘汰上限只在这里守。
fn insert_groups(
    cache: &mut VecDeque<GroupGeneration>,
    ident: (String, RoomHierarchy),
    file_key: (u32, u32),
    token: String,
    groups: Arc<Vec<RoomGroup>>,
) {
    let entry = CachedFileGroups { token, groups };
    if let Some(generation) = cache
        .iter_mut()
        .find(|generation| generation.ident == ident)
    {
        generation.files.insert(file_key, entry);
        return;
    }
    cache.push_back(GroupGeneration {
        ident,
        files: HashMap::from([(file_key, entry)]),
    });
    while cache.len() > GROUP_CACHE_GENERATIONS {
        cache.pop_front();
    }
}

fn cached_groups_in(
    cache: &mut VecDeque<GroupGeneration>,
    key: (u32, u32, String, RoomHierarchy),
    token: &str,
    mut on_promote: impl FnMut(
        &mut VecDeque<GroupGeneration>,
        (String, RoomHierarchy),
        (u32, u32),
        String,
        Arc<Vec<RoomGroup>>,
    ),
) -> Option<Arc<Vec<RoomGroup>>> {
    let (dbnum, sesno, composite, hierarchy) = key;
    let ident = (composite, hierarchy.clone());
    if let Some(generation) = cache.iter().find(|generation| generation.ident == ident) {
        if let Some(entry) = generation.files.get(&(dbnum, sesno)) {
            if entry.token == token {
                return Some(entry.groups.clone());
            }
        }
    }
    let promoted = cache
        .iter()
        .rev()
        .filter(|generation| generation.ident != ident && generation.ident.1 == hierarchy)
        .find_map(|generation| {
            generation
                .files
                .get(&(dbnum, sesno))
                .filter(|entry| entry.token == token)
                .map(|entry| entry.groups.clone())
        })?;
    on_promote(
        cache,
        ident,
        (dbnum, sesno),
        token.to_string(),
        promoted.clone(),
    );
    Some(promoted)
}

/// 命中顺序：先在 `composite` 自己那一代里找；没有，再从新到旧看别的代里有没有
/// **同一份文件**（dbnum、sesno、冻结令牌逐字相同，且层级同口径）——有就地**提升**进
#[cfg(test)]
fn cached_groups(
    key: (u32, u32, String, RoomHierarchy),
    token: &str,
) -> Option<Arc<Vec<RoomGroup>>> {
    let mut cache = group_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cached_groups_in(
        &mut cache,
        key,
        token,
        |cache, ident, file_key, token, groups| {
            insert_groups(cache, ident, file_key, token, groups);
        },
    )
}

/// 记一条。命中已有的那一代就并进去（不重排——同一代里各文件是一起读出来的，先后无意义）；
#[cfg(test)]
fn remember_groups(
    key: (u32, u32, String, RoomHierarchy),
    token: String,
    groups: Arc<Vec<RoomGroup>>,
) {
    let (dbnum, sesno, composite, hierarchy) = key;
    let mut cache = group_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    insert_groups(
        &mut cache,
        (composite, hierarchy),
        (dbnum, sesno),
        token,
        groups,
    );
}

/// 从当前 MDB 的每个设计库文件（各自的生成会话：钉住的或文件最新，ADR-054 Q1）读出房间
/// → 面板映射。`room_model::load_room_panel_map` 在 direct 读模式下走这里。
pub(crate) async fn load_room_panel_map_from_files<F>(
    room_key_words: &[String],
    hierarchy: RoomHierarchy,
    match_room_fn: F,
) -> anyhow::Result<RoomPanelMap>
where
    F: Fn(&str) -> bool,
{
    // 只读映射入口照常读缓存；「全部重新生成」只有重新初始化房间模型那一条链要。
    let by_file = load_room_groups_from_files(
        hierarchy,
        crate::fast_model::room_load::RoomLoadPolicy::Reuse,
    )
    .await?
    .by_file;
    Ok(room_panel_map_from_groups(
        room_panel_groups(&flatten_groups_by_file(by_file), room_key_words),
        match_room_fn,
    ))
}

/// [`latest_frozen_sources`] 的回执：此刻 MDB 里**找得到文件**的全部 DESI，以及找不到的那些。
pub(crate) struct FrozenDesignSources {
    /// 这一组文件版本的规范摘要（令牌 JSON 序列化再摘要）——常驻房间模型的身份键，只此一处定义。
    pub composite: String,
    /// 各 DESI 的提交令牌，按 dbnum 序。
    pub tokens: Vec<String>,
    /// 各 DESI 的冻结源，按 dbnum 序。
    pub sources: Vec<crate::data_interface::frozen_source::FrozenSource>,
    /// MDB 声明了、搜索根里却没有文件的 DESI `(dbnum, 名字)`（ADR-073 D8）：不在 `sources` 里。
    /// 常驻房间模型按有的文件建、把这份清单带到 `/health` 与启动横幅；此前这里是一句
    pub missing_design: Vec<(u32, String)>,
}

/// [`load_room_groups_from_files`] 的回执。
pub struct RoomGroupsFromFiles {
    /// 见 [`FrozenDesignSources::composite`]。
    pub composite: String,
    /// 见 [`FrozenDesignSources::tokens`]。
    pub tokens: Vec<String>,
    /// 每个有文件的 DESI 的原始分组（未过关键字），按文件 dbnum 分好。
    pub by_file: Vec<(u32, Vec<RoomGroup>)>,
    /// 见 [`FrozenDesignSources::missing_design`]。
    pub missing_design: Vec<(u32, String)>,
    /// 这些分组各是怎么来的：读缓存 / 重扫设计文件各多少个库（Spec 036）。
    pub counts: crate::fast_model::room_load::GroupLoadCounts,
}

/// 摊平「按文件分好的分组」。房间从哪个文件来只有 `/health` 的点名要（见
/// `room_resident::load_live_on` 的 `room_files`），别的读法照旧只看一整份分组。
pub fn flatten_groups_by_file(by_file: Vec<(u32, Vec<RoomGroup>)>) -> Vec<RoomGroup> {
    by_file.into_iter().flat_map(|(_, groups)| groups).collect()
}

/// 此刻 MDB 全部**有文件的**设计库的冻结源（按 dbnum 序）、各自的提交令牌、这一组文件版本的
/// 规范摘要（令牌 JSON 序列化再摘要），以及声明了却没有文件的 DESI 清单。
/// 摘要只认「有哪些文件、各停在哪个会话」，**不读一个字节的拓扑内容**——常驻房间模型的
/// 读透侧拿它当换代键（`room_resident::ensure_current` 每轮都要算一次）。它与
/// [`load_room_groups_from_files`] 算出来的必须是同一个字符串，所以两边共用本函数：
/// 缺文件的 DESI **不是** Err（ADR-073 D8，2026-09-16）：它们进 [`FrozenDesignSources::missing_design`]，
/// 常驻模型按有的文件建、生命周期记 `Degraded`；此前 `require_design_files()?` 让 MDB 缺一个 DESI 就
/// **这是探针，得便宜**（ADR-073 D12：每个 dbnum 任务开工前都要探一次）：只走 MDB 成员清单
/// （进程内缓存）+ 每个 DESI 文件的最新会话（`latest_source_version_of_file`，按文件戳缓存）+
/// 冻结令牌；**不**起 `E3dModelService`——那一步要 `DirectSchema::open_from_env()` 整套装 schema，
/// 是重建那一侧的事（[`load_room_groups_from_files`] 自己 `from_frozen_sources`）。会话取法与
pub(crate) async fn latest_frozen_sources() -> anyhow::Result<FrozenDesignSources> {
    let option = aios_core::get_db_option();
    let membership =
        crate::data_interface::mdb_membership::get(&option.project_name, &option.mdb_name)
            .map(Ok)
            .unwrap_or_else(|| {
                crate::data_interface::mdb_membership::resolve(
                    option,
                    &option.project_name,
                    &option.mdb_name,
                )
                .map(crate::data_interface::mdb_membership::install)
            })?;
    let missing_design = membership.missing_design_files();
    let (pins, _) = crate::fast_model::e3d_model_service::current_mdb_sources()?;
    let desi_pins: Vec<_> = pins
        .into_iter()
        .filter(|pin| pin.db_type.eq_ignore_ascii_case("DESI"))
        .collect();
    let capture_tasks = desi_pins.into_iter().map(|pin| {
        crate::data_interface::increment_manager::remote_io(move || {
            let sesno = match pin.sesno {
                Some(sesno) => sesno,
                None => {
                    crate::data_interface::model_source::latest_source_version_of_file(
                        pin.dbnum as u32,
                        &pin.db_type,
                        &pin.file,
                    )?
                    .sesno
                }
            };
            crate::data_interface::frozen_source::FrozenSource::capture_at(&pin.file, sesno)
        })
    });
    let mut sources = futures::future::try_join_all(capture_tasks).await?;
    sources.sort_by_key(|source| source.dbnum());
    let tokens = sources
        .iter()
        .map(|source| source.commit_token_json())
        .collect::<anyhow::Result<Vec<_>>>()?;
    let composite = crate::data_interface::digest::digest(&serde_json::to_vec(&tokens)?);
    Ok(FrozenDesignSources {
        composite,
        tokens,
        sources,
        missing_design,
    })
}

#[derive(Clone)]
struct PendingTopologyMiss {
    index: usize,
    dbnum: u32,
    sesno: u32,
    source: crate::data_interface::frozen_source::FrozenSource,
    file_token: String,
    key: (u32, u32, String, RoomHierarchy),
    artifact_key: String,
}

/// 逐文件取分组：进程内缓存 → 盘上工件 → 都没有的交给 `build_misses` 重扫设计文件，重扫结果写回这两处。
/// `policy` 为「全部重新生成」（重新初始化房间模型，Spec 036）时前两步**不读**，每个文件都重扫；写回照旧，
async fn load_topology_groups_with_cache<F, Fut>(
    sources: &[crate::data_interface::frozen_source::FrozenSource],
    composite: &str,
    hierarchy: RoomHierarchy,
    cache_dir: &Path,
    cache: &GroupCache,
    policy: crate::fast_model::room_load::RoomLoadPolicy,
    mut build_misses: F,
) -> anyhow::Result<(
    Vec<(u32, Vec<RoomGroup>)>,
    crate::fast_model::room_load::GroupLoadCounts,
)>
where
    F: FnMut(Vec<PendingTopologyMiss>) -> Fut,
    Fut: std::future::Future<
            Output = anyhow::Result<
                Vec<(
                    usize,
                    u32,
                    u32,
                    String,
                    (u32, u32, String, RoomHierarchy),
                    String,
                    Vec<RoomGroup>,
                    u128,
                )>,
            >,
        >,
{
    let total = sources.len();
    crate::fast_model::room_resident::note_source_files_total(total);
    let mut slots: Vec<Option<(u32, Vec<RoomGroup>)>> = vec![None; total];
    let mut misses = Vec::new();
    let mut counts = crate::fast_model::room_load::GroupLoadCounts::default();

    for (index, source) in sources.iter().enumerate() {
        let started = std::time::Instant::now();
        let dbnum = source.dbnum() as u32;
        let sesno = source.target_sesno();
        let file_token = source.commit_token_json()?;
        let key = (dbnum, sesno, composite.to_string(), hierarchy.clone());
        let artifact_key = format!("room-groups-v2:{dbnum}:{sesno}:{file_token}:{hierarchy:?}");
        // 全部重新生成：进程内缓存与盘上工件都不读，这个文件直接去重扫（写回照旧）。
        let hit = if policy.reads_cache() {
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cached_groups_in(
                &mut guard,
                key.clone(),
                &file_token,
                |c, ident, file_key, token, groups| {
                    insert_groups(c, ident, file_key, token, groups);
                },
            )
        } else {
            None
        };
        if let Some(cached) = hit {
            println!(
                "[ams-phase] phase=room_topology dbnum={dbnum} sesno={sesno} cached=true groups={} elapsed_ms={}",
                cached.len(),
                started.elapsed().as_millis()
            );
            slots[index] = Some((dbnum, cached.as_ref().clone()));
            counts.from_cache += 1;
            crate::fast_model::room_resident::note_source_file_done();
            continue;
        }
        let stored = if policy.reads_cache() {
            crate::fast_model::model_artifact::load_value::<Vec<RoomGroup>>(
                cache_dir,
                &artifact_key,
            )
        } else {
            None
        };
        if let Some(groups) = stored {
            let groups = Arc::new(groups);
            {
                let mut guard = cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                insert_groups(
                    &mut guard,
                    (key.2, key.3),
                    (key.0, key.1),
                    file_token,
                    groups.clone(),
                );
            }
            println!(
                "[ams-phase] phase=room_topology dbnum={dbnum} sesno={sesno} cached=true groups={} elapsed_ms={}",
                groups.len(),
                started.elapsed().as_millis()
            );
            slots[index] = Some((dbnum, groups.as_ref().clone()));
            counts.from_cache += 1;
            crate::fast_model::room_resident::note_source_file_done();
            continue;
        }
        misses.push(PendingTopologyMiss {
            index,
            dbnum,
            sesno,
            source: source.clone(),
            file_token,
            key,
            artifact_key,
        });
    }

    if !misses.is_empty() {
        let built = build_misses(misses).await?;
        for (index, dbnum, sesno, file_token, key, artifact_key, fresh, elapsed_ms) in built {
            let slot = slots.get_mut(index).with_context(|| {
                format!("room topology slot {index} out of bounds (total {total})")
            })?;
            anyhow::ensure!(slot.is_none(), "duplicate room topology slot {index}");
            crate::fast_model::model_artifact::store_value(cache_dir, &artifact_key, &fresh)?;
            let fresh = Arc::new(fresh);
            {
                let mut guard = cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                insert_groups(
                    &mut guard,
                    (key.2, key.3),
                    (key.0, key.1),
                    file_token,
                    fresh.clone(),
                );
            }
            println!(
                "[ams-phase] phase=room_topology dbnum={dbnum} sesno={sesno} groups={} elapsed_ms={}",
                fresh.len(),
                elapsed_ms
            );
            *slot = Some((dbnum, fresh.as_ref().clone()));
            counts.rescanned += 1;
            crate::fast_model::room_resident::note_source_file_done();
        }
    }
    let by_file = slots
        .into_iter()
        .enumerate()
        .map(|(index, slot)| {
            slot.with_context(|| format!("room topology slot {index} missing after load"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    Ok((by_file, counts))
}

/// [`load_room_panel_map_from_files`] 的下半截：当前 MDB 全部设计库文件的**原始**分组
/// （未过关键字，**按文件 dbnum 分好**）、各 DESI 的冻结令牌（按 dbnum 序），以及这组文件
/// 版本的规范摘要（令牌 JSON 序列化再摘要）。常驻房间模型（`room_resident`）的读透侧以那个
/// 摘要为换代键、以令牌写启动参照、以分组算拓扑摘要，并按文件 dbnum 给「无几何按库」点名。
/// `policy`：启动与开工前对齐读分组缓存；重新初始化房间模型全部重扫设计文件（Spec 036）。
pub async fn load_room_groups_from_files(
    hierarchy: RoomHierarchy,
    policy: crate::fast_model::room_load::RoomLoadPolicy,
) -> anyhow::Result<RoomGroupsFromFiles> {
    let frozen = latest_frozen_sources().await?;
    let FrozenDesignSources {
        composite,
        tokens,
        sources,
        missing_design,
    } = frozen;
    let cache_dir = crate::options::meshes_dir().join("room-input-cache");
    let hierarchy_for_misses = hierarchy.clone();
    let (by_file, counts) = load_topology_groups_with_cache(
        &sources,
        &composite,
        hierarchy,
        &cache_dir,
        group_cache(),
        policy,
        |misses| {
            let hierarchy = hierarchy_for_misses.clone();
            async move {
            let missed_sources: Vec<_> = misses.iter().map(|m| m.source.clone()).collect();
            let service =
                crate::fast_model::e3d_model_service::E3dModelService::from_frozen_sources(
                    &missed_sources,
                    true,
                )
                .await?;
            let set = tokio::task::spawn_blocking(move || service.build_topology_set())
                .await
                .map_err(|error| anyhow::anyhow!("room topology build_topology_set failed: {error}"))??;
            let tasks = misses.into_iter().map(|miss| {
                let set = Arc::clone(&set);
                let hierarchy = hierarchy.clone();
                crate::data_interface::increment_manager::remote_io(move || {
                    let started = std::time::Instant::now();
                    let file = miss.source.path().to_path_buf();
                    let dbnum = miss.dbnum;
                    let sesno = miss.sesno;
                    let index =
                        crate::fast_model::e3d_model_service::scan_index_cached(
                            &file,
                            Some(sesno),
                        )
                        .with_context(|| {
                            format!("scan index of {} at {sesno}", file.display())
                        })?;
                    let collect = || -> anyhow::Result<Vec<RoomGroup>> {
                        if index.owners.len() < ROOM_COLLECT_PARALLEL_MIN_ELEMENTS {
                            return room_groups_from_file_parallel(
                                &set,
                                &file,
                                sesno,
                                miss.source.db_type(),
                                &index,
                                hierarchy.clone(),
                            );
                        }
                        let bounded = room_groups_from_file_bounded(
                            &set,
                            &file,
                            sesno,
                            miss.source.db_type(),
                            &index,
                            hierarchy.clone(),
                        )?;
                        if !room_collect_parity_enabled() {
                            return Ok(bounded);
                        }
                        let full = room_groups_from_file_parallel(
                            &set,
                            &file,
                            sesno,
                            miss.source.db_type(),
                            &index,
                            hierarchy.clone(),
                        )?;
                        // 组序本来就不同（refno 序 vs DFS 序），按房间号排序比；
                        let normalized = |groups: &[RoomGroup]| {
                            let mut rows: Vec<_> = groups
                                .iter()
                                .map(|group| {
                                    (
                                        group.room.to_string(),
                                        group.name.clone(),
                                        group
                                            .panels
                                            .iter()
                                            .map(|panel| panel.to_string())
                                            .collect::<Vec<_>>(),
                                    )
                                })
                                .collect();
                            rows.sort();
                            rows
                        };
                        if normalized(&bounded) != normalized(&full) {
                            eprintln!(
                                "[room-topology] 有界收组对拍不一致 dbnum={} sesno={} bounded={} full={}——以全量收组为准",
                                miss.dbnum,
                                sesno,
                                bounded.len(),
                                full.len()
                            );
                            return Ok(full);
                        }
                        Ok(bounded)
                    };
                    let fresh = collect().with_context(|| {
                        format!("collect room groups of {} at {sesno}", file.display())
                    })?;
                    miss.source.reopen_verified()?;
                    Ok::<_, anyhow::Error>((
                        miss.index,
                        dbnum,
                        sesno,
                        miss.file_token,
                        miss.key,
                        miss.artifact_key,
                        fresh,
                        started.elapsed().as_millis(),
                    ))
                })
            });
            futures::future::try_join_all(tasks).await
            }
        },
    )
    .await?;
    Ok(RoomGroupsFromFiles {
        composite,
        tokens,
        by_file,
        missing_design,
        counts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::room_model::match_room_name_hd;
    use aios_core::RefU64;
    use std::cell::Cell;

    fn r(id: u32) -> RefnoEnum {
        RefnoEnum::from(RefU64::from_two_nums(24384, id))
    }

    /// 里按清单键选拓扑；文件侧分组仍按文件分好（`by_file` 的 dbnum 是**文件**库号）。
    #[test]
    fn room_topology_has_no_published_view_and_never_queries_the_database() {
        let source = include_str!("room_topology.rs");
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        for needle in [
            "SUL_DB",
            ".query(",
            "manifest_key",
            "PUBLISHED_TOPOLOGY_TABLE",
            "load_published_topology_groups_on",
            "load_room_panel_map_from_published_files",
            "stage_candidate_room_topology",
            "ensure_published_room_topology",
            "render_stage_published_room_topology",
        ] {
            assert!(
                !production.contains(needle),
                "room_topology.rs 生产路径不该再出现 `{needle}`"
            );
        }
        let first = vec![RoomGroup {
            room: r(1),
            name: "/AREA-R001".into(),
            panels: vec![r(2)],
        }];
        let second = vec![RoomGroup {
            room: r(3),
            name: "/AREA-R002".into(),
            panels: vec![r(4)],
        }];
        assert_eq!(
            flatten_groups_by_file(vec![(8000, first.clone()), (8001, second.clone())]),
            [first, second].concat()
        );
    }

    struct Tree {
        nodes: HashMap<RefnoEnum, SubtreeElement>,
        lookups: Cell<usize>,
    }

    impl Tree {
        fn new(spec: &[(u32, &str, &str, &[u32])]) -> Self {
            let nodes = spec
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
                .collect();
            Self { nodes, lookups: Cell::new(0), }
        }

        fn lookup(&self, refno: RefnoEnum) -> anyhow::Result<SubtreeElement> {
            self.lookups.set(self.lookups.get() + 1);
            self.nodes
                .get(&refno)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no element {refno}"))
        }
    }

    /// hd：FRMW 的直接 PANE 子、任何中间 noun 下的 PANE 孙都算；曾孙不算；没关键字的
    #[test]
    fn hd_rooms_collect_child_and_grandchild_panels_through_any_intermediate() {
        let tree = Tree::new(&[
            (1, "WORL", "/*", &[2]),
            (2, "SITE", "/S", &[3, 20]),
            (3, "ZONE", "/Z", &[4]),
            (4, "STRU", "/1RX", &[5, 15]),
            (5, "FRMW", "/1RX-RM03-R301", &[6, 7, 9, 11]),
            (6, "PANE", "/P1", &[]),
            (7, "CWALL", "/W1", &[8]),
            (8, "PANE", "/P2", &[]),
            (9, "SCTN", "/C1", &[10]),
            (10, "PANE", "/P3", &[]),
            (11, "CFLOOR", "/F1", &[12]),
            (12, "GWALL", "/G1", &[13]),
            (13, "PANE", "/P4-too-deep", &[]),
            (15, "FRMW", "/1RX-STRU-F001", &[16]),
            (16, "PANE", "/P5", &[]),
            (20, "ZONE", "/Z2", &[21]),
            (21, "FRMW", "/2RX-RM01-R101", &[22]),
            (22, "PANE", "/P6", &[]),
        ]);
        let groups =
            collect_room_groups(&[r(1)], RoomHierarchy::Hd, |refno| tree.lookup(refno)).unwrap();
        assert_eq!(
            groups,
            vec![
                RoomGroup {
                    room: r(5),
                    name: "/1RX-RM03-R301".into(),
                    panels: vec![r(6), r(8), r(10)],
                },
                RoomGroup {
                    room: r(15),
                    name: "/1RX-STRU-F001".into(),
                    panels: vec![r(16)],
                },
                RoomGroup {
                    room: r(21),
                    name: "/2RX-RM01-R101".into(),
                    panels: vec![r(22)],
                },
            ]
        );
        assert_eq!(tree.lookups.get(), tree.nodes.len(), "每个元素恰一次 lookup");
    }

    /// hh：SBFR 只收直接子 PANE。
    #[test]
    fn hh_rooms_take_only_direct_panels() {
        let tree = Tree::new(&[
            (1, "WORL", "/*", &[2]),
            (2, "SBFR", "/A-RM-R201", &[3, 4]),
            (3, "PANE", "/P1", &[]),
            (4, "CWALL", "/W", &[5]),
            (5, "PANE", "/P2", &[]),
        ]);
        let groups =
            collect_room_groups(&[r(1)], RoomHierarchy::Hh, |refno| tree.lookup(refno)).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].panels, vec![r(3)]);
    }

    #[test]
    fn cycles_duplicates_and_dangling_members_are_tolerated() {
        let tree = Tree::new(&[
            (1, "WORL", "/*", &[2, 2]),
            (2, "FRMW", "/X-RM-R001", &[3, 3, 1, 99]),
            (3, "PANE", "/P", &[2]),
        ]);
        let groups = collect_room_groups(&[r(1)], RoomHierarchy::Hd, |refno| {
            if refno == r(99) {
                return Err(anyhow::anyhow!("dangling"));
            }
            tree.lookup(refno)
        });
        assert!(groups.is_err());

        let tree = Tree::new(&[
            (1, "WORL", "/*", &[2, 2]),
            (2, "FRMW", "/X-RM-R001", &[3, 3, 1]),
            (3, "PANE", "/P", &[2]),
        ]);
        let groups =
            collect_room_groups(&[r(1)], RoomHierarchy::Hd, |refno| tree.lookup(refno)).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].panels, vec![r(3)]);
        assert_eq!(tree.lookups.get(), 3);
    }

    /// 关键字过滤与房间号：`-RM` 命中的才算，房间号是 NAME 按 `-` 切的最后一段；空关键字
    #[test]
    fn keyword_filter_room_number_and_naming_validation_follow_the_sql_semantics() {
        let groups = vec![
            RoomGroup {
                room: r(5),
                name: "/1RX-RM03-R301".into(),
                panels: vec![r(6), r(8)],
            },
            RoomGroup {
                room: r(15),
                name: "/1RX-STRU-F001".into(),
                panels: vec![r(16)],
            },
            RoomGroup {
                room: r(21),
                name: "/2RX-RM01-LOBBY".into(),
                panels: vec![r(22)],
            },
        ];
        let filtered = room_panel_groups(&groups, &["-RM".to_string()]);
        assert_eq!(filtered, vec![(r(5), "R301".to_string(), vec![r(6), r(8)]), (r(21), "LOBBY".to_string(), vec![r(22)]),]);
        assert!(room_panel_groups(&groups, &[String::new()]).is_empty());
        assert!(room_panel_groups(&groups, &[]).is_empty());

        let map = room_panel_map_from_groups(filtered, match_room_name_hd);
        assert_eq!(map.rooms.len(), 1, "LOBBY 不满足 ^[A-Z]\\d{{3}}$");
        assert_eq!(map.rooms[0].room_num, "R301");
        assert_eq!(map.rooms[0].panels, vec![r(6), r(8)]);
        assert_eq!(
            map.all_panels,
            [r(6), r(8), r(22)].into_iter().collect::<HashSet<_>>(),
            "命名不合规房间的面板也要进排除集"
        );
    }

    /// 不得直接读 noun 表；legacy 的 `load_room_panel_groups` 与 `direct_read_mode` 那道门
    #[test]
    fn room_model_routes_both_topology_entries_to_file_topology() {
        let source = include_str!("room_model.rs");
        let load = source
            .split_once("pub async fn load_room_panel_map(")
            .expect("load_room_panel_map")
            .1
            .split_once("pub async fn load_room_panel_map_from_pe(")
            .expect("load_room_panel_map end")
            .0;
        assert!(load.contains("load_room_panel_groups_by_mode("), "{load}");
        assert!(!load.contains("load_room_panel_groups(&"), "{load}");

        let build = source
            .split_once("async fn build_room_panels_relate_common<F>(")
            .expect("build_room_panels_relate_common")
            .1
            .split_once("async fn load_room_panel_groups_by_mode<F>(")
            .expect("build_room_panels_relate_common end")
            .0;
        assert!(build.contains("load_room_panel_groups_by_mode("), "{build}");
        assert!(
            !build.contains("load_room_panel_groups(room_key_word"),
            "{build}"
        );
        let by_mode = source
            .split_once("async fn load_room_panel_groups_by_mode<F>(")
            .expect("load_room_panel_groups_by_mode")
            .1
            .split_once("pub(crate) fn room_panel_map_from_groups<F>(")
            .expect("by_mode end").0;
        assert!(
            by_mode.contains("load_room_panel_map_from_files("),
            "实时文件来源必须存在: {by_mode}"
        );
        for forbidden in [
            concat!("direct_read", "_mode"),
            concat!("load_room_panel", "_groups("),
            "active_data_db()",
            concat!("load_room_panel_map_from_", "published_files("),
            concat!("published_", "file_inputs"),
        ] {
            assert!(!by_mode.contains(forbidden), "legacy 读路由不许回来（{forbidden}）: {by_mode}");
        }
        assert!(
            !source.contains(concat!("async fn load_room_panel", "_groups<F>(")),
            "legacy 的 load_room_panel_groups 已随 S4 退役，不许回来"
        );
    }

    fn group_cache_test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[test]
    fn the_group_cache_keeps_only_two_generations() {
        let _serial = group_cache_test_guard();
        let tag = format!("gen-cache-{:?}", std::thread::current().id());
        let key = |era: u32| (77, era, format!("{tag}-{era}"), RoomHierarchy::Hd);
        let token = |era: u32| format!("{tag}-token-{era}");
        let groups = |era: u32| {
            Arc::new(vec![RoomGroup {
                room: r(era),
                name: format!("/1RX-RM03-R30{era}"),
                panels: vec![r(era + 100)],
            }])
        };
        for era in 1..=2 {
            remember_groups(key(era), token(era), groups(era));
        }
        assert_eq!(cached_groups(key(1), &token(1)), Some(groups(1)), "两代之内必须还在");
        assert_eq!(cached_groups(key(2), &token(2)), Some(groups(2)));

        remember_groups(key(3), token(3), groups(3));
        assert_eq!(
            cached_groups(key(1), &token(1)),
            None,
            "第三代进来，第一代必须出局"
        );
        assert_eq!(cached_groups(key(2), &token(2)), Some(groups(2)));
        assert_eq!(cached_groups(key(3), &token(3)), Some(groups(3)));

        let sibling = (78, 3, format!("{tag}-3"), RoomHierarchy::Hd);
        remember_groups(sibling.clone(), token(4), groups(4));
        assert_eq!(cached_groups(key(2), &token(2)), Some(groups(2)), "并入不该顶掉上一代");
        assert_eq!(cached_groups(key(3), &token(3)), Some(groups(3)));
        assert_eq!(cached_groups(sibling, &token(4)), Some(groups(4)));
    }

    /// 重新初始化房间模型的进程内清理（Spec 036 FR-003）：清过之后两代都不在，原先命中的文件（同号、同令牌）也命中不了；
    #[test]
    fn clearing_the_group_cache_drops_both_generations() {
        let _serial = group_cache_test_guard();
        let tag = format!("clear-cache-{:?}", std::thread::current().id());
        let key = |era: u32| (79, era, format!("{tag}-{era}"), RoomHierarchy::Hd);
        let token = |era: u32| format!("{tag}-token-{era}");
        let groups = |era: u32| {
            Arc::new(vec![RoomGroup {
                room: r(era),
                name: format!("/1RX-RM03-R30{era}"),
                panels: vec![r(era + 100)],
            }])
        };
        for era in 1..=2 {
            remember_groups(key(era), token(era), groups(era));
        }
        assert_eq!(cached_groups(key(1), &token(1)), Some(groups(1)), "control: 清之前两代都在");
        assert_eq!(cached_groups(key(2), &token(2)), Some(groups(2)));

        assert_eq!(clear_group_cache(), 2, "两代都放掉");
        assert_eq!(cached_groups(key(1), &token(1)), None);
        assert_eq!(cached_groups(key(2), &token(2)), None);
        assert_eq!(clear_group_cache(), 0, "已经空了再清是 0");

        remember_groups(key(3), token(3), groups(3));
        assert_eq!(cached_groups(key(3), &token(3)), Some(groups(3)), "清过之后照常能记、能命中");
    }

    /// （同 dbnum / sesno / 令牌）必须直接从旧代命中并被提进新代——连续两次换代命中也
    #[test]
    fn unchanged_files_are_promoted_across_generations_and_survive_two_swaps() {
        let _serial = group_cache_test_guard();
        let tag = format!("promote-{:?}", std::thread::current().id());
        let composite = |era: u32| format!("{tag}-era-{era}");
        // (dbnum=91, sesno=5) 三代之间都没变，令牌也不变。
        let key = |era: u32| (91, 5, composite(era), RoomHierarchy::Hd);
        let token = format!("{tag}-token");
        let groups = Arc::new(vec![RoomGroup {
            room: r(9),
            name: "/1RX-RM03-R309".into(),
            panels: vec![r(109)],
        }]);

        remember_groups(key(1), token.clone(), groups.clone());
        assert_eq!(cached_groups(key(2), &token), Some(groups.clone()), "第一次换代：代键变了、文件没变，必须跨代命中（而不是重解析）");
        remember_groups(
            (92, 1, composite(2), RoomHierarchy::Hd),
            format!("{tag}-other"),
            groups.clone(),
        );
        assert_eq!(cached_groups(key(3), &token), Some(groups.clone()), "第二次换代：命中必须跟着代走，不得随最老一代出局");
        assert_eq!(
            cached_groups(key(3), &format!("{tag}-swapped")),
            None,
            "同号换文件（令牌不同）不得跨代借用旧产物"
        );
        assert_eq!(
            cached_groups((91, 5, composite(4), RoomHierarchy::Hh), &token),
            None,
            "层级不同分组口径不同，不得跨代借用"
        );
    }

    #[test]
    fn the_group_cache_has_an_eviction_bound() {
        let source = include_str!("room_topology.rs")
            .replace("\r\n", "\n")
            .split_once("#[cfg(test)]\nmod tests {")
            .expect("测试跟在生产代码后面").0.to_string();
        assert!(
            source.contains("const GROUP_CACHE_GENERATIONS: usize = 2;"),
            "分组缓存的代数上限必须是 2（与 ResidentRooms 同口径）"
        );
        let insert = source
            .split_once("fn insert_groups(")
            .expect("insert_groups 必须存在（remember 与 Q16 提升共用的唯一写入口）")
            .1
            .split_once("\n}\n")
            .expect("函数体必须闭合").0;
        assert!(
            insert.contains("while cache.len() > GROUP_CACHE_GENERATIONS")
                && insert.contains("cache.pop_front()"),
            "写入之后必须淘汰超出上限的老代: {insert}"
        );
        for writer in [
            "fn remember_groups(",
            "fn cached_groups(",
            "async fn load_topology_groups_with_cache<",
        ] {
            let body = source
                .split_once(writer)
                .expect("写入方必须存在")
                .1
                .split_once("\n}\n")
                .expect("函数体必须闭合").0;
            assert!(
                (body.contains("insert_groups(") || body.contains("cached_groups_in("))
                    && !body.contains("push_back"),
                "{writer} 必须经 insert_groups 写入，不得自带第二条写入路径"
            );
        }
        assert_eq!(
            source.matches("push_back(").count(),
            1,
            "room_topology.rs 只许 insert_groups 一处往队列写代"
        );
    }

    /// 回退即红（审核 2026-09-09）：磁盘工件键只认**本文件**的身份（dbnum / sesno / 本文件
    /// 文件的工件全部作废、整份重解析（ams7997 实测 6–7 s / 文件）。
    #[test]
    fn the_room_groups_artifact_is_addressed_by_the_file_not_the_composite() {
        let source = include_str!("room_topology.rs")
            .replace("\r\n", "\n")
            .split_once("#[cfg(test)]\nmod tests {")
            .expect("测试跟在生产代码后面").0.to_string();
        let needle = concat!("room-groups-", "v2:");
        let key_at = source.find(needle).expect("磁盘工件键必须还在（v2）");
        let key_line = source[key_at..]
            .split_once('\n')
            .map(|(line, _)| line)
            .unwrap_or(&source[key_at..]);
        assert!(
            key_line.contains("{file_token}"),
            "工件键必须按本文件令牌寻址: {key_line}"
        );
        assert!(
            !key_line.contains("{composite}"),
            "工件键不许把 composite 编回去: {key_line}"
        );
    }

    #[tokio::test]
    async fn parallel_topology_loader_preserves_order_handles_partial_hits_and_propagates_errors() {
        use crate::data_interface::frozen_source::FrozenSource;
        use crate::fast_model::room_load::{GroupLoadCounts, RoomLoadPolicy};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _serial = group_cache_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let tag = format!("par-topo-{:?}", std::thread::current().id());
        let composite = format!("{tag}-composite");
        let sources = vec![
            FrozenSource::synthetic(r"C:\fixture\ams7001_0001", 7001, "DESI", 10),
            FrozenSource::synthetic(r"C:\fixture\ams7002_0001", 7002, "DESI", 20),
            FrozenSource::synthetic(r"C:\fixture\ams7003_0001", 7003, "DESI", 30),
        ];
        let token_7001 = sources[0].commit_token_json().unwrap();
        let cached_7001 = vec![RoomGroup {
            room: r(1),
            name: "/1RX-RM01-R101".into(),
            panels: vec![r(11)],
        }];
        let artifact_7001 = format!(
            "room-groups-v2:7001:10:{token_7001}:{:?}",
            RoomHierarchy::Hd
        );
        crate::fast_model::model_artifact::store_value(dir.path(), &artifact_7001, &cached_7001).unwrap();

        let misses_seen = Arc::new(Mutex::new(Vec::new()));
        let build_calls = Arc::new(AtomicUsize::new(0));
        let misses_seen_ref = Arc::clone(&misses_seen);
        let build_calls_ref = Arc::clone(&build_calls);

        let local_cache: GroupCache = Mutex::new(VecDeque::new());

        let (result, counts) = load_topology_groups_with_cache(
            &sources,
            &composite,
            RoomHierarchy::Hd,
            dir.path(),
            &local_cache,
            RoomLoadPolicy::Reuse,
            move |misses| {
                let misses_seen_ref = Arc::clone(&misses_seen_ref);
                let build_calls_ref = Arc::clone(&build_calls_ref);
                async move {
                    build_calls_ref.fetch_add(1, Ordering::SeqCst);
                    misses_seen_ref
                        .lock()
                        .unwrap()
                        .extend(misses.iter().map(|m| m.dbnum));
                    // Return in reverse order to verify slot-index deterministic ordering.
                    let mut out = Vec::new();
                    for miss in misses.into_iter().rev() {
                        let id_base = miss.dbnum - 7000;
                        let groups = vec![RoomGroup {
                            room: r(id_base),
                            name: format!("/1RX-RM01-R10{id_base}"),
                            panels: vec![r(id_base + 10)],
                        }];
                        out.push((
                            miss.index,
                            miss.dbnum,
                            miss.sesno,
                            miss.file_token,
                            miss.key,
                            miss.artifact_key,
                            groups,
                            1,
                        ));
                    }
                    Ok(out)
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(build_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*misses_seen.lock().unwrap(), vec![7002, 7003]);
        assert_eq!(
            counts,
            GroupLoadCounts { from_cache: 1, rescanned: 2, },
            "7001 读的盘上工件，另两个重扫"
        );
        assert_eq!(
            result
                .iter()
                .map(|(dbnum, groups)| (*dbnum, groups[0].name.clone()))
                .collect::<Vec<_>>(),
            vec![
                (7001, "/1RX-RM01-R101".to_string()),
                (7002, "/1RX-RM01-R102".to_string()),
                (7003, "/1RX-RM01-R103".to_string()),
            ]
        );

        // Second call under same composite hits 100% cache and skips miss builder altogether.
        let build_calls_2 = Arc::new(AtomicUsize::new(0));
        let build_calls_2_ref = Arc::clone(&build_calls_2);
        let (second, second_counts) = load_topology_groups_with_cache(
            &sources,
            &composite,
            RoomHierarchy::Hd,
            dir.path(),
            &local_cache,
            RoomLoadPolicy::Reuse,
            move |_| {
                let build_calls_2_ref = Arc::clone(&build_calls_2_ref);
                async move {
                    build_calls_2_ref.fetch_add(1, Ordering::SeqCst);
                    Ok(Vec::new())
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(build_calls_2.load(Ordering::SeqCst), 0);
        assert_eq!(second, result);
        assert_eq!(
            second_counts,
            GroupLoadCounts { from_cache: 3, rescanned: 0, }
        );
        let composite_err = format!("{tag}-err");
        let dir_err = tempfile::tempdir().unwrap();
        let err_cache: GroupCache = Mutex::new(VecDeque::new());
        let err = load_topology_groups_with_cache(
            &sources,
            &composite_err,
            RoomHierarchy::Hd,
            dir_err.path(),
            &err_cache,
            RoomLoadPolicy::Reuse,
            |_| async move { anyhow::bail!("injected topology miss failure") },
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("injected topology miss failure"));
    }

    #[tokio::test]
    async fn regenerate_rescans_every_file_and_leaves_both_caches_holding_the_fresh_groups() {
        use crate::data_interface::frozen_source::FrozenSource;
        use crate::fast_model::room_load::{GroupLoadCounts, RoomLoadPolicy};
        use std::sync::atomic::{AtomicUsize, Ordering};
        type Built = Vec<(
            usize,
            u32,
            u32,
            String,
            (u32, u32, String, RoomHierarchy),
            String,
            Vec<RoomGroup>,
            u128,
        )>;
        fn rescan(misses: Vec<PendingTopologyMiss>) -> Built {
            misses
                .into_iter()
                .map(|miss| {
                    let id = miss.dbnum - 7000;
                    (
                        miss.index,
                        miss.dbnum,
                        miss.sesno,
                        miss.file_token,
                        miss.key,
                        miss.artifact_key,
                        vec![RoomGroup {
                            room: r(id),
                            name: format!("/FRESH-RM01-R10{id}"),
                            panels: vec![r(id + 10)],
                        }],
                        1,
                    )
                })
                .collect()
        }
        fn names(by_file: &[(u32, Vec<RoomGroup>)]) -> Vec<(u32, String)> {
            by_file
                .iter()
                .map(|(dbnum, groups)| (*dbnum, groups[0].name.clone()))
                .collect()
        }
        fn artifact_key(source: &FrozenSource) -> String {
            format!(
                "room-groups-v2:{}:{}:{}:{:?}",
                source.dbnum(),
                source.target_sesno(),
                source.commit_token_json().unwrap(),
                RoomHierarchy::Hd
            )
        }
        let _serial = group_cache_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let composite = format!("regen-topo-{:?}", std::thread::current().id());
        let sources = vec![
            FrozenSource::synthetic(r"C:\fixture\ams7001_0001", 7001, "DESI", 10),
            FrozenSource::synthetic(r"C:\fixture\ams7002_0001", 7002, "DESI", 20),
        ];
        let stale = |id: u32| {
            vec![RoomGroup {
                room: r(id),
                name: format!("/STALE-RM01-R10{id}"),
                panels: vec![r(id + 10)],
            }]
        };
        let cache: GroupCache = Mutex::new(VecDeque::new());
        insert_groups(
            &mut cache.lock().unwrap(),
            (composite.clone(), RoomHierarchy::Hd),
            (7001, 10),
            sources[0].commit_token_json().unwrap(),
            Arc::new(stale(1)),
        );
        crate::fast_model::model_artifact::store_value(
            dir.path(),
            &artifact_key(&sources[1]),
            &stale(2),
        )
        .unwrap();
        let fresh = vec![
            (7001, "/FRESH-RM01-R101".to_string()),
            (7002, "/FRESH-RM01-R102".to_string()),
        ];

        let rescans = Arc::new(AtomicUsize::new(0));

        let counter = Arc::clone(&rescans);
        let (stale_hit, counts) = load_topology_groups_with_cache(
            &sources,
            &composite,
            RoomHierarchy::Hd,
            dir.path(),
            &cache,
            RoomLoadPolicy::Reuse,
            move |misses| {
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(misses.len(), Ordering::SeqCst);
                    Ok(rescan(misses))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(rescans.load(Ordering::SeqCst), 0, "夹具：两份旧结果都能被命中");
        assert_eq!(
            counts,
            GroupLoadCounts { from_cache: 2, rescanned: 0, }
        );
        assert_eq!(
            names(&stale_hit),
            vec![
                (7001, "/STALE-RM01-R101".to_string()),
                (7002, "/STALE-RM01-R102".to_string()),
            ]
        );
        let counter = Arc::clone(&rescans);
        let (regenerated, counts) = load_topology_groups_with_cache(
            &sources,
            &composite,
            RoomHierarchy::Hd,
            dir.path(),
            &cache,
            RoomLoadPolicy::Regenerate,
            move |misses| {
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(misses.len(), Ordering::SeqCst);
                    Ok(rescan(misses))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(rescans.load(Ordering::SeqCst), 2, "两处缓存都放着旧结果，照样两个文件都重扫");
        assert_eq!(
            counts,
            GroupLoadCounts { from_cache: 0, rescanned: 2, }
        );
        assert_eq!(names(&regenerated), fresh);
        for source in &sources {
            let stored: Vec<RoomGroup> =
                crate::fast_model::model_artifact::load_value(dir.path(), &artifact_key(source)).expect("重扫结果写回了盘上工件");
            assert!(stored[0].name.starts_with("/FRESH-"), "{stored:?}");
        }
        let counter = Arc::clone(&rescans);
        let (reused, counts) = load_topology_groups_with_cache(
            &sources,
            &composite,
            RoomHierarchy::Hd,
            dir.path(),
            &cache,
            RoomLoadPolicy::Reuse,
            move |misses| {
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(misses.len(), Ordering::SeqCst);
                    Ok(rescan(misses))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(rescans.load(Ordering::SeqCst), 2, "读缓存的这一轮没有重扫");
        assert_eq!(
            counts,
            GroupLoadCounts { from_cache: 2, rescanned: 0, }
        );
        assert_eq!(names(&reused), fresh);

        let cold: GroupCache = Mutex::new(VecDeque::new());
        let counter = Arc::clone(&rescans);
        let (from_disk, counts) = load_topology_groups_with_cache(
            &sources,
            &composite,
            RoomHierarchy::Hd,
            dir.path(),
            &cold,
            RoomLoadPolicy::Reuse,
            move |misses| {
                let counter = Arc::clone(&counter);
                async move {
                    counter.fetch_add(misses.len(), Ordering::SeqCst);
                    Ok(rescan(misses))
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(rescans.load(Ordering::SeqCst), 2, "重启之后也不用重扫");
        assert_eq!(
            counts,
            GroupLoadCounts { from_cache: 2, rescanned: 0, }
        );
        assert_eq!(names(&from_disk), fresh);
    }

    #[test]
    fn group_cache_concurrent_insert_and_lookup_respects_eviction_bound() {
        let _serial = group_cache_test_guard();
        let shared: GroupCache = Mutex::new(VecDeque::new());
        let tag = format!("concurrent-{:?}", std::thread::current().id());
        std::thread::scope(|scope| {
            for worker in 0..8u32 {
                let shared = &shared;
                let tag = &tag;
                scope.spawn(move || {
                    for step in 0..20u32 {
                        let era = (worker + step) % 5;
                        let key = (
                            7000 + worker,
                            step,
                            format!("{tag}-era-{era}"),
                            RoomHierarchy::Hd,
                        );
                        let token = format!("{tag}-tok-{worker}-{step}");
                        let groups = Arc::new(vec![RoomGroup {
                            room: r(worker * 100 + step),
                            name: format!("/1RX-RM01-R{:03}", worker * 10 + (step % 10)),
                            panels: vec![r(worker * 1000 + step)],
                        }]);
                        {
                            let mut guard = shared.lock().unwrap();
                            insert_groups(
                                &mut guard,
                                (key.2.clone(), key.3.clone()),
                                (key.0, key.1),
                                token.clone(),
                                groups.clone(),
                            );
                            assert!(guard.len() <= GROUP_CACHE_GENERATIONS);
                        }
                        let mut guard = shared.lock().unwrap();
                        let got = cached_groups_in(
                            &mut guard,
                            key,
                            &token,
                            |c, ident, file_key, tok, g| {
                                insert_groups(c, ident, file_key, tok, g);
                            },
                        );
                        if let Some(found) = got {
                            assert_eq!(found, groups);
                        }
                        assert!(guard.len() <= GROUP_CACHE_GENERATIONS);
                    }
                });
            }
        });
        let guard = shared.lock().unwrap();
        assert!(guard.len() <= GROUP_CACHE_GENERATIONS);
    }
}
