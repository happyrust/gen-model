//! 层级索引表 `tree_idx`：主键是「从顶到自己」的整型路径，查一个节点的整棵子树走主键区间。
//!
//! 方案在 `docs/plans/2026-12-01-tree-idx-subtree-index-plan.md`。`pe` 与 `pe_owner` 不动，这张表只多存一份
//! 「每个元素在层级里的位置」：
//!
//! ```text
//! tree_idx:[dbnum, 顶层成员, …, 父, 自己]   → { target: pe:⟨ref0_ref1⟩, noun }
//! tree_idx:[7997, SITE, ZONE, EQUI]       一个设备
//! tree_idx:[7997]                         这个库的 WORL
//! ```
//!
//! - 路径是 `[dbnum]` 加上从顶到自己的属主链，每一级是 refno 的打包值 `ref0 * 2^32 + ref1`（`fn::refno_u64` 算的那个数，
//!   模型行 `anc` 里也是它）。「顶」是属主链上最后一个库里有行的元素。顶是 WORL 时它不占一段：dbnum 已经代表它，
//!   它自己的键就是 `[dbnum]`（方案 Q1）。
//! - 不在 WORL 底下的元素照样一个一行：库的元数据元素（MNUM、DBMETA）属主是 `pe:0_0`，它们自己就是顶，键是
//!   `[dbnum, 自己]`，和 WORL 的成员并排（2026-12-02 在 7997 / 1112 / 8000 上实测各有一到三个）。所以
//!   `[dbnum, NONE]..=[dbnum]` 是整个库，比「WORL 的子树」多出这几个；取 WORL 的子树时把它们剔掉（[`subtree_on`]）。
//! - 一个库有两个没删的顶层 WORL 时，两个的键都是 `[dbnum]`。这样的库不建索引（[`IndexRows::extra_worlds`]）。
//! - 第一段的 dbnum 由 refno 自己按位解出（`CONTEXT.md`「RefNo 库归属」），不查表。路径里用 refno 不用成员槽位：
//!   槽位随兄弟的增删整体移位，refno 不变。代价是区间扫出来的顺序不是成员序，要成员序照旧查 `pe_owner`。
//! - 库里的键序是「子孙在前，自己在后」：`[P, NONE]..=[P]` 是子孙加自己，`[P, NONE]..=[P, ..]` 只有子孙。
//!   下界写成 `[P]` 的区间只命中 `[P]` 自己（2026-12-01 在 rocksdb 上实测）。区间只许由 [`subtree_range`] /
//!   [`library_range`] 拼。
//!
//! # 读都分页
//!
//! 一句话读回来的结果不能太大：连接上一帧的上限是 16 MiB，超了连接直接断开。2026-12-02 实测：一句读回 7997 的
//! 17 万行索引行，报 `receiving from an empty and closed channel`；13.8 万行的 1112 过得去。所以这里读 `pe` 行、
//! 读索引行都一页一页读，下一页从上一页最后一个主键接着读，不用 `LIMIT … START …`：这个库上 START 跳过的行照样
//! 要取一遍，17 万行分 9 页要 8.6 秒，按主键接着读是 1.6 秒，和一句读完一样快（实测）。
//!
//! # 索引什么时候能用
//!
//! 第一步不让索引行跟着元素事务写。一个库的水位行每被写一次（[`note_watermark_written`]），后台对账任务就看它一眼：
//! 索引没对到当前的数据水位 `applied_sesno`，就按这个库的 `pe` 行重算一遍、只落差异（[`reconcile_dbnum_on`]），
//! 再把「对到哪个水位」记进 `tree_idx_state:{dbnum}`。一个库对齐了（`aligned_on`）=
//! 状态行在、它的 `sesno` 等于库上的 `applied_sesno`、这个库此刻没有任务在写。读的人先问 [`ready_on`]：
//!
//! - **全部设计库**都对齐了，才用索引（下一节说为什么不能只看要读的那一个库）；
//! - 否则照旧沿 `pe_owner` 走。结果不会错，只是慢。
//!
//! 状态行在四处作废：写数据面的任务开工时（`write_state::render_mark_writing`，第一笔写库之前）、整库清除时
//! （`fast_delete::wipe_dbnum_rows_on`，连索引行一起删）、对账要动索引行时（算出差异之后、第一笔写之前；没有差异就不作废）、
//! 服务停着时用维护工具重放一个已提交的窗口时（`window_repair::repair_committed_window`：它改 `pe` 行而不动水位）。
//! 对账做完要再读一遍水位与写入标记，与开工时一样才写状态行：期间有任务写过这个库，这一遍就不算数，等那个任务收尾时再对。
//!
//! 状态行还记着键是按哪一版规则算的（[`LAYOUT`]）。版本不是现在这一版的状态行当它不在：索引行是旧规则写的，
//! 后台对账会按现在的规则重对一遍。
//!
//! 读的人守同一条纪律（[`subtree_on`]）：读之前、读之后各拍一张全部设计库的状态（`Footing`），两张一样才算数。
//! 大子树是分几句读回来的，中间有任务开工清了索引行、或者对账重写过，读到的就是半截，这样的一遍交回老路。
//!
//! 只给设计库（`DESI`）建：目录库的元素会被别的库的依赖闭包带进来、版本前移，不经过它自己的水位，口径要另定。
//!
//! # 为什么要全部设计库一起看
//!
//! 属主可以跨库：库 B 的元素挂在库 A 的节点底下（`mdb_memory_store` 的骨架就按这个形态设计：`/ALL` 的 SITE 在设计库、
//! WORL 在另一个库）。
//! 键的第一段是元素自己的库号，B 的这些元素落不到 A 那个节点的前缀底下，所以 B 整库不建索引（`IndexRows::foreign_owners`）。
//! 可只停 B 不够：A 自己的索引是好的，按前缀取 A 那个节点的子树却会漏掉 B 的元素，沿 `pe_owner` 走不会漏。
//! 用索引取出来的子树是拿去删模型的，少一个节点就留下一批旧行。
//!
//! 所以读的人不只看要读的那个库：只要有一个设计库没对齐（在写、还没对到水位、或者像 B 这样建不了），
//! 全部设计库的索引都不用。全部对齐说明没有一个设计库的元素挂在别的库底下，每棵子树都在自己库的前缀里。
//! 代价：一个设计库的数据窗口到它对完账之间，别的设计库也走老路；有跨库属主的工程索引一直用不上，
//! 要用上得让键跟着属主链跨库，那是以后的事。
//!
//! 这条只管设计库之间。不是设计库的库不扫，它的元素要是挂在设计库的节点底下，这里发现不了。

use aios_core::rs_surreal::IndexedResultsSerdeExt;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use surrealdb::types::RecordId as Thing;
use surrealdb::{Surreal, engine::any::Any};

use super::dbnum_state::{DbnumState, escape_surql_str};
use super::refno_route::{EXTENTS, word0_of};

/// 索引表。
pub(crate) const TABLE: &str = "tree_idx";
/// 每库一行：索引对到了哪个数据水位。
pub(crate) const STATE_TABLE: &str = "tree_idx_state";
/// 键的规则是第几版，记在状态行里。规则一变（哪些元素占一段、段里放什么）就加一：旧版本的状态行不算数，
/// 后台对账把索引行按新规则重对一遍。1 = WORL 占一段（没有发布过，状态行里没有这一格）；2 = 顶上的 WORL 不占一段。
/// `common.surql` 的 `fn::tree_idx_ready` 里写着同一个数，单测 `the_database_functions_agree_with_the_backend` 钉着两边一致。
pub(crate) const LAYOUT: u32 = 2;
/// 顶上的元素是这个类型时不占一段。
const WORLD: &str = "WORL";

/// 一句写几行索引。一行约 150 字节，1000 行远低于一笔事务的字节上限。
const WRITE_ROWS: usize = 1000;
/// 一页读几行（模块文档「读都分页」）。一行 `pe` 约 80 字节、一行索引约 130 字节，一页两三兆。
const READ_ROWS: usize = 20_000;
/// 按索引取子树时，先只取目标、不带键的那一句最多取几行。一个目标约 25 字节。
const TARGET_ROWS: usize = 100_000;
/// 非 WORL 子树一次读回 `(owner, target, noun)` 的上限；每行约 45 字节，8 万行约 3.6 MB（远低于 16 MiB 帧上限）。
const FAST_NODES_ROWS: usize = 80_000;
/// 一句删几个过期的键。
const DELETE_KEYS: usize = 500;
/// 水位行被写过之后等多久再对账：一次任务收尾会连着写几次水位行，攒成一次。
const SETTLE: Duration = Duration::from_millis(500);

/// refno 的打包值，路径里的一级。
fn packed(refno: RefU64) -> i64 {
    refno.0 as i64
}

fn key_literal(path: &[i64]) -> String {
    path.iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// 一行索引的记录号。
pub(crate) fn record(path: &[i64]) -> String {
    format!("{TABLE}:[{}]", key_literal(path))
}

/// `path` 这个节点连同它的全部子孙（SurrealDB 4.0 按标准数组字典序：自己在前、子孙在后，见模块文档）。
pub(crate) fn subtree_range(path: &[i64]) -> String {
    let head = key_literal(path);
    format!("{TABLE}:[{head}]..=[{head}, ..]")
}

/// 一个库的全部索引行。`[dbnum]` 这个键上没有行，它只当区间的下界。
pub(crate) fn library_range(dbnum: u32) -> String {
    subtree_range(&[i64::from(dbnum)])
}

/// `path` 这棵子树里排在 `after` 这个键后面的那一截（不含 `after` 自己）。分页读时接着上一页用。
fn rest_of_subtree(path: &[i64], after: &[i64]) -> String {
    format!(
        "{TABLE}:[{}]>..=[{}, ..]",
        key_literal(after),
        key_literal(path)
    )
}

/// 一页读满了就还有下一页。
fn is_full(rows: usize, page: usize) -> bool {
    rows >= page.max(1)
}

/// 库里一个元素与层级有关的几格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Element {
    pub refno: RefU64,
    pub owner: Option<RefU64>,
    pub noun: String,
    pub deleted: bool,
}

/// 一个库应有的索引行：键（路径）→ noun。目标元素就是键的最后一段。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct IndexRows {
    pub rows: HashMap<Vec<i64>, IndexRow>,
    /// 属主在别的库里的元素，记它们的属主。有它们的库不建索引：别的库的节点底下挂着这个库的元素，
    /// 按键的前缀取那个节点的子树会漏掉它们。这个库没有状态行，读的人就连别的设计库的索引也不用
    /// （模块文档「为什么要全部设计库一起看」）。
    pub foreign_owners: Vec<RefU64>,
    /// 没删的顶层 WORL 不止一个时，除 refno 最小的那个以外的几个。它们的键都是 `[dbnum]`，只有最小的那个有行。
    /// 有它们的库不建索引。
    pub extra_worlds: Vec<RefU64>,
    /// 属主指着这个库里一行并不存在的元素（空哨兵 `pe:0_0` 不算），这样的元素有几个，墓碑行也算。它们照样有索引行
    /// （从自己起算），但有它们的库不随数据窗口维护索引（[`begin_window_on`]）：那个属主哪天入了库，它们的键要跟着变，
    /// 而它们自己不在窗口的变更名单里。
    pub dangling: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IndexRow {
    pub target: RefU64,
    pub noun: String,
}

/// 从一个库的全部元素算出它应有的索引行。
///
/// - 路径 = `[dbnum]` + 从顶到自己的打包值。往上走属主链，走到库里没有的属主、走到没有属主的元素就到顶；
///   库里没有的属主不占一段。顶是 WORL 时它也不占一段，它自己的键是 `[dbnum]`，它的成员是 `[dbnum, 成员]`。
///   库里没有 WORL 行时成员的键不变。不在 WORL 底下的顶（库的元数据元素、属主那一行不在库里的）自己占一段，
///   键是 `[dbnum, 自己]`。
/// - 已删的元素（墓碑行）不建行；它还在别人的属主链上时照样占一段（顶上的 WORL 删没删都不占）。
/// - 属主在别的库里（库号由属主的 refno 解出）的元素照旧从顶起算，属主记进 `foreign_owners`。
/// - 没删的顶层 WORL 不止一个时只有 refno 最小的那个有行，其余记进 `extra_worlds`。
/// - 属主那一行不在库里的（同一个库的 refno，或者解不出库号）数进 `dangling`。
/// - 属主成环时在环上断开。元素按 refno 排过序再算，结果与传入的顺序无关。
pub(crate) fn index_rows(dbnum: u32, elements: &[Element]) -> IndexRows {
    let mut ordered = elements.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|element| element.refno.0);
    let by_refno = ordered
        .iter()
        .map(|element| (element.refno, *element))
        .collect::<HashMap<_, _>>();
    let top = vec![i64::from(dbnum)];
    let foreign_owners = ordered
        .iter()
        .filter(|element| !element.deleted)
        .filter_map(|element| element.owner)
        .filter(|owner| {
            !by_refno.contains_key(owner)
                && super::refno_route::refno_dbnum(*owner).is_some_and(|other| other != dbnum)
        })
        .collect::<Vec<_>>();
    let dangling = ordered
        .iter()
        .filter_map(|element| element.owner)
        .filter(|owner| {
            !by_refno.contains_key(owner)
                && super::refno_route::refno_dbnum(*owner).is_none_or(|other| other == dbnum)
        })
        .count();

    let mut paths = HashMap::<RefU64, Vec<i64>>::with_capacity(ordered.len());
    for element in &ordered {
        if paths.contains_key(&element.refno) {
            continue;
        }
        // 往上走到一个已经算过路径的祖先，或者走到顶；路上还没算过的节点记在 `pending` 里，回头一起落。
        // 走到了顶时，`pending` 里最后一个就是顶上的元素。
        let mut pending = Vec::new();
        let mut current = element.refno;
        let mut reached_top = true;
        let mut path = loop {
            if let Some(known) = paths.get(&current) {
                reached_top = false;
                break known.clone();
            }
            if pending.contains(&current) {
                break top.clone();
            }
            let Some(node) = by_refno.get(&current) else {
                break top.clone();
            };
            pending.push(current);
            match node.owner {
                Some(owner) if owner != current => current = owner,
                _ => break top.clone(),
            }
        };
        for (above, refno) in pending.into_iter().rev().enumerate() {
            // 顶上的 WORL 不占一段：它的键就是 `[dbnum]`。
            let world_on_top = reached_top && above == 0 && by_refno[&refno].noun == WORLD;
            if !world_on_top {
                path.push(packed(refno));
            }
            paths.insert(refno, path.clone());
        }
    }

    let mut rows = HashMap::with_capacity(ordered.len());
    let mut extra_worlds = Vec::new();
    for element in ordered.iter().filter(|element| !element.deleted) {
        let Some(path) = paths.remove(&element.refno) else {
            continue;
        };
        // 只有顶上的 WORL 的键会相撞（别的键都以元素自己收尾）。按 refno 从小到大走，第一个占住 `[dbnum]`。
        if rows.contains_key(&path) {
            extra_worlds.push(element.refno);
            continue;
        }
        rows.insert(
            path,
            IndexRow {
                target: element.refno,
                noun: element.noun.clone(),
            },
        );
    }
    IndexRows {
        rows,
        foreign_owners,
        extra_worlds,
        dangling,
    }
}

#[derive(Deserialize)]
struct PeRow {
    id: Thing,
    #[serde(default)]
    owner: Option<Thing>,
    #[serde(default)]
    noun: Option<String>,
    #[serde(default)]
    deleted: Option<bool>,
    #[serde(default)]
    dbnum: Option<i64>,
}

#[derive(Deserialize)]
struct CountRow {
    count: usize,
}

/// 当前版本的 `pe` 记录号 → refno；历史版本的行、空哨兵（`pe:0_0`）回 `None`。
fn latest_refno(thing: Thing) -> Option<RefU64> {
    let refno = RefnoEnum::from(thing);
    (refno.is_valid() && refno.is_latest()).then(|| refno.refno())
}

/// 一个 `word0` 的全部 `pe` 行：字符串主键 `{word0}_{ref1}` 的一段。和整库清除圈行用的是同一个写法。
fn pe_segment(word0: u32) -> String {
    super::fast_delete::range_of("pe", &word0.to_string())
}

/// 这个库的 `pe` 行在主键上占的几段，回各段的 `word0`（按 extent 序号升序）。每个 extent 一个 `word0`，一段就是
/// [`pe_segment`]。
///
/// 库里没有「一个库有哪些 `word0`」的登记（Ref0 统计随 ADR-071 D6 退役了），按 `GROUP BY` 现算要把整库的行过一遍
/// （7997 实测 2.9 秒）。这里反过来问：按 extent 序号从小到大一批一批数各段的行数（只数键，17 万行的一段 57 毫秒），
/// 数到的行数加起来等于按 `dbnum` 列数出来的行数就停。见过的库 extent 序号都从 1 起连着排，第一批就够。
///
/// 全部 extent 数完还对不上，回 `None`：有行的 `dbnum` 列和它的 id 对不上，按段读会漏行或者读到别人的行，这个库不建索引。
async fn pe_segments_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<Option<Vec<u32>>> {
    let total = db
        .query(format!(
            "SELECT count() AS count FROM pe WHERE dbnum = {dbnum} GROUP ALL;"
        ))
        .await
        .with_context(|| format!("数 dbnum={dbnum} 的 pe 行没送达"))?
        .check()
        .with_context(|| format!("数 dbnum={dbnum} 的 pe 行失败"))?
        .take_serde::<Vec<CountRow>>(0)
        .with_context(|| format!("解 dbnum={dbnum} 的 pe 行数失败"))?
        .first()
        .map_or(0, |row| row.count);
    let mut segments = Vec::new();
    let mut counted = 0usize;
    let mut from = 0u32;
    let mut batch = 16u32;
    while counted < total && from < EXTENTS {
        let until = (from + batch).min(EXTENTS);
        let word0s = (from..until)
            .map(|extent| word0_of(dbnum, extent))
            .collect::<Vec<_>>();
        let sql = word0s
            .iter()
            .map(|word0| {
                format!(
                    "SELECT count() AS count FROM {} GROUP ALL;",
                    pe_segment(*word0)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut response = db
            .query(sql)
            .await
            .with_context(|| format!("数 dbnum={dbnum} 各段的 pe 行没送达"))?
            .check()
            .with_context(|| format!("数 dbnum={dbnum} 各段的 pe 行失败"))?;
        for (index, word0) in word0s.into_iter().enumerate() {
            let rows = response
                .take_serde::<Vec<CountRow>>(index)
                .with_context(|| format!("解 dbnum={dbnum} 的 pe:{word0}_* 行数失败"))?
                .first()
                .map_or(0, |row| row.count);
            if rows > 0 {
                segments.push(word0);
                counted += rows;
            }
        }
        from = until;
        batch = (batch * 16).min(1024);
    }
    Ok((counted == total).then_some(segments))
}

/// 这个库的全部 `pe` 行（含墓碑行，算路径要用）。按主键一段一段、一页一页读（模块文档「读都分页」）。
/// 回 `None`：这个库的行按段圈不全（[`pe_segments_on`]），或者段里有 `dbnum` 列不是这个库的行。
async fn elements_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<Option<Vec<Element>>> {
    elements_paged_on(db, dbnum, READ_ROWS).await
}

async fn elements_paged_on(
    db: &Surreal<Any>,
    dbnum: u32,
    page: usize,
) -> anyhow::Result<Option<Vec<Element>>> {
    let Some(segments) = pe_segments_on(db, dbnum).await? else {
        return Ok(None);
    };
    let mut elements = Vec::new();
    for word0 in segments {
        let mut after: Option<String> = None;
        loop {
            let from = match &after {
                None => pe_segment(word0),
                Some(last) => format!("pe:{last}>..{word0}_{}", super::fast_delete::RANGE_END),
            };
            let rows: Vec<PeRow> = db
                .query(format!(
                    "SELECT id, owner, noun, deleted, dbnum FROM {from} LIMIT {page};"
                ))
                .await
                .with_context(|| format!("读 dbnum={dbnum} 的 pe 行没送达"))?
                .check()
                .with_context(|| format!("读 dbnum={dbnum} 的 pe 行失败"))?
                .take_serde(0)
                .with_context(|| format!("解 dbnum={dbnum} 的 pe 行失败"))?;
            let more = is_full(rows.len(), page);
            after = rows
                .last()
                .map(|row| aios_core::rs_surreal::record_id_key_to_raw(&row.id.key));
            for row in rows {
                if row.dbnum != Some(i64::from(dbnum)) {
                    return Ok(None);
                }
                let Some(refno) = latest_refno(row.id) else {
                    continue;
                };
                elements.push(Element {
                    refno,
                    owner: row.owner.and_then(latest_refno),
                    noun: row.noun.unwrap_or_default(),
                    deleted: row.deleted.unwrap_or(false),
                });
            }
            if !more {
                break;
            }
        }
    }
    Ok(Some(elements))
}

/// 这个库现有的索引行：键 → noun。一页一页读。
async fn existing_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<HashMap<Vec<i64>, String>> {
    existing_paged_on(db, dbnum, READ_ROWS).await
}

async fn existing_paged_on(
    db: &Surreal<Any>,
    dbnum: u32,
    page: usize,
) -> anyhow::Result<HashMap<Vec<i64>, String>> {
    let top = [i64::from(dbnum)];
    let mut existing = HashMap::new();
    let mut after: Option<Vec<i64>> = None;
    loop {
        let from = match &after {
            None => library_range(dbnum),
            Some(last) => rest_of_subtree(&top, last),
        };
        let rows: Vec<(Vec<i64>, String)> = db
            .query(format!(
                "SELECT VALUE [record::id(id), noun ?? ''] FROM {from} LIMIT {page};"
            ))
            .await
            .with_context(|| format!("读 dbnum={dbnum} 的索引行没送达"))?
            .check()
            .with_context(|| format!("读 dbnum={dbnum} 的索引行失败"))?
            .take(0)
            .with_context(|| format!("解 dbnum={dbnum} 的索引行失败"))?;
        let more = is_full(rows.len(), page);
        after = rows.last().map(|(key, _)| key.clone());
        existing.extend(rows);
        if !more {
            break;
        }
    }
    Ok(existing)
}

fn render_row(path: &[i64], row: &IndexRow) -> String {
    format!(
        "{{ id: [{}], target: {}, noun: '{}' }}",
        key_literal(path),
        row.target.to_pe_key(),
        escape_surql_str(&row.noun)
    )
}

async fn run(db: &Surreal<Any>, sql: String, what: &str) -> anyhow::Result<()> {
    db.query(sql)
        .await
        .with_context(|| format!("{what}没送达"))?
        .check()
        .with_context(|| format!("{what}失败"))?;
    Ok(())
}

/// 整库清除时发的两句：状态行先作废，再删这个库的全部索引行。
pub(crate) fn render_wipe(dbnum: u32) -> Vec<String> {
    vec![
        render_retire_state(dbnum),
        format!("DELETE {} RETURN NONE;", library_range(dbnum)),
    ]
}

/// 作废状态行：从这一句提交起，读的人不再用这个库的索引，直到下一次对账写回来。
pub(crate) fn render_retire_state(dbnum: u32) -> String {
    format!("DELETE {STATE_TABLE}:{dbnum};")
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct IndexState {
    /// 索引对到的数据水位。
    pub sesno: i32,
    pub rows: u64,
}

/// 状态行；没有就是这个库的索引现在不能用。键的规则不是现在这一版的状态行当它不在（[`LAYOUT`]）。
pub(crate) async fn state_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<Option<IndexState>> {
    let response = db
        .query(format!(
            "SELECT sesno, rows FROM {STATE_TABLE}:{dbnum} WHERE layout = {LAYOUT};"
        ))
        .await
        .with_context(|| format!("读 dbnum={dbnum} 的索引状态没送达"))?;
    let mut response = match response.check() {
        Ok(ok) => ok,
        Err(err) if aios_core::rs_surreal::is_missing_table_error(&err) => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("读 dbnum={dbnum} 的索引状态失败")),
    };
    let rows: Vec<IndexState> = response
        .take_serde(0)
        .with_context(|| format!("解 dbnum={dbnum} 的索引状态失败"))?;
    Ok(rows.into_iter().next())
}

/// 对账前后各读一次的「这个库此刻的写入情况」。前后相等，期间就没有任务写过它的数据面。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Standing {
    applied_sesno: i32,
    db_type: String,
    writing: bool,
    /// 最近一次任务开工的时刻：期间有任务开工又收尾（或回退），这一格会变。
    task_started_at: Option<String>,
}

impl Standing {
    async fn read_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<Option<Self>> {
        let Some(watermark) = DbnumState::read_on(db, dbnum).await? else {
            return Ok(None);
        };
        let marker = super::write_state::load_on(db, dbnum).await?;
        Ok(Some(Self {
            applied_sesno: watermark.applied_sesno,
            db_type: watermark.db_type,
            writing: marker.as_ref().is_some_and(|marker| marker.is_writing()),
            task_started_at: marker.and_then(|marker| marker.started_at),
        }))
    }

    /// 数据已入库的设计库：库里有它的层级，索引该有。
    fn is_design_with_data(&self) -> bool {
        self.db_type.eq_ignore_ascii_case("DESI") && self.applied_sesno > 0
    }

    /// 不建索引的理由；`None` = 该建。
    fn not_indexable(&self) -> Option<&'static str> {
        if !self.db_type.eq_ignore_ascii_case("DESI") {
            Some("不是设计库")
        } else if self.applied_sesno <= 0 {
            Some("数据还没入库")
        } else if self.writing {
            Some("有任务正在写这个库")
        } else {
            None
        }
    }
}

/// 这个库自己的索引对齐了没有：状态行在、对到的水位等于库上的数据水位、此刻没有任务在写这个库。
/// 后台对账拿它决定要不要重对。读的人不能只凭它用索引，要问 [`ready_on`]。
async fn aligned_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<bool> {
    let Some(state) = state_on(db, dbnum).await? else {
        return Ok(false);
    };
    let Some(standing) = Standing::read_on(db, dbnum).await? else {
        return Ok(false);
    };
    Ok(standing.not_indexable().is_none() && state.sesno == standing.applied_sesno)
}

/// 全部设计库的索引此刻的样子，读索引的人前后各拍一张（模块文档「索引什么时候能用」）。
///
/// 拍得出来 = 每个数据已入库的设计库都对齐了。两张相等 = 中间没有任务在任何一个设计库上开过工，
/// 也没有哪个库的索引被重新对过：任务开工会改写入标记的开工时刻，对账写回状态行会改 `built_at`。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Footing {
    /// 每个设计库一格，按 dbnum 升序：库号、写入情况、状态行写回的时刻。
    libraries: Vec<(u32, Standing, String)>,
}

#[derive(Deserialize)]
struct StampedState {
    dbnum: u32,
    sesno: i32,
    #[serde(default)]
    built_at: Option<String>,
}

#[derive(Deserialize)]
struct FootingWatermarkRow {
    #[serde(default)]
    dbnum: Option<u32>,
    #[serde(default)]
    db_type: Option<String>,
    #[serde(default)]
    applied_sesno: Option<i32>,
    #[serde(default)]
    sesno: Option<i32>,
}

#[derive(Deserialize)]
struct FootingWriteRow {
    dbnum: u32,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
}

impl Footing {
    /// 有一个设计库没对齐就回 `None`。三条语句一次往返读完（水位表、写入标记表、状态表），不逐库点读。
    async fn read_on(db: &Surreal<Any>) -> anyhow::Result<Option<Self>> {
        // `type::string(NONE)` 在这个 fork 上直接报错，逐格判（`write_state::TIME_COLUMNS` 同理）。
        let sql = format!(
            "SELECT dbnum, db_type, applied_sesno, sesno FROM {watermark};\n\
             SELECT dbnum, status, \
             IF started_at = NONE THEN NONE ELSE type::string(started_at) END AS started_at \
             FROM {write_state};\n\
             SELECT dbnum, sesno, IF built_at = NONE THEN NONE ELSE type::string(built_at) END \
             AS built_at FROM {STATE_TABLE} WHERE layout = {LAYOUT};",
            watermark = super::dbnum_state::WATERMARK_TABLE,
            write_state = super::write_state::WRITE_STATE_TABLE,
        );
        let mut resp = db
            .query(sql)
            .await
            .context("读全部索引基准态没送达")?
            .check()
            .context("读全部索引基准态失败")?;
        let watermarks: Vec<FootingWatermarkRow> =
            resp.take_serde(0).context("解索引基准水位失败")?;
        let markers: HashMap<u32, FootingWriteRow> = resp
            .take_serde::<Vec<FootingWriteRow>>(1)
            .context("解索引基准写入标记失败")?
            .into_iter()
            .map(|marker| (marker.dbnum, marker))
            .collect();
        let states: HashMap<u32, StampedState> = resp
            .take_serde::<Vec<StampedState>>(2)
            .context("解全部索引状态失败")?
            .into_iter()
            .map(|state| (state.dbnum, state))
            .collect();
        let mut libraries = Vec::new();
        for watermark in watermarks {
            let Some(dbnum) = watermark.dbnum else {
                continue;
            };
            let marker = markers.get(&dbnum);
            let applied_sesno = super::dbnum_state::effective_applied_sesno(
                dbnum,
                watermark.applied_sesno,
                watermark.sesno,
            );
            let standing = Standing {
                applied_sesno,
                db_type: watermark.db_type.unwrap_or_default(),
                writing: marker
                    .is_some_and(|m| m.status.as_deref() == Some(super::write_state::STATUS_WRITING)),
                task_started_at: marker.and_then(|m| m.started_at.clone()),
            };
            // 不是设计库、数据还没入库：库里没有它的层级，不在这张图里。
            if !standing.is_design_with_data() {
                continue;
            }
            if standing.writing {
                return Ok(None);
            }
            let Some(state) = states.get(&dbnum) else {
                return Ok(None);
            };
            if state.sesno != standing.applied_sesno {
                return Ok(None);
            }
            libraries.push((dbnum, standing, state.built_at.clone().unwrap_or_default()));
        }
        libraries.sort_by_key(|(dbnum, ..)| *dbnum);
        Ok(Some(Self { libraries }))
    }

    fn covers(&self, dbnum: u32) -> bool {
        self.libraries.iter().any(|(known, ..)| *known == dbnum)
    }
}

/// 这个库的索引现在能不能用（模块文档「索引什么时候能用」「为什么要全部设计库一起看」）：
/// 全部设计库都对齐了，而且这个库是其中之一。
pub(crate) async fn ready_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<bool> {
    Ok(Footing::read_on(db)
        .await?
        .is_some_and(|footing| footing.covers(dbnum)))
}

