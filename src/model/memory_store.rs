//! 模型生成的进程内投影存储。
//! `e3d-model` 生成出来的几何过去直接拼成 SurrealDB 发布事务写进 `SUL_DB`。现在生成
//! 只写这里：一张按投影域分区的进程内记录表。**落库是另一层适配器
//! 携带原来分散在 `inst_relate` / `tubi_relate` / `inst_info` / `aabb` / `trans` 五张表里的
//!   `DELETE pe:⟨branch⟩->tubi_relate`；这里是 `ProjectionCommit::tube_branch_resets`。
//! - **根回执**（`RootReceipt`）。原来是 `gen_root` 行上的 `published_model_target` /
//!   `gen_root` 的 revision CAS 没有跟过来：那把锁护的是多个进程抢同一个库行，进程内投影

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
use e3d_model::primitive_instance::PrimitiveMeshKey;
use glam::DMat4;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::bench_probe::Histogram;
use crate::model::types::{
    LineKind, ModelFileTarget, ModelTarget, PersistMedium, is_negative_noun, transform_value,
};

/// 删除方法（[`ModelMemoryStore::retire_roots`]、[`ModelMemoryStore::clear_dbnum`]）要的凭证。
/// 凭证只许删除入口 `runtime_exec::projection_removal` 发：锁序、墓碑与「先发删除再退役」都在那里定。
/// 类型住在存储这边是因为存储不能反过来认识上层；编译器因此拦不住别处调 [`RemovalAuthority::issue`]，
/// 改由守卫 `only_the_removal_entry_issues_the_authority` 拦。
#[derive(Debug)]
pub(crate) struct RemovalAuthority(());

impl RemovalAuthority {
    /// 只给删除入口用，别处调会被上面那条守卫拦下。
    pub(crate) fn issue() -> Self {
        Self(())
    }

    /// 存储自己的单测直接调删除方法时用。
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self(())
    }
}

/// 一条记录落在哪个投影域里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionScope<'a> {
    /// 生产投影：Plant UI 当前看到的那一份。
    Current,
    /// 一次按需历史快照，键是 `<refno>@<sesno>`。
    Historical(&'a str),
}

impl ProjectionScope<'_> {
    fn lock_lane(self) -> LockLane {
        match self {
            Self::Current => LockLane::Current,
            Self::Historical(_) => LockLane::Historical,
        }
    }

    fn key(self) -> ScopeKey {
        match self {
            Self::Current => ScopeKey::Current,
            Self::Historical(snapshot) => ScopeKey::Historical(snapshot.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum ScopeKey {
    Current,
    Historical(String),
}

/// 一条几何记录用的是独享烘焙网格还是共享标准图元。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ProjectedShape {
    /// 独享烘焙实体：`mesh_id` 只服务这一个元素，本地盒即世界盒的原像。
    Baked,
    /// 共享标准图元：`mesh_id` 是标准网格，`local_transform` 把它摆进元素本地系。
    Canonical {
        key: PrimitiveMeshKey,
        local_transform: DMat4,
        local_bounds: [[f32; 3]; 2],
    },
}

/// 隐式管身独有的两端与路由序号。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedTube {
    pub route_ordinal: u32,
    #[serde(with = "refno_wire")]
    pub from: RefNo,
    #[serde(with = "refno_wire")]
    pub to: RefNo,
    pub invalid: bool,
}

/// 一件已投影的几何。`record_id` 在同一个投影域里唯一，就是原来那些库行的记录 id。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectedGeometry {
    pub record_id: String,
    pub geometry_id: GeometryId,
    /// 几何挂在哪个 PE 元素上（隐式管身挂容器）。
    #[serde(with = "refno_wire")]
    pub source_refno: RefNo,
    pub dbnum: u32,
    pub source_sesno: u32,
    pub noun: String,
    pub mesh_id: String,
    /// 存下来的世界变换。隐式管身只暴露一个变换，标准图元的本地摆放已经折进来了。
    pub world_transform: DMat4,
    pub world_bounds: [[f32; 3]; 2],
    /// 「自身 → 顶层」的打包祖先链，与旧 `anc` 字段逐位相同。
    pub ancestors: Vec<i64>,
    pub shape: ProjectedShape,
    pub tube: Option<ProjectedTube>,
}

impl ProjectedGeometry {
    /// Adapter for older room algorithms; all geometry comes from the same
    /// e3d-model projection as the Task calculator, never from database rows.
    pub(crate) fn room_inst(&self) -> aios_core::GeomInstQuery {
        use bevy_transform::components::Transform;
        let refno = crate::model_domain::generation_root::refno_from_e3d(self.source_refno);
        let local = match &self.shape {
            ProjectedShape::Baked => glam::Mat4::IDENTITY,
            ProjectedShape::Canonical {
                local_transform, ..
            } => local_transform.as_mat4(),
        };
        aios_core::GeomInstQuery {
            refno,
            old_refno: None,
            owner: self
                .ancestors
                .get(1)
                .map(|id| aios_core::RefU64(*id as u64).into())
                .unwrap_or(refno),
            world_aabb: parry3d::bounding_volume::Aabb::new(
                self.world_bounds[0].into(),
                self.world_bounds[1].into(),
            ),
            world_trans: aios_core::transform_from_mat4(self.world_transform.as_mat4()),
            insts: vec![aios_core::ModelHashInst {
                geo_hash: self.mesh_id.clone(),
                transform: aios_core::transform_from_mat4(local),
                ..Default::default()
            }],
            has_neg: self.tube.is_none() && matches!(&self.shape, ProjectedShape::Baked),
            generic: self.noun.clone(),
            pts: None,
            date: None,
        }
    }
}

/// 一条独立投影的 3D 线框记录（2026-11-27 全链路线框计划 Phase 3 Task 3.1）。
/// 按构造与 [`ProjectedGeometry`] 完全隔离：绝不进入 `geometries` / `GLOBAL_AABB_TREE` /
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectedLine {
    /// 投影域内唯一记录 id（`mark_<w0>_<w1>` 或 `cl_<geom_record_id>`）。
    pub record_id: String,
    /// 所属生成根。
    #[serde(with = "refno_wire")]
    pub root: RefNo,
    /// 产出该线框的源元素 refno。
    #[serde(with = "refno_wire")]
    pub source_refno: RefNo,
    pub dbnum: u32,
    pub source_sesno: u32,
    pub noun: String,
    #[serde(default)]
    pub name: Option<String>,
    pub kind: LineKind,
    /// 内容寻址 `.lines` 文件键（`<meshes_dir>/<line_id>.lines`）。
    pub line_id: String,
    /// 本条目在 `<line_id>.lines` 内的起始线段下标（每段 6 个 `f32`）。
    pub segment_offset: u32,
    /// 本条目的独立线段数。
    pub segment_count: u32,
    /// 世界系包围盒（mm）。
    pub world_bounds: [[f32; 3]; 2],
    /// 「自身 → 顶层」打包祖先链（供 `/api/v1/model/lines` 祖先查询）。
    pub ancestors: Vec<i64>,
}

/// 一个生成根上一次投影留下的回执，用来判断「目标没变，不必重算」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RootReceipt {
    pub source_sesno: u32,
    pub model_target: Option<ModelTarget>,
    pub manifest_hash: String,
    pub geometry_count: usize,
    /// 本根发布的 3D 线框条目数（纯线框根如 `GRIDWL` / `AIDGRO` / 纯等高线靠此区分于空根）。
    #[serde(default)]
    pub published_line_count: usize,
    /// 这一根这轮是怎么发布的（ADR-066，观测用）：`"regen"` 整根重算 / `"transform"` 刚体前移便宜路。
    /// 旧回执没有这一列 → `"regen"`。落 `gen_root.published_via` 供观测，不进任何判据。
    #[serde(default = "default_published_via")]
    pub published_via: String,
    /// 随根携带的房间归属边（ADR-073 D1，B/T3）：整根重生成时在 bake 里算好（`BakedElement::room_edges`）、发布前按根
    /// 收拢（`room::model::merge_root_edges`），flush 的 `room_stage` 过了三道闸就拿它渲染、不再回读 `.mesh` 现算。
    /// 刚体前移 / 单元级局部发布 / 旧产物没有 → `None`，flush 照旧现算。存边不存 SQL：渲染仍是同一台
    /// `render_root_room_edges`。
    #[serde(default)]
    pub room: Option<CarriedRoomEdges>,
}

/// 随根回执携带的房间归属边（ADR-073 D1，B/T3）。flush 时 `room_stage` 的三道闸：`generation` 与此刻常驻代号
/// 相等、`elements` 与本根投影记录的构件集相等、计算器在——都过才用；任一不过就现算。`elements` 不是可选项：
/// 渲染只对它们 DELETE + INSERT，拿整根记录配一份只覆盖部分构件的边，会把没动的构件的边删掉而不补。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CarriedRoomEdges {
    /// 算这些边那台计算器的 `resident_generation()`（计算输入摘要，ADR-073 D12）。
    pub generation: String,
    /// 这些边覆盖了哪些构件（`RefnoEnum` 字串，去重、升序）。
    pub elements: Vec<String>,
    /// 已按根收拢（同 (构件, 面板) 只留最强的一条）、按 (构件, 面板) 排序。
    pub edges: Vec<CarriedRoomEdge>,
}

/// [`CarriedRoomEdges`] 里的一条：`room::model::ElementRoomEdge` 的 wire 形（`RefnoEnum` 没有 serde
/// `Deserialize`，按字串存，`RefnoEnum::from(&str)` 读回）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CarriedRoomEdge {
    pub panel: String,
    pub room_num: String,
    pub member: String,
    pub inside_count: u8,
    pub center_dist: f32,
}

/// 当前进程里一根“模型行 + 房间边 + 数据库回执”已经完整提交的确认。
/// 它故意不落 durable 控制面：kv-mem 重启后模型、边和 ACK 一起消失。几何 [`RootReceipt`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootPublicationAck {
    pub dbnum: u32,
    pub source_sesno: u32,
    pub geometry_count: usize,
    /// Durable content identity. `sesno` alone is insufficient when a
    pub manifest_hash: String,
    pub model_target: Option<ModelTarget>,
    pub room_membership: bool,
    pub room_generation: Option<String>,
    pub medium: PersistMedium,
}

impl RootPublicationAck {
    /// Exact candidate/durable equality. `published_via` is deliberately not
    /// part of the identity: it is observability metadata, not model content.
    pub fn matches(&self, receipt: &RootReceipt) -> bool {
        self.source_sesno == receipt.source_sesno
            && self.geometry_count == receipt.geometry_count
            && self.manifest_hash == receipt.manifest_hash
            && self.model_target == receipt.model_target
    }
}

/// `RootReceipt::published_via` 的默认值：旧回执与整根重算都是 `"regen"`。
pub fn default_published_via() -> String {
    "regen".to_string()
}

/// 一笔提交**是不是这根的全集**（ADR-080 D2）。
/// ③ 告诉存储这笔提交的回执**该由谁盖章**（ADR-080 D5，见 [`CommitScope::Partial`]）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommitScope {
    /// `upserts` 是这根的全集：缺席 = 删除，上游可以做差。今天所有生产提交都是这一档。
    #[default]
    WholeRoot,
    /// 只点名了这几件：**缺席什么也不证明**，要删什么必须显式写进 `removals`。
    Partial,
}

