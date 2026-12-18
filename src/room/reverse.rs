//! 反向传播（ADR-073 D13 反查，2026-09-17）：面板变了 → 拿它的新盒问「谁进来了」、拿库上此刻算在它名下的成员边问
//! 「谁离开了」（L1-P，2026-09-19）→ 折成本库的根。
//! - **命中源三路，都不分库**。① 全局空间树（真实元素、全库、`GLOBAL_AABB_TREE::locate_intersecting_bounds`，
//!   （**管身不进树**，`aabb_tree::projected_tree_entry` 对 `tube.is_some()` 回 `None`；一把读锁过全 MDB，
//!   不复制）；③ 库上 `tubi_relate` 的 `aabb_d` 范围过滤（不在投影里的根的管身——初始化的、重启前生成的），
//!   **不带 `dbnum =`**——面板在 A 库、成员在 B 库是常态，按库过滤会把 B 的命中漏在这一层。
//!   调用方（`batch_worker::run_targeted_room_recompute`）再问一句它在 `DbSet@T` 上还在不在（审核 M2，2026-09-19）：
//!   `inst_relate` 里没有它的行，那个库回库也取不到）。`cross_library` 是这些元素的总数。
//! - 房间面板本身不是成员：剔掉计算器的房间面板集（`MemoryRoomCalculator::room_panels`，即 `RoomPanelMap::all_panels`），
//!   与 `edges_for_record` 同口径。不属于任何房间的 `PANE`（甲板、舱壁一类结构板）照样是成员候选——按 `noun` 一律

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{PoisonError, RwLock};
use std::time::Instant;

use aios_core::RefnoEnum;
use aios_core::accel_tree::acceleration_tree::AccelerationTree;
use aios_core::room::room::GLOBAL_AABB_TREE;
use e3d_io::refno::RefNo;
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use surrealdb::{Surreal, engine::any::Any};

use crate::model_domain::generation_root::refno_to_e3d;
use crate::model::memory_store::{ModelMemoryStore, ProjectionScope, packed_refno};
use crate::room::predicate::{aabb_is_usable, candidate_bounds};
use crate::room::resident::PanelDelta;
use crate::spatial::state::ensure_spatial_ready;

/// 反查的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReverseLookup {
    /// 空间树不就绪（`SPATIAL_TREE_NOT_READY`：`Rebuilding` / `DegradedBlocked` …）：树上的答案不可信，
    /// 反查说不了完整。调用方退整库（D13）。
    TreeUnavailable(String),
    Resolved(AffectedRoots),
}

/// 受影响的根与账。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AffectedRoots {
    /// 本库命中的根（e3d-io `RefNo`，去重、按打包 refno 序）。
    pub roots: Vec<RefNo>,
    /// 树上命中的真实元素（去重、房间面板已剔、含跨库的）。
    pub tree_hits: usize,
    /// 命中的隐式管身来源元素（投影 + 库行，按来源去重、含跨库的）。
    pub tube_hits: usize,
    /// 库上离开面板的成员，以及退出房间定义、现在也需要判定归属的结构板。
    pub member_hits: usize,
    /// 命中却不属本库的元素总数（= `foreign` 里元素的总数）。
    pub cross_library: usize,
    /// 命中却不属本库的元素，按属主库分桶：`dbnum → (打包 refno → 祖先链)`（U3 b 档）。不折根——根清单在那个库的
    /// `DbSet@T` 上；祖先链在这里带上（投影记录 / 库行 / 回库取），那个库的任务拿它与自己的根清单求交即可。
    pub foreign: BTreeMap<u32, BTreeMap<i64, Vec<i64>>>,
    /// 本库命中却折不出根的元素（`anc` ∪ 自身与根清单不交）：反查不完整的证据，调用方据此退整库
    pub unresolved: Vec<RefnoEnum>,
    /// `unresolved` 里每个元素反查时拿到的祖先链（自身之外，近 → 远；取不到 = 空）。调用方拿它问 `DbSet@T`：祖先都还在却没有
    pub unresolved_ancestors: BTreeMap<RefnoEnum, Vec<RefnoEnum>>,
    /// 库上管身范围查询（[`durable_tube_hits`]，O(全部 `tubi_relate` 行) 的链接解引用、不分库）这一次花的毫秒数
    /// （审核 L2，2026-09-19：ADR 列的缓解——给 `tubi_relate` 补 `aabb_d` 平副本——要不要做，先拿这个数）。
    pub durable_tube_ms: u64,
    /// 树上 / 成员里命中、投影里没有、回库取 `anc` 的元素个数（[`durable_ancestors`]，按 400 一批）。
    pub durable_ancestor_lookups: usize,
    /// 回库取 `anc` 花的毫秒数。
    pub durable_ancestor_ms: u64,
    /// 查了几块面板的现存成员（[`durable_panel_members`]，一块一句、`in` 走索引）。
    pub durable_member_lookups: usize,
    /// 查现存成员花的毫秒数。
    pub durable_member_ms: u64,
}

impl AffectedRoots {
    pub(crate) fn summary(&self) -> String {
        format!(
            "roots={} tree_hits={} tube_hits={} member_hits={} cross_library={} foreign_libraries={} unresolved={}",
            self.roots.len(),
            self.tree_hits,
            self.tube_hits,
            self.member_hits,
            self.cross_library,
            self.foreign.len(),
            self.unresolved.len()
        )
    }

    /// 三次库读各花了多久（给「定向房间重算完成」那一行；L2 的量具）。
    pub(crate) fn durable_timing(&self) -> String {
        format!(
            "库上管身范围查 {}ms、回库取祖先链 {} 个 {}ms、面板现存成员 {} 块 {}ms",
            self.durable_tube_ms,
            self.durable_ancestor_lookups,
            self.durable_ancestor_ms,
            self.durable_member_lookups,
            self.durable_member_ms
        )
    }
}

/// 面板变化 → 本库受影响的根。`library_roots` 是本库 `DbSet@T` 的根清单（`batch_worker::library_generation_roots`）；
/// 此刻 `{panel}->room_relate` 名下的每一个成员都要重算归属（[`durable_panel_members`]，精确集合，不靠旧盒、不怕重启丢盒）；
/// 答得更准；在途还没落库的根（`/model/ensure` 并发生成、边还在 write-behind 队列里）若与挪走的面板有关，随它自己那一台
/// `room_panels` 是这次重算用的那台计算器的房间面板集（[`MemoryRoomCalculator::room_panels`]）：树上只剔它们，
/// [`MemoryRoomCalculator::room_panels`]: crate::room::model::MemoryRoomCalculator::room_panels
pub(crate) async fn affected_roots(
    db: &Surreal<Any>,
    store: &ModelMemoryStore,
    dbnum: u32,
    delta: &PanelDelta,
    library_roots: &[RefNo],
    room_panels: &HashSet<RefnoEnum>,
) -> anyhow::Result<ReverseLookup> {
    if let Err(error) = ensure_spatial_ready() {
        return Ok(ReverseLookup::TreeUnavailable(format!("{error:#}")));
    }
    let boxes = reverse_query_boxes(delta)?;
    let leaving = delta.leaving_panels();
    let started = Instant::now();
    let mut member_hits = durable_panel_members(db, &leaving).await?;
    include_former_panels(&mut member_hits, delta, room_panels);
    let member_ms = elapsed_ms(started);
    if boxes.is_empty() && member_hits.is_empty() {
        return Ok(ReverseLookup::Resolved(AffectedRoots {
            durable_member_lookups: leaving.len(),
            durable_member_ms: member_ms,
            ..AffectedRoots::default()
        }));
    }
    // 读锁只罩住取候选，中间没有 await；候选收完即放锁（与 `spatial::query::scan_global_tree` 同一纪律）。
    let tree_hits = if boxes.is_empty() {
        BTreeSet::new()
    } else {
        let room_panels = packed_panels(room_panels);
        match tree_hits_if_ready(&GLOBAL_AABB_TREE, ensure_spatial_ready, &boxes, &room_panels).await {
            Ok(hits) => hits,
            Err(error) => return Ok(ReverseLookup::TreeUnavailable(format!("{error:#}"))),
        }
    };
    let mut lookup = resolve(
        db,
        store,
        dbnum,
        &boxes,
        tree_hits,
        member_hits,
        library_roots,
    )
    .await?;
    if let ReverseLookup::Resolved(affected) = &mut lookup {
        affected.durable_member_lookups = leaving.len();
        affected.durable_member_ms = member_ms;
    }
    Ok(lookup)
}

