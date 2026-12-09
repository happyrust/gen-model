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
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::model_domain::cata_closure::{CataDbLocator, InMemoryCataLocator};
use crate::e3d_direct::direct_store::{DbPin, DirectSchema};
use crate::store_ops::geom_error::GeometryFailurePolicy;
use crate::e3d_direct::mdb_membership;
use crate::fast_model::model_source;
use crate::model_domain::rigid_motion::{
    RepublishGate, TransformAnchor, bounds_of_points, republish_gate,
};
use crate::fast_model::rigid_republish::republish_records;
use crate::fast_model::e3d_mesh_store::{
    E3dPersistReport, LineKind, MeshWrite, baked_lines_id, baked_mesh_id, canonical_mesh_id,
    ensure_lines_file, ensure_mesh_file, geometry_record_id, read_mesh_file,
};
use crate::fast_model::historical_input::HistoricalInputLru;
use crate::fast_model::model_memory_store::{
    CommitScope, ModelMemoryStore, ProjectedGeometry, ProjectedLine, ProjectedShape, ProjectedTube,
    ProjectionCommit, ProjectionScope, RootReceipt, packed_refno,
};

use crate::fast_model::source_inputs::{
    DbnumLru, DependencySessions, GenerationInput, historical_input_cache,
    lookup_current_cached, scan_index, GENERATION_INPUT_CACHE, generation_input_cache,
};

use super::E3dModelService;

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
pub(crate) fn dependency_sessions_still_current(
    service: &E3dModelService,
    dependency_sessions: &DependencySessions,
) -> bool {
    if !service.frozen_file_digests.is_empty() {
        return true;
    }
    dependency_sessions_match_current(dependency_sessions, |target_dbnum, dep_dbnum| {
        let selected = service.dependency_file(target_dbnum, dep_dbnum)?;
        crate::fast_model::model_source::latest_source_version_of_file(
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
        crate::fast_model::model_source::latest_source_version_of_file(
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

