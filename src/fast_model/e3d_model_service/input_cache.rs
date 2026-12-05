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
use crate::fast_model::e3d_mesh_store::{
    E3dPersistReport, LineKind, MeshWrite, baked_lines_id, baked_mesh_id, canonical_mesh_id,
    ensure_lines_file, ensure_mesh_file, geometry_record_id, read_mesh_file,
};
use crate::fast_model::historical_input::HistoricalInputLru;
use crate::fast_model::model_memory_store::{
    CommitScope, ModelMemoryStore, ProjectedGeometry, ProjectedLine, ProjectedShape, ProjectedTube,
    ProjectionCommit, ProjectionScope, RootReceipt, packed_refno,
};


use super::{DependencySessions, E3dDbResolver, E3dModelService, PeerSessions, SourceIndex, WINDOW_PLAN_CACHE, WindowPlanSets, scan_index};

pub(crate) static DB_GENERATION_LOCKS: OnceLock<dashmap::DashMap<u32, Arc<Mutex<()>>>> = OnceLock::new();

#[derive(Clone)]
pub(crate) struct GenerationInput {
    pub(crate) set: Arc<DbSet>,
    pub(crate) index: Arc<SourceIndex>,
    pub(crate) dependency_sessions: DependencySessions,
    /// `build_set` 预开的对等 live 库（非 `CATA`、非本库、`pin.sesno = None`，例如跨库 `COMPRE` 指向的对等 `DESI`）
    /// 在打开那一刻的会话号快照；与 `dependency_sessions`（懒开 `CATA`、进回执目录水位）分开，避免污染回执语义。
    pub(crate) peer_sessions: PeerSessions,
}

pub(crate) type GenerationInputKey = (u32, u32, String);

/// 生成输入缓存的表（ADR-084）：键 `(dbnum, source_sesno, identity)`，**每库最多一条**（同库换 sesno / 换 identity
/// 就替换——换库 = 换时点，旧条不能再喂），再按**库数**设上限：每条记「最近一次被生成用到」的单调序号，
/// 命中也刷新（保护的正是「最近在生成的库」这份热度；一窗内同库只刷一次，成本可忽略），库数超过上限时
/// 最久没用的库整份出。值是 `Arc` 的句柄：被逐出的那份由还握着它的切片继续用完，这里只是不再喂新调用方。
/// `max_dbnums == 0` = 不限（与 2026-09-22 之前逐位相同）。泛型只为了单测不用开真文件。
pub(crate) struct DbnumLru<V> {
    pub(crate) entries: HashMap<GenerationInputKey, (V, u64)>,
    pub(crate) next_tick: u64,
    pub(crate) evicted_dbnums: u64,
}