/// 房间面板退出房间定义后，自身重新成为普通构件。它没有新盒，也从来
/// 不是自己的成员，须单独折回生成根。跨多段换代以最终计算器为准。
fn include_former_panels(
    hits: &mut BTreeSet<i64>,
    delta: &PanelDelta,
    room_panels: &HashSet<RefnoEnum>,
) {
    for panel in &delta.removed {
        if !room_panels.contains(panel) {
            hits.insert(packed_refno(refno_to_e3d(*panel)));
        }
    }
}

/// 只在反查入口扩一次。空间树、投影管身及库内管身使用同一批查询盒，代际比较仍用原盒。
fn reverse_query_boxes(delta: &PanelDelta) -> anyhow::Result<Vec<Aabb>> {
    let mut boxes = delta.query_boxes();
    for bounds in &mut boxes {
        anyhow::ensure!(aabb_is_usable(bounds), "invalid panel bounds in room reverse lookup");
        *bounds = candidate_bounds(bounds);
    }
    Ok(boxes)
}

async fn tree_hits_if_ready(
    tree: &tokio::sync::RwLock<AccelerationTree>,
    check_ready: impl FnOnce() -> anyhow::Result<()>,
    boxes: &[Aabb],
    room_panels: &BTreeSet<i64>,
) -> anyhow::Result<BTreeSet<i64>> {
    let tree = tree.read().await;
    // 查旧成员和等锁期间可能开始重建，入口处的检查不能替代本次检查。
    check_ready()?;
    Ok(tree_element_hits(&tree, boxes, room_panels))
}

/// 房间面板集打包成树上条目的同一种 refno（[`packed_refno`]，会话引用只取 refno 部分）。
fn packed_panels(room_panels: &HashSet<RefnoEnum>) -> BTreeSet<i64> {
    room_panels
        .iter()
        .map(|panel| packed_refno(refno_to_e3d(*panel)))
        .collect()
}

/// 树上与任一查询盒相交的真实元素（打包 refno），房间面板（`room_panels`，[`packed_panels`] 的结果）剔掉。
/// 只看集合、不看 `noun`：不属于任何房间的 `PANE` 是结构板，是成员。
pub(crate) fn tree_element_hits(
    tree: &AccelerationTree,
    boxes: &[Aabb],
    room_panels: &BTreeSet<i64>,
) -> BTreeSet<i64> {
    let mut hits = BTreeSet::new();
    for aabb in boxes {
        for entry in tree.locate_intersecting_bounds(aabb) {
            let source = entry.refno.0 as i64;
            if room_panels.contains(&source) {
                continue;
            }
            hits.insert(source);
        }
    }
    hits
}

/// 树的答案之后的那一半：投影里的管身按盒扫（全 MDB）、库上管身范围查（不分库）、不在投影里的元素回库拿 `anc`、
/// 按属主库分桶、本库的折根。`member_hits` 是库上此刻算在离开的面板名下的成员（[`durable_panel_members`]，L1-P），
/// 与树上命中同一处置：祖先链从投影拿、拿不到回库取。拆出来是为了不碰全局树也能对着 `mem://` 测。
pub(crate) async fn resolve(
    db: &Surreal<Any>,
    store: &ModelMemoryStore,
    dbnum: u32,
    boxes: &[Aabb],
    tree_hits: BTreeSet<i64>,
    member_hits: BTreeSet<i64>,
    library_roots: &[RefNo],
) -> anyhow::Result<ReverseLookup> {
    let mut out = AffectedRoots {
        tree_hits: tree_hits.len(),
        member_hits: member_hits.len(),
        ..Default::default()
    };
    // 投影一把读锁过一遍、不分库、不复制：管身记录按盒扫（管身不进树）；命中的（管身 / 树上点到的 / 库上算在离开的面板
    let mut ancestors_of: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut tube_hits: BTreeSet<i64> = BTreeSet::new();
    store.for_each_record(ProjectionScope::Current, |record| {
        let source = packed_refno(record.source_refno);
        let tube_hit = record.tube.is_some() && {
            let aabb = Aabb::new(record.world_bounds[0].into(), record.world_bounds[1].into());
            // 盒不可用时保守纳入，交给重算的输入校验报错，不能以无候选结案。
            !boxes.is_empty() && (!aabb_is_usable(&aabb) || boxes.iter().any(|query| query.intersects(&aabb)))
        };
        if tube_hit {
            tube_hits.insert(source);
        }
        if tube_hit || tree_hits.contains(&source) || member_hits.contains(&source) {
            ancestors_of
                .entry(source)
                .or_insert_with(|| record.ancestors.clone());
        }
    });
    // 库上的管身（不在投影里的根的，以及已落库的）：范围过滤不带库，回来源与祖先链。计时（L2 的量具）。
    let started = Instant::now();
    for (source, anc) in durable_tube_hits(db, boxes).await? {
        tube_hits.insert(source);
        ancestors_of.entry(source).or_insert(anc);
    }
    out.durable_tube_ms = elapsed_ms(started);
    out.tube_hits = tube_hits.len();
    // 树上 / 成员里命中、投影里没有的元素（重启前生成 / 初始化的，本库与别的库都有）：回库拿 `anc`。
    let unknown: Vec<i64> = tree_hits
        .iter()
        .chain(member_hits.iter())
        .copied()
        .filter(|source| !ancestors_of.contains_key(source))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    out.durable_ancestor_lookups = unknown.len();
    let started = Instant::now();
    for (source, anc) in durable_ancestors(db, &unknown).await? {
        ancestors_of.insert(source, anc);
    }
    out.durable_ancestor_ms = elapsed_ms(started);

    // 分库：本库的折根；别的库的按库存下（元素 + 祖先链）不折——根清单在那个库的 T 上，由它的任务折（U3 b 档）。
    let hits: BTreeSet<i64> = tree_hits
        .iter()
        .chain(tube_hits.iter())
        .chain(member_hits.iter())
        .copied()
        .collect();
    let mut pending: Vec<(i64, Vec<i64>)> = Vec::new();
    for source in hits {
        let anc = ancestors_of.get(&source).cloned().unwrap_or_default();
        let owner = e3d_of(source).dbno();
        if owner == dbnum {
            pending.push((source, anc));
        } else {
            out.foreign.entry(owner).or_default().insert(source, anc);
        }
    }
    out.cross_library = out.foreign.values().map(BTreeMap::len).sum();
    let roots: BTreeSet<i64> = library_roots
        .iter()
        .map(|root| packed_refno(*root))
        .collect();
    let (matched, unresolved) = fold_to_roots(pending, &roots);
    out.roots = matched.into_iter().map(e3d_of).collect();
    out.unresolved = unresolved
        .iter()
        .map(|(source, _)| refno_of(*source))
        .collect();
    out.unresolved_ancestors = unresolved
        .into_iter()
        .map(|(source, anc)| (refno_of(source), anc.into_iter().map(refno_of).collect()))
        .collect();
    Ok(ReverseLookup::Resolved(out))
}

