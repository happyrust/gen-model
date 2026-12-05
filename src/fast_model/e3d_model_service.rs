//! 生产环境唯一的 `e3d-model` 生成与增量入口。
//!
//! 生成出来的几何只落进程内投影存储（[`crate::fast_model::model_memory_store`]）。
//! **本模块不认识数据库**：没有 SurrealDB 句柄，不拼 SQL，不开发布事务。把投影搬进库里
//! 是另一层适配器的事，它从存储里读结构化记录，不必回头再算一遍几何。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::{RefU64, RefnoEnum};
use anyhow::{Context, bail};
use e3d_io::db_element::{DbFilePin, DbFileResolver, DbSet, template_file_for};
use e3d_io::engine::{ReadOnlyEngine, ScanTier};
use e3d_io::refno::RefNo;
use e3d_io::session::DbView;
use e3d_model::catalogue::CatalogueMeshCache;
use e3d_model::elmodl::{GeneratedElement, GeometryId};
use e3d_model::increment::{
    IncrementReport, PlanLimits, UpdatePlan, collect_window, execute_plan, increment_update,
    plan_update, plan_update_with,
};
use e3d_model::ledger::{ChangeLedger, Disposition};
use e3d_model::pipeline::{
    GenerationHooks, GenerationStopped, NoHooks, Report, Stop, generate_subtree_with_cache,
    generate_subtree_with_hooks,
};
use e3d_model::primitive_instance::canonical_primitive_mesh;
use e3d_model::transform::dmat4_to_affine4x3;
use glam::DMat4;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::data_interface::cata_closure::{CataDbLocator, InMemoryCataLocator};
use crate::data_interface::direct_store::{DbPin, DirectSchema};
use crate::data_interface::geom_error::GeometryFailurePolicy;
use crate::data_interface::mdb_membership;
use crate::data_interface::model_source;
use crate::data_interface::rigid_motion::{
    RepublishGate, TransformAnchor, bounds_of_points, republish_gate, republish_records,
};
use crate::fast_model::e3d_mesh_store::{
    E3dPersistReport, LineKind, MeshWrite, baked_lines_id, baked_mesh_id, canonical_mesh_id,
    ensure_lines_file, ensure_mesh_file, geometry_record_id, read_mesh_file,
};
use crate::fast_model::historical_input::HistoricalInputLru;
use crate::fast_model::model_memory_store::{
    CommitScope, ModelMemoryStore, ProjectedGeometry, ProjectedLine, ProjectedShape, ProjectedTube,
    ProjectionCommit, ProjectionScope, RootReceipt, packed_refno,
};


#[cfg(test)]
#[path = "orientation_increment_regression_tests.rs"]
mod orientation_increment_regression_tests;

#[cfg(test)]
#[path = "orientation_source_diff_fixture.rs"]
mod orientation_source_diff_fixture;

#[cfg(test)]
#[path = "unit_publish_cascade_target_tests.rs"]
mod unit_publish_cascade_target_tests;


mod window_plan;
mod input_cache;
mod delta_publish;
pub use window_plan::{ModelFileTarget, ModelTarget, RigidMotionReport, RigidMotionUnit, UnitDelta, UnitPublishReport, UnitPublishUnit};
pub use input_cache::{GenerationInputCacheLimits, GenerationInputFootprint, forget_all_cached_db_handles, generation_input_cache_footprint, generation_input_cache_limits, historical_input_stats};
pub use delta_publish::{BakedElement, BakedLineEntry, BakedSnapshot, apply_geometry_delta, parse_refno};
#[allow(unused_imports)]
pub(crate) use window_plan::*;
#[allow(unused_imports)]
pub(crate) use input_cache::*;
#[allow(unused_imports)]
pub(crate) use delta_publish::*;

/// One database's element index at a pinned session: its top-level elements
/// (owner missing, self, or not indexed — normally the WORL) and the owner of
/// every indexed element.  `roots` is also the entry set for the file-side
/// generation-root enumeration (`generation_root::enumerate_generation_roots`).
#[derive(Debug, Clone)]
pub(crate) struct SourceIndex {
    /// 文件自报的库号（描述符 `db_mark`）——扫的是哪个库由文件说了算，不由调用方转述。
    pub(crate) dbnum: u32,
    /// 文件自报的库类型（描述符 `db_type_name`）——给按文件重建 `DbSet` 的并行路径选模板。
    pub(crate) db_type: String,
    pub(crate) roots: Vec<RefNo>,
    /// Shared, never mutated after the scan: one in-memory batch holds as many
    /// `GeneratedSnapshot`s as it has roots, and each used to carry its own copy
    /// of this whole-database table.
    pub(crate) owners: Arc<BTreeMap<(u32, u32), RefNo>>,
    /// refno → (page_no, offset_words)。E3D 是 append-log：元素一改内容索引就指向新记录，
    /// 所以位置就是逐元素的版本戳（`e3d-io` 的 `SessionDiff` 正是按索引位置差分的）。
    /// 面板工件的内容签名用它——跨会话推进时未变的子树位置全同 → 命中，变了的 → 失效。
    pub(crate) locations: Arc<BTreeMap<(u32, u32), (u32, u32)>>,
    /// refno → 存储名词的 db1 哈希。房间收组用它挑 FRMW/SBFR 候选——全文件逐元素读
    /// 行只为按 noun 分组的旧路，换成「候选 + 成员图有界 BFS」后只有候选锥内的元素要读。
    /// `e3d_attlib::db1_hash(noun)` 可从字符串正算（`elements_with_noun` 同一用法）。
    /// HashMap 只为「按键取哈希 / 按哈希筛键」服务，候选再排序，比 BTreeMap 省一半建表。
    pub(crate) noun_hashes: Arc<HashMap<(u32, u32), u32>>,
}

/// Typed failures of [`E3dModelService::generate_snapshot_source`] that a caller
/// must be able to distinguish without parsing message text.  Everything else
/// that path returns is a plain `anyhow` error meaning "geometry could not be
/// generated"; downcast to this type to recognise the source-side cases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotSourceError {
    /// The session's element index has no entry for the requested root: at that
    /// session the refno simply did not exist (yet, or any more).
    RootNotInSession { root: RefNo, dbnum: u32, sesno: u32 },
}

impl std::fmt::Display for SnapshotSourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RootNotInSession { root, dbnum, sesno } => write!(
                f,
                "refno {root} is not in the element index of dbnum {dbnum} at session {sesno}"
            ),
        }
    }
}

impl std::error::Error for SnapshotSourceError {}

/// [`E3dModelService::realtime_compute_source`] 没有产出快照的两种结局。
#[derive(Debug)]
pub enum RealtimeComputeError {
    /// DFS 钩子叫停（取消或超过元素上限）：已访问 `visited` 个元素，部分产出丢弃。
    Stopped { stop: Stop, visited: usize },
    /// 与 [`E3dModelService::generate_snapshot_source`] 同一种失败：根不在会话索引里
    /// （可 downcast 成 [`SnapshotSourceError`]）、读库失败、`Required` 策略下有失败元素。
    Failed(anyhow::Error),
}

impl std::fmt::Display for RealtimeComputeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped { stop, visited } => {
                write!(f, "generation stopped after {visited} element(s): {stop:?}")
            }
            Self::Failed(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for RealtimeComputeError {}

impl From<anyhow::Error> for RealtimeComputeError {
    fn from(error: anyhow::Error) -> Self {
        Self::Failed(error)
    }
}

/// Pure, session-pinned generation result.  It contains no database handle and
/// is safe to route either to the current projection or to the historical
/// in-memory projection.
pub struct GeneratedSnapshot {
    pub elements: Vec<GeneratedElement>,
    pub owners: Arc<BTreeMap<(u32, u32), RefNo>>,
    pub report: Report,
    /// e3d-model DFS 访问到的子树元素（含根、含不出几何的容器）。读透形态下这就是
    /// 「生成一根要顺手写透哪些元素」的名单（`GenerationOutcome::visited`）。
    pub visited: Vec<RefNo>,
    /// 路由成员 / NOZZ 的目录 P 点集，每件一条（`GenerationOutcome::point_sets`）：与几何同一次求值，
    /// 发布时折成 `pe_ptset` 行随根落库（[`crate::fast_model::ptset_rows`]）。
    pub point_sets: Vec<e3d_model::MemberPointSet>,
    /// 3D 记号线框（`REFGLN`/`REFGAR`/`AID*`/`TRNCUR`/`SNOD`/`RNODE`/`CNODE`/纯 `LINE` 目录件/无规格中心线）。
    pub marks: Vec<e3d_model::pipeline::MarkLines>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectDbFile {
    pub(crate) db_type: String,
    pub(crate) project: String,
    pub(crate) path: PathBuf,
}

pub(crate) type ProjectDbFiles = Arc<HashMap<(String, u32), ProjectDbFile>>;
pub(crate) type DependencySessions = Arc<std::sync::Mutex<BTreeMap<(u32, u32), u32>>>;
pub(crate) type PeerSessions = Arc<BTreeMap<u32, u32>>;

pub(crate) fn empty_peer_sessions() -> PeerSessions {
    Arc::new(BTreeMap::new())
}
/// 当前 MDB 的成员库号全集（[`mdb_member_dbnums`]）。`None` = 说不出全集，一律按不知道处理。
pub(crate) type MdbMemberDbnums = Option<Arc<BTreeSet<u32>>>;

pub(crate) fn project_db_key(project: &str, dbnum: u32) -> (String, u32) {
    (project.trim().to_ascii_lowercase(), dbnum)
}

/// Pick a dependency in the target design database's project when that project
/// has a same-type copy of the selected MDB database. Foreign DESI files carry
/// project-relative catalogue references: ACP 7015, for example, needs ACP
/// CATA 7000 even though `/ALL` also declares AMS CATA 7000.
pub(crate) fn select_dependency_file(
    locator: &InMemoryCataLocator,
    project_files: &ProjectDbFiles,
    preferred_project: Option<&str>,
    dbnum: u32,
) -> Option<ProjectDbFile> {
    let selected_type = locator.db_type_of(dbnum)?;
    if let Some(candidate) = preferred_project
        .and_then(|project| project_files.get(&project_db_key(project, dbnum)))
        .filter(|candidate| candidate.db_type.eq_ignore_ascii_case(&selected_type))
    {
        return Some(candidate.clone());
    }
    let (project, path) = locator.file_of(dbnum)?;
    Some(ProjectDbFile {
        db_type: selected_type,
        project,
        path,
    })
}

/// A source-session-pinned batch of generated roots.  Generation fills this
/// structure without touching the persisted model projection; a later
/// consumer may publish its snapshots in bounded transactions.
pub struct GeneratedMemoryBatch {
    pub(crate) dbnum: u32,
    pub(crate) source_sesno: u32,
    pub(crate) set: Arc<DbSet>,
    pub(crate) index: Arc<SourceIndex>,
    pub(crate) dependency_sessions: DependencySessions,
    pub(crate) snapshots: Vec<(RefNo, BakedSnapshot)>,
    /// Roots whose generation raised a hard error, kept as dead letters instead
    /// of aborting the batch (ADR-041 §6).  The consumer counts them as failed.
    pub(crate) failures: Vec<(RefNo, String)>,
}

/// 一片切片按初始化口径折成的投影（ADR-077 D5）：逐根的 [`ProjectionCommit`]（带回执）与死信。
/// 没有进过 `ModelMemoryStore`，也不会进——它只是渲 SQL 的输入。
pub(crate) struct InitialSliceProjection {
    pub dbnum: u32,
    pub source_sesno: u32,
    /// 成功折出来的根：`(根, 提交, 这一根的账)`。零几何的根也在这里（回执 `geometry_count = 0`）。
    pub commits: Vec<(RefNo, ProjectionCommit, E3dPersistReport)>,
    /// 死信：生产端硬错（整根没算出来）。
    pub failures: Vec<(RefNo, String)>,
    /// 有失败元素、却按冷根口径发布了幸存件的根（GitHub #74，`incomplete_root_policy(false, false)` = `Publish`）：
    /// 它们的提交也在 `commits` 里；这里记的是「哪几件没算出来」那句话，供回执点名。初始化前库里没有旧行、
    /// 也没有回执，丢掉整根只会「保住」一个空快照（与 SLYK `21491/17101` 同一形状），所以不再当死信。
    pub partial: Vec<(RefNo, String)>,
    /// 每个成功根 e3d-model DFS 访问到的子树元素名单（观测用，初始化不写透）。
    pub visited_by_root: HashMap<RefNo, Vec<RefNo>>,
}

/// An initialization producer outcome. Success is a frozen projection, not a
/// database completion and not a mutation of the process Current projection.
pub struct FrozenGeneration {
    pub root: RefNo,
    pub outcome: Result<ProjectionCommit, String>,
}

/// The run's catalogue mesh caches, one per resident worker, checked out for
/// the length of a wave and returned afterwards.  Only the checkout touches the
/// mutex; evaluation never runs inside it (ADR-052 background 2).
pub(crate) type CachePool = Arc<std::sync::Mutex<Vec<CatalogueMeshCache>>>;

pub(crate) fn checkout_cache(pool: &CachePool) -> CatalogueMeshCache {
    pool.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pop()
        .unwrap_or_default()
}

pub(crate) fn return_cache(pool: &CachePool, cache: CatalogueMeshCache) {
    pool.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(cache);
}

/// 环境变量名：生成可以跑在组装前面多远（[`run_ahead`]）。
pub const RUN_AHEAD_ELEMENTS_ENV: &str = "AIOS_MODEL_RUN_AHEAD_ELEMENTS";

/// 下游是谁，决定生成可以跑在组装前面多远（[`run_ahead`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunAheadFor {
    /// 下游是进程内投影（页面上的按需生成、数据批次的模型重生成）：收一片只要几十毫秒，生成不被它拖着。
    /// 领先按元素预算——缺省一片的量（`model_memory_slice_elements`），`AIOS_MODEL_RUN_AHEAD_ELEMENTS` 可调。
    Projection,
    /// 下游直接渲染、写库（整库初始化）：收一片要几秒，生成本来就停下来等它。领先照旧按根数。
    ///
    /// 这一档不跟着元素预算走是量出来的（2026-12-01，AMS 7997 / 1112 / 8000 三个库先后初始化，私有内存每秒采一次）：
    /// 按根数 16 根时峰值 2.4 GB；按元素预算 8,000 时 2.9 GB，32,000 时 3.7 GB——下游收不动的时候，领先得越远，
    /// 同时在算的根和攒着没取走的根就越多，而初始化并没有因此变快（它卡在写库上）。
    DirectWrite,
}

/// How far generation may run ahead of the assembler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunAhead {
    /// The original window: a worker may start a root at most this many roots
    /// past the last one the assembler took.  Kept as the rollback
    /// (`AIOS_MODEL_RUN_AHEAD_ELEMENTS=0`).
    Roots(usize),
    /// Finished roots the assembler has not taken yet may hold at most
    /// `budget` generated elements between them — and once that is spent, a
    /// worker may still start a root within `roots` of the last one the
    /// assembler took.  The second half is the original window kept as a
    /// floor: a database of fat roots (thousands of elements each) spends an
    /// element budget on one or two of them, and must not end up with less
    /// run-ahead than it had before.
    Elements { budget: usize, roots: usize },
}

/// 取值规则。[`RunAheadFor::DirectWrite`] 一律按根数（`roots_window` 根），不看环境变量。
/// [`RunAheadFor::Projection`]：没设、空白、认不出的值 → 一片的元素预算（`slice_elements`）；`0` → 回到按根数的
/// 老窗口（回退开关）；别的数就是元素预算本身。
///
/// 缺省取一片而不是更多：等着被取走的是烘焙之后的根（[`BakedSnapshot`]，网格已经在盘上），一片的量是十几 MB，
/// 而 7997 最大的 SITE 上 8,000 与 32,000 出片一样快（7.4 到 7.5 秒对 6.9 到 7.5 秒）——队头慢的那几根
/// 拖不了一片那么久。
pub(crate) fn run_ahead_from(
    consumer: RunAheadFor,
    raw: Option<&str>,
    slice_elements: usize,
    roots_window: usize,
) -> RunAhead {
    let roots = roots_window.max(1);
    if consumer == RunAheadFor::DirectWrite {
        return RunAhead::Roots(roots);
    }
    match raw
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .and_then(|raw| raw.parse::<usize>().ok())
    {
        Some(0) => RunAhead::Roots(roots),
        Some(budget) => RunAhead::Elements { budget, roots },
        None => RunAhead::Elements {
            budget: slice_elements.max(1),
            roots,
        },
    }
}

/// 这一次生产的领先预算。环境变量进程启动后读一次；切片预算与 cohort 宽度每次现读（配置可以热改）。
pub(crate) fn run_ahead(consumer: RunAheadFor, slice_elements: usize, roots_window: usize) -> RunAhead {
    static RAW: OnceLock<Option<String>> = OnceLock::new();
    let raw = RAW.get_or_init(|| std::env::var(RUN_AHEAD_ELEMENTS_ENV).ok());
    run_ahead_from(consumer, raw.as_deref(), slice_elements, roots_window)
}

/// The roots of one production run, and the run-ahead budget that keeps their
/// generated geometry bounded.
///
/// Workers claim by index and write back **into their own slot**; the assembler
/// takes them off the front in source order.  Order is not decoration: it is
/// what makes slice boundaries and the `Required` verdict reproducible, and it
/// is why `geometry_workers = 1` replays the old sequential run exactly.
///
/// The budget is what replaces a per-cohort barrier.  Waiting for a whole
/// cohort to finish before starting the next one costs the slowest root of
/// every cohort, and geometry load is long-tailed.  A fixed window of roots
/// has the same disease in a milder form: with 16 roots of run-ahead, one slow
/// root at the head of the line idles every other worker as soon as the 15
/// behind it are done (7997's largest SITE held 5.6 of 16 permits on average).
/// So the bound is on what the run-ahead actually costs — the elements parked
/// in finished roots the assembler has not taken yet ([`RunAhead::Elements`]) —
/// and a slow head only stalls the others once that much has piled up behind
/// it, with the old window of roots kept as the floor.
pub(crate) struct RootQueue {
    pub(crate) roots: Vec<RefNo>,
    /// Next index a worker may claim.
    pub(crate) next: std::sync::atomic::AtomicUsize,
    /// How many roots the assembler has taken off the front.
    pub(crate) committed: std::sync::atomic::AtomicUsize,
    pub(crate) run_ahead: RunAhead,
    /// Elements held by finished roots the assembler has not taken yet.  Only
    /// written under the `slots` lock, so a slot and its weight move together.
    pub(crate) parked: std::sync::atomic::AtomicUsize,
    /// The assembler is gone ([`AbandonOnDrop`]): nobody will take another root.
    pub(crate) abandoned: std::sync::atomic::AtomicBool,
    pub(crate) slots: std::sync::Mutex<Vec<Option<anyhow::Result<BakedSnapshot>>>>,
    /// Wakes the assembler whenever a root lands in its slot, not only when a
    /// worker runs out of roots to claim: the sooner the head is taken, the
    /// sooner its slice goes downstream and its weight leaves the budget.
    pub(crate) landed: tokio::sync::Notify,
}

