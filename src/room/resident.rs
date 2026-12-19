//! 常驻房间模型（Resident Room Model）——房间→面板拓扑与在册面板几何的进程内缓存。
//! 2026-09-07 grill 四轮定下（`docs/plans/2026-09-07-resident-room-model-plan.md` §8，共识 d-3）：
//! 1. **一份真值，两份视图。** 它是冻结 E3D 文件（拓扑）与库里那一份几何（`inst_relate`
//!    换代只以会话摘要为键整份替换（[`ResidentRooms::install`]），不逐条修补。`latest` 与
//!    `published` 两份并存，**回答归属的入口只许经 [`ResidentRooms::for_membership`]**——
//! 2. **判不了就不写。** 合成拓扑是跨文件的（`room_topology_source::compose` 一张 lookup），
//! 3. **触发源只有一个。** 结构触发是账本（`room_structural_trigger`）；这里的 [`TopologyDiff`]
//! 4. **房间是参照系，不是增量的一部分**（第 5 轮 Q17–Q20）。[`initialize_at_startup`] 在启动
//!    最前段建模，范围是 MDB **全部** DESI（`design_sources()`），不看 `watch_dbnums`、不看
//!    上弦位——本文件与 `room_topology` / `room_topology_source` 一律**不得引用 `watch_scope`**
//!    （源码钉 `room_files_never_consult_the_watch_scope`）；哪些清单行归文件轮次管由调用方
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

use crate::room::load::{
    PanelProvenance, RoomFunnel, RoomLoadPolicy, RoomLoadReport, RoomLoadSummary,
};
use crate::room::model::{RoomPanelMap, RoomPanels, room_panel_map_from_groups};
use crate::room::predicate::aabb_is_usable;
use crate::room::topology::{RoomGroup, RoomHierarchy, room_panel_groups};
use crate::options::DataFace;

