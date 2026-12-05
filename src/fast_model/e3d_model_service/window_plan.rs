#![allow(unused_imports)]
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
use crate::fast_model::e3d_mesh_store::{LineKind, baked_lines_id, ensure_lines_file, read_mesh_file};
use crate::fast_model::historical_input::HistoricalInputLru;
use crate::fast_model::model_memory_store::{
    CommitScope, ModelMemoryStore, ProjectedGeometry, ProjectedLine, ProjectedShape, ProjectedTube,
    ProjectionCommit, ProjectionScope, RootReceipt, packed_refno,
};


use super::{DependencySessions, E3dModelService, GENERATION_INPUT_CACHE, GenerationInput, PeerSessions, SourceIndex, ancestor_chain, bake_element, bake_elements, bake_lines, empty_peer_sessions, generation_input, generation_input_still_current, parse_refno, persisted_world_transform, project_baked_lines, project_geometry_delta, scan_index, whole_root_removals};

/// 刚体前移执行体（ADR-066 B6）一轮的结果：哪些根走成便宜路（`completed`），哪些是「回执已在 T」
/// 的窗口重放（`replayed`——投影一字未动、按已完成计，见 [`republish_gate`]），哪些回退整根重算
/// （`fallbacks`，带原因）。回退永远正确、只是不省。用 pdms `a/b` 串标识根，方便与 `UnitTask` 对齐。
#[derive(Debug, Default)]
pub struct RigidMotionReport {
    pub completed: Vec<String>,
    pub replayed: Vec<String>,
    pub fallbacks: Vec<(String, String)>,
}

/// 刚体前移执行体一次吃的一根。`source_start_sesno` 是规划器算 `Δ` 的窗口基线 S（随
/// [`TransformUnit`](crate::data_interface::rigid_motion::TransformUnit) 的线格式带过来）：
/// `Δ = W_T·W_S⁻¹` 只对「投影还停在 S」的记录成立，重放闸拿它对回执，对不上就回退 regen。
#[derive(Debug, Clone)]
pub struct RigidMotionUnit {
    pub root_refno: String,
    pub source_start_sesno: u32,
    pub anchors: Vec<TransformAnchor>,
}

/// 单元级发布执行体（ADR-080 D4）一轮的结果，与 [`RigidMotionReport`] 同形：`completed` 走成了局部提交，
/// `replayed` 是「回执已在 T」的窗口重放（投影一字未动、按已完成计），`fallbacks` 回退整根重算（带原因；
/// D8：任何一件不成都整根回退，回退永远正确、只是不省）。`receipt_only` 是 `completed` 的**子集**——
/// 局部清单为空、只把回执推到 T 的那几根（ADR-080 D10：只被 `no_model` 候选碰到的根，一件几何都没重建），
/// 只作观测。
#[derive(Debug, Default)]
pub struct UnitPublishReport {
    pub completed: Vec<String>,
    pub replayed: Vec<String>,
    pub fallbacks: Vec<(String, String)>,
    pub receipt_only: Vec<String>,
}

/// 刚体前移与单元增量共用的「根名 + 本窗基线」。
pub(crate) trait RepublishNamed {
    fn republish_root(&self) -> &str;
    fn republish_baseline(&self) -> u32;
}

impl RepublishNamed for RigidMotionUnit {
    fn republish_root(&self) -> &str {
        &self.root_refno
    }
    fn republish_baseline(&self) -> u32 {
        self.source_start_sesno
    }
}

impl RepublishNamed for UnitPublishUnit {
    fn republish_root(&self) -> &str {
        &self.root_refno
    }
    fn republish_baseline(&self) -> u32 {
        self.source_start_sesno
    }
}

pub(crate) fn republish_specs<'a>(
    units: impl Iterator<Item = (&'a str, u32)>,
    target_sesno: u32,
) -> Vec<crate::fast_model::durable_root_hydrate::RepublishRoot> {
    units
        .filter_map(|(root_refno, baseline_sesno)| {
            Some(crate::fast_model::durable_root_hydrate::RepublishRoot {
                root: parse_refno(root_refno).ok()?,
                baseline_sesno,
                target_sesno,
            })
        })
        .collect()
}

/// 单元级发布执行体一次吃的一根。`source_start_sesno` 是 `plan_update(S→T)` 的窗口基线 S：局部清单只对
/// 「投影还停在 S」的根成立——回执已在 T 是重放，既不在 S 也不在 T 是半截状态或别的路径动过它，两者
/// 都不许把局部清单叠上去（[`republish_gate`]，ADR-080 D4）。
///
/// `no_model_only`（ADR-080 D10）：规划器判这根这一窗**只被账本去向 `no_model` 的候选碰到**——闭包直接命中、
/// 不是级联（C2 / C8 / P4）扩进来的、S 端已发布且安定、归到它名下的每个候选都是 `no_model`。只有带着它，
/// 生产方切出来的**空**子计划才许当「这根名下没有一件几何要变」发一份空的 `Partial`（只推回执）；不带它的
/// 空子计划照旧回退整根 regen——选根看得比 `plan_update` 远，空清单不是「没变」。
#[derive(Debug, Clone)]
pub struct UnitPublishUnit {
    pub root_refno: String,
    pub source_start_sesno: u32,
    pub no_model_only: bool,
}

/// 单元级发布一根的**局部**产出（ADR-080 D2 的 `Partial`）：只点名这几件，缺席什么也不证明，要删的
/// 必须写进 `removals`。`scope` 与回执由执行体盖——生产方给不出整根的章（D5：存储在写锁里算），
/// 也不该替执行体决定这一笔是不是局部。
#[derive(Debug, Default)]
pub struct UnitDelta {
    pub tube_branch_resets: Vec<RefNo>,
    pub removals: Vec<String>,
    pub upserts: Vec<ProjectedGeometry>,
    /// 本轮局部增量要删除的 3D 线框 `record_id`。
    pub line_removals: Vec<String>,
    /// 本轮局部增量要新增/替换的 3D 线框记录。
    pub line_upserts: Vec<ProjectedLine>,
    /// 本轮重算出来的不可变目标（D5：不沿用旧回执的）。
    pub model_target: Option<ModelTarget>,
    /// 本次触到的每条路由容器（BRAN）在 T 端**应有**的管段数——生产方按 `route_tubes_of` 另记一账，
    /// 不从 `upserts` 里数回来。管段完整性门（D6 / 实施约束 4，[`tube_segment_completeness`]）拿它对
    /// `upserts` 里真带上的段数：`tube_branch_resets` 是整段重写，漏一段就是静默丢管。
    /// 键是 `(word0, word1)`——`RefNo` 不实现 `Ord`，与 `owners` 表同一约定。
    pub tube_segments: BTreeMap<(u32, u32), usize>,
}

impl UnitDelta {
    /// 一件几何都不动：不插、不删、不整段重写。这样的产出只有一个合法来源——生产方对一根**只被
    /// `no_model` 候选碰到**的根切出空子计划（ADR-080 D10）；发出去就是「只推回执」。
    pub fn is_empty(&self) -> bool {
        self.upserts.is_empty()
            && self.removals.is_empty()
            && self.tube_branch_resets.is_empty()
            && self.line_upserts.is_empty()
            && self.line_removals.is_empty()
    }
}

