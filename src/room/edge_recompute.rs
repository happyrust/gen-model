//! 房间计算器冻结、跨库/定向房间边重算与房间代号 ACK 对齐（ADR-073 D12 / D13）。
//! 从 [`crate::model::db_adapter`] 剥离，使模型落库适配器聚焦几何记录持久化。

use std::collections::{BTreeMap, BTreeSet};
use aios_core::RefnoEnum;
use crate::room::model::{ElementRoomEdge, RoomInput, merge_root_edges};
use std::time::{Duration, Instant};

use anyhow::Context;
use e3d_io::refno::RefNo;

use crate::model_domain::generation_root::refno_from_e3d;
use crate::model::db_adapter::{
    PersistTarget, commit_publication_transaction, pack_publication_transactions,
};
use crate::model::memory_store::{ModelMemoryStore, ProjectionScope, packed_refno};

/// 任务开工时冻一份房间计算器（ADR-073 D1，硬约束：预加载房间模型只能是开工时冻结的不可变引用，
/// 任务期间不换代）。`Ok(None)` 只表示房间归属开关已关闭；开关开启但常驻模型
/// 在建（`Loading`）或建模本体失败（`Blocked`）时是 `Err`——这一轮的根都算不出房间，调用方按
/// 面板不进索引、逐根写边时是保护集（[`MemoryRoomCalculator::missing_panels`]），缺文件的 DESI 不在册；
/// 计算器里没有整体性的「输入齐不齐」判定。此前一块面板缺几何 / 一个 DESI 缺文件就在这里 `Err`，
/// 整批根「room calculator unavailable」判死（0.1.25 现场）。
/// 这里不回读库、不建模型、不换代：[`current_for_calculation`] 只取启动段装好的那份 `Arc`，
/// [`MemoryRoomCalculator::missing_panels`]: crate::room::model::MemoryRoomCalculator::missing_panels
/// [`current_for_calculation`]: crate::room::resident::current_for_calculation
pub fn frozen_room_calculator()
-> anyhow::Result<Option<crate::room::model::MemoryRoomCalculator>> {
    if super::pending::unverified() {
        return Ok(None);
    }
    frozen_room_calculator_with(crate::options::room_membership())
}

pub(crate) fn frozen_room_calculator_with(
    room_membership: bool,
) -> anyhow::Result<Option<crate::room::model::MemoryRoomCalculator>> {
    if !room_membership {
        return Ok(None);
    }
    let model = crate::room::resident::current_for_calculation()?;
    let mesh_dir = crate::options::meshes_dir();
    crate::room::model::MemoryRoomCalculator::new(model, mesh_dir).map(Some)
}

/// **一任务一台**（ADR-073 D1「任务期间不换代」的字面形态，2026-09-17 B/T1）：dbnum 任务的执行体在
/// 开工前对齐（D12）之后冻**一次**，显式传给单元工作单 → 生成 → bake，整个任务的每一根都用它；
/// 此前是 write-behind 每次 flush 各冻一台，任务中途常驻换代（`/model/ensure` 并发对齐）就会让同一任务
/// - [`Self::Disabled`]：房间开关关着——模型照常生成、不写新边（与 [`frozen_room_calculator`] 的 `Ok(None)` 同义）。
/// - [`Self::Unavailable`]：冻不出（常驻 `Loading` / `Blocked`）——本任务每一根的房间都算不出来，
#[derive(Clone)]
pub enum TaskRoomCalculator {
    Disabled,
    Frozen(std::sync::Arc<crate::room::model::MemoryRoomCalculator>),
    Unavailable(String),
}

impl TaskRoomCalculator {
    /// 冻本任务那一台：[`frozen_room_calculator`] 的三态形。开工前对齐**之后**调（钉 15）。
    pub fn freeze() -> Self {
        match frozen_room_calculator() {
            Ok(None) => Self::Disabled,
            Ok(Some(calculator)) => Self::Frozen(std::sync::Arc::new(calculator)),
            Err(error) => Self::Unavailable(format!(
                "room calculator unavailable for this task: {error:#}"
            )),
        }
    }