/// 一根（或一次增量）要落进存储的全部改动。攒齐一批再一次提交，一批就是一个原子边界。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectionCommit {
    /// 这根的路由成员 / NOZZ 的目录 P 点集，每件一条（[`crate::model::ptset_rows`]）。只有整根重生成的
    /// `None` = 这笔没带（只重盖章的 `cached_root_commit`、局部提交、盘上没有这一格的旧产物），存储里已有的不动。
    /// 存储里只有本进程这一世真带过点集的根才有条目，落库对「没条目」的根不动库里的 `pe_ptset` 行。
    #[serde(default)]
    pub point_sets: Option<Vec<crate::model::ptset_rows::ProjectedPointSet>>,
    /// 这些 BRAN 的隐式管身整段重写：先清光旧段再插新的。
    #[serde(with = "refno_vec_wire")]
    pub tube_branch_resets: Vec<RefNo>,
    /// 要删掉的记录 id。
    pub removals: Vec<String>,
    pub upserts: Vec<ProjectedGeometry>,
    /// 本次投影给某个生成根盖的章。`scope` 是 [`CommitScope::Partial`] 时，`manifest_hash` /
    /// `geometry_count` 两格由存储在写锁里重算并覆盖（ADR-080 D5），调用方填的只是占位。
    #[serde(with = "receipt_wire")]
    pub receipt: Option<(RefNo, RootReceipt)>,
    /// 这一笔是整根全集还是局部（ADR-080 D2）。默认 `WholeRoot` = 今天的语义；
    #[serde(default)]
    pub scope: CommitScope,
    /// 面板子树内容签名（子树元素位置的定序摘要）：生成侧证实「DFS 读到的元素
    /// 全在子树内」才填——此时 preload 把它组装进内容键（`panelsig-v1:{依赖摘要}:{子树摘要}`）
    /// 跨会话复用；文件代数变了但子树位置没动仍是真命中。`None` = 这根的读面越出子树或
    /// 不是面板量级，退回版本键的语义（每代全失效）。旧工件无此格，反序列化落 `None`。
    #[serde(default)]
    pub panel_signature: Option<String>,
    /// 这根整根重生成带来的全部 3D 线框（`WholeRoot` 提交为 `Some`，按根整批替换；`None` = 不动已有线框）。
    #[serde(default)]
    pub lines: Option<Vec<ProjectedLine>>,
    /// 局部提交（`Partial`）要删掉的 3D 线框 `record_id`。
    #[serde(default)]
    pub line_removals: Vec<String>,
    /// 局部提交（`Partial`）要新增或替换的 3D 线框记录。
    #[serde(default)]
    pub line_upserts: Vec<ProjectedLine>,
}

mod refno_wire {
    use super::*;
    pub fn serialize<S: serde::Serializer>(r: &RefNo, s: S) -> Result<S::Ok, S::Error> {
        (r.word0, r.word1).serialize(s)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<RefNo, D::Error> {
        let (a, b) = <(u32, u32)>::deserialize(d)?;
        Ok(RefNo::new(a, b))
    }
}
mod refno_vec_wire {
    use super::*;
    pub fn serialize<S: serde::Serializer>(rs: &[RefNo], s: S) -> Result<S::Ok, S::Error> {
        rs.iter()
            .map(|r| (r.word0, r.word1))
            .collect::<Vec<_>>()
            .serialize(s)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<RefNo>, D::Error> {
        Ok(Vec::<(u32, u32)>::deserialize(d)?
            .into_iter()
            .map(|(a, b)| RefNo::new(a, b))
            .collect())
    }
}
mod receipt_wire {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        r: &Option<(RefNo, RootReceipt)>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        r.as_ref()
            .map(|(r, c)| ((r.word0, r.word1), c))
            .serialize(s)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Option<(RefNo, RootReceipt)>, D::Error> {
        Ok(Option::<((u32, u32), RootReceipt)>::deserialize(d)?
            .map(|((a, b), r)| (RefNo::new(a, b), r)))
    }
}

impl ProjectionCommit {
    pub fn is_empty(&self) -> bool {
        self.tube_branch_resets.is_empty()
            && self.removals.is_empty()
            && self.upserts.is_empty()
            && self.receipt.is_none()
            && self.point_sets.is_none()
            && self.lines.is_none()
            && self.line_removals.is_empty()
            && self.line_upserts.is_empty()
    }
}

/// 把 refno 打包成旧 `anc` 数组里那个 i64。
pub fn packed_refno(refno: RefNo) -> i64 {
    (((refno.word0 as u64) << 32) | refno.word1 as u64) as i64
}

#[derive(Default)]
struct ScopeState {
    /// record_id → 记录。
    geometries: BTreeMap<String, ProjectedGeometry>,
    /// 打包祖先 → 挂在它下面的 record_id。旧 `anc CONTAINS <packed>` 的索引形态。
    by_ancestor: BTreeMap<i64, BTreeSet<String>>,
    /// 管段来源 → 管身记录。重置管段不应遍历其它根的全部几何。
    by_tube_branch: BTreeMap<i64, BTreeSet<String>>,
    /// 生成根 → 回执。
    receipts: BTreeMap<i64, RootReceipt>,
    /// 生成根 → 这根最近一次 `WholeRoot` 提交带来的路由成员 P 点集（`pe_ptset` 行的来源）。
    /// 有条目 = 本进程这一世真提交过（空表也是条目）；没条目的根（从库里恢复的视图、没带点集的旧产物）落库时不动它的 `pe_ptset` 行。
    point_sets: BTreeMap<i64, Vec<crate::model::ptset_rows::ProjectedPointSet>>,
    /// 独立 3D 线框存储：绝不混入 `geometries` / `by_ancestor` / `root_bounds` / `room_changes`。
    lines: BTreeMap<String, ProjectedLine>,
    /// 生成根 → 挂在该根下的线框 `record_id`。
    lines_by_root: BTreeMap<i64, BTreeSet<String>>,
    /// 打包祖先 → 挂在该祖先下的线框 `record_id`（供 `/api/v1/model/lines` 祖先查询）。
    lines_by_ancestor: BTreeMap<i64, BTreeSet<String>>,
    /// 本进程明确提交过线框全集的根（哪怕为空集，落库时用于清理 `model_line` 旧行）。
    line_roots_committed: BTreeSet<i64>,
    /// Roots remain discoverable after failed refresh, including empty roots.
    invalidated_roots: BTreeSet<i64>,
    /// 生成根 → 整根有效几何的并集盒缓存（N3：周边管道查询粗筛用，避免每次遍历全部投影记录）。
    root_bounds: BTreeMap<i64, ProjectedRootBounds>,
    /// 生成根 → 当前进程的完整发布确认。任何候选几何变动都先使它失效。
    publication_acks: BTreeMap<i64, RootPublicationAck>,
    /// 每个库投影过的最高源会话。单调，只涨不落——它护的是「旧会话不许盖新会话」。
    published_sesno: BTreeMap<u32, u32>,
    /// 每个库的提交纪元：本作用域里凡动了该库的几何或回执就 +1。
    /// [`ModelMemoryStore::restore_dbnum`] 靠它判断「读库那几秒里有没有人提交过」。
    commit_epochs: BTreeMap<u32, u64>,
    by_source: BTreeMap<(u32, i64), BTreeSet<String>>,
    room_changes: BTreeMap<u32, BTreeMap<i64, GeometryChange>>,
    room_baselines: BTreeSet<u32>,
    /// F3 落库收口（ADR-073 D13，2026-09-19 晚）：本进程**这一世**写进各库 `dbnum_watermark.model_room_stray_generations`
    /// 的代号。只有这些代号写过的根，ACK 才在这份投影里、准入点名点得到；那一格里别的代号是重启前那一世写的，
    /// 点不到——`room::recompute::request_for_task` 见了就整库。随本库 ACK 整体作废一并清掉。
    stray_generations_written: BTreeMap<u32, BTreeSet<String>>,
    /// 收尾那一笔最近一次把 `dbnum_watermark.model_room_generation` 盖成了哪一代（`task_end::commit_task_end_on`
    /// 成功之后记；`Cleared` 记成没有）。与 `stray_generations_written` 合起来判一枚 ACK 是不是 F3 的证据
    /// （[`ScopeState::ack_is_stray_room_evidence`]）：房间代号是本进程写过的 stray 代号、库上又还没盖到这一代
    /// ——这样的根不进按根数限额的逐出候选，它的 ACK 是 `room::recompute::stale_acked_roots` 与
    /// `query_service::room_calculation_status` 点得到它的唯一证据（d-149 补丁，2026-09-22）。
    stamped_room_generations: BTreeMap<u32, String>,
    model_digests: BTreeMap<u32, [u8; 32]>,
    /// 生成根 → 最近一次盖回执的序号（单调计数，不是时刻）。按根数限额逐出时的 LRU 键
    commit_ticks: BTreeMap<i64, u64>,
    next_commit_tick: u64,
    /// 按根数限额累计逐出了多少根（`/health.model_cache.overlay_evicted_total`）。
    overlay_evictions: u64,
    /// 常驻记录的估算堆字节（[`approx_record_bytes`] 之和）：插入加、删除减，
    record_bytes: usize,
}

impl std::fmt::Debug for ScopeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopeState")
            .field("geometries", &self.geometries.len())
            .field("receipts", &self.receipts.len())
            .field("publication_acks", &self.publication_acks.len())
            .field("commit_epochs", &self.commit_epochs)
            .finish_non_exhaustive()
    }
}

/// Coalesced from the last room ACK through the current projection. A deletion
/// keeps its old bounds even when the last geometry of the member disappears.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct GeometryChange {
    pub before: Vec<[[f32; 3]; 2]>,
    pub after: Vec<[[f32; 3]; 2]>,
}

impl ScopeState {
    fn toggle_digest(&mut self, record: &ProjectedGeometry) {
        // Include the unique record identity, so equal geometry cannot cancel.
        let bytes = serde_json::to_vec(record).expect("projection is serializable");
        let hash = Sha256::digest(bytes);
        let digest = self.model_digests.entry(record.dbnum).or_default();
        for (target, byte) in digest.iter_mut().zip(hash) {
            *target ^= byte;
        }
    }

    fn observe_member(&mut self, record: &ProjectedGeometry) {
        let member = packed_refno(record.source_refno);
        if self
            .room_changes
            .get(&record.dbnum)
            .is_some_and(|changes| changes.contains_key(&member))
        {
            return;
        }
        let before = self
            .by_source
            .get(&(record.dbnum, member))
            .into_iter()
            .flatten()
            .filter_map(|id| self.geometries.get(id))
            .map(|row| row.world_bounds)
            .collect();
        self.room_changes.entry(record.dbnum).or_default().insert(
            member,
            GeometryChange {
                before,
                after: Vec::new(),
            },
        );
    }
    fn bump_epoch(&mut self, dbnum: u32) {
        *self.commit_epochs.entry(dbnum).or_default() += 1;
    }

    fn invalidate_publication_acks_for(&mut self, commit: &ProjectionCommit) -> BTreeSet<i64> {
        let mut touched = BTreeSet::new();
        if let Some((root, _)) = &commit.receipt {
            touched.insert(packed_refno(*root));
        }
        for record in &commit.upserts {
            touched.extend(record.ancestors.iter().copied());
        }
        for record_id in &commit.removals {
            if let Some(record) = self.geometries.get(record_id) {
                touched.extend(record.ancestors.iter().copied());
            }
        }
        for branch in &commit.tube_branch_resets {
            if let Some(record_ids) = self.by_tube_branch.get(&packed_refno(*branch)) {
                for record_id in record_ids {
                    if let Some(record) = self.geometries.get(record_id) {
                        touched.extend(record.ancestors.iter().copied());
                    }
                }
            }
        }
        for &root in &touched {
            self.publication_acks.remove(&root);
        }
        touched
    }