/// 一次对账做了什么。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReconcileReport {
    pub dbnum: u32,
    /// 对到的数据水位。
    pub sesno: i32,
    /// 库里这个库的 `pe` 行数（含墓碑行）。
    pub elements: usize,
    /// 对完之后的索引行数。
    pub rows: usize,
    /// 这一次新写或改写的行数。
    pub written: usize,
    /// 这一次删掉的过期行数。
    pub removed: usize,
    /// 属主那一行不在库里的元素数（[`IndexRows::dangling`]）。不是 0 的库不随数据窗口维护索引，每一窗都整库对账。
    pub dangling: usize,
    /// 读 `pe` 行、读现有索引行、落差异各用了多久。
    pub read_pe_ms: u64,
    pub read_index_ms: u64,
    pub write_ms: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reconciled {
    Done(ReconcileReport),
    /// 没做，或者做了不算数：状态行没有写，索引不能用。
    Skipped(&'static str),
}

/// 按 `dbnum` 分桶互斥：两遍同时对同一个库会互相踩，不同库之间完全隔离。
static RECONCILE_LOCKS: OnceLock<Mutex<HashMap<u32, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

fn reconcile_lock(dbnum: u32) -> Arc<tokio::sync::Mutex<()>> {
    RECONCILE_LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(dbnum)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// 按这个库现在的 `pe` 行把索引对齐，只落差异；对完写状态行。幂等，可以随时重来。
///
/// 次序：读写入情况 → 读 `pe` 行、读现有索引行，算出差异 → 有差异才作废状态行，然后删过期的、写缺的和 noun 变了的 →
/// 再读一遍写入情况，与开工时一样才写状态行。没有差异时状态行一直在，读的人不受影响。中途出错或者期间这个库被写过，
/// 状态行就不写，读的人照旧沿边走。
pub(crate) async fn reconcile_dbnum_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<Reconciled> {
    let lock = reconcile_lock(dbnum);
    let _serial = lock.lock_owned().await;
    let started = Instant::now();
    let Some(before) = Standing::read_on(db, dbnum).await? else {
        return Ok(Reconciled::Skipped("没有水位行"));
    };
    if let Some(reason) = before.not_indexable() {
        return Ok(Reconciled::Skipped(reason));
    }
    let was_ready = state_on(db, dbnum)
        .await?
        .is_some_and(|state| state.sesno == before.applied_sesno);

    let Some(elements) = elements_on(db, dbnum).await? else {
        run(db, render_retire_state(dbnum), "作废索引状态").await?;
        log::warn!(
            "[tree_idx] dbnum={dbnum} 有 pe 行的 dbnum 列与它的 id 对不上，按主键圈不全，这个库不建索引；\
             别的设计库的索引也因此不用，取子树照旧沿 pe_owner 走"
        );
        return Ok(Reconciled::Skipped("有 pe 行的 dbnum 列与它的 id 对不上"));
    };
    let read_pe_ms = started.elapsed().as_millis() as u64;
    let desired = index_rows(dbnum, &elements);
    if let Some(owner) = desired.foreign_owners.first() {
        run(db, render_retire_state(dbnum), "作废索引状态").await?;
        log::warn!(
            "[tree_idx] dbnum={dbnum} 有 {} 个元素的属主在别的库里（例如 {owner}），这个库不建索引；\
             别的设计库的索引也因此不用，取子树照旧沿 pe_owner 走",
            desired.foreign_owners.len()
        );
        return Ok(Reconciled::Skipped("这个库有元素的属主在别的库里"));
    }
    if let Some(world) = desired.extra_worlds.first() {
        run(db, render_retire_state(dbnum), "作废索引状态").await?;
        log::warn!(
            "[tree_idx] dbnum={dbnum} 有不止一个 WORL（多出来的例如 {world}），它们的键都是 [{dbnum}]，这个库不建索引；\
             别的设计库的索引也因此不用，取子树照旧沿 pe_owner 走"
        );
        return Ok(Reconciled::Skipped("这个库有不止一个 WORL"));
    }
    let index_started = Instant::now();
    let existing = existing_on(db, dbnum).await?;
    let read_index_ms = index_started.elapsed().as_millis() as u64;

    let stale = existing
        .keys()
        .filter(|path| !desired.rows.contains_key(*path))
        .collect::<Vec<_>>();
    let mut missing = desired
        .rows
        .iter()
        .filter(|(path, row)| existing.get(*path) != Some(&row.noun))
        .collect::<Vec<_>>();
    let write_started = Instant::now();
    if !stale.is_empty() || !missing.is_empty() {
        if was_ready {
            log::warn!(
                "[tree_idx] dbnum={dbnum} 的索引标着能用，却和 pe 行对不上：多 {} 行，缺或错 {} 行。现在重对",
                stale.len(),
                missing.len()
            );
        }
        // 动索引行之前先作废状态行：从这里到写回状态行，读的人不用这个库的索引。
        run(db, render_retire_state(dbnum), "作废索引状态").await?;
    }
    for chunk in stale.chunks(DELETE_KEYS) {
        let keys = chunk
            .iter()
            .map(|path| record(path))
            .collect::<Vec<_>>()
            .join(", ");
        run(db, format!("DELETE {keys} RETURN NONE;"), "删过期的索引行").await?;
    }
    // 按键排序再写：同一棵子树的行挨着落，库的写入更顺。
    missing.sort_by(|left, right| left.0.cmp(right.0));
    for chunk in missing.chunks(WRITE_ROWS) {
        let rows = chunk
            .iter()
            .map(|(path, row)| render_row(path, row))
            .collect::<Vec<_>>()
            .join(", ");
        run(
            db,
            format!(
                "INSERT INTO {TABLE} [{rows}] ON DUPLICATE KEY UPDATE \
                 target = $input.target, noun = $input.noun RETURN NONE;"
            ),
            "写索引行",
        )
        .await?;
    }

    let write_ms = write_started.elapsed().as_millis() as u64;

    let after = Standing::read_on(db, dbnum).await?;
    if after.as_ref() != Some(&before) {
        return Ok(Reconciled::Skipped("对账期间这个库被写过"));
    }
    let report = ReconcileReport {
        dbnum,
        sesno: before.applied_sesno,
        elements: elements.len(),
        rows: desired.rows.len(),
        written: missing.len(),
        removed: stale.len(),
        dangling: desired.dangling,
        read_pe_ms,
        read_index_ms,
        write_ms,
        elapsed_ms: started.elapsed().as_millis() as u64,
    };
    run(
        db,
        format!(
            "UPSERT {STATE_TABLE}:{dbnum} SET dbnum = {dbnum}, sesno = {}, rows = {}, layout = {LAYOUT}, \
             dangling = {}, built_at = time::now();",
            report.sesno, report.rows, report.dangling
        ),
        "写索引状态",
    )
    .await?;
    Ok(Reconciled::Done(report))
}

/// 一句读几个元素的行。
const SEAT_QUERY_NODES: usize = 256;
/// 属主链最多往上走几层。真实的层级十层上下；走到这里还没到顶当链坏了。
const CHAIN_MAX_DEPTH: usize = 64;
/// 数据窗口开工时正好有对账在跑，最多等它这么久。等不到，这一窗就不随手维护。
///
/// 单测里每条测试各有一个库，却共用进程里这一把锁（[`RECONCILE_SERIAL`]）。整套单测一起跑时排队等锁会超过两秒，
/// 等不到就成了「这一窗没有随手维护」，测试时过时不过。所以单测里放长。
const SERIAL_WAIT: Duration = Duration::from_secs(if cfg!(test) { 600 } else { 2 });

/// 数据窗口要不要随手维护索引（[`begin_window_on`]）。缺省开；环境变量 `AIOS_TREE_IDX_UPKEEP=0` 关掉，每个数据窗口之后
/// 照第一步的做法由后台整库对账。用途两个：在同一个程序上量前后差；出了意外不重编就能退回。进程启动后读一次。
fn window_upkeep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var("AIOS_TREE_IDX_UPKEEP").ok().as_deref()))
}

/// 开关的取值规则：只有明写 `0` / `false` / `off` / `no` 才关，没设、空白、认不出的值都按开
/// （与取子树那一个开关 `AIOS_TREE_IDX_READ` 相同）。
fn switch_is_on(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(|raw| raw.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

/// 写入标记行上的一格：这个任务开工时，这个库的索引对到的数据水位与行数。索引那时没对齐、不是按现在这一版规则建的、
/// 或者库里有属主行缺失的元素，这两格是 NONE。由 `write_state::render_mark_writing` 在作废状态行之前抄下来，
/// 数据窗口维护索引时读它、读完就清（[`begin_window_on`]）。
const MARKER_BASE: &str = "tree_idx_sesno";
const MARKER_BASE_ROWS: &str = "tree_idx_rows";

/// 开工那一句里给写入标记行抄的那两格的右边：状态行此刻对到的水位与索引行数。状态行的键规则版本不对、
/// 或者库里有属主行缺失的元素（`dangling` 不是 0）时是 NONE。要排在作废状态行的那一句之前。
pub(crate) fn render_base_for_marker(dbnum: u32) -> String {
    format!(
        "{MARKER_BASE} = (SELECT VALUE sesno FROM ONLY {STATE_TABLE}:{dbnum} \
         WHERE layout = {LAYOUT} AND dangling = 0), \
         {MARKER_BASE_ROWS} = (SELECT VALUE rows FROM ONLY {STATE_TABLE}:{dbnum} \
         WHERE layout = {LAYOUT} AND dangling = 0)"
    )
}

/// 不随数据窗口维护的任务（只写模型、只写房间、整库初始化）开工时把这两格清掉，不让上一次任务的值留着。
pub(crate) fn render_no_base_for_marker() -> String {
    format!("{MARKER_BASE} = NONE, {MARKER_BASE_ROWS} = NONE")
}

/// 推进数据水位的那一笔事务里写回状态行（排在推进水位的那一句之后）：索引已经随窗口改到了新水位。
/// 对到的水位直接取水位行上刚写的值，两者同一笔提交。
pub(crate) fn render_restore_state(dbnum: u32, rows: u64) -> String {
    format!(
        "UPSERT {STATE_TABLE}:{dbnum} SET dbnum = {dbnum}, \
         sesno = dbnum_watermark:{dbnum}.applied_sesno, rows = {rows}, layout = {LAYOUT}, \
         dangling = 0, built_at = time::now();"
    )
}

/// 整库初始化要不要在入库时直接写索引（[`render_ingest`]）。缺省开；环境变量 `AIOS_TREE_IDX_INGEST=0` 关掉，
/// 初始化之后照旧由后台整库对账建索引。取值规则同 [`switch_is_on`]，进程启动后读一次。
pub(crate) fn ingest_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_is_on(std::env::var("AIOS_TREE_IDX_INGEST").ok().as_deref()))
}

/// 初始化入库时写下的索引：几行、按几个元素算的、其中几个元素的属主行不在库里。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct IngestIndex {
    pub rows: u64,
    pub elements: usize,
    pub dangling: usize,
}

/// 初始化把整库元素流完之后，算出这个库全部的索引行，渲成写入 lane 的消息（每条一笔完整事务）：
/// 先删这个库已有的全部索引行，再按键序每 [`WRITE_ROWS`] 行写一笔。`elements` 必须是这个库入库的全部元素，
/// 与库里的 `pe` 行同一口径（[`elements_on`] 读回来的样子），否则路径会算错。
///
/// 能不能建与后台对账同一套判据：有元素的 refno 不属于这个库、属主在别的库里、不止一个 WORL，都回 `Err(理由)`，
/// 一行都不写，索引留给收尾之后的后台对账。状态行不在这里，由收尾那一笔写（[`render_ingest_state`]）。
pub(crate) fn render_ingest(
    dbnum: u32,
    elements: &[Element],
) -> Result<(Vec<String>, IngestIndex), &'static str> {
    if elements
        .iter()
        .any(|element| super::refno_route::refno_dbnum(element.refno) != Some(dbnum))
    {
        return Err("有元素的 refno 不属于这个库");
    }
    let desired = index_rows(dbnum, elements);
    if !desired.foreign_owners.is_empty() {
        return Err("这个库有元素的属主在别的库里");
    }
    if !desired.extra_worlds.is_empty() {
        return Err("这个库有不止一个 WORL");
    }
    let mut rows = desired.rows.iter().collect::<Vec<_>>();
    rows.sort_by(|left, right| left.0.cmp(right.0));
    let mut statements = Vec::with_capacity(rows.len() / WRITE_ROWS + 2);
    statements.push(format!(
        "BEGIN TRANSACTION; DELETE {} RETURN NONE; COMMIT TRANSACTION;",
        library_range(dbnum)
    ));
    for chunk in rows.chunks(WRITE_ROWS) {
        let values = chunk
            .iter()
            .map(|(path, row)| render_row(path, row))
            .collect::<Vec<_>>()
            .join(", ");
        statements.push(format!(
            "BEGIN TRANSACTION; INSERT INTO {TABLE} [{values}] ON DUPLICATE KEY UPDATE \
             target = $input.target, noun = $input.noun RETURN NONE; COMMIT TRANSACTION;"
        ));
    }
    Ok((
        statements,
        IngestIndex {
            rows: desired.rows.len() as u64,
            elements: elements.len(),
            dangling: desired.dangling,
        },
    ))
}

/// 初始化收尾那一笔里写状态行（排在推进数据水位的那一句之后）：入库时写下的索引对到刚推上去的水位。
/// 与 [`render_restore_state`] 同一形状，只是 `dangling` 照实写：有属主行缺失的元素时，数据窗口不随手维护索引。
pub(crate) fn render_ingest_state(dbnum: u32, index: &IngestIndex) -> String {
    format!(
        "UPSERT {STATE_TABLE}:{dbnum} SET dbnum = {dbnum}, \
         sesno = dbnum_watermark:{dbnum}.applied_sesno, rows = {}, layout = {LAYOUT}, \
         dangling = {}, built_at = time::now();",
        index.rows, index.dangling
    )
}

/// 等这个库正在跑的那一遍对账收手。初始化开工时已落写入标记，之后起的对账读到它就跳过；开工之前已经在跑的那一遍
/// 要等它跑完，免得它的删写与入库写的索引行交错。
pub(crate) async fn wait_for_reconcile(dbnum: u32) {
    let lock = reconcile_lock(dbnum);
    drop(lock.lock().await);
}

/// 一个元素在层级里的位置：属主、类型、删没删。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seat {
    owner: Option<RefU64>,
    noun: String,
    deleted: bool,
    /// 行上的 `dbnum` 列是这个库。
    in_library: bool,
}

/// 读一批元素的行。库里没有的元素不在结果里。
async fn seats_on(
    db: &Surreal<Any>,
    dbnum: u32,
    refnos: &[RefU64],
) -> anyhow::Result<HashMap<RefU64, Seat>> {
    let mut seats = HashMap::with_capacity(refnos.len());
    for chunk in refnos.chunks(SEAT_QUERY_NODES) {
        let nodes = chunk
            .iter()
            .map(|refno| refno.to_pe_key())
            .collect::<Vec<_>>()
            .join(", ");
        let rows: Vec<PeRow> = db
            .query(format!(
                "SELECT id, owner, noun, deleted, dbnum FROM [{nodes}];"
            ))
            .await
            .with_context(|| format!("读 dbnum={dbnum} 的一批 pe 行没送达"))?
            .check()
            .with_context(|| format!("读 dbnum={dbnum} 的一批 pe 行失败"))?
            .take_serde(0)
            .with_context(|| format!("解 dbnum={dbnum} 的一批 pe 行失败"))?;
        for row in rows {
            let Some(refno) = latest_refno(row.id) else {
                continue;
            };
            seats.insert(
                refno,
                Seat {
                    owner: row.owner.and_then(latest_refno),
                    noun: row.noun.unwrap_or_default(),
                    deleted: row.deleted.unwrap_or(false),
                    in_library: row.dbnum == Some(i64::from(dbnum)),
                },
            );
        }
    }
    Ok(seats)
}

/// 沿属主链往上算一个元素的键时的一步结果。
enum Climb {
    Path(Vec<i64>),
    /// 元素自己在库里没有行。
    NotThere,
    /// 链上有一个没变的元素还没读进来，读了再算。
    Unread(RefU64),
    /// 这条链不是随窗口维护能管的样子，说明为什么。
    Broken(&'static str),
}

/// 窗口的一侧（窗口前或窗口后）的层级：变更元素用这一侧读到的行，别的元素用没变的那一份。
struct Side<'a> {
    dbnum: u32,
    /// 这一窗的变更元素。
    changed: &'a HashSet<RefU64>,
    /// 变更元素在这一侧的行；在名单里却没有行 = 这一侧库里没有它。
    seats: &'a HashMap<RefU64, Seat>,
    /// 没变的元素的行（两侧相同），用到了才读。
    others: &'a HashMap<RefU64, Seat>,
    /// 读过、库里没有的。
    absent: &'a HashSet<RefU64>,
}

impl Side<'_> {
    /// `refno` 在这一侧的键，规则与 [`index_rows`] 相同；[`index_rows`] 能含糊过去的几种（属主那一行不在库里、
    /// 属主成环、属主在别的库里）在这里一律算坏链，交回整库对账。
    fn path(&self, refno: RefU64) -> Climb {
        let mut chain = Vec::new();
        let mut current = refno;
        let mut world_on_top = false;
        loop {
            let seat = if self.changed.contains(&current) {
                self.seats.get(&current)
            } else if let Some(seat) = self.others.get(&current) {
                Some(seat)
            } else if self.absent.contains(&current) {
                None
            } else {
                return Climb::Unread(current);
            };
            let Some(seat) = seat else {
                return if chain.is_empty() {
                    Climb::NotThere
                } else {
                    Climb::Broken("有元素的属主那一行不在库里")
                };
            };
            if chain.len() >= CHAIN_MAX_DEPTH {
                return Climb::Broken("属主链太深");
            }
            chain.push(packed(current));
            world_on_top = seat.noun == WORLD;
            match seat.owner {
                None => break,
                Some(owner) if chain.contains(&packed(owner)) => {
                    return Climb::Broken("属主成环");
                }
                Some(owner) if super::refno_route::refno_dbnum(owner) != Some(self.dbnum) => {
                    return Climb::Broken("有元素的属主在别的库里");
                }
                Some(owner) => current = owner,
            }
        }
        // 顶上的 WORL 不占一段。
        if world_on_top {
            chain.pop();
        }
        let mut path = vec![i64::from(self.dbnum)];
        path.extend(chain.into_iter().rev());
        Climb::Path(path)
    }
}

/// 一个数据窗口随手维护索引做了什么。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UpkeepReport {
    pub dbnum: u32,
    /// 这一窗变更的元素数。
    pub changed: usize,
    /// 新写或改写的索引行数。
    pub written: usize,
    /// 删掉的索引行数。
    pub removed: usize,
    /// 键变了的变更元素数（搬家的、祖先搬了家的）：它们名下没变的子孙跟着换前缀。
    pub moved: usize,
    /// 维护之后这个库的索引行数。
    pub rows: u64,
    /// 索引这一步自己用了多久：读变更元素的行、算键、改索引行、数行数。不含中间落 `pe` 行的时间。
    pub elapsed_ms: u64,
}

/// 一个数据窗口对索引的维护：开工时记下变更元素窗口前的行，`pe` 行落完之后按前后的差别只改受影响的索引行。
///
/// 持有它期间该 `dbnum` 的后台对账进不来（同一把 `reconcile_lock(dbnum)`）：对账和窗口同时动索引行会互相踩。
pub(crate) struct WindowUpkeep {
    dbnum: u32,
    changed: Vec<RefU64>,
    before: HashMap<RefU64, Seat>,
    base_rows: Option<u64>,
    /// 读换了位置的元素窗口前那一段区间时，一页几行。
    page: usize,
    /// 开工这一步（读标记、读变更元素窗口前的行）用了多久。
    spent: Duration,
    _serial: tokio::sync::OwnedMutexGuard<()>,
}

/// 数据窗口动 `pe` 行之前调，`changed` 是这一窗要写的元素。这一窗能随手把索引改对，就回一个 [`WindowUpkeep`]；
/// 不能就回 `None`，索引留给任务收尾后的后台对账（状态行开工时已经作废，读的人不会用到半截的索引）。
///
/// 能随手改对的条件：任务开工时这个库的索引是对齐的（写入标记行上抄着那时对到的水位，等于现在的数据水位），
/// 库里没有属主行缺失的元素，没有对账正在跑（最多等 [`SERIAL_WAIT`]），变更元素的 refno 都属于这个库。
/// 抄下来的那一格读完就清：同一个任务里只用一次，窗口中途失败之后重来的那一次读不到它，走整库对账。
/// 环境变量 `AIOS_TREE_IDX_UPKEEP=0` 时一律回 `None`。
///
/// 出错也回 `None`：索引只是加速用的，不让它拦住数据窗口。
pub(crate) async fn begin_window_on(
    db: &Surreal<Any>,
    dbnum: u32,
    changed: impl IntoIterator<Item = RefU64>,
) -> Option<WindowUpkeep> {
    if !window_upkeep() {
        return None;
    }
    begin_window_within_on(db, dbnum, changed, SERIAL_WAIT).await
}

/// [`begin_window_on`] 的本体，`wait` 是等对账让出来最多等多久。
async fn begin_window_within_on(
    db: &Surreal<Any>,
    dbnum: u32,
    changed: impl IntoIterator<Item = RefU64>,
    wait: Duration,
) -> Option<WindowUpkeep> {
    match try_begin_window_on(db, dbnum, changed, wait).await {
        Ok(Ok(upkeep)) => Some(upkeep),
        Ok(Err(reason)) => {
            log::info!("[tree_idx] dbnum={dbnum} 这一窗不随手维护索引：{reason}");
            None
        }
        Err(error) => {
            log::warn!(
                "[tree_idx] dbnum={dbnum} 数据窗口开工时读索引的底出错，这一窗不随手维护: {error:#}"
            );
            None
        }
    }
}

async fn try_begin_window_on(
    db: &Surreal<Any>,
    dbnum: u32,
    changed: impl IntoIterator<Item = RefU64>,
    wait: Duration,
) -> anyhow::Result<Result<WindowUpkeep, &'static str>> {
    let started = Instant::now();
    // 读出开工时抄下的两格，同时清掉它们。
    let mut marker_resp = db
        .query(format!(
            "RETURN {marker}:{dbnum}.{MARKER_BASE};\n\
             RETURN {marker}:{dbnum}.{MARKER_BASE_ROWS};\n\
             UPDATE {marker}:{dbnum} SET {MARKER_BASE} = NONE, {MARKER_BASE_ROWS} = NONE RETURN NONE;",
            marker = super::write_state::WRITE_STATE_TABLE
        ))
        .await
        .with_context(|| format!("读 dbnum={dbnum} 开工时索引对到的水位没送达"))?
        .check()
        .with_context(|| format!("读 dbnum={dbnum} 开工时索引对到的水位失败"))?;
    let base: Option<i32> = marker_resp
        .take(0)
        .with_context(|| format!("解 dbnum={dbnum} 开工时索引对到的水位失败"))?;
    let base_rows: Option<u64> = marker_resp
        .take(1)
        .with_context(|| format!("解 dbnum={dbnum} 开工时索引行数失败"))?;
    let Some(base) = base else {
        return Ok(Err("任务开工时索引没有对齐"));
    };
    let Some(watermark) = super::dbnum_state::DbnumState::read_on(db, dbnum).await? else {
        return Ok(Err("没有水位行"));
    };
    if !watermark.db_type.eq_ignore_ascii_case("DESI") {
        return Ok(Err("不是设计库"));
    }
    if watermark.applied_sesno != base {
        return Ok(Err("任务开工时索引对到的不是现在的数据水位"));
    }
    let changed = changed
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if changed
        .iter()
        .any(|refno| super::refno_route::refno_dbnum(*refno) != Some(dbnum))
    {
        return Ok(Err("变更元素里有 refno 不属于这个库的"));
    }
    // 从读窗口前的行起到索引行改完，同库对账不许进来。正好有一遍在跑就等它一会儿。
    let lock = reconcile_lock(dbnum);
    let Ok(serial) = tokio::time::timeout(wait, lock.lock_owned()).await else {
        return Ok(Err("有对账在跑"));
    };
    let before = seats_on(db, dbnum, &changed).await?;
    Ok(Ok(WindowUpkeep {
        dbnum,
        changed,
        before,
        base_rows,
        page: READ_ROWS,
        spent: started.elapsed(),
        _serial: serial,
    }))
}

impl WindowUpkeep {
    /// 这一窗的 `pe` 行都落了之后调。回 `Some` = 索引已经和窗口之后的 `pe` 行对上，调用方在推进数据水位的那一笔里
    /// 用 [`render_restore_state`] 写回状态行。回 `None` = 这一窗没法随手改对（为什么记在日志里），状态行不写回，
    /// 任务收尾后由后台整库对账；索引行可能改了一半，没有状态行读的人不会用。
    pub(crate) async fn finish_on(self, db: &Surreal<Any>) -> Option<UpkeepReport> {
        let dbnum = self.dbnum;
        match self.try_finish_on(db).await {
            Ok(Ok(report)) => {
                println!(
                    "[tree_idx] dbnum={dbnum} 索引随数据窗口维护：变更 {} 个元素，写 {} 行，删 {} 行，\
                     {} 个元素换了位置，现有 {} 行，用时 {} ms",
                    report.changed,
                    report.written,
                    report.removed,
                    report.moved,
                    report.rows,
                    report.elapsed_ms
                );
                remember(LastReconcile {
                    dbnum,
                    outcome: "window",
                    report: None,
                    note: Some(format!(
                        "随数据窗口维护：变更 {}，写 {}，删 {}，换位置 {}，现有 {} 行，{} ms",
                        report.changed,
                        report.written,
                        report.removed,
                        report.moved,
                        report.rows,
                        report.elapsed_ms
                    )),
                });
                Some(report)
            }
            Ok(Err(reason)) => {
                log::warn!(
                    "[tree_idx] dbnum={dbnum} 这一窗的索引没法随手维护（{reason}），任务收尾后整库对账"
                );
                None
            }
            Err(error) => {
                log::warn!(
                    "[tree_idx] dbnum={dbnum} 随数据窗口维护索引出错，任务收尾后整库对账: {error:#}"
                );
                None
            }
        }
    }

    async fn try_finish_on(
        self,
        db: &Surreal<Any>,
    ) -> anyhow::Result<Result<UpkeepReport, &'static str>> {
        let dbnum = self.dbnum;
        let started = Instant::now();
        let after = seats_on(db, dbnum, &self.changed).await?;
        if after.len() != self.changed.len() {
            return Ok(Err("有变更元素落库之后没有行"));
        }
        if after.values().any(|seat| !seat.in_library) {
            return Ok(Err("有变更元素的 dbnum 列不是这个库"));
        }
        let changed = self.changed.iter().copied().collect::<HashSet<_>>();

        // 两侧的键。链上没变的祖先用到了才读，一轮读一层，读到没有缺的为止。
        let mut others = HashMap::new();
        let mut absent = HashSet::new();
        let (old_paths, new_paths) = loop {
            let mut unread = BTreeSet::new();
            let mut broken = None;
            let mut old_paths = HashMap::with_capacity(self.before.len());
            let mut new_paths = HashMap::with_capacity(self.changed.len());
            for (seats, paths) in [(&self.before, &mut old_paths), (&after, &mut new_paths)] {
                let side = Side {
                    dbnum,
                    changed: &changed,
                    seats,
                    others: &others,
                    absent: &absent,
                };
                for refno in &self.changed {
                    match side.path(*refno) {
                        Climb::Path(path) => {
                            paths.insert(*refno, path);
                        }
                        Climb::NotThere => {}
                        Climb::Unread(ancestor) => {
                            unread.insert(ancestor);
                        }
                        Climb::Broken(reason) => broken = Some(reason),
                    }
                }
            }
            if let Some(reason) = broken {
                return Ok(Err(reason));
            }
            if unread.is_empty() {
                break (old_paths, new_paths);
            }
            let unread = unread.into_iter().collect::<Vec<_>>();
            let read = seats_on(db, dbnum, &unread).await?;
            absent.extend(unread.iter().filter(|refno| !read.contains_key(*refno)));
            others.extend(read);
        };

        // 变更元素自己的行；键变了的记下新旧前缀，它名下没变的子孙要跟着换。
        // 顶上的 WORL 的键只有 `[dbnum]` 一段。
        let is_world_key = |path: &Vec<i64>| path.len() == 1;
        let mut removals = BTreeSet::new();
        let mut writes = HashMap::new();
        let mut moves = Vec::new();
        let mut added_live: u64 = 0;
        let mut removed_live: u64 = 0;
        for refno in &self.changed {
            let before = self.before.get(refno);
            let now = &after[refno];
            let old_path = old_paths.get(refno);
            let Some(new_path) = new_paths.get(refno) else {
                return Ok(Err("有变更元素落库之后没有行"));
            };
            let row = IndexRow {
                target: *refno,
                noun: now.noun.clone(),
            };
            let old_key = old_path.filter(|_| before.is_some_and(|seat| !seat.deleted));
            let new_key = (!now.deleted).then_some(new_path);
            if old_key.is_none() && new_key.is_some() {
                added_live += 1;
            } else if old_key.is_some() && new_key.is_none() {
                removed_live += 1;
            }
            if old_key == new_key {
                // 键没变：只有类型变了才要写。
                if let (Some(key), Some(seat)) = (new_key, before)
                    && seat.noun != now.noun
                {
                    writes.insert(key.clone(), row);
                }
            } else {
                // 顶上的 WORL 的键是 `[dbnum]`，那一段是整个库。动到它（新增、删除、挪走）的窗口不在这里猜。
                if old_key.is_some_and(is_world_key) || new_key.is_some_and(is_world_key) {
                    return Ok(Err("这一窗动到了 WORL 自己"));
                }
                if let Some(key) = old_key {
                    removals.insert(key.clone());
                }
                if let Some(key) = new_key {
                    writes.insert(key.clone(), row);
                }
            }
            if let Some(old_path) = old_path
                && old_path != new_path
            {
                if is_world_key(old_path) || is_world_key(new_path) {
                    return Ok(Err("这一窗动到了 WORL 自己"));
                }
                moves.push((old_path.clone(), new_path.clone()));
            }
        }

        // 换了位置的元素：它窗口前的那一段区间里，没变的子孙连键带行换到新位置。一个没变的子孙的新键 =
        // 它头上最近的那个变更元素的新键 + 从那个元素往下到它自己的这一截（中间都没变，这一截不动）。
        // 套在另一个换了位置的元素里面的不用单独读：外面那一段区间已经把它名下的行都读到了。
        let moved_from = moves
            .iter()
            .map(|(old_path, _)| old_path.as_slice())
            .collect::<HashSet<_>>();
        let new_path_of = new_paths
            .iter()
            .map(|(refno, path)| (packed(*refno), path))
            .collect::<HashMap<_, _>>();
        for (old_prefix, _) in &moves {
            let nested = (2..old_prefix.len()).any(|len| moved_from.contains(&old_prefix[..len]));
            if nested {
                continue;
            }
            for (key, target, noun) in keyed_rows_paged_on(db, old_prefix, self.page).await? {
                let Some(refno) = latest_refno(target) else {
                    continue;
                };
                if key.last() != Some(&packed(refno)) {
                    return Ok(Err("索引里有一行的键不是以它的目标收尾"));
                }
                // 变更元素自己的行上面已经处理了。
                if changed.contains(&refno) {
                    continue;
                }
                // 键里第一段是 dbnum，最后一段是它自己；中间从下往上找第一个变更元素。
                let Some(anchor) = (1..key.len() - 1)
                    .rev()
                    .find(|at| new_path_of.contains_key(&key[*at]))
                else {
                    return Ok(Err("换了位置的一段区间里有一行不在任何变更元素名下"));
                };
                let mut moved = new_path_of[&key[anchor]].clone();
                moved.extend_from_slice(&key[anchor + 1..]);
                if moved == key {
                    continue;
                }
                writes.insert(
                    moved,
                    IndexRow {
                        target: refno,
                        noun,
                    },
                );
                removals.insert(key);
            }
        }