/// 一份模型跟着哪一路形态走。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResidentForm {
    /// 摄入：键 = 各 DESI `(dbnum, sesno, token)` 的规范摘要（与读透同源；发布清单键随
    /// ADR-062 一起作废）。名字保留是为了 `/health` 与回执的 `form` 字面不变。
    Published,
    /// 读透：当前文件会话，键 = 各 DESI `(dbnum, sesno, token)` 的规范摘要
    /// （与 `room::topology::load_room_groups_from_files` 的 composite 同一个字符串）。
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
        let built = crate::store_ops::concurrency::run_gated_cpu(move || {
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

/// 读 `{geo_hash}.mesh`，经 [`crate::room::predicate::panel_tri_mesh`]（焊接、剔退化、乘世界矩阵）
/// 建判定用三角网——面板三角网全仓只有那一处口径。
pub(crate) fn build_tri_mesh(
    mesh_dir: &Path,
    geo_hash: &str,
    matrix: Mat4,
) -> Result<TriMesh, String> {
    let file_path = mesh_dir.join(format!("{geo_hash}.mesh"));
    let mesh = crate::model::mesh_store::read_mesh_file(&file_path)
        .map_err(|error| format!("{}: {error:#}", file_path.display()))?;
    crate::room::predicate::panel_tri_mesh_checked(&mesh, matrix)
        .map_err(|refusal| format!("{}: {refusal}", file_path.display()))
}

/// 一张世界坐标三角网占的字节（顶点 + 索引），`mesh_bytes` 指标的口径。
fn tri_mesh_bytes(mesh: &TriMesh) -> usize {
    mesh.vertices().len() * 3 * std::mem::size_of::<f32>()
        + mesh.indices().len() * std::mem::size_of::<[u32; 3]>()
}

/// 拓扑摘要：对房间与面板的顺序不敏感（两条来源的遍历序可能不同），对房间名、房间集合、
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

/// 关键字过滤 + 命名校验后的在册视图——与 `room::model::load_room_panel_map` 的产物同形。
pub(crate) fn registered_map(
    groups: &[RoomGroup],
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
) -> RoomPanelMap {
    registered_map_with_funnel(groups, room_key_words, match_room_fn).0
}

/// [`registered_map`] 连同认定漏斗（Spec 036 FR-042）：候选房间节点（全部分组）→ 名字含关键字 →
pub(crate) fn registered_map_with_funnel(
    groups: &[RoomGroup],
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
) -> (RoomPanelMap, RoomFunnel) {
    let extractor = crate::room::model::RoomNumExtractor::configured();
    let (keyword_groups, keyword_hits) =
        crate::room::topology::room_panel_groups_with_extractor(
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
pub struct ResidentRoomModel {
    pub manifest: ResidentManifest,
    /// 未过关键字的原始分组（`room::topology::RoomGroup`）；摘要从它算。
    pub groups: Vec<RoomGroup>,
    /// 过关键字 + 命名校验的在册视图；`all_panels` 是成员候选的排除集。
    pub map: RoomPanelMap,
    /// 在册且几何可用的面板。
    pub panels: BTreeMap<RefnoEnum, ResidentPanel>,
    /// 在册却没有可用几何的面板（与 `PanelIndex::missing_panels` 同口径、同序）：从未生成、
    /// 启动预生成失败、世界包围盒不可用、`.mesh` 读不出——四种来源同一处置（ADR-073 D9）：
    pub missing_panels: Vec<RefnoEnum>,
    /// `missing_panels` 里**有几何行、却有一行世界包围盒不可用**的那一部分。只是指标上的细分
    /// （`/health` 与横幅点名「几何不可信」而不是「还没生成」）；对归属计算与其余缺几何面板
    pub unusable_panels: BTreeSet<RefnoEnum>,
    /// MDB 声明了、搜索根里却没有文件的 DESI `(dbnum, 名字)`（ADR-073 D8）：模型按有的文件建，
    /// 缺失库里的房间与面板不在册。
    pub missing_dbnums: Vec<(u32, String)>,
    /// 这份模型带着的缺口，一条一句（缺库 / 不可用几何 / 预生成失败 / 网格预热失败）。非空 =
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
        self.input_version_with(crate::room::predicate::PREDICATE_VERSION)
    }

    /// [`Self::input_version`] 的本体；判据版本单独作参数，测试才能证明它参与了摘要。
    pub(crate) fn input_version_with(&self, predicate_version: &str) -> String {
        // Registration keywords and room-code parsing can change without an E3D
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
        digest.update(predicate_version.as_bytes());
        digest.update([0u8]);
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
        records: &[crate::model::memory_store::ProjectedGeometry],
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
            if !aabb_is_usable(&entry.world_aabb) {
                invalid.insert(inst.refno);
                continue;
            }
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
    pub(crate) fn with_problems(mut self, problems: impl IntoIterator<Item = String>) -> Self {
        self.problems.extend(problems);
        self
    }

    /// 一块在册面板此刻的世界盒：有几何就是它的盒；在保护集里 / 不在册 = `None`。只给 [`PanelDelta::between`]
    /// 填 `PanelMove` 用。此前这里还带着保护集成员的「上一次可用盒」（L1 的 `protected_bounds`）——反查拿它当旧盒去问
    /// 「离开的成员在哪」；2026-09-19 L1-P 之后离开的成员从库上按面板取（`room::reverse::durable_panel_members`），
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
    pub fn room_dbnums(&self) -> BTreeSet<u32> {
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

    /// 空间范围查询只借用本代已预热的闭合网格。拿不到整块面板时交给调用方标记缺口，
    /// 不读文件、不触发模型生成。几何判断在缓存锁外进行。
    pub(crate) fn cached_panel_meshes(&self, panel: &ResidentPanel) -> Option<Vec<Arc<TriMesh>>> {
        if panel.insts.is_empty() {
            return None;
        }
        let meshes = self
            .meshes
            .inner
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        panel
            .insts
            .iter()
            .map(|inst| {
                meshes
                    .get(&MeshKey::new(&inst.geo_hash, inst.matrix))
                    .cloned()
            })
            .collect()
    }

    /// 一块面板的世界坐标三角网，经共享缓存。失败逐条留着：调用方要按面板汇总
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
    /// **面板级失败不阻代**（ADR-073 D9，2026-09-16）：一块面板的 `.mesh` 读不出 / 三角化失败，
    /// 它此后是逐根写边的保护集成员，存量边不删不写；同一 `.mesh` 被别的面板共用时它们一并
    /// 搬走。有几何行却世界包围盒不可用的面板（`unusable_panels`）在 `assemble` 就已留痕，
    /// 这里不再把它们当阻断。此前这两类都整份 `Err` → resident `Blocked` → 之后每个任务的
    /// 全部根「room calculator unavailable」判死，与「一处输入缺失」的分量不成比例。
    /// `.mesh` 读取与 `TriMesh` 构建各在一张 [`run_gated_cpu`] 许可之内——预热与生成
    /// 路径共用同一份额度，`geometry_workers = 1` 即退化为旧实现那条串行预热。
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
        let worker_count = crate::store_ops::concurrency::resident_workers(jobs.len());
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
                    let line = format!(
                        "dbnum={} panel={panel} stage=mesh-warm geo_hash={geo_hash} reason={reason}",
                        self.file_of_panel(panel)
                    );
                    // 网格不闭合是模型本身的问题：面板照样进保护集，只记日志警告、不让房间降级。
                    if reason.ends_with(&crate::room::predicate::PanelMeshRefusal::NotClosed.to_string()) {
                        println!("[房间初始化] 警告：{line}");
                    } else {
                        self.problems.push(line);
                    }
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
                aios_e3d_record::frozen_source::FrozenSource::from_commit_token_json(token)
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
/// 不问空间——库上此刻算在它名下的成员边就是精确答案（`room::reverse::durable_panel_members`，L1-P 2026-09-19）。
/// `old` 是旧代里它此刻的盒（[`ResidentRoomModel::current_bounds`]，旧代在保护集 / 不在册 = `None`），**只给日志 /
/// 新那一边没几何（那一代里它在 `missing_panels` / 不在册）就是 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PanelMove {
    pub panel: RefnoEnum,
    pub old: Option<PanelBounds>,
    pub new: Option<PanelBounds>,
}

/// 反向传播的输入（ADR-073 D13 反查，2026-09-17）：这一次换代面板那一侧**到底动了哪几块、盒在哪**。
/// 只在 [`ResidentRooms::install`] 里对着被换下的那一代算——两代同时在手的唯一时刻；随
/// 「房间 → 面板」的归属，这里在它之上**补几何**——同一块在册面板 `world_aabb` 或实例集变了（PANE 只动几何、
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
    /// [`Self::leaving_panels`] 名下的成员边答（`room::reverse::durable_panel_members`，L1-P 2026-09-19），旧盒不再问
    pub(crate) fn query_boxes(&self) -> Vec<Aabb> {
        self.recalc
            .iter()
            .filter_map(|entry| entry.new)
            .map(|bounds| bounds.aabb())
            .collect()
    }

    /// 「离开的成员」要到库上按哪几块面板取（L1-P，2026-09-19）：`recalc` 里的每一块（动了 / 恢复了 / 换了房——此前算在它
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
/// 按库上此刻算在这些面板名下的成员边问谁离开（L1-P）；别的库的命中停放出去时这一段就是它们的 `from → to`。定向准入（`room::recompute::scope_for_task`）沿这些段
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
    pub fn health(&self, now: Instant) -> serde_json::Value {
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
async fn load_file_backed(
    form: ResidentForm,
    hierarchy: RoomHierarchy,
    room_key_words: &[String],
    match_room_fn: impl Fn(&str) -> bool,
    meshes: Arc<MeshCache>,
    policy: RoomLoadPolicy,
) -> anyhow::Result<ResidentRoomModel> {
    let load_started = Instant::now();
    let crate::room::topology::RoomGroupsFromFiles {
        composite,
        tokens,
        by_file,
        missing_design,
        counts: group_counts,
    } = crate::room::topology::load_room_groups_from_files(hierarchy.clone(), policy)
        .await
        .map_err(|error| {
            ResidentBuildError::new(form, None, format!("读文件侧房间分组失败: {error:#}"))
        })?;
    println!(
        "[ams-phase] phase=room_resident_groups elapsed_ms={}",
        load_started.elapsed().as_millis()
    );
    let room_files = room_files_of(&by_file);
    let groups = crate::room::topology::flatten_groups_by_file(by_file);
    let (map, funnel) = registered_map_with_funnel(&groups, room_key_words, match_room_fn);
    let preload = preload_panel_projection(&tokens, &map, &room_files, policy).await?;
    let assemble_started = Instant::now();
    let expected_dbnums = tokens
        .iter()
        .filter_map(|token| {
            aios_e3d_record::frozen_source::FrozenSource::from_commit_token_json(token)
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
        rule: crate::room::model::room_rule_with_matcher(
            &hierarchy,
            room_key_words,
            &crate::room::model::RoomNameMatcher::configured(),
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
    records: Vec<crate::model::memory_store::ProjectedGeometry>,
    /// 一块面板一条（或一个文件一条，当整个文件的 E3D 服务都起不来时）：
    /// `dbnum=… panel=… stage=panel-preload reason=…`。没拿到几何的面板在 `assemble` 里
    problems: Vec<String>,
    /// 每块在册面板的几何是怎么来的：读缓存 / 重新生成 / 失败（Spec 036）。
    provenance: PanelProvenance,
}

struct PanelPreloadPlanEntry {
    dbnum: u32,
    source: aios_e3d_record::frozen_source::FrozenSource,
    panels: BTreeSet<RefnoEnum>,
    target_hash: String,
    deps_digest: String,
    cached_records: Vec<crate::model::memory_store::ProjectedGeometry>,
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
        FnMut(&aios_e3d_record::frozen_source::FrozenSource, &str) -> anyhow::Result<String>,
{
    use aios_e3d_record::frozen_source::FrozenSource;
    use crate::model::artifact;

    let mut entries = Vec::new();
    for token in tokens {
        let source = FrozenSource::from_commit_token_json(token)?;
        let dbnum = source.dbnum() as u32;
        let Some(panels) = by_file.remove(&dbnum) else {
            continue;
        };
        let target_hash = target_hash_of(&source, token)?;
        let deps_digest = crate::model::source_inputs::panel_deps_digest(
            dep_tokens,
            dict_identities,
            dbnum,
        );
        let mut cached_records = Vec::new();
        let mut missing_roots = Vec::new();
        let mut missing_parsed = Vec::new();
        let mut cached_count = 0usize;
        // 工件查找是纯 IO（读 JSON + 逐记录网格在盘校验），逐面板互不依赖：两轮查找都按
        use rayon::prelude::*;
        let panels_parsed: Vec<_> = panels
            .iter()
            .map(|panel| crate::model::types::parse_refno(&panel.to_string()))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let version_pass_started = Instant::now();
        // 全部重新生成（Spec 036）：版本键与内容签名键两次查找都不做，在册面板全部待生成；生成之后
        // 两种键照旧写回（`preload_panel_projection`）。
        let reads_cache = policy.reads_cache();
        let first_pass: Vec<_> = panels_parsed
            .par_iter()
            .map(|root| {
                reads_cache
                    .then(|| artifact::load(cache_dir, mesh_dir, &target_hash, *root))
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
        if reads_cache && !missing_parsed.is_empty() {
            let sig_started = Instant::now();
            if let Ok(index) = crate::model::source_inputs::scan_index_cached(
                source.path(),
                Some(source.target_sesno()),
            ) {
                let signature_index =
                    crate::model::source_inputs::PanelSignatureIndex::from_index(&index);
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
                                crate::model::source_inputs::panel_signature_input(
                                    &deps_digest,
                                    &sig,
                                )
                            })
                            .and_then(|input| {
                                artifact::load(cache_dir, mesh_dir, &input, root)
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
                healed.par_iter().for_each(|(root, commit)| {
                    let _ = artifact::store(cache_dir, &target_hash, *root, commit);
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

// 已提交给阻塞池的文件写入不能靠丢弃 future 取消。先停止接收，再等待队内所有
// 已校验的根完成。保留引发停机的原始错误，只有全轮成功才交出按生成顺序排列的结果。
async fn collect_panel_writes<T, Row, Write>(
    producer: impl std::future::Future<Output = anyhow::Result<()>>,
    mut rx: tokio::sync::mpsc::Receiver<T>,
    mut prepare: impl FnMut(T) -> anyhow::Result<Option<Write>>,
) -> anyhow::Result<Vec<Row>>
where
    Write: std::future::Future<Output = anyhow::Result<Vec<Row>>>,
{
    use futures::{StreamExt, stream::FuturesOrdered};

    const MAX_PANEL_WRITES: usize = 4;
    let mut writes = FuturesOrdered::new();
    let mut rows = Vec::new();
    let consume = async {
        while let Some(item) = rx.recv().await {
            if let Some(write) = prepare(item)? {
                writes.push_back(write);
                if writes.len() == MAX_PANEL_WRITES {
                    rows.extend(writes.next().await.expect("pending panel write")?);
                }
            }
        }
        anyhow::Ok(())
    };
    let result = futures::future::try_join(producer, consume).await;
    drop(rx);
    // 这里不能用 try_collect，末批中某一项失败也要等其余项结束。
    let tail = writes.collect::<Vec<_>>().await;
    result?;
    for part in tail {
        rows.extend(part?);
    }
    Ok(rows)
}

/// 在册面板的几何：磁盘工件命中就用，没命中的按文件调 e3d-model 现生成。
/// **一块面板生成失败不再整份 Err**（ADR-073 D9，2026-09-16）：记一条缺口、这块面板没有几何行
/// → `missing_panels` → 保护集；一个文件的 E3D 服务起不来（缺 CATA 依赖等）也只让这个文件的
/// 全部在册面板缺几何、记一条缺口。此前任一失败都让 `try_join` 整份 Err → resident `Blocked`
async fn preload_panel_projection(
    tokens: &[String],
    map: &RoomPanelMap,
    room_files: &BTreeMap<RefnoEnum, u32>,
    policy: RoomLoadPolicy,
) -> anyhow::Result<PanelPreload> {
    use aios_e3d_record::frozen_source::{FrozenSource, remember_model_file_identity};
    use crate::{model::service::{InitializationTargetPlanner, VerifiedInitializationInventory}, model::artifact};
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
    let non_desi_pins: Vec<_> = crate::model::source_inputs::current_mdb_sources()?
        .0
        .into_iter()
        .filter(|pin| !pin.db_type.eq_ignore_ascii_case("DESI"))
        .collect();
    let capture_non_desi = non_desi_pins.into_iter().map(|pin| {
        crate::e3d_direct::primitives::remote_io(move || {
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
                crate::model::types::parse_refno(&panel.to_string())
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
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            let produce = service.generate_frozen_roots(dbnum, &missing, tx);
            let mut received = BTreeSet::new();
            let written = collect_panel_writes(produce, rx, |result| {
                let root = result.root;
                anyhow::ensure!(received.insert(root.to_string()), "duplicate room panel output");
                note_panel_generate_done(1);
                let commit = match result.outcome {
                    Ok(commit) => commit,
                    Err(reason) => {
                        // 单块几何缺口保留证据，不阻断其余面板（ADR-073 D9）。
                        failed.push((root.to_string(), reason));
                        return Ok(None);
                    }
                };
                anyhow::ensure!(
                    commit.upserts.iter().all(|row| row.dbnum == dbnum
                        && row.source_sesno == source.target_sesno()),
                    "room panel output version mismatch"
                );
                let dir = cache_dir.clone();
                let version = input.clone();
                let signature = commit.panel_signature.as_deref().map(|sig| {
                    crate::model::source_inputs::panel_signature_input(&deps_digest, sig)
                });
                Ok(Some(async move {
                    crate::e3d_direct::primitives::try_remote_io(move || {
                        artifact::store(&dir, &version, root, &commit)?;
                        if let Some(key) = signature {
                            artifact::store(&dir, &key, root, &commit)?;
                        }
                        anyhow::Ok(commit.upserts)
                    })
                    .await?
                }))
            })
            .await;
            crate::model::source_inputs::forget_generation_input(dbnum);
            records.extend(written?);
            for root in &missing {
                if !received.contains(root) {
                    failed.push((root.clone(), "no generation receipt".to_string()));
                    note_panel_generate_done(1);
                }
            }
            let owned_source = source.clone();
            crate::e3d_direct::primitives::remote_io(move || {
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
        crate::e3d_direct::primitives::remote_io(move || {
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

// 启动参照（Q9 (a)）与启动对比（Q3 / Q6 / Q7；臂表按共识 d-42，
// 应用侧（按 diff 删 / 重算 / 改列、接进 `lib.rs` 启动段）在 `room_startup.rs`（S2 / S3）。

/// 上次成功结算所依据的那组文件版本与拓扑摘要，落在 `room_build:main.resident_reference`。
/// **两形态同一条路**（d-42）：`tokens` 是那一份拓扑依据的每个文件版本——两形态都是各 DESI
/// 的冻结令牌；启动对比按它们从 `room_topology_source` 的磁盘分片合成「旧」那份再 diff。
/// `key` 是形态自己的身份键（两形态都是文件版本 composite），只用来判「同一组文件版本、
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
pub struct RoomUpdateRecord {
    /// 最近一次所有含房 dbnum 完成房间初始化或增量检测的时间戳（RFC3339）。
    pub room_updated_at: String,
    /// 上次完成检测时各含房 dbnum 对应的 applied_sesno 基线（dbnum -> sesno）。
    #[serde(default, with = "serde_dbnum_sesnos")]
    pub room_dbnum_sesnos: BTreeMap<u32, i32>,
    /// 上次完成时的常驻模型代号（`ResidentRoomModel::input_version`）。
    #[serde(default)]
    pub generation: String,
}

pub(crate) fn record_room_update_record(record: Option<RoomUpdateRecord>) {
    coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .room_update_record = record;
}

pub(crate) fn render_room_update_record_write(record: &RoomUpdateRecord) -> String {
    let json = serde_json::to_string(record).expect("room update record serializes");
    let ts = serde_json::to_string(&record.room_updated_at).expect("room_updated_at serializes");
    format!("UPSERT room_build:main SET room_update_record = {json}, room_updated_at = {ts};")
}

pub(crate) const fn render_room_update_record_clear() -> &'static str {
    "UPSERT room_build:main SET room_update_record = NONE, room_updated_at = NONE;"
}

pub async fn write_room_update_record_on(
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

pub async fn read_room_update_record_on(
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
    let old = crate::store_ops::dbnum_state::escape_surql_str(&renumber.old_num);
    let new = crate::store_ops::dbnum_state::escape_surql_str(&renumber.new_num);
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

    /// 换代段账本里的全部段（按记入先后）——定向准入沿它接段（`room::recompute::scope_for_task`）。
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

    pub(crate) fn memory_stats(&self) -> Option<ResidentRoomMemoryStats> {
        let models = [
            &self.published.current,
            &self.published.previous,
            &self.latest.current,
            &self.latest.previous,
        ]
        .into_iter()
        .filter(|generation| generation.is_some())
        .count();
        let mesh_guard = self.meshes.inner.try_read().ok()?;
        let meshes = mesh_guard.len();
        let mesh_bytes = mesh_guard.values().map(|mesh| tri_mesh_bytes(mesh)).sum();
        Some(ResidentRoomMemoryStats {
            models,
            meshes,
            mesh_bytes,
        })
    }

    /// 「重新初始化房间模型」的进程内清理（Spec 036 FR-003）：两种形态的两代模型、面板网格缓存、换代段账本
    /// 一起放掉，回到进程刚起来、还没建过模型的样子。返回放掉了什么。
    /// （之后逐库重算会把那个库整库重写）；新模型从空缓存建起，一块旧网格都拿不到。账本清空与进程重启等价：
    /// 之后接不上段的库一律整库重算（`room::recompute::scope_for_task`），只会多算、不会漏算。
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
pub struct ForgottenRooms {
    /// 放掉的模型代数（两种形态 × 当前 / 上一代，0–4）。
    pub models: usize,
    /// 被换掉的那份网格缓存里的网格块数。
    pub meshes: usize,
    /// 放掉的换代段数。
    pub swap_segments: usize,
}

static ROOMS: OnceLock<RwLock<ResidentRooms>> = OnceLock::new();

/// `/health.model_cache.resident_rooms` 的非阻塞内存快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct ResidentRoomMemoryStats {
    pub models: usize,
    pub meshes: usize,
    pub mesh_bytes: usize,
}

/// 非阻塞读取常驻房间模型代与三角网缓存字节数；未初始化返回全零，持锁争用时返回 `None`。
pub fn resident_memory_stats() -> Option<ResidentRoomMemoryStats> {
    let Some(lock) = ROOMS.get() else {
        return Some(ResidentRoomMemoryStats::default());
    };
    let rooms = lock.try_read().ok()?;
    rooms.memory_stats()
}

/// 进程级单例。锁只在取放 `Arc` 的那一瞬持有，不跨 `await`。
pub(crate) fn resident_rooms() -> &'static RwLock<ResidentRooms> {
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

/// 进程内换代段账本的全部段（[`SwapLedger`]，M1）：定向准入的取数口，`room::recompute::swaps_for_task` 经它拿。
pub(crate) fn swap_segments() -> Vec<PanelSwap> {
    resident_rooms()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .swap_segments()
}

/// Fixed, already-preloaded room input for a dbnum Task. This accessor performs
/// no file or database I/O; startup (or a prior generation swap) owns rebuilding it.
pub fn current_for_calculation() -> anyhow::Result<Arc<ResidentRoomModel>> {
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

// 换代点（P2）：每轮 drain 进串行锁之后按身份键懒判，键变了才整份重建。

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
/// 两形态同一把键：各 DESI 的冻结令牌摘要（`room::topology::latest_frozen_sources`），与
async fn probe_manifest(
    form: ResidentForm,
    hierarchy: RoomHierarchy,
) -> anyhow::Result<Option<ResidentManifest>> {
    let _ = hierarchy;
    // Both faces use frozen E3D sources, never a database geometry snapshot.
    let key = crate::room::topology::latest_frozen_sources()
        .await?
        .composite;
    Ok(Some(ResidentManifest { form, key }))
}

/// 换代点（P2）：把这一路的当前模型对齐到此刻那一组文件版本，交回归属路径要用的那份。
/// **调用方必须已持 `spatial::state::lock_spatial_serial()`**（源码钉
/// `the_generation_swap_happens_inside_the_spatial_serial_lock`）。换代、本轮读任务、写归属边
/// `None` = 摄入侧没有发布清单，**不是失败**：调用方回到今天的读法。建不起来才是 `Err`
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

// 房间初始化（第 5 轮 Q17–Q20）：启动最前段建模，MDB 全部 DESI，不看 watch_dbnums。
// `lib.rs::initialize_resident_rooms_at_startup` 在空间树装载之后、watcher / worker 之前调
// [`initialize_at_startup`]（P3-b）；门只剩编译期 `project_hd` / `project_hh` 特性。

/// 一个 MDB 设计库文件在本次初始化里清单行的去向（摄入形态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ManifestAction {
    /// 归文件轮次管（被监听）：清单行一个字不动，哪怕陈旧——它的几何随轮次一起发布，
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
pub struct ManifestStep {
    pub dbnum: u32,
    pub path: PathBuf,
    /// 文件此刻的最新会话（`design_sources()` 给的）。
    pub sesno: u32,
    pub action: ManifestAction,
}

/// 一次启动初始化的回执。
#[derive(Debug)]
pub struct StartupInitOutcome {
    pub form: ResidentForm,
    /// 摄入：每个 MDB DESI 的清单去向；读透：空（读透没有清单）。
    pub steps: Vec<ManifestStep>,
    /// 摄入：这次真的前进 / 新增了的行 `(dbnum, sesno, 冻结耗时 ms)`；读透：每个令牌的冻结耗时。
    pub frozen: Vec<(u32, u32, u128)>,
    /// 摄入：清单前进没按计划走完的话——事务没提交（基线没建成 / 有在途文件轮次 / 冻结失败，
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
    pub fn expected_dbnums(&self) -> Vec<u32> {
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
    // （源码钉 `room::load::tests::regenerate_is_requested_only_by_the_reinitialize_entry`）。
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
    let _serial = crate::spatial::state::lock_spatial_serial().await;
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
    let _serial = crate::spatial::state::lock_spatial_serial().await;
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

// 启动初始化的结局：进程内一份给 /health，`room_build:main.resident_blocked` 一格给事后查库。

pub const RESIDENT_MODEL_UPDATING: &str = "RESIDENT_MODEL_UPDATING";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ResidentLifecycle {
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

pub const STARTUP_NOT_EVALUATED_SOURCE: &str = "startup-not-evaluated";

#[derive(Debug, Clone)]
pub(crate) struct ResidentCoordinatorState {
    pub lifecycle: ResidentLifecycle,
    pub last_failure: Option<ResidentFailure>,
    pub progress: ResidentProgress,
    pub startup_report: Option<StartupInitReport>,
    pub room_update_record: Option<RoomUpdateRecord>,
    pub rebuild_backoff: Option<RebuildBackoff>,
    pub generation_swap: Option<GenerationSwapReport>,
    pub degraded_probe: Option<DegradedProbeCooldown>,
}

impl Default for ResidentCoordinatorState {
    fn default() -> Self {
        Self {
            lifecycle: ResidentLifecycle::Disabled {
                source: STARTUP_NOT_EVALUATED_SOURCE.to_string(),
            },
            last_failure: None,
            progress: ResidentProgress::default(),
            startup_report: None,
            room_update_record: None,
            rebuild_backoff: None,
            generation_swap: None,
            degraded_probe: None,
        }
    }
}

fn coordinator_state_slot() -> &'static RwLock<ResidentCoordinatorState> {
    static STATE: OnceLock<RwLock<ResidentCoordinatorState>> = OnceLock::new();
    STATE.get_or_init(|| RwLock::new(ResidentCoordinatorState::default()))
}

pub fn lifecycle() -> ResidentLifecycle {
    coordinator_state_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .lifecycle
        .clone()
}

fn set_lifecycle(state: ResidentLifecycle) {
    coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .lifecycle = state;
}

/// 此刻常驻房间模型这一代（`ResidentRoomModel::input_version`，ADR-073 D12）；`None` = 房间体制
/// 此刻说不出代号（开关关着 / 还在装 / `Blocked`）。`/dbnums` 行上的 `room_alignment` 也报它。
pub fn resident_room_generation() -> Option<String> {
    match lifecycle() {
        ResidentLifecycle::Ready { generation, .. }
        | ResidentLifecycle::Degraded { generation, .. } => Some(generation),
        ResidentLifecycle::Loading { .. }
        | ResidentLifecycle::Blocked { .. }
        | ResidentLifecycle::Unsupported { .. }
        | ResidentLifecycle::Disabled { .. } => None,
    }
}

/// 库上那一格（`dbnum_watermark.model_room_generation`）此刻替不替得了没有 ACK 的根说话
/// （ADR-073 D14 的第 2 层）。`e3d.room.lookup` 与 `/dbnums` 行上的 `room_alignment.current`
/// 共用这一句——两处各写一遍的话，面板会出现「对齐了」而同一个库的查询回 `not_computed`。
pub fn library_room_alignment_is_current(library_room_generation: Option<&str>) -> bool {
    room_alignment_current(
        crate::options::store_mode().is_durable(),
        library_room_generation,
        resident_room_generation().as_deref(),
    )
}

/// 上面那句的纯函数形态。`durable` 那一格不是多余的：进程内嵌 `mem://` 活不过重启，库与水位行
/// 一起消失，那一格不能替没落地的边说话（d-381 的启动屏障要的是本进程逐根算完那一句）。
pub(crate) fn room_alignment_current(durable: bool, library: Option<&str>, resident: Option<&str>) -> bool {
    durable && library.is_some() && library == resident
}

pub fn mark_disabled(source: impl Into<String>) {
    set_lifecycle(ResidentLifecycle::Disabled {
        source: source.into(),
    });
}

pub(crate) fn mark_unsupported(reason: impl Into<String>) {
    set_lifecycle(ResidentLifecycle::Unsupported {
        reason: reason.into(),
    });
}

pub fn mark_loading(phase: impl Into<String>) {
    let phase = phase.into();
    let mut state = coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    reset_progress_locked(&mut state.progress, &phase);
    state.lifecycle = ResidentLifecycle::Loading {
        phase,
        started_at: chrono::Local::now().to_rfc3339(),
    };
}

/// 一份装好的模型对应的生命周期（ADR-073 D8–D10）：没有缺口 = `Ready`；带缺口 = `Degraded`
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
fn mark_failed(error: &anyhow::Error) {
    let reason = format!("{error:#}");
    let mut state = coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    state.last_failure = Some(ResidentFailure {
        reason: reason.clone(),
        at: chrono::Local::now().to_rfc3339(),
    });
    state.lifecycle = ResidentLifecycle::Blocked {
        problems: vec![reason],
    };
}

/// 本进程最近一次 resident 构建 / 换代失败（`/health.room_build.resident.last_failure`）。
/// 只记最近一条：逐条历史在日志里，这一格回答的是「上一次为什么没成」。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ResidentFailure {
    pub reason: String,
    pub at: String,
}

pub fn last_failure() -> Option<ResidentFailure> {
    coordinator_state_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .last_failure
        .clone()
}

/// 业务 ready 门（完成定义 #5）：初始化未完成时，会写房间边的入口不许动手——返回
/// `room_model.rs` 不许出现 `room_resident_model()`），而在状态机里：`Disabled` /
/// `Unsupported` 就是「本进程没有 resident 体制」，放行走今天的路；`Loading` / `Blocked`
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
/// 各段各有一对 done/total：`source-snapshot` 数 MDB 设计库文件，`panel-generate` 数要从设计文件生成的
/// 在册面板（确有待生成的才有这一段，Spec 036），`mesh-warm` 数唯一网格键，
/// `edge-recompute` 数整库房间边重算的库数（「重新生成房间」菜单收尾的那一段，生命周期已回
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ResidentProgress {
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
    /// 为什么不能只凭 `phase` 与逐库计数判在飞（2026-10-15）：那一趟跑在 `Ready` 下，而任务
    /// 开工前对齐的换代（`refresh_before_task` → `initialize_file_backed_at_startup` →
    pub edge_recompute_in_flight: bool,
}

/// 当前构建进度（进程内一份，`/health` 直读）。
pub fn progress() -> ResidentProgress {
    coordinator_state_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .progress
        .clone()
}

/// 把指定的进度字段清零重记：清零**不抹在飞**（2026-10-15），只从当前帧接手 `edge_recompute_in_flight`。
fn reset_progress_locked(slot: &mut ResidentProgress, phase: &str) {
    let in_flight = slot.edge_recompute_in_flight;
    *slot = ResidentProgress {
        phase: phase.to_owned(),
        started_at: chrono::Local::now().to_rfc3339(),
        edge_recompute_in_flight: in_flight,
        ..ResidentProgress::default()
    };
}

/// 把指定的状态槽中的进度清零重记（生产用全局槽，测试用本地槽）。
/// 清零**不抹在飞**（2026-10-15）：换代装载走的就是这条清零（`mark_loading("mesh-warm")`），
/// 展示帧换走之后 `edge-recompute` 那一趟可能还在跑。接手只读 [`RoomRebuildFlight`] 立的那一格
/// （`room_rebuild_regression_a_frame_frozen_by_a_panicked_loop_is_not_a_lifetime_sentence`）。
fn reset_progress_in(state: &RwLock<ResidentCoordinatorState>, phase: &str) {
    let mut guard = state.write().unwrap_or_else(PoisonError::into_inner);
    reset_progress_locked(&mut guard.progress, phase);
}

/// 第三段「在飞」的守卫：**开工即立、销毁即放**。
/// [`ResidentProgress::edge_recompute_in_flight`] 是准入判据，重建闸由它重开。手工成对地
/// 此后每一枚 `POST /api/v1/rooms/rebuild` 都 409「正在重建中」，直到进程重启（2026-10-15，
/// 守卫把这一格的所有权绑在作用域上：`run_rooms_rebuild` 让它活到函数末尾（收尾之后）落下去，
#[must_use = "守卫一落就放开重建准入闸：它要活到第三段（含收尾）走完"]
pub struct RoomRebuildFlight<'a> {
    slot: &'a RwLock<ResidentCoordinatorState>,
}

impl Drop for RoomRebuildFlight<'_> {
    fn drop(&mut self) {
        note_edge_recompute_finished_in(self.slot);
    }
}

/// 第三段开工：换段名（只改相位、不动生命周期——那一段跑在 `Ready` 下，换代已装上、生成照常
pub fn start_edge_recompute(total: usize) -> RoomRebuildFlight<'static> {
    start_edge_recompute_in(coordinator_state_slot(), total)
}

/// 本地槽版本（测试用；生产走 [`start_edge_recompute`]）。
fn start_edge_recompute_in(
    state: &RwLock<ResidentCoordinatorState>,
    total: usize,
) -> RoomRebuildFlight<'_> {
    {
        let mut guard = state.write().unwrap_or_else(PoisonError::into_inner);
        guard.progress.phase = "edge-recompute".to_owned();
        guard.progress.dbnums_total = total;
        guard.progress.dbnums_done = 0;
        guard.progress.edge_recompute_in_flight = true;
    }
    RoomRebuildFlight { slot: state }
}

/// `room::topology::load_room_groups_from_files` 报数：这一轮要处理几个 MDB 设计库文件。
/// 进程级快照——换代重建（`ensure_current` / `rebuild_resident_now`）经过同一段时同样报数。
pub(crate) fn note_source_files_total(total: usize) {
    note_source_files_total_in(coordinator_state_slot(), total);
}

fn note_source_files_total_in(state: &RwLock<ResidentCoordinatorState>, total: usize) {
    let mut guard = state.write().unwrap_or_else(PoisonError::into_inner);
    guard.progress.files_total = total;
    guard.progress.files_done = 0;
}

/// 每处理完一个源文件推进一格——内存 / 磁盘工件命中与重解析都算处理完。
pub(crate) fn note_source_file_done() {
    note_source_file_done_in(coordinator_state_slot());
}

fn note_source_file_done_in(state: &RwLock<ResidentCoordinatorState>) {
    state
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .progress
        .files_done += 1;
}

/// 面板预生成那一段的相位名（生命周期与进度帧共用同一串字面）。
pub const PANEL_GENERATE_PHASE: &str = "panel-generate";

/// 面板预生成报数：这一轮确有 `total` 块在册面板要从设计文件生成（没命中缓存的，或「全部重新生成」）。
/// 正在装载（启动首建 / 重新初始化房间模型，生命周期是 `Loading`）时换段：生命周期相位与进度帧一起换成
/// `panel-generate`。任务开工前对齐的重建跑在 `Ready` / `Degraded` 下，这里不许把它拉成 `Loading` 拒生成
pub(crate) fn note_panel_generate_total(total: usize) {
    note_panel_generate_total_in(coordinator_state_slot(), total);
}

/// 本地槽版本（测试用；生产走 [`note_panel_generate_total`]）。
fn note_panel_generate_total_in(state: &RwLock<ResidentCoordinatorState>, total: usize) {
    if total == 0 {
        return;
    }
    let mut guard = state.write().unwrap_or_else(PoisonError::into_inner);
    if matches!(guard.lifecycle, ResidentLifecycle::Loading { .. }) {
        reset_progress_locked(&mut guard.progress, PANEL_GENERATE_PHASE);
        guard.lifecycle = ResidentLifecycle::Loading {
            phase: PANEL_GENERATE_PHASE.to_owned(),
            started_at: chrono::Local::now().to_rfc3339(),
        };
    }
    guard.progress.panels_total = total;
    guard.progress.panels_done = 0;
}

/// 待生成的面板处理完 `count` 块（拿到回执——成败都算，或确认拿不到回执）。
pub(crate) fn note_panel_generate_done(count: usize) {
    note_panel_generate_done_in(coordinator_state_slot(), count);
}

fn note_panel_generate_done_in(state: &RwLock<ResidentCoordinatorState>, count: usize) {
    state
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .progress
        .panels_done += count;
}

/// `warm_meshes` 开工时报这一轮的唯一网格键总数。
pub(crate) fn note_mesh_warm_total(total: usize) {
    let mut guard = coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    guard.progress.meshes_total = total;
    guard.progress.meshes_done = 0;
    guard.progress.meshes_failed = 0;
}

/// 每个网格键预热完（成败都算完）推进一格。
pub(crate) fn note_mesh_warm_done() {
    coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .progress
        .meshes_done += 1;
}

/// 预热收尾记失败总数（与 `mesh_warm.failed` 同源）。
pub(crate) fn note_mesh_warm_failed(failed: usize) {
    coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .progress
        .meshes_failed = failed;
}

/// 每个库的房间边重算完（成败都算完）推进一格。
pub fn note_recompute_dbnum_done() {
    coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .progress
        .dbnums_done += 1;
}

/// `edge-recompute` 段收工：放下「在飞」——重建准入闸由它重开。生产里只有
/// [`RoomRebuildFlight`] 的 [`Drop`] 走这条路（正常返回、`?`、panic 展开同一条）；
fn note_edge_recompute_finished_in(state: &RwLock<ResidentCoordinatorState>) {
    state
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .progress
        .edge_recompute_in_flight = false;
}

/// 「重新生成房间」（`POST /api/v1/rooms/rebuild`）的开闸门：一把锁里「判 + 翻」——
/// 已是 `Loading`（startup 首建 / 上一趟重建 / 开工前对齐的换代）就不放第二趟进；
/// 上一趟已翻 `Ready` 但逐库边重算（`edge-recompute`）还没跑完，同样不放——那一段
/// [`ResidentProgress::edge_recompute_in_flight`]（[`RoomRebuildFlight`] 持有）：同期的换代
/// 其余各态（含 `Blocked`、`Degraded`）都许进：这一按就是让人把坏掉的那代换掉。
/// （[`RebuildTicket::restore_displaced`]）——和这一趟的独占（[`RebuildExclusive`]）。`None` = 没放进来。
/// 起步阶段是 `clear`——重新初始化的第一步是清理。
pub fn try_begin_rebuild() -> Option<RebuildTicket> {
    // 先取独占、再过闸：没过闸时 `exclusive` 就地放下，独占随之归还。
    let exclusive = RebuildExclusive::try_take()?;
    let displaced = try_begin_rebuild_in(coordinator_state_slot())?;
    Some(RebuildTicket {
        displaced,
        _exclusive: exclusive,
    })
}

/// 有一趟「重新初始化房间模型」正在做：占到门的那一刻立起，那一趟的后台任务走完才放下。
static REBUILD_EXCLUSIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 「重新初始化房间模型」一趟的独占（Spec 036）。取到 = 此刻没有别的一趟在做；放下（`Drop`）= 这一趟走完了。
/// 为什么闸门只看生命周期与「在飞」不够：占门之后、后台任务拿到 [`refresh_lock`] 之前，一趟在占门之前就开始了的
/// 开工前对齐收尾时会按它自己的结果改写生命周期——闸门写的 `Loading` 被盖成就绪。那一小段里生命周期不是
/// `Loading`、逐库重算也还没开始，第二次触发能过闸；两趟随后一前一后拿锁，后一趟的清理落在前一趟的逐库重算
/// 同一格也是生成入口的判据（[`rebuild_in_progress`]）：从触发到逐库重算结束，经接口触发的生成一律不接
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
pub fn rebuild_in_progress() -> bool {
    REBUILD_EXCLUSIVE.load(std::sync::atomic::Ordering::Acquire)
}

/// 启动补齐（Spec 036 FR-033，`room::reinit::complete_at_startup`）接着做上一次没做完的重新初始化时，取的是同一份
/// 独占：补齐期间再触发的那一趟过不了闸（[`try_begin_rebuild`] 先取独占），经接口触发的生成同样不接
/// 取不到 = 此刻已经有一趟重新初始化在做：它会从清理重新来过，补齐让位。
pub(crate) fn try_resume_rebuild() -> Option<RebuildExclusive> {
    RebuildExclusive::try_take()
}

/// 占到门的凭据：被换下的那一帧 + 这一趟的独占。交给后台任务拿着，任务走完放下——下一次触发才过得了闸。
pub struct RebuildTicket {
    displaced: DisplacedState,
    _exclusive: RebuildExclusive,
}

impl RebuildTicket {
    /// 拿到 [`refresh_lock`] 之后重申「初始化中 · 清理」，并记下此刻真正被换下的那一帧（Spec 036 S0）。
    /// 占门在 HTTP 入口里同步做（好立刻回 202 / 409），之后才等这把锁。占门那一刻已经过了自己那道再查、
    pub fn reassert_loading(&mut self) {
        self.displaced =
            reassert_rebuild_loading_in(coordinator_state_slot(), self.displaced.clone());
    }

    /// 清理提交之前中止：把被换下的那一帧放回去（见 [`DisplacedState`]）。独占不在这里放——它跟着凭据，
    pub fn restore_displaced(&self) {
        restore_displaced_in(coordinator_state_slot(), self.displaced.clone());
    }
}

fn try_begin_rebuild_in(state: &RwLock<ResidentCoordinatorState>) -> Option<DisplacedState> {
    let mut guard = state.write().unwrap_or_else(PoisonError::into_inner);
    if matches!(guard.lifecycle, ResidentLifecycle::Loading { .. }) {
        return None;
    }
    // 只看「在飞」那一格（2026-10-15 第五笔）：相位 + 计数是展示——循环里 panic 展开之后那一帧
    if guard.progress.edge_recompute_in_flight {
        return None;
    }
    let displaced = DisplacedState {
        lifecycle: guard.lifecycle.clone(),
        progress: guard.progress.clone(),
    };
    reset_progress_locked(&mut guard.progress, "clear");
    guard.lifecycle = ResidentLifecycle::Loading {
        phase: "clear".to_owned(),
        started_at: chrono::Local::now().to_rfc3339(),
    };
    Some(displaced)
}

/// 「重新初始化房间模型」占门时被换下的那一帧：生命周期 + 进度帧（Spec 036 FR-005 / D1）。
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
fn restore_displaced_in(state: &RwLock<ResidentCoordinatorState>, displaced: DisplacedState) {
    let mut guard = state.write().unwrap_or_else(PoisonError::into_inner);
    // 「在飞」那一格不归展示帧管（见 `reset_progress_in`）：放回旧帧时照样从当前帧接手。
    let in_flight = guard.progress.edge_recompute_in_flight;
    guard.progress = ResidentProgress {
        edge_recompute_in_flight: in_flight,
        ..displaced.progress
    };
    guard.lifecycle = displaced.lifecycle;
}

/// 重申「初始化中 · 清理」，交回此刻真正被换下的那一帧：生命周期仍是 `Loading` 就沿用传进来的那份，否则换成
fn reassert_rebuild_loading_in(
    state: &RwLock<ResidentCoordinatorState>,
    displaced: DisplacedState,
) -> DisplacedState {
    let mut guard = state.write().unwrap_or_else(PoisonError::into_inner);
    let displaced = if matches!(guard.lifecycle, ResidentLifecycle::Loading { .. }) {
        displaced
    } else {
        DisplacedState {
            lifecycle: guard.lifecycle.clone(),
            progress: guard.progress.clone(),
        }
    };
    reset_progress_locked(&mut guard.progress, "clear");
    guard.lifecycle = ResidentLifecycle::Loading {
        phase: "clear".to_owned(),
        started_at: chrono::Local::now().to_rfc3339(),
    };
    displaced
}

/// 「重新生成房间」的重建本体（**不翻生命周期**）：与启动段同一份口径
/// （`ResidentInputs::configured` 取配置 → 与 [`initialize_at_startup`] 同一个装载器建模并装进单例）。
/// 生命周期何时翻由调用方定：「重新生成房间」要在 [`record_startup_init`] 翻 `Ready`
pub async fn rebuild_resident_model(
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

/// 最近一次启动初始化的结局；还没跑过就是 `None`。
pub(crate) fn startup_report() -> Option<StartupInitReport> {
    coordinator_state_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .startup_report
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
pub async fn record_startup_init(result: Result<&StartupInitOutcome, &anyhow::Error>) {
    let (blocked, summary) = match result {
        Ok(outcome) => (None, Some(outcome.summary())),
        Err(error) => (Some(format!("{error:#}")), None),
    };
    let report = StartupInitReport {
        blocked: blocked.clone(),
        summary,
        expected_dbnums: result
            .map(StartupInitOutcome::expected_dbnums)
            .unwrap_or_default(),
        duration_ms: result.ok().map(|outcome| outcome.elapsed_ms),
        rss_bytes: crate::model_domain::model_concurrency::process_rss_bytes(),
        at: chrono::Local::now().to_rfc3339(),
    };
    {
        let mut state = coordinator_state_slot()
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        state.startup_report = Some(report);
        match result {
            Ok(outcome) => match (lifecycle_for(&outcome.model), &outcome.advance_warning) {
                (ResidentLifecycle::Ready { generation, .. }, Some(warning)) => {
                    state.lifecycle = ResidentLifecycle::Degraded {
                        generation,
                        problems: vec![warning.clone()],
                    };
                }
                (lifecycle, _) => state.lifecycle = lifecycle,
            },
            Err(error) => {
                let reason = format!("{error:#}");
                state.last_failure = Some(ResidentFailure {
                    reason: reason.clone(),
                    at: chrono::Local::now().to_rfc3339(),
                });
                state.lifecycle = ResidentLifecycle::Blocked {
                    problems: vec![reason],
                };
            }
        }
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

// 任务开工前对齐（ADR-073 D12，2026-09-16）：常驻模型不再是「启动建一次、进程活多久用多久」。

/// 常驻模型的配置输入：层级口径、房间关键字、房间名校验、网格目录。启动段与任务开工前对齐
/// 共用这一份，免得两处各抄一遍再悄悄分家。`None` = 本进程没有 resident 体制
/// （`project_hd` / `project_hh` 特性都不在）。
pub struct ResidentInputs {
    pub hierarchy: RoomHierarchy,
    pub room_key_words: Vec<String>,
    pub name_matcher: crate::room::model::RoomNameMatcher,
    pub mesh_dir: PathBuf,
}

impl ResidentInputs {
    pub fn configured() -> Option<Self> {
        let hierarchy = RoomHierarchy::configured()?;
        let name_matcher = crate::room::model::RoomNameMatcher::configured();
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
                    "暂停房间计算，继续几何生成"
                } else {
                    "房间归属待核对，几何可继续"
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
                    "暂停房间计算，继续几何生成，缺口记进 /health.features.room.problems"
                } else {
                    "房间归属待核对，几何可继续"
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
/// **持锁期间不许拿库任务锁**：持着库任务锁等对齐的任务会与它互相等死——逐库重算开始之前必须放开。
pub async fn hold_refresh_lock() -> tokio::sync::MutexGuard<'static, ()> {
    refresh_lock().lock().await
}

/// 同一文件版本下重建刚失败过的退避账（审核 P3-6，2026-09-17）。
/// 探针给出的 composite 就是重建的全部输入（MDB 成员清单 + 每个 DESI 的最新会话 + 令牌）：composite 没变、上一次
/// 重建却没成，多半是同一个原因再失败一次——启动 `Blocked` 且原因持续（MDB 读不了、某个 DESI 文件打不开）时，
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
    pub fn health(&self, now: Instant) -> serde_json::Value {
        serde_json::json!({
            "key": self.key.chars().take(12).collect::<String>(),
            "failures": self.failures,
            "last_error": self.last_error,
            "retry_in_ms": u64::try_from(self.retry_at.saturating_duration_since(now).as_millis())
                .unwrap_or(u64::MAX),
        })
    }
}

/// 开工前对齐的重建退避账；没欠着 = `None`。
pub(crate) fn rebuild_backoff() -> Option<RebuildBackoff> {
    coordinator_state_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .rebuild_backoff
        .clone()
}

fn set_rebuild_backoff(state: Option<RebuildBackoff>) {
    coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .rebuild_backoff = state;
}

/// 任务开工前把常驻房间模型对齐到**此刻的文件版本**（ADR-073 D12）。
/// 探针便宜（[`crate::room::topology::latest_frozen_sources`]：成员清单 + 每个 DESI
/// 零 I/O 之外零成本；变了才整份重建——两层缓存（`room-groups-v2` 磁盘工件 / GroupCache 按文件令牌、
/// `room-input-cache` 面板几何按文件的 `initialization_target_hash`）让没变的文件只付重开校验的钱，
/// 真正重算的只有前进了的那几个文件的拓扑与面板几何。装载在 `lock_spatial_serial` 里整份替换
/// （[`initialize_file_backed_at_startup`]），已开工的任务手里的 `Arc` 不受影响——D1「任务期间不换代」
/// 并发的任务开工共用一把 [`refresh_lock`]：第二个到的等第一个重建完，再探一次 composite、多半直接
/// `stage=refresh`（[`lifecycle_after_refresh_failure`]）；此前就没建成（启动 `Blocked`）而这次成了，
pub(crate) async fn refresh_before_task() -> RoomReferenceRefresh {
    refresh_before_task_with(crate::options::room_membership()).await
}

pub(crate) async fn refresh_before_task_with(room_membership: bool) -> RoomReferenceRefresh {
    // `Loading` = 启动段正在建：那份归启动段装，这里不抢着再建一份（任务本来也进不来——worker
    // 排在它之后；即时生成由 `require_room_resident_ready` 挡在门外）。
    if !room_membership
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
    if matches!(lifecycle(), ResidentLifecycle::Loading { .. }) {
        return RoomReferenceRefresh::NotApplicable;
    }
    let face = crate::options::data_face();
    let installed = resident_rooms()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .for_membership(face);
    let mut probe = match crate::room::topology::latest_frozen_sources().await {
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
                crate::room::anchor_sync::sync_room_anchors_best_effort(model).await;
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
    // A SAVEWORK can advance during the read. Only retry after proving
    // that the input changed. An unchanged failing input keeps its backoff.
    let mut retries = 0;
    let rebuilt = loop {
        let result = initialize_file_backed_at_startup(
            ResidentForm::for_face(face),
            inputs.hierarchy.clone(),
            &inputs.room_key_words,
            |name| inputs.name_matcher.is_match(name),
            &inputs.mesh_dir,
            RoomLoadPolicy::Reuse,
        )
        .await;
        if result.is_ok() || retries == 2 {
            break result;
        }
        tokio::time::sleep(Duration::from_millis(80 << retries)).await;
        let Ok(next) = crate::room::topology::latest_frozen_sources().await else {
            break result;
        };
        if next.composite == probe.composite {
            break result;
        }
        probe = next;
        retries += 1;
    };
    match rebuilt {
        Ok(outcome) => {
            // 建成了：退避账清掉（下一次失败从 1 数起）。
            set_rebuild_backoff(None);
            crate::room::anchor_sync::sync_room_anchors_best_effort(&outcome.model)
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
    let reason = format!("{error:#}");
    let mut state = coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    state.last_failure = Some(ResidentFailure {
        reason: reason.clone(),
        at: chrono::Local::now().to_rfc3339(),
    });
    match installed {
        Some(previous) => {
            state.lifecycle = lifecycle_after_refresh_failure(previous, &reason);
            RoomReferenceRefresh::Failed {
                error: reason,
                kept_previous: true,
            }
        }
        None => {
            state.lifecycle = ResidentLifecycle::Blocked {
                problems: vec![reason.clone()],
            };
            RoomReferenceRefresh::Failed {
                error: reason,
                kept_previous: false,
            }
        }
    }
}

/// 本进程最近一次**换代**的观测（`/health.room_build.resident.last_swap`，主计划 §3 P4）。
/// 只有真换了代的那一轮才记——身份键没变是常路，一轮一条会把这一格刷成噪音。`guard_fired`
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

pub(crate) fn record_generation_swap(report: GenerationSwapReport) {
    coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .generation_swap = Some(report);
}

/// `/health.room_build.resident`（Q20 (a)）：启动结局 + 每一路当前模型的统计，无几何的在册面板
/// 按库点名，并标出哪些库在监听限定域之外。`is_watched` 由调用方按 `watch_scope` 给——本模块
/// 只给数，不认识限定域。P4 之后多一格 `last_swap`（最近一次换代的 diff 摘要 + 护栏响没响）。
pub fn resident_health(is_watched: impl Fn(u32) -> bool) -> serde_json::Value {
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
    let snapshot = coordinator_state_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let startup = snapshot.startup_report;
    let mut health = resident_health_from(
        startup.as_ref(),
        snapshot.generation_swap.as_ref(),
        &stats,
        is_watched,
    );
    if let (Some(target), Ok(serde_json::Value::Object(state))) =
        (health.as_object_mut(), serde_json::to_value(&snapshot.lifecycle))
    {
        target.extend(state);
        target.insert(
            "enabled".to_string(),
            serde_json::json!(!matches!(snapshot.lifecycle, ResidentLifecycle::Disabled { .. })),
        );
        // MDB 覆盖判定（完成定义 #1 的观测面）：期望集来自启动那一次枚举（§2.1 只探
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
            serde_json::json!(snapshot.last_failure),
        );
        // 开工前对齐的重建退避账（审核 P3-6）：欠着时给出对着哪一版文件、连续败了几次、还有多久再试。
        target.insert(
            "rebuild_backoff".to_string(),
            snapshot.rebuild_backoff.map_or(serde_json::Value::Null, |backoff| {
                backoff.health(Instant::now())
            }),
        );
        // 换代段账本（审核 M1）：本进程记下的每一段 `from → to`（面板动了什么），定向准入沿它接段。
        target.insert("swap_ledger".to_string(), swap_ledger);
        // 构建进度（「重新生成房间」那一屏与启动首建的数据源）：`Loading` 期间实时前进，
        // 翻篇后留最后一帧；`edge-recompute` 段在 `Ready` 下跑，只有这里看得见它在哪。
        target.insert(
            "progress".to_string(),
            serde_json::to_value(snapshot.progress).unwrap_or(serde_json::Value::Null),
        );
        // 认定漏斗、现行规则、装载计数（Spec 036 FR-042）：拿不到就是 null，不填 0。
        for (name, value) in crate::room::load::health_fields(load.as_ref()) {
            target.insert(name.to_string(), value);
        }
        let room_record = snapshot.room_update_record;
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

fn degraded_self_heal_due(built_at: Instant, key: &str, now: Instant) -> bool {
    if now.saturating_duration_since(built_at) < REBUILD_BACKOFF_BASE {
        return false;
    }
    let guard = coordinator_state_slot()
        .read()
        .unwrap_or_else(PoisonError::into_inner);
    match guard.degraded_probe.as_ref() {
        Some(cooldown) if cooldown.key == key => now >= cooldown.retry_at,
        _ => true,
    }
}

fn note_degraded_probe_settled() {
    coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .degraded_probe = None;
}

fn note_degraded_probe_unchanged(key: &str, now: Instant) {
    let mut state = coordinator_state_slot()
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    let attempts = match state.degraded_probe.as_ref() {
        Some(prev) if prev.key == key => prev.attempts.saturating_add(1),
        _ => 1,
    };
    state.degraded_probe = Some(DegradedProbeCooldown {
        key: key.to_string(),
        attempts,
        retry_at: now + RebuildBackoff::cooldown(attempts),
    });
}

#[doc(hidden)]
pub struct TestLifecycleScope {
    restore: ResidentLifecycle,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl TestLifecycleScope {
    pub fn enter() -> Self {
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

    pub fn set(&self, state: ResidentLifecycle) {
        set_lifecycle(state);
    }
}

impl Drop for TestLifecycleScope {
    fn drop(&mut self) {
        set_lifecycle(self.restore.clone());
    }
}

#[cfg(test)]
#[path = "room_rebuild_regression_tests.rs"]
mod room_rebuild_regression_tests;

#[cfg(test)]
mod tests;