    fn compute_root_bounds(&self, packed_root: i64) -> ProjectedRootBounds {
        let mut bounds: Option<[[f32; 3]; 2]> = None;
        let mut has_invalid_bounds = false;
        if let Some(ids) = self.by_ancestor.get(&packed_root) {
            for id in ids {
                let Some(record) = self.geometries.get(id) else {
                    continue;
                };
                if record.mesh_id.is_empty()
                    || is_negative_noun(&record.noun)
                    || record.tube.as_ref().is_some_and(|tube| tube.invalid)
                {
                    continue;
                }
                let [min, max] = record.world_bounds;
                if !min.iter().chain(&max).all(|value| value.is_finite())
                    || (0..3).any(|axis| min[axis] > max[axis])
                {
                    has_invalid_bounds = true;
                    continue;
                }
                bounds = Some(match bounds {
                    None => [min, max],
                    Some([cmin, cmax]) => [
                        [
                            cmin[0].min(min[0]),
                            cmin[1].min(min[1]),
                            cmin[2].min(min[2]),
                        ],
                        [
                            cmax[0].max(max[0]),
                            cmax[1].max(max[1]),
                            cmax[2].max(max[2]),
                        ],
                    ],
                });
            }
        }
        ProjectedRootBounds {
            bounds,
            has_invalid_bounds,
        }
    }

    fn refresh_root_bounds(&mut self, packed_root: i64) {
        if self.receipts.contains_key(&packed_root) || self.invalidated_roots.contains(&packed_root)
        {
            let summary = self.compute_root_bounds(packed_root);
            self.root_bounds.insert(packed_root, summary);
        } else {
            self.root_bounds.remove(&packed_root);
        }
    }

    fn insert(&mut self, record: ProjectedGeometry) {
        let dbnum = record.dbnum;
        self.observe_member(&record);
        self.remove(&record.record_id);
        self.toggle_digest(&record);
        self.by_source
            .entry((dbnum, packed_refno(record.source_refno)))
            .or_default()
            .insert(record.record_id.clone());
        for &ancestor in &record.ancestors {
            self.by_ancestor
                .entry(ancestor)
                .or_default()
                .insert(record.record_id.clone());
        }
        if record.tube.is_some() {
            self.by_tube_branch
                .entry(packed_refno(record.source_refno))
                .or_default()
                .insert(record.record_id.clone());
        }
        let sesno = self
            .published_sesno
            .entry(record.dbnum)
            .or_insert(record.source_sesno);
        *sesno = (*sesno).max(record.source_sesno);
        let record_id = record.record_id.clone();
        self.record_bytes = self
            .record_bytes
            .saturating_add(approx_record_bytes(&record));
        self.geometries.insert(record_id, record);
        self.bump_epoch(dbnum);
    }

    fn remove(&mut self, record_id: &str) -> Option<ProjectedGeometry> {
        self.remove_internal(record_id, true)
    }

    /// 只把这条记录从驻留视图里摘掉，不记成模型删除。索引照常变，但
    fn evict(&mut self, record_id: &str) -> Option<ProjectedGeometry> {
        self.remove_internal(record_id, false)
    }

    fn remove_internal(
        &mut self,
        record_id: &str,
        observe_change: bool,
    ) -> Option<ProjectedGeometry> {
        let previous = self.geometries.get(record_id)?.clone();
        if observe_change {
            self.observe_member(&previous);
        }
        let record = self.geometries.remove(record_id)?;
        self.record_bytes = self
            .record_bytes
            .saturating_sub(approx_record_bytes(&record));
        self.toggle_digest(&record);
        let key = (record.dbnum, packed_refno(record.source_refno));
        if let Some(ids) = self.by_source.get_mut(&key) {
            ids.remove(record_id);
            if ids.is_empty() {
                self.by_source.remove(&key);
            }
        }
        self.bump_epoch(record.dbnum);
        for ancestor in &record.ancestors {
            if let Some(bucket) = self.by_ancestor.get_mut(ancestor) {
                bucket.remove(record_id);
                if bucket.is_empty() {
                    self.by_ancestor.remove(ancestor);
                }
            }
        }
        if record.tube.is_some() {
            let key = packed_refno(record.source_refno);
            if let Some(bucket) = self.by_tube_branch.get_mut(&key) {
                bucket.remove(record_id);
                if bucket.is_empty() {
                    self.by_tube_branch.remove(&key);
                }
            }
        }
        Some(record)
    }

    fn insert_line(&mut self, line: ProjectedLine) {
        self.remove_line(&line.record_id);
        let packed_root = packed_refno(line.root);
        self.lines_by_root
            .entry(packed_root)
            .or_default()
            .insert(line.record_id.clone());
        for &ancestor in &line.ancestors {
            self.lines_by_ancestor
                .entry(ancestor)
                .or_default()
                .insert(line.record_id.clone());
        }
        self.lines.insert(line.record_id.clone(), line);
    }

    fn remove_line(&mut self, record_id: &str) -> Option<ProjectedLine> {
        let line = self.lines.remove(record_id)?;
        let packed_root = packed_refno(line.root);
        if let Some(bucket) = self.lines_by_root.get_mut(&packed_root) {
            bucket.remove(record_id);
            if bucket.is_empty() {
                self.lines_by_root.remove(&packed_root);
            }
        }
        for &ancestor in &line.ancestors {
            if let Some(bucket) = self.lines_by_ancestor.get_mut(&ancestor) {
                bucket.remove(record_id);
                if bucket.is_empty() {
                    self.lines_by_ancestor.remove(&ancestor);
                }
            }
        }
        Some(line)
    }

    fn replace_root_lines(&mut self, root: RefNo, new_lines: Vec<ProjectedLine>) {
        let packed = packed_refno(root);
        if let Some(old_ids) = self.lines_by_root.remove(&packed) {
            for id in old_ids {
                self.remove_line(&id);
            }
        }
        self.line_roots_committed.insert(packed);
        for line in new_lines {
            self.insert_line(line);
        }
    }

    fn clear_root_lines(&mut self, root: RefNo) {
        let packed = packed_refno(root);
        self.line_roots_committed.remove(&packed);
        if let Some(old_ids) = self.lines_by_root.remove(&packed) {
            for id in old_ids {
                self.remove_line(&id);
            }
        }
    }

    fn line_ids_under(&self, root: RefNo) -> Vec<String> {
        self.lines_by_ancestor
            .get(&packed_refno(root))
            .map(|bucket| bucket.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn record_ids_under(&self, root: RefNo) -> Vec<String> {
        self.by_ancestor
            .get(&packed_refno(root))
            .map(|bucket| bucket.iter().cloned().collect())
            .unwrap_or_default()
    }

    fn apply_removals(&mut self, commit: &ProjectionCommit) {
        for branch in &commit.tube_branch_resets {
            let stale = self
                .by_tube_branch
                .remove(&packed_refno(*branch))
                .unwrap_or_default();
            for record_id in stale {
                self.remove(&record_id);
            }
        }
        for record_id in &commit.removals {
            self.remove(record_id);
        }
        for line_id in &commit.line_removals {
            self.remove_line(line_id);
        }
    }

    /// 落 upserts、盖回执；返回**实际入库**的那份回执。`WholeRoot` 原样入库；`Partial` 的章在
    fn apply_upserts_and_receipt(
        &mut self,
        commit: ProjectionCommit,
    ) -> Option<(RefNo, RootReceipt)> {
        let scope = commit.scope;
        let point_sets = commit.point_sets;
        let lines = commit.lines;
        let line_upserts = commit.line_upserts;
        for record in commit.upserts {
            self.insert(record);
        }
        for line in line_upserts {
            let packed_root = packed_refno(line.root);
            let can_mark_full = scope != CommitScope::Partial
                || self.line_roots_committed.contains(&packed_root)
                || self
                    .receipts
                    .get(&packed_root)
                    .map_or(true, |prev| prev.published_line_count == 0);
            if can_mark_full {
                self.line_roots_committed.insert(packed_root);
                self.insert_line(line);
            }
        }
        let (root, mut receipt) = commit.receipt?;
        if scope == CommitScope::Partial {
            self.stamp_partial_receipt(root, &mut receipt);
        } else {
            if let Some(point_sets) = point_sets {
                // 整根提交带的点集就是这根的全集，整批替换；没带（只重盖章）与局部提交不动已有的。
                self.point_sets.insert(packed_refno(root), point_sets);
            }
            if let Some(lines) = lines {
                receipt.published_line_count = lines.len();
                self.replace_root_lines(root, lines);
            }
        }
        let sesno = self
            .published_sesno
            .entry(root.dbno())
            .or_insert(receipt.source_sesno);
        *sesno = (*sesno).max(receipt.source_sesno);
        self.invalidated_roots.remove(&packed_refno(root));
        self.receipts.insert(packed_refno(root), receipt.clone());
        self.next_commit_tick = self.next_commit_tick.wrapping_add(1);
        self.commit_ticks
            .insert(packed_refno(root), self.next_commit_tick);
        self.bump_epoch(root.dbno());
        Some((root, receipt))
    }

    /// 整根从 overlay 里掉：回执、ACK、失效标记、提交序号，以及名下**不与别的常驻回执共有**的
    /// 记录（绝大多数）要把全部回执走完，默认 50,000 根时每条记录 5 万次比较、一批 512 根的逐出就是 10⁹ 量级，
    /// 全在写锁里（2026-09-22 审核 B）。两种写法是同一个谓词。
    fn drop_root(&mut self, root: RefNo) {
        let packed = packed_refno(root);
        self.receipts.remove(&packed);
        self.publication_acks.remove(&packed);
        self.invalidated_roots.remove(&packed);
        self.root_bounds.remove(&packed);
        self.commit_ticks.remove(&packed);
        self.point_sets.remove(&packed);
        self.clear_root_lines(root);
        for id in self.record_ids_under(root) {
            let shared = self.geometries.get(&id).is_some_and(|record| {
                record
                    .ancestors
                    .iter()
                    .any(|ancestor| self.receipts.contains_key(ancestor))
            });
            if !shared {
                self.evict(&id);
            }
        }
    }

    /// 用户删掉这一根：记录与回执在同一把写锁里一起摘掉。
    /// `memory overlay root … is incomplete: receipt expects N, store has 0`。
    /// `deleted`、读侧却继续报 incomplete。不碰共享 `.mesh`。
    fn retire_deleted_root(&mut self, root: RefNo) -> usize {
        let packed = packed_refno(root);
        self.point_sets.remove(&packed);
        self.clear_root_lines(root);
        let ids = self.record_ids_under(root);
        let branches = ids
            .iter()
            .filter_map(|id| {
                let record = self.geometries.get(id)?;
                record
                    .tube
                    .is_some()
                    .then(|| packed_refno(record.source_refno))
            })
            .collect::<BTreeSet<_>>();
        let mut removed = 0usize;
        for branch in branches {
            let stale = self.by_tube_branch.remove(&branch).unwrap_or_default();
            for id in stale {
                if self.remove(&id).is_some() {
                    removed += 1;
                }
            }
        }
        for id in self.record_ids_under(root) {
            if self.remove(&id).is_some() {
                removed += 1;
            }
        }
        self.publication_acks.remove(&packed);
        self.commit_ticks.remove(&packed);
        self.invalidated_roots.remove(&packed);
        self.root_bounds.remove(&packed);
        if self.receipts.remove(&packed).is_some() && removed == 0 {
            self.bump_epoch(root.dbno());
        }
        removed
    }

    /// 只摘回执与 ACK、记录留着；摘之前有回执的记为已作废（仍算常驻根）。
    fn invalidate_receipt(&mut self, root: RefNo) {
        let packed = packed_refno(root);
        if self.receipts.remove(&packed).is_some() {
            self.invalidated_roots.insert(packed);
        }
        self.publication_acks.remove(&packed);
    }

    /// 这枚 ACK 是不是 F3 的证据（ADR-073 F3；d-149 补丁 2026-09-22）：房间代号是本进程这一世写进
    /// `model_room_stray_generations` 的代号之一（`stray_generations_written`），而库上最近一次盖章
    /// （`stamped_room_generations`）不是这一代。`room::recompute::request_for_task` 靠「本进程写过的根 ACK 都在
    /// 投影里」放行这些代号、`query_service::room_calculation_status` 靠这枚 ACK 一票否决——逐出了它，
    /// 两处都会把另一代算的边当成这一代的。盖到这一代之后同代的 ACK 不再是证据；没盖过 / `Cleared` 时只看 stray 集合。
    fn ack_is_stray_room_evidence(&self, ack: &RootPublicationAck) -> bool {
        let Some(generation) = ack.room_generation.as_deref() else {
            return false;
        };
        if self
            .stamped_room_generations
            .get(&ack.dbnum)
            .is_some_and(|stamped| stamped == generation)
        {
            return false;
        }
        self.stray_generations_written
            .get(&ack.dbnum)
            .is_some_and(|written| written.contains(generation))
    }

    /// 房间开关开着、这枚 ACK 却没带房间代号（发布时没算房间，或开关关着时发布的）：
    /// `room::recompute::stale_acked_roots` 会点名它（没算房间的 `None` 也算 stale），下一个定向任务给它补边
    /// （d-149 补丁 D7，2026-09-22）。开关关着时房间边没人问，不算欠。
    fn ack_owes_room_edges(ack: &RootPublicationAck, room_membership_enabled: bool) -> bool {
        room_membership_enabled && !(ack.room_membership && ack.room_generation.is_some())
    }

    /// 按根数限额逐出（d-149）：候选 = 有回执、且 durable ACK 与回执逐字相符的根（库里已经有
    /// （[`Self::ack_is_stray_room_evidence`]）与开关开着却还欠房间边的（[`Self::ack_owes_room_edges`]）
    fn evict_acked_roots_over(&mut self, limit: usize, room_membership_enabled: bool) -> usize {
        if limit == 0 || self.receipts.len() <= limit {
            return 0;
        }
        let mut candidates: Vec<(u64, i64)> = self
            .receipts
            .iter()
            .filter(|(packed, receipt)| {
                self.publication_acks.get(*packed).is_some_and(|ack| {
                    ack.medium.is_durable()
                        && ack.matches(receipt)
                        && !self.ack_is_stray_room_evidence(ack)
                        && !Self::ack_owes_room_edges(ack, room_membership_enabled)
                })
            })
            .map(|(packed, _)| (self.commit_ticks.get(packed).copied().unwrap_or(0), *packed))
            .collect();
        candidates.sort_unstable();
        let mut evicted = 0;
        for (_, packed) in candidates {
            if self.receipts.len() <= limit {
                break;
            }
            self.drop_root(RefNo::new((packed >> 32) as u32, packed as u32));
            evicted += 1;
        }
        if evicted > 0 {
            self.overlay_evictions += evicted as u64;
        }
        evicted
    }

    /// ADR-080 D5：局部提交的回执按**此刻**这根名下的全部记录盖章。
    /// [`ModelMemoryStore::root_projection_complete`] 用同一把尺子（`record_ids_under`），所以盖出来的
    fn stamp_partial_receipt(&self, root: RefNo, receipt: &mut RootReceipt) {
        let record_ids = self.record_ids_under(root);
        let records = record_ids.iter().filter_map(|id| self.geometries.get(id));
        let (manifest_hash, geometry_count) =
            manifest_hash_of(records)
                .expect("projection is serializable");
        receipt.manifest_hash = manifest_hash;
        receipt.geometry_count = geometry_count;
        let packed = packed_refno(root);
        let cached_lines = self
            .lines_by_root
            .get(&packed)
            .map_or(0, BTreeSet::len);
        receipt.published_line_count = if self.line_roots_committed.contains(&packed) {
            cached_lines
        } else {
            self.receipts
                .get(&packed)
                .map_or(0, |prev| prev.published_line_count)
                .max(cached_lines)
        };
    }

    #[cfg(test)]
    fn apply(&mut self, commit: ProjectionCommit) {
        let touched = self.invalidate_publication_acks_for(&commit);
        self.apply_removals(&commit);
        self.apply_upserts_and_receipt(commit);
        for root in touched {
            self.refresh_root_bounds(root);
        }
    }
}

/// 一个常驻生成根的整根有效几何并集盒缓存（[`ModelMemoryStore::root_bounds`]，N3）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProjectedRootBounds {
    pub bounds: Option<[[f32; 3]; 2]>,
    pub has_invalid_bounds: bool,
}

/// 删几棵子树要结算的投影（[`ModelMemoryStore::subtree_closure`]）。根都是常驻的（有回执或已作废），
#[derive(Debug, Clone, Default)]
pub struct SubtreeClosure {
    /// 祖先链经过任一子树根的记录，按 record_id 升序、去重（只删一棵时与 [`ModelMemoryStore::records_of_root`] 同一份）。
    pub records: Vec<ProjectedGeometry>,
    /// 整根落在子树里的根：子树根自己，以及记录的祖先链上排在子树根之前的根。名下一条不剩，退役。
    pub removed_roots: Vec<RefNo>,
    /// 子树根头上、与被删记录共有记录的根：只少了一部分，回执作废。已在 `removed_roots` 里的不重复列。
    pub outer_roots: Vec<RefNo>,
}

/// 写后台控制器当前不收件，这一批投影原样退回。没有任何一部分被装进 overlay。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverlayRejected;

impl std::fmt::Display for OverlayRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("model write-behind controller is not accepting new projections")
    }
}