impl RootQueue {
    pub(crate) fn new(roots: Vec<RefNo>, run_ahead: RunAhead) -> Self {
        let slots = std::sync::Mutex::new((0..roots.len()).map(|_| None).collect());
        Self {
            roots,
            next: std::sync::atomic::AtomicUsize::new(0),
            committed: std::sync::atomic::AtomicUsize::new(0),
            run_ahead,
            parked: std::sync::atomic::AtomicUsize::new(0),
            abandoned: std::sync::atomic::AtomicBool::new(false),
            slots,
            landed: tokio::sync::Notify::new(),
        }
    }

    /// What a finished root weighs against the run-ahead budget: its generated
    /// elements, and never less than one — a run of empty or failed roots must
    /// still fill the budget when nobody is taking them.
    pub(crate) fn weight(outcome: &anyhow::Result<BakedSnapshot>) -> usize {
        outcome
            .as_ref()
            .map_or(1, |snapshot| snapshot.elements.len().max(1))
    }

    /// One past the last index a worker may start right now.
    pub(crate) fn ceiling(&self) -> usize {
        use std::sync::atomic::Ordering::Acquire;
        if self.abandoned.load(Acquire) {
            return 0;
        }
        match self.run_ahead {
            RunAhead::Elements { budget, .. } if self.parked.load(Acquire) < budget => {
                self.roots.len()
            }
            RunAhead::Roots(window) | RunAhead::Elements { roots: window, .. } => {
                self.roots.len().min(self.committed.load(Acquire) + window)
            }
        }
    }

    /// How many roots a worker could still start right now.  The assembler uses
    /// it to decide how many workers to keep resident.
    pub(crate) fn claimable(&self) -> usize {
        let next = self.next.load(std::sync::atomic::Ordering::Acquire);
        self.ceiling().saturating_sub(next)
    }

    /// Claim the next root, or `None` when the run is done or the budget is
    /// spent.  Returning `None` is how a worker hands its permit back rather
    /// than waiting on the assembler: a permit holder that waits is exactly the
    /// capacity inversion ADR-052 opens with.
    pub(crate) fn claim(&self) -> Option<(usize, RefNo)> {
        let mut next = self.next.load(std::sync::atomic::Ordering::Acquire);
        loop {
            if next >= self.ceiling() {
                return None;
            }
            match self.next.compare_exchange_weak(
                next,
                next + 1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            ) {
                Ok(_) => return Some((next, self.roots[next])),
                Err(observed) => next = observed,
            }
        }
    }

    pub(crate) fn store(&self, slot: usize, outcome: anyhow::Result<BakedSnapshot>) {
        let weight = Self::weight(&outcome);
        {
            let mut slots = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slots[slot] = Some(outcome);
            self.parked
                .fetch_add(weight, std::sync::atomic::Ordering::Release);
        }
        self.landed.notify_one();
    }

    /// Take the next root in source order, if its worker has finished.  Taking
    /// it is also what gives its weight back to the budget and slides the
    /// window of roots forward.
    pub(crate) fn take_ready(&self) -> Option<(RefNo, anyhow::Result<BakedSnapshot>)> {
        let committed = self.committed.load(std::sync::atomic::Ordering::Acquire);
        let outcome = {
            let mut slots = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let outcome = slots.get_mut(committed)?.take()?;
            self.parked
                .fetch_sub(Self::weight(&outcome), std::sync::atomic::Ordering::Release);
            outcome
        };
        self.committed
            .store(committed + 1, std::sync::atomic::Ordering::Release);
        Some((self.roots[committed], outcome))
    }
}

/// Tells the workers of a run that its assembler is gone — it returned early
/// (a `Required` failure, a closed consumer) or was dropped mid-await — so they
/// stop at their next claim instead of generating into slots nobody will take.
pub(crate) struct AbandonOnDrop(pub(crate) Arc<RootQueue>);

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        self.0
            .abandoned
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

/// One resident worker: one permit, one catalogue cache, and a loop that keeps
/// claiming until the run is done or the run-ahead budget is spent.
///
/// Dropping the returned future does not cancel the closure — a synchronous CPU
/// segment cannot be interrupted.  An abandoned worker stops at its next claim:
/// the assembler's [`AbandonOnDrop`] closes the queue on its way out.
pub(crate) fn spawn_generation_worker(
    set: Arc<DbSet>,
    index: Arc<SourceIndex>,
    queue: Arc<RootQueue>,
    caches: CachePool,
    mesh_dir: PathBuf,
    rooms: Option<Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
) -> impl std::future::Future<Output = anyhow::Result<()>> {
    crate::fast_model::concurrency::run_gated_cpu(move || {
        let mut cache = checkout_cache(&caches);
        let mut lod1_cache =
            crate::fast_model::mesh_lod1::lod1_enabled().then(CatalogueMeshCache::default);
        while let Some((slot, root)) = queue.claim() {
            // 崩溃留痕点得出这条线正在算哪一根（GitHub #78）。
            let _working_on =
                crate::process_diagnostics::CurrentRoot::enter(root.word0, root.word1);
            // Bake here, not on the consumer: triangulation, the SHA-256 and
            // the mesh file write are the rest of this root's CPU cost, and
            // doing them here is what lets the `Manifold` die on this thread
            // instead of riding into the serial publication step.
            // 房间归属也在这里算（B/T2）：网格还在手上，判定点不必等 flush 再从盘上回读。
            let started = std::time::Instant::now();
            let evaluated = generate_snapshot_from_set(&set, &index, root, &mut cache);
            let evaluate_micros = started.elapsed().as_micros();
            let mut outcome =
                evaluated.and_then(|snapshot| bake_snapshot(snapshot, &mesh_dir, rooms.as_deref()));
            let bake_micros = started
                .elapsed()
                .as_micros()
                .saturating_sub(evaluate_micros);
            // 粗网格（`AIOS_MESH_LOD1`）单独记时：它是 L0 之外的显示增强，不许混进 `bake=` 那一栏——
            // 那一栏是用来定位长尾的。稳态下这里只按盘分拣，几乎不花时间。
            let lod1_started = std::time::Instant::now();
            if let (Some(lod1_cache), Ok(baked)) = (lod1_cache.as_mut(), outcome.as_mut()) {
                baked.lod1 = crate::fast_model::mesh_lod1::bake_lod1_root(
                    &set,
                    root,
                    baked.elements.iter().map(Into::into),
                    &mesh_dir,
                    lod1_cache,
                );
            }
            let lod1_micros = lod1_started.elapsed().as_micros();
            crate::bench_probe::add("gen.root.evaluate", evaluate_micros);
            crate::bench_probe::add("gen.root.bake", bake_micros);
            // 一根一行的生成账：整库那一档的墙钟压在哪几根上、是取数+几何还是烘焙，
            // 只有按根记才看得出来——按批记会把长尾摊平（7999 上 25 根里几根就占了 80%）。
            log::info!(
                "model root generated: root={root} slot={slot} elements={} evaluate={:.1}ms bake={:.1}ms lod1={:.1}ms",
                outcome
                    .as_ref()
                    .map_or(0, |snapshot| snapshot.elements.len()),
                evaluate_micros as f64 / 1000.0,
                bake_micros as f64 / 1000.0,
                lod1_micros as f64 / 1000.0,
            );
            queue.store(slot, outcome);
        }
        return_cache(&caches, cache);
        Ok(())
    })
}

/// One slice under construction on the producer side.  It exists so that the
/// element budget is counted where the elements are produced, not recovered by
/// walking a finished batch.
#[derive(Default)]
pub(crate) struct MemorySlice {
    pub(crate) snapshots: Vec<(RefNo, BakedSnapshot)>,
    pub(crate) failures: Vec<(RefNo, String)>,
    pub(crate) elements: usize,
}

impl MemorySlice {
    pub(crate) fn push(&mut self, root: RefNo, snapshot: BakedSnapshot) {
        self.elements += snapshot.elements.len();
        self.snapshots.push((root, snapshot));
    }

    pub(crate) fn is_full(&self, root_budget: usize, element_budget: usize) -> bool {
        self.snapshots.len() >= root_budget || self.elements >= element_budget
    }

    /// Hand the sealed slice over and start an empty one.  A slice carrying
    /// nothing but dead letters still goes: the consumer is where they are
    /// counted.  Returns false once the consumer is gone — the producer stops
    /// quietly then, so that the consumer's error is the one that surfaces.
    pub(crate) async fn deliver(
        &mut self,
        dbnum: u32,
        source_sesno: u32,
        input: &GenerationInput,
        sink: &tokio::sync::mpsc::Sender<GeneratedMemoryBatch>,
    ) -> bool {
        if self.snapshots.is_empty() && self.failures.is_empty() {
            return true;
        }
        self.elements = 0;
        let batch = GeneratedMemoryBatch {
            dbnum,
            source_sesno,
            set: input.set.clone(),
            index: input.index.clone(),
            dependency_sessions: input.dependency_sessions.clone(),
            snapshots: std::mem::take(&mut self.snapshots),
            failures: std::mem::take(&mut self.failures),
        };
        sink.send(batch).await.is_ok()
    }
}


pub struct E3dModelService {
    pub(crate) schema: Arc<DirectSchema>,
    pub(crate) pins: Vec<DbPin>,
    pub(crate) locator: InMemoryCataLocator,
    pub(crate) project_files: ProjectDbFiles,
    /// 当前 MDB 的成员库号全集，`build_set` 交给 [`E3dDbResolver`] 判断引用是不是指到了 MDB 之外。
    /// 与 `locator` 分开记：`locator` 只有绑到文件的库，初始化时还会换成冻结的依赖清单，
    /// 拿它当成员清单会把「是成员但没读到」误判成「不在 MDB 里」。
    pub(crate) mdb_dbnums: MdbMemberDbnums,
    pub(crate) dependency_sessions: DependencySessions,
    pub(crate) peer_sessions: DependencySessions,
    pub(crate) mesh_dir: PathBuf,
    /// Digest of the durable file-generation token for a file update round.
    /// It prevents a replaced file at the same path/dbnum/session from reusing
    /// another generation's cached DbSet and index.
    pub(crate) generation_identity: Option<String>,
    /// Initialization reuses the verified, durable source token, not mutable
    /// file length/mtime that may advance while the pinned session is generated.
    pub(crate) frozen_file_digests: BTreeMap<(u32, u32), String>,
    /// The MDB's Dictionary UDA definitions, so `build_set` can answer project
    /// attributes (`:HXYsize`) by name. `None` = no dictionary was readable;
    /// that is a degraded read, not a reason to refuse to generate geometry.
    pub(crate) uda: Option<Arc<e3d_io::uda_catalog::UdaCatalog>>,
}

#[cfg(test)]
#[path = "initialization_target_tests.rs"]
mod initialization_target_tests;

#[derive(Clone)]
pub(crate) struct E3dDbResolver {
    pub(crate) locator: InMemoryCataLocator,
    pub(crate) project_files: ProjectDbFiles,
    pub(crate) mdb_dbnums: MdbMemberDbnums,
    pub(crate) target_dbnum: u32,
    pub(crate) preferred_project: Option<String>,
    pub(crate) template_dir: PathBuf,
    pub(crate) sessions: DependencySessions,
}

impl DbFileResolver for E3dDbResolver {
    fn resolve(&self, dbno: u32) -> Option<DbFilePin> {
        let selected = select_dependency_file(
            &self.locator,
            &self.project_files,
            self.preferred_project.as_deref(),
            dbno,
        )?;
        let template = template_file_for(&self.template_dir, &selected.db_type).ok()?;
        let sesno = {
            let mut sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let key = (self.target_dbnum, dbno);
            if let Some(&sesno) = sessions.get(&key) {
                sesno
            } else {
                let mut view = DbView::open(&selected.path).ok()?;
                let sesno = view.walk_sessions().ok()?.first()?.sesno;
                sessions.insert(key, sesno);
                sesno
            }
        };
        Some(DbFilePin {
            file: selected.path,
            template,
            db_type: Some(selected.db_type),
            sesno: Some(sesno),
        })
    }

    /// 判据：**当前 MDB 的成员清单读全了，而这个库号不在里面**（[`mdb_member_dbnums`]）。E3D 用这个 MDB
    /// 打开时同样读不到它，指过去的引用在 E3D 里是 `Unknown Ref`；e3d-model 据此把那一件记成目录链断、
    /// 不记失败（e3d-model #45）。
    ///
    /// 判断不了的一律答 `false`，引用照旧报「库没注册」：
    ///
    /// - 成员清单说不全（`mdb_dbnums` 是 `None`：声明里有没解出来的条目，或者这只 service 不是从 MDB 建的）；
    /// - 库是成员，只是这边没读到——声明了没绑到文件、库类型认不出、文件打不开、初始化冻结的依赖清单里
    ///   没有它。都是部署 / 配置问题，不能悄悄少画；
    /// - 定位器认得的库号——给得出文件就谈不上读不到。
    fn outside_mdb(&self, dbno: u32) -> bool {
        self.mdb_dbnums
            .as_ref()
            .is_some_and(|members| !members.contains(&dbno))
            && !self.locator.contains_dbnum(dbno)
    }
}

impl E3dModelService {
    /// Check the same immutable target and mesh completeness as generation.
    /// Receipt existence alone is not freshness: SAVEWORK, replacement/rollback,
    /// catalogue dependencies and schema changes can all invalidate it.
    pub(crate) fn current_cached_roots(
        &self,
        roots: &[RefNo],
    ) -> anyhow::Result<std::collections::HashSet<RefNo>> {
        let store = ModelMemoryStore::global();
        let mut current = std::collections::HashSet::new();
        for &root in roots {
            let Some(receipt) = store.receipt(ProjectionScope::Current, root) else {
                continue;
            };
            // Keep each root's real dependency set separate; combining unrelated
            // roots would invalidate otherwise-current targets on every request.
            let sessions = Arc::new(std::sync::Mutex::new(BTreeMap::new()));
            self.hydrate_published_dependencies(&receipt, &sessions)?;
            let source_sesno = self.source_session(self.pin(root.dbno())?)?;
            let publication = RootPublication {
                root,
                model_target: Some(self.model_target(root.dbno(), source_sesno, &sessions)?),
                published: Some(receipt),
                projection_complete: false,
            };
            if cached_root_target_matches(&publication, source_sesno)
                && store.root_projection_complete(ProjectionScope::Current, root, &self.mesh_dir)
            {
                current.insert(root);
            }
        }
        Ok(current)
    }