    /// 冻好的那台（`Disabled` / `Unavailable` 都是 `None`）。
    pub fn frozen(
        &self,
    ) -> Option<&std::sync::Arc<crate::room::model::MemoryRoomCalculator>> {
        match self {
            Self::Frozen(calculator) => Some(calculator),
            Self::Disabled | Self::Unavailable(_) => None,
        }
    }

    /// 冻不出时的那句原因；能算（或不用算）是 `None`。
    pub fn unavailable(&self) -> Option<&str> {
        match self {
            Self::Unavailable(reason) => Some(reason),
            Self::Disabled | Self::Frozen(_) => None,
        }
    }

    /// 本任务的房间代号 = 冻好的那台的 `resident_generation()`；`Disabled` / `Unavailable` 没有代号。
    /// 第三条触发（D13 ③）与定向准入（`room::recompute::durable_alignment` / `scope_for_task`）的「此刻常驻代号」从
    pub fn generation(&self) -> Option<&str> {
        self.frozen().map(|rooms| rooms.resident_generation())
    }
}

impl std::fmt::Debug for TaskRoomCalculator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => f.write_str("Disabled"),
            Self::Frozen(calculator) => f
                .debug_tuple("Frozen")
                .field(&calculator.resident_generation())
                .finish(),
            Self::Unavailable(reason) => f.debug_tuple("Unavailable").field(reason).finish(),
        }
    }
}

/// 一次整库房间边重算的账（[`recompute_dbnum_room_edges`]）。
#[derive(Debug, Clone, Default)]
pub struct RoomEdgeRecompute {
    /// 这一轮覆盖到的根数（= `covered_roots.len()` = `projected_roots + durable_roots`）。
    pub roots: usize,
    /// 这一轮**覆盖到**的根，按 refno 序：投影里有回执的根 + 调用方点名、不在投影里而从库上读回几何的根。
    pub covered_roots: Vec<RefNo>,
    /// 投影里有回执的根数。
    pub projected_roots: usize,
    /// 点名了、不在投影里、从库上读回几何的根数（含读回来一行几何都没有的）。
    pub durable_roots: usize,
    /// 从库上读回的几何条数（`inst_relate` / `tubi_relate` 行里的实例）。
    pub durable_records: usize,
    /// 回读库上几何花的时间（含在 `elapsed_ms` 里）。
    pub durable_read_ms: u128,
    /// 真重算并重写了边的根数（有几何的、算得出的；两种来源合计）。
    pub recomputed: usize,
    /// 重写出的成员边数（`room_relate`）。
    pub room_edges: usize,
    pub commits: usize,
    pub max_transaction_bytes: usize,
    /// 算不出归属的根与原因：边原样留着（陈旧可恢复），调用方按 D2 记失败。
    pub failed: Vec<(RefNo, String)>,
    /// 房间代号对齐到本台计算器的 ACK 数：重算了的根 + 投影里一条几何都没有的根（没有边可陈旧，代号照样对齐——
    pub acks_refreshed: usize,
    /// 面板级处置语句数（[`RootScope::Targeted`] 的 `panel_statements`：不在册清边 / 只改号改列），进第一笔。
    pub panel_statements: usize,
    pub elapsed_ms: u128,
}

/// [`recompute_dbnum_room_edges`] 的根范围（ADR-073 D13）。
#[derive(Debug, Clone, Copy)]
pub enum RootScope<'a> {
    /// 整库：投影里本库有回执的根 + `library_roots` 里不在投影里的根（回读库上几何）。
    All,
    /// 反向传播命中的根（`room::reverse::AffectedRoots::roots`，2026-09-17；加上停放链折出的、准入时点名的 ACK 代号不在
    /// 链上的——F3 2026-09-19）：投影里的按集合筛、集合里不在投影里的
    /// 回读库；`library_roots` 不看（命中的根本就来自它）。`panel_statements` 是面板级的处置
    /// （[`render_panel_delta_statements`]：不在册清边 / 只改号改列；[`render_recalc_panel_topology_statements`]：
    /// 要反查的面板自己的 `room_panel_relate`），作 **epilogue 进最后一笔**事务（2026-09-19 F1）：命中的每一根都重写
    /// 之后才删面板级的边——不在册面板名下的成员边正是下一个任务重走同一段时 `room::reverse::durable_panel_members`
    Targeted {
        roots: &'a [RefNo],
        panel_statements: &'a str,
    },
}

