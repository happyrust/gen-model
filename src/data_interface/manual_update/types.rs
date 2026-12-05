#![allow(unused_imports)]
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, Weak};

use dashmap::{DashMap, mapref::entry::Entry};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use walkdir::WalkDir;

use aios_core::pdms_types::RefU64;
use aios_core::{NamedAttrMap, NamedAttrValue, RefnoEnum, SUL_DB};
use surrealdb::sql::Thing;

use crate::data_interface::db_file_header::DbBasicInfo;

use crate::data_interface::batch_scheduler::{
    ManualEnqueueOptions, ManualEnqueueReceipt, ShadowedCandidate,
};
use crate::data_interface::batch_worker::TaskEnv;
use crate::data_interface::dbnum_state::{
    DbnumState, FileAnomaly, FileObservation, check_file_against_state, escape_surql_str,
};
use crate::data_interface::debug_scope;
use crate::data_interface::ele_ops::{EleOperationData, EleOperationDetail};
use crate::data_interface::helper::pe_thing_to_refno;
use crate::data_interface::increment_manager::{
    INGEST_MAX_DEPTH, ScanGate, duplicate_dbnums, in_scope_with, is_candidate_db_file,
};
use crate::data_interface::increment_pipeline::IncrementPipeline;
use crate::data_interface::model_impact::{
    AttributeEffect, OperationImpact, attribute_is_reference, classify_attribute_effect,
    classify_operation_impact, owner_change,
};
use crate::data_interface::model_type_scope;
use crate::data_interface::model_update_plan::{ModelUpdatePlan, ModelWorkAction, ModelWorkItem};
use crate::data_interface::node_generate_ingest::{
    NodeEnqueueLedger, NodeEnqueueOutcome, Reason as IngestReason,
};
use crate::data_interface::project_paths::resolve_project_root;
use crate::data_interface::rigid_motion::{TransformAnchorWire, TransformUnit};
use crate::data_interface::sesno_range::{COLD_START_DB_TYPES, SesnoRangeResolver};
use crate::data_interface::tidb_manager::AiosDBManager;
use crate::data_interface::update_scope::UpdateScope;
use crate::data_interface::watch_scope;


use super::{DeliveryUnitSummary, SiteSummary, ZoneSummary, fill_batch_session_times};

// ---------------------------------------------------------------------------
// Manual execution + per-unit pending retry (spec §失败与重试, plan 阶段 4)
// ---------------------------------------------------------------------------

/// Final status of one manual update run (spec §失败与重试 最终任务状态).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManualUpdateStatus {
    /// Every executable data batch and model delivery unit succeeded.
    Success,
    /// At least one thing succeeded AND at least one failed / went pending.
    Partial,
    /// Executable work existed but nothing succeeded.
    Failed,
    /// Nothing to do (no pending sessions, no pending model retries).
    #[default]
    UpToDate,
}

/// Outcome of one `dbnum` data batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchStatus {
    /// Data persisted and the applied watermark advanced.
    Applied,
    /// Batch failed before the watermark could advance (watermark unchanged).
    Failed,
    /// Batch intentionally not executed (blocked file anomaly / uninitialized).
    Skipped,
}

