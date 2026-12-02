//! 模型生成的进程内投影存储。
//!
//! `e3d-model` 生成出来的几何过去直接拼成 SurrealDB 发布事务写进 `SUL_DB`。现在生成
//! 只写这里：一张按投影域分区的进程内记录表。**落库是另一层适配器
//! （[`crate::fast_model::model_db_adapter`]）的事**——本模块与 `e3d_model_service` 都不认识
//! 数据库，也不渲染任何 SQL。
//!
//! 记录的形状是「原来那条发布事务写出去的东西」的结构化版本：一条 `ProjectedGeometry`
//! 携带原来分散在 `inst_relate` / `tubi_relate` / `inst_info` / `aabb` / `trans` 五张表里的
//! 同一份内容（几何身份、来源 PE、祖先链、世界盒与世界变换、mesh 身份、图元共享信息），
//! 适配器照它拼库行即可，不必回头再算一遍。
//!
//! 三条与旧发布事务逐条对应的语义，这里照搬：
//!
//! - **投影域分区**（`ProjectionScope`）。原来靠 `snapshot_key` 字段与 `hist_` 前缀把历史
//!   快照与当前投影隔在同一批表里；这里换成分区，记录 id 因此不再需要前缀。
//! - **管身分支重置**。一个 BRAN 的隐式管身是整段重写的，原来发布前先
//!   `DELETE pe:⟨branch⟩->tubi_relate`；这里是 `ProjectionCommit::tube_branch_resets`。
//! - **根回执**（`RootReceipt`）。原来是 `gen_root` 行上的 `published_model_target` /
//!   `published_manifest_hash` / `published_geometry_count`，用来在目标没变时跳过整根重算。
//!   `gen_root` 的 revision CAS 没有跟过来：那把锁护的是多个进程抢同一个库行，进程内投影
//!   没有那个竞争。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
use e3d_model::primitive_instance::PrimitiveMeshKey;
use glam::DMat4;
use serde::{Deserialize, Serialize};

use crate::data_interface::projection_removal::RemovalAuthority;
use crate::fast_model::e3d_mesh_store::LineKind;
use crate::fast_model::e3d_model_service::ModelTarget;

/// 一条记录落在哪个投影域里。
///
/// 借用形，跟着调用点走；存储内部换成 [`ScopeKey`] 持有。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionScope<'a> {
    /// 生产投影：Plant UI 当前看到的那一份。
    Current,
    /// 一次按需历史快照，键是 `<refno>@<sesno>`。
    Historical(&'a str),
}

impl ProjectionScope<'_> {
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
        let refno = crate::data_interface::generation_root::refno_from_e3d(self.source_refno);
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
///
/// 按构造与 [`ProjectedGeometry`] 完全隔离：绝不进入 `geometries` / `GLOBAL_AABB_TREE` /
/// 房间归属 / 碰撞净距 / 体积统计。端点坐标落内容寻址 `<meshes_dir>/<line_id>.lines`，
/// 同 `(root, kind)` 共享同一个 `.lines` 文件以避免万级轴网产生零碎文件。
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
    /// 收拢（`room_model::merge_root_edges`），flush 的 `room_stage` 过了三道闸就拿它渲染、不再回读 `.mesh` 现算。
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

/// [`CarriedRoomEdges`] 里的一条：`room_model::ElementRoomEdge` 的 wire 形（`RefnoEnum` 没有 serde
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
///
/// 它故意不落 durable 控制面：kv-mem 重启后模型、边和 ACK 一起消失。几何 [`RootReceipt`]
/// 仍表示候选投影；只有 process-store 事务成功后才补这枚 ACK。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootPublicationAck {
    pub dbnum: u32,
    pub source_sesno: u32,
    pub geometry_count: usize,
    /// Durable content identity. `sesno` alone is insufficient when a
    /// generator/catalogue change republishes a root at the same source session.
    pub manifest_hash: String,
    pub model_target: Option<ModelTarget>,
    pub room_membership: bool,
    pub room_generation: Option<String>,
    pub medium: crate::fast_model::model_db_adapter::PersistMedium,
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
///
/// 它**不改存储的删除行为**：`ScopeState::apply_removals` 一向只删 [`ProjectionCommit::removals`]
/// 与 [`ProjectionCommit::tube_branch_resets`] 点名的那些，从来不拿「缺席」当删除。
/// 它管的是**上游有没有资格用缺席推出删除**——今天 `generate_refs` 就是这么算 `removals` 的
/// （`上一版有的 \ 这一版生成的`），那条推导只有在 `upserts` 确实是这根全集时才成立。
/// 单元级发布只重建变了的那几件，同一条推导会把没重建的全删掉，而且两边都不报错。
///
/// 于是这一格的用处有三个：① 让一笔提交自己说得清它是哪一种，不靠调用点上下文去猜；
/// ② 给「缺席推删除」那条推导一个能被机器钉住的前提（见 `e3d_model_service::whole_root_removals`）；
/// ③ 告诉存储这笔提交的回执**该由谁盖章**（ADR-080 D5，见 [`CommitScope::Partial`]）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommitScope {
    /// `upserts` 是这根的全集：缺席 = 删除，上游可以做差。今天所有生产提交都是这一档。
    /// 回执照调用方写的原样入库——`upserts` 就是整根，调用方在锁外算的章就是对的。
    #[default]
    WholeRoot,
    /// 只点名了这几件：**缺席什么也不证明**，要删什么必须显式写进 `removals`。
    ///
    /// 带回执时，回执的 `manifest_hash` / `geometry_count` **由存储在写锁里盖**（ADR-080 D5）：
    /// `upserts` 只是这根的一角，整根的章只能在 delta 落进去之后、按此刻这根名下的全部记录算；
    /// 锁外先读 `records_of_root` 再算再提交，读与提交之间还有别的写入者（另一批提交、淘汰、
    /// 整库清空），算出来的章对的是一个已经不存在的版本。所以调用方在这两格填什么都只是占位，
    /// 会被覆盖；`source_sesno` / `model_target` / `published_via` 照调用方的。要拿盖完的那份，
    /// 用 [`ModelMemoryStore::commit`] / [`ModelMemoryStore::try_commit_current`] 的返回值。
    Partial,
}

/// 一根（或一次增量）要落进存储的全部改动。攒齐一批再一次提交，一批就是一个原子边界。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectionCommit {
    /// 这根的路由成员 / NOZZ 的目录 P 点集，每件一条（[`crate::fast_model::ptset_rows`]）。只有整根重生成的
    /// `WholeRoot` 提交带（`Some`）：存储按根**整批替换**，`Some(空表)` 也替换（成员全没了就是没有行）。
    /// `None` = 这笔没带（只重盖章的 `cached_root_commit`、局部提交、盘上没有这一格的旧产物），存储里已有的不动。
    /// 存储里只有本进程这一世真带过点集的根才有条目，落库对「没条目」的根不动库里的 `pe_ptset` 行。
    #[serde(default)]
    pub point_sets: Option<Vec<crate::fast_model::ptset_rows::ProjectedPointSet>>,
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
    /// 磁盘上那些没有这一格的旧产物（`model_artifact`）反序列化后也落在 `WholeRoot`，
    /// 与它们被写下时的语义一致。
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
    point_sets: BTreeMap<i64, Vec<crate::fast_model::ptset_rows::ProjectedPointSet>>,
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
    /// 点不到——`room_recompute::request_for_task` 见了就整库。随本库 ACK 整体作废一并清掉。
    stray_generations_written: BTreeMap<u32, BTreeSet<String>>,
    /// 收尾那一笔最近一次把 `dbnum_watermark.model_room_generation` 盖成了哪一代（`task_end::commit_task_end_on`
    /// 成功之后记；`Cleared` 记成没有）。与 `stray_generations_written` 合起来判一枚 ACK 是不是 F3 的证据
    /// （[`ScopeState::ack_is_stray_room_evidence`]）：房间代号是本进程写过的 stray 代号、库上又还没盖到这一代
    /// ——这样的根不进按根数限额的逐出候选，它的 ACK 是 `room_recompute::stale_acked_roots` 与
    /// `query_service::room_calculation_status` 点得到它的唯一证据（d-149 补丁，2026-09-22）。
    stamped_room_generations: BTreeMap<u32, String>,
    model_digests: BTreeMap<u32, [u8; 32]>,
    /// 生成根 → 最近一次盖回执的序号（单调计数，不是时刻）。按根数限额逐出时的 LRU 键
    /// （[`ModelMemoryStore::enforce_root_limit`]，d-149）：读不刷新它——被逐出的根读路直读
    /// RocksDB，刷新读序只会让「常读的旧根」把「刚生成的新根」挤出去。
    commit_ticks: BTreeMap<i64, u64>,
    next_commit_tick: u64,
    /// 按根数限额累计逐出了多少根（`/health.model_cache.overlay_evicted_total`）。
    overlay_evictions: u64,
    /// 常驻记录的估算堆字节（[`approx_record_bytes`] 之和）：插入加、删除减，
    /// [`ModelMemoryStore::overlay_footprint`] O(1) 读它——观测用，不落任何地方。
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
        use sha2::{Digest, Sha256};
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
                    || crate::fast_model::spatial_query::is_negative_noun(&record.noun)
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
    /// 房间发布不能把「库里本来就没有了」当成源模型的一次删除。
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
    /// upserts 落完之后由 [`Self::stamp_partial_receipt`] 就地重算——与落 delta 在同一把写锁里，
    /// 中间插不进任何别的写入者（ADR-080 D5）。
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
            self.line_roots_committed.insert(packed_root);
            self.insert_line(line);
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
    /// 记录（嵌套根共有的记录归另一个回执继续持有）。这是缓存态的收回，不是生成出来的删除 delta
    /// ——库里那一份不动，读路对这根从此直读 RocksDB。
    ///
    /// 共有判定按记录的祖先链查回执表（O(祖先数 × log 回执数)），**不是**按回执表查祖先链：后者对不共有的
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
    ///
    /// 只摘记录、留下回执，`/model/records` 会报
    /// `memory overlay root … is incomplete: receipt expects N, store has 0`。
    /// 记录已经是 0 的再次删除仍然要把残留回执摘掉，否则第二次删除回执是
    /// `deleted`、读侧却继续报 incomplete。不碰共享 `.mesh`。
    /// 与 [`Self::drop_root`] 不同：这是生成出来的删除，记录走 `remove`（进房间变化账），
    /// 并且这根名下的记录全部摘掉，不因嵌套回执而留下。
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
    /// （`stamped_room_generations`）不是这一代。`room_recompute::request_for_task` 靠「本进程写过的根 ACK 都在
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
    /// `room_recompute::stale_acked_roots` 会点名它（没算房间的 `None` 也算 stale），下一个定向任务给它补边
    /// ——逐出了它，`acked_roots` 从此不列它，定向任务再也点不到，边一直缺到下一次整库
    /// （d-149 补丁 D7，2026-09-22）。开关关着时房间边没人问，不算欠。
    fn ack_owes_room_edges(ack: &RootPublicationAck, room_membership_enabled: bool) -> bool {
        room_membership_enabled && !(ack.room_membership && ack.room_generation.is_some())
    }

    /// 按根数限额逐出（d-149）：候选 = 有回执、且 durable ACK 与回执逐字相符的根（库里已经有
    /// 这一版，逐出不丢任何东西）；按最近一次盖回执的先后，最旧的先出，出到根数 ≤ `limit` 或候选
    /// 用尽为止。没落盘的（ACK 缺 / 不符 / 介质不是 durable）永远不在候选里；ACK 是 F3 证据的
    /// （[`Self::ack_is_stray_room_evidence`]）与开关开着却还欠房间边的（[`Self::ack_owes_room_edges`]）
    /// 也不在——库里有它的几何，却没有「它的边是另一代算的 / 还没算」这句话。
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
    ///
    /// 只在写锁里、且 `removals` / `tube_branch_resets` / `upserts` 都已落地之后调用——这是
    /// 「应用 delta + 重算 `manifest_hash` + 盖回执」三步成为一个原子操作的全部依据。记录集合与
    /// [`ModelMemoryStore::root_projection_complete`] 用同一把尺子（`record_ids_under`），所以盖出来的
    /// `geometry_count` 正好是它随后要核的那个数；配方与重生成 / 刚体前移同一份
    /// （`e3d_model_service::manifest_hash_of`），三条路对同一批记录算出同一个章。
    fn stamp_partial_receipt(&self, root: RefNo, receipt: &mut RootReceipt) {
        let record_ids = self.record_ids_under(root);
        let records = record_ids.iter().filter_map(|id| self.geometries.get(id));
        let (manifest_hash, geometry_count) =
            crate::fast_model::e3d_model_service::manifest_hash_of(records)
                .expect("projection is serializable");
        receipt.manifest_hash = manifest_hash;
        receipt.geometry_count = geometry_count;
        receipt.published_line_count = self
            .lines_by_root
            .get(&packed_refno(root))
            .map_or(0, BTreeSet::len);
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
///
/// 只统计 `mesh_id` 非空、非负几何、非 `invalid` 直管段的记录；若该根名下存在坐标非有限或反向的
/// 有效记录，置 `has_invalid_bounds = true`，调用方不得凭 `bounds` 粗筛跳过它。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ProjectedRootBounds {
    pub bounds: Option<[[f32; 3]; 2]>,
    pub has_invalid_bounds: bool,
}

/// 删几棵子树要结算的投影（[`ModelMemoryStore::subtree_closure`]）。根都是常驻的（有回执或已作废），
/// 按打包 refno 升序（与 [`ModelMemoryStore::roots`] 同序）。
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
/// 字节是**估算**——查时现算、不落任何地方，给 `/health` 对着 RSS 看的。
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
/// 回执与 ACK 走一遍（根的量级）。`Current` 与每一格 `Historical` 同一把尺。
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
/// 加上 `geometries` 键、`by_source`、每个祖先一份 `by_ancestor`、管身一份 `by_tube_branch` 里的
/// `record_id` 副本与 B 树节点。按长度不按容量——是给人对 RSS 的估算，不是分配器审计。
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

/// 一份 [`ModelTarget`] 的字串堆字节（回执与 ACK 各带一份）。
fn approx_model_target_bytes(target: Option<&ModelTarget>) -> usize {
    let Some(target) = target else {
        return 0;
    };
    let file = |file: &crate::fast_model::e3d_model_service::ModelFileTarget| {
        std::mem::size_of_val(file) + file.db_type.len() + file.file.len() + file.digest.len()
    };
    target.project.len()
        + target.template_attlib_digest.len()
        + target.generator_fingerprint.len()
        + target.tessellation_profile.len()
        + file(&target.design)
        + target.catalogue.iter().map(file).sum::<usize>()
}

