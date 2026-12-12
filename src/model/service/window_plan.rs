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

use crate::model_domain::cata_closure::{CataDbLocator, InMemoryCataLocator};
use crate::e3d_direct::direct_store::{DbPin, DirectSchema};
use crate::store_ops::geom_error::GeometryFailurePolicy;
use crate::e3d_direct::mdb_membership;
use crate::model::source;
use crate::model_domain::rigid_motion::{
    RepublishGate, TransformAnchor, bounds_of_points, republish_gate,
};
use crate::model::rigid_republish::republish_records;
use crate::model::mesh_store::{LineKind, baked_lines_id, ensure_lines_file, read_mesh_file};
use crate::model::historical_input::HistoricalInputLru;
use crate::model::memory_store::{
    CommitScope, ModelMemoryStore, ProjectedGeometry, ProjectedLine, ProjectedShape, ProjectedTube,
    ProjectionCommit, ProjectionScope, RootReceipt, packed_refno,
};

use crate::model::types::parse_refno;
use crate::model::source_inputs::{
    DependencySessions, GenerationInput, PeerSessions, SourceIndex, WindowPlanInvalidation,
    dependency_sessions_reference_any, empty_peer_sessions, register_window_plan_invalidator,
    scan_index,
};

use super::E3dModelService;
use super::delta_publish::{
    ancestor_chain, bake_element, bake_elements, bake_lines, persisted_world_transform,
    project_baked_lines, project_geometry_delta, whole_root_removals,
};
use super::input_cache::{generation_input, generation_input_still_current};

/// 刚体前移执行体（ADR-066 B6）一轮的结果：哪些根走成便宜路（`completed`），哪些是「回执已在 T」
#[derive(Debug, Default)]
pub struct RigidMotionReport {
    pub completed: Vec<String>,
    pub replayed: Vec<String>,
    pub fallbacks: Vec<(String, String)>,
}

/// 刚体前移执行体一次吃的一根。`source_start_sesno` 是规划器算 `Δ` 的窗口基线 S（随
#[derive(Debug, Clone)]
pub struct RigidMotionUnit {
    pub root_refno: String,
    pub source_start_sesno: u32,
    pub anchors: Vec<TransformAnchor>,
}

/// 单元级发布执行体（ADR-080 D4）一轮的结果，与 [`RigidMotionReport`] 同形：`completed` 走成了局部提交，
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
) -> Vec<crate::model::durable_root_hydrate::RepublishRoot> {
    units
        .filter_map(|(root_refno, baseline_sesno)| {
            Some(crate::model::durable_root_hydrate::RepublishRoot {
                root: parse_refno(root_refno).ok()?,
                baseline_sesno,
                target_sesno,
            })
        })
        .collect()
}

/// 单元级发布执行体一次吃的一根。`source_start_sesno` 是 `plan_update(S→T)` 的窗口基线 S：局部清单只对
#[derive(Debug, Clone)]
pub struct UnitPublishUnit {
    pub root_refno: String,
    pub source_start_sesno: u32,
    pub no_model_only: bool,
}

/// 单元级发布一根的**局部**产出（ADR-080 D2 的 `Partial`）：只点名这几件，缺席什么也不证明，要删的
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
    pub tube_segments: BTreeMap<(u32, u32), usize>,
}

impl UnitDelta {
    /// 一件几何都不动：不插、不删、不整段重写。这样的产出只有一个合法来源——生产方对一根**只被
    pub fn is_empty(&self) -> bool {
        self.upserts.is_empty()
            && self.removals.is_empty()
            && self.tube_branch_resets.is_empty()
            && self.line_upserts.is_empty()
            && self.line_removals.is_empty()
    }
}

/// 管段完整性门（ADR-080 D6 / 实施约束 4）：一次 `Partial` 若触到某条 BRAN 的管身，它的管身按**整段**处理——
/// 2. 触到的每条 C（重置的 ∪ 带了段的）都要在 `tube_segments` 里有账——没账就没法核；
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
#[derive(Clone)]
pub(crate) struct CachedWindowInputs {
    pub(crate) base_set: Arc<DbSet>,
    pub(crate) base_index: Arc<SourceIndex>,
    pub(crate) target_set: Arc<DbSet>,
    pub(crate) target_index: Arc<SourceIndex>,
    /// 打开这两端集合的 service 的依赖会话表（S 端、T 端）。集合懒开目录库时按这张表钉会话、往这张表里记，
    /// `None` 入缓存，由 [`E3dModelService::bind_window_input_dependencies`] 补上；没补上的，执行体只复用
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
/// `Clone` 是为 Issue #50 的窗口计划缓存：规划器（`WindowRootSources::collect`）与单元级发布执行体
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
    pub(crate) full_rebuild: Option<String>,
    /// 计划期就读挂的候选 / 容器数（`unresolved` + `derived_stale_unreadable`）：非零时这一窗的
    /// 分类不可信，一根都不许走局部（D8）。
    pub(crate) unreadable: usize,
    /// 账本上每个候选的去向（`ChangeLedger::dispositions`，`(word0, word1)` 键）。D10 的生产方守卫拿它
    pub(crate) dispositions: Vec<((u32, u32), Disposition)>,
    /// 规划期已打开的两端 `DbSet` 与 `SourceIndex`（Issue #50 / ADR-080 A7）：`UnitDeltaProducer::open`
    pub(crate) inputs: Option<CachedWindowInputs>,
}