/// 面板级的两类处置渲成语句（ADR-073 D13 反查，2026-09-17）：不在册的面板清它全部出边（它名下的成员，
/// `{panel}->room_relate`）与指向它的 `room_panel_relate` 入边；只改房间号的房间对交集里的面板改列
/// （`room::resident::render_renumber_statements`）。**不查空间、不算几何**——这两类与成员的几何无关。
/// 每句以 `;\n` 收尾，直接当 [`RootScope::Targeted::panel_statements`]。要反查的那一类（`recalc`）不在这里：
pub(crate) fn render_panel_delta_statements(
    delta: &crate::room::resident::PanelDelta,
) -> String {
    let mut out = String::new();
    // 两个渲染器一个带句尾分号一个不带；这里统一成「一句一个 `;\n`」。
    let mut push = |statement: &str| {
        out.push_str(statement.trim_end().trim_end_matches(';'));
        out.push_str(";\n");
    };
    for panel in &delta.removed {
        for statement in crate::room::model::render_unregistered_panel_statements(*panel)
        {
            push(&statement);
        }
    }
    for renumber in &delta.renumbered {
        for statement in crate::room::resident::render_renumber_statements(renumber) {
            push(&statement);
        }
    }
    out
}

/// 要反查的那一类面板（`PanelDelta::recalc`：新在册 / 换了房 / 几何变了）**自己的** `room_panel_relate`
/// （F2，2026-09-19）。逐根路径只在面板所在的根被重算时写这一句（[`MemoryRoomCalculator::render_root_room_edges`]
/// 对面板元素），而定向命中的是**成员**的根——面板自己的根多半不在集合里（PANE 从树命中里剔掉、它的兄弟元素也不一定
/// 在盒里）：FRMW / SBFR 改名进关键字（NAME 是元数据、根不重生成）→ 面板新在册 → 成员的 `room_relate` 齐了，
/// 「房间 → 面板」那一半却一条没有；换了房同理（旧边留着、新边没有）。整库路与从零初始化都写，「两张边 == 从零初始化」
/// 点到同一块只渲一次（面板 refno 序、去重）。每句 `;\n` 收尾，拼在 [`render_panel_delta_statements`] 之后同进最后一笔。
/// [`MemoryRoomCalculator::render_root_room_edges`]: crate::room::model::MemoryRoomCalculator::render_root_room_edges
pub(crate) fn render_recalc_panel_topology_statements(
    rooms: &crate::room::model::MemoryRoomCalculator,
    recalc_panels: impl IntoIterator<Item = aios_core::RefnoEnum>,
) -> String {
    let mut panels: Vec<aios_core::RefnoEnum> = recalc_panels.into_iter().collect();
    panels.sort();
    panels.dedup();
    let mut out = String::new();
    for panel in panels {
        for statement in rooms.render_panel_topology_statements(panel) {
            out.push_str(statement.trim_end().trim_end_matches(';'));
            out.push_str(";\n");
        }
    }
    out
}

