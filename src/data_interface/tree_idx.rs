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

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};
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

impl Footing {
    /// 有一个设计库没对齐就回 `None`。三句读完（水位表、写入标记表、状态表），不逐库点读。
    async fn read_on(db: &Surreal<Any>) -> anyhow::Result<Option<Self>> {
        let watermarks = DbnumState::list_registered_on(db).await?;
        let markers = super::write_state::load_all_on(db)
            .await?
            .into_iter()
            .map(|marker| (marker.dbnum, marker))
            .collect::<HashMap<_, _>>();
        // `type::string(NONE)` 在这个 fork 上直接报错，逐格判（`write_state::TIME_COLUMNS` 同理）。
        let states = db
            .query(format!(
                "SELECT dbnum, sesno, IF built_at = NONE THEN NONE ELSE type::string(built_at) END \
                 AS built_at FROM {STATE_TABLE} WHERE layout = {LAYOUT};"
            ))
            .await
            .context("读全部索引状态没送达")?
            .check()
            .context("读全部索引状态失败")?
            .take::<Vec<StampedState>>(0)
            .context("解全部索引状态失败")?
            .into_iter()
            .map(|state| (state.dbnum, state))
            .collect::<HashMap<_, _>>();
        let mut libraries = Vec::new();
        for watermark in watermarks {
            let marker = markers.get(&watermark.dbnum);
            let standing = Standing {
                applied_sesno: watermark.applied_sesno,
                db_type: watermark.db_type,
                writing: marker.is_some_and(|marker| marker.is_writing()),
                task_started_at: marker.and_then(|marker| marker.started_at.clone()),
            };
            // 不是设计库、数据还没入库：库里没有它的层级，不在这张图里。
            if !standing.is_design_with_data() {
                continue;
            }
            if standing.writing {
                return Ok(None);
            }
            let Some(state) = states.get(&watermark.dbnum) else {
                return Ok(None);
            };
            if state.sesno != standing.applied_sesno {
                return Ok(None);
            }
            libraries.push((
                watermark.dbnum,
                standing,
                state.built_at.clone().unwrap_or_default(),
            ));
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

/// 同一时刻只对一个库：两遍同时对同一个库会互相删对方刚写的行。
static RECONCILE_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 按这个库现在的 `pe` 行把索引对齐，只落差异；对完写状态行。幂等，可以随时重来。
///
/// 次序：读写入情况 → 读 `pe` 行、读现有索引行，算出差异 → 有差异才作废状态行，然后删过期的、写缺的和 noun 变了的 →
/// 再读一遍写入情况，与开工时一样才写状态行。没有差异时状态行一直在，读的人不受影响。中途出错或者期间这个库被写过，
/// 状态行就不写，读的人照旧沿边走。
pub(crate) async fn reconcile_dbnum_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<Reconciled> {
    let _serial = RECONCILE_SERIAL.lock().await;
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
        read_pe_ms,
        read_index_ms,
        write_ms,
        elapsed_ms: started.elapsed().as_millis() as u64,
    };
    run(
        db,
        format!(
            "UPSERT {STATE_TABLE}:{dbnum} SET dbnum = {dbnum}, sesno = {}, rows = {}, layout = {LAYOUT}, \
             built_at = time::now();",
            report.sesno, report.rows
        ),
        "写索引状态",
    )
    .await?;
    Ok(Reconciled::Done(report))
}

/// 一个节点在索引里的键：沿 `pe.owner` 往上读到顶，规则与 [`index_rows`] 相同。库里没有这个节点回 `None`。
pub(crate) async fn path_on(db: &Surreal<Any>, refno: RefU64) -> anyhow::Result<Option<Vec<i64>>> {
    let Some(dbnum) = super::refno_route::refno_dbnum(refno) else {
        return Ok(None);
    };
    let mut chain = Vec::new();
    let mut current = refno;
    // `chain` 里最后一个（眼下走到的最高一层）是不是 WORL。
    let mut world_on_top = false;
    // 真实的层级十层上下；读到 64 层还没到顶当链坏了。
    for hop in 0..64 {
        let rows: Vec<PeRow> = db
            .query(format!(
                "SELECT id, owner, noun, deleted FROM {};",
                current.to_pe_key()
            ))
            .await
            .with_context(|| format!("读 {current} 的属主没送达"))?
            .check()
            .with_context(|| format!("读 {current} 的属主失败"))?
            .take(0)
            .with_context(|| format!("解 {current} 的属主失败"))?;
        let Some(row) = rows.into_iter().next() else {
            if hop == 0 {
                return Ok(None);
            }
            // 属主那一行库里没有：到顶，它不占一段。
            break;
        };
        chain.push(packed(current));
        world_on_top = row.noun.as_deref() == Some(WORLD);
        match row.owner.and_then(latest_refno) {
            Some(owner) if owner != current && !chain.contains(&packed(owner)) => current = owner,
            _ => break,
        }
    }
    // 顶上的 WORL 不占一段。
    if world_on_top {
        chain.pop();
    }
    // `chain` 是「自身 → 顶」。
    let mut path = vec![i64::from(dbnum)];
    path.extend(chain.into_iter().rev());
    Ok(Some(path))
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
    let tops = keyed
        .iter()
        .filter_map(|(key, _)| key.get(1).copied())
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
        let rows: Vec<PeRow> = db
            .query(format!("SELECT id, owner FROM [{nodes}];"))
            .await
            .context("读顶层元素的属主没送达")?
            .check()
            .context("读顶层元素的属主失败")?
            .take(0)
            .context("解顶层元素的属主失败")?;
        for row in rows {
            if row.owner.and_then(latest_refno) == Some(world) {
                members.extend(latest_refno(row.id).map(packed));
            }
        }
    }
    Ok(keyed
        .into_iter()
        .filter(|(key, _)| key.get(1).is_none_or(|top| members.contains(top)))
        .map(|(_, target)| target)
        .collect())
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
    /// `done` / `skipped` / `failed`。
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
            "tree_idx:[7997, 5, NONE]..=[7997, 5]"
        );
        assert_eq!(library_range(7997), "tree_idx:[7997, NONE]..=[7997]");
        assert_eq!(
            rest_of_subtree(&[7997, 5], &[7997, 5, 9, 2]),
            "tree_idx:[7997, 5, 9, 2]>..=[7997, 5]"
        );
        assert_eq!(pe_segment(24381), "pe:24381_0..24381_9999999999");
        assert_eq!(
            render_wipe(7997),
            vec![
                "DELETE tree_idx_state:7997;".to_owned(),
                "DELETE tree_idx:[7997, NONE]..=[7997] RETURN NONE;".to_owned(),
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
}