        // 先删后写。一个键既要删又要写的（不该有，键以元素自己收尾）以写为准。
        let removals = removals
            .into_iter()
            .filter(|key| !writes.contains_key(key))
            .collect::<Vec<_>>();
        for chunk in removals.chunks(DELETE_KEYS) {
            let keys = chunk
                .iter()
                .map(|path| record(path))
                .collect::<Vec<_>>()
                .join(", ");
            run(db, format!("DELETE {keys} RETURN NONE;"), "随窗口删索引行").await?;
        }
        let mut writes = writes.into_iter().collect::<Vec<_>>();
        writes.sort_by(|left, right| left.0.cmp(&right.0));
        for chunk in writes.chunks(WRITE_ROWS) {
            let rows = chunk
                .iter()
                .map(|(path, row)| render_row(path, row))
                .collect::<Vec<_>>()
                .join(", ");
            run(
                db,
                format!(
                    "INSERT INTO {TABLE} [{rows}] ON DUPLICATE KEY UPDATE \
                     target = $input.target, noun = $input.noun RETURN NONE;"
                ),
                "随窗口写索引行",
            )
            .await?;
        }
        let rows = if let Some(base_rows) = self.base_rows {
            let Some(next_rows) = base_rows
                .checked_add(added_live)
                .and_then(|value| value.checked_sub(removed_live))
            else {
                return Ok(Err("索引行数账对不上"));
            };
            next_rows
        } else {
            db.query(format!(
                "SELECT count() AS count FROM {} GROUP ALL;",
                library_range(dbnum)
            ))
            .await
            .with_context(|| format!("数 dbnum={dbnum} 的索引行没送达"))?
            .check()
            .with_context(|| format!("数 dbnum={dbnum} 的索引行失败"))?
            .take_serde::<Vec<CountRow>>(0)
            .with_context(|| format!("解 dbnum={dbnum} 的索引行数失败"))?
            .first()
            .map_or(0, |row| row.count as u64)
        };
        Ok(Ok(UpkeepReport {
            dbnum,
            changed: self.changed.len(),
            written: writes.len(),
            removed: removals.len(),
            moved: moves.len(),
            rows,
            elapsed_ms: (self.spent + started.elapsed()).as_millis() as u64,
        }))
    }
}

/// `path` 这棵子树的全部行：键、目标、类型。一页 `page` 行，下一页从上一页最后一个键接着读。
async fn keyed_rows_paged_on(
    db: &Surreal<Any>,
    path: &[i64],
    page: usize,
) -> anyhow::Result<Vec<(Vec<i64>, Thing, String)>> {
    let mut keyed = Vec::new();
    let mut after: Option<Vec<i64>> = None;
    loop {
        let from = match &after {
            None => subtree_range(path),
            Some(last) => rest_of_subtree(path, last),
        };
        let rows: Vec<(Vec<i64>, Thing, String)> = db
            .query(format!(
                "SELECT VALUE [record::id(id), target, noun ?? ''] FROM {from} LIMIT {page};"
            ))
            .await
            .context("读一段索引行没送达")?
            .check()
            .context("读一段索引行失败")?
            .take(0)
            .context("解一段索引行失败")?;
        let more = is_full(rows.len(), page);
        after = rows.last().map(|(key, ..)| key.clone());
        keyed.extend(rows);
        if !more {
            break;
        }
    }
    Ok(keyed)
}

#[derive(Deserialize)]
struct PathHopRow {
    #[serde(default)]
    id: Option<Thing>,
    #[serde(default)]
    noun: Option<String>,
    #[serde(default)]
    owner: Option<Thing>,
}

#[derive(Deserialize)]
struct PathChainRow {
    id: Thing,
    #[serde(default)]
    deleted: Option<bool>,
    hops: Vec<PathHopRow>,
}

fn path_hops_sql(hops: usize) -> String {
    (0..hops)
        .map(|depth| {
            let prefix = "owner.".repeat(depth);
            format!("{{ id: {prefix}id, noun: {prefix}noun, owner: {prefix}owner }}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// 批量求一批节点在索引里的键：每轮一句最多向上跳 16 层 `pe.owner`，绝大多数层次一步出图；
/// 超过 16 层按最多 [`CHAIN_MAX_DEPTH`]（64）层续爬。不存在、首跳已删、或超过 64 层未到顶的节点不进返回集。
pub(crate) async fn paths_on(
    db: &Surreal<Any>,
    refnos: &[RefU64],
) -> anyhow::Result<HashMap<RefU64, Vec<i64>>> {
    const HOPS_PER_ROUND: usize = 16;

    #[derive(Clone)]
    struct PathClimbState {
        dbnum: u32,
        chain: Vec<i64>,
        world_on_top: bool,
        cursor: RefU64,
    }

    let mut out = HashMap::new();
    let mut active: HashMap<RefU64, PathClimbState> = HashMap::new();
    for &refno in refnos {
        let Some(dbnum) = super::refno_route::refno_dbnum(refno) else {
            continue;
        };
        active.entry(refno).or_insert_with(|| PathClimbState {
            dbnum,
            chain: Vec::new(),
            world_on_top: false,
            cursor: refno,
        });
    }
    if active.is_empty() {
        return Ok(out);
    }

    let hops_expr = path_hops_sql(HOPS_PER_ROUND);
    let max_rounds = CHAIN_MAX_DEPTH / HOPS_PER_ROUND;
    for round in 0..max_rounds {
        if active.is_empty() {
            break;
        }
        let mut by_cursor: HashMap<RefU64, Vec<RefU64>> = HashMap::new();
        for (req, state) in &active {
            by_cursor.entry(state.cursor).or_default().push(*req);
        }
        let mut cursors: Vec<RefU64> = by_cursor.keys().copied().collect();
        cursors.sort_unstable();

        let mut returned_cursors: HashSet<RefU64> = HashSet::with_capacity(cursors.len());
        let mut next_active: HashMap<RefU64, PathClimbState> = HashMap::new();

        for chunk in cursors.chunks(OWNER_QUERY_NODES) {
            let pe_keys = chunk
                .iter()
                .map(|refno| refno.to_pe_key())
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT VALUE {{ id: id, deleted: deleted, hops: [{hops_expr}] }} FROM [{pe_keys}];"
            );
            let rows: Vec<PathChainRow> = db
                .query(sql)
                .await
                .context("批量读节点属主链没送达")?
                .check()
                .context("批量读节点属主链失败")?
                .take_serde(0)
                .context("解节点属主链失败")?;

            for row in rows {
                let Some(cursor) = latest_refno(row.id) else {
                    continue;
                };
                returned_cursors.insert(cursor);
                let Some(reqs) = by_cursor.get(&cursor) else {
                    continue;
                };
                if round == 0 && row.deleted.unwrap_or(false) {
                    continue;
                }
                for &req in reqs {
                    let Some(mut state) = active.remove(&req) else {
                        continue;
                    };
                    let mut reached_top = false;
                    let mut next_cursor = None;
                    for hop in &row.hops {
                        let Some(cur) = hop.id.clone().and_then(latest_refno) else {
                            // 属主那一行库里没有：到顶，它不占一段。
                            reached_top = true;
                            break;
                        };
                        let packed_cur = packed(cur);
                        if state.chain.contains(&packed_cur) {
                            reached_top = true;
                            break;
                        }
                        state.chain.push(packed_cur);
                        state.world_on_top = hop.noun.as_deref() == Some(WORLD);
                        match hop.owner.clone().and_then(latest_refno) {
                            Some(owner) if owner != cur && !state.chain.contains(&packed(owner)) => {
                                next_cursor = Some(owner);
                            }
                            _ => {
                                reached_top = true;
                                next_cursor = None;
                                break;
                            }
                        }
                    }
                    if reached_top {
                        if state.world_on_top {
                            state.chain.pop();
                        }
                        let mut path = vec![i64::from(state.dbnum)];
                        path.extend(state.chain.into_iter().rev());
                        out.insert(req, path);
                    } else if let Some(next) = next_cursor {
                        state.cursor = next;
                        next_active.insert(req, state);
                    }
                }
            }
        }

        // 从第 2 轮起若上一跳指的 cursor 不在库里，也算属主已到顶。
        if round > 0 {
            for (req, mut state) in active.drain() {
                if !returned_cursors.contains(&state.cursor) {
                    if state.world_on_top {
                        state.chain.pop();
                    }
                    let mut path = vec![i64::from(state.dbnum)];
                    path.extend(state.chain.into_iter().rev());
                    out.insert(req, path);
                }
            }
        } else {
            active.clear();
        }
        active = next_active;
    }

    Ok(out)
}

/// 一个节点在索引里的键：沿 `pe.owner` 往上读到顶，规则与 [`index_rows`] 相同。库里没有这个节点回 `None`。
pub(crate) async fn path_on(db: &Surreal<Any>, refno: RefU64) -> anyhow::Result<Option<Vec<i64>>> {
    Ok(paths_on(db, &[refno]).await?.remove(&refno))
}

/// `refno` 自己连同它在库里的祖先，各带 noun，自己在前、顶在后，走索引：按 `target` 点查拿到它的键
/// （`tree_idx_target` 索引），再按键的各级前缀点读那几行。口径与键相同：顶上的 WORL、库里没有的属主不在里面，
/// 也没有 `fn::ancestor` 那样的跳数上限。
///
/// 索引不能用（[`ready_on`]）、读的中途索引动过、索引里没有它（墓碑行、不是设计库、它就是 WORL）、链上有墓碑行，
/// 回 `None`，调用方照旧沿 `pe.owner` 走。
pub(crate) async fn indexed_ancestors_on(
    db: &Surreal<Any>,
    refno: RefU64,
) -> anyhow::Result<Option<Vec<(RefU64, String)>>> {
    if !can_read_live_index() {
        return Ok(None);
    }
    let Some(dbnum) = super::refno_route::refno_dbnum(refno) else {
        return Ok(None);
    };
    let Some(before) = Footing::read_on(db)
        .await?
        .filter(|footing| footing.covers(dbnum))
    else {
        return Ok(None);
    };
    let keys: Vec<Vec<i64>> = db
        .query(format!(
            "SELECT VALUE record::id(id) FROM {TABLE} WHERE target = {} LIMIT 2;",
            refno.to_pe_key()
        ))
        .await
        .with_context(|| format!("按索引查 {refno} 的键没送达"))?
        .check()
        .with_context(|| format!("按索引查 {refno} 的键失败"))?
        .take(0)
        .with_context(|| format!("解 {refno} 的索引键失败"))?;
    let [path] = keys.as_slice() else {
        return Ok(None);
    };
    if path.len() < 2 {
        return Ok(None);
    }
    let records = (2..=path.len())
        .map(|len| record(&path[..len]))
        .collect::<Vec<_>>()
        .join(", ");
    let rows: Vec<(Thing, String)> = db
        .query(format!(
            "SELECT VALUE [target, noun ?? ''] FROM [{records}];"
        ))
        .await
        .with_context(|| format!("按索引读 {refno} 的祖先没送达"))?
        .check()
        .with_context(|| format!("按索引读 {refno} 的祖先失败"))?
        .take(0)
        .with_context(|| format!("解 {refno} 的祖先行失败"))?;
    if Footing::read_on(db).await?.as_ref() != Some(&before) || rows.len() != path.len() - 1 {
        return Ok(None);
    }
    let mut chain = Vec::with_capacity(rows.len());
    for (target, noun) in rows {
        let Some(ancestor) = latest_refno(target) else {
            return Ok(None);
        };
        chain.push((ancestor, noun));
    }
    chain.reverse();
    Ok((chain.first().map(|(first, _)| *first) == Some(refno)).then_some(chain))
}

/// 轻量版 [`indexed_ancestors_on`]：仅从 `tree_idx` 主键本身解出祖先链（自身在前，不含 WORL），
/// 省去回读各祖先 `noun` 的第二次查询，供只需要 `RefU64` 链的调用方（`db_tree`、`cata_model`）使用。
pub(crate) async fn indexed_ancestor_refnos_on(
    db: &Surreal<Any>,
    refno: RefU64,
) -> anyhow::Result<Option<Vec<RefU64>>> {
    if !can_read_live_index() {
        return Ok(None);
    }
    let Some(dbnum) = super::refno_route::refno_dbnum(refno) else {
        return Ok(None);
    };
    let Some(before) = Footing::read_on(db)
        .await?
        .filter(|footing| footing.covers(dbnum))
    else {
        return Ok(None);
    };
    let keys: Vec<Vec<i64>> = db
        .query(format!(
            "SELECT VALUE record::id(id) FROM {TABLE} WHERE target = {} LIMIT 2;",
            refno.to_pe_key()
        ))
        .await
        .with_context(|| format!("按索引查 {refno} 的键没送达"))?
        .check()
        .with_context(|| format!("按索引查 {refno} 的键失败"))?
        .take(0)
        .with_context(|| format!("解 {refno} 的索引键失败"))?;
    let [path] = keys.as_slice() else {
        return Ok(None);
    };
    if path.len() < 2 {
        return Ok(None);
    }
    if Footing::read_on(db).await?.as_ref() != Some(&before) {
        return Ok(None);
    }
    let chain: Vec<RefU64> = path[1..].iter().rev().map(|&seg| RefU64(seg as u64)).collect();
    Ok((chain.first() == Some(&refno)).then_some(chain))
}

/// 批量按 `tree_idx` 反查一批元素的祖先集合（含自身及顶层 1 跳 `pe_owner.out`），
/// 共享前后各一次 `Footing::read_on`；未命中或未就绪的根原样放进返回值第二项回退 `->pe_owner`。
pub(crate) async fn batch_ancestors_on(
    db: &Surreal<Any>,
    roots: &[RefnoEnum],
    max_roots: usize,
) -> anyhow::Result<(Vec<RefnoEnum>, Vec<RefnoEnum>)> {
    let Some((before, covered, mut fallback)) =
        prepare_footing_batch_on(db, roots, max_roots, false).await?
    else {
        return Ok((Vec::new(), roots.to_vec()));
    };
    if covered.is_empty() {
        return Ok((Vec::new(), fallback));
    }

    let mut path_counts: HashMap<RefU64, usize> = HashMap::with_capacity(covered.len());
    let mut path_by_target: HashMap<RefU64, Vec<i64>> = HashMap::with_capacity(covered.len());
    for chunk in covered.chunks(OWNER_QUERY_NODES) {
        let targets = chunk
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(", ");
        let rows: Vec<(Thing, Vec<i64>)> = db
            .query(format!(
                "SELECT VALUE [target, record::id(id)] FROM {TABLE} WHERE target IN [{targets}];"
            ))
            .await
            .context("批量按索引查祖先键没送达")?
            .check()
            .context("批量按索引查祖先键失败")?
            .take(0)
            .context("解批量祖先索引键失败")?;
        for (target, path) in rows {
            let Some(refno) = latest_refno(target) else {
                continue;
            };
            let count = path_counts.entry(refno).or_insert(0);
            *count += 1;
            if *count == 1 {
                path_by_target.insert(refno, path);
            } else {
                path_by_target.remove(&refno);
            }
        }
    }

    let mut ancestors: HashSet<RefnoEnum> = HashSet::new();
    let mut top_nodes: BTreeSet<RefU64> = BTreeSet::new();
    let mut used_index = false;
    for root in covered {
        let r_u64 = root.refno();
        let Some(path) = path_by_target.get(&r_u64).filter(|p| p.len() >= 2) else {
            fallback.push(root);
            continue;
        };
        if RefU64(*path.last().unwrap() as u64) != r_u64 {
            fallback.push(root);
            continue;
        }
        used_index = true;
        top_nodes.insert(RefU64(path[1] as u64));
        for &seg in &path[1..] {
            ancestors.insert(RefnoEnum::from(RefU64(seg as u64)));
        }
    }

    // 补顶层元素 1 跳 `->pe_owner.out`（通常是 WORL），与逐层 `->pe_owner.out` 保持同口径。
    if !top_nodes.is_empty() {
        let tops: Vec<RefU64> = top_nodes.into_iter().collect();
        for chunk in tops.chunks(OWNER_QUERY_NODES) {
            let pe_keys = chunk
                .iter()
                .map(RefU64::to_pe_key)
                .collect::<Vec<_>>()
                .join(", ");
            let mut resp = db
                .query(format!(
                    "array::distinct(array::flatten(SELECT VALUE ->pe_owner.out FROM [{pe_keys}]));"
                ))
                .await
                .context("补顶层祖先 1 跳 pe_owner 没送达")?
                .check()
                .context("补顶层祖先 1 跳 pe_owner 失败")?;
            for thing in resp.take::<Vec<Thing>>(0)? {
                ancestors.insert(super::helper::pe_thing_to_refno(thing)?);
            }
        }
    }

    finish_footing_batch_on(
        db,
        &before,
        used_index,
        ancestors.into_iter().collect(),
        fallback,
        roots,
    )
    .await
}

/// `root` 连同它的全部子孙，走索引。索引现在不能用（[`ready_on`]）、读的中途索引动过、或者索引里没有 `root`
/// 这一行，回 `None`，调用方照旧沿 `pe_owner` 走。顺序是库的键序，不是成员序。
///
/// `root` 是这个库的 WORL 时它的键是 `[dbnum]`，那一段区间是整个库，要把不在它底下的元素剔掉
/// （[`world_targets_paged_on`]）。
pub(crate) async fn subtree_on(
    db: &Surreal<Any>,
    root: RefU64,
) -> anyhow::Result<Option<Vec<RefU64>>> {
    let Some(dbnum) = super::refno_route::refno_dbnum(root) else {
        return Ok(None);
    };
    let Some(before) = Footing::read_on(db)
        .await?
        .filter(|footing| footing.covers(dbnum))
    else {
        return Ok(None);
    };
    let Some(path) = path_on(db, root).await? else {
        return Ok(None);
    };
    let targets = if path.len() == 1 {
        world_targets_paged_on(db, &path, root, READ_ROWS).await
    } else {
        targets_paged_on(db, &path, TARGET_ROWS, READ_ROWS).await
    };
    let subtree = targets
        .with_context(|| format!("按索引读 {root} 的子树"))?
        .into_iter()
        .filter_map(latest_refno)
        .collect::<Vec<_>>();
    // 读完再拍一张：和读之前不一样，就是中途有任务开过工或者对过账，读到的可能是半截。
    if Footing::read_on(db).await?.as_ref() != Some(&before) {
        return Ok(None);
    }
    // 索引里连 `root` 自己都没有：它是墓碑行，或者键算得与建索引时不一样。不猜，交回老路。
    Ok(subtree.contains(&root).then_some(subtree))
}

/// `path` 这棵子树的全部目标。先只取目标：`first` 行以内的子树一句读完，绝大多数子树如此。读满了说明子树更大，
/// 改成连键一起一页一页读（一页 `page` 行），下一页从上一页最后一个键接着读。
async fn targets_paged_on(
    db: &Surreal<Any>,
    path: &[i64],
    first: usize,
    page: usize,
) -> anyhow::Result<Vec<Thing>> {
    let targets: Vec<Thing> = db
        .query(format!(
            "SELECT VALUE target FROM {} LIMIT {first};",
            subtree_range(path)
        ))
        .await
        .context("没送达")?
        .check()
        .context("失败")?
        .take(0)
        .context("解不出来")?;
    if !is_full(targets.len(), first) {
        return Ok(targets);
    }
    Ok(keyed_targets_paged_on(db, path, page)
        .await?
        .into_iter()
        .map(|(_, target)| target)
        .collect())
}

/// `path` 这棵子树的全部行：键和目标。一页 `page` 行，下一页从上一页最后一个键接着读。
async fn keyed_targets_paged_on(
    db: &Surreal<Any>,
    path: &[i64],
    page: usize,
) -> anyhow::Result<Vec<(Vec<i64>, Thing)>> {
    let mut keyed = Vec::new();
    let mut after: Option<Vec<i64>> = None;
    loop {
        let from = match &after {
            None => subtree_range(path),
            Some(last) => rest_of_subtree(path, last),
        };
        let rows: Vec<(Vec<i64>, Thing)> = db
            .query(format!(
                "SELECT VALUE [record::id(id), target] FROM {from} LIMIT {page};"
            ))
            .await
            .context("没送达")?
            .check()
            .context("失败")?
            .take(0)
            .context("解不出来")?;
        let more = is_full(rows.len(), page);
        after = rows.last().map(|(key, _)| key.clone());
        keyed.extend(rows);
        if !more {
            break;
        }
    }
    Ok(keyed)
}

/// 一句问几个顶层元素的属主。
const OWNER_QUERY_NODES: usize = 256;

/// 一个 `dbnum` 的 WORL 行及其直属/后代过滤：排除属主不是 `world` 的并排元数据行（MNUM、DBMETA 等）。
async fn filter_world_rows<T>(
    db: &Surreal<Any>,
    world: RefU64,
    rows: Vec<T>,
    key_of: impl Fn(&T) -> &[i64],
) -> anyhow::Result<Vec<T>> {
    let tops = rows
        .iter()
        .filter_map(|row| key_of(row).get(1).copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut members = BTreeSet::new();
    for chunk in tops.chunks(OWNER_QUERY_NODES) {
        let nodes = chunk
            .iter()
            .map(|top| RefU64(*top as u64).to_pe_key())
            .collect::<Vec<_>>()
            .join(", ");
        let pe_rows: Vec<PeRow> = db
            .query(format!("SELECT id, owner FROM [{nodes}];"))
            .await
            .context("读顶层元素的属主没送达")?
            .check()
            .context("读顶层元素的属主失败")?
            .take_serde(0)
            .context("解顶层元素的属主失败")?;
        for row in pe_rows {
            if row.owner.and_then(latest_refno) == Some(world) {
                members.extend(latest_refno(row.id).map(packed));
            }
        }
    }
    Ok(rows
        .into_iter()
        .filter(|row| key_of(row).get(1).is_none_or(|top| members.contains(top)))
        .collect())
}

/// 这个库的 WORL（`world`，键是 `library` = `[dbnum]`）连同它的全部子孙。
///
/// `[dbnum, NONE]..=[dbnum]` 是整个库。里面除了 WORL 和它底下的，还有和它并排的：库的元数据元素（MNUM、DBMETA 及其下的
/// DBMDAT，属主是 `pe:0_0`）、属主那一行不在库里的元素。它们的键和 WORL 的成员一样是 `[dbnum, 自己, …]`，
/// 从键上分不开，要看键的第二段（顶层元素）的属主：属主不是 `world` 的，连同它名下的整棵子树剔掉。
/// 沿 `pe_owner` 从 WORL 往下走到不了它们，剔掉之后两条路取到的是同一批。
async fn world_targets_paged_on(
    db: &Surreal<Any>,
    library: &[i64],
    world: RefU64,
    page: usize,
) -> anyhow::Result<Vec<Thing>> {
    let keyed = keyed_targets_paged_on(db, library, page).await?;
    let filtered = filter_world_rows(db, world, keyed, |(key, _)| key.as_slice()).await?;
    Ok(filtered.into_iter().map(|(_, target)| target).collect())
}

/// 读侧是否优先走 `tree_idx`（ADR-114）。缺省开；`AIOS_TREE_IDX_READ` 为 `0`/`false`/`off`/`no` 时关。
pub(crate) fn index_reads_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| index_reads_enabled_from(std::env::var("AIOS_TREE_IDX_READ").ok().as_deref()))
}

/// 面向「当前活动库」的 `tree_idx` 读总开关：direct 与 staging 读上下文均不得绕到持久层索引。
fn can_read_live_index() -> bool {
    index_reads_enabled()
        && aios_core::rs_surreal::direct::active_direct_reads().is_none()
        && aios_core::rs_surreal::staging::active_staging_reads().is_none()
}

pub(crate) fn index_reads_enabled_from(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(|raw| raw.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "false" | "off" | "no")
    )
}

async fn root_entry_on(
    db: &Surreal<Any>,
    path: &[i64],
) -> anyhow::Result<Option<(Vec<i64>, RefU64, String)>> {
    let rows: Vec<(Vec<i64>, Thing, String)> = db
        .query(format!(
            "SELECT VALUE [record::id(id), target, noun ?? ''] FROM {};",
            record(path)
        ))
        .await
        .context("点查 tree_idx 根节点没送达")?
        .check()
        .context("点查 tree_idx 根节点失败")?
        .take(0)
        .context("解 tree_idx 根节点失败")?;
    Ok(rows
        .into_iter()
        .next()
        .and_then(|(key, target, noun)| latest_refno(target).map(|refno| (key, refno, noun))))
}

fn nouns_in_clause(nouns: &[&str]) -> String {
    nouns
        .iter()
        .map(|noun| format!("'{}'", escape_surql_str(noun)))
        .collect::<Vec<_>>()
        .join(", ")
}

async fn subtree_rows_where_paged_on(
    db: &Surreal<Any>,
    path: &[i64],
    world_root: Option<RefU64>,
    where_clause: Option<&str>,
    page: usize,
) -> anyhow::Result<Vec<(Vec<i64>, RefU64, String)>> {
    let mut rows_out = Vec::new();
    let mut after: Option<Vec<i64>> = None;
    let filter_sql = where_clause
        .map(|clause| format!(" WHERE {clause}"))
        .unwrap_or_default();
    loop {
        let from = match &after {
            None => subtree_range(path),
            Some(last) => rest_of_subtree(path, last),
        };
        let rows: Vec<(Vec<i64>, Thing, String)> = db
            .query(format!(
                "SELECT VALUE [record::id(id), target, noun ?? ''] FROM {from}{filter_sql} LIMIT {page};"
            ))
            .await
            .context("按区间分页读 tree_idx 没送达")?
            .check()
            .context("按区间分页读 tree_idx 失败")?
            .take(0)
            .context("解 tree_idx 区间行失败")?;
        let more = is_full(rows.len(), page);
        after = rows.last().map(|(key, ..)| key.clone());
        for (key, target, noun) in rows {
            if let Some(refno) = latest_refno(target) {
                rows_out.push((key, refno, noun));
            }
        }
        if !more {
            break;
        }
    }
    if let Some(world) = world_root {
        rows_out = filter_world_rows(db, world, rows_out, |(key, ..)| key.as_slice()).await?;
    }
    Ok(rows_out)
}

async fn resolve_ready_roots_on(
    db: &Surreal<Any>,
    roots: &[RefU64],
) -> anyhow::Result<HashMap<RefU64, (Vec<i64>, String)>> {
    let mut resolved = HashMap::new();
    let paths = paths_on(db, roots).await?;
    if paths.is_empty() {
        return Ok(resolved);
    }
    let mut by_key: HashMap<Vec<i64>, Vec<RefU64>> = HashMap::with_capacity(paths.len());
    for (root, path) in &paths {
        by_key.entry(path.clone()).or_default().push(*root);
    }
    let keys: Vec<Vec<i64>> = by_key.keys().cloned().collect();
    for chunk in keys.chunks(OWNER_QUERY_NODES) {
        let record_ids = chunk
            .iter()
            .map(|key| record(key))
            .collect::<Vec<_>>()
            .join(", ");
        let rows: Vec<(Vec<i64>, Thing, String)> = db
            .query(format!(
                "SELECT VALUE [record::id(id), target, noun ?? ''] FROM [{record_ids}] WHERE target != NONE;"
            ))
            .await
            .context("批量点查 tree_idx 根节点没送达")?
            .check()
            .context("批量点查 tree_idx 根节点失败")?
            .take(0)
            .context("解批量 tree_idx 根节点失败")?;
        for (key, target, noun) in rows {
            let Some(target_refno) = latest_refno(target) else {
                continue;
            };
            if by_key
                .get(&key)
                .is_some_and(|expected| expected.contains(&target_refno))
            {
                resolved.insert(target_refno, (key, noun));
            }
        }
    }
    Ok(resolved)
}

async fn resolve_ready_root_on(
    db: &Surreal<Any>,
    root: RefU64,
) -> anyhow::Result<Option<(Vec<i64>, String)>> {
    Ok(resolve_ready_roots_on(db, &[root]).await?.remove(&root))
}

async fn subtree_rows_for_path_on(
    db: &Surreal<Any>,
    root: RefU64,
    path: &[i64],
    nouns: Option<&[&str]>,
    page: usize,
) -> anyhow::Result<(usize, Vec<(Vec<i64>, RefU64, String)>)> {
    let root_depth = path.len();
    if let Some([]) = nouns {
        return Ok((root_depth, Vec::new()));
    }
    let where_clause = nouns.map(|list| format!("noun IN [{}]", nouns_in_clause(list)));
    let world_root = (path.len() == 1).then_some(root);
    let rows = subtree_rows_where_paged_on(
        db,
        path,
        world_root,
        where_clause.as_deref(),
        page,
    )
    .await?;
    Ok((root_depth, rows))
}

async fn subtree_rows_unchecked_on(
    db: &Surreal<Any>,
    root: RefU64,
    nouns: Option<&[&str]>,
    page: usize,
) -> anyhow::Result<Option<(usize, Vec<(Vec<i64>, RefU64, String)>)>> {
    let Some((path, _)) = resolve_ready_root_on(db, root).await? else {
        return Ok(None);
    };
    Ok(Some(
        subtree_rows_for_path_on(db, root, &path, nouns, page).await?,
    ))
}

/// 按 `tree_idx` 主键区间读取 `root` 的全部或指定 `noun` 子孙（含自身，不含墓碑）。
/// 索引未就绪、并发写入或 `root` 不在索引中时返回 `Ok(None)`。
pub(crate) async fn subtree_rows_on(
    db: &Surreal<Any>,
    root: RefU64,
    nouns: Option<&[&str]>,
) -> anyhow::Result<Option<Vec<(Vec<i64>, RefU64, String)>>> {
    Ok(subtree_rows_with_depth_paged_on(db, root, nouns, READ_ROWS)
        .await?
        .map(|(_, rows)| rows))
}

async fn subtree_rows_with_depth_paged_on(
    db: &Surreal<Any>,
    root: RefU64,
    nouns: Option<&[&str]>,
    page: usize,
) -> anyhow::Result<Option<(usize, Vec<(Vec<i64>, RefU64, String)>)>> {
    if !can_read_live_index() {
        return Ok(None);
    }
    let Some(dbnum) = super::refno_route::refno_dbnum(root) else {
        return Ok(None);
    };
    let Some(before) = Footing::read_on(db)
        .await?
        .filter(|footing| footing.covers(dbnum))
    else {
        return Ok(None);
    };
    let Some(result) = subtree_rows_unchecked_on(db, root, nouns, page).await? else {
        return Ok(None);
    };
    if Footing::read_on(db).await?.as_ref() != Some(&before) {
        return Ok(None);
    }
    Ok(Some(result))
}

/// 一次 `tree_idx` 扫描同时带回子树目标和解生成根所需的 `(owner, noun)` 图。
pub(crate) struct SubtreeGenerationContext {
    pub(crate) subtree: Vec<RefU64>,
    pub(crate) nodes: HashMap<RefU64, (Option<RefU64>, String)>,
}

async fn resolve_top_owner_and_ancestors_on(
    db: &Surreal<Any>,
    path: &[i64],
    scan_len: usize,
    world_entry: &Option<(RefU64, String)>,
    nodes: &mut HashMap<RefU64, (Option<RefU64>, String)>,
    mut on_visited: impl FnMut(RefU64),
) -> anyhow::Result<Option<Option<RefU64>>> {
    let top_owner = if scan_len == 1 {
        world_entry.as_ref().map(|(w, _)| *w)
    } else {
        let top_pe = RefU64(path[1] as u64).to_pe_key();
        let pe_rows: Vec<PeRow> = db
            .query(format!("SELECT id, owner FROM {top_pe};"))
            .await
            .context("读顶层节点属主没送达")?
            .check()
            .context("读顶层节点属主失败")?
            .take_serde(0)
            .context("解顶层节点属主失败")?;
        let owner = pe_rows
            .into_iter()
            .next()
            .and_then(|row| row.owner)
            .and_then(latest_refno);
        match (owner, world_entry) {
            (Some(o), Some((w, _))) if o == *w => Some(*w),
            (None, _) => None,
            _ => return Ok(None),
        }
    };

    if let Some((w, w_noun)) = world_entry {
        nodes.insert(*w, (None, w_noun.clone()));
        on_visited(*w);
    }
    for k in 2..scan_len {
        let Some((_, anc_refno, anc_noun)) = root_entry_on(db, &path[..k]).await? else {
            return Ok(None);
        };
        let anc_owner = if k >= 3 {
            Some(RefU64(path[k - 2] as u64))
        } else {
            top_owner
        };
        nodes.insert(anc_refno, (anc_owner, anc_noun));
        on_visited(anc_refno);
    }
    Ok(Some(top_owner))
}

async fn subtree_owner_noun_fast_on(
    db: &Surreal<Any>,
    path: &[i64],
    top_owner: Option<RefU64>,
    fast_limit: usize,
    page: usize,
) -> anyhow::Result<Vec<(RefU64, Option<RefU64>, String)>> {
    debug_assert!(path.len() >= 2);
    let rows: Vec<(Option<i64>, Thing, String)> = db
        .query(format!(
            "SELECT VALUE [\
             IF array::len(record::id(id)) >= 3 {{ array::at(record::id(id), array::len(record::id(id)) - 2) }} ELSE {{ NONE }}, \
             target, \
             noun ?? ''\
             ] FROM {} LIMIT {fast_limit};",
            subtree_range(path)
        ))
        .await
        .context("按区间一次性读 tree_idx 没送达")?
        .check()
        .context("按区间一次性读 tree_idx 失败")?
        .take(0)
        .context("解 tree_idx 一次性区间行失败")?;
    if !is_full(rows.len(), fast_limit) {
        return Ok(rows
            .into_iter()
            .filter_map(|(owner_packed, target, noun)| {
                let refno = latest_refno(target)?;
                let owner = match owner_packed {
                    Some(parent) => Some(RefU64(parent as u64)),
                    None => top_owner,
                };
                Some((refno, owner, noun))
            })
            .collect());
    }
    let paged = subtree_rows_where_paged_on(db, path, None, None, page).await?;
    Ok(paged
        .into_iter()
        .map(|(key, refno, noun)| {
            let owner = if key.len() >= 3 {
                Some(RefU64(key[key.len() - 2] as u64))
            } else if key.len() == 2 {
                top_owner
            } else {
                None
            };
            (refno, owner, noun)
        })
        .collect())
}

/// 一次扫描 `root` 在 `tree_idx` 中的整棵子树，同时带回 `subtree` 与供 `generation_root` 使用的 `(owner, noun)` 图。
/// 索引不可用、并发写入或 `root` 不在索引中时返回 `Ok(None)`，由调用方退回沿边/预读路径。
pub(crate) async fn subtree_with_generation_context_on(
    db: &Surreal<Any>,
    root: RefU64,
) -> anyhow::Result<Option<SubtreeGenerationContext>> {
    if !can_read_live_index() {
        return Ok(None);
    }
    let Some(dbnum) = super::refno_route::refno_dbnum(root) else {
        return Ok(None);
    };
    let Some(before) = Footing::read_on(db)
        .await?
        .filter(|footing| footing.covers(dbnum))
    else {
        return Ok(None);
    };
    let Some((path, root_noun)) = resolve_ready_root_on(db, root).await? else {
        return Ok(None);
    };

    let mut subtree = Vec::new();
    let mut nodes: HashMap<RefU64, (Option<RefU64>, String)> = HashMap::new();
    if path.len() == 1 {
        let rows = subtree_rows_where_paged_on(db, &path, Some(root), None, READ_ROWS).await?;
        subtree.reserve(rows.len());
        nodes.reserve(rows.len());
        for (key, target, noun) in rows {
            let owner = if key.len() >= 3 {
                Some(RefU64(key[key.len() - 2] as u64))
            } else if key.len() == 2 {
                Some(root)
            } else {
                None
            };
            subtree.push(target);
            nodes.insert(target, (owner, noun));
        }
        nodes.entry(root).or_insert((None, root_noun));
    } else {
        let world_entry = root_entry_on(db, &path[..1])
            .await?
            .map(|(_, refno, noun)| (refno, noun));
        let Some(top_owner) = resolve_top_owner_and_ancestors_on(
            db,
            &path,
            path.len(),
            &world_entry,
            &mut nodes,
            |_| {},
        )
        .await?
        else {
            return Ok(None);
        };
        let rows =
            subtree_owner_noun_fast_on(db, &path, top_owner, FAST_NODES_ROWS, READ_ROWS).await?;
        subtree.reserve(rows.len());
        nodes.reserve(rows.len());
        for (target, owner, noun) in rows {
            subtree.push(target);
            nodes.insert(target, (owner, noun));
        }
    }

    if !subtree.contains(&root) {
        return Ok(None);
    }
    let mut reachable_from_root: HashMap<RefU64, bool> = HashMap::with_capacity(subtree.len());
    reachable_from_root.insert(root, true);
    let mut stack = Vec::new();
    subtree.retain(|&candidate| {
        if let Some(&ok) = reachable_from_root.get(&candidate) {
            return ok;
        }
        stack.clear();
        let mut cur = candidate;
        let resolved = loop {
            if let Some(&ok) = reachable_from_root.get(&cur) {
                break ok;
            }
            if stack.contains(&cur) {
                break false;
            }
            stack.push(cur);
            match nodes.get(&cur).and_then(|(owner, _)| *owner) {
                Some(owner) if owner != cur => cur = owner,
                _ => break false,
            }
        };
        for visited in &stack {
            reachable_from_root.insert(*visited, resolved);
            if !resolved {
                nodes.remove(visited);
            }
        }
        resolved
    });
    let complete_owners = nodes
        .values()
        .filter_map(|(owner, _)| *owner)
        .all(|owner| nodes.contains_key(&owner));
    if !complete_owners {
        return Ok(None);
    }
    if Footing::read_on(db).await?.as_ref() != Some(&before) {
        return Ok(None);
    }
    Ok(Some(SubtreeGenerationContext { subtree, nodes }))
}

/// 利用 `tree_idx` 的 `(target, noun)` 与祖先路径批量构图，供 `generation_root` 解根使用。
/// 以最浅公共前缀扫最少几段 `tree_idx` 区间，避免为成千上万子节点逐个回读 `pe`。
pub(crate) async fn resolve_nodes_for_generation_roots_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
) -> anyhow::Result<Option<HashMap<RefU64, (Option<RefU64>, String)>>> {
    const MAX_PREFIX_SCANS: usize = 8;
    if !can_read_live_index() || refnos.is_empty() {
        return Ok(None);
    }
    let mut required_dbnums = BTreeSet::new();
    let mut remaining = BTreeSet::new();
    for &refno in refnos {
        if !(refno.is_valid() && refno.is_latest()) {
            return Ok(None);
        }
        let r_u64 = refno.refno();
        let Some(dbnum) = super::refno_route::refno_dbnum(r_u64) else {
            return Ok(None);
        };
        required_dbnums.insert(dbnum);
        remaining.insert(r_u64);
    }
    let Some(before) = Footing::read_on(db).await? else {
        return Ok(None);
    };
    if !required_dbnums.into_iter().all(|dbnum| before.covers(dbnum)) {
        return Ok(None);
    }

    let mut nodes: HashMap<RefU64, (Option<RefU64>, String)> = HashMap::new();
    for _ in 0..MAX_PREFIX_SCANS {
        let Some(&seed) = remaining.iter().next() else {
            break;
        };
        let Some(path) = path_on(db, seed).await? else {
            return Ok(None);
        };
        let Some(_) = root_entry_on(db, &path).await? else {
            return Ok(None);
        };
        let world_entry = root_entry_on(db, &path[..1])
            .await?
            .map(|(_, refno, noun)| (refno, noun));

        let (scan_len, world_root) = match &world_entry {
            Some((w, _)) if remaining.contains(w) => (1usize, Some(*w)),
            _ => {
                let Some(idx) = (1..path.len())
                    .find(|&idx| remaining.contains(&RefU64(path[idx] as u64)))
                else {
                    return Ok(None);
                };
                (idx + 1, None)
            }
        };

        let before_remaining = remaining.len();
        let Some(top_owner) = resolve_top_owner_and_ancestors_on(
            db,
            &path,
            scan_len,
            &world_entry,
            &mut nodes,
            |visited| {
                remaining.remove(&visited);
            },
        )
        .await?
        else {
            return Ok(None);
        };

        if let Some(world) = world_root {
            let scan_rows = subtree_rows_where_paged_on(
                db,
                &path[..scan_len],
                Some(world),
                None,
                READ_ROWS,
            )
            .await?;
            for (key, target, noun) in scan_rows {
                let owner = if key.len() >= 3 {
                    Some(RefU64(key[key.len() - 2] as u64))
                } else if key.len() == 2 {
                    top_owner
                } else {
                    None
                };
                nodes.insert(target, (owner, noun));
                remaining.remove(&target);
            }
        } else {
            let scan_rows = subtree_owner_noun_fast_on(
                db,
                &path[..scan_len],
                top_owner,
                FAST_NODES_ROWS,
                READ_ROWS,
            )
            .await?;
            for (target, owner, noun) in scan_rows {
                nodes.insert(target, (owner, noun));
                remaining.remove(&target);
            }
        }
        if !remaining.is_empty()
            && (before_remaining - remaining.len()) * MAX_PREFIX_SCANS < before_remaining
        {
            return Ok(None);
        }
    }

    if !remaining.is_empty() {
        return Ok(None);
    }
    let complete_owners = nodes
        .values()
        .filter_map(|(owner, _)| *owner)
        .all(|owner| nodes.contains_key(&owner));
    if !complete_owners {
        return Ok(None);
    }
    if Footing::read_on(db).await?.as_ref() != Some(&before) {
        return Ok(None);
    }
    Ok(Some(nodes))
}

