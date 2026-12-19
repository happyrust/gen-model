pub(crate) mod rebuild;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use serde_json::Value;
use tokio::sync::Notify;

pub use aios_increment::essential::{
    KnownLibrary, Observation, PARK_AFTER, STARTUP_WAIT_CAP_ENV, STARTUP_WAIT_CAP_SECS,
    StartupPoll, Verdict, blocks_health, is_essential_type, is_system_file_name,
};
pub use aios_increment::failure::{
    BackoffVerdict, BatchFailureLedger, BatchFailurePeek, DATA_BATCH_PARK_AFTER, DataBatchOutcome,
    DataFailureBooking, IdlePanicLedger, MAX_ATTEMPTS, ParkCause, ParkedVerdict,
    ReleasedBatchFailure, STALE_APPLY_WINDOW_GRACE, TaskOutcomeState, WholeLibraryRun,
    data_batch_failure_blocker, data_batch_park_after, whole_library_cap_message,
};
pub use aios_increment::phase::{
    CatalogueBlocker, CatalogueCandidate, CatalogueCascadeReport, CatalogueDependencyRefreshReport,
    CatalogueRefresh, CatalogueSelection, CatalogueWindowReport, CollapseResult, DataPhase,
    DbnumMismatch, ExtractFileName, InitializationNotReady, InitializationSnapshot,
    InitializationStatus, PhaseBlocker, PhaseCounts, SelectedFamily, StartupCoverage,
    StartupReconcile, StartupRoomBootstrap, collapse_extract_families, parse_extract_file_name,
    select_catalogue_candidates,
};
pub use aios_increment::batch_queue as queue;
pub use aios_increment::scope::{
    Origin, TRACE_PREFIX, TracePoint, WATCH_CONFIG_KEY, WATCH_SWITCH, WatchPolicy,
    parse_dbnum_list, parse_debug_dbnums, parse_watch_dbnums,
};
pub use aios_increment::stall::{FILE_PREFIX as STALL_FILE_PREFIX, StallRowContext};
pub use aios_increment::{
    AbsorbedQueuedMeta, AdoptedRow, AppliedWatermark, BatchControlPlane, BatchIntent, BatchState,
    BlockedDbnum, ControlEffect, ControlPlaneConfig, DataBatch, DataWriteGuard, DbnumIngestState,
    DiscoveredBatch, DispatchOutcome, EnqueueOutcome, Enqueued, EnqueuedBatchInfo, FrozenBatch,
    LinkGateState, ManualEnqueueOptions, ManualEnqueueReceipt, ModelRetryReleased, NodeOrigin,
    QueueRow, RegenRoot, ShadowedCandidate, TaskRowCells, initial_auto_work_armed,
    merge_catalogue_stamps, reinit_trigger,
};

use crate::runtime_exec::batch_types::{
    BatchStatus, ModelGenerationInProgress, ModelStaleAfterGeneration, ModelUnitResult,
    UnitGenStatus,
};
use crate::store_ops::task_registry::{TaskEntry, TaskRegistry, TaskState};
use crate::sul_db_link::{LinkHandle, LinkWait};

const STALL_WATCH_INTERVAL: Duration = Duration::from_secs(30);
const STALL_WARN_AFTER_SECS: i64 = 60;
const STALL_PREFIX: &str = "AIOS-QUEUE-STALL";

#[derive(Debug, Clone, Default)]
pub struct IncrementCliOverrides {
    pub watch_dbnums: Option<Vec<u32>>,
    pub debug_dbnums: Option<Vec<u32>>,
}

#[derive(Default)]
struct DeferredEffects {
    effects: Vec<ControlEffect>,
    history_entries: Vec<TaskEntry>,
    drain_finished_events: Vec<(String, Value)>,
}

/// 增量控制面的进程级宿主，负责把 `aios-increment` 的纯内存状态机接入
/// `Notify`、`LinkHandle`、`TaskRegistry` 与 SurrealDB 持久化意图。
pub struct IncrementHost {
    plane: BatchControlPlane,
    notify: Notify,
    link: LinkHandle,
    tasks: &'static TaskRegistry,
    essential_wait_cap: Duration,
    epoch_activation_lock: Mutex<()>,
    effect_order_lock: Mutex<()>,
}

/// 统一读取运行期 [`IncrementHost`] 句柄的只读引用（`AiosDBManager` / `OnDemandModelService` / `Arc<T>` 共用）。
pub trait IncrementHostRef: Sync {
    fn increment_host(&self) -> &IncrementHost;
}

impl IncrementHostRef for IncrementHost {
    fn increment_host(&self) -> &IncrementHost {
        self
    }
}

impl<T: IncrementHostRef + Send + Sync + ?Sized> IncrementHostRef for Arc<T> {
    fn increment_host(&self) -> &IncrementHost {
        (**self).increment_host()
    }
}

impl IncrementHost {
    pub fn from_runtime(
        overrides: &IncrementCliOverrides,
        link: LinkHandle,
        tasks: &'static TaskRegistry,
    ) -> Self {
        let watch_policy = match overrides.watch_dbnums.clone() {
            Some(dbnums) => WatchPolicy::from_cli(dbnums),
            None => WatchPolicy::from_config(crate::options::watch_dbnums()),
        };
        let config = ControlPlaneConfig {
            startup_autorun: crate::options::startup_autorun(),
            paused: false,
            watch_policy,
            debug_dbnums: overrides.debug_dbnums.clone().unwrap_or_default(),
        };
        Self::new(config, link, tasks)
    }

    pub fn new(
        config: ControlPlaneConfig,
        link: LinkHandle,
        tasks: &'static TaskRegistry,
    ) -> Self {
        Self {
            plane: BatchControlPlane::new(config),
            notify: Notify::new(),
            link,
            tasks,
            essential_wait_cap: env_startup_wait_cap(),
            epoch_activation_lock: Mutex::new(()),
            effect_order_lock: Mutex::new(()),
        }
    }

    pub fn for_tests() -> Self {
        Self::for_tests_with_link(LinkHandle::always_open_for_tests())
    }

    pub fn for_tests_with_link(link: LinkHandle) -> Self {
        Self::with_config_and_link(
            ControlPlaneConfig {
                startup_autorun: true,
                ..Default::default()
            },
            link,
        )
    }

    pub fn with_config_and_link(config: ControlPlaneConfig, link: LinkHandle) -> Self {
        Self::new(config, link, TaskRegistry::global())
    }

    pub fn link(&self) -> &LinkHandle {
        &self.link
    }