/// Result of one `dbnum` data batch within a manual execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DataBatchResult {
    pub dbnum: u32,
    pub db_type: String,
    pub file_path: String,
    /// Executed sesno window (both 0 for skipped batches).
    pub start_sesno: i32,
    pub end_sesno: i32,
    /// 窗口两端那两条保存在 E3D 里的写入时刻（RFC3339，ADR-020 第 2 项那把尺子）。
    ///
    /// 终态行内明细显示的是这一对时刻而不是 sesno（plant-ui ADR-0019 Q3）；序号仍是
    /// 执行边界，时刻只是显示代理。读不到 → `None` → 那一格**留空**，不许回落成
    /// sesno，也不许拿挂钟时刻顶替。阻断 / 首次初始化 / 没解析出窗口的批次两端都是
    /// `None`——那些批次本来就没有保存窗口。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_sesno_time: Option<String>,
    /// 窗口右端那条保存的写入时刻。水位推进落点报的也是它（T4 从这里取，
    /// 不再为同一条保存多读一次文件）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_sesno_time: Option<String>,
    pub status: BatchStatus,
    /// Error (Failed) or skip reason (Skipped).
    pub message: Option<String>,
    /// Sessions merged into this run AFTER the last preview scan observation
    /// (spec §确认与合并: 结果摘要必须列出相对预览新增合并的会话).
    pub merged_sesnos: Vec<u32>,
    /// 与 `merged_sesnos` **一一对应**的写入时刻（plant-ui ADR-0019 Q5：并入的那几条
    /// 逐条列出，列的是时刻不是会话号）。
    ///
    /// 平行数组，长度恒等于 `merged_sesnos`，读不到的那条填 `None` 而不是缩短数组——
    /// 错位比缺席更糟，界面会把 A 的时刻挂在 B 上。两者只能经
    /// [`fill_batch_session_times`] 一起写，不变量由 [`DataBatchResult::merged_times_aligned`]
    /// 守着。
    #[serde(default)]
    pub merged_sesno_times: Vec<Option<String>>,
    /// Raw changed-element operation count in the window.
    pub changed_elements: usize,
    /// 净窗口中的新增元素数。与控制台完成行使用同一份执行结果，避免从 warning 文本反解析。
    #[serde(default)]
    pub added_elements: usize,
    /// 净窗口中的修改元素数。
    #[serde(default)]
    pub modified_elements: usize,
    /// 净窗口中的删除元素数。
    #[serde(default)]
    pub deleted_elements: usize,
    /// 尾事务之后那次凭证前移的账（ADR-056 P2-2；plant-ui 计划 G3）。
    ///
    /// 只有窗口规划器（direct DESI）给了前移名单或退化原因时才有；老规划器与
    /// CATA / SYST 窗口是 `None`，回执上**整格不出现**——客户端收成「服务端没说」，
    /// 而不是「前移了 0 根」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_advance:
        Option<crate::data_interface::window_root_plan::CredentialAdvanceReceipt>,
    /// 本窗模型规划的左端（`model_plan_base_sesno` 的返回值，ADR-092 D1）：收尾的
    /// 连续性闸拿它与库上 `model_sesno` 比，越线拒盖。只在窗口路径上有；ModelOnly
    /// 等无窗批次是 `None`，任务侧回退到入队声明的 `model_start_sesno`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_base_sesno: Option<i32>,
}

impl DataBatchResult {
    /// 从已经冻结并完成净窗口合并的操作集填充增删改统计。
    ///
    /// `range_eles` 是执行路径的权威输入；控制台、任务回执和 `changed_elements`
    /// 都从这里取得同一组数字，避免再解析人类可读 warning。
    pub(crate) fn set_change_counts(
        &mut self,
        range_eles: &std::collections::BTreeMap<u32, Vec<EleOperationData>>,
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

    /// 并入名单与它的平行时刻数组是否自洽（plant-ui ADR-0019 Q5 的两条硬约束）。
    ///
    /// ① 两者等长；② 末条并入正好落在窗口右端时，两处说的是同一页会话，时刻必须
    /// 是同一个值。
    ///
    /// ②**只在末条等于右端时才要求**：窗口右端那次保存未必改了元素，没改就不进
    /// `merged_sesnos`，此时末条比右端早是正常的，不是错位。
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

/// Outcome of one model delivery-unit generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitGenStatus {
    Generated,
    /// Generation failed → recorded as an independent pending-retry task.
    Failed,
}

/// 一个交付单元这一轮的发布方式：整根重算（默认）、刚体前移便宜路（ADR-066）或单元级发布
/// （ADR-080：只重建 `plan_update` 点名的那几件，`Partial` 提交叠在根回执之下，与回执的
/// `published_via = "unit"` 同名）。旧回执没有这一列，反序列化成 `Regen`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    #[default]
    Regen,
    Transform,
    Unit,
}