    /// The current projection (ADR-054): source files come from the MDB
    /// declaration, and every pin is left unpinned so that generation resolves
    /// the target database's **latest file session** at the moment it runs
    /// (`source_session`). `dbnum_watermark.applied_sesno` is the ingestion
    /// watermark, not a generation timepoint, and an empty watermark table must
    /// not stop a never-parsed project from generating.
    pub async fn from_current() -> anyhow::Result<Self> {
        let option = aios_core::get_db_option();
        let (pins, locator, project_files, mdb_dbnums, uda, schema) =
            tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                let (pins, locator, project_files, mdb_dbnums) = current_mdb_source_inventory()?;
                let uda = current_uda_catalog();
                let schema = DirectSchema::shared()?;
                Ok((pins, locator, project_files, mdb_dbnums, uda, schema))
            })
            .await
            .context("E3dModelService::from_current blocking task failed")??;
        Ok(Self {
            uda,
            schema,
            // CATA identity stays with the project-aware locator (see `build_set`
            // and `model_target`); the pins carry the design-side files only, as
            // the watermark pins did before.
            pins: pins
                .into_iter()
                .filter(|pin| !pin.db_type.eq_ignore_ascii_case("CATA"))
                .collect(),
            locator,
            project_files,
            mdb_dbnums,
            dependency_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            peer_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            mesh_dir: crate::options::meshes_dir_for(option),
            generation_identity: None,
            frozen_file_digests: BTreeMap::new(),
        })
    }

    /// Build the normal MDB-aware service while pinning one DESI input to the
    /// exact file generation and session captured by the data file round.
    pub async fn from_frozen_source(
        source: &crate::data_interface::frozen_source::FrozenSource,
    ) -> anyhow::Result<Self> {
        Self::from_frozen_sources(std::slice::from_ref(source), false).await
    }

    pub(crate) fn apply_frozen_source_pin(
        service: &mut Self,
        source: &crate::data_interface::frozen_source::FrozenSource,
    ) -> anyhow::Result<()> {
        let pin = service
            .pins
            .iter_mut()
            .find(|pin| pin.dbnum == source.dbnum())
            .with_context(|| format!("current MDB has no DESI dbnum {}", source.dbnum()))?;
        anyhow::ensure!(
            pin.db_type.eq_ignore_ascii_case(source.db_type()),
            "frozen source type {} differs from MDB pin {}",
            source.db_type(),
            pin.db_type
        );
        pin.file = source.path().to_path_buf();
        pin.sesno = Some(source.target_sesno());
        Ok(())
    }

    pub(crate) fn apply_initialization_dependencies(
        mut service: Self,
        source: &crate::data_interface::frozen_source::FrozenSource,
        source_token: &str,
        dependencies: &[String],
        verified_map: &HashMap<
            String,
            (crate::data_interface::frozen_source::FrozenSource, String),
        >,
    ) -> anyhow::Result<Self> {
        let mut files = HashMap::new();
        let mut tokens = vec![source_token.to_string()];
        let target_dbnum = source.dbnum() as u32;
        for token in dependencies.iter().chain(tokens.clone().iter()) {
            let (frozen, token_digest) = verified_map
                .get(token)
                .with_context(|| "verified initialization dependency missing")?;
            service.frozen_file_digests.insert(
                (frozen.dbnum() as u32, frozen.target_sesno()),
                token_digest.clone(),
            );
            let project = service
                .locator
                .file_of(frozen.dbnum() as u32)
                .map(|(project, _)| project)
                .context("frozen dependency is no longer in MDB")?;
            files.insert(
                frozen.dbnum() as u32,
                (
                    frozen.db_type().to_string(),
                    project,
                    frozen.path().to_path_buf(),
                ),
            );
            service
                .dependency_sessions
                .lock()
                .unwrap()
                .insert((target_dbnum, frozen.dbnum() as u32), frozen.target_sesno());
            if let Some(pin) = service.pins.iter_mut().find(|p| p.dbnum == frozen.dbnum()) {
                pin.file = frozen.path().to_path_buf();
                pin.sesno = Some(frozen.target_sesno());
            }
        }
        service.locator = InMemoryCataLocator::from_parts(HashMap::new(), files);
        // The initialization token list is already the exact dependency
        // inventory. Do not replace one of those frozen files with a live
        // same-project alternative.
        service.project_files = Arc::new(HashMap::new());
        tokens.extend_from_slice(dependencies);
        tokens.sort_unstable();
        service.generation_identity =
            Some(hex::encode(Sha256::digest(tokens.join("\n").as_bytes())));
        Ok(service)
    }

    /// Initialization pins the entire resolver inventory before the manifest
    /// becomes active. A dependency can never fall back to a later session.
    pub async fn from_initialization_sources(
        source: &crate::data_interface::frozen_source::FrozenSource,
        dependencies: &[String],
    ) -> anyhow::Result<Self> {
        use crate::data_interface::frozen_source::FrozenSource;
        let source_token = source.commit_token_json()?;
        let mut unique_tokens = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for token in dependencies.iter().chain(std::iter::once(&source_token)) {
            if seen.insert(token.clone()) {
                unique_tokens.push(token.clone());
            }
        }
        let verify_tasks = unique_tokens.into_iter().map(|token| {
            crate::data_interface::increment_manager::remote_io(move || {
                let frozen = FrozenSource::from_commit_token_json(&token)?.reopen_verified()?;
                // 摘要故意记 sha256(commit_token_json) 而不是现场身份（2026-10-24 起是冻结锚 `model_file_identity`，
                // 此前是 `model_file_identity_digest` 路径 + 长度 + 修改时间 + 会话）：token 里全是冻结那一刻的值，同一份 token 之后重开、文件被 SAVEWORK
                // 追加过也算得出同一个数（`initialization_target_tests::initialization_target_survives_append_…`），
                // `room_resident` 的 room-input-cache 就靠它让没变的文件只付重开校验的钱。它与
                // `room_read_through::target_current` 现场重算的公式对不上没关系：初始化的回执不进投影
                // （ADR-077 D5），`target_current` 只会看到按需 / 批次那条路写的、按现场公式记的回执。
                let digest = hex::encode(Sha256::digest(frozen.commit_token_json()?.as_bytes()));
                Ok::<_, anyhow::Error>((token, frozen, digest))
            })
        });
        let (verified_list, mut service) = futures::future::try_join(
            futures::future::try_join_all(verify_tasks),
            Self::from_current(),
        )
        .await?;
        let verified_map: HashMap<String, (FrozenSource, String)> = verified_list
            .into_iter()
            .map(|(token, frozen, digest)| (token, (frozen, digest)))
            .collect();
        let verified_source = verified_map
            .get(&source_token)
            .map(|(frozen, _)| frozen.clone())
            .context("verified initialization source missing")?;
        Self::apply_frozen_source_pin(&mut service, &verified_source)?;
        Self::apply_initialization_dependencies(
            service,
            &verified_source,
            &source_token,
            dependencies,
            &verified_map,
        )
    }

    pub fn initialization_target_hash(&self, dbnum: u32, session: u32) -> anyhow::Result<String> {
        let target = self.model_target(dbnum, session, &self.dependency_sessions)?;
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&Some(
            target,
        ))?)))
    }

    /// Build one service whose selected DESI inputs are all pinned to their
    /// durable file generations. Room topology passes `published_only=true`
    /// so an MDB file without a successful published version cannot leak in at
    /// its live latest session.
    pub(crate) async fn from_frozen_sources(
        sources: &[crate::data_interface::frozen_source::FrozenSource],
        published_only: bool,
    ) -> anyhow::Result<Self> {
        let reopen_tasks = sources.iter().cloned().map(|source| {
            crate::data_interface::increment_manager::remote_io(move || {
                let verified = source.reopen_verified()?;
                let token = verified.commit_token_json()?;
                Ok::<_, anyhow::Error>((verified, token))
            })
        });
        let (verified_pairs, mut service) = futures::future::try_join(
            futures::future::try_join_all(reopen_tasks),
            Self::from_current(),
        )
        .await?;
        if published_only {
            let published = verified_pairs
                .iter()
                .map(|(source, _)| source.dbnum())
                .collect::<std::collections::HashSet<_>>();
            service.pins.retain(|pin| {
                !pin.db_type.eq_ignore_ascii_case("DESI") || published.contains(&pin.dbnum)
            });
        }
        let mut tokens = Vec::with_capacity(verified_pairs.len());
        for (source, token) in &verified_pairs {
            Self::apply_frozen_source_pin(&mut service, source)?;
            tokens.push(token.clone());
        }
        tokens.sort_unstable();
        service.generation_identity =
            Some(hex::encode(Sha256::digest(tokens.join("\n").as_bytes())));
        Ok(service)
    }

    /// The DESI database that owns a batch of generation roots.
    ///
    /// Resolved from the MDB's DESI files by index lookup (ADR-054 constraint 3),
    /// not from `pe`: a never-parsed project has no `pe` rows at all.
    pub async fn dbnum_for_roots(roots: &[String]) -> anyhow::Result<u32> {
        let root = roots.first().context("generation roots are empty")?;
        let refno = parse_refno(root)?;
        tokio::task::spawn_blocking(move || model_source::dbnum_of_root(refno))
            .await
            .map_err(|error| anyhow::anyhow!("resolve root dbnum task failed: {error}"))?
            .with_context(|| format!("root {root} has no source database in the current MDB"))
    }

    pub async fn generate_roots(
        &self,
        dbnum: u32,
        roots: &[String],
        failure_policy: GeometryFailurePolicy,
    ) -> anyhow::Result<E3dPersistReport> {
        let _generation_guard = db_generation_lock(dbnum).lock_owned().await;
        let pin = self.pin(dbnum)?;
        let source_sesno = self.source_session(pin)?;
        ensure_not_older_than_persisted(dbnum, source_sesno).await?;
        let input = generation_input(self, dbnum, source_sesno)?;
        let roots = roots
            .iter()
            .map(|value| parse_refno(value))
            .collect::<anyhow::Result<Vec<_>>>()?;
        self.generate_refs(
            dbnum,
            source_sesno,
            &input.set,
            &input.index,
            &roots,
            failure_policy,
            &input.dependency_sessions,
            None,
        )
        .await
    }

    /// Producer half of the Core.dll-style split: read the source, evaluate the
    /// geometry, and hand the consumer one **bounded** slice at a time.  It
    /// performs no model writes.
    ///
    /// A slice is sealed as soon as it reaches either budget:
    /// `model_regen_execution_group` roots (the publication cohort width, which
    /// is what decided transaction boundaries before) or
    /// `model_memory_slice_elements` generated elements.  Root count alone is
    /// not a memory budget — a BRAN and an EQUI differ by two orders of
    /// magnitude, and what sits in the slice is `GeneratedElement`, the fattest
    /// representation on the chain.  A root is never split across slices: it is
    /// the atomic publication unit.
    ///
    /// Generation runs continuously: `min(quota, claimable)` resident workers
    /// keep claiming roots off a shared queue, and may run ahead of the last
    /// root folded into a slice until the finished roots waiting to be taken
    /// hold [`run_ahead`] elements between them (one slice's worth unless
    /// `AIOS_MODEL_RUN_AHEAD_ELEMENTS` says otherwise; a `consumer` that writes
    /// straight to the database keeps the fixed window of roots, see
    /// [`RunAheadFor`]).  That run-ahead is what
    /// decouples generation from publication — the workers do not stop at every
    /// cohort boundary waiting for the slowest root in it, nor behind one slow
    /// root at the head of the line — and it is also the memory bound: the peak
    /// is one run-ahead budget of baked roots, plus the roots being built, plus
    /// the partial slice.  Under parallel workers neither budget caps the
    /// in-flight set: N workers means N roots being built no matter what the
    /// budgets say, and each of them still lands after the budget is spent.
    /// `AIOS_MODEL_RUN_AHEAD_ELEMENTS=0` restores the fixed window of
    /// `model_regen_execution_group` roots.
    ///
    /// The assembler wakes on every finished root, not only when a worker runs
    /// out of roots to claim: a slice is sealed and handed downstream as soon
    /// as its last root lands, while the workers keep going.
    ///
    /// The producer takes no `db_generation_lock`: reading the source file and
    /// evaluating geometry touches neither the projection store nor the root
    /// receipts that lock protects.  What each slice carries out of here is the
    /// pinned `source_sesno`; the consumer re-checks it under the lock before it
    /// commits anything.
    pub(crate) async fn produce_slices(
        &self,
        dbnum: u32,
        roots: &[String],
        failure_policy: GeometryFailurePolicy,
        sink: &tokio::sync::mpsc::Sender<GeneratedMemoryBatch>,
        rooms: Option<Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
        consumer: RunAheadFor,
    ) -> anyhow::Result<()> {
        let pin = self.pin(dbnum)?;
        let source_sesno = self.source_session(pin)?;
        let input = generation_input(self, dbnum, source_sesno)?;
        let roots = roots
            .iter()
            .map(|value| parse_refno(value))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let root_budget = crate::options::model_regen_execution_group().max(1);
        let element_budget = crate::options::model_memory_slice_elements();
        // A production run is one catalogue reuse window: identical evaluated
        // primitives across different delivery roots must share their local
        // mesh.  One cache per worker rather than one shared behind a mutex —
        // evaluating inside that mutex is the convoy ADR-052 opens with — and
        // the pool outlives the waves so the window is the whole run.
        let caches = CachePool::default();
        let queue = Arc::new(RootQueue::new(
            roots,
            run_ahead(consumer, element_budget, root_budget),
        ));
        let _abandon = AbandonOnDrop(queue.clone());
        let mut workers = futures::stream::FuturesUnordered::new();
        let mut slice = MemorySlice::default();
        loop {
            // Top the pool back up: a worker that found the budget spent
            // returned its permit rather than sit on it, so it has to be
            // re-launched once the assembler took roots off the front.
            let wanted = crate::fast_model::concurrency::resident_workers(queue.claimable());
            while workers.len() < wanted {
                workers.push(spawn_generation_worker(
                    input.set.clone(),
                    input.index.clone(),
                    queue.clone(),
                    caches.clone(),
                    self.mesh_dir.clone(),
                    rooms.clone(),
                ));
            }
            // Nothing left to claim and nobody running: every root has landed
            // and the drain below took them all on the previous turn.  (A
            // worker that has finished but was not reaped yet still counts as
            // running here, so its last root cannot be left behind.)
            if workers.is_empty() {
                break;
            }
            let waiting = crate::bench_probe::span("gen.wait_worker");
            tokio::select! {
                biased;
                finished = futures::StreamExt::next(&mut workers) => {
                    if let Some(finished) = finished {
                        finished?;
                    }
                }
                () = queue.landed.notified() => {}
            }
            drop(waiting);
            while let Some((root, outcome)) = queue.take_ready() {
                // A root that cannot be read or evaluated is one dead letter,
                // not a reason to drop the whole page: a single permanently
                // broken component would otherwise wedge every batch that
                // contains it.  The verdict stays sequential and in root order,
                // so `geometry_workers = 1` reproduces the old run exactly.
                match outcome {
                    Ok(snapshot) => {
                        if !snapshot.report.failed.is_empty()
                            && matches!(failure_policy, GeometryFailurePolicy::Required)
                        {
                            bail!(
                                "e3d-model root {root} has {} failed element(s)",
                                snapshot.report.failed.len()
                            );
                        }
                        slice.push(root, snapshot);
                    }
                    Err(error) if !matches!(failure_policy, GeometryFailurePolicy::Required) => {
                        log::error!("e3d-model root {root} failed: {error:#}");
                        slice.failures.push((root, format!("{error:#}")));
                    }
                    Err(error) => {
                        return Err(classify_required_root_error(root, error))
                            .with_context(|| format!("generate root {root}"));
                    }
                }
                if slice.is_full(root_budget, element_budget) {
                    // 下游（投影、渲染、写库）没腾出位置时生产端就停在这一句上；这一格的累计用时
                    // 就是生成被下游拖住的时间（`bench_probe`）。
                    let _deliver_probe = crate::bench_probe::span("gen.deliver");
                    if !slice.deliver(dbnum, source_sesno, &input, sink).await {
                        return Ok(());
                    }
                }
            }
        }
        slice.deliver(dbnum, source_sesno, &input, sink).await;
        Ok(())
    }

    /// Consume an in-memory batch without re-reading or re-generating any
    /// root.  Only this phase commits into the projection store.
    pub async fn persist_memory_batch(
        &self,
        mut batch: GeneratedMemoryBatch,
        failure_policy: GeometryFailurePolicy,
    ) -> anyhow::Result<E3dPersistReport> {
        let lock_probe = crate::bench_probe::span("persist.db_generation_lock_wait");
        let _generation_guard = db_generation_lock(batch.dbnum).lock_owned().await;
        drop(lock_probe);
        let older_probe = crate::bench_probe::span("persist.ensure_not_older");
        ensure_not_older_than_persisted(batch.dbnum, batch.source_sesno).await?;
        drop(older_probe);
        let _commit_probe = crate::bench_probe::span("persist.commit_slice");
        let chunk_size = crate::options::model_regen_execution_group().max(1);
        let snapshots = std::mem::take(&mut batch.snapshots);
        let mut total = E3dPersistReport::default();
        // Producer-side dead letters are failures of this publication too: the
        // roots they name keep their previously published geometry, and the
        // caller must still see a non-zero `failed`.
        for (root, error) in std::mem::take(&mut batch.failures) {
            log::error!("e3d-model root {root} was not generated: {error}");
            total.failed += 1;
            total.failed_roots.push((root, error));
        }
        let mut snapshots = snapshots;
        while !snapshots.is_empty() {
            let take = snapshots.len().min(chunk_size);
            let mut memory_chunk = snapshots.drain(..take).collect::<Vec<_>>();
            let roots = memory_chunk
                .iter()
                .map(|(root, _)| *root)
                .collect::<Vec<_>>();
            let report = self
                .generate_refs(
                    batch.dbnum,
                    batch.source_sesno,
                    &batch.set,
                    &batch.index,
                    &roots,
                    failure_policy,
                    &batch.dependency_sessions,
                    Some(&mut memory_chunk),
                )
                .await?;
            total.merge_counts(report);
        }
        Ok(total)
    }

    /// Generate `roots` and publish them slice by slice, producer and consumer
    /// running concurrently across a **depth-1 bounded** channel (ADR-041 §8).
    ///
    /// The channel does not make the write side faster — publication is
    /// serial by construction — it moves the producer's wait from "the whole
    /// page is published" to "there is room for one more slice", which is the
    /// `(P + C) × N → max(P, C) × N` the ADR costs out.  Its depth is the whole
    /// point: an unbounded channel would not block either, at the price of
    /// unbounded memory, and that is the trade the ADR rejected.  At most three
    /// slices are alive at once — one being published, one buffered, one under
    /// construction — instead of the entire page.
    pub async fn generate_frozen_roots(
        &self,
        dbnum: u32,
        roots: &[String],
        sink: tokio::sync::mpsc::Sender<FrozenGeneration>,
    ) -> anyhow::Result<()> {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<GeneratedMemoryBatch>(1);
        let produce = async {
            let result = self
                .produce_slices(
                    dbnum,
                    roots,
                    GeometryFailurePolicy::BestEffortFallback,
                    &tx,
                    None,
                    RunAheadFor::DirectWrite,
                )
                .await;
            drop(tx);
            result
        };
        let freeze = async move {
            // 一库一份的子树签名上下文：所有批共享同一个 index Arc，见到第一批时建一次。
            let mut signature_index: Option<PanelSignatureIndex> = None;
            while let Some(batch) = rx.recv().await {
                for (root, error) in batch.failures {
                    sink.send(FrozenGeneration {
                        root,
                        outcome: Err(error),
                    })
                    .await
                    .map_err(|_| anyhow::anyhow!("initialization journal receiver closed"))?;
                }
                for (root, snapshot) in batch.snapshots {
                    let signature_index = &mut signature_index;
                    let outcome = (|| -> anyhow::Result<ProjectionCommit> {
                        anyhow::ensure!(
                            snapshot.report.failed.is_empty(),
                            "root {root} has {} failed geometry elements: {}",
                            snapshot.report.failed.len(),
                            summarize_geometry_incidents(&snapshot.report.failed)
                        );
                        let publication = RootPublication {
                            root,
                            model_target: Some(self.model_target(
                                dbnum,
                                batch.source_sesno,
                                &batch.dependency_sessions,
                            )?),
                            published: None,
                            projection_complete: false,
                        };
                        let (mut projection, _) = project_geometry_delta(
                            dbnum,
                            batch.source_sesno,
                            snapshot.elements,
                            Vec::new(),
                            Some(&publication),
                            &batch.index.owners,
                        )?;
                        // 内容签名：DFS 读到的元素（visited）全落在子树里，才证明「子树位置未变 ⇒
                        // 输出未变」成立——读面越出子树（跟着参照读了别家）的根不给签名，退回版本键。
                        // 这里只交子树摘要：依赖身份由 preload 侧按冻结令牌组装进键（`panel_signature_input`），
                        // 生成侧不重复发明一份依赖哈希。
                        let ctx = signature_index
                            .get_or_insert_with(|| PanelSignatureIndex::from_index(&batch.index));
                        if let Some((subtree, subtree_sig)) = ctx.subtree_with_signature(root) {
                            if snapshot
                                .visited
                                .iter()
                                .all(|r| subtree.contains(&(r.word0, r.word1)))
                            {
                                projection.panel_signature = Some(subtree_sig);
                            }
                        }
                        // Mesh files are content addressed. Flush dependencies before
                        // the queue may acknowledge this envelope after a crash.
                        for mesh in projection
                            .upserts
                            .iter()
                            .map(|g| g.mesh_id.as_str())
                            .collect::<BTreeSet<_>>()
                        {
                            let path = self.mesh_dir.join(format!("{mesh}.mesh"));
                            std::fs::OpenOptions::new()
                                .read(true)
                                .write(true)
                                .open(&path)
                                .with_context(|| {
                                    format!("missing handed-off mesh {}", path.display())
                                })?
                                .sync_all()?;
                        }
                        Ok(projection)
                    })()
                    .map_err(|e| format!("{e:#}"));
                    sink.send(FrozenGeneration { root, outcome })
                        .await
                        .map_err(|_| anyhow::anyhow!("initialization journal receiver closed"))?;
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        futures::future::try_join(produce, freeze).await?;
        Ok(())
    }

    /// `rooms` 是本任务开工时冻住的那台房间计算器（一任务一台，ADR-073 D1 / D12，B/T1）：给了，每件几何的
    /// 房间归属就在 bake 时算出来随根走（[`BakedElement::room_edges`]，B/T2）；`None` 则房间那一半照旧由
    /// flush 时的 `room_stage` 现算。
    pub async fn generate_and_persist_roots(
        &self,
        dbnum: u32,
        roots: &[String],
        failure_policy: GeometryFailurePolicy,
        rooms: Option<Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
    ) -> anyhow::Result<E3dPersistReport> {
        crate::native_runtime::ensure_geometry_runtime()?;
        let (sender, mut receiver) = tokio::sync::mpsc::channel::<GeneratedMemoryBatch>(1);
        let produce = async move {
            let _probe = crate::bench_probe::span("gen.produce_slices");
            let outcome = self
                .produce_slices(
                    dbnum,
                    roots,
                    failure_policy,
                    &sender,
                    rooms,
                    RunAheadFor::Projection,
                )
                .await;
            // Closing the last sender is what ends the consumer's loop.
            drop(sender);
            outcome
        };
        let consume = async move {
            let mut total = E3dPersistReport::default();
            while let Some(slice) = receiver.recv().await {
                match self.persist_memory_batch(slice, failure_policy).await {
                    Ok(report) => total.merge_counts(report),
                    Err(error) => {
                        // Stop the producer at its next hand-off rather than
                        // let it keep filling memory for a consumer that is
                        // already done; its error is the one worth reporting.
                        receiver.close();
                        return Err(error);
                    }
                }
            }
            Ok(total)
        };
        let (produced, consumed) = futures::future::join(produce, consume).await;
        let total = consumed?;
        produced?;
        Ok(total)
    }

    /// 初始化直写（ADR-077 D4 / D5）的**投影半边**：把生产端交出的一片切片逐根折成
    /// [`ProjectionCommit`]（带回执、无 removals），**不碰** `ModelMemoryStore`、不登记 write-behind、
    /// 不读任何回执——初始化前库里没有旧行，也没有上一轮可比。渲成 SQL、交模型 lane 是
    /// `model_initial_persist` 与 `dbnum_initialize` 的事。
    ///
    /// 死信口径：生产端硬错 = 该根死信，不拦同片的其他根（`BestEffortFallback`）；`Required` 才整片报错。
    /// 有失败元素的根**不是死信**（GitHub #74，2026-10-27）：初始化是冷根，按 `incomplete_root_policy` 的 `Publish`
    /// 判决发布幸存件、把没算出来的那几件记进 [`InitialSliceProjection::partial`]——与 [`Self::persist_roots_with`]
    /// 对冷根的处置同一口径。
    pub(crate) fn project_slice_for_initialization(
        &self,
        batch: GeneratedMemoryBatch,
        failure_policy: GeometryFailurePolicy,
    ) -> anyhow::Result<InitialSliceProjection> {
        let GeneratedMemoryBatch {
            dbnum,
            source_sesno,
            index,
            dependency_sessions,
            snapshots,
            failures,
            ..
        } = batch;
        // 目标里带着每个 CATA 依赖的文件身份；这一片生成完之后算一次、全片共用。
        let model_target = self.model_target(dbnum, source_sesno, &dependency_sessions)?;
        let mut projection = InitialSliceProjection {
            dbnum,
            source_sesno,
            commits: Vec::with_capacity(snapshots.len()),
            failures,
            partial: Vec::new(),
            visited_by_root: HashMap::new(),
        };
        for (root, snapshot) in snapshots {
            let root_failed = snapshot.report.failed.len();
            if root_failed > 0 {
                if matches!(failure_policy, GeometryFailurePolicy::Required) {
                    bail!("e3d-model root {root} has {root_failed} failed element(s)");
                }
                // GitHub #74：初始化是冷根（没有回执、没有旧行），`incomplete_root_policy(false, false)` 的判决是
                // `Publish`——幸存件照发，没算出来的那几件记在 `partial` 里点名。此前这里把整根当死信丢掉，
                // 一只零长 SCTN 名下的 SJOI 就让同框好杆件一并消失（ams7330 四根 → 整库 lagging）。
                let failure =
                    crate::data_interface::mdb_route_directory::explain_unregistered_dbs(&format!(
                        "{root_failed} geometry element(s) failed: {:?}",
                        snapshot.report.failed
                    ));
                log::warn!(
                    "e3d-model root {root} publishing {} element(s) of an incomplete candidate at initialization; {root_failed} did not evaluate: {failure}",
                    snapshot.elements.len()
                );
                projection.partial.push((root, failure));
            }
            let publication = RootPublication {
                root,
                model_target: Some(model_target.clone()),
                published: None,
                projection_complete: false,
            };
            let point_sets = snapshot.point_sets;
            let baked_lines = snapshot.lines;
            let (mut commit, mut report) = project_geometry_delta(
                dbnum,
                source_sesno,
                snapshot.elements,
                Vec::new(),
                Some(&publication),
                &index.owners,
            )?;
            // 初始切片与整根重生成同一条规矩：P 点行与 3D 线框随根落。
            commit.point_sets = Some(crate::fast_model::ptset_rows::project_point_sets(
                root, point_sets,
            ));
            let projected_lines =
                project_baked_lines(root, dbnum, source_sesno, baked_lines, &index.owners)?;
            if let Some((_, receipt)) = commit.receipt.as_mut() {
                receipt.published_line_count = projected_lines.len();
            }
            commit.lines = Some(projected_lines);
            report.skipped += snapshot.report.skipped.len();
            report.failed += root_failed;
            report.note_lod1(snapshot.lod1);
            report.generation_report = serde_json::to_value(&snapshot.report)?;
            projection.visited_by_root.insert(root, snapshot.visited);
            projection.commits.push((root, commit, report));
        }
        Ok(projection)
    }

    /// 持久介质下，把本窗口里内存投影还不完整的根从库上读回来，挂到当前线程。
    /// 读穿 / mem 不武装，执行体保持原来的 `projection incomplete`。
    pub(crate) async fn arm_durable_hydrate(
        mesh_dir: &Path,
        units: &[impl RepublishNamed],
        _target_sesno: u32,
    ) -> Option<crate::fast_model::durable_root_hydrate::HydrateGuard> {
        if !crate::fast_model::durable_root_hydrate::enabled() {
            return None;
        }
        let store = ModelMemoryStore::global();
        let mut wanted = Vec::new();
        for unit in units {
            let Ok(root) = parse_refno(unit.republish_root()) else {
                continue;
            };
            if store.root_projection_complete(ProjectionScope::Current, root, mesh_dir) {
                continue;
            }
            wanted.push(root);
        }
        let images = crate::fast_model::durable_root_hydrate::load_for_republish(&wanted).await;
        Some(crate::fast_model::durable_root_hydrate::HydrateGuard::arm(
            images,
        ))
    }

    /// 刚体前移执行体（ADR-066 B6）的**存储半边**：把「只动摆放」的根从整根重算改成「投影记录左乘
    /// Δ + 前移回执到 T」，只左乘并提交进内存投影——**生成服务不碰数据库**（登记 / durable flush 由
    /// 调用方在 batch_worker 里做，见 `run_rigid_motion_units`）。**保守优先**：任一前置不满足就把这根
    /// 放进 `fallbacks` 退回整根重算，回退永远正确。盒按 D3：纯平移直接加 `t`（`republish_records` 内部走
    /// `translate_bounds`）；含旋转读回记录自己的网格、顶点乘到新世界系再取紧 AABB
    /// （[`rigid_motion_mesh_bounds`]），网格读不到 / 没有顶点就回退。`completed` 的根已把左乘后的
    /// 记录与前移到 T 的回执提交进投影，等调用方登记后由 `publish_completed_file_round` 统一刷 durable。
    /// 开关 `model_transform_cheap_path` 关着时规划器不产 transform 单元，本函数不会被调到。
    ///
    /// 幂等（S4b 审核 P0）：transform 不像 regen 天然幂等——动记录之前先过 [`republish_gate`]：
    /// 回执已在 T（发布成功但回合没收尾的窗口重放）跳过、按已完成计（`replayed`）；回执不在规划
    /// 基线 S 上（半截状态 / 旧计划 / 别的路径动过它）`Δ` 对不上，回退整根重算。
    ///
    /// 落款按 D4「与重生成同款」：回执的 `model_target` 是按 pin@T 现算的（与 regen / 单元级同一条
    /// `hydrate_published_dependencies → model_target` 路，目录会话沿旧回执补水），且只在设计窗之外
    /// 每一格都没变时才落（[`rigid_motion_target_at`]）——目录 / 模板 / 生成器 / 细分档任一变了，左乘
    /// 一个 `Δ` 覆盖不了，回退整根重算。于是下一窗 `generation_root_cache_current` 看到的就是一根
    /// 在 T 上完成的根，与一次 regen 落地后一模一样。
    pub(crate) async fn republish_roots_by_rigid_motion(
        &self,
        dbnum: u32,
        target_sesno: u32,
        units: &[RigidMotionUnit],
    ) -> anyhow::Result<RigidMotionReport> {
        let _generation_guard = db_generation_lock(dbnum).lock_owned().await;
        ensure_not_older_than_persisted(dbnum, target_sesno).await?;
        let _hydrate =
            Self::arm_durable_hydrate(self.mesh_dir.as_path(), units, target_sesno).await;
        run_blocking(|| {
            self.republish_roots_by_rigid_motion_on(
                ModelMemoryStore::global(),
                dbnum,
                target_sesno,
                units,
                |commits| {
                    super::model_write_behind::publish(commits)?;
                    Ok(())
                },
            )
        })
    }

    /// [`Self::republish_roots_by_rigid_motion`] 的无锁本体：投影与发布口由调用方注入——生产给全局投影 +
    /// write-behind，门 3 探针（`probe_rigid_motion_gate3_for_window`）给本地投影 + 直接提交，两边跑的是
    /// 同一段闸 → 目标核对 → 左乘 → 回执。与单元级的 `republish_roots_by_unit_delta_on` 同形；同步 CPU +
    /// 文件 IO，调用方负责在 [`run_blocking`] 里跑。
    pub(crate) fn republish_roots_by_rigid_motion_on(
        &self,
        store: &ModelMemoryStore,
        dbnum: u32,
        target_sesno: u32,
        units: &[RigidMotionUnit],
        mut publish: impl FnMut(Vec<ProjectionCommit>) -> anyhow::Result<()>,
    ) -> anyhow::Result<RigidMotionReport> {
        let mesh_dir = self.mesh_dir.as_path();
        let mut report = RigidMotionReport::default();
        // 目录会话表整轮共用（与单元级 `produce` 用窗口的 `dependency_sessions` 同形）：
        // `hydrate_published_dependencies` 已有的键不重开文件。
        let dependency_sessions: DependencySessions =
            Arc::new(std::sync::Mutex::new(BTreeMap::new()));
        crate::fast_model::durable_root_hydrate::install_armed(
            store,
            mesh_dir,
            &republish_specs(
                units
                    .iter()
                    .map(|unit| (unit.root_refno.as_str(), unit.source_start_sesno)),
                target_sesno,
            ),
        );
        for unit in units {
            let root_refno = &unit.root_refno;
            let anchors = unit.anchors.as_slice();
            let root = match parse_refno(root_refno) {
                Ok(root) => root,
                Err(error) => {
                    report
                        .fallbacks
                        .push((root_refno.clone(), format!("unparsable root: {error:#}")));
                    continue;
                }
            };
            if crate::data_interface::model_refresh::generation_failure_injected(root_refno) {
                report.fallbacks.push((
                    root_refno.clone(),
                    "injected generation failure; falling back to regen".into(),
                ));
                continue;
            }
            // 前置：投影完整（记录数与回执相符、mesh 文件都在）且有旧回执可前移。
            // 持久库上这根已落盘、内存里没有时，`install_armed` 已经尝试装回来；装不上就退回 regen。
            if !store.root_projection_complete(ProjectionScope::Current, root, mesh_dir) {
                report.fallbacks.push((
                    root_refno.clone(),
                    crate::fast_model::durable_root_hydrate::incomplete_reason(root),
                ));
                continue;
            }
            let Some(mut old_receipt) = store.receipt(ProjectionScope::Current, root) else {
                report
                    .fallbacks
                    .push((root_refno.clone(), "no cached receipt".into()));
                continue;
            };
            // 幂等闸（S4b 审核 P0 / mem-42；ADR-089 D7）：只有「投影还停在规划基线 S 或 S 之前」才许左乘。
            match republish_gate(
                old_receipt.source_sesno,
                unit.source_start_sesno,
                target_sesno,
            ) {
                RepublishGate::Proceed => {}
                RepublishGate::SkipAlreadyAtTarget => {
                    report.replayed.push(root_refno.clone());
                    continue;
                }
                RepublishGate::FallbackBaselineMismatch => {
                    report.fallbacks.push((
                        root_refno.clone(),
                        format!(
                            "projection receipt at sesno {} is newer than the baseline {} Δ was \
                             planned against (target {}); falling back to regen",
                            old_receipt.source_sesno, unit.source_start_sesno, target_sesno
                        ),
                    ));
                    continue;
                }
            }
            // 落款先算、先核（便宜，且不动任何记录）：pin@T 的目标与旧回执在设计窗之外逐格相同才往下走。
            let model_target = match (|| -> anyhow::Result<_> {
                self.hydrate_published_dependencies(&old_receipt, &dependency_sessions)?;
                if old_receipt.model_target.is_none()
                    && old_receipt.published_via
                        == crate::fast_model::durable_root_hydrate::HYDRATED_VIA
                {
                    old_receipt.model_target = Some(self.model_target(
                        dbnum,
                        old_receipt.source_sesno,
                        &dependency_sessions,
                    )?);
                }
                let current = self.model_target(dbnum, target_sesno, &dependency_sessions)?;
                rigid_motion_target_at(&old_receipt, current, target_sesno)
            })() {
                Ok(target) => target,
                Err(error) => {
                    report
                        .fallbacks
                        .push((root_refno.clone(), format!("model target: {error:#}")));
                    continue;
                }
            };
            let records = store.records_of_root(ProjectionScope::Current, root);
            // 左乘 Δ：纯平移直接加 t；含旋转读回记录自己的网格重算盒（D3），读不到就回退。已在 T 的记录
            // （嵌套根共有、同窗别的根落的、窗口重放）按记录的闸放过、不再乘（S4b §9 B8 首跑那条红）。
            let moved = match republish_records(
                records,
                anchors,
                unit.source_start_sesno,
                target_sesno,
                |record, world| rigid_motion_mesh_bounds(mesh_dir, record, world),
            ) {
                Ok(moved) => moved,
                Err(error) => {
                    report
                        .fallbacks
                        .push((root_refno.clone(), format!("{error:#}")));
                    continue;
                }
            };
            let (manifest_digest, geometry_count) = match manifest_hash(&moved) {
                Ok(pair) => pair,
                Err(error) => {
                    report
                        .fallbacks
                        .push((root_refno.clone(), format!("manifest hash: {error:#}")));
                    continue;
                }
            };
            // 回执整根前移到 T，落款是 pin@T 的目标（D4）。生产的发布口只同步
            // 提交内存投影并登记 write-behind；后台 worker 独立完成 durable flush。
            publish(vec![ProjectionCommit {
                upserts: moved,
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: target_sesno,
                        model_target: Some(model_target),
                        manifest_hash: manifest_digest,
                        geometry_count,
                        published_line_count: 0,
                        published_via: "transform".into(),
                        room: None,
                    },
                )),
                ..ProjectionCommit::default()
            }])?;
            report.completed.push(root_refno.clone());
        }
        Ok(report)
    }

    /// 单元级发布执行体（ADR-080 D4 / D5 / D8）：每一根**先过闸，再要局部产出，再以 `Partial` 提交发布**。
    ///
    /// 顺序钉死为 闸 → 产出 → 提交（实施约束 5，与 [`Self::republish_roots_by_rigid_motion`] 同序）。
    /// 局部清单不像 regen 天然幂等——它只对「投影还停在规划基线 S」的根成立：回执已在 T 是窗口重放
    /// （发布成功但回合没收尾就崩），再叠一次就是把 T 的记录当 S 的去删 / 改；回执既不在 S 也不在 T 是
    /// 半截状态或别的路径动过它，`plan_update(S→T)` 算出的清单对不上记录。两者都在**读任何记录、
    /// 求任何几何之前**判掉：前者跳过、按已完成计（`replayed`），后者回退整根 regen（`fallbacks`）。
    ///
    /// `produce` 给出这根的局部产出——接上 `execute_plan` 之前由调用方提供，接上之后就是它；报错即
    /// 回退（D8：任何一件失败 → 整根 regen，记原因，不静默）。回执的 `manifest_hash` / `geometry_count`
    /// 由存储在写锁里盖（D5），这里只填 `source_sesno = T` / `model_target` / `published_via = "unit"`。
    /// 与刚体路同一把 `db_generation_lock`、同一道 `ensure_not_older_than_persisted`（D4：不新增锁）。
    ///
    /// 执行体与 `produce`（`plan_update` / `execute_plan` / 烘焙）都是同步的 CPU 活，在 [`run_blocking`]
    /// 里跑：多线程运行时让出当前 tokio 工作线程，锁照握着（同一把 `db_generation_lock` 下只有这一个
    /// 写者，让出线程不放锁）。生产调用点是 `batch_worker::run_unit_publish_units`（开关
    /// `model_unit_level_publish`，D9，2026-10-14 起默认开；2026-09-16 首版时为关）。
    pub(crate) async fn republish_roots_by_unit_delta(
        &self,
        dbnum: u32,
        target_sesno: u32,
        units: &[UnitPublishUnit],
        produce: impl FnMut(&UnitPublishUnit, RefNo, &RootReceipt) -> anyhow::Result<UnitDelta>,
    ) -> anyhow::Result<UnitPublishReport> {
        let _generation_guard = db_generation_lock(dbnum).lock_owned().await;
        ensure_not_older_than_persisted(dbnum, target_sesno).await?;
        let _hydrate =
            Self::arm_durable_hydrate(self.mesh_dir.as_path(), units, target_sesno).await;
        run_blocking(|| {
            republish_roots_by_unit_delta_on(
                ModelMemoryStore::global(),
                self.mesh_dir.as_path(),
                target_sesno,
                units,
                produce,
                |commits| {
                    super::model_write_behind::publish(commits)?;
                    Ok(())
                },
            )
        })
    }

    /// [`Self::republish_roots_by_unit_delta`] 接上真生产方（[`UnitDeltaProducer`]）：一窗 S→T 的
    /// `plan_update` 算一次，逐根切子计划执行。每个 unit 的 `source_start_sesno` 必须就是这一窗的 S——
    /// 闸对回执用的基线与生产方切计划用的基线要是同一个，否则闸放行的记录与 delta 对的不是同一版。
    ///
    /// 生产方**惰性**打开：第一根过了闸才 `open`（两端 `DbSet` + `plan_update`，同步 CPU 活，随执行体一起
    /// 在 [`run_blocking`] 里跑）——整窗都是重放 / 回退时一份计划都不算；打开失败的原因记一次、之后每根
    /// 原样回退（D8），不反复开。生产调用点是 `batch_worker::run_unit_publish_units`（D9）；真库探针
    /// `probe_unit_publish_one_root_against_regen` 走它的无锁本体。
    pub(crate) async fn republish_roots_by_unit_delta_from_window(
        &self,
        dbnum: u32,
        base_sesno: u32,
        target_sesno: u32,
        units: &[UnitPublishUnit],
    ) -> anyhow::Result<UnitPublishReport> {
        let mut producer: Option<Result<UnitDeltaProducer<'_>, String>> = None;
        self.republish_roots_by_unit_delta(dbnum, target_sesno, units, |unit, root, old| {
            anyhow::ensure!(
                unit.source_start_sesno == base_sesno,
                "root {root} was planned against baseline {} but the window producer is S = {base_sesno}",
                unit.source_start_sesno
            );
            let producer = producer.get_or_insert_with(|| {
                UnitDeltaProducer::open(self, dbnum, base_sesno, target_sesno)
                    .map_err(|error| format!("{error:#}"))
            });
            match producer {
                Ok(producer) => producer.produce(root, old, unit.no_model_only),
                Err(reason) => bail!("window producer {base_sesno}→{target_sesno} failed to open: {reason}"),
            }
        })
        .await
    }

    /// 这个库当前会话下的全部生成根：**每个 ZONE 一根**（文件侧枚举，一行库都不读）。
    ///
    /// 整库重生成用它把根取齐，再交给 [`Self::generate_and_persist_roots`]。根只到 ZONE，
    /// **不上溯 SITE**（2026-09-14 定）：SITE 只拥有 ZONE，几何都在某个 ZONE 之下，上溯只会造出
    /// 一个罩住别的 ZONE 根的 SITE 根——它那一片的整片删会把邻居刚落一半的行抹掉。文件顶层
    /// （WORL）曾是这里的根：7997 上一个 WORL 装着全部 52,373 件，生成并行度为 0、渲成 66 MB
    /// 撞事务硬顶；按 ZONE 取 142 根之后生成快 1.5–1.9×（几何闸利用率 6% → 39%），最大一根只占
    /// 10%，回读逐字相同（`docs/plans/2026-09-14-zone-partitioned-model-persistence-dev-plan.md`）。
    /// 想量文件顶层那一档，用 [`Self::top_level_roots_of`]。
    ///
    /// 库里一个 ZONE 都没有（不是 DESI 库、或空设计库）按错误上抛，不静默生成零根。
    /// 此前并排有一个 `generate_dbnum` 自己取根再直落 [`Self::generate_refs`]，那是逐根串行、
    /// 不过几何并发闸的老形态；生产（`model_refresh`）从来不走它，只有烟测在用。已退役。
    pub async fn generation_roots_of(&self, dbnum: u32) -> anyhow::Result<Vec<String>> {
        let pin = self.pin(dbnum)?;
        let source_sesno = self.source_session(pin)?;
        ensure_not_older_than_persisted(dbnum, source_sesno).await?;
        let roots = self
            .elements_with_noun(dbnum, "ZONE")?
            .into_iter()
            .map(|root| format!("{}/{}", root.word0, root.word1))
            .collect::<Vec<_>>();
        anyhow::ensure!(
            !roots.is_empty(),
            "dbnum {dbnum} 在会话 {source_sesno} 里没有 ZONE 元素，按 ZONE 分组无根可取（不上溯 SITE）"
        );
        Ok(roots)
    }

    /// 给已有库补显示用粗网格（ADR-096，`POST /api/v1/mesh-lod1/backfill`）。
    ///
    /// 交付单元根按初始化同一条路从文件枚举（[`Self::initialization_roots`]）；每根在几何闸下 L0
    /// **只求值、只算身份**——不写 L0、不算房间、不碰库——再按盘分拣，只对既没有粗网格也没有标记的键
    /// 粗精度重求（`mesh_lod1::backfill_lod1_root`）。开着 `AIOS_MESH_LOD1` 的生成会顺手产粗网格，
    /// 这条路是给开关之前就生成好的库补课用的。一根失败只记账、不中断；`progress(done, total)`
    /// 每根回调一次。
    pub async fn backfill_lod1(
        &self,
        dbnum: u32,
        progress: &(dyn Fn(usize, usize) + Sync),
    ) -> anyhow::Result<crate::fast_model::mesh_lod1::Lod1BackfillReport> {
        let pin = self.pin(dbnum)?;
        let source_sesno = self.source_session(pin)?;
        let input = generation_input(self, dbnum, source_sesno)?;
        let roots = self.initialization_roots(dbnum)?;
        let total = roots.len();
        progress(0, total);
        let mut report = crate::fast_model::mesh_lod1::Lod1BackfillReport {
            dbnums: vec![dbnum],
            roots: total,
            ..Default::default()
        };
        // 两份目录网格缓存精度不同，必须分开；随根在几何闸的闭包里进出。
        let mut l0_cache = CatalogueMeshCache::default();
        let mut l1_cache = CatalogueMeshCache::default();
        for (done, generation_root) in roots.iter().enumerate() {
            let root = crate::data_interface::generation_root::refno_to_e3d(generation_root.root);
            let set = Arc::clone(&input.set);
            let mesh_dir = self.mesh_dir.clone();
            let (returned_l0, returned_l1, outcome) =
                crate::fast_model::concurrency::run_gated_cpu(move || {
                    let outcome = crate::fast_model::mesh_lod1::backfill_lod1_root(
                        &set,
                        root,
                        &mesh_dir,
                        &mut l0_cache,
                        &mut l1_cache,
                    );
                    Ok((l0_cache, l1_cache, outcome))
                })
                .await?;
            l0_cache = returned_l0;
            l1_cache = returned_l1;
            match outcome {
                Ok(root_report) => report.absorb_root(root_report),
                Err(error) => {
                    report.roots_failed += 1;
                    log::warn!("[mesh-lod1] backfill dbnum={dbnum} root={root} 失败: {error:#}");
                }
            }
            progress(done + 1, total);
        }
        log::info!(
            "[mesh-lod1] backfill dbnum={dbnum} roots={} roots_failed={} unpublished={} identity_failed={} {}",
            report.roots,
            report.roots_failed,
            report.unpublished,
            report.identity_failed,
            report.bake
        );
        Ok(report)
    }

    /// 初始化（ADR-077 D6）的交付单元根：**从文件枚举**，一行库都不读。
    ///
    /// 与 `model_dbnum_ensure::capture_snapshot` 同一条路（`enumerate_generation_roots` 从文件顶层
    /// 元素往下走、按配置的交付单元类型收根），只是 `DbSet` / 索引复用本服务的生成输入缓存——随后
    /// `produce_slices` 读的就是同一份。此前 `manual_update::load_baseline_nodes` 分页读 `pe` 表来
    /// 枚举，那是初始化里属性面与模型面唯一的串行点。
    pub(crate) fn initialization_roots(
        &self,
        dbnum: u32,
    ) -> anyhow::Result<Vec<crate::data_interface::generation_root::GenerationRoot>> {
        let pin = self.pin(dbnum)?;
        let source_sesno = self.source_session(pin)?;
        let input = generation_input(self, dbnum, source_sesno)?;
        let unit_types = crate::data_interface::generation_root::configured_delivery_unit_types();
        let roots = crate::data_interface::generation_root::enumerate_generation_roots(
            &input.set,
            &input.index.roots,
            &unit_types,
        )?;
        // init 枚举出的根集顺手写进窗口规划的根集缓存——首个数据窗 `roots_S` 直接命中，
        // 不再为这个库冷枚举一遍（键：文件+sesno+口径+索引形状，同一份输入才命中）。
        crate::data_interface::window_root_plan::remember_root_set(
            dbnum,
            std::path::Path::new(&pin.file),
            source_sesno,
            &unit_types,
            input.index.as_ref(),
            std::sync::Arc::new(roots.clone()),
        );
        let mut roots = roots;
        // 共享遍历本就唯一；留这道护栏，畸形成员图不至于让任务总数与真正生成的集合对不上。
        let mut seen = std::collections::HashSet::new();
        roots.retain(|root| seen.insert(root.root.to_pdms_str()));
        Ok(roots)
    }

    /// 这个库当前会话的文件顶层元素（owner 缺席 / 指向自身 / 不在索引里——通常就是 WORL，
    /// 外加 MNUM / DBMETA 这类簿记根）。
    ///
    /// 这是 [`Self::generation_roots_of`] 2026-09-14 之前的取根口径，只留给烟测对照
    /// （`e3d_persist_smoke --roots file`）：一个 WORL 一根意味着整库一笔生成、零并行。
    pub async fn top_level_roots_of(&self, dbnum: u32) -> anyhow::Result<Vec<String>> {
        let pin = self.pin(dbnum)?;
        let source_sesno = self.source_session(pin)?;
        ensure_not_older_than_persisted(dbnum, source_sesno).await?;
        let input = generation_input(self, dbnum, source_sesno)?;
        Ok(input
            .index
            .roots
            .iter()
            .map(|root| format!("{}/{}", root.word0, root.word1))
            .collect())
    }

    /// 当前源会话里 noun 为 `noun` 的全部元素，按文件扫描序。
    ///
    /// 只读文件头（`ScanTier::Header`），按 noun hash 比对，不为每个元素反查名字——整库 17 万个
    /// 元素扫一遍只为挑出一百多个 ZONE。[`Self::generation_roots_of`] 与烟测的 `--roots site`
    /// 共用这一段。
    pub fn elements_with_noun(&self, dbnum: u32, noun: &str) -> anyhow::Result<Vec<RefNo>> {
        let pin = self.pin(dbnum)?;
        let source_sesno = self.source_session(pin)?;
        let wanted = e3d_attlib::db1_hash(noun);
        let mut engine = ReadOnlyEngine::open_at(&pin.file, source_sesno)?;
        let mut picked = Vec::new();
        for element in engine.scan_elements(ScanTier::Header)? {
            let element = element?;
            if element.noun_hash == wanted {
                picked.push(element.refno);
            }
        }
        Ok(picked)
    }

    /// 解析侧的层级快照：这个库当前源会话里每个元素的 `(refno, owner, noun)`。
    ///
    /// 只读文件头（`ScanTier::Header`），不生成、不碰库。给 `e3d_persist_smoke --analyze` 做
    /// 「按哪一层分组落库」的数据分析用——投影记录只带祖先 refno 链，不带祖先的 noun，
    /// 要知道链上哪一个是 SITE / ZONE 只能回文件问。
    pub fn hierarchy_of(&self, dbnum: u32) -> anyhow::Result<Vec<(RefNo, RefNo, String)>> {
        let pin = self.pin(dbnum)?;
        let source_sesno = self.source_session(pin)?;
        let mut engine = ReadOnlyEngine::open_at(&pin.file, source_sesno)?;
        let mut elements = Vec::new();
        for element in engine.scan_elements(ScanTier::Header)? {
            let element = element?;
            let noun = e3d_attlib::db1_dehash(element.noun_hash)
                .unwrap_or_else(|| format!("0x{:08X}", element.noun_hash));
            elements.push((element.refno, element.owner, noun));
        }
        Ok(elements)
    }

    /// Generate one root at an exact source session without reading or writing
    /// the persisted model projection.
    ///
    /// A root that the session's element index does not contain fails **before**
    /// geometry evaluation with [`SnapshotSourceError::RootNotInSession`], so a
    /// caller can tell "this refno did not exist at that session" apart from
    /// "its geometry could not be generated" by type instead of by message text.
    pub async fn generate_snapshot_source(
        &self,
        dbnum: u32,
        root: RefNo,
        source_sesno: u32,
        failure_policy: GeometryFailurePolicy,
    ) -> anyhow::Result<GeneratedSnapshot> {
        let _generation_guard = db_generation_lock(dbnum).lock_owned().await;
        let input = generation_input(self, dbnum, source_sesno)?;
        let computed =
            compute_snapshot_source(&input, dbnum, root, source_sesno, failure_policy, &NoHooks);
        match computed {
            Ok(snapshot) => Ok(snapshot),
            Err(RealtimeComputeError::Failed(error)) => Err(error),
            Err(RealtimeComputeError::Stopped { stop, visited }) => {
                unreachable!("空钩子从不叫停，却在访问 {visited} 个元素后收到 {stop:?}")
            }
        }
    }

    /// 实时历史几何的计算源（设计 §1.3）：与 [`Self::generate_snapshot_source`] 同一段求值
    /// （[`compute_snapshot_source`]），区别只有三处：
    ///
    /// - **不拿** `db_generation_lock`：纯读源文件、不写投影，没有要护的发布链；
    /// - 输入取自只给历史用的 [`HistoricalInputLru`]，不挤掉当前模型那份 `generation_input`；
    /// - DFS 带钩子（[`crate::fast_model::cancel::HistoryHooks`]）：取消或超过元素上限时中途返回
    ///   [`RealtimeComputeError::Stopped`]。
    ///
    /// 同步阻塞（冷输入要扫索引、建 `DbSet`，求值要三角化），调用方放在 `spawn_blocking` 里跑。
    pub fn realtime_compute_source(
        &self,
        dbnum: u32,
        root: RefNo,
        source_sesno: u32,
        failure_policy: GeometryFailurePolicy,
        hooks: &dyn GenerationHooks,
    ) -> Result<GeneratedSnapshot, RealtimeComputeError> {
        let input = historical_input(self, dbnum, source_sesno)?;
        compute_snapshot_source(&input, dbnum, root, source_sesno, failure_policy, hooks)
    }

    pub fn source_file(&self, dbnum: u32) -> anyhow::Result<&Path> {
        self.pins
            .iter()
            .find(|pin| pin.dbnum == dbnum as i32)
            .map(|pin| pin.file.as_path())
            .with_context(|| format!("MDB has no source file for dbnum {dbnum}"))
    }

    pub(crate) fn from_source_files(
        pins: Vec<DbPin>,
        locator: InMemoryCataLocator,
        mesh_dir: PathBuf,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            schema: DirectSchema::shared()?,
            pins,
            locator,
            project_files: Arc::new(HashMap::new()),
            // 显式文件清单不是 MDB 的成员清单：清单里没有的库是「没给」，说不出它在不在 MDB 里，
            // 引用到它照旧报错。
            mdb_dbnums: None,
            dependency_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            peer_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            mesh_dir,
            generation_identity: None,
            frozen_file_digests: BTreeMap::new(),
            // 这条口子是拿显式文件清单建的，身边没有 MDB，也就没有字典库名单。
            uda: None,
        })
    }

    pub async fn apply_window(
        &self,
        dbnum: u32,
        base_sesno: u32,
        target_sesno: u32,
        failure_policy: GeometryFailurePolicy,
    ) -> anyhow::Result<E3dPersistReport> {
        let _generation_guard = db_generation_lock(dbnum).lock_owned().await;
        let pin = self.pin(dbnum)?;
        // The window's right end is an explicit timepoint (ADR-054 Q2): open the
        // file at exactly that session instead of demanding that the current pin
        // happens to equal it. A newer session already published for this
        // database means the window has been superseded, not that it failed.
        if let Some(newer) = persisted_session_newer_than(dbnum, target_sesno).await? {
            log::info!(
                "e3d-model window {base_sesno}..{target_sesno} for dbnum {dbnum} is already covered by published session {newer}; nothing to apply"
            );
            return Ok(E3dPersistReport::default());
        }
        let window = collect_window(&pin.file, base_sesno, target_sesno)?;
        let base = self.build_set(dbnum, Some(base_sesno))?;
        let target = self.build_set(dbnum, Some(target_sesno))?;
        let outcome = increment_update(&base, &target, &window);
        let failed = increment_failure_count(&outcome.report);
        let generation_report = serde_json::to_value(&outcome.report)?;
        if failed > 0 {
            if matches!(failure_policy, GeometryFailurePolicy::Required) {
                bail!("e3d-model incremental generation failed for {failed} element(s)");
            }
            // An incremental delta is only a candidate until every affected
            // element was evaluated. Publishing a partial delta could delete
            // valid geometry from the last complete snapshot.
            return Ok(E3dPersistReport {
                failed,
                generation_report,
                ..E3dPersistReport::default()
            });
        }
        let index = scan_index(&pin.file, Some(target_sesno))?;
        if let Some(newer) = persisted_session_newer_than(dbnum, target_sesno).await? {
            log::info!(
                "e3d-model window {base_sesno}..{target_sesno} for dbnum {dbnum} was superseded by published session {newer} during evaluation; discarding the delta"
            );
            return Ok(E3dPersistReport {
                generation_report,
                ..E3dPersistReport::default()
            });
        }
        let mut report = apply_geometry_delta(
            dbnum,
            target_sesno,
            outcome.upserts,
            outcome.removals,
            &index.owners,
            &self.mesh_dir,
        )
        .await?;
        report.failed += failed;
        report.generation_report = generation_report;
        Ok(report)
    }

    pub(crate) async fn generate_refs(
        &self,
        dbnum: u32,
        source_sesno: u32,
        set: &Arc<DbSet>,
        index: &SourceIndex,
        roots: &[RefNo],
        failure_policy: GeometryFailurePolicy,
        dependency_sessions: &DependencySessions,
        mut memory_snapshots: Option<&mut Vec<(RefNo, BakedSnapshot)>>,
    ) -> anyhow::Result<E3dPersistReport> {
        let store = ModelMemoryStore::global();
        let mut total = E3dPersistReport {
            source_sesno: Some(source_sesno),
            ..E3dPersistReport::default()
        };
        let mut generation = Report::default();
        let mut commits = Vec::new();
        let mut prepared_reports = Vec::new();
        // 上一轮的回执要先读齐、依赖会话要先补齐，本轮的目标才算得准——目标里带着每个
        // CATA 依赖的文件身份，逐根现算会让先算的那几根少看见后面才发现的依赖。
        let published = roots
            .iter()
            .copied()
            .map(|root| store.receipt(ProjectionScope::Current, root))
            .collect::<Vec<_>>();
        let cohort_was_empty = published.iter().all(Option::is_none);
        for receipt in published.iter().flatten() {
            self.hydrate_published_dependencies(receipt, dependency_sessions)?;
        }
        let model_target = self.model_target(dbnum, source_sesno, dependency_sessions)?;
        let publications = roots
            .iter()
            .copied()
            .zip(published)
            .map(|(root, published)| {
                let mut publication = RootPublication {
                    root,
                    model_target: Some(model_target.clone()),
                    published,
                    projection_complete: false,
                };
                publication.projection_complete = memory_snapshots.is_none()
                    && cached_root_target_matches(&publication, source_sesno)
                    && store.root_projection_complete(
                        ProjectionScope::Current,
                        root,
                        &self.mesh_dir,
                    );
                publication
            })
            .collect::<Vec<_>>();
        let cached = publications
            .iter()
            .map(|publication| publication.projection_complete)
            .collect::<Vec<_>>();
        let prior = roots
            .iter()
            .copied()
            .zip(cached.iter().copied())
            .map(|(root, cached)| {
                if cached {
                    Vec::new()
                } else {
                    store.geometry_ids_of_root(ProjectionScope::Current, dbnum, root)
                }
            })
            .collect::<Vec<_>>();
        // A production batch is one reuse window: identical evaluated catalogue
        // primitives across different delivery roots must share their local mesh.
        let mut catalogue_mesh_cache = CatalogueMeshCache::default();
        let mut lod1_cache =
            crate::fast_model::mesh_lod1::lod1_enabled().then(CatalogueMeshCache::default);
        for (root_index, &root) in roots.iter().enumerate() {
            let mut publication = publications[root_index].clone();
            if cached[root_index] {
                // 目标与上一轮逐位相同，投影也还完整：只重盖一次章，几何一条都不动。
                commits.push(cached_root_commit(&publication, source_sesno)?);
                prepared_reports.push(E3dPersistReport::default());
                continue;
            }
            let incomplete = incomplete_root_policy(
                publication.published.is_some(),
                !prior[root_index].is_empty(),
            );
            let snapshot = if let Some(snapshots) = memory_snapshots.as_deref_mut() {
                let index = snapshots
                    .iter()
                    .position(|(candidate, _)| *candidate == root)
                    .with_context(|| format!("memory batch missing root {root}"))?;
                snapshots.swap_remove(index).1
            } else {
                match generate_snapshot_from_set(set, index, root, &mut catalogue_mesh_cache)
                    .and_then(|snapshot| bake_snapshot(snapshot, &self.mesh_dir, None))
                {
                    Ok(mut outcome) => {
                        if let Some(lod1_cache) = lod1_cache.as_mut() {
                            outcome.lod1 = crate::fast_model::mesh_lod1::bake_lod1_root(
                                set,
                                root,
                                outcome.elements.iter().map(Into::into),
                                &self.mesh_dir,
                                lod1_cache,
                            );
                        }
                        outcome
                    }
                    Err(error) if !matches!(failure_policy, GeometryFailurePolicy::Required) => {
                        total.failed += 1;
                        total.failed_roots.push((root, format!("{error:#}")));
                        log::error!("e3d-model root {root} failed: {error:#}");
                        continue;
                    }
                    Err(error) => {
                        return Err(error).with_context(|| format!("generate root {root}"));
                    }
                }
            };
            let root_failed = snapshot.report.failed.len();
            if root_failed > 0 && matches!(failure_policy, GeometryFailurePolicy::Required) {
                bail!("e3d-model root {root} has {root_failed} failed element(s)");
            }
            let failure = (root_failed > 0).then(|| {
                eprintln!(
                    "e3d-model root {root} failed geometry details: {:?}",
                    snapshot.report.failed
                );
                // e3d-io 的「db N 没注册进这个 DbSet」补上路由目录知道的原因（ADR-078 D5）：
                // 现场人看到的才是「项目 ACP 的目录没定位到」，不是一个库号。
                crate::data_interface::mdb_route_directory::explain_unregistered_dbs(&format!(
                    "{root_failed} geometry element(s) failed: {:?}",
                    snapshot.report.failed
                ))
            });
            if let Some(failure) = failure {
                if incomplete == IncompleteRoot::Discard {
                    // Best-effort generation may report successful siblings next
                    // to failed elements. Publishing that partial manifest would
                    // delete the missing GeometryIds, so retain the previous
                    // complete root.
                    let root_skipped = snapshot.report.skipped.len();
                    generation.merge(snapshot.report);
                    total.failed += root_failed;
                    total.failed_roots.push((root, failure));
                    total.skipped += root_skipped;
                    log::error!(
                        "e3d-model root {root} produced an incomplete candidate ({root_failed} failure(s)); preserving published snapshot"
                    );
                    continue;
                }
                // Published partial: the root lands with the elements that did
                // evaluate, and says so.  `failed` still counts every element
                // that did not, so `/health` and the ensure receipt keep the
                // omission on the books instead of calling this a clean root.
                log::warn!(
                    "e3d-model root {root} publishing {} element(s) of an incomplete candidate; {root_failed} did not evaluate",
                    snapshot.elements.len()
                );
                total.partial_roots.push((root, failure));
            }
            let root_skipped = snapshot.report.skipped.len();
            // 子树访问名单只报出去，不在这里写库：读透形态下编排层拿它在发布模型行之前
            // 把子树元素写透（`docs/plans/2026-09-05-kv-mem-zero-ingest-read-through-plan.md` §3.2）。
            total.visited_by_root.insert(root, snapshot.visited);
            let removals = whole_root_removals(&prior[root_index], &snapshot.elements)?;
            generation.merge(snapshot.report);
            // Catalogue resolution during generation may have discovered
            // cross-database dependencies that were not in watermark pins.
            publication.model_target =
                Some(self.model_target(dbnum, source_sesno, dependency_sessions)?);
            let carried_room = snapshot.room;
            let point_sets = snapshot.point_sets;
            let baked_lines = snapshot.lines;
            let (mut commit, mut projected) = project_geometry_delta(
                dbnum,
                source_sesno,
                snapshot.elements,
                removals,
                Some(&publication),
                &index.owners,
            )?;
            // bake 时算好的房间边随这一根的回执走（B/T3）：只有整根重生成这一条路带；清单没变、几何一条不重写的
            // 那种回执也带——边对着同一份构件集，flush 时照样能用。
            let projected_lines =
                project_baked_lines(root, dbnum, source_sesno, baked_lines, &index.owners)?;
            if let Some((_, receipt)) = commit.receipt.as_mut() {
                receipt.room = carried_room;
                receipt.published_line_count = projected_lines.len();
            }
            // 路由成员的 P 点集与 3D 线框均随整根重生成走：清单没变的回执照带。
            commit.point_sets = Some(crate::fast_model::ptset_rows::project_point_sets(
                root, point_sets,
            ));
            commit.lines = Some(projected_lines);
            projected.skipped += root_skipped;
            projected.failed += root_failed;
            projected.note_lod1(snapshot.lod1);
            commits.push(commit);
            prepared_reports.push(projected);
        }
        if total.failed == 0 || cohort_was_empty {
            // One generate_roots call is one projection cohort: an OWNER move
            // (old root cleanup + new root takeover) and a PIPE expansion
            // containing several BRANs land in the store together. A cold
            // process store has no old ownership to preserve, so complete
            // siblings may still land when another root cannot be generated.
            super::model_write_behind::publish(commits)?;
            for report in prepared_reports {
                total.merge_counts(report);
            }
        } else {
            // On a warm projection, committing only the roots that happened to
            // generate could delete an element from its old root while its new
            // (failed) root never publishes it. Keep the established cohort
            // atomic and report every held sibling explicitly instead of
            // letting an upper layer mistake an uncommitted candidate for
            // success.
            let failed = total
                .failed_roots
                .iter()
                .map(|(root, _)| (root.word0, root.word1))
                .collect::<BTreeSet<_>>();
            for root in roots
                .iter()
                .copied()
                .filter(|root| !failed.contains(&(root.word0, root.word1)))
            {
                total.failed += 1;
                total.failed_roots.push((
                    root,
                    "projection cohort held because a peer root failed".into(),
                ));
            }
        }
        // 两道门判不画的那几根在这里离开生成层：报告里有点名账，回执与日志靠它才说得出
        // 「少的是哪一根」。渲染在序列化之前，`generation` 之后就被 JSON 吃掉了。
        total.tubes_not_drawn = generation.implied_tubes.not_drawn_line();
        total.generation_report = serde_json::to_value(generation)?;
        Ok(total)
    }

    pub(crate) fn pin(&self, dbnum: u32) -> anyhow::Result<&DbPin> {
        self.pins
            .iter()
            .find(|pin| pin.dbnum == dbnum as i32)
            .with_context(|| format!("current MDB has no source file for dbnum {dbnum}"))
    }

    /// 当前 MDB 里 `dbnum` 那份设计文件的路径与库类型。读透（`data_interface::read_through`）
    /// 要拿它反查 last-touch 会话——与生成读的是同一个文件。
    pub(crate) fn source_pin(&self, dbnum: u32) -> anyhow::Result<(PathBuf, String)> {
        let pin = self.pin(dbnum)?;
        Ok((pin.file.clone(), pin.db_type.clone()))
    }

    /// Every design database of the current MDB as `(dbnum, file, source session)`,
    /// the session being the one generation would read right now (ADR-054 Q1).
    ///
    /// `None` = 未钉住的成员此刻问不出最新会话（文件不在、被占、会话头读挂）。**不让调用方整个失败**：
    /// 唯一的调用方是 P4 设计引用级联（`window_root_plan` 的窗口规划），`None` 交给反查按「文件最新」
    /// 自己去开——开得了，读到的就是生成此刻会读的那个会话；开不了，记进 `unreadable_dbs`，整窗按
    /// 计划 §2 原则 3 退化（已持久化的根全部重算）并在回执点名。2026-09-30 P4 翻默认开（GitHub #32）
    /// 时补的：此前这里一个成员问不出会话，`?` 就让**每一个**设计库的窗口规划一起报错。
    pub(crate) fn design_sources(&self) -> Vec<(u32, PathBuf, Option<u32>)> {
        design_members(&self.pins, |pin| self.source_session(pin))
    }

    /// The session a database is generated from (ADR-054 Q1): an explicit pin
    /// wins; an unpinned database means the file's latest session right now.
    pub(crate) fn source_session(&self, pin: &DbPin) -> anyhow::Result<u32> {
        match pin.sesno {
            Some(sesno) => Ok(sesno),
            None => Ok(model_source::latest_source_version_of_file(
                pin.dbnum as u32,
                &pin.db_type,
                &pin.file,
            )?
            .sesno),
        }
    }

    pub(crate) fn model_target(
        &self,
        dbnum: u32,
        source_sesno: u32,
        dependency_sessions: &DependencySessions,
    ) -> anyhow::Result<ModelTarget> {
        let design_pin = self.pin(dbnum)?;
        let sessions = dependency_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let file_target = |dbnum: u32,
                           db_type: &str,
                           file: &Path,
                           session: u32|
         -> anyhow::Result<ModelFileTarget> {
            Ok(ModelFileTarget {
                dbnum,
                db_type: db_type.to_string(),
                // 记普通写法：冻结源服务的 pin 是 canonicalize 过的 `\\?\` 长路径，普通 MDB 服务的不是，
                // 同一个文件不该在回执里有两种写法（[`plain_file_path`]）。
                file: plain_file_path(file),
                session,
                // 身份是冻结锚（ADR-089 D2）：稳定文件 id + 库号 / 类型 + 会话 + 该会话两页的 sha256。此前记的是
                // 路径 + 长度 + mtime + 会话（`model_file_identity_digest`），而 E3D 每次会话都改写每个打开库的文件头，
                // mtime 一漂、摘要就变：按需显示把每个回执判过期，刚体 / 单元级的目录项核对也跟着回退（GitHub #65）。
                // 字典项会话位 0，取文件最新会话的锚。
                digest: match self.frozen_file_digests.get(&(dbnum, session)) {
                    Some(digest) => digest.clone(),
                    None => crate::data_interface::frozen_source::model_file_identity(
                        file,
                        (session != 0).then_some(session),
                    )?,
                },
            })
        };
        let design = file_target(
            design_pin.dbnum as u32,
            &design_pin.db_type,
            &design_pin.file,
            source_sesno,
        )?;
        let mut catalogue = BTreeMap::new();
        for pin in self
            .pins
            .iter()
            .filter(|pin| pin.db_type.eq_ignore_ascii_case("CATA"))
        {
            let session = sessions
                .get(&(dbnum, pin.dbnum as u32))
                .copied()
                .or(pin.sesno)
                .unwrap_or_default();
            catalogue.insert(
                pin.dbnum as u32,
                file_target(pin.dbnum as u32, &pin.db_type, &pin.file, session)?,
            );
        }
        for (&(target_dbnum, dependency_dbnum), &session) in sessions.iter() {
            if target_dbnum != dbnum {
                continue;
            }
            if catalogue.contains_key(&dependency_dbnum) {
                continue;
            }
            let Some(selected) = self.dependency_file(dbnum, dependency_dbnum) else {
                continue;
            };
            if !selected.db_type.eq_ignore_ascii_case("CATA") {
                continue;
            }
            catalogue.insert(
                dependency_dbnum,
                file_target(dependency_dbnum, &selected.db_type, &selected.path, session)?,
            );
        }
        // 字典库（DICT）也是几何的不可变输入：`build_set` 把 MDB 声明的字典库挂进 `DbSet`
        // （`7d8e88c29`），目录表达式里的 UDA 从此按字典的键求值（e3d-io `9508ac4`，
        // `( :HXYsize[2] )` 一类）——字典换一版，同一段目录程序可能求出别的数。身份按文件
        // （长度 + 修改时间）记，会话位固定 0：字典库由 `add_db` 预开、不经 `E3dDbResolver`
        // 懒开，没有谁往 `dependency_sessions` 里记它，让它跟会话走只会在两次算目标之间漂。
        for pin in self
            .pins
            .iter()
            .filter(|pin| pin.db_type.eq_ignore_ascii_case("DICT"))
        {
            catalogue.insert(
                pin.dbnum as u32,
                file_target(pin.dbnum as u32, &pin.db_type, &pin.file, 0)?,
            );
        }
        let project = self
            .locator
            .file_of(dbnum)
            .map(|(project, _)| project)
            .unwrap_or_default();
        Ok(ModelTarget {
            project,
            design,
            catalogue: catalogue.into_values().collect(),
            template_attlib_digest: model_file_identity_digest(
                &self.schema.template_dir().join("attlib.dat"),
                0,
            )?,
            // GitHub #73：指纹只有 `generator_identity` 那一份——`e3d-model:` 槽是 vendor 的构建身份（版本@提交），
            // 不再是本仓自己的版本号；水位行的库级落款写的也是同一串。
            generator_fingerprint: crate::fast_model::generator_identity::generator_fingerprint()
                .to_string(),
            tessellation_profile: "e3d-default-v1".to_string(),
        })
    }

    pub(crate) fn hydrate_published_dependencies(
        &self,
        receipt: &RootReceipt,
        dependency_sessions: &DependencySessions,
    ) -> anyhow::Result<()> {
        let Some(published) = receipt.model_target.as_ref() else {
            return Ok(());
        };
        let mut sessions = dependency_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for dependency in &published.catalogue {
            // 目标里的字典库（DICT）按文件记身份、会话位固定 0（见 `model_target`），
            // 不进依赖会话表——开它只为读一个不会用到的会话号。
            if !dependency.db_type.eq_ignore_ascii_case("CATA") {
                continue;
            }
            let key = (published.design.dbnum, dependency.dbnum);
            if sessions.contains_key(&key) {
                continue;
            }
            let Some(selected) = self.dependency_file(published.design.dbnum, dependency.dbnum)
            else {
                continue;
            };
            let mut view = DbView::open(&selected.path)?;
            if let Some(session) = view.walk_sessions()?.first() {
                sessions.insert(key, session.sesno);
            }
        }
        Ok(())
    }

    pub(crate) fn dependency_file(&self, target_dbnum: u32, dependency_dbnum: u32) -> Option<ProjectDbFile> {
        let preferred_project = self
            .locator
            .file_of(target_dbnum)
            .map(|(project, _)| project);
        select_dependency_file(
            &self.locator,
            &self.project_files,
            preferred_project.as_deref(),
            dependency_dbnum,
        )
    }

    /// Open the MDB's DESI files as one `DbSet`, pinning `target_dbnum` at
    /// `target_sesno` (`None` = the file's latest session) and every other
    /// database at its current pin.  Catalogue databases resolve lazily through
    /// `E3dDbResolver`.  The increment planner uses it for the `DbSet@S` /
    /// `DbSet@T` pair (`window_root_plan`).
    pub fn build_set(
        &self,
        target_dbnum: u32,
        target_sesno: Option<u32>,
    ) -> anyhow::Result<Arc<DbSet>> {
        self.build_set_with_peers(target_dbnum, target_sesno)
            .map(|(set, _)| set)
    }

    pub(crate) fn build_set_with_peers(
        &self,
        target_dbnum: u32,
        target_sesno: Option<u32>,
    ) -> anyhow::Result<(Arc<DbSet>, PeerSessions)> {
        // 只拒目标会话。其它 pin 不扫：DICT 哨兵可以合法带会话 0，当前 MDB pin 则是 None。
        anyhow::ensure!(
            target_sesno != Some(0),
            "build_set 拒绝打开会话 0（dbnum={target_dbnum}）：E3D 文件会话从 1 起算，Some(0) 多半是未盖水位误传"
        );
        let preferred_project = self
            .locator
            .file_of(target_dbnum)
            .map(|(project, _)| project);
        let set = DbSet::with_attlib_file_and_resolver(
            self.schema.template_dir().join("attlib.dat"),
            Box::new(E3dDbResolver {
                locator: self.locator.clone(),
                project_files: self.project_files.clone(),
                mdb_dbnums: self.mdb_dbnums.clone(),
                target_dbnum,
                preferred_project,
                template_dir: self.schema.template_dir().to_path_buf(),
                sessions: self.dependency_sessions.clone(),
            }),
        )?;
        // 池级元素缓存（[`crate::options::model_element_cache`]，**默认开**）。
        // `DbSet::element` 每次造新句柄，于是 owner 链上溯与目录链走查会把同一批祖先、
        // 同一批目录件反复查索引反复解析（AMS 7999 实测：15,968 个元素跑出 537 万次点查、
        // 264 s，占生成 CPU 的 85%；开着之后生成 71.0 → 3.84 s）。关掉只是慢回去，
        // 落下去的行逐字不变——它换的是内存（7997 峰值 768 MB → 1.55 GB），所以留了关位。
        // 元素数上限（[`crate::options::model_element_cache_max_entries`]，d-149，
        // 默认 200,000；**写 0 才是不限**）：
        // 满了整张清、下一次读再从文件装——产物仍逐字不变，只是清空之后那一小段重新变冷。
        let set = if crate::options::model_element_cache() {
            set.with_element_cache_limit(crate::options::model_element_cache_max_entries())
        } else {
            set
        };
        // 字典库的 UDA 定义（`:HXYsize` 一类）。系统属性来自 attlib 与 `*vir.dat`，
        // 项目属性不在那儿——名字 → 键那张表在 MDB 声明的 DICT 库里，名单只能由这一层给，
        // `DbSet` 自己不去找（见 `DbSet::with_uda_catalog`）。
        let set = match self.uda.clone() {
            Some(catalog) => set.with_uda_catalog(catalog),
            None => set,
        };
        let set = Arc::new(set);
        // 先把 ~28 个成员 pin 解析成 `DbFilePin`（纯内存），再并发 `add_db`：
        // `OpenDb::open` 的远端开库是大头且不碰共享态，`dbs` 写锁只罩住登记那一下。
        // MDB 成员 dbnum 唯一，并发登记不存在「同号后写覆盖」的顺序问题。
        // CATA identity belongs to the project-aware locator.  Preloading a
        // watermark path here can shadow the resolver with a same-dbnum file
        // from another project (for example APS7600 vs ZDJ7600).
        let mut opened_peers: BTreeMap<u32, u32> = BTreeMap::new();
        let pins_to_open = self
            .pins
            .iter()
            .filter(|pin| !pin.db_type.eq_ignore_ascii_case("CATA"))
            .map(|pin| {
                let sesno = if pin.dbnum == target_dbnum as i32 {
                    target_sesno
                } else if pin.sesno.is_some() {
                    pin.sesno
                } else if pin.dbnum > 0 {
                    let live = crate::data_interface::model_source::latest_source_version_of_file(
                        pin.dbnum as u32,
                        &pin.db_type,
                        &pin.file,
                    )
                    .ok()
                    .map(|version| version.sesno)
                    .filter(|&s| s > 0);
                    if let Some(s) = live {
                        opened_peers.insert(pin.dbnum as u32, s);
                    }
                    live
                } else {
                    None
                };
                anyhow::Ok(DbFilePin {
                    file: pin.file.clone(),
                    template: template_file_for(self.schema.template_dir(), &pin.db_type)?,
                    db_type: Some(pin.db_type.clone()),
                    sesno,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        // 开库走专用池（与 [`Self::build_topology_set`] 同一份），不占 rayon 全局池：
        // 全局池上的 `into_par_iter` 会与生成、模型面其它 rayon 任务抢线程，一次窗口规划
        // 把 ~28 个远端开库摊在全局池上，等于把整条流水线一起拖住（GitHub #159）。
        use rayon::prelude::*;
        shadowed_header_pool().install(|| {
            pins_to_open
                .into_par_iter()
                .map(|pin| set.add_db(pin))
                .collect::<Result<Vec<_>, _>>()
        })?;
        if !opened_peers.is_empty() {
            let mut guard = self
                .peer_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (&peer_dbnum, &sesno) in &opened_peers {
                guard.insert((target_dbnum, peer_dbnum), sesno);
            }
        }
        Ok((set, Arc::new(opened_peers)))
    }

    /// Build one shared `DbSet` containing every pinned DESI database for
    /// `room_topology::load_room_groups_from_files` so cache-missed files open
    /// the DESI inputs once instead of reopening every MDB file per DESI.
    pub(crate) fn build_topology_set(&self) -> anyhow::Result<Arc<DbSet>> {
        let set = DbSet::with_attlib_file_and_resolver(
            self.schema.template_dir().join("attlib.dat"),
            Box::new(E3dDbResolver {
                locator: self.locator.clone(),
                project_files: self.project_files.clone(),
                mdb_dbnums: self.mdb_dbnums.clone(),
                target_dbnum: 0,
                preferred_project: None,
                template_dir: self.schema.template_dir().to_path_buf(),
                sessions: self.dependency_sessions.clone(),
            }),
        )?;
        let set = if crate::options::model_element_cache() {
            set.with_element_cache_limit(crate::options::model_element_cache_max_entries())
        } else {
            set
        };
        let set = Arc::new(set);
        let pins_to_open = self
            .pins
            .iter()
            .filter(|pin| pin.db_type.eq_ignore_ascii_case("DESI"))
            .map(|pin| {
                anyhow::Ok(DbFilePin {
                    file: pin.file.clone(),
                    template: template_file_for(self.schema.template_dir(), &pin.db_type)?,
                    db_type: Some(pin.db_type.clone()),
                    sesno: pin.sesno,
                })
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        use rayon::prelude::*;
        shadowed_header_pool().install(|| {
            pins_to_open
                .into_par_iter()
                .map(|pin| set.add_db(pin))
                .collect::<Result<Vec<_>, _>>()
        })?;
        Ok(set)
    }
}

/// Lightweight hash planner for `room_resident::preload_panel_projection`:
/// computes the exact same SHA-256 hash as
/// [`E3dModelService::initialization_target_hash`] from frozen tokens and
/// `DICT` identities without constructing `E3dModelService` or opening
/// unrelated MDB files when `room-input-cache` hits.
pub(crate) struct InitializationTargetPlanner {
    pub(crate) base_pins: Vec<DbPin>,
    pub(crate) base_locator: InMemoryCataLocator,
    pub(crate) template_attlib_digest: String,
    pub(crate) generator_fingerprint: String,
    pub(crate) tessellation_profile: String,
    pub(crate) cata_targets: BTreeMap<u32, ModelFileTarget>,
    pub(crate) dict_targets: BTreeMap<u32, ModelFileTarget>,
}

impl InitializationTargetPlanner {
    pub(crate) fn prepare(
        model_target_tokens: &[String],
        dict_identities: &HashMap<u32, String>,
    ) -> anyhow::Result<Self> {
        let option = aios_core::get_db_option();
        let (pins, files, _, _, _) = build_base_mdb_sources_from_membership(option)?;
        let base_pins: Vec<DbPin> = pins
            .into_iter()
            .filter(|pin| !pin.db_type.eq_ignore_ascii_case("CATA"))
            .collect();
        let base_locator = InMemoryCataLocator::from_parts(HashMap::new(), files);
        let schema = DirectSchema::shared()?;
        Self::from_parts(
            base_pins,
            base_locator,
            schema.template_dir(),
            model_target_tokens,
            dict_identities,
        )
    }

    pub(crate) fn from_parts(
        mut base_pins: Vec<DbPin>,
        base_locator: InMemoryCataLocator,
        template_dir: &Path,
        model_target_tokens: &[String],
        dict_identities: &HashMap<u32, String>,
    ) -> anyhow::Result<Self> {
        use crate::data_interface::frozen_source::FrozenSource;
        let template_attlib_digest =
            model_file_identity_digest(&template_dir.join("attlib.dat"), 0)?;
        let generator_fingerprint =
            crate::fast_model::generator_identity::generator_fingerprint().to_string();
        let tessellation_profile = "e3d-default-v1".to_string();
        let mut cata_targets = BTreeMap::new();
        let mut zero_session_digests = HashMap::new();
        for token in model_target_tokens {
            let frozen = FrozenSource::from_commit_token_json(token)?;
            let dbnum = frozen.dbnum() as u32;
            let sesno = frozen.target_sesno();
            let _ = base_locator
                .file_of(dbnum)
                .context("frozen dependency is no longer in MDB")?;
            let token_digest = hex::encode(Sha256::digest(token.as_bytes()));
            if sesno == 0 {
                zero_session_digests.insert(dbnum, token_digest.clone());
            }
            if frozen.db_type().eq_ignore_ascii_case("CATA") {
                cata_targets.insert(
                    dbnum,
                    ModelFileTarget {
                        dbnum,
                        db_type: frozen.db_type().to_string(),
                        file: plain_file_path(frozen.path()),
                        session: sesno,
                        digest: token_digest,
                    },
                );
            }
            if let Some(pin) = base_pins.iter_mut().find(|p| p.dbnum == frozen.dbnum()) {
                pin.file = frozen.path().to_path_buf();
                pin.sesno = Some(sesno);
            }
        }
        let mut dict_targets = BTreeMap::new();
        for pin in base_pins
            .iter()
            .filter(|pin| pin.db_type.eq_ignore_ascii_case("DICT"))
        {
            let dbnum = pin.dbnum as u32;
            let digest = if let Some(digest) = zero_session_digests.get(&dbnum) {
                digest.clone()
            } else if let Some(digest) = dict_identities.get(&dbnum) {
                digest.clone()
            } else {
                crate::data_interface::frozen_source::model_file_identity(&pin.file, None)?
            };
            dict_targets.insert(
                dbnum,
                ModelFileTarget {
                    dbnum,
                    db_type: pin.db_type.clone(),
                    file: plain_file_path(&pin.file),
                    session: 0,
                    digest,
                },
            );
        }
        Ok(Self {
            base_pins,
            base_locator,
            template_attlib_digest,
            generator_fingerprint,
            tessellation_profile,
            cata_targets,
            dict_targets,
        })
    }

    pub(crate) fn target_hash(
        &self,
        source: &crate::data_interface::frozen_source::FrozenSource,
        source_token: &str,
    ) -> anyhow::Result<String> {
        let dbnum = source.dbnum() as u32;
        let design_pin = self
            .base_pins
            .iter()
            .find(|pin| pin.dbnum == source.dbnum())
            .with_context(|| format!("current MDB has no source file for dbnum {dbnum}"))?;
        anyhow::ensure!(
            design_pin.db_type.eq_ignore_ascii_case(source.db_type()),
            "frozen source type {} differs from MDB pin {}",
            source.db_type(),
            design_pin.db_type
        );
        let (project, _) = self
            .base_locator
            .file_of(dbnum)
            .context("frozen dependency is no longer in MDB")?;
        let design = ModelFileTarget {
            dbnum,
            db_type: design_pin.db_type.clone(),
            file: plain_file_path(source.path()),
            session: source.target_sesno(),
            digest: hex::encode(Sha256::digest(source_token.as_bytes())),
        };
        let mut catalogue = self.cata_targets.clone();
        for (dbnum, target) in &self.dict_targets {
            catalogue.insert(*dbnum, target.clone());
        }
        let target = ModelTarget {
            project,
            design,
            catalogue: catalogue.into_values().collect(),
            template_attlib_digest: self.template_attlib_digest.clone(),
            generator_fingerprint: self.generator_fingerprint.clone(),
            tessellation_profile: self.tessellation_profile.clone(),
        };
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(&Some(
            target,
        ))?)))
    }
}

/// Shared round-level verified initialization inventory: verifies shared
/// dependencies (`CATA`/`DICT`/non-DESI) once concurrently and lets each
/// missing-cache room file construct an [`E3dModelService`] without reopening
/// all dependencies per file.
pub(crate) struct VerifiedInitializationInventory {
    pub(crate) uda: Option<Arc<e3d_io::uda_catalog::UdaCatalog>>,
    pub(crate) base_pins: Vec<DbPin>,
    pub(crate) base_locator: InMemoryCataLocator,
    pub(crate) mdb_dbnums: MdbMemberDbnums,
    pub(crate) mesh_dir: PathBuf,
    pub(crate) dependencies: Vec<String>,
    pub(crate) verified_deps: HashMap<String, (crate::data_interface::frozen_source::FrozenSource, String)>,
}

impl VerifiedInitializationInventory {
    pub(crate) async fn prepare(dependencies: &[String]) -> anyhow::Result<Self> {
        use crate::data_interface::frozen_source::FrozenSource;
        let mut unique_tokens = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for token in dependencies {
            if seen.insert(token.clone()) {
                unique_tokens.push(token.clone());
            }
        }
        let verify_tasks = unique_tokens.into_iter().map(|token| {
            crate::data_interface::increment_manager::remote_io(move || {
                let frozen = FrozenSource::from_commit_token_json(&token)?.reopen_verified()?;
                let digest = hex::encode(Sha256::digest(frozen.commit_token_json()?.as_bytes()));
                Ok::<_, anyhow::Error>((token, frozen, digest))
            })
        });
        let (verified_list, base_service) = futures::future::try_join(
            futures::future::try_join_all(verify_tasks),
            E3dModelService::from_current(),
        )
        .await?;
        let verified_deps = verified_list
            .into_iter()
            .map(|(token, frozen, digest)| (token, (frozen, digest)))
            .collect();
        Ok(Self {
            uda: base_service.uda,
            base_pins: base_service.pins,
            base_locator: base_service.locator,
            mdb_dbnums: base_service.mdb_dbnums,
            mesh_dir: base_service.mesh_dir,
            dependencies: dependencies.to_vec(),
            verified_deps,
        })
    }

    pub(crate) async fn service_for_source(
        &self,
        source: &crate::data_interface::frozen_source::FrozenSource,
    ) -> anyhow::Result<E3dModelService> {
        let source_token = source.commit_token_json()?;
        let verified_source = match self.verified_deps.get(&source_token) {
            Some((verified, _)) => verified.clone(),
            None => {
                let owned = source.clone();
                crate::data_interface::increment_manager::remote_io(move || owned.reopen_verified())
                    .await?
            }
        };
        let schema = tokio::task::spawn_blocking(DirectSchema::shared)
            .await
            .context("DirectSchema::shared task failed")??;
        let mut service = E3dModelService {
            schema,
            pins: self.base_pins.clone(),
            locator: self.base_locator.clone(),
            project_files: Arc::new(HashMap::new()),
            mdb_dbnums: self.mdb_dbnums.clone(),
            dependency_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            peer_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            mesh_dir: self.mesh_dir.clone(),
            generation_identity: None,
            frozen_file_digests: BTreeMap::new(),
            uda: self.uda.clone(),
        };
        E3dModelService::apply_frozen_source_pin(&mut service, &verified_source)?;
        let mut verified_map = self.verified_deps.clone();
        verified_map.entry(source_token.clone()).or_insert_with(|| {
            let digest = hex::encode(Sha256::digest(source_token.as_bytes()));
            (verified_source.clone(), digest)
        });
        E3dModelService::apply_initialization_dependencies(
            service,
            &verified_source,
            &source_token,
            &self.dependencies,
            &verified_map,
        )
    }
}

/// Resolve the configured MDB once into the source pins and dependency locator
/// used by both current and historical generation.  Current projection replaces
/// the returned pins with watermark-pinned DESI pins, while historical generation
/// keeps these paths and selects a session per request.
/// 当前 MDB 声明的字典库合成的一份 UDA 定义表，按 `CURD` 序合并。
///
/// 名单走 [`mdb_membership::MdbMembership::dictionary_paths`]，不扫项目目录：MDB 是跨项目的，
/// `AvevaMarineSample /ALL` 声明的六个字典库有四个在 `AvevaCatalogue` 与 `SCB` 底下，
/// 猜错不报错，而少一个字典库跟「这个 UDA 没值」长得一模一样。
///
/// 读不出来**不拦生成**：几何目前一格都不靠 UDA，为一份读不开的字典库把整轮生成判死
/// 是更坏的交换。但它也不能没声音——问题原样进 `log::warn!`。
pub(crate) fn current_uda_catalog() -> Option<Arc<e3d_io::uda_catalog::UdaCatalog>> {
    let option = aios_core::get_db_option();
    let membership = mdb_membership::get(&option.project_name, &option.mdb_name)
        .map(Ok)
        .unwrap_or_else(|| {
            mdb_membership::resolve(option, &option.project_name, &option.mdb_name).map(Arc::new)
        });
    let catalog = membership.and_then(|membership| {
        let schema = DirectSchema::shared()?;
        crate::data_interface::uda_catalog_provider::UdaCatalogProvider::shared(&membership, schema)
            .get()
    });
    match catalog {
        Ok(catalog) => Some(catalog),
        Err(error) => {
            log::warn!("模型生成拿不到字典库的 UDA 定义，本轮按「没有 UDA」读：{error:#}");
            None
        }
    }
}

/// 当前 MDB 的成员库号全集，给 [`E3dDbResolver`] 判断「引用指到的库在不在 MDB 里」。
///
/// 成员 = CURD 声明的库——**有没有绑到文件都算**，声明了没文件是部署问题，不是「不在 MDB 里」——加上已收下的
/// 补充成员（ADR-095），再加上 `extra_element_dbnums` 配置里写的每一个号：写了却没收下（没文件、类型不对）
/// 同样是配置问题。
///
/// `None` = 说不出全集：声明里有条目没能落成成员（[`mdb_membership::MdbMembership::declaration_complete`]），
/// 清单可能少库，「不在清单里」就不等于「不在 MDB 里」。这时一律按不知道处理，引用到解析不出的库照旧报错。
pub(crate) fn mdb_member_dbnums(
    membership: &mdb_membership::MdbMembership,
    configured_extras: &[u32],
) -> MdbMemberDbnums {
    membership.declaration_complete().then(|| {
        Arc::new(
            membership
                .model_databases()
                .map(|db| db.dbnum)
                .chain(configured_extras.iter().copied())
                .collect(),
        )
    })
}

pub(crate) static SHADOWED_HEADER_CACHE: once_cell::sync::Lazy<
    dashmap::DashMap<
        PathBuf,
        (
            u64,
            Option<std::time::SystemTime>,
            Option<crate::data_interface::db_file_header::DbFileHeader>,
        ),
    >,
> = once_cell::sync::Lazy::new(dashmap::DashMap::new);

pub(crate) fn shadowed_header_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("AIOS_REMOTE_IO_PERMITS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(16)
            .clamp(1, 32);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("shadowed-hdr-{index}"))
            .build()
            .expect("build shadowed header thread pool")
    })
}