impl<V: Clone> DbnumLru<V> {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_tick: 0,
            evicted_dbnums: 0,
        }
    }

    pub(crate) fn tick(&mut self) -> u64 {
        self.next_tick += 1;
        self.next_tick
    }

    /// 命中即刷新：这一库刚被生成用到。
    pub(crate) fn get_touch(&mut self, key: &GenerationInputKey) -> Option<V> {
        let tick = self.tick();
        let (value, last_used) = self.entries.get_mut(key)?;
        *last_used = tick;
        Some(value.clone())
    }

    /// 装入：先把同库的旧条替掉（换 sesno / identity），再按库数上限把最久没用的**别的**库整份出。
    /// 返回被替 / 被逐的值，调用方在锁外 drop（`DbSet` 的析构要关文件、放元素缓存，不该在缓存锁里做）。
    pub(crate) fn insert(&mut self, key: GenerationInputKey, value: V, max_dbnums: usize) -> Vec<V> {
        let dbnum = key.0;
        let mut displaced: Vec<V> = Vec::new();
        let same_dbnum: Vec<GenerationInputKey> = self
            .entries
            .keys()
            .filter(|(cached, _, _)| *cached == dbnum)
            .cloned()
            .collect();
        for stale in same_dbnum {
            if let Some((old, _)) = self.entries.remove(&stale) {
                displaced.push(old);
            }
        }
        let tick = self.tick();
        self.entries.insert(key, (value, tick));
        if max_dbnums > 0 {
            while self.dbnum_count() > max_dbnums {
                let Some(oldest) = self
                    .entries
                    .iter()
                    .filter(|((cached, _, _), _)| *cached != dbnum)
                    .min_by_key(|(_, (_, last_used))| *last_used)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                if let Some((old, _)) = self.entries.remove(&oldest) {
                    displaced.push(old);
                }
                self.evicted_dbnums += 1;
            }
        }
        displaced
    }

    /// 整库忘掉（初始化收尾、常驻房间换代），不计入按上限的逐出数。
    pub(crate) fn forget_dbnum(&mut self, dbnum: u32) -> Vec<V> {
        let keys: Vec<GenerationInputKey> = self
            .entries
            .keys()
            .filter(|(cached, _, _)| *cached == dbnum)
            .cloned()
            .collect();
        keys.iter()
            .filter_map(|key| self.entries.remove(key).map(|(value, _)| value))
            .collect()
    }

    /// 全部忘掉（闲下来之后的释放），不计入按上限的逐出数。
    pub(crate) fn forget_all(&mut self) -> Vec<V> {
        self.entries.drain().map(|(_, (value, _))| value).collect()
    }

    /// 摘掉单条过期缓存（例如它打开的目录依赖库已前移），不计入按上限的逐出数。
    pub(crate) fn remove_key(&mut self, key: &GenerationInputKey) -> Option<V> {
        self.entries.remove(key).map(|(value, _)| value)
    }

    /// 按值条件摘掉所有过期条目（例如目录库前移后逐出所有打开过该目录库的 `GenerationInput`）。
    pub(crate) fn forget_where(&mut self, mut predicate: impl FnMut(&V) -> bool) -> Vec<V> {
        let keys: Vec<GenerationInputKey> = self
            .entries
            .iter()
            .filter_map(|(key, (value, _))| predicate(value).then(|| key.clone()))
            .collect();
        keys.into_iter()
            .filter_map(|key| self.entries.remove(&key).map(|(value, _)| value))
            .collect()
    }

    pub(crate) fn dbnum_count(&self) -> usize {
        self.entries
            .keys()
            .map(|(dbnum, _, _)| *dbnum)
            .collect::<BTreeSet<_>>()
            .len()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&GenerationInputKey, &V, u64)> {
        self.entries
            .iter()
            .map(|(key, (value, last_used))| (key, value, *last_used))
    }
}

pub(crate) static GENERATION_INPUT_CACHE: OnceLock<std::sync::Mutex<DbnumLru<GenerationInput>>> =
    OnceLock::new();

pub(crate) fn generation_input_cache() -> &'static std::sync::Mutex<DbnumLru<GenerationInput>> {
    GENERATION_INPUT_CACHE.get_or_init(|| std::sync::Mutex::new(DbnumLru::new()))
}

/// 输入缓存键里的 identity：冻结源摘要，没有时取库文件规范路径。调用方已确认 `dbnum` 有 pin。
pub(crate) fn generation_input_identity(service: &E3dModelService, dbnum: u32) -> String {
    service.generation_identity.clone().unwrap_or_else(|| {
        let pin = service
            .pin(dbnum)
            .expect("generation db pin checked by caller");
        std::fs::canonicalize(&pin.file)
            .unwrap_or_else(|_| pin.file.clone())
            .to_string_lossy()
            .into_owned()
    })
}

/// 现建一份生成输入（扫索引 + 建 `DbSet`）：当前模型缓存与历史缓存共用这一段，两路输入一致。
pub(crate) fn build_generation_input(
    service: &E3dModelService,
    dbnum: u32,
    source_sesno: u32,
) -> anyhow::Result<GenerationInput> {
    let pin = service.pin(dbnum)?;
    let index = Arc::new(scan_index(&pin.file, Some(source_sesno))?);
    let (set, peer_sessions) = service.build_set_with_peers(dbnum, Some(source_sesno))?;
    Ok(GenerationInput {
        set,
        index,
        dependency_sessions: service.dependency_sessions.clone(),
        peer_sessions,
    })
}