async fn direct_children_of_keys_on(
    db: &Surreal<Any>,
    parent_keys: &[Vec<i64>],
    page: usize,
) -> anyhow::Result<Vec<(Vec<i64>, RefU64, String)>> {
    const BATCH_KEYS: usize = 16;
    let mut out = Vec::new();
    for chunk in parent_keys.chunks(BATCH_KEYS) {
        let sql = chunk
            .iter()
            .map(|key| {
                format!(
                    "SELECT VALUE [record::id(id), target, noun ?? ''] FROM {} \
                     WHERE array::len(record::id(id)) = {} LIMIT {page};",
                    subtree_range(key),
                    key.len() + 1
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut resp = db
            .query(sql)
            .await
            .context("按 tree_idx 批量读直接子节点没送达")?
            .check()
            .context("按 tree_idx 批量读直接子节点失败")?;
        for (idx, key) in chunk.iter().enumerate() {
            let rows: Vec<(Vec<i64>, Thing, String)> = resp
                .take(idx)
                .context("解 tree_idx 直接子节点失败")?;
            if is_full(rows.len(), page) {
                let clause = format!("array::len(record::id(id)) = {}", key.len() + 1);
                out.extend(
                    subtree_rows_where_paged_on(db, key, None, Some(&clause), page).await?,
                );
            } else {
                for (row_key, target, noun) in rows {
                    if let Some(refno) = latest_refno(target) {
                        out.push((row_key, refno, noun));
                    }
                }
            }
        }
    }
    Ok(out)
}

/// 等价替代 `aios_core::query_deep_visible_inst_refnos`，基于 `tree_idx` 主键区间。
pub(crate) async fn visible_inst_refnos_on(
    db: &Surreal<Any>,
    root: RefnoEnum,
) -> anyhow::Result<Option<Vec<RefnoEnum>>> {
    if !can_read_live_index() || !(root.is_valid() && root.is_latest()) {
        return Ok(None);
    }
    let root_u64 = root.refno();
    let Some(dbnum) = super::refno_route::refno_dbnum(root_u64) else {
        return Ok(None);
    };
    let Some(before) = Footing::read_on(db)
        .await?
        .filter(|footing| footing.covers(dbnum))
    else {
        return Ok(None);
    };
    let Some((path, self_noun)) = resolve_ready_root_on(db, root_u64).await? else {
        return Ok(None);
    };

    if path.len() >= 3 {
        let Some((_, _, owner_noun)) = root_entry_on(db, &path[..path.len() - 1]).await? else {
            return Ok(None);
        };
        if owner_noun == "BRAN" || owner_noun == "HANG" {
            if Footing::read_on(db).await?.as_ref() != Some(&before) {
                return Ok(None);
            }
            return Ok(Some(vec![root]));
        }
    }

    let mut target_refnos = Vec::new();
    if self_noun == "BRAN" || self_noun == "HANG" {
        let direct = direct_children_of_keys_on(db, &[path], READ_ROWS).await?;
        target_refnos.extend(direct.into_iter().map(|(_, refno, _)| RefnoEnum::from(refno)));
        target_refnos.push(root);
    } else {
        let world_root = (path.len() == 1).then_some(root_u64);
        let mut combined_nouns: Vec<&str> = Vec::with_capacity(
            aios_core::pdms_types::VISBILE_GEO_NOUNS.len() + 2,
        );
        let mut visible_set: HashSet<&str> = HashSet::with_capacity(
            aios_core::pdms_types::VISBILE_GEO_NOUNS.len(),
        );
        for &noun in aios_core::pdms_types::VISBILE_GEO_NOUNS.as_slice() {
            if visible_set.insert(noun) {
                combined_nouns.push(noun);
            }
        }
        for branch_noun in ["BRAN", "HANG"] {
            if !visible_set.contains(branch_noun) {
                combined_nouns.push(branch_noun);
            }
        }
        let combined_clause = format!("noun IN [{}]", nouns_in_clause(&combined_nouns));
        let rows = subtree_rows_where_paged_on(
            db,
            &path,
            world_root,
            Some(&combined_clause),
            READ_ROWS,
        )
        .await?;
        let mut bran_keys = Vec::new();
        for (key, refno, noun) in rows {
            if noun == "BRAN" || noun == "HANG" {
                bran_keys.push(key);
                target_refnos.push(RefnoEnum::from(refno));
            } else if visible_set.contains(noun.as_str()) {
                target_refnos.push(RefnoEnum::from(refno));
            }
        }
        if !bran_keys.is_empty() {
            let children = direct_children_of_keys_on(db, &bran_keys, READ_ROWS).await?;
            target_refnos.extend(children.into_iter().map(|(_, refno, _)| RefnoEnum::from(refno)));
        }
    }

    if Footing::read_on(db).await?.as_ref() != Some(&before) {
        return Ok(None);
    }
    let mut seen = HashSet::with_capacity(target_refnos.len());
    target_refnos.retain(|refno| seen.insert(*refno));
    Ok(Some(target_refnos))
}

/// 等价替代 `aios_core::query_deep_neg_inst_refnos`，基于 `tree_idx` 主键区间。
pub(crate) async fn neg_inst_refnos_on(
    db: &Surreal<Any>,
    root: RefnoEnum,
) -> anyhow::Result<Option<Vec<RefnoEnum>>> {
    if !(root.is_valid() && root.is_latest()) {
        return Ok(None);
    }
    let Some(rows) = subtree_rows_on(
        db,
        root.refno(),
        Some(aios_core::pdms_types::TOTAL_NEG_NOUN_NAMES.as_slice()),
    )
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(
        rows.into_iter()
            .map(|(_, refno, _)| RefnoEnum::from(refno))
            .collect(),
    ))
}

async fn filter_live_intermediate_containers_on(
    db: &Surreal<Any>,
    root_depth: usize,
    rows: Vec<(Vec<i64>, RefU64, String)>,
) -> anyhow::Result<Vec<(RefU64, String)>> {
    let mut intermediate_keys: BTreeSet<Vec<i64>> = BTreeSet::new();
    for (key, ..) in &rows {
        for k in (root_depth + 1)..key.len() {
            intermediate_keys.insert(key[..k].to_vec());
        }
    }
    if intermediate_keys.is_empty() {
        return Ok(rows
            .into_iter()
            .map(|(_, refno, noun)| (refno, noun))
            .collect());
    }
    let all_keys: Vec<Vec<i64>> = intermediate_keys.into_iter().collect();
    let mut live_ancestors: HashSet<Vec<i64>> = HashSet::with_capacity(all_keys.len());
    for chunk in all_keys.chunks(OWNER_QUERY_NODES) {
        let record_ids = chunk
            .iter()
            .map(|key| record(key))
            .collect::<Vec<_>>()
            .join(", ");
        let present: Vec<Vec<i64>> = db
            .query(format!(
                "SELECT VALUE record::id(id) FROM [{record_ids}] WHERE target != NONE;"
            ))
            .await
            .context("校核设备中间容器存活状态没送达")?
            .check()
            .context("校核设备中间容器存活状态失败")?
            .take(0)
            .context("解设备中间容器存活状态失败")?;
        live_ancestors.extend(present);
    }
    Ok(rows
        .into_iter()
        .filter(|(key, ..)| {
            ((root_depth + 1)..key.len()).all(|k| live_ancestors.contains(&key[..k]))
        })
        .map(|(_, refno, noun)| (refno, noun))
        .collect())
}

fn is_equip_terminal_noun(noun: &str) -> bool {
    matches!(noun, "EQUI" | "VALV" | "FLOOR")
}

async fn equip_targets_for_path_on(
    db: &Surreal<Any>,
    root: RefU64,
    path: &[i64],
    self_noun: &str,
    max_depth: usize,
) -> anyhow::Result<Vec<(RefU64, String)>> {
    if is_equip_terminal_noun(self_noun) {
        return Ok(vec![(root, self_noun.to_owned())]);
    }
    let (root_depth, rows) =
        subtree_rows_for_path_on(db, root, path, Some(&["EQUI", "VALV", "FLOOR"]), READ_ROWS)
            .await?;
    let in_depth: Vec<(Vec<i64>, RefU64, String)> = rows
        .into_iter()
        .filter(|(key, ..)| key.len() >= root_depth && key.len() - root_depth <= max_depth)
        .collect();
    let matched_keys: HashSet<Vec<i64>> = in_depth.iter().map(|(key, ..)| key.clone()).collect();
    let unshadowed: Vec<(Vec<i64>, RefU64, String)> = in_depth
        .into_iter()
        .filter(|(key, ..)| !(root_depth..key.len()).any(|k| matched_keys.contains(&key[..k])))
        .collect();
    filter_live_intermediate_containers_on(db, root_depth, unshadowed).await
}

/// 等价替代 `equip_model::collect_live_targets` 的按层扩展，并在 `EQUI`/`VALV`/`FLOOR` 或已删中间容器处停止。
pub(crate) async fn equip_targets_on(
    db: &Surreal<Any>,
    root: RefU64,
    max_depth: usize,
) -> anyhow::Result<Option<Vec<(RefU64, String)>>> {
    if !can_read_live_index() {
        return Ok(None);
    }
    let Some(dbnum) = super::refno_route::refno_dbnum(root) else {
        return Ok(None);
    };
    let Some(before) = Footing::read_on(db)
        .await?
        .filter(|footing| footing.covers(dbnum))
    else {
        return Ok(None);
    };
    let Some((path, self_noun)) = resolve_ready_root_on(db, root).await? else {
        return Ok(None);
    };
    let kept = equip_targets_for_path_on(db, root, &path, &self_noun, max_depth).await?;
    if Footing::read_on(db).await?.as_ref() != Some(&before) {
        return Ok(None);
    }
    Ok(Some(kept))
}

async fn filter_ungenerated_on(
    db: &Surreal<Any>,
    candidates: BTreeSet<RefnoEnum>,
    skip_exist: bool,
) -> anyhow::Result<BTreeSet<RefnoEnum>> {
    if !skip_exist || candidates.is_empty() {
        return Ok(candidates);
    }
    let all: Vec<RefnoEnum> = candidates.into_iter().collect();
    let mut kept = BTreeSet::new();
    for chunk in all.chunks(200) {
        let pe_keys = chunk
            .iter()
            .map(RefnoEnum::to_pe_key)
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT VALUE id FROM [{pe_keys}] \
             WHERE array::len(->inst_relate) = 0 AND array::len(->tubi_relate) = 0;"
        );
        let mut resp = db
            .query(sql)
            .await
            .context("过滤已生成实例没送达")?
            .check()
            .context("过滤已生成实例失败")?;
        for ungen in resp.take::<Vec<RefnoEnum>>(0)? {
            kept.insert(ungen);
        }
    }
    Ok(kept)
}

const INDEX_MULTI_ROOTS: usize = 100;

async fn prepare_footing_batch_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    max_roots: usize,
    respect_staging: bool,
) -> anyhow::Result<Option<(Footing, Vec<RefnoEnum>, Vec<RefnoEnum>)>> {
    let allowed = if respect_staging {
        can_read_live_index()
    } else {
        index_reads_enabled() && aios_core::rs_surreal::direct::active_direct_reads().is_none()
    };
    if !allowed || refnos.is_empty() || refnos.len() > max_roots {
        return Ok(None);
    }
    let Some(before) = Footing::read_on(db).await? else {
        return Ok(None);
    };
    let mut covered = Vec::with_capacity(refnos.len());
    let mut fallback = Vec::new();
    for &root in refnos {
        let r_u64 = root.refno();
        let ok = root.is_valid()
            && root.is_latest()
            && super::refno_route::refno_dbnum(r_u64).is_some_and(|dbnum| before.covers(dbnum));
        if ok {
            covered.push(root);
        } else {
            fallback.push(root);
        }
    }
    Ok(Some((before, covered, fallback)))
}

async fn finish_footing_batch_on<T>(
    db: &Surreal<Any>,
    before: &Footing,
    used_index: bool,
    out: Vec<T>,
    fallback: Vec<RefnoEnum>,
    all_refnos: &[RefnoEnum],
) -> anyhow::Result<(Vec<T>, Vec<RefnoEnum>)> {
    if used_index && Footing::read_on(db).await?.as_ref() != Some(before) {
        return Ok((Vec::new(), all_refnos.to_vec()));
    }
    Ok((out, fallback))
}

async fn collect_multi_root_targets_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    nouns: Option<&[&str]>,
    max_roots: usize,
    respect_staging: bool,
) -> anyhow::Result<(Vec<RefU64>, Vec<RefnoEnum>)> {
    let Some((before, covered, mut fallback)) =
        prepare_footing_batch_on(db, refnos, max_roots, respect_staging).await?
    else {
        return Ok((Vec::new(), refnos.to_vec()));
    };
    let covered_u64: Vec<RefU64> = covered.iter().map(|root| root.refno()).collect();
    let resolved = resolve_ready_roots_on(db, &covered_u64).await?;
    let mut targets = Vec::new();
    let mut used_index = false;
    for root in covered {
        if let Some((path, _)) = resolved.get(&root.refno()) {
            used_index = true;
            let (_, rows) =
                subtree_rows_for_path_on(db, root.refno(), path, nouns, READ_ROWS).await?;
            for (_, target, _) in rows {
                targets.push(target);
            }
        } else {
            fallback.push(root);
        }
    }
    finish_footing_batch_on(db, &before, used_index, targets, fallback, refnos).await
}

/// 批量按相对深度区间 `[min_depth, max_depth]` 读取多根子孙（共享前后各一次 `Footing::read_on`）。
///
/// 返回 `(已走索引的 root -> 子孙列表, 需回退的根列表)`。
/// 当 `require_live_depth1_parent` 为 true 且 `min_depth == 1 && max_depth == 2 && nouns.is_none()` 时，
/// 额外校验 2 层孙件的父键也在 1 层存活集合内，排除已删中间容器下的孤儿孙件。
pub(crate) async fn subtree_depth_nouns_batch_on(
    db: &Surreal<Any>,
    roots: &[RefnoEnum],
    min_depth: usize,
    max_depth: usize,
    nouns: Option<&[&str]>,
    max_roots: usize,
    respect_staging: bool,
    require_live_depth1_parent: bool,
) -> anyhow::Result<(HashMap<RefnoEnum, Vec<RefU64>>, Vec<RefnoEnum>)> {
    if max_depth < min_depth {
        return Ok((HashMap::new(), Vec::new()));
    }
    let Some((before, covered, mut fallback)) =
        prepare_footing_batch_on(db, roots, max_roots, respect_staging).await?
    else {
        return Ok((HashMap::new(), roots.to_vec()));
    };
    let covered_u64: Vec<RefU64> = covered.iter().map(|root| root.refno()).collect();
    let resolved = resolve_ready_roots_on(db, &covered_u64).await?;
    let mut by_root: HashMap<RefnoEnum, Vec<RefU64>> = HashMap::with_capacity(covered.len());
    let mut used_index = false;
    for root in covered {
        let Some((path, _)) = resolved.get(&root.refno()) else {
            fallback.push(root);
            continue;
        };
        used_index = true;
        let (root_depth, rows) =
            subtree_rows_for_path_on(db, root.refno(), path, nouns, READ_ROWS).await?;
        let check_parent =
            require_live_depth1_parent && nouns.is_none() && min_depth == 1 && max_depth == 2;
        let depth1_keys: HashSet<Vec<i64>> = if check_parent {
            rows.iter()
                .filter(|(key, ..)| key.len() == root_depth + 1)
                .map(|(key, ..)| key.clone())
                .collect()
        } else {
            HashSet::new()
        };
        let mut hits = Vec::new();
        for (key, target, _) in rows {
            if key.len() < root_depth {
                continue;
            }
            let rel = key.len() - root_depth;
            if !(min_depth..=max_depth).contains(&rel) {
                continue;
            }
            if check_parent && rel == 2 && !depth1_keys.contains(&key[..root_depth + 1]) {
                continue;
            }
            hits.push(target);
        }
        by_root.insert(root, hits);
    }
    if used_index && Footing::read_on(db).await?.as_ref() != Some(&before) {
        return Ok((HashMap::new(), roots.to_vec()));
    }
    Ok((by_root, fallback))
}

/// 批量读取多根子树（共享前后各一次 `Footing::read_on`），返回已走索引的子孙列表与需回退的根列表。
pub(crate) async fn subtrees_on(
    db: &Surreal<Any>,
    roots: &[RefnoEnum],
    max_roots: usize,
) -> anyhow::Result<(Vec<RefU64>, Vec<RefnoEnum>)> {
    collect_multi_root_targets_on(db, roots, None, max_roots, false).await
}

/// 批量读取多根的设备/阀门/楼板目标（共享前后各一次 `Footing::read_on`），返回命中的 `(refno, noun)` 与需回退的根列表。
pub(crate) async fn equip_targets_batch_on(
    db: &Surreal<Any>,
    roots: &[RefnoEnum],
    max_depth: usize,
    max_roots: usize,
) -> anyhow::Result<(Vec<(RefU64, String)>, Vec<RefnoEnum>)> {
    let Some((before, covered, mut fallback)) =
        prepare_footing_batch_on(db, roots, max_roots, true).await?
    else {
        return Ok((Vec::new(), roots.to_vec()));
    };
    let covered_u64: Vec<RefU64> = covered.iter().map(|root| root.refno()).collect();
    let resolved = resolve_ready_roots_on(db, &covered_u64).await?;
    let mut out = Vec::new();
    let mut used_index = false;
    for root in covered {
        if let Some((path, self_noun)) = resolved.get(&root.refno()) {
            used_index = true;
            let hits =
                equip_targets_for_path_on(db, root.refno(), path, self_noun, max_depth).await?;
            out.extend(hits);
        } else {
            fallback.push(root);
        }
    }
    finish_footing_batch_on(db, &before, used_index, out, fallback, roots).await
}

async fn collect_multi_root_targets_or_fallback_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    nouns: Option<&[&str]>,
) -> (Vec<RefU64>, Vec<RefnoEnum>) {
    match collect_multi_root_targets_on(db, refnos, nouns, INDEX_MULTI_ROOTS, true).await {
        Ok(res) => res,
        Err(error) => {
            log::warn!("[tree_idx] 批量读取层级索引失败，回退 legacy 查询: {error:#}");
            (Vec::new(), refnos.to_vec())
        }
    }
}

/// 等价替代 `aios_core::query_multi_deep_versioned_children_filter_inst`，已索引根走 `tree_idx`，其余回退 `aios_core`。
pub(crate) async fn deep_children_by_noun_filter_inst_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    nouns: &[&str],
    skip_exist: bool,
) -> anyhow::Result<BTreeSet<RefnoEnum>> {
    if refnos.is_empty() {
        return Ok(BTreeSet::new());
    }
    if !can_read_live_index() {
        return aios_core::query_multi_deep_versioned_children_filter_inst(
            refnos, nouns, skip_exist,
        )
        .await;
    }

    let noun_filter = (!nouns.is_empty()).then_some(nouns);
    let (raw_targets, fallback_roots) =
        collect_multi_root_targets_or_fallback_on(db, refnos, noun_filter).await;
    let indexed_targets: BTreeSet<RefnoEnum> =
        raw_targets.into_iter().map(RefnoEnum::from).collect();
    let mut out = filter_ungenerated_on(db, indexed_targets, skip_exist).await?;
    if !fallback_roots.is_empty() {
        out.extend(
            aios_core::query_multi_deep_versioned_children_filter_inst(
                &fallback_roots,
                nouns,
                skip_exist,
            )
            .await?,
        );
    }
    Ok(out)
}