/// Result of one model delivery unit within a manual execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelUnitResult {
    pub dbnum: u32,
    /// Delivery-unit root as `a/b` pdms string.
    pub root_refno: String,
    pub noun: String,
    pub status: UnitGenStatus,
    /// Total attempts so far (including this one; carried across retries).
    pub attempts: u32,
    pub message: Option<String>,
    /// Pre-update OWNER (parent) of the unit root (`a/b`), for OLD-branch
    /// refresh/prune on the client (plan 阶段 6.2). `None` for retry-only tasks.
    #[serde(default)]
    pub old_owner: Option<String>,
    /// Post-update OWNER (parent) of the unit root (`a/b`), for NEW-branch
    /// refresh on the client (plan 阶段 6.2). `None` for retry-only tasks.
    #[serde(default)]
    pub new_owner: Option<String>,
    /// 本单元这一轮的发布方式（ADR-066）：整根重算还是刚体前移便宜路。
    /// 旧回执没有该字段 → `Regen`。
    #[serde(default)]
    pub kind: UnitKind,
    /// 规划期判 `transform`、执行期回退整根重算时的原因（`Some` 仅此时）。旧回执没有该字段。
    #[serde(default)]
    pub transform_fallback_reason: Option<String>,
    /// 本窗带着单元级发布提示（ADR-080 D9）、执行期却回退整根重算时的原因（闸 / 完整性门 /
    /// 生产方哪一条不成，`Some` 仅此时）。走成 `Unit` 的与从没试过单元级的都是 `None`。
    /// 旧回执没有该字段。
    #[serde(default)]
    pub unit_fallback_reason: Option<String>,
    /// 本单元开工前挂在哪些房间（根 + `anc` 下全部构件，按房间 × 面板数构件；`unit_room_snapshot`，
    /// 计划 2026-10-24 W1）。`None` = 没拍（读透 / 算不了房间 / 一批超过 64 根 / 读失败 / 老回执）；
    /// `Some([])` = 拍了、不属于任何房间。两格同生共死。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rooms_before: Option<Vec<crate::data_interface::unit_room_snapshot::RoomRef>>,
    /// 收尾后挂在哪些房间（同上）：在任务等到本批根的 durable ACK、房间重算跑完之后拍（GitHub #71），
    /// 不是单元收尾那一刻——那时库上还是旧边。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rooms_after: Option<Vec<crate::data_interface::unit_room_snapshot::RoomRef>>,
    /// 开工前这根的几何概要（行数 + 并集包围盒；`unit_geometry_snapshot`，计划 2026-10-24 W4）。`None` = 没拍
    /// （读透 / 一批超过 64 根 / 读失败 / 老回执）；三格同生共死。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_before: Option<crate::data_interface::unit_geometry_snapshot::GeometrySnapshot>,
    /// 收尾后这根的几何概要。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_after: Option<crate::data_interface::unit_geometry_snapshot::GeometrySnapshot>,
    /// 前后按构件对出来的差异：动了 / 多了 / 少了几条，带几个样本 refno。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_diff: Option<crate::data_interface::unit_geometry_snapshot::GeometryDiff>,
}

/// Full result of one manual update execution.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManualUpdateResult {
    pub project: String,
    pub status: ManualUpdateStatus,
    pub batches: Vec<DataBatchResult>,
    pub units: Vec<ModelUnitResult>,
    pub warnings: Vec<String>,
}

/// Two-stage progress events (spec §任务与进度: 数据批次 + 模型交付单元，无百分比).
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

/// Progress sink for the batch worker's per-dbnum execution
/// ([`AiosDBManager::execute_one_dbnum`]). The worker forwards events into the
/// task registry and the WS broadcast; `None` runs silently.
pub type ManualUpdateProgress = Arc<dyn Fn(ManualUpdateEvent) + Send + Sync>;

pub(crate) fn emit(progress: &Option<ManualUpdateProgress>, event: ManualUpdateEvent) {
    if let Some(sink) = progress {
        sink(event);
    }
}

/// One model delivery-unit generation task inside an execution run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitTask {
    pub dbnum: u32,
    /// `a/b` pdms string (generation root).
    pub root_refno: String,
    pub noun: String,
    pub source_end_sesno: i32,
    /// Attempts BEFORE this run. 恒 0：没有 pending 行了（ADR-072 D5），一个任务里每根只跑一次；
    /// 回执上的 `attempts` 仍按「失败 +1」算，给面板看。
    pub attempts: u32,
    /// Pre/post-update OWNER (parent) of the unit root (`a/b`); carried to the
    /// result for client tree refresh. `None` for planner-only (recovery / cascade) tasks.
    pub old_owner: Option<String>,
    pub new_owner: Option<String>,
    /// 刚体前移（ADR-066）的提示：规划器判这个根只动了摆放、可按 `Δ` 便宜前移时带上**整条**
    /// `TransformUnit`——锚点之外还有算 `Δ` 用的窗口基线 S（`source_start_sesno`），执行体（B6）
    /// 的重放闸（`republish_gate`）要拿它对投影回执，防「记录已在 T 再乘一次 Δ」的双重搬移。
    /// `None` = 照旧整根重算。开关关时规划器不产它，恒 `None`。执行体认它才分流，B6 之前的
    /// 执行体忽略它、行为不变。`UnitTask` 只在内存里，不入库，故无需 `serde`。
    pub transform: Option<TransformUnit>,
    /// 单元级发布（ADR-080 D9）的提示：这个根是本窗规划出来的 regen 根，`source_start_sesno` 是本窗
    /// `plan_update(S→T)` 的基线 S——执行体的幂等闸拿它对回执，生产方拿它切子计划，两处必须是同一个 S。
    /// `None` = 照旧整根重算：开关关着、规划退化、这根不是本窗产物（目录级联 / 恢复 / 目录名单来的根，
    /// 它们的回执不在本窗的 S 上，局部清单对不上），或这根是本窗某条级联（C2 / C8 / P4）的目标
    /// （`ModelUpdatePlan::unit_publish_cascade_target_roots`，GitHub #144：级联要它重算的那一件不在
    /// `plan_update` 切给它的子计划里）。与 `transform` 同时在时 **transform 优先、unit 兜底**（实施约束 7）。
    pub unit_publish: Option<UnitPublishHint>,
}