pub(crate) fn read_shadowed_header_cached_with_hit(
    shadowed: &Path,
) -> (
    Option<crate::data_interface::db_file_header::DbFileHeader>,
    bool,
) {
    let Ok(meta) = std::fs::metadata(shadowed) else {
        SHADOWED_HEADER_CACHE.remove(shadowed);
        return (None, false);
    };
    let len = meta.len();
    let modified = meta.modified().ok();
    if let Some(hit) = SHADOWED_HEADER_CACHE.get(shadowed)
        && hit.0 == len
        && hit.1 == modified
    {
        return (hit.2.clone(), true);
    }
    let header = crate::data_interface::db_file_header::DbFileHeader::read(shadowed).ok();
    SHADOWED_HEADER_CACHE.insert(shadowed.to_path_buf(), (len, modified, header.clone()));
    (header, false)
}

pub(crate) fn read_shadowed_headers_parallel(
    paths: &[PathBuf],
) -> HashMap<PathBuf, Option<crate::data_interface::db_file_header::DbFileHeader>> {
    if paths.is_empty() {
        return HashMap::new();
    }
    use rayon::prelude::*;
    shadowed_header_pool().install(|| {
        paths
            .par_iter()
            .map(|path| (path.clone(), read_shadowed_header_cached_with_hit(path).0))
            .collect()
    })
}