/// 只给历史用的输入缓存（设计 §1.3，[`HistoricalInputLru`]）：与 `GENERATION_INPUT_CACHE` 分开，
/// 来回拖动历史会话不会把当前模型那份输入挤掉。
pub(crate) static HISTORICAL_INPUT_CACHE: OnceLock<HistoricalInputLru<GenerationInput>> = OnceLock::new();

pub(crate) fn historical_input_cache() -> &'static HistoricalInputLru<GenerationInput> {
    HISTORICAL_INPUT_CACHE.get_or_init(HistoricalInputLru::with_configured_capacity)
}

/// 核对一份缓存 `GenerationInput` 通过 `E3dDbResolver` 懒开过的依赖库（CATA 等）
/// 是否都还停在打开那刻的会话号上。先拷贝小表再放锁，绝不持锁做文件 I/O。
pub(crate) fn dependency_sessions_match_current<F>(
    dependency_sessions: &DependencySessions,
    mut latest_session_of: F,
) -> bool
where
    F: FnMut(u32, u32) -> Option<u32>,
{
    let snapshot: Vec<((u32, u32), u32)> = dependency_sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|(&pair, &sesno)| (pair, sesno))
        .collect();
    snapshot
        .into_iter()
        .all(|((target_dbnum, dep_dbnum), opened_sesno)| {
            latest_session_of(target_dbnum, dep_dbnum) == Some(opened_sesno)
        })
}

/// 活服务（非冻结初始化快照）命中缓存 `GenerationInput` 时核对依赖库是否前移：
/// `latest_source_version_of_file` 自带 `FileStamp` 缓存，文件未动时零盘读；一旦目录库
/// 在 Paragon 等外部工具里保存了新会话，立即判过期并重建 `DbSet`，防止设计库会话不变时
/// 复用旧 `DbSet` 里的陈旧目录句柄与元素缓存静默产出旧几何。
pub(crate) fn dependency_sessions_still_current(
    service: &E3dModelService,
    dependency_sessions: &DependencySessions,
) -> bool {
    if !service.frozen_file_digests.is_empty() {
        return true;
    }
    dependency_sessions_match_current(dependency_sessions, |target_dbnum, dep_dbnum| {
        let selected = service.dependency_file(target_dbnum, dep_dbnum)?;
        crate::data_interface::model_source::latest_source_version_of_file(
            dep_dbnum,
            &selected.db_type,
            &selected.path,
        )
        .ok()
        .map(|version| version.sesno)
    })
}

/// 核对一份缓存 `GenerationInput` 预开过的对等 live 库（对等 `DESI` / `DICT` 等）是否仍停在打开那刻的会话号上。
pub(crate) fn peer_sessions_match_current<F>(
    peer_sessions: &BTreeMap<u32, u32>,
    mut latest_session_of: F,
) -> bool
where
    F: FnMut(u32) -> Option<u32>,
{
    peer_sessions
        .iter()
        .all(|(&peer_dbnum, &opened_sesno)| latest_session_of(peer_dbnum) == Some(opened_sesno))
}

/// 活服务（非整套冻结初始化快照）命中缓存 `GenerationInput` 时核对预开对等库（如跨库 `COMPRE` 指向的
/// 对等管道 `DESI` 库）是否前移：`latest_source_version_of_file` 自带 `FileStamp` 缓存，文件未动时零盘读；
/// 一旦对等库前移（例如 `250132` 删除/改规格并跨库交接 `250104` 重算），立即判过期并重建 `DbSet`，
/// 避免本库会话不变时静默复用旧对等库句柄产出陈旧几何。
pub(crate) fn peer_sessions_still_current(
    service: &E3dModelService,
    peer_sessions: &BTreeMap<u32, u32>,
) -> bool {
    if !service.frozen_file_digests.is_empty() || peer_sessions.is_empty() {
        return true;
    }
    peer_sessions_match_current(peer_sessions, |peer_dbnum| {
        let pin = service
            .pins
            .iter()
            .find(|pin| pin.dbnum == peer_dbnum as i32 && pin.sesno.is_none())?;
        crate::data_interface::model_source::latest_source_version_of_file(
            peer_dbnum,
            &pin.db_type,
            &pin.file,
        )
        .ok()
        .map(|version| version.sesno)
    })
}