/// 窗口计划在缓存里的分域键：**dbnum 不够**。同号跨项目副本（MDB 路由目录允许）可以有各自的
/// 文件、甚至相同的会话号；只按 `(dbnum, S, T)` 会串项目，只靠复核载荷里的文件又会让两个项目
/// 互相把对方的计划顶掉（谁最后规划谁留下）。文件身份是键的一部分，两个项目各留一份。
/// 字段私有、只能经 `WindowPlanKey::new` 构造：四个分量就是分域规则本身，不接受调用方自己拼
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
///    **别的项目 / 别的文件不替它背锅**（键里有文件身份）；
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
pub(crate) static WINDOW_PLAN_CACHE: OnceLock<std::sync::Mutex<WindowPlanCache>> = OnceLock::new();

fn invalidate_window_plan_cache(kind: WindowPlanInvalidation<'_>) -> usize {
    let Some(cache) = WINDOW_PLAN_CACHE.get() else {
        return 0;
    };
    let removed: Vec<Arc<WindowPlanSets>> = match kind {
        WindowPlanInvalidation::Catalogues(stale_catalogues) => {
            let stale: BTreeSet<u32> = stale_catalogues.iter().copied().collect();
            cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .forget_where(|sets| {
                    sets.inputs
                        .as_ref()
                        .and_then(|inputs| inputs.dependency_sessions.as_ref())
                        .is_some_and(|(base, target)| {
                            dependency_sessions_reference_any(base, &stale)
                                || dependency_sessions_reference_any(target, &stale)
                        })
                })
        }
        WindowPlanInvalidation::PeerDb(peer_dbnum) => cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forget_where(|sets| {
                sets.inputs
                    .as_ref()
                    .and_then(|inputs| inputs.peer_sessions.as_ref())
                    .is_some_and(|(base, target)| {
                        base.contains_key(&peer_dbnum) || target.contains_key(&peer_dbnum)
                    })
            }),
        WindowPlanInvalidation::All => {
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.entries.drain().map(|(_, cached)| cached.sets).collect()
        }
    };
    let count = removed.len();
    drop(removed);
    count
}

pub(crate) fn window_plan_cache() -> &'static std::sync::Mutex<WindowPlanCache> {
    WINDOW_PLAN_CACHE.get_or_init(|| {
        register_window_plan_invalidator(invalidate_window_plan_cache);
        std::sync::Mutex::new(WindowPlanCache::new())
    })
}

/// `/health.model_cache.window_plan_cache` 的非阻塞快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct WindowPlanCacheStats {
    pub entries: usize,
    pub capacity: usize,
}

/// 非阻塞读取窗口计划缓存条数；未初始化返回 0 条，持锁争用时返回 `None`。
pub fn window_plan_cache_stats() -> Option<WindowPlanCacheStats> {
    let Some(lock) = WINDOW_PLAN_CACHE.get() else {
        return Some(WindowPlanCacheStats {
            entries: 0,
            capacity: WindowPlanCache::CAPACITY,
        });
    };
    let guard = lock.try_lock().ok()?;
    Some(WindowPlanCacheStats {
        entries: guard.len(),
        capacity: WindowPlanCache::CAPACITY,
    })
}

/// 一窗计划折成缓存的载荷：分域键在这里与 `plan_update` 的产出绑定，规划器与执行体兜底路径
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
/// 收进来；根之上的改动若真波及根下几何（挪 ZONE / 换类型 / 删除），e3d-model 的级联会把根下的单元放进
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
pub(crate) struct RootPlanSets {
    pub(crate) regenerate: BTreeSet<(u32, u32)>,
    pub(crate) remove: BTreeSet<(u32, u32)>,
    pub(crate) derived_stale: BTreeSet<GeometryId>,
    /// 迁出这根的路由容器：生产方替它在管段账上记 0，管段门按整段清空放行。
    pub(crate) retired_containers: BTreeSet<(u32, u32)>,
}