impl std::error::Error for OverlayRejected {}

/// 一次按根数限额逐出的结果（[`ModelMemoryStore::enforce_root_limit`]）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct OverlayEviction {
    /// 这次按的上限（0 = 不限）。
    pub limit: usize,
    /// 逐出前 `Current` 作用域里有回执的根数。
    pub resident_before: usize,
    /// 这次逐出了几根。
    pub evicted: usize,
    /// 逐出后还剩几根；仍 > `limit` 就是剩下的都还没落盘，闸收不下去。
    pub resident_after: usize,
}

impl OverlayEviction {
    /// 上限设了、也逐了、却仍在上限之上：剩下的全是没落盘的根。
    pub fn still_over_limit(&self) -> bool {
        self.limit > 0 && self.resident_after > self.limit
    }
}

/// `Current` 作用域此刻的体量（[`ModelMemoryStore::overlay_footprint`]）：条数是精确的，
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct OverlayFootprint {
    /// 几何记录条数（与 `current_counts().0` 同一个数）。
    pub records: usize,
    /// 有回执的根数（与 `current_counts().1` 同一个数）。
    pub roots: usize,
    /// 进程内完整发布确认（ACK）条数。
    pub acks: usize,
    /// 估算的堆字节：每条记录的内联结构 + 字串 / 祖先链 + 四张索引里的 `record_id` 副本与树节点，
    /// 再加回执（含随根携带的房间边，见 `receipt_room_bytes`）与 ACK。**不含**网格文件——网格在盘上。
    /// （每库的房间空间树 `room_spatial` 2026-09-22 已删：没有生产读者，却每次提交 / 逐出整棵重建；此前它也不在这个数里。）
    pub approx_bytes: usize,
    /// `approx_bytes` 里回执上随根携带的房间边（`RootReceipt::room`）那一部分——只有还没 ACK 的根才带着
    /// （ACK 记下就摘，内存控制计划 P7）；这个数长期不落回 0 = write-behind 积压。
    #[serde(default)]
    pub receipt_room_bytes: usize,
}

/// 一格历史快照作用域（`Historical(<key>)`）的体量（[`ModelMemoryStore::historical_footprint`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HistoricalScopeFootprint {
    pub snapshot_key: String,
    #[serde(flatten)]
    pub footprint: OverlayFootprint,
}

/// 一个作用域此刻的体量：记录那一半是插入 / 删除时随手记的账（`record_bytes`，O(1)），
fn footprint_of(state: &ScopeState) -> OverlayFootprint {
    const NODE: usize = 32;
    let records = state.record_bytes;
    let receipt_room_bytes: usize = state
        .receipts
        .values()
        .map(|receipt| approx_carried_room_bytes(receipt.room.as_ref()))
        .sum();
    let receipts: usize = state
        .receipts
        .values()
        .map(|receipt| {
            NODE + std::mem::size_of::<RootReceipt>()
                + receipt.manifest_hash.len()
                + receipt.published_via.len()
                + approx_model_target_bytes(receipt.model_target.as_ref())
        })
        .sum::<usize>()
        + receipt_room_bytes;
    let acks: usize = state
        .publication_acks
        .values()
        .map(|ack| {
            NODE + std::mem::size_of::<RootPublicationAck>()
                + ack.manifest_hash.len()
                + ack.room_generation.as_ref().map_or(0, String::len)
                + approx_model_target_bytes(ack.model_target.as_ref())
        })
        .sum();
    OverlayFootprint {
        records: state.geometries.len(),
        roots: state.receipts.len(),
        acks: state.publication_acks.len(),
        approx_bytes: records + receipts + acks,
        receipt_room_bytes,
    }
}

/// 回执上随根携带的房间边大约占多少堆字节（按长度不按容量）：代号字串、构件字串表、每条边的内联结构与三个字串。
fn approx_carried_room_bytes(room: Option<&CarriedRoomEdges>) -> usize {
    let Some(room) = room else {
        return 0;
    };
    room.generation.len()
        + room
            .elements
            .iter()
            .map(|element| std::mem::size_of::<String>() + element.len())
            .sum::<usize>()
        + room
            .edges
            .iter()
            .map(|edge| {
                std::mem::size_of::<CarriedRoomEdge>()
                    + edge.panel.len()
                    + edge.room_num.len()
                    + edge.member.len()
            })
            .sum::<usize>()
}

/// 一条投影记录在 overlay 里大约占多少字节（d-149 观测用）：内联结构、它自己的字串与祖先链，
fn approx_record_bytes(record: &ProjectedGeometry) -> usize {
    // 一个 BTreeMap / BTreeSet 条目摊下来的节点开销（键值之外）。
    const NODE: usize = 32;
    let geometry_id = match &record.geometry_id {
        GeometryId::Element { refno } => refno.len(),
        GeometryId::ImpliedTube {
            container_refno,
            from_refno,
            to_refno,
            ..
        } => container_refno.len() + from_refno.len() + to_refno.len(),
    };
    let own = std::mem::size_of::<ProjectedGeometry>()
        + record.record_id.len()
        + geometry_id
        + record.noun.len()
        + record.mesh_id.len()
        + record.ancestors.len() * std::mem::size_of::<i64>();
    // `geometries` 键 + `by_source` + 每个祖先一份 `by_ancestor` + 管身一份 `by_tube_branch`。
    let index_copies = 2 + record.ancestors.len() + usize::from(record.tube.is_some());
    own + index_copies * (record.record_id.len() + NODE)
}

/// 投影域下的唯一事实：在进程内只读、且只读本方法返回的借用视图。
/// 下面这三个函数是 `RootReceipt.manifest_hash` 的唯一配方。
pub(crate) fn manifest_entry(record: &ProjectedGeometry) -> anyhow::Result<(String, Value)> {
    let geometry_key = serde_json::to_string(&record.geometry_id)?;
    let mut entry = json!({
        "geometry_id": serde_json::to_value(&record.geometry_id)?,
        "mesh": record.mesh_id,
        "world": transform_value(record.world_transform),
        "noun": record.noun,
        "solid": true,
    });
    match (&record.tube, &record.shape) {
        (Some(tube), _) => {
            entry["route_ordinal"] = json!(tube.route_ordinal);
            entry["invalid"] = json!(tube.invalid);
        }
        (
            None,
            ProjectedShape::Canonical {
                key,
                local_transform,
                ..
            },
        ) => {
            entry["local"] = transform_value(*local_transform);
            entry["primitive_key"] = serde_json::to_value(key)?;
        }
        (None, ProjectedShape::Baked) => entry["booled"] = json!(true),
    }
    Ok((geometry_key, entry))
}