pub(crate) fn generation_input_still_current(service: &E3dModelService, input: &GenerationInput) -> bool {
    dependency_sessions_still_current(service, &input.dependency_sessions)
        && peer_sessions_still_current(service, &input.peer_sessions)
}

pub(crate) fn dependency_sessions_reference_any(
    dependency_sessions: &DependencySessions,
    dbnums: &BTreeSet<u32>,
) -> bool {
    if dbnums.is_empty() {
        return false;
    }
    dependency_sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .any(|(_, dep_dbnum)| dbnums.contains(dep_dbnum))
}

pub(crate) fn historical_input(
    service: &E3dModelService,
    dbnum: u32,
    source_sesno: u32,
) -> anyhow::Result<GenerationInput> {
    service.pin(dbnum)?;
    let key = (
        dbnum,
        source_sesno,
        generation_input_identity(service, dbnum),
    );
    let value = historical_input_cache()
        .get_or_build(key.clone(), || build_generation_input(service, dbnum, source_sesno))?;
    if generation_input_still_current(service, &value) {
        return Ok(value);
    }
    historical_input_cache().forget_key(&key);
    historical_input_cache()
        .get_or_build(key, || build_generation_input(service, dbnum, source_sesno))
}

/// 历史输入缓存此刻的条数与容量（`/health.model_cache.realtime_history.input_cache`）。
pub fn historical_input_stats() -> crate::fast_model::historical_input::HistoricalInputStats
{
    historical_input_cache().stats()
}

pub(crate) fn lookup_current_cached<V: Clone>(
    cache: &std::sync::Mutex<DbnumLru<V>>,
    key: &GenerationInputKey,
    is_current: impl FnOnce(&V) -> bool,
) -> Option<V> {
    // Release the mutex before running `is_current` (which checks file headers) and before
    // re-locking to evict a stale entry; `if let Some(v) = cache.lock()...` keeps the guard
    // alive across the entire `if let` body and self-deadlocks when evicting.
    let cached = {
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_touch(key)
    };
    let value = cached?;
    if is_current(&value) {
        return Some(value);
    }
    let stale = {
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove_key(key)
    };
    drop(stale);
    drop(value);
    None
}

pub(crate) fn generation_input(
    service: &E3dModelService,
    dbnum: u32,
    source_sesno: u32,
) -> anyhow::Result<GenerationInput> {
    // 闲下来之后的释放从这一刻重新算时间（命中缓存也算，`model_idle_release`）。
    crate::fast_model::model_idle_release::note_generation_use();
    let cache = generation_input_cache();
    let key = (
        dbnum,
        source_sesno,
        generation_input_identity(service, dbnum),
    );
    if let Some(value) = lookup_current_cached(cache, &key, |cached| {
        let current = generation_input_still_current(service, cached);
        if !current {
            log::info!(
                "dbnum={dbnum} sesno={source_sesno} 生成输入缓存的依赖库或对等库会话已前移，丢弃陈旧 DbSet 重建"
            );
        }
        current
    }) {
        return Ok(value);
    }
    let input = build_generation_input(service, dbnum, source_sesno)?;
    // 按库数上限（ADR-084，`model_generation_input_max_dbnums`，0 = 不限）：被替 / 被逐的那几份在锁外 drop。
    let max_dbnums = crate::options::model_generation_input_max_dbnums();
    let (displaced, resident_dbnums) = {
        let mut guard = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let displaced = guard.insert(key, input.clone(), max_dbnums);
        (displaced, guard.dbnum_count())
    };
    if max_dbnums > 0 && !displaced.is_empty() {
        log::info!(
            "dbnum={dbnum} 生成输入缓存按库数上限收回：放掉 {} 份，现留 {resident_dbnums} 库，上限 {max_dbnums}",
            displaced.len()
        );
    }
    drop(displaced);
    Ok(input)
}