/// D6 第一条的守卫：产出里每一条 removal 都要能回溯到子计划。回溯不到就是 `execute_plan` 在别处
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
/// 2026-10-24 `db-20261024-200916-000003`：前一窗 regen 的回执记 `\\?\D:\…\ams8000_0001`，刚体前移算的目标是
/// `D:\…\ams8000_0001`，「immutable target changed」把刚体路永远拒在外面（d-149 2026-09-21 同症，ADR-082 追记「原因待查」）。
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
/// 它替代不了整根重算的几种情形各自 `bail!`，让执行体回退（回退永远正确、只是不省）：
/// 2. 计划期有读挂（`unresolved` / `derived_stale_unreadable`）——分类不可信；
///    `REPALL`，一窗 DESI 差分覆盖不到；
/// 4. `execute_plan` 报 `regen_failed` / `derived_failed`（D8）；
/// 管段账（`UnitDelta::tube_segments`）取自 `IncrementReport::tube_segments`——`execute_plan` 在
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
    pub(crate) fn open(
        service: &'a E3dModelService,
        dbnum: u32,
        base_sesno: u32,
        target_sesno: u32,
    ) -> anyhow::Result<Self> {
        // Issue #50：先查窗口计划缓存。分域键含文件身份，命中即同一份文件的同一窗；载荷与键在
        // `window_plan_sets` 里同时写入，不会再出现「键是 B、输入是 A」。两端集合只在绑着打开它们的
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
                    crate::model_domain::model_impact::element_diff_metadata_tier_with_uda(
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
    /// 章按原记录重算（逐字不变）。为假的空子计划照旧 `bail!` 回退。
    pub(crate) fn produce(
        &mut self,
        root: RefNo,
        old_receipt: &RootReceipt,
        no_model_only: bool,
    ) -> anyhow::Result<UnitDelta> {
        self.plan.admits_partial_publish()?;
        // Issue #50：按根大小设门——记录数 < 10 的根走单元级发布不划算（切子计划、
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
        } else if old_receipt.published_via == crate::model::durable_root_hydrate::HYDRATED_VIA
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
        // 名下候选全是两票门放行的），且这里对账本复核也成立——那空子计划读作「DESI 侧没有一件几何要变」，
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
        if let Some((ptset_refno, ptset_noun)) =
            subplan_touches_point_sets(&subplan, &self.base.set, &self.target.set)?
        {
            bail!(
                "partial unit delta under root {root} touches ptset-bearing element {ptset_refno} ({ptset_noun}); \
                 CommitScope::Partial does not update pe_ptset, falling back to regen"
            );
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
            None,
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

pub(crate) fn noun_affects_point_sets(noun: &str) -> bool {
    matches!(
        e3d_model::category::classify(noun),
        e3d_model::category::Category::RouteMember
            | e3d_model::category::Category::RouteContainer
            | e3d_model::category::Category::Composite(
                e3d_model::category::CompositeFamily::CoreClass28
            )
    )
}

pub(crate) fn subplan_touches_point_sets(
    subplan: &RootSubplan,
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
) -> anyhow::Result<Option<(RefNo, String)>> {
    if let Some(&(w0, w1)) = subplan
        .regenerate_derived
        .iter()
        .chain(subplan.retired_containers.iter())
        .next()
    {
        return Ok(Some((RefNo::new(w0, w1), "ROUTE_CONTAINER".into())));
    }
    for &(w0, w1) in &subplan.regenerate {
        let refno = RefNo::new(w0, w1);
        let t_noun = target.element(refno).element_type()?;
        if noun_affects_point_sets(&t_noun) {
            return Ok(Some((refno, t_noun)));
        }
        let b_el = base.element(refno);
        if b_el.exists()? {
            let b_noun = b_el.element_type()?;
            if noun_affects_point_sets(&b_noun) {
                return Ok(Some((refno, b_noun)));
            }
        }
    }
    for &(w0, w1) in &subplan.remove {
        let refno = RefNo::new(w0, w1);
        let b_noun = base.element(refno).element_type()?;
        if noun_affects_point_sets(&b_noun) {
            return Ok(Some((refno, b_noun)));
        }
    }
    Ok(None)
}

/// 一根从一窗计划里切出来的子计划（[`restrict_plan_to_root`] 的产物）。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RootSubplan {
    /// T 端在这根之下、要重建的单元。
    pub(crate) regenerate: BTreeSet<(u32, u32)>,
    /// 这根的投影里要显式删掉的单元：窗里删掉的（只在 S 端有），**加上迁出这根的**（T 端还在、却已不在
    pub(crate) remove: BTreeSet<(u32, u32)>,
    /// T 端在这根之下、要整链重算的路由容器；T 端已删、S 端在这根之下的也在这里（`execute_plan` 记 0 段、
    pub(crate) regenerate_derived: BTreeSet<(u32, u32)>,
    /// 上面两组容器在 S 端的旧管段键：`execute_plan` 没被本轮建成的都发 Remove。
    pub(crate) derived_stale: BTreeSet<GeometryId>,
    /// **迁出**这根的路由容器：T 端还在、却已不在这根之下。它留在这根名下的旧管身要整段清掉
    /// （旧键进 `derived_stale` → Remove → 存储对该分支 reset），新管身归它在 T 端的新根去建；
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
/// 显式点名（D2）：单元进这根的 `remove`，路由容器进 `retired_containers`（旧管段键进 `derived_stale`）。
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
#[derive(Debug, Clone)]
pub(crate) struct RootPublication {
    pub(crate) root: RefNo,
    pub(crate) model_target: Option<ModelTarget>,
    pub(crate) published: Option<RootReceipt>,
    pub(crate) projection_complete: bool,
}

pub use crate::model::types::{ModelFileTarget, ModelTarget};