/// 单元级发布提示（ADR-080 D9）随 [`UnitTask`] 走的那一格：本窗的基线 S，外加 D10 的
/// `no_model_only`——规划器判这根这一窗只被账本去向 `no_model` 的候选碰到（`ModelUpdatePlan::
/// unit_publish_no_model_only_roots` 点了名），单元路对它切出的空子计划许只推回执；假时空子计划照旧
/// 回退整根 regen。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitPublishHint {
    pub source_start_sesno: u32,
    pub no_model_only: bool,
}

/// Derive the generation worklist of one applied DESI batch from its delivery-
/// unit rollup: every live unit with `will_generate`, deduped by root. A delivery root that is
/// absent in the post-state (`deleted > 0 && new_owner == None`) is cleanup-only: attempting to
/// regenerate it reintroduces a deleted BRAN into the staged generation worklist.
///
/// `unit_publish_base_sesno` 是计划上的 `ModelUpdatePlan::unit_publish_base_sesno`：`Some(S)` 时本窗的
/// 每个新单元都带单元级发布提示（ADR-080 D9），`None` 时一个都不带、与今天逐位相同。
/// `no_model_only_roots` 是计划上的 `unit_publish_no_model_only_roots`（`a/b`）：名单上的根提示里
/// `no_model_only = true`（D10）；基线为 `None` 时名单不看。
/// `cascade_target_roots` 是计划上的 `unit_publish_cascade_target_roots`（`a/b`，GitHub #144）：名单上的根
/// **不带**单元级提示、整根重算——级联（C2 / C8 / P4）把它拉进来的理由在它自己的子计划里看不见，带着提示
/// 执行体只会重建子计划点名的那几件。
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
        // GitHub #144：级联目标根这一格按「没有基线」算——不带单元级提示，整根重算。
        let unit_publish_base_sesno = unit_publish_base_sesno.filter(|_| {
            !cascade_target_roots
                .iter()
                .any(|root| root == &unit.root_refno)
        });
        tasks.push(UnitTask {
            dbnum,
            root_refno: unit.root_refno.clone(),
            noun: unit.noun.clone(),
            source_end_sesno: end_sesno,
            attempts: 0,
            old_owner: unit.old_owner.clone(),
            new_owner: unit.new_owner.clone(),
            // 刚体前移提示（ADR-066）：规划器把这个根判成只动了摆放时整条带上（锚点 + 基线 S），
            // 否则 None（整根重算）。
            transform: transform_units
                .iter()
                .find(|hint| hint.root_refno == unit.root_refno)
                .cloned(),
            // 单元级发布提示（ADR-080 D9）：开关开着、本窗规划没退化时规划器给出基线 S，本窗的
            // 每个新单元都带；它与 transform 提示可以同时在，执行期 transform 优先（实施约束 7）。
            // D10：规划器点名的「只被 no_model 候选碰到」的根在提示里标 `no_model_only`。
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

/// 把一个任务手里几路来的交付单元并成一张工作单：本窗的新单元、明确要重算的根
/// （目录级联名单）、级联展开出来的根、规划器排出来的根。
///
/// Dedup key is `(dbnum, root)`：同根只留一条，`source_end_sesno` 取最新；先到的那条若没有
/// 属主 / 刚体前移提示，后到的补上（本窗新单元解出来的属主与 transform 判据优先于规划器的
/// 空白）。Output order is deterministic: `(dbnum, root)` ascending.
pub fn merge_unit_worklist(units: Vec<UnitTask>) -> Vec<UnitTask> {
    let mut merged: BTreeMap<(u32, String), UnitTask> = BTreeMap::new();
    for task in units {
        match merged.get_mut(&(task.dbnum, task.root_refno.clone())) {
            Some(existing) => {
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
                if task.transform.is_some() {
                    existing.transform = task.transform;
                }
                if task.unit_publish.is_some() {
                    existing.unit_publish = task.unit_publish;
                }
            }
            None => {
                merged.insert((task.dbnum, task.root_refno.clone()), task);
            }
        }
    }
    merged.into_values().collect()
}

/// Sessions of this window that were merged AFTER the last preview scan
/// observation (pure; spec §确认与合并).
pub fn sessions_merged_after(range_sesnos: &[u32], previous_observed: i32) -> Vec<u32> {
    range_sesnos
        .iter()
        .copied()
        .filter(|&s| (s as i64) > previous_observed as i64)
        .collect()
}

/// Aggregate the final run status (pure; spec §失败与重试 最终任务状态).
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

// `ProjectExecGuard`（同项目手动执行互斥）随 ADR-011 §12 退役：合流之后执行
// 一律入队、由单 worker 串行消费，互斥是调度器的性质，守卫再无可拦之物。

/// Generate ONE delivery unit through the existing generation path (same call
/// shape as `ModelRefreshPolicy::run_owner_regen`, but per unit root so每个
/// 单元独立成败). Deliberately does NOT call any combined entry that would
/// re-trigger the legacy classified refresh (plan 阶段 4 实现约束).
pub(crate) async fn generate_unit_model(
    mgr: &AiosDBManager,
    root_refno: &str,
) -> anyhow::Result<()> {
    generate_unit_model_with_rooms(mgr, root_refno, None).await
}

/// 同 [`generate_unit_model`]，但带上**本任务**开工时冻住的那台房间计算器（一任务一台，ADR-073 D1 / D12，
/// B/T1）：批次任务里失败过的根逐根重试走这里，与同任务的批量重生成用同一台。没有任务语境给 `None`。
pub(crate) async fn generate_unit_model_with_rooms(
    mgr: &AiosDBManager,
    root_refno: &str,
    rooms: Option<Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
) -> anyhow::Result<()> {
    crate::data_interface::model_refresh::ModelRefreshPolicy::generate_roots_with_rooms(
        mgr,
        &[root_refno.to_string()],
        rooms,
    )
    .await
}

pub(crate) static GENERATION_ROOT_LOCKS: Lazy<DashMap<String, Weak<AsyncMutex<()>>>> = Lazy::new(DashMap::new);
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

/// Raw per-session change counts (spec §预览结构: 会话层保留原始变化记录).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionPreview {
    pub sesno: u32,
    pub added: u32,
    pub modified: u32,
    pub deleted: u32,
}

/// 一个纯位姿（`POS`/`ORI`）变更目标：执行阶段走 `transform` 便宜工作项
/// （`update_world_transforms`：世界变换 + 包围盒 + 空间树 + 房间归属，
/// 不重建网格、不整单重生成），因此**不出现**在交付单元 rollup 里。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransformTargetSummary {
    /// PDMS `a/b` 引用串。
    pub refno: String,
    pub noun: String,
    pub name: String,
    /// 粗层级容器（WORL/SITE/ZONE）：`true` 时执行阶段会刷新其**整棵子树**
    /// 的模型实例变换（容器自己没有生成根，但子树全部跟着动）。
    pub container: bool,
}