/// 生成输入缓存这一维的现值（ADR-084，`/health.model_cache.element_cache`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GenerationInputCacheLimits {
    /// 生效的库数上限（0 = 不限）。
    pub max_dbnums: usize,
    /// 此刻留着几个库的 `GenerationInput`。
    pub resident_dbnums: usize,
    /// 进程起来以来按库数上限逐出了几份（同库换 sesno 的替换与 `forget_generation_input` 不计）。
    pub evicted_dbnums_total: u64,
}

pub fn generation_input_cache_limits() -> GenerationInputCacheLimits {
    let max_dbnums = crate::options::model_generation_input_max_dbnums();
    let Some(cache) = GENERATION_INPUT_CACHE.get() else {
        return GenerationInputCacheLimits {
            max_dbnums,
            resident_dbnums: 0,
            evicted_dbnums_total: 0,
        };
    };
    let guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    GenerationInputCacheLimits {
        max_dbnums,
        resident_dbnums: guard.dbnum_count(),
        evicted_dbnums_total: guard.evicted_dbnums,
    }
}

/// 生成输入缓存里一份 `DbSet` 的池级元素缓存此刻的体量（d-149 观测用，
/// `/health.model_cache.element_cache.databases[]`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GenerationInputFootprint {
    pub dbnum: u32,
    pub source_sesno: u32,
    /// 已缓存的解析记录条数——元素数上限数的就是它。
    pub parsed_entries: usize,
    /// 已缓存的描述符抽取条数（解析条数的子集）。
    pub extraction_entries: usize,
    /// 估算字节（`DbSet::element_cache_stats`：`Arc` 块 + 表槽 + 内联结构 + 字串 / 数组载荷）。
    pub approx_bytes: usize,
    /// 这份 `DbSet` 生效的元素数上限（0 = 不限 / 没开缓存）。
    pub max_entries: usize,
    /// 最近一次被生成用到的序号（进程内单调计数，不是时刻；越大越新）——按库数上限逐出时最小的先出（ADR-084）。
    pub last_used_tick: u64,
}

/// 生成输入缓存里每库那份 `DbSet` 的元素缓存体量，按 `dbnum` 升序（d-149 观测用）。
///
/// 查时现算、不缓存、不落库：先在缓存锁里把各份 `Arc<DbSet>` 抄出来，再在锁外逐份走它的缓存
/// （`element_cache_stats`，每份 O(条数)，各库缓存各自的读锁）——`GENERATION_INPUT_CACHE` 那把锁
/// 不被观测拖住。按观测频率调，别放进生成路径。
pub fn generation_input_cache_footprint() -> Vec<GenerationInputFootprint> {
    let Some(cache) = GENERATION_INPUT_CACHE.get() else {
        return Vec::new();
    };
    let sets: Vec<(u32, u32, Arc<DbSet>, u64)> = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|((dbnum, sesno, _), input, last_used)| (*dbnum, *sesno, input.set.clone(), last_used))
        .collect();
    let mut out: Vec<GenerationInputFootprint> = sets
        .into_iter()
        .map(|(dbnum, source_sesno, set, last_used_tick)| {
            let stats = set.element_cache_stats();
            GenerationInputFootprint {
                dbnum,
                source_sesno,
                parsed_entries: stats.parsed_entries,
                extraction_entries: stats.extraction_entries,
                approx_bytes: stats.approx_bytes,
                max_entries: stats.limit,
                last_used_tick,
            }
        })
        .collect();
    out.sort_by_key(|footprint| (footprint.dbnum, footprint.source_sesno));
    out
}