pub(crate) fn manifest_hash(records: &[ProjectedGeometry]) -> anyhow::Result<(String, usize)> {
    manifest_hash_of(records)
}

pub(crate) fn manifest_hash_of<'a>(
    records: impl IntoIterator<Item = &'a ProjectedGeometry>,
) -> anyhow::Result<(String, usize)> {
    let mut entries = BTreeMap::<String, Value>::new();
    for record in records {
        let (key, entry) = manifest_entry(record)?;
        entries.insert(key, entry);
    }
    let digest = hex::encode(Sha256::digest(serde_json::to_vec(&entries)?));
    Ok((digest, entries.len()))
}

fn approx_model_target_bytes(target: Option<&ModelTarget>) -> usize {
    let Some(target) = target else {
        return 0;
    };
    let file = |file: &ModelFileTarget| {
        std::mem::size_of_val(file) + file.db_type.len() + file.file.len() + file.digest.len()
    };
    target.project.len()
        + target.template_attlib_digest.len()
        + target.generator_fingerprint.len()
        + target.tessellation_profile.len()
        + file(&target.design)
        + target.catalogue.iter().map(file).sum::<usize>()
}

/// 拿锁时要访问的 Scope 种类。整张表一把锁，种类只能由调用方说清；遍历或清空整张表的记作 `All`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockLane {
    Current,
    Historical,
    All,
}

impl LockLane {
    fn index(self) -> usize {
        match self {
            Self::Current => 0,
            Self::Historical => 1,
            Self::All => 2,
        }
    }
}

/// 等锁用时，按 [`LockLane`] 和读写分桶（探针关着时不记）。
static LOCK_WAIT: [[Histogram; 2]; 3] = [
    [
        Histogram::new("memstore.lock_wait.current.read"),
        Histogram::new("memstore.lock_wait.current.write"),
    ],
    [
        Histogram::new("memstore.lock_wait.historical.read"),
        Histogram::new("memstore.lock_wait.historical.write"),
    ],
    [
        Histogram::new("memstore.lock_wait.all.read"),
        Histogram::new("memstore.lock_wait.all.write"),
    ],
];

/// 历史访问开始等锁时已有 Current 写锁被持有或正在排队的那部分等待：跨 Scope 争用的直接证据。
static HISTORICAL_WAIT_BEHIND_CURRENT_WRITE: [Histogram; 2] = [
    Histogram::new("memstore.lock_wait.historical.read.behind_current_write"),
    Histogram::new("memstore.lock_wait.historical.write.behind_current_write"),
];

/// 持有或正在排队的 Current 写锁个数，只在探针开着时维护。
static CURRENT_WRITERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn record_lock_wait(
    lane: LockLane,
    write: bool,
    behind_current: bool,
    waited: std::time::Duration,
) {
    LOCK_WAIT[lane.index()][usize::from(write)].record(waited);
    if behind_current {
        HISTORICAL_WAIT_BEHIND_CURRENT_WRITE[usize::from(write)].record(waited);
    }
}

/// 写锁守卫：放锁时把 Current 写者计数减回去。
struct ScopesWriteGuard<'a> {
    guard: RwLockWriteGuard<'a, HashMap<ScopeKey, ScopeState>>,
    counted_current: bool,
}

impl std::ops::Deref for ScopesWriteGuard<'_> {
    type Target = HashMap<ScopeKey, ScopeState>;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for ScopesWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

