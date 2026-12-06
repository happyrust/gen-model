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
    AdoptedRow, AppliedWatermark, BatchControlPlane, BatchIntent, BatchState, BlockedDbnum,
    ControlEffect, ControlPlaneConfig, DataBatch, DataWriteGuard, DbnumIngestState,
    DiscoveredBatch, DispatchOutcome, EnqueueOutcome, Enqueued, EnqueuedBatchInfo, FrozenBatch,
    LinkGateState, ManualEnqueueOptions, ManualEnqueueReceipt, ModelRetryReleased, NodeOrigin,
    QueueRow, RegenRoot, ShadowedCandidate, TaskRowCells, initial_auto_work_armed,
    merge_catalogue_stamps, reinit_trigger,
};

use crate::data_interface::manual_update::{BatchStatus, ModelUnitResult, UnitGenStatus};
use crate::data_interface::task_registry::{TaskRegistry, TaskState};
use crate::sul_db_link::{LinkHandle, LinkWait};

const STALL_WATCH_INTERVAL: Duration = Duration::from_secs(30);
const STALL_WARN_AFTER_SECS: i64 = 60;
const STALL_PREFIX: &str = "AIOS-QUEUE-STALL";

#[derive(Debug, Clone, Default)]
pub struct IncrementCliOverrides {
    pub watch_dbnums: Option<Vec<u32>>,
    pub debug_dbnums: Option<Vec<u32>>,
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