pub(crate) fn build_base_mdb_sources_from_membership(
    option: &aios_core::options::DbOption,
) -> anyhow::Result<(
    Vec<DbPin>,
    HashMap<u32, (String, String, PathBuf)>,
    HashMap<(String, u32), ProjectDbFile>,
    MdbMemberDbnums,
    Arc<mdb_membership::MdbMembership>,
)> {
    let project = option.project_name.clone();
    let mdb = option.mdb_name.clone();
    let membership = mdb_membership::get(&project, &mdb)
        .map(Ok)
        .unwrap_or_else(|| {
            mdb_membership::resolve(option, &project, &mdb).map(std::sync::Arc::new)
        })?;
    // 成员清单与下面的文件清单出自同一份 membership：两边不会一个新一个旧。
    let mdb_dbnums = mdb_member_dbnums(&membership, &crate::options::extra_element_dbnums());
    if mdb_dbnums.is_none() {
        log::warn!(
            "MDB {mdb} 的声明没读全（有条目没能落成成员），分不出哪些库号不在 MDB 里：\
             模型生成里引用到解析不出的库照旧一律报错"
        );
    }
    let mut files = HashMap::new();
    let mut project_files = HashMap::new();
    let mut pins = Vec::new();
    // 补充成员（ADR-095）与 CURD 声明同一口径进模型面：解根、钉文件、开库都认它。
    for item in membership.model_databases() {
        let Some(path) = item.path.clone() else {
            continue;
        };
        let Some(db_type) = styp_name(item.styp) else {
            continue;
        };
        let source_project = item.project.clone().unwrap_or_else(|| project.clone());
        project_files
            .entry(project_db_key(&source_project, item.dbnum))
            .or_insert_with(|| ProjectDbFile {
                db_type: db_type.to_string(),
                project: source_project.clone(),
                path: path.clone(),
            });
        files.insert(
            item.dbnum,
            (db_type.to_string(), source_project, path.clone()),
        );
        pins.push(DbPin {
            dbnum: item.dbnum as i32,
            db_type: db_type.to_string(),
            file: path,
            sesno: None,
        });
    }
    Ok((pins, files, project_files, mdb_dbnums, membership))
}