/// Preview for one `dbnum` batch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DbnumPreview {
    pub dbnum: u32,
    pub db_type: String,
    pub file_name: String,
    pub file_path: String,
    /// Authoritative applied watermark (unchanged by preview).
    pub applied_sesno: i32,
    /// Observed latest sesno in the file.
    pub file_latest_sesno: i32,
    /// `applied_sesno` 那个会话在 **E3D 里被写入的时刻**（RFC3339，会话页自带的
    /// 年/月/时/秒），不是我们应用它的挂钟时刻（ADR-020 第 2 项）。从未应用
    /// （`applied_sesno == 0`）或会话页读不到（文件被截断等）→ `None`，界面文案
    /// 「从未应用」。
    #[serde(default)]
    pub applied_sesno_time: Option<String>,
    /// `file_latest_sesno` 那个会话在 E3D 里被写入的时刻（RFC3339）。与
    /// `applied_sesno_time` 同一把尺子，相减直接回答「文件里还有多大时间跨度的
    /// 设计改动没被吸收」。
    #[serde(default)]
    pub file_latest_sesno_time: Option<String>,
    /// **第一条待应用保存**（窗口左端，`applied_sesno + 1`）的写入时刻（RFC3339）。
    ///
    /// 与 `applied_sesno_time` 不是同一个时刻，别混：那个是「上次应用的是哪一条」，
    /// 这个是「这批要应用的第一条」，两者之间的空档正是上次应用之后隔了多久才又存盘。
    /// 界面的保存窗口时间对取的是**窗口自身两端**（plant-ui ADR-0019 Q3），左端就是它。
    /// 阻断 / 需初始化 / 无待应用窗口时为 `None`。
    #[serde(default)]
    pub first_pending_sesno_time: Option<String>,
    /// Raw per-session counts across the pending window.
    pub sessions: Vec<SessionPreview>,
    /// Net add/modify/delete counts after merging the whole window.
    pub net_added: u32,
    pub net_modified: u32,
    pub net_deleted: u32,
    /// Net changes that will trigger model (re)generation.
    pub model_affecting: u32,
    /// Deduped delivery-unit rollup across the whole pending window
    /// (spec §预览结构: 「交付单元汇总按 refno 去重，按整个待更新范围的最终结果归类」).
    pub units: Vec<DeliveryUnitSummary>,
    /// Net changes grouped by nearest ZONE. This is reporting-only and never
    /// changes the `dbnum + sesno` execution boundary.
    #[serde(default)]
    pub zones: Vec<ZoneSummary>,
    /// Net changes grouped by nearest SITE（ADR-020 第 1 项，S2-G 预览树的顶层
    /// 语言）。与 `zones` 并存：前者是界面在用的报告口径，后者是契约兼容负担。
    /// 同样只是报告口径，永不改变 `dbnum + sesno` 执行边界。
    #[serde(default)]
    pub sites: Vec<SiteSummary>,
    /// 纯位姿变更目标（执行口径，见 [`TransformTargetSummary`]）。与
    /// `units`/`no_generation` 同源于执行计划的分区
    /// （`model_update_plan::partition_operation_impacts`），保证预览说的就是
    /// 执行要做的：位姿目标走 `Transform` 便宜路径，容器目标刷新整棵子树。
    #[serde(default)]
    pub transform_targets: Vec<TransformTargetSummary>,
    /// **Regen-class** model-affecting changes that could not resolve to any
    /// minimal delivery unit (no BRAN/HANG/… ancestor) and have no reverse
    /// referrer: counted, warned, and NOT generated. Pure-pose changes are
    /// never counted here — they ride the `Transform` path
    /// (`transform_targets`) even on ZONE/SITE containers.
    pub no_generation: u32,
    /// 这一窗会落几条**交付删除记录**（`datacenter_delete`，plan 2026-09-22 T4）：交付单元自身
    /// 被删或改位号各一条、按 `[refno, 老位号]` 去重，与执行体同一条渲染路数出来的。只是报告
    /// 口径——不改任何判定、不进 `dbnum + sesno` 执行边界；非 DESI 恒为 0。
    #[serde(default)]
    pub datacenter_delete_rows: usize,
    /// File-identity anomaly, if any (rollback/duplicate/etc.).
    pub anomaly: Option<FileAnomaly>,
    /// When `true` this `dbnum` is blocked (e.g. rollback/duplicate) and no data
    /// batch will be applied for it.
    pub blocked: bool,
    /// Confirmed execution rebuilds this file from scratch (first-import
    /// baseline). Three shapes land here (ADR-021): a file never imported, a
    /// rolled-back file (`anomaly` carries the rollback evidence; the worker
    /// wipes the dbnum before re-parsing), and a lying watermark
    /// (`applied_sesno > 0` with zero persisted rows).
    #[serde(default)]
    pub initialization_required: bool,
    /// 当前 MDB 声明了这个库，但当前项目目录里没有它的文件。
    ///
    /// 与「文件缺失」不是一回事，两者都不许合成一行：文件缺失是**登记过、
    /// 文件后来找不到了**（阻断，水位停在那儿等人处理）；这一条是**从没登记过**，
    /// 文件多半在别的项目目录里——AvevaMarineSample 的 MDB `/ALL` 声明的 29 个
    /// DESI 里有 9 个是 AvevaCatalogue 的模板与标准库（`acp7009_0001` 那一批），
    /// 而扫描按契约只走当前项目目录。它不阻断、不执行，只是让人看见范围里
    /// 有几个成员这次够不着。
    #[serde(default)]
    pub not_in_project: bool,
    /// 预览时刻的统一双水位判决；它描述现状，不预言确认执行后的结果。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_verdict: Option<String>,
    /// 预览时已经一致时的追平挂钟时刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_caught_up_at: Option<String>,
}