/// 等价替代 `aios_core::query_multi_deep_children_filter_spre`，已索引根走 `tree_idx` 展开，再按 `SPRE`/`CATR` 过滤。
pub(crate) async fn deep_children_filter_spre_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    skip_exist: bool,
) -> anyhow::Result<HashSet<RefnoEnum>> {
    if refnos.is_empty() {
        return Ok(HashSet::new());
    }
    if !can_read_live_index() {
        return aios_core::query_multi_deep_children_filter_spre(refnos.to_vec(), skip_exist).await;
    }

    let (raw_targets, fallback_roots) =
        collect_multi_root_targets_or_fallback_on(db, refnos, None).await;
    let candidates: BTreeSet<RefnoEnum> = raw_targets.into_iter().map(RefnoEnum::from).collect();
    let mut out = HashSet::new();
    if !candidates.is_empty() {
        let tail = if skip_exist {
            " AND array::len(->inst_relate) = 0 AND array::len(->tubi_relate) = 0"
        } else {
            ""
        };
        let all: Vec<RefnoEnum> = candidates.into_iter().collect();
        for chunk in all.chunks(200) {
            let pe_keys = chunk
                .iter()
                .map(RefnoEnum::to_pe_key)
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT VALUE id FROM [{pe_keys}] WHERE (refno.SPRE.id != NONE || refno.CATR.id != NONE){tail};"
            );
            let mut resp = db
                .query(sql)
                .await
                .context("过滤 SPRE/CATR 没送达")?
                .check()
                .context("过滤 SPRE/CATR 失败")?;
            for hit in resp.take::<Vec<RefnoEnum>>(0)? {
                out.insert(hit);
            }
        }
    }
    if !fallback_roots.is_empty() {
        out.extend(
            aios_core::query_multi_deep_children_filter_spre(fallback_roots, skip_exist).await?,
        );
    }
    Ok(out)
}

/// 等价替代 `aios_core::query_multi_filter_deep_children`，已索引根走 `tree_idx`，其余回退 `aios_core`。
pub(crate) async fn multi_filter_deep_children_on(
    db: &Surreal<Any>,
    refnos: &[RefnoEnum],
    nouns: &[&str],
) -> anyhow::Result<HashSet<RefnoEnum>> {
    if refnos.is_empty() {
        return Ok(HashSet::new());
    }
    if !can_read_live_index() {
        return aios_core::query_multi_filter_deep_children(refnos, nouns).await;
    }

    let noun_filter = (!nouns.is_empty()).then_some(nouns);
    let (raw_targets, fallback_roots) =
        collect_multi_root_targets_or_fallback_on(db, refnos, noun_filter).await;
    let mut out: HashSet<RefnoEnum> = raw_targets.into_iter().map(RefnoEnum::from).collect();
    if !fallback_roots.is_empty() {
        out.extend(aios_core::query_multi_filter_deep_children(&fallback_roots, nouns).await?);
    }
    Ok(out)
}

/// 对拍的结果：索引里的行与按 `pe` 行算出来应有的行差在哪。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ParityReport {
    pub dbnum: u32,
    pub state: Option<IndexState>,
    pub ready: bool,
    pub expected_rows: usize,
    pub index_rows: usize,
    /// 应有而索引里没有（或 noun 不对）的行数，和头几个的键。
    pub missing: usize,
    pub missing_sample: Vec<String>,
    /// 索引里有而不该有的行数，和头几个的键。
    pub extra: usize,
    pub extra_sample: Vec<String>,
}

/// 只读对拍：不改索引，不改状态行。
pub(crate) async fn check_dbnum_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<ParityReport> {
    let Some(elements) = elements_on(db, dbnum).await? else {
        anyhow::bail!(
            "dbnum={dbnum} 有 pe 行的 dbnum 列与它的 id 对不上，这个库不建索引，没有可对拍的"
        );
    };
    let desired = index_rows(dbnum, &elements);
    let existing = existing_on(db, dbnum).await?;
    let mut missing = desired
        .rows
        .iter()
        .filter(|(path, row)| existing.get(*path) != Some(&row.noun))
        .map(|(path, _)| record(path))
        .collect::<Vec<_>>();
    let mut extra = existing
        .keys()
        .filter(|path| !desired.rows.contains_key(*path))
        .map(|path| record(path))
        .collect::<Vec<_>>();
    missing.sort();
    extra.sort();
    Ok(ParityReport {
        dbnum,
        state: state_on(db, dbnum).await?,
        ready: ready_on(db, dbnum).await?,
        expected_rows: desired.rows.len(),
        index_rows: existing.len(),
        missing: missing.len(),
        missing_sample: missing.into_iter().take(5).collect(),
        extra: extra.len(),
        extra_sample: extra.into_iter().take(5).collect(),
    })
}

/// 后台对账最近一次对每个库做了什么，给健康接口看。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastReconcile {
    pub dbnum: u32,
    /// `done` / `skipped` / `failed`：后台对账的三种结果。`window`：随数据窗口维护了一次（[`WindowUpkeep`]）。
    pub outcome: &'static str,
    pub report: Option<ReconcileReport>,
    pub note: Option<String>,
}

static NUDGES: OnceLock<tokio::sync::mpsc::UnboundedSender<u32>> = OnceLock::new();
static LAST: Mutex<Vec<LastReconcile>> = Mutex::new(Vec::new());

fn remember(entry: LastReconcile) {
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    last.retain(|known| known.dbnum != entry.dbnum);
    last.push(entry);
    last.sort_by_key(|known| known.dbnum);
}