/// 管段完整性门（ADR-080 D6 / 实施约束 4）：一次 `Partial` 若触到某条 BRAN 的管身，它的管身按**整段**处理——
/// 存储那边 `tube_branch_resets` 一碰就清光那条分支的全部旧段，`upserts` 里没带上的段不会有人替它留着，
/// 而且两边都不报错（`a_partial_commit_that_resets_a_branch_still_clears_every_segment_of_it` 演的就是这个）。
///
/// 所以在产出与提交之间核三件事，任一不成就整根回退 regen（D8），**不发**：
/// 1. `upserts` 里带了 C 的管段，C 就必须在 `tube_branch_resets` 里——不重置，旧段会留在新段旁边成鬼影；
/// 2. 触到的每条 C（重置的 ∪ 带了段的）都要在 `tube_segments` 里有账——没账就没法核；
/// 3. `upserts` 里 C 的段数 == 账上的段数——少了是漏段，多了是账错，都不许发。
///
/// 只数管段数，不核 `route_ordinal` 连不连续：退化槽位本就不出几何（`execute_plan` 的 `kept` 只收真建成的），
/// 序号有洞是正常形状。
pub(crate) fn tube_segment_completeness(delta: &UnitDelta) -> Result<(), String> {
    let key = |refno: RefNo| (refno.word0, refno.word1);
    let mut carried = BTreeMap::<(u32, u32), usize>::new();
    for record in &delta.upserts {
        if let GeometryId::ImpliedTube {
            container_refno, ..
        } = &record.geometry_id
        {
            let container = parse_refno(container_refno).map_err(|error| {
                format!("unparsable tube container {container_refno}: {error:#}")
            })?;
            *carried.entry(key(container)).or_default() += 1;
        }
    }
    let resets = delta
        .tube_branch_resets
        .iter()
        .map(|branch| key(*branch))
        .collect::<BTreeSet<_>>();
    let touched = carried
        .keys()
        .copied()
        .chain(resets.iter().copied())
        .collect::<BTreeSet<_>>();
    for container in touched {
        let name = RefNo::new(container.0, container.1);
        let carried = carried.get(&container).copied().unwrap_or(0);
        if !resets.contains(&container) {
            return Err(format!(
                "BRAN {name}: {carried} tube segment(s) upserted without resetting the branch; \
                 stale segments would survive next to the new ones"
            ));
        }
        let Some(expected) = delta.tube_segments.get(&container).copied() else {
            return Err(format!(
                "BRAN {name}: branch reset with {carried} tube segment(s) but no segment count \
                 declared for it; cannot prove the partial manifest carries every segment"
            ));
        };
        if carried != expected {
            return Err(format!(
                "BRAN {name}: partial manifest carries {carried} tube segment(s), plan expects \
                 {expected}; a reset would silently drop the rest"
            ));
        }
    }
    Ok(())
}

/// 规划期已打开的两端 `DbSet` / `SourceIndex`（Issue #50 / ADR-080 A7）：`UnitDeltaProducer::open`
/// 直接复用，避免同库 S / T 在单库槽位的 `GENERATION_INPUT_CACHE` 里互相逐出并重复扫索引、开 `DbSet`。
/// "这份输入是哪个文件的"不在这里记：分域由 [`WindowPlanKey`] 一处负责，载荷与键在
/// [`window_plan_sets`] 里同时构造，两处不会漂。
#[derive(Clone)]
pub(crate) struct CachedWindowInputs {
    pub(crate) base_set: Arc<DbSet>,
    pub(crate) base_index: Arc<SourceIndex>,
    pub(crate) target_set: Arc<DbSet>,
    pub(crate) target_index: Arc<SourceIndex>,
    /// 打开这两端集合的 service 的依赖会话表（S 端、T 端）。集合懒开目录库时按这张表钉会话、往这张表里记，
    /// `ModelTarget` 也只能从它算——换一张表配，回执的目录依赖就不是几何实际读的那一份。规划器的输入先以
    /// `None` 入缓存，由 [`E3dModelService::bind_window_input_dependencies`] 补上；没补上的，执行体只复用
    /// 计划、不复用集合。
    pub(crate) dependency_sessions: Option<(DependencySessions, DependencySessions)>,
    /// 预开对等库（非 `CATA`、非本库且 `pin.sesno` 为 `None` 的 live 成员库，如对等 `DESI`）在开库那刻的会话快照。
    pub(crate) peer_sessions: Option<(PeerSessions, PeerSessions)>,
}

impl CachedWindowInputs {
    pub(crate) fn planned(
        base_set: Arc<DbSet>,
        base_index: Arc<SourceIndex>,
        target_set: Arc<DbSet>,
        target_index: Arc<SourceIndex>,
    ) -> Self {
        Self {
            base_set,
            base_index,
            target_set,
            target_index,
            dependency_sessions: None,
            peer_sessions: None,
        }
    }

    pub(crate) fn from_generation_inputs(base: &GenerationInput, target: &GenerationInput) -> Self {
        Self {
            base_set: base.set.clone(),
            base_index: base.index.clone(),
            target_set: target.set.clone(),
            target_index: target.index.clone(),
            dependency_sessions: Some((
                base.dependency_sessions.clone(),
                target.dependency_sessions.clone(),
            )),
            peer_sessions: Some((base.peer_sessions.clone(), target.peer_sessions.clone())),
        }
    }

    pub(crate) fn generation_inputs(&self) -> Option<(GenerationInput, GenerationInput)> {
        let (base_sessions, target_sessions) = self.dependency_sessions.as_ref()?;
        let (base_peers, target_peers) = self
            .peer_sessions
            .as_ref()
            .map(|(b, t)| (b.clone(), t.clone()))
            .unwrap_or_else(|| (empty_peer_sessions(), empty_peer_sessions()));
        Some((
            GenerationInput {
                set: self.base_set.clone(),
                index: self.base_index.clone(),
                dependency_sessions: base_sessions.clone(),
                peer_sessions: base_peers,
            },
            GenerationInput {
                set: self.target_set.clone(),
                index: self.target_index.clone(),
                dependency_sessions: target_sessions.clone(),
                peer_sessions: target_peers,
            },
        ))
    }
}

/// 一窗 `plan_update(S→T)` 的四个动作集，从 [`UpdatePlan`] 里拆出来按根切分（ADR-080 D1：单元级发布
/// **直接吃 `plan_update` 的产出**，不引入第二套变更检测）。`UpdatePlan` 会被 `execute_plan` 整个吃掉、
/// 又不 `Clone`，所以一窗算一次放在这里，逐根切出子计划再执行。
///
/// `Clone` 是为 Issue #50 的窗口计划缓存：规划器（`WindowRootSources::collect`）与单元级发布执行体
/// （`UnitDeltaProducer::open`）对同一窗各算一次 `plan_update`，300.5s 重复开销。缓存用 `Arc` 共享，
/// `Clone` 只在缓存未命中时兜底构造用。
#[derive(Clone)]
pub(crate) struct WindowPlanSets {
    /// 这份计划属于哪个库、哪份文件、哪一窗。缓存键由它派生，插入不再另收一个键。
    pub(crate) key: WindowPlanKey,
    pub(crate) regenerate: BTreeSet<(u32, u32)>,
    pub(crate) remove: BTreeSet<(u32, u32)>,
    pub(crate) regenerate_derived: BTreeSet<(u32, u32)>,
    pub(crate) derived_stale: BTreeSet<GeometryId>,
    pub(crate) regenerate_marks: BTreeSet<(u32, u32)>,
    pub(crate) remove_marks: BTreeSet<(u32, u32)>,
    /// 规划器退化成整库重建的原因（ADR-080 Q4）：非空时四个集合全空，一根都不许走局部——
    /// 空产出不是「没变」。
    pub(crate) full_rebuild: Option<String>,
    /// 计划期就读挂的候选 / 容器数（`unresolved` + `derived_stale_unreadable`）：非零时这一窗的
    /// 分类不可信，一根都不许走局部（D8）。
    pub(crate) unreadable: usize,
    /// 账本上每个候选的去向（`ChangeLedger::dispositions`，`(word0, word1)` 键）。D10 的生产方守卫拿它
    /// 复核「这根名下的候选全是 `no_model`」——规划器的提示与生产方的计划是两次独立算的（实施约束 12），
    /// 空子计划能不能当「没变」发，两边都得点头。
    pub(crate) dispositions: Vec<((u32, u32), Disposition)>,
    /// 规划期已打开的两端 `DbSet` 与 `SourceIndex`（Issue #50 / ADR-080 A7）：`UnitDeltaProducer::open`
    /// 直接复用，避免同库 S / T 在单库槽位的 `GENERATION_INPUT_CACHE` 里互相逐出并重复扫索引、开 `DbSet`。
    pub(crate) inputs: Option<CachedWindowInputs>,
}