/// 用本库全部根的**现有几何**重算两张房间边（`RoomOnly`，d-819 / ADR-073 D13）。
/// → [`MemoryRoomCalculator::calculate_for_root`] → [`MemoryRoomCalculator::render_root_room_edges`]
/// 进 `failed`，同批其余根照常。提交全过后把这些根 ACK 的 `room_generation` 对齐到本台计算器
/// （只改这一格，几何身份不动），`e3d.room.lookup` 对它们重新回 `ready`。
/// 本库全部根（`None` = 枚举不出来，只算投影）；其中投影里没有回执的，逐根经
/// `model::record_reader::durable_records_of_root` 读回库上的 `inst_relate` / `tubi_relate` 行、折成
/// `room::model::durable_room_inputs`，走**同一个** `calculate_for_root` / `render_root_room_edges`：
/// 作答（调用方按 `WholeLibrary` 盖上）。回读一根失败（库读不出）整轮 `Err`，与写库失败同一处置。
/// 落库；同库别的根（`/model/ensure` 按需生成的）可能仍在 write-behind 队列里，两边对同一构件都是
/// **定向**（[`RootScope::Targeted`]，反向传播，2026-09-17）：根集换成反查命中的那几根——投影里的按集合筛、
/// [`MemoryRoomCalculator::calculate_for_root`]: crate::room::model::MemoryRoomCalculator::calculate_for_root
/// [`MemoryRoomCalculator::render_root_room_edges`]: crate::room::model::MemoryRoomCalculator::render_root_room_edges
pub async fn recompute_dbnum_room_edges(
    target: PersistTarget<'_>,
    store: &ModelMemoryStore,
    dbnum: u32,
    rooms: &crate::room::model::MemoryRoomCalculator,
    library_roots: Option<&[RefNo]>,
    root_scope: RootScope<'_>,
) -> anyhow::Result<RoomEdgeRecompute> {
    let (roots, panel_statements) = match root_scope {
        RootScope::All => {
            let mut roots = store.receipted_roots(ProjectionScope::Current, dbnum);
            roots.extend_from_slice(library_roots.unwrap_or_default());
            (roots, "")
        }
        RootScope::Targeted { roots, panel_statements } => (roots.to_vec(), panel_statements),
    };
    recompute_room_roots(
        target, store, dbnum, rooms, roots, panel_statements, matches!(root_scope, RootScope::All),
    ).await
}