/// Drop every cached generation input of one database.
///
/// The cache is keyed by `(dbnum, sesno, identity)`; a new entry only replaces
/// the *same* dbnum's older one, and beyond that the only bound is the dbnum
/// count limit (`model_generation_input_max_dbnums`, ADR-084, default unbounded),
/// so an entry can outlive the run that built it for as long as the process
/// lives.  An initialization run keys its entry by the digest of its frozen
/// tokens — a key no later service (`from_current`, `from_frozen_source`) asks
/// for again — which makes the entry dead weight once the run has finished:
/// one parsed `attlib.dat`, one open `DbSet` over every MDB design file, and
/// one whole-database owner table per initialized dbnum, held until exit.
///
/// Callers still holding an `Arc` clone keep their input alive; the next
/// `generation_input` for the dbnum rebuilds from the file.  The removed values
/// are dropped outside the cache lock.  Returns how many entries were removed.
pub(crate) fn forget_generation_input(dbnum: u32) -> usize {
    let Some(cache) = GENERATION_INPUT_CACHE.get() else {
        return 0;
    };
    let removed: Vec<GenerationInput> = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .forget_dbnum(dbnum);
    removed.len()
}

/// [`forget_all_generation_inputs`] 放掉了什么。体量是放之前量的（`generation_input_cache_footprint`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GenerationInputsReleased {
    /// 放掉了几份（一库一份）。
    pub inputs: usize,
    /// 这几份的元素缓存里有多少条解析记录。
    pub parsed_entries: usize,
    /// 这几份的元素缓存估算多少字节。
    pub approx_bytes: usize,
}

/// 生成输入缓存整份放掉（`model_idle_release`：生成闲下来之后）。
///
/// 与 [`forget_generation_input`] 同一口径：还握着 `Arc` 的调用方照旧用完，下一次 `generation_input` 从文件重开；
/// 放掉的值在缓存锁外 drop。历史输入缓存与窗口计划缓存不在这里——它们各有各的容量，窗口计划重算一遍是分钟级的，
/// 闲下来不该顺手丢掉；三份一起清的是 [`forget_all_cached_db_handles`]（共享盘失联时用，那是另一回事）。
pub(crate) fn forget_all_generation_inputs() -> GenerationInputsReleased {
    let Some(cache) = GENERATION_INPUT_CACHE.get() else {
        return GenerationInputsReleased::default();
    };
    let footprint = generation_input_cache_footprint();
    let removed: Vec<GenerationInput> = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .forget_all();
    GenerationInputsReleased {
        inputs: removed.len(),
        parsed_entries: footprint.iter().map(|db| db.parsed_entries).sum(),
        approx_bytes: footprint.iter().map(|db| db.approx_bytes).sum(),
    }
}

/// 目录库前移后，主动逐出所有在其 `dependency_sessions` 里打开过这些目录库的
/// `GENERATION_INPUT_CACHE` / `HISTORICAL_INPUT_CACHE` / `WINDOW_PLAN_CACHE` 条目。
/// 被逐出的 `DbSet` 一律在缓存锁外 drop，释放旧目录句柄与元素缓存。
pub(crate) fn forget_generation_inputs_for_catalogues(stale_catalogues: &[u32]) -> usize {
    if stale_catalogues.is_empty() {
        return 0;
    }
    let stale: BTreeSet<u32> = stale_catalogues.iter().copied().collect();
    let mut dropped_total = 0usize;
    if let Some(cache) = GENERATION_INPUT_CACHE.get() {
        let removed: Vec<GenerationInput> = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forget_where(|input| {
                dependency_sessions_reference_any(&input.dependency_sessions, &stale)
            });
        dropped_total += removed.len();
        drop(removed);
    }
    if let Some(cache) = HISTORICAL_INPUT_CACHE.get() {
        dropped_total += cache.forget_where(|input| {
            dependency_sessions_reference_any(&input.dependency_sessions, &stale)
        });
    }
    if let Some(cache) = WINDOW_PLAN_CACHE.get() {
        let removed: Vec<Arc<WindowPlanSets>> = cache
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
            });
        dropped_total += removed.len();
        drop(removed);
    }
    dropped_total
}