    pub fn plane(&self) -> &BatchControlPlane {
        &self.plane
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
        self.notify.notify_waiters();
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
                    self.tasks
                        .finish(&task_id, TaskState::Succeeded, result.clone());
                    if publish_event {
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
                }
                ControlEffect::WakeWorkers => self.notify.notify_waiters(),
                ControlEffect::LogInfo(msg) => log::info!("{msg}"),
                ControlEffect::LogWarn(msg) => log::warn!("{msg}"),
                ControlEffect::LogError(msg) => log::error!("{msg}"),
                ControlEffect::PrintLine(line) => println!("{line}"),
            }
        }
    }

    pub fn enqueue(&self, found: &DiscoveredBatch, hold: bool) -> EnqueueOutcome {
        let now = Local::now().to_rfc3339();
        let (outcome, effects) =
            self.plane
                .enqueue(found, hold, &now, || TaskRegistry::new_task_id("db"));
        self.apply_effects(effects);
        outcome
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

    pub fn has_queued_startup_room(&self) -> bool {
        self.plane.has_queued_startup_room()
    }

    pub fn is_queued_startup_room(&self, dbnum: u32) -> bool {
        self.plane.is_queued_startup_room(dbnum)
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
        let (outcome, effects) =
            self.plane
                .next_dispatch(in_flight_empty, &self.link_gate_state(), is_exclusive);
        self.apply_effects(effects);
        outcome
    }

    pub fn retire_covered_window(&self, task_id: &str, applied: &AppliedWatermark) -> bool {
        let (retired, effects) = self.plane.retire_covered_window(task_id, applied);
        self.apply_effects(effects);
        retired
    }

    pub fn finish(&self, dbnum: u32) {
        self.plane.finish(dbnum);
    }

    pub fn record_frozen_end(&self, dbnum: u32, end_sesno: i32, end_sesno_time: Option<String>) {
        let effects = self.plane.record_frozen_end(dbnum, end_sesno, end_sesno_time);
        self.apply_effects(effects);
    }

    pub fn record_frozen_source(&self, dbnum: u32, running: bool, token: String) {
        self.plane.record_frozen_source(dbnum, running, token);
    }

    pub fn tag_node_origin(&self, dbnum: u32, origin: NodeOrigin) -> Option<String> {
        let (task_id, effects) = self.plane.tag_node_origin(dbnum, origin);
        self.apply_effects(effects);
        task_id
    }

    pub fn inherit_node_origin(&self, dbnum: u32) {
        let effects = self.plane.inherit_node_origin(dbnum);
        self.apply_effects(effects);
    }

    pub fn node_origin_of(&self, dbnum: u32, running: bool) -> Option<NodeOrigin> {
        self.plane.node_origin_of(dbnum, running)
    }

    pub fn node_rows_wait_under_pause(&self) -> bool {
        self.plane.node_rows_wait_under_pause()
    }

    pub fn pause(&self) {
        self.plane.pause();
    }

    pub fn resume(&self) {
        let effects = self.plane.resume();
        self.apply_effects(effects);
    }

    pub fn set_paused_in_memory(&self, paused: bool) {
        let effects = self.plane.set_paused_in_memory(paused);
        self.apply_effects(effects);
    }

    pub fn is_paused(&self) -> bool {
        self.plane.is_paused()
    }

    pub async fn set_paused_persistent(&self, paused: bool) -> anyhow::Result<()> {
        aios_core::SUL_DB
            .query(format!(
                "UPSERT queue_control:main SET paused = {paused}, updated_at = time::now();"
            ))
            .await
            .map_err(|e| anyhow::anyhow!("持久化队列暂停标志失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("持久化队列暂停标志语句失败: {e}"))?;
        self.set_paused_in_memory(paused);
        Ok(())
    }

    pub async fn restore_persisted_pause(&self) -> anyhow::Result<bool> {
        let mut response = aios_core::SUL_DB
            .query("SELECT VALUE paused FROM queue_control:main;")
            .await
            .map_err(|e| anyhow::anyhow!("读取队列暂停标志失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("读取队列暂停标志语句失败: {e}"))?;
        let stored: Vec<bool> = response
            .take(0)
            .map_err(|e| anyhow::anyhow!("解码队列暂停标志失败: {e}"))?;
        let paused = stored.first().copied().unwrap_or(false);
        self.plane.set_paused_in_memory(paused);
        Ok(paused)
    }

    pub fn is_auto_work_armed(&self) -> bool {
        self.plane.is_auto_work_armed()
    }

    pub fn set_auto_work_armed(&self, armed: bool) {
        self.plane.set_auto_work_armed(armed);
    }

    pub fn arm_auto_work(&self) {
        let effects = self.plane.arm_auto_work();
        self.apply_effects(effects);
    }

    pub fn begin_data_write(&self, dbnum: u32) -> DataWriteGuard<'_> {
        self.plane.begin_data_write(dbnum)
    }

    pub fn data_writing_dbnums(&self) -> Vec<u32> {
        self.plane.data_writing_dbnums()
    }

    pub fn running_data_dbnums(&self) -> BTreeSet<u32> {
        self.plane.running_data_dbnums()
    }

    pub fn snapshot(&self) -> Vec<QueueRow> {
        self.plane.snapshot()
    }

    pub fn panel_rows(&self) -> Vec<Value> {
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
        self.plane.panel_rows(&task_cells, &self.link_gate_state())
    }

    pub fn dbnum_ingest_state(&self, dbnum: u32) -> DbnumIngestState {
        self.plane.dbnum_ingest_state(dbnum)
    }

    pub fn adopt_stale_rows(&self, epoch_id: u64) -> (Vec<AdoptedRow>, usize) {
        self.plane.adopt_stale_rows(epoch_id)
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

    pub fn begin_discovery(&self) -> u64 {
        self.plane.begin_discovery()
    }

    pub fn install_manifest(
        &self,
        epoch_id: u64,
        phases: impl IntoIterator<Item = DataPhase>,
        held: bool,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> bool {
        self.plane.install_manifest(epoch_id, phases, held, blockers)
    }

    pub fn arm_phase(&self) {
        self.plane.arm_phase();
    }

    pub fn allows_phase(&self, phase: DataPhase, epoch_id: u64) -> bool {
        self.plane.allows_phase(phase, epoch_id)
    }

    pub fn allows_dbnum(&self, phase: DataPhase, epoch_id: u64, dbnum: Option<u32>) -> bool {
        self.plane.allows_dbnum(phase, epoch_id, dbnum)
    }

    pub fn reconcile_pending(
        &self,
        epoch_id: u64,
        pending: impl IntoIterator<Item = (DataPhase, bool)>,
    ) {
        self.plane.reconcile_pending(epoch_id, pending);
    }

    pub fn take_rescan_requested(&self) -> bool {
        self.plane.take_rescan_requested()
    }

    pub fn rescan_requested(&self) -> bool {
        self.plane.rescan_requested()
    }

    pub fn mark_phase_failed(&self, epoch_id: u64, blocker: PhaseBlocker) {
        self.plane.mark_phase_failed(epoch_id, blocker);
    }

    pub fn set_shadowed(&self, epoch_id: u64, shadowed: Vec<String>) {
        self.plane.set_shadowed(epoch_id, shadowed);
    }

    pub fn merge_blockers(
        &self,
        epoch_id: u64,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> usize {
        self.plane.merge_blockers(epoch_id, blockers)
    }

    pub fn merge_shadowed(
        &self,
        epoch_id: u64,
        shadowed: impl IntoIterator<Item = String>,
    ) -> usize {
        self.plane.merge_shadowed(epoch_id, shadowed)
    }

    pub fn set_phase_totals(&self, epoch_id: u64, phases: impl IntoIterator<Item = DataPhase>) {
        self.plane.set_phase_totals(epoch_id, phases);
    }

    pub fn lift_scoped_blockers(&self, epoch_id: u64, dbnum: u32) -> usize {
        self.plane.lift_scoped_blockers(epoch_id, dbnum)
    }

    pub fn data_ready(&self) -> bool {
        self.plane.data_ready()
    }

    pub fn model_ready(&self) -> bool {
        self.plane.model_ready()
    }

    pub fn configure_model_bootstrap(&self, required: bool) {
        self.plane.configure_model_bootstrap(required);
    }

    pub fn mark_data_ready_without_manifest(&self) {
        self.plane.mark_data_ready_without_manifest();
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

    pub fn open_model_phase(&self) -> bool {
        self.plane.open_model_phase()
    }

    pub fn begin_full_model(&self) -> bool {
        self.plane.begin_full_model()
    }

    pub fn end_full_model(&self) {
        self.plane.end_full_model();
    }

    pub fn model_generation_allowed(&self) -> bool {
        self.plane.model_generation_allowed()
    }

    pub fn postprocess_allowed(&self) -> bool {
        self.plane.postprocess_allowed()
    }

    pub fn require_model_generation(&self) -> Result<(), InitializationNotReady> {
        self.plane.require_model_generation()
    }

    pub fn require_postprocess(&self) -> Result<(), InitializationNotReady> {
        self.plane.require_postprocess()
    }

    pub fn mark_model_running(&self) -> bool {
        self.plane.mark_model_running()
    }

    pub fn mark_model_ready(&self) -> bool {
        self.plane.mark_model_ready()
    }

    pub fn begin_startup_reconcile(&self) {
        self.plane.begin_startup_reconcile();
    }

    pub fn record_startup_coverage(&self, coverage: StartupCoverage) {
        self.plane.record_startup_coverage(coverage);
    }

    pub fn settle_startup_reconcile(&self) {
        self.plane.settle_startup_reconcile();
    }

    pub fn startup_reconcile_pending(&self) -> bool {
        self.plane.startup_reconcile_pending()
    }

    pub fn begin_startup_rooms(&self) {
        self.plane.begin_startup_rooms();
    }

    pub fn set_startup_room_totals(&self, dbnums_total: usize, roots_total: usize) {
        self.plane.set_startup_room_totals(dbnums_total, roots_total);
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

    pub fn observe_startup_room_transaction_bytes(&self, bytes: usize) {
        self.plane.observe_startup_room_transaction_bytes(bytes);
    }

    pub fn settle_startup_rooms(&self) {
        self.plane.settle_startup_rooms();
    }

    pub fn begin_room_resident_gate(&self) {
        self.plane.begin_room_resident_gate();
    }

    pub fn release_room_resident_gate(&self) {
        self.plane.release_room_resident_gate();
    }

    pub fn startup_rooms_pending(&self) -> bool {
        self.plane.startup_rooms_pending()
    }

    pub fn mark_startup_data_wait_degraded(&self, reason: impl Into<String>) {
        self.plane.mark_startup_data_wait_degraded(reason.into());
    }

    pub fn initialization_snapshot(&self) -> InitializationSnapshot {
        self.plane.initialization_snapshot()
    }

    pub fn record_idle_panic(&self, reason: &str) -> u32 {
        self.plane
            .record_idle_panic(reason, &Local::now().to_rfc3339())
    }

    pub fn clear_idle_panic_streak(&self) {
        self.plane.clear_idle_panic_streak();
    }

    pub fn idle_panic_parked(&self) -> bool {
        self.plane.idle_panic_parked()
    }

    pub fn idle_round_panic_snapshot(&self) -> Option<Value> {
        self.plane.idle_round_panic_snapshot()
    }

    pub fn batch_failure_parked(&self, dbnum: u32, file_latest_sesno: i32) -> Option<ParkedVerdict> {
        self.plane.batch_failure_parked(dbnum, file_latest_sesno)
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

    pub fn peek_batch_failure(
        &self,
        dbnum: u32,
        file_latest_sesno: i32,
    ) -> Option<BatchFailurePeek> {
        self.plane.peek_batch_failure(dbnum, file_latest_sesno)
    }

    pub fn reset_batch_failure(&self, dbnum: u32) {
        self.plane.reset_batch_failure(dbnum);
    }

    pub fn release_batch_failure(&self, dbnum: u32) -> Option<ReleasedBatchFailure> {
        self.plane.release_batch_failure(dbnum)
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

    pub fn clear_completed_apply_window(&self, dbnum: u32) {
        self.plane.clear_completed_apply_window(dbnum);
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

    pub fn whole_library_retry_snapshot(&self) -> Option<Value> {
        self.plane.whole_library_retry_snapshot()
    }

    pub fn begin_essential_startup(&self) {
        self.plane.begin_essential_startup();
    }

    pub fn mark_essential_not_applicable(&self, reason: &str) {
        self.plane.mark_essential_not_applicable(reason);
    }

    pub fn essential_startup_pending(&self) -> bool {
        self.plane.essential_startup_pending()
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

    pub fn record_essential_sweep_failure(&self, reason: String) {
        self.plane.record_essential_sweep_failure(reason);
    }

    pub fn seed_essential_known(&self, known: impl IntoIterator<Item = (String, KnownLibrary)>) {
        self.plane.seed_essential_known(known);
    }

    pub fn essential_known_at(&self, path: &Path) -> Option<KnownLibrary> {
        self.plane.essential_known_at(path)
    }

    pub fn note_essential_failed(&self, dbnum: u32, streak: u32) {
        self.plane
            .note_essential_failed(dbnum, streak, Instant::now());
    }

    pub fn take_essential_due_retry(&self) -> bool {
        self.plane.take_essential_due_retry(Instant::now())
    }

    pub fn essential_retry_lap_done(&self) {
        self.plane.essential_retry_lap_done();
    }

    pub fn essential_retry_wait(&self) -> Option<Duration> {
        self.plane.essential_retry_wait(Instant::now())
    }

    pub fn note_essential_applied(&self, dbnum: u32, applied_sesno: i32) {
        self.plane.note_essential_applied(dbnum, applied_sesno);
    }

    pub fn poll_essential_startup(&self) -> StartupPoll {
        self.poll_essential_startup_with_cap(self.essential_wait_cap)
    }

    pub fn poll_essential_startup_with_cap(&self, cap: Duration) -> StartupPoll {
        self.plane
            .poll_essential_startup(cap, Instant::now(), &Local::now().to_rfc3339())
    }

    pub fn essential_health(&self) -> Value {
        self.plane.essential_health()
    }

    pub fn set_watch_cli_dbnums(&self, dbnums: Vec<u32>) {
        self.plane.set_watch_cli_dbnums(dbnums);
    }

    pub fn set_watch_policy(&self, dbnums: Vec<u32>, origin: Origin) {
        self.plane.set_watch_policy(dbnums, origin);
    }

    pub fn watch_resolved(&self) -> (Vec<u32>, Origin) {
        self.plane.watch_resolved()
    }

    pub fn watch_dbnums(&self) -> Vec<u32> {
        self.plane.watch_dbnums()
    }

    pub fn watch_active(&self) -> bool {
        self.plane.watch_active()
    }

    pub fn watch_admits(&self, dbnum: u32) -> bool {
        self.plane.watch_admits(dbnum)
    }

    pub fn watch_excluded_reason(&self, dbnum: u32) -> String {
        self.plane.watch_excluded_reason(dbnum)
    }

    pub fn watch_mode_notice(&self) -> Option<String> {
        self.plane.watch_mode_notice()
    }

    pub fn watch_policy(&self) -> WatchPolicy {
        self.plane.watch_policy_snapshot()
    }

    pub fn set_debug_dbnums(&self, dbnums: Vec<u32>) {
        self.plane.set_debug_dbnums(dbnums);
    }

    pub fn debug_dbnums(&self) -> Vec<u32> {
        self.plane.debug_dbnums()
    }

    pub fn debug_active(&self) -> bool {
        self.plane.debug_active()
    }

    pub fn debug_admits(&self, dbnum: u32) -> bool {
        self.plane.debug_admits(dbnum)
    }

    pub fn debug_excluded_reason(&self, dbnum: u32) -> String {
        self.plane.debug_excluded_reason(dbnum)
    }

    pub fn debug_mode_notice(&self) -> Option<String> {
        self.plane.debug_mode_notice()
    }

    pub fn debug_trace(&self, point: TracePoint, dbnum: u32, fields: impl FnOnce() -> Value) {
        if let Some(line) =
            self.plane
                .debug_trace_at(point, dbnum, &Local::now().to_rfc3339(), fields)
        {
            eprintln!("{line}");
        }
    }

    pub fn debug_snapshot(&self, dbnum: Option<u32>, limit: usize) -> Value {
        self.plane.debug_snapshot(dbnum, limit)
    }

    pub fn inspect_and_record_stalls(&self, directory: &Path) {
        let now = Local::now();
        let now_secs = now.timestamp();
        let now_rfc3339 = now.to_rfc3339();
        let data_incremental = crate::options::data_incremental();
        let (worker_alive, worker_idle_secs) = crate::data_interface::batch_worker::worker_liveness();
        let rows = self.plane.snapshot();
        let mut row_contexts = HashMap::new();
        let mut seen_ids = HashSet::new();
        for row in rows.iter().filter(|r| !r.task_id.is_empty()) {
            if !seen_ids.insert(row.task_id.clone()) {
                continue;
            }
            if let Some(entry) = self.tasks.get(&row.task_id) {
                let queued_at_secs = DateTime::parse_from_rfc3339(&entry.created_at)
                    .ok()
                    .map(|dt| dt.timestamp());
                row_contexts.insert(
                    row.task_id.clone(),
                    StallRowContext {
                        created_at: Some(entry.created_at),
                        queued_at_secs,
                    },
                );
            }
        }
        let records = self.plane.inspect_stalls(
            &row_contexts,
            data_incremental,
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

pub async fn run_stall_diagnostics(host: Arc<IncrementHost>) {
    let mut interval = tokio::time::interval(STALL_WATCH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    eprintln!(
        "队列停滞看门狗已启动：等待超过 {STALL_WARN_AFTER_SECS}s 的未出队任务将写入 {}",
        daily_stall_path(Local::now()).display()
    );
    loop {
        interval.tick().await;
        host.inspect_and_record_stalls(Path::new("logs"));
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
    use crate::data_interface::model_root_ledger as ledger;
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
}