pub(crate) fn build_base_mdb_sources(
    option: &aios_core::options::DbOption,
) -> anyhow::Result<(
    Vec<DbPin>,
    HashMap<u32, (String, String, PathBuf)>,
    HashMap<(String, u32), ProjectDbFile>,
    MdbMemberDbnums,
    Arc<mdb_membership::MdbMembership>,
)> {
    let watch_dirs = crate::data_interface::mdb_closure::latest_for(option).watch_dir_plan();
    crate::data_interface::project_paths::record_watch_dir_owners(&watch_dirs);
    build_base_mdb_sources_from_membership(option)
}

pub(crate) fn merge_shadowed_project_files(
    project_files: &mut HashMap<(String, u32), ProjectDbFile>,
    membership: &mdb_membership::MdbMembership,
    shadowed_headers: &HashMap<
        PathBuf,
        Option<crate::data_interface::db_file_header::DbFileHeader>,
    >,
    mut project_of: impl FnMut(&Path) -> Option<String>,
) {
    for item in membership.model_databases() {
        if item.path.is_none() {
            continue;
        }
        let Some(db_type) = styp_name(item.styp) else {
            continue;
        };
        for shadowed in &item.shadowed {
            let Some(Some(header)) = shadowed_headers.get(shadowed) else {
                continue;
            };
            if header.dbnum != item.dbnum as i32 || !header.db_type.eq_ignore_ascii_case(db_type) {
                continue;
            }
            let Some(shadowed_project) = project_of(shadowed) else {
                continue;
            };
            project_files
                .entry(project_db_key(&shadowed_project, item.dbnum))
                .or_insert_with(|| ProjectDbFile {
                    db_type: header.db_type.clone(),
                    project: shadowed_project,
                    path: shadowed.clone(),
                });
        }
    }
}