/// 元素 → 根：`anc` ∪ 自身与根清单求交；交集为空的进第二个返回值（折不出根，连同它的祖先链——调用方拿链再问一层，M2-S）。
pub(crate) fn fold_to_roots(
    hits: impl IntoIterator<Item = (i64, Vec<i64>)>,
    library_roots: &BTreeSet<i64>,
) -> (BTreeSet<i64>, Vec<(i64, Vec<i64>)>) {
    let mut roots = BTreeSet::new();
    let mut unresolved = Vec::new();
    for (source, ancestors) in hits {
        let mut matched = false;
        for candidate in std::iter::once(source).chain(ancestors.iter().copied()) {
            if library_roots.contains(&candidate) {
                roots.insert(candidate);
                matched = true;
            }
        }
        if !matched {
            unresolved.push((source, ancestors));
        }
    }
    (roots, unresolved)
}

/// 库上此刻算在这些面板名下的成员：每块面板一句 `SELECT VALUE out FROM {panel}->room_relate`（`in` 是 `unique_room_relate`
/// 的前缀，走索引；与 `room::model::existing_members_of_panel` 同一句，只是库句柄由调用方给、多块一次收齐），`out` 端打包去重。
/// 这是「离开的成员」的精确集合（L1-P，2026-09-19）：一块面板动了 / 恢复了 / 不在册了，此前算在它名下的每一个成员都要重算
pub(crate) async fn durable_panel_members(
    db: &Surreal<Any>,
    panels: &[RefnoEnum],
) -> anyhow::Result<BTreeSet<i64>> {
    let mut out = BTreeSet::new();
    for panel in panels {
        // `out.deleted != true`（2026-10-30 修）：构件被删后 `pe` 行留着
        // `deleted=true`，而 `room_relate` 边不清，真库实测有 196 条这样的脏边
        // （BEND 44 / FTUB 152），它们的 `out` 端既已删除又没有 `inst_relate` 几何。
        // 不过滤的话这些边会以「房间成员」身份进入枚举，`durable_ancestors` 查不到
        // `!NONE` 在 mem 引擎上不是 true，会误杀老边。
        // 用 graph traversal 后接 WHERE（真库实测 +20ms），不用
        // `FROM room_relate WHERE in = …`——后者要走全表扫，慢 13 倍。
        let members: Vec<RefnoEnum> = db
            .query(format!(
                "SELECT VALUE out FROM {}->room_relate WHERE out.deleted != true;",
                panel.to_pe_key()
            ))
            .await?
            .check()?
            .take(0)?;
        out.extend(
            members
                .into_iter()
                .map(|member| packed_refno(refno_to_e3d(member))),
        );
    }
    Ok(out)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn e3d_of(packed: i64) -> RefNo {
    let raw = packed as u64;
    RefNo::new((raw >> 32) as u32, raw as u32)
}

fn refno_of(packed: i64) -> RefnoEnum {
    crate::model_domain::generation_root::refno_from_e3d(e3d_of(packed))
}

#[derive(serde::Deserialize)]
struct AncestorRow {
    refno: RefnoEnum,
    #[serde(default)]
    anc: Option<Vec<i64>>,
}

fn rows_into_pairs(rows: Vec<AncestorRow>) -> Vec<(i64, Vec<i64>)> {
    rows.into_iter()
        .map(|row| {
            (
                packed_refno(refno_to_e3d(row.refno)),
                row.anc.unwrap_or_default(),
            )
        })
        .collect()
}

/// 一个盒的 SurrealQL 相交谓词（闭区间，与 `intersecting_panel_slots` 同口径）：`aabb_d` 是行上的值字段，
fn box_predicate(aabb: &Aabb) -> String {
    format!(
        "(aabb_d.mins[0] <= {} AND aabb_d.maxs[0] >= {} AND aabb_d.mins[1] <= {} AND aabb_d.maxs[1] >= {} AND aabb_d.mins[2] <= {} AND aabb_d.maxs[2] >= {})",
        aabb.maxs.x, aabb.mins.x, aabb.maxs.y, aabb.mins.y, aabb.maxs.z, aabb.mins.z
    )
}

/// 库上的隐式管身里、世界盒与任一查询盒相交的：来源元素 + 祖先链。**不分库**（面板在 A、管身在 B 是常态，
/// 慢了给 `tubi_relate` 补 `aabb_d` 平副本，不在这里加库过滤。
pub(crate) async fn durable_tube_hits(
    db: &Surreal<Any>,
    boxes: &[Aabb],
) -> anyhow::Result<Vec<(i64, Vec<i64>)>> {
    if boxes.is_empty() {
        return Ok(Vec::new());
    }
    anyhow::ensure!(boxes.iter().all(aabb_is_usable), "invalid tube query bounds");
    let predicate = boxes
        .iter()
        .map(box_predicate)
        .collect::<Vec<_>>()
        .join(" OR ");
    let rows: Vec<AncestorRow> = db
        .query(format!(
            "SELECT in AS refno, anc FROM tubi_relate WHERE aabb_d != NONE AND ({predicate});"
        ))
        .await?
        .check()?
        .take(0)?;
    Ok(rows_into_pairs(rows))
}

/// 停放给别的库的根级工作项（U3 b 档）：停放方任务的开工前对齐把常驻从 `from_generation` 换到 `to_generation`
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomRoots {
    pub from_generation: String,
    pub to_generation: String,
    /// 打包 refno → 祖先链（自身 → 顶层）。
    pub elements: BTreeMap<i64, Vec<i64>>,
    /// 停放方（dbnum）。同一段被并进来时保留第一个。
    pub parked_by: u32,
    /// 第一次停进来的时刻（`/health` 报年龄）。
    pub parked_at: Instant,
}

impl RoomRoots {
    pub(crate) fn summary(&self) -> String {
        format!(
            "{} 个元素（{} → {}，dbnum={} 停放）",
            self.elements.len(),
            short_generation(&self.from_generation),
            short_generation(&self.to_generation),
            self.parked_by
        )
    }
}

fn short_generation(generation: &str) -> String {
    generation.chars().take(12).collect()
}

/// 进程内的停放槽：`dbnum → 停放物（按停进来的先后）`。
static PARKED: RwLock<BTreeMap<u32, Vec<RoomRoots>>> = RwLock::new(BTreeMap::new());

fn parked_read() -> std::sync::RwLockReadGuard<'static, BTreeMap<u32, Vec<RoomRoots>>> {
    PARKED.read().unwrap_or_else(PoisonError::into_inner)
}

fn parked_write() -> std::sync::RwLockWriteGuard<'static, BTreeMap<u32, Vec<RoomRoots>>> {
    PARKED.write().unwrap_or_else(PoisonError::into_inner)
}

/// 往 `dbnum` 的槽里停一条。同 `from → to` 的并进已有那条（元素并集、保留最早的时刻与第一个停放方）——
/// 面板挪回去再挪回来会得到同一对代号，两次命中的是同一批元素。空条不停。回这个库槽里现在的条数。
pub(crate) fn park(dbnum: u32, entry: RoomRoots) -> usize {
    if entry.elements.is_empty() {
        return parked_read().get(&dbnum).map_or(0, Vec::len);
    }
    let mut slots = parked_write();
    let slot = slots.entry(dbnum).or_default();
    match slot.iter_mut().find(|parked| {
        parked.from_generation == entry.from_generation
            && parked.to_generation == entry.to_generation
    }) {
        Some(parked) => parked.elements.extend(entry.elements),
        None => slot.push(entry),
    }
    slot.len()
}