    pub fn tasks(&self) -> &'static TaskRegistry {
        self.tasks
    }

    pub fn epoch_activation_guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.epoch_activation_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn essential_wait_cap(&self) -> Duration {
        self.essential_wait_cap
    }

    pub fn link_wait(&self) -> Option<LinkWait> {
        self.link.wait_reason()
    }

    pub fn link_gate_state(&self) -> LinkGateState {
        match self.link.wait_reason() {
            None => LinkGateState::Open,
            Some(LinkWait::Unknown) => LinkGateState::Unknown,
            Some(wait @ LinkWait::Down { since }) => LinkGateState::Down {
                since_rfc3339: since.map(|at| at.to_rfc3339()),
                display: wait.to_string(),
            },
            Some(wait @ LinkWait::Settling { since, until }) => LinkGateState::Settling {
                since_rfc3339: since.to_rfc3339(),
                until_rfc3339: until.to_rfc3339(),
                display: wait.to_string(),
            },
        }
    }

    pub async fn wait_for_link(&self, limit: Duration) -> Option<LinkWait> {
        let _ = tokio::time::timeout(limit, self.link.until_settled()).await;
        self.link.wait_reason()
    }

    pub fn wake(&self) {
        // 单个派发循环，保留一次尚未消费的唤醒，覆盖排空到开始等待之间的入队。
        self.notify.notify_one();
    }

    pub async fn wait_for_work(&self, timeout: Duration) {
        let _ = tokio::time::timeout(timeout, async {
            if self.link.is_settled() {
                self.notify.notified().await;
            } else {
                tokio::select! {
                    () = self.notify.notified() => {}
                    () = self.link.until_settled() => {}
                }
            }
        })
        .await;
    }

    pub fn apply_effects(&self, effects: Vec<ControlEffect>) {
        let deferred = {
            let _order = self
                .effect_order_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.apply_task_effects(effects)
        };
        self.apply_non_task_effects(deferred);
    }

    fn run_ordered<T>(&self, op: impl FnOnce() -> (T, Vec<ControlEffect>)) -> T {
        let (result, deferred) = {
            let _order = self
                .effect_order_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let (result, effects) = op();
            let deferred = self.apply_task_effects(effects);
            (result, deferred)
        };
        self.apply_non_task_effects(deferred);
        result
    }

    fn apply_task_effects(&self, effects: Vec<ControlEffect>) -> DeferredEffects {
        let mut deferred = DeferredEffects::default();
        for effect in effects {
            match effect {
                ControlEffect::InsertQueuedTask {
                    task_id,
                    project,
                    dbnum,
                    db_type,
                    start_sesno,
                    start_sesno_time,
                    end_sesno,
                    end_sesno_time,
                } => {
                    self.tasks.insert_queued_batch(
                        &task_id,
                        &project,
                        dbnum,
                        &db_type,
                        start_sesno,
                        start_sesno_time,
                        end_sesno,
                        end_sesno_time,
                    );
                }
                ControlEffect::ReplaceQueuedRange {
                    task_id,
                    start_sesno,
                    start_sesno_time,
                    end_sesno,
                    end_sesno_time,
                } => {
                    self.tasks.replace_queued_range(
                        &task_id,
                        start_sesno,
                        start_sesno_time,
                        end_sesno,
                        end_sesno_time,
                    );
                }
                ControlEffect::LinkSupersession { task_id } => {
                    self.tasks.link_supersession(&task_id);
                }
                ControlEffect::SetTaskDetail { task_id, detail } => {
                    self.tasks.set_detail(&task_id, detail);
                }
                ControlEffect::MarkTaskStarted { task_id } => {
                    self.tasks.mark_started(&task_id);
                }
                ControlEffect::SetFrozenRange {
                    task_id,
                    end_sesno,
                    end_sesno_time,
                } => {
                    self.tasks
                        .set_frozen_range(&task_id, end_sesno, end_sesno_time);
                }
                ControlEffect::SetQueuedStart {
                    task_id,
                    start_sesno,
                    start_sesno_time,
                } => {
                    self.tasks
                        .set_queued_start(&task_id, start_sesno, start_sesno_time);
                }
                ControlEffect::FinishTaskSucceeded {
                    task_id,
                    result,
                    publish_event,
                } => {
                    if let Some((entry, drain_payload)) =
                        self.tasks
                            .finish_in_memory(&task_id, TaskState::Succeeded, result.clone())
                    {
                        if let Some(dbnum) = entry.dbnum {
                            rebuild::task_ended(
                                dbnum, &task_id, result.get("absorbed_by_task_id").and_then(Value::as_str),
                            );
                        }
                        deferred.history_entries.push(entry);
                        if let Some(payload) = drain_payload {
                            deferred
                                .drain_finished_events
                                .push((task_id.clone(), payload));
                        }
                    }
                    if publish_event {
                        deferred.effects.push(ControlEffect::FinishTaskSucceeded {
                            task_id,
                            result,
                            publish_event: true,
                        });
                    }
                }
                other @ (ControlEffect::WakeWorkers
                | ControlEffect::LogInfo(_)
                | ControlEffect::LogWarn(_)
                | ControlEffect::LogError(_)
                | ControlEffect::PrintLine(_)) => deferred.effects.push(other),
            }
        }
        deferred
    }

    fn apply_non_task_effects(&self, deferred: DeferredEffects) {
        for entry in &deferred.history_entries {
            self.tasks.record_finished_entry(entry);
        }
        for (task_id, payload) in deferred.drain_finished_events {
            crate::events::publish(
                crate::events::Topic::Tasks,
                "task_finished",
                Some(task_id),
                payload,
            );
        }
        for effect in deferred.effects {
            match effect {
                ControlEffect::FinishTaskSucceeded {
                    task_id,
                    result,
                    publish_event: true,
                } => {
                    crate::events::publish(
                        crate::events::Topic::Tasks,
                        "task_finished",
                        Some(task_id.clone()),
                        serde_json::json!({
                            "task_id": task_id,
                            "state": TaskState::Succeeded.as_str(),
                            "result": result,
                        }),
                    );
                }
                ControlEffect::WakeWorkers => self.wake(),
                ControlEffect::LogInfo(msg) => log::info!("{msg}"),
                ControlEffect::LogWarn(msg) => log::warn!("{msg}"),
                ControlEffect::LogError(msg) => log::error!("{msg}"),
                ControlEffect::PrintLine(line) => println!("{line}"),
                _ => {}
            }
        }
    }

    pub fn enqueue(&self, found: &DiscoveredBatch, hold: bool) -> EnqueueOutcome {
        let now = Local::now().to_rfc3339();
        self.run_ordered(|| {
            self.plane
                .enqueue(found, hold, &now, || TaskRegistry::new_task_id("db"))
        })
    }

    pub(crate) fn enqueue_recovery(&self, found: &DiscoveredBatch) -> EnqueueOutcome {
        let now = Local::now().to_rfc3339();
        self.run_ordered(|| {
            self.plane.enqueue_recovery(found, &now, || TaskRegistry::new_task_id("db"))
        })
    }

    pub(crate) fn enqueue_replacement(&self, found: &DiscoveredBatch, token: String) -> EnqueueOutcome {
        let now = Local::now().to_rfc3339();
        self.run_ordered(|| {
            self.plane.enqueue_replacement(found, token, &now, || TaskRegistry::new_task_id("db"))
        })
    }

    pub(crate) fn enqueue_remainder(&self, task_id: &str, found: &DiscoveredBatch) -> EnqueueOutcome {
        let now = Local::now().to_rfc3339();
        self.run_ordered(|| {
            self.plane.enqueue_remainder(task_id, found, &now, || TaskRegistry::new_task_id("db"))
        })
    }

    pub fn mark_startup_essential(&self, dbnum: u32) -> bool {
        let (marked, effects) = self.plane.mark_startup_essential(dbnum);
        self.apply_effects(effects);
        marked
    }

    pub fn mark_startup_room(&self, dbnum: u32) -> bool {
        let (marked, effects) = self.plane.mark_startup_room(dbnum);
        self.apply_effects(effects);
        marked
    }

    pub fn freeze_next(&self) -> Option<FrozenBatch> {
        match self.next_dispatch(true, |_| false) {
            DispatchOutcome::Frozen { job, .. } => Some(job),
            DispatchOutcome::HeadNeedsExclusive | DispatchOutcome::Idle => None,
        }
    }

    pub fn next_dispatch(
        &self,
        in_flight_empty: bool,
        is_exclusive: impl Fn(&DataBatch) -> bool,
    ) -> DispatchOutcome {
        let _activation = self.epoch_activation_guard();
        let link_state = self.link_gate_state();
        self.run_ordered(|| {
            self.plane.next_dispatch_with_model_stage(
                in_flight_empty,
                &link_state,
                is_exclusive,
                crate::options::model_incremental(),
                || TaskRegistry::new_task_id("db"),
            )
        })
    }

    pub fn retire_covered_window(&self, task_id: &str, applied: &AppliedWatermark) -> bool {
        let _activation = self.epoch_activation_guard();
        self.run_ordered(|| self.plane.retire_covered_window(task_id, applied))
    }

    pub fn record_frozen_end(
        &self,
        dbnum: u32,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    ) -> AbsorbedQueuedMeta {
        let _activation = self.epoch_activation_guard();
        self.run_ordered(|| self.plane.record_frozen_end(dbnum, end_sesno, end_sesno_time))
    }

    pub fn tag_node_origin(&self, dbnum: u32, origin: NodeOrigin) -> Option<String> {
        self.run_ordered(|| self.plane.tag_node_origin(dbnum, origin))
    }

    pub fn inherit_node_origin(&self, dbnum: u32) {
        self.run_ordered(|| ((), self.plane.inherit_node_origin(dbnum)));
    }

    pub fn resume(&self) {
        let effects = self.plane.resume();
        self.apply_effects(effects);
    }

    pub fn set_paused_in_memory(&self, paused: bool) {
        let effects = self.plane.set_paused_in_memory(paused);
        self.apply_effects(effects);
    }

    pub async fn set_paused_persistent_on(
        &self,
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
        paused: bool,
    ) -> anyhow::Result<()> {
        aios_increment::dbnum_state::set_paused_persistent_on(db, paused).await?;
        self.set_paused_in_memory(paused);
        Ok(())
    }

    pub async fn restore_persisted_pause_on(
        &self,
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    ) -> anyhow::Result<bool> {
        let paused = aios_increment::dbnum_state::restore_persisted_pause_on(db).await?;
        // 启动恢复仅同步内存暂停标志，不触发 WakeWorkers 副作用。
        let _ = self.plane.set_paused_in_memory(paused);
        Ok(paused)
    }

    pub async fn set_paused_persistent(&self, paused: bool) -> anyhow::Result<()> {
        self.set_paused_persistent_on(&aios_core::SUL_DB, paused)
            .await
    }

    pub async fn restore_persisted_pause(&self) -> anyhow::Result<bool> {
        self.restore_persisted_pause_on(&aios_core::SUL_DB).await
    }

    pub fn arm_auto_work(&self) {
        let effects = self.plane.arm_auto_work();
        self.apply_effects(effects);
    }

    pub fn panel_rows(&self) -> Vec<Value> {
        self.panel_snapshot(false).0
    }

    pub fn panel_snapshot(
        &self,
        compact: bool,
    ) -> (Vec<Value>, std::collections::BTreeMap<&'static str, Vec<u32>>) {
        let rows = self.plane.snapshot();
        let mut task_cells = HashMap::new();
        for row in &rows {
            if row.task_id.is_empty() {
                continue;
            }
            if let Some(task) = self.tasks.get(&row.task_id) {
                task_cells.insert(
                    row.task_id.clone(),
                    TaskRowCells {
                        stage: task.current_stage,
                        created_at: Some(task.created_at),
                        stage_started_at: task.stage_started_at,
                        stage_last_progress_at: task.stage_last_progress_at,
                        started_at: task.started_at,
                        data_progress: task
                            .data_progress
                            .and_then(|p| serde_json::to_value(p).ok()),
                        dependency_write_progress: task
                            .dependency_write_progress
                            .and_then(|p| serde_json::to_value(p).ok()),
                        units_done: task.units_done,
                        total_units: task.total_units,
                        units_failed: task.units_failed,
                    },
                );
            }
        }
        self.plane.panel_snapshot(&task_cells, &self.link_gate_state(), compact)
    }

    /// 合并或已覆盖的行也可能第一次从轮次 0 进入活动数据清单。
    /// 由控制面在队列锁内比较入队前后的轮次，入口只提供启动放行后的挂起状态。
    pub(crate) fn adoption_for(
        found: &DiscoveredBatch,
        outcome: &EnqueueOutcome,
        held: bool,
    ) -> Option<AdoptedRow> {
        (outcome.entered_epoch && outcome.info.epoch_id == found.epoch_id).then(|| AdoptedRow {
            dbnum: found.dbnum,
            task_id: outcome.info.task_id.clone(),
            phase: found.phase,
            held,
            from_epoch: outcome.info.epoch_id,
        })
    }

    pub fn adopt_rows(
        &self,
        epoch_id: u64,
        rows: impl IntoIterator<Item = AdoptedRow>,
    ) -> usize {
        self.plane
            .adopt_rows(epoch_id, rows.into_iter().map(|r| (r.phase, r.held)))
    }

    pub fn adopt_stale_rows_into(&self, origin: &str, epoch_id: u64) -> usize {
        let (adopted, counted) = self.plane.adopt_stale_rows(epoch_id);
        if adopted.is_empty() {
            return 0;
        }
        let listed = adopted
            .iter()
            .map(|row| {
                format!(
                    "dbnum={}({}{})",
                    row.dbnum,
                    row.phase.as_str(),
                    if row.held { "，挂起" } else { "" }
                )
            })
            .collect::<Vec<_>>()
            .join("、");
        println!(
            "[{origin}] 收养 {} 条别的发现轮排的排队行进 epoch={epoch_id}（协调器记账 {counted} 条）：{listed}——\
             不收养它们会 blocked_by_phase 到下一次周期重扫",
            adopted.len()
        );
        adopted.len()
    }

    pub async fn wait_for_data_ready(&self) {
        loop {
            if self.plane.data_ready() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    pub async fn wait_for_model_ready(&self) {
        loop {
            if self.plane.model_ready() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_startup_room_progress(
        &self,
        dbnums_done: usize,
        dbnums_failed: usize,
        roots_ready: usize,
        roots_failed: usize,
        current_dbnum: Option<u32>,
        stage: impl Into<String>,
        room_edges_written: usize,
        elapsed_ms: u128,
        rss_mib: Option<u64>,
    ) {
        self.plane.record_startup_room_progress(
            dbnums_done,
            dbnums_failed,
            roots_ready,
            roots_failed,
            current_dbnum,
            stage.into(),
            room_edges_written,
            elapsed_ms,
            rss_mib,
        );
    }

    pub fn fail_startup_rooms(&self, status: &'static str, reason: impl Into<String>) {
        self.plane.fail_startup_rooms(status, reason.into());
    }

    pub fn mark_startup_data_wait_degraded(&self, reason: impl Into<String>) {
        self.plane.mark_startup_data_wait_degraded(reason.into());
    }

    pub fn record_idle_panic(&self, reason: &str) -> u32 {
        self.plane
            .record_idle_panic(reason, &Local::now().to_rfc3339())
    }

    pub fn batch_failure_backoff(
        &self,
        dbnum: u32,
        file_latest_sesno: i32,
    ) -> Option<BackoffVerdict> {
        self.plane
            .batch_failure_backoff(dbnum, file_latest_sesno, Instant::now())
    }

    pub fn is_batch_failure_blocked_for_end(&self, dbnum: u32, file_latest_sesno: i32) -> bool {
        self.plane
            .is_batch_failure_blocked_for_end(dbnum, file_latest_sesno, Instant::now())
    }

    pub fn note_completed_apply_window(
        &self,
        dbnum: u32,
        applied_before: i32,
        applied_after: i32,
    ) {
        self.plane
            .note_completed_apply_window(dbnum, applied_before, applied_after, Instant::now());
    }

    pub fn apply_window_already_completed(
        &self,
        dbnum: u32,
        applied_before: i32,
        file_latest_sesno: i32,
    ) -> Option<i32> {
        self.plane.apply_window_already_completed(
            dbnum,
            applied_before,
            file_latest_sesno,
            Instant::now(),
        )
    }

    pub fn note_whole_library_failure(
        &self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
    ) -> WholeLibraryRun {
        self.note_whole_library_failure_with_limit(
            dbnum,
            end_sesno,
            reason,
            crate::options::model_whole_library_retry_limit(),
        )
    }

    pub fn note_whole_library_failure_with_limit(
        &self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
        limit: usize,
    ) -> WholeLibraryRun {
        self.plane.note_whole_library_failure(
            dbnum,
            end_sesno,
            reason,
            &Local::now().to_rfc3339(),
            limit,
        )
    }

    pub fn record_batch_failure(
        &self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
        cause: ParkCause,
        phase: DataPhase,
    ) -> u32 {
        let now_rfc3339 = Local::now().to_rfc3339();
        let (streak, effects) = self.plane.record_batch_failure(
            dbnum,
            end_sesno,
            reason,
            cause,
            phase,
            Instant::now(),
            &now_rfc3339,
        );
        self.apply_effects(effects);
        streak
    }

    pub fn record_failure_barrier(
        &self,
        epoch_id: u64,
        park_cause: ParkCause,
        streak: u32,
        blocker: PhaseBlocker,
    ) {
        let _activation = self.epoch_activation_guard();
        let effects = self
            .plane
            .record_failure_barrier(epoch_id, park_cause, streak, blocker);
        self.apply_effects(effects);
    }

    pub fn batch_failure_snapshot(&self) -> Option<Value> {
        self.plane.batch_failure_snapshot(Instant::now())
    }

    pub fn record_essential_sweep(
        &self,
        full: bool,
        observations: Vec<Observation>,
        unidentified: Vec<String>,
        blocked: Vec<String>,
    ) -> Vec<u32> {
        self.plane.record_essential_sweep(
            full,
            observations,
            unidentified,
            blocked,
            Instant::now(),
        )
    }

    pub fn note_essential_failed(&self, dbnum: u32, streak: u32) {
        self.plane
            .note_essential_failed(dbnum, streak, Instant::now());
    }

    pub fn take_essential_due_retry(&self) -> bool {
        self.plane.take_essential_due_retry(Instant::now())
    }

    pub fn essential_retry_wait(&self) -> Option<Duration> {
        self.plane.essential_retry_wait(Instant::now())
    }

    pub fn poll_essential_startup(&self) -> StartupPoll {
        self.poll_essential_startup_with_cap(self.essential_wait_cap)
    }

    pub fn poll_essential_startup_with_cap(&self, cap: Duration) -> StartupPoll {
        self.plane
            .poll_essential_startup(cap, Instant::now(), &Local::now().to_rfc3339())
    }

    pub fn watch_policy(&self) -> WatchPolicy {
        self.plane.watch_policy_snapshot()
    }

    // ── Watch & debug scope reads / configuration ─────────────────────────────────────────
    pub fn watch_active(&self) -> bool {
        self.plane.watch_active()
    }

    pub fn watch_admits(&self, dbnum: u32) -> bool {
        self.plane.watch_admits(dbnum)
    }

    pub fn watch_dbnums(&self) -> Vec<u32> {
        self.plane.watch_dbnums()
    }

    pub fn watch_excluded_reason(&self, dbnum: u32) -> String {
        self.plane.watch_excluded_reason(dbnum)
    }

    pub fn watch_resolved(&self) -> (Vec<u32>, Origin) {
        self.plane.watch_resolved()
    }

    pub fn set_watch_policy(&self, dbnums: Vec<u32>, origin: Origin) {
        self.plane.set_watch_policy(dbnums, origin);
    }

    pub(crate) fn watch_mode_notice(&self) -> Option<String> {
        self.plane.watch_mode_notice()
    }

    pub fn debug_dbnums(&self) -> Vec<u32> {
        self.plane.debug_dbnums()
    }

    pub fn debug_snapshot(&self, dbnum: Option<u32>, limit: usize) -> Value {
        self.plane.debug_snapshot(dbnum, limit)
    }

    pub(crate) fn debug_admits(&self, dbnum: u32) -> bool {
        self.plane.debug_admits(dbnum)
    }

    pub(crate) fn debug_excluded_reason(&self, dbnum: u32) -> String {
        self.plane.debug_excluded_reason(dbnum)
    }

    pub(crate) fn debug_mode_notice(&self) -> Option<String> {
        self.plane.debug_mode_notice()
    }

    #[cfg(test)]
    pub(crate) fn set_debug_dbnums(&self, dbnums: Vec<u32>) {
        self.plane.set_debug_dbnums(dbnums);
    }

    // ── Queue inspection, pause & ingest state ────────────────────────────────────────────
    pub fn snapshot(&self) -> Vec<QueueRow> {
        self.plane.snapshot()
    }

    pub fn is_paused(&self) -> bool {
        self.plane.is_paused()
    }

    pub fn dbnum_ingest_state(&self, dbnum: u32) -> DbnumIngestState {
        self.plane.dbnum_ingest_state(dbnum)
    }

    pub fn initialization_snapshot(&self) -> InitializationSnapshot {
        self.plane.initialization_snapshot()
    }

    pub fn is_auto_work_armed(&self) -> bool {
        self.plane.is_auto_work_armed()
    }

    pub fn open_model_phase(&self) -> bool {
        self.plane.open_model_phase()
    }

    pub fn require_model_generation(&self) -> Result<(), InitializationNotReady> {
        self.plane.require_model_generation()
    }

    pub fn essential_health(&self) -> Value {
        self.plane.essential_health()
    }

    pub fn idle_round_panic_snapshot(&self) -> Option<Value> {
        self.plane.idle_round_panic_snapshot()
    }

    pub fn whole_library_retry_snapshot(&self) -> Option<Value> {
        self.plane.whole_library_retry_snapshot()
    }

    pub fn startup_rooms_pending(&self) -> bool {
        self.plane.startup_rooms_pending()
    }

    pub(crate) fn data_ready(&self) -> bool {
        self.plane.data_ready()
    }

    pub(crate) fn is_batch_running(&self, dbnum: u32) -> bool {
        self.plane.is_batch_running(dbnum)
    }

    pub(crate) fn lift_model_retry_blockers(&self, dbnum: u32) -> usize {
        self.plane.lift_model_retry_blockers(dbnum)
    }

    pub(crate) fn running_data_dbnums(&self) -> BTreeSet<u32> {
        self.plane.running_data_dbnums()
    }

    pub(crate) fn model_generation_allowed(&self) -> bool {
        self.plane.model_generation_allowed()
    }

    pub(crate) fn node_origin_of(&self, dbnum: u32, running: bool) -> Option<NodeOrigin> {
        self.plane.node_origin_of(dbnum, running)
    }

    pub(crate) fn node_rows_wait_under_pause(&self) -> bool {
        self.plane.node_rows_wait_under_pause()
    }

    pub(crate) fn idle_panic_parked(&self) -> bool {
        self.plane.idle_panic_parked()
    }

    pub(crate) fn rescan_requested(&self) -> bool {
        self.plane.rescan_requested()
    }

    pub(crate) fn take_rescan_requested(&self) -> bool {
        self.plane.take_rescan_requested()
    }

    pub(crate) fn startup_reconcile_pending(&self) -> bool {
        self.plane.startup_reconcile_pending()
    }

    pub(crate) fn essential_startup_pending(&self) -> bool {
        self.plane.essential_startup_pending()
    }

    pub(crate) fn essential_known_at(&self, path: &Path) -> Option<KnownLibrary> {
        self.plane.essential_known_at(path)
    }

    pub(crate) fn has_queued_startup_room(&self) -> bool {
        self.plane.has_queued_startup_room()
    }

    pub(crate) fn is_queued_startup_room(&self, dbnum: u32) -> bool {
        self.plane.is_queued_startup_room(dbnum)
    }

    #[cfg(test)]
    pub(crate) fn allows_dbnum(
        &self,
        phase: DataPhase,
        epoch_id: u64,
        dbnum: Option<u32>,
    ) -> bool {
        self.plane.allows_dbnum(phase, epoch_id, dbnum)
    }

    // ── Lifecycle, phase & batch state transitions ────────────────────────────────────────
    pub fn finish(&self, dbnum: u32) {
        // 不在人工或自动扫描登记后继和更新阶段计数之间重算屏障。
        let _activation = self.epoch_activation_guard();
        self.plane.finish(dbnum);
    }

    pub fn mark_data_ready_without_manifest(&self) {
        self.plane.mark_data_ready_without_manifest();
    }

    pub fn mark_model_ready(&self) -> bool {
        self.plane.mark_model_ready()
    }

    pub fn begin_startup_rooms(&self) {
        self.plane.begin_startup_rooms();
    }

    pub fn settle_startup_rooms(&self) {
        self.plane.settle_startup_rooms();
    }

    pub(crate) fn begin_discovery(&self) -> u64 {
        self.plane.begin_discovery()
    }

    pub(crate) fn arm_phase(&self) {
        self.plane.arm_phase();
    }

    pub(crate) fn install_manifest(
        &self,
        epoch_id: u64,
        phases: impl IntoIterator<Item = DataPhase>,
        held: bool,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> bool {
        self.plane.install_manifest(epoch_id, phases, held, blockers)
    }

    pub(crate) fn set_phase_totals(
        &self,
        epoch_id: u64,
        phases: impl IntoIterator<Item = DataPhase>,
    ) {
        self.plane.set_phase_totals(epoch_id, phases);
    }

    pub(crate) fn merge_blockers(
        &self,
        epoch_id: u64,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> usize {
        self.plane.merge_blockers(epoch_id, blockers)
    }

    pub(crate) fn merge_shadowed(
        &self,
        epoch_id: u64,
        shadowed: impl IntoIterator<Item = String>,
    ) -> usize {
        self.plane.merge_shadowed(epoch_id, shadowed)
    }

    pub(crate) fn set_shadowed(&self, epoch_id: u64, shadowed: Vec<String>) {
        self.plane.set_shadowed(epoch_id, shadowed);
    }

    pub(crate) fn lift_scoped_blockers(&self, epoch_id: u64, dbnum: u32) -> usize {
        self.plane.lift_scoped_blockers(epoch_id, dbnum)
    }

    pub(crate) fn mark_phase_failed(&self, epoch_id: u64, blocker: PhaseBlocker) {
        self.plane.mark_phase_failed(epoch_id, blocker);
    }

    #[cfg(test)]
    pub(crate) fn reconcile_pending(
        &self,
        epoch_id: u64,
        pending: impl IntoIterator<Item = (DataPhase, bool)>,
    ) {
        self.plane.reconcile_pending(epoch_id, pending);
    }

    pub(crate) fn begin_data_write(&self, dbnum: u32) -> DataWriteGuard<'_> {
        self.plane.begin_data_write(dbnum)
    }

    pub(crate) fn record_frozen_source(&self, dbnum: u32, running: bool, token: String) {
        self.plane.record_frozen_source(dbnum, running, token);
    }

    pub(crate) fn clear_completed_apply_window(&self, dbnum: u32) {
        self.plane.clear_completed_apply_window(dbnum);
    }

    pub(crate) fn clear_idle_panic_streak(&self) {
        self.plane.clear_idle_panic_streak();
    }

    pub(crate) fn configure_model_bootstrap(&self, required: bool) {
        self.plane.configure_model_bootstrap(required);
    }

    pub(crate) fn begin_essential_startup(&self) {
        self.plane.begin_essential_startup();
    }

    pub(crate) fn seed_essential_known(
        &self,
        known: impl IntoIterator<Item = (String, KnownLibrary)>,
    ) {
        self.plane.seed_essential_known(known);
    }

    pub(crate) fn mark_essential_not_applicable(&self, reason: &str) {
        self.plane.mark_essential_not_applicable(reason);
    }

    pub(crate) fn note_essential_applied(&self, dbnum: u32, applied_sesno: i32) {
        self.plane.note_essential_applied(dbnum, applied_sesno);
    }

    pub(crate) fn record_essential_sweep_failure(&self, reason: String) {
        self.plane.record_essential_sweep_failure(reason);
    }

    pub(crate) fn essential_retry_lap_done(&self) {
        self.plane.essential_retry_lap_done();
    }

    pub(crate) fn begin_room_resident_gate(&self) {
        self.plane.begin_room_resident_gate();
    }

    pub(crate) fn release_room_resident_gate(&self) {
        self.plane.release_room_resident_gate();
    }

    pub(crate) fn set_startup_room_totals(&self, dbnums_total: usize, roots_total: usize) {
        self.plane.set_startup_room_totals(dbnums_total, roots_total);
    }

    pub(crate) fn begin_startup_reconcile(&self) {
        self.plane.begin_startup_reconcile();
    }

    pub(crate) fn record_startup_coverage(&self, coverage: StartupCoverage) {
        self.plane.record_startup_coverage(coverage);
    }

    pub(crate) fn settle_startup_reconcile(&self) {
        self.plane.settle_startup_reconcile();
    }

    pub(crate) fn batch_failure_parked(
        &self,
        dbnum: u32,
        file_latest_sesno: i32,
    ) -> Option<ParkedVerdict> {
        self.plane.batch_failure_parked(dbnum, file_latest_sesno)
    }

    pub(crate) fn peek_batch_failure(
        &self,
        dbnum: u32,
        file_latest_sesno: i32,
    ) -> Option<BatchFailurePeek> {
        self.plane.peek_batch_failure(dbnum, file_latest_sesno)
    }

    pub(crate) fn release_batch_failure(&self, dbnum: u32) -> Option<ReleasedBatchFailure> {
        self.plane.release_batch_failure(dbnum)
    }

    pub(crate) fn reset_batch_failure(&self, dbnum: u32) {
        self.plane.reset_batch_failure(dbnum);
    }

    pub fn debug_trace(&self, point: TracePoint, dbnum: u32, fields: impl FnOnce() -> Value) {
        if let Some(line) =
            self.plane
                .debug_trace_at(point, dbnum, &Local::now().to_rfc3339(), fields)
        {
            eprintln!("{line}");
        }
    }

    pub fn inspect_and_record_stalls(&self, directory: &Path, worker_liveness: (bool, Option<i64>)) {
        let now = Local::now();
        let now_secs = now.timestamp();
        let now_rfc3339 = now.to_rfc3339();
        let data_incremental = crate::options::data_incremental();
        let (worker_alive, worker_idle_secs) = worker_liveness;
        let rows = self.plane.snapshot();
        let mut row_contexts = HashMap::new();
        let mut seen_ids = HashSet::new();
        for row in rows.iter().filter(|r| !r.task_id.is_empty()) {
            if !seen_ids.insert(row.task_id.clone()) {
                continue;
            }
            if let Some(entry) = self.tasks.get(&row.task_id) {
                row_contexts.insert(
                    row.task_id.clone(),
                    StallRowContext {
                        created_at: Some(entry.created_at),
                    },
                );
            }
        }
        let link = self.link_gate_state();
        let records = self.plane.inspect_stalls(
            &row_contexts,
            &link,
            data_incremental,
            crate::options::model_incremental(),
            worker_alive,
            worker_idle_secs.map(|s| s.max(0) as u64),
            now_secs,
            &now_rfc3339,
        );
        for record in &records {
            emit_stall_record(directory, now, record);
        }
    }
}

impl crate::model::batch_queue::BatchQueue for IncrementHost {
    fn watch_admits(&self, dbnum: u32) -> bool {
        self.plane.watch_admits(dbnum)
    }

    fn watch_excluded_reason(&self, dbnum: u32) -> String {
        self.plane.watch_excluded_reason(dbnum)
    }

    fn watch_policy_snapshot(&self) -> WatchPolicy {
        self.plane.watch_policy_snapshot()
    }

    fn is_paused(&self) -> bool {
        self.plane.is_paused()
    }

    fn snapshot(&self) -> Vec<QueueRow> {
        self.plane.snapshot()
    }

    fn is_batch_failure_blocked_for_end(&self, dbnum: u32, file_latest_sesno: i32) -> bool {
        IncrementHost::is_batch_failure_blocked_for_end(self, dbnum, file_latest_sesno)
    }

    fn enqueue(&self, found: &DiscoveredBatch, hold: bool) -> EnqueueOutcome {
        IncrementHost::enqueue(self, found, hold)
    }
}

pub async fn run_stall_diagnostics(host: Arc<IncrementHost>) {
    let mut interval = tokio::time::interval(STALL_WATCH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    eprintln!(
        "队列停滞看门狗已启动：等待超过 {STALL_WARN_AFTER_SECS}s 的未出队任务将写入 {}",
        daily_stall_path(Local::now()).display()
    );
    loop {
        interval.tick().await;
        host.inspect_and_record_stalls(Path::new("logs"), crate::runtime_exec::task_context::worker_liveness());
    }
}

pub fn task_outcome_state(state: TaskState) -> TaskOutcomeState {
    match state {
        TaskState::Queued => TaskOutcomeState::Queued,
        TaskState::Running => TaskOutcomeState::Running,
        TaskState::Succeeded => TaskOutcomeState::Succeeded,
        TaskState::Partial => TaskOutcomeState::Partial,
        TaskState::Yielded => TaskOutcomeState::Yielded,
        TaskState::Failed => TaskOutcomeState::Failed,
    }
}

pub fn data_batch_outcome(status: Option<BatchStatus>) -> Option<DataBatchOutcome> {
    status.map(|s| match s {
        BatchStatus::Failed => DataBatchOutcome::Failed,
        BatchStatus::Applied => DataBatchOutcome::Applied,
        BatchStatus::Skipped => DataBatchOutcome::Skipped,
    })
}

pub fn batch_failure_blocks_data_phase(
    state: TaskState,
    batch_status: Option<BatchStatus>,
) -> bool {
    aios_increment::failure::batch_failure_blocks_data_phase(
        task_outcome_state(state),
        data_batch_outcome(batch_status),
    )
}

pub fn data_failure_booking(
    intent: BatchIntent,
    state: TaskState,
    batch_status: Option<BatchStatus>,
    retriable_root_failures: usize,
) -> DataFailureBooking {
    aios_increment::failure::data_failure_booking(
        intent,
        task_outcome_state(state),
        data_batch_outcome(batch_status),
        retriable_root_failures,
    )
}

pub fn capped_booking(
    booking: DataFailureBooking,
    intent: BatchIntent,
    run: Option<&WholeLibraryRun>,
) -> (DataFailureBooking, ParkCause) {
    aios_increment::failure::capped_booking(booking, intent, run)
}

pub fn retriable_root_failures(units: &[ModelUnitResult]) -> usize {
    use crate::model_domain::model_root_ledger as ledger;
    units
        .iter()
        .filter(|unit| unit.status != UnitGenStatus::Generated)
        .filter(|unit| {
            ledger::parse_root(&unit.root_refno)
                .and_then(|root| ledger::entry(unit.dbnum, root))
                .is_some_and(|entry| entry.is_chasing())
        })
        .count()
}

/// 重发同一请求有没有意义（`ScopeRootFailure::retryable`，也是账本记不记、启动续跑再不再试的判据）。
pub fn root_failure_is_retryable(increment: &IncrementHost, error: &anyhow::Error) -> bool {
    use crate::e3d_direct::direct_store::DirectStoreError;

    fn caused_by<T: std::error::Error + Send + Sync + 'static>(error: &anyhow::Error) -> bool {
        error.downcast_ref::<T>().is_some()
            || error
                .chain()
                .any(|cause| cause.downcast_ref::<T>().is_some())
    }
    caused_by::<ModelGenerationInProgress>(error)
        || caused_by::<ModelStaleAfterGeneration>(error)
        || caused_by::<InitializationNotReady>(error)
        || caused_by::<crate::model::memory_store::OverlayRejected>(error)
        || error.chain().any(|cause| {
            cause
                .to_string()
                .starts_with(crate::room::resident::RESIDENT_MODEL_UPDATING)
                || match cause.downcast_ref::<DirectStoreError>() {
                    Some(DirectStoreError::Session { .. }) => true,
                    Some(DirectStoreError::NoFileForDbnum { dbnum }) => {
                        !matches!(increment.dbnum_ingest_state(*dbnum as u32), DbnumIngestState::Settled)
                    }
                    _ => false,
                }
                || matches!(
                    cause.downcast_ref::<e3d_io::DbElementError>(),
                    Some(e3d_io::DbElementError::Open { .. })
                )
        })
}

pub fn format_batch_failure_log_message(
    dbnum: u32,
    end_sesno: i32,
    reason: &str,
    cause: ParkCause,
    streak: u32,
    park_after: u32,
    wait: Option<Duration>,
) -> String {
    aios_increment::failure::format_batch_failure_log_message(
        dbnum,
        end_sesno,
        reason,
        cause,
        streak,
        park_after,
        wait,
    )
}

fn env_startup_wait_cap() -> Duration {
    let secs = std::env::var(STARTUP_WAIT_CAP_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(STARTUP_WAIT_CAP_SECS);
    Duration::from_secs(secs)
}

fn daily_stall_path(now: DateTime<Local>) -> std::path::PathBuf {
    Path::new("logs").join(format!("{STALL_FILE_PREFIX}{}.jsonl", now.format("%Y-%m-%d")))
}

fn emit_stall_record(directory: &Path, now: DateTime<Local>, record: &Value) {
    eprintln!("{STALL_PREFIX} {record}");
    let path = directory.join(format!("{STALL_FILE_PREFIX}{}.jsonl", now.format("%Y-%m-%d")));
    if let Err(error) = append_json_line(&path, record) {
        eprintln!("{STALL_PREFIX} 写入离线诊断文件 {} 失败: {error}", path.display());
    }
}

fn append_json_line(path: &Path, record: &Value) -> std::io::Result<()> {
    static ONE_WRITER: Mutex<()> = Mutex::new(());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut line = record.to_string();
    line.push('\n');
    let _one_writer = ONE_WRITER.lock().unwrap_or_else(PoisonError::into_inner);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn an_early_worker_wake_is_retained_and_repeated_wakes_coalesce() {
        let host = IncrementHost::new(
            ControlPlaneConfig::default(),
            LinkHandle::always_open_for_tests(),
            Box::leak(Box::new(TaskRegistry::default())),
        );
        host.wake();
        host.apply_effects(vec![ControlEffect::WakeWorkers]);
        let wait = || tokio::time::timeout(
            Duration::from_millis(100), host.wait_for_work(Duration::from_secs(30)),
        );
        assert!(wait().await.is_ok());
        assert!(wait().await.is_err(), "重复通知只保留一张票");
    }

    #[test]
    fn offline_record_is_one_reopenable_json_line() {
        let dir = std::env::temp_dir().join(format!(
            "aios-queue-stall-test-{}-{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let path = dir.join("queue.jsonl");
        let record = json!({"task_id": "db-1", "reason": "queue_paused"});
        append_json_line(&path, &record).expect("append diagnostic");
        let body = fs::read_to_string(&path).expect("reopen diagnostic");
        let parsed: Value = serde_json::from_str(body.trim()).expect("valid json line");
        assert_eq!(parsed, record);
        fs::remove_dir_all(dir).expect("remove fixture");
    }

    #[test]
    fn host_record_frozen_end_absorbs_queued_metadata_and_syncs_task_registry() {
        let registry: &'static TaskRegistry = Box::leak(Box::new(TaskRegistry::default()));
        let host = IncrementHost::new(
            ControlPlaneConfig {
                startup_autorun: true,
                ..Default::default()
            },
            LinkHandle::always_open_for_tests(),
            registry,
        );
        let first = DiscoveredBatch {
            project: "P".into(),
            dbnum: 8000,
            db_type: "DESI".into(),
            phase: DataPhase::Design,
            epoch_id: 0,
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: None,
            path: std::path::PathBuf::from("D:/proj/ams8000_0001"),
            file_name: "ams8000_0001".into(),
            applied_sesno: 725,
            file_latest_sesno: 727,
            previous_observed_sesno: 725,
            first_pending_sesno_time: None,
            file_latest_sesno_time: None,
            reinit_requested: false,
            regen_roots: Vec::new(),
            catalogue_stamps: Default::default(),
        };
        let _ = host.enqueue(&first, false);
        let mut running = host.freeze_next().expect("running batch");

        let second = DiscoveredBatch {
            applied_sesno: 725,
            file_latest_sesno: 728,
            regen_roots: vec![RegenRoot {
                refno: "24384/24776".into(),
                noun: "EQUI".into(),
            }],
            catalogue_stamps: [(5052, 192)].into_iter().collect(),
            ..first
        };
        let queued = host.enqueue(&second, false);
        let _ = host.tag_node_origin(
            8000,
            NodeOrigin {
                refno: "24384/24776".into(),
                requested_at: "2026-12-07T16:00:00+08:00".into(),
                prerequisites: Vec::new(),
            },
        );

        let absorbed = host.record_frozen_end(8000, 730, None);
        running.apply_frozen_end(730, &absorbed);

        assert_eq!(running.end_sesno, 730);
        assert_eq!(
            running.regen_roots,
            vec![RegenRoot {
                refno: "24384/24776".into(),
                noun: "EQUI".into(),
            }]
        );
        assert_eq!(
            running.catalogue_stamps,
            std::collections::BTreeMap::from([(5052, 192)])
        );

        let queued_entry = registry.get(&queued.info.task_id).expect("absorbed task");
        assert_eq!(queued_entry.state, TaskState::Succeeded);
        assert_eq!(
            queued_entry
                .result
                .as_ref()
                .and_then(|value| value.get("status")),
            Some(&json!("absorbed_by_running"))
        );

        assert_eq!(
            queued_entry.result.as_ref().unwrap()["absorbed_by_task_id"],
            running.task_id
        );
        let running_entry = registry.get(&running.task_id).expect("running task");
        let detail = running_entry.detail.expect("running detail");
        assert_eq!(detail["frozen_target_sesno"], 730);
        assert_eq!(detail["origin"]["refno"], "24384/24776");
    }

    #[test]
    fn host_multithread_concurrent_coalescing_and_registry_stress() {
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

        const PRODUCER_THREADS: usize = 8;
        const DBS_PER_PRODUCER: usize = 4;
        const DB_COUNT: usize = PRODUCER_THREADS * DBS_PER_PRODUCER;
        const SESSIONS_PER_DB: i32 = 150;
        const BASE_DB: u32 = 90000;

        let started = Instant::now();
        let registry: &'static TaskRegistry = Box::leak(Box::new(TaskRegistry::default()));
        let host = Arc::new(IncrementHost::new(
            ControlPlaneConfig {
                startup_autorun: true,
                ..Default::default()
            },
            LinkHandle::always_open_for_tests(),
            registry,
        ));
        host.mark_data_ready_without_manifest();

        let enqueued_max: Arc<Vec<AtomicI32>> =
            Arc::new((0..DB_COUNT).map(|_| AtomicI32::new(0)).collect());
        let completed_max: Arc<Vec<AtomicI32>> =
            Arc::new((0..DB_COUNT).map(|_| AtomicI32::new(0)).collect());
        let seen_roots: Arc<Mutex<Vec<BTreeSet<String>>>> =
            Arc::new(Mutex::new(vec![BTreeSet::new(); DB_COUNT]));
        let seen_stamps: Arc<Mutex<Vec<std::collections::BTreeMap<u32, u32>>>> =
            Arc::new(Mutex::new(vec![std::collections::BTreeMap::new(); DB_COUNT]));
        let dispatched_count = Arc::new(AtomicUsize::new(0));
        let absorbed_events = Arc::new(AtomicUsize::new(0));
        let producers_done = Arc::new(AtomicBool::new(false));
        let workers_done = Arc::new(AtomicBool::new(false));

        let mut producer_handles = Vec::with_capacity(PRODUCER_THREADS);
        for p in 0..PRODUCER_THREADS {
            let host = Arc::clone(&host);
            let enqueued_max = Arc::clone(&enqueued_max);
            producer_handles.push(std::thread::spawn(move || {
                for sesno in 1..=SESSIONS_PER_DB {
                    for k in 0..DBS_PER_PRODUCER {
                        let idx = p * DBS_PER_PRODUCER + k;
                        let dbnum = BASE_DB + idx as u32;
                        let mut found = DiscoveredBatch {
                            project: "StressHost".into(),
                            dbnum,
                            db_type: "DESI".into(),
                            phase: DataPhase::Design,
                            epoch_id: 0,
                            intent: BatchIntent::ApplyWindow,
                            model_start_sesno: None,
                            path: std::path::PathBuf::from(format!("StressHost/ams{dbnum}_0001")),
                            file_name: format!("ams{dbnum}_0001"),
                            applied_sesno: 0,
                            file_latest_sesno: sesno,
                            previous_observed_sesno: sesno - 1,
                            first_pending_sesno_time: None,
                            file_latest_sesno_time: None,
                            reinit_requested: false,
                            regen_roots: Vec::new(),
                            catalogue_stamps: Default::default(),
                        };
                        if sesno % 30 == 0 {
                            found.regen_roots.push(RegenRoot {
                                refno: format!("24384/{dbnum}_{sesno}"),
                                noun: "EQUI".into(),
                            });
                        }
                        if sesno % 50 == 0 {
                            found.catalogue_stamps.insert(5052, (sesno as u32) + dbnum);
                        }
                        let _ = host.enqueue(&found, false);
                        enqueued_max[idx].fetch_max(sesno, Ordering::AcqRel);
                    }
                    std::thread::yield_now();
                }
            }));
        }

        let mut worker_handles = Vec::with_capacity(4);
        for _ in 0..4 {
            let host = Arc::clone(&host);
            let enqueued_max = Arc::clone(&enqueued_max);
            let completed_max = Arc::clone(&completed_max);
            let seen_roots = Arc::clone(&seen_roots);
            let seen_stamps = Arc::clone(&seen_stamps);
            let dispatched_count = Arc::clone(&dispatched_count);
            let absorbed_events = Arc::clone(&absorbed_events);
            let producers_done = Arc::clone(&producers_done);
            worker_handles.push(std::thread::spawn(move || loop {
                if let Some(mut job) = host.freeze_next() {
                    dispatched_count.fetch_add(1, Ordering::Relaxed);
                    let idx = (job.dbnum - BASE_DB) as usize;
                    std::thread::yield_now();
                    let target_end = enqueued_max[idx]
                        .load(Ordering::Acquire)
                        .max(job.end_sesno);
                    let absorbed = host.record_frozen_end(job.dbnum, target_end, None);
                    if !absorbed.is_empty() {
                        absorbed_events.fetch_add(1, Ordering::Relaxed);
                    }
                    job.apply_frozen_end(target_end, &absorbed);
                    {
                        let mut roots_guard = seen_roots.lock().unwrap();
                        for r in &job.regen_roots {
                            roots_guard[idx].insert(r.refno.clone());
                        }
                    }
                    {
                        let mut stamps_guard = seen_stamps.lock().unwrap();
                        for (&c_db, &c_ses) in &job.catalogue_stamps {
                            let entry = stamps_guard[idx].entry(c_db).or_insert(0);
                            *entry = (*entry).max(c_ses);
                        }
                    }
                    let entry = registry.get(&job.task_id).expect("dispatched task in registry");
                    let detail = entry.detail.expect("dispatched task detail");
                    assert_eq!(detail["frozen_target_sesno"], job.end_sesno);
                    completed_max[idx].fetch_max(job.end_sesno, Ordering::AcqRel);
                    host.finish(job.dbnum);
                } else if producers_done.load(Ordering::Acquire)
                    && host.snapshot().is_empty()
                {
                    break;
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }));
        }

        let mut observer_handles = Vec::with_capacity(2);
        for _ in 0..2 {
            let host = Arc::clone(&host);
            let workers_done = Arc::clone(&workers_done);
            observer_handles.push(std::thread::spawn(move || {
                while !workers_done.load(Ordering::Acquire) {
                    let rows = host.panel_rows();
                    let snap = host.snapshot();
                    assert!(rows.len() <= DB_COUNT * 2);
                    assert!(snap.len() <= DB_COUNT * 2);
                    std::thread::yield_now();
                }
            }));
        }

        for h in producer_handles {
            h.join().expect("producer thread panicked");
        }
        producers_done.store(true, Ordering::Release);
        for h in worker_handles {
            h.join().expect("worker thread panicked");
        }
        workers_done.store(true, Ordering::Release);
        for h in observer_handles {
            h.join().expect("observer thread panicked");
        }

        assert!(host.snapshot().is_empty(), "all host batches must drain");
        let roots_guard = seen_roots.lock().unwrap();
        let stamps_guard = seen_stamps.lock().unwrap();
        for idx in 0..DB_COUNT {
            let dbnum = BASE_DB + idx as u32;
            assert_eq!(
                completed_max[idx].load(Ordering::Acquire),
                SESSIONS_PER_DB,
                "dbnum {dbnum} did not reach final sesno"
            );
            for ses in [30, 60, 90, 120, 150] {
                let expected = format!("24384/{dbnum}_{ses}");
                assert!(
                    roots_guard[idx].contains(&expected),
                    "dbnum {dbnum} lost root {expected} under concurrent coalescing"
                );
            }
            assert_eq!(
                stamps_guard[idx].get(&5052).copied(),
                Some(150 + dbnum),
                "dbnum {dbnum} lost latest catalogue stamp"
            );
        }

        println!(
            "[host_multithread_concurrent_coalescing_and_registry_stress] enqueued=4800 dispatched={} absorbed={} elapsed_ms={}",
            dispatched_count.load(Ordering::Relaxed),
            absorbed_events.load(Ordering::Relaxed),
            started.elapsed().as_millis()
        );
    }
    /// 停滞看门狗每一拍都要问批处理工人此刻的死活。写死一个值，工人死了它也报活着，「工人不在」那一类停滞就再也报不出来
    /// （拆原数据接口层的第一波把它写死成了 `(true, Some(0))`，2026-12-08 审核时发现）。
    #[test]
    fn the_stall_watchdog_asks_for_the_worker_liveness_on_every_tick() {
        let source = include_str!("increment_host.rs");
        let body = source
            .split_once("pub async fn run_stall_diagnostics(")
            .expect("watchdog loop")
            .1
            .split_once("\n}\n")
            .expect("watchdog loop ends")
            .0;
        let tick = body.find("interval.tick().await;").expect("one tick per round");
        let asked = body
            .find("crate::runtime_exec::task_context::worker_liveness()")
            .expect("the watchdog must read the live worker state, not a constant");
        assert!(tick < asked, "asked inside the loop, after each tick: {body}");
        assert!(!body.contains("(true, Some(0))"), "{body}");
    }
}