/// 窗口计划在缓存里的分域键：**dbnum 不够**。同号跨项目副本（MDB 路由目录允许）可以有各自的
/// 文件、甚至相同的会话号；只按 `(dbnum, S, T)` 会串项目，只靠复核载荷里的文件又会让两个项目
/// 互相把对方的计划顶掉（谁最后规划谁留下）。文件身份是键的一部分，两个项目各留一份。
///
/// 字段私有、只能经 `WindowPlanKey::new` 构造：四个分量就是分域规则本身，不接受调用方自己拼
/// 元组。`WindowPlanSets` 自带这个键，插入时由载荷派生键（`WindowPlanCache::insert`）——
/// 不会出现「键里一个文件、载荷里另一个文件」。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct WindowPlanKey {
    pub(crate) dbnum: u32,
    pub(crate) file: PathBuf,
    pub(crate) base_sesno: u32,
    pub(crate) target_sesno: u32,
}

impl WindowPlanKey {
    pub(crate) fn new(dbnum: u32, file: &Path, base_sesno: u32, target_sesno: u32) -> Self {
        Self {
            dbnum,
            file: file.to_path_buf(),
            base_sesno,
            target_sesno,
        }
    }

    /// 同一个库、同一个文件上的另一窗：淘汰规则按这一条替换旧窗。
    pub(crate) fn same_file_other_window(&self, other: &Self) -> bool {
        self.dbnum == other.dbnum
            && self.file == other.file
            && (self.base_sesno, self.target_sesno) != (other.base_sesno, other.target_sesno)
    }

    pub(crate) fn file(&self) -> &Path {
        &self.file
    }
}

/// Issue #50：窗口计划缓存本体。容量与淘汰规则只在这里写一次：
/// 1. 同库同文件新窗替换该文件的旧窗——旧 `DbSet` / `SourceIndex` 句柄不随新窗继续滞留；
///    **别的项目 / 别的文件不替它背锅**（键里有文件身份）；
/// 2. 总条目超过 `WindowPlanCache::CAPACITY` 时淘汰最久没用的一格（插入与命中都算一次使用）——会话号是
///    各文件自己的计数，跨库比大小挑不出谁旧，按它淘汰会把会话少的库刚规划完的窗先挤掉；
/// 3. 同键重插直接替换。
/// 键由载荷自带的 `WindowPlanSets::key` 派生，插入不接受第二个键；被移出的 `Arc` 返回给调用方，
/// 由它在锁外释放。
pub(crate) struct WindowPlanCache {
    pub(crate) entries: HashMap<WindowPlanKey, CachedWindowPlan>,
    pub(crate) clock: u64,
}

pub(crate) struct CachedWindowPlan {
    pub(crate) sets: Arc<WindowPlanSets>,
    pub(crate) last_used: u64,
}

impl WindowPlanCache {
    /// 长生命周期进程最多留几窗计划：多一窗就多一副 `DbSet` / `SourceIndex` 句柄。
    pub(crate) const CAPACITY: usize = 8;

    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            clock: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    pub(crate) fn get(&mut self, key: &WindowPlanKey) -> Option<Arc<WindowPlanSets>> {
        let now = self.tick();
        let cached = self.entries.get_mut(key)?;
        cached.last_used = now;
        Some(cached.sets.clone())
    }

    pub(crate) fn insert(&mut self, sets: Arc<WindowPlanSets>) -> Vec<Arc<WindowPlanSets>> {
        let key = sets.key.clone();
        let mut evicted = self
            .entries
            .keys()
            .filter(|cached| cached.same_file_other_window(&key))
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|stale| self.entries.remove(&stale))
            .map(|stale| stale.sets)
            .collect::<Vec<_>>();
        while !self.entries.contains_key(&key) && self.entries.len() >= Self::CAPACITY {
            let Some(least_recent) = self
                .entries
                .iter()
                .min_by_key(|(_, cached)| cached.last_used)
                .map(|(cached, _)| cached.clone())
            else {
                break;
            };
            if let Some(old) = self.entries.remove(&least_recent) {
                evicted.push(old.sets);
            }
        }
        let last_used = self.tick();
        if let Some(old) = self
            .entries
            .insert(key, CachedWindowPlan { sets, last_used })
        {
            evicted.push(old.sets);
        }
        evicted
    }

    /// 给 `key` 那一格的输入补上依赖会话表，只认 `base` / `target` 这两个集合本身：那一格若已被另一次
    /// 规划换成别的集合，就不动它。返回被换下的旧载荷，由调用方在锁外释放。
    pub(crate) fn bind_dependencies(
        &mut self,
        key: &WindowPlanKey,
        base: &Arc<DbSet>,
        target: &Arc<DbSet>,
        sessions: &DependencySessions,
    ) -> Option<Arc<WindowPlanSets>> {
        self.bind_dependencies_with_peers(key, base, target, sessions, None)
    }

    pub(crate) fn bind_dependencies_with_peers(
        &mut self,
        key: &WindowPlanKey,
        base: &Arc<DbSet>,
        target: &Arc<DbSet>,
        sessions: &DependencySessions,
        peer_sessions: Option<PeerSessions>,
    ) -> Option<Arc<WindowPlanSets>> {
        let cached = self.entries.get_mut(key)?;
        let inputs = cached.sets.inputs.as_ref()?;
        if !Arc::ptr_eq(&inputs.base_set, base) || !Arc::ptr_eq(&inputs.target_set, target) {
            return None;
        }
        let mut bound = WindowPlanSets::clone(&cached.sets);
        if let Some(inputs) = bound.inputs.as_mut() {
            inputs.dependency_sessions = Some((sessions.clone(), sessions.clone()));
            if let Some(peers) = peer_sessions {
                inputs.peer_sessions = Some((peers.clone(), peers));
            }
        }
        Some(std::mem::replace(&mut cached.sets, Arc::new(bound)))
    }

    pub(crate) fn remove_key(&mut self, key: &WindowPlanKey) -> Option<Arc<WindowPlanSets>> {
        self.entries.remove(key).map(|cached| cached.sets)
    }

    pub(crate) fn forget_where(
        &mut self,
        mut predicate: impl FnMut(&WindowPlanSets) -> bool,
    ) -> Vec<Arc<WindowPlanSets>> {
        let matching: Vec<WindowPlanKey> = self
            .entries
            .iter()
            .filter_map(|(key, cached)| predicate(&cached.sets).then(|| key.clone()))
            .collect();
        matching
            .into_iter()
            .filter_map(|key| self.entries.remove(&key).map(|cached| cached.sets))
            .collect()
    }
}

/// Issue #50：窗口计划缓存。规划器（`WindowRootSources::collect`）算出的 `plan_update(S→T)`
/// 与两端输入按 `(dbnum, file, base_sesno, target_sesno)` 存一份 `Arc`，单元级发布执行体
/// （`UnitDeltaProducer::open`）同一窗直接拿，省掉重复 `scan_index` + `build_set` +
/// `collect_window` + `plan_update`。
pub(crate) static WINDOW_PLAN_CACHE: OnceLock<std::sync::Mutex<WindowPlanCache>> = OnceLock::new();

pub(crate) fn window_plan_cache() -> &'static std::sync::Mutex<WindowPlanCache> {
    WINDOW_PLAN_CACHE.get_or_init(|| std::sync::Mutex::new(WindowPlanCache::new()))
}

