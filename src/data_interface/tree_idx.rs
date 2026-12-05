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

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use surrealdb::sql::Thing;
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

/// `path` 这个节点连同它的全部子孙（库里的键序是子孙在前、自己在后，见模块文档）。
pub(crate) fn subtree_range(path: &[i64]) -> String {
    let head = key_literal(path);
    format!("{TABLE}:[{head}, NONE]..=[{head}]")
}

/// 一个库的全部索引行。`[dbnum]` 这个键上没有行，它只当区间的上界。
pub(crate) fn library_range(dbnum: u32) -> String {
    subtree_range(&[i64::from(dbnum)])
}

/// `path` 这棵子树里排在 `after` 这个键后面的那一截（不含 `after` 自己）。分页读时接着上一页用。
fn rest_of_subtree(path: &[i64], after: &[i64]) -> String {
    format!(
        "{TABLE}:[{}]>..=[{}]",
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
        .take::<Vec<CountRow>>(0)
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
                .take::<Vec<CountRow>>(index)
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
                .take(0)
                .with_context(|| format!("解 dbnum={dbnum} 的 pe 行失败"))?;
            let more = is_full(rows.len(), page);
            after = rows.last().map(|row| row.id.id.to_raw());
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
    let rows: Vec<IndexState> = db
        .query(format!(
            "SELECT sesno, rows FROM {STATE_TABLE}:{dbnum} WHERE layout = {LAYOUT};"
        ))
        .await
        .with_context(|| format!("读 dbnum={dbnum} 的索引状态没送达"))?
        .check()
        .with_context(|| format!("读 dbnum={dbnum} 的索引状态失败"))?
        .take(0)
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
            resp.take(0).context("解索引基准水位失败")?;
        let markers: HashMap<u32, FootingWriteRow> = resp
            .take::<Vec<FootingWriteRow>>(1)
            .context("解索引基准写入标记失败")?
            .into_iter()
            .map(|marker| (marker.dbnum, marker))
            .collect();
        let states: HashMap<u32, StampedState> = resp
            .take::<Vec<StampedState>>(2)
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
pub enum Reconciled {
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
pub async fn reconcile_dbnum_on(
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
            .take(0)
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
            .take::<Vec<CountRow>>(0)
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
                .take(0)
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
pub async fn subtree_on(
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
            .take(0)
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
            .take(0)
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
pub async fn check_dbnum_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<ParityReport> {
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
mod tests;
