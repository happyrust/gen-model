//! 常驻房间模型（Resident Room Model）——房间→面板拓扑与在册面板几何的进程内缓存。
//!
//! 2026-09-07 grill 四轮定下（`docs/plans/2026-09-07-resident-room-model-plan.md` §8，共识 d-3）：
//!
//! 1. **一份真值，两份视图。** 它是冻结 E3D 文件（拓扑）与库里那一份几何（`inst_relate`
//!    实时行，d-21 / ADR-072 D4——发布视图表随 publish 阶段退役）的**缓存**，不是第二份真值：
//!    换代只以会话摘要为键整份替换（[`ResidentRooms::install`]），不逐条修补。`latest` 与
//!    `published` 两份并存，**回答归属的入口只许经 [`ResidentRooms::for_membership`]**——
//!    摄入形态永远拿不到 `latest`。拿错了不报错，只是房间号静默算错，所以这一条是源码钉。
//! 2. **判不了就不写。** 合成拓扑是跨文件的（`room_topology_source::compose` 一张 lookup），
//!    任一文件读不到 / 分片不齐 → 整份 `Err`（[`ResidentBuildError`]），不产半份模型。
//! 3. **触发源只有一个。** 结构触发是账本（`room_structural_trigger`）；这里的 [`TopologyDiff`]
//!    只在启动对比与护栏两处出手，**不产** `RoomRecalcPanel`。
//! 4. **房间是参照系，不是增量的一部分**（第 5 轮 Q17–Q20）。[`initialize_at_startup`] 在启动
//!    最前段建模，范围是 MDB **全部** DESI（`design_sources()`），不看 `watch_dbnums`、不看
//!    上弦位——本文件与 `room_topology` / `room_topology_source` 一律**不得引用 `watch_scope`**
//!    （源码钉 `room_files_never_consult_the_watch_scope`）；哪些清单行归文件轮次管由调用方
//!    作为参数传进来，初始化只替**不归任何轮次管**的文件前进清单行。
//!
//! P1（本文件）只有本体：合成、摘要、diff、网格缓存、两代存放，一行生产路径未接。接线
//! （`drain_rooms_selected` 进串行锁后按清单键懒换代、三条归属入口改读这里）在 P2，
//! 开关 `room_resident_model` 默认开，仍可显式关闭以走兼容读取路径。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::{GeomInstQuery, RefnoEnum};
use anyhow::Context;
use glam::Mat4;
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::shape::TriMesh;
use sha2::{Digest, Sha256};

use crate::fast_model::room_load::{
    PanelProvenance, RoomFunnel, RoomLoadPolicy, RoomLoadReport, RoomLoadSummary,
};
use crate::fast_model::room_model::{RoomPanelMap, RoomPanels, room_panel_map_from_groups};
use crate::fast_model::room_predicate::aabb_is_usable;
use crate::fast_model::room_topology::{RoomGroup, RoomHierarchy, room_panel_groups};
use crate::options::DataFace;

/// 一份模型跟着哪一路形态走。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ResidentForm {
    /// 摄入：键 = 各 DESI `(dbnum, sesno, token)` 的规范摘要（与读透同源；发布清单键随
    /// ADR-062 一起作废）。名字保留是为了 `/health` 与回执的 `form` 字面不变。
    Published,
    /// 读透：当前文件会话，键 = 各 DESI `(dbnum, sesno, token)` 的规范摘要
    /// （与 `room_topology::load_room_groups_from_files` 的 composite 同一个字符串）。
    Latest,
}

impl ResidentForm {
    pub(crate) fn for_face(face: DataFace) -> Self {
        if face.is_read_through() {
            Self::Latest
        } else {
            Self::Published
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Latest => "latest",
        }
    }
}

/// 一份模型的身份：形态 + 那一路的键。键相同 = 同一组文件版本 = 同一份模型。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ResidentManifest {
    pub form: ResidentForm,
    pub key: String,
}

/// 在册面板的一条几何实例，世界矩阵已经乘好（`world_trans * transform`）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResidentInst {
    pub geo_hash: String,
    pub matrix: Mat4,
}

/// 一块在册面板：拓扑归属 + 几何。同一 refno 的多条 `inst_relate` 行并成一块
/// （包围盒取并、实例取并），与 `PanelIndex` 一行一条的存法不同，但候选相交与网格集合一致。
#[derive(Debug, Clone)]
pub(crate) struct ResidentPanel {
    pub panel: RefnoEnum,
    pub room: RefnoEnum,
    pub room_num: String,
    pub world_aabb: Aabb,
    pub insts: Vec<ResidentInst>,
    pub has_neg: bool,
}

impl ResidentPanel {
    /// Preserve the preloaded world-space instances when adapting an older
    /// calculation entry; no model row or mesh needs to be fetched again.
    pub(crate) fn room_inst(&self) -> GeomInstQuery {
        use bevy_transform::components::Transform;
        GeomInstQuery {
            refno: self.panel,
            old_refno: None,
            owner: self.room,
            world_aabb: self.world_aabb,
            world_trans: Transform::IDENTITY,
            insts: self
                .insts
                .iter()
                .map(|inst| aios_core::ModelHashInst {
                    geo_hash: inst.geo_hash.clone(),
                    transform: aios_core::transform_from_mat4(inst.matrix),
                    ..Default::default()
                })
                .collect(),
            has_neg: self.has_neg,
            generic: "PANE".into(),
            pts: None,
            date: None,
        }
    }
}

/// 三角网缓存键：`.mesh` 按内容寻址不可变，键里再带世界矩阵的位模式，命中即可复用、
/// 永不陈旧（工程默认①）。`Ord` 给换代回收的活键集（`BTreeSet`）用。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct MeshKey {
    geo_hash: String,
    matrix_bits: [u32; 16],
}

impl MeshKey {
    fn new(geo_hash: &str, matrix: Mat4) -> Self {
        Self {
            geo_hash: geo_hash.to_string(),
            matrix_bits: matrix.to_cols_array().map(f32::to_bits),
        }
    }
}

/// 跨代共享的世界坐标三角网。模型换代只换拓扑与实例表，网格照旧命中。
#[derive(Default)]
pub(crate) struct MeshCache {
    inner: RwLock<HashMap<MeshKey, Arc<TriMesh>>>,
}

impl MeshCache {
    pub(crate) fn len(&self) -> usize {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn get_or_build(
        &self,
        key: MeshKey,
        build: impl FnOnce() -> Result<TriMesh, String>,
    ) -> Result<Arc<TriMesh>, String> {
        if let Some(hit) = self
            .inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Ok(hit.clone());
        }
        let built = Arc::new(build()?);
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        Ok(guard.entry(key).or_insert(built).clone())
    }

    /// [`Self::get_or_build`] 的闸内版本（S3.2）：命中只碰一次读锁；未命中把 `.mesh`
    /// 读取与三角网构建放进几何 CPU 闸（[`run_gated_cpu`]）——预热的 fan-out 与生成
    /// 路径共用同一份额度，闸就是唯一的并发与内存限流阀门。
    ///
    /// [`run_gated_cpu`]: crate::fast_model::concurrency::run_gated_cpu
    async fn get_or_build_gated(
        &self,
        key: MeshKey,
        mesh_dir: &Path,
        geo_hash: String,
        matrix: Mat4,
    ) -> Result<Arc<TriMesh>, String> {
        if let Some(hit) = self
            .inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
        {
            return Ok(hit.clone());
        }
        let mesh_dir = mesh_dir.to_path_buf();
        let built = crate::fast_model::concurrency::run_gated_cpu(move || {
            build_tri_mesh(&mesh_dir, &geo_hash, matrix).map_err(anyhow::Error::msg)
        })
        .await
        .map_err(|error| format!("{error:#}"))?;
        let built = Arc::new(built);
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        Ok(guard.entry(key).or_insert(built).clone())
    }

    fn retain(&self, live: &BTreeSet<MeshKey>) {
        self.inner
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|key, _| live.contains(key));
    }
}

/// 读 `{geo_hash}.mesh`，经 [`crate::fast_model::room_predicate::panel_tri_mesh`]（焊接、剔退化、乘世界矩阵）
/// 建判定用三角网——面板三角网全仓只有那一处口径。
pub(crate) fn build_tri_mesh(
    mesh_dir: &Path,
    geo_hash: &str,
    matrix: Mat4,
) -> Result<TriMesh, String> {
    let file_path = mesh_dir.join(format!("{geo_hash}.mesh"));
    let mesh = PlantMesh::des_mesh_file(&file_path)
        .map_err(|error| format!("{}: {error}", file_path.display()))?;
    crate::fast_model::room_predicate::panel_tri_mesh(&mesh, matrix)
        .ok_or_else(|| format!("{}: 三角网转换失败", file_path.display()))
}

/// 一张世界坐标三角网占的字节（顶点 + 索引），`mesh_bytes` 指标的口径。
fn tri_mesh_bytes(mesh: &TriMesh) -> usize {
    mesh.vertices().len() * 3 * std::mem::size_of::<f32>()
        + mesh.indices().len() * std::mem::size_of::<[u32; 3]>()
}

/// 拓扑摘要：对房间与面板的顺序不敏感（两条来源的遍历序可能不同），对房间名、房间集合、
/// 每间的面板集合敏感。**只看拓扑**，面板几何的变化不在这里——那一路走发布事务的
/// `RoomRecalcPanel`。
pub(crate) fn topology_digest(groups: &[RoomGroup]) -> String {
    let mut ordered: Vec<(RefnoEnum, &str, Vec<RefnoEnum>)> = groups
        .iter()
        .map(|group| {
            let mut panels = group.panels.clone();
            panels.sort();
            panels.dedup();
            (group.room, group.name.as_str(), panels)
        })
        .collect();
    ordered.sort();
    let mut digest = Sha256::new();
    digest.update(b"resident-room-topology-v1");
    for (room, name, panels) in ordered {
        digest.update(room.to_string().as_bytes());
        digest.update([0u8]);
        digest.update(name.as_bytes());
        digest.update([0u8]);
        digest.update((panels.len() as u64).to_le_bytes());
        for panel in panels {
            digest.update(panel.to_string().as_bytes());
            digest.update([0u8]);
        }
    }
    hex::encode(digest.finalize())
}

/// 几何摘要：有几何的在册面板各自的实例（`geo_hash` + 世界矩阵位模式），按面板序。
/// 它进 [`ResidentRoomModel::input_version`]——面板从有几何那一侧被搬走（`demote_panel`）后要重算，
/// 否则计算器自报的版本对不上它实际拿到的候选集。
fn geometry_digest_of(panels: &BTreeMap<RefnoEnum, ResidentPanel>) -> String {
    let mut geometry = Sha256::new();
    geometry.update(b"resident-room-geometry-v1");
    for (panel, value) in panels {
        geometry.update(panel.to_string().as_bytes());
        for inst in &value.insts {
            geometry.update(inst.geo_hash.as_bytes());
            for bits in inst.matrix.to_cols_array().map(f32::to_bits) {
                geometry.update(bits.to_le_bytes());
            }
        }
    }
    hex::encode(geometry.finalize())
}

/// 关键字过滤 + 命名校验后的在册视图——与 `room_model::load_room_panel_map` 的产物同形。
pub(crate) fn registered_map(
    groups: &[RoomGroup],
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
) -> RoomPanelMap {
    registered_map_with_funnel(groups, room_key_words, match_room_fn).0
}

/// [`registered_map`] 连同认定漏斗（Spec 036 FR-042）：候选房间节点（全部分组）→ 名字含关键字 →
/// 房间号合规（在册房间）。三个数就在认定的那一趟里数出来，不另算一遍——两份实现会各说各的。
pub(crate) fn registered_map_with_funnel(
    groups: &[RoomGroup],
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
) -> (RoomPanelMap, RoomFunnel) {
    let extractor = crate::fast_model::room_model::RoomNumExtractor::configured();
    let (keyword_groups, keyword_hits) =
        crate::fast_model::room_topology::room_panel_groups_with_extractor(
            groups,
            room_key_words,
            &extractor,
        );
    let map = room_panel_map_from_groups(keyword_groups, match_room_fn);
    let funnel = RoomFunnel {
        candidates: groups.len(),
        keyword_hits,
        compliant: map.rooms.len(),
    };
    (map, funnel)
}

/// 在册面板（去重、按 refno 排序）——几何要查的就是这一批。
pub(crate) fn registered_panels(map: &RoomPanelMap) -> Vec<RefnoEnum> {
    map.rooms
        .iter()
        .flat_map(|room| room.panels.iter().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// 一份合成好的模型。字段是只读快照，换代整份替换。
pub(crate) struct ResidentRoomModel {
    pub manifest: ResidentManifest,
    /// 未过关键字的原始分组（`room_topology::RoomGroup`）；摘要从它算。
    pub groups: Vec<RoomGroup>,
    /// 过关键字 + 命名校验的在册视图；`all_panels` 是成员候选的排除集。
    pub map: RoomPanelMap,
    /// 在册且几何可用的面板。
    pub panels: BTreeMap<RefnoEnum, ResidentPanel>,
    /// 在册却没有可用几何的面板（与 `PanelIndex::missing_panels` 同口径、同序）：从未生成、
    /// 启动预生成失败、世界包围盒不可用、`.mesh` 读不出——四种来源同一处置（ADR-073 D9）：
    /// 不进索引、逐根写边时作为保护集让开、在这里留痕，**不阻断任何根**。
    pub missing_panels: Vec<RefnoEnum>,
    /// `missing_panels` 里**有几何行、却有一行世界包围盒不可用**的那一部分。只是指标上的细分
    /// （`/health` 与横幅点名「几何不可信」而不是「还没生成」）；对归属计算与其余缺几何面板
    /// 一样是保护集。「有行却不可用挡参照」那一档随参照机制作废（ADR-073 2026-09-16 D9）。
    pub unusable_panels: BTreeSet<RefnoEnum>,
    /// MDB 声明了、搜索根里却没有文件的 DESI `(dbnum, 名字)`（ADR-073 D8）：模型按有的文件建，
    /// 缺失库里的房间与面板不在册。
    pub missing_dbnums: Vec<(u32, String)>,
    /// 这份模型带着的缺口，一条一句（缺库 / 不可用几何 / 预生成失败 / 网格预热失败）。非空 =
    /// 生命周期 `Degraded { problems }`（D10 仍放行计算器）；`/health.features.room.problems` 原样出。
    pub problems: Vec<String>,
    pub digest: String,
    pub geometry_digest: String,
    /// 这份拓扑依据的每个文件版本（按 dbnum 序）：两形态都是各 DESI 的冻结令牌。启动参照
    /// 按它们从 `room_topology_source` 的磁盘分片合成「旧」视图（共识 d-42：两形态同一条路）。
    pub source_tokens: Vec<String>,
    /// MDB DESI source set frozen for this generation, sorted by dbnum.
    pub expected_dbnums: Vec<u32>,
    /// 房间 → 声明它的那个**文件** dbnum。只有 `/health` 与回执的「无几何按库」用它
    /// （见 [`ResidentStats::missing_panels_by_dbnum`]）；纯测搭的模型可以是空的，那时退回
    /// 面板 refno 的头一段。跨文件的面板（`compose` 支持、真库未见）算在它房间那个文件名下。
    pub room_files: BTreeMap<RefnoEnum, u32>,
    /// 这份模型是怎么装出来的（Spec 036）：装载策略、分组与面板各读了多少缓存 / 重做了多少、认定漏斗、
    /// 现行规则。只有从设计文件装载的模型有（`load_file_backed`）；纯测搭的模型是 `None`，`/health`
    /// 那三格随之为 `null`。对外报数走 [`ResidentRoomModel::load_summary`]。
    pub load: Option<RoomLoadReport>,
    pub built_at: std::time::Instant,
    meshes: Arc<MeshCache>,
    mesh_warm: MeshWarmStats,
}

impl fmt::Debug for ResidentRoomModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResidentRoomModel")
            .field("manifest", &self.manifest)
            .field("rooms", &self.map.rooms.len())
            .field("registered_panels", &registered_panels(&self.map).len())
            .field("panels_with_geometry", &self.panels.len())
            .field("missing_panels", &self.missing_panels.len())
            .field("unusable_panels", &self.unusable_panels.len())
            .field("missing_dbnums", &self.missing_dbnums.len())
            .field("problems", &self.problems.len())
            .field("digest", &self.digest)
            .finish()
    }
}

/// `/health` 与回执那一格。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ResidentStats {
    pub form: &'static str,
    pub key: String,
    pub digest: String,
    pub rooms: usize,
    pub registered_panels: usize,
    pub panels_with_geometry: usize,
    pub missing_panels: usize,
    /// 无几何的在册面板按**文件** dbnum 分组（Q20 (a)）：`/health` 拿它点名「来自未监听的
    /// 库」——哪些库未监听由读 `/health` 的那一侧对 `watch_scope` 说，这里只给数。
    ///
    /// 键是文件库号（7997），不是面板 refno 的头一段（24381）：`watch_dbnums`、发布清单、
    /// 水位说的都是文件库号，照 refno 报既写错库号，又会把被监听库的面板诬成「未监听」。
    pub missing_panels_by_dbnum: BTreeMap<u32, usize>,
    /// `missing_panels` 里有几何行却不可用的那一部分（指标细分，不再挡任何东西，ADR-073 D9）。
    pub unusable_panels: usize,
    /// MDB 声明了却没有文件的 DESI（ADR-073 D8），按 dbnum 序。
    pub missing_dbnums: Vec<u32>,
    /// 这份模型带着的缺口条数（[`ResidentRoomModel::problems`]）；非空 = `Degraded`。
    pub problems: usize,
    pub meshes_cached: usize,
    pub mesh_keys_expected: usize,
    pub mesh_keys_warmed: usize,
    pub mesh_warm_failed: usize,
    pub mesh_bytes: usize,
    pub source_sessions: BTreeMap<u32, u32>,
    pub expected_dbnums: Vec<u32>,
    pub geometry_digest: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct MeshWarmStats {
    pub expected: usize,
    pub warmed: usize,
    pub failed: usize,
    pub bytes: usize,
}

impl ResidentRoomModel {
    pub(crate) fn input_version(&self) -> String {
        // Registration keywords and room-code parsing can change without an E3D
        // save. Hash the actual calculation map as well as raw source topology.
        let mut rooms: Vec<_> = self
            .map
            .rooms
            .iter()
            .map(|room| {
                let mut panels = room.panels.clone();
                panels.sort();
                (room.room.to_string(), room.room_num.clone(), panels)
            })
            .collect();
        rooms.sort();
        let mut excluded: Vec<_> = self.map.all_panels.iter().collect();
        excluded.sort();
        let mut digest = Sha256::new();
        digest.update(b"room-memory-input-v1");
        digest.update(self.digest.as_bytes());
        digest.update(self.geometry_digest.as_bytes());
        digest.update(format!("{rooms:?}:{excluded:?}").as_bytes());
        hex::encode(digest.finalize())
    }

    /// E3D output adapter. No persisted instance rows participate in this view.
    pub(crate) fn from_projection(
        manifest: ResidentManifest,
        groups: Vec<RoomGroup>,
        map: RoomPanelMap,
        records: &[crate::fast_model::model_memory_store::ProjectedGeometry],
        meshes: Arc<MeshCache>,
    ) -> Self {
        let rows = records.iter().map(|record| record.room_inst()).collect();
        Self::assemble(manifest, groups, map, rows, meshes)
    }
    fn mesh_keys(&self) -> impl Iterator<Item = MeshKey> + '_ {
        self.panels.values().flat_map(|panel| {
            panel
                .insts
                .iter()
                .map(|inst| MeshKey::new(&inst.geo_hash, inst.matrix))
        })
    }
    /// 纯函数：拓扑分组 + 几何行 → 模型。两路形态共用这一段，差别只在调用方从哪拿输入。
    pub(crate) fn assemble(
        manifest: ResidentManifest,
        groups: Vec<RoomGroup>,
        map: RoomPanelMap,
        insts: Vec<GeomInstQuery>,
        meshes: Arc<MeshCache>,
    ) -> Self {
        let digest = topology_digest(&groups);
        let mut owner_of: BTreeMap<RefnoEnum, (RefnoEnum, &str)> = BTreeMap::new();
        for room in &map.rooms {
            for panel in &room.panels {
                owner_of
                    .entry(*panel)
                    .or_insert((room.room, room.room_num.as_str()));
            }
        }
        let mut panels: BTreeMap<RefnoEnum, ResidentPanel> = BTreeMap::new();
        let mut invalid: BTreeSet<RefnoEnum> = BTreeSet::new();
        for inst in insts {
            let Some((room, room_num)) = owner_of.get(&inst.refno) else {
                continue;
            };
            if !aabb_is_usable(&inst.world_aabb) {
                invalid.insert(inst.refno);
                continue;
            }
            let entry = panels.entry(inst.refno).or_insert_with(|| ResidentPanel {
                panel: inst.refno,
                room: *room,
                room_num: room_num.to_string(),
                world_aabb: inst.world_aabb,
                insts: Vec::new(),
                has_neg: false,
            });
            entry.world_aabb.merge(&inst.world_aabb);
            entry.has_neg |= inst.has_neg;
            for geo in &inst.insts {
                entry.insts.push(ResidentInst {
                    geo_hash: geo.geo_hash.clone(),
                    matrix: (inst.world_trans * geo.transform).to_matrix(),
                });
            }
        }
        // 一条行都拿不到、或每条行的包围盒都不可用的在册面板：没几何就判不了。
        let mut missing_panels: Vec<RefnoEnum> = owner_of
            .keys()
            .copied()
            .filter(|panel| !panels.contains_key(panel) || invalid.contains(panel))
            .collect();
        for panel in &invalid {
            panels.remove(panel);
        }
        for panel in panels.values_mut() {
            panel.insts.sort_by(|a, b| {
                MeshKey::new(&a.geo_hash, a.matrix).cmp(&MeshKey::new(&b.geo_hash, b.matrix))
            });
            panel.insts.dedup_by(|a, b| {
                MeshKey::new(&a.geo_hash, a.matrix) == MeshKey::new(&b.geo_hash, b.matrix)
            });
        }
        missing_panels.sort_by_key(RefnoEnum::to_string);
        let geometry_digest = geometry_digest_of(&panels);
        let mut model = Self {
            manifest,
            groups,
            map,
            panels,
            missing_panels,
            unusable_panels: invalid,
            missing_dbnums: Vec::new(),
            problems: Vec::new(),
            digest,
            geometry_digest,
            source_tokens: Vec::new(),
            expected_dbnums: Vec::new(),
            room_files: BTreeMap::new(),
            load: None,
            built_at: std::time::Instant::now(),
            meshes,
            mesh_warm: MeshWarmStats::default(),
        };
        // 有几何行却世界包围盒不可用的面板：留痕成一条缺口（ADR-073 D9），不阻断。
        let unusable: Vec<RefnoEnum> = model.unusable_panels.iter().copied().collect();
        for panel in unusable {
            let dbnum = model.file_of_panel(panel);
            model.problems.push(format!(
                "dbnum={dbnum} panel={panel} stage=geometry reason=invalid-geometry"
            ));
        }
        model
    }

    pub(crate) fn with_source_tokens(mut self, tokens: Vec<String>) -> Self {
        self.source_tokens = tokens;
        self
    }

    /// MDB 声明了却没有文件的 DESI（ADR-073 D8）：记下来、每个库一条缺口。
    pub(crate) fn with_missing_dbnums(mut self, mut missing: Vec<(u32, String)>) -> Self {
        missing.sort();
        missing.dedup();
        for (dbnum, name) in &missing {
            self.problems.push(format!(
                "dbnum={dbnum} stage=source reason=missing-desi-file name={name}"
            ));
        }
        self.missing_dbnums = missing;
        self
    }

    /// 建模路上别处发现的缺口（启动预生成一块面板失败等）：原样追加，不去重、不排序——
    /// 调用方按发生顺序给。
    pub(crate) fn with_problems(mut self, problems: impl IntoIterator<Item = String>) -> Self {
        self.problems.extend(problems);
        self
    }

    /// 一块在册面板此刻的世界盒：有几何就是它的盒；在保护集里 / 不在册 = `None`。只给 [`PanelDelta::between`]
    /// 填 `PanelMove` 用。此前这里还带着保护集成员的「上一次可用盒」（L1 的 `protected_bounds`）——反查拿它当旧盒去问
    /// 「离开的成员在哪」；2026-09-19 L1-P 之后离开的成员从库上按面板取（`room_reverse::durable_panel_members`），
    /// 旧盒不再是反查的输入，那一份随之退役。
    pub(crate) fn current_bounds(&self, panel: RefnoEnum) -> Option<PanelBounds> {
        self.panels
            .get(&panel)
            .map(|resident| PanelBounds::from_aabb(&resident.world_aabb))
    }

    /// 一块在册面板的几何判不了（`.mesh` 读不出 / 三角化失败）：从有几何那一侧搬到
    /// `missing_panels`——它此后是保护集的一员，不是候选。几何摘要随之重算。
    fn demote_panel(&mut self, panel: RefnoEnum) {
        let removed = self.panels.remove(&panel).is_some();
        if !self.missing_panels.contains(&panel) {
            self.missing_panels.push(panel);
            self.missing_panels.sort_by_key(RefnoEnum::to_string);
        }
        if removed {
            self.geometry_digest = geometry_digest_of(&self.panels);
        }
    }

    fn with_expected_dbnums(mut self, mut dbnums: Vec<u32>) -> Self {
        dbnums.sort_unstable();
        dbnums.dedup();
        self.expected_dbnums = dbnums;
        self
    }

    pub(crate) fn with_room_files(mut self, room_files: BTreeMap<RefnoEnum, u32>) -> Self {
        self.room_files = room_files;
        self
    }

    pub(crate) fn with_load_report(mut self, report: RoomLoadReport) -> Self {
        self.load = Some(report);
        self
    }

    /// 装载报告对着**此刻**的几何算好的样子：读缓存 / 重新生成两格只数现在有可用几何的面板，拿回来却
    /// 没有可用几何的进「无几何」。网格预热会把读不出网格的面板降级，所以报数在这里现算，不在装载时定死。
    /// 没有装载报告就是 `None`。
    pub(crate) fn load_summary(&self) -> Option<RoomLoadSummary> {
        self.load
            .as_ref()
            .map(|report| report.summarize(|panel| self.panels.contains_key(&panel)))
    }

    /// 房间算在哪个文件库号名下：先查 `room_files`，纯测未填时退回 refno 头一段。
    pub(crate) fn file_of_room(&self, room: RefnoEnum) -> u32 {
        self.room_files
            .get(&room)
            .copied()
            .unwrap_or_else(|| room.refno().get_0())
    }

    /// 当前模型中所有定义了在册房间的 `dbnum` 集合。
    pub(crate) fn room_dbnums(&self) -> BTreeSet<u32> {
        self.map
            .rooms
            .iter()
            .map(|room| self.file_of_room(room.room))
            .collect()
    }

    /// 提取指定 `dbnum` 名下的在册 `RoomPanelMap` 子集（供单库增量对比）。
    pub(crate) fn map_for_dbnum(&self, dbnum: u32) -> RoomPanelMap {
        let rooms: Vec<RoomPanels> = self
            .map
            .rooms
            .iter()
            .filter(|room| self.file_of_room(room.room) == dbnum)
            .cloned()
            .collect();
        let all_panels = rooms
            .iter()
            .flat_map(|room| room.panels.iter().copied())
            .collect();
        RoomPanelMap { rooms, all_panels }
    }

    /// 这块在册面板算在哪个**文件**库号名下：先看它归属的房间来自哪个文件，没有文件归属
    /// （纯测模型）才退回 refno 的头一段。启动对比的回执按它给「无几何」分组
    /// （`room_startup::split_recalc_by_geometry`），与 [`ResidentStats::missing_panels_by_dbnum`] 同口径。
    pub(crate) fn file_of_panel(&self, panel: RefnoEnum) -> u32 {
        self.map
            .rooms
            .iter()
            .find(|room| room.panels.contains(&panel))
            .and_then(|room| self.room_files.get(&room.room).copied())
            .unwrap_or_else(|| panel.refno().get_0())
    }

    pub(crate) fn panel(&self, panel: RefnoEnum) -> Option<&ResidentPanel> {
        self.panels.get(&panel)
    }

    /// 一块面板的世界坐标三角网，经共享缓存。失败逐条留着：调用方要按面板汇总
    /// 「哪几块判不了」，与 `PanelMeshes::build` 同口径。
    pub(crate) fn panel_tri_meshes(
        &self,
        panel: RefnoEnum,
        mesh_dir: &Path,
    ) -> Result<Vec<Arc<TriMesh>>, Vec<String>> {
        let Some(entry) = self.panels.get(&panel) else {
            return Err(vec![format!(
                "面板 {panel} 不在常驻模型里（不在册或没有几何）"
            )]);
        };
        let mut meshes = Vec::with_capacity(entry.insts.len());
        let mut failures = Vec::new();
        for inst in &entry.insts {
            match self
                .meshes
                .get_or_build(MeshKey::new(&inst.geo_hash, inst.matrix), || {
                    build_tri_mesh(mesh_dir, &inst.geo_hash, inst.matrix)
                }) {
                Ok(mesh) => meshes.push(mesh),
                Err(failure) => failures.push(failure),
            }
        }
        if failures.is_empty() {
            Ok(meshes)
        } else {
            Err(failures)
        }
    }

    /// Materialize every unique geometry/placement used by this generation before it
    /// becomes visible, so that the per-root path never reads a `.mesh` it has not seen.
    ///
    /// **面板级失败不阻代**（ADR-073 D9，2026-09-16）：一块面板的 `.mesh` 读不出 / 三角化失败，
    /// 这块面板从有几何那一侧搬进 `missing_panels`（[`Self::demote_panel`]）、记一条缺口——
    /// 它此后是逐根写边的保护集成员，存量边不删不写；同一 `.mesh` 被别的面板共用时它们一并
    /// 搬走。有几何行却世界包围盒不可用的面板（`unusable_panels`）在 `assemble` 就已留痕，
    /// 这里不再把它们当阻断。此前这两类都整份 `Err` → resident `Blocked` → 之后每个任务的
    /// 全部根「room calculator unavailable」判死，与「一处输入缺失」的分量不成比例。
    /// 只剩一种 `Err`：预热 worker 本身崩了（`JoinError`）——那是进程级故障，受影响的面板集
    /// 不可知，按「房间体制没起来」处置。
    ///
    /// 并发走几何闸（S3.2）：[`resident_workers`] 个常驻 worker 从共享游标动态领取，
    /// `.mesh` 读取与 `TriMesh` 构建各在一张 [`run_gated_cpu`] 许可之内——预热与生成
    /// 路径共用同一份额度，`geometry_workers = 1` 即退化为旧实现那条串行预热。
    /// 任务按缓存键排序后派发，失败清单的顺序与重跑一致。
    ///
    /// [`resident_workers`]: crate::fast_model::concurrency::resident_workers
    /// [`run_gated_cpu`]: crate::fast_model::concurrency::run_gated_cpu
    pub(crate) async fn warm_meshes(&mut self, mesh_dir: &Path) -> Result<(), ResidentBuildError> {
        let mut work: HashMap<MeshKey, (RefnoEnum, String, Mat4)> = HashMap::new();
        let mut panels_of_key: HashMap<MeshKey, Vec<RefnoEnum>> = HashMap::new();
        for (panel, entry) in &self.panels {
            for inst in &entry.insts {
                let key = MeshKey::new(&inst.geo_hash, inst.matrix);
                work.entry(key.clone())
                    .or_insert_with(|| (*panel, inst.geo_hash.clone(), inst.matrix));
                panels_of_key.entry(key).or_default().push(*panel);
            }
        }
        self.mesh_warm.expected = work.len();
        self.mesh_warm.warmed = 0;
        self.mesh_warm.failed = 0;
        self.mesh_warm.bytes = 0;
        note_mesh_warm_total(work.len());

        let mut failures = Vec::<String>::new();

        let mut jobs: Vec<(MeshKey, RefnoEnum, String, Mat4)> = work
            .into_iter()
            .map(|(key, (panel, geo_hash, matrix))| (key, panel, geo_hash, matrix))
            .collect();
        jobs.sort_by(|a, b| a.0.cmp(&b.0));
        let worker_count = crate::fast_model::concurrency::resident_workers(jobs.len());
        let jobs = Arc::new(jobs);
        let cursor = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut workers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let jobs = jobs.clone();
            let cursor = cursor.clone();
            let meshes = self.meshes.clone();
            let mesh_dir = mesh_dir.to_path_buf();
            workers.push(tokio::spawn(async move {
                let mut warmed = 0usize;
                let mut bytes = 0usize;
                let mut failed: Vec<(usize, RefnoEnum, String, String)> = Vec::new();
                loop {
                    let index = cursor.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((key, panel, geo_hash, matrix)) = jobs.get(index).cloned() else {
                        break;
                    };
                    match meshes
                        .get_or_build_gated(key, &mesh_dir, geo_hash.clone(), matrix)
                        .await
                    {
                        Ok(mesh) => {
                            warmed += 1;
                            bytes = bytes.saturating_add(tri_mesh_bytes(&mesh));
                        }
                        Err(reason) => failed.push((index, panel, geo_hash, reason)),
                    }
                    note_mesh_warm_done();
                }
                (warmed, bytes, failed)
            }));
        }
        let mut failed: Vec<(usize, RefnoEnum, String, String)> = Vec::new();
        for worker in workers {
            match worker.await {
                Ok((warmed, bytes, worker_failed)) => {
                    self.mesh_warm.warmed += warmed;
                    self.mesh_warm.bytes = self.mesh_warm.bytes.saturating_add(bytes);
                    failed.extend(worker_failed);
                }
                Err(join_error) => {
                    self.mesh_warm.failed += 1;
                    failures.push(format!(
                        "stage=mesh-warm reason=预热 worker 崩了: {join_error}"
                    ));
                }
            }
        }
        failed.sort_by_key(|(index, ..)| *index);
        self.mesh_warm.failed += failed.len();
        note_mesh_warm_failed(self.mesh_warm.failed);
        // 面板级失败：搬进保护集、留痕，不阻代（D9）。共用同一份 `.mesh` 的面板一并搬走——
        // 它们的三角网同样取不到。
        let mut demoted = BTreeSet::new();
        for (index, _, geo_hash, reason) in failed {
            let key = &jobs[index].0;
            let mut affected = panels_of_key.remove(key).unwrap_or_default();
            affected.sort_by_key(RefnoEnum::to_string);
            affected.dedup();
            for panel in affected {
                if demoted.insert(panel) {
                    self.problems.push(format!(
                        "dbnum={} panel={panel} stage=mesh-warm geo_hash={geo_hash} reason={reason}",
                        self.file_of_panel(panel)
                    ));
                }
            }
        }
        for panel in demoted {
            self.demote_panel(panel);
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(ResidentBuildError {
                form: self.manifest.form,
                key: Some(self.manifest.key.clone()),
                reasons: failures,
            })
        }
    }

    pub(crate) fn stats(&self) -> ResidentStats {
        let source_sessions = self
            .source_tokens
            .iter()
            .filter_map(|token| {
                crate::data_interface::frozen_source::FrozenSource::from_commit_token_json(token)
                    .ok()
                    .map(|source| (source.dbnum() as u32, source.target_sesno()))
            })
            .collect();
        ResidentStats {
            form: self.manifest.form.as_str(),
            key: self.manifest.key.clone(),
            digest: self.digest.clone(),
            rooms: self.map.rooms.len(),
            registered_panels: registered_panels(&self.map).len(),
            panels_with_geometry: self.panels.len(),
            missing_panels: self.missing_panels.len(),
            missing_panels_by_dbnum: self.missing_panels.iter().fold(
                BTreeMap::new(),
                |mut by_dbnum, panel| {
                    *by_dbnum.entry(self.file_of_panel(*panel)).or_insert(0) += 1;
                    by_dbnum
                },
            ),
            unusable_panels: self.unusable_panels.len(),
            missing_dbnums: self
                .missing_dbnums
                .iter()
                .map(|(dbnum, _)| *dbnum)
                .collect(),
            problems: self.problems.len(),
            meshes_cached: self.meshes.len(),
            mesh_keys_expected: self.mesh_warm.expected,
            mesh_keys_warmed: self.mesh_warm.warmed,
            mesh_warm_failed: self.mesh_warm.failed,
            mesh_bytes: self.mesh_warm.bytes,
            source_sessions,
            expected_dbnums: self.expected_dbnums.clone(),
            geometry_digest: self.geometry_digest.clone(),
        }
    }
}

/// 一间房只改了房间号、面板集合没动：`room_relate` / `room_panel_relate` 改列，不重算。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoomRenumber {
    pub room: RefnoEnum,
    pub old_num: String,
    pub new_num: String,
    /// 两边都在这间房名下的面板；只有它们的边需要改列。
    pub panels: Vec<RefnoEnum>,
}

/// 两份在册视图之间的拓扑差（Q6，双向）。只看在册面板——只有它们有边。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TopologyDiff {
    /// 旧 \ 新：面板挪出在册房间、房间改出关键字 / 命名不再合规、房间没了。
    /// 处置 = `recalc_panel_membership_inner` 的「面板已不在册」分支（清它全部出边与
    /// `room_panel_relate`）。必须从**旧**那份枚举——新那份里根本没有它们。
    pub removed_panels: BTreeSet<RefnoEnum>,
    /// 新 \ 旧，以及两边都在但所属房间变了的：整间重算。
    pub recalc_panels: BTreeSet<RefnoEnum>,
    /// 同一间房（refno 相同）房间号变了：交集里的面板改列。
    pub renumbered_rooms: Vec<RoomRenumber>,
}

fn panel_owner_index(map: &RoomPanelMap) -> BTreeMap<RefnoEnum, RefnoEnum> {
    let mut index = BTreeMap::new();
    for room in &map.rooms {
        for panel in &room.panels {
            index.entry(*panel).or_insert(room.room);
        }
    }
    index
}

impl TopologyDiff {
    pub(crate) fn between(old: &RoomPanelMap, new: &RoomPanelMap) -> Self {
        let old_owner = panel_owner_index(old);
        let new_owner = panel_owner_index(new);
        let mut diff = Self::default();
        for panel in old_owner.keys() {
            if !new_owner.contains_key(panel) {
                diff.removed_panels.insert(*panel);
            }
        }
        for (panel, room) in &new_owner {
            match old_owner.get(panel) {
                Some(old_room) if old_room == room => {}
                _ => {
                    diff.recalc_panels.insert(*panel);
                }
            }
        }
        let old_rooms: BTreeMap<RefnoEnum, &RoomPanels> =
            old.rooms.iter().map(|room| (room.room, room)).collect();
        for room in &new.rooms {
            let Some(before) = old_rooms.get(&room.room) else {
                continue;
            };
            if before.room_num == room.room_num {
                continue;
            }
            let common: Vec<RefnoEnum> = room
                .panels
                .iter()
                .copied()
                .filter(|panel| before.panels.contains(panel))
                .filter(|panel| !diff.recalc_panels.contains(panel))
                .collect();
            if !common.is_empty() {
                diff.renumbered_rooms.push(RoomRenumber {
                    room: room.room,
                    old_num: before.room_num.clone(),
                    new_num: room.room_num.clone(),
                    panels: common,
                });
            }
        }
        diff
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.removed_panels.is_empty()
            && self.recalc_panels.is_empty()
            && self.renumbered_rooms.is_empty()
    }

    /// diff 碰到的全部面板——护栏拿它对本窗 / 本轮的面板目标。
    pub(crate) fn touched_panels(&self) -> BTreeSet<RefnoEnum> {
        let mut touched = self.removed_panels.clone();
        touched.extend(self.recalc_panels.iter().copied());
        for room in &self.renumbered_rooms {
            touched.extend(room.panels.iter().copied());
        }
        touched
    }

    pub(crate) fn summary(&self) -> String {
        format!(
            "removed={} recalc={} renumbered_rooms={} (panels {})",
            self.removed_panels.len(),
            self.recalc_panels.len(),
            self.renumbered_rooms.len(),
            self.renumbered_rooms
                .iter()
                .map(|room| room.panels.len())
                .sum::<usize>()
        )
    }
}

/// 一块面板的世界盒（`[mins, maxs]`，f32），**按位**比较——它要随 [`RoomReferenceRefresh`] 一起 `Eq`，
/// 而 f32 本身不是。盒来自 [`ResidentPanel::world_aabb`]（装模型时已按可用性筛过，没有 NaN）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct PanelBounds(pub [[f32; 3]; 2]);

impl PanelBounds {
    pub(crate) fn from_aabb(aabb: &Aabb) -> Self {
        Self([
            [aabb.mins.x, aabb.mins.y, aabb.mins.z],
            [aabb.maxs.x, aabb.maxs.y, aabb.maxs.z],
        ])
    }

    pub(crate) fn aabb(&self) -> Aabb {
        Aabb::new(self.0[0].into(), self.0[1].into())
    }

    fn bits(&self) -> [u32; 6] {
        let [mins, maxs] = self.0;
        [
            mins[0].to_bits(),
            mins[1].to_bits(),
            mins[2].to_bits(),
            maxs[0].to_bits(),
            maxs[1].to_bits(),
            maxs[2].to_bits(),
        ]
    }
}

impl PartialEq for PanelBounds {
    fn eq(&self, other: &Self) -> bool {
        self.bits() == other.bits()
    }
}

impl Eq for PanelBounds {}

/// 一块要反查的面板：`new` 管「进来的」成员（新盒里现在有谁，[`PanelDelta::query_boxes`] 只问它）；「离开的」成员
/// 不问空间——库上此刻算在它名下的成员边就是精确答案（`room_reverse::durable_panel_members`，L1-P 2026-09-19）。
/// `old` 是旧代里它此刻的盒（[`ResidentRoomModel::current_bounds`]，旧代在保护集 / 不在册 = `None`），**只给日志 /
/// 用例看「从哪挪到哪」，反查不用它**——此前它是旧盒查询的输入（含 L1 带过来的上一次可用盒），随 L1-P 退役。
/// 新那一边没几何（那一代里它在 `missing_panels` / 不在册）就是 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PanelMove {
    pub panel: RefnoEnum,
    pub old: Option<PanelBounds>,
    pub new: Option<PanelBounds>,
}

/// 反向传播的输入（ADR-073 D13 反查，2026-09-17）：这一次换代面板那一侧**到底动了哪几块、盒在哪**。
///
/// 只在 [`ResidentRooms::install`] 里对着被换下的那一代算——两代同时在手的唯一时刻；随
/// [`RoomReferenceRefresh::Rebuilt::panels`] 交给任务执行体。与 [`TopologyDiff`] 的分工：拓扑差只看
/// 「房间 → 面板」的归属，这里在它之上**补几何**——同一块在册面板 `world_aabb` 或实例集变了（PANE 只动几何、
/// 不动归属时拓扑差是空的，而它名下别的根的成员边正是这时候陈旧），并给每一块带上反查要用的盒。
/// 三类各自的处置（D13 反查）：`renumbered` 改列不查空间；`removed` 清边不查空间、它名下的成员从库上取来重算归属；
/// `recalc` 拿**新盒**去问空间「谁进来了」、拿库上此刻名下的成员边答「谁离开了」（[`Self::leaving_panels`]，L1-P），
/// 命中的根逐根重算。旧盒不再是反查的输入（2026-09-19）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PanelDelta {
    /// 不在册了（`TopologyDiff::removed_panels`）：清它全部出边与 `room_panel_relate` 入边。
    pub removed: Vec<RefnoEnum>,
    /// 只改房间号（`TopologyDiff::renumbered_rooms`）：交集里的面板改列。
    pub renumbered: Vec<RoomRenumber>,
    /// 新在册 / 换了房（`TopologyDiff::recalc_panels`）以及两边都在册但几何变了的，按面板 refno 序。
    pub recalc: Vec<PanelMove>,
    /// `recalc` 里有几个是**只**因几何变了进来的（拓扑差没点到）；给日志 / 回执看。
    pub geometry_changed: usize,
}

/// 同一块面板两代的几何是否相同：世界盒按位相同、实例集（`geo_hash` + 世界矩阵按位）作为多重集相同。
fn same_panel_geometry(before: &ResidentPanel, after: &ResidentPanel) -> bool {
    if PanelBounds::from_aabb(&before.world_aabb) != PanelBounds::from_aabb(&after.world_aabb)
        || before.insts.len() != after.insts.len()
    {
        return false;
    }
    let key = |inst: &ResidentInst| {
        (
            inst.geo_hash.clone(),
            inst.matrix.to_cols_array().map(f32::to_bits),
        )
    };
    let mut a: Vec<_> = before.insts.iter().map(key).collect();
    let mut b: Vec<_> = after.insts.iter().map(key).collect();
    a.sort();
    b.sort();
    a == b
}

impl PanelDelta {
    /// 对着被换下的那一代算。`diff` 是同两代的 [`TopologyDiff`]（调用方已算好，不再算第二遍）。两边的盒都只认
    /// 那一代此刻有几何的（[`ResidentRoomModel::current_bounds`]）；旧盒只给日志看，反查只用新盒 + 库上的成员边。
    pub(crate) fn between(
        old: &ResidentRoomModel,
        new: &ResidentRoomModel,
        diff: &TopologyDiff,
    ) -> Self {
        let new_bounds = |panel: RefnoEnum| {
            new.panels
                .get(&panel)
                .map(|resident| PanelBounds::from_aabb(&resident.world_aabb))
        };
        let mut delta = Self {
            removed: diff.removed_panels.iter().copied().collect(),
            renumbered: diff.renumbered_rooms.clone(),
            recalc: Vec::new(),
            geometry_changed: 0,
        };
        for panel in &diff.recalc_panels {
            delta.recalc.push(PanelMove {
                panel: *panel,
                old: old.current_bounds(*panel),
                new: new_bounds(*panel),
            });
        }
        // 几何变了的在册面板：两边都在册（新在册的已在 `recalc_panels` 里）、拓扑差没点到，但新代里它的几何
        // 与旧代不同——包括旧代里没几何（保护集）而新代有了的：它旧位置里的成员（陈旧边）由库上此刻算在它名下的
        // 成员边答（L1-P），不问旧盒。反过来（旧代有、新代没了）不进：新代里它在保护集，边不动、也算不出。
        for (panel, after) in &new.panels {
            if diff.recalc_panels.contains(panel) || diff.removed_panels.contains(panel) {
                continue;
            }
            let before = old.panels.get(panel);
            if before.is_some_and(|before| same_panel_geometry(before, after)) {
                continue;
            }
            delta.geometry_changed += 1;
            delta.recalc.push(PanelMove {
                panel: *panel,
                old: old.current_bounds(*panel),
                new: Some(PanelBounds::from_aabb(&after.world_aabb)),
            });
        }
        delta.recalc.sort_by_key(|entry| entry.panel);
        delta.recalc.dedup_by_key(|entry| entry.panel);
        delta
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.removed.is_empty() && self.renumbered.is_empty() && self.recalc.is_empty()
    }

    /// 反查要拿去查空间的盒：`recalc` 的**新盒**——空间这一路只答「谁进来了」；「谁离开了」由库上此刻算在
    /// [`Self::leaving_panels`] 名下的成员边答（`room_reverse::durable_panel_members`，L1-P 2026-09-19），旧盒不再问
    /// （此前是旧盒 ∪ 新盒，旧盒还要靠 L1 的 `protected_bounds` 补保护期——两样都退役了）。`removed` 不进：它的边按面板清、
    /// 成员走 `leaving_panels`，不用问谁在里面。
    pub(crate) fn query_boxes(&self) -> Vec<Aabb> {
        self.recalc
            .iter()
            .filter_map(|entry| entry.new)
            .map(|bounds| bounds.aabb())
            .collect()
    }

    /// 「离开的成员」要到库上按哪几块面板取（L1-P，2026-09-19）：`recalc` 里的每一块（动了 / 恢复了 / 换了房——此前算在它
    /// 名下的成员都要重算归属）与 `removed` 不在册了的每一块（它的边按面板清掉之后，成员该落到别的房间里去——只清边不重算
    /// 是漏算）。`renumbered` 不进：只改号，成员不动。按面板 refno 序、去重。
    pub(crate) fn leaving_panels(&self) -> Vec<RefnoEnum> {
        let mut panels: Vec<RefnoEnum> = self
            .recalc
            .iter()
            .map(|entry| entry.panel)
            .chain(self.removed.iter().copied())
            .collect();
        panels.sort();
        panels.dedup();
        panels
    }

    pub(crate) fn summary(&self) -> String {
        format!(
            "removed={} renumbered_rooms={} recalc={} (geometry_only {})",
            self.removed.len(),
            self.renumbered.len(),
            self.recalc.len(),
            self.geometry_changed
        )
    }
}

/// 一段换代：常驻从 `from_generation` 换到 `to_generation`，面板动了 `panels`（非空）。反查按 `panels` 的新盒问谁进来、
/// 按库上此刻算在这些面板名下的成员边问谁离开（L1-P）；别的库的命中停放出去时这一段就是它们的 `from → to`。定向准入（`room_recompute::scope_for_task`）沿这些段
/// 从库上那一代接到本任务冻的计算器代号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PanelSwap {
    pub from_generation: String,
    pub to_generation: String,
    pub panels: PanelDelta,
}

impl PanelSwap {
    pub(crate) fn summary(&self) -> String {
        format!(
            "{} → {}（{}）",
            short_generation(&self.from_generation),
            short_generation(&self.to_generation),
            self.panels.summary()
        )
    }
}

fn short_generation(generation: &str) -> String {
    generation.chars().take(12).collect()
}

/// 换代段账本（审核 M1，2026-09-19）：**谁重建谁记**——每一次 [`ResidentRooms::install`] 对着被换下的那一代算出非空
/// [`PanelDelta`] 就记一段 `from → to → panels`，任何任务的定向准入都能沿它接段、反查，不再只认自己那一次 `Rebuilt`
/// 带回来的那一段。
///
/// 此前 `PanelDelta` 只活在做了重建的那一次 `refresh_before_task` 调用里：`/model/ensure`（UI「显示模型」）先探到
/// composite 变了、做了重建，随后每个库的任务都是 `Unchanged` + 库上欠着 + 槽空 → 链断 → 全 MDB 每个库各整库一次；
/// 截断窗口（大窗口的常态）跑不到收尾，自己那一段随任务丢掉，下一窗又是 `Unchanged` → 整库；没被命中的库看不到
/// 「这一段与你无关」→ 整库。账本把这三种丢法都收了：段在账本里，谁来接都接得上。
///
/// 进程内、重启即丢——丢了是多算不漏算（③ 电平型触发兜底整库）；同 `from → to` 的再记一次替换旧的（同两代 = 同输入
/// = 同一段，新的那份是同一次算法的重算）；空段不记（面板变化为空却换了代 = 换代另有原因，这一段说不了成员边，
/// 准入照旧整库）；容量封顶，满了丢最早的。锁在 [`ResidentRooms`] 上，与两代模型同一把。
#[derive(Debug, Clone)]
pub(crate) struct SwapLedger {
    entries: std::collections::VecDeque<(Instant, PanelSwap)>,
    capacity: usize,
}

impl Default for SwapLedger {
    fn default() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }
}

impl SwapLedger {
    /// 留多少段：一段 = 几块面板的盒，几十段远超一次重启之内可能攒下的换代数；再多是别的地方出了问题。
    pub(crate) const DEFAULT_CAPACITY: usize = 64;

    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: std::collections::VecDeque::with_capacity(capacity.max(1)),
            capacity: capacity.max(1),
        }
    }

    /// 记一段。空段不记（回 `false`）；同 `from → to` 替换旧的（位置不变、时刻刷新）；满了丢最早的。
    pub(crate) fn record(&mut self, swap: PanelSwap, now: Instant) -> bool {
        if swap.panels.is_empty() || swap.from_generation == swap.to_generation {
            return false;
        }
        if let Some(slot) = self.entries.iter_mut().find(|(_, entry)| {
            entry.from_generation == swap.from_generation
                && entry.to_generation == swap.to_generation
        }) {
            *slot = (now, swap);
            return true;
        }
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back((now, swap));
        true
    }

    /// 全部段（按记入先后）。
    pub(crate) fn segments(&self) -> Vec<PanelSwap> {
        self.entries.iter().map(|(_, swap)| swap.clone()).collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// `/health.room_build.resident.swap_ledger`：`{ entries, capacity, oldest_age_ms, segments: ["g1→g2 (removed=… recalc=…)"] }`。
    pub(crate) fn health(&self, now: Instant) -> serde_json::Value {
        serde_json::json!({
            "entries": self.entries.len(),
            "capacity": self.capacity,
            "oldest_age_ms": self
                .entries
                .iter()
                .map(|(at, _)| u64::try_from(now.saturating_duration_since(*at).as_millis()).unwrap_or(u64::MAX))
                .max(),
            "segments": self
                .entries
                .iter()
                .map(|(_, swap)| swap.summary())
                .collect::<Vec<_>>(),
        })
    }
}

/// 建不起来：整份失败，不产半份模型（原则 2）。`/health` 与启动日志按它点名。
#[derive(Debug)]
pub(crate) struct ResidentBuildError {
    pub form: ResidentForm,
    pub key: Option<String>,
    pub reasons: Vec<String>,
}

impl ResidentBuildError {
    fn new(form: ResidentForm, key: Option<String>, reason: impl Into<String>) -> Self {
        Self {
            form,
            key,
            reasons: vec![reason.into()],
        }
    }
}

impl fmt::Display for ResidentBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "常驻房间模型（{}{}）建不起来，本轮止步、存量边不动: {}",
            self.form.as_str(),
            self.key
                .as_deref()
                .map(|key| format!(" {key}"))
                .unwrap_or_default(),
            self.reasons.join("; ")
        )
    }
}

impl std::error::Error for ResidentBuildError {}

/// 实时行那一份的身份键：按文件 dbnum 序的 `(dbnum, 分组摘要)`。没有令牌可摘时用它——
/// 只用来判「同一份输入」，不参与任何跨进程比对。
fn live_generation_key(by_file: &[(u32, Vec<RoomGroup>)]) -> String {
    let mut ordered: Vec<&(u32, Vec<RoomGroup>)> = by_file.iter().collect();
    ordered.sort_by_key(|(dbnum, _)| *dbnum);
    let mut digest = Sha256::new();
    digest.update(b"resident-live-generation-v1");
    for (dbnum, groups) in ordered {
        digest.update(dbnum.to_le_bytes());
        digest.update(topology_digest(groups).as_bytes());
    }
    hex::encode(digest.finalize())
}

/// 按文件分好的分组 → 房间 → 文件 dbnum。同一个房间在两个文件里都有根是不合法的
/// （`compose` 的 `duplicate physical RefNo` 已经拦住），这里取先出现的那个。
fn room_files_of(by_file: &[(u32, Vec<RoomGroup>)]) -> BTreeMap<RefnoEnum, u32> {
    let mut room_files = BTreeMap::new();
    for (dbnum, groups) in by_file {
        for group in groups {
            room_files.entry(group.room).or_insert(*dbnum);
        }
    }
    room_files
}

/// 摄入侧生产入口。`None` = 还没有发布清单（升级基线未建），调用方保留今天的路。
pub(crate) async fn load_published(
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    meshes: Arc<MeshCache>,
) -> anyhow::Result<Option<ResidentRoomModel>> {
    load_file_backed(
        ResidentForm::Published,
        hierarchy,
        room_key_words,
        match_room_fn,
        meshes,
        RoomLoadPolicy::Reuse,
    )
    .await
    .map(Some)
}

/// Current MDB room inputs come exclusively from frozen E3D sources and local
/// generation artifacts. A missing artifact regenerates only that panel root.
pub(crate) async fn load_latest(
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    meshes: Arc<MeshCache>,
) -> anyhow::Result<ResidentRoomModel> {
    load_file_backed(
        ResidentForm::Latest,
        hierarchy,
        room_key_words,
        match_room_fn,
        meshes,
        RoomLoadPolicy::Reuse,
    )
    .await
}

/// Build the calculation view from frozen MDB files and e3d-model output for
/// either serving face. `form` is only the resident slot selected by callers;
/// topology and panel geometry never come from the database.
///
/// `policy`（Spec 036）：读缓存，还是分组与面板几何全部从设计文件重新生成（写回照旧）。装载顺手记的账
/// （各读了多少缓存 / 重做了多少、认定漏斗、现行规则）挂在模型上，哪条路装的都是同一套数。
async fn load_file_backed(
    form: ResidentForm,
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    meshes: Arc<MeshCache>,
    policy: RoomLoadPolicy,
) -> anyhow::Result<ResidentRoomModel> {
    let load_started = Instant::now();
    let crate::fast_model::room_topology::RoomGroupsFromFiles {
        composite,
        tokens,
        by_file,
        missing_design,
        counts: group_counts,
    } = crate::fast_model::room_topology::load_room_groups_from_files(hierarchy.clone(), policy)
        .await
        .map_err(|error| {
            ResidentBuildError::new(form, None, format!("读文件侧房间分组失败: {error:#}"))
        })?;
    println!(
        "[ams-phase] phase=room_resident_groups elapsed_ms={}",
        load_started.elapsed().as_millis()
    );
    let room_files = room_files_of(&by_file);
    let groups = crate::fast_model::room_topology::flatten_groups_by_file(by_file);
    let (map, funnel) = registered_map_with_funnel(&groups, room_key_words, match_room_fn);
    let preload = preload_panel_projection(&tokens, &map, &room_files, policy).await?;
    let assemble_started = Instant::now();
    let expected_dbnums = tokens
        .iter()
        .filter_map(|token| {
            crate::data_interface::frozen_source::FrozenSource::from_commit_token_json(token)
                .ok()
                .map(|source| source.dbnum() as u32)
        })
        .collect();
    let model = ResidentRoomModel::from_projection(
        ResidentManifest {
            form,
            key: composite,
        },
        groups,
        map,
        &preload.records,
        meshes,
    )
    .with_source_tokens(tokens)
    .with_load_report(RoomLoadReport {
        policy,
        groups: group_counts,
        funnel,
        rule: crate::fast_model::room_model::room_rule_with_matcher(
            &hierarchy,
            room_key_words,
            &crate::fast_model::room_model::RoomNameMatcher::configured(),
        ),
        panels: preload.provenance,
    })
    .with_expected_dbnums(expected_dbnums)
    .with_room_files(room_files)
    .with_missing_dbnums(missing_design)
    .with_problems(preload.problems);
    println!(
        "[ams-phase] phase=room_resident_assemble elapsed_ms={}",
        assemble_started.elapsed().as_millis()
    );
    Ok(model)
}

/// [`preload_panel_projection`] 的回执：拿到几何的面板投影行，以及没拿到的那些的缺口记录。
struct PanelPreload {
    records: Vec<crate::fast_model::model_memory_store::ProjectedGeometry>,
    /// 一块面板一条（或一个文件一条，当整个文件的 E3D 服务都起不来时）：
    /// `dbnum=… panel=… stage=panel-preload reason=…`。没拿到几何的面板在 `assemble` 里
    /// 自然落进 `missing_panels`（一条几何行都没有），这里只补原因。
    problems: Vec<String>,
    /// 每块在册面板的几何是怎么来的：读缓存 / 重新生成 / 失败（Spec 036）。
    provenance: PanelProvenance,
}

struct PanelPreloadPlanEntry {
    dbnum: u32,
    source: crate::data_interface::frozen_source::FrozenSource,
    panels: BTreeSet<RefnoEnum>,
    target_hash: String,
    deps_digest: String,
    cached_records: Vec<crate::fast_model::model_memory_store::ProjectedGeometry>,
    missing_roots: Vec<String>,
    cached_count: usize,
}

fn plan_panel_preload_entries<FHash>(
    tokens: &[String],
    dep_tokens: &[String],
    dict_identities: &HashMap<u32, String>,
    by_file: &mut BTreeMap<u32, BTreeSet<RefnoEnum>>,
    cache_dir: &Path,
    mesh_dir: &Path,
    policy: RoomLoadPolicy,
    mut target_hash_of: FHash,
) -> anyhow::Result<Vec<PanelPreloadPlanEntry>>
where
    FHash:
        FnMut(&crate::data_interface::frozen_source::FrozenSource, &str) -> anyhow::Result<String>,
{
    use crate::data_interface::frozen_source::FrozenSource;
    use crate::fast_model::model_artifact;

    let mut entries = Vec::new();
    for token in tokens {
        let source = FrozenSource::from_commit_token_json(token)?;
        let dbnum = source.dbnum() as u32;
        let Some(panels) = by_file.remove(&dbnum) else {
            continue;
        };
        let target_hash = target_hash_of(&source, token)?;
        let deps_digest = crate::fast_model::e3d_model_service::panel_deps_digest(
            dep_tokens,
            dict_identities,
            dbnum,
        );
        let mut cached_records = Vec::new();
        let mut missing_roots = Vec::new();
        let mut missing_parsed = Vec::new();
        let mut cached_count = 0usize;
        // 工件查找是纯 IO（读 JSON + 逐记录网格在盘校验），逐面板互不依赖：两轮查找都按
        // par_iter 收集、按面板序折回，append 序与串行版逐字一致。
        use rayon::prelude::*;
        let panels_parsed: Vec<_> = panels
            .iter()
            .map(|panel| crate::fast_model::e3d_model_service::parse_refno(&panel.to_string()))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let version_pass_started = Instant::now();
        // 全部重新生成（Spec 036）：版本键与内容签名键两次查找都不做，在册面板全部待生成；生成之后
        // 两种键照旧写回（`preload_panel_projection`）。
        let reads_cache = policy.reads_cache();
        let first_pass: Vec<_> = panels_parsed
            .par_iter()
            .map(|root| {
                reads_cache
                    .then(|| model_artifact::load(cache_dir, mesh_dir, &target_hash, *root))
                    .flatten()
            })
            .collect();
        println!(
            "[ams-phase] phase=room_preload_version_pass dbnum={dbnum} panels={} elapsed_ms={}",
            panels_parsed.len(),
            version_pass_started.elapsed().as_millis()
        );
        for (root, hit) in panels_parsed.into_iter().zip(first_pass) {
            match hit {
                Some(commit) => {
                    cached_records.extend(commit.upserts);
                    cached_count += 1;
                }
                None => {
                    missing_roots.push(root.to_string());
                    missing_parsed.push(root);
                }
            }
        }
        // 内容签名二查：版本键全失效时（文件代数变了但面板子树可能一个位置没动）再按
        // 「子树元素位置」找——扫一次冻结会话的索引头部，比 229 块全量重生成便宜得多。
        // 签名由生成侧在「读面 ⊆ 子树」时写进工件；读面越界的根永远没有签名键，照旧 miss。
        if reads_cache && !missing_parsed.is_empty() {
            let sig_started = Instant::now();
            if let Ok(index) = crate::fast_model::e3d_model_service::scan_index_cached(
                source.path(),
                Some(source.target_sesno()),
            ) {
                let signature_index =
                    crate::fast_model::e3d_model_service::PanelSignatureIndex::from_index(&index);
                println!(
                    "[ams-phase] phase=room_preload_sig_index dbnum={dbnum} elapsed_ms={}",
                    sig_started.elapsed().as_millis()
                );
                let sig_pass_started = Instant::now();
                let second_pass: Vec<_> = missing_parsed
                    .par_iter()
                    .map(|&root| {
                        let hit = signature_index
                            .subtree_with_signature(root)
                            .map(|(_subtree, sig)| {
                                crate::fast_model::e3d_model_service::panel_signature_input(
                                    &deps_digest,
                                    &sig,
                                )
                            })
                            .and_then(|input| {
                                model_artifact::load(cache_dir, mesh_dir, &input, root)
                                    .map(|commit| (input, commit))
                            });
                        (root, hit)
                    })
                    .collect();
                println!(
                    "[ams-phase] phase=room_preload_sig_pass dbnum={dbnum} missing={} elapsed_ms={}",
                    missing_parsed.len(),
                    sig_pass_started.elapsed().as_millis()
                );
                missing_parsed.clear();
                let mut healed = Vec::new();
                for (root, hit) in second_pass {
                    match hit {
                        Some((_input, commit)) => healed.push((root, commit)),
                        None => missing_parsed.push(root),
                    }
                }
                // 同代内再查直接走版本键，自愈成一次签名 miss 的代价；写盘互不依赖，
                // 229 块串行 fsync 太亏，并行写、顺序无关。
                healed.par_iter().for_each(|(root, commit)| {
                    let _ = model_artifact::store(cache_dir, &target_hash, *root, commit);
                });
                for (_root, commit) in healed {
                    cached_records.extend(commit.upserts);
                    cached_count += 1;
                }
                missing_roots = missing_parsed.iter().map(|root| root.to_string()).collect();
            }
        }
        entries.push(PanelPreloadPlanEntry {
            dbnum,
            source,
            panels,
            target_hash,
            deps_digest,
            cached_records,
            missing_roots,
            cached_count,
        });
    }
    Ok(entries)
}

/// 在册面板的几何：磁盘工件命中就用，没命中的按文件调 e3d-model 现生成。
///
/// **一块面板生成失败不再整份 Err**（ADR-073 D9，2026-09-16）：记一条缺口、这块面板没有几何行
/// → `missing_panels` → 保护集；一个文件的 E3D 服务起不来（缺 CATA 依赖等）也只让这个文件的
/// 全部在册面板缺几何、记一条缺口。此前任一失败都让 `try_join` 整份 Err → resident `Blocked`
/// → 之后每个任务的全部根判死。仍是 Err 的：MDB 来源枚举不出、令牌重开校验失败、生产者本身
/// 崩掉（不是逐根的失败回执而是 `generate_frozen_roots` 自己 Err）——房间体制没起来。
async fn preload_panel_projection(
    tokens: &[String],
    map: &RoomPanelMap,
    room_files: &BTreeMap<RefnoEnum, u32>,
    policy: RoomLoadPolicy,
) -> anyhow::Result<PanelPreload> {
    use crate::data_interface::frozen_source::{FrozenSource, remember_model_file_identity};
    use crate::fast_model::{
        e3d_model_service::{InitializationTargetPlanner, VerifiedInitializationInventory},
        model_artifact,
    };
    let mesh_dir = crate::options::meshes_dir();
    let cache_dir = mesh_dir.join("room-input-cache");

    // 1. 先在内存中按 `by_file` 找出有在册面板的设计库，若没有任何在册面板直接短路返回。
    let mut by_file = BTreeMap::<u32, BTreeSet<RefnoEnum>>::new();
    for room in &map.rooms {
        let dbnum = room_files
            .get(&room.room)
            .context("room definition has no source file")?;
        by_file
            .entry(*dbnum)
            .or_default()
            .extend(room.panels.iter().copied());
    }
    if by_file.is_empty() {
        return Ok(PanelPreload {
            records: Vec::new(),
            problems: Vec::new(),
            provenance: PanelProvenance::default(),
        });
    }

    // 2. 识别依赖集合：非 DESI 的 MDB 成员（CATA/DICT/...）只需要各捕获一次，并发受控进行；
    // 只有包含在册面板的文件和共享依赖才需要校验，且同一启动轮次内只校验一次，避免 29 次重复 SMB 打开。
    let non_desi_pins: Vec<_> = crate::fast_model::e3d_model_service::current_mdb_sources()?
        .0
        .into_iter()
        .filter(|pin| !pin.db_type.eq_ignore_ascii_case("DESI"))
        .collect();
    let capture_non_desi = non_desi_pins.into_iter().map(|pin| {
        crate::data_interface::increment_manager::remote_io(move || {
            let dbnum = pin.dbnum as u32;
            let is_dict = pin.db_type.eq_ignore_ascii_case("DICT");
            let frozen = FrozenSource::capture_cached(pin.file)?;
            let dict_identity = is_dict.then(|| remember_model_file_identity(&frozen));
            let token = frozen.commit_token_json()?;
            Ok::<_, anyhow::Error>((dbnum, token, dict_identity))
        })
    });
    let deps_started = Instant::now();
    let captured_non_desi = futures::future::try_join_all(capture_non_desi).await?;
    let mut dict_identities = HashMap::new();
    let mut dependencies = tokens.to_vec();
    for (dbnum, token, dict_identity) in captured_non_desi {
        if let Some(identity) = dict_identity {
            dict_identities.insert(dbnum, identity);
        }
        dependencies.push(token);
    }
    dependencies.sort();
    dependencies.dedup();
    println!(
        "[ams-phase] phase=room_preload_deps files={} elapsed_ms={}",
        dependencies.len(),
        deps_started.elapsed().as_millis()
    );

    // 3. 轻量计算与 `E3dModelService::initialization_target_hash` 逐位一致的哈希，先行检查磁盘缓存。
    let plan_started = Instant::now();
    let dependencies_for_planner = dependencies.clone();
    let dict_for_planner = dict_identities.clone();
    let planner = tokio::task::spawn_blocking(move || {
        let planner =
            InitializationTargetPlanner::prepare(&dependencies_for_planner, &dict_for_planner)?;
        Ok::<_, anyhow::Error>((planner, dependencies_for_planner))
    })
    .await
    .map_err(|error| anyhow::anyhow!("prepare initialization target planner failed: {error}"))??;
    let (planner, dependencies) = planner;

    let plan_entries = plan_panel_preload_entries(
        tokens,
        &dependencies,
        &dict_identities,
        &mut by_file,
        &cache_dir,
        &mesh_dir,
        policy,
        |source, token| planner.target_hash(source, token),
    )?;
    println!(
        "[ams-phase] phase=room_preload_plan elapsed_ms={}",
        plan_started.elapsed().as_millis()
    );
    anyhow::ensure!(
        by_file.is_empty(),
        "room definitions reference an unselected source file"
    );

    let mut records = Vec::new();
    let mut problems = Vec::new();
    let mut provenance = PanelProvenance::default();
    // 这一轮要从设计文件生成多少块：确有待生成的才开「面板生成」这一段进度，全部命中缓存时没有这一段。
    note_panel_generate_total(
        plan_entries
            .iter()
            .map(|entry| entry.missing_roots.len())
            .sum(),
    );
    let any_missing = plan_entries
        .iter()
        .any(|entry| !entry.missing_roots.is_empty());
    let inventory = if any_missing {
        Some(VerifiedInitializationInventory::prepare(&dependencies).await?)
    } else {
        None
    };

    for entry in plan_entries {
        let PanelPreloadPlanEntry {
            dbnum,
            source,
            panels,
            target_hash: input,
            deps_digest,
            cached_records,
            missing_roots: missing,
            cached_count: cached,
        } = entry;
        let started = Instant::now();
        let before = records.len();
        records.extend(cached_records);
        let generated = missing.len();
        let mut failed = Vec::<(String, String)>::new();
        // 来源记账用：本文件每块在册面板的根键（与 `missing` / `failed` 里的写法同一个取法）。
        let panel_roots = panels
            .iter()
            .map(|panel| {
                crate::fast_model::e3d_model_service::parse_refno(&panel.to_string())
                    .map(|root| (*panel, root.to_string()))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        if !missing.is_empty() {
            let verified_inventory = inventory
                .as_ref()
                .context("verified initialization inventory missing on cache miss")?;
            let service = match verified_inventory.service_for_source(&source).await {
                Ok(service) => service,
                Err(error) => {
                    // 这个文件的 E3D 服务起不来：它的在册面板全部缺几何，一条缺口说清原因。
                    problems.push(format!(
                        "dbnum={dbnum} panels={} stage=panel-preload reason=e3d-service-unavailable: {error:#}",
                        panels.len()
                    ));
                    // 没命中缓存的那些全部算失败、同一个原因；命中缓存的照常算读缓存。
                    provenance.note_file_unavailable(
                        dbnum,
                        &panel_roots,
                        &missing,
                        &format!("e3d-service-unavailable: {error:#}"),
                    );
                    note_panel_generate_done(missing.len());
                    continue;
                }
            };
            let service_hash = service.initialization_target_hash(dbnum, source.target_sesno())?;
            anyhow::ensure!(
                service_hash == input,
                "initialization_target_hash mismatch for dbnum={dbnum}: planner={input}, service={service_hash}"
            );
            let (tx, mut rx) = tokio::sync::mpsc::channel(1);
            let produce = service.generate_frozen_roots(dbnum, &missing, tx);
            let consume = async {
                let mut received = BTreeSet::new();
                while let Some(result) = rx.recv().await {
                    anyhow::ensure!(
                        received.insert(result.root.to_string()),
                        "duplicate room panel output"
                    );
                    note_panel_generate_done(1);
                    let commit = match result.outcome {
                        Ok(commit) => commit,
                        Err(reason) => {
                            // 这一块面板算不出几何：留痕、不阻断（D9）。
                            failed.push((result.root.to_string(), reason.to_string()));
                            continue;
                        }
                    };
                    anyhow::ensure!(
                        commit
                            .upserts
                            .iter()
                            .all(|row| row.dbnum == dbnum
                                && row.source_sesno == source.target_sesno()),
                        "room panel output version mismatch"
                    );
                    model_artifact::store(&cache_dir, &input, result.root, &commit)?;
                    // 生成侧证实过读面 ⊆ 子树时，同一份工件再挂内容签名键：
                    // 下一个窗口文件代数变、子树位置没变，按签名键照样命中。
                    if let Some(subtree_sig) = &commit.panel_signature {
                        let signature_input =
                            crate::fast_model::e3d_model_service::panel_signature_input(
                                &deps_digest,
                                subtree_sig,
                            );
                        model_artifact::store(&cache_dir, &signature_input, result.root, &commit)?;
                    }
                    records.extend(commit.upserts);
                }
                // 生产者没交回执的根同样算失败：没有几何行就是缺几何，原因写「没有回执」。
                for root in &missing {
                    if !received.contains(root) {
                        failed.push((root.clone(), "no generation receipt".to_string()));
                        note_panel_generate_done(1);
                    }
                }
                anyhow::Ok(())
            };
            futures::future::try_join(produce, consume).await?;
            // Heavy source indexes belong to the producer; room inputs now own
            // lightweight projection rows and immutable mesh references.
            crate::fast_model::e3d_model_service::forget_generation_input(dbnum);
            let owned_source = source.clone();
            crate::data_interface::increment_manager::remote_io(move || {
                owned_source.reopen_verified()
            })
            .await?;
        }
        failed.sort();
        provenance.note_file(dbnum, &panel_roots, &missing, &failed);
        for (root, reason) in &failed {
            problems.push(format!(
                "dbnum={dbnum} panel={root} stage=panel-preload reason={reason}"
            ));
        }
        println!(
            "[ams-phase] phase=room_panel_preload dbnum={dbnum} sesno={} panels={} generated={generated} cached={cached} failed={} records={} elapsed_ms={}",
            source.target_sesno(),
            panels.len(),
            failed.len(),
            records.len() - before,
            started.elapsed().as_millis()
        );
    }
    // 4. 所有共享依赖本轮只需并发校验一次，避免 29 次重复 SMB 打开。
    let verify_tasks = dependencies.iter().cloned().map(|token| {
        crate::data_interface::increment_manager::remote_io(move || {
            FrozenSource::from_commit_token_json(&token)?.reopen_verified()
        })
    });
    futures::future::try_join_all(verify_tasks).await?;
    Ok(PanelPreload {
        records,
        problems,
        provenance,
    })
}

// ---------------------------------------------------------------------------
// 启动参照（Q9 (a)）与启动对比（Q3 / Q6 / Q7；臂表按共识 d-42，
// `docs/plans/2026-09-08-room-startup-compare-and-apply-plan.md` §4.1 / §4.3）。
// 应用侧（按 diff 删 / 重算 / 改列、接进 `lib.rs` 启动段）在 `room_startup.rs`（S2 / S3）。
// ---------------------------------------------------------------------------

/// 上次成功结算所依据的那组文件版本与拓扑摘要，落在 `room_build:main.resident_reference`。
///
/// **两形态同一条路**（d-42）：`tokens` 是那一份拓扑依据的每个文件版本——两形态都是各 DESI
/// 的冻结令牌；启动对比按它们从 `room_topology_source` 的磁盘分片合成「旧」那份再 diff。
/// `key` 是形态自己的身份键（两形态都是文件版本 composite），只用来判「同一组文件版本、
/// 拓扑却不同 = 库被恢复 / 手改」；`digest` 是内容摘要，先比它。
/// 三样都不是时间：`settled_at` 只给 `/health` 与日志看，不参与判定。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ResidentReference {
    pub form: String,
    pub key: String,
    pub digest: String,
    #[serde(default)]
    pub tokens: Vec<String>,
    pub rooms: usize,
    pub registered_panels: usize,
    pub settled_at: String,
}

impl ResidentReference {
    pub(crate) fn for_model(model: &ResidentRoomModel) -> Self {
        Self {
            form: model.manifest.form.as_str().to_string(),
            key: model.manifest.key.clone(),
            digest: model.digest.clone(),
            tokens: model.source_tokens.clone(),
            rooms: model.map.rooms.len(),
            registered_panels: registered_panels(&model.map).len(),
            settled_at: chrono::Local::now().to_rfc3339(),
        }
    }

    pub(crate) fn form(&self) -> Option<ResidentForm> {
        match self.form.as_str() {
            "published" => Some(ResidentForm::Published),
            "latest" => Some(ResidentForm::Latest),
            _ => None,
        }
    }
}

/// `UPSERT` 只动 `resident_reference` 一格：`room_build:main` 上的空间凭据
/// （`spatial_epoch` / `tree_entries` / `rebuild_required`）由 `room_model` 管，这里不碰。
pub(crate) fn render_resident_reference_write(reference: &ResidentReference) -> String {
    let json = serde_json::to_string(reference).expect("resident reference serializes");
    format!("UPSERT room_build:main SET resident_reference = {json};")
}

pub(crate) async fn write_resident_reference_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    reference: &ResidentReference,
) -> anyhow::Result<()> {
    db.query(render_resident_reference_write(reference))
        .await?
        .check()?;
    Ok(())
}

pub(crate) async fn read_resident_reference_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<Option<ResidentReference>> {
    let mut response = db
        .query("SELECT VALUE resident_reference FROM room_build:main;")
        .await?
        .check()?;
    let rows: Vec<Option<ResidentReference>> = response.take(0)?;
    Ok(rows.into_iter().flatten().next())
}

mod serde_dbnum_sesnos {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S>(map: &BTreeMap<u32, i32>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let string_map: BTreeMap<String, i32> =
            map.iter().map(|(k, v)| (k.to_string(), *v)).collect();
        string_map.serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<u32, i32>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let string_map = BTreeMap::<String, i32>::deserialize(deserializer)?;
        let mut out = BTreeMap::new();
        for (k, v) in string_map {
            if let Ok(dbnum) = k.parse::<u32>() {
                out.insert(dbnum, v);
            }
        }
        Ok(out)
    }
}

/// 房间启动初始化与增量检测的时间戳记录，落在 `room_build:main.room_update_record` 与 `room_updated_at`。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct RoomUpdateRecord {
    /// 最近一次所有含房 dbnum 完成房间初始化或增量检测的时间戳（RFC3339）。
    pub room_updated_at: String,
    /// 上次完成检测时各含房 dbnum 对应的 applied_sesno 基线（dbnum -> sesno）。
    #[serde(default, with = "serde_dbnum_sesnos")]
    pub room_dbnum_sesnos: BTreeMap<u32, i32>,
    /// 上次完成时的常驻模型代号（`ResidentRoomModel::input_version`）。
    #[serde(default)]
    pub generation: String,
}

fn room_update_record_slot() -> &'static RwLock<Option<RoomUpdateRecord>> {
    static RECORD: OnceLock<RwLock<Option<RoomUpdateRecord>>> = OnceLock::new();
    RECORD.get_or_init(|| RwLock::new(None))
}

pub(crate) fn last_room_update_record() -> Option<RoomUpdateRecord> {
    room_update_record_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

pub(crate) fn record_room_update_record(record: Option<RoomUpdateRecord>) {
    *room_update_record_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = record;
}

pub(crate) fn render_room_update_record_write(record: &RoomUpdateRecord) -> String {
    let json = serde_json::to_string(record).expect("room update record serializes");
    let ts = serde_json::to_string(&record.room_updated_at).expect("room_updated_at serializes");
    format!("UPSERT room_build:main SET room_update_record = {json}, room_updated_at = {ts};")
}

pub(crate) const fn render_room_update_record_clear() -> &'static str {
    "UPSERT room_build:main SET room_update_record = NONE, room_updated_at = NONE;"
}

pub(crate) async fn write_room_update_record_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    record: &RoomUpdateRecord,
) -> anyhow::Result<()> {
    db.query(render_room_update_record_write(record))
        .await?
        .check()?;
    Ok(())
}

pub(crate) async fn clear_room_update_record_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<()> {
    db.query(render_room_update_record_clear()).await?.check()?;
    Ok(())
}

pub(crate) async fn read_room_update_record_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<Option<RoomUpdateRecord>> {
    let mut response = db
        .query("SELECT VALUE room_update_record FROM room_build:main; SELECT VALUE room_updated_at FROM room_build:main;")
        .await?
        .check()?;
    let records: Vec<Option<RoomUpdateRecord>> = response.take(0)?;
    if let Some(record) = records.into_iter().flatten().next() {
        if !record.room_updated_at.is_empty() {
            return Ok(Some(record));
        }
    }
    let timestamps: Vec<Option<String>> = response.take(1)?;
    if let Some(ts) = timestamps.into_iter().flatten().find(|s| !s.is_empty()) {
        return Ok(Some(RoomUpdateRecord {
            room_updated_at: ts,
            room_dbnum_sesnos: BTreeMap::new(),
            generation: String::new(),
        }));
    }
    Ok(None)
}

/// 启动该做什么（Q7 (a)：全量降为显式修复入口，其余走对比；臂表 d-42，两形态同一张）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupRoomPlan {
    /// 没有参照（开关第一次打开 / 库刚建 / 形态换了）：按今天的口径跑一次全量并写参照。
    NoReference,
    /// 参照摘要 == 现状摘要：零写入，参照不动（D2：不刷 `settled_at`，观测走进程内那一格）。
    Unchanged,
    /// 文件版本变了（`key` 不同）、旧视图能从分片合成、摘要不同：按 diff 删 / 重算 / 改列。
    Apply(TopologyDiff),
    /// **同一组文件版本**（`key` 相等）拓扑摘要却不同：分片 / 拓扑行被恢复或手改。不猜，标
    /// `rebuild_required` 走显式全量。两形态同判。
    IntegrityMismatch { expected: String, actual: String },
    /// 参照在但旧视图读不回来（分片缺失 / 校验失败 / `compose` 失败）：不猜，走显式全量。
    ReferenceUnreadable(String),
}

impl StartupRoomPlan {
    pub(crate) fn summary(&self) -> String {
        match self {
            Self::NoReference => "无参照 → 全量一次并写参照".into(),
            Self::Unchanged => "参照摘要 == 现状 → 零写入".into(),
            Self::Apply(diff) => format!("对比 → {}", diff.summary()),
            Self::IntegrityMismatch { expected, actual } => format!(
                "同一组文件版本拓扑摘要却不等（{} ≠ {}）：库被恢复 / 手改 → rebuild_required",
                &expected[..expected.len().min(12)],
                &actual[..actual.len().min(12)]
            ),
            Self::ReferenceUnreadable(reason) => {
                format!("参照不可读（{reason}）→ rebuild_required")
            }
        }
    }
}

/// 纯函数：参照 + 现状 + 参照合成的旧视图 → 计划。三层版本按序比（d-42）：先比内容摘要
/// （`digest`），相等就零写入；不等再看身份键（`key`）——同键 = 同一组文件版本拓扑却不同，
/// 只能是库被动过；键不同才是真的有文件前进，拿 `reference_map`（调用方按参照令牌从分片合成
/// 的旧视图）diff。`reference_map` 只在走到最后一臂时才被看；读不回来传 `Err(原因)`。
pub(crate) fn plan_startup(
    reference: Option<&ResidentReference>,
    current: &ResidentRoomModel,
    reference_map: Option<Result<&RoomPanelMap, String>>,
) -> StartupRoomPlan {
    let Some(reference) = reference else {
        return StartupRoomPlan::NoReference;
    };
    if reference.form() != Some(current.manifest.form) {
        // 换了形态（配置从摄入切到读透或反过来）：参照说的不是这一路，等同于没有。
        return StartupRoomPlan::NoReference;
    }
    if reference.digest == current.digest {
        return StartupRoomPlan::Unchanged;
    }
    if reference.key == current.manifest.key {
        return StartupRoomPlan::IntegrityMismatch {
            expected: reference.digest.clone(),
            actual: current.digest.clone(),
        };
    }
    match reference_map {
        Some(Ok(old)) => StartupRoomPlan::Apply(TopologyDiff::between(old, &current.map)),
        Some(Err(reason)) => StartupRoomPlan::ReferenceUnreadable(reason),
        None => StartupRoomPlan::ReferenceUnreadable("对比需要参照合成的旧视图，调用方没给".into()),
    }
}

/// 改列（Q6 第 3 条）：一间房只改了房间号，交集里每块面板的 `room_relate` 出边与
/// `room_panel_relate` 入边只改 `room_num`，边 id 不动、不重算。走图遍历取边
/// （`{panel}->room_relate` / `{panel}<-room_panel_relate`），与删除侧同一条纪律。
pub(crate) fn render_renumber_statements(renumber: &RoomRenumber) -> Vec<String> {
    let old = crate::data_interface::dbnum_state::escape_surql_str(&renumber.old_num);
    let new = crate::data_interface::dbnum_state::escape_surql_str(&renumber.new_num);
    let mut statements = Vec::with_capacity(renumber.panels.len() * 2);
    for panel in &renumber.panels {
        let key = panel.to_pe_key();
        statements.push(format!(
            "UPDATE (SELECT VALUE id FROM {key}->room_relate WHERE room_num = '{old}') SET room_num = '{new}';"
        ));
        statements.push(format!(
            "UPDATE (SELECT VALUE id FROM {key}<-room_panel_relate WHERE room_num = '{old}') SET room_num = '{new}';"
        ));
    }
    statements
}

#[derive(Default)]
struct Generations {
    current: Option<Arc<ResidentRoomModel>>,
    previous: Option<Arc<ResidentRoomModel>>,
}

/// 一次换代的结果：装进去的那份，以及与上一代的拓扑差与面板变化（第一代没有上一代 → 都是 `None`）。
pub(crate) struct InstallOutcome {
    pub model: Arc<ResidentRoomModel>,
    pub diff: Option<TopologyDiff>,
    /// 反向传播的输入（[`PanelDelta`]）：与 `diff` 同两代、同一次算出。
    pub panels: Option<PanelDelta>,
}

/// 进程内的两路模型，各留当前 + 上一代（diff 只需两份，工程默认②），加一本换代段账本（[`SwapLedger`]，M1）。
#[derive(Default)]
pub(crate) struct ResidentRooms {
    published: Generations,
    latest: Generations,
    meshes: Arc<MeshCache>,
    swaps: SwapLedger,
}

impl ResidentRooms {
    /// 建模型时用的共享网格缓存——不从这里拿、自己 `Default` 一份的模型换代后网格全部重建。
    pub(crate) fn mesh_cache(&self) -> Arc<MeshCache> {
        self.meshes.clone()
    }

    fn slot(&self, form: ResidentForm) -> &Generations {
        match form {
            ResidentForm::Published => &self.published,
            ResidentForm::Latest => &self.latest,
        }
    }

    fn slot_mut(&mut self, form: ResidentForm) -> &mut Generations {
        match form {
            ResidentForm::Published => &mut self.published,
            ResidentForm::Latest => &mut self.latest,
        }
    }

    /// **归属路径唯一允许的取法。** 摄入 → `published`，读透 → `latest`；摄入形态拿不到
    /// `latest`，这是原则 1 的落点。
    pub(crate) fn for_membership(&self, face: DataFace) -> Option<Arc<ResidentRoomModel>> {
        self.slot(ResidentForm::for_face(face)).current.clone()
    }

    /// 这一路的当前模型是不是给定身份的那份——换代点拿它判要不要重建。
    pub(crate) fn is_current(&self, manifest: &ResidentManifest) -> bool {
        self.slot(manifest.form)
            .current
            .as_ref()
            .is_some_and(|model| model.manifest == *manifest)
    }

    /// 整份换代：新的进当前、当前退上一代、再往前的丢掉。返回与上一代的拓扑差与面板变化
    /// （[`PanelDelta`]，反向传播的输入——这里是两代同时在手的唯一时刻）；面板变化非空就顺手记进换代段账本
    /// （[`SwapLedger`]，谁重建谁记，M1 2026-09-19）。
    pub(crate) fn install(&mut self, model: ResidentRoomModel) -> InstallOutcome {
        let slot = self.slot_mut(model.manifest.form);
        let model = Arc::new(model);
        let (diff, panels, segment) = match slot.current.as_ref() {
            Some(old) => {
                let diff = TopologyDiff::between(&old.map, &model.map);
                let panels = PanelDelta::between(old, &model, &diff);
                let segment = PanelSwap {
                    from_generation: old.input_version(),
                    to_generation: model.input_version(),
                    panels: panels.clone(),
                };
                (Some(diff), Some(panels), Some(segment))
            }
            None => (None, None, None),
        };
        slot.previous = slot.current.take();
        slot.current = Some(model.clone());
        if let Some(segment) = segment {
            self.swaps.record(segment, Instant::now());
        }
        self.prune_meshes();
        InstallOutcome {
            model,
            diff,
            panels,
        }
    }

    /// 换代段账本里的全部段（按记入先后）——定向准入沿它接段（`room_recompute::scope_for_task`）。
    pub(crate) fn swap_segments(&self) -> Vec<PanelSwap> {
        self.swaps.segments()
    }

    /// `/health.room_build.resident.swap_ledger`。
    pub(crate) fn swap_ledger_health(&self, now: Instant) -> serde_json::Value {
        self.swaps.health(now)
    }

    fn prune_meshes(&self) {
        let live = [&self.published, &self.latest]
            .into_iter()
            .flat_map(|generations| [&generations.current, &generations.previous])
            .filter_map(|generation| generation.as_ref())
            .flat_map(|generation| generation.mesh_keys())
            .collect();
        self.meshes.retain(&live);
    }

    /// 只给 `/health`、启动对比与护栏看两代；归属路径不许碰（源码钉
    /// `membership_paths_only_take_the_model_through_for_membership`）。
    pub(crate) fn generations(
        &self,
        form: ResidentForm,
    ) -> (
        Option<Arc<ResidentRoomModel>>,
        Option<Arc<ResidentRoomModel>>,
    ) {
        let slot = self.slot(form);
        (slot.current.clone(), slot.previous.clone())
    }

    pub(crate) fn stats(&self) -> Vec<ResidentStats> {
        [ResidentForm::Published, ResidentForm::Latest]
            .into_iter()
            .filter_map(|form| self.slot(form).current.as_ref().map(|model| model.stats()))
            .collect()
    }

    /// 「重新初始化房间模型」的进程内清理（Spec 036 FR-003）：两种形态的两代模型、面板网格缓存、换代段账本
    /// 一起放掉，回到进程刚起来、还没建过模型的样子。返回放掉了什么。
    ///
    /// 网格缓存**换一份新的**、不就地清空：已开工的任务手里那台计算器还指着旧的那份，让它按旧模型算完
    /// （之后逐库重算会把那个库整库重写）；新模型从空缓存建起，一块旧网格都拿不到。账本清空与进程重启等价：
    /// 之后接不上段的库一律整库重算（`room_recompute::scope_for_task`），只会多算、不会漏算。
    ///
    /// 字段逐个点名解构：以后加了新的常驻状态，这里编不过，逼着人决定它该不该跟着清。
    pub(crate) fn forget_all(&mut self) -> ForgottenRooms {
        let Self {
            published,
            latest,
            meshes,
            swaps,
        } = self;
        let forgotten = ForgottenRooms {
            models: [
                &published.current,
                &published.previous,
                &latest.current,
                &latest.previous,
            ]
            .into_iter()
            .filter(|generation| generation.is_some())
            .count(),
            meshes: meshes.len(),
            swap_segments: swaps.len(),
        };
        *published = Generations::default();
        *latest = Generations::default();
        *meshes = Arc::new(MeshCache::default());
        *swaps = SwapLedger::default();
        forgotten
    }
}

/// [`ResidentRooms::forget_all`] 放掉了什么（日志与测试用）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ForgottenRooms {
    /// 放掉的模型代数（两种形态 × 当前 / 上一代，0–4）。
    pub models: usize,
    /// 被换掉的那份网格缓存里的网格块数。
    pub meshes: usize,
    /// 放掉的换代段数。
    pub swap_segments: usize,
}

/// 进程级单例。锁只在取放 `Arc` 的那一瞬持有，不跨 `await`。
pub(crate) fn resident_rooms() -> &'static RwLock<ResidentRooms> {
    static ROOMS: OnceLock<RwLock<ResidentRooms>> = OnceLock::new();
    ROOMS.get_or_init(|| RwLock::new(ResidentRooms::default()))
}

/// 把进程里已装上的房间模型、面板网格缓存、换代段账本一起放掉（[`ResidentRooms::forget_all`]）。
/// 只许「重新初始化房间模型」在库内清理提交之后调：此后到新模型装上之前生命周期是 `Loading`，
/// 计算器冻不出来（[`ensure_ready`]），没有人会来拿这份已经不在的模型。
pub(crate) fn forget_installed_models() -> ForgottenRooms {
    resident_rooms()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .forget_all()
}

/// 进程内换代段账本的全部段（[`SwapLedger`]，M1）：定向准入的取数口，`room_recompute::swaps_for_task` 经它拿。
pub(crate) fn swap_segments() -> Vec<PanelSwap> {
    resident_rooms()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .swap_segments()
}

/// Fixed, already-preloaded room input for a dbnum Task. This accessor performs
/// no file or database I/O; startup (or a prior generation swap) owns rebuilding it.
pub(crate) fn current_for_calculation() -> anyhow::Result<Arc<ResidentRoomModel>> {
    ensure_ready()?;
    resident_rooms()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .for_membership(crate::options::data_face())
        .context("resident room model is not installed")
}

async fn warm_for_install(
    model: &mut ResidentRoomModel,
    mesh_dir: &Path,
) -> Result<(), ResidentBuildError> {
    match model.warm_meshes(mesh_dir).await {
        Ok(()) => Ok(()),
        Err(error) => {
            resident_rooms()
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .prune_meshes();
            Err(error)
        }
    }
}

// ---------------------------------------------------------------------------
// 换代点（P2）：每轮 drain 进串行锁之后按身份键懒判，键变了才整份重建。
// ---------------------------------------------------------------------------

/// [`ensure_current`] 的回执。
pub(crate) struct EnsureOutcome {
    /// 这一轮归属路径要用的那份模型。
    pub model: Arc<ResidentRoomModel>,
    /// 这一次是不是真换了代（`false` = 身份键没变，复用的是上一轮那份）。
    pub rebuilt: bool,
    /// 换了代时与上一代的拓扑差；没换代、或这是第一代，都是 `None`（P4 护栏读它）。
    pub diff: Option<TopologyDiff>,
}

/// 身份探针：只算「此刻这一路是哪一组文件版本」，不读拓扑、不读几何。
///
/// 两形态同一把键：各 DESI 的冻结令牌摘要（`room_topology::latest_frozen_sources`），与
/// [`load_latest`] / [`load_published`] 的 composite 同源（发布清单键随 ADR-062 作废）。
/// 不许在这里另起一套键——键漂了就是每轮都以为文件变了、每轮整份重建。
///
/// 回 `Option` 是历史签名：如今两形态都能算出键，不再有「没有发布清单」这一档。
async fn probe_manifest(
    form: ResidentForm,
    hierarchy: RoomHierarchy,
) -> anyhow::Result<Option<ResidentManifest>> {
    let _ = hierarchy;
    // Both faces use frozen E3D sources, never a database geometry snapshot.
    let key = crate::fast_model::room_topology::latest_frozen_sources()
        .await?
        .composite;
    Ok(Some(ResidentManifest { form, key }))
}

/// 换代点（P2）：把这一路的当前模型对齐到此刻那一组文件版本，交回归属路径要用的那份。
///
/// **调用方必须已持 `spatial_state::lock_spatial_serial()`**（源码钉
/// `the_generation_swap_happens_inside_the_spatial_serial_lock`）。换代、本轮读任务、写归属边
/// 要落在同一段串行区里：算到一半模型被换掉就是拿旧拓扑写新边，而且两边都不报错。
///
/// 身份键没变是常路——除探针那一次查询 / 一遍文件版本，不再有任何 I/O，直接复用当前那份
/// `Arc`。键变了才整份重建（原则 1：不逐条修补），新的进当前、当前退上一代。
///
/// `None` = 摄入侧没有发布清单，**不是失败**：调用方回到今天的读法。建不起来才是 `Err`
/// （[`ResidentBuildError`]），那时按原则 2 止步、不动存量边。
pub(crate) async fn ensure_current(
    face: DataFace,
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    mesh_dir: &Path,
) -> anyhow::Result<Option<EnsureOutcome>> {
    let result =
        ensure_current_inner(face, hierarchy, room_key_words, match_room_fn, mesh_dir).await;
    if let Err(error) = &result {
        mark_failed(error);
    }
    result
}

async fn ensure_current_inner(
    face: DataFace,
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    mesh_dir: &Path,
) -> anyhow::Result<Option<EnsureOutcome>> {
    let form = ResidentForm::for_face(face);
    let Some(manifest) = probe_manifest(form, hierarchy.clone()).await? else {
        return Err(ResidentBuildError::new(
            form,
            None,
            "发布清单为空，resident generation 不可用",
        )
        .into());
    };
    let (current, meshes) = {
        let rooms = resident_rooms()
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let current = rooms
            .is_current(&manifest)
            .then(|| rooms.for_membership(face))
            .flatten();
        (current, rooms.mesh_cache())
    };
    if let Some(model) = current {
        mark_ready(&model);
        return Ok(Some(EnsureOutcome {
            model,
            rebuilt: false,
            diff: None,
        }));
    }
    let mut model = match form {
        ResidentForm::Published => {
            match load_published(hierarchy, room_key_words, match_room_fn, meshes).await? {
                Some(model) => model,
                // 探针刚看见的清单在这一瞬空了（基线正在重建）：不装零间房的模型（原则 2）。
                None => {
                    return Err(ResidentBuildError::new(
                        form,
                        Some(manifest.key.clone()),
                        "探针之后发布清单消失，拒绝安装或复用旧代",
                    )
                    .into());
                }
            }
        }
        ResidentForm::Latest => {
            load_latest(hierarchy, room_key_words, match_room_fn, meshes).await?
        }
    };
    mark_loading("mesh-warm");
    if let Err(error) = warm_for_install(&mut model, mesh_dir).await {
        let error = anyhow::Error::new(error);
        return Err(error);
    }
    let outcome = resident_rooms()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .install(model);
    mark_ready(&outcome.model);
    Ok(Some(EnsureOutcome {
        model: outcome.model,
        rebuilt: true,
        diff: outcome.diff,
    }))
}

// ---------------------------------------------------------------------------
// 房间初始化（第 5 轮 Q17–Q20）：启动最前段建模，MDB 全部 DESI，不看 watch_dbnums。
// `lib.rs::initialize_resident_rooms_at_startup` 在空间树装载之后、watcher / worker 之前调
// [`initialize_at_startup`]（P3-b）；门只剩编译期 `project_hd` / `project_hh` 特性。
// ---------------------------------------------------------------------------

/// 一个 MDB 设计库文件在本次初始化里清单行的去向（摄入形态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ManifestAction {
    /// 归文件轮次管（被监听）：清单行一个字不动，哪怕陈旧——它的几何随轮次一起发布，
    /// 替它前进 token 会把陈旧几何贴上新标签（ADR-062）。
    OwnedByRounds,
    /// 不归轮次管、清单行已在文件最新会话：保留。
    Current,
    /// 不归轮次管、清单里没有这一行：新增到文件最新会话。
    Added,
    /// 不归轮次管、清单行落后于文件最新会话：前进（Q19 (a)）。
    Advanced { from_sesno: i32 },
}

impl ManifestAction {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::OwnedByRounds => "归轮次",
            Self::Current => "保留",
            Self::Added => "新增",
            Self::Advanced { .. } => "前进",
        }
    }

    fn moves(&self) -> bool {
        matches!(self, Self::Added | Self::Advanced { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManifestStep {
    pub dbnum: u32,
    pub path: PathBuf,
    /// 文件此刻的最新会话（`design_sources()` 给的）。
    pub sesno: u32,
    pub action: ManifestAction,
}

/// 一次启动初始化的回执。
#[derive(Debug)]
pub(crate) struct StartupInitOutcome {
    pub form: ResidentForm,
    /// 摄入：每个 MDB DESI 的清单去向；读透：空（读透没有清单）。
    pub steps: Vec<ManifestStep>,
    /// 摄入：这次真的前进 / 新增了的行 `(dbnum, sesno, 冻结耗时 ms)`；读透：每个令牌的冻结耗时。
    pub frozen: Vec<(u32, u32, u128)>,
    /// 摄入：清单前进没按计划走完的话——事务没提交（基线没建成 / 有在途文件轮次 / 冻结失败，
    /// 此时 `frozen` 为空、清单还是旧的）或事务已提交而快照头没持久化（`frozen` 已填、清单是
    /// 新的）。两种都不拦建模。
    pub advance_warning: Option<String>,
    pub model: Arc<ResidentRoomModel>,
    /// 与被换下的那一代的在册视图之差——`ResidentRooms::install` 顺手算的那一份，原样带出来
    /// （第一代 / 此前没建成 = `None`）。任务开工前对齐（[`refresh_before_task`]）拿它写日志与换代
    /// 回执，不再对着同两份视图再算一遍（审核 P3-7）。
    pub diff: Option<TopologyDiff>,
    /// 与 `diff` 同两代算出的面板变化（[`PanelDelta`]，反向传播的输入）；同样原样带出。
    pub panels: Option<PanelDelta>,
    pub elapsed_ms: u128,
}

impl StartupInitOutcome {
    /// 给启动日志的一行：每个文件 `dbnum@sesno 动作`，再是模型统计。
    pub(crate) fn summary(&self) -> String {
        let files = if self.steps.is_empty() {
            self.frozen
                .iter()
                .map(|(dbnum, sesno, ms)| format!("{dbnum}@{sesno} 冻结 {ms}ms"))
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            self.steps
                .iter()
                .map(|step| {
                    let ms = self
                        .frozen
                        .iter()
                        .find(|(dbnum, _, _)| *dbnum == step.dbnum)
                        .map(|(_, _, ms)| format!(" {ms}ms"))
                        .unwrap_or_default();
                    match &step.action {
                        ManifestAction::Advanced { from_sesno } => {
                            format!("{}@{}→{} 前进{ms}", step.dbnum, from_sesno, step.sesno)
                        }
                        action => format!("{}@{} {}{ms}", step.dbnum, step.sesno, action.as_str()),
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let stats = self.model.stats();
        let missing = if stats.missing_panels_by_dbnum.is_empty() {
            String::new()
        } else {
            format!(
                " 无几何按库 {{{}}}",
                stats
                    .missing_panels_by_dbnum
                    .iter()
                    .map(|(dbnum, count)| format!("{dbnum}: {count}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let missing_dbnums = if stats.missing_dbnums.is_empty() {
            String::new()
        } else {
            format!(
                " / 缺文件的 DESI {:?}（不在册，ADR-073 D8）",
                stats.missing_dbnums
            )
        };
        let degraded = if stats.problems == 0 {
            String::new()
        } else {
            format!(
                " → degraded：{} 条缺口（计算器照常冻，缺几何面板的存量边受保护；明细见 /health.room_build.resident.problems）",
                stats.problems
            )
        };
        format!(
            "[房间初始化] {} 文件 [{}]{} → {} 间房 / {} 块在册面板 / {} 块有几何 / {} 块无几何{}{} / 网格 {}/{} 键 {:.1} MB{} 耗时 {}ms{}",
            self.form.as_str(),
            files,
            self.advance_warning
                .as_deref()
                .map(|warning| format!("（{warning}）"))
                .unwrap_or_default(),
            stats.rooms,
            stats.registered_panels,
            stats.panels_with_geometry,
            stats.missing_panels,
            missing,
            missing_dbnums,
            stats.mesh_keys_warmed,
            stats.mesh_keys_expected,
            stats.mesh_bytes as f64 / (1024.0 * 1024.0),
            if stats.mesh_warm_failed > 0 {
                format!("（预热失败 {}）", stats.mesh_warm_failed)
            } else {
                String::new()
            },
            self.elapsed_ms,
            degraded
        )
    }

    /// 这次初始化覆盖到的 MDB 设计库号（`/health.mdb_dbnums_expected` 的来源）：摄入 =
    /// 清单去向表里的每个文件；读透 = 冻结令牌的每个文件。启动只探一次（§2.1），进程内
    /// 之后的换代不再重新枚举 MDB。
    pub(crate) fn expected_dbnums(&self) -> Vec<u32> {
        if !self.steps.is_empty() {
            self.steps.iter().map(|step| step.dbnum).collect()
        } else if !self.frozen.is_empty() {
            self.frozen.iter().map(|(dbnum, _, _)| *dbnum).collect()
        } else {
            self.model.expected_dbnums.clone()
        }
    }
}

/// 启动房间初始化（Q17 (a)）。只做建模与写分片 / 清单，**不写归属边、不写 `resident_reference`**。
///
/// 调用方（`lib.rs::initialize_resident_rooms_at_startup`）只在具备编译期 `project_hd` / `project_hh` 特性时调，其余门
/// 一道不看（Q18 (a)）；`ownership` 是它按 `watch_scope` 算好的「哪些库归文件轮次管」——本模块
/// 不认识 `watch_scope`。建不起来整份 `Err`（[`ResidentBuildError`] 可 `downcast_ref`），调用方
/// 记 `resident_blocked`、不动边。
pub(crate) async fn initialize_at_startup(
    face: DataFace,
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    mesh_dir: &Path,
) -> anyhow::Result<StartupInitOutcome> {
    // 启动只读缓存：这个入口不接策略参数，「全部重新生成」只有重新初始化房间模型那一条链要
    // （源码钉 `room_load::tests::regenerate_is_requested_only_by_the_reinitialize_entry`）。
    initialize_file_backed_at_startup(
        ResidentForm::for_face(face),
        hierarchy,
        room_key_words,
        match_room_fn,
        mesh_dir,
        RoomLoadPolicy::Reuse,
    )
    .await
}

/// Both ingest and read-through prebuild the room reference directly from the
/// frozen MDB files. Database state remains an output/credential store only.
async fn initialize_file_backed_at_startup(
    form: ResidentForm,
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    mesh_dir: &Path,
    policy: RoomLoadPolicy,
) -> anyhow::Result<StartupInitOutcome> {
    let started = Instant::now();
    let meshes = resident_rooms()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .mesh_cache();
    let mut model = load_file_backed(
        form,
        hierarchy,
        room_key_words,
        match_room_fn,
        meshes,
        policy,
    )
    .await?;
    println!(
        "[ams-phase] phase=room_resident_load elapsed_ms={}",
        started.elapsed().as_millis()
    );
    // 拓扑分片（`room_topology_source`）随房间流程退役（t-678）：没有分片要冻，回执那一格空着。
    let frozen = Vec::new();
    // 与 `ensure_current` 同一处分阶段：网格预热是构建的第二段，`/health` 的进度条跟着换段。
    mark_loading("mesh-warm");
    let warm_started = Instant::now();
    warm_for_install(&mut model, mesh_dir).await?;
    println!(
        "[ams-phase] phase=room_resident_warm expected={} elapsed_ms={}",
        model.mesh_warm.expected,
        warm_started.elapsed().as_millis()
    );
    let _serial = crate::fast_model::spatial_state::lock_spatial_serial().await;
    let install_started = Instant::now();
    let InstallOutcome {
        model,
        diff,
        panels,
    } = resident_rooms()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .install(model);
    println!(
        "[ams-phase] phase=room_resident_install elapsed_ms={}",
        install_started.elapsed().as_millis()
    );
    Ok(StartupInitOutcome {
        form,
        steps: Vec::new(),
        frozen,
        advance_warning: None,
        model,
        diff,
        panels,
        elapsed_ms: started.elapsed().as_millis(),
    })
}

/// 读透形态：`load_latest`（本就全 MDB）→ 每个令牌冻分片 → 装进单例。读透没有清单，
/// `owned_by_rounds` 用不上。
async fn initialize_latest_at_startup(
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    mesh_dir: &Path,
) -> anyhow::Result<StartupInitOutcome> {
    let started = Instant::now();
    let meshes = resident_rooms()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .mesh_cache();
    let mut model = load_latest(hierarchy, room_key_words, match_room_fn, meshes).await?;
    // 见 `initialize_file_backed_at_startup`：分片退役，回执那一格空着。
    let frozen = Vec::new();
    mark_loading("mesh-warm");
    warm_for_install(&mut model, mesh_dir).await?;
    let _serial = crate::fast_model::spatial_state::lock_spatial_serial().await;
    let InstallOutcome {
        model,
        diff,
        panels,
    } = resident_rooms()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .install(model);
    Ok(StartupInitOutcome {
        form: ResidentForm::Latest,
        steps: Vec::new(),
        frozen,
        advance_warning: None,
        model,
        diff,
        panels,
        elapsed_ms: started.elapsed().as_millis(),
    })
}

// ---------------------------------------------------------------------------
// 启动初始化的结局：进程内一份给 /health，`room_build:main.resident_blocked` 一格给事后查库。
// ---------------------------------------------------------------------------

pub(crate) const RESIDENT_MODEL_UPDATING: &str = "RESIDENT_MODEL_UPDATING";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub(crate) enum ResidentLifecycle {
    Disabled {
        source: String,
    },
    Loading {
        phase: String,
        started_at: String,
    },
    Ready {
        generation: String,
        completed_at: String,
    },
    Degraded {
        generation: String,
        problems: Vec<String>,
    },
    Blocked {
        problems: Vec<String>,
    },
    Unsupported {
        reason: String,
    },
}

pub(crate) const STARTUP_NOT_EVALUATED_SOURCE: &str = "startup-not-evaluated";

fn lifecycle_slot() -> &'static RwLock<ResidentLifecycle> {
    static STATE: OnceLock<RwLock<ResidentLifecycle>> = OnceLock::new();
    STATE.get_or_init(|| {
        RwLock::new(ResidentLifecycle::Disabled {
            source: STARTUP_NOT_EVALUATED_SOURCE.to_string(),
        })
    })
}

pub(crate) fn lifecycle() -> ResidentLifecycle {
    lifecycle_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn set_lifecycle(state: ResidentLifecycle) {
    *lifecycle_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = state;
}

pub(crate) fn mark_disabled(source: impl Into<String>) {
    set_lifecycle(ResidentLifecycle::Disabled {
        source: source.into(),
    });
}

pub(crate) fn mark_unsupported(reason: impl Into<String>) {
    set_lifecycle(ResidentLifecycle::Unsupported {
        reason: reason.into(),
    });
}

pub(crate) fn mark_loading(phase: impl Into<String>) {
    let phase = phase.into();
    reset_progress(&phase);
    set_lifecycle(ResidentLifecycle::Loading {
        phase,
        started_at: chrono::Local::now().to_rfc3339(),
    });
}

/// 一份装好的模型对应的生命周期（ADR-073 D8–D10）：没有缺口 = `Ready`；带缺口 = `Degraded`
/// ——模型在、计算器照常冻，只是 `problems` 点名的面板 / 库不在承诺内。纯函数，`/health` 与
/// 单测直接喂。`generation` 是**计算输入的摘要**（[`ResidentRoomModel::input_version`]，与
/// `MemoryRoomCalculator::resident_generation` 同一个字串），不是文件版本 composite（D12）。
pub(crate) fn lifecycle_for(model: &ResidentRoomModel) -> ResidentLifecycle {
    if model.problems.is_empty() {
        ResidentLifecycle::Ready {
            generation: model.input_version(),
            completed_at: chrono::Local::now().to_rfc3339(),
        }
    } else {
        ResidentLifecycle::Degraded {
            generation: model.input_version(),
            problems: model.problems.clone(),
        }
    }
}

/// 重建没成、手上还有上一份时的生命周期（ADR-073 D12）：留着旧的继续算，`Degraded` 里多一条
/// `stage=refresh` 的缺口——同一条只留最新一次，不随每个任务开工一次次堆。
pub(crate) fn lifecycle_after_refresh_failure(
    previous: &ResidentRoomModel,
    error: &str,
) -> ResidentLifecycle {
    let mut problems: Vec<String> = previous
        .problems
        .iter()
        .filter(|problem| !problem.starts_with(REFRESH_PROBLEM_PREFIX))
        .cloned()
        .collect();
    problems.push(format!(
        "{REFRESH_PROBLEM_PREFIX} reason=resident refresh failed, calculating with the generation built at startup or last refresh: {error}"
    ));
    ResidentLifecycle::Degraded {
        generation: previous.input_version(),
        problems,
    }
}

const REFRESH_PROBLEM_PREFIX: &str = "stage=refresh";

fn mark_ready(model: &ResidentRoomModel) {
    set_lifecycle(lifecycle_for(model));
}

/// 建模本体失败 = `Blocked`：没有可信的当前代。`Degraded` 从 2026-09-16 起专指「装好了、带缺口」
/// （[`lifecycle_for`]），不再兼任「上一代还在、新代没建成」——那一档只有换代点会产生，而换代点
/// 已无生产调用方；即便有，§4.2 也不许拿旧代为新会话写边，所以这里不看有没有上一代。
fn mark_failed(error: &anyhow::Error) {
    record_failure(format!("{error:#}"));
    set_lifecycle(ResidentLifecycle::Blocked {
        problems: vec![format!("{error:#}")],
    });
}

/// 本进程最近一次 resident 构建 / 换代失败（`/health.room_build.resident.last_failure`）。
/// 只记最近一条：逐条历史在日志里，这一格回答的是「上一次为什么没成」。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ResidentFailure {
    pub reason: String,
    pub at: String,
}

fn last_failure_slot() -> &'static RwLock<Option<ResidentFailure>> {
    static FAILURE: OnceLock<RwLock<Option<ResidentFailure>>> = OnceLock::new();
    FAILURE.get_or_init(|| RwLock::new(None))
}

pub(crate) fn last_failure() -> Option<ResidentFailure> {
    last_failure_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn record_failure(reason: String) {
    *last_failure_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(ResidentFailure {
        reason,
        at: chrono::Local::now().to_rfc3339(),
    });
}

/// 业务 ready 门（完成定义 #5）：初始化未完成时，会写房间边的入口不许动手——返回
/// 结构化 `UPDATING`，调用方按可重试处置，不拿半份模型（或与初始化交错的实时行）写边。
///
/// 开关判定不在调用方（源码钉 `the_full_rebuild_entry_never_takes_the_resident_model`：
/// `room_model.rs` 不许出现 `room_resident_model()`），而在状态机里：`Disabled` /
/// `Unsupported` 就是「本进程没有 resident 体制」，放行走今天的路；`Loading` / `Blocked`
/// 是「有体制而这一刻没有可信的当前代」，`UPDATING`。**`Degraded` 放行**（ADR-073 D10，
/// 2026-09-16）：它是「装好了、带着已点名的缺口」——缺几何的面板在保护集里、缺文件的库不在册，
/// 计算器照常冻；此前把它也拦住，一处输入缺失就让之后每个任务的全部根判死。
pub(crate) fn ensure_ready() -> anyhow::Result<()> {
    match lifecycle() {
        ResidentLifecycle::Disabled { source }
            if source == STARTUP_NOT_EVALUATED_SOURCE && crate::options::room_membership() =>
        {
            anyhow::bail!(
                "{RESIDENT_MODEL_UPDATING}: room resident model is not ready (loading:{STARTUP_NOT_EVALUATED_SOURCE})"
            )
        }
        ResidentLifecycle::Disabled { .. }
        | ResidentLifecycle::Unsupported { .. }
        | ResidentLifecycle::Ready { .. }
        | ResidentLifecycle::Degraded { .. } => Ok(()),
        state @ (ResidentLifecycle::Loading { .. } | ResidentLifecycle::Blocked { .. }) => {
            anyhow::bail!(
                "{RESIDENT_MODEL_UPDATING}: room resident model is not ready ({})",
                match state {
                    ResidentLifecycle::Loading { phase, .. } => format!("loading:{phase}"),
                    _ => "blocked".to_string(),
                }
            )
        }
    }
}

/// `/health.room_build.resident.progress`：这一次 / 正在进行的 resident 构建的进度快照。
/// 只计数——`Loading` 期间实时前进，翻篇后留最后一帧给事后对账与客户端进度条。
/// 唯一的决策用途是重建准入借 `edge-recompute` 的 done/total 判断上一趟逐库重算
/// 是否还在飞（#53）：只看那一段的完成计数，其余计数仍只报数、不做决策。
/// 各段各有一对 done/total：`source-snapshot` 数 MDB 设计库文件，`panel-generate` 数要从设计文件生成的
/// 在册面板（确有待生成的才有这一段，Spec 036），`mesh-warm` 数唯一网格键，
/// `edge-recompute` 数整库房间边重算的库数（「重新生成房间」菜单收尾的那一段，生命周期已回
/// `Ready`、不进 `ensure_ready` 的拦截面）。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ResidentProgress {
    /// 进度属于哪个阶段（与 `Loading.phase` 同一串字面，`edge-recompute` 例外：那段在 `Ready` 下跑）。
    pub phase: String,
    /// 阶段开始的 RFC3339 时刻。
    pub started_at: String,
    /// `source-snapshot`：已处理完的 MDB 设计库文件 / 总数。
    pub files_done: usize,
    pub files_total: usize,
    /// `mesh-warm`：已预热的唯一网格键 / 总数 / 其中失败数。
    pub meshes_done: usize,
    pub meshes_total: usize,
    pub meshes_failed: usize,
    /// `panel-generate`：已处理完的待生成在册面板 / 这一轮要从设计文件生成的总数（成败都算处理完）。
    /// 全部命中缓存的那一轮没有这一段，两格都是 0（Spec 036 FR-040）。
    pub panels_done: usize,
    pub panels_total: usize,
    /// `edge-recompute`：「重新生成房间」收尾那一半——整库房间边重算完的库数 / 要重算的库数。
    pub dbnums_done: usize,
    pub dbnums_total: usize,
    /// `edge-recompute` 这一趟**在飞**：这一格不是展示，是准入判据。
    ///
    /// 为什么不能只凭 `phase` 与逐库计数判在飞（2026-10-15）：那一趟跑在 `Ready` 下，而任务
    /// 开工前对齐的换代（`refresh_before_task` → `initialize_file_backed_at_startup` →
    /// `mark_loading`）会把展示帧**清零重写成别的相位**——换代一过闸就被抹开，第二趟
    /// 「重新生成房间」踩着第一趟的逐库循环进来，两趟交错清边、互相覆盖盖章（#53 的老面孔）。
    /// 展示帧可以清零，这一格不许：[`reset_progress_in`] 清零时从被换掉的那帧**接手**这个事实。
    /// 所有权只有一个：[`RoomRebuildFlight`] 的守卫——开工立起、`Drop` 放下（正常返回、`?`、
    /// panic 展开都走同一条路）。展示帧停在「死在哪一步」是如实，准入不许拿它当判据。
    pub edge_recompute_in_flight: bool,
}

fn progress_slot() -> &'static RwLock<ResidentProgress> {
    static PROGRESS: OnceLock<RwLock<ResidentProgress>> = OnceLock::new();
    PROGRESS.get_or_init(|| RwLock::new(ResidentProgress::default()))
}

/// 当前构建进度（进程内一份，`/health` 直读）。
pub(crate) fn progress() -> ResidentProgress {
    progress_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// `mark_loading` 进新阶段时清零重记：阶段名与生命周期共用同一串字面。
fn reset_progress(phase: &str) {
    reset_progress_in(progress_slot(), phase);
}

/// 把指定的进度槽清零重记（生产用全局槽，测试用本地槽）。
///
/// 清零**不抹在飞**（2026-10-15）：换代装载走的就是这条清零（`mark_loading("mesh-warm")`），
/// 展示帧换走之后 `edge-recompute` 那一趟可能还在跑。接手只读 [`RoomRebuildFlight`] 立的那一格
/// （第五笔）：相位与计数是展示——停在中途也可能只是那一趟炸在循环里，谁也不会再改它；拿展示
/// 当「还在飞」等于把重建口焊死到进程重启
/// （`room_rebuild_regression_a_frame_frozen_by_a_panicked_loop_is_not_a_lifetime_sentence`）。
fn reset_progress_in(progress: &RwLock<ResidentProgress>, phase: &str) {
    let mut slot = progress.write().unwrap_or_else(PoisonError::into_inner);
    let in_flight = slot.edge_recompute_in_flight;
    *slot = ResidentProgress {
        phase: phase.to_owned(),
        started_at: chrono::Local::now().to_rfc3339(),
        edge_recompute_in_flight: in_flight,
        ..ResidentProgress::default()
    };
}

/// 第三段「在飞」的守卫：**开工即立、销毁即放**。
///
/// [`ResidentProgress::edge_recompute_in_flight`] 是准入判据，重建闸由它重开。手工成对地
/// 「立 / 放」在正常返回的那条路上够用，但逐库循环或收尾里 panic 展开时那次「放」根本走不到：
/// 此后每一枚 `POST /api/v1/rooms/rebuild` 都 409「正在重建中」，直到进程重启（2026-10-15，
/// 第三处未闭面的收口——上一趟炸在循环里，展示帧如实停在半路，而准入曾拿它当判据）。
/// 守卫把这一格的所有权绑在作用域上：`run_rooms_rebuild` 让它活到函数末尾（收尾之后）落下去，
/// 闸必然重开；「那一格立起来之前」也不再有缝——相位 / 库数 / 在飞由开工那一次一起就位。
#[must_use = "守卫一落就放开重建准入闸：它要活到第三段（含收尾）走完"]
pub(crate) struct RoomRebuildFlight<'a> {
    slot: &'a RwLock<ResidentProgress>,
}

impl Drop for RoomRebuildFlight<'_> {
    fn drop(&mut self) {
        note_edge_recompute_finished_in(self.slot);
    }
}

/// 第三段开工：换段名（只改相位、不动生命周期——那一段跑在 `Ready` 下，换代已装上、生成照常
/// 放行，不能用 `mark_loading` 把它拉回 `Loading` 拒生成）、报要重算的库数、立起「在飞」，
/// 返回守卫（见 [`RoomRebuildFlight`]）。
pub(crate) fn start_edge_recompute(total: usize) -> RoomRebuildFlight<'static> {
    start_edge_recompute_in(progress_slot(), total)
}

/// 本地槽版本（测试用；生产走 [`start_edge_recompute`]）。
fn start_edge_recompute_in(
    progress: &RwLock<ResidentProgress>,
    total: usize,
) -> RoomRebuildFlight<'_> {
    progress
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .phase = "edge-recompute".to_owned();
    note_recompute_dbnums_total_in(progress, total);
    RoomRebuildFlight { slot: progress }
}

/// `room_topology::load_room_groups_from_files` 报数：这一轮要处理几个 MDB 设计库文件。
/// 进程级快照——换代重建（`ensure_current` / `rebuild_resident_now`）经过同一段时同样报数。
pub(crate) fn note_source_files_total(total: usize) {
    note_source_files_total_in(progress_slot(), total);
}

fn note_source_files_total_in(progress: &RwLock<ResidentProgress>, total: usize) {
    let mut slot = progress.write().unwrap_or_else(PoisonError::into_inner);
    slot.files_total = total;
    slot.files_done = 0;
}

/// 每处理完一个源文件推进一格——内存 / 磁盘工件命中与重解析都算处理完。
pub(crate) fn note_source_file_done() {
    note_source_file_done_in(progress_slot());
}

fn note_source_file_done_in(progress: &RwLock<ResidentProgress>) {
    progress
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .files_done += 1;
}

/// 面板预生成那一段的相位名（生命周期与进度帧共用同一串字面）。
pub(crate) const PANEL_GENERATE_PHASE: &str = "panel-generate";

/// 面板预生成报数：这一轮确有 `total` 块在册面板要从设计文件生成（没命中缓存的，或「全部重新生成」）。
/// `total == 0` 什么都不做——全部命中缓存的那一轮没有这一段，阶段序列与此前一样（Spec 036 FR-040）。
///
/// 正在装载（启动首建 / 重新初始化房间模型，生命周期是 `Loading`）时换段：生命周期相位与进度帧一起换成
/// `panel-generate`。任务开工前对齐的重建跑在 `Ready` / `Degraded` 下，这里不许把它拉成 `Loading` 拒生成
/// ——那条路只报数、不换段（它的源文件计数也是这么报的）。
pub(crate) fn note_panel_generate_total(total: usize) {
    note_panel_generate_total_in(lifecycle_slot(), progress_slot(), total);
}

/// 本地槽版本（测试用；生产走 [`note_panel_generate_total`]）。
fn note_panel_generate_total_in(
    lifecycle: &RwLock<ResidentLifecycle>,
    progress: &RwLock<ResidentProgress>,
    total: usize,
) {
    if total == 0 {
        return;
    }
    // 锁序与 `try_begin_rebuild_in` 相同：先生命周期、后进度。
    let mut state = lifecycle.write().unwrap_or_else(PoisonError::into_inner);
    if matches!(*state, ResidentLifecycle::Loading { .. }) {
        reset_progress_in(progress, PANEL_GENERATE_PHASE);
        *state = ResidentLifecycle::Loading {
            phase: PANEL_GENERATE_PHASE.to_owned(),
            started_at: chrono::Local::now().to_rfc3339(),
        };
    }
    let mut slot = progress.write().unwrap_or_else(PoisonError::into_inner);
    slot.panels_total = total;
    slot.panels_done = 0;
}

/// 待生成的面板处理完 `count` 块（拿到回执——成败都算，或确认拿不到回执）。
pub(crate) fn note_panel_generate_done(count: usize) {
    note_panel_generate_done_in(progress_slot(), count);
}

fn note_panel_generate_done_in(progress: &RwLock<ResidentProgress>, count: usize) {
    progress
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .panels_done += count;
}

/// `warm_meshes` 开工时报这一轮的唯一网格键总数。
pub(crate) fn note_mesh_warm_total(total: usize) {
    let mut progress = progress_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    progress.meshes_total = total;
    progress.meshes_done = 0;
    progress.meshes_failed = 0;
}

/// 每个网格键预热完（成败都算完）推进一格。
pub(crate) fn note_mesh_warm_done() {
    progress_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .meshes_done += 1;
}

/// 预热收尾记失败总数（与 `mesh_warm.failed` 同源）。
pub(crate) fn note_mesh_warm_failed(failed: usize) {
    progress_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .meshes_failed = failed;
}

/// 第三段开工的账：报要重算的库数、立起「在飞」。只有 [`start_edge_recompute_in`] 会走它；
/// 放开走 [`RoomRebuildFlight`] 的 [`Drop`]，没有第二个写者（2026-10-15）。
fn note_recompute_dbnums_total_in(progress: &RwLock<ResidentProgress>, total: usize) {
    let mut slot = progress.write().unwrap_or_else(PoisonError::into_inner);
    slot.dbnums_total = total;
    slot.dbnums_done = 0;
    slot.edge_recompute_in_flight = true;
}

/// 每个库的房间边重算完（成败都算完）推进一格。
pub(crate) fn note_recompute_dbnum_done() {
    progress_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .dbnums_done += 1;
}

/// `edge-recompute` 段收工：放下「在飞」——重建准入闸由它重开。生产里只有
/// [`RoomRebuildFlight`] 的 [`Drop`] 走这条路（正常返回、`?`、panic 展开同一条）；
/// 测试可以直接调它（2026-10-15）。
fn note_edge_recompute_finished_in(progress: &RwLock<ResidentProgress>) {
    progress
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .edge_recompute_in_flight = false;
}

/// 「重新生成房间」（`POST /api/v1/rooms/rebuild`）的开闸门：一把锁里「判 + 翻」——
/// 已是 `Loading`（startup 首建 / 上一趟重建 / 开工前对齐的换代）就不放第二趟进；
/// 上一趟已翻 `Ready` 但逐库边重算（`edge-recompute`）还没跑完，同样不放——那一段
/// 在 `Ready` 下跑，只看生命周期会漏守，两趟交错会互相清边、覆盖盖章（#53）。在飞判据是
/// [`ResidentProgress::edge_recompute_in_flight`]（[`RoomRebuildFlight`] 持有）：同期的换代
/// （`mark_loading`）会清零展示帧，拿相位当判据会被它抹开；反过来，循环里炸掉之后停在半路的
/// 展示帧同样不是判据——它会把重建口焊死到重启（2026-10-15）。
/// 其余各态（含 `Blocked`、`Degraded`）都许进：这一按就是让人把坏掉的那代换掉。
///
/// 放进来时交回一张凭据（[`RebuildTicket`]，Spec 036）：里面是被换下的那一帧——清理提交之前中止，要把它原样放回去
/// （[`RebuildTicket::restore_displaced`]）——和这一趟的独占（[`RebuildExclusive`]）。`None` = 没放进来。
/// 起步阶段是 `clear`——重新初始化的第一步是清理。
pub(crate) fn try_begin_rebuild() -> Option<RebuildTicket> {
    // 先取独占、再过闸：没过闸时 `exclusive` 就地放下，独占随之归还。
    let exclusive = RebuildExclusive::try_take()?;
    let displaced = try_begin_rebuild_in(lifecycle_slot(), progress_slot())?;
    Some(RebuildTicket {
        displaced,
        _exclusive: exclusive,
    })
}

/// 有一趟「重新初始化房间模型」正在做：占到门的那一刻立起，那一趟的后台任务走完才放下。
static REBUILD_EXCLUSIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 「重新初始化房间模型」一趟的独占（Spec 036）。取到 = 此刻没有别的一趟在做；放下（`Drop`）= 这一趟走完了。
///
/// 为什么闸门只看生命周期与「在飞」不够：占门之后、后台任务拿到 [`refresh_lock`] 之前，一趟在占门之前就开始了的
/// 开工前对齐收尾时会按它自己的结果改写生命周期——闸门写的 `Loading` 被盖成就绪。那一小段里生命周期不是
/// `Loading`、逐库重算也还没开始，第二次触发能过闸；两趟随后一前一后拿锁，后一趟的清理落在前一趟的逐库重算
/// 中间（#53 那种交错）。所以「有一趟在做」单独记一格，不随生命周期被人改写。
///
/// 同一格也是生成入口的判据（[`rebuild_in_progress`]）：从触发到逐库重算结束，经接口触发的生成一律不接
/// （FR-031）——上面那一小段里生命周期是就绪，只看生命周期同样会漏。
pub(crate) struct RebuildExclusive(());

impl RebuildExclusive {
    fn try_take() -> Option<Self> {
        use std::sync::atomic::Ordering;
        REBUILD_EXCLUSIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(()))
    }
}

impl Drop for RebuildExclusive {
    fn drop(&mut self) {
        REBUILD_EXCLUSIVE.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// 此刻是不是有一趟「重新初始化房间模型」在做：从占到门，到那一趟的后台任务走完（回执落定、「在飞」放下）。
pub(crate) fn rebuild_in_progress() -> bool {
    REBUILD_EXCLUSIVE.load(std::sync::atomic::Ordering::Acquire)
}

/// 启动补齐（Spec 036 FR-033，`room_reinit::complete_at_startup`）接着做上一次没做完的重新初始化时，取的是同一份
/// 独占：补齐期间再触发的那一趟过不了闸（[`try_begin_rebuild`] 先取独占），经接口触发的生成同样不接
/// （[`rebuild_in_progress`]）。不翻生命周期——启动装上的模型就是补齐要用的那一份。
///
/// 取不到 = 此刻已经有一趟重新初始化在做：它会从清理重新来过，补齐让位。
pub(crate) fn try_resume_rebuild() -> Option<RebuildExclusive> {
    RebuildExclusive::try_take()
}

/// 占到门的凭据：被换下的那一帧 + 这一趟的独占。交给后台任务拿着，任务走完放下——下一次触发才过得了闸。
pub(crate) struct RebuildTicket {
    displaced: DisplacedState,
    _exclusive: RebuildExclusive,
}

impl RebuildTicket {
    /// 拿到 [`refresh_lock`] 之后重申「初始化中 · 清理」，并记下此刻真正被换下的那一帧（Spec 036 S0）。
    ///
    /// 占门在 HTTP 入口里同步做（好立刻回 202 / 409），之后才等这把锁。占门那一刻已经过了自己那道再查、
    /// 正在重建的开工前对齐，会在这段等待里把展示帧换成它的相位，收尾时把生命周期写成它自己的结局
    /// （就绪 / 有缺口 / 未通过）。拿到锁时那一趟已经走完：生命周期若已不是 `Loading`，就是被它改写过——
    /// 此刻的状态才是真正要换下的那一帧（它可能刚装上新的一代），中止时放回去的是它，不是占门时记下的那份。
    /// 仍是 `Loading` = 没人改写过，沿用占门时那一份。两种情况都把进度帧清零重记成 `clear`。
    pub(crate) fn reassert_loading(&mut self) {
        self.displaced =
            reassert_rebuild_loading_in(lifecycle_slot(), progress_slot(), self.displaced.clone());
    }

    /// 清理提交之前中止：把被换下的那一帧放回去（见 [`DisplacedState`]）。独占不在这里放——它跟着凭据，
    /// 到后台任务走完（回执落定）才放下。
    pub(crate) fn restore_displaced(&self) {
        restore_displaced_in(lifecycle_slot(), progress_slot(), self.displaced.clone());
    }
}

// Tests own the lifecycle and progress slots instead of process-global state.
fn try_begin_rebuild_in(
    lifecycle: &RwLock<ResidentLifecycle>,
    progress: &RwLock<ResidentProgress>,
) -> Option<DisplacedState> {
    let mut slot = lifecycle.write().unwrap_or_else(PoisonError::into_inner);
    if matches!(*slot, ResidentLifecycle::Loading { .. }) {
        return None;
    }
    // 只看「在飞」那一格（2026-10-15 第五笔）：相位 + 计数是展示——循环里 panic 展开之后那一帧
    // 会如实停在半路（此后谁也不会再改它），拿它当判据等于把重建口焊死到进程重启。
    let displaced_progress = progress
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if displaced_progress.edge_recompute_in_flight {
        return None;
    }
    reset_progress_in(progress, "clear");
    let displaced = DisplacedState {
        lifecycle: slot.clone(),
        progress: displaced_progress,
    };
    *slot = ResidentLifecycle::Loading {
        phase: "clear".to_owned(),
        started_at: chrono::Local::now().to_rfc3339(),
    };
    Some(displaced)
}

/// 「重新初始化房间模型」占门时被换下的那一帧：生命周期 + 进度帧（Spec 036 FR-005 / D1）。
///
/// 库内清理提交之前的任何失败（清单来源读不出来、盘上缓存删不掉、清理事务没提交）都是「什么都没毁」：
/// 旧房间数据与旧模型原样，状态也要原样——[`RebuildTicket::restore_displaced`] 把这一帧放回去。清理一旦提交就不再用它，
/// 此后的结局由 [`record_startup_init`] 按新模型写。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DisplacedState {
    lifecycle: ResidentLifecycle,
    progress: ResidentProgress,
}

/// 把占门时换下的那一帧放回去（见 [`DisplacedState`]）。生产走 [`RebuildTicket::restore_displaced`]（全局槽），
/// 测试拿本地槽直接调。
fn restore_displaced_in(
    lifecycle: &RwLock<ResidentLifecycle>,
    progress: &RwLock<ResidentProgress>,
    displaced: DisplacedState,
) {
    // 锁序与占门相同：先生命周期、后进度。
    let mut state = lifecycle.write().unwrap_or_else(PoisonError::into_inner);
    let mut slot = progress.write().unwrap_or_else(PoisonError::into_inner);
    // 「在飞」那一格不归展示帧管（见 `reset_progress_in`）：放回旧帧时照样从当前帧接手。
    let in_flight = slot.edge_recompute_in_flight;
    *slot = ResidentProgress {
        edge_recompute_in_flight: in_flight,
        ..displaced.progress
    };
    *state = displaced.lifecycle;
}

/// 重申「初始化中 · 清理」，交回此刻真正被换下的那一帧：生命周期仍是 `Loading` 就沿用传进来的那份，否则换成
/// 此刻的状态。生产走 [`RebuildTicket::reassert_loading`]（全局槽，缘由写在那里），测试拿本地槽直接调。
fn reassert_rebuild_loading_in(
    lifecycle: &RwLock<ResidentLifecycle>,
    progress: &RwLock<ResidentProgress>,
    displaced: DisplacedState,
) -> DisplacedState {
    // 锁序与占门相同：先生命周期、后进度。
    let mut state = lifecycle.write().unwrap_or_else(PoisonError::into_inner);
    let displaced = if matches!(*state, ResidentLifecycle::Loading { .. }) {
        displaced
    } else {
        DisplacedState {
            lifecycle: state.clone(),
            progress: progress
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    };
    reset_progress_in(progress, "clear");
    *state = ResidentLifecycle::Loading {
        phase: "clear".to_owned(),
        started_at: chrono::Local::now().to_rfc3339(),
    };
    displaced
}

/// 「重新生成房间」的重建本体（**不翻生命周期**）：与启动段同一份口径
/// （`ResidentInputs::configured` 取配置 → 与 [`initialize_at_startup`] 同一个装载器建模并装进单例）。
/// 生命周期何时翻由调用方定：「重新生成房间」要在 [`record_startup_init`] 翻 `Ready`
/// 之前把两张房间边表清掉——`Loading` 还拦着生成，不会有人把新边写进来再被清掉。
///
/// 与启动段的差别只在 `policy`（Spec 036）：启动恒读缓存；这里由调用方定——「全部重新生成」时分组与
/// 面板几何的缓存一律不读、只认设计文件，生成之后照旧写回。
pub(crate) async fn rebuild_resident_model(
    policy: RoomLoadPolicy,
) -> anyhow::Result<StartupInitOutcome> {
    let Some(inputs) = ResidentInputs::configured() else {
        anyhow::bail!("本进程没有 resident 体制（编译时没有 project_hd / project_hh 特性）");
    };
    initialize_file_backed_at_startup(
        ResidentForm::for_face(crate::options::data_face()),
        inputs.hierarchy,
        &inputs.room_key_words,
        |name| inputs.name_matcher.is_match(name),
        &inputs.mesh_dir,
        policy,
    )
    .await
}

/// 本进程最近一次启动房间初始化的结局（`/health.room_build.resident.startup`）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct StartupInitReport {
    /// 建不起来的原因；`None` = 建起来了，模型已装进单例。
    pub blocked: Option<String>,
    /// 建起来时的那一行回执（[`StartupInitOutcome::summary`]）。
    pub summary: Option<String>,
    /// 这次初始化覆盖到的 MDB 设计库号（[`StartupInitOutcome::expected_dbnums`]）；
    /// 建不起来时是空的——枚举 MDB 本身就可能是失败的那一步。
    pub expected_dbnums: Vec<u32>,
    /// 初始化耗时；建不起来时 `None`。
    pub duration_ms: Option<u128>,
    /// 初始化收尾时刻的进程 RSS（字节）。sysinfo 不给峰值；这一刻紧跟满载的网格预热，
    /// 约等于本阶段峰值。平台探不到时 `None`。
    pub rss_bytes: Option<u64>,
    pub at: String,
}

fn startup_report_slot() -> &'static RwLock<Option<StartupInitReport>> {
    static REPORT: OnceLock<RwLock<Option<StartupInitReport>>> = OnceLock::new();
    REPORT.get_or_init(|| RwLock::new(None))
}

/// 最近一次启动初始化的结局；还没跑过就是 `None`。
pub(crate) fn startup_report() -> Option<StartupInitReport> {
    startup_report_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// `UPSERT` 只动 `resident_blocked` 一格：`Some(原因)` 落字符串，`None` 清成 `NONE`。空间凭据与
/// `resident_reference` 都不碰（与 [`render_resident_reference_write`] 同一条纪律）。
pub(crate) fn render_resident_blocked_write(reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!(
            "UPSERT room_build:main SET resident_blocked = {};",
            serde_json::to_string(reason).expect("string serializes")
        ),
        None => "UPSERT room_build:main SET resident_blocked = NONE;".to_string(),
    }
}

pub(crate) async fn read_resident_blocked_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
) -> anyhow::Result<Option<String>> {
    let mut response = db
        .query("SELECT VALUE resident_blocked FROM room_build:main;")
        .await?
        .check()?;
    let rows: Vec<Option<String>> = response.take(0)?;
    Ok(rows.into_iter().flatten().next())
}

/// 记下这次启动初始化的结局：进程内一份（`/health` 读）+ `room_build:main.resident_blocked`
/// 一格（建起来了就清成 NONE）。库写失败只打印——结局以进程内那份为准。
pub(crate) async fn record_startup_init(result: Result<&StartupInitOutcome, &anyhow::Error>) {
    let (blocked, summary) = match result {
        Ok(outcome) => (None, Some(outcome.summary())),
        Err(error) => (Some(format!("{error:#}")), None),
    };
    *startup_report_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(StartupInitReport {
        blocked: blocked.clone(),
        summary,
        expected_dbnums: result
            .map(StartupInitOutcome::expected_dbnums)
            .unwrap_or_default(),
        duration_ms: result.ok().map(|outcome| outcome.elapsed_ms),
        rss_bytes: crate::data_interface::model_concurrency::process_rss_bytes(),
        at: chrono::Local::now().to_rfc3339(),
    });
    match result {
        // 模型带缺口（缺库 / 缺几何面板）= `Degraded`，计算器照常冻（ADR-073 D8–D10）；
        // `advance_warning` 那一档（清单前进没走完）随分片退役恒为 `None`，留着只是形状。
        Ok(outcome) => match (lifecycle_for(&outcome.model), &outcome.advance_warning) {
            (ResidentLifecycle::Ready { generation, .. }, Some(warning)) => {
                // `generation` 已是计算输入摘要（`lifecycle_for`），这里只是补上清单前进的告警。
                set_lifecycle(ResidentLifecycle::Degraded {
                    generation,
                    problems: vec![warning.clone()],
                });
            }
            (state, _) => set_lifecycle(state),
        },
        Err(error) => mark_failed(error),
    }
    if let Err(error) = aios_core::SUL_DB
        .query(render_resident_blocked_write(blocked.as_deref()))
        .await
        .and_then(|response| response.check())
    {
        println!(
            "[房间初始化] resident_blocked 没写进 room_build:main（/health 仍按进程内结局报）: {error:#}"
        );
    }
}

// ---------------------------------------------------------------------------
// 任务开工前对齐（ADR-073 D12，2026-09-16）：常驻模型不再是「启动建一次、进程活多久用多久」。
// ---------------------------------------------------------------------------

/// 常驻模型的配置输入：层级口径、房间关键字、房间名校验、网格目录。启动段与任务开工前对齐
/// 共用这一份，免得两处各抄一遍再悄悄分家。`None` = 本进程没有 resident 体制
/// （`project_hd` / `project_hh` 特性都不在）。
pub(crate) struct ResidentInputs {
    pub hierarchy: RoomHierarchy,
    pub room_key_words: Vec<String>,
    pub name_matcher: crate::fast_model::room_model::RoomNameMatcher,
    pub mesh_dir: PathBuf,
}

impl ResidentInputs {
    pub(crate) fn configured() -> Option<Self> {
        let hierarchy = RoomHierarchy::configured()?;
        let name_matcher = crate::fast_model::room_model::RoomNameMatcher::configured();
        let option = aios_core::get_db_option();
        Some(Self {
            hierarchy,
            room_key_words: crate::options::effective_room_key_words(option),
            name_matcher,
            mesh_dir: crate::options::meshes_dir_for(option),
        })
    }
}

/// [`refresh_before_task`] 的回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RoomReferenceRefresh {
    /// 房间开关关着 / 没有 resident 体制：没什么可对齐。
    NotApplicable,
    /// 此刻的文件版本 composite 与装好的那份相同：复用，零重建。
    Unchanged { key: String },
    /// 文件版本变了（或此前没建成）→ 按文件重建并装上。`generation_changed` = 计算输入的摘要
    /// 变了没有——没变时旧 ACK 照旧有效（一个 DESI 前进却没动房间 / 面板是常态）。
    Rebuilt {
        previous_key: Option<String>,
        key: String,
        generation_changed: bool,
        /// 装上的这一代的计算输入摘要（`input_version`）——这一段换代的 `to`。反向传播的准入拿它对本任务
        /// 冻好的计算器代号（2026-09-19 H1）：不等 = 对齐与冻计算器之间常驻又换了一代（`/model/ensure` 并发对齐），
        /// 这一段面板变化说不了「库上 → 此刻」的全部欠账，退整库；此前准入默认它就是此刻的常驻代号。
        generation: String,
        /// 被换下的那一代的计算输入摘要（`input_version`）；此前没建成时为 `None`。反向传播的准入拿它对
        /// 库上 `model_room_generation`：相等 = 库上的边对齐到上一代，这一次换代的面板变化就是全部欠账。
        previous_generation: Option<String>,
        /// 与上一份的在册视图之差（`TopologyDiff::summary`）；此前没建成时为 `None`。
        diff: Option<String>,
        /// 与上一份相比面板那一侧动了哪几块、盒在哪（[`PanelDelta`]，反向传播的输入）；此前没建成时为 `None`。
        panels: Option<PanelDelta>,
        elapsed_ms: u128,
    },
    /// 重建没成：手上有旧的就留着继续算、`Degraded` 记一条 `stage=refresh` 缺口；没有旧的仍 `Blocked`。
    Failed { error: String, kept_previous: bool },
    /// 同一文件版本下上一次重建刚失败、冷却期未到（[`RebuildBackoff`]，审核 P3-6）：这一轮**不重建**，按上一次的
    /// 结论继续——手上有旧的就用旧的（`Degraded` 照旧），没有仍 `Blocked`。`failures` 是同一 composite 下已连续
    /// 失败几次，`retry_in_ms` 是冷却期还剩多久；`error` 是上一次的失败原因。生命周期与 `last_failure` 都不再动。
    Deferred {
        key: String,
        error: String,
        kept_previous: bool,
        failures: u32,
        retry_in_ms: u128,
    },
}

impl RoomReferenceRefresh {
    /// 给任务日志的一行；`Unchanged` / `NotApplicable` 不出声——每个任务都打一行就是噪音。
    pub(crate) fn log_line(&self) -> Option<String> {
        match self {
            Self::NotApplicable | Self::Unchanged { .. } => None,
            Self::Deferred {
                key,
                error,
                kept_previous,
                failures,
                retry_in_ms,
            } => Some(format!(
                "[房间参照] 文件版本 {} 下常驻房间模型重建已连续失败 {failures} 次，退避中（还有 {retry_in_ms}ms 再试；{}）: {error}",
                key.chars().take(12).collect::<String>(),
                if *kept_previous {
                    "留着上一份继续算"
                } else {
                    "此前也没建成，仍 blocked：本批根按「房间算不出来」记失败"
                }
            )),
            Self::Rebuilt {
                previous_key,
                key,
                generation_changed,
                diff,
                elapsed_ms,
                ..
            } => Some(format!(
                "[房间参照] 文件版本变了，常驻房间模型按文件重建：{} → {}，计算输入{}，{}耗时 {elapsed_ms}ms",
                previous_key
                    .as_deref()
                    .map(|key| key.chars().take(12).collect::<String>())
                    .unwrap_or_else(|| "（此前没建成）".to_string()),
                key.chars().take(12).collect::<String>(),
                if *generation_changed {
                    "变了（此前的根 ACK 作废，e3d.room.lookup 对它们回 not_computed 直到重生成）"
                } else {
                    "没变（旧 ACK 照旧有效）"
                },
                diff.as_deref()
                    .map(|diff| format!("在册视图之差 {diff}，"))
                    .unwrap_or_default(),
            )),
            Self::Failed {
                error,
                kept_previous,
            } => Some(format!(
                "[房间参照] 常驻房间模型重建失败（{}）: {error}",
                if *kept_previous {
                    "留着上一份继续算，缺口记进 /health.features.room.problems"
                } else {
                    "此前也没建成，仍 blocked：本批根按「房间算不出来」记失败"
                }
            )),
        }
    }
}

fn refresh_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// 「重新初始化房间模型」借开工前对齐的那把串行锁（Spec 036 S0）：持着它清理、重新生成、装上新模型，
/// 期间没有任何一趟开工前对齐能装上自己建的模型、把状态改回就绪（[`refresh_before_task`] 拿到锁会再查一遍）。
///
/// **持锁期间不许拿库任务锁**：持着库任务锁等对齐的任务会与它互相等死——逐库重算开始之前必须放开。
pub(crate) async fn hold_refresh_lock() -> tokio::sync::MutexGuard<'static, ()> {
    refresh_lock().lock().await
}

/// 同一文件版本下重建刚失败过的退避账（审核 P3-6，2026-09-17）。
///
/// 探针给出的 composite 就是重建的全部输入（MDB 成员清单 + 每个 DESI 的最新会话 + 令牌）：composite 没变、上一次
/// 重建却没成，多半是同一个原因再失败一次——启动 `Blocked` 且原因持续（MDB 读不了、某个 DESI 文件打不开）时，
/// 此前每个任务开工都整份重建再失败：O(全部文件) 的空转加一条一模一样的 `last_failure`。现在同一 composite 下连续
/// 失败按指数退避（[`REBUILD_BACKOFF_BASE`] 起、每次翻倍、[`REBUILD_BACKOFF_CAP`] 封顶），冷却期内的任务开工不再
/// 重建、按上一次的结论继续（[`RoomReferenceRefresh::Deferred`]）；composite 变了（文件真前进了 = 输入变了）立刻
/// 再试，成了就清账。**不是永久跳过**：暂时性故障（文件被别的写者锁着、盘暂时读不到）冷却期一到照样自愈，
/// D12「启动时的暂时性故障不再要重启才能恢复」不变。只在持 [`refresh_lock`] 时读写；进程重启表是空的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RebuildBackoff {
    /// 上一次重建失败时对着的文件版本 composite（探针键 `manifest.key` 那一格的值）。
    pub key: String,
    /// 同一 composite 下连续失败次数（≥ 1）。
    pub failures: u32,
    /// 上一次的失败原因。
    pub last_error: String,
    /// 下一次允许重建的时刻。
    pub retry_at: Instant,
}

/// 第一次失败之后的冷却期。
pub(crate) const REBUILD_BACKOFF_BASE: Duration = Duration::from_secs(30);
/// 冷却期上限——原因一直不消失时，最多每隔这么久再整份重建一次。
pub(crate) const REBUILD_BACKOFF_CAP: Duration = Duration::from_secs(10 * 60);

impl RebuildBackoff {
    /// 第 `failures` 次连续失败之后等多久：`BASE × 2^(failures-1)`，封顶 `CAP`（`0` 当 `1`）。
    pub(crate) fn cooldown(failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(20);
        REBUILD_BACKOFF_BASE
            .checked_mul(1u32 << doublings)
            .unwrap_or(REBUILD_BACKOFF_CAP)
            .min(REBUILD_BACKOFF_CAP)
    }

    /// 对着 `key` 的重建在 `now` 又失败了：同一 composite 累加，换了 composite 从 1 数起。
    pub(crate) fn after_failure(
        previous: Option<&Self>,
        key: &str,
        error: String,
        now: Instant,
    ) -> Self {
        let failures = match previous {
            Some(previous) if previous.key == key => previous.failures.saturating_add(1),
            _ => 1,
        };
        Self {
            key: key.to_string(),
            failures,
            last_error: error,
            retry_at: now + Self::cooldown(failures),
        }
    }

    /// 此刻要对着 `key` 重建，冷却期还剩多久；`None` = 可以重建（composite 变了 / 冷却期已过）。
    pub(crate) fn remaining(&self, key: &str, now: Instant) -> Option<Duration> {
        if self.key != key {
            return None;
        }
        let remaining = self.retry_at.saturating_duration_since(now);
        (!remaining.is_zero()).then_some(remaining)
    }

    /// `/health.room_build.resident.rebuild_backoff` 那一格。
    pub(crate) fn health(&self, now: Instant) -> serde_json::Value {
        serde_json::json!({
            "key": self.key.chars().take(12).collect::<String>(),
            "failures": self.failures,
            "last_error": self.last_error,
            "retry_in_ms": u64::try_from(self.retry_at.saturating_duration_since(now).as_millis())
                .unwrap_or(u64::MAX),
        })
    }
}

fn rebuild_backoff_slot() -> &'static RwLock<Option<RebuildBackoff>> {
    static BACKOFF: OnceLock<RwLock<Option<RebuildBackoff>>> = OnceLock::new();
    BACKOFF.get_or_init(|| RwLock::new(None))
}

/// 开工前对齐的重建退避账；没欠着 = `None`。
pub(crate) fn rebuild_backoff() -> Option<RebuildBackoff> {
    rebuild_backoff_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

fn set_rebuild_backoff(state: Option<RebuildBackoff>) {
    *rebuild_backoff_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = state;
}

/// 任务开工前把常驻房间模型对齐到**此刻的文件版本**（ADR-073 D12）。
///
/// 探针便宜（[`crate::fast_model::room_topology::latest_frozen_sources`]：成员清单 + 每个 DESI
/// 的最新会话 + 令牌，不装 schema、不读拓扑、不读几何），composite 与装好的那份相同就是常路，
/// 零 I/O 之外零成本；变了才整份重建——两层缓存（`room-groups-v2` 磁盘工件 / GroupCache 按文件令牌、
/// `room-input-cache` 面板几何按文件的 `initialization_target_hash`）让没变的文件只付重开校验的钱，
/// 真正重算的只有前进了的那几个文件的拓扑与面板几何。装载在 `lock_spatial_serial` 里整份替换
/// （[`initialize_file_backed_at_startup`]），已开工的任务手里的 `Arc` 不受影响——D1「任务期间不换代」
/// 说的是每个任务自己那份引用。
///
/// 并发的任务开工共用一把 [`refresh_lock`]：第二个到的等第一个重建完，再探一次 composite、多半直接
/// `Unchanged`。重建失败**不**让任务失败：留着旧的那份继续算、生命周期 `Degraded` 记一条
/// `stage=refresh`（[`lifecycle_after_refresh_failure`]）；此前就没建成（启动 `Blocked`）而这次成了，
/// 就是自愈——启动时的暂时性故障不再要重启才能恢复。原因持续时不每个任务都重建一遍：同一 composite 下
/// 连续失败按指数退避（[`RebuildBackoff`]），冷却期内回 `Deferred`、按上一次的结论继续；composite 变了立刻再试。
///
/// 会话口径：文件**最新**（ADR-054 Q1 未钉住 = 最新），不是本任务的 T——任务排队期间文件又前进了的话，
/// 常驻里的面板比本窗几何新一版；下一窗任务追上来即合一。与 ADR-067 D3 当年接受的口径相同。
pub(crate) async fn refresh_before_task() -> RoomReferenceRefresh {
    // `Loading` = 启动段正在建：那份归启动段装，这里不抢着再建一份（任务本来也进不来——worker
    // 排在它之后；即时生成由 `require_room_resident_ready` 挡在门外）。
    if !crate::options::room_membership()
        || matches!(
            lifecycle(),
            ResidentLifecycle::Disabled { .. }
                | ResidentLifecycle::Unsupported { .. }
                | ResidentLifecycle::Loading { .. }
        )
    {
        return RoomReferenceRefresh::NotApplicable;
    }
    let Some(inputs) = ResidentInputs::configured() else {
        return RoomReferenceRefresh::NotApplicable;
    };
    let _serial_refresh = refresh_lock().lock().await;
    // 等锁期间「重新初始化房间模型」可能占了门（Spec 036 S0）：入口那一道查在等锁之前，拿到锁再查一遍。
    // 它正等着这把锁去清理、重新生成、装上新模型——这一趟不抢着按缓存再建一份，也不去改它立的「初始化中」；
    // 本批任务按「模型没就绪」处理，与启动段正在建时一样。
    if matches!(lifecycle(), ResidentLifecycle::Loading { .. }) {
        return RoomReferenceRefresh::NotApplicable;
    }
    let face = crate::options::data_face();
    let installed = resident_rooms()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .for_membership(face);
    let probe = match crate::fast_model::room_topology::latest_frozen_sources().await {
        Ok(frozen) => frozen,
        Err(error) => return refresh_failed(installed.as_deref(), &error),
    };
    let lifecycle_degraded = matches!(lifecycle(), ResidentLifecycle::Degraded { .. });
    let now = Instant::now();
    if let Some(model) = &installed {
        if model.manifest.key == probe.composite {
            let has_problems = !model.problems.is_empty() || lifecycle_degraded;
            // 无缺口直接命中复用；带缺口（如启动期缺 CATA / 缺 DESI，后续外部补齐而 DESI 会话未变）
            // 在建模冷却期（>= 30s）与退避门放行后允许重探自愈，避免连发任务逐笔重扫。
            if !has_problems || !degraded_self_heal_due(model.built_at, &probe.composite, now) {
                crate::fast_model::room_anchor_sync::sync_room_anchors_best_effort(model).await;
                return RoomReferenceRefresh::Unchanged {
                    key: probe.composite,
                };
            }
        }
    }
    // 退避（审核 P3-6）：同一 composite 下上一次重建刚失败、冷却期未到 → 这一轮不重建，按上一次的结论继续。
    // 生命周期与 `last_failure` 已在那一次记过，这里都不再动；composite 变了的话 `remaining` 是 `None`，照常重建。
    let started = Instant::now();
    if let Some(backoff) = rebuild_backoff()
        && let Some(remaining) = backoff.remaining(&probe.composite, started)
    {
        return RoomReferenceRefresh::Deferred {
            key: probe.composite,
            error: backoff.last_error,
            kept_previous: installed.is_some(),
            failures: backoff.failures,
            retry_in_ms: remaining.as_millis(),
        };
    }
    let rebuilt = initialize_file_backed_at_startup(
        ResidentForm::for_face(face),
        inputs.hierarchy,
        &inputs.room_key_words,
        |name| inputs.name_matcher.is_match(name),
        &inputs.mesh_dir,
        RoomLoadPolicy::Reuse,
    )
    .await;
    match rebuilt {
        Ok(outcome) => {
            // 建成了：退避账清掉（下一次失败从 1 数起）。
            set_rebuild_backoff(None);
            crate::fast_model::room_anchor_sync::sync_room_anchors_best_effort(&outcome.model)
                .await;
            let previous_generation = installed.as_ref().map(|model| model.input_version());
            let generation = outcome.model.input_version();
            let generation_changed = previous_generation.as_deref() != Some(generation.as_str());
            let same_key = installed
                .as_ref()
                .is_some_and(|model| model.manifest.key == outcome.model.manifest.key);
            if outcome.model.problems.is_empty() || generation_changed || !same_key {
                note_degraded_probe_settled();
            } else {
                note_degraded_probe_unchanged(&probe.composite, Instant::now());
            }
            // 在册视图之差用 `install()` 顺手算的那一份（对着被换下的那一代算的——与 `installed` 是同一份：
            // 本函数持 `refresh_lock`，启动段的 `Loading` 在入口已挡开），不再对同两份视图算第二遍（P3-7）。
            let diff = outcome.diff;
            let panels = outcome.panels;
            set_lifecycle(lifecycle_for(&outcome.model));
            if generation_changed
                || !same_key
                || lifecycle_degraded != !outcome.model.problems.is_empty()
            {
                record_generation_swap(GenerationSwapReport {
                    form: outcome.form.as_str().to_string(),
                    key: outcome.model.manifest.key.chars().take(12).collect(),
                    diff: diff.as_ref().map(TopologyDiff::summary),
                    touched_panels: diff
                        .as_ref()
                        .map(|diff| diff.touched_panels().len())
                        .unwrap_or_default(),
                    matched_targets: 0,
                    round_targets: 0,
                    guard_fired: false,
                    note: Some("task-start refresh (ADR-073 D12)".to_string()),
                    at: chrono::Local::now().to_rfc3339(),
                });
            }
            RoomReferenceRefresh::Rebuilt {
                previous_key: installed.map(|model| model.manifest.key.clone()),
                key: outcome.model.manifest.key.clone(),
                generation_changed,
                generation,
                previous_generation,
                diff: diff.map(|diff| diff.summary()),
                panels,
                elapsed_ms: started.elapsed().as_millis(),
            }
        }
        Err(error) => {
            // 没建成：记账——同一 composite 累加、冷却期翻倍；下一个任务开工冷却期未到就不再重建。
            let previous = rebuild_backoff();
            set_rebuild_backoff(Some(RebuildBackoff::after_failure(
                previous.as_ref(),
                &probe.composite,
                format!("{error:#}"),
                Instant::now(),
            )));
            refresh_failed(installed.as_deref(), &error)
        }
    }
}

fn refresh_failed(
    installed: Option<&ResidentRoomModel>,
    error: &anyhow::Error,
) -> RoomReferenceRefresh {
    record_failure(format!("{error:#}"));
    match installed {
        Some(previous) => {
            set_lifecycle(lifecycle_after_refresh_failure(
                previous,
                &format!("{error:#}"),
            ));
            RoomReferenceRefresh::Failed {
                error: format!("{error:#}"),
                kept_previous: true,
            }
        }
        None => {
            set_lifecycle(ResidentLifecycle::Blocked {
                problems: vec![format!("{error:#}")],
            });
            RoomReferenceRefresh::Failed {
                error: format!("{error:#}"),
                kept_previous: false,
            }
        }
    }
}

/// 本进程最近一次**换代**的观测（`/health.room_build.resident.last_swap`，主计划 §3 P4）。
///
/// 只有真换了代的那一轮才记——身份键没变是常路，一轮一条会把这一格刷成噪音。`guard_fired`
/// 就是 P4 那条护栏：拓扑变了（diff 非空）而这一轮一块面板目标都没落在 diff 上，说明账本
/// 触发（F-A，`room_structural_trigger.rs`）漏了这一形状。护栏只出声、不标脏（§3 P4 落地记）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct GenerationSwapReport {
    pub form: String,
    /// 换到的那份模型的身份键（截断给人看）。
    pub key: String,
    /// [`TopologyDiff::summary`]；第一代没有上一代可比时是 `None`。
    pub diff: Option<String>,
    /// diff 碰到的面板数（[`TopologyDiff::touched_panels`]）。
    pub touched_panels: usize,
    /// 本轮 drain 载到的面板任务里，落在 diff 上的块数。
    pub matched_targets: usize,
    /// 本轮 drain 载到的面板任务总数。
    pub round_targets: usize,
    pub guard_fired: bool,
    /// 护栏那一句；或者判不了时的原因（面板页满了，后面还有页）。
    pub note: Option<String>,
    pub at: String,
}

fn generation_swap_slot() -> &'static RwLock<Option<GenerationSwapReport>> {
    static SWAP: OnceLock<RwLock<Option<GenerationSwapReport>>> = OnceLock::new();
    SWAP.get_or_init(|| RwLock::new(None))
}

/// 本进程最近一次换代的观测；还没换过代就是 `None`。
pub(crate) fn last_generation_swap() -> Option<GenerationSwapReport> {
    generation_swap_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

pub(crate) fn record_generation_swap(report: GenerationSwapReport) {
    *generation_swap_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(report);
}

/// `/health.room_build.resident`（Q20 (a)）：启动结局 + 每一路当前模型的统计，无几何的在册面板
/// 按库点名，并标出哪些库在监听限定域之外。`is_watched` 由调用方按 `watch_scope` 给——本模块
/// 只给数，不认识限定域。P4 之后多一格 `last_swap`（最近一次换代的 diff 摘要 + 护栏响没响）。
pub(crate) fn resident_health(is_watched: impl Fn(u32) -> bool) -> serde_json::Value {
    let rooms = resident_rooms()
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    let stats = rooms.stats();
    let active = rooms
        .for_membership(crate::options::data_face())
        .map(|model| model.stats());
    // 当前这一份模型是怎么装出来的（Spec 036）：没有模型、或模型不是从文件装的，就是 `None`。
    let load = rooms
        .for_membership(crate::options::data_face())
        .and_then(|model| model.load_summary());
    let swap_ledger = rooms.swap_ledger_health(Instant::now());
    drop(rooms);
    let startup = startup_report();
    let mut health = resident_health_from(
        startup.as_ref(),
        last_generation_swap().as_ref(),
        &stats,
        is_watched,
    );
    if let (Some(target), Ok(serde_json::Value::Object(state))) =
        (health.as_object_mut(), serde_json::to_value(lifecycle()))
    {
        target.extend(state);
        target.insert(
            "enabled".to_string(),
            serde_json::json!(!matches!(lifecycle(), ResidentLifecycle::Disabled { .. })),
        );
        // MDB 覆盖判定（完成定义 #1 的观测面）：期望集来自启动那一次枚举（§2.1 只探
        // 一次），已装集来自当前代的来源会话；差集就是「哪个库还没进当前代」。
        let expected = active
            .as_ref()
            .map(|stat| stat.expected_dbnums.clone())
            .or_else(|| {
                startup
                    .as_ref()
                    .map(|report| report.expected_dbnums.clone())
            })
            .unwrap_or_default();
        let loaded: Vec<u32> = active
            .as_ref()
            .map(|stat| stat.source_sessions.keys().copied().collect())
            .unwrap_or_default();
        let missing: Vec<u32> = expected
            .iter()
            .filter(|dbnum| !loaded.contains(dbnum))
            .copied()
            .collect();
        target.insert(
            "mdb_dbnums_expected".to_string(),
            serde_json::json!(expected),
        );
        target.insert("mdb_dbnums_loaded".to_string(), serde_json::json!(loaded));
        target.insert("mdb_dbnums_missing".to_string(), serde_json::json!(missing));
        target.insert(
            "startup_duration_ms".to_string(),
            serde_json::json!(startup.as_ref().and_then(|report| report.duration_ms)),
        );
        target.insert(
            "last_failure".to_string(),
            serde_json::json!(last_failure()),
        );
        // 开工前对齐的重建退避账（审核 P3-6）：欠着时给出对着哪一版文件、连续败了几次、还有多久再试。
        target.insert(
            "rebuild_backoff".to_string(),
            rebuild_backoff().map_or(serde_json::Value::Null, |backoff| {
                backoff.health(Instant::now())
            }),
        );
        // 换代段账本（审核 M1）：本进程记下的每一段 `from → to`（面板动了什么），定向准入沿它接段。
        target.insert("swap_ledger".to_string(), swap_ledger);
        // 构建进度（「重新生成房间」那一屏与启动首建的数据源）：`Loading` 期间实时前进，
        // 翻篇后留最后一帧；`edge-recompute` 段在 `Ready` 下跑，只有这里看得见它在哪。
        target.insert(
            "progress".to_string(),
            serde_json::to_value(progress()).unwrap_or(serde_json::Value::Null),
        );
        // 认定漏斗、现行规则、装载计数（Spec 036 FR-042）：拿不到就是 null，不填 0。
        for (name, value) in crate::fast_model::room_load::health_fields(load.as_ref()) {
            target.insert(name.to_string(), value);
        }
        let room_record = last_room_update_record();
        target.insert(
            "room_updated_at".to_string(),
            serde_json::json!(room_record.as_ref().map(|r| r.room_updated_at.as_str())),
        );
        target.insert(
            "room_update_record".to_string(),
            serde_json::to_value(room_record).unwrap_or(serde_json::Value::Null),
        );
        if let Some(stat) = active {
            target.insert("rooms".to_string(), serde_json::json!(stat.rooms));
            target.insert(
                "registered_panels".to_string(),
                serde_json::json!(stat.registered_panels),
            );
            target.insert(
                "panels_ready".to_string(),
                serde_json::json!(stat.panels_with_geometry),
            );
            target.insert(
                "missing_panels".to_string(),
                serde_json::json!(stat.missing_panels),
            );
            target.insert(
                "missing_dbnums".to_string(),
                serde_json::json!(stat.missing_dbnums),
            );
            target.insert(
                "mesh_keys_expected".to_string(),
                serde_json::json!(stat.mesh_keys_expected),
            );
            target.insert(
                "mesh_keys_warmed".to_string(),
                serde_json::json!(stat.mesh_keys_warmed),
            );
            target.insert(
                "mesh_warm_failed".to_string(),
                serde_json::json!(stat.mesh_warm_failed),
            );
            target.insert("mesh_bytes".to_string(), serde_json::json!(stat.mesh_bytes));
            target.insert(
                "topology_digest".to_string(),
                serde_json::json!(stat.digest),
            );
            target.insert(
                "geometry_digest".to_string(),
                serde_json::json!(stat.geometry_digest),
            );
            target.insert(
                "source_sessions".to_string(),
                serde_json::json!(stat.source_sessions),
            );
        }
    }
    health
}

/// [`resident_health`] 的纯函数半截，测试直接喂。
pub(crate) fn resident_health_from(
    startup: Option<&StartupInitReport>,
    last_swap: Option<&GenerationSwapReport>,
    stats: &[ResidentStats],
    is_watched: impl Fn(u32) -> bool,
) -> serde_json::Value {
    let mut unwatched_missing: BTreeMap<u32, usize> = BTreeMap::new();
    let models: Vec<serde_json::Value> = stats
        .iter()
        .map(|stat| {
            let missing_geometry: Vec<serde_json::Value> = stat
                .missing_panels_by_dbnum
                .iter()
                .map(|(dbnum, panels)| {
                    let watched = is_watched(*dbnum);
                    if !watched {
                        *unwatched_missing.entry(*dbnum).or_insert(0) += panels;
                    }
                    serde_json::json!({
                        "dbnum": dbnum,
                        "panels": panels,
                        "watched": watched,
                    })
                })
                .collect();
            serde_json::json!({
                "form": stat.form,
                "key": stat.key,
                "digest": stat.digest,
                "rooms": stat.rooms,
                "registered_panels": stat.registered_panels,
                "panels_with_geometry": stat.panels_with_geometry,
                "missing_panels": stat.missing_panels,
                "missing_geometry": missing_geometry,
                "unusable_panels": stat.unusable_panels,
                "missing_dbnums": stat.missing_dbnums,
                "problems": stat.problems,
                "meshes_cached": stat.meshes_cached,
                "mesh_keys_expected": stat.mesh_keys_expected,
                "mesh_keys_warmed": stat.mesh_keys_warmed,
                "mesh_warm_failed": stat.mesh_warm_failed,
                "mesh_bytes": stat.mesh_bytes,
            })
        })
        .collect();
    let notice = (!unwatched_missing.is_empty()).then(|| {
        format!(
            "{} 块在册面板无几何，来自未监听的库 [{}]（watch_dbnums 之外：拓扑在册、不算归属、\
             存量边受保护、面板仍进排除集）",
            unwatched_missing.values().sum::<usize>(),
            unwatched_missing
                .keys()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )
    });
    serde_json::json!({
        "startup": startup,
        "last_swap": last_swap,
        "models": models,
        "unwatched_missing_geometry_notice": notice,
    })
}

#[derive(Debug, Clone)]
struct DegradedProbeCooldown {
    key: String,
    attempts: u32,
    retry_at: Instant,
}

fn degraded_probe_slot() -> &'static RwLock<Option<DegradedProbeCooldown>> {
    static PROBE: OnceLock<RwLock<Option<DegradedProbeCooldown>>> = OnceLock::new();
    PROBE.get_or_init(|| RwLock::new(None))
}

fn degraded_self_heal_due(built_at: Instant, key: &str, now: Instant) -> bool {
    if now.saturating_duration_since(built_at) < REBUILD_BACKOFF_BASE {
        return false;
    }
    let guard = degraded_probe_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    match guard.as_ref() {
        Some(cooldown) if cooldown.key == key => now >= cooldown.retry_at,
        _ => true,
    }
}

fn note_degraded_probe_settled() {
    *degraded_probe_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner) = None;
}

fn note_degraded_probe_unchanged(key: &str, now: Instant) {
    let mut slot = degraded_probe_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    let attempts = match slot.as_ref() {
        Some(prev) if prev.key == key => prev.attempts.saturating_add(1),
        _ => 1,
    };
    *slot = Some(DegradedProbeCooldown {
        key: key.to_string(),
        attempts,
        retry_at: now + RebuildBackoff::cooldown(attempts),
    });
}

#[cfg(test)]
pub(crate) struct TestLifecycleScope {
    restore: ResidentLifecycle,
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl TestLifecycleScope {
    pub(crate) fn enter() -> Self {
        static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
        let guard = LOCK
            .get_or_init(|| std::sync::Mutex::new(()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Self {
            restore: lifecycle(),
            _guard: guard,
        }
    }

    pub(crate) fn set(&self, state: ResidentLifecycle) {
        set_lifecycle(state);
    }
}

#[cfg(test)]
impl Drop for TestLifecycleScope {
    fn drop(&mut self) {
        set_lifecycle(self.restore.clone());
    }
}

#[cfg(test)]
#[path = "room_rebuild_regression_tests.rs"]
mod room_rebuild_regression_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::room_model::match_room_name_hd;
    use aios_core::RefU64;
    use bevy_transform::components::Transform;
    use glam::Vec3;
    use parry3d::math::Point;

    /// Real AMS /ALL source read, with no SurrealDB initialization. Keep this
    /// isolated from the regular suite and give it a private meshes directory.
    #[tokio::test]
    #[ignore = "requires AMS source files and an isolated DB_OPTION_FILE"]
    async fn ams_all_room_preload_without_database() -> anyhow::Result<()> {
        let option = aios_core::get_db_option();
        anyhow::ensure!(
            option.project_name == "AvevaMarineSample"
                && option.mdb_name.trim_start_matches('/') == "ALL",
            "this measurement requires AMS /ALL"
        );
        let started = Instant::now();
        let mut model = load_latest(
            RoomHierarchy::configured().context("room hierarchy")?,
            &option.get_room_key_word(),
            crate::fast_model::room_model::configured_match_room_fn(),
            Arc::<MeshCache>::default(),
        )
        .await?;
        let load_ms = started.elapsed().as_millis();
        warm_for_install(&mut model, &crate::options::meshes_dir_for(option)).await?;
        let stats = model.stats();
        // 装载计数、认定漏斗、现行规则（Spec 036）：与 `/health` 那三格是同一份渲染。
        let load = model
            .load_summary()
            .context("a file-backed model carries its load report")?;
        let report = serde_json::json!({
            "project": option.project_name, "mdb": option.mdb_name,
            "dbnums": model.expected_dbnums, "rooms": stats.rooms,
            "registered_panels": stats.registered_panels,
            "panels_ready": stats.panels_with_geometry,
            "missing_panels": stats.missing_panels,
            "preload_ms": load_ms, "total_ms": started.elapsed().as_millis(),
            "mesh_bytes": stats.mesh_bytes, "input_version": model.input_version(),
            "funnel": load.funnel_json(), "rule": load.rule_json(), "load": load.load_json()
        });
        println!("AMS_ROOM_PRELOAD {}", report);
        anyhow::ensure!(
            load.panels.registered == stats.registered_panels
                && load.panels.from_cache + load.panels.regenerated == stats.panels_with_geometry
                && load.funnel.compliant == stats.rooms,
            "load counts disagree with the model they describe: {load:?}"
        );
        if let Some(path) = std::env::var_os("AMS_ROOM_TIMING_REPORT") {
            std::fs::write(path, serde_json::to_vec_pretty(&report)?)?;
        }
        anyhow::ensure!(
            stats.rooms > 0 && stats.registered_panels > 0,
            "AMS rooms missing"
        );
        anyhow::ensure!(stats.missing_panels == 0, "AMS room panels incomplete");
        Ok(())
    }

    /// Spec 036 T310（SC-001「脏缓存 = 空缓存」、SC-002）。真实 AMS /ALL 文件、不连库。
    ///
    /// **会删光并重写 `<meshes_dir>/room-input-cache`**，所以只在私有网格目录上跑：环境变量
    /// `AMS_ROOM_PRIVATE_MESHES_DIR` 必须正好指着配置解析出来的那个网格目录，否则不动手。
    ///
    /// 1. 空的缓存目录装一遍，留作对照；这一遍把盘上工件写全。
    /// 2. 把工件改脏——走生产的写入口，校验和是对的、读得进来：一个库的分组工件少一间在册房间；一块面板的
    ///    几何整体挪了位置（块数不变、内容是错的）；另一块面板的几何行被抹光。再放一个不属于任何键的旧文件。
    /// 3. 对照组：按「读缓存」装一遍，脏内容确实进了模型。没有这一步，第 4 步的「相同」什么也说明不了。
    /// 4. 「全部重新生成」对着这份脏缓存装（盘上不清，进程内分组缓存里也留着第 3 步读进来的脏分组）：拓扑摘要、
    ///    几何摘要、房间数、面板数与第 1 步相同，两处读缓存计数都是 0，三份脏工件被本次的结果盖掉。
    /// 5. 再改脏一遍，按重新初始化的顺序走「清盘上缓存 → 全部重新生成」：结果仍与第 1 步相同；缓存目录里没有
    ///    早于本次开始的文件，文件名集合与第 1 步写出来的一样；重新生成数 = 在册 − 无几何 − 失败。
    #[tokio::test]
    #[ignore = "real AMS /ALL files; wipes and rewrites <meshes>/room-input-cache: isolated DB_OPTION_FILE + AMS_ROOM_PRIVATE_MESHES_DIR required"]
    async fn ams_regenerate_from_a_dirty_cache_equals_a_load_from_an_empty_one()
    -> anyhow::Result<()> {
        use crate::fast_model::model_artifact;
        use crate::fast_model::model_memory_store::ProjectionCommit;
        use crate::fast_model::room_reinit::{ROOM_INPUT_CACHE_DIR, clear_room_input_cache};
        use crate::fast_model::room_topology::clear_group_cache;

        /// 一次装载里要比的东西。
        #[derive(Debug, Clone, PartialEq, Eq)]
        struct Shape {
            topology_digest: String,
            geometry_digest: String,
            input_version: String,
            rooms: usize,
            registered_panels: usize,
            panels_with_geometry: usize,
        }

        async fn load_with(
            policy: RoomLoadPolicy,
        ) -> anyhow::Result<(ResidentRoomModel, Shape, RoomLoadSummary)> {
            let option = aios_core::get_db_option();
            let started = Instant::now();
            let mut model = load_file_backed(
                ResidentForm::Latest,
                RoomHierarchy::configured().context("room hierarchy")?,
                &option.get_room_key_word(),
                crate::fast_model::room_model::configured_match_room_fn(),
                Arc::<MeshCache>::default(),
                policy,
            )
            .await?;
            warm_for_install(&mut model, &crate::options::meshes_dir()).await?;
            let stats = model.stats();
            let load = model
                .load_summary()
                .context("a file-backed model carries its load report")?;
            let shape = Shape {
                topology_digest: stats.digest,
                geometry_digest: stats.geometry_digest,
                input_version: model.input_version(),
                rooms: stats.rooms,
                registered_panels: stats.registered_panels,
                panels_with_geometry: stats.panels_with_geometry,
            };
            println!(
                "AMS_ROOM_DIRTY_CACHE_LOAD policy={} elapsed_ms={} rooms={} panels={} with_geometry={} load={}",
                policy.as_str(),
                started.elapsed().as_millis(),
                shape.rooms,
                shape.registered_panels,
                shape.panels_with_geometry,
                load.load_json()
            );
            Ok((model, shape, load))
        }

        async fn clear_cache() -> anyhow::Result<u64> {
            clear_room_input_cache()
                .await
                .map_err(|error| anyhow::anyhow!("清盘上的房间输入缓存失败: {error}"))
        }

        /// 缓存目录里的全部文件（相对路径）。
        fn cache_files(root: &Path) -> anyhow::Result<BTreeSet<String>> {
            fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) -> anyhow::Result<()> {
                for entry in std::fs::read_dir(dir)? {
                    let entry = entry?;
                    let path = entry.path();
                    if entry.file_type()?.is_dir() {
                        walk(root, &path, out)?;
                    } else {
                        out.insert(path.strip_prefix(root)?.to_string_lossy().into_owned());
                    }
                }
                Ok(())
            }
            let mut out = BTreeSet::new();
            if root.is_dir() {
                walk(root, root, &mut out)?;
            }
            Ok(out)
        }

        /// 每份工件的键：信封的 `input` 一格。不是工件的文件（没有这一格）不在里面。
        fn artifact_keys(cache: &Path) -> anyhow::Result<Vec<String>> {
            let mut keys = Vec::new();
            for name in cache_files(cache)? {
                let bytes = std::fs::read(cache.join(&name))?;
                let Ok(envelope) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                    continue;
                };
                if let Some(key) = envelope["input"].as_str() {
                    keys.push(key.to_string());
                }
            }
            keys.sort();
            Ok(keys)
        }

        /// 改脏了什么，以及改之前各是什么样（用来验「被本次的结果盖掉了」）。
        struct Dirt {
            group_key: String,
            dropped_room: RoomGroup,
            clean_groups: Vec<RoomGroup>,
            moved_panel: RefnoEnum,
            emptied_panel: RefnoEnum,
            clean_commits: BTreeMap<String, ProjectionCommit>,
            stale_file: PathBuf,
        }

        /// 把一块面板名下的工件（版本键与内容签名键各一份）改掉，改之前的样子记进 `clean_commits`。
        fn tamper(
            cache: &Path,
            keys: &[String],
            panel: RefnoEnum,
            clean_commits: &mut BTreeMap<String, ProjectionCommit>,
            edit: &dyn Fn(&mut ProjectionCommit),
        ) -> anyhow::Result<()> {
            let root = crate::fast_model::e3d_model_service::parse_refno(&panel.to_string())?;
            let prefix = format!("root:{root}:");
            let mut touched = 0;
            for key in keys.iter().filter(|key| key.starts_with(&prefix)) {
                let mut commit: ProjectionCommit = model_artifact::load_value(cache, key)
                    .with_context(|| format!("panel artifact {key} reads back"))?;
                anyhow::ensure!(
                    !commit.upserts.is_empty(),
                    "panel {panel} has geometry in the model but none in its artifact"
                );
                clean_commits.insert(key.clone(), commit.clone());
                edit(&mut commit);
                model_artifact::store_value(cache, key, &commit)?;
                touched += 1;
            }
            anyhow::ensure!(touched > 0, "panel {panel} has no artifact");
            Ok(())
        }

        fn make_dirty(cache: &Path, clean: &ResidentRoomModel) -> anyhow::Result<Dirt> {
            let keys = artifact_keys(cache)?;
            let registered: BTreeSet<RefnoEnum> =
                clean.map.rooms.iter().map(|room| room.room).collect();

            let mut dropped = None;
            for key in keys.iter().filter(|key| key.starts_with("room-groups-v2:")) {
                let clean_groups: Vec<RoomGroup> = model_artifact::load_value(cache, key)
                    .with_context(|| format!("group artifact {key} reads back"))?;
                let Some(at) = clean_groups
                    .iter()
                    .position(|group| registered.contains(&group.room))
                else {
                    continue;
                };
                let mut dirty = clean_groups.clone();
                let room = dirty.remove(at);
                model_artifact::store_value(cache, key, &dirty)?;
                dropped = Some((key.clone(), room, clean_groups));
                break;
            }
            let (group_key, dropped_room, clean_groups) =
                dropped.context("no group artifact holds a registered room")?;

            let mut victims = clean
                .panels
                .keys()
                .copied()
                .filter(|panel| !dropped_room.panels.contains(panel));
            let moved_panel = victims.next().context("a panel with geometry to move")?;
            let emptied_panel = victims
                .next()
                .context("another panel with geometry to empty")?;

            let mut clean_commits = BTreeMap::new();
            tamper(
                cache,
                &keys,
                moved_panel,
                &mut clean_commits,
                &|commit: &mut ProjectionCommit| {
                    for row in &mut commit.upserts {
                        row.world_transform.w_axis.x += 1000.0;
                        row.world_bounds[0][0] += 1000.0;
                        row.world_bounds[1][0] += 1000.0;
                    }
                },
            )?;
            tamper(
                cache,
                &keys,
                emptied_panel,
                &mut clean_commits,
                &|commit: &mut ProjectionCommit| commit.upserts.clear(),
            )?;

            let stale_file = cache.join("stale-from-an-earlier-run.json");
            std::fs::write(&stale_file, b"{\"left\":\"behind\"}")?;
            Ok(Dirt {
                group_key,
                dropped_room,
                clean_groups,
                moved_panel,
                emptied_panel,
                clean_commits,
                stale_file,
            })
        }

        /// 三份脏工件都被本次的结果盖掉了：内容与改脏之前相同。
        fn assert_healed(cache: &Path, dirt: &Dirt) -> anyhow::Result<()> {
            let by_room = |groups: &[RoomGroup]| {
                let mut sorted = groups.to_vec();
                sorted.sort_by_key(|group| group.room);
                sorted
            };
            let groups: Vec<RoomGroup> = model_artifact::load_value(cache, &dirt.group_key)
                .context("the group artifact reads back")?;
            anyhow::ensure!(
                by_room(&groups) == by_room(&dirt.clean_groups),
                "分组工件没有被本次的结果盖掉：现在 {} 组，改脏之前 {} 组",
                groups.len(),
                dirt.clean_groups.len()
            );
            let by_record = |commit: &ProjectionCommit| {
                let mut rows = commit.upserts.clone();
                rows.sort_by(|left, right| left.record_id.cmp(&right.record_id));
                rows
            };
            for (key, clean) in &dirt.clean_commits {
                let commit: ProjectionCommit = model_artifact::load_value(cache, key)
                    .with_context(|| format!("panel artifact {key} reads back"))?;
                anyhow::ensure!(
                    by_record(&commit) == by_record(clean),
                    "面板工件没有被本次的结果盖掉：{key}"
                );
            }
            Ok(())
        }

        let option = aios_core::get_db_option();
        anyhow::ensure!(
            option.project_name == "AvevaMarineSample"
                && option.mdb_name.trim_start_matches('/') == "ALL",
            "this measurement requires AMS /ALL"
        );
        let meshes_dir = crate::options::meshes_dir();
        let confirmed = std::env::var_os("AMS_ROOM_PRIVATE_MESHES_DIR").context(
            "AMS_ROOM_PRIVATE_MESHES_DIR 未设置：这条用例会删光并重写 room-input-cache，只许在私有网格目录上跑",
        )?;
        anyhow::ensure!(
            std::fs::canonicalize(&confirmed)? == std::fs::canonicalize(&meshes_dir)?,
            "AMS_ROOM_PRIVATE_MESHES_DIR（{}）不是配置解析出来的网格目录（{}）",
            Path::new(&confirmed).display(),
            meshes_dir.display()
        );
        let cache = meshes_dir.join(ROOM_INPUT_CACHE_DIR);

        // 1. 空的缓存目录装一遍。
        clear_cache().await?;
        clear_group_cache();
        let (clean_model, clean, clean_load) = load_with(RoomLoadPolicy::Reuse).await?;
        anyhow::ensure!(
            clean.rooms > 0 && clean.registered_panels > 0,
            "AMS rooms missing"
        );
        anyhow::ensure!(
            clean_load.groups.from_cache == 0 && clean_load.panels.from_cache == 0,
            "空缓存那一遍不该读到任何缓存: {clean_load:?}"
        );
        let design_files = clean_load.groups.rescanned;
        let clean_files = cache_files(&cache)?;

        // 2. 改脏。
        let dirt = make_dirty(&cache, &clean_model)?;
        println!(
            "AMS_ROOM_DIRTY_CACHE_DIRT dropped_room={} moved_panel={} emptied_panel={} artifacts={}",
            dirt.dropped_room.name,
            dirt.moved_panel,
            dirt.emptied_panel,
            clean_files.len()
        );

        // 3. 对照组：读缓存，脏内容进了模型。
        clear_group_cache();
        let (control_model, control, control_load) = load_with(RoomLoadPolicy::Reuse).await?;
        anyhow::ensure!(
            control_load.groups.from_cache == design_files
                && control_load.groups.rescanned == 0
                && control_load.panels.regenerated == 0,
            "对照组应当全部读缓存: {control_load:?}"
        );
        let dropped = dirt.dropped_room.room;
        let control_rooms = &control_model.map.rooms;
        anyhow::ensure!(
            control.rooms + 1 == clean.rooms
                && !control_rooms.iter().any(|room| room.room == dropped)
                && control.topology_digest != clean.topology_digest,
            "少一间房的分组工件没有被读进来，这条用例证明不了什么:\n  clean={clean:?}\n  control={control:?}"
        );
        let moved_clean = &clean_model.panels[&dirt.moved_panel].insts;
        let moved_control = control_model
            .panels
            .get(&dirt.moved_panel)
            .map(|panel| &panel.insts)
            .context("the moved panel still has geometry in the control load")?;
        anyhow::ensure!(
            moved_control.len() == moved_clean.len() && moved_control != moved_clean,
            "挪了位置的面板几何没有被读进来，这条用例证明不了什么: {}",
            dirt.moved_panel
        );
        anyhow::ensure!(
            !control_model.panels.contains_key(&dirt.emptied_panel)
                && control_model.missing_panels.contains(&dirt.emptied_panel),
            "抹光几何行的面板工件没有被读进来，这条用例证明不了什么: {}",
            dirt.emptied_panel
        );
        anyhow::ensure!(
            control.geometry_digest != clean.geometry_digest,
            "脏的面板工件没有改变几何摘要"
        );

        // 4. 全部重新生成，盘上不清；进程内分组缓存里是第 3 步读进来的脏分组。
        let (_, regenerated, regenerated_load) = load_with(RoomLoadPolicy::Regenerate).await?;
        anyhow::ensure!(
            regenerated == clean,
            "脏缓存上的全部重新生成与空缓存装出来的不一样:\n  clean={clean:?}\n  regenerated={regenerated:?}"
        );
        anyhow::ensure!(
            regenerated_load.policy == RoomLoadPolicy::Regenerate
                && regenerated_load.groups == clean_load.groups
                && regenerated_load.funnel == clean_load.funnel
                && regenerated_load.panels == clean_load.panels,
            "全部重新生成的装载计数应与空缓存那一遍逐格相同（两处读缓存都是 0）:\n  clean={clean_load:?}\n  regenerated={regenerated_load:?}"
        );
        assert_healed(&cache, &dirt)?;
        anyhow::ensure!(
            dirt.stale_file.is_file(),
            "装载不删缓存目录里的文件——那是清盘上缓存那一步的事"
        );

        // 5. 再改脏，按重新初始化的顺序：清盘上缓存 → 全部重新生成。
        let dirt = make_dirty(&cache, &clean_model)?;
        let before_clear = cache_files(&cache)?.len() as u64;
        // 文件时间戳比 `SystemTime::now()` 粗（一个时钟节拍）：前后各让开 50 毫秒，先后才分得清。
        tokio::time::sleep(Duration::from_millis(50)).await;
        let run_started = std::time::SystemTime::now();
        tokio::time::sleep(Duration::from_millis(50)).await;
        let cleared = clear_cache().await?;
        anyhow::ensure!(
            cleared == before_clear && cache.is_dir() && cache_files(&cache)?.is_empty(),
            "清盘上缓存应当删光 {before_clear} 个文件并留着目录，实际删了 {cleared} 个"
        );
        let (_, reinit, reinit_load) = load_with(RoomLoadPolicy::Regenerate).await?;
        anyhow::ensure!(
            reinit == clean,
            "清盘上缓存再全部重新生成，与空缓存装出来的不一样:\n  clean={clean:?}\n  reinit={reinit:?}"
        );
        anyhow::ensure!(
            reinit_load.groups.from_cache == 0
                && reinit_load.panels.from_cache == 0
                && reinit_load.panels.regenerated
                    == reinit_load.panels.registered
                        - reinit_load.panels.without_geometry
                        - reinit_load.panels.failed
                && reinit_load.panels == clean_load.panels,
            "读缓存计数应为 0，重新生成数 = 在册 − 无几何 − 失败: {reinit_load:?}"
        );
        let after = cache_files(&cache)?;
        anyhow::ensure!(
            after == clean_files,
            "做完后的缓存目录与空缓存装出来的不是同一批文件：多出 {:?}，少了 {:?}",
            after.difference(&clean_files).take(5).collect::<Vec<_>>(),
            clean_files.difference(&after).take(5).collect::<Vec<_>>()
        );
        for name in &after {
            let modified = std::fs::metadata(cache.join(name))?.modified()?;
            anyhow::ensure!(
                modified >= run_started,
                "缓存目录里有早于本次开始的文件: {name}"
            );
        }
        assert_healed(&cache, &dirt)?;

        println!(
            "AMS_ROOM_DIRTY_CACHE_RESULT {}",
            serde_json::json!({
                "rooms": clean.rooms,
                "registered_panels": clean.registered_panels,
                "panels_with_geometry": clean.panels_with_geometry,
                "topology_digest": clean.topology_digest,
                "geometry_digest": clean.geometry_digest,
                "design_files": design_files,
                "cache_files": clean_files.len(),
                "empty_cache": clean_load.load_json(),
                "control_reads_dirt": {
                    "rooms": control.rooms,
                    "panels_with_geometry": control.panels_with_geometry,
                    "load": control_load.load_json(),
                },
                "regenerate_over_dirt": regenerated_load.load_json(),
                "clear_then_regenerate": reinit_load.load_json(),
                "cleared_files": cleared,
            })
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "measures all AMS DESI model generation and rooms from real files"]
    async fn ams_all_desi_models_and_rooms_without_database() -> anyhow::Result<()> {
        measure_ams_memory_rooms(None, false).await
    }

    #[tokio::test]
    #[ignore = "real AMS cached model output: vertex optimization edge parity"]
    async fn ams_cached_room_vertex_optimization_parity() -> anyhow::Result<()> {
        measure_ams_memory_rooms(Some(1112), true).await
    }

    #[tokio::test]
    #[ignore = "real AMS 8000 model and room calculation parity; isolated DB_OPTION_FILE required"]
    async fn ams_8000_models_and_rooms_without_database() -> anyhow::Result<()> {
        measure_ams_memory_rooms(Some(8000), true).await
    }

    /// ADR-073 D12 / 源码钉 16 (c) 的真文件版：装一份键对不上此刻文件版本的「陈旧」模型，第一次任务
    /// 开工前对齐必须从真 AMS /ALL 文件整份重建并装上（`Rebuilt`，代号换成真值、生命周期 `Ready`、
    /// `last_swap.note = task-start refresh`）；紧接着第二次对齐 composite 已相同 → `Unchanged`、零重建。
    /// 只读文件、不连库。跑法：`cargo test --lib -- --ignored --exact <本用例> --nocapture`。
    #[tokio::test]
    #[ignore = "real AMS /ALL files: task-start refresh rebuilds the resident from a stale key, then reuses it"]
    async fn ams_task_start_refresh_rebuilds_from_a_stale_key_and_then_reuses_the_generation()
    -> anyhow::Result<()> {
        let option = aios_core::get_db_option();
        anyhow::ensure!(
            option.project_name == "AvevaMarineSample"
                && option.mdb_name.trim_start_matches('/') == "ALL",
            "requires AMS /ALL"
        );
        let _on = crate::options::RoomMembershipOverride::set(true);
        let restore = lifecycle();
        let stale = model_of(groups(), vec![], Arc::default());
        let stale_key = stale.manifest.key.clone();
        {
            let _serial = crate::fast_model::spatial_state::lock_spatial_serial().await;
            resident_rooms()
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .install(stale);
        }
        set_lifecycle(ResidentLifecycle::Ready {
            generation: "stale".into(),
            completed_at: String::new(),
        });

        let started = Instant::now();
        let first = refresh_before_task().await;
        let first_ms = started.elapsed().as_millis();
        let RoomReferenceRefresh::Rebuilt {
            previous_key,
            key,
            generation_changed,
            ..
        } = &first
        else {
            set_lifecycle(restore);
            anyhow::bail!("键对不上就该重建，却回了 {first:?}");
        };
        anyhow::ensure!(
            previous_key.as_deref() == Some(stale_key.as_str()),
            "{first:?}"
        );
        anyhow::ensure!(key != &stale_key && *generation_changed, "{first:?}");
        let current = current_for_calculation()?;
        let stats = current.stats();
        anyhow::ensure!(
            stats.rooms > 0 && stats.registered_panels > 0 && stats.missing_panels == 0,
            "重建后的模型该是真 AMS：{stats:?}"
        );
        anyhow::ensure!(
            matches!(lifecycle(), ResidentLifecycle::Ready { .. }),
            "{:?}",
            lifecycle()
        );
        let swap = last_generation_swap().context("重建要记一次换代观测")?;
        anyhow::ensure!(
            swap.note.as_deref() == Some("task-start refresh (ADR-073 D12)"),
            "{swap:?}"
        );

        let again = Instant::now();
        let second = refresh_before_task().await;
        let second_ms = again.elapsed().as_millis();
        anyhow::ensure!(
            matches!(&second, RoomReferenceRefresh::Unchanged { key: same } if same == key),
            "composite 相同就该复用，却回了 {second:?}"
        );
        println!(
            "AMS_ROOM_REFRESH {}",
            serde_json::json!({
                "rebuilt_ms": first_ms, "probe_only_ms": second_ms,
                "rooms": stats.rooms, "registered_panels": stats.registered_panels,
                "missing_panels": stats.missing_panels, "generation": current.input_version(),
                "diff": swap.diff,
            })
        );
        set_lifecycle(restore);
        Ok(())
    }

    /// ADR-073 D8 / 源码钉 14 (b) 的真文件版：MDB 声明了、搜索根里却没有文件的那个 DESI（环境变量
    /// `AMS_ROOM_EXPECT_MISSING_DESI`，例如把 SCB 目录从搜索根里拿掉后的 6003）→ 探针把它点进
    /// `missing_design`、冻结源里没有它；常驻模型**照样建起来**（`load_latest` 不再 Err）、缺口进
    /// `problems`、生命周期 `Degraded`、计算器照冻、`ensure_ready` 放行。跑法：`DB_OPTION_FILE` 指向一份
    /// `project_path` 缺那个项目目录的配置，`AMS_ROOM_EXPECT_MISSING_DESI=6003`。
    #[tokio::test]
    #[ignore = "real AMS files with one DESI project removed from the search root; needs DB_OPTION_FILE + AMS_ROOM_EXPECT_MISSING_DESI"]
    async fn ams_missing_desi_degrades_the_room_reference_instead_of_blocking_it()
    -> anyhow::Result<()> {
        use crate::fast_model::room_model::MemoryRoomCalculator;
        let option = aios_core::get_db_option();
        anyhow::ensure!(
            option.project_name == "AvevaMarineSample"
                && option.mdb_name.trim_start_matches('/') == "ALL",
            "requires AMS /ALL"
        );
        let expected: u32 = std::env::var("AMS_ROOM_EXPECT_MISSING_DESI")
            .context("AMS_ROOM_EXPECT_MISSING_DESI=<dbnum>")?
            .trim()
            .parse()?;
        let frozen = crate::fast_model::room_topology::latest_frozen_sources().await?;
        anyhow::ensure!(
            frozen
                .missing_design
                .iter()
                .any(|(dbnum, _)| *dbnum == expected),
            "探针要把缺文件的 DESI 点进 missing_design: {:?}",
            frozen.missing_design
        );
        anyhow::ensure!(
            !frozen
                .sources
                .iter()
                .any(|source| source.dbnum() as u32 == expected),
            "缺文件的 DESI 不在冻结源里"
        );
        let started = Instant::now();
        let mut model = load_latest(
            RoomHierarchy::configured().context("room hierarchy")?,
            &option.get_room_key_word(),
            crate::fast_model::room_model::configured_match_room_fn(),
            Arc::<MeshCache>::default(),
        )
        .await
        .context("缺一个 DESI 文件时常驻模型必须照样建起来（D8）")?;
        warm_for_install(&mut model, &crate::options::meshes_dir_for(option)).await?;
        anyhow::ensure!(
            model
                .missing_dbnums
                .iter()
                .any(|(dbnum, _)| *dbnum == expected),
            "{:?}",
            model.missing_dbnums
        );
        let problems = model.problems.join("\n");
        anyhow::ensure!(
            problems.contains("reason=missing-desi-file")
                && problems.contains(&expected.to_string()),
            "{problems}"
        );
        let stats = model.stats();
        anyhow::ensure!(stats.rooms > 0 && stats.registered_panels > 0, "{stats:?}");
        let state = lifecycle_for(&model);
        anyhow::ensure!(
            matches!(state, ResidentLifecycle::Degraded { .. }),
            "{state:?}"
        );
        let generation = model.input_version();
        let calculator =
            MemoryRoomCalculator::new(Arc::new(model), crate::options::meshes_dir_for(option))
                .context("Degraded 的模型照样冻得出计算器（D10）")?;
        anyhow::ensure!(calculator.resident_generation() == generation);
        let restore = lifecycle();
        set_lifecycle(state);
        let admitted = ensure_ready();
        set_lifecycle(restore);
        admitted.context("Degraded 放行（D10）")?;
        println!(
            "AMS_ROOM_MISSING_DESI {}",
            serde_json::json!({
                "missing_design": frozen.missing_design, "sources": frozen.sources.len(),
                "rooms": stats.rooms, "registered_panels": stats.registered_panels,
                "missing_panels": stats.missing_panels, "problems": stats.problems,
                "build_ms": started.elapsed().as_millis(),
            })
        );
        Ok(())
    }

    #[tokio::test]
    #[ignore = "real AMS 7022 model and room initialization after route repair"]
    async fn ams_7022_models_and_rooms_without_database() -> anyhow::Result<()> {
        measure_ams_memory_rooms(Some(7022), false).await
    }

    #[tokio::test]
    #[ignore = "real AMS 7330 zero-length section model and room completion"]
    async fn ams_7330_models_and_rooms_without_database() -> anyhow::Result<()> {
        measure_ams_memory_rooms(Some(7330), false).await
    }

    #[tokio::test]
    #[ignore = "real AMS 7048 explicit-angle model and room completion"]
    async fn ams_7048_models_and_rooms_without_database() -> anyhow::Result<()> {
        measure_ams_memory_rooms(Some(7048), false).await
    }

    async fn measure_ams_memory_rooms(
        only_dbnum: Option<u32>,
        check_parity: bool,
    ) -> anyhow::Result<()> {
        use crate::data_interface::frozen_source::FrozenSource;
        use crate::fast_model::e3d_model_service::{E3dModelService, parse_refno};
        use crate::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};
        use crate::fast_model::{model_artifact, room_model::MemoryRoomCalculator};
        let option = aios_core::get_db_option();
        anyhow::ensure!(
            option.project_name == "AvevaMarineSample"
                && option.mdb_name.trim_start_matches('/') == "ALL",
            "requires AMS /ALL"
        );
        let output =
            std::env::var_os("AMS_ROOM_TIMING_REPORT").context("timing output path required")?;
        let started = Instant::now();
        let mut model = load_latest(
            RoomHierarchy::configured().context("room hierarchy")?,
            &option.get_room_key_word(),
            crate::fast_model::room_model::configured_match_room_fn(),
            Arc::<MeshCache>::default(),
        )
        .await?;
        warm_for_install(&mut model, &crate::options::meshes_dir_for(option)).await?;
        anyhow::ensure!(
            model.missing_panels.is_empty(),
            "room definitions incomplete"
        );
        let room_preload_ms = started.elapsed().as_millis();
        let room_version = model.input_version();
        let sources = model.source_tokens.clone();
        let expected_files = sources.len();
        let calculator =
            MemoryRoomCalculator::new(Arc::new(model), crate::options::meshes_dir_for(option))?;
        let memory = ModelMemoryStore::default();
        let cache_dir = crate::options::meshes_dir_for(option).join("model-input-cache");
        let dependencies = crate::fast_model::e3d_model_service::current_mdb_sources()?
            .0
            .into_iter()
            .map(|pin| FrozenSource::capture(pin.file)?.commit_token_json())
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut timings = Vec::new();
        let mut failed_dbnums = Vec::new();
        for token in sources {
            let source = FrozenSource::from_commit_token_json(&token)?.reopen_verified()?;
            let dbnum = source.dbnum() as u32;
            if only_dbnum.is_some_and(|only| only != dbnum) {
                continue;
            }
            let session = source.target_sesno();
            let file_started = Instant::now();
            println!("[ams-phase] phase=dbnum_initialize_started dbnum={dbnum} sesno={session}");
            let roots =
                crate::data_interface::window_root_plan::enumerate_target_roots(dbnum, session)
                    .await?;
            let enumerate_ms = file_started.elapsed().as_millis();
            let service =
                E3dModelService::from_initialization_sources(&source, &dependencies).await?;
            let input = service.initialization_target_hash(dbnum, session)?;
            let generation_started = Instant::now();
            let mut missing = Vec::new();
            let mut cached = 0;
            for root in &roots {
                let root = parse_refno(&root.root.to_string())?;
                if let Some(commit) = model_artifact::load(
                    &cache_dir,
                    &crate::options::meshes_dir_for(option),
                    &input,
                    root,
                ) {
                    memory.commit(ProjectionScope::Current, vec![commit]);
                    cached += 1;
                } else {
                    missing.push(root.to_string());
                }
            }
            let generated = missing.len();
            let mut failures = Vec::new();
            if !missing.is_empty() {
                let (tx, mut rx) = tokio::sync::mpsc::channel(1);
                let produce = service.generate_frozen_roots(dbnum, &missing, tx);
                let consume = async {
                    let mut received = BTreeSet::new();
                    while let Some(result) = rx.recv().await {
                        anyhow::ensure!(
                            received.insert(result.root.to_string()),
                            "duplicate model output"
                        );
                        match result.outcome {
                            Ok(commit) => {
                                model_artifact::store(&cache_dir, &input, result.root, &commit)?;
                                memory.commit(ProjectionScope::Current, vec![commit]);
                            }
                            Err(error) => failures.push(format!("{}: {error}", result.root)),
                        }
                    }
                    anyhow::ensure!(
                        received == missing.iter().cloned().collect::<BTreeSet<_>>(),
                        "missing model output"
                    );
                    anyhow::Ok(())
                };
                futures::future::try_join(produce, consume).await?;
            }
            let generation_ms = generation_started.elapsed().as_millis();
            crate::fast_model::e3d_model_service::forget_generation_input(dbnum);
            let (epoch, records) = memory.snapshot_dbnum(dbnum);
            let room_started = Instant::now();
            let mut edge_count = None;
            let mut reference_room_ms = None;
            let mut optimized_room_ms = None;
            if failures.is_empty() {
                // 房间输入版本结构随第三枚水位退了（ADR-073 D2）：算的是哪一版模型、按哪一版
                // 面板定义，直接两格传给计算器。
                match calculator.calculate(dbnum, session as i32, &room_version, &records) {
                    Ok(edges) => {
                        optimized_room_ms = Some(room_started.elapsed().as_millis());
                        edge_count = Some(edges.len());
                        if check_parity {
                            let reference_started = Instant::now();
                            let reference = calculator.calculate_with_component_bvh(
                                dbnum,
                                session as i32,
                                &room_version,
                                &records,
                            )?;
                            reference_room_ms = Some(reference_started.elapsed().as_millis());
                            let key = |edge: &crate::fast_model::room_model::ElementRoomEdge| {
                                (
                                    edge.panel,
                                    edge.room_num.clone(),
                                    edge.member.refno,
                                    edge.member.inside_count,
                                    edge.member.center_dist.to_bits(),
                                )
                            };
                            anyhow::ensure!(
                                edges.iter().map(key).eq(reference.iter().map(key)),
                                "optimized room calculation differs from component-BVH reference"
                            );
                        }
                    }
                    Err(error) => failures.push(format!("room calculation: {error:#}")),
                }
            }
            anyhow::ensure!(
                memory.commit_epoch(dbnum) == epoch,
                "model changed during room calculation"
            );
            source.reopen_verified()?;
            if !failures.is_empty() {
                failed_dbnums.push(dbnum);
            }
            let timing = serde_json::json!({"dbnum": dbnum, "sesno": session,
                "roots": roots.len(), "generated": generated, "cached": cached,
                "records": records.len(), "enumerate_ms": enumerate_ms,
                "model_ms": generation_ms, "room_ms": room_started.elapsed().as_millis(),
                "optimized_room_ms": optimized_room_ms, "reference_room_ms": reference_room_ms,
                "room_edges": edge_count, "total_ms": file_started.elapsed().as_millis(), "failures": failures});
            println!("AMS_DBNUM_TIMING {timing}");
            timings.push(timing);
            std::fs::write(
                &output,
                serde_json::to_vec_pretty(&serde_json::json!({
                    "room_preload_ms": room_preload_ms, "expected_files": expected_files,
                    "completed_files": timings.len(), "dbnums": timings,
                    "failed_dbnums": failed_dbnums, "total_ms": started.elapsed().as_millis(),
                    "scope": "e3d-model generation and memory room calculation; excludes data ingest and publication"
                }))?,
            )?;
        }
        anyhow::ensure!(
            failed_dbnums.is_empty(),
            "unfinished dbnums: {failed_dbnums:?}"
        );
        Ok(())
    }

    fn r(id: u32) -> RefnoEnum {
        RefnoEnum::from(RefU64::from_two_nums(24384, id))
    }

    fn group(room: u32, name: &str, panels: &[u32]) -> RoomGroup {
        RoomGroup {
            room: r(room),
            name: name.into(),
            panels: panels.iter().map(|id| r(*id)).collect(),
        }
    }

    fn keywords() -> Vec<String> {
        vec!["-RM".to_string()]
    }

    fn aabb(min: f32, max: f32) -> Aabb {
        Aabb::new(Point::new(min, min, min), Point::new(max, max, max))
    }

    fn inst(panel: u32, geo_hash: &str, translation: f32, bounds: (f32, f32)) -> GeomInstQuery {
        GeomInstQuery {
            refno: r(panel),
            old_refno: None,
            owner: r(1),
            world_aabb: aabb(bounds.0, bounds.1),
            world_trans: Transform::from_translation(Vec3::splat(translation)),
            insts: vec![aios_core::ModelHashInst {
                geo_hash: geo_hash.into(),
                ..Default::default()
            }],
            has_neg: false,
            generic: "PANE".into(),
            pts: None,
            date: None,
        }
    }

    fn manifest(form: ResidentForm, key: &str) -> ResidentManifest {
        ResidentManifest {
            form,
            key: key.into(),
        }
    }

    /// 两间合规房 R301(7, 8) / R302(9)，一间不合规 LOBBY(22)，一间没关键字 F001(16)。
    fn groups() -> Vec<RoomGroup> {
        vec![
            group(5, "/1RX-RM03-R301", &[7, 8]),
            group(6, "/1RX-RM03-R302", &[9]),
            group(21, "/2RX-RM01-LOBBY", &[22]),
            group(15, "/1RX-STRU-F001", &[16]),
        ]
    }

    fn model_of(
        groups: Vec<RoomGroup>,
        insts: Vec<GeomInstQuery>,
        meshes: Arc<MeshCache>,
    ) -> ResidentRoomModel {
        let map = registered_map(&groups, &keywords(), match_room_name_hd);
        ResidentRoomModel::assemble(
            manifest(ResidentForm::Published, "m1"),
            groups,
            map,
            insts,
            meshes,
        )
    }

    #[test]
    fn assemble_keeps_only_registered_panels_and_lists_the_ones_without_geometry() {
        let model = model_of(
            groups(),
            vec![
                inst(7, "mesh-a", 0.0, (0.0, 1.0)),
                // 同一块面板第二条行：包围盒取并、实例取并。
                inst(7, "mesh-b", 1.0, (0.5, 2.0)),
                // 不合规房间的面板：拿到几何也不进模型，但在排除集里。
                inst(22, "mesh-c", 0.0, (0.0, 1.0)),
                // 包围盒不可用：视同没几何。
                inst(9, "mesh-d", 0.0, (f32::NAN, 1.0)),
            ],
            Arc::default(),
        );
        assert_eq!(model.map.rooms.len(), 2, "LOBBY 不满足命名校验");
        assert_eq!(registered_panels(&model.map), vec![r(7), r(8), r(9)]);
        assert_eq!(
            model.map.all_panels,
            [r(7), r(8), r(9), r(22)]
                .into_iter()
                .collect::<std::collections::HashSet<_>>(),
            "命名不合规房间的面板也进排除集；没命中关键字的不算房间（与 room_topology 同口径）"
        );
        let seven = model.panel(r(7)).expect("7 有几何");
        assert_eq!(seven.room, r(5));
        assert_eq!(seven.room_num, "R301");
        assert_eq!(seven.insts.len(), 2);
        assert_eq!(seven.world_aabb, aabb(0.0, 2.0));
        assert_eq!(
            seven.insts[1].matrix,
            Mat4::from_translation(Vec3::splat(1.0)),
            "世界矩阵 = world_trans * transform 已乘好"
        );
        assert!(model.panel(r(22)).is_none());
        assert_eq!(
            model.missing_panels,
            vec![r(8), r(9)],
            "没行的 8 与包围盒坏的 9"
        );
        // D-A (a)：`missing` 里再分一刀——9 有行却不可用（挡参照、入队），8 从未生成（不挡）。
        assert_eq!(
            model.unusable_panels,
            BTreeSet::from([r(9)]),
            "只有包围盒坏的 9 算不可用；一条行都没有的 8 不算"
        );
        assert_eq!(model.stats().unusable_panels, 1);
        assert_eq!(model.digest, topology_digest(&groups()));
        let stats = model.stats();
        assert_eq!(
            (
                stats.rooms,
                stats.registered_panels,
                stats.panels_with_geometry,
                stats.missing_panels
            ),
            (2, 3, 1, 2)
        );
        assert_eq!(
            stats.missing_panels_by_dbnum,
            BTreeMap::from([(24384, 2)]),
            "无几何按库分组，/health 拿它点名来自未监听的库（Q20 (a)）"
        );
    }

    #[test]
    fn topology_digest_ignores_order_and_tracks_names_and_panel_sets() {
        let base = groups();
        let mut shuffled = base.clone();
        shuffled.reverse();
        shuffled[3].panels.reverse();
        assert_eq!(topology_digest(&base), topology_digest(&shuffled));

        let mut renamed = base.clone();
        renamed[0].name = "/1RX-RM03-R309".into();
        assert_ne!(topology_digest(&base), topology_digest(&renamed));

        let mut moved = base.clone();
        moved[0].panels.pop();
        moved[1].panels.push(r(8));
        assert_ne!(topology_digest(&base), topology_digest(&moved));

        let mut extra = base.clone();
        extra.push(group(99, "/X", &[]));
        assert_ne!(
            topology_digest(&base),
            topology_digest(&extra),
            "没关键字的房也算拓扑"
        );
    }

    fn map_of(groups: &[RoomGroup]) -> RoomPanelMap {
        registered_map(groups, &keywords(), match_room_name_hd)
    }

    #[test]
    fn diff_is_empty_for_identical_registered_views() {
        let old = map_of(&groups());
        let mut reordered = groups();
        reordered.reverse();
        let diff = TopologyDiff::between(&old, &map_of(&reordered));
        assert!(diff.is_empty(), "{diff:?}");
    }

    #[test]
    fn a_panel_moved_between_rooms_is_recalculated_and_nothing_is_removed() {
        let old = map_of(&groups());
        let new = map_of(&[
            group(5, "/1RX-RM03-R301", &[7]),
            group(6, "/1RX-RM03-R302", &[9, 8]),
        ]);
        let diff = TopologyDiff::between(&old, &new);
        assert_eq!(diff.recalc_panels, BTreeSet::from([r(8)]));
        assert!(diff.removed_panels.is_empty());
        assert!(diff.renumbered_rooms.is_empty());
        assert_eq!(diff.touched_panels(), BTreeSet::from([r(8)]));
    }

    #[test]
    fn a_room_leaving_the_keyword_or_naming_rule_removes_every_panel_beneath() {
        let old = map_of(&groups());
        // R301 改出关键字；R302 改成命名不合规。
        let new = map_of(&[
            group(5, "/1RX-STRU-R301", &[7, 8]),
            group(6, "/1RX-RM03-HALL", &[9]),
        ]);
        let diff = TopologyDiff::between(&old, &new);
        assert_eq!(diff.removed_panels, BTreeSet::from([r(7), r(8), r(9)]));
        assert!(diff.recalc_panels.is_empty());
        assert!(diff.renumbered_rooms.is_empty());
    }

    #[test]
    fn a_renumbered_room_with_the_same_panels_only_changes_the_column() {
        let old = map_of(&groups());
        let new = map_of(&[
            group(5, "/1RX-RM03-R309", &[7, 8]),
            group(6, "/1RX-RM03-R302", &[9]),
        ]);
        let diff = TopologyDiff::between(&old, &new);
        assert!(diff.removed_panels.is_empty());
        assert!(diff.recalc_panels.is_empty(), "改房间号不重算：{diff:?}");
        assert_eq!(
            diff.renumbered_rooms,
            vec![RoomRenumber {
                room: r(5),
                old_num: "R301".into(),
                new_num: "R309".into(),
                panels: vec![r(7), r(8)],
            }]
        );
        assert_eq!(diff.touched_panels(), BTreeSet::from([r(7), r(8)]));
        assert_eq!(
            diff.summary(),
            "removed=0 recalc=0 renumbered_rooms=1 (panels 2)"
        );
    }

    #[test]
    fn renumbering_plus_panel_changes_split_into_column_change_and_recalc() {
        let old = map_of(&groups());
        // R301 → R309，同时 8 走了、10 来了：7 改列，10 重算，8 删。
        let new = map_of(&[
            group(5, "/1RX-RM03-R309", &[7, 10]),
            group(6, "/1RX-RM03-R302", &[9]),
        ]);
        let diff = TopologyDiff::between(&old, &new);
        assert_eq!(diff.removed_panels, BTreeSet::from([r(8)]));
        assert_eq!(diff.recalc_panels, BTreeSet::from([r(10)]));
        assert_eq!(diff.renumbered_rooms.len(), 1);
        assert_eq!(diff.renumbered_rooms[0].panels, vec![r(7)]);
    }

    fn box_mesh() -> PlantMesh {
        let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);
        let vertices = vec![
            v(0.0, 0.0, 0.0),
            v(1.0, 0.0, 0.0),
            v(1.0, 1.0, 0.0),
            v(0.0, 1.0, 0.0),
            v(0.0, 0.0, 1.0),
            v(1.0, 0.0, 1.0),
            v(1.0, 1.0, 1.0),
            v(0.0, 1.0, 1.0),
        ];
        let indices = vec![
            0, 2, 1, 0, 3, 2, 4, 5, 6, 4, 6, 7, 0, 1, 5, 0, 5, 4, 1, 2, 6, 1, 6, 5, 2, 3, 7, 2, 7,
            6, 3, 0, 4, 3, 4, 7,
        ];
        let mut mesh = PlantMesh {
            indices,
            vertices,
            normals: vec![],
            wire_vertices: vec![],
            aabb: None,
        };
        mesh.aabb = mesh.cal_aabb();
        mesh
    }

    #[test]
    fn tri_meshes_are_shared_across_generations_by_geo_hash_and_world_matrix() {
        let dir = tempfile::tempdir().unwrap();
        box_mesh()
            .ser_to_file(&dir.path().join("box.mesh"))
            .unwrap();
        let meshes: Arc<MeshCache> = Arc::default();
        let first = model_of(
            groups(),
            vec![inst(7, "box", 0.0, (0.0, 1.0))],
            meshes.clone(),
        );
        let second = model_of(
            groups(),
            vec![inst(7, "box", 0.0, (0.0, 1.0))],
            meshes.clone(),
        );
        let a = first.panel_tri_meshes(r(7), dir.path()).unwrap();
        let b = second.panel_tri_meshes(r(7), dir.path()).unwrap();
        assert_eq!(a.len(), 1);
        assert!(
            Arc::ptr_eq(&a[0], &b[0]),
            "同 geo_hash + 同世界矩阵 = 同一份三角网"
        );
        assert_eq!(meshes.len(), 1);
        assert_eq!(a[0].vertices().len(), 8);

        // 同一份 .mesh、面板挪了位置：矩阵变了就是另一把键，不复用旧位置的网格。
        let moved = model_of(
            groups(),
            vec![inst(7, "box", 5.0, (5.0, 6.0))],
            meshes.clone(),
        );
        let c = moved.panel_tri_meshes(r(7), dir.path()).unwrap();
        assert!(!Arc::ptr_eq(&a[0], &c[0]));
        assert_eq!(meshes.len(), 2);
        assert!(c[0].vertices().iter().all(|p| p.x >= 5.0));

        // 网格文件不在：失败带路径，不静默成空集。
        let broken = model_of(
            groups(),
            vec![inst(7, "missing", 0.0, (0.0, 1.0))],
            meshes.clone(),
        );
        let failures = broken.panel_tri_meshes(r(7), dir.path()).unwrap_err();
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("missing.mesh"), "{failures:?}");
        // 不在模型里的面板同样是失败，不是空集。
        assert!(first.panel_tri_meshes(r(8), dir.path()).is_err());
    }

    #[test]
    fn for_membership_never_hands_latest_to_ingest_and_keeps_two_generations() {
        let mut rooms = ResidentRooms::default();
        assert!(rooms.for_membership(DataFace::Ingest).is_none());
        assert!(rooms.for_membership(DataFace::ReadThrough).is_none());

        let published_a = ResidentRoomModel::assemble(
            manifest(ResidentForm::Published, "p-a"),
            groups(),
            map_of(&groups()),
            vec![],
            rooms.mesh_cache(),
        );
        let first = rooms.install(published_a);
        assert!(first.diff.is_none(), "第一代没有上一代");
        assert!(rooms.is_current(&manifest(ResidentForm::Published, "p-a")));
        assert!(
            !rooms.is_current(&manifest(ResidentForm::Latest, "p-a")),
            "键相同形态不同不算同一份"
        );

        let latest = ResidentRoomModel::assemble(
            manifest(ResidentForm::Latest, "l-1"),
            groups(),
            map_of(&groups()),
            vec![],
            rooms.mesh_cache(),
        );
        rooms.install(latest);
        let ingest = rooms
            .for_membership(DataFace::Ingest)
            .expect("摄入拿 published");
        assert_eq!(ingest.manifest.form, ResidentForm::Published);
        let read_through = rooms
            .for_membership(DataFace::ReadThrough)
            .expect("读透拿 latest");
        assert_eq!(read_through.manifest.form, ResidentForm::Latest);

        let renamed = vec![
            group(5, "/1RX-RM03-R309", &[7, 8]),
            group(6, "/1RX-RM03-R302", &[9]),
        ];
        let published_b = ResidentRoomModel::assemble(
            manifest(ResidentForm::Published, "p-b"),
            renamed.clone(),
            map_of(&renamed),
            vec![],
            rooms.mesh_cache(),
        );
        let second = rooms.install(published_b);
        let diff = second.diff.expect("换代给出与上一代的差");
        assert_eq!(diff.renumbered_rooms.len(), 1);
        let (current, previous) = rooms.generations(ResidentForm::Published);
        assert_eq!(current.unwrap().manifest.key, "p-b");
        assert_eq!(previous.unwrap().manifest.key, "p-a");
        assert!(
            rooms
                .for_membership(DataFace::ReadThrough)
                .is_some_and(|m| m.manifest.key == "l-1"),
            "换 published 不动 latest"
        );

        let published_c = ResidentRoomModel::assemble(
            manifest(ResidentForm::Published, "p-c"),
            renamed.clone(),
            map_of(&renamed),
            vec![],
            rooms.mesh_cache(),
        );
        rooms.install(published_c);
        let (current, previous) = rooms.generations(ResidentForm::Published);
        assert_eq!(current.unwrap().manifest.key, "p-c");
        assert_eq!(previous.unwrap().manifest.key, "p-b", "只留两代");
        assert_eq!(rooms.stats().len(), 2);
    }

    /// 「重新初始化房间模型」的进程内清理（Spec 036 FR-003）：两种形态的两代模型、面板网格缓存、换代段账本一起放掉。
    /// 清过之后两种形态都拿不到模型（冻不出计算器）、两代都是空的、账本没有段；网格缓存换成了另一份空的——
    /// 已开工的任务手里那份旧模型与旧缓存原样不动（它按旧模型算完），新模型从空缓存建起。清过之后照常装第一代：
    /// 没有上一代可比，也不往账本里记段。
    #[tokio::test]
    async fn forgetting_all_rooms_drops_both_forms_both_generations_the_meshes_and_the_ledger() {
        let dir = tempfile::tempdir().unwrap();
        box_mesh()
            .ser_to_file(&dir.path().join("box.mesh"))
            .unwrap();
        let mut rooms = ResidentRooms::default();
        let old_meshes = rooms.mesh_cache();

        // 摄入一路两代（第二代把面板 8 挪了房间 → 账本记一段，并带一块预热过的网格），读透一路一代。
        rooms.install(model_of(groups(), vec![], rooms.mesh_cache()));
        let moved = vec![
            group(5, "/1RX-RM03-R301", &[7]),
            group(6, "/1RX-RM03-R302", &[9, 8]),
        ];
        let mut second = model_of(
            moved,
            vec![inst(7, "box", 0.0, (0.0, 1.0))],
            rooms.mesh_cache(),
        );
        second.warm_meshes(dir.path()).await.unwrap();
        rooms.install(second);
        rooms.install(ResidentRoomModel::assemble(
            manifest(ResidentForm::Latest, "l-1"),
            groups(),
            map_of(&groups()),
            vec![],
            rooms.mesh_cache(),
        ));
        let held = rooms
            .for_membership(DataFace::Ingest)
            .expect("control: 摄入一路装着模型");
        assert!(rooms.for_membership(DataFace::ReadThrough).is_some());
        assert_eq!(old_meshes.len(), 1, "control: 缓存里有一块预热过的网格");
        assert_eq!(
            rooms.swap_segments().len(),
            1,
            "control: 面板挪了房间，账本记了一段"
        );

        assert_eq!(
            rooms.forget_all(),
            ForgottenRooms {
                models: 3,
                meshes: 1,
                swap_segments: 1,
            }
        );

        for (face, name) in [(DataFace::Ingest, "摄入"), (DataFace::ReadThrough, "读透")] {
            assert!(
                rooms.for_membership(face).is_none(),
                "{name}：清过之后拿不到模型"
            );
        }
        for form in [ResidentForm::Published, ResidentForm::Latest] {
            let (current, previous) = rooms.generations(form);
            assert!(
                current.is_none() && previous.is_none(),
                "{}：两代都放掉",
                form.as_str()
            );
        }
        assert!(rooms.stats().is_empty());
        assert!(rooms.swap_segments().is_empty(), "账本清空");
        let fresh = rooms.mesh_cache();
        assert!(
            !Arc::ptr_eq(&fresh, &old_meshes) && fresh.len() == 0,
            "网格缓存换成另一份空的"
        );
        // 已开工的任务手里那份旧模型与旧缓存原样不动。
        assert_eq!(old_meshes.len(), 1);
        assert!(held.panel(r(7)).is_some());
        assert_eq!(
            rooms.forget_all(),
            ForgottenRooms::default(),
            "已经空了再清：什么都没有"
        );

        let first = rooms.install(model_of(groups(), vec![], rooms.mesh_cache()));
        assert!(
            first.diff.is_none() && first.panels.is_none(),
            "清过之后装的是第一代"
        );
        assert!(rooms.swap_segments().is_empty());
    }

    /// 与「重新初始化房间模型」互斥（Spec 036 S0）：开工前对齐入口那一道 `Loading` 查在等锁之前，等锁期间
    /// 重新初始化占了门的话，拿到锁必须**再查一遍**并原样退出——不按缓存再建一份模型，也不去改它立的「初始化中」。
    ///
    /// 确定性的做法：测试自己先持住那把锁，把对齐推进一步——它过了入口检查、停在等锁上（`Pending`）；这时把
    /// 生命周期翻成 `Loading`（重新初始化占门），再放锁：对齐拿到锁后直接回 `NotApplicable`，生命周期还是那份
    /// `Loading`。没有那道再查的话，它会接着去探文件版本、重建并把状态写成就绪 / 未通过。
    #[cfg(any(feature = "project_hd", feature = "project_hh"))]
    #[tokio::test]
    async fn a_refresh_waiting_for_the_lock_steps_aside_once_reinitialize_holds_the_gate() {
        let scope = TestLifecycleScope::enter();
        let _on = crate::options::RoomMembershipOverride::set(true);
        scope.set(ResidentLifecycle::Ready {
            generation: "g1".into(),
            completed_at: String::new(),
        });

        let held = hold_refresh_lock().await;
        let mut refresh = Box::pin(refresh_before_task());
        let first =
            std::future::poll_fn(|cx| std::task::Poll::Ready(refresh.as_mut().poll(cx))).await;
        assert!(
            first.is_pending(),
            "control: 过了入口检查（房间开关开着、状态就绪、有 resident 体制），停在等锁上: {first:?}"
        );

        let reinitializing = ResidentLifecycle::Loading {
            phase: "clear".into(),
            started_at: "fixture".into(),
        };
        scope.set(reinitializing.clone());
        drop(held);

        assert_eq!(refresh.await, RoomReferenceRefresh::NotApplicable);
        assert_eq!(lifecycle(), reinitializing, "它立的「初始化中」原样不动");
    }

    /// 源码钉（Spec 036 S0）：开工前对齐拿到串行锁之后、读已装模型与探文件版本之前，再查一遍 `Loading`。
    /// 行为见 `a_refresh_waiting_for_the_lock_steps_aside_once_reinitialize_holds_the_gate`。
    #[test]
    fn the_task_start_refresh_rechecks_loading_between_the_lock_and_the_probe() {
        let source = include_str!("room_resident.rs").replace("\r\n", "\n");
        let body = source
            .split_once("pub(crate) async fn refresh_before_task(")
            .expect("开工前对齐")
            .1
            .split_once("\n}\n")
            .expect("函数体闭合")
            .0;
        let lock = body
            .find("refresh_lock().lock().await")
            .expect("对齐共用一把串行锁");
        let recheck = body[lock..]
            .find("if matches!(lifecycle(), ResidentLifecycle::Loading { .. }) {")
            .map(|at| lock + at)
            .expect("拿到锁之后要再查一遍 Loading");
        let installed = body
            .find("let installed = resident_rooms()")
            .expect("读已装上的那份模型");
        let probe = body
            .find("latest_frozen_sources().await")
            .expect("探文件版本");
        assert!(
            recheck < installed && recheck < probe,
            "再查必须在读已装模型、探文件版本之前——晚了就是按缓存再建一份、把「初始化中」改回就绪: {body}"
        );
        assert!(
            body[recheck..installed].contains("return RoomReferenceRefresh::NotApplicable;"),
            "查到 Loading 原样退出，不探针、不重建: {body}"
        );
    }

    /// 反向传播的输入（ADR-073 D13 反查，D1）：`install()` 对着被换下的那一代给出 [`PanelDelta`]——拓扑差点到的
    /// 三类原样分格，再补上**只动几何**的在册面板（拓扑差是空的、盒却变了，含旧代没几何新代有了的）；
    /// `removed` 不带盒、`recalc` 只带新盒去问空间（`query_boxes`；离开的成员从库上按面板取，`leaving_panels`），
    /// 几何没变的面板一块都不进；第一代没有上一代。
    #[test]
    fn install_reports_which_panels_moved_and_where_their_boxes_are() {
        let mut rooms = ResidentRooms::default();
        // 第一代：R301(7, 8) / R302(9)；7 与 9 有几何，8 在册没几何（保护集）。
        let first = rooms.install(model_of(
            groups(),
            vec![
                inst(7, "box", 0.0, (0.0, 1.0)),
                inst(9, "box", 0.0, (10.0, 11.0)),
            ],
            rooms.mesh_cache(),
        ));
        assert!(first.panels.is_none(), "第一代没有上一代");

        // 第二代：拓扑一字不动；7 挪了位置、9 原样、8 有了几何。
        let second = rooms.install(model_of(
            groups(),
            vec![
                inst(7, "box", 5.0, (5.0, 6.0)),
                inst(9, "box", 0.0, (10.0, 11.0)),
                inst(8, "box", 0.0, (20.0, 21.0)),
            ],
            rooms.mesh_cache(),
        ));
        assert!(
            second.diff.as_ref().is_some_and(TopologyDiff::is_empty),
            "只动几何：拓扑差是空的"
        );
        let delta = second.panels.expect("换代给出面板变化");
        assert!(delta.removed.is_empty() && delta.renumbered.is_empty());
        assert_eq!(
            delta
                .recalc
                .iter()
                .map(|entry| entry.panel)
                .collect::<Vec<_>>(),
            vec![r(7), r(8)],
            "挪了的与新有几何的进 recalc，原样的 9 不进: {delta:?}"
        );
        assert_eq!(delta.geometry_changed, 2);
        let moved = &delta.recalc[0];
        assert_eq!(moved.old, Some(PanelBounds([[0.0; 3], [1.0; 3]])));
        assert_eq!(moved.new, Some(PanelBounds([[5.0; 3], [6.0; 3]])));
        let gained = &delta.recalc[1];
        assert_eq!(
            gained.old, None,
            "旧代里没几何：没有旧盒——它离开的成员由库上此刻名下的成员边答（L1-P）"
        );
        assert_eq!(gained.new, Some(PanelBounds([[20.0; 3], [21.0; 3]])));
        assert_eq!(
            delta
                .query_boxes()
                .iter()
                .map(|aabb| aabb.mins.x)
                .collect::<Vec<_>>(),
            vec![5.0, 20.0],
            "只问新盒（7 的新位置、8 的新位置）；旧盒 [0, 1] 不问——7 旧位置里的成员从库上取"
        );
        assert_eq!(
            delta.leaving_panels(),
            vec![r(7), r(8)],
            "recalc 里的每一块都到库上取此刻名下的成员"
        );
        assert_eq!(
            delta.summary(),
            "removed=0 renumbered_rooms=0 recalc=2 (geometry_only 2)"
        );

        // 第三代：R301 改号成 R309（7、8 改列）、R302 改出关键字（9 不在册了）；几何都没动。
        let renamed = vec![
            group(5, "/1RX-RM03-R309", &[7, 8]),
            group(6, "/1RX-STRU-R302", &[9]),
        ];
        let third = rooms.install(ResidentRoomModel::assemble(
            manifest(ResidentForm::Published, "m3"),
            renamed.clone(),
            registered_map(&renamed, &keywords(), match_room_name_hd),
            vec![
                inst(7, "box", 5.0, (5.0, 6.0)),
                inst(9, "box", 0.0, (10.0, 11.0)),
                inst(8, "box", 0.0, (20.0, 21.0)),
            ],
            rooms.mesh_cache(),
        ));
        let delta = third.panels.expect("换代给出面板变化");
        assert_eq!(delta.removed, vec![r(9)]);
        assert_eq!(delta.renumbered.len(), 1);
        assert_eq!(delta.renumbered[0].panels, vec![r(7), r(8)]);
        assert!(
            delta.recalc.is_empty() && delta.geometry_changed == 0,
            "几何没动、拓扑差只有改号与移出：不反查空间: {delta:?}"
        );
        assert_eq!(
            delta.leaving_panels(),
            vec![r(9)],
            "不在册了的面板名下的成员要到库上取来重算归属（L1-P）；只改号的不进"
        );
        assert!(delta.query_boxes().is_empty(), "removed 不带盒");
        assert!(!delta.is_empty());

        // 换代段账本（M1，2026-09-19）：谁重建谁记——两次换代各记一段 `from → to → panels`，第一代没有上一代不记；
        // 段的两端就是两代的 `input_version`，任何任务的准入链都能沿它接（`room_recompute::scope_for_task`）。
        let segments = rooms.swap_segments();
        assert_eq!(segments.len(), 2, "{segments:?}");
        assert_eq!(
            (
                segments[0].from_generation.as_str(),
                segments[0].to_generation.as_str()
            ),
            (
                first.model.input_version().as_str(),
                second.model.input_version().as_str()
            )
        );
        assert_eq!(
            segments[0].panels.recalc.len(),
            2,
            "第二代那一段带着挪了的两块"
        );
        assert_eq!(
            (
                segments[1].from_generation.as_str(),
                segments[1].to_generation.as_str()
            ),
            (
                second.model.input_version().as_str(),
                third.model.input_version().as_str()
            )
        );
        assert_eq!(
            segments[1].panels, delta,
            "第三代那一段就是 install 回的那份面板变化"
        );
        let health = rooms.swap_ledger_health(Instant::now());
        assert_eq!(health["entries"], 2);
        assert_eq!(health["capacity"], SwapLedger::DEFAULT_CAPACITY);
        assert_eq!(health["segments"].as_array().map(Vec::len), Some(2));
    }

    /// 保护集成员重新有几何（审核 L1 → L1-P，2026-09-19）：一块面板「有几何 → 几何不可用（保护集，旧边留着）→ 再一代
    /// 仍不可用 → 几何又可用但位置变了」。此前反查要靠旧盒问「旧位置里成员是谁」，保护期还得把上一次可用的盒一代代带下去
    /// （L1 的 `protected_bounds`）——只活在进程内，重启就丢、丢了漏算。现在「离开的成员」从库上按面板取
    /// （`room_reverse::durable_panel_members`，[`PanelDelta::leaving_panels`]），旧盒不再是反查的输入：`query_boxes` 只有新盒、
    /// `PanelMove::old` 只给日志看、模型上没有任何带盒的字段。
    #[test]
    fn a_panel_that_regains_geometry_after_protection_is_looked_up_by_its_new_box_and_its_durable_members()
     {
        let mut rooms = ResidentRooms::default();
        let box_of = |min: f32| PanelBounds([[min; 3], [min + 1.0; 3]]);
        // 第一代：7、8、9 都有几何；8 在 [20, 21]。
        let first = rooms.install(model_of(
            groups(),
            vec![
                inst(7, "box", 0.0, (0.0, 1.0)),
                inst(8, "box", 0.0, (20.0, 21.0)),
                inst(9, "box", 0.0, (10.0, 11.0)),
            ],
            rooms.mesh_cache(),
        ));
        assert_eq!(first.model.current_bounds(r(8)), Some(box_of(20.0)));
        assert_eq!(
            first.model.current_bounds(r(22)),
            None,
            "不在册的面板没有盒"
        );

        // 第二代：8 的几何不可用（一条几何行都没有）→ 保护集。这一段面板变化里没有 8（旧代有、新代没了不进：边受保护、
        // 也算不出）；模型上不带它的旧盒。
        let second = rooms.install(model_of(
            groups(),
            vec![
                inst(7, "box", 0.0, (0.0, 1.0)),
                inst(9, "box", 0.0, (10.0, 11.0)),
            ],
            rooms.mesh_cache(),
        ));
        assert_eq!(second.model.missing_panels, vec![r(8)]);
        assert_eq!(
            second.model.current_bounds(r(8)),
            None,
            "保护中：此刻没有盒；上一次可用的盒不再带（L1 的 protected_bounds 已退役）"
        );
        let delta = second.panels.expect("换代给出面板变化");
        assert!(
            delta.is_empty(),
            "几何不可用那一段不反查、也不进账本: {delta:?}"
        );

        // 第三代：8 仍不可用；7 挪了一下，让这一段非空、进账本。
        let third = rooms.install(model_of(
            groups(),
            vec![
                inst(7, "box", 2.0, (2.0, 3.0)),
                inst(9, "box", 0.0, (10.0, 11.0)),
            ],
            rooms.mesh_cache(),
        ));
        let delta = third.panels.expect("换代给出面板变化");
        assert_eq!(
            delta
                .recalc
                .iter()
                .map(|entry| entry.panel)
                .collect::<Vec<_>>(),
            vec![r(7)],
            "8 仍在保护集：这一段里没有它: {delta:?}"
        );
        assert_eq!(
            delta
                .query_boxes()
                .iter()
                .map(|aabb| aabb.mins.x)
                .collect::<Vec<_>>(),
            vec![2.0],
            "只问新盒：7 挪到哪、谁进来了；7 旧位置里的成员从库上按面板取"
        );

        // 第四代：8 有了几何、位置变到 [40, 41]。旧盒 None（保护期不带盒）、新盒 [40, 41]；查空间的只有新盒，8 旧位置里成员的
        // 陈旧边由库上此刻算在 8 名下的成员边答（`leaving_panels` 点名它）。
        let fourth = rooms.install(model_of(
            groups(),
            vec![
                inst(7, "box", 2.0, (2.0, 3.0)),
                inst(8, "box", 0.0, (40.0, 41.0)),
                inst(9, "box", 0.0, (10.0, 11.0)),
            ],
            rooms.mesh_cache(),
        ));
        assert!(
            fourth.model.missing_panels.is_empty(),
            "重新有几何：不在保护集"
        );
        let delta = fourth.panels.expect("换代给出面板变化");
        assert_eq!(
            delta.recalc,
            vec![PanelMove {
                panel: r(8),
                old: None,
                new: Some(box_of(40.0)),
            }],
            "旧盒 None（保护期不带盒）：反查不需要它: {delta:?}"
        );
        assert_eq!(delta.geometry_changed, 1);
        assert_eq!(
            delta
                .query_boxes()
                .iter()
                .map(|aabb| aabb.mins.x)
                .collect::<Vec<_>>(),
            vec![40.0],
            "反查只问新盒：新位置补边；旧位置清陈旧边走成员那一路"
        );
        assert_eq!(
            delta.leaving_panels(),
            vec![r(8)],
            "库上此刻算在 8 名下的成员就是要清陈旧边的那些"
        );
        // 账本里那一段带的就是这份（任何任务沿它接段反查都只问新盒 + 成员）。
        let segments = rooms.swap_segments();
        assert_eq!(
            segments
                .last()
                .map(|segment| segment.panels.query_boxes().len()),
            Some(1)
        );

        // 同形：从没可用过的面板有了几何——旧盒同样 None，成员那一路查到空、只问新盒。两种「旧盒 None」不再需要分辨。
        let mut fresh = ResidentRooms::default();
        fresh.install(model_of(
            groups(),
            vec![inst(7, "box", 0.0, (0.0, 1.0))],
            fresh.mesh_cache(),
        ));
        let gained = fresh.install(model_of(
            groups(),
            vec![
                inst(7, "box", 0.0, (0.0, 1.0)),
                inst(8, "box", 0.0, (40.0, 41.0)),
            ],
            fresh.mesh_cache(),
        ));
        let delta = gained.panels.expect("换代给出面板变化");
        assert_eq!(
            delta.recalc,
            vec![PanelMove {
                panel: r(8),
                old: None,
                new: Some(box_of(40.0)),
            }],
            "从没可用过：没有旧位置；库上也没有它名下的成员边"
        );
        assert_eq!(delta.leaving_panels(), vec![r(8)]);
    }

    /// 换代段账本的纯函数（M1，2026-09-19）：空段不记、同两代不记；同 `from → to` 替换旧的（位置不变）；满了丢最早的；
    /// `segments` 按记入先后；`/health` 那一格报条数 / 容量 / 最老年龄 / 各段一句。
    #[test]
    fn the_swap_ledger_keeps_the_latest_segments_and_replaces_a_repeated_pair() {
        let moved = |old: f32, new: f32| PanelDelta {
            recalc: vec![PanelMove {
                panel: r(7),
                old: Some(PanelBounds([[old; 3], [old + 1.0; 3]])),
                new: Some(PanelBounds([[new; 3], [new + 1.0; 3]])),
            }],
            geometry_changed: 1,
            ..PanelDelta::default()
        };
        let swap = |from: &str, to: &str, panels: PanelDelta| PanelSwap {
            from_generation: from.into(),
            to_generation: to.into(),
            panels,
        };
        let now = Instant::now();
        let mut ledger = SwapLedger::with_capacity(3);
        assert!(
            !ledger.record(swap("g1", "g2", PanelDelta::default()), now),
            "空段不记（换代另有原因，这一段说不了成员边）"
        );
        assert!(
            !ledger.record(swap("g1", "g1", moved(0.0, 1.0)), now),
            "同两代不是一段"
        );
        assert_eq!(ledger.len(), 0);
        assert!(ledger.record(swap("g1", "g2", moved(0.0, 1.0)), now));
        assert!(ledger.record(swap("g2", "g3", moved(1.0, 2.0)), now));
        assert!(
            ledger.record(swap("g1", "g2", moved(0.0, 5.0)), now),
            "同 from → to 替换旧的"
        );
        assert_eq!(ledger.len(), 2);
        let segments = ledger.segments();
        assert_eq!(
            segments
                .iter()
                .map(|swap| (swap.from_generation.as_str(), swap.to_generation.as_str()))
                .collect::<Vec<_>>(),
            vec![("g1", "g2"), ("g2", "g3")],
            "替换不换位置"
        );
        assert_eq!(
            segments[0].panels.recalc[0].new,
            Some(PanelBounds([[5.0; 3], [6.0; 3]])),
            "替换后是新的那份"
        );
        assert!(ledger.record(swap("g3", "g4", moved(2.0, 3.0)), now));
        assert!(ledger.record(swap("g4", "g5", moved(3.0, 4.0)), now));
        assert_eq!(ledger.len(), 3, "满了丢最早的");
        assert_eq!(
            ledger
                .segments()
                .iter()
                .map(|swap| swap.from_generation.as_str())
                .collect::<Vec<_>>(),
            vec!["g2", "g3", "g4"]
        );
        let health = ledger.health(now + Duration::from_millis(250));
        assert_eq!(health["entries"], 3);
        assert_eq!(health["capacity"], 3);
        assert_eq!(health["oldest_age_ms"], 250);
        assert_eq!(
            health["segments"][0],
            "g2 → g3（removed=0 renumbered_rooms=0 recalc=1 (geometry_only 1)）"
        );
        assert_eq!(
            SwapLedger::default().health(now),
            serde_json::json!({
                "entries": 0,
                "capacity": SwapLedger::DEFAULT_CAPACITY,
                "oldest_age_ms": serde_json::Value::Null,
                "segments": [],
            })
        );
    }

    /// 预热按缓存键去重；`.mesh` 读不出的面板搬进保护集、不阻代（ADR-073 D9）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn eager_mesh_warm_deduplicates_keys_and_demotes_a_panel_whose_mesh_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        box_mesh()
            .ser_to_file(&dir.path().join("box.mesh"))
            .unwrap();
        let meshes: Arc<MeshCache> = Arc::default();
        let mut model = model_of(
            vec![group(5, "/1RX-RM03-R301", &[7, 8])],
            vec![
                inst(7, "box", 0.0, (0.0, 1.0)),
                inst(8, "box", 0.0, (0.0, 1.0)),
            ],
            meshes.clone(),
        );
        model.warm_meshes(dir.path()).await.expect("warm succeeds");
        let stats = model.stats();
        assert_eq!(
            (
                stats.mesh_keys_expected,
                stats.mesh_keys_warmed,
                stats.mesh_warm_failed
            ),
            (1, 1, 0)
        );
        assert!(stats.mesh_bytes > 0);
        assert_eq!(meshes.len(), 1);

        // `.mesh` 读不出：这块面板搬进保护集、记一条缺口，**不阻代**（ADR-073 D9，源码钉 12）。
        let mut broken = model_of(
            vec![group(5, "/1RX-RM03-R301", &[7, 8])],
            vec![
                inst(7, "missing", 0.0, (0.0, 1.0)),
                inst(8, "box", 0.0, (0.0, 1.0)),
            ],
            meshes,
        );
        let before = broken.geometry_digest.clone();
        broken.warm_meshes(dir.path()).await.expect(
            "a panel whose mesh cannot be read degrades the generation, it does not block it",
        );
        assert_eq!(broken.stats().mesh_warm_failed, 1);
        assert!(
            broken.panel(r(7)).is_none() && broken.panel(r(8)).is_some(),
            "7 搬出有几何那一侧，8 照旧"
        );
        assert_eq!(broken.missing_panels, vec![r(7)], "7 进保护集");
        assert_eq!(broken.problems.len(), 1);
        assert!(
            broken.problems[0].contains("stage=mesh-warm")
                && broken.problems[0].contains(&format!("panel={}", r(7))),
            "{:?}",
            broken.problems
        );
        assert_ne!(
            broken.geometry_digest, before,
            "候选集变了，几何摘要（input_version 的一部分）随之重算"
        );
        assert!(
            matches!(lifecycle_for(&broken), ResidentLifecycle::Degraded { .. }),
            "带缺口的模型 = degraded"
        );
    }

    /// 几何侧的口径（ADR-073 D9，2026-09-16；取代共识 D-A (a) 的「有行却不可用挡参照」）：
    /// **从未生成**与**有几何行却不可用**的在册面板一律只留痕、不阻代——它们不进索引、逐根写边
    /// 时是保护集。此前后者整份 Err → resident `Blocked` → 之后每个任务的全部根判死，
    /// 一块坏面板换整库房间不算，与「一处输入缺失」的分量不成比例。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn eager_mesh_warm_degrades_on_unusable_geometry_and_never_generated_panels_alike() {
        let dir = tempfile::tempdir().unwrap();
        box_mesh()
            .ser_to_file(&dir.path().join("box.mesh"))
            .unwrap();

        // 面板 7 有可用几何；8、9 在册但一条几何行都没有（从未生成）。
        let mut sparse = model_of(
            groups(),
            vec![inst(7, "box", 0.0, (0.0, 1.0))],
            Arc::default(),
        );
        assert!(
            sparse.missing_panels.contains(&r(8)) && sparse.unusable_panels.is_empty(),
            "夹具前提：8/9 是「从未生成」而不是「不可用」: {:?}",
            sparse.missing_panels
        );
        sparse
            .warm_meshes(dir.path())
            .await
            .expect("从未生成的面板只留痕，不阻整代");
        let stats = sparse.stats();
        assert_eq!(
            (
                stats.mesh_keys_expected,
                stats.mesh_keys_warmed,
                stats.mesh_warm_failed
            ),
            (1, 1, 0)
        );
        assert_eq!(stats.missing_panels, 2, "留痕照旧：8、9 在指标里点名");
        assert!(
            sparse.problems.is_empty()
                && matches!(lifecycle_for(&sparse), ResidentLifecycle::Ready { .. }),
            "从未生成不是缺口：没有边可陈旧，几何到来时随它的根算；模型 ready"
        );

        // 面板 9 有几何行、包围盒不可用（NaN）→ 只留痕，理由点名 stage=geometry；不阻代。
        let mut unusable = model_of(
            groups(),
            vec![
                inst(7, "box", 0.0, (0.0, 1.0)),
                inst(9, "box", 0.0, (f32::NAN, 1.0)),
            ],
            Arc::default(),
        );
        assert!(
            unusable.unusable_panels.contains(&r(9)),
            "夹具前提：9 不可用"
        );
        unusable
            .warm_meshes(dir.path())
            .await
            .expect("不可用几何只留痕，不阻代（ADR-073 D9）");
        assert!(
            unusable.panel(r(9)).is_none() && unusable.missing_panels.contains(&r(9)),
            "9 不进有几何那一侧，进保护集"
        );
        let problems = unusable.problems.join("\n");
        assert!(
            problems.contains("stage=geometry")
                && problems.contains("reason=invalid-geometry")
                && problems.contains(&format!("panel={}", r(9))),
            "{problems}"
        );
        match lifecycle_for(&unusable) {
            ResidentLifecycle::Degraded { problems, .. } => assert_eq!(problems.len(), 1),
            other => panic!("带缺口的模型 = degraded，不是 {other:?}"),
        }
    }

    #[tokio::test]
    async fn mesh_pruning_drops_warmed_keys_that_never_reached_install() {
        let dir = tempfile::tempdir().unwrap();
        box_mesh()
            .ser_to_file(&dir.path().join("box.mesh"))
            .unwrap();
        let meshes: Arc<MeshCache> = Arc::default();
        let mut rooms = ResidentRooms {
            meshes: meshes.clone(),
            ..Default::default()
        };
        let mut installed = model_of(
            vec![group(5, "/1RX-RM03-R301", &[7])],
            vec![inst(7, "box", 0.0, (0.0, 1.0))],
            meshes.clone(),
        );
        installed.warm_meshes(dir.path()).await.unwrap();
        rooms.install(installed);

        let mut abandoned = model_of(
            vec![group(6, "/1RX-RM03-R302", &[8])],
            vec![inst(8, "box", 3.0, (0.0, 1.0))],
            meshes.clone(),
        );
        abandoned.warm_meshes(dir.path()).await.unwrap();
        assert_eq!(meshes.len(), 2);

        rooms.prune_meshes();
        assert_eq!(meshes.len(), 1);
    }

    /// 完成定义 #5 的业务 ready 门（S1）：初始化未完成时，会写房间边的入口拿不到放行——
    /// `Loading` / `Blocked` 结构化 `UPDATING`。`Disabled` / `Unsupported`
    /// 是「本进程没有 resident 体制」，放行走今天的路：开关判定收在状态机里，
    /// `room_model.rs` 不判开关（源码钉 `the_full_rebuild_entry_never_takes_the_resident_model`）。
    /// **`Degraded` 放行**（ADR-073 D10，源码钉 13）：装好了、带着已点名的缺口，计算器照常冻。
    ///
    /// 全局 lifecycle 单例，测完复原；本测试二进制里没有别的用例在运行期碰这几个入口。
    #[test]
    fn the_ready_gate_returns_structured_updating_until_the_model_is_ready() {
        let _scope = TestLifecycleScope::enter();

        mark_loading("mesh-warm");
        let error = ensure_ready().expect_err("loading 必须拦");
        assert!(
            error.to_string().starts_with(RESIDENT_MODEL_UPDATING),
            "门要给结构化 UPDATING，不是随手一句话: {error}"
        );
        assert!(error.to_string().contains("loading:mesh-warm"), "{error}");

        set_lifecycle(ResidentLifecycle::Blocked {
            problems: vec!["建模失败".into()],
        });
        assert!(ensure_ready().is_err(), "blocked 没有可信的当前代");

        set_lifecycle(ResidentLifecycle::Degraded {
            generation: "g1".into(),
            problems: vec!["dbnum=6003 stage=source reason=missing-desi-file name=SCBDESI".into()],
        });
        assert!(
            ensure_ready().is_ok(),
            "degraded = 装好了、带着已点名的缺口：计算器照常冻，缺口在保护集 / 不在册（ADR-073 D10）"
        );

        set_lifecycle(ResidentLifecycle::Ready {
            generation: "g2".into(),
            completed_at: String::new(),
        });
        assert!(ensure_ready().is_ok());

        mark_disabled("configuration");
        assert!(ensure_ready().is_ok(), "关着 = 没有体制，走今天的路，不拦");
        if crate::options::room_membership() {
            mark_disabled(STARTUP_NOT_EVALUATED_SOURCE);
            let pending_err = ensure_ready().expect_err("启动尚未评估不得冒充已禁用放行");
            assert!(
                pending_err.to_string().starts_with(RESIDENT_MODEL_UPDATING),
                "{pending_err}"
            );
        }
        mark_unsupported("project_hd/project_hh feature is absent");
        assert!(ensure_ready().is_ok());
    }
    /// ADR-073 D12：重建没成时留旧代继续算，`Degraded` 记一条 `stage=refresh` 缺口——同一条只留最新，
    /// 不随每个任务开工一次次堆；代号是计算输入摘要（与 `lifecycle_for` 同一个字串），模型自带的缺口原样在前。
    #[test]
    fn a_failed_refresh_keeps_the_previous_generation_and_exactly_one_refresh_problem() {
        let mut previous = model_of(
            groups(),
            vec![inst(7, "box", 0.0, (0.0, 1.0))],
            Arc::default(),
        );
        previous
            .problems
            .push("dbnum=6003 stage=source reason=missing-desi-file name=SCBDESI".into());
        let ResidentLifecycle::Degraded {
            generation,
            problems,
        } = lifecycle_after_refresh_failure(&previous, "boom 1")
        else {
            panic!("留旧代 = degraded");
        };
        assert_eq!(generation, previous.input_version());
        assert_eq!(problems.len(), 2);
        assert_eq!(
            problems[0],
            "dbnum=6003 stage=source reason=missing-desi-file name=SCBDESI"
        );
        assert!(
            problems[1].starts_with("stage=refresh") && problems[1].contains("boom 1"),
            "{problems:?}"
        );
        // 上一次的 refresh 缺口若混进模型缺口里，再失败一次也只留最新那一条。
        previous.problems = problems;
        let ResidentLifecycle::Degraded { problems, .. } =
            lifecycle_after_refresh_failure(&previous, "boom 2")
        else {
            panic!("留旧代 = degraded");
        };
        assert_eq!(problems.len(), 2, "同一条只留最新一次: {problems:?}");
        assert!(
            problems[1].contains("boom 2") && !problems.iter().any(|p| p.contains("boom 1")),
            "{problems:?}"
        );
        match lifecycle_for(&previous) {
            ResidentLifecycle::Degraded { generation: g, .. } => assert_eq!(g, generation),
            other => panic!("{other:?}"),
        }
    }

    /// 源码钉（ADR-073 D12）：任务开工前对齐接在每一处冻计算器 / 冻代号**之前**——批次执行体的模型半边、
    /// ModelOnly 执行体（启动追平 `model_sesno → 文件最新` 与 `model/rebuild` 都走它——此前漏了，停机期间
    /// 新增 / 搬走的面板进不了常驻）、初始化双 lane 的模型半边、读透侧 ensure 的准入（启动房间屏障那一档
    /// 显式带代号，不换）；探针不得起 `E3dModelService`（那一步整套装 schema，每个任务开工付一次就把任务拖垮）。
    #[test]
    fn the_task_start_refresh_precedes_every_calculator_freeze_and_stays_cheap() {
        let worker = include_str!("../data_interface/batch_worker.rs");
        // 两个执行体各自一段：从函数头到第一个顶格 `}`（LF / CRLF 都认），别让后一个函数的字样替前一个作证。
        fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
            let body = source.split_once(start).expect("执行体").1;
            let end = body
                .find("\n}\r\n")
                .or_else(|| body.find("\n}\n"))
                .expect("函数总有结尾");
            &body[..end]
        }
        for (label, start) in [
            ("批次执行体", "async fn execute_frozen_batch_body("),
            ("ModelOnly 执行体", "async fn execute_model_only_body("),
        ] {
            let body = function_body(worker, start);
            let refresh = body
                .find("refresh_room_reference_before_task(job.dbnum)")
                .unwrap_or_else(|| panic!("{label}的模型半边开工前必须对齐常驻房间模型: {body}"));
            let side_actions = body
                .find("run_model_side_actions(env, mgr, &side_actions)")
                .unwrap_or_else(|| panic!("{label}: 位姿 / 删除 / 级联"));
            let worklist = body
                .find("run_unit_worklist(")
                .unwrap_or_else(|| panic!("{label}: 单元工作单"));
            assert!(
                refresh < side_actions && refresh < worklist,
                "{label}: 对齐必须早于冻计算器的每一处"
            );
            // 一任务一台（B/T1）：本任务的计算器在对齐之后、单元工作单之前冻一次，并真的传进去。
            let freeze = body
                .find("TaskRoomCalculator::freeze()")
                .unwrap_or_else(|| panic!("{label}: 对齐之后冻本任务那一台: {body}"));
            assert!(
                refresh < freeze && freeze < worklist,
                "{label}: 冻在对齐之后、单元工作单之前"
            );
            assert!(
                body[worklist..].contains("&rooms,"),
                "{label}: 冻好的那台要传给单元工作单，不许它自己再冻: {body}"
            );
        }

        let init = include_str!("../data_interface/dbnum_initialize.rs");
        let half = init
            .split_once("async fn model_half_inner(")
            .expect("初始化模型半边")
            .1;
        assert!(
            half.find("refresh_room_reference_before_task(dbnum)")
                .expect("初始化对齐")
                < half
                    .find("frozen_room_calculator()")
                    .expect("初始化冻计算器"),
            "初始化双 lane 的模型半边先对齐再冻"
        );

        let ensure = include_str!("../data_interface/model_dbnum_ensure.rs");
        let refresh = ensure
            .find("refresh_room_reference_before_task(dbnum)")
            .expect("ensure 准入对齐");
        let generation = ensure
            .find("required_room_generation()?;")
            .expect("ensure 准入冻代号");
        assert!(refresh < generation, "代号在对齐之后冻");
        assert!(
            ensure[..refresh].contains("explicit_room_generation().is_none()"),
            "启动房间屏障那一档不换代"
        );

        let topology = include_str!("room_topology.rs");
        let probe = topology
            .split_once("pub(crate) async fn latest_frozen_sources(")
            .expect("探针")
            .1
            .split_once("\n}\n")
            .expect("函数总有结尾")
            .0;
        assert!(
            !probe.contains("E3dModelService::from_current")
                && !probe.contains("from_frozen_sources(")
                && !probe.contains("open_from_env"),
            "探针不装 schema、不起 E3D 服务: {probe}"
        );
    }

    /// 源码钉（审核 P3-7）：在册视图之差只算一遍——`ResidentRooms::install` 算的那一份随
    /// `StartupInitOutcome::diff` 带出来，`refresh_before_task` 拿它写日志与换代回执，不再对同两份
    /// 视图调第二次 `TopologyDiff::between`。两个启动装载器都要把 `install()` 的 `diff` 接住、不许 `.model` 丢掉。
    #[test]
    fn the_task_start_refresh_reuses_the_install_diff_instead_of_computing_it_twice() {
        let source = include_str!("room_resident.rs")
            .split_once("\n#[cfg(test)]")
            .expect("production code precedes the test modules")
            .0;
        fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
            let body = source.split_once(start).expect("函数头").1;
            let end = body
                .find("\n}\r\n")
                .or_else(|| body.find("\n}\n"))
                .expect("函数总有结尾");
            &body[..end]
        }
        let refresh = function_body(source, "pub(crate) async fn refresh_before_task(");
        assert!(
            !refresh.contains("TopologyDiff::between("),
            "开工前对齐不自己再算一遍在册视图之差: {refresh}"
        );
        assert!(
            refresh.contains("let diff = outcome.diff;"),
            "用 install() 顺手算的那一份: {refresh}"
        );
        for installer in [
            "async fn initialize_file_backed_at_startup(",
            "async fn initialize_latest_at_startup(",
        ] {
            let body = function_body(source, installer);
            let destructures = body.contains("let InstallOutcome { model, diff, panels } =")
                || body.contains("let InstallOutcome {\n        model,\n        diff,\n        panels,\n    } =")
                || body.contains(
                    "let InstallOutcome {\r\n        model,\r\n        diff,\r\n        panels,\r\n    } =",
                );
            assert!(
                destructures && body.contains("diff,") && body.contains("panels,"),
                "{installer} 要把 install() 的 diff 与 panels 接进回执，不许 `.model` 丢掉: {body}"
            );
        }
        assert_eq!(
            source.matches("TopologyDiff::between(").count(),
            2,
            "生产代码里只剩两处算差：启动对比（StartupRoomPlan）与 install()"
        );
    }

    /// 源码钉（审核 P3-8）：开工前对齐**不许在空间串行锁里调**。`refresh_before_task` 的装载走
    /// `initialize_file_backed_at_startup`，那里取 `spatial_state::lock_spatial_serial()` 整份替换，而那是一把
    /// tokio Mutex、不可重入——持着它调开工前对齐 = 自锁，不报错、任务永远收不了尾。钉法：全仓生产代码
    /// （每个文件到第一个内联 `#[cfg(test)] mod … {` 为止）里每一处 `refresh_before_task()` /
    /// `refresh_room_reference_before_task(` 的调用，所在函数体全文不含 `lock_spatial_serial(`；调用点就是已知的
    /// 五处（适配层转手、两个执行体、初始化模型半边、ensure 准入），新调用点先确认不在锁内再进这张表；
    /// 装载器那一处持锁照旧在——它是这条规矩的由来。
    #[test]
    fn the_task_start_refresh_is_never_called_under_the_spatial_serial_lock() {
        /// 递归遍历 `dir` 下的所有 `.rs` 文件，交给 `visit` 看路径与全文。
        fn each_rs_file(dir: &std::path::Path, visit: &mut impl FnMut(&std::path::Path, &str)) {
            let entries = std::fs::read_dir(dir)
                .unwrap_or_else(|error| panic!("读取目录 {} 失败: {error}", dir.display()));
            for entry in entries {
                let path = entry.expect("目录项不可读").path();
                if path.is_dir() {
                    each_rs_file(&path, visit);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let text = std::fs::read_to_string(&path)
                        .unwrap_or_else(|error| panic!("读取 {} 失败: {error}", path.display()));
                    visit(&path, &text);
                }
            }
        }
        /// 生产代码段：到第一个 `#[cfg(test)]` 紧跟内联 `mod xxx {` 为止；外置的 `#[cfg(test)] mod xxx;`
        /// 只是声明，不截（`data_interface/mod.rs` 那种后面还有生产代码）。
        fn production_part(text: &str) -> &str {
            const ATTRIBUTE: &str = "#[cfg(test)]";
            let mut from = 0;
            while let Some(found) = text[from..].find(ATTRIBUTE) {
                let at = from + found;
                let line = text[at + ATTRIBUTE.len()..]
                    .trim_start()
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .trim();
                let line = line
                    .strip_prefix("pub(crate) ")
                    .or_else(|| line.strip_prefix("pub "))
                    .unwrap_or(line);
                if line.starts_with("mod ") && line.ends_with('{') {
                    return &text[..at];
                }
                from = at + ATTRIBUTE.len();
            }
            text
        }
        /// 调用点所在的函数：往前找最近一行以 `[pub[(crate)]] [async] fn` 开头的函数头，函数体到与函数头
        /// 同缩进的 `}` 为止（LF / CRLF 都认）。
        fn enclosing_fn(production: &str, call_at: usize) -> (String, &str) {
            let mut header = None;
            let mut offset = 0;
            for line in production[..call_at].split_inclusive('\n') {
                let trimmed = line.trim_start();
                let indent = line.len() - trimmed.len();
                let signature = trimmed
                    .strip_prefix("pub(crate) ")
                    .or_else(|| trimmed.strip_prefix("pub(super) "))
                    .or_else(|| trimmed.strip_prefix("pub "))
                    .unwrap_or(trimmed);
                let signature = ["const ", "async ", "unsafe "]
                    .iter()
                    .fold(signature, |s, prefix| s.strip_prefix(prefix).unwrap_or(s));
                if let Some(rest) = signature.strip_prefix("fn ") {
                    let name = rest
                        .split(|c: char| c == '(' || c == '<')
                        .next()
                        .unwrap_or_default()
                        .to_string();
                    header = Some((offset, indent, name));
                }
                offset += line.len();
            }
            let (start, indent, name) = header.expect("调用点总在某个函数里");
            let closing = format!("\n{}}}", " ".repeat(indent));
            let body = &production[start..];
            let mut from = 0;
            let end = loop {
                let found = body[from..]
                    .find(&closing)
                    .unwrap_or_else(|| panic!("函数 {name} 总有结尾"));
                let at = from + found + closing.len();
                match body.as_bytes().get(at) {
                    None | Some(b'\r') | Some(b'\n') => break at,
                    _ => from = at,
                }
            };
            (name, &body[..end])
        }

        let src_root = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
        let mut sites = Vec::new();
        each_rs_file(&src_root, &mut |path, text| {
            let production = production_part(text);
            let file = path
                .strip_prefix(&src_root)
                .expect("src 之下")
                .to_string_lossy()
                .replace('\\', "/");
            for call in [
                "refresh_before_task()",
                "refresh_room_reference_before_task(",
            ] {
                for (at, _) in production.match_indices(call) {
                    let line_start = production[..at].rfind('\n').map_or(0, |i| i + 1);
                    let line = production[line_start..].trim_start();
                    if line.starts_with("//") || production[..at].ends_with("fn ") {
                        continue; // 注释里的提及、函数定义本身
                    }
                    let (name, body) = enclosing_fn(production, at);
                    assert!(
                        !body.contains("lock_spatial_serial("),
                        "{file}::{name} 持着空间串行锁调开工前对齐 = 自锁（装载在 lock_spatial_serial 里整份替换，\
                         tokio Mutex 不可重入）: {body}"
                    );
                    let site = format!("{file}::{name}");
                    if !sites.contains(&site) {
                        sites.push(site);
                    }
                }
            }
        });
        sites.sort();
        assert_eq!(
            sites,
            [
                "data_interface/batch_worker.rs::execute_frozen_batch_body",
                "data_interface/batch_worker.rs::execute_model_only_body",
                "data_interface/dbnum_initialize.rs::model_half_inner",
                "data_interface/model_dbnum_ensure.rs::start_with_purpose",
                "data_interface/on_demand_model.rs::align_room_reference_before_generate",
                "fast_model/model_db_adapter.rs::refresh_room_reference_before_task",
            ],
            "开工前对齐的生产调用点变了：新调用点先确认它（与它的调用方）不在 lock_spatial_serial 之内，再进这张表"
        );

        // 规矩的由来：装载器持锁照旧在，`refresh_before_task` 确实经它装载。
        let own = production_part(include_str!("room_resident.rs"));
        let refresh_at = own
            .find("pub(crate) async fn refresh_before_task(")
            .expect("开工前对齐");
        let (_, refresh) = enclosing_fn(own, refresh_at + "pub(crate) async fn ".len());
        assert!(
            refresh.contains("initialize_file_backed_at_startup(")
                && !refresh.contains("lock_spatial_serial("),
            "开工前对齐经装载器换代、自己不持锁: {refresh}"
        );
        let installer_at = own
            .find("async fn initialize_file_backed_at_startup(")
            .expect("装载器");
        let (_, installer) = enclosing_fn(own, installer_at + "async fn ".len());
        assert!(
            installer.contains("lock_spatial_serial().await"),
            "装载器在空间串行锁里整份替换——这条规矩因它而立: {installer}"
        );
    }

    /// 审核 P3-6：同一文件版本 composite 下重建连续失败按指数退避（30s 起翻倍、10min 封顶）；composite 变了
    /// = 输入变了，立刻再试、从 1 数起；冷却期一到照样再试（暂时性故障照样自愈，不是永久跳过）。
    #[test]
    fn a_failed_rebuild_backs_off_under_the_same_composite_and_rearms_when_the_files_move() {
        let t0 = Instant::now();
        let first = RebuildBackoff::after_failure(None, "k1", "mdb unreadable".into(), t0);
        assert_eq!(first.failures, 1);
        assert_eq!(first.retry_at, t0 + REBUILD_BACKOFF_BASE);
        assert_eq!(
            first.remaining("k1", t0),
            Some(REBUILD_BACKOFF_BASE),
            "冷却期内同一 composite 不重建"
        );
        assert_eq!(
            first.remaining("k1", t0 + REBUILD_BACKOFF_BASE / 2),
            Some(REBUILD_BACKOFF_BASE / 2)
        );
        assert_eq!(
            first.remaining("k2", t0),
            None,
            "composite 变了 = 输入变了，立刻再试"
        );
        assert_eq!(
            first.remaining("k1", t0 + REBUILD_BACKOFF_BASE),
            None,
            "冷却期一到再试——暂时性故障照样自愈"
        );

        let at = t0 + REBUILD_BACKOFF_BASE;
        let second = RebuildBackoff::after_failure(Some(&first), "k1", "still".into(), at);
        assert_eq!(second.failures, 2, "同一 composite 累加");
        assert_eq!(second.retry_at, at + REBUILD_BACKOFF_BASE * 2, "翻倍");
        assert_eq!(second.last_error, "still");
        let moved = RebuildBackoff::after_failure(Some(&second), "k2", "other".into(), at);
        assert_eq!(moved.failures, 1, "换了 composite 从 1 数起");
        assert_eq!(moved.retry_at, at + REBUILD_BACKOFF_BASE);

        assert_eq!(RebuildBackoff::cooldown(0), REBUILD_BACKOFF_BASE, "0 当 1");
        assert_eq!(RebuildBackoff::cooldown(1), REBUILD_BACKOFF_BASE);
        assert_eq!(RebuildBackoff::cooldown(2), REBUILD_BACKOFF_BASE * 2);
        assert_eq!(RebuildBackoff::cooldown(3), REBUILD_BACKOFF_BASE * 4);
        assert_eq!(
            RebuildBackoff::cooldown(6),
            REBUILD_BACKOFF_CAP,
            "30s × 2^5 = 16min → 封顶 10min"
        );
        assert_eq!(
            RebuildBackoff::cooldown(u32::MAX),
            REBUILD_BACKOFF_CAP,
            "不溢出"
        );

        let health = second.health(at + Duration::from_secs(10));
        assert_eq!(health["failures"], 2);
        assert_eq!(health["key"], "k1");
        assert_eq!(health["last_error"], "still");
        assert_eq!(
            health["retry_in_ms"],
            (REBUILD_BACKOFF_BASE * 2 - Duration::from_secs(10)).as_millis() as u64
        );
        let deferred = RoomReferenceRefresh::Deferred {
            key: "k1".into(),
            error: "still".into(),
            kept_previous: false,
            failures: 2,
            retry_in_ms: 50_000,
        };
        let line = deferred.log_line().expect("退避要在任务日志里说一句");
        assert!(
            line.contains("连续失败 2 次") && line.contains("50000ms") && line.contains("blocked"),
            "{line}"
        );
    }

    #[test]
    fn degraded_self_heal_respects_built_at_cooldown_and_exponential_probe_backoff() {
        note_degraded_probe_settled();
        let built = Instant::now();
        assert!(
            !degraded_self_heal_due(built, "k1", built + Duration::from_secs(5)),
            "刚建完 30s 内连发任务不重复重探"
        );
        let t1 = built + REBUILD_BACKOFF_BASE;
        assert!(
            degraded_self_heal_due(built, "k1", t1),
            "过 30s 允许重探自愈"
        );
        note_degraded_probe_unchanged("k1", t1);
        assert!(!degraded_self_heal_due(
            built,
            "k1",
            t1 + Duration::from_secs(10)
        ));
        let t2 = t1 + REBUILD_BACKOFF_BASE;
        assert!(degraded_self_heal_due(built, "k1", t2));
        note_degraded_probe_unchanged("k1", t2);
        assert!(
            !degraded_self_heal_due(built, "k1", t2 + REBUILD_BACKOFF_BASE),
            "第二次无变化重探退避翻倍到 60s"
        );
        assert!(degraded_self_heal_due(
            built,
            "k1",
            t2 + REBUILD_BACKOFF_BASE * 2
        ));
        assert!(
            degraded_self_heal_due(built, "k2", t2 + Duration::from_secs(1)),
            "换了 composite 不继承旧键的退避"
        );
        note_degraded_probe_settled();
    }

    /// 源码钉（审核 P3-6）：退避判在重建之前、只看探针给的 composite；建成了清账、没建成记账；这本账只有
    /// `refresh_before_task` 一处写（启动装载器失败不记——进程起来后第一个任务总要亲自试一次，那就是自愈的机会）。
    #[test]
    fn the_task_start_refresh_backs_off_before_rebuilding_and_settles_the_ledger_on_both_outcomes()
    {
        let source = include_str!("room_resident.rs")
            .split_once("\n#[cfg(test)]")
            .expect("production code precedes the test modules")
            .0;
        let refresh = source
            .split_once("pub(crate) async fn refresh_before_task(")
            .expect("函数头")
            .1;
        let end = refresh
            .find("\n}\r\n")
            .or_else(|| refresh.find("\n}\n"))
            .expect("函数总有结尾");
        let refresh = &refresh[..end];
        let probe = refresh.find("latest_frozen_sources().await").expect("探针");
        let deferred = refresh
            .find("RoomReferenceRefresh::Deferred {")
            .expect("退避回执");
        let rebuild = refresh
            .find("initialize_file_backed_at_startup(")
            .expect("重建");
        assert!(
            probe < deferred && deferred < rebuild,
            "退避判在探针之后、重建之前: {refresh}"
        );
        assert!(
            refresh.contains("backoff.remaining(&probe.composite, started)"),
            "只看探针给的 composite: {refresh}"
        );
        assert!(
            refresh.contains("set_rebuild_backoff(None);"),
            "建成了清账: {refresh}"
        );
        let record = refresh
            .find("RebuildBackoff::after_failure(")
            .expect("没建成记账");
        assert!(
            rebuild < record && refresh[record..].contains("&probe.composite,"),
            "记账在重建之后、对着探针给的同一 composite: {refresh}"
        );
        assert_eq!(
            source.matches("set_rebuild_backoff(").count(),
            3,
            "退避账只有 refresh_before_task 写（定义 + 清账 + 记账）"
        );
        assert_eq!(
            source.matches("RebuildBackoff::after_failure(").count(),
            1,
            "记账只在 refresh_before_task 的 Err 臂"
        );
    }

    /// 参照行只动 `resident_reference` 一格：空间凭据原样，`room_model` 那种按字段投影的读法
    /// 不受影响；读回来逐字相等。
    #[tokio::test]
    async fn resident_reference_roundtrips_and_leaves_the_spatial_stamp_alone() {
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("room_resident")
            .use_db("reference")
            .await
            .unwrap();
        db.query(
            "UPSERT room_build:main SET spatial_epoch = 355, tree_entries = 105650, \
             rebuild_required = false, built_at = time::now();",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        assert!(read_resident_reference_on(&db).await.unwrap().is_none());

        let model = model_of(groups(), vec![], Arc::default())
            .with_source_tokens(vec!["tok-a".into(), "tok-b".into()]);
        let reference = ResidentReference::for_model(&model);
        assert_eq!(reference.form, "published");
        assert_eq!((reference.rooms, reference.registered_panels), (2, 3));
        write_resident_reference_on(&db, &reference).await.unwrap();
        assert_eq!(
            read_resident_reference_on(&db).await.unwrap(),
            Some(reference.clone())
        );

        #[derive(serde::Deserialize)]
        struct Stamp {
            spatial_epoch: u64,
            tree_entries: u64,
            rebuild_required: Option<bool>,
        }
        let mut response = db
            .query("SELECT spatial_epoch, tree_entries, rebuild_required FROM room_build:main;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let stamps: Vec<Stamp> = response.take(0).unwrap();
        assert_eq!(stamps.len(), 1);
        assert_eq!(
            (
                stamps[0].spatial_epoch,
                stamps[0].tree_entries,
                stamps[0].rebuild_required
            ),
            (355, 105650, Some(false)),
            "空间凭据一格没动"
        );

        // 再写一次是覆盖，不是追加。
        let mut newer = reference.clone();
        newer.digest = "other".into();
        write_resident_reference_on(&db, &newer).await.unwrap();
        assert_eq!(read_resident_reference_on(&db).await.unwrap(), Some(newer));
    }

    #[test]
    fn plan_startup_covers_no_reference_unchanged_apply_mismatch_and_unreadable() {
        let current_published = model_of(groups(), vec![], Arc::default());
        assert_eq!(
            plan_startup(None, &current_published, None),
            StartupRoomPlan::NoReference
        );

        let mut same = ResidentReference::for_model(&current_published);
        assert_eq!(
            plan_startup(Some(&same), &current_published, None),
            StartupRoomPlan::Unchanged
        );

        // 形态换了：参照说的不是这一路。
        same.form = "latest".into();
        assert_eq!(
            plan_startup(Some(&same), &current_published, None),
            StartupRoomPlan::NoReference
        );

        // 同键摘要不等 = 同一组文件版本拓扑却不同 = 库被动过（两形态同判）。
        let mut tampered = ResidentReference::for_model(&current_published);
        tampered.digest = "not-the-same".into();
        assert!(matches!(
            plan_startup(Some(&tampered), &current_published, None),
            StartupRoomPlan::IntegrityMismatch { .. }
        ));

        // 键不同（文件真前进了）：摘要不等 → 拿旧视图 diff；旧视图读不回来 → 不猜。
        let renamed = vec![
            group(5, "/1RX-RM03-R309", &[7, 8]),
            group(6, "/1RX-RM03-R302", &[9]),
        ];
        let current_latest = ResidentRoomModel::assemble(
            manifest(ResidentForm::Latest, "c2"),
            renamed.clone(),
            map_of(&renamed),
            vec![],
            Arc::default(),
        );
        let old_latest = ResidentRoomModel::assemble(
            manifest(ResidentForm::Latest, "c1"),
            groups(),
            map_of(&groups()),
            vec![],
            Arc::default(),
        );
        let reference = ResidentReference::for_model(&old_latest);
        let plan = plan_startup(Some(&reference), &current_latest, Some(Ok(&old_latest.map)));
        let StartupRoomPlan::Apply(diff) = &plan else {
            panic!("{plan:?}");
        };
        assert_eq!(diff.renumbered_rooms.len(), 1);
        assert!(plan.summary().starts_with("对比 → "), "{}", plan.summary());
        assert_eq!(
            plan_startup(
                Some(&reference),
                &current_latest,
                Some(Err("checksum".into()))
            ),
            StartupRoomPlan::ReferenceUnreadable("checksum".into())
        );
        assert!(matches!(
            plan_startup(Some(&reference), &current_latest, None),
            StartupRoomPlan::ReferenceUnreadable(_)
        ));
    }

    /// d-42：摄入侧不再是恒等式——键不同就拿旧视图 diff，与读透同一张臂表；`IntegrityMismatch`
    /// 只留给「同键不等」，两形态同判，旧视图给了也不看。回退到「摄入侧摘要不等即 mismatch」即红。
    #[test]
    fn plan_startup_diffs_by_key_in_both_forms_and_reserves_mismatch_for_the_same_key() {
        let old = model_of(groups(), vec![], Arc::default());
        assert_eq!(old.manifest.form, ResidentForm::Published);
        let renamed = vec![
            group(5, "/1RX-RM03-R309", &[7, 8]),
            group(6, "/1RX-RM03-R302", &[9]),
        ];
        let current = ResidentRoomModel::assemble(
            manifest(ResidentForm::Published, "m2"),
            renamed.clone(),
            map_of(&renamed),
            vec![],
            Arc::default(),
        );
        let reference = ResidentReference::for_model(&old);
        assert_ne!(reference.key, current.manifest.key);

        let plan = plan_startup(Some(&reference), &current, Some(Ok(&old.map)));
        let StartupRoomPlan::Apply(diff) = &plan else {
            panic!("摄入侧键不同必须走 diff，不是 IntegrityMismatch: {plan:?}");
        };
        assert_eq!(diff.renumbered_rooms.len(), 1);
        assert!(diff.removed_panels.is_empty() && diff.recalc_panels.is_empty());
        assert!(matches!(
            plan_startup(Some(&reference), &current, None),
            StartupRoomPlan::ReferenceUnreadable(_)
        ));
        assert_eq!(
            plan_startup(Some(&reference), &current, Some(Err("checksum".into()))),
            StartupRoomPlan::ReferenceUnreadable("checksum".into())
        );

        let mut same_key = ResidentReference::for_model(&current);
        same_key.digest = "tampered".into();
        assert!(matches!(
            plan_startup(Some(&same_key), &current, Some(Ok(&old.map))),
            StartupRoomPlan::IntegrityMismatch { .. }
        ));
        let current_latest = ResidentRoomModel::assemble(
            manifest(ResidentForm::Latest, "c1"),
            renamed.clone(),
            map_of(&renamed),
            vec![],
            Arc::default(),
        );
        let mut latest_same_key = ResidentReference::for_model(&current_latest);
        latest_same_key.digest = "tampered".into();
        assert!(matches!(
            plan_startup(Some(&latest_same_key), &current_latest, Some(Ok(&old.map))),
            StartupRoomPlan::IntegrityMismatch { .. }
        ));
    }
    /// 改列只碰交集里面板的边：`room_num` 变、边 id 不变、别的房间与不在交集的面板原样。
    #[tokio::test]
    async fn renumber_statements_change_only_the_room_num_column_of_the_intersection() {
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("room_resident").use_db("renumber").await.unwrap();
        db.query(
            "CREATE pe:24384_1 SET noun = 'FRMW'; CREATE pe:24384_2 SET noun = 'FRMW'; \
             CREATE pe:24384_7 SET noun = 'PANE'; CREATE pe:24384_8 SET noun = 'PANE'; CREATE pe:24384_11 SET noun = 'PANE'; \
             CREATE pe:24384_5 SET noun = 'EQUI'; CREATE pe:24384_6 SET noun = 'BOX'; CREATE pe:24384_9 SET noun = 'EQUI'; CREATE pe:24384_12 SET noun = 'EQUI'; \
             INSERT RELATION INTO room_panel_relate [{ id: room_panel_relate:⟨24384_1_24384_7⟩, in: pe:24384_1, out: pe:24384_7, room_num: 'R301' }]; \
             RELATE pe:24384_1->room_panel_relate->pe:24384_8 SET room_num = 'R301'; \
             RELATE pe:24384_2->room_panel_relate->pe:24384_11 SET room_num = 'R302'; \
             INSERT RELATION INTO room_relate [{ id: room_relate:⟨24384_7_24384_5⟩, in: pe:24384_7, out: pe:24384_5, room_num: 'R301' }]; \
             RELATE pe:24384_7->room_relate->pe:24384_6 SET room_num = 'R301'; \
             RELATE pe:24384_8->room_relate->pe:24384_9 SET room_num = 'R301'; \
             RELATE pe:24384_11->room_relate->pe:24384_12 SET room_num = 'R302';",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let statements = render_renumber_statements(&RoomRenumber {
            room: r(1),
            old_num: "R301".into(),
            new_num: "R309".into(),
            panels: vec![r(7)],
        });
        assert_eq!(statements.len(), 2);
        db.query(format!(
            "BEGIN TRANSACTION; {} COMMIT TRANSACTION;",
            statements.join(" ")
        ))
        .await
        .expect("transport")
        .check()
        .expect("statements");

        async fn room_nums(
            db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
            sql: &str,
        ) -> Vec<String> {
            let mut response = db.query(sql).await.unwrap().check().unwrap();
            let mut nums: Vec<String> = response.take(0).unwrap();
            nums.sort();
            nums
        }
        assert_eq!(
            room_nums(&db, "SELECT VALUE room_num FROM pe:24384_7->room_relate;").await,
            vec!["R309", "R309"],
            "7 的两条成员边改列"
        );
        assert_eq!(
            room_nums(
                &db,
                "SELECT VALUE room_num FROM pe:24384_7<-room_panel_relate;"
            )
            .await,
            vec!["R309"],
            "7 的房间边改列"
        );
        assert_eq!(
            room_nums(&db, "SELECT VALUE room_num FROM pe:24384_8->room_relate;").await,
            vec!["R301"],
            "8 不在交集里，原样"
        );
        assert_eq!(
            room_nums(&db, "SELECT VALUE room_num FROM pe:24384_11->room_relate;").await,
            vec!["R302"],
            "别的房间原样"
        );
        let ids = room_nums(&db, "SELECT VALUE <string>id FROM pe:24384_7->room_relate;").await;
        assert!(
            ids.iter().any(|id| id.contains("24384_7_24384_5")),
            "边 id 不动: {ids:?}"
        );
        let edges: Vec<surrealdb::sql::Thing> = db
            .query("SELECT VALUE id FROM room_relate;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(edges.len(), 4, "改列不增删边");
    }

    /// 回退即红：归属路径只许经 [`ensure_current`]（它内部是唯一调 [`ResidentRooms::for_membership`]
    /// 的地方）取模型，不许自己摸进程单例、两代或点名形态。
    ///
    /// 启动对比（`room_startup.rs`）的换代点走的就是 `ensure_current`；哪一路由
    /// `data_face()` 决定，代码里出现 `ResidentForm::Latest` 就是绕开了这个决定。注释可以提
    /// ——`room_model.rs` 的凭据读法就在注释里点名 `resident_blocked` 为什么会先于全量重建
    /// 把行建出来。
    #[test]
    fn membership_paths_only_take_the_model_through_for_membership() {
        for (name, source) in [("room_model.rs", include_str!("room_model.rs"))] {
            let mentions: Vec<&str> = source
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .filter(|line| {
                    line.contains("room_resident")
                        || line.contains("ResidentRooms")
                        || line.contains("resident_rooms()")
                })
                .collect();
            for line in &mentions {
                assert!(
                    !line.contains(".generations(")
                        && !line.contains("ResidentForm::Latest")
                        && !line.contains("resident_rooms()"),
                    "{name}: 归属路径不得直接摸进程单例、两代或点名形态: {line}"
                );
            }
            if !mentions.is_empty() {
                assert!(
                    source.contains("for_membership(") || source.contains("ensure_current("),
                    "{name}: 用了常驻模型却没经 for_membership / ensure_current 取"
                );
            }
        }
    }

    /// `resident_blocked` 只动自己那一格：写原因 / 清成 NONE 都不碰 `resident_reference` 与空间凭据；
    /// 原因里的引号与换行照样往返。
    #[tokio::test]
    async fn resident_blocked_roundtrips_and_leaves_the_rest_of_the_record_alone() {
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("room_resident").use_db("blocked").await.unwrap();
        db.query("UPSERT room_build:main SET spatial_epoch = 355, tree_entries = 105650;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let reference = ResidentReference::for_model(&model_of(groups(), vec![], Arc::default()));
        write_resident_reference_on(&db, &reference).await.unwrap();
        assert_eq!(read_resident_blocked_on(&db).await.unwrap(), None);

        let reason = "发布清单为空（基线没建成）：'不装' \"零间房\" 的模型\n第二行";
        db.query(render_resident_blocked_write(Some(reason)))
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(
            read_resident_blocked_on(&db).await.unwrap().as_deref(),
            Some(reason)
        );
        assert_eq!(
            read_resident_reference_on(&db).await.unwrap(),
            Some(reference.clone()),
            "参照那一格没动"
        );

        db.query(render_resident_blocked_write(None))
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(read_resident_blocked_on(&db).await.unwrap(), None);
        #[derive(serde::Deserialize)]
        struct Stamp {
            spatial_epoch: u64,
            tree_entries: u64,
        }
        let mut response = db
            .query("SELECT spatial_epoch, tree_entries FROM room_build:main;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let stamps: Vec<Stamp> = response.take(0).unwrap();
        assert_eq!(
            (stamps[0].spatial_epoch, stamps[0].tree_entries),
            (355, 105650),
            "空间凭据没动"
        );
        assert_eq!(
            read_resident_reference_on(&db).await.unwrap(),
            Some(reference)
        );
    }

    /// `/health.room_build.resident`：无几何的在册面板按库点名，限定域之外的库单独成一句；
    /// 全在限定域里就没有那一句；启动结局原样带出。
    ///
    /// 这里的 24384 是**退路**——`model_of` 没给文件归属，只好按面板 refno 的头一段报。
    /// 生产两路都给（[`missing_geometry_is_grouped_by_the_file_dbnum_not_the_refno_dbnum`]）。
    #[test]
    fn resident_health_names_unwatched_libraries_with_missing_geometry() {
        let model = model_of(
            groups(),
            vec![inst(7, "mesh-a", 0.0, (0.0, 1.0))],
            Arc::default(),
        );
        let stats = vec![model.stats()];
        let report = StartupInitReport {
            blocked: None,
            summary: Some("[房间初始化] published …".into()),
            expected_dbnums: vec![8000],
            duration_ms: Some(2950),
            rss_bytes: Some(512 * 1024 * 1024),
            at: "2026-09-07T23:59:00+08:00".into(),
        };

        let health = resident_health_from(Some(&report), None, &stats, |dbnum| dbnum != 24384);
        assert_eq!(health["startup"]["blocked"], serde_json::Value::Null);
        assert_eq!(health["startup"]["summary"], "[房间初始化] published …");
        assert_eq!(
            health["last_swap"],
            serde_json::Value::Null,
            "还没换过代：这一格是 null，不是零计数"
        );
        assert_eq!(health["models"].as_array().unwrap().len(), 1);
        assert_eq!(health["models"][0]["form"], "published");
        assert_eq!(health["models"][0]["missing_panels"], 2);
        assert_eq!(
            health["models"][0]["missing_geometry"],
            serde_json::json!([{ "dbnum": 24384, "panels": 2, "watched": false }])
        );
        let notice = health["unwatched_missing_geometry_notice"]
            .as_str()
            .expect("限定域之外的库要点名");
        assert!(
            notice.starts_with("2 块在册面板无几何，来自未监听的库 [24384]"),
            "{notice}"
        );
        assert!(notice.contains("watch_dbnums"), "{notice}");

        let health = resident_health_from(None, None, &stats, |_| true);
        assert_eq!(health["startup"], serde_json::Value::Null);
        assert_eq!(health["models"][0]["missing_geometry"][0]["watched"], true);
        assert_eq!(
            health["unwatched_missing_geometry_notice"],
            serde_json::Value::Null,
            "库都在限定域里：无几何是模型链还没到，不是限定域圈出来的"
        );

        let blocked = StartupInitReport {
            blocked: Some("枚举 MDB 设计库失败".into()),
            summary: None,
            expected_dbnums: Vec::new(),
            duration_ms: None,
            rss_bytes: None,
            at: String::new(),
        };
        let health = resident_health_from(Some(&blocked), None, &[], |_| true);
        assert_eq!(health["startup"]["blocked"], "枚举 MDB 设计库失败");
        assert_eq!(health["models"], serde_json::json!([]));
    }

    /// `/health.room_build.resident.last_swap`（P4）：最近一次换代的 diff 摘要与护栏结论原样带出，
    /// 且与启动那一格互不覆盖。
    #[test]
    fn resident_health_carries_the_last_generation_swap_and_the_guard_verdict() {
        let swap = GenerationSwapReport {
            form: "published".into(),
            key: "abc123".into(),
            diff: Some("removed=1 recalc=2 renumbered_rooms=0 (panels 0)".into()),
            touched_panels: 3,
            matched_targets: 0,
            round_targets: 4,
            guard_fired: true,
            note: Some("账本触发可能漏了".into()),
            at: "2026-09-08T10:00:00+08:00".into(),
        };
        let health = resident_health_from(None, Some(&swap), &[], |_| true);
        assert_eq!(health["last_swap"]["guard_fired"], true);
        assert_eq!(health["last_swap"]["touched_panels"], 3);
        assert_eq!(health["last_swap"]["matched_targets"], 0);
        assert_eq!(health["last_swap"]["round_targets"], 4);
        assert_eq!(
            health["last_swap"]["diff"],
            "removed=1 recalc=2 renumbered_rooms=0 (panels 0)"
        );
        assert_eq!(health["last_swap"]["note"], "账本触发可能漏了");
        assert_eq!(health["startup"], serde_json::Value::Null);
    }

    /// 「无几何按库」报的是**文件**库号，不是面板 refno 的头一段——两套编号：ams7997 里的
    /// 元素 refno 形如 `24381_*`，而 `watch_dbnums` / 发布清单 / 水位说的都是 7997。
    ///
    /// 照 refno 报有两处错，2026-09-08 的真库门（`watch_dbnums=[8000]`）两处都撞上了：
    /// `/health` 把「7997 的 229 块面板」写成「24381」；而 `is_watched` 收到的是 refno 库号，
    /// 拿去问 `watch_scope::admits` 恒假，**被监听**库的面板也会被诬成「来自未监听的库」。
    #[test]
    fn missing_geometry_is_grouped_by_the_file_dbnum_not_the_refno_dbnum() {
        let by_file = vec![
            (7997, vec![group(5, "/1RX-RM03-R301", &[7, 8])]),
            (8000, vec![group(6, "/1RX-RM03-R302", &[9])]),
        ];
        let room_files = room_files_of(&by_file);
        let flat = crate::fast_model::room_topology::flatten_groups_by_file(by_file);
        let map = registered_map(&flat, &keywords(), match_room_name_hd);
        let model = ResidentRoomModel::assemble(
            manifest(ResidentForm::Published, "m1"),
            flat,
            map,
            vec![inst(7, "mesh-a", 0.0, (0.0, 1.0))],
            Arc::default(),
        )
        .with_room_files(room_files);

        assert_eq!(model.missing_panels.len(), 2, "8 与 9 没有几何行");
        assert_eq!(
            model.stats().missing_panels_by_dbnum,
            BTreeMap::from([(7997, 1), (8000, 1)]),
            "键是文件库号；面板 refno 的头一段 24384 一个都不许出现"
        );

        // 限定域说的也是文件库号：7997 未监听要点名，8000 监听着不许算进那一句。
        let health = resident_health_from(None, None, &[model.stats()], |dbnum| dbnum == 8000);
        let notice = health["unwatched_missing_geometry_notice"]
            .as_str()
            .expect("7997 未监听");
        assert!(
            notice.starts_with("1 块在册面板无几何，来自未监听的库 [7997]"),
            "{notice}"
        );

        // 没有文件归属的模型（纯测搭的）退回 refno 头一段，不至于把面板数报成 0。
        assert_eq!(
            model_of(groups(), vec![], Arc::default())
                .stats()
                .missing_panels_by_dbnum,
            BTreeMap::from([(24384, 3)]),
        );
    }

    /// 回执一行：每个文件 `dbnum@sesno 动作`（前进带 `旧→新`、动过的带冻结耗时）、清单前进的
    /// 告警、模型统计里无几何按库分组（Q20 (a)）；读透没有清单，只报每个令牌的冻结耗时。
    #[test]
    fn startup_init_summary_names_every_file_and_groups_missing_geometry_by_dbnum() {
        let model = Arc::new(model_of(
            groups(),
            vec![inst(7, "mesh-a", 0.0, (0.0, 1.0))],
            Arc::default(),
        ));
        let step = |dbnum: u32, sesno: u32, action: ManifestAction| ManifestStep {
            dbnum,
            path: PathBuf::from(format!("ams{dbnum}")),
            sesno,
            action,
        };
        let outcome = StartupInitOutcome {
            form: ResidentForm::Published,
            steps: vec![
                step(7997, 155, ManifestAction::Added),
                step(8000, 12, ManifestAction::OwnedByRounds),
                step(8001, 7, ManifestAction::Current),
                step(8002, 3, ManifestAction::Advanced { from_sesno: 2 }),
            ],
            frozen: vec![(7997, 155, 7370), (8002, 3, 180)],
            advance_warning: None,
            model: Arc::clone(&model),
            diff: None,
            panels: None,
            elapsed_ms: 8000,
        };
        let line = outcome.summary();
        assert!(line.starts_with("[房间初始化] published 文件 ["), "{line}");
        assert!(line.contains("7997@155 新增 7370ms"), "{line}");
        assert!(
            line.contains("8000@12 归轮次,"),
            "没动的文件不带耗时: {line}"
        );
        assert!(line.contains("8001@7 保留,"), "{line}");
        assert!(line.contains("8002@2→3 前进 180ms]"), "{line}");
        assert!(
            line.contains(
                "→ 2 间房 / 3 块在册面板 / 1 块有几何 / 2 块无几何 无几何按库 {24384: 2} / 网格 0/0 键 0.0 MB 耗时 8000ms"
            ),
            "{line}"
        );
        assert!(!line.contains('（'), "没告警就没有括号: {line}");

        let warned = StartupInitOutcome {
            form: ResidentForm::Published,
            steps: vec![step(7997, 155, ManifestAction::Added)],
            frozen: Vec::new(),
            advance_warning: Some("清单前进跳过：存在未完成的文件发布".into()),
            model: Arc::clone(&model),
            diff: None,
            panels: None,
            elapsed_ms: 12,
        };
        let line = warned.summary();
        assert!(
            line.contains("[7997@155 新增]（清单前进跳过：存在未完成的文件发布） → "),
            "{line}"
        );

        let latest = StartupInitOutcome {
            form: ResidentForm::Latest,
            steps: Vec::new(),
            frozen: vec![(8000, 12, 5), (7997, 155, 7370)],
            advance_warning: None,
            model,
            diff: None,
            panels: None,
            elapsed_ms: 7400,
        };
        let line = latest.summary();
        assert!(
            line.starts_with(
                "[房间初始化] latest 文件 [8000@12 冻结 5ms, 7997@155 冻结 7370ms] → "
            ),
            "{line}"
        );
    }

    /// 源码钉（P2 换代点）：身份探针只许用那一个规范键——两形态都是
    /// `room_topology::latest_frozen_sources` 的 composite（发布清单键随 ADR-062 作废）。它在这里
    /// 自己拼一个摘要，键就与模型自带的 `manifest` 对不上：每轮都判「文件变了」、每轮整份重建，
    /// 而且不报错。
    #[test]
    fn the_manifest_probe_takes_both_keys_from_their_canonical_source() {
        let source = include_str!("room_resident.rs");
        let probe = source
            .split_once("async fn probe_manifest(")
            .expect("probe_manifest 必须存在")
            .1
            .split_once("pub(crate) async fn ensure_current(")
            .expect("probe_manifest 后面就是 ensure_current")
            .0;
        assert!(
            !probe.contains("published_file_inputs") && !probe.contains("manifest_key("),
            "两种形态均使用文件侧版本，不能读旧发布快照: {probe}"
        );
        assert!(
            probe.contains("latest_frozen_sources()"),
            "读透侧的键必须来自 room_topology::latest_frozen_sources: {probe}"
        );
        assert!(
            !probe.contains("Sha256") && !probe.contains("::digest("),
            "探针不得自己拼摘要，两个键各只有一个定义: {probe}"
        );
    }

    /// 源码钉（P2 换代点）：读透侧那个 composite 只许有一个定义。`load_room_groups_from_files`
    /// 自己再算一遍的话，它与探针会在「令牌怎么排序、怎么序列化」上悄悄分家——键一漂，
    /// 每轮都是整份重建（ams7997 一次 6–7 s），却没有任何一处会报错。
    #[test]
    fn the_read_through_change_key_has_exactly_one_definition() {
        let source = include_str!("room_topology.rs");
        assert_eq!(
            source.matches("digest::digest(").count(),
            1,
            "room_topology.rs 里只许 latest_frozen_sources 算这个摘要"
        );
        let loader = source
            .split_once("pub(crate) async fn load_room_groups_from_files(")
            .expect("load_room_groups_from_files 必须存在")
            .1
            .split_once("\n}\n")
            .expect("函数总有结尾")
            .0;
        assert!(
            loader.contains("latest_frozen_sources().await?"),
            "文件侧读法必须与探针共用 latest_frozen_sources: {loader}"
        );
    }

    /// 源码钉（原则 4）：四份房间文件不认识 `watch_scope`——哪些清单行归文件轮次管由调用方传进来，
    /// 房间是参照系，不是增量的一部分。注释里可以提它（说明为什么不引用），代码行里不许出现
    /// 这个模块名（`use` 与 `watch_scope::…` 路径都算）。`room_startup.rs`（启动对比与应用，d-42）
    /// 同受此钉：对比不限初始化前进过的库（D3），它不需要知道限定域。
    #[test]
    fn room_files_never_consult_the_watch_scope() {
        let needle = ["watch_", "scope"].concat();
        let names_the_module = |code: &str| {
            code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|token| token == needle.as_str())
        };
        for (name, source) in [
            ("room_resident.rs", include_str!("room_resident.rs")),
            ("room_topology.rs", include_str!("room_topology.rs")),
            ("room_load.rs", include_str!("room_load.rs")),
            ("room_reinit.rs", include_str!("room_reinit.rs")),
        ] {
            for (index, line) in source.lines().enumerate() {
                let code = line.split("//").next().unwrap_or_default();
                assert!(
                    !names_the_module(code),
                    "{name}:{}: 房间文件不得引用 {needle}（限定域圈的是数据批次，房间是参照系）: {line}",
                    index + 1
                );
            }
        }
    }

    #[test]
    fn resident_room_model_exposes_room_dbnums_and_per_dbnum_map() {
        let r1 = RefnoEnum::from(RefU64::from_two_nums(7001, 10));
        let r2 = RefnoEnum::from(RefU64::from_two_nums(7002, 20));
        let p1 = RefnoEnum::from(RefU64::from_two_nums(7001, 11));
        let p2 = RefnoEnum::from(RefU64::from_two_nums(7002, 21));
        let model = model_of(
            vec![
                RoomGroup {
                    room: r1,
                    name: "/1RX-RM03-R301".into(),
                    panels: vec![p1],
                },
                RoomGroup {
                    room: r2,
                    name: "/1RX-RM03-R302".into(),
                    panels: vec![p2],
                },
            ],
            vec![],
            Arc::default(),
        )
        .with_room_files(BTreeMap::from([(r1, 7001), (r2, 7002)]));

        assert_eq!(model.room_dbnums(), BTreeSet::from([7001, 7002]));
        let map_7001 = model.map_for_dbnum(7001);
        assert_eq!(map_7001.rooms.len(), 1);
        assert_eq!(map_7001.rooms[0].room, r1);
        assert_eq!(map_7001.all_panels, std::collections::HashSet::from([p1]));
    }

    #[test]
    fn panel_preload_plan_skips_service_on_full_cache_hit_and_falls_back_on_miss() {
        use crate::data_interface::frozen_source::FrozenSource;
        use crate::fast_model::model_artifact;
        use crate::fast_model::model_memory_store::{
            ProjectedGeometry, ProjectedShape, ProjectionCommit, RootReceipt,
        };
        use e3d_io::refno::RefNo;
        use e3d_model::elmodl::GeometryId;

        let dir = tempfile::tempdir().unwrap();
        let mesh_dir = dir.path().join("meshes");
        let cache_dir = mesh_dir.join("room-input-cache");
        std::fs::create_dir_all(&mesh_dir).unwrap();

        let source_hit = FrozenSource::synthetic(r"C:\fixture\ams7001_0001", 7001, "DESI", 12);
        let token_hit = source_hit.commit_token_json().unwrap();
        let source_miss = FrozenSource::synthetic(r"C:\fixture\ams7002_0001", 7002, "DESI", 22);
        let token_miss = source_miss.commit_token_json().unwrap();
        let source_unused = FrozenSource::synthetic(r"C:\fixture\ams7003_0001", 7003, "DESI", 32);
        let token_unused = source_unused.commit_token_json().unwrap();

        let mesh_id = "mesh-panel-ok";
        let mesh_file = mesh_dir.join(format!("{mesh_id}.mesh"));
        std::fs::write(&mesh_file, b"mesh").unwrap();

        let panel_hit = RefnoEnum::from(RefU64::from_two_nums(24384, 101));
        let panel_miss = RefnoEnum::from(RefU64::from_two_nums(24384, 202));
        let root_hit = RefNo::new(24384, 101);
        let target_hash_hit = "hash-7001-v1".to_string();

        let commit = ProjectionCommit {
            upserts: vec![ProjectedGeometry {
                record_id: "g1".into(),
                geometry_id: GeometryId::Element {
                    refno: root_hit.to_string(),
                },
                source_refno: root_hit,
                dbnum: 7001,
                source_sesno: 12,
                noun: "PANE".into(),
                mesh_id: mesh_id.into(),
                world_transform: glam::DMat4::IDENTITY,
                world_bounds: [[0.0, 0.0, 0.0], [1.0, 1.0, 1.0]],
                ancestors: vec![],
                shape: ProjectedShape::Baked,
                tube: None,
            }],
            receipt: Some((
                root_hit,
                RootReceipt {
                    source_sesno: 12,
                    model_target: None,
                    manifest_hash: target_hash_hit.clone(),
                    geometry_count: 1,
                    published_line_count: 0,
                    published_via: "e3d-model".into(),
                    room: None,
                },
            )),
            ..Default::default()
        };
        model_artifact::store(&cache_dir, &target_hash_hit, root_hit, &commit).unwrap();

        let mut by_file = BTreeMap::from([
            (7001, BTreeSet::from([panel_hit])),
            (7002, BTreeSet::from([panel_miss])),
        ]);
        let mut hashed_dbnums = Vec::new();
        let dep_tokens = vec![token_hit.clone(), token_miss.clone(), token_unused.clone()];
        let entries = plan_panel_preload_entries(
            &[token_hit.clone(), token_miss, token_unused],
            &dep_tokens,
            &HashMap::new(),
            &mut by_file,
            &cache_dir,
            &mesh_dir,
            RoomLoadPolicy::Reuse,
            |source, _| {
                hashed_dbnums.push(source.dbnum());
                Ok(format!("hash-{}-v1", source.dbnum()))
            },
        )
        .unwrap();
        assert!(by_file.is_empty());
        assert_eq!(
            hashed_dbnums,
            vec![7001, 7002],
            "unused DESI file without registered panels must not be hashed or planned"
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].dbnum, 7001);
        assert_eq!(entries[0].cached_count, 1);
        assert!(
            entries[0].missing_roots.is_empty(),
            "full cache hit must produce zero missing roots so E3dModelService is skipped"
        );
        assert_eq!(entries[0].cached_records.len(), 1);

        assert_eq!(entries[1].dbnum, 7002);
        assert_eq!(entries[1].cached_count, 0);
        assert_eq!(entries[1].missing_roots, vec!["24384/202".to_string()]);

        // 全部重新生成（Spec 036）：版本键工件就在盘上、依赖也没变，照样一块都不读——在册面板全部待生成。
        let mut by_file_regenerate = BTreeMap::from([(7001, BTreeSet::from([panel_hit]))]);
        let entries_regenerate = plan_panel_preload_entries(
            &[token_hit.clone()],
            &dep_tokens,
            &HashMap::new(),
            &mut by_file_regenerate,
            &cache_dir,
            &mesh_dir,
            RoomLoadPolicy::Regenerate,
            |source, _| Ok(format!("hash-{}-v1", source.dbnum())),
        )
        .unwrap();
        assert_eq!(entries_regenerate[0].cached_count, 0);
        assert!(entries_regenerate[0].cached_records.is_empty());
        assert_eq!(
            entries_regenerate[0].missing_roots,
            vec!["24384/101".to_string()],
            "regenerate must not read the artifact that is sitting on disk"
        );
        // 不读不等于删：同一份工件随后按读缓存的口径仍然命中。
        let mut by_file_reuse = BTreeMap::from([(7001, BTreeSet::from([panel_hit]))]);
        let entries_reuse = plan_panel_preload_entries(
            &[token_hit.clone()],
            &dep_tokens,
            &HashMap::new(),
            &mut by_file_reuse,
            &cache_dir,
            &mesh_dir,
            RoomLoadPolicy::Reuse,
            |source, _| Ok(format!("hash-{}-v1", source.dbnum())),
        )
        .unwrap();
        assert_eq!(entries_reuse[0].cached_count, 1);
        assert!(entries_reuse[0].missing_roots.is_empty());

        // Changing target hash (simulating dependency change) invalidates cache lookup.
        let mut by_file_changed = BTreeMap::from([(7001, BTreeSet::from([panel_hit]))]);
        let entries_changed = plan_panel_preload_entries(
            &[token_hit.clone()],
            &dep_tokens,
            &HashMap::new(),
            &mut by_file_changed,
            &cache_dir,
            &mesh_dir,
            RoomLoadPolicy::Reuse,
            |source, _| Ok(format!("hash-{}-v2", source.dbnum())),
        )
        .unwrap();
        assert_eq!(entries_changed[0].cached_count, 0);
        assert_eq!(
            entries_changed[0].missing_roots,
            vec!["24384/101".to_string()],
            "dependency hash change must miss room-input-cache and fall back to generation"
        );

        // Removing the referenced .mesh file must invalidate the artifact cache hit.
        std::fs::remove_file(&mesh_file).unwrap();
        let mut by_file_missing_mesh = BTreeMap::from([(7001, BTreeSet::from([panel_hit]))]);
        let entries_missing_mesh = plan_panel_preload_entries(
            &[token_hit],
            &dep_tokens,
            &HashMap::new(),
            &mut by_file_missing_mesh,
            &cache_dir,
            &mesh_dir,
            RoomLoadPolicy::Reuse,
            |source, _| Ok(format!("hash-{}-v1", source.dbnum())),
        )
        .unwrap();
        assert_eq!(entries_missing_mesh[0].cached_count, 0);
        assert_eq!(
            entries_missing_mesh[0].missing_roots,
            vec!["24384/101".to_string()],
            "missing .mesh file must fall back to regeneration"
        );
    }

    #[test]
    fn note_source_files_total_resets_done_counter_for_each_round() {
        let progress = RwLock::new(ResidentProgress::default());
        note_source_files_total_in(&progress, 3);
        note_source_file_done_in(&progress);
        note_source_file_done_in(&progress);
        {
            let snap = progress.read().unwrap();
            assert_eq!((snap.files_done, snap.files_total), (2, 3));
        }
        note_source_files_total_in(&progress, 5);
        {
            let snap = progress.read().unwrap();
            assert_eq!(
                (snap.files_done, snap.files_total),
                (0, 5),
                "starting a new source-snapshot round must reset files_done"
            );
        }
        note_source_file_done_in(&progress);
        assert_eq!(progress.read().unwrap().files_done, 1);
    }

    /// 认定漏斗三格由同一遍认定数出来（Spec 036 FR-041）：候选 = 收到的分组数，关键字命中 = 过了关键字的
    /// 组数，合规 = 在册房间数。不带漏斗的 [`registered_map`] 是同一份实现的包装。
    #[test]
    fn the_funnel_counts_each_stage_of_the_same_pass_that_registers_the_rooms() {
        let (map, funnel) = registered_map_with_funnel(&groups(), &keywords(), match_room_name_hd);
        assert_eq!(
            funnel,
            RoomFunnel {
                candidates: 4,
                keyword_hits: 3,
                compliant: 2,
            },
            "4 组候选；F001 没有关键字 → 3；LOBBY 房间号不合规 → 2"
        );
        assert_eq!(
            map.rooms.len(),
            funnel.compliant,
            "合规那一格就是在册房间数"
        );

        let wrapped = registered_map(&groups(), &keywords(), match_room_name_hd);
        assert_eq!(registered_panels(&wrapped), registered_panels(&map));
        assert_eq!(wrapped.all_panels, map.all_panels);
        assert_eq!(wrapped.rooms.len(), map.rooms.len());

        // 一个关键字都没配：候选照数，后两格是 0——不是「全部命中」。
        let (unkeyed, funnel) = registered_map_with_funnel(&groups(), &[], match_room_name_hd);
        assert!(unkeyed.rooms.is_empty());
        assert_eq!(
            funnel,
            RoomFunnel {
                candidates: 4,
                keyword_hits: 0,
                compliant: 0,
            }
        );

        // 一个候选都没有：三格都是 0。
        let (_, funnel) = registered_map_with_funnel(&[], &keywords(), match_room_name_hd);
        assert_eq!(funnel, RoomFunnel::default());
    }

    /// 装载计数对着模型**此刻**的几何算（Spec 036 FR-041）：读缓存 / 重新生成只数有可用几何的，拿回来却
    /// 没有可用几何的进「无几何」；网格预热把面板降级之后数字跟着变；四格加起来恒等于在册。不是从文件装的
    /// 模型没有装载报告，`/health` 那三格是 null、不是 0。
    #[test]
    fn the_load_summary_is_counted_against_the_geometry_the_model_holds_now() {
        use crate::fast_model::room_load::{GroupLoadCounts, PanelLoadCounts, health_fields};

        // 7、8 的几何读自缓存，9 是这次重新生成的；没有生成失败的。
        let report = RoomLoadReport {
            policy: RoomLoadPolicy::Reuse,
            groups: GroupLoadCounts {
                from_cache: 1,
                rescanned: 0,
            },
            funnel: RoomFunnel {
                candidates: 4,
                keyword_hits: 3,
                compliant: 2,
            },
            rule: crate::fast_model::room_model::room_rule(RoomHierarchy::Hd, &keywords()),
            panels: PanelProvenance {
                cached: BTreeSet::from([r(7), r(8)]),
                generated: BTreeSet::from([r(9)]),
                failed: Vec::new(),
            },
        };
        let mut model = model_of(
            groups(),
            vec![
                inst(7, "mesh-a", 0.0, (0.0, 1.0)),
                // 9 有行、包围盒不可用：生成拿回来了，却没有可用几何。8 的工件里一条行都没有。
                inst(9, "mesh-d", 0.0, (f32::NAN, 1.0)),
            ],
            Arc::default(),
        )
        .with_load_report(report);

        let summary = model.load_summary().expect("带着装载报告");
        assert_eq!(
            summary.panels,
            PanelLoadCounts {
                registered: 3,
                from_cache: 1,
                regenerated: 0,
                without_geometry: 2,
                failed: 0,
            }
        );
        let stats = model.stats();
        assert_eq!(summary.panels.registered, stats.registered_panels);
        assert_eq!(
            summary.panels.from_cache + summary.panels.regenerated,
            stats.panels_with_geometry
        );

        // 网格预热读不出 7 的网格 → 降级：它不再算「读缓存」，进「无几何」；总数不变。
        model.demote_panel(r(7));
        let demoted = model.load_summary().expect("带着装载报告");
        assert_eq!(
            demoted.panels,
            PanelLoadCounts {
                registered: 3,
                from_cache: 0,
                regenerated: 0,
                without_geometry: 3,
                failed: 0,
            }
        );
        for (name, value) in health_fields(Some(&demoted)) {
            assert!(value.is_object(), "{name} 有报告时是一个对象");
        }

        let bare = model_of(groups(), Vec::new(), Arc::default());
        assert!(
            bare.load_summary().is_none(),
            "不是从文件装的模型没有装载报告"
        );
        for (name, value) in health_fields(bare.load_summary().as_ref()) {
            assert!(value.is_null(), "{name} 拿不到就是 null，不填 0");
        }
    }

    /// 「面板生成」这一段进度（Spec 036 FR-040）：确有待生成的才开段；装载中连生命周期相位一起换；跑在
    /// `Ready` 下的开工前对齐只报数、不换段（不把生成入口拉成拒绝）；进下一段清零时两格归零、在飞保留。
    #[test]
    fn panel_generate_progress_opens_its_own_phase_only_when_there_is_something_to_generate() {
        let lifecycle = RwLock::new(ResidentLifecycle::Loading {
            phase: "source-snapshot".to_owned(),
            started_at: "t0".to_owned(),
        });
        let progress = RwLock::new(ResidentProgress {
            phase: "source-snapshot".to_owned(),
            files_done: 2,
            files_total: 2,
            edge_recompute_in_flight: true,
            ..ResidentProgress::default()
        });

        // 全部命中缓存：没有这一段，相位、计数、生命周期原样。
        note_panel_generate_total_in(&lifecycle, &progress, 0);
        assert_eq!(
            *lifecycle.read().unwrap(),
            ResidentLifecycle::Loading {
                phase: "source-snapshot".to_owned(),
                started_at: "t0".to_owned(),
            }
        );
        {
            let frame = progress.read().unwrap();
            assert_eq!(frame.phase, "source-snapshot");
            assert_eq!((frame.files_done, frame.files_total), (2, 2));
            assert_eq!((frame.panels_done, frame.panels_total), (0, 0));
        }

        // 装载中、有 3 块要生成：生命周期与进度帧一起换段，上一段的计数清零，在飞不抹。
        note_panel_generate_total_in(&lifecycle, &progress, 3);
        assert!(matches!(
            &*lifecycle.read().unwrap(),
            ResidentLifecycle::Loading { phase, .. } if phase == PANEL_GENERATE_PHASE
        ));
        note_panel_generate_done_in(&progress, 1);
        note_panel_generate_done_in(&progress, 2);
        {
            let frame = progress.read().unwrap();
            assert_eq!(frame.phase, PANEL_GENERATE_PHASE);
            assert_eq!((frame.files_done, frame.files_total), (0, 0));
            assert_eq!((frame.panels_done, frame.panels_total), (3, 3));
            assert!(frame.edge_recompute_in_flight);
            let json = serde_json::to_value(&*frame).unwrap();
            assert_eq!(json["phase"], "panel-generate");
            assert_eq!(json["panels_done"], 3);
            assert_eq!(json["panels_total"], 3);
        }

        // 进下一段（网格预热）：面板两格归零，在飞仍然保留。
        reset_progress_in(&progress, "mesh-warm");
        {
            let frame = progress.read().unwrap();
            assert_eq!((frame.panels_done, frame.panels_total), (0, 0));
            assert!(frame.edge_recompute_in_flight);
        }

        // 任务开工前对齐：模型在 `Ready` 下重建，生成入口照常放行——只报数，相位与生命周期不动。
        let ready = ResidentLifecycle::Ready {
            generation: "g1".to_owned(),
            completed_at: "t1".to_owned(),
        };
        let lifecycle = RwLock::new(ready.clone());
        let progress = RwLock::new(ResidentProgress {
            phase: "edge-recompute".to_owned(),
            dbnums_done: 1,
            dbnums_total: 2,
            ..ResidentProgress::default()
        });
        note_panel_generate_total_in(&lifecycle, &progress, 4);
        note_panel_generate_done_in(&progress, 1);
        assert_eq!(*lifecycle.read().unwrap(), ready);
        let frame = progress.read().unwrap();
        assert_eq!(frame.phase, "edge-recompute");
        assert_eq!((frame.dbnums_done, frame.dbnums_total), (1, 2));
        assert_eq!((frame.panels_done, frame.panels_total), (1, 4));
    }

    /// 源码钉（Spec 036 FR-011 / FR-012）：面板工件的两次查找——版本键、内容签名键——都过装载策略，
    /// 「全部重新生成」时一次都不读；写回不看策略。内容签名键那一次单测走不到（合成的冻结来源没有可扫的
    /// 索引），所以两次查找由这枚钉一起看住；版本键那一次的行为见
    /// `panel_preload_plan_skips_service_on_full_cache_hit_and_falls_back_on_miss`。
    #[test]
    fn both_panel_artifact_lookups_are_gated_by_the_load_policy() {
        let source = include_str!("room_resident.rs")
            .split_once("\n#[cfg(test)]")
            .expect("production code precedes the test modules")
            .0;
        fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
            let body = source.split_once(start).expect("函数头").1;
            let end = body
                .find("\n}\r\n")
                .or_else(|| body.find("\n}\n"))
                .expect("函数总有结尾");
            &body[..end]
        }

        let plan = function_body(source, "fn plan_panel_preload_entries<FHash>(");
        assert!(
            plan.contains("let reads_cache = policy.reads_cache();"),
            "读不读缓存只问装载策略这一句"
        );
        let lookup = "model_artifact::load(";
        assert_eq!(
            plan.matches(lookup).count(),
            2,
            "面板工件只有两次查找（版本键、内容签名键）；多出一次就要回答它过不过装载策略"
        );
        let version_pass = plan
            .split_once("let first_pass")
            .expect("版本键查找")
            .1
            .split_once(".collect();")
            .expect("版本键查找收尾")
            .0;
        assert!(
            version_pass.contains("reads_cache") && version_pass.contains(lookup),
            "版本键查找必须过 reads_cache"
        );
        let gate = "if reads_cache && !missing_parsed.is_empty() {";
        assert_eq!(
            plan.matches(gate).count(),
            1,
            "内容签名键二查整段由这一句守着"
        );
        assert!(
            plan.find(gate).expect("二查的入口") < plan.rfind(lookup).expect("二查里的查找"),
            "内容签名键查找在 reads_cache 守着的那一段里"
        );

        // 写回照旧：生成拿到的每块面板按版本键写一份、有内容签名的再写一份，都不问策略。
        let preload = function_body(source, "async fn preload_panel_projection(");
        assert_eq!(preload.matches("model_artifact::store(").count(), 2);
        assert!(
            !preload.contains("reads_cache"),
            "全部重新生成只跳过读取，写回不看策略"
        );
    }

    /// `/health.room_build.resident` 总带着认定漏斗、现行规则、装载计数三格（Spec 036 FR-042）：有从文件装的
    /// 模型时是对象，否则是 null；进度帧带面板两格。别的用例可能正往进程级单例里装模型，所以这里只钉「键在、
    /// 形状对」；数值由 `the_load_summary_is_counted_against_the_geometry_the_model_holds_now` 钉。
    #[test]
    fn resident_health_always_carries_the_funnel_the_rule_and_the_load_counts() {
        let health = resident_health(|_| true);
        for key in ["funnel", "rule", "load"] {
            let value = health
                .get(key)
                .unwrap_or_else(|| panic!("/health 的房间段缺 {key} 这一格"));
            assert!(value.is_null() || value.is_object(), "{key} = {value}");
        }
        let progress = &health["progress"];
        assert!(
            progress["panels_done"].is_u64() && progress["panels_total"].is_u64(),
            "进度帧带面板两格: {progress}"
        );
    }
}