/// `dbnum` 槽里的全部停放物（按停进来的先后），不取走——消费成功才 [`clear`]，失败留着让下一个任务再接。
pub(crate) fn pending(dbnum: u32) -> Vec<RoomRoots> {
    parked_read().get(&dbnum).cloned().unwrap_or_default()
}

/// 清空 `dbnum` 的槽，回清掉的条数。只在这个库的房间重算**整库**成功之后调（覆盖一切——中途停进来的段若说的是
/// 更后面的代，③ 欠着、账本里还有那一段，下一个任务照样接得上），或它的库上代号已与常驻相等（停放物说的都是它已经
pub(crate) fn clear(dbnum: u32) -> usize {
    parked_write().remove(&dbnum).map_or(0, |slot| slot.len())
}

/// 「重新生成房间」一次清全部库的停放链：换代重建之后，停放物记的 `from → to` 说的都是
pub(crate) fn clear_all() -> usize {
    let mut slots = parked_write();
    let count = slots.values().map(Vec::len).sum();
    slots.clear();
    count
}

/// 定向成功之后只清**消费过的**那几段（审核 L3，2026-09-19）：`consumed` 是这个任务开工时从槽里取走、接进准入链、
/// 别的库停进来的（新的一段、或同一段并进来的新元素）都不在快照里，**留着**给下一个任务接——此前这里 `clear(dbnum)`
pub(crate) fn clear_consumed(dbnum: u32, consumed: &[RoomRoots]) -> (usize, usize) {
    if consumed.is_empty() {
        return (0, parked_read().get(&dbnum).map_or(0, Vec::len));
    }
    let mut slots = parked_write();
    let Some(slot) = slots.get_mut(&dbnum) else {
        return (0, 0);
    };
    let before = slot.len();
    for entry in consumed {
        if let Some(parked) = slot.iter_mut().find(|parked| {
            parked.from_generation == entry.from_generation
                && parked.to_generation == entry.to_generation
        }) {
            parked
                .elements
                .retain(|element, _| !entry.elements.contains_key(element));
        }
    }
    slot.retain(|parked| !parked.elements.is_empty());
    let left = slot.len();
    if left == 0 {
        slots.remove(&dbnum);
    }
    (before - left, left)
}

/// 整库房间重算盖章（代号 `stamped_gen`）成功后清理已被本代覆盖的停放记录：
pub(crate) fn clear_covered_by_stamp(
    dbnum: u32,
    before: &[RoomRoots],
    stamped_gen: &str,
) -> (usize, usize) {
    let mut slots = parked_write();
    let Some(slot) = slots.get_mut(&dbnum) else {
        return (0, 0);
    };
    let initial = slot.len();
    slot.retain(|parked| parked.to_generation != stamped_gen);
    for entry in before {
        if let Some(parked) = slot.iter_mut().find(|parked| {
            parked.from_generation == entry.from_generation
                && parked.to_generation == entry.to_generation
        }) {
            parked
                .elements
                .retain(|element, _| !entry.elements.contains_key(element));
        }
    }
    slot.retain(|parked| !parked.elements.is_empty());
    let left = slot.len();
    if left == 0 {
        slots.remove(&dbnum);
    }
    (initial - left, left)
}

/// 消费停放物（U3 b 档）：链上各段的元素（带祖先链）与本库 `DbSet@T` 的根清单求交，得要重算的根（去重、按打包
pub(crate) fn fold_parked(
    parked: &[RoomRoots],
    library_roots: &[RefNo],
) -> (Vec<RefNo>, Vec<(RefnoEnum, Vec<RefnoEnum>)>) {
    let roots: BTreeSet<i64> = library_roots
        .iter()
        .map(|root| packed_refno(*root))
        .collect();
    // 同一元素在几段里都出现（挪走又挪回）只折一次；祖先链取最长的那份（空链是「没取到」，别拿它盖住有的）。
    let mut hits: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for (element, anc) in parked.iter().flat_map(|entry| entry.elements.iter()) {
        let slot = hits.entry(*element).or_default();
        if anc.len() > slot.len() {
            *slot = anc.clone();
        }
    }
    let (matched, unresolved) = fold_to_roots(hits, &roots);
    (
        matched.into_iter().map(e3d_of).collect(),
        unresolved
            .into_iter()
            .map(|(source, anc)| (refno_of(source), anc.into_iter().map(refno_of).collect()))
            .collect(),
    )
}

/// 停放方任务的定向重算**结论定为 `Targeted` 之后**调：反查 `foreign` 的每一桶连同这一段换代（`from` = 它开工前对齐的
pub(crate) fn park_foreign_hits(
    parked_by: u32,
    from_generation: &str,
    to_generation: &str,
    foreign: &BTreeMap<u32, BTreeMap<i64, Vec<i64>>>,
) -> Vec<String> {
    let now = Instant::now();
    foreign
        .iter()
        .filter(|(_, elements)| !elements.is_empty())
        .map(|(dbnum, elements)| {
            let entries = park(
                *dbnum,
                RoomRoots {
                    from_generation: from_generation.to_owned(),
                    to_generation: to_generation.to_owned(),
                    elements: elements.clone(),
                    parked_by,
                    parked_at: now,
                },
            );
            format!(
                "已为 dbnum={dbnum} 停放 {} 个元素（{} → {}），它的槽里现有 {entries} 段",
                elements.len(),
                short_generation(from_generation),
                short_generation(to_generation)
            )
        })
        .collect()
}

/// `/health.room_build.parked`：每个有停放物的库一格 `{ entries, elements, oldest_age_ms, segments: ["g1→g2 (dbnum=A)"] }`。
/// 空槽不出现（`{}` = 谁也不欠谁）。
pub fn parked_health() -> serde_json::Value {
    let slots = parked_read();
    serde_json::Value::Object(
        slots
            .iter()
            .filter(|(_, slot)| !slot.is_empty())
            .map(|(dbnum, slot)| {
                (
                    dbnum.to_string(),
                    serde_json::json!({
                        "entries": slot.len(),
                        "elements": slot.iter().map(|entry| entry.elements.len()).sum::<usize>(),
                        "oldest_age_ms": slot
                            .iter()
                            .map(|entry| entry.parked_at.elapsed().as_millis() as u64)
                            .max()
                            .unwrap_or(0),
                        "segments": slot
                            .iter()
                            .map(|entry| format!(
                                "{}→{} (dbnum={})",
                                short_generation(&entry.from_generation),
                                short_generation(&entry.to_generation),
                                entry.parked_by
                            ))
                            .collect::<Vec<_>>(),
                    }),
                )
            })
            .collect(),
    )
}