/// Full read-only preview of a project's pending manual update.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ManualUpdatePreview {
    pub project: String,
    /// 本期执行范围是照哪个 MDB 解的（带前导 `/`）。范围既然由 MDB 定，界面就得
    /// 说得出自己看的是哪个 MDB 的范围——服务端与客户端各有一份 `mdb_name` 配置，
    /// 不回显的话两边对不上是静默的。
    #[serde(default)]
    pub mdb: String,
    pub dbnums: Vec<DbnumPreview>,
    /// Cross-project DICT/CATA candidates hidden by explicit project priority.
    #[serde(default)]
    pub shadowed: Vec<ShadowedCandidate>,
    /// Non-fatal per-file scan issues (unreadable header, collect error, …).
    pub warnings: Vec<String>,
    /// `true` when there is nothing pending to show (no sessions, no anomalies).
    /// 「待重试的模型单元」那一格随 pending 表退了（ADR-072 D5）：模型欠账由 `/dbnums`
    /// 的双水位判决回答。
    pub up_to_date: bool,
}

/// `GET /dbnums` 的一行：登记状态 + 文件异常 + 阻断/排除/够不着标志。
#[derive(Debug, Clone, Default, Serialize)]
pub struct DbnumStatus {
    pub dbnum: u32,
    pub db_type: String,
    pub file_name: String,
    pub file_path: String,
    pub file_size: u64,
    pub file_latest_sesno: i32,
    pub applied_sesno: i32,
    pub initialized: bool,
    /// 五种文件异常之一（会话号回退 / 路径迁移 / 类型变化 / 同号重复 / 文件缺失）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anomaly: Option<FileAnomaly>,
    /// 阻断：不入队、不应用，水位不动。五种异常里只有路径迁移不阻断。
    pub blocked: bool,
    /// 排除在本期执行范围之外：类型不对，或者不在当前 MDB 声明的 DESI 名单里
    /// （ADR-0013 之后范围由 MDB 定）。与阻断不是一回事，界面上不许合成一行
    /// （QUEUE-FIELD-MAP §3）。
    pub excluded: bool,
    /// 为什么被排除（[`Exclusion::reason`] 的代号）；没被排除时是 `null`。`/dbnums` 两种形态
    /// 同一个谓词、同一套代号（2026-11-11）。
    pub excluded_reason: Option<&'static str>,
    /// 同一件事说给人听的那一句（与跳过日志、回执 `warnings` 里的是同一句）。
    pub excluded_detail: Option<String>,
    /// 当前 MDB **声明了**这个库，但当前项目目录里没有它的文件。
    ///
    /// 它与 `excluded` 恰好是相反的意思，而队列面板此前只有那两档——于是同一个库
    /// 在向导里叫「MDB 声明了它，项目目录里没有这个文件」，到队列面板会被讲成
    /// 「不在当前 MDB 声明的名单里」。判定与 `DbnumPreview.not_in_project` 同源：
    /// 在 MDB 声明的 DESI 名单里、既没登记过也没扫到。不阻断也不执行。
    #[serde(default)]
    pub not_in_project: bool,
    /// 数据水位与模型水位的统一判决。整体缺席 = 本次取数失败，见 `warnings`。
    #[serde(flatten)]
    pub model: Option<crate::data_interface::dbnum_consistency::VerdictColumns>,
    /// 写入标记（ADR-072 D1，spec §4.7）：这个库有没有一次没写完的任务。它不回答「欠什么」
    /// ——欠什么仍由两枚水位回答。整格缺失 = 这个库从没被任务写过，或上一次回退刚把标记行
    /// 删掉、下一次任务还没开工；客户端按「没有这一格」处理，不许退回 `finished` 画绿灯。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_state: Option<WriteStateColumns>,
    /// durable 侧的房间就绪承诺（ADR-073 D14，spec §4.7）：这个库的房间边整库对齐到哪一代。
    /// 它是「`e3d.room.lookup` 为什么对这个库回 `not_computed`」的唯一出处——库上没盖过那一格、
    /// 或盖的是上一代，冷重启后（进程内没有根 ACK）就只能回 `not_computed`。
    /// 整格缺失 = 非 DESI 行，或读不到水位行。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_alignment: Option<RoomAlignmentColumns>,
}