pub(crate) fn current_mdb_source_inventory() -> anyhow::Result<(
    Vec<DbPin>,
    InMemoryCataLocator,
    ProjectDbFiles,
    MdbMemberDbnums,
)> {
    let option = aios_core::get_db_option();
    // 与下面成员清单的 `get()` 同一口径：拿最近一次权威解析（startup / SYST 刷新 /
    // 重挂 / 兜底都会刷新 `latest` 缓存）的监控目录计划。这里不是重做时刻，
    // `plan_watch_dirs` 会把搜索根真扫一遍——探针路径上每任务一次的远程 IO。
    let watch_dirs = crate::data_interface::mdb_closure::latest_for(option).watch_dir_plan();
    crate::data_interface::project_paths::record_watch_dir_owners(&watch_dirs);
    let (pins, files, mut project_files, mdb_dbnums, membership) =
        build_base_mdb_sources_from_membership(option)?;

    let mut seen_shadowed = std::collections::HashSet::new();
    let unique_shadowed: Vec<PathBuf> = membership
        .model_databases()
        .filter(|item| item.path.is_some() && styp_name(item.styp).is_some())
        .flat_map(|item| item.shadowed.iter())
        .filter(|path| seen_shadowed.insert((*path).clone()))
        .cloned()
        .collect();
    let shadowed_headers = read_shadowed_headers_parallel(&unique_shadowed);
    merge_shadowed_project_files(
        &mut project_files,
        &membership,
        &shadowed_headers,
        crate::data_interface::project_paths::project_of_path,
    );

    Ok((
        pins,
        InMemoryCataLocator::from_parts(HashMap::new(), files),
        Arc::new(project_files),
        mdb_dbnums,
    ))
}