/// 清单只决定要处理哪些根，逐根读取时才决定用哪一份几何。
pub(crate) async fn recompute_room_roots(
    target: PersistTarget<'_>,
    store: &ModelMemoryStore,
    dbnum: u32,
    rooms: &crate::room::model::MemoryRoomCalculator,
    mut roots: Vec<RefNo>,
    panel_statements: &str,
    full: bool,
) -> anyhow::Result<RoomEdgeRecompute> {
    let started = Instant::now();
    // 从读取几何到重写房间边都不能跨过同库子树的墓碑。
    let _publication = store.publication_lock(dbnum).read_owned().await;
    let scope = ProjectionScope::Current;
    roots.retain(|root| root.dbno() == dbnum);
    roots.sort_by_key(|root| packed_refno(*root));
    roots.dedup();
    let mut out = RoomEdgeRecompute {
        panel_statements: panel_statements.matches(";\n").count(),
        ..Default::default()
    };
    // 冷热根共用一批，只留构件标识和边，逐根释放实例与网格。
    let mut batch = RoomBatch::default();
    let mut refresh_acks = Vec::new();
    fn recompute_root<G: RoomInput>(
        rooms: &crate::room::model::MemoryRoomCalculator,
        root: RefNo,
        records: &[G],
        out: &mut RoomEdgeRecompute,
        batch: &mut RoomBatch,
    ) -> bool {
        if records.is_empty() {
            return true;
        }
        let elements = records.iter().map(RoomInput::element).collect::<BTreeSet<_>>();
        match rooms.calculate_for_root(records) {
            Ok(edges) => {
                batch.add(root, elements, edges);
                true
            }
            Err(error) => {
                batch.protected.extend(elements);
                out.failed.push((
                    root,
                    format!("room membership of root {root} could not be recomputed: {error:#}"),
                ));
                false
            }
        }
    }
    let mut durable_read = Duration::ZERO;
    for root in roots {
        if let Some((receipt, records)) = store.root_snapshot(scope, root) {
            out.projected_roots += 1;
            if receipt.geometry_count != records.len() {
                batch.protected.extend(records.iter().map(RoomInput::element));
                out.failed.push((root, format!(
                    "incomplete room geometry: expected {}, got {}",
                    receipt.geometry_count, records.len()
                )));
            } else if recompute_root(rooms, root, &records, &mut out, &mut batch)
                && let Some(ack) = store.publication_ack(scope, root).filter(|ack| ack.matches(&receipt))
            {
                refresh_acks.push((root, ack));
            }
        } else {
            // 清单拍完后逐出的根也走冷读。没有回执不能证明是空根。
            let read_started = Instant::now();
            let rows = crate::model::record_reader::durable_records_of_root(
                target.db(),
                refno_from_e3d(root),
            )
            .await
            .with_context(|| {
                format!("reading the durable geometry of root {root} for the room recompute")
            })?;
            durable_read += read_started.elapsed();
            let records = crate::room::model::durable_room_inputs(&rows);
            out.durable_roots += 1;
            out.durable_records += records.len();
            recompute_root(rooms, root, &records, &mut out, &mut batch);
        }
        // 覆盖统计按实际读取的根计，计算失败仍由 failed 阻止盖章。
        out.covered_roots.push(root);
    }
    out.roots = out.covered_roots.len();
    out.durable_read_ms = durable_read.as_millis();
    let (recomputed, pieces) = batch.render(rooms, &mut out);
    out.recomputed = recomputed.len();
    // 共享构件的其他根可能在归并时才发现未算齐，不能提前确认这些根。
    let failed: BTreeSet<_> = out.failed.iter().map(|(root, _)| *root).collect();
    let panel_statements = if out.failed.is_empty() { panel_statements } else { "" };
    // 面板级处置（定向才有）作 epilogue 进**最后一笔**（F1，2026-09-19）：命中的每一根都重写之后才删面板级的边。
    // `durable_panel_members` 的证据）还在；装第一笔的话失败之后那些成员就没人找得到了（`Failed` 不盖，
    let transactions = pack_publication_transactions("", &pieces, panel_statements, false);
    if full && !transactions.is_empty() {
        begin_full_recompute(target.db(), dbnum, rooms.resident_generation()).await?;
        store.note_room_generation_stamped(dbnum, None);
    }
    for statements in &transactions {
        out.max_transaction_bytes = out.max_transaction_bytes.max(statements.len());
        commit_publication_transaction(target.db(), statements, "room membership recompute").await?;
        out.commits += 1;
    }
    // 只更新参与计算的版本。提交期间重新发布的根由 record_publication_ack 再校验。
    for (root, mut ack) in refresh_acks {
        if failed.contains(&root) {
            continue;
        }
        ack.room_membership = true;
        ack.room_generation = Some(rooms.resident_generation().to_owned());
        if store.record_publication_ack(scope, root, ack) {
            out.acks_refreshed += 1;
        }
    }
    out.elapsed_ms = started.elapsed().as_millis();
    Ok(out)
}

/// 不同根可能提供同一构件的不同摆放。先按构件收齐，再按面板取最强边。
#[derive(Default)]
struct RoomBatch {
    roots: Vec<(RefNo, BTreeSet<RefnoEnum>)>,
    edges: Vec<ElementRoomEdge>,
    protected: BTreeSet<RefnoEnum>,
}

impl RoomBatch {
    fn add(&mut self, root: RefNo, elements: BTreeSet<RefnoEnum>, edges: Vec<ElementRoomEdge>) {
        self.roots.push((root, elements));
        self.edges.extend(edges);
    }

    fn render(self, rooms: &crate::room::model::MemoryRoomCalculator, out: &mut RoomEdgeRecompute)
        -> (Vec<RefNo>, Vec<(usize, String)>)
    {
        let mut by_element: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for edge in merge_root_edges(self.edges) {
            by_element.entry(edge.member.refno).or_default().push(edge);
        }
        let mut written = BTreeSet::new();
        let mut pieces = Vec::new();
        let mut recomputed = Vec::new();
        for (root, elements) in self.roots {
            if elements.is_disjoint(&self.protected) {
                recomputed.push(root);
            } else {
                out.failed.push((root, format!("共享构件所在根未算齐，保留旧边 {root}")));
            }
            let new: Vec<_> = elements.into_iter()
                .filter(|id| !self.protected.contains(id) && written.insert(*id)).collect();
            if new.is_empty() { continue; }
            let edges: Vec<_> = new.iter().filter_map(|id| by_element.remove(id)).flatten().collect();
            out.room_edges += edges.len();
            pieces.push((new.len(), rooms.render_element_edges(new, &edges)));
        }
        (recomputed, pieces)
    }
}