/// `/dbnums` 每行 `room_alignment` 格的形状（spec §4.7；ADR-073 D14）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomAlignmentColumns {
    /// 库上那一格（`dbnum_watermark.model_room_generation`）。`null` = 从没整库对齐过
    /// （旧行、关着开关生成的、或一路只有普通增量窗口——它们按 D14 不盖这一格）。
    pub generation: Option<String>,
    /// 此刻本进程常驻房间模型这一代。`null` = 房间体制此刻说不出代号（开关关着 / 还在装 / `Blocked`）。
    pub resident_generation: Option<String>,
    /// 两者同一代且形态落盘——为真时 `e3d.room.lookup` 对这个库的根答得出 `ready_*`，
    /// 哪怕进程内一条 ACK 都没有。判据与那一层共用一处（`query_service`）。
    pub current: bool,
    /// 库上那一格盖章之后本库有根按哪几代写过边（`dbnum_watermark.model_room_stray_generations`，ADR-073 F3 落库）：
    /// 非空 = 下一个任务欠一次房间重算（点名 / 整库），盖章即清。空时不出这一格——形状对既有读者不变。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stray_generations: Vec<String>,
}

/// `/dbnums` 每行 `write_state` 格的形状（spec §4.7 的字段表）。`dbnum` 是行主键、不重复出；
/// 库里的 `updated_at` 是写入时刻的运维痕迹，不进契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WriteStateColumns {
    /// `writing` | `finished`。
    pub status: String,
    /// 本次任务的起点 S：崩溃后回退删 `sesno > S` 的痕迹、三水位退回它。
    pub start_sesno: i32,
    /// 目标 T：回退之后按 S→T 重排。
    pub end_sesno: i32,
    /// `initialize` | `apply_window` | `model_only` | `room_only` | `reinitialize`。
    pub intent: &'static str,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl From<crate::data_interface::write_state::WriteState> for WriteStateColumns {
    fn from(state: crate::data_interface::write_state::WriteState) -> Self {
        Self {
            status: state.status,
            start_sesno: state.start_sesno,
            end_sesno: state.end_sesno,
            intent: state.intent.as_str(),
            started_at: state.started_at,
            finished_at: state.finished_at,
        }
    }
}