/// 对等设计库（例如被支撑的管道库 `250132`）前移并触发跨库交接后，主动逐出所有在其 `peer_sessions` 里
/// 预开过该库的 `GENERATION_INPUT_CACHE` / `HISTORICAL_INPUT_CACHE` / `WINDOW_PLAN_CACHE` 条目。
/// 被逐出的 `DbSet` 一律在缓存锁外 drop，释放旧对等库句柄与元素缓存。
pub(crate) fn forget_generation_inputs_for_peer_db(peer_dbnum: u32) -> usize {
    let mut dropped_total = 0usize;
    if let Some(cache) = GENERATION_INPUT_CACHE.get() {
        let removed: Vec<GenerationInput> = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forget_where(|input| input.peer_sessions.contains_key(&peer_dbnum));
        dropped_total += removed.len();
        drop(removed);
    }
    if let Some(cache) = HISTORICAL_INPUT_CACHE.get() {
        dropped_total +=
            cache.forget_where(|input| input.peer_sessions.contains_key(&peer_dbnum));
    }
    if let Some(cache) = WINDOW_PLAN_CACHE.get() {
        let removed: Vec<Arc<WindowPlanSets>> = cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forget_where(|sets| {
                sets.inputs
                    .as_ref()
                    .and_then(|inputs| inputs.peer_sessions.as_ref())
                    .is_some_and(|(base, target)| {
                        base.contains_key(&peer_dbnum) || target.contains_key(&peer_dbnum)
                    })
            });
        dropped_total += removed.len();
        drop(removed);
    }
    dropped_total
}

/// 释放模型生成输入缓存与窗口计划缓存里持有的 `DbSet`（共享盘失联 / 重挂时调用，
/// 避免 Windows SMB2 客户端把已断开的文件句柄钉在内核缓存里导致重连后读到陈旧会话）。
pub fn forget_all_cached_db_handles() -> usize {
    let mut dropped_total = 0usize;
    if let Some(cache) = GENERATION_INPUT_CACHE.get() {
        let removed: Vec<GenerationInput> = {
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.entries.drain().map(|(_, (value, _))| value).collect()
        };
        dropped_total += removed.len();
        drop(removed);
    }
    if let Some(cache) = HISTORICAL_INPUT_CACHE.get() {
        dropped_total += cache.clear();
    }
    if let Some(cache) = WINDOW_PLAN_CACHE.get() {
        let removed: Vec<Arc<WindowPlanSets>> = {
            let mut guard = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .entries
                .drain()
                .map(|(_, cached)| cached.sets)
                .collect()
        };
        dropped_total += removed.len();
        drop(removed);
    }
    dropped_total
}

pub(crate) fn db_generation_lock(dbnum: u32) -> Arc<Mutex<()>> {
    DB_GENERATION_LOCKS
        .get_or_init(dashmap::DashMap::new)
        .entry(dbnum)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// Serializes the final durable-watermark fence with every current-model
/// generation for this database. The write-behind worker holds it only for the
/// last pending check and the short control-plane transaction.
pub(crate) async fn lock_db_generation(dbnum: u32) -> tokio::sync::OwnedMutexGuard<()> {
    db_generation_lock(dbnum).lock_owned().await
}

/// 拿不到就立刻返回，不等。整库模型清理用它：有生成在飞就 409，一行不删。
pub(crate) fn try_lock_db_generation(
    dbnum: u32,
) -> Result<tokio::sync::OwnedMutexGuard<()>, tokio::sync::TryLockError> {
    db_generation_lock(dbnum).try_lock_owned()
}

/// 把一段同步的 CPU 活从 tokio 工作线程上让出去，**借用照常**（不必 `'static`，这是不走
/// `spawn_blocking` 的原因：单元级发布的生产方借着 `&E3dModelService` 与两端 `DbSet`）。
///
/// 多线程运行时走 `block_in_place`：当前工作线程转成阻塞线程、别的任务照跑；`current_thread`
/// 运行时（`#[tokio::test]`）与运行时之外就地跑——`block_in_place` 在那两处会 panic。
/// 让出的只是线程，调用方手里的锁（`db_generation_lock`）照握着。
pub(crate) fn run_blocking<T>(work: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(work)
        }
        _ => work(),
    }
}