pub(crate) fn current_mdb_sources() -> anyhow::Result<(Vec<DbPin>, InMemoryCataLocator)> {
    let (pins, files, _, _, _) = build_base_mdb_sources(aios_core::get_db_option())?;
    Ok((pins, InMemoryCataLocator::from_parts(HashMap::new(), files)))
}

/// [`E3dModelService::design_sources`] 的纯核：MDB 的设计成员，各带生成此刻读的会话
/// （`session` 即 `source_session`：钉住的照钉、没钉的问文件最新）；问不出的交 `None`，不中断。
pub(crate) fn design_members(
    pins: &[DbPin],
    session: impl Fn(&DbPin) -> anyhow::Result<u32> + Sync,
) -> Vec<(u32, PathBuf, Option<u32>)> {
    // 会话解析要逐成员开库文件问最新会话：远端共享上一轮实测 ~2s/成员串行。
    // `par_iter` 的 collect 保持 pins 顺序，产物与串行版逐字一致。
    //
    // 问不出的成员交 `None`（调用方按「文件最新」自己开，开不了再记 `unreadable_dbs`），
    // 但**必须点名**：过去这里 `.ok()` 把原因整个丢掉，现场只看得见「这个库没参与反查」，
    // 看不出是文件被占、不在盘上还是会话头读挂（GitHub #159）。每个失败成员报一次，
    // 同一库同一条原因只报一次（逐库循环里会反复进来）。
    use rayon::prelude::*;
    pins.par_iter()
        .filter(|pin| pin.db_type.eq_ignore_ascii_case("DESI"))
        .map(|pin| {
            let resolved = session(pin);
            if let Err(error) = &resolved {
                warn_design_member_session_once(pin.dbnum as u32, &pin.file, error);
            }
            (pin.dbnum as u32, pin.file.clone(), resolved.ok())
        })
        .collect()
}

/// `design_members` 里某个成员问不出会话时的告警，按 `(dbnum, 文件)` 去重。
///
/// `log::warn!` + `eprintln!` 双打：只有 log 的话现场控制台看不见（与
/// [`crate::data_interface::project_paths::warn_unattributed_once`] 同一条纪律）。
pub(crate) fn warn_design_member_session_once(dbnum: u32, file: &Path, error: &anyhow::Error) {
    static WARNED: OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    let warned = WARNED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()));
    let Ok(mut warned) = warned.lock() else {
        return;
    };
    let key = format!(
        "{dbnum}:{}",
        crate::data_interface::project_paths::path_key(file)
    );
    if !warned.insert(key) {
        return;
    }
    let msg = format!(
        "警告：dbnum={dbnum} 的库文件问不出最新会话（{}）: {error:#}——这个库不参与本次反查，\
         它的引用者可能被漏掉（同库同一条只报一次）",
        file.display()
    );
    log::warn!("{msg}");
    eprintln!("{msg}");
}

/// 目录文件的选法（GitHub #47）：生成读哪一份、MDB 声明的是哪一份。与 [`E3dDbResolver`] 同一张 locator、
/// 同一份项目副本表、同一个函数（[`select_dependency_file`]），只是不开库、不读 schema。
///
/// 同一个 CATA 库号在闭包里有几份文件时，设计库所在项目里那份才是它的模型真读的（AMS `/ALL` 实测：ACP 的
/// 设计库读 `acp7000`、AMS 的读 `ams7355`，MDB 声明的却是 `ams7000` / `aps7355`）。目录版本核对拿它比会话、
/// 在它上面收窗、给它盖落款——不拿 MDB 声明那份去比别的文件记下的会话号。
pub(crate) struct CatalogueFileChoice {
    pub(crate) locator: InMemoryCataLocator,
    pub(crate) project_files: ProjectDbFiles,
}

impl CatalogueFileChoice {
    pub(crate) fn current() -> anyhow::Result<Self> {
        let (_, locator, project_files, _) = current_mdb_source_inventory()?;
        Ok(Self {
            locator,
            project_files,
        })
    }

    #[cfg(test)]
    pub(crate) fn from_parts(locator: InMemoryCataLocator, project_files: ProjectDbFiles) -> Self {
        Self {
            locator,
            project_files,
        }
    }

    /// 设计库 `design_dbnum` 生成时目录库 `catalogue_dbnum` 读的那份文件；`None` = 生成也解不出它
    /// （MDB 没声明——resolver 只认 MDB 声明的库，GitHub #46）。
    pub(crate) fn for_library(&self, design_dbnum: u32, catalogue_dbnum: u32) -> Option<PathBuf> {
        let preferred_project = self
            .locator
            .file_of(design_dbnum)
            .map(|(project, _)| project);
        select_dependency_file(
            &self.locator,
            &self.project_files,
            preferred_project.as_deref(),
            catalogue_dbnum,
        )
        .map(|file| file.path)
    }

    /// MDB 声明的那份。
    pub(crate) fn declared(&self, dbnum: u32) -> Option<PathBuf> {
        self.locator.file_of(dbnum).map(|(_, path)| path)
    }
}

pub(crate) fn styp_name(value: i64) -> Option<&'static str> {
    match value {
        1 => Some("DESI"),
        2 => Some("CATA"),
        4 => Some("PROP"),
        6 => Some("ISOD"),
        7 => Some("PADD"),
        8 => Some("DICT"),
        9 => Some("ENGI"),
        14 => Some("SCHE"),
        _ => None,
    }
}

/// The requested root itself is absent from the generator's pinned source.
/// A missing catalogue/owner dependency is deliberately not this outcome.
#[derive(Debug)]
pub(crate) struct GenerationRootMissing {
    pub root: RefNo,
    pub dbnum: u32,
    pub source_sesno: u32,
    pub(crate) source: anyhow::Error,
}

impl std::fmt::Display for GenerationRootMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "generation root {} is absent from db {} session {}",
            self.root, self.dbnum, self.source_sesno
        )
    }
}
impl std::error::Error for GenerationRootMissing {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

pub(crate) fn classify_required_root_error(root: RefNo, error: anyhow::Error) -> anyhow::Error {
    let absent = error.chain().find_map(|cause| {
        match cause.downcast_ref::<e3d_io::db_element::DbElementError>() {
            Some(e3d_io::db_element::DbElementError::NotFound { refno, dbno, sesno })
                if *refno == root =>
            {
                Some((*dbno, *sesno))
            }
            _ => None,
        }
    });
    if let Some((dbnum, source_sesno)) = absent {
        return GenerationRootMissing {
            root,
            dbnum,
            source_sesno,
            source: error,
        }
        .into();
    }
    error
}

pub(crate) fn generate_snapshot_from_set(
    set: &Arc<DbSet>,
    index: &SourceIndex,
    root: RefNo,
    cache: &mut CatalogueMeshCache,
) -> anyhow::Result<GeneratedSnapshot> {
    let outcome = generate_subtree_with_cache(set.element(root), cache)
        .with_context(|| format!("generate root {root}"))?;
    Ok(GeneratedSnapshot {
        elements: outcome.elements,
        owners: Arc::clone(&index.owners),
        report: outcome.report,
        visited: outcome.visited,
        point_sets: outcome.point_sets,
        marks: outcome.marks,
    })
}

/// 与 [`generate_snapshot_from_set`] 相同，但 DFS 走 [`generate_subtree_with_hooks`]：钩子叫停时返回
/// [`RealtimeComputeError::Stopped`]；读库失败照旧包成 `generate root …` 上下文。
pub(crate) fn generate_snapshot_from_set_with_hooks(
    set: &Arc<DbSet>,
    index: &SourceIndex,
    root: RefNo,
    cache: &mut CatalogueMeshCache,
    hooks: &dyn GenerationHooks,
) -> Result<GeneratedSnapshot, RealtimeComputeError> {
    let outcome = match generate_subtree_with_hooks(set.element(root), cache, hooks) {
        Ok(outcome) => outcome,
        Err(GenerationStopped::Hook { stop, visited }) => {
            return Err(RealtimeComputeError::Stopped { stop, visited });
        }
        Err(GenerationStopped::Failed(error)) => {
            return Err(anyhow::Error::new(error)
                .context(format!("generate root {root}"))
                .into());
        }
    };
    Ok(GeneratedSnapshot {
        elements: outcome.elements,
        owners: Arc::clone(&index.owners),
        report: outcome.report,
        visited: outcome.visited,
        point_sets: outcome.point_sets,
        marks: outcome.marks,
    })
}

/// 单根快照的求值本体：Legacy 快照源（空钩子、当前模型输入、外面套 `db_generation_lock`）与
/// 实时计算源（历史钩子、历史输入缓存、不拿锁）共用这一段，两路求值代码一致（Requirement 6.15）。
///
/// 根不在那一会话的元素索引里，在求几何**之前**以 [`SnapshotSourceError::RootNotInSession`] 退出。
pub(crate) fn compute_snapshot_source(
    input: &GenerationInput,
    dbnum: u32,
    root: RefNo,
    source_sesno: u32,
    failure_policy: GeometryFailurePolicy,
    hooks: &dyn GenerationHooks,
) -> Result<GeneratedSnapshot, RealtimeComputeError> {
    if !input.index.owners.contains_key(&(root.word0, root.word1)) {
        return Err(anyhow::Error::from(SnapshotSourceError::RootNotInSession {
            root,
            dbnum,
            sesno: source_sesno,
        })
        .into());
    }
    let mut cache = CatalogueMeshCache::default();
    let snapshot =
        generate_snapshot_from_set_with_hooks(&input.set, &input.index, root, &mut cache, hooks)?;
    if !snapshot.report.failed.is_empty()
        && matches!(failure_policy, GeometryFailurePolicy::Required)
    {
        return Err(anyhow::anyhow!(
            "e3d-model root {root} has {} failed element(s)",
            snapshot.report.failed.len()
        )
        .into());
    }
    Ok(snapshot)
}

/// One evaluated element, reduced to what publication actually needs.
///
/// Triangulation, the SHA-256 content id and the mesh file write all happen
/// while building this, so the `Manifold` — a world-space f64 CSG solid, the
/// fattest representation on the chain — dies where it was computed instead of
/// riding into the serial publication step.  What is left is a mesh id, two
/// boxes and the element's own metadata.

#[cfg(test)]
mod tests;