/// 写第一批前撤回整库承诺。中断或回退后冷根无法再借旧水位答就绪。
async fn begin_full_recompute(db: &surrealdb::Surreal<surrealdb::engine::any::Any>, dbnum: u32, generation: &str)
    -> anyhow::Result<()>
{
    let generation = crate::store_ops::dbnum_state::escape_surql_str(generation);
    db.query(format!(
        "UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, model_room_generation = NONE, \
         model_room_stray_generations = array::union(model_room_stray_generations ?? [], ['{generation}']);"
    )).await?.check()?;
    crate::store_ops::dbnum_state::invalidate_mirrored_on(db, dbnum);
    Ok(())
}

/// 定向重算成功盖章那一刻（`batch_worker::run_targeted_room_recompute`，F3 2026-09-19）：投影里本库 ACK 房间代号在准入链上
/// 任一代（`on_chain`）、又不是链尾那一代的根，代号一并对齐到链尾 `generation`——它那一代到链尾之间面板动了什么链上各段都
/// （算不了房间的进程，`room_membership()` 为 false）同样不动。候选前移了的（回执与 ACK 对不上）`record_publication_ack` 拒收，由它自己的刷盘另记。
pub fn align_room_acks_along_chain(
    store: &ModelMemoryStore,
    dbnum: u32,
    on_chain: &BTreeSet<String>,
    generation: &str,
) -> usize {
    let scope = ProjectionScope::Current;
    let mut aligned = 0;
    for root in store.roots(scope) {
        if root.dbno() != dbnum {
            continue;
        }
        let Some(mut ack) = store.publication_ack(scope, root) else {
            continue;
        };
        if ack.dbnum != dbnum || !ack.room_membership {
            continue;
        }
        let Some(current) = ack.room_generation.as_deref() else {
            continue;
        };
        if current == generation || !on_chain.contains(current) {
            continue;
        }
        ack.room_generation = Some(generation.to_owned());
        if store.record_publication_ack(scope, root, ack) {
            aligned += 1;
        }
    }
    aligned
}

/// 任务准入时冻结的 resident generation；房间开关关闭时没有这道完成要求。
/// 一个 DESI 前进却没动房间 / 面板时代号不变，此前的根 ACK 照旧有效。
/// [`MemoryRoomCalculator::resident_generation`]: crate::room::model::MemoryRoomCalculator::resident_generation
pub fn required_room_generation() -> anyhow::Result<Option<String>> {
    if !crate::options::room_membership() {
        return Ok(None);
    }
    Ok(Some(
        crate::room::resident::current_for_calculation()?.input_version(),
    ))
}

/// 任务开工前把常驻房间模型对齐到此刻的文件版本（ADR-073 D12）——**冻计算器之前**调一次。
/// `/health.features.room` 记 `stage=refresh` 缺口。回执里 `Rebuilt` / `Failed` 打一行任务日志，
/// 初始化双 lane、读透侧 ensure 准入）经这里调，不直接摸 `room_resident`。
pub async fn refresh_room_reference_before_task(
    dbnum: u32,
) -> crate::room::resident::RoomReferenceRefresh {
    refresh_reference_at(dbnum,0).await
}