/// 一窗计划折成缓存的载荷：分域键在这里与 `plan_update` 的产出绑定，规划器与执行体兜底路径
/// 都从这里构造，字段口径只写一次。
pub(crate) fn window_plan_sets(
    dbnum: u32,
    file: &Path,
    base_sesno: u32,
    target_sesno: u32,
    plan: &UpdatePlan,
    inputs: Option<CachedWindowInputs>,
) -> Arc<WindowPlanSets> {
    Arc::new(WindowPlanSets {
        key: WindowPlanKey::new(dbnum, file, base_sesno, target_sesno),
        regenerate: plan.regenerate.clone(),
        remove: plan.remove.clone(),
        regenerate_derived: plan.regenerate_derived.clone(),
        derived_stale: plan.derived_stale.clone(),
        regenerate_marks: plan.regenerate_marks.clone(),
        remove_marks: plan.remove_marks.clone(),
        full_rebuild: plan.full_rebuild.clone(),
        unreadable: plan.report.unresolved.len() + plan.report.derived_stale_unreadable.len(),
        dispositions: plan.ledger.dispositions().to_vec(),
        inputs,
    })
}

/// 把一份载荷按它自带的键存入缓存；淘汰规则由 `WindowPlanCache` 一处决定。
pub(crate) fn insert_window_plan_sets(sets: Arc<WindowPlanSets>) {
    let evicted = {
        let mut cache = window_plan_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.insert(sets)
    };
    drop(evicted);
}

/// 从窗口计划缓存取一份 `Arc`。命中返回 `Some`，未命中返回 `None`（调用方自行计算并回填）。
pub(crate) fn cached_window_plan_sets(
    dbnum: u32,
    file: &Path,
    base_sesno: u32,
    target_sesno: u32,
) -> Option<Arc<WindowPlanSets>> {
    let key = WindowPlanKey::new(dbnum, file, base_sesno, target_sesno);
    window_plan_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
}

impl E3dModelService {
    /// 把本 service 的依赖会话表绑到缓存里同一窗的两端输入上。规划器用本 service `build_set` 打开
    /// `base` / `target`、经 `WindowRootSources::collect` 入缓存之后调：执行体是另一个 service，命中时
    /// 必须配打开这两个集合的这张表，而不是它自己的。
    pub(crate) fn bind_window_input_dependencies(
        &self,
        dbnum: u32,
        file: &Path,
        base_sesno: u32,
        target_sesno: u32,
        base: &Arc<DbSet>,
        target: &Arc<DbSet>,
    ) {
        let key = WindowPlanKey::new(dbnum, file, base_sesno, target_sesno);
        let peer_snapshot: BTreeMap<u32, u32> = self
            .peer_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|(&(target_db, peer_db), &sesno)| (target_db == dbnum).then_some((peer_db, sesno)))
            .collect();
        let replaced = window_plan_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .bind_dependencies_with_peers(
                &key,
                base,
                target,
                &self.dependency_sessions,
                Some(Arc::new(peer_snapshot)),
            );
        drop(replaced);
    }
}

impl WindowPlanSets {
    /// 这一窗的计划能不能给局部发布切子计划（ADR-080 D8 ① ②）：退化成整库重建的计划四个集合全空，
    /// 切出来的子计划执行后是**空产出**，把它当「没变」盖一个 T 章就是静默缺件（Q4）；计划期有读挂的
    /// 分类不可信，整窗一根都不许走局部。
    pub(crate) fn admits_partial_publish(&self) -> anyhow::Result<()> {
        if let Some(reason) = &self.full_rebuild {
            bail!(
                "window plan degraded to a full rebuild; a partial manifest would publish an empty \
                 delta as \"unchanged\": {reason}"
            );
        }
        anyhow::ensure!(
            self.unreadable == 0,
            "window plan has {} unreadable candidate(s) / container(s); its classification cannot \
             back a partial manifest",
            self.unreadable
        );
        Ok(())
    }
}

/// D10 的生产方守卫：这根名下（两端属主链任一端经过它，或候选就是它）的账本候选**全部**去向
/// `no_model`，且至少有一个。成立时「子计划为空」才读得成「这一窗 DESI 侧没有一件几何要变」——
/// 去向 `no_model` 的候选是两票元数据门放行的（字典 DCHC=0 ∨ 是戳，∧ 生成器不读），按构造不改几何。
///
/// 两种不成立各是一种「空清单不是没变」：名下一个候选都没有 = 这根不是被账本碰到的（级联 / 恢复 /
/// 目录名单——选根看得比 `plan_update` 远）；名下有 `rolled_up` / `unresolved` 的候选却切出空子计划 =
/// 它折进的单元不在这根之下（嵌套根）或分类不可信，都不许拿空清单盖 T 章。
///
/// **不看候选在根之上的方向**（与刚体路的归因差这一条，故意的）：祖先闭包按构造不因根之上的种子把根
/// 收进来；根之上的改动若真波及根下几何（挪 ZONE / 换类型 / 删除），e3d-model 的级联会把根下的单元放进
/// 动作集，子计划就不空——空子计划这一支根本走不到。反过来把 `WORL` 的 `UPDT` 一类每窗必跳的祖先候选算
/// 进来，这条路在真库上一次都打不着。
pub(crate) fn root_touched_only_by_no_model_candidates(
    dispositions: &[((u32, u32), Disposition)],
    root: RefNo,
    owners_s: &BTreeMap<(u32, u32), RefNo>,
    owners_t: &BTreeMap<(u32, u32), RefNo>,
) -> anyhow::Result<()> {
    let packed_root = packed_refno(root);
    // 链含自身：候选就是根也算「名下」；两端表里都没有的候选链上只有它自己，除了它是根之外归不到谁。
    let under = |unit: (u32, u32), owners: &BTreeMap<(u32, u32), RefNo>| {
        ancestor_chain(RefNo::new(unit.0, unit.1), owners).map(|chain| chain.contains(&packed_root))
    };
    let mut attributed = 0usize;
    for (key, disposition) in dispositions {
        if !(under(*key, owners_t)? || under(*key, owners_s)?) {
            continue;
        }
        attributed += 1;
        anyhow::ensure!(
            *disposition == Disposition::NoModel,
            "candidate {}/{} under root {root} is {disposition:?}, not no_model; an empty partial \
             manifest cannot stand for its change",
            key.0,
            key.1
        );
    }
    anyhow::ensure!(
        attributed > 0,
        "no ledger candidate is attributed to root {root}; it was selected for a reason a partial \
         DESI delta cannot see (cascade / recovery)"
    );
    Ok(())
}

/// 一根子计划里 `execute_plan` 的 `removals` **唯一**许来自的三处（ADR-080 D6 第一条）：
/// `remove` 的单元（窗里删掉的 + 迁出这根的）、`regenerate` 里画不出 / 画失败而被擦掉的单元、
/// 派生容器 base 端的旧管段键（要重算的 + 迁出这根而退休的容器，见 [`RootSubplan`]）。
pub(crate) struct RootPlanSets {
    pub(crate) regenerate: BTreeSet<(u32, u32)>,
    pub(crate) remove: BTreeSet<(u32, u32)>,
    pub(crate) derived_stale: BTreeSet<GeometryId>,
    /// 迁出这根的路由容器：生产方替它在管段账上记 0，管段门按整段清空放行。
    pub(crate) retired_containers: BTreeSet<(u32, u32)>,
}

/// D6 第一条的守卫：产出里每一条 removal 都要能回溯到子计划。回溯不到就是 `execute_plan` 在别处
/// 又推出了一条删除——局部提交下那就是静默丢件，整根回退（D8）。
pub(crate) fn removals_trace_back_to_the_plan(
    sets: &RootPlanSets,
    removals: &[GeometryId],
) -> anyhow::Result<()> {
    for removal in removals {
        let traced = match removal {
            GeometryId::Element { refno } => {
                let unit = parse_refno(refno)?;
                let unit = (unit.word0, unit.word1);
                sets.remove.contains(&unit) || sets.regenerate.contains(&unit)
            }
            GeometryId::ImpliedTube { .. } => sets.derived_stale.contains(removal),
        };
        anyhow::ensure!(
            traced,
            "removal {removal:?} does not trace back to the root's plan (neither UpdatePlan.remove / \
             regenerate nor derived_stale); refusing to publish it as a partial manifest"
        );
    }
    Ok(())
}

