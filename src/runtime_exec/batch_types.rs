use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use aios_core::{NamedAttrMap, NamedAttrValue, RefnoEnum, SUL_DB};
use dashmap::{DashMap, mapref::entry::Entry};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;

use crate::e3d_direct::ele_ops::{EleOperationData, EleOperationDetail};
use crate::model_domain::model_impact::{
    AttributeEffect, attribute_is_reference, classify_attribute_effect,
};
use crate::model_domain::rigid_motion::TransformUnit;
use crate::model_domain::unit_rollup::DeliveryUnitSummary;

pub(crate) use aios_increment::discovery::has_data_backing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualUpdateStatus {
    Success,
    Partial,
    Failed,
    #[default]
    UpToDate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    Applied,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataBatchResult {
    pub dbnum: u32,
    pub db_type: String,
    pub file_path: String,
    pub start_sesno: i32,
    pub end_sesno: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_sesno_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_sesno_time: Option<String>,
    pub status: BatchStatus,
    pub message: Option<String>,
    pub merged_sesnos: Vec<u32>,
    #[serde(default)]
    pub merged_sesno_times: Vec<Option<String>>,
    pub changed_elements: usize,
    #[serde(default)]
    pub added_elements: usize,
    #[serde(default)]
    pub modified_elements: usize,
    #[serde(default)]
    pub deleted_elements: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_advance:
        Option<crate::model::window_root_plan::CredentialAdvanceReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_base_sesno: Option<i32>,
}

impl DataBatchResult {
    pub(crate) fn set_change_counts(
        &mut self,
        range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
    ) {
        self.added_elements = 0;
        self.modified_elements = 0;
        self.deleted_elements = 0;
        for op in range_eles.values().flatten() {
            match &op.detail {
                EleOperationDetail::Add(_) => self.added_elements += 1,
                EleOperationDetail::Modified(_) => self.modified_elements += 1,
                EleOperationDetail::Deleted => self.deleted_elements += 1,
                EleOperationDetail::None => {}
            }
        }
        self.changed_elements =
            self.added_elements + self.modified_elements + self.deleted_elements;
    }

    pub fn merged_times_aligned(&self) -> bool {
        if self.merged_sesno_times.len() != self.merged_sesnos.len() {
            return false;
        }
        match (self.merged_sesnos.last(), self.merged_sesno_times.last()) {
            (Some(&last), Some(last_time)) if i64::from(last) == i64::from(self.end_sesno) => {
                *last_time == self.end_sesno_time
            }
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitGenStatus {
    Generated,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    #[default]
    Regen,
    Transform,
    Unit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUnitResult {
    pub dbnum: u32,
    pub root_refno: String,
    pub noun: String,
    pub status: UnitGenStatus,
    pub attempts: u32,
    pub message: Option<String>,
    #[serde(default)]
    pub old_owner: Option<String>,
    #[serde(default)]
    pub new_owner: Option<String>,
    #[serde(default)]
    pub kind: UnitKind,
    #[serde(default)]
    pub transform_fallback_reason: Option<String>,
    #[serde(default)]
    pub unit_fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rooms_before: Option<Vec<crate::model_domain::unit_room_snapshot::RoomRef>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rooms_after: Option<Vec<crate::model_domain::unit_room_snapshot::RoomRef>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_before: Option<crate::model::unit_geometry_snapshot::GeometrySnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_after: Option<crate::model::unit_geometry_snapshot::GeometrySnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_diff: Option<crate::model::unit_geometry_snapshot::GeometryDiff>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManualUpdateResult {
    pub project: String,
    pub status: ManualUpdateStatus,
    pub batches: Vec<DataBatchResult>,
    pub units: Vec<ModelUnitResult>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ManualUpdateEvent {
    DataBatchStarted {
        dbnum: u32,
        start_sesno: i32,
        end_sesno: i32,
    },
    DataBatchFinished {
        dbnum: u32,
        success: bool,
        message: Option<String>,
    },
    ModelUnitStarted {
        dbnum: u32,
        root_refno: String,
        noun: String,
    },
    ModelUnitFinished {
        dbnum: u32,
        root_refno: String,
        success: bool,
        message: Option<String>,
    },
}

pub type ManualUpdateProgress = Arc<dyn Fn(ManualUpdateEvent) + Send + Sync>;

pub(crate) fn emit(progress: &Option<ManualUpdateProgress>, event: ManualUpdateEvent) {
    if let Some(sink) = progress {
        sink(event);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitTask {
    pub dbnum: u32,
    pub root_refno: String,
    pub noun: String,
    pub source_end_sesno: i32,
    pub attempts: u32,
    pub old_owner: Option<String>,
    pub new_owner: Option<String>,
    pub transform: Option<TransformUnit>,
    pub unit_publish: Option<UnitPublishHint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitPublishHint {
    pub source_start_sesno: u32,
    pub no_model_only: bool,
}

pub fn collect_unit_tasks(
    units: &[DeliveryUnitSummary],
    transform_units: &[TransformUnit],
    dbnum: u32,
    end_sesno: i32,
    unit_publish_base_sesno: Option<u32>,
    no_model_only_roots: &[String],
    cascade_target_roots: &[String],
) -> Vec<UnitTask> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut tasks = Vec::new();
    for unit in units {
        let root_deleted = unit.deleted > 0 && unit.new_owner.is_none();
        if !unit.will_generate || root_deleted || !seen.insert(unit.root_refno.as_str()) {
            continue;
        }
        let forced = cascade_target_roots.iter().any(|root| root == &unit.root_refno);
        let unit_publish_base_sesno = unit_publish_base_sesno.filter(|_| !forced);
        tasks.push(UnitTask {
            dbnum,
            root_refno: unit.root_refno.clone(),
            noun: unit.noun.clone(),
            source_end_sesno: end_sesno,
            attempts: 0,
            old_owner: unit.old_owner.clone(),
            new_owner: unit.new_owner.clone(),
            transform: transform_units.iter()
                .find(|hint| !forced && hint.root_refno == unit.root_refno)
                .cloned(),
            unit_publish: unit_publish_base_sesno.map(|source_start_sesno| UnitPublishHint {
                source_start_sesno,
                no_model_only: no_model_only_roots
                    .iter()
                    .any(|root| root == &unit.root_refno),
            }),
        });
    }
    tasks
}

pub fn merge_unit_worklist(units: Vec<UnitTask>) -> Vec<UnitTask> {
    let mut merged: BTreeMap<(u32, String), UnitTask> = BTreeMap::new();
    for task in units {
        match merged.get_mut(&(task.dbnum, task.root_refno.clone())) {
            Some(existing) => {
                // 整根请求没有提示。只要有一票要求整根或两票依赖的窗口/快路不同，就丢弃全部优化。
                if existing.source_end_sesno != task.source_end_sesno
                    || existing.transform != task.transform
                    || existing.unit_publish != task.unit_publish
                {
                    existing.transform = None;
                    existing.unit_publish = None;
                }
                existing.source_end_sesno = existing.source_end_sesno.max(task.source_end_sesno);
                existing.attempts = existing.attempts.max(task.attempts);
                if !task.noun.is_empty() {
                    existing.noun = task.noun;
                }
                if task.old_owner.is_some() {
                    existing.old_owner = task.old_owner;
                }
                if task.new_owner.is_some() {
                    existing.new_owner = task.new_owner;
                }
            }
            None => {
                merged.insert((task.dbnum, task.root_refno.clone()), task);
            }
        }
    }
    merged.into_values().collect()
}

/// 以冻结时的库号与根身份核对最终回执，不依赖生成或回退的完成顺序。
#[derive(Debug, Clone, Default)]
pub(crate) struct FrozenModelRoots {
    roots: std::collections::HashSet<(u32, String)>,
    repeated: bool,
}

impl FrozenModelRoots {
    pub(crate) fn new(roots: impl IntoIterator<Item = (u32, String)>) -> Self {
        let mut plan = Self::default();
        for key in roots {
            plan.repeated |= !plan.roots.insert(key);
        }
        plan
    }

    pub(crate) fn len(&self) -> usize {
        self.roots.len()
    }

    pub(crate) fn matches(&self, units: &[ModelUnitResult]) -> bool {
        if self.repeated || self.len() != units.len() {
            return false;
        }
        let mut pending = self.roots.iter()
            .map(|(db, root)| (*db, root.as_str()))
            .collect::<std::collections::HashSet<_>>();
        units.iter().all(|u| pending.remove(&(u.dbnum, u.root_refno.as_str())))
    }
}

pub fn aggregate_manual_status(
    batches: &[DataBatchResult],
    units: &[ModelUnitResult],
) -> ManualUpdateStatus {
    let any_ok = batches.iter().any(|b| b.status == BatchStatus::Applied)
        || units.iter().any(|u| u.status == UnitGenStatus::Generated);
    let any_fail = batches.iter().any(|b| b.status == BatchStatus::Failed)
        || units.iter().any(|u| u.status == UnitGenStatus::Failed);
    match (any_ok, any_fail) {
        (true, false) => ManualUpdateStatus::Success,
        (true, true) => ManualUpdateStatus::Partial,
        (false, true) => ManualUpdateStatus::Failed,
        (false, false) => ManualUpdateStatus::UpToDate,
    }
}

pub(crate) fn include_model_side_effect_failure(
    status: ManualUpdateStatus,
    failed: bool,
) -> ManualUpdateStatus {
    if !failed {
        return status;
    }
    match status {
        ManualUpdateStatus::Success => ManualUpdateStatus::Partial,
        ManualUpdateStatus::UpToDate => ManualUpdateStatus::Failed,
        other => other,
    }
}

pub(crate) static GENERATION_ROOT_LOCKS: Lazy<DashMap<String, Weak<AsyncMutex<()>>>> =
    Lazy::new(DashMap::new);
pub(crate) static GENERATION_ROOT_LOCK_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn prune_generation_root_locks() {
    GENERATION_ROOT_LOCKS.retain(|_, lock| lock.strong_count() > 0);
}

pub(crate) fn generation_root_lock(root_refno: &str) -> Arc<AsyncMutex<()>> {
    if GENERATION_ROOT_LOCK_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 1024 == 0 {
        prune_generation_root_locks();
    }
    match GENERATION_ROOT_LOCKS.entry(root_refno.to_string()) {
        Entry::Occupied(mut entry) => {
            if let Some(lock) = entry.get().upgrade() {
                lock
            } else {
                let lock = Arc::new(AsyncMutex::new(()));
                entry.insert(Arc::downgrade(&lock));
                lock
            }
        }
        Entry::Vacant(entry) => {
            let lock = Arc::new(AsyncMutex::new(()));
            entry.insert(Arc::downgrade(&lock));
            lock
        }
    }
}

#[derive(Clone)]
pub(crate) struct FileCandidate {
    pub(crate) project: String,
    pub(crate) path: PathBuf,
    pub(crate) file_name: String,
    pub(crate) db_type: String,
    pub(crate) db_num: u32,
    pub(crate) file_latest_sesno: i32,
    pub(crate) file_size: u64,
    pub(crate) file_modified_at: Option<String>,
    pub(crate) frozen: Option<aios_e3d_record::frozen_source::FrozenSource>,
    pub(crate) extract_parent: Option<PathBuf>,
}

pub(crate) async fn dbnum_has_any_pe_row(dbnum: u32) -> anyhow::Result<bool> {
    dbnum_has_any_pe_row_on(&SUL_DB, dbnum).await
}

pub(crate) async fn dbnum_has_any_pe_row_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    dbnum: u32,
) -> anyhow::Result<bool> {
    let mut response = db
        .query(format!(
            "SELECT VALUE record::id(id) FROM pe WHERE dbnum = {dbnum} LIMIT 1;"
        ))
        .await
        .map_err(|e| anyhow::anyhow!("读取 dbnum={dbnum} 的数据支撑失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取 dbnum={dbnum} 的数据支撑语句失败: {e}"))?;
    let rows: Vec<serde_json::Value> = response
        .take(0)
        .map_err(|e| anyhow::anyhow!("解析 dbnum={dbnum} 的数据支撑失败: {e}"))?;
    Ok(!rows.is_empty())
}

pub(crate) fn session_times_lookup(
    path: &std::path::Path,
) -> std::collections::HashMap<i32, Option<String>> {
    aios_e3d_record::db_file_header::session_chain(path)
        .map(|chain| {
            chain
                .iter()
                .filter_map(|stamp| {
                    i32::try_from(stamp.sesno)
                        .ok()
                        .map(|sesno| (sesno, stamp.rfc3339()))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn window_times_rfc3339(
    _project: &str,
    path: &std::path::Path,
    start_sesno: i32,
    end_sesno: i32,
) -> (Option<String>, Option<String>) {
    let times = session_times_lookup(path);
    let read = |sesno: i32| {
        if sesno <= 0 {
            return None;
        }
        times.get(&sesno).cloned().flatten()
    };
    (read(start_sesno), read(end_sesno))
}

pub(crate) fn fill_batch_session_times(
    batch: &mut DataBatchResult,
    _project: &str,
    path: &std::path::Path,
    merged_sesnos: Vec<u32>,
) {
    let times = session_times_lookup(path);
    let read = |sesno: i32| -> Option<String> {
        if sesno <= 0 {
            return None;
        }
        times.get(&sesno).cloned().flatten()
    };

    batch.start_sesno_time = read(batch.start_sesno);
    batch.end_sesno_time = read(batch.end_sesno);
    batch.merged_sesno_times = merged_sesnos.iter().map(|&s| read(s as i32)).collect();
    batch.merged_sesnos = merged_sesnos;
    debug_assert!(
        batch.merged_times_aligned(),
        "并入名单与它的平行时刻数组必须严格对齐"
    );
}

pub(crate) fn value_ref_targets(value: &NamedAttrValue) -> Vec<RefnoEnum> {
    match value {
        NamedAttrValue::RefU64Type(r) => vec![RefnoEnum::from(*r)],
        NamedAttrValue::RefnoEnumType(r) => vec![*r],
        NamedAttrValue::RefU64Array(arr) => arr.iter().copied().collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn reference_edge_eligible(dictionary: &e3d_attlib::AttlibData, name: &str) -> bool {
    if attribute_is_reference(dictionary, name) {
        return crate::model_domain::model_impact::normalize_attribute_name(name) != "OWNER";
    }
    classify_attribute_effect(name) == AttributeEffect::DependencyCascade
}

pub fn reference_cascade_targets(dictionary: &e3d_attlib::AttlibData, att: &NamedAttrMap, referrer: RefnoEnum) -> Vec<RefnoEnum> {
    let mut out: Vec<RefnoEnum> = Vec::new();
    for (name, value) in att.map.iter() {
        if !reference_edge_eligible(dictionary, name) {
            continue;
        }
        for target in value_ref_targets(value) {
            if target.is_valid() && target != referrer && !out.contains(&target) {
                out.push(target);
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReverseRefEdges {
    pub referrer: RefnoEnum,
    pub referenced: Vec<RefnoEnum>,
    pub purge: bool,
}

pub fn extract_reverse_ref_edges(dictionary: &e3d_attlib::AttlibData, op: &EleOperationData) -> ReverseRefEdges {
    let referrer = RefnoEnum::from(op.refno);
    let referenced = match &op.detail {
        EleOperationDetail::Add(ele) => reference_cascade_targets(dictionary, ele.att_map(), referrer),
        EleOperationDetail::Modified(m) => {
            reference_cascade_targets(dictionary, m.current_data.att_map(), referrer)
        }
        EleOperationDetail::Deleted | EleOperationDetail::None => Vec::new(),
    };
    ReverseRefEdges {
        referrer,
        referenced,
        purge: matches!(op.detail, EleOperationDetail::Deleted),
    }
}

pub(crate) fn render_ref_rev_edge(referrer: &str, referenced: RefnoEnum) -> String {
    let referenced = referenced.to_pe_key();
    format!("{{ id: ref_rev:[{referrer}, {referenced}], in: {referrer}, out: {referenced} }}")
}

pub fn build_reverse_index_statements(
    dictionary: &e3d_attlib::AttlibData,
    range_eles: &BTreeMap<u32, Vec<EleOperationData>>,
) -> Vec<String> {
    let mut stmts = Vec::new();
    let mut rows = Vec::new();
    for ops in range_eles.values() {
        for op in ops {
            if matches!(op.detail, EleOperationDetail::None) {
                continue;
            }
            let edges = extract_reverse_ref_edges(dictionary, op);
            let referrer = edges.referrer.to_pe_key();
            stmts.push(format!("DELETE {referrer}->ref_rev;"));
            if edges.purge || edges.referenced.is_empty() {
                continue;
            }
            rows.extend(
                edges
                    .referenced
                    .iter()
                    .map(|t| render_ref_rev_edge(&referrer, *t)),
            );
        }
    }
    const REF_REV_ROWS_PER_INSERT: usize = 2000;
    for chunk in rows.chunks(REF_REV_ROWS_PER_INSERT) {
        stmts.push(format!(
            "INSERT RELATION IGNORE INTO ref_rev [{}];",
            chunk.join(", ")
        ));
    }
    stmts
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OnDemandModelStatus {
    AlreadyAvailable,
    Generated,
    NoRenderableGeometry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnDemandModelResult {
    pub requested_refno: String,
    pub generation_root: String,
    pub generation_root_noun: String,
    pub status: OnDemandModelStatus,
    pub model_available: bool,
    pub model_instance_count: usize,
    pub generated_instance_count: usize,
    #[serde(default)]
    pub generation_root_count: usize,
    #[serde(default)]
    pub generation_roots: Vec<String>,
    #[serde(default)]
    pub cached_root_count: usize,
    #[serde(default)]
    pub generated_root_count: usize,
    #[serde(skip)]
    pub generated_root_refnos: Vec<String>,
    #[serde(default)]
    pub failed_root_count: usize,
    #[serde(default)]
    pub failed_roots: Vec<ScopeRootFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeRootFailure {
    pub generation_root: String,
    pub error: String,
    #[serde(default)]
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelGenerationInProgress {
    pub root_refno: String,
}

impl std::fmt::Display for ModelGenerationInProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "生成根 {} 正在后台生成", self.root_refno)
    }
}

impl std::error::Error for ModelGenerationInProgress {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelStaleAfterGeneration {
    pub root_refno: String,
    pub reason: &'static str,
}

impl std::fmt::Display for ModelStaleAfterGeneration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "生成根 {} 刚生成完就被判成不是最新：{}",
            self.root_refno, self.reason
        )
    }
}

impl std::error::Error for ModelStaleAfterGeneration {}

pub(crate) fn try_generation_root(
    root_refno: &str,
) -> Result<tokio::sync::OwnedMutexGuard<()>, ModelGenerationInProgress> {
    generation_root_lock(root_refno)
        .try_lock_owned()
        .map_err(|_| ModelGenerationInProgress {
            root_refno: root_refno.to_string(),
        })
}