/// 后台对账最近一次对各库的结果，按 dbnum 升序。
pub fn last_reconciles() -> Vec<LastReconcile> {
    LAST.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// 这个库的水位行刚被写过（数据水位前进、任务收尾、回退、清库）：让后台对账看它一眼。写者落库成功之后调。
/// 后台任务没起（命令行工具、单测）时什么都不做。
pub(crate) fn note_watermark_written(dbnum: u32) {
    if let Some(nudges) = NUDGES.get() {
        let _ = nudges.send(dbnum);
    }
}

/// 起后台对账任务，并把启动时已经有水位的库先排一遍。只起一次；要在 tokio 运行时里调。
pub fn start(dbnums: impl IntoIterator<Item = u32>) {
    let (nudges, mut nudged) = tokio::sync::mpsc::unbounded_channel();
    if NUDGES.set(nudges).is_err() {
        return;
    }
    for dbnum in dbnums {
        note_watermark_written(dbnum);
    }
    tokio::spawn(async move {
        while let Some(first) = nudged.recv().await {
            let mut pending = BTreeSet::from([first]);
            tokio::time::sleep(SETTLE).await;
            while let Ok(more) = nudged.try_recv() {
                pending.insert(more);
            }
            for dbnum in pending {
                reconcile_if_stale(dbnum).await;
            }
        }
    });
}

/// 后台对账的一步：索引已经对到当前水位就不动（水位行被写不等于数据变了，比如只盖了模型水位）。
async fn reconcile_if_stale(dbnum: u32) {
    let outcome = async {
        // 水位行走进程内的镜像。不是设计库、数据还没入库的在这里就停：不为它们问库，也不记一笔。
        let Some(watermark) = DbnumState::read_on(&SUL_DB, dbnum).await? else {
            return Ok(None);
        };
        if !watermark.db_type.eq_ignore_ascii_case("DESI") || watermark.applied_sesno <= 0 {
            return Ok(None);
        }
        // 只看这个库自己：别的库没对齐不是重对这个库的理由。
        if aligned_on(&SUL_DB, dbnum).await? {
            return Ok(None);
        }
        // 状态行对着现在的数据水位、只是此刻有任务在写：数据窗口刚随手维护好而任务还没收尾，或者在跑的是只写模型的任务。
        // 索引是对的，不用重对，也不拿一条「有任务正在写这个库」去盖掉健康接口里上一次的结果。
        if state_on(&SUL_DB, dbnum)
            .await?
            .is_some_and(|state| state.sesno == watermark.applied_sesno)
        {
            return Ok(None);
        }
        reconcile_dbnum_on(&SUL_DB, dbnum).await.map(Some)
    }
    .await;
    match outcome {
        Ok(None) => {}
        Ok(Some(Reconciled::Done(report))) => {
            println!(
                "[tree_idx] dbnum={dbnum} 索引对到水位 {}：{} 行，新写 {}，删 {}，用时 {} ms（读 pe {} ms，读索引 {} ms，写 {} ms）",
                report.sesno,
                report.rows,
                report.written,
                report.removed,
                report.elapsed_ms,
                report.read_pe_ms,
                report.read_index_ms,
                report.write_ms
            );
            remember(LastReconcile {
                dbnum,
                outcome: "done",
                report: Some(report),
                note: None,
            });
        }
        Ok(Some(Reconciled::Skipped(reason))) => {
            log::info!("[tree_idx] dbnum={dbnum} 这次不对账：{reason}");
            remember(LastReconcile {
                dbnum,
                outcome: "skipped",
                report: None,
                note: Some(reason.to_owned()),
            });
        }
        Err(error) => {
            // 状态行此刻不在或者没对上，读的人照旧沿边走；下一次水位行被写或重启时再对。
            log::warn!("[tree_idx] dbnum={dbnum} 对账失败，索引暂不可用: {error:#}");
            remember(LastReconcile {
                dbnum,
                outcome: "failed",
                report: None,
                note: Some(format!("{error:#}")),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::data_interface::write_state::{self, WriteIntent};

    const DB: u32 = 7997;

    /// dbnum 7997 第 `extent` 个 extent 上的元素（`CONTEXT.md`「RefNo 库归属」：库号在 `word0` 的低 13 位）。
    fn at(extent: u32, ref1: u32) -> RefU64 {
        RefU64::from_two_nums(DB | (extent << 13), ref1)
    }

    /// 另一个设计库。
    const OTHER: u32 = 7000;

    /// dbnum 7000 第一个 extent 上的元素。
    fn other(ref1: u32) -> RefU64 {
        RefU64::from_two_nums(OTHER | (1 << 13), ref1)
    }

    fn element(refno: RefU64, owner: Option<RefU64>, noun: &str) -> Element {
        Element {
            refno,
            owner,
            noun: noun.to_owned(),
            deleted: false,
        }
    }

    fn key(path: &[RefU64]) -> Vec<i64> {
        std::iter::once(i64::from(DB))
            .chain(path.iter().map(|refno| packed(*refno)))
            .collect()
    }

    /// 路径从顶往下排。顶上的 WORL 不占一段，它自己的键是 `[dbnum]`，它的成员紧跟在 dbnum 后面；没有属主的库元数据元素
    /// 自己是顶、占一段，键和 WORL 的成员并排；属主不在库里的从自己起算；墓碑行不建行，但它还在别人的属主链上时照样占一段；
    /// 同一个库的另一个 ref0 照常排在链上。结果与传入的顺序无关。
    #[test]
    fn paths_run_from_the_top_down_and_the_world_on_top_takes_no_segment() {
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let equi = at(3, 1);
        let (meta, meta_child) = (at(1, 1), at(2, 70));
        let orphan = at(2, 90);
        let (gone, under_gone) = (at(2, 30), at(2, 31));
        let elements = vec![
            element(equi, Some(zone), "EQUI"),
            element(zone, Some(site), "ZONE"),
            element(site, Some(world), "SITE"),
            element(world, None, "WORL"),
            element(meta, None, "DBMETA"),
            element(meta_child, Some(meta), "DBMDAT"),
            element(orphan, Some(at(2, 999)), "ZONE"),
            Element {
                deleted: true,
                ..element(gone, Some(site), "ZONE")
            },
            element(under_gone, Some(gone), "EQUI"),
        ];
        let index = index_rows(DB, &elements);
        assert!(
            index.foreign_owners.is_empty(),
            "属主不在库里但同属这个库，不算在别的库里"
        );
        assert!(index.extra_worlds.is_empty());
        assert_eq!(index.rows.len(), 8, "墓碑行不建行");
        assert_eq!(index.rows[&key(&[])].target, world, "WORL 的键就是 [dbnum]");
        assert_eq!(index.rows[&key(&[])].noun, "WORL");
        assert_eq!(index.rows[&key(&[site])].noun, "SITE");
        assert_eq!(index.rows[&key(&[site, zone])].target, zone);
        assert_eq!(index.rows[&key(&[site, zone, equi])].target, equi);
        assert_eq!(index.rows[&key(&[meta])].noun, "DBMETA");
        assert_eq!(index.rows[&key(&[meta, meta_child])].target, meta_child);
        assert_eq!(index.rows[&key(&[orphan])].target, orphan);
        assert_eq!(
            index.rows[&key(&[site, gone, under_gone])].target,
            under_gone
        );

        let mut reversed = elements.clone();
        reversed.reverse();
        assert_eq!(index_rows(DB, &reversed), index);
    }

    /// 库里没有 WORL 行时（属主指着一个没入库的 WORL）顶层成员自己是顶，键和有 WORL 行时一样；属主成环不会转不出来，
    /// 环上的 WORL 也只在顶上才不占一段；一个库有两个没删的顶层 WORL 时键相撞，refno 小的那个有行，另一个报出来；
    /// 已删的 WORL 不算，它的成员照样紧跟在 dbnum 后面。
    #[test]
    fn a_missing_world_row_and_a_cycle_are_fine_and_a_second_world_is_reported() {
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let index = index_rows(
            DB,
            &[
                element(site, Some(world), "SITE"),
                element(zone, Some(site), "ZONE"),
            ],
        );
        assert_eq!(index.rows.len(), 2);
        assert_eq!(index.rows[&key(&[site])].target, site);
        assert_eq!(index.rows[&key(&[site, zone])].target, zone);

        let (left, right) = (at(2, 50), at(2, 51));
        let looped = index_rows(
            DB,
            &[
                element(left, Some(right), "ZONE"),
                element(right, Some(left), "ZONE"),
            ],
        );
        assert_eq!(looped.rows.len(), 2, "每个元素仍然恰好一行");
        assert!(looped.extra_worlds.is_empty());

        let second = at(4, 0);
        let two_worlds = index_rows(
            DB,
            &[
                element(second, None, "WORL"),
                element(world, None, "WORL"),
                element(site, Some(second), "SITE"),
            ],
        );
        assert_eq!(two_worlds.extra_worlds, vec![second]);
        assert_eq!(two_worlds.rows.len(), 2, "第二个 WORL 没有行");
        assert_eq!(two_worlds.rows[&key(&[])].target, world);
        assert_eq!(two_worlds.rows[&key(&[site])].target, site);

        let one_gone = index_rows(
            DB,
            &[
                Element {
                    deleted: true,
                    ..element(world, None, "WORL")
                },
                element(second, None, "WORL"),
                element(site, Some(world), "SITE"),
            ],
        );
        assert!(
            one_gone.extra_worlds.is_empty(),
            "已删的 WORL 没有行，不相撞"
        );
        assert_eq!(one_gone.rows.len(), 2);
        assert_eq!(one_gone.rows[&key(&[])].target, second);
        assert_eq!(
            one_gone.rows[&key(&[site])].target,
            site,
            "顶上的 WORL 删没删都不占一段"
        );

        // WORL 不在顶上（数据坏了才会这样）：和别的元素一样占一段。
        let buried = index_rows(
            DB,
            &[
                element(site, None, "SITE"),
                element(world, Some(site), "WORL"),
                element(zone, Some(world), "ZONE"),
            ],
        );
        assert_eq!(buried.rows[&key(&[site, world])].target, world);
        assert_eq!(buried.rows[&key(&[site, world, zone])].target, zone);
    }

    #[test]
    fn ranges_take_the_shape_measured_on_the_database() {
        assert_eq!(record(&[7997, 5, 9]), "tree_idx:[7997, 5, 9]");
        assert_eq!(
            subtree_range(&[7997, 5]),
            "tree_idx:[7997, 5]..=[7997, 5, ..]"
        );
        assert_eq!(library_range(7997), "tree_idx:[7997]..=[7997, ..]");
        assert_eq!(
            rest_of_subtree(&[7997, 5], &[7997, 5, 9, 2]),
            "tree_idx:[7997, 5, 9, 2]>..=[7997, 5, ..]"
        );
        assert_eq!(pe_segment(24381), "pe:24381_0..24381_9999999999");
        assert_eq!(
            render_wipe(7997),
            vec![
                "DELETE tree_idx_state:7997;".to_owned(),
                "DELETE tree_idx:[7997]..=[7997, ..] RETURN NONE;".to_owned(),
            ]
        );
    }

    async fn database() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("tree_idx").use_db("test").await.unwrap();
        db
    }

    async fn seed(db: &Surreal<Any>, sql: impl Into<String>) {
        db.query(sql.into()).await.unwrap().check().unwrap();
    }

    fn pe_row(refno: RefU64, owner: Option<RefU64>, noun: &str) -> String {
        pe_row_in(DB, refno, owner, noun)
    }

    fn pe_row_in(dbnum: u32, refno: RefU64, owner: Option<RefU64>, noun: &str) -> String {
        format!(
            "CREATE {} SET dbnum = {dbnum}, noun = '{noun}', owner = {}, deleted = false;",
            refno.to_pe_key(),
            owner.map_or_else(|| "NONE".to_owned(), |owner| owner.to_pe_key()),
        )
    }

    /// 库的元数据元素：属主是空哨兵 `pe:0_0`，库里没有这一行（实测 MNUM、DBMETA 就是这样）。
    fn meta_row(refno: RefU64, noun: &str) -> String {
        format!(
            "CREATE {} SET dbnum = {DB}, noun = '{noun}', owner = pe:0_0, deleted = false;",
            refno.to_pe_key()
        )
    }

    async fn watermark(db: &Surreal<Any>, db_type: &str, sesno: i32) {
        watermark_of(db, DB, db_type, sesno).await;
    }

    async fn watermark_of(db: &Surreal<Any>, dbnum: u32, db_type: &str, sesno: i32) {
        seed(
            db,
            format!(
                "UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, db_type = '{db_type}', \
                 applied_sesno = {sesno}, sesno = {sesno};"
            ),
        )
        .await;
    }

    async fn done(db: &Surreal<Any>) -> ReconcileReport {
        done_of(db, DB).await
    }

    async fn done_of(db: &Surreal<Any>, dbnum: u32) -> ReconcileReport {
        match reconcile_dbnum_on(db, dbnum).await.unwrap() {
            Reconciled::Done(report) => report,
            Reconciled::Skipped(reason) => panic!("dbnum={dbnum} 没对账：{reason}"),
        }
    }

    async fn subtree(db: &Surreal<Any>, root: RefU64) -> Option<HashSet<RefU64>> {
        subtree_on(db, root)
            .await
            .unwrap()
            .map(|subtree| subtree.into_iter().collect())
    }

    fn set<const N: usize>(refnos: [RefU64; N]) -> Option<HashSet<RefU64>> {
        Some(refnos.into_iter().collect())
    }

    /// 建索引、按索引取子树；再对一遍什么都不写；库变了（移动、删除、新增、换类型）且水位前进之后，
    /// 索引先变成不可用，对账只落差异，然后按新的层级取子树。
    #[tokio::test]
    async fn reconcile_builds_the_index_then_only_writes_what_changed() {
        let db = database().await;
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let (equi, pipe, sube) = (at(2, 30), at(2, 40), at(3, 7));
        let meta = at(1, 1);
        seed(
            &db,
            [
                meta_row(meta, "MNUM"),
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(pipe, Some(site), "PIPE"),
            ]
            .join("\n"),
        )
        .await;
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("没有水位行")
        );
        assert_eq!(subtree(&db, site).await, None, "索引不可用时交回老路");

        watermark(&db, "DESI", 5).await;
        let first = done(&db).await;
        assert_eq!(
            (
                first.sesno,
                first.elements,
                first.rows,
                first.written,
                first.removed
            ),
            (5, 6, 6, 6, 0)
        );
        assert!(ready_on(&db, DB).await.unwrap());
        assert_eq!(
            subtree(&db, world).await,
            set([world, site, zone, equi, pipe]),
            "和 WORL 并排的元数据元素不在 WORL 的子树里"
        );
        assert_eq!(subtree(&db, meta).await, set([meta]));
        assert_eq!(subtree(&db, site).await, set([site, zone, equi, pipe]));
        assert_eq!(subtree(&db, zone).await, set([zone, equi]));
        assert_eq!(subtree(&db, equi).await, set([equi]));
        assert_eq!(subtree(&db, at(2, 999)).await, None, "库里没有的节点");
        let again = done(&db).await;
        assert_eq!((again.rows, again.written, again.removed), (6, 0, 0));
        assert!(ready_on(&db, DB).await.unwrap());

        // 一个窗口：equi 挪到 pipe 底下，zone 删掉，equi 底下新增一个，pipe 换了类型；数据水位前进到 6。
        seed(
            &db,
            format!(
                "UPDATE {equi} SET owner = {pipe};\nUPDATE {zone} SET deleted = true;\n{}\n\
                 UPDATE {pipe} SET noun = 'BRAN';",
                pe_row(sube, Some(equi), "SUBE"),
                equi = equi.to_pe_key(),
                pipe = pipe.to_pe_key(),
                zone = zone.to_pe_key(),
            ),
        )
        .await;
        watermark(&db, "DESI", 6).await;
        assert!(
            !ready_on(&db, DB).await.unwrap(),
            "水位前进了，索引还停在 5"
        );
        assert_eq!(subtree(&db, site).await, None);
        let second = done(&db).await;
        assert_eq!((second.sesno, second.elements, second.rows), (6, 7, 6));
        assert_eq!(second.removed, 2, "zone 与旧位置上的 equi");
        assert_eq!(
            second.written, 3,
            "换了类型的 pipe、新位置上的 equi、新增的 sube"
        );
        assert_eq!(subtree(&db, site).await, set([site, pipe, equi, sube]));
        assert_eq!(subtree(&db, pipe).await, set([pipe, equi, sube]));
        assert_eq!(subtree(&db, zone).await, None, "已删的节点不在索引里");

        let parity = check_dbnum_on(&db, DB).await.unwrap();
        assert!(parity.ready);
        assert_eq!(
            (
                parity.expected_rows,
                parity.index_rows,
                parity.missing,
                parity.extra
            ),
            (6, 6, 0, 0)
        );
        assert_eq!(parity.state, Some(IndexState { sesno: 6, rows: 6 }));
        // 索引被人动过：对拍报得出来。
        seed(
            &db,
            format!("DELETE {};", record(&key(&[site, pipe, equi, sube]))),
        )
        .await;
        let broken = check_dbnum_on(&db, DB).await.unwrap();
        assert_eq!((broken.missing, broken.extra), (1, 0));
        // 索引标着能用却对不上：再对一遍补回来。
        let repaired = done(&db).await;
        assert_eq!((repaired.written, repaired.removed), (1, 0));
        assert!(ready_on(&db, DB).await.unwrap());
    }

    /// 写数据面的任务一开工索引就不能用，任务在写的时候也不对账；任务收尾后即使水位没动（失败回退），
    /// 也要重新对过才能用。只写模型的任务开工不作废索引。整库清除连索引行一起删。
    #[tokio::test]
    async fn the_index_is_unusable_from_the_first_write_of_a_data_task_until_reconciled() {
        let db = database().await;
        let (world, site) = (at(1, 0), at(2, 10));
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;
        assert!(ready_on(&db, DB).await.unwrap());

        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly),
        )
        .await;
        assert!(
            state_on(&db, DB).await.unwrap().is_some(),
            "只写模型的任务不作废索引"
        );
        assert!(!ready_on(&db, DB).await.unwrap(), "但有任务在写时一律不用");
        seed(&db, write_state::render_mark_finished(DB)).await;
        assert!(ready_on(&db, DB).await.unwrap());

        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 6, WriteIntent::ApplyWindow),
        )
        .await;
        assert_eq!(state_on(&db, DB).await.unwrap(), None);
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("有任务正在写这个库")
        );
        seed(&db, write_state::render_mark_finished(DB)).await;
        assert!(!ready_on(&db, DB).await.unwrap(), "水位没动也要重新对过");
        done(&db).await;
        assert!(ready_on(&db, DB).await.unwrap());

        for sql in render_wipe(DB) {
            seed(&db, sql).await;
        }
        assert!(!ready_on(&db, DB).await.unwrap());
        assert!(existing_on(&db, DB).await.unwrap().is_empty());
    }

    /// 初始化入库时直接写索引（ADR-114 D3）：写下的索引行与整库对账算出来的一模一样，库里原有的旧索引行一并清掉；
    /// 任务还在写时不可用，收尾那一笔提交就可用，不用等后台对账；属主行缺失的元素照实记进状态行。
    #[tokio::test]
    async fn an_initialization_writes_the_index_a_full_reconcile_would() {
        let db = database().await;
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let (equi, pipe, sube) = (at(2, 30), at(2, 40), at(3, 7));
        let meta = at(1, 1);
        // 属主那一行不在库里。
        let stray = at(2, 50);
        let elements = vec![
            element(meta, None, "MNUM"),
            element(world, None, "WORL"),
            element(site, Some(world), "SITE"),
            element(zone, Some(site), "ZONE"),
            element(equi, Some(zone), "EQUI"),
            element(pipe, Some(site), "PIPE"),
            element(sube, Some(equi), "SUBE"),
            element(stray, Some(at(2, 999)), "PIPE"),
        ];
        watermark(&db, "DESI", 0).await;
        seed(
            &db,
            write_state::render_mark_writing(DB, 0, 5, WriteIntent::Initialize),
        )
        .await;
        seed(
            &db,
            [
                meta_row(meta, "MNUM"),
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(pipe, Some(site), "PIPE"),
                pe_row(sube, Some(equi), "SUBE"),
                pe_row(stray, Some(at(2, 999)), "PIPE"),
            ]
            .join("\n"),
        )
        .await;
        let leftover = IndexRow {
            target: at(2, 77),
            noun: "GONE".to_owned(),
        };
        seed(
            &db,
            format!(
                "INSERT INTO {TABLE} [{}] RETURN NONE;",
                render_row(&key(&[at(2, 77)]), &leftover)
            ),
        )
        .await;

        let (statements, index) = render_ingest(DB, &elements).unwrap();
        assert_eq!(
            index,
            IngestIndex {
                rows: 8,
                elements: 8,
                dangling: 1
            }
        );
        for sql in statements {
            seed(&db, sql).await;
        }
        assert!(!ready_on(&db, DB).await.unwrap(), "任务还在写，不用");

        let end = crate::data_interface::task_end::TaskEnd {
            dbnum: DB,
            target_sesno: 5,
            data: Some(crate::data_interface::task_end::TaskDataOutcome {
                confirmed_empty: false,
                tree_index: Some(index),
            }),
            target_time: None,
            model: None,
            model_base_sesno: Some(0),
        };
        seed(&db, crate::data_interface::task_end::render_task_end_tail(&end)).await;
        assert!(ready_on(&db, DB).await.unwrap(), "收尾那一笔提交就可用");
        let state = state_on(&db, DB).await.unwrap().expect("状态行");
        assert_eq!((state.sesno, state.rows), (5, 8));
        let dangling: Option<i64> = db
            .query(format!("SELECT VALUE dangling FROM ONLY {STATE_TABLE}:{DB};"))
            .await
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(dangling, Some(1));
        assert_eq!(subtree(&db, site).await, set([site, zone, equi, pipe, sube]));
        assert_eq!(subtree(&db, at(2, 77)).await, None, "旧索引行已清掉");

        let report = done(&db).await;
        assert_eq!(
            (report.rows, report.written, report.removed, report.dangling),
            (8, 0, 0, 1),
            "整库对账一行都不用改"
        );
    }

    /// 通道失败清库、核对不通过未写状态行、中途中断（没走到收尾），三种情况下索引都必须不可用。
    #[tokio::test]
    async fn failed_mismatched_or_interrupted_initialization_never_becomes_ready() {
        let db = database().await;
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let elements = vec![
            element(world, None, "WORL"),
            element(site, Some(world), "SITE"),
            element(zone, Some(site), "ZONE"),
        ];
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;
        assert!(ready_on(&db, DB).await.unwrap());

        let (statements, index) = render_ingest(DB, &elements).unwrap();
        assert!(!statements.is_empty());

        // 1. 通道失败 + 清库（先标记 writing 作废状态行，写一部分后按 render_wipe 清掉，未收尾）。
        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 6, WriteIntent::Initialize),
        )
        .await;
        seed(&db, statements[0].clone()).await;
        for sql in render_wipe(DB) {
            seed(&db, sql).await;
        }
        assert!(
            !ready_on(&db, DB).await.unwrap(),
            "通道失败清库后索引不得就绪"
        );

        // 2. 核对不通过（elements 与 pe_count 对不上，收尾传入 tree_index: None）。
        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 6, WriteIntent::Initialize),
        )
        .await;
        for sql in &statements {
            seed(&db, sql.clone()).await;
        }
        let mismatched_end = crate::data_interface::task_end::TaskEnd {
            dbnum: DB,
            target_sesno: 6,
            data: Some(crate::data_interface::task_end::TaskDataOutcome {
                confirmed_empty: false,
                tree_index: None,
            }),
            target_time: None,
            model: None,
            model_base_sesno: Some(0),
        };
        seed(
            &db,
            crate::data_interface::task_end::render_task_end_tail(&mismatched_end),
        )
        .await;
        assert!(
            !ready_on(&db, DB).await.unwrap(),
            "核对不通过未写状态行时不得就绪"
        );
        assert_eq!(state_on(&db, DB).await.unwrap(), None);

        // 3. 中途中断（索引行已进库，但进程崩溃在收尾之前）。
        seed(
            &db,
            write_state::render_mark_writing(DB, 6, 7, WriteIntent::Initialize),
        )
        .await;
        for sql in &statements {
            seed(&db, sql.clone()).await;
        }
        assert_ne!(index.rows, 0);
        assert!(
            !ready_on(&db, DB).await.unwrap(),
            "未走到收尾写入状态行之前不得就绪"
        );
    }

    /// 入库时不能建索引的库与对账同一套判据：一行都不写，留给后台对账。
    #[test]
    fn an_initialization_does_not_index_a_library_the_reconcile_would_skip() {
        let (world, site) = (at(1, 0), at(2, 10));
        assert_eq!(
            render_ingest(DB, &[element(site, Some(other(1)), "SITE")]).unwrap_err(),
            "这个库有元素的属主在别的库里"
        );
        assert_eq!(
            render_ingest(DB, &[element(other(1), None, "SITE")]).unwrap_err(),
            "有元素的 refno 不属于这个库"
        );
        assert_eq!(
            render_ingest(
                DB,
                &[element(world, None, "WORL"), element(at(1, 5), None, "WORL")]
            )
            .unwrap_err(),
            "这个库有不止一个 WORL"
        );
        let (statements, index) = render_ingest(DB, &[]).unwrap();
        assert_eq!(statements.len(), 1, "空库只清旧行");
        assert_eq!(index, IngestIndex::default());
    }

    /// 按索引取祖先：自己在前、顶在后，各带 noun；顶上的 WORL 不在里面；库的元数据元素只有自己；
    /// WORL 自己、库里没有的节点、有任务在写时都回 `None`，调用方照旧沿 owner 走。
    #[tokio::test]
    async fn ancestors_come_from_the_index_key_while_the_index_is_usable() {
        let db = database().await;
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let (equi, sube) = (at(2, 30), at(3, 7));
        let meta = at(1, 1);
        seed(
            &db,
            [
                meta_row(meta, "MNUM"),
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(sube, Some(equi), "SUBE"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        assert_eq!(indexed_ancestors_on(&db, sube).await.unwrap(), None, "没对账之前不可用");
        done(&db).await;
        assert_eq!(
            indexed_ancestors_on(&db, sube).await.unwrap(),
            Some(vec![
                (sube, "SUBE".to_owned()),
                (equi, "EQUI".to_owned()),
                (zone, "ZONE".to_owned()),
                (site, "SITE".to_owned()),
            ])
        );
        assert_eq!(
            indexed_ancestors_on(&db, meta).await.unwrap(),
            Some(vec![(meta, "MNUM".to_owned())])
        );
        assert_eq!(indexed_ancestors_on(&db, world).await.unwrap(), None, "WORL 的键只有 dbnum");
        assert_eq!(indexed_ancestors_on(&db, at(2, 999)).await.unwrap(), None);

        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly),
        )
        .await;
        assert_eq!(indexed_ancestors_on(&db, sube).await.unwrap(), None, "有任务在写时不用");
    }

    /// 目录库不建；数据还没入库的不建；有两个没删的顶层 WORL 的不建（两个的键都是 `[dbnum]`）；
    /// 有行的 `dbnum` 列与它的 id 对不上的不建（按主键圈不全）。原来对好的也作废。
    #[tokio::test]
    async fn libraries_that_must_not_be_indexed_are_skipped() {
        let db = database().await;
        let (world, second) = (at(1, 0), at(4, 0));
        seed(&db, pe_row(world, None, "WORL")).await;
        watermark(&db, "CATA", 5).await;
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("不是设计库")
        );
        watermark(&db, "DESI", 0).await;
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("数据还没入库")
        );
        watermark(&db, "DESI", 5).await;
        done(&db).await;
        assert!(ready_on(&db, DB).await.unwrap());

        // 第二个顶层 WORL。多出来的那个删掉（落成墓碑）以后恢复。
        seed(&db, pe_row(second, None, "WORL")).await;
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("这个库有不止一个 WORL")
        );
        assert!(!ready_on(&db, DB).await.unwrap(), "原来对好的也作废");
        seed(
            &db,
            format!("UPDATE {} SET deleted = true;", second.to_pe_key()),
        )
        .await;
        let report = done(&db).await;
        assert_eq!((report.elements, report.rows), (2, 1), "已删的 WORL 没有行");
        assert!(ready_on(&db, DB).await.unwrap());

        // 这个库的 id 段里混进一行 `dbnum` 列写着别的库的。
        let intruder = at(2, 5).to_pe_key();
        seed(
            &db,
            format!(
                "CREATE {intruder} SET dbnum = 7000, noun = 'SITE', owner = NONE, deleted = false;"
            ),
        )
        .await;
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("有 pe 行的 dbnum 列与它的 id 对不上")
        );
        assert!(!ready_on(&db, DB).await.unwrap(), "原来对好的也作废");
        seed(&db, format!("DELETE {intruder};")).await;
        done(&db).await;

        // 这个库有一行落在别的库的 id 段里。
        let stray = RefU64::from_two_nums(7000 | (1 << 13), 9).to_pe_key();
        seed(
            &db,
            format!(
                "CREATE {stray} SET dbnum = {DB}, noun = 'SITE', owner = NONE, deleted = false;"
            ),
        )
        .await;
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("有 pe 行的 dbnum 列与它的 id 对不上")
        );
        assert!(check_dbnum_on(&db, DB).await.is_err());
    }

    /// 分页读和一句读完读到的是同一批行：`pe` 行跨三个 extent，翻页的地方落在段的边上和段的中间都试到；
    /// 索引行和子树的目标同理。
    #[tokio::test]
    async fn paged_reads_return_the_same_rows_as_one_big_read() {
        let db = database().await;
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let (equi, pipe, sube, far) = (at(2, 30), at(2, 40), at(3, 7), at(3, 8));
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(pipe, Some(site), "PIPE"),
                pe_row(sube, Some(equi), "SUBE"),
                pe_row(far, Some(equi), "SUBE"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        assert_eq!(
            pe_segments_on(&db, DB).await.unwrap(),
            Some(vec![word0_of(DB, 1), word0_of(DB, 2), word0_of(DB, 3)])
        );

        async fn refnos(db: &Surreal<Any>, page: usize) -> HashSet<RefU64> {
            elements_paged_on(db, DB, page)
                .await
                .unwrap()
                .unwrap()
                .into_iter()
                .map(|element| element.refno)
                .collect()
        }
        let whole = refnos(&db, 1000).await;
        assert_eq!(whole.len(), 7);
        for page in [1, 2, 3, 4] {
            assert_eq!(refnos(&db, page).await, whole, "一页 {page} 行");
        }

        done(&db).await;
        let rows = existing_paged_on(&db, DB, 1000).await.unwrap();
        assert_eq!(rows.len(), 7);
        for page in [1, 2, 3] {
            assert_eq!(
                existing_paged_on(&db, DB, page).await.unwrap(),
                rows,
                "一页 {page} 行"
            );
        }

        let path = path_on(&db, site).await.unwrap().unwrap();
        async fn targets(
            db: &Surreal<Any>,
            path: &[i64],
            first: usize,
            page: usize,
        ) -> HashSet<RefU64> {
            targets_paged_on(db, path, first, page)
                .await
                .unwrap()
                .into_iter()
                .filter_map(latest_refno)
                .collect()
        }
        let under_site = [site, zone, equi, pipe, sube, far]
            .into_iter()
            .collect::<HashSet<_>>();
        assert_eq!(targets(&db, &path, 1000, 1000).await, under_site);
        for (first, page) in [(1, 1), (2, 2), (6, 4), (3, 1000)] {
            assert_eq!(
                targets(&db, &path, first, page).await,
                under_site,
                "先取 {first} 行，一页 {page} 行"
            );
        }
    }

    /// 属主在别的库里的元素：别的库那个节点的子树按索引取会漏掉它，所以这个库整库不建。
    #[tokio::test]
    async fn a_library_with_an_owner_in_another_library_is_not_indexed() {
        let db = database().await;
        let (world, site) = (at(1, 0), at(2, 10));
        let elsewhere = RefU64::from_two_nums(7000 | (1 << 13), 5);
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(elsewhere), "SITE"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("这个库有元素的属主在别的库里")
        );
        assert!(!ready_on(&db, DB).await.unwrap());
    }

    /// 只要有一个设计库没对齐，全部设计库的索引都不用：刚入库还没对账的、有任务在写的（哪怕只写模型）、
    /// 有元素挂在别的库的节点底下因而建不了的。最后一种是这条规矩的来由：被挂的那个库自己的索引是对齐的，
    /// 按前缀取那个节点的子树却漏了挂在底下的元素。不是设计库的不算数。
    #[tokio::test]
    async fn one_design_library_out_of_step_takes_every_index_out_of_use() {
        let db = database().await;
        let (world, site) = (at(1, 0), at(2, 10));
        let (other_world, other_site, hanging) = (other(0), other(10), other(20));
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row_in(OTHER, other_world, None, "WORL"),
                pe_row_in(OTHER, other_site, Some(other_world), "SITE"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;
        assert!(ready_on(&db, DB).await.unwrap(), "有数据的设计库只有这一个");

        // 第二个设计库的数据入库了，还没对账。
        watermark_of(&db, OTHER, "DESI", 3).await;
        assert!(!ready_on(&db, DB).await.unwrap());
        assert_eq!(subtree(&db, site).await, None);
        assert!(
            aligned_on(&db, DB).await.unwrap(),
            "这个库自己是对齐的，后台不为它重对"
        );
        done_of(&db, OTHER).await;
        assert!(ready_on(&db, DB).await.unwrap());
        assert!(ready_on(&db, OTHER).await.unwrap());
        assert_eq!(subtree(&db, site).await, set([site]));
        assert_eq!(
            subtree(&db, other_world).await,
            set([other_world, other_site])
        );

        // 第二个库有任务在写。
        seed(
            &db,
            write_state::render_mark_writing(OTHER, 3, 3, WriteIntent::ModelOnly),
        )
        .await;
        assert!(!ready_on(&db, DB).await.unwrap());
        assert_eq!(subtree(&db, site).await, None);
        seed(&db, write_state::render_mark_finished(OTHER)).await;
        assert!(ready_on(&db, DB).await.unwrap());

        // 第二个库多了一个元素，挂在这个库的 SITE 底下。
        seed(&db, pe_row_in(OTHER, hanging, Some(site), "ZONE")).await;
        watermark_of(&db, OTHER, "DESI", 4).await;
        assert_eq!(
            reconcile_dbnum_on(&db, OTHER).await.unwrap(),
            Reconciled::Skipped("这个库有元素的属主在别的库里")
        );
        assert!(aligned_on(&db, DB).await.unwrap());
        assert_eq!(
            existing_on(&db, DB).await.unwrap().len(),
            2,
            "这个库的索引行一行没变，里面没有挂在 SITE 底下的那个元素"
        );
        assert!(!ready_on(&db, DB).await.unwrap());
        assert_eq!(subtree(&db, site).await, None, "交回老路，沿边走不会漏");

        // 那个元素没了，第二个库重新对上：恢复。
        seed(&db, format!("DELETE {};", hanging.to_pe_key())).await;
        done_of(&db, OTHER).await;
        assert!(ready_on(&db, DB).await.unwrap());

        // 目录库有数据、没有索引：不碍事，它自己也不算能用。
        watermark_of(&db, 5052, "CATA", 9).await;
        assert!(ready_on(&db, DB).await.unwrap());
        assert!(!ready_on(&db, 5052).await.unwrap());
        assert_eq!(subtree(&db, site).await, set([site]));
    }

    /// 读的人前后各拍一张全部设计库的状态。中间有任务开过工、或者索引被重新对过，两张就不一样，
    /// 哪怕水位和行数都和原来相同。
    #[tokio::test]
    async fn the_footing_changes_whenever_a_task_starts_or_the_index_is_rebuilt() {
        let db = database().await;
        let (world, site) = (at(1, 0), at(2, 10));
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
            ]
            .join("\n"),
        )
        .await;
        assert_eq!(
            Footing::read_on(&db).await.unwrap(),
            Some(Footing {
                libraries: Vec::new()
            }),
            "一个有数据的设计库都没有：拍得出来，但哪个库都不在里面"
        );
        assert!(!ready_on(&db, DB).await.unwrap());

        watermark(&db, "DESI", 5).await;
        assert_eq!(Footing::read_on(&db).await.unwrap(), None, "还没对账");
        done(&db).await;
        let first = Footing::read_on(&db).await.unwrap().expect("对齐了");
        assert!(first.covers(DB) && !first.covers(OTHER));
        assert_eq!(
            Footing::read_on(&db).await.unwrap().as_ref(),
            Some(&first),
            "什么都没发生，两张一样"
        );

        // 只写模型的任务开工又收尾：水位和状态行都没动，开工时刻变了。
        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly),
        )
        .await;
        assert_eq!(Footing::read_on(&db).await.unwrap(), None);
        seed(&db, write_state::render_mark_finished(DB)).await;
        let second = Footing::read_on(&db).await.unwrap().expect("收尾后又对齐");
        assert_ne!(second, first);

        // 写数据面的任务开工、没推进水位就收尾、重新对账：水位和行数都和原来一样，状态行是新写的。
        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 6, WriteIntent::ApplyWindow),
        )
        .await;
        seed(&db, write_state::render_mark_finished(DB)).await;
        assert_eq!(Footing::read_on(&db).await.unwrap(), None);
        done(&db).await;
        let third = Footing::read_on(&db).await.unwrap().expect("重新对过");
        assert_ne!(third, second);
        assert_eq!(
            state_on(&db, DB).await.unwrap(),
            Some(IndexState { sesno: 5, rows: 2 })
        );
    }

    fn owner_edge(owner: RefU64, slot: usize, child: RefU64) -> String {
        format!(
            "INSERT RELATION INTO pe_owner [{{ id: pe_owner:[{owner}, {slot}], in: {child}, out: {owner} }}];",
            owner = owner.to_pe_key(),
            child = child.to_pe_key(),
        )
    }

    /// 库函数 `fn::tree_path` / `fn::subtree` 与后端算的是同一个键、同一棵子树。索引不能用时库函数沿 `pe_owner` 走，
    /// 结果相同；`fn::tree_idx_ready` 与 [`ready_on`] 同一个判断。这条测试顺带钉住 common.surql 里那几句在这个引擎上解析得过。
    #[tokio::test]
    async fn the_database_functions_agree_with_the_backend() {
        let db = database().await;
        crate::data_interface::embedded_surql::define_embedded_functions_on(&db)
            .await
            .unwrap();
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let (equi, pipe) = (at(3, 30), at(2, 40));
        let meta = at(1, 1);
        seed(
            &db,
            [
                meta_row(meta, "DBMETA"),
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(pipe, Some(site), "PIPE"),
                owner_edge(world, 0, site),
                owner_edge(site, 0, zone),
                owner_edge(site, 1, pipe),
                owner_edge(zone, 0, equi),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;

        // 函数回的是一个数组，库里没有这个元素时回 NONE：按「一组行」取回来，NONE 换成空数组再取。
        async fn sql_path(db: &Surreal<Any>, refno: RefU64) -> Option<Vec<i64>> {
            let path: Vec<i64> = db
                .query(format!(
                    "RETURN fn::tree_path({}) ?? [];",
                    refno.to_pe_key()
                ))
                .await
                .unwrap()
                .check()
                .unwrap()
                .take(0)
                .unwrap();
            (!path.is_empty()).then_some(path)
        }
        async fn sql_subtree(db: &Surreal<Any>, refno: RefU64) -> HashSet<RefU64> {
            let things: Vec<Thing> = db
                .query(format!("RETURN fn::subtree({});", refno.to_pe_key()))
                .await
                .unwrap()
                .check()
                .unwrap()
                .take(0)
                .unwrap();
            things.into_iter().filter_map(latest_refno).collect()
        }
        async fn sql_ready(db: &Surreal<Any>) -> bool {
            db.query(format!("RETURN fn::tree_idx_ready({DB});"))
                .await
                .unwrap()
                .check()
                .unwrap()
                .take::<Option<bool>>(0)
                .unwrap()
                .unwrap()
        }

        for refno in [world, site, zone, equi, pipe, meta] {
            assert_eq!(
                sql_path(&db, refno).await,
                path_on(&db, refno).await.unwrap(),
                "{refno}"
            );
        }
        assert_eq!(sql_path(&db, world).await, Some(key(&[])));
        assert_eq!(sql_path(&db, equi).await, Some(key(&[site, zone, equi])));
        assert_eq!(sql_path(&db, meta).await, Some(key(&[meta])));
        assert_eq!(sql_path(&db, at(2, 999)).await, None);
        assert_eq!(path_on(&db, at(2, 999)).await.unwrap(), None);

        // 索引还没建：库函数沿 pe_owner 走。
        assert!(!sql_ready(&db).await);
        let whole = [world, site, zone, equi, pipe]
            .into_iter()
            .collect::<HashSet<_>>();
        let under_site = [site, zone, equi, pipe].into_iter().collect::<HashSet<_>>();
        assert_eq!(sql_subtree(&db, world).await, whole);
        assert_eq!(sql_subtree(&db, site).await, under_site);
        assert!(sql_subtree(&db, at(2, 999)).await.is_empty());
        async fn sql_typed(db: &Surreal<Any>, refno: RefU64, nouns: &str) -> HashSet<RefU64> {
            let things: Vec<Thing> = db
                .query(format!(
                    "RETURN fn::find_deep_children_types({}, [{nouns}]);",
                    refno.to_pe_key()
                ))
                .await
                .unwrap()
                .check()
                .unwrap()
                .take(0)
                .unwrap();
            things.into_iter().filter_map(latest_refno).collect()
        }
        let typed = [equi, pipe].into_iter().collect::<HashSet<_>>();
        assert_eq!(sql_typed(&db, site, "'EQUI', 'PIPE'").await, typed, "沿 pe_owner 走");
        assert!(sql_typed(&db, at(2, 999), "'EQUI'").await.is_empty());

        // 建好之后：库函数走索引，结果与后端相同。拆掉一条 pe_owner 边来证明走的确实是索引。
        done(&db).await;
        assert!(sql_ready(&db).await);
        assert!(ready_on(&db, DB).await.unwrap());
        seed(&db, format!("DELETE {}->pe_owner;", equi.to_pe_key())).await;
        assert_eq!(
            sql_subtree(&db, world).await,
            whole,
            "和 WORL 并排的元数据元素不在 WORL 的子树里"
        );
        assert_eq!(
            Some(sql_subtree(&db, world).await),
            subtree(&db, world).await
        );
        assert_eq!(sql_subtree(&db, site).await, under_site);
        assert_eq!(Some(sql_subtree(&db, zone).await), subtree(&db, zone).await);
        assert_eq!(
            sql_typed(&db, site, "'EQUI', 'PIPE'").await,
            typed,
            "走索引：拆掉的那条边不影响"
        );
        assert_eq!(Some(sql_subtree(&db, meta).await), subtree(&db, meta).await);
        assert_eq!(subtree(&db, meta).await, set([meta]));

        // 键的规则版本不是现在这一版：两边都说不能用（`fn::tree_idx_ready` 里写的数要与 `LAYOUT` 一致）。
        seed(
            &db,
            format!("UPDATE {STATE_TABLE}:{DB} SET layout = {};", LAYOUT - 1),
        )
        .await;
        assert!(!sql_ready(&db).await);
        assert!(!ready_on(&db, DB).await.unwrap());
        seed(
            &db,
            format!("UPDATE {STATE_TABLE}:{DB} SET layout = {LAYOUT};"),
        )
        .await;
        assert!(sql_ready(&db).await);
        assert!(ready_on(&db, DB).await.unwrap());

        // 有任务在写：两边都说不能用。
        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly),
        )
        .await;
        assert!(!sql_ready(&db).await);
        assert!(!ready_on(&db, DB).await.unwrap());
        seed(&db, write_state::render_mark_finished(DB)).await;
        assert!(sql_ready(&db).await);
        assert!(ready_on(&db, DB).await.unwrap());

        // 别的设计库没对齐：两边都说不能用，库函数退回沿 pe_owner 走（上面拆掉了 equi 的边，所以走不到它）。
        watermark_of(&db, OTHER, "DESI", 3).await;
        assert!(!sql_ready(&db).await);
        assert!(!ready_on(&db, DB).await.unwrap());
        assert_eq!(
            sql_subtree(&db, site).await,
            [site, zone, pipe].into_iter().collect::<HashSet<_>>()
        );
        // 目录库有数据不算数。
        watermark_of(&db, OTHER, "CATA", 3).await;
        assert!(sql_ready(&db).await);
        assert!(ready_on(&db, DB).await.unwrap());
        assert_eq!(sql_subtree(&db, site).await, under_site);
    }

    /// WORL 的键是 `[dbnum]`，那一段是整个库。取它的子树时，和它并排的元素（库的元数据元素和它们底下的、属主那一行
    /// 不在库里的和它们底下的）都不算；翻页翻在哪都一样。别的根照旧是一段前缀。
    #[tokio::test]
    async fn the_world_subtree_leaves_out_whatever_sits_beside_the_world() {
        let db = database().await;
        let (world, site, zone, equi) = (at(1, 0), at(2, 10), at(2, 20), at(3, 30));
        let (number, meta, meta_child) = (at(1, 1), at(2, 70), at(2, 71));
        let (orphan, under_orphan) = (at(2, 90), at(2, 91));
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                meta_row(number, "MNUM"),
                meta_row(meta, "DBMETA"),
                pe_row(meta_child, Some(meta), "DBMDAT"),
                pe_row(orphan, Some(at(2, 999)), "ZONE"),
                pe_row(under_orphan, Some(orphan), "EQUI"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        let report = done(&db).await;
        assert_eq!((report.elements, report.rows), (9, 9), "每个没删的元素一行");
        assert_eq!(path_on(&db, world).await.unwrap(), Some(key(&[])));
        assert_eq!(path_on(&db, site).await.unwrap(), Some(key(&[site])));
        assert_eq!(
            path_on(&db, equi).await.unwrap(),
            Some(key(&[site, zone, equi]))
        );
        assert_eq!(
            path_on(&db, meta_child).await.unwrap(),
            Some(key(&[meta, meta_child]))
        );
        assert_eq!(
            path_on(&db, under_orphan).await.unwrap(),
            Some(key(&[orphan, under_orphan]))
        );

        let under_world = set([world, site, zone, equi]);
        assert_eq!(subtree(&db, world).await, under_world);
        for page in [1, 2, 3, 4, 100] {
            let paged = world_targets_paged_on(&db, &key(&[]), world, page)
                .await
                .unwrap()
                .into_iter()
                .filter_map(latest_refno)
                .collect::<HashSet<_>>();
            assert_eq!(Some(paged), under_world, "一页 {page} 行");
        }
        assert_eq!(
            existing_on(&db, DB).await.unwrap().len(),
            9,
            "整个库的区间比 WORL 的子树多出并排的那几个"
        );
        assert_eq!(subtree(&db, number).await, set([number]));
        assert_eq!(subtree(&db, meta).await, set([meta, meta_child]));
        assert_eq!(subtree(&db, orphan).await, set([orphan, under_orphan]));
        assert_eq!(subtree(&db, site).await, set([site, zone, equi]));

        // 元数据元素删了、它底下的还在：仍然不算在 WORL 的子树里。
        seed(
            &db,
            format!("UPDATE {} SET deleted = true;", meta.to_pe_key()),
        )
        .await;
        watermark(&db, "DESI", 6).await;
        assert_eq!(done(&db).await.removed, 1);
        assert_eq!(subtree(&db, world).await, under_world);

        // WORL 自己删了：索引里没有它这一行，交回老路。它的成员的键不变。
        seed(
            &db,
            format!("UPDATE {} SET deleted = true;", world.to_pe_key()),
        )
        .await;
        watermark(&db, "DESI", 7).await;
        let report = done(&db).await;
        assert_eq!((report.written, report.removed), (0, 1));
        assert_eq!(subtree(&db, world).await, None);
        assert_eq!(subtree(&db, site).await, set([site, zone, equi]));
    }

    /// 状态行记着键是按哪一版规则算的。没有这一格（旧规则写的）或者数不对的状态行当它不在：索引不能用，
    /// 对账把旧规则的行换成现在的规则。
    #[tokio::test]
    async fn a_state_row_from_another_layout_does_not_count() {
        let db = database().await;
        let (world, site) = (at(1, 0), at(2, 10));
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        // 旧规则（WORL 占一段）建的索引：两行，状态行里没有 layout 这一格。
        seed(
            &db,
            format!(
                "INSERT INTO {TABLE} [{{ id: [{DB}, {w}], target: {world_pe}, noun: 'WORL' }}, \
                 {{ id: [{DB}, {w}, {s}], target: {site_pe}, noun: 'SITE' }}];\n\
                 UPSERT {STATE_TABLE}:{DB} SET dbnum = {DB}, sesno = 5, rows = 2, built_at = time::now();",
                w = packed(world),
                s = packed(site),
                world_pe = world.to_pe_key(),
                site_pe = site.to_pe_key(),
            ),
        )
        .await;
        assert_eq!(state_on(&db, DB).await.unwrap(), None);
        assert!(!ready_on(&db, DB).await.unwrap());
        assert_eq!(subtree(&db, site).await, None);

        let report = done(&db).await;
        assert_eq!((report.rows, report.written, report.removed), (2, 2, 2));
        assert_eq!(
            state_on(&db, DB).await.unwrap(),
            Some(IndexState { sesno: 5, rows: 2 })
        );
        assert!(ready_on(&db, DB).await.unwrap());
        assert_eq!(subtree(&db, world).await, set([world, site]));
        let rows = existing_on(&db, DB).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.contains_key(&key(&[])) && rows.contains_key(&key(&[site])));

        // 版本号不对的也一样。索引行本来就对，对账只把状态行写回来。
        seed(
            &db,
            format!("UPDATE {STATE_TABLE}:{DB} SET layout = {};", LAYOUT + 1),
        )
        .await;
        assert!(!ready_on(&db, DB).await.unwrap());
        let again = done(&db).await;
        assert_eq!((again.written, again.removed), (0, 0));
        assert!(ready_on(&db, DB).await.unwrap());
    }

    #[test]
    fn the_upkeep_switch_is_on_unless_switched_off_in_so_many_words() {
        for raw in [None, Some(""), Some("  "), Some("1"), Some("on")] {
            assert!(switch_is_on(raw), "{raw:?}");
        }
        for raw in ["0", "false", "OFF", " no "] {
            assert!(!switch_is_on(Some(raw)), "{raw:?}");
        }
    }

    fn moved(refno: RefU64, owner: RefU64) -> String {
        format!(
            "UPDATE {} SET owner = {};",
            refno.to_pe_key(),
            owner.to_pe_key()
        )
    }

    fn gone(refno: RefU64) -> String {
        format!("UPDATE {} SET deleted = true;", refno.to_pe_key())
    }

    fn retyped(refno: RefU64, noun: &str) -> String {
        format!("UPDATE {} SET noun = '{noun}';", refno.to_pe_key())
    }

    /// 一个数据窗口照生产的次序走一遍：开工（先把索引对到的水位抄到标记行上，再作废状态行）→ 记下变更元素窗口前的行 →
    /// 改 `pe` 行 → 随手维护索引 → 推进水位的那一笔里写回状态行 → 任务收尾。回维护的结果；`None` = 这一窗没有随手维护。
    async fn window(
        db: &Surreal<Any>,
        to: i32,
        changed: &[RefU64],
        pe_changes: String,
    ) -> Option<UpkeepReport> {
        let from = DbnumState::read_on(db, DB)
            .await
            .unwrap()
            .expect("水位行")
            .applied_sesno;
        seed(
            db,
            write_state::render_mark_writing(DB, from, to, WriteIntent::ApplyWindow),
        )
        .await;
        let upkeep = match try_begin_window_on(db, DB, changed.iter().copied(), SERIAL_WAIT)
            .await
            .unwrap()
        {
            Ok(upkeep) => Some(upkeep),
            Err(reason) => {
                // 测试失败时这一行会和断言一起打出来。
                println!("这一窗开工时不随手维护：{reason}");
                None
            }
        };
        if !pe_changes.is_empty() {
            seed(db, pe_changes).await;
        }
        let kept = match upkeep {
            Some(upkeep) => upkeep.finish_on(db).await,
            None => None,
        };
        let restore = kept
            .as_ref()
            .map_or_else(String::new, |kept| render_restore_state(DB, kept.rows));
        seed(
            db,
            format!(
                "BEGIN TRANSACTION;\n\
                 UPSERT dbnum_watermark:{DB} SET applied_sesno = {to}, sesno = {to};\n\
                 {restore}\n\
                 COMMIT TRANSACTION;"
            ),
        )
        .await;
        seed(db, write_state::render_mark_finished(DB)).await;
        kept
    }

    /// 索引和按 `pe` 行整库重算的逐行相同，状态行上的行数对，而且现在就能用。
    async fn assert_in_step(db: &Surreal<Any>, what: &str) {
        let parity = check_dbnum_on(db, DB).await.unwrap();
        assert_eq!(
            (parity.missing, parity.extra),
            (0, 0),
            "{what}：缺 {:?}，多 {:?}",
            parity.missing_sample,
            parity.extra_sample
        );
        assert!(parity.ready, "{what}：索引现在就能用");
        assert_eq!(
            parity.state.map(|state| state.rows as usize),
            Some(parity.index_rows),
            "{what}：状态行上的行数"
        );
    }

    /// 数据窗口随手维护索引：新增的插、删除的删、换类型的改、搬家的连同名下没变的子孙换前缀，嵌套着搬也对。
    /// 每一窗写的行数只跟这一窗动到的元素有关；任务一收尾索引就能用，后台不用再整库对账。
    #[tokio::test]
    async fn a_data_window_changes_only_the_index_rows_it_touched() {
        let db = database().await;
        let (world, site, yard, shed) = (at(1, 0), at(2, 10), at(2, 20), at(2, 21));
        let (equi, sube, pipe, bran) = (at(2, 30), at(2, 31), at(2, 40), at(3, 41));
        let meta = at(1, 1);
        seed(
            &db,
            [
                meta_row(meta, "MNUM"),
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(yard, Some(site), "ZONE"),
                pe_row(shed, Some(site), "ZONE"),
                pe_row(equi, Some(yard), "EQUI"),
                pe_row(sube, Some(equi), "SUBE"),
                pe_row(pipe, Some(yard), "PIPE"),
                pe_row(bran, Some(pipe), "BRAN"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        let built = done(&db).await;
        assert_eq!((built.rows, built.dangling), (9, 0));

        // 窗口一：equi 底下新增一个 box，equi 自己只改了属性，pipe 换了类型，sube 删了。
        let new_box = at(3, 50);
        let kept = window(
            &db,
            6,
            &[new_box, equi, pipe, sube],
            [
                pe_row(new_box, Some(equi), "BOX"),
                retyped(pipe, "HVAC"),
                gone(sube),
            ]
            .join("\n"),
        )
        .await
        .expect("开工时索引对齐着，随手维护");
        assert_eq!(
            (
                kept.changed,
                kept.written,
                kept.removed,
                kept.moved,
                kept.rows
            ),
            (4, 2, 1, 0, 9),
            "写的是新增的 box 和换了类型的 pipe，删的是 sube"
        );
        assert_in_step(&db, "窗口一").await;
        assert_eq!(
            state_on(&db, DB).await.unwrap(),
            Some(IndexState { sesno: 6, rows: 9 })
        );
        assert!(
            aligned_on(&db, DB).await.unwrap(),
            "后台看一眼：对齐着，不用对账"
        );
        assert_eq!(
            subtree(&db, yard).await,
            set([yard, equi, new_box, pipe, bran])
        );

        // 窗口二：yard 连同底下的整棵子树从 site 挪到 shed 底下。变更名单里只有 yard 和成员表变了的两个属主。
        let kept = window(&db, 7, &[yard, site, shed], moved(yard, shed))
            .await
            .expect("随手维护");
        assert_eq!(
            (kept.moved, kept.written, kept.removed, kept.rows),
            (1, 5, 5, 9),
            "yard 和它名下四个没变的子孙换了前缀"
        );
        assert_in_step(&db, "窗口二").await;
        assert_eq!(
            path_on(&db, bran).await.unwrap(),
            Some(key(&[site, shed, yard, pipe, bran]))
        );
        assert_eq!(
            subtree(&db, shed).await,
            set([shed, yard, equi, new_box, pipe, bran])
        );

        // 窗口三：嵌套着来。pipe 从 yard 底下挪到 site 底下，yard 自己又挪回 site 底下，equi 连同底下的 box 删了，
        // bran 底下新增一个。
        let tube = at(3, 60);
        let kept = window(
            &db,
            8,
            &[pipe, yard, equi, new_box, tube, site, shed, bran],
            [
                moved(pipe, site),
                moved(yard, site),
                gone(equi),
                gone(new_box),
                pe_row(tube, Some(bran), "TUBI"),
            ]
            .join("\n"),
        )
        .await
        .expect("随手维护");
        assert_eq!(
            (kept.written, kept.removed, kept.moved, kept.rows),
            (4, 5, 5, 8)
        );
        assert_in_step(&db, "窗口三").await;
        assert_eq!(
            path_on(&db, tube).await.unwrap(),
            Some(key(&[site, pipe, bran, tube]))
        );
        assert_eq!(
            subtree(&db, site).await,
            set([site, yard, shed, pipe, bran, tube])
        );
        assert_eq!(subtree(&db, world).await.map(|all| all.len()), Some(7));

        // 窗口四：什么元素都没变，只推进水位。
        let kept = window(&db, 9, &[], String::new()).await.expect("随手维护");
        assert_eq!(
            (kept.changed, kept.written, kept.removed, kept.rows),
            (0, 0, 0, 8)
        );
        assert_in_step(&db, "窗口四").await;
        assert_eq!(
            state_on(&db, DB).await.unwrap(),
            Some(IndexState { sesno: 9, rows: 8 })
        );
    }

    /// 搬一棵大子树：它窗口前的那一段区间分几页读，删和写分几句发。页故意压到 100 行；
    /// 1201 行过了一句写的上限（[`WRITE_ROWS`]）和两句删的上限（[`DELETE_KEYS`]）。
    #[tokio::test]
    async fn a_moved_subtree_bigger_than_a_page_goes_over_page_by_page() {
        const PAIRS: u32 = 600;
        const MOVED_ROWS: usize = 1 + 2 * PAIRS as usize;
        const PAGE: usize = 100;
        const _: () = assert!(
            MOVED_ROWS > WRITE_ROWS && MOVED_ROWS > 2 * DELETE_KEYS && MOVED_ROWS > 12 * PAGE
        );

        let db = database().await;
        let (world, near, far, zone) = (at(1, 0), at(2, 1), at(2, 2), at(2, 3));
        // zone 底下 600 个 EQUI，每个 EQUI 底下一个 BOX。
        let mut rows = vec![
            pe_row(world, None, "WORL"),
            pe_row(near, Some(world), "SITE"),
            pe_row(far, Some(world), "SITE"),
            pe_row(zone, Some(near), "ZONE"),
        ];
        let mut under_zone = HashSet::from([zone]);
        for index in 0..PAIRS {
            let (equi, boxe) = (at(3, 2 * index), at(3, 2 * index + 1));
            rows.push(pe_row(equi, Some(zone), "EQUI"));
            rows.push(pe_row(boxe, Some(equi), "BOX"));
            under_zone.extend([equi, boxe]);
        }
        seed(&db, rows.join("\n")).await;
        watermark(&db, "DESI", 5).await;
        let built = done(&db).await;
        assert_eq!((built.rows, built.dangling), (3 + MOVED_ROWS, 0));

        // 照 `window` 的次序走一遍，只是把读区间的页压小：zone 连同底下没变的 1200 个元素从 near 挪到 far 底下。
        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 6, WriteIntent::ApplyWindow),
        )
        .await;
        let mut upkeep = begin_window_on(&db, DB, [zone, near, far])
            .await
            .expect("开工时索引对齐着，随手维护");
        upkeep.page = PAGE;
        seed(&db, moved(zone, far)).await;
        let kept = upkeep.finish_on(&db).await.expect("随手维护");
        assert_eq!(
            (kept.moved, kept.written, kept.removed, kept.rows),
            (1, MOVED_ROWS, MOVED_ROWS, (3 + MOVED_ROWS) as u64),
            "zone 和它名下的每一行都换了前缀"
        );
        seed(
            &db,
            format!(
                "BEGIN TRANSACTION;\n\
                 UPSERT dbnum_watermark:{DB} SET applied_sesno = 6, sesno = 6;\n\
                 {}\n\
                 COMMIT TRANSACTION;",
                render_restore_state(DB, kept.rows)
            ),
        )
        .await;
        seed(&db, write_state::render_mark_finished(DB)).await;
        assert_in_step(&db, "搬完大子树").await;

        assert_eq!(subtree(&db, near).await, set([near]));
        let mut under_far = under_zone.clone();
        under_far.insert(far);
        assert_eq!(subtree(&db, far).await, Some(under_far));
        assert_eq!(subtree(&db, zone).await, Some(under_zone));
    }

    /// 随手维护管不了的窗口不硬来：状态行不写回，任务收尾后整库对账，索引照样是对的。
    /// 管不了的情形：开工时索引没对齐；窗口中途失败过（抄下来的那一格只用一次）；有元素的属主那一行不在库里；
    /// 属主在别的库里；属主成环；动到 WORL 自己；变更元素不属于这个库；正好有对账在跑。
    #[tokio::test]
    async fn windows_the_upkeep_cannot_follow_are_left_to_the_full_reconcile() {
        let db = database().await;
        let (world, site, zone, equi) = (at(1, 0), at(2, 10), at(2, 20), at(2, 30));
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;

        // 开工时索引还没建。
        let first = at(2, 31);
        assert_eq!(
            window(&db, 6, &[first], pe_row(first, Some(zone), "EQUI")).await,
            None
        );
        assert!(!ready_on(&db, DB).await.unwrap(), "状态行没有写回");
        assert_eq!(done(&db).await.dangling, 0);
        assert_in_step(&db, "整库对过").await;

        // 只写模型的任务不作废状态行、也不抄那一格；它后面的数据窗口照样随手维护。
        seed(
            &db,
            write_state::render_mark_writing(DB, 6, 6, WriteIntent::ModelOnly),
        )
        .await;
        seed(&db, write_state::render_mark_finished(DB)).await;
        let second = at(2, 32);
        assert!(
            window(&db, 7, &[second], pe_row(second, Some(zone), "EQUI"))
                .await
                .is_some()
        );
        assert_in_step(&db, "模型任务之后的数据窗口").await;

        // 窗口中途失败：开了工、动了 `pe` 行，没走到尾事务。重来的那一次读不到抄下来的那一格，不随手维护。
        let third = at(2, 33);
        seed(
            &db,
            write_state::render_mark_writing(DB, 7, 8, WriteIntent::ApplyWindow),
        )
        .await;
        let abandoned = begin_window_on(&db, DB, [third]).await;
        assert!(abandoned.is_some());
        seed(&db, pe_row(third, Some(zone), "EQUI")).await;
        drop(abandoned);
        seed(&db, write_state::render_mark_finished(DB)).await;
        assert!(!ready_on(&db, DB).await.unwrap());
        assert_eq!(window(&db, 8, &[third], retyped(third, "BOX")).await, None);
        done(&db).await;
        assert_in_step(&db, "失败之后重来再整库对过").await;

        // 新元素的属主那一行不在库里：这一窗不管。对账记下库里有这样的元素，之后每一窗都整库对账，
        // 直到那个属主入了库再对一遍。
        let stray = at(2, 40);
        assert_eq!(
            window(&db, 9, &[stray], pe_row(stray, Some(at(2, 999)), "ZONE")).await,
            None
        );
        assert_eq!(done(&db).await.dangling, 1);
        assert_in_step(&db, "有属主行缺失的元素").await;
        let fourth = at(2, 34);
        assert_eq!(
            window(&db, 10, &[fourth], pe_row(fourth, Some(zone), "EQUI")).await,
            None,
            "库里有属主行缺失的元素，不随手维护"
        );
        seed(&db, pe_row(at(2, 999), Some(site), "ZONE")).await;
        let report = done(&db).await;
        assert_eq!(report.dangling, 0);
        assert_eq!(
            (report.written, report.removed),
            (3, 1),
            "新入库的属主、上一窗新增的、换到属主名下的 stray"
        );
        assert_in_step(&db, "属主入库之后").await;

        // 属主在别的库里。
        let abroad = at(2, 41);
        assert_eq!(
            window(&db, 11, &[abroad], pe_row(abroad, Some(other(5)), "ZONE")).await,
            None
        );
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("这个库有元素的属主在别的库里")
        );
        seed(&db, moved(abroad, zone)).await;
        done(&db).await;
        assert_in_step(&db, "跨库的属主改回来之后").await;

        // 属主成环：zone 挪到自己名下的 equi 底下。
        assert_eq!(window(&db, 12, &[zone], moved(zone, equi)).await, None);
        done(&db).await;
        seed(&db, moved(zone, site)).await;
        watermark(&db, "DESI", 13).await;
        done(&db).await;
        assert_in_step(&db, "环解开之后").await;

        // 动到 WORL 自己：多出一个 WORL、WORL 删了。
        let second_world = at(4, 0);
        assert_eq!(
            window(&db, 14, &[second_world], pe_row(second_world, None, "WORL")).await,
            None
        );
        assert_eq!(
            reconcile_dbnum_on(&db, DB).await.unwrap(),
            Reconciled::Skipped("这个库有不止一个 WORL")
        );
        seed(&db, gone(second_world)).await;
        done(&db).await;
        assert_eq!(window(&db, 15, &[world], gone(world)).await, None);
        done(&db).await;
        assert_in_step(&db, "WORL 删了之后").await;
        // WORL 只改了属性的窗口照常维护。
        seed(
            &db,
            format!("UPDATE {} SET deleted = false;", world.to_pe_key()),
        )
        .await;
        watermark(&db, "DESI", 16).await;
        done(&db).await;
        assert!(window(&db, 17, &[world], String::new()).await.is_some());
        assert_in_step(&db, "WORL 只改了属性").await;

        // 变更元素的 refno 不属于这个库。
        assert_eq!(window(&db, 18, &[other(7)], String::new()).await, None);
        done(&db).await;

        // 别的库在跑对账时，不挡本库随手维护；同库正在对账则等不到就不维护。
        seed(
            &db,
            write_state::render_mark_writing(DB, 18, 19, WriteIntent::ApplyWindow),
        )
        .await;
        let other_reconciling = reconcile_lock(DB + 1).lock_owned().await;
        let window_with_other = begin_window_within_on(&db, DB, [equi], Duration::ZERO).await;
        assert!(window_with_other.is_some());
        drop(window_with_other);
        drop(other_reconciling);
        seed(&db, write_state::render_mark_finished(DB)).await;
        done(&db).await;

        seed(
            &db,
            write_state::render_mark_writing(DB, 18, 19, WriteIntent::ApplyWindow),
        )
        .await;
        let reconciling = reconcile_lock(DB).lock_owned().await;
        assert!(
            begin_window_within_on(&db, DB, [equi], Duration::ZERO)
                .await
                .is_none()
        );
        drop(reconciling);
        seed(&db, write_state::render_mark_finished(DB)).await;
        done(&db).await;
        assert_in_step(&db, "最后").await;
    }

    /// 随机造窗口：每一窗里新增、删除（整枝删或者只删自己）、换类型、搬家（可以搬到已删的元素底下）、删掉的重新加回来
    /// 混着来，同一个元素一窗里可以动几次。每一窗之后索引都和按 `pe` 行整库重算的逐行相同，全程没有整库对账。
    #[tokio::test]
    async fn random_windows_leave_the_index_as_a_full_rebuild_would() {
        struct Dice(u64);
        impl Dice {
            fn roll(&mut self, sides: usize) -> usize {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                (self.0 % sides as u64) as usize
            }
        }
        struct Node {
            owner: Option<RefU64>,
            deleted: bool,
        }
        // `refno` 在不在 `ancestor` 名下（含自己）。
        fn is_under(
            nodes: &std::collections::BTreeMap<RefU64, Node>,
            refno: RefU64,
            ancestor: RefU64,
        ) -> bool {
            let mut current = Some(refno);
            while let Some(node) = current {
                if node == ancestor {
                    return true;
                }
                current = nodes[&node].owner;
            }
            false
        }

        for start in [0x9E37_79B9_7F4A_7C15_u64, 0x2545_F491_4F6C_DD1D, 20_261_202] {
            let db = database().await;
            let mut dice = Dice(start);
            let world = at(1, 0);
            let mut nodes = std::collections::BTreeMap::new();
            nodes.insert(
                world,
                Node {
                    owner: None,
                    deleted: false,
                },
            );
            let mut serial = 0u32;
            let mut rows = vec![pe_row(world, None, "WORL")];
            for _ in 0..40 {
                let owners = nodes.keys().copied().collect::<Vec<_>>();
                let owner = owners[dice.roll(owners.len())];
                serial += 1;
                let refno = at(2, serial);
                nodes.insert(
                    refno,
                    Node {
                        owner: Some(owner),
                        deleted: false,
                    },
                );
                rows.push(pe_row(refno, Some(owner), "ZONE"));
            }
            seed(&db, rows.join("\n")).await;
            watermark(&db, "DESI", 5).await;
            done(&db).await;

            for round in 0..25 {
                let mut changed = BTreeSet::new();
                let mut sql = Vec::new();
                for _ in 0..1 + dice.roll(6) {
                    let all = nodes.keys().copied().collect::<Vec<_>>();
                    let pick = all[dice.roll(all.len())];
                    match dice.roll(6) {
                        // 新增，挂在随便哪个元素底下（已删的也行）。
                        0 | 1 => {
                            serial += 1;
                            let refno = at(3, serial);
                            nodes.insert(
                                refno,
                                Node {
                                    owner: Some(pick),
                                    deleted: false,
                                },
                            );
                            sql.push(pe_row(refno, Some(pick), "EQUI"));
                            changed.extend([refno, pick]);
                        }
                        // 删除：一半整枝删，一半只删自己（名下的留着，属主是墓碑）。
                        2 if pick != world => {
                            let whole_branch = dice.roll(2) == 0;
                            for refno in all {
                                if refno == pick || (whole_branch && is_under(&nodes, refno, pick))
                                {
                                    nodes.get_mut(&refno).unwrap().deleted = true;
                                    sql.push(gone(refno));
                                    changed.insert(refno);
                                }
                            }
                        }
                        // 换类型。
                        3 if pick != world => {
                            sql.push(retyped(pick, &format!("N{round}")));
                            changed.insert(pick);
                        }
                        // 搬家：不搬到自己名下。
                        4 if pick != world => {
                            let owner = all[dice.roll(all.len())];
                            if !is_under(&nodes, owner, pick) {
                                nodes.get_mut(&pick).unwrap().owner = Some(owner);
                                sql.push(moved(pick, owner));
                                changed.extend([pick, owner]);
                            }
                        }
                        // 删掉的重新加回来。
                        5 if nodes[&pick].deleted => {
                            nodes.get_mut(&pick).unwrap().deleted = false;
                            sql.push(format!("UPDATE {} SET deleted = false;", pick.to_pe_key()));
                            changed.insert(pick);
                        }
                        _ => {}
                    }
                }
                let what = format!("种子 {start:#x} 第 {round} 窗");
                let changed = changed.into_iter().collect::<Vec<_>>();
                let kept = window(&db, 6 + round, &changed, sql.join("\n")).await;
                assert!(kept.is_some(), "{what}：没有随手维护");
                assert_in_step(&db, &what).await;
            }
        }
    }

    #[tokio::test]
    async fn subtree_rows_filters_by_noun_excludes_world_metadata_and_rejects_tombstone_root() {
        let db = database().await;
        let (world, site, equi, box1, box2, meta, meta_box) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 21),
            at(2, 22),
            at(1, 1),
            at(1, 2),
        );
        let dead_site = at(2, 99);
        seed(
            &db,
            [
                meta_row(meta, "MNUM"),
                pe_row(meta_box, Some(meta), "BOX"),
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(equi, Some(site), "EQUI"),
                pe_row(box1, Some(equi), "BOX"),
                pe_row(box2, Some(equi), "BOX"),
                pe_row(dead_site, Some(world), "SITE"),
                format!("UPDATE {} SET deleted = true;", dead_site.to_pe_key()),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        for page in [1usize, 2, 10] {
            let (_, boxes) = subtree_rows_with_depth_paged_on(&db, world, Some(&["BOX"]), page)
                .await
                .unwrap()
                .expect("indexed");
            let box_set: HashSet<RefU64> = boxes.into_iter().map(|(_, r, _)| r).collect();
            assert_eq!(box_set, HashSet::from([box1, box2]), "page={page}");
        }

        let empty = subtree_rows_on(&db, equi, Some(&[]))
            .await
            .unwrap()
            .expect("live root");
        assert!(empty.is_empty());
        assert!(
            subtree_rows_on(&db, dead_site, Some(&["BOX"]))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn visible_and_neg_inst_queries_match_bran_hang_and_geo_noun_semantics() {
        let db = database().await;
        let (world, site, equi, box1, bran, elbo, deep_under_elbo, nbox) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 21),
            at(2, 30),
            at(2, 31),
            at(2, 32),
            at(2, 22),
        );
        let dead_sub = at(2, 23);
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(equi, Some(site), "EQUI"),
                pe_row(box1, Some(equi), "BOX"),
                pe_row(nbox, Some(equi), "NBOX"),
                pe_row(dead_sub, Some(equi), "BOX"),
                format!("UPDATE {} SET deleted = true;", dead_sub.to_pe_key()),
                pe_row(bran, Some(site), "BRAN"),
                pe_row(elbo, Some(bran), "ELBO"),
                pe_row(deep_under_elbo, Some(elbo), "SPCO"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        let site_vis: HashSet<RefnoEnum> = visible_inst_refnos_on(&db, RefnoEnum::from(site))
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            site_vis,
            HashSet::from([
                RefnoEnum::from(bran),
                RefnoEnum::from(elbo),
                RefnoEnum::from(box1),
            ]),
        );

        let bran_vis: HashSet<RefnoEnum> = visible_inst_refnos_on(&db, RefnoEnum::from(bran))
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            bran_vis,
            HashSet::from([RefnoEnum::from(bran), RefnoEnum::from(elbo)])
        );

        let elbo_vis = visible_inst_refnos_on(&db, RefnoEnum::from(elbo))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(elbo_vis, vec![RefnoEnum::from(elbo)]);

        let site_negs: HashSet<RefnoEnum> = neg_inst_refnos_on(&db, RefnoEnum::from(site))
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(site_negs, HashSet::from([RefnoEnum::from(nbox)]));
    }

    #[tokio::test]
    async fn equip_targets_respects_max_depth_and_stops_descending_at_equi_valv_floor() {
        let db = database().await;
        let (
            world,
            site,
            zone,
            equi,
            nested_valve_in_equi,
            pipe,
            bran,
            valv,
            deeper_under_valv,
            sbfr,
            deep_equi,
        ) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 21),
            at(2, 22),
            at(2, 30),
            at(2, 31),
            at(2, 32),
            at(2, 33),
            at(2, 40),
            at(2, 41),
        );
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(nested_valve_in_equi, Some(equi), "VALV"),
                pe_row(pipe, Some(zone), "PIPE"),
                pe_row(bran, Some(pipe), "BRAN"),
                pe_row(valv, Some(bran), "VALV"),
                pe_row(deeper_under_valv, Some(valv), "EQUI"),
                pe_row(sbfr, Some(zone), "SBFR"),
                pe_row(deep_equi, Some(sbfr), "EQUI"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        let found: HashSet<(RefU64, String)> = equip_targets_on(&db, site, 4)
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(
            found,
            HashSet::from([
                (equi, "EQUI".to_owned()),
                (valv, "VALV".to_owned()),
                (deep_equi, "EQUI".to_owned()),
            ]),
        );

        let shallow: HashSet<(RefU64, String)> = equip_targets_on(&db, site, 2)
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(shallow, HashSet::from([(equi, "EQUI".to_owned())]));
    }

    #[tokio::test]
    async fn deep_children_filter_inst_and_spre_match_predicate_with_and_without_skip_exist() {
        let db = database().await;
        let (world, site, equi, box_new, box_gen, valv_new, valv_gen, valv_spre_gen) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 21),
            at(2, 22),
            at(2, 30),
            at(2, 31),
            at(2, 32),
        );
        let box_new_pe = box_new.to_pe_key();
        let box_gen_pe = box_gen.to_pe_key();
        let valv_new_pe = valv_new.to_pe_key();
        let valv_gen_pe = valv_gen.to_pe_key();
        let valv_spre_gen_pe = valv_spre_gen.to_pe_key();
        seed(
            &db,
            format!(
                "{world_pe}\n{site_pe}\n{eq_pe}\n{bn}\n{bg}\n{vn}\n{vg}\n{vsg}\n\
                 CREATE SPRE:⟨1_1⟩ SET noun = 'SPCO';\n\
                 CREATE CATR:⟨1_2⟩ SET noun = 'SCOM';\n\
                 CREATE BOX:{bn_id} SET SPRE = NONE;\n\
                 CREATE BOX:{bg_id} SET SPRE = NONE;\n\
                 CREATE VALV:{vn_id} SET SPRE = SPRE:⟨1_1⟩;\n\
                 CREATE VALV:{vg_id} SET SPRE = NONE, CATR = CATR:⟨1_2⟩;\n\
                 CREATE VALV:{vsg_id} SET SPRE = SPRE:⟨1_1⟩, CATR = NONE;\n\
                 UPDATE {box_new_pe} SET refno = BOX:{bn_id};\n\
                 UPDATE {box_gen_pe} SET refno = BOX:{bg_id};\n\
                 UPDATE {valv_new_pe} SET refno = VALV:{vn_id};\n\
                 UPDATE {valv_gen_pe} SET refno = VALV:{vg_id};\n\
                 UPDATE {valv_spre_gen_pe} SET refno = VALV:{vsg_id};\n\
                 RELATE {box_gen_pe}->inst_relate->inst_info:⟨g1⟩;\n\
                 RELATE {valv_gen_pe}->inst_relate->inst_info:⟨g2⟩;\n\
                 RELATE {valv_spre_gen_pe}->inst_relate->inst_info:⟨g3⟩;",
                world_pe = pe_row(world, None, "WORL"),
                site_pe = pe_row(site, Some(world), "SITE"),
                eq_pe = pe_row(equi, Some(site), "EQUI"),
                bn = pe_row(box_new, Some(equi), "BOX"),
                bg = pe_row(box_gen, Some(equi), "BOX"),
                vn = pe_row(valv_new, Some(site), "VALV"),
                vg = pe_row(valv_gen, Some(site), "VALV"),
                vsg = pe_row(valv_spre_gen, Some(site), "VALV"),
                bn_id = box_new.0,
                bg_id = box_gen.0,
                vn_id = valv_new.0,
                vg_id = valv_gen.0,
                vsg_id = valv_spre_gen.0,
            ),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        let boxes_all = deep_children_by_noun_filter_inst_on(
            &db,
            &[RefnoEnum::from(site)],
            &["BOX"],
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            boxes_all,
            BTreeSet::from([RefnoEnum::from(box_new), RefnoEnum::from(box_gen)])
        );
        let boxes_unbuilt = deep_children_by_noun_filter_inst_on(
            &db,
            &[RefnoEnum::from(site)],
            &["BOX"],
            true,
        )
        .await
        .unwrap();
        assert_eq!(boxes_unbuilt, BTreeSet::from([RefnoEnum::from(box_new)]));

        let spre_all = deep_children_filter_spre_on(&db, &[RefnoEnum::from(site)], false)
            .await
            .unwrap();
        assert_eq!(
            spre_all,
            HashSet::from([
                RefnoEnum::from(valv_new),
                RefnoEnum::from(valv_gen),
                RefnoEnum::from(valv_spre_gen),
            ])
        );
        let spre_unbuilt = deep_children_filter_spre_on(&db, &[RefnoEnum::from(site)], true)
            .await
            .unwrap();
        assert_eq!(spre_unbuilt, HashSet::from([RefnoEnum::from(valv_new)]));

        let all_deep = multi_filter_deep_children_on(&db, &[RefnoEnum::from(site)], &[])
            .await
            .unwrap();
        assert_eq!(
            all_deep,
            HashSet::from([
                RefnoEnum::from(site),
                RefnoEnum::from(equi),
                RefnoEnum::from(box_new),
                RefnoEnum::from(box_gen),
                RefnoEnum::from(valv_new),
                RefnoEnum::from(valv_gen),
                RefnoEnum::from(valv_spre_gen),
            ])
        );
    }

    #[tokio::test]
    async fn resolve_nodes_for_generation_roots_scans_minimal_prefix_and_falls_back_on_tombstone_ancestor() {
        let db = database().await;
        let (world, site, zone, equi, box1, dead_zone, child_under_dead, mnum) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 30),
            at(2, 31),
            at(2, 40),
            at(2, 41),
            at(2, 50),
        );
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(box1, Some(equi), "BOX"),
                pe_row(dead_zone, Some(site), "ZONE"),
                format!("UPDATE {} SET deleted = true;", dead_zone.to_pe_key()),
                pe_row(child_under_dead, Some(dead_zone), "BOX"),
                pe_row(mnum, None, "MNUM"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        let map = resolve_nodes_for_generation_roots_on(
            &db,
            &[
                RefnoEnum::from(zone),
                RefnoEnum::from(equi),
                RefnoEnum::from(box1),
                RefnoEnum::from(mnum),
            ],
        )
        .await
        .unwrap()
        .expect("all live ancestors present");
        assert_eq!(map.get(&box1), Some(&(Some(equi), "BOX".to_owned())));
        assert_eq!(map.get(&equi), Some(&(Some(zone), "EQUI".to_owned())));
        assert_eq!(map.get(&zone), Some(&(Some(site), "ZONE".to_owned())));
        assert_eq!(map.get(&site), Some(&(Some(world), "SITE".to_owned())));
        assert_eq!(map.get(&world), Some(&(None, "WORL".to_owned())));
        assert_eq!(map.get(&mnum), Some(&(None, "MNUM".to_owned())));

        let fallback =
            resolve_nodes_for_generation_roots_on(&db, &[RefnoEnum::from(child_under_dead)])
                .await
                .unwrap();
        assert!(
            fallback.is_none(),
            "属主为墓碑时缺少树行，必须返回 None 交回 pe 链表核实"
        );
    }

    #[tokio::test]
    async fn incremental_window_upkeep_immediately_reflects_in_new_tree_idx_deep_queries_and_root_resolution() {
        let db = database().await;
        let (world, site, zone_a, zone_b, equi, box1, nbox1, bran, elbo) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 21),
            at(2, 30),
            at(2, 31),
            at(2, 32),
            at(2, 40),
            at(2, 41),
        );
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone_a, Some(site), "ZONE"),
                pe_row(zone_b, Some(site), "ZONE"),
                pe_row(equi, Some(zone_a), "EQUI"),
                pe_row(box1, Some(equi), "BOX"),
                pe_row(bran, Some(zone_a), "BRAN"),
                pe_row(elbo, Some(bran), "ELBO"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        let win_sql = [
            moved(equi, zone_b),
            pe_row(nbox1, Some(equi), "NBOX"),
            gone(elbo),
        ]
        .join("\n");
        let kept = window(&db, 6, &[equi, zone_b, nbox1, elbo], win_sql).await;
        assert!(kept.is_some(), "增量窗口应随手维护 tree_idx");

        let zone_a_vis: HashSet<RefnoEnum> = visible_inst_refnos_on(&db, RefnoEnum::from(zone_a))
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(zone_a_vis, HashSet::from([RefnoEnum::from(bran)]));

        let zone_b_vis: HashSet<RefnoEnum> = visible_inst_refnos_on(&db, RefnoEnum::from(zone_b))
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(zone_b_vis, HashSet::from([RefnoEnum::from(box1)]));

        let zone_b_neg: HashSet<RefnoEnum> = neg_inst_refnos_on(&db, RefnoEnum::from(zone_b))
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .collect();
        assert_eq!(zone_b_neg, HashSet::from([RefnoEnum::from(nbox1)]));

        let zone_b_eq = equip_targets_on(&db, zone_b, 4).await.unwrap().unwrap();
        assert_eq!(zone_b_eq, vec![(equi, "EQUI".to_owned())]);
        assert!(equip_targets_on(&db, zone_a, 4).await.unwrap().unwrap().is_empty());

        let nodes = resolve_nodes_for_generation_roots_on(
            &db,
            &[RefnoEnum::from(nbox1), RefnoEnum::from(box1)],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(nodes.get(&equi), Some(&(Some(zone_b), "EQUI".to_owned())));
        assert_eq!(nodes.get(&nbox1), Some(&(Some(equi), "NBOX".to_owned())));
    }

    #[tokio::test]
    async fn subtree_with_generation_context_matches_edges_and_pe_across_world_site_branch_and_member() {
        let db = database().await;
        let (world, site, zone, equi, box1, bran, elbo, dead_zone, child_under_dead, mnum) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 30),
            at(2, 31),
            at(2, 40),
            at(2, 41),
            at(2, 50),
            at(2, 51),
            at(2, 60),
        );
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(box1, Some(equi), "BOX"),
                pe_row(bran, Some(zone), "BRAN"),
                pe_row(elbo, Some(bran), "ELBO"),
                pe_row(mnum, None, "MNUM"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        let world_ctx = subtree_with_generation_context_on(&db, world)
            .await
            .unwrap()
            .expect("WORL context");
        assert_eq!(
            world_ctx.subtree.into_iter().collect::<HashSet<_>>(),
            HashSet::from([world, site, zone, equi, box1, bran, elbo])
        );
        assert!(!world_ctx.nodes.contains_key(&mnum));
        assert_eq!(
            world_ctx.nodes.get(&site),
            Some(&(Some(world), "SITE".to_owned()))
        );

        let site_ctx = subtree_with_generation_context_on(&db, site)
            .await
            .unwrap()
            .expect("SITE context");
        assert_eq!(
            site_ctx.subtree.into_iter().collect::<HashSet<_>>(),
            HashSet::from([site, zone, equi, box1, bran, elbo])
        );
        assert_eq!(
            site_ctx.nodes.get(&world),
            Some(&(None, "WORL".to_owned()))
        );
        assert_eq!(
            site_ctx.nodes.get(&site),
            Some(&(Some(world), "SITE".to_owned()))
        );
        assert_eq!(
            site_ctx.nodes.get(&box1),
            Some(&(Some(equi), "BOX".to_owned()))
        );

        let equi_ctx = subtree_with_generation_context_on(&db, equi)
            .await
            .unwrap()
            .expect("EQUI context");
        assert_eq!(
            equi_ctx.subtree.into_iter().collect::<HashSet<_>>(),
            HashSet::from([equi, box1])
        );
        assert_eq!(
            equi_ctx.nodes.get(&zone),
            Some(&(Some(site), "ZONE".to_owned()))
        );
        assert_eq!(
            equi_ctx.nodes.get(&equi),
            Some(&(Some(zone), "EQUI".to_owned()))
        );

        let elbo_ctx = subtree_with_generation_context_on(&db, elbo)
            .await
            .unwrap()
            .expect("ELBO context");
        assert_eq!(elbo_ctx.subtree, vec![elbo]);
        assert_eq!(
            elbo_ctx.nodes.get(&bran),
            Some(&(Some(zone), "BRAN".to_owned()))
        );
        assert_eq!(
            elbo_ctx.nodes.get(&zone),
            Some(&(Some(site), "ZONE".to_owned()))
        );
        assert_eq!(
            elbo_ctx.nodes.get(&site),
            Some(&(Some(world), "SITE".to_owned()))
        );
        assert_eq!(
            elbo_ctx.nodes.get(&world),
            Some(&(None, "WORL".to_owned()))
        );

        let db_tomb = database().await;
        seed(
            &db_tomb,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(dead_zone, Some(site), "ZONE"),
                format!("UPDATE {} SET deleted = true;", dead_zone.to_pe_key()),
                pe_row(child_under_dead, Some(dead_zone), "BOX"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db_tomb, "DESI", 5).await;
        done(&db_tomb).await;

        assert!(
            subtree_with_generation_context_on(&db_tomb, dead_zone)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            subtree_with_generation_context_on(&db_tomb, child_under_dead)
                .await
                .unwrap()
                .is_none()
        );
        let tomb_site_ctx = subtree_with_generation_context_on(&db_tomb, site)
            .await
            .unwrap()
            .expect("live site prunes unreachable descendants under tombstones");
        assert_eq!(
            tomb_site_ctx.subtree.into_iter().collect::<HashSet<_>>(),
            HashSet::from([site, zone, equi])
        );
        assert!(!tomb_site_ctx.nodes.contains_key(&dead_zone));
        assert!(!tomb_site_ctx.nodes.contains_key(&child_under_dead));
        assert_eq!(
            tomb_site_ctx.nodes.get(&world),
            Some(&(None, "WORL".to_owned()))
        );

        let tomb_world_ctx = subtree_with_generation_context_on(&db_tomb, world)
            .await
            .unwrap()
            .expect("live world prunes unreachable descendants under tombstones");
        assert_eq!(
            tomb_world_ctx.subtree.into_iter().collect::<HashSet<_>>(),
            HashSet::from([world, site, zone, equi])
        );
        assert!(!tomb_world_ctx.nodes.contains_key(&dead_zone));
        assert!(!tomb_world_ctx.nodes.contains_key(&child_under_dead));

        let tomb_equi_ctx = subtree_with_generation_context_on(&db_tomb, equi)
            .await
            .unwrap()
            .expect("live equi under live zone");
        assert_eq!(tomb_equi_ctx.subtree, vec![equi]);
    }

    #[tokio::test]
    async fn subtree_owner_noun_fast_falls_back_to_paged_when_full() {
        let db = database().await;
        let (world, site, zone, equi, box1, box2) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 30),
            at(2, 31),
            at(2, 32),
        );
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(zone, Some(site), "ZONE"),
                pe_row(equi, Some(zone), "EQUI"),
                pe_row(box1, Some(equi), "BOX"),
                pe_row(box2, Some(equi), "BOX"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        let path = path_on(&db, site).await.unwrap().expect("site path");
        let fast = subtree_owner_noun_fast_on(&db, &path, Some(world), 100, 10)
            .await
            .unwrap();
        let fallback = subtree_owner_noun_fast_on(&db, &path, Some(world), 2, 2)
            .await
            .unwrap();
        assert_eq!(fast.len(), 5);
        assert_eq!(
            fast.into_iter().collect::<HashSet<_>>(),
            fallback.into_iter().collect::<HashSet<_>>()
        );
    }

    #[tokio::test]
    async fn resolve_nodes_for_generation_roots_bails_early_on_scattered_leaves() {
        let db = database().await;
        let world = at(1, 0);
        let site = at(2, 10);
        let zone = at(2, 20);
        let mut sql = vec![
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
        ];
        let mut leaves = Vec::new();
        for idx in 0..9u32 {
            let equi = at(2, 100 + idx * 2);
            let leaf = at(2, 101 + idx * 2);
            sql.push(pe_row(equi, Some(zone), "EQUI"));
            sql.push(pe_row(leaf, Some(equi), "BOX"));
            leaves.push(RefnoEnum::from(leaf));
        }
        seed(&db, sql.join("\n")).await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        assert!(
            resolve_nodes_for_generation_roots_on(&db, &leaves)
                .await
                .unwrap()
                .is_none(),
            "9+ scattered leaves without shared ancestor in input should abort early to fallback"
        );
    }

    #[tokio::test]
    async fn equip_targets_excludes_orphan_under_deleted_container_and_path_skips_tombstone_root() {
        let db = database().await;
        let (world, site, live_zone, dead_zone, live_equi, orphan_equi) = (
            at(1, 0),
            at(2, 10),
            at(2, 20),
            at(2, 21),
            at(2, 30),
            at(2, 31),
        );
        seed(
            &db,
            [
                pe_row(world, None, "WORL"),
                pe_row(site, Some(world), "SITE"),
                pe_row(live_zone, Some(site), "ZONE"),
                pe_row(dead_zone, Some(site), "ZONE"),
                format!("UPDATE {} SET deleted = true;", dead_zone.to_pe_key()),
                pe_row(live_equi, Some(live_zone), "EQUI"),
                pe_row(orphan_equi, Some(dead_zone), "EQUI"),
            ]
            .join("\n"),
        )
        .await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;

        assert!(
            path_on(&db, dead_zone).await.unwrap().is_none(),
            "deleted root should short-circuit at hop 0"
        );

        let found = equip_targets_on(&db, site, 4).await.unwrap().unwrap();
        assert_eq!(found, vec![(live_equi, "EQUI".to_owned())]);

        let (batch_hits, batch_fallback) = equip_targets_batch_on(
            &db,
            &[RefnoEnum::from(live_zone), RefnoEnum::from(dead_zone)],
            4,
            8,
        )
        .await
        .unwrap();
        assert_eq!(batch_hits, vec![(live_equi, "EQUI".to_owned())]);
        assert_eq!(batch_fallback, vec![RefnoEnum::from(dead_zone)]);

        let (sub_hits, sub_fallback) = subtrees_on(
            &db,
            &[RefnoEnum::from(live_zone), RefnoEnum::from(dead_zone)],
            8,
        )
        .await
        .unwrap();
        assert_eq!(
            sub_hits.into_iter().collect::<HashSet<_>>(),
            HashSet::from([live_zone, live_equi])
        );
        assert_eq!(sub_fallback, vec![RefnoEnum::from(dead_zone)]);
    }

    #[tokio::test]
    async fn paths_on_batches_multi_hop_and_matches_deep_chain_edge_cases() {
        let db = database().await;
        let world = at(1, 0);
        let site = at(2, 10);
        let orphan_child = at(2, 20);
        let missing_owner = at(2, 999);
        let cyc_a = at(2, 30);
        let cyc_b = at(2, 31);
        let mut sql = vec![
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(orphan_child, Some(missing_owner), "ZONE"),
            pe_row(cyc_a, Some(cyc_b), "ZONE"),
            pe_row(cyc_b, Some(cyc_a), "EQUI"),
        ];

        // 构造一条 22 层链（跨 16 跳边界，测试多轮续爬）以及一条 66 层链（超过 64 层上限必须回 None）。
        let mut prev = site;
        let mut chain_22 = Vec::new();
        for idx in 0..22u32 {
            let node = at(2, 100 + idx);
            sql.push(pe_row(node, Some(prev), if idx == 21 { "EQUI" } else { "ZONE" }));
            chain_22.push(node);
            prev = node;
        }

        let mut deep_prev = site;
        for idx in 0..66u32 {
            let node = at(2, 500 + idx);
            sql.push(pe_row(node, Some(deep_prev), "ZONE"));
            deep_prev = node;
        }

        seed(&db, sql.join("\n")).await;
        watermark(&db, "DESI", 7).await;
        done(&db).await;

        let leaf_22 = *chain_22.last().unwrap();
        let leaf_66 = at(2, 565);
        let missing_node = at(2, 888);

        let batch = paths_on(
            &db,
            &[world, site, orphan_child, cyc_a, leaf_22, leaf_66, missing_node],
        )
        .await
        .unwrap();

        assert_eq!(batch.get(&world), Some(&vec![i64::from(DB)]));
        assert_eq!(batch.get(&site), Some(&vec![i64::from(DB), packed(site)]));
        assert_eq!(
            batch.get(&orphan_child),
            Some(&vec![i64::from(DB), packed(orphan_child)])
        );
        assert_eq!(
            batch.get(&cyc_a),
            Some(&vec![i64::from(DB), packed(cyc_b), packed(cyc_a)])
        );
        let mut expected_22 = vec![i64::from(DB), packed(site)];
        expected_22.extend(chain_22.iter().copied().map(packed));
        assert_eq!(batch.get(&leaf_22), Some(&expected_22));
        assert!(!batch.contains_key(&leaf_66), ">64 hops must bail out");
        assert!(!batch.contains_key(&missing_node), "missing node omitted");

        // equip_targets_batch_on 对 EQUI/VALV/FLOOR 根直接短路返回，不把下面嵌套 EQUI 再吐一遍。
        let zone_under_site = chain_22[0];
        let (hits, fallback) = equip_targets_batch_on(
            &db,
            &[RefnoEnum::from(leaf_22), RefnoEnum::from(zone_under_site)],
            4,
            100,
        )
        .await
        .unwrap();
        assert!(fallback.is_empty());
        assert_eq!(hits, vec![(leaf_22, "EQUI".to_owned())]);

        // Footing::read_on 单往返、缺少 status 的写入标记行默认不阻断，writing 行必须阻断。
        seed(
            &db,
            format!("UPSERT {}:{} SET dbnum = {DB};", write_state::WRITE_STATE_TABLE, DB),
        )
        .await;
        let footing = Footing::read_on(&db).await.unwrap().expect("footing ready");
        assert!(footing.covers(DB));
        seed(
            &db,
            write_state::render_mark_writing(DB, 7, 8, WriteIntent::ApplyWindow),
        )
        .await;
        assert!(Footing::read_on(&db).await.unwrap().is_none());
    }

    /// `fn::ancestors` / `fn::find_ancestor_type` / `fn::find_ancestor_types` / `fn::default_full_name`
    /// 常规路径优先走 `tree_idx`（不受 `fn::ancestor` 9 跳截断，且破坏 `pe.owner` 仍能查出），
    /// 仅历史版本记录或显式请求 `WORL` 时才退回备用 `fn::ancestor`。
    #[tokio::test]
    async fn ancestor_db_functions_prefer_tree_idx_and_fallback_only_when_needed() {
        let db = database().await;
        crate::data_interface::embedded_surql::define_embedded_functions_on(&db)
            .await
            .unwrap();
        let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
        let mut stmts = vec![
            format!(
                "CREATE {} SET dbnum = {DB}, noun = 'WORL', name = '/*', deleted = false;",
                world.to_pe_key()
            ),
            format!(
                "CREATE {} SET dbnum = {DB}, noun = 'SITE', name = '/SITE-A', owner = {}, deleted = false;",
                site.to_pe_key(),
                world.to_pe_key()
            ),
            format!(
                "CREATE {} SET dbnum = {DB}, noun = 'ZONE', name = '/ZONE-A', owner = {}, deleted = false;",
                zone.to_pe_key(),
                site.to_pe_key()
            ),
        ];
        // 14 层深链（同时超过 9 跳 fn::ancestor 与 12 跳 fn::tree_path 上限）
        let mut prev = zone;
        let mut deep_chain = Vec::new();
        for i in 1..=13u32 {
            let node = at(2, 100 + i);
            let noun = if i == 13 { "ELBO" } else { "SUBS" };
            stmts.push(format!(
                "CREATE {} SET dbnum = {DB}, noun = '{noun}', name = '', owner = {}, deleted = false;",
                node.to_pe_key(),
                prev.to_pe_key()
            ));
            stmts.push(owner_edge(prev, 0, node));
            deep_chain.push(node);
            prev = node;
        }
        let deep_leaf = *deep_chain.last().unwrap();
        // name 字段缺失（NONE，而非 ''）的无名子树，验证 fn::default_full_name 不会拼出前导 " OF ..."
        let none_parent = at(2, 301);
        let none_leaf = at(2, 302);
        stmts.push(format!(
            "CREATE {} SET dbnum = {DB}, noun = 'SUBS', owner = {}, deleted = false;",
            none_parent.to_pe_key(),
            zone.to_pe_key()
        ));
        stmts.push(format!(
            "CREATE {} SET dbnum = {DB}, noun = 'ELBO', owner = {}, deleted = false;",
            none_leaf.to_pe_key(),
            none_parent.to_pe_key()
        ));
        stmts.push(owner_edge(zone, 1, none_parent));
        stmts.push(owner_edge(none_parent, 0, none_leaf));
        // 墓碑行（tree_idx 不收录），验证索引就绪时查询墓碑行不抛错
        let deleted_leaf = at(2, 303);
        stmts.push(format!(
            "CREATE {} SET dbnum = {DB}, noun = 'ELBO', name = '', owner = {}, deleted = true;",
            deleted_leaf.to_pe_key(),
            deep_leaf.to_pe_key()
        ));
        seed(&db, stmts.join("\n")).await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;
        assert!(ready_on(&db, DB).await.unwrap());

        // 历史版本记录（record::id 为数组），验证仅此场景退回备用 fn::ancestor 保留历史 id
        let hist_owner = format!("pe:['{}', 3]", zone);
        let hist_leaf = format!("pe:['{}', 3]", deep_leaf);
        seed(
            &db,
            format!(
                "CREATE {hist_owner} SET dbnum = {DB}, noun = 'ZONE', name = '/HIST-ZONE', deleted = false;\n\
                 CREATE {hist_leaf} SET dbnum = {DB}, noun = 'ELBO', name = '', owner = {hist_owner}, deleted = false;"
            ),
        )
        .await;

        // 1) 深链在 tree_idx 就绪下能找到 SITE，不受 9 跳截断
        let found_site: Option<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_type({}, 'SITE');",
                deep_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(found_site.and_then(latest_refno), Some(site));

        let found_types: Vec<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_types({}, ['ZONE', 'SITE']);",
                deep_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            found_types
                .into_iter()
                .filter_map(latest_refno)
                .collect::<Vec<_>>(),
            vec![zone, site]
        );

        // 2) 破坏深链上层 pe.owner 证明走的是 tree_idx 而非备用 fn::ancestor
        seed(
            &db,
            format!("UPDATE {} SET owner = pe:0_0;", deep_chain[0].to_pe_key()),
        )
        .await;
        let ancestors: Vec<Thing> = db
            .query(format!("RETURN fn::ancestors({});", deep_leaf.to_pe_key()))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(ancestors.first().cloned().and_then(latest_refno), Some(deep_leaf));
        assert_eq!(ancestors.last().cloned().and_then(latest_refno), Some(site));

        let found_site_after_break: Option<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_type({}, 'SITE');",
                deep_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(found_site_after_break.and_then(latest_refno), Some(site));

        let full_name: String = db
            .query(format!(
                "RETURN fn::default_full_name({});",
                deep_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Option<String>>(0)
            .unwrap()
            .unwrap_or_default();
        assert!(
            full_name.contains("/SITE-A"),
            "default_full_name 应走 tree_idx 拿到被破坏 owner 之上的 SITE: {full_name}"
        );

        // 3) 恢复 owner，验证显式查 WORL、历史版本、以及缺失节点均正常
        seed(
            &db,
            format!(
                "UPDATE {} SET owner = {};",
                deep_chain[0].to_pe_key(),
                zone.to_pe_key()
            ),
        )
        .await;
        let found_world: Option<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_type({}, 'WORL');",
                zone.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(found_world.and_then(latest_refno), Some(world));

        let hist_owner_ref = RefnoEnum::SesRef(aios_core::RefnoSesno::new(zone, 3));
        let hist_leaf_ref = RefnoEnum::SesRef(aios_core::RefnoSesno::new(deep_leaf, 3));
        let hist_ancestors: Vec<Thing> = db
            .query(format!("RETURN fn::ancestors({hist_leaf});"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            hist_ancestors
                .into_iter()
                .map(RefnoEnum::from)
                .collect::<Vec<_>>(),
            vec![hist_leaf_ref, hist_owner_ref]
        );

        let hist_zone: Option<Thing> = db
            .query(format!("RETURN fn::find_ancestor_type({hist_leaf}, 'ZONE');"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(hist_zone.map(RefnoEnum::from), Some(hist_owner_ref));

        let hist_types: Vec<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_types({hist_leaf}, ['ELBO', 'ZONE']);"
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            hist_types
                .into_iter()
                .map(RefnoEnum::from)
                .collect::<Vec<_>>(),
            vec![hist_leaf_ref, hist_owner_ref]
        );

        // 4) 另一个设计库未对齐/在写时：向上查祖先走 O(1) 单库就绪判断仍命中 DB 的 tree_idx，
        //    而向下 fn::tree_idx_ready 仍保持全设计库口径为 false
        watermark_of(&db, OTHER, "DESI", 3).await;
        let db_ready: bool = db
            .query(format!("RETURN fn::tree_idx_db_ready({DB});"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Option<bool>>(0)
            .unwrap()
            .unwrap();
        let all_ready: bool = db
            .query(format!("RETURN fn::tree_idx_ready({DB});"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Option<bool>>(0)
            .unwrap()
            .unwrap();
        assert!(db_ready);
        assert!(!all_ready);
        let site_while_other_behind: Option<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_type({}, 'SITE');",
                deep_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(site_while_other_behind.and_then(latest_refno), Some(site));

        // 5) name 缺失（NONE）的无名链，fn::default_full_name 必须正常定位到具名祖先且无前导 " OF "
        let none_full_name: String = db
            .query(format!(
                "RETURN fn::default_full_name({});",
                none_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Option<String>>(0)
            .unwrap()
            .unwrap_or_default();
        assert!(
            !none_full_name.starts_with(" OF ") && none_full_name.contains("/SITE-A"),
            "name=NONE 时不应拼出前导 OF 或丢失具名祖先: {none_full_name}"
        );

        // 6) 墓碑行（不在 tree_idx 里、且超过 12 跳）查询必须不抛错
        let deleted_anc: Vec<Thing> = db
            .query(format!("RETURN fn::ancestors({});", deleted_leaf.to_pe_key()))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert!(!deleted_anc.is_empty());
        let _deleted_find: Option<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_type({}, 'SITE');",
                deleted_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();

        // 7) 哨兵 pe:0_0 存在且自环、以及 dbnum = NULL / 自环节点在索引不可用时均不得抛错
        let null_db_node = at(2, 304);
        let self_cycle = at(2, 305);
        seed(
            &db,
            format!(
                "CREATE pe:0_0 SET owner = pe:0_0, noun = 'NONE';\n\
                 CREATE {} SET dbnum = NULL, noun = 'ELBO', owner = {}, deleted = false;\n\
                 CREATE {} SET dbnum = {DB}, noun = 'SUBS', owner = {}, deleted = false;\n\
                 UPDATE {} SET owner = pe:0_0;",
                null_db_node.to_pe_key(),
                zone.to_pe_key(),
                self_cycle.to_pe_key(),
                self_cycle.to_pe_key(),
                world.to_pe_key(),
            ),
        )
        .await;
        let null_db_site: Option<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_type({}, 'SITE');",
                null_db_node.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(null_db_site.and_then(latest_refno), Some(site));
        let path_without_zero: Vec<i64> = db
            .query(format!("RETURN fn::tree_path({});", zone.to_pe_key()))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(path_without_zero, key(&[site, zone]));

        // 8) 索引不可用时（写标记置位）：深链（>12 跳）与自环节点均退回不抛错的备用 fn::ancestor
        seed(
            &db,
            write_state::render_mark_writing(DB, 5, 6, WriteIntent::ApplyWindow),
        )
        .await;
        assert!(!ready_on(&db, DB).await.unwrap());
        let unready_site: Option<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_type({}, 'SITE');",
                deep_chain[0].to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(unready_site.and_then(latest_refno), Some(site));

        let _unready_deep_no_throw: Option<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_type({}, 'SITE');",
                deep_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();

        let cycle_anc: Vec<Thing> = db
            .query(format!("RETURN fn::ancestors({});", self_cycle.to_pe_key()))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            cycle_anc.first().cloned().and_then(latest_refno),
            Some(self_cycle)
        );

        let unready_types: Vec<Thing> = db
            .query(format!(
                "RETURN fn::find_ancestor_types({}, ['ZONE', 'SITE']);",
                deep_chain[0].to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            unready_types
                .into_iter()
                .filter_map(latest_refno)
                .collect::<Vec<_>>(),
            vec![zone, site]
        );

        // 批量 SELECT 场景（含哨兵、墓碑、正常行）不得整句中止
        let bulk_sites: Vec<Option<Thing>> = db
            .query(format!(
                "SELECT VALUE fn::find_ancestor_type(id, 'SITE') FROM [{}, {}, pe:0_0];",
                deep_chain[0].to_pe_key(),
                deleted_leaf.to_pe_key(),
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(bulk_sites[0].clone().and_then(latest_refno), Some(site));
        assert!(bulk_sites[2].is_none());

        let missing_one: Option<Thing> = db
            .query("RETURN fn::find_ancestor_type(pe:2_999999, 'SITE');")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert!(missing_one.is_none());

        let missing_many: Vec<Thing> = db
            .query("RETURN fn::find_ancestor_types(pe:2_999999, ['SITE']);")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert!(missing_many.is_empty());
    }

    #[tokio::test]
    async fn v4_surql_multihop_functions_use_tree_idx_and_match_fallback() {
        let db = database().await;
        super::super::embedded_surql::define_embedded_functions_on(&db)
            .await
            .unwrap();

        let world = at(2, 0);
        let site = at(2, 10);
        let zone = at(2, 20);
        let equi = at(2, 30);
        let sube = at(2, 40);
        let box1 = at(2, 50);
        let pane1 = at(2, 60);
        let beside = at(2, 70);
        let mut deep_chain = Vec::new();
        for i in 0..14u32 {
            deep_chain.push(at(2, 100 + i));
        }

        let mut stmts = vec![
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(sube, Some(equi), "SUBE"),
            pe_row(box1, Some(sube), "BOX"),
            pe_row(pane1, Some(zone), "PANE"),
            pe_row(beside, Some(at(2, 999)), "SITE"),
            owner_edge(world, 0, site),
            owner_edge(site, 0, zone),
            owner_edge(zone, 0, equi),
            owner_edge(equi, 0, sube),
            owner_edge(sube, 0, box1),
            owner_edge(zone, 1, pane1),
            owner_edge(zone, 2, deep_chain[0]),
        ];
        for i in 0..deep_chain.len() {
            let owner = if i == 0 { zone } else { deep_chain[i - 1] };
            stmts.push(pe_row(deep_chain[i], Some(owner), "BRAN"));
            if i > 0 {
                stmts.push(owner_edge(deep_chain[i - 1], 0, deep_chain[i]));
            }
        }
        seed(&db, stmts.join("\n")).await;

        // 仅写旧版 sesno（不写 applied_sesno）验证 legacy 水位兼容。
        seed(
            &db,
            format!("UPSERT dbnum_watermark:{DB} SET dbnum = {DB}, db_type = 'DESI', sesno = 10;"),
        )
        .await;
        let _ = done(&db).await;
        let ready: Vec<bool> = db
            .query(format!(
                "RETURN [fn::tree_idx_db_ready({DB}), fn::tree_idx_ready({DB})];"
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(ready, vec![true, true]);

        let deep_leaf = *deep_chain.last().unwrap();
        let with_world: Vec<Thing> = db
            .query(format!(
                "RETURN fn::ancestors_with_world({});",
                deep_leaf.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        let with_world_refnos: Vec<RefU64> =
            with_world.into_iter().filter_map(latest_refno).collect();
        let mut expected_anc: Vec<RefU64> = deep_chain.iter().copied().rev().collect();
        expected_anc.extend([zone, site, world]);
        assert_eq!(with_world_refnos, expected_anc);

        // WORL 自身不返回空数组，退回返回自身。
        let world_anc: Vec<Thing> = db
            .query(format!("RETURN fn::ancestors({});", world.to_pe_key()))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            world_anc
                .into_iter()
                .filter_map(latest_refno)
                .collect::<Vec<_>>(),
            vec![world]
        );

        // fn::subtree 对 >12 跳子树走 tree_idx 不抛错，且 WORL 剔除 beside。
        let deep_sub: Vec<Thing> = db
            .query(format!("RETURN fn::subtree({});", zone.to_pe_key()))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        let deep_sub_set: BTreeSet<RefU64> =
            deep_sub.into_iter().filter_map(latest_refno).collect();
        assert!(deep_sub_set.contains(&deep_leaf));
        assert!(deep_sub_set.contains(&box1));

        let world_boxes: Vec<Thing> = db
            .query(format!(
                "RETURN fn::find_deep_children_type({}, 'BOX');",
                world.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            world_boxes
                .into_iter()
                .filter_map(latest_refno)
                .collect::<Vec<_>>(),
            vec![box1]
        );

        let world_sites: Vec<Thing> = db
            .query(format!(
                "RETURN fn::find_deep_children_types({}, ['SITE']);",
                world.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            world_sites
                .into_iter()
                .filter_map(latest_refno)
                .collect::<Vec<_>>(),
            vec![site]
        );

        let no_match: Vec<Thing> = db
            .query(format!(
                "RETURN fn::find_deep_children_types({}, ['NO_SUCH_NOUN']);",
                equi.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert!(no_match.is_empty());

        let d12_indexed: Vec<Thing> = db
            .query(format!(
                "RETURN fn::subtree_depth({}, 1, 2);",
                equi.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            d12_indexed
                .into_iter()
                .filter_map(latest_refno)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([sube, box1])
        );

        // 缺失 pe 在 min_depth=0 时必须返回空数组，不得返回幽灵自身记录。
        let missing_d0: Vec<Thing> = db
            .query("RETURN fn::subtree_depth(pe:2_999999, 0, 2);")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert!(missing_d0.is_empty());

        // 已删中间容器下的孤儿孙件在 tree_idx 路径也不得混入 fn::subtree_depth。
        let dead_sube = at(2, 42);
        let orphan_box = at(2, 52);
        seed(
            &db,
            format!(
                "CREATE {} SET dbnum = {DB}, noun = 'SUBE', owner = {}, deleted = true;\n\
                 {}\n\
                 UPSERT dbnum_watermark:{DB} SET dbnum = {DB}, db_type = 'DESI', sesno = 11;",
                dead_sube.to_pe_key(),
                equi.to_pe_key(),
                pe_row(orphan_box, Some(dead_sube), "BOX"),
            ),
        )
        .await;
        let _ = done(&db).await;
        let d12_no_orphan: Vec<Thing> = db
            .query(format!(
                "RETURN fn::subtree_depth({}, 1, 2);",
                equi.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            d12_no_orphan
                .into_iter()
                .filter_map(latest_refno)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([sube, box1]),
            "已删 SUBE 下的孤儿 BOX 不得进入 fn::subtree_depth"
        );

        let d3_indexed: Vec<Thing> = db
            .query(format!(
                "RETURN fn::subtree_depth({}, 3, 3);",
                site.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            d3_indexed
                .into_iter()
                .filter_map(latest_refno)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([sube, deep_chain[1]])
        );

        // 撤销 tree_idx_state 后回退路径与索引路径结果一致。
        seed(&db, format!("DELETE tree_idx_state:{DB};")).await;
        let d12_fallback: Vec<Thing> = db
            .query(format!(
                "RETURN fn::subtree_depth({}, 1, 2);",
                equi.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            d12_fallback
                .into_iter()
                .filter_map(latest_refno)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([sube, box1])
        );
        let d3_fallback: Vec<Thing> = db
            .query(format!(
                "RETURN fn::subtree_depth({}, 3, 3);",
                site.to_pe_key()
            ))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(
            d3_fallback
                .into_iter()
                .filter_map(latest_refno)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([sube, deep_chain[1]])
        );
    }

    #[tokio::test]
    async fn step3_batch_helpers_and_staging_isolation() {
        let db = database().await;
        let world = at(2, 0);
        let site = at(2, 10);
        let frmw = at(2, 20);
        let cwall = at(2, 30);
        let pane_direct = at(2, 31);
        let pane_nested = at(2, 41);
        let equi = at(2, 50);
        let live_sube = at(2, 51);
        let live_box = at(2, 52);
        let dead_sube = at(2, 53);
        let orphan_box = at(2, 54);

        let stmts = [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(frmw, Some(site), "FRMW"),
            pe_row(cwall, Some(frmw), "CWALL"),
            pe_row(pane_direct, Some(frmw), "PANE"),
            pe_row(pane_nested, Some(cwall), "PANE"),
            pe_row(equi, Some(site), "EQUI"),
            pe_row(live_sube, Some(equi), "SUBE"),
            pe_row(live_box, Some(live_sube), "BOX"),
            format!(
                "CREATE {} SET dbnum = {DB}, noun = 'SUBE', owner = {}, deleted = true;",
                dead_sube.to_pe_key(),
                equi.to_pe_key()
            ),
            pe_row(orphan_box, Some(dead_sube), "BOX"),
            owner_edge(world, 0, site),
            owner_edge(site, 0, frmw),
            owner_edge(frmw, 0, cwall),
            owner_edge(frmw, 1, pane_direct),
            owner_edge(cwall, 0, pane_nested),
            owner_edge(site, 1, equi),
            owner_edge(equi, 0, live_sube),
            owner_edge(live_sube, 0, live_box),
        ];
        seed(&db, stmts.join("\n")).await;
        watermark(&db, "DESI", 10).await;
        done(&db).await;

        assert_eq!(
            indexed_ancestor_refnos_on(&db, live_box).await.unwrap(),
            Some(vec![live_box, live_sube, equi, site])
        );

        let (ancs, rest) = batch_ancestors_on(
            &db,
            &[RefnoEnum::from(live_box), RefnoEnum::from(dead_sube)],
            100,
        )
        .await
        .unwrap();
        assert_eq!(rest, vec![RefnoEnum::from(dead_sube)]);
        assert_eq!(
            ancs.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([
                RefnoEnum::from(live_box),
                RefnoEnum::from(live_sube),
                RefnoEnum::from(equi),
                RefnoEnum::from(site),
                RefnoEnum::from(world),
            ])
        );

        let (room_panels, room_rest) = subtree_depth_nouns_batch_on(
            &db,
            &[RefnoEnum::from(frmw)],
            1,
            2,
            Some(&["PANE"]),
            100,
            false,
            false,
        )
        .await
        .unwrap();
        assert!(room_rest.is_empty());
        assert_eq!(
            room_panels[&RefnoEnum::from(frmw)]
                .iter()
                .copied()
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([pane_direct, pane_nested])
        );

        let (equip_children, equip_rest) = subtree_depth_nouns_batch_on(
            &db,
            &[RefnoEnum::from(equi)],
            1,
            2,
            None,
            100,
            true,
            true,
        )
        .await
        .unwrap();
        assert!(equip_rest.is_empty());
        assert_eq!(
            equip_children[&RefnoEnum::from(equi)]
                .iter()
                .copied()
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([live_sube, live_box]),
            "已删 SUBE 下的孤儿 BOX 不得混入设备子孙"
        );

        // staging 读上下文生效时，活动库 tree_idx 入口必须全部回退，不得漏读持久层索引。
        let stage_db = database().await;
        let ctx = aios_core::rs_surreal::staging::StagingReadContext::new(stage_db, "test_stage");
        aios_core::rs_surreal::staging::with_staging_reads(ctx, async {
            assert_eq!(indexed_ancestors_on(&db, live_box).await.unwrap(), None);
            assert_eq!(
                indexed_ancestor_refnos_on(&db, live_box).await.unwrap(),
                None
            );
            assert_eq!(
                visible_inst_refnos_on(&db, RefnoEnum::from(equi))
                    .await
                    .unwrap(),
                None
            );
            let (hits, fb) = equip_targets_batch_on(&db, &[RefnoEnum::from(site)], 4, 100)
                .await
                .unwrap();
            assert!(hits.is_empty());
            assert_eq!(fb, vec![RefnoEnum::from(site)]);

            // 显式句柄的 subtrees_on / batch_ancestors_on 允许对持久层 &db 工作。
            let (sub_hits, sub_fb) = subtrees_on(&db, &[RefnoEnum::from(frmw)], 100)
                .await
                .unwrap();
            assert!(sub_fb.is_empty());
            assert!(sub_hits.contains(&pane_nested));
        })
        .await;
    }
}