/// 不可变目标在**设计窗之外**的那几格有没有变：项目、设计文件身份、目录依赖（含会话）、模板、
/// 生成器指纹、细分档。变了就不是一窗 DESI 差分能覆盖的——core 对目录 / 几何集变化走的是 `REPALL`，
/// 我方对应整根重算；只有 `design.session` / `design.digest` 前移是局部发布该看到的那一格。
pub(crate) fn same_target_outside_the_design_window(published: &ModelTarget, current: &ModelTarget) -> bool {
    published.project == current.project
        && published.design.dbnum == current.design.dbnum
        && published.design.db_type == current.design.db_type
        && same_file_path(&published.design.file, &current.design.file)
        && published.catalogue.len() == current.catalogue.len()
        && published
            .catalogue
            .iter()
            .zip(current.catalogue.iter())
            .all(|(old, new)| same_file_target(old, new))
        && published.template_attlib_digest == current.template_attlib_digest
        && published.generator_fingerprint == current.generator_fingerprint
        && published.tessellation_profile == current.tessellation_profile
}

/// 模型目标里记文件用的路径写法：去掉 Windows `canonicalize()` 给的长路径前缀（`\\?\D:\…` → `D:\…`，
/// `\\?\UNC\服务器\共享` → `\\服务器\共享`）。同一个文件在冻结源服务（`from_frozen_source`，钉的是 canonicalize
/// 过的路径）和普通 MDB 服务（项目清单里的原样路径）里会以两种写法出现，按字串比就「变了」——夹具 8023
/// 2026-10-24 `db-20261024-200916-000003`：前一窗 regen 的回执记 `\\?\D:\…\ams8000_0001`，刚体前移算的目标是
/// `D:\…\ams8000_0001`，「immutable target changed」把刚体路永远拒在外面（d-149 2026-09-21 同症，ADR-082 追记「原因待查」）。
/// 摘要不受影响：身份摘要里没有路径（`frozen_source::model_file_identity`，ADR-089 D2）。
pub(crate) fn plain_file_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        text.into_owned()
    }
}

pub(crate) fn same_file_path(a: &str, b: &str) -> bool {
    same_file_path_inner(a, b)
}

#[allow(dead_code)]
fn same_file_path_inner(a: &str, b: &str) -> bool {
    a == b || plain_file_path(Path::new(a)) == plain_file_path(Path::new(b))
}

/// 目录 / 字典项逐格相等，路径按 [`plain_file_path`] 比。
pub(crate) fn same_file_target(a: &ModelFileTarget, b: &ModelFileTarget) -> bool {
    a.dbnum == b.dbnum
        && a.db_type == b.db_type
        && a.session == b.session
        && a.digest == b.digest
        && same_file_path(&a.file, &b.file)
}

/// 两份不可变目标在设计窗之外差在哪几格，一格一句，给回退理由用。目录项按 dbnum 对齐，说清是会话前移了还是
/// 只有摘要变了——后者在真机上曾是文件身份按 mtime 记、E3D 每开一次库就漂一次（`catalogue_file_identity_digest`）。
/// 回执里只有「changed」一个词时，谁也看不出是目录真换版了还是判据在漂。
pub(crate) fn describe_target_difference(published: &ModelTarget, current: &ModelTarget) -> String {
    fn prefix(digest: &str) -> &str {
        &digest[..digest.len().min(8)]
    }
    let mut parts = Vec::new();
    if published.project != current.project {
        parts.push(format!(
            "project {} -> {}",
            published.project, current.project
        ));
    }
    if published.design.dbnum != current.design.dbnum
        || published.design.db_type != current.design.db_type
        || !same_file_path(&published.design.file, &current.design.file)
    {
        parts.push(format!(
            "design file {} {} {} -> {} {} {}",
            published.design.db_type,
            published.design.dbnum,
            published.design.file,
            current.design.db_type,
            current.design.dbnum,
            current.design.file
        ));
    }
    let catalogue_same = published.catalogue.len() == current.catalogue.len()
        && published
            .catalogue
            .iter()
            .zip(current.catalogue.iter())
            .all(|(old, new)| same_file_target(old, new));
    if !catalogue_same {
        let mut by_dbnum: BTreeMap<u32, (Option<&ModelFileTarget>, Option<&ModelFileTarget>)> =
            BTreeMap::new();
        for file in &published.catalogue {
            by_dbnum.entry(file.dbnum).or_default().0 = Some(file);
        }
        for file in &current.catalogue {
            by_dbnum.entry(file.dbnum).or_default().1 = Some(file);
        }
        for (dbnum, pair) in by_dbnum {
            match pair {
                (Some(old), Some(new)) if same_file_target(old, new) => {}
                (Some(old), Some(new)) => {
                    let mut line = format!(
                        "catalogue {} {dbnum}: session {} -> {}, digest {} -> {}",
                        new.db_type,
                        old.session,
                        new.session,
                        prefix(&old.digest),
                        prefix(&new.digest)
                    );
                    if !same_file_path(&old.file, &new.file) {
                        line.push_str(&format!(", file {} -> {}", old.file, new.file));
                    }
                    parts.push(line);
                }
                (Some(old), None) => {
                    parts.push(format!("catalogue {} {dbnum} dropped", old.db_type));
                }
                (None, Some(new)) => {
                    parts.push(format!("catalogue {} {dbnum} added", new.db_type));
                }
                (None, None) => {}
            }
        }
    }
    if published.template_attlib_digest != current.template_attlib_digest {
        parts.push(format!(
            "template attlib digest {} -> {}",
            prefix(&published.template_attlib_digest),
            prefix(&current.template_attlib_digest)
        ));
    }
    if published.generator_fingerprint != current.generator_fingerprint {
        parts.push("generator fingerprint".to_string());
    }
    if published.tessellation_profile != current.tessellation_profile {
        parts.push(format!(
            "tessellation {} -> {}",
            published.tessellation_profile, current.tessellation_profile
        ));
    }
    if parts.is_empty() {
        "no difference".to_string()
    } else {
        parts.join("; ")
    }
}

/// 刚体前移回执的落款（ADR-066 D4「与重生成同款」）。`current` 是按 pin@T 现算的目标；只有设计窗之外
/// 每一格（项目 / 设计文件身份 / 目录依赖含会话 / 模板 / 生成器指纹 / 细分档）都与旧回执相同、且设计会话
/// 确实落在 T 上，才许拿它当这根的新落款——目录变了核对拍里 `Δ` 前移的记录与 regen@T 就不是同一份几何，
/// core 对目录 / 几何集变化走的也是 `REPALL`。旧回执没带目标就证不了目录没动，一律回退整根重算。
pub(crate) fn rigid_motion_target_at(
    old_receipt: &RootReceipt,
    current: ModelTarget,
    target_sesno: u32,
) -> anyhow::Result<ModelTarget> {
    let Some(published) = old_receipt.model_target.as_ref() else {
        bail!("cached receipt carries no model target; cannot prove the catalogue did not move");
    };
    anyhow::ensure!(
        same_target_outside_the_design_window(published, &current),
        "immutable target changed outside the design window (catalogue / template / generator / \
         tessellation); rigid motion cannot cover it: {}",
        describe_target_difference(published, &current)
    );
    anyhow::ensure!(
        current.design.session == target_sesno,
        "model target pins design session {} but the window targets {target_sesno}",
        current.design.session
    );
    Ok(current)
}