/// 树上 / 成员里命中、投影里没有的元素：按记录 id（真实元素的 `inst_relate` 记录 id 就是它的 refno）批量取 `anc`；
/// 那里没有行的（隐式管身的来源是 BRAN 那种容器，它只在 `tubi_relate` 的 `in` 上出现——库上算在面板名下的管身成员就是
/// 这一种，L1-P）再按 `in` 到 `tubi_relate` 取一遍（`idx_tubi_relate_in`）。两处都没有的不出现在返回里（调用方按空链处置）。
pub(crate) async fn durable_ancestors(
    db: &Surreal<Any>,
    sources: &[i64],
) -> anyhow::Result<Vec<(i64, Vec<i64>)>> {
    const CHUNK: usize = 400;
    let mut out = Vec::new();
    for chunk in sources.chunks(CHUNK) {
        let targets = chunk
            .iter()
            .map(|source| format!("inst_relate:⟨{}⟩", refno_of(*source)))
            .collect::<Vec<_>>()
            .join(", ");
        let rows: Vec<AncestorRow> = db
            .query(format!("SELECT in AS refno, anc FROM {targets};"))
            .await?
            .check()?
            .take(0)?;
        out.extend(rows_into_pairs(rows));
    }
    let found: BTreeSet<i64> = out.iter().map(|(source, _)| *source).collect();
    let tube_sources: Vec<i64> = sources
        .iter()
        .copied()
        .filter(|source| !found.contains(source))
        .collect();
    for chunk in tube_sources.chunks(CHUNK) {
        let targets = chunk
            .iter()
            .map(|source| format!("pe:⟨{}⟩", refno_of(*source)))
            .collect::<Vec<_>>()
            .join(", ");
        let rows: Vec<AncestorRow> = db
            .query(format!(
                "SELECT in AS refno, anc FROM tubi_relate WHERE in IN [{targets}];"
            ))
            .await?
            .check()?
            .take(0)?;
        let mut seen = BTreeSet::new();
        out.extend(
            rows_into_pairs(rows)
                .into_iter()
                .filter(|(source, _)| seen.insert(*source)),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::RefU64;
    use aios_core::accel_tree::acceleration_tree::RStarBoundingBox;
    use e3d_model::elmodl::GeometryId;
    use glam::DMat4;
    use parry3d::math::Point;

    use crate::model::memory_store::{
        ProjectedGeometry, ProjectedShape, ProjectedTube, ProjectionCommit, ProjectionScope,
    };

    fn packed(word0: u32, word1: u32) -> i64 {
        packed_refno(RefNo::new(word0, word1))
    }

    fn aabb(min: f32, max: f32) -> Aabb {
        Aabb::new(Point::new(min, min, min), Point::new(max, max, max))
    }

    fn refno(word0: u32, word1: u32) -> RefnoEnum {
        RefnoEnum::from(RefU64::from_two_nums(word0, word1))
    }

    #[test]
    fn a_former_panel_needs_membership_even_without_a_box_or_previous_members() {
        let former = refno(24381, 7);
        let restored = refno(24381, 8);
        let delta = PanelDelta {
            removed: vec![former, restored],
            ..PanelDelta::default()
        };
        let mut hits = BTreeSet::new();
        assert!(delta.query_boxes().is_empty());
        for _ in 0..2 {
            include_former_panels(&mut hits, &delta, &HashSet::from([restored]));
        }
        assert_eq!(hits, BTreeSet::from([packed(24381, 7)]));
    }

    #[test]
    fn a_retired_panel_is_its_own_root_until_it_rejoins_the_room_definition() {
        let former = refno(24384, 103789);
        let restored = refno(24384, 103787);
        let delta = PanelDelta {
            removed: vec![former, restored],
            ..PanelDelta::default()
        };
        let roots = BTreeSet::from([packed(24384, 103789), packed(24384, 103787)]);
        for (panels, expected) in [
            (HashSet::from([restored]), BTreeSet::from([packed(24384, 103789)])),
            (HashSet::from([former, restored]), BTreeSet::new()),
        ] {
            let mut hits = BTreeSet::new();
            include_former_panels(&mut hits, &delta, &panels);
            let (matched, unresolved) =
                fold_to_roots(hits.into_iter().map(|id| (id, Vec::new())), &roots);
            assert!(unresolved.is_empty());
            assert_eq!(matched, expected);
        }
    }

    #[test]
    fn hits_fold_to_every_library_root_on_their_ancestor_chain() {
        let roots = BTreeSet::from([packed(24381, 1), packed(24381, 2), packed(24381, 3)]);
        let (matched, unresolved) = fold_to_roots(
            [
                (packed(24381, 10), vec![packed(24381, 5), packed(24381, 1)]),
                (packed(24381, 2), vec![packed(24381, 100)]),
                (packed(24381, 30), vec![packed(24381, 3), packed(24381, 1)]),
                (packed(24381, 40), vec![packed(24381, 999)]),
            ],
            &roots,
        );
        assert_eq!(matched, BTreeSet::from([packed(24381, 1), packed(24381, 2), packed(24381, 3)]));
        assert_eq!(
            unresolved,
            vec![(packed(24381, 40), vec![packed(24381, 999)])],
            "折不出根的连同祖先链一起回（调用方拿链再问一层，M2-S）"
        );
    }

    /// 树上取候选：与任一盒相交的都算、去重；只剔房间面板集里的——不属于任何房间的 `PANE`（结构板）
    #[test]
    fn tree_candidates_exclude_only_room_panels_and_deduplicate_across_boxes() {
        let tree = AccelerationTree::load(vec![
            RStarBoundingBox::new(aabb(0.0, 1.0), refno(24381, 10), "BOX".into()),
            RStarBoundingBox::new(aabb(0.5, 1.5), refno(24381, 11), "CYLI".into()),
            RStarBoundingBox::new(aabb(0.0, 2.0), refno(24381, 7), "PANE".into()),
            RStarBoundingBox::new(aabb(0.2, 0.8), refno(24381, 8), "PANE".into()),
            RStarBoundingBox::new(aabb(10.0, 11.0), refno(24381, 12), "BOX".into()),
        ]);
        let room_panels = packed_panels(&HashSet::from([refno(24381, 7), refno(24381, 99)]));
        let hits = tree_element_hits(&tree, &[aabb(0.0, 1.0), aabb(1.2, 1.4)], &room_panels);
        assert_eq!(
            hits,
            BTreeSet::from([packed(24381, 8), packed(24381, 10), packed(24381, 11)]),
            "两个盒都命中 11 只算一次；房间面板 7 与远处的 12 不进，结构板 8 进"
        );
    }

    #[tokio::test]
    async fn reverse_query_includes_short_boxes_but_does_not_stack_margins() {
        use crate::room::resident::{PanelBounds, PanelMove};
        let mut delta = PanelDelta {
            recalc: vec![PanelMove {
                panel: refno(24381, 7),
                old: None,
                new: Some(PanelBounds([[0.; 3], [1000.; 3]])),
            }],
            ..PanelDelta::default()
        };
        let boxes = reverse_query_boxes(&delta).unwrap();
        assert_eq!(delta.query_boxes(), vec![aabb(0., 1000.)]);
        assert_eq!(boxes, vec![aabb(-1., 1001.)]);
        let tree = AccelerationTree::load(vec![
            RStarBoundingBox::new(aabb(1000.01, 1100.), refno(24381, 10), "BOX".into()),
            RStarBoundingBox::new(aabb(1001., 1100.), refno(24381, 11), "BOX".into()),
            RStarBoundingBox::new(aabb(1001.01, 1100.), refno(24381, 12), "BOX".into()),
        ]);
        assert_eq!(
            tree_element_hits(&tree, &boxes, &BTreeSet::new()),
            BTreeSet::from([packed(24381, 10), packed(24381, 11)])
        );
        // 投影管身与库内管身都接同一批盒，分别覆盖微小偏差、余量端点和余量外。
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("room_reverse_margin").await.unwrap();
        let root = RefNo::new(24381, 1);
        let mut upserts = Vec::new();
        for (i, min) in [(0, 1000.01), (1, 1001.), (2, 1001.01)] {
            let source = RefNo::new(24381, 20 + i);
            upserts.push(record(
                &format!("tube-{i}"), source, root, (min, 1100.), Some(tube(20 + i, 40 + i))
            ));
            db.query(format!(
                "CREATE tubi_relate:⟨t{i}⟩ SET in=pe:⟨24381_{}⟩, anc=[{}], aabb_d={{mins:[{min},0,0],maxs:[1100,50,50]}};",
                30 + i, packed_refno(root)
            )).await.unwrap().check().unwrap();
        }
        let store = ModelMemoryStore::default();
        store.commit(ProjectionScope::Current, vec![ProjectionCommit { upserts, ..Default::default() }]);
        let ReverseLookup::Resolved(affected) = resolve(
            &db, &store, 7997, &boxes, BTreeSet::new(), BTreeSet::new(), &[root],
        ).await.unwrap() else {
            panic!("本测试不依赖全局空间树")
        };
        assert_eq!(affected.tube_hits, 4);
        assert_eq!(affected.roots, vec![root]);

        delta.recalc[0].new = Some(PanelBounds([[2.; 3], [1.; 3]]));
        assert!(reverse_query_boxes(&delta).is_err());
    }

    fn record(
        id: &str,
        source: RefNo,
        root: RefNo,
        bounds: (f32, f32),
        tube: Option<ProjectedTube>,
    ) -> ProjectedGeometry {
        ProjectedGeometry {
            record_id: id.into(),
            geometry_id: GeometryId::Element { refno: format!("{}/{}", source.word0, source.word1), },
            source_refno: source,
            dbnum: source.dbno(),
            source_sesno: 3,
            noun: if tube.is_some() {
                "TUBI".into()
            } else {
                "BOX".into()
            },
            mesh_id: "mesh".into(),
            world_transform: DMat4::IDENTITY,
            world_bounds: [[bounds.0; 3], [bounds.1; 3]],
            ancestors: vec![packed_refno(root)],
            shape: ProjectedShape::Baked,
            tube,
        }
    }

    fn tube(from: u32, to: u32) -> ProjectedTube {
        ProjectedTube {
            route_ordinal: 0,
            from: RefNo::new(24381, from),
            to: RefNo::new(24381, to),
            invalid: false,
        }
    }

    /// 树的答案之后那一半（`mem://`，不碰全局树）：投影里的管身按盒扫进来、库上管身范围查进来、树上命中但
    /// 第四路（L1-P，2026-09-19）：**离开的成员**从库上按面板取——`{panel}->room_relate` 名下的每一个 `out`——与树上命中
    /// 同一处置：投影里有的祖先链从投影拿，没有的回库取（`inst_relate` 没有行的管身来源再到 `tubi_relate` 按 `in` 取）；
    #[tokio::test]
    async fn resolve_joins_tree_projection_and_durable_tubes_into_library_roots() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("room_reverse").await.unwrap();
        let root_a = RefNo::new(24381, 1);
        let root_b = RefNo::new(24381, 2);
        let root_c = RefNo::new(24381, 3);
        let root_d = RefNo::new(24381, 4);
        let library_roots = [root_a, root_b, root_c, root_d];
        // 库上：不在投影里的元素 24381/300（根 C）带 anc；管身行 24381/400（根 D，盒 [5,6]）与 24381/500
        // 面板 24381/7 此刻名下的成员边（`room_relate`，in = 面板、out = 成员）：投影里的 100（树也命中它，只算一次）、
        // 不在投影里的 310（`inst_relate` 带 anc → 根 C）、盒远在 [50,51] 的管身来源 500（只有 `tubi_relate` 行，
        // 祖先链要走第二遍按 `in` 取 → 根 D）、别的库的 24382/20（`inst_relate` 带 anc → 进 foreign）。
        db.query(format!(
            r#"
            CREATE inst_relate:⟨24381_300⟩ SET in=pe:⟨24381_300⟩, anc=[{}, {}], dbnum=7997;
            CREATE inst_relate:⟨24381_310⟩ SET in=pe:⟨24381_310⟩, anc=[{}], dbnum=7997;
            CREATE inst_relate:⟨24382_8⟩ SET in=pe:⟨24382_8⟩, anc=[{}, {}], dbnum=7998;
            CREATE inst_relate:⟨24382_20⟩ SET in=pe:⟨24382_20⟩, anc=[{}], dbnum=7998;
            CREATE tubi_relate:⟨t400⟩ SET in=pe:⟨24381_400⟩, anc=[{}], dbnum=7997, aabb_d={{mins:[5,5,5],maxs:[6,6,6]}};
            CREATE tubi_relate:⟨t500⟩ SET in=pe:⟨24381_500⟩, anc=[{}], dbnum=7997, aabb_d={{mins:[50,50,50],maxs:[51,51,51]}};
            CREATE tubi_relate:⟨t501⟩ SET in=pe:⟨24381_500⟩, anc=[{}], dbnum=7997, aabb_d={{mins:[50,50,50],maxs:[51,51,51]}};
            CREATE tubi_relate:⟨t9⟩ SET in=pe:⟨24382_9⟩, anc=[{}], dbnum=7998, aabb_d={{mins:[5,5,5],maxs:[6,6,6]}};
            -- 已删构件：`deleted=true` 且没有 `inst_relate` 几何（真库 196 条脏边的形状）。
            -- 它挂在面板 7 名下，但 `durable_panel_members` 必须把它滤掉。
            CREATE pe:⟨24381_600⟩ SET deleted = true, noun = 'BEND';
            -- 老边的 `deleted` 是 NONE（真库大量如此），必须**不**被误杀。给它一条 anc，
            -- 让它折到根 C 上，不落进 `unresolved` 干扰既有断言。
            CREATE pe:⟨24381_601⟩ SET noun = 'FTUB';
            CREATE inst_relate:⟨24381_601⟩ SET in=pe:⟨24381_601⟩, anc=[{}], dbnum=7997;
            INSERT RELATION INTO room_relate [
                {{ id: room_relate:7_100, in: pe:⟨24381_7⟩, out: pe:⟨24381_100⟩, room_num: 'R1' }},
                {{ id: room_relate:7_310, in: pe:⟨24381_7⟩, out: pe:⟨24381_310⟩, room_num: 'R1' }},
                {{ id: room_relate:7_500, in: pe:⟨24381_7⟩, out: pe:⟨24381_500⟩, room_num: 'R1' }},
                {{ id: room_relate:7_20, in: pe:⟨24381_7⟩, out: pe:⟨24382_20⟩, room_num: 'R1' }},
                {{ id: room_relate:7_600, in: pe:⟨24381_7⟩, out: pe:⟨24381_600⟩, room_num: 'R1' }},
                {{ id: room_relate:7_601, in: pe:⟨24381_7⟩, out: pe:⟨24381_601⟩, room_num: 'R1' }},
                {{ id: room_relate:8_900, in: pe:⟨24381_8⟩, out: pe:⟨24381_900⟩, room_num: 'R2' }}
            ];
            "#,
            packed(24381, 77),
            packed_refno(root_c),
            packed_refno(root_c),
            packed(24382, 88),
            packed(24382, 1),
            packed(24382, 1),
            packed_refno(root_d),
            packed_refno(root_d),
            packed_refno(root_d),
            packed(24382, 1),
            packed_refno(root_c),
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
        // 601 的 `deleted` 是 NONE（老边），必须保留——`!NONE` 在 mem 引擎上不是 true，
        let member_hits = durable_panel_members(&db, &[refno(24381, 7)])
            .await
            .unwrap();
        assert_eq!(
            member_hits,
            BTreeSet::from([
                packed(24381, 100),
                packed(24381, 310),
                packed(24381, 500),
                packed(24382, 20),
                packed(24381, 601),
            ]),
            "面板此刻名下的成员，去重、不分库；已删的 600 不进，`deleted` 为 NONE 的 601 保留"
        );
        assert!(
            durable_panel_members(&db, &[refno(24381, 99)])
                .await
                .unwrap()
                .is_empty(),
            "没有成员边的面板：空"
        );
        // 投影：根 A 的构件 100（盒 [0,1]）与根 B 的管身 200（盒 [4.5,5.5]，与查询盒 [5,6] 相交）；
        let store = ModelMemoryStore::default();
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![
                    record(
                        "24381_100",
                        RefNo::new(24381, 100),
                        root_a,
                        (0.0, 1.0),
                        None,
                    ),
                    record(
                        "24381_101_tube",
                        RefNo::new(24381, 101),
                        root_a,
                        (80.0, 81.0),
                        Some(tube(100, 102)),
                    ),
                    record("24381_200_tube", RefNo::new(24381, 200), root_b, (4.5, 5.5), Some(tube(201, 202))),
                    record("24382_10_tube", RefNo::new(24382, 10), RefNo::new(24382, 2), (5.2, 5.8), Some(tube(11, 12))),
                ],
                ..ProjectionCommit::default()
            }],
        );
        // 树的答案（模拟）：投影里的 100、库上的 300、折不出根的 24381/600；别的库的 24382/8（库上有 anc）与
        let tree_hits = BTreeSet::from([
            packed(24381, 100),
            packed(24381, 300),
            packed(24382, 8),
            packed(24383, 8),
            packed(24381, 600),
        ]);
        let boxes = [aabb(0.0, 1.0), aabb(5.0, 6.0)];
        let ReverseLookup::Resolved(affected) = resolve(
            &db,
            &store,
            7997,
            &boxes,
            tree_hits.clone(),
            member_hits.clone(),
            &library_roots,
        )
        .await
        .unwrap() else {
            panic!("树就绪与否不在这一半判")
        };
        assert_eq!(affected.roots, vec![root_a, root_b, root_c, root_d], "{affected:?}");
        assert_eq!(affected.tree_hits, 5);
        assert_eq!(affected.tube_hits, 4, "投影里的 200 与 24382/10 + 库上的 400 与 24382/9；远处的 101 / 500 不按盒算——两路都不分库");
        assert_eq!(
            affected.member_hits, 5,
            "面板 7 名下的五个成员（含别的库的；已删的 600 不算，`deleted` 为 NONE 的 601 算）"
        );
        assert_eq!(
            affected.foreign,
            BTreeMap::from([
                (
                    7998,
                    BTreeMap::from([
                        (packed(24382, 8), vec![packed(24382, 88), packed(24382, 1)]),
                        (packed(24382, 9), vec![packed(24382, 1)]),
                        (packed(24382, 10), vec![packed(24382, 2)]),
                        (packed(24382, 20), vec![packed(24382, 1)]),
                    ]),
                ),
                (7999, BTreeMap::from([(packed(24383, 8), Vec::new())])),
            ]),
            "别的库的命中按属主库分桶、带祖先链（树上的回库取、管身行自带、投影记录自带、成员回库取）；取不到的留空链"
        );
        assert_eq!(affected.cross_library, 5, "= foreign 里元素的总数");
        assert_eq!(affected.unresolved, vec![refno(24381, 600)]);
        assert_eq!(
            affected.unresolved_ancestors,
            BTreeMap::from([(refno(24381, 600), Vec::new())]),
            "折不出根的带着它的祖先链（这里哪里都没有 600 的链 → 空）"
        );
        assert_eq!(
            affected.summary(),
            "roots=4 tree_hits=5 tube_hits=4 member_hits=5 cross_library=5 foreign_libraries=2 unresolved=1"
        );
        // 八个回库取 anc（500 在 inst_relate 没有行，第二遍按 in 到 tubi_relate 取到，两行只算一次）；三次库读各自计了时
        // （毫秒数不断言——`mem://` 上是 0 或 1）。成员那一路的计时在 `affected_roots` 里填，这一半是 0。
        assert_eq!(affected.durable_ancestor_lookups, 8);
        assert_eq!(
            affected.durable_timing(),
            format!("库上管身范围查 {}ms、回库取祖先链 8 个 {}ms、面板现存成员 0 块 0ms", affected.durable_tube_ms, affected.durable_ancestor_ms)
        );

        let ReverseLookup::Resolved(members_only) = resolve(
            &db,
            &store,
            7997,
            &[],
            BTreeSet::new(),
            member_hits,
            &library_roots,
        )
        .await
        .unwrap() else {
            panic!("树就绪与否不在这一半判")
        };
        assert_eq!(members_only.roots, vec![root_a, root_c, root_d]);
        assert_eq!(
            (
                members_only.tree_hits,
                members_only.tube_hits,
                members_only.member_hits
            ),
            (0, 0, 5)
        );
        assert_eq!(
            members_only.foreign,
            BTreeMap::from([(7998, BTreeMap::from([(packed(24382, 20), vec![packed(24382, 1)])]))])
        );
        assert!(members_only.unresolved.is_empty());
    }

    fn parked(from: &str, to: &str, by: u32, elements: &[(u32, u32)]) -> RoomRoots {
        RoomRoots {
            from_generation: from.into(),
            to_generation: to.into(),
            elements: elements
                .iter()
                .map(|(word0, word1)| (packed(*word0, *word1), vec![packed(*word0, 1)]))
                .collect(),
            parked_by: by,
            parked_at: Instant::now(),
        }
    }

    #[test]
    fn the_parking_slot_merges_the_same_segment_and_clears_per_library() {
        // 别的用例（以及别的模块的 `mem://` 端到端）也会用槽——这里用只属本用例的 dbnum。
        let (b, c) = (9_001, 9_002);
        assert!(pending(b).is_empty());
        assert_eq!(park(b, parked("g1", "g2", 7_997, &[])), 0, "空条不停");
        assert_eq!(park(b, parked("g1", "g2", 7_997, &[(24_385, 8)])), 1);
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(
            park(b, parked("g1", "g2", 7_999, &[(24_385, 8), (24_385, 9)])),
            1,
            "同一段并进已有那条"
        );
        assert_eq!(park(b, parked("g2", "g3", 7_999, &[(24_385, 10)])), 2);
        assert_eq!(park(c, parked("g1", "g2", 7_997, &[(24_386, 8)])), 1);
        let slot = pending(b);
        assert_eq!(slot.len(), 2);
        assert_eq!(
            (
                slot[0].from_generation.as_str(),
                slot[0].to_generation.as_str(),
                slot[0].parked_by,
                slot[0].elements.keys().copied().collect::<Vec<_>>(),
            ),
            ("g1", "g2", 7_997, vec![packed(24_385, 8), packed(24_385, 9)]),
            "并集、第一个停放方"
        );
        assert!(slot[0].parked_at < slot[1].parked_at, "并进来不刷新时刻，先停的排前面");
        assert_eq!(slot[0].summary(), "2 个元素（g1 → g2，dbnum=7997 停放）");
        assert_eq!(pending(b).len(), 2, "pending 不取走");
        let health = parked_health();
        let mine = &health[b.to_string()];
        assert_eq!(mine["entries"], 2);
        assert_eq!(mine["elements"], 3);
        assert!(mine["oldest_age_ms"].as_u64().is_some());
        assert_eq!(
            mine["segments"],
            serde_json::json!(["g1→g2 (dbnum=7997)", "g2→g3 (dbnum=7999)"])
        );
        assert_eq!(health[c.to_string()]["entries"], 1);
        assert_eq!(clear(b), 2);
        assert!(pending(b).is_empty());
        assert_eq!(clear(b), 0, "再清是 0，不报错");
        assert_eq!(pending(c).len(), 1, "别的库的槽不受影响");
        assert!(parked_health().get(b.to_string()).is_none(), "清空的槽不出现在 /health");
        clear(c);
    }

    #[test]
    fn clearing_the_consumed_segments_keeps_what_was_parked_while_the_task_ran() {
        let d = 9_003;
        assert_eq!(clear_consumed(d, &[]), (0, 0), "槽空、快照空");
        park(d, parked("g1", "g2", 7_997, &[(24_387, 8), (24_387, 9)]));
        park(d, parked("g2", "g3", 7_997, &[(24_387, 10)]));
        let snapshot = pending(d);
        assert_eq!(snapshot.len(), 2);
        assert_eq!(clear_consumed(d, &[]), (0, 2), "快照为空（整库 / 链上没用到停放段）不动槽，只报剩多少");
        park(d, parked("g1", "g2", 7_999, &[(24_387, 11)]));
        park(d, parked("g3", "g4", 7_999, &[(24_387, 12)]));
        assert_eq!(pending(d).len(), 3);

        assert_eq!(clear_consumed(d, &snapshot), (1, 2));
        let left = pending(d);
        assert_eq!(
            left.iter()
                .map(|entry| {
                    (
                        entry.from_generation.as_str(),
                        entry.to_generation.as_str(),
                        entry.elements.keys().copied().collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>(),
            vec![("g1", "g2", vec![packed(24_387, 11)]), ("g3", "g4", vec![packed(24_387, 12)]),],
            "中途停进来的一个元素、一段都还在"
        );
        assert_eq!(
            left[0].parked_by, 7_997,
            "并进来的那条保留第一个停放方，去元素不改它"
        );
        assert_eq!(clear_consumed(d, &snapshot), (0, 2));
        assert_eq!(clear_consumed(d, &left), (2, 0));
        assert!(pending(d).is_empty());
        assert!(parked_health().get(d.to_string()).is_none());
        assert_eq!(clear_consumed(d, &snapshot), (0, 0), "槽已没了不报错");
    }

    #[test]
    fn parked_elements_fold_to_the_library_roots_on_their_carried_ancestor_chains() {
        let root_a = RefNo::new(24_385, 1);
        let root_b = RefNo::new(24_385, 2);
        let library_roots = [root_a, root_b];
        let element = |word1: u32, anc: &[RefNo]| {
            (
                packed(24_385, word1),
                anc.iter()
                    .map(|refno| packed_refno(*refno))
                    .collect::<Vec<_>>(),
            )
        };
        let segment = |from: &str, to: &str, elements: Vec<(i64, Vec<i64>)>| RoomRoots {
            from_generation: from.into(),
            to_generation: to.into(),
            elements: elements.into_iter().collect(),
            parked_by: 7_997,
            parked_at: Instant::now(),
        };
        let (roots, unresolved) = fold_parked(
            &[
                segment(
                    "g1",
                    "g2",
                    vec![
                        element(10, &[RefNo::new(24_385, 5), root_b]),
                        element(1, &[RefNo::new(24_385, 100)]),
                    ],
                ),
                segment(
                    "g2",
                    "g3",
                    vec![
                        element(10, &[]),
                        element(40, &[RefNo::new(24_385, 999)]),
                        element(41, &[]),
                    ],
                ),
            ],
            &library_roots,
        );
        assert_eq!(roots, vec![root_a, root_b]);
        assert_eq!(
            unresolved,
            vec![
                (refno(24_385, 40), vec![refno(24_385, 999)]),
                (refno(24_385, 41), Vec::new()),
            ],
            "折不出根的带着停放方给的祖先链回（没取到 = 空链）"
        );
        assert_eq!(fold_parked(&[], &library_roots), (Vec::new(), Vec::new()));
    }

    #[test]
    fn the_durable_tube_query_is_not_filtered_by_library() {
        let production = include_str!("reverse.rs")
            .split_once("\n#[cfg(test)]")
            .expect("production code precedes the test module").0;
        let query = production
            .split_once("pub(crate) async fn durable_tube_hits(")
            .expect("durable_tube_hits").1;
        let query = &query[..query.find("\n}\n").expect("end")];
        assert!(
            query.contains("FROM tubi_relate WHERE aabb_d != NONE AND (")
                && !query.contains("dbnum ="),
            "{query}"
        );
    }

    #[test]
    fn the_box_predicate_is_a_closed_interval_test_per_axis() {
        let predicate = box_predicate(&Aabb::new(
            Point::new(1.0, 2.0, 3.0),
            Point::new(4.0, 5.0, 6.0),
        ));
        assert_eq!(
            predicate,
            "(aabb_d.mins[0] <= 4 AND aabb_d.maxs[0] >= 1 AND aabb_d.mins[1] <= 5 AND aabb_d.maxs[1] >= 2 AND aabb_d.mins[2] <= 6 AND aabb_d.maxs[2] >= 3)"
        );
    }

    #[test]
    fn clear_covered_by_stamp_drops_before_and_stamped_gen_but_keeps_newer_parked_segments() {
        let db = 9_004;
        clear(db);
        park(db, parked("g1", "g2", 7_998, &[(24_387, 1)]));
        let before = pending(db);
        park(db, parked("g1", "g2", 7_998, &[(24_387, 2)]));
        park(db, parked("g2", "g3", 7_998, &[(24_387, 3)]));

        let (removed, left) = clear_covered_by_stamp(db, &before, "g2");
        assert_eq!((removed, left), (1, 1));
        let remaining = pending(db);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].from_generation, "g2");
        assert_eq!(remaining[0].to_generation, "g3");
        clear(db);
    }

    #[tokio::test]
    async fn reverse_lookup_checks_readiness_only_after_obtaining_the_tree() {
        use crate::spatial::state::SpatialTreeState;
        let tree = tokio::sync::RwLock::new(AccelerationTree::load(vec![RStarBoundingBox::new(
            aabb(0.0, 1.0),
            refno(24381, 10),
            "BOX".into(),
        )]));
        let boxes = [aabb(0.0, 1.0)];
        let panels = BTreeSet::new();
        let state = std::cell::Cell::new(SpatialTreeState::Ready);
        let check = || {
            anyhow::ensure!(state.get().is_ready(), "{}", state.get().as_str());
            Ok(())
        };
        let writer = tree.write().await;
        let mut pending = std::pin::pin!(tree_hits_if_ready(&tree, check, &boxes, &panels));
        tokio::select! {
            biased;
            _ = &mut pending => panic!("写锁未释放，不应完成反查"),
            _ = std::future::ready(()) => {}
        }
        state.set(SpatialTreeState::Rebuilding);
        drop(writer);
        assert_eq!(pending.await.unwrap_err().to_string(), "rebuilding");
        state.set(SpatialTreeState::Ready);
        assert_eq!(
            tree_hits_if_ready(&tree, check, &boxes, &panels).await.unwrap(),
            BTreeSet::from([packed(24381, 10)])
        );
        state.set(SpatialTreeState::ReadyEmpty);
        let empty = tokio::sync::RwLock::new(AccelerationTree::default());
        assert!(tree_hits_if_ready(&empty, check, &boxes, &panels).await.unwrap().is_empty());
    }
}