/// [`AiosDBManager::dbnum_statuses`] 的整体结果。
#[derive(Debug, Clone, Default, Serialize)]
pub struct DbnumStatusReport {
    pub dbnums: Vec<DbnumStatus>,
    pub warnings: Vec<String>,
}

/// 一个库被排除在本期执行范围之外的原因（`/dbnums` 的 `excluded_reason` / `excluded_detail`，spec §4.7）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exclusion {
    /// 代号，五选一：
    ///
    /// - `watch_dbnums`：监听名单（`DbOption.toml` 的 `watch_dbnums` / `serve --watch-dbnum`）没点它；
    /// - `debug_dbnum`：`--debug-dbnum` 调试限定没点它；
    /// - `not_declared_by_mdb`：当前 MDB 没声明这个设计库，`extra_element_dbnums` 补充名单里也没有；
    /// - `db_type_not_ingested`：这种库类型不参与增量摄入（登记行没有类型也落在这一档）；
    /// - `foreign_project`：别的项目的库（库号只在项目内唯一，本库按库号做键）。
    pub reason: &'static str,
    /// 说给人听的那一句：与跳过日志同一个出处（[`skip_reason`]），名单与它的来源都在里面。
    ///
    /// [`skip_reason`]: crate::data_interface::increment_manager::skip_reason
    pub detail: String,
}

/// 已知 [`in_scope_with`] 判了「不进」，说出是哪一道门。
///
/// 次序与跳过日志的唯一分发点 `increment_manager::skip_reason` 相同——监听限定 → 调试限定 → MDB 范围——
/// 所以面板上的原因与日志里的那一句不会各说各的。三道都放行还被挡，只剩 `in_scope_with` 开头那两道跨项目过滤。
pub(crate) fn exclusion_of(scope: &UpdateScope, db_type: &str, dbnum: u32) -> Exclusion {
    use crate::data_interface::increment_manager::{
        debug_scope_admits, skip_reason, watch_scope_admits,
    };
    // 监听 / 调试限定只收窄 watcher 自己扫出来的活，对按库号点名的不设限范围不生效（同 `in_scope_with`）。
    let gated = !scope.is_unrestricted();
    let reason = if gated && !watch_scope_admits(db_type, dbnum) {
        "watch_dbnums"
    } else if gated && !debug_scope_admits(db_type, dbnum) {
        "debug_dbnum"
    } else if scope.admits(db_type, dbnum) {
        "foreign_project"
    } else if matches!(db_type, "DESI" | "ISOD") {
        "not_declared_by_mdb"
    } else {
        "db_type_not_ingested"
    };
    let detail = if reason == "foreign_project" {
        format!(
            "别的项目的库，不进本库的数据域: 类型={db_type}, 编号={dbnum}\
             （库号只在项目内唯一，本库的状态层按库号做键）"
        )
    } else {
        skip_reason(scope, db_type, dbnum)
    };
    Exclusion { reason, detail }
}