/// 含旋转的刚体前移重算盒（ADR-066 D3）：`bake_element` 存的 `world_bounds` 是世界网格顶点的紧 AABB，
/// 本地盒过矩阵对含旋转的 `Δ` 一律偏松、过不了对拍门，所以读回这条记录自己的网格，顶点乘到新世界系
/// `world` 再取 AABB（[`bounds_of_points`]）。网格到世界的矩阵见 [`rigid_motion_mesh_to_world`]。
/// 读不到网格 / 网格没有顶点都是这根的回退理由（`republish_records` 整根 `Err`，不留半套）。
pub(crate) fn rigid_motion_mesh_bounds(
    mesh_dir: &Path,
    record: &ProjectedGeometry,
    world: DMat4,
) -> anyhow::Result<[[f32; 3]; 2]> {
    let path = mesh_dir.join(format!("{}.mesh", record.mesh_id));
    let mesh = read_mesh_file(&path)
        .with_context(|| format!("record {} rotated: bounds need its mesh", record.record_id))?;
    let mesh_to_world = rigid_motion_mesh_to_world(record, world);
    bounds_of_points(
        mesh.vertices
            .iter()
            .map(|vertex| mesh_to_world.transform_point3(vertex.as_dvec3())),
    )
    .with_context(|| {
        format!(
            "record {} rotated: mesh {} has no vertices",
            record.record_id,
            path.display()
        )
    })
}

/// 记录的网格顶点到世界系，与生成时 [`persisted_world_transform`] / `bake_element` 同口径：烘焙件
/// （`Baked`）的网格已按 `world⁻¹` 本地化，直接乘世界矩阵；标准图元（`Canonical`）先乘 `local_transform`；
/// 隐式管身的 `local_transform` 生成时已折进存下来的世界矩阵（`persisted_world_transform`），不再乘。
pub(crate) fn rigid_motion_mesh_to_world(record: &ProjectedGeometry, world: DMat4) -> DMat4 {
    match (&record.shape, record.tube.is_some()) {
        (
            ProjectedShape::Canonical {
                local_transform, ..
            },
            false,
        ) => world * *local_transform,
        _ => world,
    }
}

/// 单元级发布的**真生产方**（ADR-080 D1 / D5 / D6 / D8）：`plan_update(S→T)` 一窗算一次，逐根切出子计划 →
/// `execute_plan` → 烘焙 → `project_geometry_delta`，管段账与 removals 来源核过之后交给执行体
/// （[`E3dModelService::republish_roots_by_unit_delta`] 的 `produce`）。
///
/// 它替代不了整根重算的几种情形各自 `bail!`，让执行体回退（回退永远正确、只是不省）：
/// 1. 规划器退化成整库重建（`full_rebuild`，Q4）——空产出不是「没变」；
/// 2. 计划期有读挂（`unresolved` / `derived_stale_unreadable`）——分类不可信；
/// 3. 旧回执没带目标、或不可变目标在设计窗之外变了（目录 / 模板 / 生成器 / 细分档）——core 对这类是
///    `REPALL`，一窗 DESI 差分覆盖不到；
/// 4. `execute_plan` 报 `regen_failed` / `derived_failed`（D8）；
/// 5. 产出里有回溯不到子计划的 removal（D6 第一条）。
///
/// 管段账（`UnitDelta::tube_segments`）取自 `IncrementReport::tube_segments`——`execute_plan` 在
/// `route_tubes_of` 返回处逐容器另记的一笔，与 `upserts` 分开；执行体的管段完整性门拿它对真带上的段数。
pub(crate) struct UnitDeltaProducer<'a> {
    pub(crate) service: &'a E3dModelService,
    pub(crate) dbnum: u32,
    pub(crate) base_sesno: u32,
    pub(crate) target_sesno: u32,
    pub(crate) base: GenerationInput,
    pub(crate) target: GenerationInput,
    pub(crate) plan: Arc<WindowPlanSets>,
}

impl<'a> UnitDeltaProducer<'a> {
    /// 打开一窗：两端 `DbSet` / 索引（与整根重算共用 `generation_input` 缓存），`plan_update(S→T)` 算一次。
    /// 计划口径与选根那一步（`WindowRootSources::collect`）**同一份**：元数据门开着就走两票门的
    /// `plan_update_with`，关着就是裸 `plan_update`——两边口径不同，选出来要局部发布的根与切给它的子计划
    /// 就对不上。
    ///
    /// Issue #50：先查窗口计划缓存（`cached_window_plan_sets`），命中则直接拿 `Arc` 共享的
    /// `WindowPlanSets`，省掉重复 `collect_window` + `plan_update` 的 300.5s 开销；未命中才现算
    /// 并回填缓存（`cache_window_plan_sets`）。
    pub(crate) fn open(
        service: &'a E3dModelService,
        dbnum: u32,
        base_sesno: u32,
        target_sesno: u32,
    ) -> anyhow::Result<Self> {
        // Issue #50：先查窗口计划缓存。分域键含文件身份，命中即同一份文件的同一窗；载荷与键在
        // `window_plan_sets` 里同时写入，不会再出现「键是 B、输入是 A」。两端集合只在绑着打开它们的
        // 那张依赖会话表时复用（省掉 `generation_input` 的单库槽位乒乓逐出），否则只复用计划。
        let source_file = service.source_file(dbnum)?.to_path_buf();
        let mut cached = cached_window_plan_sets(dbnum, &source_file, base_sesno, target_sesno);
        if let Some(plan) = &cached
            && let Some((base, target)) = plan
                .inputs
                .as_ref()
                .and_then(CachedWindowInputs::generation_inputs)
        {
            if generation_input_still_current(service, &base)
                && generation_input_still_current(service, &target)
            {
                return Ok(Self {
                    service,
                    dbnum,
                    base_sesno,
                    target_sesno,
                    base,
                    target,
                    plan: plan.clone(),
                });
            }
            // 所绑目录库等依赖会话已在磁盘前移：丢弃陈旧窗口缓存，重新打开两端 DbSet 并重算计划。
            let stale_key = WindowPlanKey::new(dbnum, &source_file, base_sesno, target_sesno);
            let evicted = window_plan_cache()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove_key(&stale_key);
            drop(evicted);
            cached = None;
        }
        let base = generation_input(service, dbnum, base_sesno)?;
        let target = generation_input(service, dbnum, target_sesno)?;
        if let Some(plan) = cached {
            return Ok(Self {
                service,
                dbnum,
                base_sesno,
                target_sesno,
                base,
                target,
                plan,
            });
        }
        // 缓存未命中：现算并回填，直接拿返回的 Arc（省一次锁）
        let pin = service.pin(dbnum)?;
        let window = collect_window(&pin.file, base_sesno, target_sesno).with_context(|| {
            format!(
                "collect window {base_sesno}→{target_sesno} of {}",
                pin.file.display()
            )
        })?;
        let uda_catalog = target.set.uda_catalog().map(Arc::as_ref);
        let plan = if crate::options::model_skip_metadata_only_changes() {
            plan_update_with(
                &base.set,
                &target.set,
                &window,
                PlanLimits::default(),
                |diff| {
                    crate::data_interface::window_root_plan::change_metadata_tier_with_uda(
                        diff,
                        uda_catalog,
                    )
                },
            )
        } else {
            plan_update(&base.set, &target.set, &window)
        };
        let plan = window_plan_sets(
            dbnum,
            &source_file,
            base_sesno,
            target_sesno,
            &plan,
            Some(CachedWindowInputs::from_generation_inputs(&base, &target)),
        );
        insert_window_plan_sets(plan.clone());
        Ok(Self {
            service,
            dbnum,
            base_sesno,
            target_sesno,
            base,
            target,
            plan,
        })
    }

    /// 这一窗的计划规模（调试 / 探针用）：重建单元、删除单元、派生容器。
    pub(crate) fn planned(&self) -> (usize, usize, usize) {
        (
            self.plan.regenerate.len(),
            self.plan.remove.len(),
            self.plan.regenerate_derived.len(),
        )
    }