pub(crate) async fn refresh_reference_at(dbnum:u32,target:i32) -> crate::room::resident::RoomReferenceRefresh {
    let refresh = super::pending::refresh(dbnum,target).await;
    if let Some(line) = refresh.log_line() {
        println!("dbnum={dbnum} {line}");
    }
    refresh
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use crate::room::model::{RoomPanelMap, RoomPanels, MemoryRoomCalculator, RoomMember, box_mesh_for_test};
    use crate::room::predicate::MemberRelation;

    fn calculator() -> MemoryRoomCalculator {
        let panels = [RefnoEnum::from("7000_1"),RefnoEnum::from("7000_2")];
        let map = RoomPanelMap{
            rooms: panels.iter().enumerate().map(|(i,panel)|RoomPanels{
                room:RefnoEnum::from(format!("7000_{}",10+i).as_str()),
                room_num:format!("R{}",i+1),panels:vec![*panel]
            }).collect(),
            all_panels:panels.into_iter().collect(),
        };
        MemoryRoomCalculator::from_memory_panels(map,panels.into_iter().map(|id|(id,
            box_mesh_for_test(glam::Vec3::ZERO,glam::Vec3::ONE),glam::Mat4::IDENTITY))).unwrap()
    }

    #[tokio::test]
    async fn shared_member_keeps_both_placements_and_protects_old_edges() -> anyhow::Result<()> {
        let db=surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("test").use_db("room_shared").await?;
        let rooms = calculator();
        let element=RefnoEnum::from("24384_7");
        let edge=|panel: &str, num: &str,f| ElementRoomEdge {
            panel:panel.into(), room_num:num.to_owned(),
            member:RoomMember{refno:element,inside_count:2,center_dist:3.,
                overlap_fraction:Some(f),relation:Some(MemberRelation::Intersecting)}
        };
        for order in [[1,2],[2,1]] {
            let mut batch=RoomBatch::default();
            for i in order {
                let edges=if i==1 {vec![edge("7000_1","R1",0.3)]} else {
                    vec![edge("7000_2","R2",0.8),edge("7000_1","R1",0.6)]
                };
                batch.add(RefNo::new(24384,i),BTreeSet::from([element]),edges);
            }
            let mut out=RoomEdgeRecompute::default();
            let (roots,pieces)=batch.render(&rooms,&mut out);
            assert_eq!((roots.len(),pieces.len(),out.room_edges),(2,1,2));
            commit_publication_transaction(&db,&pieces[0].1,"room test").await?;
            let mut blocked=RoomBatch::default();
            blocked.protected.insert(element);
            blocked.add(RefNo::new(24384,1),BTreeSet::from([element]),vec![]);
            let (roots,pieces)=blocked.render(&rooms,&mut out);
            assert!(roots.is_empty() && pieces.is_empty() && out.failed.len()==1);
            let mut values:Vec<f64>=db.query("SELECT VALUE overlap_fraction FROM room_relate;").await?.check()?.take(0)?;
            values.sort_by(f64::total_cmp);
            assert_eq!(values,[0.6,0.8]);
        }
        Ok(())
    }

    #[tokio::test]
    async fn interrupted_batches_revoke_the_old_stamp_even_after_rollback() -> anyhow::Result<()> {
        use crate::room::recompute::{plan_startup_room_check,StartupRoomCheckPlan};
        use crate::room::resident::RoomUpdateRecord;
        use crate::store_ops::dbnum_state::DbnumState;
        let db=surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("test").use_db("room_interrupt").await?;
        db.query("CREATE dbnum_watermark:8000 SET dbnum = 8000, model_room_generation = 'old', model_sesno = 24;").await?.check()?;
        begin_full_recompute(&db,8000,"new").await?;
        commit_publication_transaction(&db,"CREATE test_batch:one;","room test").await?;
        assert!(commit_publication_transaction(&db,"THROW 'injected';","room test").await.is_err());
        let mut r = db.query("SELECT model_room_generation, model_sesno, model_room_stray_generations FROM dbnum_watermark:8000;").await?.check()?;
        let rows: Vec<serde_json::Value>=r.take(0)?;
        assert!(rows[0]["model_room_generation"].is_null());
        assert_eq!(rows[0]["model_sesno"],24);
        assert_eq!(rows[0]["model_room_stray_generations"],serde_json::json!(["new"]));
        let states=[DbnumState{dbnum:8000,model_room_stray_generations:vec!["new".into()],..Default::default()}];
        let record=RoomUpdateRecord{room_updated_at:"t".into(),room_dbnum_sesnos:BTreeMap::new(),generation:"old".into()};
        for generation in ["old","new"] {
            assert!(matches!(plan_startup_room_check(&BTreeSet::new(),&states,Some(&record),generation),StartupRoomCheckPlan::NeedsFullInit));
        }
        Ok(())
    }
}