impl Drop for ScopesWriteGuard<'_> {
    fn drop(&mut self) {
        if self.counted_current {
            CURRENT_WRITERS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// 进程内的模型投影存储。生成侧只写它，读侧（历史快照查询、按需删除、落库适配器）
/// `Current` 作用域按根数——`model_overlay_max_roots` **默认 50,000**（ADR-082 D5；写 0 才无界），
#[derive(Debug, Default)]
pub struct ModelMemoryStore {
    scopes: RwLock<HashMap<ScopeKey, ScopeState>>,
}

static STORE: OnceLock<ModelMemoryStore> = OnceLock::new();

impl ModelMemoryStore {
    /// A restored projection has no complete deletion history. Until an exact
    /// room ACK, compare against the complete local membership baseline.
    #[cfg(test)]
    pub(crate) fn room_baseline_known(&self, dbnum: u32) -> bool {
        self.read(LockLane::Current)
            .get(&ScopeKey::Current)
            .is_some_and(|state| state.room_baselines.contains(&dbnum))
    }

    /// 记下「本进程这一世按 `generation` 写进了 `dbnum` 的 `model_room_stray_generations`」——
    /// `model::db_adapter::note_stray_generation_written` 在那一句随本组提交成功之后调（F3 落库收口）。
    pub(crate) fn note_stray_generation_written(&self, dbnum: u32, generation: &str) {
        let mut scopes = self.write(LockLane::Current);
        let state = scopes.entry(ScopeKey::Current).or_default();
        state
            .stray_generations_written
            .entry(dbnum)
            .or_default()
            .insert(generation.to_owned());
    }

    /// 收尾那一笔把 `dbnum_watermark.model_room_generation` 盖成 `generation`（`Aligned`）/ 清空
    /// （`Cleared`，传 `None`）**成功之后**调（`task_end::commit_task_end_on`；d-149 补丁 2026-09-22）。
    /// 只影响按根数限额的逐出候选（[`ScopeState::ack_is_stray_room_evidence`]）：盖到这一代之后，
    /// 同代的 ACK 不再是 F3 的证据、可以逐出。不改任何 ACK、不动 `stray_generations_written`
    /// ——那一格记的是「写过什么」，与库上那一列同时成立、随重启消失。
    pub(crate) fn note_room_generation_stamped(&self, dbnum: u32, generation: Option<&str>) {
        let mut scopes = self.write(LockLane::Current);
        let state = scopes.entry(ScopeKey::Current).or_default();
        match generation {
            Some(generation) => {
                state
                    .stamped_room_generations
                    .insert(dbnum, generation.to_owned());
            }
            None => {
                state.stamped_room_generations.remove(&dbnum);
            }
        }
    }

    /// 房间重建的清边那一笔把**整表** `dbnum_watermark.model_room_generation` 写成 `NONE`
    /// （`web_service::handlers::clear_room_rebuild_edges_on`）**成功之后**调（2026-10-15）。
    /// 库上那一格整表清掉，这一层镜像若还留着旧代号，[`ScopeState::ack_is_stray_room_evidence`] 会把
    /// 那个旧代号的 ACK 当成「库上已经是这一代」放行逐出——而它正是「那几根的边是另一代算的」的唯一证据
    /// （`room::recompute::request_for_task` 的空段定向准入与 `query_service::room_calculation_status` 的
    /// 走 [`Self::note_room_generation_stamped`] 传 `None`。不改任何 ACK、不动 `stray_generations_written`。
    pub fn clear_stamped_room_generations(&self) {
        let mut scopes = self.write(LockLane::Current);
        let state = scopes.entry(ScopeKey::Current).or_default();
        state.stamped_room_generations.clear();
    }

    /// 本进程这一世写进 `dbnum` 那一格的代号（字典序）。重启 / 本库 ACK 整体作废之后为空。
    pub(crate) fn stray_generations_written(&self, dbnum: u32) -> Vec<String> {
        self.read(LockLane::Current)
            .get(&ScopeKey::Current)
            .and_then(|state| state.stray_generations_written.get(&dbnum))
            .map(|generations| generations.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Ref0 is not a dbnum. Resolve requested sources against the resident
    /// per-db indexes rather than guessing ownership or querying database geometry.
    pub fn room_records_for_members(
        &self,
        members: &BTreeSet<i64>,
    ) -> Vec<ProjectedGeometry> {
        let scopes = self.read(LockLane::Current);
        let Some(state) = scopes.get(&ScopeKey::Current) else {
            return Vec::new();
        };
        state
            .commit_epochs
            .keys()
            .flat_map(|dbnum| {
                members.iter().flat_map(|member| {
                    state
                        .by_source
                        .get(&(*dbnum, *member))
                        .into_iter()
                        .flatten()
                })
            })
            .filter_map(|id| state.geometries.get(id).cloned())
            .collect()
    }
    #[cfg(test)]
    pub(crate) fn room_snapshot(
        &self,
        dbnum: u32,
        full: bool,
    ) -> (
        u64,
        String,
        BTreeMap<i64, GeometryChange>,
        Vec<ProjectedGeometry>,
    ) {
        let scopes = self.read(LockLane::Current);
        let Some(state) = scopes.get(&ScopeKey::Current) else {
            return (0, hex::encode([0u8; 32]), BTreeMap::new(), Vec::new());
        };
        let mut changes = state.room_changes.get(&dbnum).cloned().unwrap_or_default();
        if full {
            for ((db, member), _) in state.by_source.range((dbnum, i64::MIN)..=(dbnum, i64::MAX)) {
                if *db == dbnum {
                    changes.entry(*member).or_default();
                }
            }
        }
        let mut records = Vec::new();
        for (member, change) in &mut changes {
            let rows = state
                .by_source
                .get(&(dbnum, *member))
                .into_iter()
                .flatten()
                .filter_map(|id| state.geometries.get(id));
            for row in rows {
                change.after.push(row.world_bounds);
                records.push(row.clone());
            }
        }
        (
            state.commit_epochs.get(&dbnum).copied().unwrap_or(0),
            hex::encode(state.model_digests.get(&dbnum).copied().unwrap_or_default()),
            changes,
            records,
        )
    }

    #[cfg(test)]
    pub(crate) fn ack_rooms(&self, dbnum: u32, epoch: u64) -> bool {
        let mut scopes = self.write(LockLane::Current);
        let Some(state) = scopes.get_mut(&ScopeKey::Current) else {
            return epoch == 0;
        };
        if state.commit_epochs.get(&dbnum).copied().unwrap_or(0) != epoch {
            return false;
        }
        state.room_changes.remove(&dbnum);
        state.room_baselines.insert(dbnum);
        true
    }
    pub fn global() -> &'static Self {
        STORE.get_or_init(Self::default)
    }

    fn read(&self, lane: LockLane) -> RwLockReadGuard<'_, HashMap<ScopeKey, ScopeState>> {
        if !crate::bench_probe::enabled() {
            return self
                .scopes
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        let behind_current = lane == LockLane::Historical
            && CURRENT_WRITERS.load(std::sync::atomic::Ordering::Relaxed) > 0;
        let started = std::time::Instant::now();
        let guard = self
            .scopes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        record_lock_wait(lane, false, behind_current, started.elapsed());
        guard
    }

    fn write(&self, lane: LockLane) -> ScopesWriteGuard<'_> {
        if !crate::bench_probe::enabled() {
            let guard = self
                .scopes
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            return ScopesWriteGuard {
                guard,
                counted_current: false,
            };
        }
        let behind_current = lane == LockLane::Historical
            && CURRENT_WRITERS.load(std::sync::atomic::Ordering::Relaxed) > 0;
        let counted_current = lane == LockLane::Current;
        if counted_current {
            CURRENT_WRITERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let started = std::time::Instant::now();
        let guard = self
            .scopes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        record_lock_wait(lane, true, behind_current, started.elapsed());
        ScopesWriteGuard {
            guard,
            counted_current,
        }
    }

    /// 一次提交一批改动。整批在同一把写锁下落地——一个 cohort 是一个原子边界，
    pub fn commit(
        &self,
        scope: ProjectionScope<'_>,
        commits: Vec<ProjectionCommit>,
    ) -> Vec<(RefNo, RootReceipt)> {
        if commits.iter().all(ProjectionCommit::is_empty) {
            return Vec::new();
        }
        let mut scopes = self.write(scope.lock_lane());
        let state = scopes.entry(scope.key()).or_default();
        // All roots describe one target snapshot. During reparenting the old
        // prior snapshot first, independent of root completion/order.
        let mut touched = BTreeSet::new();
        for commit in &commits {
            touched.extend(state.invalidate_publication_acks_for(commit));
            state.apply_removals(commit);
        }
        let mut stamped = Vec::new();
        for commit in commits {
            stamped.extend(state.apply_upserts_and_receipt(commit));
        }
        for root in touched {
            state.refresh_root_bounds(root);
        }
        stamped
    }

    /// 把一批 current overlay 的改动整体装进去。提交时不做准入判断——根数上限由 write-behind
    /// 在发布 / durable ACK 之后**事后**收（[`Self::enforce_root_limit`]），装进来的这一批本来就
    pub fn try_commit_current(&self, commits: Vec<ProjectionCommit>) -> Vec<(RefNo, RootReceipt)> {
        if commits.iter().all(ProjectionCommit::is_empty) {
            return Vec::new();
        }
        let mut scopes = self.write(LockLane::Current);
        let state = scopes.entry(ScopeKey::Current).or_default();

        let mut touched = BTreeSet::new();
        for commit in &commits {
            touched.extend(state.invalidate_publication_acks_for(commit));
            state.apply_removals(commit);
        }
        let mut stamped = Vec::new();
        for commit in commits {
            stamped.extend(state.apply_upserts_and_receipt(commit));
        }
        for root in touched {
            state.refresh_root_bounds(root);
        }
        stamped
    }

    pub fn current_counts(&self) -> (usize, usize) {
        self.read(LockLane::Current)
            .get(&ProjectionScope::Current.key())
            .map(|state| (state.geometries.len(), state.receipts.len()))
            .unwrap_or_default()
    }

    /// `Current` 作用域此刻的体量与**估算**字节（d-149 观测用，`/health.model_cache.overlay`）。
    pub fn overlay_footprint(&self) -> OverlayFootprint {
        let scopes = self.read(LockLane::Current);
        scopes
            .get(&ScopeKey::Current)
            .map(footprint_of)
            .unwrap_or_default()
    }

    /// 每一格 `Historical(<key>)` 作用域此刻的体量（内存控制计划 P4，`/health.model_cache.historical`）：
    /// 与 [`Self::overlay_footprint`] 同一把尺，按键升序。查时现算、不落库。
    pub fn historical_footprint(&self) -> Vec<HistoricalScopeFootprint> {
        let scopes = self.read(LockLane::All);
        let mut out: Vec<HistoricalScopeFootprint> = scopes
            .iter()
            .filter_map(|(key, state)| match key {
                ScopeKey::Historical(snapshot_key) => Some(HistoricalScopeFootprint {
                    snapshot_key: snapshot_key.clone(),
                    footprint: footprint_of(state),
                }),
                ScopeKey::Current => None,
            })
            .collect();
        out.sort_by(|a, b| a.snapshot_key.cmp(&b.snapshot_key));
        out
    }

    /// 当前投影里某个库的提交纪元，配合 [`Self::restore_dbnum`] 用。
    pub fn commit_epoch(&self, dbnum: u32) -> u64 {
        self.read(LockLane::Current)
            .get(&ProjectionScope::Current.key())
            .and_then(|state| state.commit_epochs.get(&dbnum).copied())
            .unwrap_or(0)
    }

    /// Retire a confirmed-missing current root only if no publication occurred
    /// since the caller began its source point lookup. Never scan other roots
    /// or remove another database's projection. Historical scopes are untouched.
    /// 不同。但这根的 ACK / 提交序号 / 失效标记要跟回执一起掉（2026-09-22 审核 D3）：此前只删记录与回执，
    #[cfg(test)]
    pub(crate) fn evict_missing_root(&self, root: RefNo, expected_epoch: u64) -> bool {
        let dbnum = root.dbno();
        let mut scopes = self.write(LockLane::Current);
        let Some(state) = scopes.get_mut(&ProjectionScope::Current.key()) else {
            return expected_epoch == 0;
        };
        if state.commit_epochs.get(&dbnum).copied().unwrap_or(0) != expected_epoch {
            return false;
        }
        let ids = state.record_ids_under(root);
        for id in ids {
            if state
                .geometries
                .get(&id)
                .is_some_and(|row| row.dbnum == dbnum)
            {
                state.remove(&id);
            }
        }
        let packed = packed_refno(root);
        state.publication_acks.remove(&packed);
        state.commit_ticks.remove(&packed);
        state.invalidated_roots.remove(&packed);
        state.root_bounds.remove(&packed);
        if state.receipts.remove(&packed).is_some() {
            state.bump_epoch(dbnum);
        }
        true
    }

    /// Restore a complete published database image without executing generation.
    /// The replacement is atomic to all readers of the process projection.
    #[must_use = "换不进去要重读镜像，不能当成已恢复"]
    #[cfg(test)]
    pub(crate) fn restore_dbnum(
        &self,
        dbnum: u32,
        records: Vec<ProjectedGeometry>,
        receipts: Vec<(RefNo, RootReceipt)>,
        expected_epoch: u64,
    ) -> bool {
        let mut scopes = self.write(LockLane::Current);
        let state = scopes.entry(ProjectionScope::Current.key()).or_default();
        if state.commit_epochs.get(&dbnum).copied().unwrap_or(0) != expected_epoch {
            return false;
        }
        state.room_baselines.remove(&dbnum);
        let old = state
            .geometries
            .values()
            .filter(|record| record.dbnum == dbnum)
            .map(|record| record.record_id.clone())
            .collect::<Vec<_>>();
        for id in old {
            state.remove(&id);
        }
        let old_lines = state
            .lines
            .values()
            .filter(|line| line.dbnum == dbnum)
            .map(|line| line.record_id.clone())
            .collect::<Vec<_>>();
        for id in old_lines {
            state.remove_line(&id);
        }
        state
            .line_roots_committed
            .retain(|packed| RefNo::new((*packed >> 32) as u32, *packed as u32).dbno() != dbnum);
        state.receipts.retain(|_, receipt| {
            receipt
                .model_target
                .as_ref()
                .is_none_or(|target| target.design.dbnum != dbnum)
        });
        state
            .invalidated_roots
            .retain(|packed| RefNo::new((*packed >> 32) as u32, *packed as u32).dbno() != dbnum);
        state.publication_acks.retain(|_, ack| ack.dbnum != dbnum);
        state.stray_generations_written.remove(&dbnum);
        state.published_sesno.remove(&dbnum);
        for record in records {
            state.insert(record);
        }
        for (root, receipt) in receipts {
            let session = state.published_sesno.entry(dbnum).or_default();
            *session = (*session).max(receipt.source_sesno);
            let packed = packed_refno(root);
            state.invalidated_roots.remove(&packed);
            state.receipts.insert(packed, receipt);
            state.refresh_root_bounds(packed);
        }
        state.root_bounds.retain(|packed, _| {
            state.receipts.contains_key(packed) || state.invalidated_roots.contains(packed)
        });
        true
    }

    /// Install one complete durable root without replacing any other resident root.
    /// The caller must have validated the receipt/count and must pass the dbnum epoch
    /// makes this load retry instead of allowing an older disk image to overwrite it.
    #[must_use = "a stale root load must be retried"]
    pub(crate) fn restore_root(
        &self,
        root: RefNo,
        records: Vec<ProjectedGeometry>,
        receipt: RootReceipt,
        expected_epoch: u64,
    ) -> Option<u64> {
        let dbnum = root.dbno();
        let packed = packed_refno(root);
        let mut scopes = self.write(LockLane::Current);
        let state = scopes.entry(ScopeKey::Current).or_default();
        if state.commit_epochs.get(&dbnum).copied().unwrap_or(0) != expected_epoch {
            return None;
        }

        let loaded_ids = records
            .iter()
            .map(|record| record.record_id.clone())
            .collect::<BTreeSet<_>>();
        let stale = state
            .record_ids_under(root)
            .into_iter()
            .filter(|id| !loaded_ids.contains(id))
            .collect::<Vec<_>>();
        for id in stale {
            let shared = state.geometries.get(&id).is_some_and(|record| {
                record
                    .ancestors
                    .iter()
                    .any(|ancestor| *ancestor != packed && state.receipts.contains_key(ancestor))
            });
            if !shared {
                state.evict(&id);
            }
        }
        for record in records {
            state.insert(record);
        }
        state.clear_root_lines(root);
        state.room_baselines.remove(&dbnum);
        state.invalidated_roots.remove(&packed);
        state.receipts.insert(packed, receipt);
        state.refresh_root_bounds(packed);
        Some(state.commit_epochs.get(&dbnum).copied().unwrap_or(0))
    }

    /// Drop one resident cache entry because the durable point lookup says it no
    pub(crate) fn drop_cached_root(&self, root: RefNo) {
        let mut scopes = self.write(LockLane::Current);
        let Some(state) = scopes.get_mut(&ScopeKey::Current) else {
            return;
        };
        state.drop_root(root);
    }

    /// 按根数上限收 overlay（d-149）：`Current` 作用域里有回执的根多于 `limit` 时，按最近一次
    /// 盖到这一代的根同样不在候选里（[`ScopeState::ack_is_stray_room_evidence`]，d-149 补丁）：库里有它的
    /// 几何，但「它的边是另一代算的」这句话只有这枚 ACK 说得出。`room_membership_enabled`（房间开关，
    /// （[`ScopeState::ack_owes_room_edges`]）：定向房间重算靠这枚 ACK 点名它补边。
    /// 调用时机归调用方守：每次发布之后、每次 durable ACK 记下之后（`model_write_behind`），且只在
    /// `store_mode().is_durable()` 下——嵌入 kv-mem 时 overlay 就是唯一一份。
    pub fn enforce_root_limit(
        &self,
        limit: usize,
        room_membership_enabled: bool,
    ) -> OverlayEviction {
        let mut scopes = self.write(LockLane::Current);
        let Some(state) = scopes.get_mut(&ScopeKey::Current) else {
            return OverlayEviction {
                limit,
                ..Default::default()
            };
        };
        let resident_before = state.receipts.len();
        let evicted = state.evict_acked_roots_over(limit, room_membership_enabled);
        OverlayEviction {
            limit,
            resident_before,
            evicted,
            resident_after: state.receipts.len(),
        }
    }

    /// 按根数限额累计逐出了多少根（进程起来以来）。
    pub fn overlay_evictions_total(&self) -> u64 {
        self.read(LockLane::Current)
            .get(&ScopeKey::Current)
            .map(|state| state.overlay_evictions)
            .unwrap_or(0)
    }

    /// A whole-dbnum reinitialize invalidates the process projection immediately.
    /// The epoch bump also prevents an in-flight database snapshot from restoring
    /// the pre-wipe image after this point.
    pub(crate) fn clear_dbnum(&self, _authority: &RemovalAuthority, dbnum: u32) {
        let mut scopes = self.write(LockLane::Current);
        let state = scopes.entry(ProjectionScope::Current.key()).or_default();
        state.room_baselines.remove(&dbnum);
        let old = state
            .geometries
            .values()
            .filter(|record| record.dbnum == dbnum)
            .map(|record| record.record_id.clone())
            .collect::<Vec<_>>();
        for id in old {
            state.remove(&id);
        }
        let old_lines = state
            .lines
            .values()
            .filter(|line| line.dbnum == dbnum)
            .map(|line| line.record_id.clone())
            .collect::<Vec<_>>();
        for id in old_lines {
            state.remove_line(&id);
        }
        state
            .line_roots_committed
            .retain(|packed| RefNo::new((*packed >> 32) as u32, *packed as u32).dbno() != dbnum);
        state.receipts.retain(|_, receipt| {
            // A targetless receipt is legacy/ambiguous: after any whole-dbnum
            // wipe it cannot prove ownership or freshness, so fail closed and
            receipt
                .model_target
                .as_ref()
                .is_some_and(|target| target.design.dbnum != dbnum)
        });
        state
            .invalidated_roots
            .retain(|packed| RefNo::new((*packed >> 32) as u32, *packed as u32).dbno() != dbnum);
        state.publication_acks.retain(|_, ack| ack.dbnum != dbnum);
        let receipts = &state.receipts;
        let invalidated = &state.invalidated_roots;
        state
            .commit_ticks
            .retain(|packed, _| receipts.contains_key(packed));
        state
            .root_bounds
            .retain(|packed, _| receipts.contains_key(packed) || invalidated.contains(packed));
        state
            .point_sets
            .retain(|packed, _| receipts.contains_key(packed));
        state.stray_generations_written.remove(&dbnum);
        state.stamped_room_generations.remove(&dbnum);
        state.published_sesno.remove(&dbnum);
        state.room_changes.remove(&dbnum);
        state.model_digests.remove(&dbnum);
        state.bump_epoch(dbnum);
    }

    /// 一个生成根名下、指定库的已投影几何身份。旧 `existing_geometry_ids` 的内存版。
    pub fn geometry_ids_of_root(
        &self,
        scope: ProjectionScope<'_>,
        dbnum: u32,
        root: RefNo,
    ) -> Vec<GeometryId> {
        let scopes = self.read(scope.lock_lane());
        let Some(state) = scopes.get(&scope.key()) else {
            return Vec::new();
        };
        state
            .record_ids_under(root)
            .into_iter()
            .filter_map(|record_id| state.geometries.get(&record_id))
            .filter(|record| record.dbnum == dbnum)
            .map(|record| record.geometry_id.clone())
            .collect()
    }

    /// 在同一读锁下复制整根回执与几何，避免发布或淘汰把两个版本拼在一起。
    pub fn root_snapshot(
        &self,
        scope: ProjectionScope<'_>,
        root: RefNo,
    ) -> Option<(RootReceipt, Vec<ProjectedGeometry>)> {
        let snapshot = {
            let scopes = self.read(scope.lock_lane());
            let state = scopes.get(&scope.key())?;
            let receipt = state.receipts.get(&packed_refno(root))?.clone();
            let records = state
                .record_ids_under(root)
                .into_iter()
                .filter_map(|id| state.geometries.get(&id).cloned())
                .collect();
            (receipt, records)
        };
        Some(snapshot)
    }

    /// 一个生成根名下的全部记录。按需删除路径用它。
    pub fn records_of_root(
        &self,
        scope: ProjectionScope<'_>,
        root: RefNo,
    ) -> Vec<ProjectedGeometry> {
        let current = matches!(scope, ProjectionScope::Current);
        let records = {
            let scopes = self.read(scope.lock_lane());
            let Some(state) = scopes.get(&scope.key()) else {
                return Vec::new();
            };
            state
                .record_ids_under(root)
                .into_iter()
                .filter_map(|record_id| state.geometries.get(&record_id).cloned())
                .collect()
        };
        records
    }

    /// 整个投影域的记录，按 record_id 排序。历史快照查询与落库适配器用它。
    pub fn records(&self, scope: ProjectionScope<'_>) -> Vec<ProjectedGeometry> {
        let scopes = self.read(scope.lock_lane());
        scopes
            .get(&scope.key())
            .map(|state| state.geometries.values().cloned().collect())
            .unwrap_or_default()
    }

    /// 在一把读锁下逐条过一遍这个投影域的记录，**不复制**。全 MDB 的按盒扫（反查 `room_reverse`：管身不进树，
    /// 每一库的管身记录都要对着面板的新旧盒过一遍）用它——`records()` 那种整域克隆在这里只为筛出几条。
    pub(crate) fn for_each_record(
        &self,
        scope: ProjectionScope<'_>,
        mut visit: impl FnMut(&ProjectedGeometry),
    ) {
        let scopes = self.read(scope.lock_lane());
        if let Some(state) = scopes.get(&scope.key()) {
            state.geometries.values().for_each(|record| visit(record));
        }
    }

    /// Immutable file view and its version from one read lock. Room consumers
    /// check this epoch again before committing their results.
    #[cfg(test)]
    pub(crate) fn snapshot_dbnum(&self, dbnum: u32) -> (u64, Vec<ProjectedGeometry>) {
        let scopes = self.read(LockLane::Current);
        let Some(state) = scopes.get(&ScopeKey::Current) else {
            return (0, Vec::new());
        };
        (
            state.commit_epochs.get(&dbnum).copied().unwrap_or(0),
            state
                .geometries
                .values()
                .filter(|row| row.dbnum == dbnum)
                .cloned()
                .collect(),
        )
    }

    /// 这个投影域里盖过章的生成根。落库适配器按它逐根对账。
    pub fn roots(&self, scope: ProjectionScope<'_>) -> Vec<RefNo> {
        let scopes = self.read(scope.lock_lane());
        scopes
            .get(&scope.key())
            .map(|state| {
                state
                    .receipts
                    .keys()
                    .chain(state.invalidated_roots.iter())
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(|packed| RefNo::new((packed >> 32) as u32, packed as u32))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 这个投影域里各常驻根的整根并集盒缓存（N3），按根升序。
    pub fn root_bounds(&self, scope: ProjectionScope<'_>) -> Vec<(RefNo, ProjectedRootBounds)> {
        let scopes = self.read(scope.lock_lane());
        scopes
            .get(&scope.key())
            .map(|state| {
                state
                    .receipts
                    .keys()
                    .chain(state.invalidated_roots.iter())
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .map(|packed| {
                        let bounds = state
                            .root_bounds
                            .get(&packed)
                            .copied()
                            .unwrap_or_else(|| state.compute_root_bounds(packed));
                        (RefNo::new((packed >> 32) as u32, packed as u32), bounds)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 一个祖先名下**最外层的、盖过章的生成根**（ADR-086 D1）：`/model/records` 拿一个不是生成根的节点（ZONE / SITE）来问时，
    /// 先把它展成投影里有回执的根，再按根取记录——记录的 `owner` 仍是各自的生成根，与库上 `inst_relate.in` 同口径。
    /// 判据是记录的祖先链（「自身 → 顶层」；`by_ancestor` 就是旧 `anc CONTAINS` 的索引形态）：根名下任一条记录的链里，
    pub fn receipt_roots_under(&self, scope: ProjectionScope<'_>, ancestor: RefNo) -> Vec<RefNo> {
        let packed_ancestor = packed_refno(ancestor);
        let scopes = self.read(scope.lock_lane());
        let Some(state) = scopes.get(&scope.key()) else {
            return Vec::new();
        };
        if state.receipts.contains_key(&packed_ancestor) {
            return vec![ancestor];
        }
        state
            .receipts
            .keys()
            .filter(|&&packed_root| {
                let Some(record) = state
                    .by_ancestor
                    .get(&packed_root)
                    .and_then(|bucket| bucket.iter().next())
                    .and_then(|record_id| state.geometries.get(record_id))
                else {
                    return false;
                };
                let Some(at_root) = record
                    .ancestors
                    .iter()
                    .position(|&packed| packed == packed_root)
                else {
                    return false;
                };
                let above_root = &record.ancestors[at_root + 1..];
                let Some(to_ancestor) = above_root
                    .iter()
                    .position(|&packed| packed == packed_ancestor)
                else {
                    return false;
                };
                !above_root[..to_ancestor]
                    .iter()
                    .any(|packed| state.receipts.contains_key(packed))
            })
            .map(|&packed| RefNo::new((packed >> 32) as u32, packed as u32))
            .collect()
    }

    /// 一个**生成根以下**的节点（BRAN 里的一个 VALV）所属的、盖过章的生成根（ADR-086 D1 的另一半）：
    /// 就是它头上的根。节点自己就是根、节点在根之上（ZONE）、或名下一条记录都没有 → `None`
    pub fn receipt_root_above(&self, scope: ProjectionScope<'_>, node: RefNo) -> Option<RefNo> {
        let packed_node = packed_refno(node);
        let scopes = self.read(scope.lock_lane());
        let state = scopes.get(&scope.key())?;
        if state.receipts.contains_key(&packed_node) {
            return None;
        }
        let record_id = state.by_ancestor.get(&packed_node)?.iter().next()?;
        let record = state.geometries.get(record_id)?;
        let position = record
            .ancestors
            .iter()
            .position(|&packed| packed == packed_node)?;
        record.ancestors[position + 1..]
            .iter()
            .copied()
            .find(|packed| state.receipts.contains_key(packed))
            .map(|packed| RefNo::new((packed >> 32) as u32, packed as u32))
    }

    /// 删 `nodes` 这几棵子树要结算的投影：祖先链经过它们的记录，以及与这些记录有交集的常驻根。嵌套根靠
    pub(crate) fn subtree_closure(
        &self,
        scope: ProjectionScope<'_>,
        nodes: &[RefNo],
    ) -> SubtreeClosure {
        let scopes = self.read(scope.lock_lane());
        let Some(state) = scopes.get(&scope.key()) else {
            return SubtreeClosure::default();
        };
        let resident = |packed: &i64| {
            state.receipts.contains_key(packed) || state.invalidated_roots.contains(packed)
        };
        let mut records = BTreeMap::new();
        let mut removed = BTreeSet::new();
        let mut outer = BTreeSet::new();
        for node in nodes {
            let packed_node = packed_refno(*node);
            if resident(&packed_node) {
                removed.insert(packed_node);
            }
            for record_id in state.record_ids_under(*node) {
                let Some(record) = state.geometries.get(&record_id) else {
                    continue;
                };
                // 链里找不到子树根（索引与链对不上）就整条当外层：作废只摘回执，退役会把那根名下的记录全清掉。
                let split = record
                    .ancestors
                    .iter()
                    .position(|packed| *packed == packed_node)
                    .map_or(0, |position| position + 1);
                let (inside, above) = record.ancestors.split_at(split);
                removed.extend(inside.iter().copied().filter(|packed| resident(packed)));
                outer.extend(above.iter().copied().filter(|packed| resident(packed)));
                records.entry(record_id).or_insert_with(|| record.clone());
            }
            for line_id in state.line_ids_under(*node) {
                let Some(line) = state.lines.get(&line_id) else {
                    continue;
                };
                let split = line
                    .ancestors
                    .iter()
                    .position(|packed| *packed == packed_node)
                    .map_or(0, |position| position + 1);
                let (inside, above) = line.ancestors.split_at(split);
                removed.extend(inside.iter().copied().filter(|packed| resident(packed)));
                outer.extend(above.iter().copied().filter(|packed| resident(packed)));
            }
        }
        let unpack = |packed: i64| RefNo::new((packed >> 32) as u32, packed as u32);
        SubtreeClosure {
            records: records.into_values().collect(),
            outer_roots: outer.difference(&removed).copied().map(unpack).collect(),
            removed_roots: removed.into_iter().map(unpack).collect(),
        }
    }

    /// Called only after source absence and output deletion have succeeded.
    pub fn forget_retired_root(&self, scope: ProjectionScope<'_>, root: RefNo) {
        if let Some(state) = self.write(scope.lock_lane()).get_mut(&scope.key()) {
            let packed = packed_refno(root);
            state.invalidated_roots.remove(&packed);
            state.receipts.remove(&packed);
            state.publication_acks.remove(&packed);
            state.root_bounds.remove(&packed);
            state.point_sets.remove(&packed);
            state.clear_root_lines(root);
        }
    }

    /// 删掉一根的进程内投影：记录与回执同一把写锁。记录已经没了也要摘回执。
    #[doc(hidden)]
    pub fn retire_deleted_root(&self, scope: ProjectionScope<'_>, root: RefNo) -> usize {
        let mut scopes = self.write(scope.lock_lane());
        let Some(state) = scopes.get_mut(&scope.key()) else {
            return 0;
        };
        state.retire_deleted_root(root)
    }

    /// 一次删除的结算（[`Self::subtree_closure`] 分好的两类根），同一把写锁：`removed` 整根退役——记录、回执、
    pub(crate) fn retire_roots(
        &self,
        _authority: &RemovalAuthority,
        scope: ProjectionScope<'_>,
        removed: &[RefNo],
        outer: &[RefNo],
    ) -> usize {
        let mut scopes = self.write(scope.lock_lane());
        let Some(state) = scopes.get_mut(&scope.key()) else {
            return 0;
        };
        let retired = removed
            .iter()
            .map(|root| state.retire_deleted_root(*root))
            .sum();
        for root in outer {
            state.invalidate_receipt(*root);
        }
        retired
    }

    /// 这根最近一次整根提交带来的路由成员 P 点集（`pe_ptset` 行的来源）。`None` = 本进程这一世没有带着点集提交过
    /// （从库里恢复的视图、没这一格的旧产物），落库不该动它的行；`Some(空表)` = 这根没有路由成员，旧行该清。
    pub fn point_sets_of_root(
        &self,
        scope: ProjectionScope<'_>,
        root: RefNo,
    ) -> Option<Vec<crate::model::ptset_rows::ProjectedPointSet>> {
        let scopes = self.read(scope.lock_lane());
        scopes
            .get(&scope.key())?
            .point_sets
            .get(&packed_refno(root))
            .cloned()
    }

    /// 祖先/根名下的全部 3D 线框（按 `lines_by_ancestor` 索引，支持 SITE/ZONE/生成根/单件查询）。
    pub fn lines_of_root(&self, scope: ProjectionScope<'_>, root: RefNo) -> Vec<ProjectedLine> {
        let scopes = self.read(scope.lock_lane());
        let Some(state) = scopes.get(&scope.key()) else {
            return Vec::new();
        };
        state
            .line_ids_under(root)
            .into_iter()
            .filter_map(|id| state.lines.get(&id).cloned())
            .collect()
    }

    /// 本进程明确提交过线框全集的单个生成根的线框表（供落库适配器判断是清旧写新还是不动库行）。
    pub fn lines_of_exact_root_opt(
        &self,
        scope: ProjectionScope<'_>,
        root: RefNo,
    ) -> Option<Vec<ProjectedLine>> {
        let scopes = self.read(scope.lock_lane());
        let state = scopes.get(&scope.key())?;
        let packed = packed_refno(root);
        if !state.line_roots_committed.contains(&packed) {
            return None;
        }
        Some(
            state
                .lines_by_root
                .get(&packed)
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| state.lines.get(id).cloned())
                        .collect()
                })
                .unwrap_or_default(),
        )
    }

    /// 某库在进程内投影里的全部 3D 线框。
    pub fn lines_of_dbnum(&self, scope: ProjectionScope<'_>, dbnum: u32) -> Vec<ProjectedLine> {
        let scopes = self.read(scope.lock_lane());
        let Some(state) = scopes.get(&scope.key()) else {
            return Vec::new();
        };
        state
            .lines
            .values()
            .filter(|line| line.dbnum == dbnum)
            .cloned()
            .collect()
    }

    /// 某祖先/根名下的 3D 线框条目数（零克隆快路径）。
    pub fn line_count_of_root(&self, scope: ProjectionScope<'_>, root: RefNo) -> usize {
        let scopes = self.read(scope.lock_lane());
        scopes
            .get(&scope.key())
            .and_then(|state| state.lines_by_ancestor.get(&packed_refno(root)))
            .map_or(0, BTreeSet::len)
    }

    /// 查出候选 `line_id` 中哪些仍在投影里被任何线框条目引用（`.lines` 回收保护）。
    pub fn line_ids_in_use(
        &self,
        scope: ProjectionScope<'_>,
        candidates: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        if candidates.is_empty() {
            return BTreeSet::new();
        }
        let scopes = self.read(scope.lock_lane());
        let Some(state) = scopes.get(&scope.key()) else {
            return BTreeSet::new();
        };
        let mut found = BTreeSet::new();
        for line in state.lines.values() {
            if candidates.contains(&line.line_id) {
                found.insert(line.line_id.clone());
                if found.len() == candidates.len() {
                    break;
                }
            }
        }
        found
    }

    pub fn receipt(&self, scope: ProjectionScope<'_>, root: RefNo) -> Option<RootReceipt> {
        let current = matches!(scope, ProjectionScope::Current);
        let receipt = {
            let scopes = self.read(scope.lock_lane());
            scopes
                .get(&scope.key())?
                .receipts
                .get(&packed_refno(root))
                .cloned()
        };
        receipt
    }

    /// 一批根各自的回执生成会话（没有回执为 `None`），与 `roots` 逐项对应。一把读锁、不复制回执：
    /// 节点模型状态（ADR-099）与 `/model/generate` 回执的逐根会话按根数调它，一个 SITE 下可以有几千根，
    pub fn receipt_sesnos(&self, scope: ProjectionScope<'_>, roots: &[RefNo]) -> Vec<Option<u32>> {
        let scopes = self.read(scope.lock_lane());
        let Some(state) = scopes.get(&scope.key()) else {
            return vec![None; roots.len()];
        };
        roots
            .iter()
            .map(|root| {
                state
                    .receipts
                    .get(&packed_refno(*root))
                    .map(|receipt| receipt.source_sesno)
            })
            .collect()
    }

    pub fn publication_ack(
        &self,
        scope: ProjectionScope<'_>,
        root: RefNo,
    ) -> Option<RootPublicationAck> {
        let scopes = self.read(scope.lock_lane());
        scopes
            .get(&scope.key())?
            .publication_acks
            .get(&packed_refno(root))
            .cloned()
    }

    /// 只在对应 process-store 根事务已经成功提交后调用。
    #[must_use]
    pub fn record_publication_ack(
        &self,
        scope: ProjectionScope<'_>,
        root: RefNo,
        ack: RootPublicationAck,
    ) -> bool {
        let current = matches!(scope, ProjectionScope::Current);
        let durable = ack.medium.is_durable();
        let accepted = {
            let mut scopes = self.write(scope.lock_lane());
            let state = scopes.entry(scope.key()).or_default();
            let Some(receipt) = state.receipts.get_mut(&packed_refno(root)) else {
                return false;
            };
            if !ack.matches(receipt) {
                return false;
            }
            // 随根携带的房间边（ADR-073 D1 B/T3）只在 flush 的 `room_stage` 里读一次；ACK 记下 = 那些边已经
            // 在库里，回执上这份从此没有读者——一根几百构件的边是几十 KB 字串，默认 50,000 根常驻时是
            // overlay 里最大的一块隐形常驻（不在 `approx_bytes` 的记录账里）。摘掉（内存控制计划 P7，
            receipt.room = None;
            state.publication_acks.insert(packed_refno(root), ack);
            true
        };
        accepted
    }

    /// Whether this root has a memory overlay newer or different from the exact
    /// content identity last confirmed by the durable store.
    pub fn root_needs_persist(&self, root: RefNo) -> bool {
        let scopes = self.read(LockLane::Current);
        let Some(state) = scopes.get(&ScopeKey::Current) else {
            return false;
        };
        let Some(receipt) = state.receipts.get(&packed_refno(root)) else {
            return false;
        };
        !state
            .publication_acks
            .get(&packed_refno(root))
            .is_some_and(|ack| ack.matches(receipt))
    }

    /// Current-memory roots of one database whose exact receipt has not yet
    /// been acknowledged by the durable store. Never reads or hydrates RocksDB.
    #[cfg(test)]
    pub(crate) fn pending_roots_of_dbnum(&self, dbnum: u32) -> Vec<RefNo> {
        self.roots(ProjectionScope::Current)
            .into_iter()
            .filter(|root| root.dbno() == dbnum && self.root_needs_persist(*root))
            .collect()
    }

    /// Remove only the publication marker for a root while retaining its
    /// generated records.  A caller uses this when an external durability gate
    /// (the mirror spool) fails after projection commit: later `ensure` calls
    /// must retry publication instead of treating the in-memory rows as done.
    pub fn invalidate_receipt(&self, scope: ProjectionScope<'_>, root: RefNo) {
        if let Some(state) = self.write(scope.lock_lane()).get_mut(&scope.key()) {
            state.invalidate_receipt(root);
        }
    }

    /// Invalidate every publication marker in a projection scope without
    /// discarding the records that are still safe to display: the next `ensure`
    /// the projection current again.
    #[cfg(test)]
    pub(crate) fn invalidate_all_receipts(&self, scope: ProjectionScope<'_>) -> usize {
        let mut scopes = self.write(scope.lock_lane());
        let Some(state) = scopes.get_mut(&scope.key()) else {
            return 0;
        };
        let invalidated = state.receipts.len();
        state
            .invalidated_roots
            .extend(state.receipts.keys().copied());
        state.receipts.clear();
        state.publication_acks.clear();
        state.stray_generations_written.clear();
        invalidated
    }

    /// 只作废**一个库**的发布回执与 ACK，记录照旧可显示（lazy-startup L4：文件变化只让对应
    /// dbnum 失效，母计划不变量 7）。根归哪个库由它自己的 refno 位解码定（不变量 1）；
    /// 别的库一个回执都不碰——8000 保存了，7998 的根仍然是「已发布」。
    pub fn invalidate_receipts_of_dbnum(&self, scope: ProjectionScope<'_>, dbnum: u32) -> usize {
        let mut scopes = self.write(scope.lock_lane());
        let Some(state) = scopes.get_mut(&scope.key()) else {
            return 0;
        };
        let belongs = |packed: &i64| {
            aios_e3d_record::refno_route::refno_dbnum_of(RefNo::new(
                (*packed >> 32) as u32,
                *packed as u32,
            )) == Some(dbnum)
        };
        let before = state.receipts.len();
        state
            .invalidated_roots
            .extend(state.receipts.keys().filter(|key| belongs(key)).copied());
        state.receipts.retain(|packed, _| !belongs(packed));
        state.publication_acks.retain(|packed, _| !belongs(packed));
        state.stray_generations_written.remove(&dbnum);
        before - state.receipts.len()
    }

    /// 某个库已投影过的最高源会话。旧 `persisted_e3d_session` 的内存版。
    pub fn published_sesno(&self, scope: ProjectionScope<'_>, dbnum: u32) -> Option<u32> {
        let scopes = self.read(scope.lock_lane());
        scopes
            .get(&scope.key())?
            .published_sesno
            .get(&dbnum)
            .copied()
    }

    /// 一个根的投影是否完整：记录数与回执相符，且每条记录的 mesh 文件都还在盘上。
    /// `published_root_projection_complete` 检查的是同一件事：投影里点名的网格必须真的存在，
    pub fn root_projection_complete(
        &self,
        scope: ProjectionScope<'_>,
        root: RefNo,
        mesh_dir: &Path,
    ) -> bool {
        let scopes = self.read(scope.lock_lane());
        let Some(state) = scopes.get(&scope.key()) else {
            return false;
        };
        let Some(receipt) = state.receipts.get(&packed_refno(root)) else {
            return false;
        };
        let record_ids = state.record_ids_under(root);
        if record_ids.len() != receipt.geometry_count {
            return false;
        }
        record_ids.into_iter().all(|record_id| {
            state
                .geometries
                .get(&record_id)
                .is_some_and(|record| mesh_dir.join(format!("{}.mesh", record.mesh_id)).is_file())
        })
    }

    /// 丢掉一整个投影域（历史快照过期即丢）。共享的 mesh 文件不动——它们是内容寻址的，
    pub fn drop_scope(&self, scope: ProjectionScope<'_>) {
        self.write(scope.lock_lane()).remove(&scope.key());
    }

    #[cfg(test)]
    pub(crate) fn reset(&self) {
        self.write(LockLane::All).clear();
    }
}

#[cfg(test)]
mod tests;