    /// 一根的局部产出。执行体已过完幂等闸（回执停在 S）才会叫到这里。
    ///
    /// `no_model_only` 是规划器随 unit 带来的提示（[`UnitPublishUnit::no_model_only`]，D10）：为真且这根的
    /// 子计划为空时，再经 [`root_touched_only_by_no_model_candidates`] 对账本复核一遍，成立就回一份**空**
    /// [`UnitDelta`]（只带本轮的 `model_target`）——执行体拿它发一份空的 `Partial`，存储在写锁里把回执推到 T、
    /// 章按原记录重算（逐字不变）。为假的空子计划照旧 `bail!` 回退。
    pub(crate) fn produce(
        &mut self,
        root: RefNo,
        old_receipt: &RootReceipt,
        no_model_only: bool,
    ) -> anyhow::Result<UnitDelta> {
        self.plan.admits_partial_publish()?;
        // Issue #50：按根大小设门——记录数 < 10 的根走单元级发布不划算（切子计划、
        // 校验、提交的固定开销摊不过来），直接回退整根重算。阈值拍脑袋定 10：
        // 小根局部重建本身就快，单元路省不下多少，反而多一道闸。
        // 但 D10 纯回执快道（no_model_only）不切子计划网格只推回执，必须豁免门禁。
        const MIN_RECORDS_FOR_UNIT_PUBLISH: usize = 10;
        if !no_model_only && old_receipt.geometry_count < MIN_RECORDS_FOR_UNIT_PUBLISH {
            bail!(
                "root {root} has {} geometry record(s) (< {MIN_RECORDS_FOR_UNIT_PUBLISH}); \
                 unit-level publish overhead exceeds its benefit, falling back to regen",
                old_receipt.geometry_count
            );
        }
        // 不可变目标先算、先核（便宜）：设计窗之外任何一格变了，都不是局部能覆盖的。
        self.service
            .hydrate_published_dependencies(old_receipt, &self.target.dependency_sessions)?;
        let model_target = self.service.model_target(
            self.dbnum,
            self.target_sesno,
            &self.target.dependency_sessions,
        )?;
        let published_target = if let Some(published) = old_receipt.model_target.clone() {
            published
        } else if old_receipt.published_via == crate::fast_model::durable_root_hydrate::HYDRATED_VIA
        {
            self.service.model_target(
                self.dbnum,
                old_receipt.source_sesno,
                &self.target.dependency_sessions,
            )?
        } else {
            bail!(
                "cached receipt of root {root} carries no model target; cannot prove a partial \
                 delta covers the whole root"
            );
        };
        anyhow::ensure!(
            same_target_outside_the_design_window(&published_target, &model_target),
            "immutable target of root {root} changed outside the design window (catalogue / \
             template / generator / tessellation); a partial DESI delta cannot cover it: {}",
            describe_target_difference(&published_target, &model_target)
        );

        let subplan = restrict_plan_to_root(
            &self.plan,
            root,
            self.base.index.owners.as_ref(),
            self.target.index.owners.as_ref(),
        )?;
        // 选根比 `plan_update` 看得更远（结构连接 / 电缆端点 / 设计引用级联、目录级联、带过来的
        // 未完成生成）：那些根这一窗没有一个自己的单元变了，几何却可能变了。子计划为空默认就不是
        // 「没变」，是局部清单覆盖不到的理由——空 delta 盖一个 T 章正是 Q4 那种静默缺件。
        // 子计划**不空**的级联目标根同样覆盖不到（级联要它重算的那一件不在子计划里），那一种这里看不出来，
        // 由规划器挡：它不给级联目标根带单元级提示（`WindowRootSources::unit_publish_cascade_targets`，
        // GitHub #144），所以走不到这里。
        //
        // 唯一的例外（D10）：规划器判这根**只被 `no_model` 候选碰到**（闭包直接命中、非级联、S 端安定、
        // 名下候选全是两票门放行的），且这里对账本复核也成立——那空子计划读作「DESI 侧没有一件几何要变」，
        // 回一份空 delta 只推回执。设计窗之外的目标（目录 / 模板 / 生成器）已在上面核过没变。
        if subplan.is_empty() {
            anyhow::ensure!(
                no_model_only,
                "window plan {}→{} names no unit under root {root}; the root was selected for a reason a \
                 partial DESI delta cannot see (cascade / recovery) and the planner did not mark it \
                 no_model_only; falling back to regen",
                self.base_sesno,
                self.target_sesno
            );
            root_touched_only_by_no_model_candidates(
                &self.plan.dispositions,
                root,
                self.base.index.owners.as_ref(),
                self.target.index.owners.as_ref(),
            )
            .with_context(|| {
                format!(
                    "window plan {}→{} names no unit under root {root} and the no_model_only hint \
                     does not hold against the ledger; falling back to regen",
                    self.base_sesno, self.target_sesno
                )
            })?;
            return Ok(UnitDelta {
                model_target: Some(model_target),
                ..UnitDelta::default()
            });
        }
        let (plan, sets) = subplan.into_update_plan(self.base_sesno, self.target_sesno);
        let outcome = execute_plan(&self.target.set, plan);
        let failed = outcome.report.regen_failed.len() + outcome.report.derived_failed.len();
        anyhow::ensure!(
            failed == 0,
            "execute_plan under root {root}: {failed} unit(s) / container(s) failed ({} regen, {} derived)",
            outcome.report.regen_failed.len(),
            outcome.report.derived_failed.len()
        );
        // 生成途中懒开的目录库这时才进依赖会话表：按生成后的表重算落款再核一次。设计改动在本窗
        // 引进的新目录依赖（换了 SPREF 一类）到这里才看得见，局部清单记不下它，回退整根重算。
        let model_target = self.service.model_target(
            self.dbnum,
            self.target_sesno,
            &self.target.dependency_sessions,
        )?;
        anyhow::ensure!(
            same_target_outside_the_design_window(&published_target, &model_target),
            "immutable target of root {root} changed outside the design window during generation \
             (a catalogue dependency first read in this window); a partial DESI delta cannot record it: {}",
            describe_target_difference(&published_target, &model_target)
        );
        removals_trace_back_to_the_plan(&sets, &outcome.removals)?;
        let mut tube_segments = outcome
            .report
            .tube_segments
            .iter()
            .map(|(container, count)| {
                let container = parse_refno(container)?;
                Ok(((container.word0, container.word1), *count))
            })
            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
        // 迁出这根的路由容器：它的新管身归 T 端的新根去建，这根只整段清掉旧的——账上记 0 段，
        // 管段门按「容器退休的合法整段清空」放行。
        for container in &sets.retired_containers {
            tube_segments.entry(*container).or_insert(0);
        }
        // 单元级局部发布（ADR-078）不带房间边：只算了变了的元素，整根的边由 flush 现算（B/Q5 兜底）。
        let baked_lines = bake_lines(
            &outcome.upserts,
            &outcome.mark_upserts,
            self.service.mesh_dir.as_path(),
        )?;
        let line_upserts = project_baked_lines(
            root,
            self.dbnum,
            self.target_sesno,
            baked_lines,
            &self.target.index.owners,
        )?;
        let mut line_removals: Vec<String> = outcome
            .mark_removals
            .iter()
            .map(|r| format!("mark_{}_{}", r.word0, r.word1))
            .collect();
        let baked = bake_elements(outcome.upserts, self.service.mesh_dir.as_path(), None)?;
        let (commit, _) = project_geometry_delta(
            self.dbnum,
            self.target_sesno,
            baked,
            outcome.removals,
            None,
            &self.target.index.owners,
        )?;
        for removed_id in &commit.removals {
            line_removals.push(format!("cl_{removed_id}"));
        }
        Ok(UnitDelta {
            tube_branch_resets: commit.tube_branch_resets,
            removals: commit.removals,
            upserts: commit.upserts,
            line_removals,
            line_upserts,
            model_target: Some(model_target),
            tube_segments,
        })
    }
}