/// 进程内的模型投影存储。生成侧只写它，读侧（历史快照查询、按需删除、落库适配器）
/// 只读它。按数量不按字节收（字节只在 `/health` 上估算，[`Self::overlay_footprint`]）：
/// `Current` 作用域按根数——`model_overlay_max_roots` **默认 50,000**（ADR-082 D5；写 0 才无界），
/// 超了只逐出已 durable ACK 的根（[`Self::enforce_root_limit`]），未落盘的一条不丢；
/// `Historical(*)` 作用域按格数——`model_historical_snapshots_max` 默认 16（`HistoricalModelStore` 守）。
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
        self.read()
            .get(&ScopeKey::Current)
            .is_some_and(|state| state.room_baselines.contains(&dbnum))
    }

    /// 记下「本进程这一世按 `generation` 写进了 `dbnum` 的 `model_room_stray_generations`」——
    /// `model_db_adapter::note_stray_generation_written` 在那一句随本组提交成功之后调（F3 落库收口）。
    pub(crate) fn note_stray_generation_written(&self, dbnum: u32, generation: &str) {
        let mut scopes = self.write();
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
        let mut scopes = self.write();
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
    ///
    /// 库上那一格整表清掉，这一层镜像若还留着旧代号，[`ScopeState::ack_is_stray_room_evidence`] 会把
    /// 那个旧代号的 ACK 当成「库上已经是这一代」放行逐出——而它正是「那几根的边是另一代算的」的唯一证据
    /// （`room_recompute::request_for_task` 的空段定向准入与 `query_service::room_calculation_status` 的
    /// 一票否决都靠它，逐出了就会把另一代算的边当成这一代的）。整表清 = 镜像整表清；逐库清（`Cleared`）
    /// 走 [`Self::note_room_generation_stamped`] 传 `None`。不改任何 ACK、不动 `stray_generations_written`。
    pub(crate) fn clear_stamped_room_generations(&self) {
        let mut scopes = self.write();
        let state = scopes.entry(ScopeKey::Current).or_default();
        state.stamped_room_generations.clear();
    }

    #[cfg(test)]
    pub(crate) fn stamped_room_generation_for_test(&self, dbnum: u32) -> Option<String> {
        self.read()
            .get(&ScopeKey::Current)
            .and_then(|state| state.stamped_room_generations.get(&dbnum).cloned())
    }

    /// 本进程这一世写进 `dbnum` 那一格的代号（字典序）。重启 / 本库 ACK 整体作废之后为空。
    pub(crate) fn stray_generations_written(&self, dbnum: u32) -> Vec<String> {
        self.read()
            .get(&ScopeKey::Current)
            .and_then(|state| state.stray_generations_written.get(&dbnum))
            .map(|generations| generations.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Ref0 is not a dbnum. Resolve requested sources against the resident
    /// per-db indexes rather than guessing ownership or querying database geometry.
    pub(crate) fn room_records_for_members(
        &self,
        members: &BTreeSet<i64>,
    ) -> Vec<ProjectedGeometry> {
        let scopes = self.read();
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
        let scopes = self.read();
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
        let mut scopes = self.write();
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

    fn read(&self) -> RwLockReadGuard<'_, HashMap<ScopeKey, ScopeState>> {
        self.scopes
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, HashMap<ScopeKey, ScopeState>> {
        self.scopes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 一次提交一批改动。整批在同一把写锁下落地——一个 cohort 是一个原子边界，
    /// 与旧发布事务的 `BEGIN … COMMIT` 同一条纪律。
    ///
    /// 返回这一批**实际入库**的回执，按提交顺序。`WholeRoot` 的就是调用方递进来的那份；
    /// `Partial` 的 `manifest_hash` / `geometry_count` 是在这把锁里、delta 落完之后重算的
    /// （ADR-080 D5），调用方手里那份是占位——要登记 durable 身份、要对 ACK，都得拿这里返回的。
    pub fn commit(
        &self,
        scope: ProjectionScope<'_>,
        commits: Vec<ProjectionCommit>,
    ) -> Vec<(RefNo, RootReceipt)> {
        if commits.iter().all(ProjectionCommit::is_empty) {
            return Vec::new();
        }
        let mut scopes = self.write();
        let state = scopes.entry(scope.key()).or_default();
        // All roots describe one target snapshot. During reparenting the old
        // root removes the same identity that the new root upserts. Retire the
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
    /// 还没落盘、不在候选里；这里只是 [`Self::commit`] 钉死在 `Current` 作用域上的形态。
    /// 返回值同 [`Self::commit`]：实际入库的回执。
    pub fn try_commit_current(&self, commits: Vec<ProjectionCommit>) -> Vec<(RefNo, RootReceipt)> {
        if commits.iter().all(ProjectionCommit::is_empty) {
            return Vec::new();
        }
        let mut scopes = self.write();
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
        self.read()
            .get(&ProjectionScope::Current.key())
            .map(|state| (state.geometries.len(), state.receipts.len()))
            .unwrap_or_default()
    }

    /// `Current` 作用域此刻的体量与**估算**字节（d-149 观测用，`/health.model_cache.overlay`）。
    /// 查时现算、不缓存、不落库：记录那一半是插入 / 删除时随手记的账（`record_bytes`，O(1)），
    /// 回执与 ACK 在读锁里走一遍（根的量级，十万级也只是几毫秒）。估算口径见 [`approx_record_bytes`]；
    /// 盘上的网格不在里面。
    pub fn overlay_footprint(&self) -> OverlayFootprint {
        let scopes = self.read();
        scopes
            .get(&ScopeKey::Current)
            .map(footprint_of)
            .unwrap_or_default()
    }

    /// 每一格 `Historical(<key>)` 作用域此刻的体量（内存控制计划 P4，`/health.model_cache.historical`）：
    /// 与 [`Self::overlay_footprint`] 同一把尺，按键升序。查时现算、不落库。
    pub fn historical_footprint(&self) -> Vec<HistoricalScopeFootprint> {
        let scopes = self.read();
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
        self.read()
            .get(&ProjectionScope::Current.key())
            .and_then(|state| state.commit_epochs.get(&dbnum).copied())
            .unwrap_or(0)
    }

    /// Retire a confirmed-missing current root only if no publication occurred
    /// since the caller began its source point lookup. Never scan other roots
    /// or remove another database's projection. Historical scopes are untouched.
    ///
    /// 记录走 `remove` 不走 `evict`：源上真没了，这是删除、要进房间变化账——与按根数限额的 `drop_root`
    /// 不同。但这根的 ACK / 提交序号 / 失效标记要跟回执一起掉（2026-09-22 审核 D3）：此前只删记录与回执，
    /// `publication_acks` / `commit_ticks` 留下孤儿——逐出候选按 `receipts` 迭代，永远收不到它们，
    /// 随源上删根数累积（症状 `/health.model_cache.overlay.acks > roots`）。
    #[cfg(test)]
    pub(crate) fn evict_missing_root(&self, root: RefNo, expected_epoch: u64) -> bool {
        let dbnum = root.dbno();
        let mut scopes = self.write();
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
    ///
    /// `expected_epoch` 是读库之前 [`Self::commit_epoch`] 的取值。读库要翻很多页、页与页
    /// 之间全是 await，而「只写内存」的按需生成同时还在往同一个库提交（`model_read_route`
    /// R2）。纪元变了就说明这份镜像已经旧了：**不换**，返回 `false` 让调用方重读——照换
    /// 的话那些只在内存里的记录会被无声抹掉，库里也没有它们。
    #[must_use = "换不进去要重读镜像，不能当成已恢复"]
    #[cfg(test)]
    pub(crate) fn restore_dbnum(
        &self,
        dbnum: u32,
        records: Vec<ProjectedGeometry>,
        receipts: Vec<(RefNo, RootReceipt)>,
        expected_epoch: u64,
    ) -> bool {
        let mut scopes = self.write();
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
    /// observed before its database read. A concurrent generation commit wins and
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
        let mut scopes = self.write();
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
        state.room_baselines.remove(&dbnum);
        state.invalidated_roots.remove(&packed);
        state.receipts.insert(packed, receipt);
        state.refresh_root_bounds(packed);
        Some(state.commit_epochs.get(&dbnum).copied().unwrap_or(0))
    }

    /// Drop one resident cache entry because the durable point lookup says it no
    /// longer exists. Shared nested-root records remain owned by their other
    /// resident receipts. This is cache state, not a generated removal delta.
    pub(crate) fn drop_cached_root(&self, root: RefNo) {
        let mut scopes = self.write();
        let Some(state) = scopes.get_mut(&ScopeKey::Current) else {
            return;
        };
        state.drop_root(root);
    }

    /// 按根数上限收 overlay（d-149）：`Current` 作用域里有回执的根多于 `limit` 时，按最近一次
    /// 盖回执的先后逐出**已 durable ACK 且与回执逐字相符**的根（库里已有这一版，读路对它直读
    /// RocksDB），最旧先出，出到 ≤ `limit` 或候选用尽。`limit == 0` = 不限，什么都不做。
    /// 没落盘的根（ACK 缺 / 不符 / 介质非 durable）不在候选里——这道闸不丢任何还没写进库的东西，
    /// 所以「全部待刷」时它收不下去，只把数字报出来。ACK 房间代号是本进程写过的 stray 代号、库上又还没
    /// 盖到这一代的根同样不在候选里（[`ScopeState::ack_is_stray_room_evidence`]，d-149 补丁）：库里有它的
    /// 几何，但「它的边是另一代算的」这句话只有这枚 ACK 说得出。`room_membership_enabled`（房间开关，
    /// 由调用方从 options 读——store 自己对配置无知）为真时，ACK 没带房间代号的根也不逐
    /// （[`ScopeState::ack_owes_room_edges`]）：定向房间重算靠这枚 ACK 点名它补边。
    ///
    /// 调用时机归调用方守：每次发布之后、每次 durable ACK 记下之后（`model_write_behind`），且只在
    /// `store_mode().is_durable()` 下——嵌入 kv-mem 时 overlay 就是唯一一份。
    pub fn enforce_root_limit(
        &self,
        limit: usize,
        room_membership_enabled: bool,
    ) -> OverlayEviction {
        let mut scopes = self.write();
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
        self.read()
            .get(&ScopeKey::Current)
            .map(|state| state.overlay_evictions)
            .unwrap_or(0)
    }

    /// A whole-dbnum reinitialize invalidates the process projection immediately.
    /// The epoch bump also prevents an in-flight database snapshot from restoring
    /// the pre-wipe image after this point.
    pub(crate) fn clear_dbnum(&self, _authority: &RemovalAuthority, dbnum: u32) {
        let mut scopes = self.write();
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
            // make that root regenerate as well.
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
        let scopes = self.read();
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
            let scopes = self.read();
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
            let scopes = self.read();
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
        let scopes = self.read();
        scopes
            .get(&scope.key())
            .map(|state| state.geometries.values().cloned().collect())
            .unwrap_or_default()
    }

    /// 在一把读锁下逐条过一遍这个投影域的记录，**不复制**。全 MDB 的按盒扫（反查 `room_reverse`：管身不进树，
    /// 每一库的管身记录都要对着面板的新旧盒过一遍）用它——`records()` 那种整域克隆在这里只为筛出几条。
    /// 闭包里不许 await、不许回头拿这把锁。
    pub(crate) fn for_each_record(
        &self,
        scope: ProjectionScope<'_>,
        mut visit: impl FnMut(&ProjectedGeometry),
    ) {
        let scopes = self.read();
        if let Some(state) = scopes.get(&scope.key()) {
            state.geometries.values().for_each(|record| visit(record));
        }
    }

    /// Immutable file view and its version from one read lock. Room consumers
    /// check this epoch again before committing their results.
    #[cfg(test)]
    pub(crate) fn snapshot_dbnum(&self, dbnum: u32) -> (u64, Vec<ProjectedGeometry>) {
        let scopes = self.read();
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
    ///
    /// 用回执而不是记录的祖先链：一根投影完（哪怕这一轮一条几何都没变）就有回执，而
    /// 祖先链只在有记录时才说得出根，空根会整个消失。
    pub fn roots(&self, scope: ProjectionScope<'_>) -> Vec<RefNo> {
        let scopes = self.read();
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
        let scopes = self.read();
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
    ///
    /// 判据是记录的祖先链（「自身 → 顶层」；`by_ancestor` 就是旧 `anc CONTAINS` 的索引形态）：根名下任一条记录的链里，
    /// 这个祖先排在根的**后面**。只看「链里有没有这个祖先」不够（GitHub #407）：问的其实是根**里面**的一个节点时，
    /// 根名下落在这个节点以下的记录，链里同样有它——那是 [`Self::receipt_root_above`] 的情形，这里不该把整根列出来。
    ///
    /// 只列最外层的（GitHub #407）：嵌套的根靠祖先链共享记录，外层根的整根快照已经含着里层根的记录，两根都列出来
    /// 每条记录就读两遍。链上根与祖先之间还有别的有回执的根，这一根就由那一根带出来，不单列；祖先自己有回执时
    /// 只有它自己。
    ///
    /// 没有记录的空根（`NoRenderableGeometry` 的回执）判不出归属，但它本来也贡献不了记录，略过。
    /// 结果按打包 refno 升序，与 [`Self::roots`] 同序。
    pub fn receipt_roots_under(&self, scope: ProjectionScope<'_>, ancestor: RefNo) -> Vec<RefNo> {
        let packed_ancestor = packed_refno(ancestor);
        let scopes = self.read();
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
    /// `/model/records` 拿叶子来问时，先找到它头上的根，再从根的记录里按祖先链筛出它名下那几条。
    ///
    /// 判据仍是祖先链（自己 → owner → … 向上）：名下任一条记录的链里，排在这个节点**之后**的第一个有回执的
    /// 就是它头上的根。节点自己就是根、节点在根之上（ZONE）、或名下一条记录都没有 → `None`
    /// （分别走精确根 / [`Self::receipt_roots_under`] / 「没生成过」那三条路）。
    pub fn receipt_root_above(&self, scope: ProjectionScope<'_>, node: RefNo) -> Option<RefNo> {
        let packed_node = packed_refno(node);
        let scopes = self.read();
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
    /// 祖先链共享记录，按链上的位置分两类：链由近到远，排在子树根之前（含子树根自己）的根整根落在子树里，
    /// 之后的是头上的外层根。子树根自己常驻也算落在里面，哪怕名下一条记录都没有。
    /// 一把读锁里按记录的祖先链反查，不逐根扫记录。
    pub(crate) fn subtree_closure(
        &self,
        scope: ProjectionScope<'_>,
        nodes: &[RefNo],
    ) -> SubtreeClosure {
        let scopes = self.read();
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
        if let Some(state) = self.write().get_mut(&scope.key()) {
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
    ///
    /// 返回摘掉的记录数。没有这个投影域时是 0。
    #[cfg(test)]
    pub(crate) fn retire_deleted_root(&self, scope: ProjectionScope<'_>, root: RefNo) -> usize {
        let mut scopes = self.write();
        let Some(state) = scopes.get_mut(&scope.key()) else {
            return 0;
        };
        state.retire_deleted_root(root)
    }

    /// 一次删除的结算（[`Self::subtree_closure`] 分好的两类根），同一把写锁：`removed` 整根退役——记录、回执、
    /// 作废标记、点集、包围盒、提交序号一起摘，记录已经没了也要摘回执；`outer` 只作废回执（同
    /// [`Self::invalidate_receipt`]），剩下的记录照旧可显示。返回退役时摘掉的记录数。
    pub(crate) fn retire_roots(
        &self,
        _authority: &RemovalAuthority,
        scope: ProjectionScope<'_>,
        removed: &[RefNo],
        outer: &[RefNo],
    ) -> usize {
        let mut scopes = self.write();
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
    ) -> Option<Vec<crate::fast_model::ptset_rows::ProjectedPointSet>> {
        let scopes = self.read();
        scopes
            .get(&scope.key())?
            .point_sets
            .get(&packed_refno(root))
            .cloned()
    }

    /// 祖先/根名下的全部 3D 线框（按 `lines_by_ancestor` 索引，支持 SITE/ZONE/生成根/单件查询）。
    pub fn lines_of_root(&self, scope: ProjectionScope<'_>, root: RefNo) -> Vec<ProjectedLine> {
        let scopes = self.read();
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
        let scopes = self.read();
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
        let scopes = self.read();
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
        let scopes = self.read();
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
        let scopes = self.read();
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
            let scopes = self.read();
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
    /// 而回执上还挂着模型目标和（落库确认之前的）房间边，逐根 [`Self::receipt`] 复制不起。
    pub fn receipt_sesnos(&self, scope: ProjectionScope<'_>, roots: &[RefNo]) -> Vec<Option<u32>> {
        let scopes = self.read();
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
        let scopes = self.read();
        scopes
            .get(&scope.key())?
            .publication_acks
            .get(&packed_refno(root))
            .cloned()
    }

    /// 只在对应 process-store 根事务已经成功提交后调用。
    ///
    /// 返回 `false` 表示写盘期间内存候选已经前移；这个旧 ACK 不得推进 durable
    /// 水位，也不得使新候选获得可淘汰资格。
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
            let mut scopes = self.write();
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
            // 承 codex/adr084-cache-followups 的 D3）：再发布一版会带新的边来，`ack.matches` 不看这一格。
            receipt.room = None;
            state.publication_acks.insert(packed_refno(root), ack);
            true
        };
        accepted
    }

    /// Whether this root has a memory overlay newer or different from the exact
    /// content identity last confirmed by the durable store.
    pub fn root_needs_persist(&self, root: RefNo) -> bool {
        let scopes = self.read();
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
        if let Some(state) = self.write().get_mut(&scope.key()) {
            state.invalidate_receipt(root);
        }
    }

    /// Invalidate every publication marker in a projection scope without
    /// discarding the records that are still safe to display: the next `ensure`
    /// must compare against and publish from the new epoch before it can call
    /// the projection current again.
    #[cfg(test)]
    pub(crate) fn invalidate_all_receipts(&self, scope: ProjectionScope<'_>) -> usize {
        let mut scopes = self.write();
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
        let mut scopes = self.write();
        let Some(state) = scopes.get_mut(&scope.key()) else {
            return 0;
        };
        let belongs = |packed: &i64| {
            crate::data_interface::refno_route::refno_dbnum_of(RefNo::new(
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
        let scopes = self.read();
        scopes
            .get(&scope.key())?
            .published_sesno
            .get(&dbnum)
            .copied()
    }

    /// 一个根的投影是否完整：记录数与回执相符，且每条记录的 mesh 文件都还在盘上。
    ///
    /// mesh 文件仍然写盘（内容寻址，不是库），所以这一条与旧
    /// `published_root_projection_complete` 检查的是同一件事：投影里点名的网格必须真的存在，
    /// 否则这根要退回全量重算。
    pub fn root_projection_complete(
        &self,
        scope: ProjectionScope<'_>,
        root: RefNo,
        mesh_dir: &Path,
    ) -> bool {
        let scopes = self.read();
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
    /// 由可达性 GC 收，不跟着某一个快照走。
    pub fn drop_scope(&self, scope: ProjectionScope<'_>) {
        self.write().remove(&scope.key());
    }

    #[cfg(test)]
    pub(crate) fn reset(&self) {
        self.write().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(record_id: &str, source: RefNo, root: RefNo, dbnum: u32) -> ProjectedGeometry {
        ProjectedGeometry {
            record_id: record_id.to_string(),
            geometry_id: GeometryId::Element {
                refno: source.to_string(),
            },
            source_refno: source,
            dbnum,
            source_sesno: 42,
            noun: "EQUI".into(),
            mesh_id: format!("mesh_{record_id}"),
            world_transform: DMat4::IDENTITY,
            world_bounds: [[0.0; 3], [1.0; 3]],
            ancestors: vec![packed_refno(source), packed_refno(root)],
            shape: ProjectedShape::Baked,
            tube: None,
        }
    }

    fn tube_record(record_id: &str, branch: RefNo, root: RefNo) -> ProjectedGeometry {
        let mut record = record(record_id, branch, root, 7997);
        record.geometry_id = GeometryId::ImpliedTube {
            container_refno: branch.to_string(),
            route_ordinal: 0,
            from_refno: "7997/1".into(),
            to_refno: "7997/2".into(),
        };
        record.tube = Some(ProjectedTube {
            route_ordinal: 0,
            from: RefNo::new(7997, 1),
            to: RefNo::new(7997, 2),
            invalid: false,
        });
        record
    }

    fn store() -> ModelMemoryStore {
        ModelMemoryStore::default()
    }

    fn receipt_for(count: usize, hash: &str) -> RootReceipt {
        RootReceipt {
            source_sesno: 12,
            model_target: None,
            manifest_hash: hash.into(),
            geometry_count: count,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        }
    }

    /// 删根必须把回执和记录一起摘掉。旧删除只按几何 id 摘记录、不盖新回执，
    /// 留下 `receipt expects 9, store has 0`；第二次删除已经没有记录可摘，回执还挂着。
    #[test]
    fn retiring_a_deleted_root_drops_a_receipt_whose_records_are_already_gone() {
        let store = store();
        let root = RefNo::new(24384, 26312);
        let other = RefNo::new(24384, 1);
        let upserts = (0..9u32)
            .map(|index| {
                let source = RefNo::new(24384, 26313 + index);
                record(&format!("24384_{}", 26313 + index), source, root, 8000)
            })
            .collect::<Vec<_>>();
        let sibling = record("24384_9", RefNo::new(24384, 9), other, 8000);
        store.commit(
            ProjectionScope::Current,
            vec![
                ProjectionCommit {
                    upserts,
                    receipt: Some((root, receipt_for(9, "nine"))),
                    ..Default::default()
                },
                ProjectionCommit {
                    upserts: vec![sibling],
                    receipt: Some((other, receipt_for(1, "one"))),
                    ..Default::default()
                },
            ],
        );

        let ids = store
            .records_of_root(ProjectionScope::Current, root)
            .into_iter()
            .map(|row| row.record_id)
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 9);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                removals: ids,
                ..Default::default()
            }],
        );
        let (torn, left) = store
            .root_snapshot(ProjectionScope::Current, root)
            .expect("torn overlay still has a receipt");
        assert_eq!(torn.geometry_count, 9);
        assert!(left.is_empty());

        assert_eq!(store.retire_deleted_root(ProjectionScope::Current, root), 0);
        assert!(store.receipt(ProjectionScope::Current, root).is_none());
        assert!(
            store
                .root_snapshot(ProjectionScope::Current, root)
                .is_none()
        );
        assert_eq!(
            store.retire_deleted_root(ProjectionScope::Current, root),
            0,
            "a second delete is a no-op"
        );
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, other).len(),
            1
        );
        assert!(store.receipt(ProjectionScope::Current, other).is_some());

        let again = (0..9u32)
            .map(|index| {
                record(
                    &format!("again_{index}"),
                    RefNo::new(24384, 27000 + index),
                    root,
                    8000,
                )
            })
            .collect::<Vec<_>>();
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: again,
                receipt: Some((root, receipt_for(9, "nine-again"))),
                ..Default::default()
            }],
        );
        assert_eq!(store.retire_deleted_root(ProjectionScope::Current, root), 9);
        assert!(
            store
                .root_snapshot(ProjectionScope::Current, root)
                .is_none()
        );
        assert!(
            store
                .records_of_root(ProjectionScope::Current, root)
                .is_empty()
        );
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, other).len(),
            1
        );
    }

    /// `Current` 里某个库、盒与给定任一盒相交的记录的构件（打包 refno）。替代 2026-09-22 删掉的每库房间
    /// 空间树 `room_members_intersecting`（没有生产读者）：这几条用例钉的是「记录换位 / 换属主 / 删除之后
    /// overlay 里谁还在、盒在哪」，不是树本身。
    fn members_intersecting(
        store: &ModelMemoryStore,
        dbnum: u32,
        bounds: &[[[f32; 3]; 2]],
    ) -> BTreeSet<i64> {
        let intersects = |a: &[[f32; 3]; 2], b: &[[f32; 3]; 2]| {
            (0..3).all(|axis| a[0][axis] <= b[1][axis] && b[0][axis] <= a[1][axis])
        };
        store
            .records(ProjectionScope::Current)
            .iter()
            .filter(|record| record.dbnum == dbnum)
            .filter(|record| {
                bounds
                    .iter()
                    .any(|probe| intersects(&record.world_bounds, probe))
            })
            .map(|record| packed_refno(record.source_refno))
            .collect()
    }

    /// ADR-080 D2：**未提及 ≠ 删除**。
    ///
    /// 存储本来就只删点名的那些，这一条把它钉住——单元级发布正要靠它：一根三件只重建一件，
    /// 另外两件必须原地不动。同时钉住 `tube_branch_resets` **不受这条约束**：它是整段重写，
    /// 一碰就清光那条分支的全部管身（D6 的冲突就在这里，不是理论上的）。
    #[test]
    fn a_partial_commit_only_removes_what_it_names() {
        let store = store();
        let root = RefNo::new(7997, 1);
        let untouched_a = record("a", RefNo::new(7997, 11), root, 7997);
        let untouched_b = record("b", RefNo::new(7997, 12), root, 7997);
        let changed = record("c", RefNo::new(7997, 13), root, 7997);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![untouched_a.clone(), untouched_b.clone(), changed.clone()],
                ..Default::default()
            }],
        );

        // 只重建第三件：另外两件一个字都没提。
        let mut rebuilt = changed.clone();
        rebuilt.world_bounds = [[5.0; 3], [6.0; 3]];
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![rebuilt.clone()],
                scope: CommitScope::Partial,
                ..Default::default()
            }],
        );
        let after = store.records_of_root(ProjectionScope::Current, root);
        assert_eq!(after.len(), 3, "没提到的两件不许因为缺席就消失");
        let bounds = |id: &str| {
            after
                .iter()
                .find(|row| row.record_id == id)
                .unwrap_or_else(|| panic!("{id} 应当还在"))
                .world_bounds
        };
        assert_eq!(bounds("a"), untouched_a.world_bounds);
        assert_eq!(bounds("b"), untouched_b.world_bounds);
        assert_eq!(bounds("c"), rebuilt.world_bounds, "点名那件要真的换掉");

        // 显式点名才删得掉。
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                removals: vec!["b".into()],
                scope: CommitScope::Partial,
                ..Default::default()
            }],
        );
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, root).len(),
            2
        );
    }

    /// ADR-080 D6：`tube_branch_resets` 与「未提及 ≠ 删除」是两条相反的规矩，
    /// 局部提交碰到某条分支的管身就得把它那几段一起带上，否则静默丢管。
    #[test]
    fn a_partial_commit_that_resets_a_branch_still_clears_every_segment_of_it() {
        let store = store();
        let root = RefNo::new(7997, 1);
        let branch = RefNo::new(7997, 21);
        let mut second = tube_record("t2", branch, root);
        second.record_id = "t2".into();
        if let GeometryId::ImpliedTube { route_ordinal, .. } = &mut second.geometry_id {
            *route_ordinal = 1;
        }
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![tube_record("t1", branch, root), second],
                ..Default::default()
            }],
        );
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, root).len(),
            2
        );

        // 只补回一段：重置清光两段，另一段就这么没了——这正是 D6 要拦的形状。
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                tube_branch_resets: vec![branch],
                upserts: vec![tube_record("t1", branch, root)],
                scope: CommitScope::Partial,
                ..Default::default()
            }],
        );
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, root).len(),
            1,
            "整段重写不吃「未提及 ≠ 删除」那条——D6 的管段完整性门要在上游挡住这个形状"
        );
    }

    /// ADR-080 D2：磁盘上那些没有 `scope` 这一格的旧 `model_artifact` 反序列化后必须落在
    /// `WholeRoot`——它们被写下时就是整根全集，读成 `Partial` 会让上游少删该删的。
    #[test]
    fn a_commit_serialized_before_the_scope_field_reads_back_as_whole_root() {
        let legacy = serde_json::json!({
            "tube_branch_resets": [],
            "removals": [],
            "upserts": [],
            "receipt": null,
        });
        let commit: ProjectionCommit = serde_json::from_value(legacy).expect("旧产物仍要读得进来");
        assert_eq!(commit.scope, CommitScope::WholeRoot);
    }

    fn shared_recipe(records: &[ProjectedGeometry]) -> (String, usize) {
        crate::fast_model::e3d_model_service::manifest_hash(records).expect("serializable")
    }

    /// ADR-080 D5：`Partial` 回执的章是存储在写锁里、delta 落完之后按这根**此刻**的全部记录盖的。
    ///
    /// 调用方在 `manifest_hash` / `geometry_count` 里填什么都只是占位；盖出来的必须等于对
    /// 「提交之后 `records_of_root`」跑一遍共用配方的结果，也必须能过
    /// `root_projection_complete` 那道「记录数 == geometry_count」的核。别的几格照调用方的。
    #[test]
    fn a_partial_receipt_is_stamped_from_the_root_as_it_stands_after_the_delta() {
        let store = store();
        let root = RefNo::new(7997, 1);
        let a = record("a", RefNo::new(7997, 11), root, 7997);
        let b = record("b", RefNo::new(7997, 12), root, 7997);
        let c = record("c", RefNo::new(7997, 13), root, 7997);
        let (whole_hash, whole_count) = shared_recipe(&[a.clone(), b.clone(), c.clone()]);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![a.clone(), b.clone(), c.clone()],
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: 42,
                        model_target: None,
                        manifest_hash: whole_hash.clone(),
                        geometry_count: whole_count,
                        published_line_count: 0,
                        published_via: "regen".into(),
                        room: None,
                    },
                )),
                ..Default::default()
            }],
        );

        // 局部提交：删 b、重建 c，a 一个字不提。章由存储盖，这里故意填一份对不上任何东西的占位。
        let mut rebuilt = c.clone();
        rebuilt.mesh_id = "mesh_c_rebuilt".into();
        rebuilt.source_sesno = 43;
        let stamped = store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                removals: vec!["b".into()],
                upserts: vec![rebuilt.clone()],
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: 43,
                        model_target: None,
                        manifest_hash: "placeholder".into(),
                        geometry_count: 0,
                        published_line_count: 0,
                        published_via: "unit".into(),
                        room: None,
                    },
                )),
                scope: CommitScope::Partial,
                ..Default::default()
            }],
        );

        let after = store.records_of_root(ProjectionScope::Current, root);
        assert_eq!(after.len(), 2, "a 留着、b 删了、c 换了");
        let (expected_hash, expected_count) = shared_recipe(&after);
        let receipt = store
            .receipt(ProjectionScope::Current, root)
            .expect("局部提交也盖章");
        assert_eq!(
            receipt.manifest_hash, expected_hash,
            "章要对得上提交之后这根的全部记录"
        );
        assert_eq!(receipt.geometry_count, expected_count);
        assert_eq!(receipt.geometry_count, after.len());
        assert_ne!(receipt.manifest_hash, "placeholder", "占位值不许入库");
        assert_ne!(receipt.manifest_hash, whole_hash, "记录变了，章就得变");
        let (direct_hash, direct_count) = shared_recipe(&[a.clone(), rebuilt.clone()]);
        assert_eq!(
            (receipt.manifest_hash.as_str(), receipt.geometry_count),
            (direct_hash.as_str(), direct_count),
            "与不经存储、直接对 [a, c'] 跑配方算出的章逐字相同"
        );
        assert_eq!(receipt.source_sesno, 43, "整根前移到 T，照调用方的");
        assert_eq!(receipt.published_via, "unit", "观测列照调用方的");
        assert_eq!(
            stamped,
            vec![(root, receipt.clone())],
            "返回值就是入库的那份，调用方靠它登记 durable 身份"
        );
    }

    /// ADR-080 实施约束 9：`WholeRoot` 一字不动——回执照调用方写的入库，存储不替它重算。
    /// 缓存命中（`cached_root_commit`）与「目标变了、清单没变」两条路都靠这一点：它们的
    /// `upserts` 是空的，替它们重算就是把一根完整的投影盖成空章。
    #[test]
    fn a_whole_root_receipt_is_stored_exactly_as_the_caller_wrote_it() {
        let store = store();
        let root = RefNo::new(7997, 1);
        let receipt = RootReceipt {
            source_sesno: 42,
            model_target: None,
            manifest_hash: "as-written".into(),
            geometry_count: 9,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        };
        let stamped = store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("a", RefNo::new(7997, 11), root, 7997)],
                receipt: Some((root, receipt.clone())),
                ..Default::default()
            }],
        );
        assert_eq!(
            store.receipt(ProjectionScope::Current, root),
            Some(receipt.clone())
        );
        assert_eq!(stamped, vec![(root, receipt)]);
    }

    /// ADR-080 D5 的「原子」二字：一边不停地发 `Partial` 提交，另一边任何一次 `root_snapshot`
    /// 读到的回执都必须描述同一次读到的那批记录——章对得上、数对得上。章要是在锁外先算好再
    /// 提交，读者迟早会撞上「记录已经是 v+1、章还是 v」的一拍。
    #[test]
    fn a_partial_receipt_never_describes_a_different_version_than_its_records() {
        let store = store();
        let root = RefNo::new(7997, 1);
        let anchor = record("anchor", RefNo::new(7997, 10), root, 7997);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![anchor],
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: 42,
                        model_target: None,
                        manifest_hash: "seed".into(),
                        geometry_count: 1,
                        published_line_count: 0,
                        published_via: "regen".into(),
                        room: None,
                    },
                )),
                ..Default::default()
            }],
        );
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            threads.spawn(|| {
                barrier.wait();
                for version in 0..2_000u32 {
                    // 偶数版：重建 one；奇数版：删 one、加 two。anchor 从头到尾没人提。
                    let (removals, upserts) = if version % 2 == 0 {
                        let mut one = record("one", RefNo::new(7997, 11), root, 7997);
                        one.mesh_id = format!("v{version}");
                        (vec!["two".to_string()], vec![one])
                    } else {
                        let mut two = record("two", RefNo::new(7997, 12), root, 7997);
                        two.mesh_id = format!("v{version}");
                        (vec!["one".to_string()], vec![two])
                    };
                    store.commit(
                        ProjectionScope::Current,
                        vec![ProjectionCommit {
                            removals,
                            upserts,
                            receipt: Some((
                                root,
                                RootReceipt {
                                    source_sesno: 43,
                                    model_target: None,
                                    manifest_hash: "placeholder".into(),
                                    geometry_count: 0,
                                    published_line_count: 0,
                                    published_via: "unit".into(),
                                    room: None,
                                },
                            )),
                            scope: CommitScope::Partial,
                            ..Default::default()
                        }],
                    );
                }
            });
            barrier.wait();
            // 读侧不能假设「我转 2000 圈，写侧一定已经交过货」。2 核的 CI runner 上读线程
            // 可能整段跑在写线程第一次 commit 之前，`observed` 就是 0，断言误报
            // （2026-10-30 CI 实测红过一次）。所以这里改成：一直读到至少撞见一次为止，
            // 上限只是防死循环的保险，不是「跑满这么多圈就该结束」。
            let mut observed = 0;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while observed == 0 && std::time::Instant::now() < deadline {
                if let Some((receipt, records)) =
                    store.root_snapshot(ProjectionScope::Current, root)
                {
                    if receipt.published_via != "unit" {
                        std::thread::yield_now();
                        continue;
                    }
                    observed += 1;
                    assert_eq!(records.len(), receipt.geometry_count);
                    assert_eq!(receipt.manifest_hash, shared_recipe(&records).0);
                }
                std::thread::yield_now();
            }
            assert!(observed > 0, "读者至少撞见一次局部提交之后的状态");
            // 撞见之后再多看一段，确保「局部提交期间读到的快照也自洽」这条在被观察到的
            // 时间窗里成立，而不是只看了一眼就结束。
            for _ in 0..2_000 {
                if let Some((receipt, records)) =
                    store.root_snapshot(ProjectionScope::Current, root)
                {
                    if receipt.published_via != "unit" {
                        continue;
                    }
                    assert_eq!(records.len(), receipt.geometry_count);
                    assert_eq!(receipt.manifest_hash, shared_recipe(&records).0);
                }
                std::thread::yield_now();
            }
        });
    }

    #[test]
    fn concurrent_root_snapshots_never_mix_receipts_and_geometry() {
        let store = store();
        let root = RefNo::new(7997, 1);
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            threads.spawn(|| {
                barrier.wait();
                for version in 0..2_000 {
                    let count = version % 2 + 1;
                    store.commit(
                        ProjectionScope::Current,
                        vec![ProjectionCommit {
                            removals: vec!["one".into(), "two".into()],
                            upserts: ["one", "two"]
                                .into_iter()
                                .take(count)
                                .map(|id| {
                                    let mut row = record(id, root, root, 7997);
                                    row.mesh_id = version.to_string();
                                    row
                                })
                                .collect(),
                            receipt: Some((
                                root,
                                RootReceipt {
                                    source_sesno: 42,
                                    model_target: None,
                                    manifest_hash: version.to_string(),
                                    geometry_count: count,
                                    published_line_count: 0,
                                    published_via: default_published_via(),
                                    room: None,
                                },
                            )),
                            ..Default::default()
                        }],
                    );
                }
            });
            barrier.wait();
            for _ in 0..2_000 {
                if let Some((receipt, records)) =
                    store.root_snapshot(ProjectionScope::Current, root)
                {
                    assert_eq!(records.len(), receipt.geometry_count);
                    assert!(
                        records
                            .iter()
                            .all(|row| row.mesh_id == receipt.manifest_hash)
                    );
                }
                std::thread::yield_now();
            }
        });
    }

    #[test]
    fn root_snapshot_keeps_receipt_and_records_from_one_commit() {
        let store = store();
        let root = RefNo::new(7997, 1);
        let publish = |manifest: &str| {
            store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    upserts: vec![record("one", root, root, 7997)],
                    receipt: Some((
                        root,
                        RootReceipt {
                            source_sesno: 42,
                            model_target: None,
                            manifest_hash: manifest.into(),
                            geometry_count: 1,
                            published_line_count: 0,
                            published_via: default_published_via(),
                            room: None,
                        },
                    )),
                    ..Default::default()
                }],
            )
        };
        publish("old");
        let (receipt, records) = store.root_snapshot(ProjectionScope::Current, root).unwrap();
        publish("new");
        assert_eq!(receipt.manifest_hash, "old");
        assert_eq!(records.len(), receipt.geometry_count);
        assert_eq!(
            store
                .root_snapshot(ProjectionScope::Current, root)
                .unwrap()
                .0
                .manifest_hash,
            "new"
        );
    }

    /// lazy-startup L4：一个库保存了，只作废**它自己**的回执与 ACK（含第二个 extent 的根——
    /// 归属按位解码，不按 word0），别的库的根仍是「已发布」；记录本身不动。
    #[test]
    fn invalidating_one_dbnum_leaves_other_dbnums_receipts_alone() {
        let store = store();
        let receipt = |sesno: u32| RootReceipt {
            source_sesno: sesno,
            model_target: None,
            manifest_hash: "manifest".into(),
            geometry_count: 1,
            published_line_count: 0,
            published_via: default_published_via(),
            room: None,
        };
        let root_8000 = RefNo::new(8_000, 100);
        let root_8000_second_extent = RefNo::new(8_000 + 0x2000, 7);
        let root_7998 = RefNo::new(7_998, 100);
        store.commit(
            ProjectionScope::Current,
            vec![
                ProjectionCommit {
                    upserts: vec![record("a", RefNo::new(8_000, 1), root_8000, 8_000)],
                    receipt: Some((root_8000, receipt(37))),
                    ..Default::default()
                },
                ProjectionCommit {
                    receipt: Some((root_8000_second_extent, receipt(37))),
                    ..Default::default()
                },
                ProjectionCommit {
                    upserts: vec![record("b", RefNo::new(7_998, 1), root_7998, 7_998)],
                    receipt: Some((root_7998, receipt(5))),
                    ..Default::default()
                },
            ],
        );
        let ack = |dbnum: u32, sesno: u32| RootPublicationAck {
            dbnum,
            source_sesno: sesno,
            geometry_count: 1,
            manifest_hash: "manifest".into(),
            model_target: None,
            room_membership: false,
            room_generation: None,
            medium: crate::fast_model::model_db_adapter::PersistMedium::Mem,
        };
        store.record_publication_ack(ProjectionScope::Current, root_8000, ack(8_000, 37));
        store.record_publication_ack(ProjectionScope::Current, root_7998, ack(7_998, 5));

        assert_eq!(
            store.invalidate_receipts_of_dbnum(ProjectionScope::Current, 8_000),
            2,
            "两个 extent 的根都归 8000"
        );
        assert!(store.receipt(ProjectionScope::Current, root_8000).is_none());
        assert!(
            store
                .receipt(ProjectionScope::Current, root_8000_second_extent)
                .is_none()
        );
        assert!(
            store
                .publication_ack(ProjectionScope::Current, root_8000)
                .is_none()
        );
        let roots = store.roots(ProjectionScope::Current);
        assert_eq!(roots.len(), 3);
        assert!(roots.contains(&root_8000));
        assert!(roots.contains(&root_8000_second_extent));
        assert!(roots.contains(&root_7998));
        store.forget_retired_root(ProjectionScope::Current, root_8000_second_extent);
        assert!(
            !store
                .roots(ProjectionScope::Current)
                .contains(&root_8000_second_extent)
        );
        assert!(store.roots(ProjectionScope::Current).contains(&root_8000));
        assert!(
            store.receipt(ProjectionScope::Current, root_7998).is_some(),
            "7998 一个回执不动"
        );
        assert!(
            store
                .publication_ack(ProjectionScope::Current, root_7998)
                .is_some()
        );
        assert_eq!(
            store
                .records_of_root(ProjectionScope::Current, root_8000)
                .len(),
            1,
            "记录照旧可显示，只有回执作废"
        );
        assert_eq!(
            store.invalidate_receipts_of_dbnum(ProjectionScope::Current, 8_000),
            0,
            "第二次没有可作废的"
        );
        assert_eq!(
            store.invalidate_receipts_of_dbnum(ProjectionScope::Current, 5_052),
            0,
            "没发布过根的库作废 0 条，不 panic"
        );
    }

    #[test]
    fn complete_publication_ack_is_invalidated_before_candidate_geometry_changes() {
        let store = store();
        let root = RefNo::new(24381, 1);
        let geometry = record("a", RefNo::new(24381, 7), root, 7997);
        let receipt = RootReceipt {
            source_sesno: 42,
            model_target: None,
            manifest_hash: "manifest".into(),
            geometry_count: 1,
            published_line_count: 0,
            published_via: default_published_via(),
            room: None,
        };
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![geometry.clone()],
                receipt: Some((root, receipt.clone())),
                ..Default::default()
            }],
        );
        let ack = RootPublicationAck {
            dbnum: 7997,
            source_sesno: 42,
            geometry_count: 1,
            manifest_hash: "manifest".into(),
            model_target: None,
            room_membership: true,
            room_generation: Some("rooms-v1".into()),
            medium: crate::fast_model::model_db_adapter::PersistMedium::Mem,
        };
        store.record_publication_ack(ProjectionScope::Current, root, ack.clone());
        assert_eq!(
            store.publication_ack(ProjectionScope::Current, root),
            Some(ack.clone())
        );

        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![geometry],
                receipt: Some((root, receipt)),
                ..Default::default()
            }],
        );
        assert!(
            store
                .publication_ack(ProjectionScope::Current, root)
                .is_none(),
            "a regenerated candidate must be re-published before it is complete"
        );

        store.record_publication_ack(ProjectionScope::Current, root, ack);
        store.clear_dbnum(&RemovalAuthority::for_tests(), 7997);
        assert!(
            store
                .publication_ack(ProjectionScope::Current, root)
                .is_none()
        );
    }

    #[test]
    fn missing_root_eviction_is_indexed_scoped_and_idempotent() {
        let store = store();
        let root = RefNo::new(24384, 1);
        let other = RefNo::new(24384, 2);
        assert_eq!(root.dbno(), 8000);
        let receipt = RootReceipt {
            source_sesno: 1,
            model_target: None,
            manifest_hash: "test".into(),
            geometry_count: 1,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        };
        let commit = ProjectionCommit {
            upserts: vec![
                record("deleted", root, root, 8000),
                record("same-db-survivor", other, other, 8000),
                record("other-db-survivor", root, root, 7997),
            ],
            receipt: Some((root, receipt)),
            ..Default::default()
        };
        store.commit(ProjectionScope::Current, vec![commit.clone()]);
        store.commit(ProjectionScope::Historical("before"), vec![commit]);
        let other_epoch = store.commit_epoch(7997);
        let epoch = store.commit_epoch(8000);
        assert!(store.evict_missing_root(root, epoch));
        assert_eq!(store.current_counts(), (2, 0));
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, other).len(),
            1
        );
        assert_eq!(
            store.records(ProjectionScope::Historical("before")).len(),
            3
        );
        assert_eq!(store.commit_epoch(7997), other_epoch);
        assert!(store.commit_epoch(8000) > epoch);
        let epoch = store.commit_epoch(8000);
        assert!(store.evict_missing_root(root, epoch));
        assert_eq!(store.commit_epoch(8000), epoch);
    }

    #[test]
    fn missing_root_eviction_rejects_a_concurrent_publication() {
        let store = store();
        let root = RefNo::new(24384, 1);
        let put = || {
            store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    upserts: vec![record("model", root, root, 8000)],
                    ..Default::default()
                }],
            )
        };
        put();
        let epoch = store.commit_epoch(8000);
        put();
        assert!(!store.evict_missing_root(root, epoch));
        assert_eq!(store.current_counts(), (1, 0));
    }

    #[test]
    fn room_input_adapter_uses_resident_sources_not_ref0_as_dbnum() {
        let store = store();
        let source = RefNo::new(24381, 7);
        let parent = RefNo::new(24381, 1);
        let mut geometry = record("room_member", source, parent, 7997);
        geometry.world_transform = DMat4::from_translation(glam::DVec3::new(3.0, 4.0, 5.0));
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![geometry.clone()],
                ..Default::default()
            }],
        );
        let rows = store.room_records_for_members(&BTreeSet::from([packed_refno(source)]));
        assert_eq!(rows, vec![geometry.clone()]);
        let inst = rows[0].room_inst();
        assert!(
            inst.has_neg,
            "baked memory records must match durable booled_id records"
        );
        assert_eq!(
            inst.refno,
            crate::data_interface::generation_root::refno_from_e3d(source)
        );
        assert_eq!(
            inst.owner,
            crate::data_interface::generation_root::refno_from_e3d(parent)
        );
        assert_eq!(inst.world_trans.translation, glam::Vec3::new(3.0, 4.0, 5.0));
        assert_eq!(inst.insts[0].geo_hash, geometry.mesh_id);
        assert!(
            store
                .room_records_for_members(&BTreeSet::from([packed_refno(parent)]))
                .is_empty()
        );
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                removals: vec![geometry.record_id],
                ..Default::default()
            }],
        );
        assert!(
            store
                .room_records_for_members(&BTreeSet::from([packed_refno(source)]))
                .is_empty()
        );
    }

    #[test]
    fn canonical_room_input_is_not_reported_as_a_boolean_mesh() {
        let source = RefNo::new(24381, 8);
        let root = RefNo::new(24381, 1);
        let mut geometry = record("canonical_room_member", source, root, 7997);
        geometry.shape = ProjectedShape::Canonical {
            key: PrimitiveMeshKey::CylinderV3 { segments: 32 },
            local_transform: DMat4::IDENTITY,
            local_bounds: [[-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]],
        };

        assert!(!geometry.room_inst().has_neg);
    }

    #[test]
    fn restored_room_baseline_requires_new_ack_and_is_dbnum_scoped() {
        let store = store();
        let root = RefNo::new(24381, 1);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("a", root, root, 7997), record("b", root, root, 1112)],
                ..Default::default()
            }],
        );
        assert!(!store.room_baseline_known(7997));
        assert!(store.ack_rooms(7997, store.commit_epoch(7997)));
        assert!(store.ack_rooms(1112, store.commit_epoch(1112)));
        assert!(store.room_baseline_known(7997));
        let epoch = store.commit_epoch(7997);
        assert!(!store.restore_dbnum(7997, vec![], vec![], epoch + 1));
        assert!(
            store.room_baseline_known(7997),
            "rejected restore preserves baseline"
        );
        assert!(store.restore_dbnum(7997, vec![], vec![], epoch));
        assert!(
            !store.room_baseline_known(7997),
            "restored empty model may have deleted prior members"
        );
        assert!(
            store.room_baseline_known(1112),
            "other database baseline stays valid"
        );
        assert!(!store.ack_rooms(7997, epoch));
        assert!(!store.room_baseline_known(7997));
        assert!(store.ack_rooms(7997, store.commit_epoch(7997)));
        assert!(store.room_baseline_known(7997));
    }

    #[test]
    fn clearing_one_dbnum_drops_only_its_projection_and_advances_the_epoch() {
        let store = store();
        let root_a = RefNo::new(24381, 1);
        let root_b = RefNo::new(24382, 1);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![
                    record("a", root_a, root_a, 7997),
                    record("b", root_b, root_b, 1112),
                ],
                receipt: Some((
                    root_a,
                    RootReceipt {
                        source_sesno: 42,
                        model_target: None,
                        manifest_hash: "legacy".into(),
                        geometry_count: 1,
                        published_line_count: 0,
                        published_via: default_published_via(),
                        room: None,
                    },
                )),
                ..Default::default()
            }],
        );
        assert!(store.receipt(ProjectionScope::Current, root_a).is_some());
        let epoch = store.commit_epoch(7997);

        store.clear_dbnum(&RemovalAuthority::for_tests(), 7997);

        assert!(store.commit_epoch(7997) > epoch);
        assert!(
            store
                .records_of_root(ProjectionScope::Current, root_a)
                .is_empty()
        );
        assert!(store.receipt(ProjectionScope::Current, root_a).is_none());
        assert!(!store.roots(ProjectionScope::Current).contains(&root_a));
        assert_eq!(
            store
                .records_of_root(ProjectionScope::Current, root_b)
                .len(),
            1
        );
    }

    #[test]
    fn room_changes_preserve_old_bounds_and_newer_obligations() {
        let store = store();
        let root = RefNo::new(24381, 1);
        let member = RefNo::new(24381, 2);
        let original = record("a", member, root, 7997);
        let put = |row| {
            store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    upserts: vec![row],
                    ..Default::default()
                }],
            )
        };
        put(original.clone());
        let (baseline, digest, _, _) = store.room_snapshot(7997, true);
        assert!(store.ack_rooms(7997, baseline));
        let mut moved = original.clone();
        moved.world_bounds = [[10.0; 3], [11.0; 3]];
        put(moved.clone());
        let (epoch, moved_digest, changes, records) = store.room_snapshot(7997, false);
        assert_eq!(records.len(), 1);
        assert_ne!(digest, moved_digest);
        assert_eq!(
            changes[&packed_refno(member)].before,
            vec![original.world_bounds]
        );
        assert_eq!(
            changes[&packed_refno(member)].after,
            vec![moved.world_bounds]
        );
        assert!(members_intersecting(&store, 7997, &[original.world_bounds]).is_empty());
        assert!(
            members_intersecting(&store, 7997, &[moved.world_bounds])
                .contains(&packed_refno(member))
        );
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                removals: vec!["a".into()],
                ..Default::default()
            }],
        );
        assert!(
            !store.ack_rooms(7997, epoch),
            "new deletion survives old ACK"
        );
        let (_, _, deleted, records) = store.room_snapshot(7997, false);
        assert!(records.is_empty());
        assert_eq!(
            deleted[&packed_refno(member)].before,
            vec![original.world_bounds]
        );
        assert!(deleted[&packed_refno(member)].after.is_empty());
        put(original);
        assert_eq!(
            store.room_snapshot(7997, false).1,
            digest,
            "content digest is history independent"
        );
    }

    #[test]
    fn replacing_one_record_moves_the_member_without_leaving_old_bounds() {
        let store = store();
        let root = RefNo::new(7997, 100);
        let old_member = RefNo::new(7997, 10);
        let new_member = RefNo::new(7997, 20);
        let mut original = record("same", old_member, root, 7997);
        original.world_bounds = [[0.0; 3], [1.0; 3]];
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![original],
                ..Default::default()
            }],
        );

        let mut moved = record("same", new_member, root, 7997);
        moved.world_bounds = [[10.0; 3], [11.0; 3]];
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![moved],
                ..Default::default()
            }],
        );

        assert!(members_intersecting(&store, 7997, &[[[0.0; 3], [1.0; 3]]]).is_empty());
        assert_eq!(
            members_intersecting(&store, 7997, &[[[10.0; 3], [11.0; 3]]]),
            BTreeSet::from([packed_refno(new_member)])
        );
    }

    /// 祖先索引就是旧 `anc CONTAINS <packed>` 的形态：按根能取回子树的全部记录，
    /// 库号照旧参与筛选。
    #[test]
    fn tube_resets_preserve_unrelated_large_projection() {
        let mut state = ScopeState::default();
        let root = RefNo::new(24381, 1);
        for n in 0..50_000 {
            state.insert(record(
                &format!("solid_{n}"),
                RefNo::new(24381, n + 2),
                root,
                7997,
            ));
        }
        let branches = (0..2_000)
            .map(|n| RefNo::new(24381, 100_000 + n))
            .collect::<Vec<_>>();
        for (n, branch) in branches.iter().enumerate() {
            state.insert(tube_record(&format!("tube_{n}"), *branch, root));
        }
        let started = std::time::Instant::now();
        state.apply(ProjectionCommit {
            tube_branch_resets: branches,
            ..Default::default()
        });
        println!(
            "tube-reset-benchmark: 50000 unrelated geometries, 2000 branches, elapsed_us={}",
            started.elapsed().as_micros()
        );
        assert_eq!(state.geometries.len(), 50_000);
        assert!(state.geometries.values().all(|r| r.tube.is_none()));
    }

    #[test]
    fn tube_resets_follow_source_after_replacement_even_without_ancestor() {
        let mut state = ScopeState::default();
        let a = RefNo::new(24381, 10);
        let b = RefNo::new(24381, 20);
        let root = RefNo::new(24381, 1);
        let mut tube = tube_record("moved", a, root);
        tube.ancestors.clear();
        state.insert(tube.clone());
        tube.source_refno = b;
        state.insert(tube);
        state.insert(tube_record("solid_now", a, root));
        state.insert(record("solid_now", a, root, 7997));
        state.apply(ProjectionCommit {
            tube_branch_resets: vec![a],
            ..Default::default()
        });
        assert!(state.geometries.contains_key("moved"));
        assert!(state.geometries.contains_key("solid_now"));
        state.apply(ProjectionCommit {
            tube_branch_resets: vec![b],
            ..Default::default()
        });
        assert!(!state.geometries.contains_key("moved"));
        assert!(state.geometries.contains_key("solid_now"));
    }

    #[test]
    fn records_are_reachable_by_root_and_filtered_by_dbnum() {
        let store = store();
        let root = RefNo::new(7997, 100);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![
                    record("a", RefNo::new(7997, 1), root, 7997),
                    record("b", RefNo::new(7997, 2), root, 7997),
                    record("c", RefNo::new(7997, 3), root, 8000),
                ],
                ..ProjectionCommit::default()
            }],
        );

        assert_eq!(
            store
                .geometry_ids_of_root(ProjectionScope::Current, 7997, root)
                .len(),
            2
        );
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, root).len(),
            3
        );
        assert!(
            store
                .geometry_ids_of_root(ProjectionScope::Current, 7997, RefNo::new(7997, 999))
                .is_empty()
        );
    }

    /// 读库镜像的那几秒里，「只写内存」的按需生成往同一个库提交了一条——旧镜像不许换
    /// 进来。照换的话那条记录内存里没了、库里也没有（它本来就不落库），无声消失。
    #[test]
    fn a_stale_database_image_is_refused_after_a_concurrent_memory_commit() {
        let store = store();
        let root = RefNo::new(7997, 100);
        // 库里已提交的那份镜像（读库时看到的）。
        let epoch = store.commit_epoch(7997);
        let image = vec![record("a", RefNo::new(7997, 1), root, 7997)];

        // 读库翻页期间，按需生成把 "b" 提交进内存投影。
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("b", RefNo::new(7997, 2), root, 7997)],
                ..ProjectionCommit::default()
            }],
        );
        assert_ne!(store.commit_epoch(7997), epoch, "提交必须推进纪元");

        assert!(
            !store.restore_dbnum(7997, image.clone(), vec![], epoch),
            "纪元已变，旧镜像不许换进来"
        );
        assert_eq!(
            store.records_of_root(ProjectionScope::Current, root).len(),
            1,
            "被拒的恢复不许动投影，按需生成那条得还在"
        );

        // 别的库的提交与这个库无关，不该把它的恢复挡下来。
        let epoch = store.commit_epoch(7997);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record(
                    "c",
                    RefNo::new(8000, 3),
                    RefNo::new(8000, 100),
                    8000,
                )],
                ..ProjectionCommit::default()
            }],
        );
        assert!(
            store.restore_dbnum(7997, image, vec![], epoch),
            "8000 的提交不该挡住 7997 的恢复"
        );
        let ids = store
            .records_of_root(ProjectionScope::Current, root)
            .into_iter()
            .map(|record| record.record_id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["a".to_string()], "换进来之后就是库里那一份");
    }

    /// 删掉一条记录，祖先索引跟着收干净——留着空桶等于按根查还会捞出已删的 id。
    #[test]
    fn removal_clears_the_ancestor_index_too() {
        let store = store();
        let root = RefNo::new(7997, 100);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("a", RefNo::new(7997, 1), root, 7997)],
                ..ProjectionCommit::default()
            }],
        );
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                removals: vec!["a".into()],
                ..ProjectionCommit::default()
            }],
        );
        assert!(
            store
                .records_of_root(ProjectionScope::Current, root)
                .is_empty()
        );
        assert!(store.records(ProjectionScope::Current).is_empty());
    }

    #[test]
    fn reparent_cohort_preserves_new_owner_in_either_root_order() {
        let old_root = RefNo::new(7997, 100);
        let new_root = RefNo::new(7997, 200);
        let member = RefNo::new(7997, 10);
        for destination_first in [false, true] {
            let store = store();
            store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    upserts: vec![
                        record("moved", member, old_root, 7997),
                        tube_record("tube", member, old_root),
                    ],
                    ..Default::default()
                }],
            );
            let source = ProjectionCommit {
                removals: vec!["moved".into()],
                tube_branch_resets: vec![member],
                ..Default::default()
            };
            let destination = ProjectionCommit {
                tube_branch_resets: vec![member],
                upserts: vec![
                    record("moved", member, new_root, 7997),
                    tube_record("tube", member, new_root),
                ],
                ..Default::default()
            };
            let commits = if destination_first {
                vec![destination, source]
            } else {
                vec![source, destination]
            };
            store.commit(ProjectionScope::Current, commits);
            assert_eq!(
                members_intersecting(&store, 7997, &[[[0.0; 3], [1.0; 3]]]),
                BTreeSet::from([packed_refno(member)]),
                "destination_first={destination_first}"
            );
            assert!(
                store
                    .records_of_root(ProjectionScope::Current, old_root)
                    .is_empty()
            );
            assert_eq!(
                store
                    .records_of_root(ProjectionScope::Current, new_root)
                    .len(),
                2,
                "destination_first={destination_first}"
            );
            assert_eq!(store.records(ProjectionScope::Current).len(), 2);
        }
    }

    /// 分支重置只清这个分支的管身，别的分支与同来源的普通元素行留着——旧
    /// `DELETE pe:⟨branch⟩->tubi_relate` 就是这个范围。
    #[test]
    fn a_branch_reset_clears_only_that_branch_tubes() {
        let store = store();
        let root = RefNo::new(7997, 100);
        let branch = RefNo::new(7997, 10);
        let other = RefNo::new(7997, 20);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![
                    tube_record("derived_a", branch, root),
                    tube_record("derived_b", branch, root),
                    tube_record("derived_c", other, root),
                    record("7997_10", branch, root, 7997),
                ],
                ..ProjectionCommit::default()
            }],
        );

        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                tube_branch_resets: vec![branch],
                upserts: vec![tube_record("derived_d", branch, root)],
                ..ProjectionCommit::default()
            }],
        );

        let ids = store
            .records(ProjectionScope::Current)
            .into_iter()
            .map(|record| record.record_id)
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["7997_10", "derived_c", "derived_d"]);
    }

    /// 投影域之间互不可见：历史快照丢掉不碰当前投影。
    #[test]
    fn scopes_are_isolated_and_droppable() {
        let store = store();
        let root = RefNo::new(7997, 100);
        let upsert = |record_id: &str| ProjectionCommit {
            upserts: vec![record(record_id, RefNo::new(7997, 1), root, 7997)],
            ..ProjectionCommit::default()
        };
        store.commit(ProjectionScope::Current, vec![upsert("live")]);
        store.commit(
            ProjectionScope::Historical("7997_100@24"),
            vec![upsert("snap")],
        );

        assert_eq!(store.records(ProjectionScope::Current).len(), 1);
        assert_eq!(
            store
                .records(ProjectionScope::Historical("7997_100@24"))
                .len(),
            1
        );

        store.drop_scope(ProjectionScope::Historical("7997_100@24"));
        assert!(
            store
                .records(ProjectionScope::Historical("7997_100@24"))
                .is_empty()
        );
        assert_eq!(store.records(ProjectionScope::Current).len(), 1);
    }

    /// 已投影会话单调：删记录不把水位拉低，否则一次清理就能让陈旧会话重新盖上来。
    #[test]
    fn the_published_session_watermark_only_rises() {
        let store = store();
        let root = RefNo::new(7997, 100);
        let mut newer = record("a", RefNo::new(7997, 1), root, 7997);
        newer.source_sesno = 43;
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![newer],
                ..ProjectionCommit::default()
            }],
        );
        assert_eq!(
            store.published_sesno(ProjectionScope::Current, 7997),
            Some(43)
        );

        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                removals: vec!["a".into()],
                ..ProjectionCommit::default()
            }],
        );
        assert_eq!(
            store.published_sesno(ProjectionScope::Current, 7997),
            Some(43)
        );
        assert_eq!(store.published_sesno(ProjectionScope::Current, 8000), None);
    }

    #[test]
    fn snapshot_fence_invalidates_receipts_but_keeps_projected_records() {
        let store = store();
        let root = RefNo::new(7997, 100);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("a", RefNo::new(7997, 1), root, 7997)],
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: 42,
                        model_target: None,
                        manifest_hash: "manifest".into(),
                        geometry_count: 1,
                        published_line_count: 0,
                        published_via: "regen".into(),
                        room: None,
                    },
                )),
                ..ProjectionCommit::default()
            }],
        );

        assert_eq!(store.invalidate_all_receipts(ProjectionScope::Current), 1);
        assert!(store.receipt(ProjectionScope::Current, root).is_none());
        assert_eq!(store.records(ProjectionScope::Current).len(), 1);
        assert_eq!(store.invalidate_all_receipts(ProjectionScope::Current), 0);
    }

    /// 回执数目对不上、或者点名的 mesh 文件不在盘上，这根就不算投影完整——
    /// 与旧 `published_root_projection_complete` 同一判据。
    #[test]
    fn a_root_is_complete_only_with_matching_counts_and_present_meshes() {
        let store = store();
        let root = RefNo::new(7997, 100);
        let mesh_dir = std::env::temp_dir().join(format!(
            "model-memory-store-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&mesh_dir).unwrap();
        let mesh = mesh_dir.join("mesh_a.mesh");
        std::fs::write(&mesh, b"fixture").unwrap();

        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("a", RefNo::new(7997, 1), root, 7997)],
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: 42,
                        model_target: None,
                        manifest_hash: "manifest".into(),
                        geometry_count: 1,
                        published_line_count: 0,
                        published_via: "regen".into(),
                        room: None,
                    },
                )),
                ..ProjectionCommit::default()
            }],
        );
        assert!(store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir));

        std::fs::remove_file(&mesh).unwrap();
        assert!(
            !store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir),
            "少一个 mesh 文件就得退回全量重算"
        );

        std::fs::write(&mesh, b"fixture").unwrap();
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("b", RefNo::new(7997, 2), root, 7997)],
                ..ProjectionCommit::default()
            }],
        );
        assert!(
            !store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir),
            "记录数与回执对不上同样不算完整"
        );
        std::fs::remove_dir_all(mesh_dir).unwrap();
    }

    #[test]
    fn an_old_same_session_ack_cannot_advance_the_durable_watermark() {
        let store = ModelMemoryStore::default();
        let root = RefNo::new(7997, 300);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                receipt: Some((
                    root,
                    RootReceipt {
                        source_sesno: 42,
                        model_target: None,
                        manifest_hash: "new-content".into(),
                        geometry_count: 0,
                        published_line_count: 0,
                        published_via: "regen".into(),
                        room: None,
                    },
                )),
                ..Default::default()
            }],
        );
        let accepted = store.record_publication_ack(
            ProjectionScope::Current,
            root,
            RootPublicationAck {
                dbnum: root.dbno(),
                source_sesno: 42,
                geometry_count: 0,
                manifest_hash: "old-content".into(),
                model_target: None,
                room_membership: false,
                room_generation: None,
                medium: crate::fast_model::model_db_adapter::PersistMedium::RocksDb,
            },
        );
        assert!(!accepted);
        assert!(store.root_needs_persist(root));
        assert_eq!(store.pending_roots_of_dbnum(root.dbno()), vec![root]);

        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            root,
            RootPublicationAck {
                dbnum: root.dbno(),
                source_sesno: 42,
                geometry_count: 0,
                manifest_hash: "new-content".into(),
                model_target: None,
                room_membership: false,
                room_generation: None,
                medium: crate::fast_model::model_db_adapter::PersistMedium::RocksDb,
            },
        ));
        assert!(store.pending_roots_of_dbnum(root.dbno()).is_empty());
    }

    fn limit_receipt(manifest_hash: &str, geometry_count: usize) -> RootReceipt {
        RootReceipt {
            source_sesno: 42,
            model_target: None,
            manifest_hash: manifest_hash.into(),
            geometry_count,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        }
    }

    fn ack_matching(
        receipt: &RootReceipt,
        dbnum: u32,
        medium: crate::fast_model::model_db_adapter::PersistMedium,
    ) -> RootPublicationAck {
        RootPublicationAck {
            dbnum,
            source_sesno: receipt.source_sesno,
            geometry_count: receipt.geometry_count,
            manifest_hash: receipt.manifest_hash.clone(),
            model_target: receipt.model_target.clone(),
            room_membership: false,
            room_generation: None,
            medium,
        }
    }

    /// 一根一条记录、盖回执提交进 `Current`；返回那份回执（拿去对 ACK）。
    fn commit_root(store: &ModelMemoryStore, root: RefNo, record_id: &str) -> RootReceipt {
        let receipt = limit_receipt(&format!("manifest-{record_id}"), 1);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record(
                    record_id,
                    RefNo::new(root.word0, root.word1 + 1000),
                    root,
                    root.dbno(),
                )],
                receipt: Some((root, receipt.clone())),
                ..Default::default()
            }],
        );
        receipt
    }

    /// ADR-099：一批根的回执会话与输入逐项对应；没有回执、回执被作废的根是 `None`；别的投影域里的回执不算。
    #[test]
    fn receipt_sesnos_answer_each_root_in_order_and_only_for_live_receipts() {
        let store = store();
        let generated = RefNo::new(7997, 11);
        let never = RefNo::new(7997, 12);
        let invalidated = RefNo::new(7997, 13);
        commit_root(&store, generated, "g");
        commit_root(&store, invalidated, "i");
        store.invalidate_receipt(ProjectionScope::Current, invalidated);

        assert_eq!(
            store.receipt_sesnos(
                ProjectionScope::Current,
                &[never, generated, invalidated, generated]
            ),
            vec![None, Some(42), None, Some(42)]
        );
        assert_eq!(
            store.receipt_sesnos(ProjectionScope::Historical("7997_11@42"), &[generated]),
            vec![None]
        );
        assert!(
            store
                .receipt_sesnos(ProjectionScope::Current, &[])
                .is_empty()
        );
    }

    /// ADR-086 D1：拿一个不是生成根的祖先来问，展成投影里它名下盖过章的根（按打包 refno 升序）；
    /// 祖先自己就是根时只有它自己；名下一根都没有就是空——`/model/records` 据此回 200 空而不是 409。
    #[test]
    fn receipt_roots_under_an_ancestor_lists_the_committed_roots_below_it() {
        let store = store();
        let zone = RefNo::new(7997, 10);
        let other_zone = RefNo::new(7997, 20);
        let bran_a = RefNo::new(7997, 11);
        let bran_b = RefNo::new(7997, 12);
        let bran_c = RefNo::new(7997, 21);
        for (root, zone_of, id) in [
            (bran_a, zone, "a"),
            (bran_b, zone, "b"),
            (bran_c, other_zone, "c"),
        ] {
            let mut geometry = record(id, RefNo::new(root.word0, root.word1 + 1000), root, 7997);
            geometry.ancestors.push(packed_refno(zone_of));
            store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    upserts: vec![geometry],
                    receipt: Some((root, limit_receipt(&format!("manifest-{id}"), 1))),
                    ..Default::default()
                }],
            );
        }
        assert_eq!(
            store.receipt_roots_under(ProjectionScope::Current, zone),
            vec![bran_a, bran_b]
        );
        assert_eq!(
            store.receipt_roots_under(ProjectionScope::Current, bran_a),
            vec![bran_a]
        );
        assert!(
            store
                .receipt_roots_under(ProjectionScope::Current, RefNo::new(7997, 99))
                .is_empty()
        );
        // 根以下的节点：顺着它名下记录的祖先链找到头上盖过章的根；根自己、没记录的节点都不算。
        assert_eq!(
            store.receipt_root_above(ProjectionScope::Current, RefNo::new(7997, 1011)),
            Some(bran_a),
            "BRAN 里的一个件要找到它的 BRAN"
        );
        assert_eq!(
            store.receipt_root_above(ProjectionScope::Current, bran_a),
            None,
            "根自己走精确根那条路"
        );
        assert_eq!(
            store.receipt_root_above(ProjectionScope::Current, zone),
            None,
            "祖先不是「根以下」"
        );
        assert_eq!(
            store.receipt_root_above(ProjectionScope::Current, RefNo::new(7997, 99)),
            None
        );
    }

    /// GitHub #407：祖先名下只列最外层的有回执的根（外层根的快照已经含着里层根的记录，都列出来每条记录读两遍）；
    /// 问的是根里面的节点时，哪怕根的第一条记录正好落在这个节点以下，也不把整根列成「在它名下」。
    #[test]
    fn receipt_roots_under_lists_only_the_outermost_roots_and_never_a_root_that_encloses_the_node() {
        let store = store();
        let site = RefNo::new(7330, 1);
        let zone = RefNo::new(7330, 2);
        let stru = RefNo::new(7330, 804);
        let subs_a = RefNo::new(7330, 812);
        let subs_b = RefNo::new(7330, 823);
        let lone_subs = RefNo::new(7330, 911);
        let lone_stru = RefNo::new(7330, 906);
        // STRU 804 名下两个 SUBS，各一条记录；链是「自身 → SUBS → STRU → ZONE → SITE」。
        let nested = |id: &str, source: u32, subs: RefNo, outer: RefNo| {
            let mut geometry = record(id, RefNo::new(7330, source), subs, 7330);
            geometry
                .ancestors
                .extend([outer, zone, site].map(packed_refno));
            geometry
        };
        // 外层根与两个里层根都有回执（整库逐根生成就是这样）。
        store.commit(
            ProjectionScope::Current,
            vec![
                ProjectionCommit {
                    upserts: vec![
                        nested("a", 813, subs_a, stru),
                        nested("b", 824, subs_b, stru),
                    ],
                    receipt: Some((stru, limit_receipt("manifest-stru", 2))),
                    ..Default::default()
                },
                ProjectionCommit {
                    receipt: Some((subs_a, limit_receipt("manifest-subs-a", 1))),
                    ..Default::default()
                },
                ProjectionCommit {
                    receipt: Some((subs_b, limit_receipt("manifest-subs-b", 1))),
                    ..Default::default()
                },
                // 另一个 STRU 906 没有回执，只有它名下的 SUBS 911 有：这时 911 就是最外层。
                ProjectionCommit {
                    upserts: vec![nested("c", 912, lone_subs, lone_stru)],
                    receipt: Some((lone_subs, limit_receipt("manifest-lone", 1))),
                    ..Default::default()
                },
            ],
        );
        let under = |node: RefNo| store.receipt_roots_under(ProjectionScope::Current, node);
        assert_eq!(
            under(site),
            vec![stru, lone_subs],
            "SITE 名下：804 把 812 / 823 带出来，不单列；911 头上的 906 没有回执，它自己就是最外层"
        );
        assert_eq!(under(zone), vec![stru, lone_subs]);
        assert_eq!(under(stru), vec![stru], "自己有回执：只有自己");
        assert_eq!(
            under(lone_stru),
            vec![lone_subs],
            "没有回执的外层节点：列它名下有回执的根"
        );
        assert_eq!(under(subs_a), vec![subs_a]);
        // 根里面的节点：813 是 804 名下第一条记录的构件，链里有它，但它在根的里面，不是根的祖先。
        let inner = RefNo::new(7330, 813);
        assert!(
            under(inner).is_empty(),
            "根里面的节点名下没有根：不能因为链里有它就把整根列出来"
        );
        assert_eq!(
            store.receipt_root_above(ProjectionScope::Current, inner),
            Some(subs_a),
            "它头上最近的有回执的根"
        );
        // 外层根的整根快照含着里层根的记录：只读最外层那一根，每条记录一遍。
        let (_, records) = store
            .root_snapshot(ProjectionScope::Current, stru)
            .expect("804 有回执");
        assert_eq!(records.len(), 2);
    }

    /// d-149：按根数限额只逐出**已 durable ACK 且与回执逐字相符**的根，最旧一次盖回执的先出；
    /// 没落盘的根不在候选里——候选用尽仍在上限之上就停手、把数字报出来；`limit == 0` 什么都不做。
    #[test]
    fn the_root_limit_evicts_durably_acked_roots_oldest_commit_first_and_never_unacked_ones() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let roots: Vec<RefNo> = (1..=4).map(|n| RefNo::new(7997, n)).collect();
        let receipts: Vec<RootReceipt> = roots
            .iter()
            .enumerate()
            .map(|(i, root)| commit_root(&store, *root, &format!("r{}", i + 1)))
            .collect();
        for i in [0, 1, 3] {
            assert!(store.record_publication_ack(
                ProjectionScope::Current,
                roots[i],
                ack_matching(&receipts[i], 7997, PersistMedium::RocksDb),
            ));
        }
        // r3 没有 ACK：还没落盘。

        let untouched = store.enforce_root_limit(0, false);
        assert_eq!(
            untouched,
            OverlayEviction {
                limit: 0,
                resident_before: 4,
                evicted: 0,
                resident_after: 4,
            },
            "0 = 不限，什么都不做"
        );
        assert!(!untouched.still_over_limit());

        let outcome = store.enforce_root_limit(2, false);
        assert_eq!(
            outcome,
            OverlayEviction {
                limit: 2,
                resident_before: 4,
                evicted: 2,
                resident_after: 2,
            },
            "{outcome:?}"
        );
        assert!(!outcome.still_over_limit());
        for gone in [roots[0], roots[1]] {
            assert!(
                store.receipt(ProjectionScope::Current, gone).is_none(),
                "{gone} 最旧、已落盘：先出"
            );
            assert!(
                store
                    .publication_ack(ProjectionScope::Current, gone)
                    .is_none()
            );
            assert!(
                store
                    .records_of_root(ProjectionScope::Current, gone)
                    .is_empty(),
                "整根记录一起掉"
            );
        }
        for kept in [roots[2], roots[3]] {
            assert!(
                store.receipt(ProjectionScope::Current, kept).is_some(),
                "{kept} 留下"
            );
            assert_eq!(
                store.records_of_root(ProjectionScope::Current, kept).len(),
                1
            );
        }
        assert_eq!(store.current_counts(), (2, 2));
        assert_eq!(store.overlay_evictions_total(), 2);

        // 再收到 1：候选只剩 r4（r3 没 ACK）——比它旧的 r3 照旧留着，r4 出。
        let outcome = store.enforce_root_limit(1, false);
        assert_eq!(
            (outcome.evicted, outcome.resident_after),
            (1, 1),
            "{outcome:?}"
        );
        assert!(
            store.receipt(ProjectionScope::Current, roots[2]).is_some(),
            "没落盘的根一条不丢"
        );
        assert!(store.receipt(ProjectionScope::Current, roots[3]).is_none());

        // 又进一根没 ACK 的：两根都没落盘，上限 1 收不下去——不逐、如实报。
        commit_root(&store, RefNo::new(7997, 5), "r5");
        let stuck = store.enforce_root_limit(1, false);
        assert_eq!(
            stuck,
            OverlayEviction {
                limit: 1,
                resident_before: 2,
                evicted: 0,
                resident_after: 2,
            },
            "{stuck:?}"
        );
        assert!(stuck.still_over_limit(), "剩下的全是没落盘的根");
        assert_eq!(store.overlay_evictions_total(), 3);
    }

    /// d-149：kv-mem 介质的 ACK 不算「库里有这一版」；一根在 ACK 之后又提交了一版，ACK 随候选几何
    /// 变动失效（旧版落了盘、新版还没有）——两种根都不在逐出候选里。
    #[test]
    fn a_mem_ack_or_a_root_republished_after_its_ack_does_not_make_it_evictable() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let mem_root = RefNo::new(7997, 1);
        let stale_root = RefNo::new(7997, 2);
        let durable_root = RefNo::new(7997, 3);
        let mem_receipt = commit_root(&store, mem_root, "mem");
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            mem_root,
            ack_matching(&mem_receipt, 7997, PersistMedium::Mem),
        ));
        let stale_receipt = commit_root(&store, stale_root, "stale");
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            stale_root,
            ack_matching(&stale_receipt, 7997, PersistMedium::RocksDb),
        ));
        // 同一根又提交了一版：ACK 随候选几何变动失效，这根重新变成「没落盘」。
        commit_root(&store, stale_root, "stale-v2");
        assert!(
            store
                .publication_ack(ProjectionScope::Current, stale_root)
                .is_none()
        );
        let durable_receipt = commit_root(&store, durable_root, "durable");
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            durable_root,
            ack_matching(&durable_receipt, 7997, PersistMedium::RocksDb),
        ));

        let outcome = store.enforce_root_limit(1, false);
        assert_eq!(
            (outcome.evicted, outcome.resident_after),
            (1, 2),
            "{outcome:?}"
        );
        assert!(
            store
                .receipt(ProjectionScope::Current, durable_root)
                .is_none(),
            "唯一的候选"
        );
        assert!(
            store.receipt(ProjectionScope::Current, mem_root).is_some(),
            "kv-mem 的 ACK 不算落盘"
        );
        assert!(
            store
                .receipt(ProjectionScope::Current, stale_root)
                .is_some(),
            "ACK 之后又提交过的根，新版还没落盘"
        );
        assert!(outcome.still_over_limit());
    }

    /// d-149 补丁（2026-09-22）：ACK 房间代号是本进程写过的 stray 代号、库上又还没盖到这一代的根，
    /// 是 F3 唯一点得到它的证据（`room_recompute::stale_acked_roots` / `query_service::room_calculation_status`
    /// 都靠这枚 ACK）——即使已 durable ACK、也最旧，不进逐出候选，候选用尽就如实报「收不下去」；
    /// 库上盖到**别的**一代仍是证据；收尾把库上盖到**这一代**之后才可逐。
    #[test]
    fn a_root_whose_ack_carries_an_unstamped_stray_room_generation_is_not_evictable() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let ack_with_rooms = |receipt: &RootReceipt, generation: &str| {
            let mut ack = ack_matching(receipt, 7997, PersistMedium::RocksDb);
            ack.room_membership = true;
            ack.room_generation = Some(generation.into());
            ack
        };
        // 提交序 = 逐出序：两枚 g2（stray）的最旧，g1（库上那一代）最新。
        let evidence_a = RefNo::new(7997, 1);
        let evidence_b = RefNo::new(7997, 2);
        let plain = RefNo::new(7997, 3);
        for (root, name, generation) in [
            (evidence_a, "evidence-a", "g2"),
            (evidence_b, "evidence-b", "g2"),
            (plain, "plain", "g1"),
        ] {
            let receipt = commit_root(&store, root, name);
            assert!(store.record_publication_ack(
                ProjectionScope::Current,
                root,
                ack_with_rooms(&receipt, generation),
            ));
        }
        // 刷盘那一组按 g2 写过边（库上盖的是 g1）：本进程记下「写过 g2」。
        store.note_stray_generation_written(7997, "g2");

        // 上限 1：最旧的是两枚 g2，但它们是 F3 证据——出的是最新的 plain；剩下两根都是证据，收不下去、如实报。
        let outcome = store.enforce_root_limit(1, false);
        assert_eq!(
            outcome,
            OverlayEviction {
                limit: 1,
                resident_before: 3,
                evicted: 1,
                resident_after: 2,
            },
            "{outcome:?}"
        );
        assert!(outcome.still_over_limit(), "剩下的都是带 stray 代号的 ACK");
        assert!(store.receipt(ProjectionScope::Current, plain).is_none());
        for kept in [evidence_a, evidence_b] {
            assert!(
                store.receipt(ProjectionScope::Current, kept).is_some(),
                "{kept} 的 ACK 是 F3 证据，留着"
            );
            assert!(
                store
                    .publication_ack(ProjectionScope::Current, kept)
                    .is_some_and(|ack| ack.room_generation.as_deref() == Some("g2")),
                "ACK 原样，不改代号"
            );
        }

        // 库上盖到别的一代（g3）：g2 仍不是库上那一代，照旧是证据。
        store.note_room_generation_stamped(7997, Some("g3"));
        let still = store.enforce_root_limit(1, false);
        assert_eq!((still.evicted, still.resident_after), (0, 2), "{still:?}");

        // 房间开关关着盖章（`Cleared`）：没有库上那一代可比，只看 stray 集合——仍是证据。
        store.note_room_generation_stamped(7997, None);
        let cleared = store.enforce_root_limit(1, false);
        assert_eq!(
            (cleared.evicted, cleared.resident_after),
            (0, 2),
            "{cleared:?}"
        );

        // 库上盖到 g2：这一代的边就是库上的边，ACK 不再是证据——最旧的 evidence_a 出，收到上限。
        store.note_room_generation_stamped(7997, Some("g2"));
        let released = store.enforce_root_limit(1, false);
        assert_eq!(
            (released.evicted, released.resident_after),
            (1, 1),
            "{released:?}"
        );
        assert!(!released.still_over_limit());
        assert!(
            store
                .receipt(ProjectionScope::Current, evidence_a)
                .is_none(),
            "盖到同一代之后按提交序出：最旧的先"
        );
        assert!(
            store
                .receipt(ProjectionScope::Current, evidence_b)
                .is_some()
        );
        assert_eq!(store.overlay_evictions_total(), 2);
    }

    /// 库上那一格的**逐出镜像**要跟着库走（2026-10-15）：重建清边那一笔把整表写成 `NONE`
    /// （[`ModelMemoryStore::clear_stamped_room_generations`]），整库重算盖章换成新代
    /// （[`ModelMemoryStore::note_room_generation_stamped`]）。镜像落后的后果在第二相里钉住：
    /// 它按镜像判「库上是不是这一代」，镜像说「是」，那一代的 ACK 就不再是证据、可被逐出
    /// ——而它是 `room_recompute::request_for_task` 的空段定向与 `query_service::room_calculation_status`
    /// 的一票否决点得到那几根的唯一证据（ADR-073 F3）。所以两个写库点都得同步这一格。
    #[test]
    fn the_eviction_mirror_follows_the_durable_room_generation() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let ack_with_rooms = |receipt: &RootReceipt, generation: &str| {
            let mut ack = ack_matching(receipt, 7997, PersistMedium::RocksDb);
            ack.room_membership = true;
            ack.room_generation = Some(generation.into());
            ack
        };
        // 提交序 = 逐出序：另一代的证据根最旧，两根普通根在后。
        let evidence = RefNo::new(7997, 1);
        let plain_a = RefNo::new(7997, 2);
        let plain_b = RefNo::new(7997, 3);
        for (root, name, generation) in [
            (evidence, "evidence", "g2"),
            (plain_a, "plain-a", "g1"),
            (plain_b, "plain-b", "g1"),
        ] {
            let receipt = commit_root(&store, root, name);
            assert!(store.record_publication_ack(
                ProjectionScope::Current,
                root,
                ack_with_rooms(&receipt, generation),
            ));
        }
        store.note_stray_generation_written(7997, "g2");

        // 清边那一笔之后：库上那一格整表是 `NONE`，镜像跟着整表清 —— g2 照旧是证据，
        // 出的是最旧的**普通**根，证据根留在投影里。
        store.note_room_generation_stamped(7997, Some("g2"));
        store.clear_stamped_room_generations();
        let cleared = store.enforce_root_limit(2, false);
        assert_eq!(
            (cleared.evicted, cleared.resident_after),
            (1, 2),
            "{cleared:?}"
        );
        assert!(
            store.receipt(ProjectionScope::Current, evidence).is_some(),
            "库上没有那一代时，本进程写过代号的那枚 ACK 仍是 F3 证据，不进候选"
        );
        assert!(
            store.receipt(ProjectionScope::Current, plain_a).is_none(),
            "出的是最旧的普通根"
        );

        // 镜像落后一相：库上盖到 g2，而镜像还停在别处——这一代的 ACK 就被当成库上那一代放行逐出。
        assert!(
            store.receipt(ProjectionScope::Current, evidence).is_some()
                && store.receipt(ProjectionScope::Current, plain_b).is_some(),
            "控制：这一相开始前两根都在"
        );
        store.note_room_generation_stamped(7997, Some("g2"));
        let stamped = store.enforce_root_limit(1, false);
        assert_eq!(
            (stamped.evicted, stamped.resident_after),
            (1, 1),
            "{stamped:?}"
        );
        assert!(
            store.receipt(ProjectionScope::Current, evidence).is_none(),
            "盖到同一代之后这一代不再是证据，按提交序出"
        );
        assert!(store.receipt(ProjectionScope::Current, plain_b).is_some());
    }

    /// d-149 补丁 D7（2026-09-22）：房间开关开着时，ACK 没带房间代号的根（发布时没算房间）是
    /// `room_recompute::stale_acked_roots` 会点名补边的那一类——不进逐出候选；开关关着时它与普通根无异。
    /// 带代号的 ACK 不受这一条影响（仍只看 stray 证据那一条）。
    #[test]
    fn a_root_published_without_room_membership_while_the_switch_is_on_is_not_evictable() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let owed = RefNo::new(7997, 1);
        let with_rooms = RefNo::new(7997, 2);
        // 提交序 = 逐出序：没算房间的最旧。
        let owed_receipt = commit_root(&store, owed, "owed");
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            owed,
            ack_matching(&owed_receipt, 7997, PersistMedium::RocksDb),
        ));
        let with_rooms_receipt = commit_root(&store, with_rooms, "with-rooms");
        let mut ack = ack_matching(&with_rooms_receipt, 7997, PersistMedium::RocksDb);
        ack.room_membership = true;
        ack.room_generation = Some("g1".into());
        assert!(store.record_publication_ack(ProjectionScope::Current, with_rooms, ack));

        // 开关开着：最旧的 owed 欠着房间边，不逐——出的是带代号的 with_rooms；剩下那根收不下去、如实报。
        let outcome = store.enforce_root_limit(1, true);
        assert_eq!(
            outcome,
            OverlayEviction {
                limit: 1,
                resident_before: 2,
                evicted: 1,
                resident_after: 1,
            },
            "{outcome:?}"
        );
        assert!(
            store.receipt(ProjectionScope::Current, owed).is_some(),
            "欠房间边的根留着"
        );
        assert!(
            store
                .receipt(ProjectionScope::Current, with_rooms)
                .is_none()
        );

        commit_root(&store, RefNo::new(7997, 3), "third");
        let stuck = store.enforce_root_limit(1, true);
        assert_eq!((stuck.evicted, stuck.resident_after), (0, 2), "{stuck:?}");
        assert!(
            stuck.still_over_limit(),
            "owed 不进候选、third 没 ACK：收不下去"
        );

        // 开关关着：房间边没人问，owed 就是一根普通的已落盘根——按提交序出。
        let released = store.enforce_root_limit(1, false);
        assert_eq!(
            (released.evicted, released.resident_after),
            (1, 1),
            "{released:?}"
        );
        assert!(store.receipt(ProjectionScope::Current, owed).is_none());
        assert_eq!(store.overlay_evictions_total(), 2);
    }

    /// 2026-09-22 审核 D3（内存控制计划 P2）：源上确认没了的根整个从缓存态掉——记录、回执之外，ACK / 提交序号 /
    /// 失效标记一起走，不留孤儿。此前只删记录与回执，`overlay.acks > roots` 随源上删根数累积、逐出候选（按 `receipts`
    /// 迭代）永远收不到它们。记录仍走 `remove`（进房间变化账）——这一条与 `drop_root` 的分工不变。
    #[test]
    fn evicting_a_missing_root_leaves_no_orphan_ack_or_tick() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let gone = RefNo::new(7997, 1);
        let kept = RefNo::new(7997, 2);
        for (root, name) in [(gone, "gone"), (kept, "kept")] {
            let receipt = commit_root(&store, root, name);
            assert!(store.record_publication_ack(
                ProjectionScope::Current,
                root,
                ack_matching(&receipt, 7997, PersistMedium::RocksDb),
            ));
        }
        let before = store.overlay_footprint();
        assert_eq!((before.records, before.roots, before.acks), (2, 2, 2));
        // 房间账清到这一刻：之后的变化才算「这一轮的」。
        let (baseline, _, _, _) = store.room_snapshot(7997, true);
        assert!(store.ack_rooms(7997, baseline));

        let epoch = store.commit_epoch(7997);
        assert!(store.evict_missing_root(gone, epoch));
        let after = store.overlay_footprint();
        assert_eq!(
            (after.records, after.roots, after.acks),
            (1, 1, 1),
            "ACK 跟回执一起走，不留孤儿: {after:?}"
        );
        assert!(
            store
                .publication_ack(ProjectionScope::Current, gone)
                .is_none()
        );
        assert!(
            store
                .publication_ack(ProjectionScope::Current, kept)
                .is_some()
        );
        {
            let scopes = store.read();
            let state = scopes.get(&ScopeKey::Current).expect("current scope");
            assert!(
                !state.commit_ticks.contains_key(&packed_refno(gone)),
                "提交序号也不留"
            );
            assert!(state.commit_ticks.contains_key(&packed_refno(kept)));
        }
        // 房间变化账里记的是一次删除（记录走 `remove`，不是 `evict`）——与 drop_root 的分工不变。
        let (_, _, changes, _) = store.room_snapshot(7997, false);
        let gone_member = packed_refno(RefNo::new(gone.word0, gone.word1 + 1000));
        assert!(
            changes
                .get(&gone_member)
                .is_some_and(|change| change.before.len() == 1 && change.after.is_empty()),
            "源上没了的根是删除，进房间变化账: {changes:?}"
        );
        assert_eq!(changes.len(), 1, "kept 没动，账上只有 gone 那一条");

        // 只剩 kept 一根、上限 1：数的是回执，不逐——孤儿不会把 resident_before 数错。
        let outcome = store.enforce_root_limit(1, false);
        assert_eq!(
            (
                outcome.resident_before,
                outcome.evicted,
                outcome.resident_after
            ),
            (1, 0, 1),
            "{outcome:?}"
        );
    }

    /// d-149：逐出嵌套根时，与仍常驻的另一个回执**共有**的记录留下（归那个回执继续持有）；
    /// 只归被逐出根自己的记录才掉——与 `drop_cached_root` 同一条保护。
    #[test]
    fn evicting_a_nested_root_keeps_the_records_its_resident_parent_still_holds() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let parent = RefNo::new(7997, 10);
        let nested = RefNo::new(7997, 20);
        let mut own = record("own", RefNo::new(7997, 11), parent, 7997);
        own.ancestors = vec![packed_refno(own.source_refno), packed_refno(parent)];
        let mut shared = record("shared", RefNo::new(7997, 21), nested, 7997);
        shared.ancestors = vec![
            packed_refno(shared.source_refno),
            packed_refno(nested),
            packed_refno(parent),
        ];
        let parent_receipt = limit_receipt("parent", 2);
        let nested_receipt = limit_receipt("nested", 1);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![own, shared],
                receipt: Some((parent, parent_receipt.clone())),
                ..Default::default()
            }],
        );
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                receipt: Some((nested, nested_receipt.clone())),
                ..Default::default()
            }],
        );
        assert_eq!(
            store
                .records_of_root(ProjectionScope::Current, parent)
                .len(),
            2
        );
        assert_eq!(
            store
                .records_of_root(ProjectionScope::Current, nested)
                .len(),
            1
        );
        // 只有嵌套根落了盘：它是唯一候选。
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            nested,
            ack_matching(&nested_receipt, 7997, PersistMedium::RocksDb),
        ));

        let outcome = store.enforce_root_limit(1, false);
        assert_eq!(
            (outcome.evicted, outcome.resident_after),
            (1, 1),
            "{outcome:?}"
        );
        assert!(store.receipt(ProjectionScope::Current, nested).is_none());
        assert_eq!(
            store
                .records_of_root(ProjectionScope::Current, parent)
                .len(),
            2,
            "共有记录归父根的回执继续持有，一条不掉"
        );
        assert_eq!(store.current_counts(), (2, 1));

        // 反过来：父根落了盘、嵌套根还没有 → 父根出，只掉它独有的那条。
        let store = ModelMemoryStore::default();
        let mut own = record("own", RefNo::new(7997, 11), parent, 7997);
        own.ancestors = vec![packed_refno(own.source_refno), packed_refno(parent)];
        let mut shared = record("shared", RefNo::new(7997, 21), nested, 7997);
        shared.ancestors = vec![
            packed_refno(shared.source_refno),
            packed_refno(nested),
            packed_refno(parent),
        ];
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![own, shared],
                receipt: Some((parent, parent_receipt.clone())),
                ..Default::default()
            }],
        );
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                receipt: Some((nested, nested_receipt)),
                ..Default::default()
            }],
        );
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            parent,
            ack_matching(&parent_receipt, 7997, PersistMedium::RocksDb),
        ));
        let outcome = store.enforce_root_limit(1, false);
        assert_eq!(
            (outcome.evicted, outcome.resident_after),
            (1, 1),
            "{outcome:?}"
        );
        assert!(store.receipt(ProjectionScope::Current, parent).is_none());
        assert_eq!(
            store
                .records_of_root(ProjectionScope::Current, nested)
                .len(),
            1,
            "嵌套根仍持有共有的那条"
        );
        assert_eq!(store.current_counts(), (1, 1), "父根独有的那条掉了");
    }

    /// d-149 观测：`overlay_footprint` 查时现算——条数与 `current_counts` 同一口径，字节随记录 / 回执 / ACK
    /// 单调增长，祖先链更长的记录（索引里多几份 `record_id` 副本）估得更大；空作用域全 0。
    #[test]
    fn the_overlay_footprint_counts_what_is_resident_and_grows_with_it() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        assert_eq!(store.overlay_footprint(), OverlayFootprint::default());

        let root = RefNo::new(7997, 1);
        let receipt = commit_root(&store, root, "one");
        let after_one = store.overlay_footprint();
        assert_eq!(
            (after_one.records, after_one.roots, after_one.acks),
            (1, 1, 0),
            "{after_one:?}"
        );
        assert!(
            after_one.approx_bytes
                >= std::mem::size_of::<ProjectedGeometry>() + std::mem::size_of::<RootReceipt>(),
            "{after_one:?}"
        );
        assert_eq!(
            (after_one.records, after_one.roots),
            store.current_counts(),
            "条数与 current_counts 同一口径"
        );

        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            root,
            ack_matching(&receipt, 7997, PersistMedium::RocksDb),
        ));
        let with_ack = store.overlay_footprint();
        assert_eq!(with_ack.acks, 1);
        assert!(with_ack.approx_bytes > after_one.approx_bytes, "ACK 也算钱");

        // 祖先链长一倍的记录：索引里多几份 record_id 副本，估得更大。
        let short = record("short", RefNo::new(7997, 11), RefNo::new(7997, 10), 7997);
        let mut long = short.clone();
        long.record_id = "long!".into();
        long.ancestors = vec![1, 2, 3, 4, 5, 6];
        assert!(approx_record_bytes(&long) > approx_record_bytes(&short));

        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![short, long],
                ..Default::default()
            }],
        );
        let with_more = store.overlay_footprint();
        assert_eq!(with_more.records, 3);
        assert!(with_more.approx_bytes > with_ack.approx_bytes);

        store.clear_dbnum(&RemovalAuthority::for_tests(), 7997);
        let cleared = store.overlay_footprint();
        assert_eq!(
            (
                cleared.records,
                cleared.roots,
                cleared.acks,
                cleared.approx_bytes
            ),
            (0, 0, 0, 0),
            "删光之后记录那半的账也归零: {cleared:?}"
        );
    }

    /// 内存控制计划 P7（承 codex/adr084-cache-followups D3）：随根携带的房间边只在 flush 里读一次，
    /// ACK 记下就从回执上摘掉；`approx_bytes` 把它算进去、`receipt_room_bytes` 单列——没 ACK 的根带着、
    /// ACK 过的为 0；对不上的 ACK 不收、边也不动。
    #[test]
    fn a_matching_ack_drops_the_carried_room_edges_from_the_receipt() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let root = RefNo::new(7997, 1);
        let mut receipt = limit_receipt("with-rooms", 1);
        // 一根几十个构件的边——比一枚 ACK 重得多，摘掉之后总账要真的往下走。
        receipt.room = Some(CarriedRoomEdges {
            generation: "g1".into(),
            elements: (0..40).map(|i| format!("24381/{}", 1001 + i)).collect(),
            edges: (0..40)
                .map(|i| CarriedRoomEdge {
                    panel: "24381/5000".into(),
                    room_num: "R512".into(),
                    member: format!("24381/{}", 1001 + i),
                    inside_count: 8,
                    center_dist: 120.5,
                })
                .collect(),
        });
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("with-rooms", RefNo::new(7997, 1001), root, 7997)],
                receipt: Some((root, receipt.clone())),
                ..Default::default()
            }],
        );
        let carrying = store.overlay_footprint();
        assert!(carrying.receipt_room_bytes > 0, "{carrying:?}");
        assert!(
            store
                .receipt(ProjectionScope::Current, root)
                .is_some_and(|receipt| receipt.room.is_some())
        );

        // 对不上的 ACK（别的 manifest）：不收、边不动。
        let mut stale = ack_matching(&receipt, 7997, PersistMedium::RocksDb);
        stale.manifest_hash = "somebody-else".into();
        assert!(!store.record_publication_ack(ProjectionScope::Current, root, stale));
        assert!(
            store
                .receipt(ProjectionScope::Current, root)
                .is_some_and(|receipt| receipt.room.is_some())
        );

        // 对上了：ACK 记下、边摘掉、字节归零；回执别的格不动。
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            root,
            ack_matching(&receipt, 7997, PersistMedium::RocksDb),
        ));
        let acked = store
            .receipt(ProjectionScope::Current, root)
            .expect("receipt stays");
        assert!(acked.room.is_none(), "ACK 之后回执上的边没有读者");
        assert_eq!(acked.manifest_hash, receipt.manifest_hash);
        assert_eq!(acked.geometry_count, receipt.geometry_count);
        let dropped = store.overlay_footprint();
        assert_eq!(dropped.receipt_room_bytes, 0);
        assert!(
            dropped.approx_bytes < carrying.approx_bytes,
            "{dropped:?} vs {carrying:?}"
        );
        assert!(!store.root_needs_persist(root), "ACK 仍与回执相符");
    }

    /// 内存控制计划 P4：每一格 `Historical(<key>)` 作用域的体量与 overlay 同一把尺、按键升序列出，
    /// `Current` 不在里面；丢了那格就不再列。
    #[test]
    fn the_historical_footprint_lists_each_snapshot_scope_with_the_overlay_ruler() {
        let store = store();
        assert!(store.historical_footprint().is_empty());
        commit_root(&store, RefNo::new(7997, 1), "current-only");

        let root = RefNo::new(7997, 10);
        store.commit(
            ProjectionScope::Historical("b@2"),
            vec![ProjectionCommit {
                upserts: vec![record("hb", RefNo::new(7997, 11), root, 7997)],
                ..Default::default()
            }],
        );
        store.commit(
            ProjectionScope::Historical("a@1"),
            vec![ProjectionCommit {
                upserts: vec![
                    record("ha1", RefNo::new(7997, 12), root, 7997),
                    record("ha2", RefNo::new(7997, 13), root, 7997),
                ],
                receipt: Some((root, limit_receipt("ha", 2))),
                ..Default::default()
            }],
        );

        let scopes = store.historical_footprint();
        assert_eq!(
            scopes
                .iter()
                .map(|scope| (
                    scope.snapshot_key.as_str(),
                    scope.footprint.records,
                    scope.footprint.roots
                ))
                .collect::<Vec<_>>(),
            vec![("a@1", 2, 1), ("b@2", 1, 0)],
            "按键升序、Current 不在里面: {scopes:?}"
        );
        assert!(scopes[0].footprint.approx_bytes > scopes[1].footprint.approx_bytes);
        assert_eq!(
            store.overlay_footprint().records,
            1,
            "overlay 那把尺只量 Current"
        );

        store.drop_scope(ProjectionScope::Historical("a@1"));
        assert_eq!(
            store
                .historical_footprint()
                .iter()
                .map(|scope| scope.snapshot_key.clone())
                .collect::<Vec<_>>(),
            vec!["b@2".to_string()]
        );
    }

    /// d-149：LRU 键是**最近一次盖回执**的序号——同一根再提交一次就排到最新，读它不刷新。
    #[test]
    fn recommitting_a_root_moves_it_to_the_newest_end_of_the_eviction_order() {
        use crate::fast_model::model_db_adapter::PersistMedium;
        let store = store();
        let first = RefNo::new(7997, 1);
        let second = RefNo::new(7997, 2);
        commit_root(&store, first, "first");
        let second_receipt = commit_root(&store, second, "second");
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            second,
            ack_matching(&second_receipt, 7997, PersistMedium::RocksDb),
        ));
        // 读不刷新序：读了 first 之后再提交一版，它才排到最新。
        let _ = store.records_of_root(ProjectionScope::Current, first);
        let first_again = commit_root(&store, first, "first-v2");
        assert!(store.record_publication_ack(
            ProjectionScope::Current,
            first,
            ack_matching(&first_again, 7997, PersistMedium::RocksDb),
        ));

        let outcome = store.enforce_root_limit(1, false);
        assert_eq!(
            (outcome.evicted, outcome.resident_after),
            (1, 1),
            "{outcome:?}"
        );
        assert!(
            store.receipt(ProjectionScope::Current, second).is_none(),
            "second 的回执更旧，先出"
        );
        assert!(store.receipt(ProjectionScope::Current, first).is_some());
    }

    /// ptset 分表（W2）：点集只随**整根**提交进存储、按根整批替换（空表也是替换）；只重盖章（不带）与局部提交
    /// （带了也不是全集）不动已有条目；删根、忘根、整库清空把条目一起摘，之后又回到「没条目」——落库对它不动 `pe_ptset` 行。
    #[test]
    fn point_sets_follow_whole_root_commits_and_leave_with_the_root() {
        use crate::fast_model::ptset_rows::{ProjectedPoint, ProjectedPointSet};
        let store = store();
        let root = RefNo::new(7997, 100);
        let member = RefNo::new(7997, 101);
        let set = |number: u32| ProjectedPointSet {
            root,
            refno: member,
            noun: "ELBO".into(),
            points: vec![ProjectedPoint {
                number,
                noun: "PTAX".into(),
                pt: [0.0, 0.0, f64::from(number)],
                dir: [0.0, 0.0, 1.0],
                bore: Some(100.0),
            }],
            unresolved: Vec::new(),
            reason: None,
        };
        let whole_root =
            |hash: &str, point_sets: Option<Vec<ProjectedPointSet>>| ProjectionCommit {
                upserts: vec![record("m1", member, root, 7997)],
                receipt: Some((root, receipt_for(1, hash))),
                point_sets,
                ..Default::default()
            };
        assert!(
            store
                .point_sets_of_root(ProjectionScope::Current, root)
                .is_none(),
            "没提交过的根没有条目"
        );

        store.commit(
            ProjectionScope::Current,
            vec![whole_root("v1", Some(vec![set(1)]))],
        );
        assert_eq!(
            store.point_sets_of_root(ProjectionScope::Current, root),
            Some(vec![set(1)])
        );

        // 只重盖章（`cached_root_commit`）不带点集：已有的不动。
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                receipt: Some((root, receipt_for(1, "v1-restamp"))),
                ..Default::default()
            }],
        );
        assert_eq!(
            store.point_sets_of_root(ProjectionScope::Current, root),
            Some(vec![set(1)])
        );

        // 局部提交就算带了点集也不替换：局部不是全集。
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![record("m2", RefNo::new(7997, 102), root, 7997)],
                receipt: Some((root, receipt_for(0, "placeholder"))),
                point_sets: Some(vec![set(2)]),
                scope: CommitScope::Partial,
                ..Default::default()
            }],
        );
        assert_eq!(
            store.point_sets_of_root(ProjectionScope::Current, root),
            Some(vec![set(1)])
        );

        // 整根再提交带空表：替换成空（成员全没了 = 旧行该清）；再带点集：替换。
        store.commit(
            ProjectionScope::Current,
            vec![whole_root("v2", Some(Vec::new()))],
        );
        assert_eq!(
            store.point_sets_of_root(ProjectionScope::Current, root),
            Some(Vec::new())
        );
        store.commit(
            ProjectionScope::Current,
            vec![whole_root("v3", Some(vec![set(3)]))],
        );
        assert_eq!(
            store.point_sets_of_root(ProjectionScope::Current, root),
            Some(vec![set(3)])
        );

        // 忘根：条目一起摘。
        store.forget_retired_root(ProjectionScope::Current, root);
        assert!(
            store
                .point_sets_of_root(ProjectionScope::Current, root)
                .is_none()
        );

        // 删根：条目一起摘。
        store.commit(
            ProjectionScope::Current,
            vec![whole_root("v4", Some(vec![set(4)]))],
        );
        assert_eq!(
            store.point_sets_of_root(ProjectionScope::Current, root),
            Some(vec![set(4)])
        );
        store.retire_deleted_root(ProjectionScope::Current, root);
        assert!(
            store
                .point_sets_of_root(ProjectionScope::Current, root)
                .is_none()
        );

        // 整库清空：回执没了，条目跟着没。
        store.commit(
            ProjectionScope::Current,
            vec![whole_root("v5", Some(vec![set(5)]))],
        );
        store.clear_dbnum(&RemovalAuthority::for_tests(), 7997);
        assert!(
            store
                .point_sets_of_root(ProjectionScope::Current, root)
                .is_none()
        );
    }
}