/// 一根从一窗计划里切出来的子计划（[`restrict_plan_to_root`] 的产物）。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RootSubplan {
    /// T 端在这根之下、要重建的单元。
    pub(crate) regenerate: BTreeSet<(u32, u32)>,
    /// 这根的投影里要显式删掉的单元：窗里删掉的（只在 S 端有），**加上迁出这根的**（T 端还在、却已不在
    /// 这根之下）。
    pub(crate) remove: BTreeSet<(u32, u32)>,
    /// T 端在这根之下、要整链重算的路由容器；T 端已删、S 端在这根之下的也在这里（`execute_plan` 记 0 段、
    /// 旧键由差集清）。
    pub(crate) regenerate_derived: BTreeSet<(u32, u32)>,
    /// 上面两组容器在 S 端的旧管段键：`execute_plan` 没被本轮建成的都发 Remove。
    pub(crate) derived_stale: BTreeSet<GeometryId>,
    /// **迁出**这根的路由容器：T 端还在、却已不在这根之下。它留在这根名下的旧管身要整段清掉
    /// （旧键进 `derived_stale` → Remove → 存储对该分支 reset），新管身归它在 T 端的新根去建；
    /// 生产方替它记 0 段的账，管段门按「容器退休的合法整段清空」放行。
    pub(crate) retired_containers: BTreeSet<(u32, u32)>,
    /// 本根名下需要重算的 3D 线框元素键。
    pub(crate) regenerate_marks: BTreeSet<(u32, u32)>,
    /// 本根名下需要删除（或迁出）的 3D 线框元素键。
    pub(crate) remove_marks: BTreeSet<(u32, u32)>,
}

impl RootSubplan {
    /// 这一窗的计划里没有一件落在这根名下。
    pub(crate) fn is_empty(&self) -> bool {
        self.regenerate.is_empty()
            && self.remove.is_empty()
            && self.regenerate_derived.is_empty()
            && self.derived_stale.is_empty()
            && self.retired_containers.is_empty()
            && self.regenerate_marks.is_empty()
            && self.remove_marks.is_empty()
    }

    /// 折成 `execute_plan` 吃的 [`UpdatePlan`]，连同 D6 守卫要对的三处来源（[`RootPlanSets`]）。
    pub(crate) fn into_update_plan(self, base_sesno: u32, target_sesno: u32) -> (UpdatePlan, RootPlanSets) {
        let plan = UpdatePlan {
            regenerate: self.regenerate.clone(),
            remove: self.remove.clone(),
            regenerate_derived: self.regenerate_derived.clone(),
            derived_stale: self.derived_stale.clone(),
            regenerate_marks: self.regenerate_marks.clone(),
            remove_marks: self.remove_marks.clone(),
            ledger: ChangeLedger::new(),
            full_rebuild: None,
            foreign_targets: Vec::new(),
            touched_cable_anchors: Vec::new(),
            report: IncrementReport {
                base_sesno,
                target_sesno,
                units_to_regenerate: self.regenerate.len(),
                units_to_remove: self.remove.len(),
                derived_to_regenerate: self.regenerate_derived.len(),
                ..IncrementReport::default()
            },
            ..UpdatePlan::default()
        };
        (
            plan,
            RootPlanSets {
                regenerate: self.regenerate,
                remove: self.remove,
                derived_stale: self.derived_stale,
                retired_containers: self.retired_containers,
            },
        )
    }
}

/// 从一窗的计划里切出 `root` 名下的子计划。归属按祖先链判：活在 T 端的（`regenerate`、还在的派生容器）
/// 走 T 端属主表，T 端已没有的（`remove`、退休的派生容器）走 S 端属主表；`derived_stale` 跟着它的容器。
///
/// **迁出这根的**（S 端在这根之下、T 端不在了——改挂到别的根，或挂到了没有生成根的地方）局部清单必须
/// 显式点名（D2）：单元进这根的 `remove`，路由容器进 `retired_containers`（旧管段键进 `derived_stale`）。
/// 不点名的话它的记录留在这根名下成鬼影；整根重算时 `whole_root_removals` 拿缺席推出的正是这一条删除，
/// 局部清单没有缺席这回事，只能自己写出来。它在 T 端的新根（若有）以同一个 `record_id` 重新 upsert，
/// 整窗同一批发布里删除先于插入，两边不打架。
///
/// 祖先链读挂（回环）按错误上抛——静默把它从子计划里漏掉就是陈旧几何。
pub(crate) fn restrict_plan_to_root(
    plan: &WindowPlanSets,
    root: RefNo,
    owners_s: &BTreeMap<(u32, u32), RefNo>,
    owners_t: &BTreeMap<(u32, u32), RefNo>,
) -> anyhow::Result<RootSubplan> {
    let packed_root = packed_refno(root);
    let under = |unit: (u32, u32), owners: &BTreeMap<(u32, u32), RefNo>| {
        ancestor_chain(RefNo::new(unit.0, unit.1), owners).map(|chain| chain.contains(&packed_root))
    };
    let mut subplan = RootSubplan::default();
    for unit in &plan.regenerate {
        if under(*unit, owners_t)? {
            subplan.regenerate.insert(*unit);
        } else if under(*unit, owners_s)? {
            subplan.remove.insert(*unit);
        }
    }
    for unit in &plan.remove {
        if under(*unit, owners_s)? {
            subplan.remove.insert(*unit);
        }
    }
    for container in &plan.regenerate_derived {
        if owners_t.contains_key(container) {
            if under(*container, owners_t)? {
                subplan.regenerate_derived.insert(*container);
            } else if under(*container, owners_s)? {
                subplan.retired_containers.insert(*container);
            }
        } else if under(*container, owners_s)? {
            subplan.regenerate_derived.insert(*container);
        }
    }
    for stale in &plan.derived_stale {
        if let GeometryId::ImpliedTube {
            container_refno, ..
        } = stale
        {
            let container = parse_refno(container_refno)?;
            let container = (container.word0, container.word1);
            if subplan.regenerate_derived.contains(&container)
                || subplan.retired_containers.contains(&container)
            {
                subplan.derived_stale.insert(stale.clone());
            }
        }
    }
    for mark in &plan.regenerate_marks {
        if under(*mark, owners_t)? {
            subplan.regenerate_marks.insert(*mark);
        } else if under(*mark, owners_s)? {
            subplan.remove_marks.insert(*mark);
        }
    }
    for mark in &plan.remove_marks {
        if under(*mark, owners_s)? {
            subplan.remove_marks.insert(*mark);
        }
    }
    Ok(subplan)
}

/// 一个生成根这一轮的投影决策：现在要投的目标是什么，上一轮投成了什么。
///
/// 它取代了旧的根凭证库行。跟过来的是「目标没变就不必重算」那条判据；没跟过来的是
/// revision CAS——那把锁护的是多个进程抢同一个库行，进程内投影没有那个竞争。
#[derive(Debug, Clone)]
pub(crate) struct RootPublication {
    pub(crate) root: RefNo,
    pub(crate) model_target: Option<ModelTarget>,
    pub(crate) published: Option<RootReceipt>,
    pub(crate) projection_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFileTarget {
    pub dbnum: u32,
    pub db_type: String,
    pub file: String,
    pub session: u32,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTarget {
    pub project: String,
    pub design: ModelFileTarget,
    pub catalogue: Vec<ModelFileTarget>,
    pub template_attlib_digest: String,
    pub generator_fingerprint: String,
    pub tessellation_profile: String,
}

impl ModelFileTarget {
    /// 这一项记了会话没有。`session == 0` 是「没记」：字典库（DICT）按约定会话位固定 0、身份只按
    /// 文件记（[`E3dModelService::model_target`]）；目录库没被这根打开过、又没钉住时也落 0。没记的
    /// 会话不能拿去对文件最新会话——永远不等：`/model/ensure` 会把每一根都判成过期、生成完再判一次
    /// 照样过期、抛 409。判新旧只比摘要；库级目录落款（ADR-079）也收不了它。
    pub fn session_tracked(&self) -> bool {
        self.session != 0
    }
}

impl ModelTarget {
    /// 库级目录落款要收的项（ADR-079，`目录 dbnum → 会话`）：只有记了会话的目录项。会话位 0 的项
    /// （字典库）收进去就是 `0 → 文件最新` 这一窗，永远收不了，目录核对每次冷启动都把整库判成前移。
    pub fn catalogue_sessions(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.catalogue
            .iter()
            .filter(|file| file.session_tracked())
            .map(|file| (file.dbnum, file.session))
    }
}
