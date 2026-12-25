use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::batch_queue::{self, BatchIntent, BatchState, DataBatch, Enqueued, NextDispatch};
use crate::effects::{
    AbsorbedQueuedMeta, AdoptedRow, AppliedWatermark, ControlEffect, ControlPlaneConfig,
    DbnumIngestState, DiscoveredBatch, DispatchOutcome, EnqueueOutcome, EnqueuedBatchInfo,
    FrozenBatch, LinkGateState, NodeOrigin, QueueRow, RegenRoot, ReinitCause, TaskRowCells,
};
use crate::essential::{
    self, Book, FailureSight, KnownLibrary, Observation, RowSight, Sights, StartupPoll,
};
use crate::failure::{
    self, BackoffVerdict, BatchFailureLedger, BatchFailurePeek, IdlePanicLedger, ParkCause,
    ParkedVerdict, ReleasedBatchFailure, WholeLibraryRun,
};
use crate::phase::{
    DataPhase, InitializationNotReady, InitializationSnapshot, PhaseBlocker, PhaseCoordinator,
    StartupCoverage,
};
use crate::scope::{DebugTraceBuffer, Origin, TRACE_PREFIX, TracePoint, WatchPolicy};
use crate::stall::{StallGateContext, StallRowContext, StallWatchState};

pub fn initial_auto_work_armed(startup_autorun: bool, watch_scope_active: bool) -> bool {
    startup_autorun || watch_scope_active
}

pub fn reinit_trigger(intent: BatchIntent, reinit_requested: bool) -> Option<&'static str> {
    discovered_cause(intent, reinit_requested).map(ReinitCause::as_str)
}

fn discovered_cause(intent: BatchIntent, manual: bool) -> Option<ReinitCause> {
    (intent == BatchIntent::Reinitialize).then_some(if manual {
        ReinitCause::Manual
    } else {
        ReinitCause::Rollback
    })
}

enum EnqueueSource {
    Discovery,
    Remainder,
    InterruptedWrite,
    SourceReplacement(String),
}

impl EnqueueSource {
    fn cause(&self, found: &DiscoveredBatch) -> Option<ReinitCause> {
        match self {
            Self::Discovery | Self::Remainder => discovered_cause(found.intent, found.reinit_requested),
            Self::InterruptedWrite => Some(ReinitCause::InterruptedWrite),
            Self::SourceReplacement(_) => Some(ReinitCause::SourceReplacement),
        }
    }
}

pub fn merge_catalogue_stamps(into: &mut BTreeMap<u32, u32>, from: &BTreeMap<u32, u32>) {
    for (&dbnum, &session) in from {
        into.entry(dbnum)
            .and_modify(|kept| *kept = (*kept).max(session))
            .or_insert(session);
    }
}

fn time_for(row_sesno: i32, observed_sesno: i32, observed_time: &Option<String>) -> Option<String> {
    if row_sesno == observed_sesno {
        observed_time.clone()
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct RowMeta {
    task_id: String,
    project: String,
    path: PathBuf,
    file_name: String,
    frozen_source_token: Option<String>,
    reinit_cause: Option<ReinitCause>,
    regen_roots: Vec<RegenRoot>,
    catalogue_stamps: BTreeMap<u32, u32>,
    node_origin: Option<NodeOrigin>,
    rescan: bool,
    // 派发时的许可决定冻结点能否接收后来排入的模型工作。
    data_only: bool,
}

impl RowMeta {
    fn merge_cause(&mut self, incoming: Option<ReinitCause>) {
        // 人工请求与替代轮次都必须保留清库语义。启动恢复仅在旧标记仍在时生效。
        use ReinitCause::*;
        self.reinit_cause = match (self.reinit_cause, incoming) {
            (Some(Manual), _) | (_, Some(Manual)) => Some(Manual),
            (Some(SourceReplacement), _) | (_, Some(SourceReplacement)) => Some(SourceReplacement),
            (Some(InterruptedWrite), _) | (_, Some(InterruptedWrite)) => Some(InterruptedWrite),
            (prior, new) => prior.or(new),
        };
    }

    fn has_model_work(&self) -> bool {
        !self.regen_roots.is_empty() || !self.catalogue_stamps.is_empty()
    }
}

#[derive(Debug, Default)]
struct PauseExemptions {
    tagged: BTreeSet<u32>,
    latest_tagged_phase: Option<DataPhase>,
    meta_released: bool,
}

impl PauseExemptions {
    fn of(queue: &[DataBatch], meta: &HashMap<(u32, bool), RowMeta>) -> Self {
        let tagged: BTreeSet<u32> = meta
            .iter()
            .filter(|((_, running), m)| !*running && m.node_origin.is_some())
            .map(|((dbnum, _), _)| *dbnum)
            .collect();
        let latest_tagged_phase = queue
            .iter()
            .filter(|b| b.state == BatchState::Queued && tagged.contains(&b.dbnum))
            .map(|b| b.phase)
            .max();
        let meta_released = queue.iter().any(|b| {
            b.state == BatchState::Queued
                && !b.held
                && (b.startup_essential
                    || batch_queue::is_startup_room(b)
                    || batch_queue::is_essential_first_load(b)
                    || batch_queue::is_manual_meta_reinit(b))
        });
        Self {
            tagged,
            latest_tagged_phase,
            meta_released,
        }
    }

    fn admits(&self, batch: &DataBatch) -> bool {
        self.tagged.contains(&batch.dbnum)
            || batch.startup_essential
            || batch_queue::is_startup_room(batch)
            || batch_queue::is_essential_first_load(batch)
            || batch_queue::is_manual_meta_reinit(batch)
            || self
                .latest_tagged_phase
                .is_some_and(|phase| batch.phase < phase)
    }

    fn releases_any(&self) -> bool {
        !self.tagged.is_empty() || self.meta_released
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DispatchGate<'a> {
    Open,
    Paused,
    Link(&'a LinkGateState),
}

fn dispatch_gate(paused: bool, released: bool, link: &LinkGateState) -> DispatchGate<'_> {
    if paused && !released {
        return DispatchGate::Paused;
    }
    if link.is_open() {
        DispatchGate::Open
    } else {
        DispatchGate::Link(link)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RowNotes<'a> {
    source: &'static str,
    origin_refno: Option<String>,
    startup_essential: bool,
    startup_room: bool,
    pause_release: Option<&'static str>,
    waiting_on: std::sync::Arc<Vec<u32>>,
    waiting_on_link: Option<&'a LinkGateState>,
    active_gate: Option<&'static str>,
}

fn batch_detail(
    intent: &str,
    model_start_sesno: Option<i32>,
    frozen_target_sesno: i32,
    reinit_trigger: Option<&str>,
    origin: Option<&NodeOrigin>,
    has_roots: bool,
) -> Value {
    let mut detail = serde_json::json!({
        "intent": intent,
        "model_start_sesno": model_start_sesno,
        "frozen_target_sesno": frozen_target_sesno,
        "stages": ["data", "generation", "publication", "spatial", "rooms"],
    });
    if let Some(kind) = match (model_start_sesno, has_roots) {
        (Some(0), _) => Some("full"),
        (_, true) => Some("roots"),
        (Some(_), false) => Some("incremental"),
        _ => None,
    } {
        detail["model_request_kind"] = Value::String(kind.to_owned());
    }
    if let Some(trigger) = reinit_trigger {
        detail["reinit_trigger"] = Value::String(trigger.to_owned());
    }
    if let Some(origin) = origin {
        detail["origin"] = origin.detail();
    }
    detail
}

fn row_source(meta: &RowMeta) -> &'static str {
    if meta.node_origin.is_some() {
        "node_generate"
    } else if let Some(cause) = meta.reinit_cause {
        cause.as_str()
    } else if meta.rescan {
        "rescan"
    } else {
        "trigger"
    }
}

fn waiting_on(queue: &[DataBatch], row: &DataBatch, blockers: &[PhaseBlocker]) -> Vec<u32> {
    let mut dbnums = queue
        .iter()
        .filter(|other| other.phase < row.phase && !other.held)
        .map(|other| other.dbnum)
        .chain(
            blockers
                .iter()
                .filter(|blocker| blocker.phase < row.phase)
                .filter_map(|blocker| blocker.dbnum),
        )
        .collect::<Vec<_>>();
    dbnums.sort_unstable();
    dbnums.dedup();
    dbnums
}

fn panel_row(
    row: &QueueRow,
    task: Option<&TaskRowCells>,
    notes: Option<&RowNotes<'_>>,
    compact: bool,
) -> Value {
    let mut value = serde_json::to_value(row).unwrap_or_default();
    if let Some(task) = task {
        let cells = [
            ("stage", serde_json::json!(task.stage)),
            ("created_at", serde_json::json!(task.created_at)),
            ("stage_started_at", serde_json::json!(task.stage_started_at)),
            ("stage_last_progress_at", serde_json::json!(task.stage_last_progress_at)),
            ("started_at", serde_json::json!(task.started_at)),
            ("data_progress", serde_json::json!(task.data_progress)),
            (
                "dependency_write_progress",
                serde_json::json!(task.dependency_write_progress),
            ),
            ("units_done", serde_json::json!(task.units_done)),
            ("total_units", serde_json::json!(task.total_units)),
            ("units_failed", serde_json::json!(task.units_failed)),
        ];
        for (key, cell) in cells {
            if !cell.is_null() {
                value[key] = cell;
            }
        }
    }
    if let Some(notes) = notes {
        value["source"] = serde_json::json!(notes.source);
        if let Some(refno) = &notes.origin_refno {
            value["origin"] = serde_json::json!("node_generate");
            value["origin_refno"] = serde_json::json!(refno);
        }
        if notes.startup_essential {
            value["startup_essential"] = serde_json::json!(true);
        }
        if notes.startup_room {
            value["startup_room"] = serde_json::json!(true);
        }
        if let Some(release) = notes.pause_release {
            value["pause_release"] = serde_json::json!(release);
        }
        if let Some(gate) = notes.active_gate {
            value["waiting_on_gate"] = gate.into();
        }
        if !notes.waiting_on.is_empty() {
            if compact {
                value["waiting_on_phase"] = row.phase.into();
                value["waiting_on_count"] = notes.waiting_on.len().into();
            } else {
                value["waiting_on"] = serde_json::json!(notes.waiting_on.as_slice());
            }
        }
        if let Some(wait) = notes.waiting_on_link.and_then(LinkGateState::view) {
            value["waiting_on_link"] = wait;
        }
    }
    value
}

struct ControlPlaneInner {
    queue: Vec<DataBatch>,
    meta: HashMap<(u32, bool), RowMeta>,
    data_writing_dbnums: BTreeSet<u32>,
    paused: bool,
    auto_work_armed: bool,
    link_gate_closed: bool,
    phase: PhaseCoordinator,
    failures: BatchFailureLedger,
    idle_panic: IdlePanicLedger,
    essential: Book,
    watch: WatchPolicy,
    debug: DebugTraceBuffer,
    stall: StallWatchState,
}

pub struct BatchControlPlane {
    inner: Mutex<ControlPlaneInner>,
}

impl ControlPlaneInner {
    /// 在合并 queued 行之前匹配同一回退，避免重排或缩短无关的后继任务。
    fn running_rollback(&self, found: &DiscoveredBatch) -> Option<EnqueueOutcome> {
        let meta = self.meta.get(&(found.dbnum, true))?;
        if meta.reinit_cause != Some(ReinitCause::Rollback)
            || !meta.project.eq_ignore_ascii_case(&found.project)
            || meta.path != found.path
            || meta.file_name != found.file_name
        {
            return None;
        }
        let row = self.queue.iter().find(|row| {
            row.dbnum == found.dbnum
                && row.state == BatchState::Running
                && row.intent == BatchIntent::Reinitialize
                && row.db_type.eq_ignore_ascii_case(&found.db_type)
                && row.end_sesno == found.file_latest_sesno
        })?;
        Some(EnqueueOutcome {
            outcome: Enqueued::AlreadyCovered,
            entered_epoch: false,
            info: EnqueuedBatchInfo {
                task_id: meta.task_id.clone(),
                dbnum: row.dbnum,
                db_type: row.db_type.clone(),
                phase: row.phase.as_str(),
                epoch_id: row.epoch_id,
                intent: row.intent.as_str(),
                reinit_trigger: meta.reinit_cause.map(ReinitCause::as_str),
                model_start_sesno: row.model_start_sesno,
                position: 0,
                start_sesno: row.start_sesno,
                end_sesno: row.end_sesno,
            },
        })
    }
}

pub struct DataWriteGuard<'a> {
    plane: &'a BatchControlPlane,
    dbnum: u32,
}

impl Drop for DataWriteGuard<'_> {
    fn drop(&mut self) {
        self.plane.lock().data_writing_dbnums.remove(&self.dbnum);
    }
}

impl Default for BatchControlPlane {
    fn default() -> Self {
        Self::new(ControlPlaneConfig::default())
    }
}

impl BatchControlPlane {
    pub fn new(config: ControlPlaneConfig) -> Self {
        let watch_active = config.watch_policy.active();
        let armed = initial_auto_work_armed(config.startup_autorun, watch_active);
        Self {
            inner: Mutex::new(ControlPlaneInner {
                queue: Vec::new(),
                meta: HashMap::new(),
                data_writing_dbnums: BTreeSet::new(),
                paused: config.paused,
                auto_work_armed: armed,
                link_gate_closed: false,
                phase: PhaseCoordinator::default(),
                failures: BatchFailureLedger::default(),
                idle_panic: IdlePanicLedger::new(),
                essential: Book::default(),
                watch: config.watch_policy,
                debug: DebugTraceBuffer::new(config.debug_dbnums),
                stall: StallWatchState::default(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ControlPlaneInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // ---- Scope operations ----

    pub fn set_watch_cli_dbnums(&self, dbnums: Vec<u32>) {
        self.lock().watch.set_cli_dbnums(dbnums);
    }

    pub fn set_watch_policy(&self, dbnums: Vec<u32>, origin: Origin) {
        self.lock().watch.set(dbnums, origin);
    }

    pub fn watch_resolved(&self) -> (Vec<u32>, Origin) {
        self.lock().watch.resolved()
    }

    pub fn watch_dbnums(&self) -> Vec<u32> {
        self.lock().watch.dbnums()
    }

    pub fn watch_active(&self) -> bool {
        self.lock().watch.active()
    }

    pub fn watch_admits(&self, dbnum: u32) -> bool {
        self.lock().watch.admits(dbnum)
    }

    pub fn watch_excluded_reason(&self, dbnum: u32) -> String {
        self.lock().watch.excluded_reason(dbnum)
    }

    pub fn watch_mode_notice(&self) -> Option<String> {
        self.lock().watch.mode_notice()
    }

    pub fn watch_policy_snapshot(&self) -> WatchPolicy {
        self.lock().watch.clone()
    }

    pub fn set_debug_dbnums(&self, dbnums: Vec<u32>) {
        self.lock().debug.set_dbnums(dbnums);
    }

    pub fn debug_dbnums(&self) -> Vec<u32> {
        self.lock().debug.dbnums()
    }

    pub fn debug_active(&self) -> bool {
        self.lock().debug.active()
    }

    pub fn debug_admits(&self, dbnum: u32) -> bool {
        self.lock().debug.admits(dbnum)
    }

    pub fn debug_excluded_reason(&self, dbnum: u32) -> String {
        self.lock().debug.excluded_reason(dbnum)
    }

    pub fn debug_mode_notice(&self) -> Option<String> {
        self.lock().debug.mode_notice()
    }

    pub fn debug_trace_at(
        &self,
        point: TracePoint,
        dbnum: u32,
        now_rfc3339: &str,
        fields: impl FnOnce() -> Value,
    ) -> Option<String> {
        let admitted = self.lock().debug.admits_trace(dbnum);
        if !admitted {
            return None;
        }
        let record = serde_json::json!({
            "at": now_rfc3339,
            "point": point.as_str(),
            "dbnum": dbnum,
            "fields": fields(),
        });
        let line = format!("{TRACE_PREFIX} {record}");
        self.lock().debug.push_record(record);
        Some(line)
    }

    pub fn debug_snapshot(&self, dbnum: Option<u32>, limit: usize) -> Value {
        self.lock().debug.snapshot(dbnum, limit)
    }

    // ---- Phase coordinator operations ----

    pub fn begin_discovery(&self) -> u64 {
        self.lock().phase.begin_discovery()
    }

    pub fn install_manifest(
        &self,
        epoch_id: u64,
        phases: impl IntoIterator<Item = DataPhase>,
        held: bool,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> bool {
        self.lock().phase.install_manifest(epoch_id, phases, held, blockers)
    }

    pub fn arm_phase(&self) {
        self.lock().phase.arm();
    }

    pub fn allows_phase(&self, phase: DataPhase, epoch_id: u64) -> bool {
        self.lock().phase.allows(phase, epoch_id)
    }

    pub fn allows_dbnum(&self, phase: DataPhase, epoch_id: u64, dbnum: Option<u32>) -> bool {
        self.lock().phase.allows_dbnum(phase, epoch_id, dbnum)
    }

    pub fn reconcile_pending(
        &self,
        epoch_id: u64,
        pending: impl IntoIterator<Item = (DataPhase, bool)>,
    ) {
        self.lock().phase.reconcile_pending(epoch_id, pending);
    }

    pub fn take_rescan_requested(&self) -> bool {
        self.lock().phase.take_rescan_requested()
    }

    pub fn rescan_requested(&self) -> bool {
        self.lock().phase.rescan_requested()
    }

    pub fn mark_phase_failed(&self, epoch_id: u64, blocker: PhaseBlocker) {
        self.lock().phase.mark_failed(epoch_id, blocker);
    }

    pub fn set_shadowed(&self, epoch_id: u64, shadowed: Vec<String>) {
        self.lock().phase.set_shadowed(epoch_id, shadowed);
    }

    pub fn merge_blockers(
        &self,
        epoch_id: u64,
        blockers: impl IntoIterator<Item = PhaseBlocker>,
    ) -> usize {
        self.lock().phase.merge_blockers(epoch_id, blockers)
    }

    pub fn merge_shadowed(
        &self,
        epoch_id: u64,
        shadowed: impl IntoIterator<Item = String>,
    ) -> usize {
        self.lock().phase.merge_shadowed(epoch_id, shadowed)
    }

    pub fn set_phase_totals(&self, epoch_id: u64, phases: impl IntoIterator<Item = DataPhase>) {
        self.lock().phase.set_phase_totals(epoch_id, phases);
    }

    pub fn adopt_stale_rows(&self, epoch_id: u64) -> (Vec<AdoptedRow>, usize) {
        if epoch_id == 0 {
            return (Vec::new(), 0);
        }
        let mut inner = self.lock();
        let ControlPlaneInner {
            queue, meta, phase, ..
        } = &mut *inner;
        let mut adopted = Vec::new();
        for row in queue.iter_mut() {
            if row.state != BatchState::Queued || row.epoch_id == 0 || row.epoch_id == epoch_id {
                continue;
            }
            adopted.push(AdoptedRow {
                dbnum: row.dbnum,
                task_id: meta
                    .get(&(row.dbnum, false))
                    .map(|m| m.task_id.clone())
                    .unwrap_or_default(),
                phase: row.phase,
                held: row.held,
                from_epoch: row.epoch_id,
            });
            row.epoch_id = epoch_id;
        }
        let counted = phase.adopt_rows(epoch_id, adopted.iter().map(|r| (r.phase, r.held)));
        (adopted, counted)
    }

    pub fn adopt_rows(
        &self,
        epoch_id: u64,
        rows: impl IntoIterator<Item = (DataPhase, bool)>,
    ) -> usize {
        self.lock().phase.adopt_rows(epoch_id, rows)
    }

    pub fn lift_scoped_blockers(&self, epoch_id: u64, dbnum: u32) -> usize {
        self.lock().phase.lift_scoped_blockers(epoch_id, dbnum)
    }

    pub fn data_ready(&self) -> bool {
        self.lock().phase.data_ready()
    }

    pub fn model_ready(&self) -> bool {
        self.lock().phase.model_ready()
    }

    pub fn configure_model_bootstrap(&self, required: bool) {
        self.lock().phase.configure_model_bootstrap(required);
    }

    pub fn mark_data_ready_without_manifest(&self) {
        self.lock().phase.mark_data_ready_without_manifest();
    }

    pub fn open_model_phase(&self) -> bool {
        self.lock().phase.open_model_phase()
    }

    pub fn begin_full_model(&self) -> bool {
        self.lock().phase.begin_full_model()
    }

    pub fn end_full_model(&self) {
        self.lock().phase.end_full_model();
    }

    pub fn model_generation_allowed(&self) -> bool {
        self.lock().phase.model_generation_allowed()
    }

    pub fn postprocess_allowed(&self) -> bool {
        self.lock().phase.postprocess_allowed()
    }

    pub fn require_model_generation(&self) -> Result<(), InitializationNotReady> {
        let inner = self.lock();
        if inner.phase.model_generation_allowed() {
            Ok(())
        } else {
            Err(InitializationNotReady {
                snapshot: inner.phase.snapshot(),
            })
        }
    }

    pub fn require_postprocess(&self) -> Result<(), InitializationNotReady> {
        let inner = self.lock();
        if inner.phase.postprocess_allowed() {
            Ok(())
        } else {
            Err(InitializationNotReady {
                snapshot: inner.phase.snapshot(),
            })
        }
    }

    pub fn mark_model_running(&self) -> bool {
        self.lock().phase.mark_model_running()
    }

    pub fn mark_model_ready(&self) -> bool {
        self.lock().phase.mark_model_ready()
    }

    pub fn begin_startup_reconcile(&self) {
        self.lock().phase.begin_startup_reconcile();
    }

    pub fn record_startup_coverage(&self, coverage: StartupCoverage) {
        self.lock().phase.record_startup_coverage(coverage);
    }

    pub fn settle_startup_reconcile(&self) {
        self.lock().phase.settle_startup_reconcile();
    }

    pub fn startup_reconcile_pending(&self) -> bool {
        self.lock().phase.startup_reconcile_pending()
    }

    pub fn begin_startup_rooms(&self) {
        self.lock().phase.begin_startup_rooms();
    }

    pub fn set_startup_room_totals(&self, dbnums_total: usize, roots_total: usize) {
        self.lock()
            .phase
            .set_startup_room_totals(dbnums_total, roots_total);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_startup_room_progress(
        &self,
        dbnums_done: usize,
        dbnums_failed: usize,
        roots_ready: usize,
        roots_failed: usize,
        current_dbnum: Option<u32>,
        stage: String,
        room_edges_written: usize,
        elapsed_ms: u128,
        rss_mib: Option<u64>,
    ) {
        self.lock().phase.record_startup_room_progress(
            dbnums_done,
            dbnums_failed,
            roots_ready,
            roots_failed,
            current_dbnum,
            stage,
            room_edges_written,
            elapsed_ms,
            rss_mib,
        );
    }

    pub fn fail_startup_rooms(&self, status: &'static str, reason: String) {
        self.lock().phase.fail_startup_rooms(status, reason);
    }

    pub fn observe_startup_room_transaction_bytes(&self, bytes: usize) {
        self.lock()
            .phase
            .observe_startup_room_transaction_bytes(bytes);
    }

    pub fn settle_startup_rooms(&self) {
        self.lock().phase.settle_startup_rooms();
    }

    pub fn begin_room_resident_gate(&self) {
        self.lock().phase.begin_room_resident_gate();
    }

    pub fn release_room_resident_gate(&self) {
        self.lock().phase.release_room_resident_gate();
    }

    pub fn startup_rooms_pending(&self) -> bool {
        self.lock().phase.startup_rooms_pending()
    }

    pub fn mark_startup_data_wait_degraded(&self, reason: String) {
        self.lock().phase.mark_startup_data_wait_degraded(reason);
    }

    pub fn initialization_snapshot(&self) -> InitializationSnapshot {
        self.lock().phase.snapshot()
    }

    // ---- Scheduler & queue operations ----

    #[must_use]
    pub fn enqueue(
        &self,
        found: &DiscoveredBatch,
        hold: bool,
        now_rfc3339: &str,
        new_task_id: impl FnMut() -> String,
    ) -> (EnqueueOutcome, Vec<ControlEffect>) {
        self.enqueue_inner(found, hold, None, now_rfc3339, new_task_id, EnqueueSource::Discovery)
    }

    #[must_use]
    pub fn enqueue_recovery(
        &self,
        found: &DiscoveredBatch,
        now_rfc3339: &str,
        new_task_id: impl FnMut() -> String,
    ) -> (EnqueueOutcome, Vec<ControlEffect>) {
        assert_eq!(found.intent, BatchIntent::Reinitialize);
        self.enqueue_inner(found, false, None, now_rfc3339, new_task_id, EnqueueSource::InterruptedWrite)
    }

    #[must_use]
    pub fn enqueue_replacement(
        &self,
        found: &DiscoveredBatch,
        token: String,
        now_rfc3339: &str,
        new_task_id: impl FnMut() -> String,
    ) -> (EnqueueOutcome, Vec<ControlEffect>) {
        assert_eq!(found.intent, BatchIntent::Reinitialize);
        self.enqueue_inner(
            found, false, None, now_rfc3339, new_task_id, EnqueueSource::SourceReplacement(token),
        )
    }

    /// 截窗与后继入队必须在同一把锁下完成，避免冻结右端把未提交的余量判作已覆盖。
    #[must_use]
    pub fn enqueue_remainder(
        &self,
        task_id: &str,
        found: &DiscoveredBatch,
        now_rfc3339: &str,
        new_task_id: impl FnMut() -> String,
    ) -> (EnqueueOutcome, Vec<ControlEffect>) {
        self.enqueue_inner(found, false, Some(task_id), now_rfc3339, new_task_id, EnqueueSource::Remainder)
    }

    fn enqueue_inner(
        &self,
        found: &DiscoveredBatch,
        hold: bool,
        remainder_of: Option<&str>,
        now_rfc3339: &str,
        mut new_task_id: impl FnMut() -> String,
        source_kind: EnqueueSource,
    ) -> (EnqueueOutcome, Vec<ControlEffect>) {
        let remainder = matches!(source_kind, EnqueueSource::Remainder);
        let cause = source_kind.cause(found);
        let mut effects = Vec::new();
        let (outcome, rewrites_detail, origin, has_roots, trace_payload) = {
            let mut inner = self.lock();
            let mut extended_left = false;
            let continuation = remainder_of.filter(|task_id| {
                found.applied_sesno < found.file_latest_sesno
                    && inner.meta.get(&(found.dbnum, true)).is_some_and(|m| m.task_id == *task_id)
            });
            // A budget slice stays on the same frozen head. Yield after an
            // intervening SAVEWORK must not copy its invalidated source token.
            let same_frozen_head=continuation.is_some() && inner.queue.iter().any(|row|
                row.dbnum==found.dbnum && row.state==BatchState::Running
                    && row.end_sesno==found.file_latest_sesno);
            if continuation.is_some() {
                let next = found.applied_sesno.saturating_add(1);
                for row in inner.queue.iter_mut().filter(|b| b.dbnum == found.dbnum) {
                    match row.state {
                        BatchState::Running => row.end_sesno = found.applied_sesno,
                        BatchState::Queued if row.intent == BatchIntent::ApplyWindow
                            && row.start_sesno > next =>
                        {
                            row.start_sesno = next;
                            extended_left = true;
                        }
                        _ => {}
                    }
                }
            }
            if !hold {
                if !inner.auto_work_armed {
                    inner.auto_work_armed = true;
                    effects.push(ControlEffect::PrintLine(
                        "检测到真实增量触发：本进程开始消化持久积压（房间重算 / 模型单元）".to_string(),
                    ));
                }
                inner.phase.arm();
            }

            // 同一回退只覆盖数据。冻结后新增的模型范围交给后继，不能把较新的数据窗改回旧目标。
            let follow_up;
            let (found, cause) = if !remainder && cause == Some(ReinitCause::Rollback)
                && let Some(covered) = inner.running_rollback(found)
            {
                let floor_covered = found.model_start_sesno.is_none_or(|requested| {
                    covered.info.model_start_sesno.is_some_and(|running| running <= requested.max(0))
                });
                if floor_covered && found.regen_roots.is_empty() && found.catalogue_stamps.is_empty() {
                    effects.push(ControlEffect::WakeWorkers);
                    return (covered, effects);
                }
                follow_up = DiscoveredBatch {
                    intent: BatchIntent::ModelOnly,
                    epoch_id: 0,
                    model_start_sesno: Some(found.model_start_sesno.unwrap_or(found.file_latest_sesno)),
                    ..found.clone()
                };
                (&follow_up, None)
            } else {
                (found, cause)
            };

            let prior_queued = inner
                .queue
                .iter()
                .find(|b| b.dbnum == found.dbnum && b.state == BatchState::Queued)
                .map(|b| (b.epoch_id, b.end_sesno));
            let prior_queued_epoch = prior_queued.map(|(epoch, _)| epoch);
            let mut outcome = batch_queue::enqueue(
                &mut inner.queue,
                found.dbnum,
                &found.db_type,
                found.applied_sesno,
                found.file_latest_sesno,
                found.previous_observed_sesno,
                found.model_start_sesno,
                hold,
                found.intent,
                found.reinit_requested,
                found.phase,
                found.epoch_id,
            );
            if extended_left && outcome == Enqueued::AlreadyCovered {
                outcome = Enqueued::Merged;
            }
            if (!found.regen_roots.is_empty()
                || !found.catalogue_stamps.is_empty()
                || (found.intent == BatchIntent::ApplyWindow && found.model_start_sesno.is_some()))
                && found.intent != BatchIntent::Reinitialize
                && outcome == Enqueued::AlreadyCovered
                && !inner
                    .queue
                    .iter()
                    .any(|b| b.dbnum == found.dbnum && b.state == BatchState::Queued)
            {
                let end = inner
                    .queue
                    .iter()
                    .find(|b| b.dbnum == found.dbnum && b.state == BatchState::Running)
                    .map(|b| b.end_sesno.max(found.file_latest_sesno))
                    .unwrap_or(found.file_latest_sesno);
                let floor = found.model_start_sesno.unwrap_or(end).max(0).min(end);
                inner.queue.push(DataBatch {
                    dbnum: found.dbnum,
                    phase: found.phase,
                    epoch_id: found.epoch_id,
                    db_type: found.db_type.clone(),
                    intent: BatchIntent::ModelOnly,
                    model_start_sesno: Some(floor),
                    start_sesno: floor.saturating_add(1).min(end),
                    end_sesno: end,
                    previous_observed_sesno: found.previous_observed_sesno,
                    state: BatchState::Queued,
                    held: hold,
                    reinit_requested: false,
                    startup_essential: false,
                    startup_room: false,
                });
                outcome = Enqueued::New;
            }

            let queued_row = inner
                .queue
                .iter()
                .find(|b| b.dbnum == found.dbnum && b.state == BatchState::Queued)
                .cloned();
            let position = inner
                .queue
                .iter()
                .filter(|b| b.state == BatchState::Queued)
                .position(|b| b.dbnum == found.dbnum)
                .map(|i| i + 1)
                .unwrap_or(0);
            let rewrites_detail = queued_row.is_some();
            let (phase, epoch_id) = queued_row.as_ref()
                .map(|row| (row.phase, row.epoch_id))
                .unwrap_or((found.phase, found.epoch_id));
            let entered_epoch = queued_row.is_some()
                && epoch_id != 0
                && prior_queued_epoch != Some(epoch_id);
            let info = match queued_row {
                None => {
                    let task_id = if outcome == Enqueued::AlreadyCovered {
                        inner
                            .meta
                            .get(&(found.dbnum, true))
                            .map(|m| m.task_id.clone())
                            .unwrap_or_default()
                    } else {
                        effects.push(ControlEffect::LogError(format!(
                            "dbnum={} 入队判定为 {:?} 却找不到排队行，队列已失步",
                            found.dbnum, outcome
                        )));
                        String::new()
                    };
                    EnqueuedBatchInfo {
                        task_id,
                        dbnum: found.dbnum,
                        db_type: found.db_type.clone(),
                        phase: found.phase.as_str(),
                        epoch_id: found.epoch_id,
                        intent: found.intent.as_str(),
                        reinit_trigger: reinit_trigger(found.intent, found.reinit_requested),
                        model_start_sesno: found.model_start_sesno,
                        position,
                        start_sesno: found.applied_sesno + 1,
                        end_sesno: found.file_latest_sesno,
                    }
                }
                Some(row) => {
                    let source = match source_kind { EnqueueSource::SourceReplacement(token) => Some(token), _ => None };
                    let merging = matches!(outcome, Enqueued::Merged | Enqueued::AlreadyCovered);
                    let existing = merging
                        .then(|| inner.meta.get(&(found.dbnum, false)).map(|m| m.task_id.clone()))
                        .flatten();
                    let task_id = match existing {
                        Some(task_id) => {
                            if let Some(meta) = inner.meta.get_mut(&(found.dbnum, false)) {
                                meta.merge_cause(cause);
                                // 余量合入较新的后继时保留它的文件身份。目标变化时旧令牌不能继续使用。
                                if row.end_sesno == found.file_latest_sesno {
                                    if source.is_some() || meta.path != found.path || prior_queued.is_some_and(|(_, end)| end != row.end_sesno) {
                                        meta.frozen_source_token = source;
                                    }
                                    meta.path = found.path.clone();
                                    meta.file_name = found.file_name.clone();
                                }
                                if !found.regen_roots.is_empty() {
                                    meta.regen_roots.extend(found.regen_roots.iter().cloned());
                                    meta.regen_roots.sort();
                                    meta.regen_roots.dedup();
                                }
                                merge_catalogue_stamps(
                                    &mut meta.catalogue_stamps,
                                    &found.catalogue_stamps,
                                );
                                if !hold {
                                    meta.rescan = false;
                                }
                            }
                            if outcome == Enqueued::Merged {
                                effects.push(ControlEffect::ReplaceQueuedRange {
                                    task_id: task_id.clone(),
                                    start_sesno: row.start_sesno,
                                    start_sesno_time: time_for(
                                        row.start_sesno,
                                        if found.intent == BatchIntent::Reinitialize {
                                            if found.file_latest_sesno == 0 { 0 } else { 1 }
                                        } else {
                                            found.applied_sesno + 1
                                        },
                                        &found.first_pending_sesno_time,
                                    ),
                                    end_sesno: row.end_sesno,
                                    end_sesno_time: time_for(
                                        row.end_sesno,
                                        found.file_latest_sesno,
                                        &found.file_latest_sesno_time,
                                    ),
                                });
                                effects.push(ControlEffect::LinkSupersession {
                                    task_id: task_id.clone(),
                                });
                            }
                            task_id
                        }
                        None => {
                            if merging {
                                effects.push(ControlEffect::LogError(format!(
                                    "dbnum={} 有排队行却没有元数据，补建任务行",
                                    found.dbnum
                                )));
                            }
                            let task_id = new_task_id();
                            effects.push(ControlEffect::InsertQueuedTask {
                                task_id: task_id.clone(),
                                project: found.project.clone(),
                                dbnum: found.dbnum,
                                db_type: found.db_type.clone(),
                                start_sesno: row.start_sesno,
                                start_sesno_time: time_for(
                                    row.start_sesno,
                                    found.applied_sesno + 1,
                                    &found.first_pending_sesno_time,
                                ),
                                end_sesno: row.end_sesno,
                                end_sesno_time: time_for(
                                    row.end_sesno,
                                    found.file_latest_sesno,
                                    &found.file_latest_sesno_time,
                                ),
                            });
                            inner.meta.insert(
                                (found.dbnum, false),
                                RowMeta {
                                    task_id: task_id.clone(),
                                    project: found.project.clone(),
                                    path: found.path.clone(),
                                    file_name: found.file_name.clone(),
                                    frozen_source_token: source,
                                    reinit_cause: cause,
                                    regen_roots: found.regen_roots.clone(),
                                    catalogue_stamps: found.catalogue_stamps.clone(),
                                    node_origin: None,
                                    rescan: hold,
                                    data_only: false,
                                },
                            );
                            effects.push(ControlEffect::LinkSupersession {
                                task_id: task_id.clone(),
                            });
                            task_id
                        }
                    };
                    EnqueuedBatchInfo {
                        task_id,
                        dbnum: found.dbnum,
                        db_type: found.db_type.clone(),
                        phase: row.phase.as_str(),
                        epoch_id: row.epoch_id,
                        intent: row.intent.as_str(),
                        reinit_trigger: inner.meta.get(&(row.dbnum, false))
                            .and_then(|meta| meta.reinit_cause).map(ReinitCause::as_str),
                        model_start_sesno: row.model_start_sesno,
                        position,
                        start_sesno: row.start_sesno,
                        end_sesno: row.end_sesno,
                    }
                }
            };
            // 同一冻结轮次的余量沿用已验证的源。更晚的保存或替代重建有自己的冻结边界。
            if same_frozen_head
                && info.end_sesno == found.file_latest_sesno
                && info.intent == found.intent.as_str()
                && let Some(token) = inner.meta.get(&(found.dbnum, true))
                    .and_then(|meta| meta.frozen_source_token.clone())
                && let Some(queued) = inner.meta.get_mut(&(found.dbnum, false))
            {
                queued.frozen_source_token.get_or_insert(token);
            }
            let origin = [false, true]
                .into_iter()
                .filter_map(|running| inner.meta.get(&(found.dbnum, running)))
                .find(|m| m.task_id == info.task_id)
                .and_then(|m| m.node_origin.clone());
            let enqueue_outcome = EnqueueOutcome {
                outcome,
                info,
                entered_epoch,
            };
            let trace_line = if inner.debug.admits_trace(found.dbnum) {
                let phase_admits =
                    inner
                        .phase
                        .allows_dbnum(phase, epoch_id, Some(found.dbnum));
                let snapshot = inner.phase.snapshot();
                let record = serde_json::json!({
                    "at": now_rfc3339,
                    "point": TracePoint::Enqueue.as_str(),
                    "dbnum": found.dbnum,
                    "fields": {
                        "origin": "scheduler",
                        "task_id": enqueue_outcome.info.task_id,
                        "outcome": format!("{:?}", enqueue_outcome.outcome),
                        "held": hold,
                        "intent": enqueue_outcome.info.intent,
                        "phase": enqueue_outcome.info.phase,
                        "epoch_id": enqueue_outcome.info.epoch_id,
                        "position": enqueue_outcome.info.position,
                        "start_sesno": enqueue_outcome.info.start_sesno,
                        "end_sesno": enqueue_outcome.info.end_sesno,
                        "previous_observed_sesno": found.previous_observed_sesno,
                        "phase_admits_dispatch": phase_admits,
                        "initialization_status": snapshot.status,
                        "current_phase": snapshot.current_phase,
                        "blockers": snapshot.blockers,
                    }
                });
                let line = format!("{TRACE_PREFIX} {record}");
                inner.debug.push_record(record);
                Some(line)
            } else {
                None
            };
            let has_roots = inner.meta.get(&(found.dbnum, false)).is_some_and(RowMeta::has_model_work);
            (enqueue_outcome, rewrites_detail, origin, has_roots, trace_line)
        };
        if rewrites_detail && !outcome.info.task_id.is_empty() {
            effects.push(ControlEffect::SetTaskDetail {
                task_id: outcome.info.task_id.clone(),
                detail: batch_detail(
                    outcome.info.intent,
                    outcome.info.model_start_sesno,
                    outcome.info.end_sesno,
                    outcome.info.reinit_trigger,
                    origin.as_ref(), has_roots,
                ),
            });
        }
        if let Some(line) = trace_payload {
            effects.push(ControlEffect::PrintLine(line));
        }
        effects.push(ControlEffect::WakeWorkers);
        (outcome, effects)
    }

    #[must_use]
    pub fn mark_startup_essential(&self, dbnum: u32) -> (bool, Vec<ControlEffect>) {
        let marked = batch_queue::mark_startup_essential(&mut self.lock().queue, dbnum);
        let effects = if marked {
            vec![ControlEffect::WakeWorkers]
        } else {
            Vec::new()
        };
        (marked, effects)
    }

    #[must_use]
    pub fn mark_startup_room(&self, dbnum: u32) -> (bool, Vec<ControlEffect>) {
        let marked = batch_queue::mark_startup_room(&mut self.lock().queue, dbnum);
        let effects = if marked {
            vec![ControlEffect::WakeWorkers]
        } else {
            Vec::new()
        };
        (marked, effects)
    }

    pub fn has_queued_startup_room(&self) -> bool {
        self.lock()
            .queue
            .iter()
            .any(|b| b.state == BatchState::Queued && batch_queue::is_startup_room(b))
    }

    pub fn is_queued_startup_room(&self, dbnum: u32) -> bool {
        self.lock().queue.iter().any(|b| {
            b.dbnum == dbnum && b.state == BatchState::Queued && batch_queue::is_startup_room(b)
        })
    }

    #[must_use]
    pub fn freeze_next(
        &self,
        link: &LinkGateState,
    ) -> (Option<FrozenBatch>, Vec<ControlEffect>) {
        let (outcome, effects) = self.next_dispatch(true, link, |_| false);
        let job = match outcome {
            DispatchOutcome::Frozen { job, .. } => Some(job),
            DispatchOutcome::HeadNeedsExclusive | DispatchOutcome::Idle => None,
        };
        (job, effects)
    }

    #[must_use]
    pub fn next_dispatch(
        &self,
        in_flight_empty: bool,
        link: &LinkGateState,
        is_exclusive: impl Fn(&DataBatch) -> bool,
    ) -> (DispatchOutcome, Vec<ControlEffect>) {
        self.next_dispatch_with_model_stage(in_flight_empty, link, is_exclusive, true, || {
            unreachable!("the enabled model stage never splits a task")
        })
    }

    #[must_use]
    pub fn next_dispatch_with_model_stage(
        &self,
        in_flight_empty: bool,
        link: &LinkGateState,
        is_exclusive: impl Fn(&DataBatch) -> bool,
        model_enabled: bool,
        new_task_id: impl FnOnce() -> String,
    ) -> (DispatchOutcome, Vec<ControlEffect>) {
        let mut effects = Vec::new();
        let mut inner = self.lock();
        let paused = inner.paused;
        let exemptions = if paused {
            PauseExemptions::of(&inner.queue, &inner.meta)
        } else {
            PauseExemptions::default()
        };
        match dispatch_gate(paused, exemptions.releases_any(), link) {
            DispatchGate::Link(wait) => {
                let waiting = inner
                    .queue
                    .iter()
                    .filter(|b| b.state == BatchState::Queued && !b.held)
                    .count();
                if waiting > 0 && !inner.link_gate_closed {
                    inner.link_gate_closed = true;
                    let wait_str = wait.display_wait().unwrap_or("");
                    let message =
                        format!("派发门关着：{wait_str}；排着的 {waiting} 条留在队里，不记失败");
                    effects.push(ControlEffect::LogWarn(message.clone()));
                    effects.push(ControlEffect::PrintLine(message));
                }
                return (DispatchOutcome::Idle, effects);
            }
            DispatchGate::Open => {
                if inner.link_gate_closed {
                    inner.link_gate_closed = false;
                    let message = "派发门打开：库连接已落定，排着的行照常出队".to_string();
                    effects.push(ControlEffect::LogInfo(message.clone()));
                    effects.push(ControlEffect::PrintLine(message));
                }
            }
            DispatchGate::Paused => {}
        }

        let ControlPlaneInner {
            queue, meta, phase, ..
        } = &mut *inner;
        let index = match batch_queue::freeze_next_with_pause_exemptions(
            queue,
            paused,
            in_flight_empty,
            &is_exclusive,
            |batch| {
                (model_enabled || batch.intent != BatchIntent::ModelOnly)
                    && phase.allows_dbnum(batch.phase, batch.epoch_id, Some(batch.dbnum))
            },
            |batch| exemptions.admits(batch),
        ) {
            NextDispatch::Freeze(index) => index,
            NextDispatch::HeadNeedsExclusive => {
                return (DispatchOutcome::HeadNeedsExclusive, effects);
            }
            NextDispatch::Idle => return (DispatchOutcome::Idle, effects),
        };
        let mut row = queue[index].clone();
        let exclusive = is_exclusive(&row);
        let Some(mut row_meta) = meta.remove(&(row.dbnum, false)) else {
            effects.push(ControlEffect::LogError(format!(
                "dbnum={} 被冻结却没有排队元数据，丢弃该行",
                row.dbnum
            )));
            queue.remove(index);
            return (DispatchOutcome::Idle, effects);
        };
        // ADR-033：数据可先行。原任务号留给尚未消费的模型请求，显式根和目录落款
        // 不随数据批完成。两个队列槽的切换在同一把锁内完成。
        if !model_enabled
            && row.intent != BatchIntent::ModelOnly
            && (row.model_start_sesno.is_some() || row_meta.has_model_work())
        {
            let floor = row.model_start_sesno.unwrap_or(row.end_sesno);
            let start = floor.saturating_add(1).min(row.end_sesno);
            queue.push(DataBatch {
                intent: BatchIntent::ModelOnly,
                state: BatchState::Queued,
                // 仅数据半边计入本轮发现清单，补算沿用独立模型请求的调度口径。
                epoch_id: 0,
                startup_room: false,
                startup_essential: false,
                reinit_requested: false,
                model_start_sesno: Some(floor),
                start_sesno: start,
                ..row.clone()
            });
            effects.push(ControlEffect::SetQueuedStart {
                task_id: row_meta.task_id.clone(),
                start_sesno: start,
                start_sesno_time: None,
            });
            effects.push(ControlEffect::SetTaskDetail {
                task_id: row_meta.task_id.clone(),
                detail: batch_detail(
                    BatchIntent::ModelOnly.as_str(), Some(floor), row.end_sesno,
                    None, row_meta.node_origin.as_ref(), row_meta.has_model_work(),
                ),
            });
            let mut model_meta = row_meta.clone();
            model_meta.reinit_cause = None;
            model_meta.frozen_source_token = None;
            meta.insert((row.dbnum, false), model_meta);
            row.model_start_sesno = None;
            queue[index].model_start_sesno = None;
            row_meta.task_id = new_task_id();
            row_meta.regen_roots.clear();
            row_meta.catalogue_stamps.clear();
            effects.push(ControlEffect::InsertQueuedTask {
                task_id: row_meta.task_id.clone(),
                project: row_meta.project.clone(),
                dbnum: row.dbnum,
                db_type: row.db_type.clone(),
                start_sesno: row.start_sesno,
                start_sesno_time: None,
                end_sesno: row.end_sesno,
                end_sesno_time: None,
            });
            effects.push(ControlEffect::SetTaskDetail {
                task_id: row_meta.task_id.clone(),
                detail: batch_detail(
                    row.intent.as_str(), None, row.end_sesno, row_meta.reinit_cause.map(ReinitCause::as_str), row_meta.node_origin.as_ref(), false,
                ),
            });
        }
        row_meta.data_only = !model_enabled;
        meta.insert((row.dbnum, true), row_meta.clone());
        effects.push(ControlEffect::MarkTaskStarted {
            task_id: row_meta.task_id.clone(),
        });
        let epoch_id = row.epoch_id;
        let outcome = DispatchOutcome::Frozen {
            job: FrozenBatch {
                task_id: row_meta.task_id,
                project: row_meta.project,
                dbnum: row.dbnum,
                db_type: row.db_type,
                phase: row.phase,
                epoch_id: row.epoch_id,
                intent: row.intent,
                model_start_sesno: row.model_start_sesno,
                path: row_meta.path,
                file_name: row_meta.file_name,
                start_sesno: row.start_sesno,
                end_sesno: row.end_sesno,
                previous_observed_sesno: row.previous_observed_sesno,
                frozen_source_token: row_meta.frozen_source_token,
                reinit_cause: row_meta.reinit_cause,
                regen_roots: row_meta.regen_roots,
                catalogue_stamps: row_meta.catalogue_stamps,
            },
            exclusive,
        };
        let pending = queue
            .iter()
            .filter(|batch| batch.epoch_id == epoch_id)
            .map(|batch| (batch.phase, batch.state == BatchState::Running))
            .collect::<Vec<_>>();
        phase.reconcile_pending(epoch_id, pending);
        (outcome, effects)
    }

    #[must_use]
    pub fn retire_covered_window(
        &self,
        task_id: &str,
        applied: &AppliedWatermark,
    ) -> (bool, Vec<ControlEffect>) {
        let mut inner = self.lock();
        let Some(meta) = inner.meta.get(&(applied.dbnum, false)) else {
            return (false, Vec::new());
        };
        if meta.task_id != task_id
            || !applied.initialized
            || applied.owner_project.is_empty()
            || !meta.project.eq_ignore_ascii_case(&applied.owner_project)
            || meta.path != PathBuf::from(&applied.file_path)
            || inner
                .queue
                .iter()
                .any(|b| b.dbnum == applied.dbnum && b.state == BatchState::Running)
        {
            return (false, Vec::new());
        }
        let Some(index) = inner.queue.iter().position(|b| {
            b.dbnum == applied.dbnum
                && b.state == BatchState::Queued
                && b.intent == BatchIntent::ApplyWindow
                && b.db_type.eq_ignore_ascii_case(&applied.db_type)
                && b.end_sesno <= applied.applied_sesno
        }) else {
            return (false, Vec::new());
        };
        // 数据水位只能证明数据窗完成。补算沿用原任务和元数据，退出数据清单。
        if inner.queue[index].model_start_sesno.is_some() || meta.has_model_work() {
            let origin = meta.node_origin.clone();
            let has_roots = meta.has_model_work();
            let row = &mut inner.queue[index];
            let end = applied.applied_sesno;
            let floor = row.model_start_sesno.unwrap_or(end).min(end);
            let epoch = row.epoch_id;
            row.intent = BatchIntent::ModelOnly;
            row.epoch_id = 0;
            row.startup_room = false;
            row.startup_essential = false;
            row.model_start_sesno = Some(floor);
            row.start_sesno = floor.saturating_add(1).min(end);
            row.end_sesno = end;
            let effects = vec![
                ControlEffect::ReplaceQueuedRange {
                    task_id: task_id.to_owned(),
                    start_sesno: row.start_sesno,
                    start_sesno_time: None,
                    end_sesno: end,
                    end_sesno_time: None,
                },
                ControlEffect::SetTaskDetail {
                    task_id: task_id.to_owned(),
                    detail: batch_detail(
                        row.intent.as_str(),
                        row.model_start_sesno,
                        end,
                        reinit_trigger(row.intent, false),
                        origin.as_ref(), has_roots,
                    ),
                },
                ControlEffect::WakeWorkers,
            ];
            if epoch != 0 && epoch == inner.phase.epoch_id() {
                let pending = inner.queue.iter().filter(|b| b.epoch_id == epoch)
                    .map(|b| (b.phase, b.state == BatchState::Running)).collect::<Vec<_>>();
                inner.phase.reconcile_pending(epoch, pending);
            }
            return (false, effects);
        }
        let removed = inner.queue.remove(index);
        inner.meta.remove(&(applied.dbnum, false));
        let epoch_id = inner.phase.epoch_id();
        if removed.epoch_id != 0 && removed.epoch_id == epoch_id {
            let pending = inner
                .queue
                .iter()
                .filter(|batch| batch.epoch_id == epoch_id)
                .map(|batch| (batch.phase, batch.state == BatchState::Running))
                .collect::<Vec<_>>();
            inner.phase.reconcile_pending(epoch_id, pending);
        }
        let effect = ControlEffect::FinishTaskSucceeded {
            task_id: task_id.to_string(),
            result: serde_json::json!({
                "status": "already_applied",
                "applied_sesno": applied.applied_sesno,
            }),
            publish_event: false,
        };
        (true, vec![effect])
    }

    pub fn finish(&self, dbnum: u32) {
        let mut inner = self.lock();
        inner
            .queue
            .retain(|b| !(b.dbnum == dbnum && b.state == BatchState::Running));
        inner.meta.remove(&(dbnum, true));
        let epoch_id = inner.phase.epoch_id();
        let pending = inner
            .queue
            .iter()
            .filter(|batch| batch.epoch_id == epoch_id)
            .map(|batch| (batch.phase, batch.state == BatchState::Running))
            .collect::<Vec<_>>();
        inner.phase.reconcile_pending(epoch_id, pending);
    }

    #[must_use]
    pub fn record_frozen_end(
        &self,
        dbnum: u32,
        end_sesno: i32,
        end_sesno_time: Option<String>,
    ) -> (AbsorbedQueuedMeta, Vec<ControlEffect>) {
        let mut inner = self.lock();
        let Some(running_index) = inner
            .queue
            .iter()
            .position(|b| b.dbnum == dbnum && b.state == BatchState::Running)
        else {
            return (AbsorbedQueuedMeta::default(), Vec::new());
        };
        let running_intent = inner.queue[running_index].intent;
        let running_start = inner.queue[running_index].start_sesno;
        let mut running_model_start = inner.queue[running_index].model_start_sesno;
        let end_changed = inner.queue[running_index].end_sesno != end_sesno;
        if end_changed {
            inner.queue[running_index].end_sesno = end_sesno;
        }

        let mut absorbed = AbsorbedQueuedMeta::default();
        let mut absorbed_task = None;
        let mut shifted_task_id = None;
        let mut running_origin_adopted = false;
        if let Some(queued_index) = inner
            .queue
            .iter()
            .position(|b| b.dbnum == dbnum && b.state == BatchState::Queued)
        {
            let queued_intent = inner.queue[queued_index].intent;
            let queued_start = inner.queue[queued_index].start_sesno;
            let queued_end = inner.queue[queued_index].end_sesno;
            let queued_model_start = inner.queue[queued_index].model_start_sesno;
            // 普通数据窗可在冻结时通过 apply_frozen_end 接管更早的模型起点。
            // 独立模型任务不能扩展已选范围，仅数据任务不能接收任何模型工作。
            let wider_model = running_intent == BatchIntent::ModelOnly
                && queued_model_start.is_some_and(|floor| {
                    running_model_start.is_none_or(|running| running > floor)
                });
            let deferred_model = inner.meta.get(&(dbnum, true)).is_some_and(|m| m.data_only)
                && (queued_model_start.is_some()
                    || inner.meta.get(&(dbnum, false)).is_some_and(RowMeta::has_model_work));
            let keep_queued_intact = queued_intent == BatchIntent::Reinitialize
                || deferred_model
                || wider_model
                || (queued_intent == BatchIntent::ModelOnly
                    && running_intent != BatchIntent::ModelOnly)
                || (running_intent == BatchIntent::ModelOnly
                    && queued_intent != BatchIntent::ModelOnly)
                || (queued_intent == BatchIntent::ModelOnly && queued_start < running_start);
            if !keep_queued_intact {
                if queued_end <= end_sesno {
                    if running_intent != BatchIntent::ModelOnly {
                        let merged = batch_queue::earliest_floor(running_model_start, queued_model_start);
                        if merged != running_model_start {
                            running_model_start = merged;
                            inner.queue[running_index].model_start_sesno = merged;
                            absorbed.model_start_sesno = merged;
                        }
                    }
                    let queued_row = inner.queue.remove(queued_index);
                    let active_epoch = inner.phase.epoch_id();
                    if queued_row.epoch_id != 0 && queued_row.epoch_id == active_epoch {
                        if let Some(running_row) = inner
                            .queue
                            .iter_mut()
                            .find(|b| b.dbnum == dbnum && b.state == BatchState::Running)
                        {
                            if running_row.epoch_id != queued_row.epoch_id {
                                running_row.epoch_id = queued_row.epoch_id;
                                absorbed.epoch_id = Some(queued_row.epoch_id);
                            }
                        }
                        let pending = inner
                            .queue
                            .iter()
                            .filter(|batch| batch.epoch_id == active_epoch)
                            .map(|batch| (batch.phase, batch.state == BatchState::Running))
                            .collect::<Vec<_>>();
                        inner.phase.reconcile_pending(active_epoch, pending);
                    }
                    if let Some(queued_meta) = inner.meta.remove(&(dbnum, false)) {
                        let had_request = queued_model_start.is_some() || queued_meta.has_model_work();
                        absorbed_task = Some((queued_meta.task_id, had_request));
                        absorbed.regen_roots = queued_meta.regen_roots;
                        absorbed.catalogue_stamps = queued_meta.catalogue_stamps;
                        absorbed.node_origin = queued_meta.node_origin;
                        if let Some(running_meta) = inner.meta.get_mut(&(dbnum, true)) {
                            if !absorbed.regen_roots.is_empty() {
                                running_meta
                                    .regen_roots
                                    .extend(absorbed.regen_roots.iter().cloned());
                                running_meta.regen_roots.sort();
                                running_meta.regen_roots.dedup();
                            }
                            merge_catalogue_stamps(
                                &mut running_meta.catalogue_stamps,
                                &absorbed.catalogue_stamps,
                            );
                            if running_meta.node_origin.is_none() {
                                if let Some(origin) = absorbed.node_origin.clone() {
                                    running_meta.node_origin = Some(origin);
                                    running_origin_adopted = true;
                                }
                            }
                        }
                    }
                } else if queued_intent == BatchIntent::ApplyWindow && queued_start <= end_sesno {
                    inner.queue[queued_index].start_sesno = end_sesno + 1;
                    shifted_task_id = inner.meta.get(&(dbnum, false)).map(|m| m.task_id.clone());
                }
            }
        }

        let running_meta_snapshot = inner
            .meta
            .get(&(dbnum, true))
            .map(|m| (m.task_id.clone(), m.node_origin.clone(), m.reinit_cause));
        let mut effects = Vec::new();
        if let Some((task_id, running_origin, cause)) = running_meta_snapshot {
            if end_changed {
                effects.push(ControlEffect::SetFrozenRange {
                    task_id: task_id.clone(),
                    end_sesno,
                    end_sesno_time,
                });
                effects.push(ControlEffect::LinkSupersession {
                    task_id: task_id.clone(),
                });
            }
            if end_changed || running_origin_adopted || absorbed.model_start_sesno.is_some()
                || !absorbed.regen_roots.is_empty() || !absorbed.catalogue_stamps.is_empty()
            {
                effects.push(ControlEffect::SetTaskDetail {
                    task_id,
                    detail: batch_detail(
                        running_intent.as_str(),
                        running_model_start,
                        end_sesno,
                        cause.map(ReinitCause::as_str),
                        running_origin.as_ref(), inner.meta.get(&(dbnum, true)).is_some_and(RowMeta::has_model_work),
                    ),
                });
            }
        }
        if let Some(task_id) = shifted_task_id {
            effects.push(ControlEffect::SetQueuedStart {
                task_id,
                start_sesno: end_sesno + 1,
                start_sesno_time: None,
            });
        }
        if let Some((task_id, had_request)) = absorbed_task {
            let successor = inner.meta.get(&(dbnum, true)).map(|meta| &meta.task_id);
            let mut result = serde_json::json!({
                "status": "absorbed_by_running",
                "absorbed_by_task_id": successor,
            });
            if had_request && let Some(id) = successor {
                result["model_request_outcome"] = serde_json::json!("handed_off");
                result["model_successor_task_id"] = serde_json::json!(id);
            }
            effects.push(ControlEffect::FinishTaskSucceeded {
                task_id,
                result,
                publish_event: true,
            });
        }
        (absorbed, effects)
    }

    pub fn record_frozen_source(&self, dbnum: u32, running: bool, token: String) {
        if let Some(meta) = self.lock().meta.get_mut(&(dbnum, running)) {
            meta.frozen_source_token = Some(token);
        }
    }

    #[must_use]
    pub fn tag_node_origin(
        &self,
        dbnum: u32,
        origin: NodeOrigin,
    ) -> (Option<String>, Vec<ControlEffect>) {
        let mut inner = self.lock();
        let Some(row) = inner
            .queue
            .iter()
            .find(|b| b.dbnum == dbnum && b.state == BatchState::Queued)
            .cloned()
        else {
            return (None, Vec::new());
        };
        let Some(meta) = inner.meta.get_mut(&(dbnum, false)) else {
            return (None, Vec::new());
        };
        let origin = meta.node_origin.get_or_insert(origin).clone();
        let task_id = meta.task_id.clone();
        let detail = batch_detail(
            row.intent.as_str(),
            row.model_start_sesno,
            row.end_sesno,
            meta.reinit_cause.map(ReinitCause::as_str),
            Some(&origin), meta.has_model_work(),
        );
        (
            Some(task_id.clone()),
            vec![
                ControlEffect::SetTaskDetail { task_id, detail },
                ControlEffect::WakeWorkers,
            ],
        )
    }

    #[must_use]
    pub fn inherit_node_origin(&self, dbnum: u32) -> Vec<ControlEffect> {
        let origin = self.node_origin_of(dbnum, true);
        if let Some(origin) = origin {
            self.tag_node_origin(dbnum, origin).1
        } else {
            Vec::new()
        }
    }

    pub fn node_origin_of(&self, dbnum: u32, running: bool) -> Option<NodeOrigin> {
        self.lock()
            .meta
            .get(&(dbnum, running))
            .and_then(|meta| meta.node_origin.clone())
    }

    pub fn node_rows_wait_under_pause(&self) -> bool {
        let inner = self.lock();
        if !inner.paused {
            return false;
        }
        inner.queue.iter().any(|b| {
            b.state == BatchState::Queued
                && inner
                    .meta
                    .get(&(b.dbnum, false))
                    .is_some_and(|meta| meta.node_origin.is_some())
        })
    }

    pub fn pause(&self) {
        self.lock().paused = true;
    }

    #[must_use]
    pub fn resume(&self) -> Vec<ControlEffect> {
        self.lock().paused = false;
        vec![ControlEffect::WakeWorkers]
    }

    #[must_use]
    pub fn set_paused_in_memory(&self, paused: bool) -> Vec<ControlEffect> {
        if paused {
            self.pause();
            Vec::new()
        } else {
            self.resume()
        }
    }

    pub fn is_paused(&self) -> bool {
        self.lock().paused
    }

    pub fn is_auto_work_armed(&self) -> bool {
        self.lock().auto_work_armed
    }

    pub fn set_auto_work_armed(&self, armed: bool) {
        self.lock().auto_work_armed = armed;
    }

    #[must_use]
    pub fn arm_auto_work(&self) -> Vec<ControlEffect> {
        let mut inner = self.lock();
        if !inner.auto_work_armed {
            inner.auto_work_armed = true;
            vec![
                ControlEffect::PrintLine(
                    "检测到真实增量触发：本进程开始消化持久积压（房间重算 / 模型单元）".to_string(),
                ),
                ControlEffect::WakeWorkers,
            ]
        } else {
            Vec::new()
        }
    }

    pub fn begin_data_write(&self, dbnum: u32) -> DataWriteGuard<'_> {
        self.lock().data_writing_dbnums.insert(dbnum);
        DataWriteGuard { plane: self, dbnum }
    }

    pub fn data_writing_dbnums(&self) -> Vec<u32> {
        self.lock().data_writing_dbnums.iter().copied().collect()
    }

    pub fn is_batch_running(&self, dbnum: u32) -> bool {
        self.lock().meta.contains_key(&(dbnum, true))
    }

    pub fn lift_model_retry_blockers(&self, dbnum: u32) -> usize {
        self.lock().phase.lift_model_retry_blockers(dbnum)
    }

    pub fn running_data_dbnums(&self) -> BTreeSet<u32> {
        self.lock()
            .queue
            .iter()
            .filter(|b| b.state == BatchState::Running)
            .map(|b| b.dbnum)
            .collect()
    }

    pub fn snapshot(&self) -> Vec<QueueRow> {
        let inner = self.lock();
        snapshot_from_inner(&inner)
    }

    pub fn panel_rows(
        &self,
        task_cells: &HashMap<String, TaskRowCells>,
        link: &LinkGateState,
    ) -> Vec<Value> {
        self.panel_snapshot(task_cells, link, false).0
    }

    /// 默认完整保留旧接口。紧凑视图按目标阶段只写一次依赖列表。
    pub fn panel_snapshot(
        &self,
        task_cells: &HashMap<String, TaskRowCells>,
        link: &LinkGateState,
        compact: bool,
    ) -> (Vec<Value>, BTreeMap<&'static str, Vec<u32>>) {
        let inner = self.lock();
        let paused = inner.paused;
        let exemptions = paused.then(|| PauseExemptions::of(&inner.queue, &inner.meta));
        let blockers = inner.phase.blockers();
        let mut notes_by_id = BTreeMap::new();
        let mut phase_dependencies = BTreeMap::new();
        let no_dependencies = std::sync::Arc::new(Vec::new());
        for b in &inner.queue {
            let running = b.state == BatchState::Running;
            let Some(meta) = inner.meta.get(&(b.dbnum, running)) else {
                continue;
            };
            let blocked = !inner.phase.allows_dbnum(b.phase, b.epoch_id, Some(b.dbnum));
            let waiting_on_list = if blocked {
                phase_dependencies.entry(b.phase)
                    .or_insert_with(|| std::sync::Arc::new(waiting_on(&inner.queue, b, blockers)))
                    .clone()
            } else {
                no_dependencies.clone()
            };
            let pause_release = exemptions.as_ref().and_then(|exemptions| {
                if running {
                    if meta.node_origin.is_some() {
                        Some("node_generate")
                    } else if b.startup_essential {
                        Some("startup")
                    } else if batch_queue::is_startup_room(b) {
                        Some("startup_room")
                    } else if batch_queue::is_essential_first_load(b) {
                        Some("essential")
                    } else if batch_queue::is_manual_meta_reinit(b) {
                        Some("manual_reinit")
                    } else if exemptions
                        .latest_tagged_phase
                        .is_some_and(|phase| b.phase < phase)
                    {
                        Some("prerequisite")
                    } else {
                        None
                    }
                } else if exemptions.admits(b) {
                    Some(if exemptions.tagged.contains(&b.dbnum) {
                        "node_generate"
                    } else if b.startup_essential {
                        "startup"
                    } else if batch_queue::is_startup_room(b) {
                        "startup_room"
                    } else if batch_queue::is_essential_first_load(b) {
                        "essential"
                    } else if batch_queue::is_manual_meta_reinit(b) {
                        "manual_reinit"
                    } else {
                        "prerequisite"
                    })
                } else {
                    None
                }
            });
            let waiting_on_link = if running || b.held {
                None
            } else {
                match dispatch_gate(paused, pause_release.is_some(), link) {
                    DispatchGate::Link(wait) => Some(wait),
                    DispatchGate::Open | DispatchGate::Paused => None,
                }
            };
            notes_by_id.insert(
                meta.task_id.clone(),
                RowNotes {
                    source: row_source(meta),
                    origin_refno: meta.node_origin.as_ref().map(|origin| origin.refno.clone()),
                    startup_essential: b.startup_essential,
                    startup_room: b.startup_room,
                    pause_release,
                    waiting_on: waiting_on_list,
                    waiting_on_link,
                    active_gate: if running { None } else { inner.phase.active_gate(b.phase) },
                },
            );
        }
        let rows = snapshot_from_inner(&inner);
        // 依赖列表按阶段共享；JSON 展开与逐行格式化不占用队列锁。
        drop(inner);
        let rows = rows.iter()
            .map(|row| {
                panel_row(
                    row,
                    task_cells.get(&row.task_id),
                    notes_by_id.get(&row.task_id),
                    compact,
                )
            })
            .collect();
        drop(notes_by_id);
        let dependencies = phase_dependencies.into_iter()
            .filter(|(_, list)| compact && !list.is_empty())
            .map(|(phase, list)| (phase.as_str(), std::sync::Arc::unwrap_or_clone(list)))
            .collect();
        (rows, dependencies)
    }

    pub fn dbnum_ingest_state(&self, dbnum: u32) -> DbnumIngestState {
        let inner = self.lock();
        if let Some(row) = inner.queue.iter().find(|b| b.dbnum == dbnum) {
            let state = match (row.state == BatchState::Running, row.held) {
                (true, _) => "running",
                (false, true) => "held",
                (false, false) => "queued",
            };
            return DbnumIngestState::Queued { state };
        }
        if inner.phase.data_ready() {
            DbnumIngestState::Settled
        } else {
            DbnumIngestState::DataFaceInitializing {
                phase: inner.phase.current_phase().map(DataPhase::as_str),
            }
        }
    }

    // ---- Failure ledger & idle panic operations ----

    pub fn record_idle_panic(&self, reason: &str, now_rfc3339: &str) -> u32 {
        self.lock().idle_panic.record(reason, now_rfc3339)
    }

    pub fn clear_idle_panic_streak(&self) {
        self.lock().idle_panic.clear_streak();
    }

    pub fn idle_panic_parked(&self) -> bool {
        self.lock().idle_panic.parked()
    }

    pub fn idle_round_panic_snapshot(&self) -> Option<Value> {
        self.lock().idle_panic.snapshot()
    }

    pub fn batch_failure_parked(&self, dbnum: u32, file_latest_sesno: i32) -> Option<ParkedVerdict> {
        self.lock().failures.parked_streak(dbnum, file_latest_sesno)
    }

    pub fn batch_failure_backoff(
        &self,
        dbnum: u32,
        file_latest_sesno: i32,
        now: Instant,
    ) -> Option<BackoffVerdict> {
        self.lock()
            .failures
            .backoff(dbnum, file_latest_sesno, now)
    }

    pub fn is_batch_failure_blocked_for_end(
        &self,
        dbnum: u32,
        file_latest_sesno: i32,
        now: Instant,
    ) -> bool {
        self.lock()
            .failures
            .is_blocked_for_end(dbnum, file_latest_sesno, now)
    }

    pub fn peek_batch_failure(
        &self,
        dbnum: u32,
        file_latest_sesno: i32,
    ) -> Option<BatchFailurePeek> {
        self.lock().failures.peek(dbnum, file_latest_sesno)
    }

    pub fn reset_batch_failure(&self, dbnum: u32) {
        self.lock().failures.clear(dbnum);
    }

    pub fn release_batch_failure(&self, dbnum: u32) -> Option<ReleasedBatchFailure> {
        self.lock().failures.release(dbnum)
    }

    pub fn note_completed_apply_window(
        &self,
        dbnum: u32,
        applied_before: i32,
        applied_after: i32,
        now: Instant,
    ) {
        self.lock()
            .failures
            .note_completed_apply_window(dbnum, applied_before, applied_after, now);
    }

    pub fn clear_completed_apply_window(&self, dbnum: u32) {
        self.lock().failures.clear_completed_apply_window(dbnum);
    }

    pub fn apply_window_already_completed(
        &self,
        dbnum: u32,
        applied_before: i32,
        file_latest_sesno: i32,
        now: Instant,
    ) -> Option<i32> {
        self.lock()
            .failures
            .apply_window_already_completed(dbnum, applied_before, file_latest_sesno, now)
    }

    pub fn note_whole_library_failure(
        &self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
        now_rfc3339: &str,
        limit: usize,
    ) -> WholeLibraryRun {
        self.lock()
            .failures
            .record_whole_library_failure(dbnum, end_sesno, reason, now_rfc3339, limit)
    }

    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn record_batch_failure(
        &self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
        cause: ParkCause,
        phase: DataPhase,
        now: Instant,
        now_rfc3339: &str,
    ) -> (u32, Vec<ControlEffect>) {
        let park_after = match cause {
            ParkCause::DataBatch => failure::data_batch_park_after(phase),
            ParkCause::ModelOnly | ParkCause::WholeLibraryRetryLimit => failure::DATA_BATCH_PARK_AFTER,
        };
        let mut inner = self.lock();
        let streak = inner.failures.record_caused(
            dbnum,
            end_sesno,
            reason,
            now_rfc3339,
            cause,
            park_after,
        );
        let wait = (cause == ParkCause::DataBatch && streak < park_after)
            .then(|| essential::retry_backoff(streak))
            .flatten();
        if let Some(wait) = wait {
            inner.failures.hold_until(dbnum, now + wait);
            inner.essential.note_failed(dbnum, streak, now);
        } else if cause == ParkCause::DataBatch {
            inner.essential.note_failed(dbnum, streak, now);
        }
        let msg = failure::format_batch_failure_log_message(
            dbnum, end_sesno, reason, cause, streak, park_after, wait,
        );
        let effects = vec![
            ControlEffect::LogError(msg.clone()),
            ControlEffect::PrintLine(msg),
        ];
        (streak, effects)
    }

    #[must_use]
    pub fn record_failure_barrier(
        &self,
        epoch_id: u64,
        park_cause: ParkCause,
        streak: u32,
        blocker: PhaseBlocker,
    ) -> Vec<ControlEffect> {
        let mut inner = self.lock();
        // 已排好的新窗口与失败后才发现的新窗口使用同一条放行规则。
        // 只跳过这一次将要添加的阻断，保留其他来源的阻断以及同版本的退避。
        if park_cause == ParkCause::DataBatch
            && blocker.dbnum_scoped
            && let Some(dbnum) = blocker.dbnum
            && let Some(failure) = inner.failures.peek(dbnum, 0)
            && inner.queue.iter().any(|row| {
                row.dbnum == dbnum && row.epoch_id == epoch_id && row.phase == blocker.phase
                    && row.state == BatchState::Queued && !row.held
                    && row.intent != BatchIntent::ModelOnly && row.end_sesno > failure.end_sesno
            })
        {
            return vec![ControlEffect::WakeWorkers];
        }
        if blocker.phase == DataPhase::Meta
            && park_cause == ParkCause::DataBatch
            && streak >= failure::data_batch_park_after(DataPhase::Meta)
        {
            if let Some(dbnum) = blocker.dbnum {
                inner.phase.lift_scoped_blockers(epoch_id, dbnum);
            }
            let skip_msg = format!(
                "dbnum={} 必备数据批次已连续失败 {streak} 次，已跳过并记录日志（不阻断后续阶段与部署）；\
                 原因：{}（完整记录见 logs/batch-failures-*.jsonl 与 /api/v1/batch-failures）",
                blocker.dbnum.unwrap_or(0),
                blocker.message
            );
            vec![
                ControlEffect::LogError(skip_msg.clone()),
                ControlEffect::PrintLine(skip_msg),
            ]
        } else {
            inner.phase.mark_failed(epoch_id, blocker);
            Vec::new()
        }
    }

    pub fn batch_failure_snapshot(&self, now: Instant) -> Option<Value> {
        self.lock().failures.failure_snapshot(now)
    }

    pub fn whole_library_retry_snapshot(&self) -> Option<Value> {
        self.lock().failures.whole_library_snapshot()
    }

    // ---- Essential book operations ----

    pub fn begin_essential_startup(&self) {
        self.lock().essential.begin_startup();
    }

    pub fn mark_essential_not_applicable(&self, reason: &str) {
        self.lock().essential.mark_not_applicable(reason);
    }

    pub fn essential_startup_pending(&self) -> bool {
        self.lock().essential.pending()
    }

    pub fn record_essential_sweep(
        &self,
        full: bool,
        observations: Vec<Observation>,
        unidentified: Vec<String>,
        blocked: Vec<String>,
        now: Instant,
    ) -> Vec<u32> {
        let mut inner = self.lock();
        inner.essential.note_blocked(full, blocked, now);
        inner
            .essential
            .record_sweep(full, observations, unidentified, now)
    }

    pub fn record_essential_sweep_failure(&self, reason: String) {
        self.lock().essential.record_sweep_failure(reason);
    }

    pub fn seed_essential_known(&self, known: impl IntoIterator<Item = (String, KnownLibrary)>) {
        self.lock().essential.seed_known(known);
    }

    pub fn essential_known_at(&self, path: &std::path::Path) -> Option<KnownLibrary> {
        self.lock().essential.known_at(&path.to_string_lossy())
    }

    pub fn note_essential_failed(&self, dbnum: u32, streak: u32, now: Instant) {
        self.lock().essential.note_failed(dbnum, streak, now);
    }

    pub fn take_essential_due_retry(&self, now: Instant) -> bool {
        self.lock().essential.take_due_retry(now)
    }

    pub fn essential_retry_lap_done(&self) {
        self.lock().essential.retry_lap_done();
    }

    pub fn essential_retry_wait(&self, now: Instant) -> Option<Duration> {
        self.lock().essential.retry_wait(now)
    }

    pub fn note_essential_applied(&self, dbnum: u32, applied_sesno: i32) {
        self.lock().essential.note_applied(dbnum, applied_sesno);
    }

    pub fn poll_essential_startup(
        &self,
        cap: Duration,
        now: Instant,
        now_rfc3339: &str,
    ) -> StartupPoll {
        let mut inner = self.lock();
        let sights = live_sights_from_inner(&inner);
        inner
            .essential
            .poll_startup(&sights, cap, now, now_rfc3339)
    }

    pub fn essential_health(&self) -> Value {
        let inner = self.lock();
        let sights = live_sights_from_inner(&inner);
        inner.essential.health(&sights)
    }

    // ---- Stall diagnostics ----

    pub fn inspect_stalls(
        &self,
        row_contexts: &HashMap<String, StallRowContext>,
        link: &LinkGateState,
        data_incremental: bool,
        model_incremental: bool,
        worker_alive: bool,
        worker_idle_secs: Option<u64>,
        now_secs: i64,
        now_rfc3339: &str,
    ) -> Vec<Value> {
        let mut inner = self.lock();
        let rows = snapshot_from_inner(&inner);
        let init = inner.phase.snapshot();
        let gate = StallGateContext {
            paused: inner.paused,
            auto_work_armed: inner.auto_work_armed,
            data_incremental,
            model_incremental,
            link_open: matches!(link, LinkGateState::Open),
            room_resident_pending: inner.phase.active_gate(DataPhase::Design) == Some("room_resident"),
            full_model_running: init.model_in_flight,
            worker_alive,
            worker_idle_secs,
        };
        let pause_exempt_dbnums: HashSet<u32> = if inner.paused {
            let exemptions = PauseExemptions::of(&inner.queue, &inner.meta);
            inner
                .queue
                .iter()
                .filter(|b| b.state == BatchState::Queued && !b.held && exemptions.admits(b))
                .map(|b| b.dbnum)
                .collect()
        } else {
            HashSet::new()
        };
        inner.stall.inspect_rows(
            &rows,
            row_contexts,
            gate,
            &pause_exempt_dbnums,
            &init,
            now_secs,
            now_rfc3339,
        )
    }
}

fn snapshot_from_inner(inner: &ControlPlaneInner) -> Vec<QueueRow> {
    let current_phase_fallback = inner.phase.current_phase().map(DataPhase::as_str).unwrap_or("manifest");
    inner
        .queue
        .iter()
        .map(|b| {
            let running = b.state == BatchState::Running;
            let meta = inner.meta.get(&(b.dbnum, running));
            let task_id = meta.map(|m| m.task_id.clone()).unwrap_or_default();
            QueueRow {
                task_id,
                dbnum: b.dbnum,
                db_type: b.db_type.clone(),
                phase: b.phase.as_str(),
                epoch_id: b.epoch_id,
                blocked_by_phase: (!inner.phase.allows_dbnum(b.phase, b.epoch_id, Some(b.dbnum)))
                    .then_some(current_phase_fallback),
                intent: b.intent.as_str(),
                reinit_trigger: meta.and_then(|m| m.reinit_cause).map(ReinitCause::as_str),
                model_start_sesno: b.model_start_sesno,
                state: match (running, b.held) {
                    (true, _) => "running",
                    (false, true) => "held",
                    (false, false) => "queued",
                },
                start_sesno: b.start_sesno,
                end_sesno: b.end_sesno,
            }
        })
        .collect()
}

fn live_sights_from_inner(inner: &ControlPlaneInner) -> Sights {
    let mut rows: BTreeMap<u32, RowSight> = BTreeMap::new();
    for b in &inner.queue {
        if !inner.essential.libraries.contains_key(&b.dbnum) {
            continue;
        }
        let sight = if b.state == BatchState::Running {
            RowSight::Running
        } else if b.held {
            RowSight::Held
        } else {
            RowSight::Queued
        };
        let have = rows.entry(b.dbnum).or_insert(sight);
        if sight == RowSight::Running {
            *have = sight;
        }
    }
    let failures = inner
        .essential
        .libraries
        .values()
        .filter_map(|library| {
            inner
                .failures
                .peek(library.dbnum, library.file_sesno)
                .map(|peek| {
                    (
                        library.dbnum,
                        FailureSight {
                            streak: peek.streak,
                            parked: peek.parked,
                            reason: peek.last_reason,
                        },
                    )
                })
        })
        .collect();
    let init = inner.phase.snapshot();
    let phase_blocked = if init.status == "blocked" && init.current_phase == Some(DataPhase::Meta.as_str()) {
        init.blocked_by
            .iter()
            .filter(|blocker| blocker.phase == DataPhase::Meta && blocker.blocks_whole_phase())
            .map(|blocker| blocker.message.clone())
            .collect()
    } else {
        Vec::new()
    };
    Sights {
        rows,
        failures,
        paused: inner.paused,
        phase_blocked,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::essential::Sighting;

    fn found(dbnum: u32, applied: i32, latest: i32) -> DiscoveredBatch {
        let at = |sesno: i32| Some(format!("2026-08-07T10:{:02}:00+08:00", sesno % 60));
        DiscoveredBatch {
            project: "P".into(),
            dbnum,
            db_type: "DESI".into(),
            phase: DataPhase::Design,
            epoch_id: 0,
            intent: BatchIntent::ApplyWindow,
            model_start_sesno: None,
            path: PathBuf::from(format!("D:/proj/db{dbnum}")),
            file_name: format!("db{dbnum}"),
            applied_sesno: applied,
            file_latest_sesno: latest,
            previous_observed_sesno: applied,
            first_pending_sesno_time: at(applied + 1),
            file_latest_sesno_time: at(latest),
            reinit_requested: false,
            regen_roots: Vec::new(),
            catalogue_stamps: BTreeMap::new(),
        }
    }

    fn plane() -> BatchControlPlane {
        BatchControlPlane::new(ControlPlaneConfig {
            startup_autorun: true,
            ..Default::default()
        })
    }

    fn next_id() -> impl FnMut() -> String {
        let mut seq = 0u64;
        move || {
            seq += 1;
            format!("db-test-{seq}")
        }
    }

    #[test]
    fn mixed_requests_keep_the_data_gate_and_earliest_model_floor_in_either_order() {
        for gated in [false, true] {
            for model_first in [false, true] {
                for floor in [None, Some(0), Some(9)] {
                    let cp = plane();
                    let mut id = next_id();
                    let epoch = cp.begin_discovery();
                    let blockers = gated.then(|| PhaseBlocker::new(DataPhase::Meta, "blocked"));
                    cp.install_manifest(epoch, [DataPhase::Design], false, blockers);
                    let window = DiscoveredBatch { epoch_id: epoch, ..found(7997, 25, 26) };
                    let model = DiscoveredBatch {
                        intent: BatchIntent::ModelOnly,
                        model_start_sesno: floor,
                        regen_roots: vec![regen("24381/4321", "EQUI")],
                        catalogue_stamps: BTreeMap::from([(6001, 12)]),
                        ..found(7997, 25, 25)
                    };
                    let requests = if model_first { [model, window] } else { [window, model] };
                    for request in requests {
                        let (out, _) = cp.enqueue(&request, false, "t", &mut id);
                        assert_eq!(out.entered_epoch, request.intent == BatchIntent::ApplyWindow);
                    }
                    let rows = cp.snapshot();
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0].epoch_id, epoch);
                    assert_eq!(rows[0].intent, "apply_window");
                    assert_eq!(rows[0].model_start_sesno, Some(floor.unwrap_or(0)));
                    let job = cp.freeze_next(&LinkGateState::Open).0;
                    assert_eq!(job.is_none(), gated);
                    if let Some(job) = job {
                        assert_eq!((job.start_sesno, job.end_sesno), (26, 26));
                        assert_eq!(job.regen_roots, [regen("24381/4321", "EQUI")]);
                        assert_eq!(job.catalogue_stamps[&6001], 12);
                    }
                }
            }
        }
    }

    #[test]
    fn covered_data_detaches_explicit_model_work_from_the_data_manifest() {
        for floor in [None, Some(0), Some(12)] {
            let cp = plane();
            let mut id = next_id();
            let epoch = cp.begin_discovery();
            cp.install_manifest(epoch, [DataPhase::Design], false, []);
            let window = DiscoveredBatch {
                epoch_id: epoch,
                model_start_sesno: floor,
                regen_roots: vec![regen("24381/4321", "EQUI")],
                catalogue_stamps: BTreeMap::from([(6001, 12)]),
                ..found(7997, 25, 26)
            };
            let (out, _) = cp.enqueue(&window, false, "t", &mut id);
            let active = cp.begin_discovery();
            cp.install_manifest(active, [], false, []);
            let applied = AppliedWatermark {
                dbnum: 7997,
                initialized: true,
                owner_project: window.project.clone(),
                db_type: window.db_type.clone(),
                file_path: window.path.display().to_string(),
                applied_sesno: 28,
            };
            let (retired, effects) = cp.retire_covered_window(&out.info.task_id, &applied);
            assert!(!retired);
            assert!(!effects.iter().any(|e| matches!(e, ControlEffect::FinishTaskSucceeded { .. })));
            assert_eq!(cp.snapshot()[0].epoch_id, 0);
            assert_eq!(cp.adopt_stale_rows(active).1, 0);
            let job = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            assert_eq!(job.task_id, out.info.task_id);
            assert_eq!(job.intent, BatchIntent::ModelOnly);
            assert_eq!(job.epoch_id, 0);
            assert_eq!(job.model_start_sesno, Some(floor.unwrap_or(28)));
            assert_eq!(job.start_sesno, (floor.unwrap_or(28) + 1).min(28));
            assert_eq!(job.end_sesno, 28);
            assert_eq!(job.regen_roots, window.regen_roots);
            assert_eq!(job.catalogue_stamps, window.catalogue_stamps);
        }
    }

    #[test]
    fn widening_the_frozen_window_carries_the_absorbed_model_request_to_the_worker() {
        for floor in [None, Some(0), Some(9)] {
            let cp = plane();
            let mut id = next_id();
            let _ = cp.enqueue(&found(7997, 25, 26), false, "t", &mut id);
            let mut running = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            let _ = cp.enqueue(&found(7997, 26, 28), false, "t", &mut id);
            let model = DiscoveredBatch {
                intent: BatchIntent::ModelOnly,
                model_start_sesno: floor,
                regen_roots: vec![regen("24381/4321", "EQUI")],
                ..found(7997, 25, 25)
            };
            let _ = cp.enqueue(&model, false, "t", &mut id);
            let (absorbed, _) = cp.record_frozen_end(7997, 29, None);
            running.apply_frozen_end(29, &absorbed);
            assert_eq!(running.model_start_sesno, Some(floor.unwrap_or(0)));
            assert_eq!(running.regen_roots, model.regen_roots);
            assert_eq!(cp.snapshot().len(), 1);
            assert_eq!(cp.snapshot()[0].model_start_sesno, running.model_start_sesno);
        }
    }

    #[test]
    fn truncated_window_queues_the_exact_remainder_including_any_later_work() {
        for later in [None, Some(BatchIntent::ApplyWindow), Some(BatchIntent::ModelOnly)] {
            let cp = plane();
            let mut id = next_id();
            let request = DiscoveredBatch {
                model_start_sesno: Some(0),
                catalogue_stamps: BTreeMap::from([(6001, 12)]),
                ..found(7997, 25, 90)
            };
            let _ = cp.enqueue(&request, false, "t", &mut id);
            let job = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            cp.record_frozen_source(7997, true, "session-90".into());
            let existing = later.map(|intent| {
                let next = DiscoveredBatch {
                    intent,
                    model_start_sesno: Some(19),
                    regen_roots: vec![regen("24381/4321", "EQUI")],
                    ..found(7997, 25, 105)
                };
                let task_id = cp.enqueue(&next, false, "t", &mut id).0.info.task_id;
                cp.record_frozen_source(7997, false, "session-105".into());
                task_id
            });
            let remainder = DiscoveredBatch { applied_sesno: 50, ..request };
            let (out, _) = cp.enqueue_remainder(&job.task_id, &remainder, "t", &mut id);
            if let Some(task_id) = existing {
                assert_eq!(out.info.task_id, task_id);
            }
            assert_eq!(cp.snapshot().len(), 2);
            assert!(cp.freeze_next(&LinkGateState::Open).0.is_none());
            cp.finish(7997);
            let job = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            assert_eq!(job.intent, BatchIntent::ApplyWindow);
            assert_eq!(job.start_sesno, 51);
            assert_eq!(job.end_sesno, if later.is_some() { 105 } else { 90 });
            assert_eq!(
                job.frozen_source_token.as_deref(),
                Some(if later.is_some() { "session-105" } else { "session-90" }),
            );
            assert_eq!(job.model_start_sesno, Some(0));
            assert_eq!(job.catalogue_stamps[&6001], 12);
            assert_eq!(!job.regen_roots.is_empty(), later.is_some());
        }
    }

    #[test]
    fn widening_an_already_queued_remainder_requires_a_fresh_capture() {
        let cp = plane();
        let mut id = next_id();
        let _ = cp.enqueue(&found(7997, 25, 90), false, "t", &mut id);
        let running = cp.freeze_next(&LinkGateState::Open).0.unwrap();
        cp.record_frozen_source(7997, true, "session-90".into());
        let _ = cp.enqueue_remainder(&running.task_id, &found(7997, 50, 90), "t", &mut id);
        let _ = cp.enqueue(&found(7997, 50, 105), false, "t", &mut id);
        cp.finish(7997);
        let next = cp.freeze_next(&LinkGateState::Open).0.unwrap();
        assert_eq!((next.start_sesno, next.end_sesno), (51, 105));
        assert!(next.frozen_source_token.is_none());
    }

    #[test]
    fn standalone_model_request_waits_for_prerequisites_then_runs_without_a_design_manifest() {
        let cp = plane();
        let mut id = next_id();
        let epoch_id = cp.begin_discovery();
        let model = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(0),
            ..found(8000, 728, 728)
        };
        let _ = cp.enqueue(&model, false, "t", &mut id);
        assert!(cp.freeze_next(&LinkGateState::Open).0.is_none());
        cp.install_manifest(epoch_id, [DataPhase::Meta], false, []);
        assert_eq!(cp.snapshot()[0].blocked_by_phase, Some("meta"));
        let meta = DiscoveredBatch {
            phase: DataPhase::Meta, db_type: "SYST".into(), epoch_id, ..found(8191, 100, 101)
        };
        let _ = cp.enqueue(&meta, false, "t", &mut id);
        let cells = HashMap::new();
        let (compact, deps) = cp.panel_snapshot(&cells, &LinkGateState::Open, true);
        let full = cp.panel_rows(&cells, &LinkGateState::Open);
        let row = compact.iter().find(|r| r["dbnum"] == 8000).unwrap();
        let old = full.iter().find(|r| r["dbnum"] == 8000).unwrap();
        assert!(row.get("waiting_on").is_none());
        assert_eq!(row["waiting_on_count"], 1);
        assert_eq!(deps[row["waiting_on_phase"].as_str().unwrap()], vec![8191]);
        assert_eq!(old["waiting_on"], serde_json::json!([8191]));
        assert_eq!(cp.freeze_next(&LinkGateState::Open).0.unwrap().dbnum, 8191);
        cp.finish(8191);
        assert!(cp.freeze_next(&LinkGateState::Open).0.is_none());
        cp.install_manifest(epoch_id, [], false, []);
        cp.begin_room_resident_gate();
        assert_eq!(cp.panel_rows(&cells, &LinkGateState::Open)[0]["waiting_on_gate"], "room_resident");
        assert!(cp.freeze_next(&LinkGateState::Open).0.is_none());
        cp.release_room_resident_gate();
        assert!(cp.begin_full_model());
        assert!(cp.freeze_next(&LinkGateState::Open).0.is_none());
        cp.end_full_model();
        assert!(cp.freeze_next(&LinkGateState::Open).0.unwrap().requests_full_model());
    }

    #[test]
    fn only_a_newer_data_successor_can_bypass_a_failed_window() {
        for (end, intent, runnable) in [
            (727, BatchIntent::Reinitialize, false),
            (728, BatchIntent::ModelOnly, false),
            (728, BatchIntent::ApplyWindow, true),
        ] {
            let cp = plane();
            let mut id = next_id();
            let epoch_id = cp.begin_discovery();
            cp.install_manifest(epoch_id, [DataPhase::Design], false, []);
            let first = DiscoveredBatch { epoch_id, ..found(8000, 726, 727) };
            let _ = cp.enqueue(&first, false, "t", &mut id);
            let _job = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            let later = DiscoveredBatch {
                epoch_id, intent, model_start_sesno: (intent != BatchIntent::ApplyWindow).then_some(0),
                ..found(8000, 726, end)
            };
            let _ = cp.enqueue(&later, false, "t", &mut id);
            let (streak, _) = cp.record_batch_failure(8000, 727, "stale", ParkCause::DataBatch,
                DataPhase::Design, Instant::now(), "t");
            let _ = cp.record_failure_barrier(epoch_id, ParkCause::DataBatch, streak,
                PhaseBlocker::new(DataPhase::Design, "failed").scoped_to(8000));
            cp.finish(8000);
            assert_eq!(cp.freeze_next(&LinkGateState::Open).0.is_some(), runnable, "{intent:?}");
            assert!(!cp.data_ready());
        }
    }

    #[test]
    fn model_merge_cannot_bypass_a_data_epoch_or_its_gates() {
        for gate in ["meta", "room", "full", "failed"] {
            for model_first in [false, true] {
                for floor in [Some(0), None, Some(728)] {
                    let cp = plane();
                    let mut id = next_id();
                    let epoch_id = cp.begin_discovery();
                    if gate == "full" {
                        cp.install_manifest(epoch_id, [], false, []);
                        assert!(cp.begin_full_model());
                    }
                    if gate == "room" {
                        cp.begin_room_resident_gate();
                    }
                    let mut phases = vec![DataPhase::Design];
                    if gate == "meta" {
                        phases.push(DataPhase::Meta);
                    }
                    cp.install_manifest(epoch_id, phases, false, []);
                    if gate == "failed" {
                        cp.mark_phase_failed(epoch_id, PhaseBlocker::new(DataPhase::Design, "failed").scoped_to(8000));
                    }
                    let data = DiscoveredBatch { epoch_id, ..found(8000, 725, 728) };
                    let model = DiscoveredBatch {
                        intent: BatchIntent::ModelOnly,
                        model_start_sesno: floor,
                        regen_roots: vec![regen("24384/24776", "EQUI")],
                        ..found(8000, 728, 728)
                    };
                    let requests = if model_first { [&model, &data] } else { [&data, &model] };
                    for request in requests {
                        let _ = cp.enqueue(request, false, "t", &mut id);
                    }
                    let rows = cp.snapshot();
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0].epoch_id, epoch_id, "{gate}, model_first={model_first}");
                    assert_eq!(rows[0].intent, "apply_window");
                    if gate == "meta" {
                        let meta = DiscoveredBatch {
                            epoch_id,
                            phase: DataPhase::Meta,
                            db_type: "SYST".into(),
                            ..found(8191, 1455, 1456)
                        };
                        let _ = cp.enqueue(&meta, false, "t", &mut id);
                        assert_eq!(cp.freeze_next(&LinkGateState::Open).0.unwrap().dbnum, 8191);
                    } else {
                        assert!(cp.freeze_next(&LinkGateState::Open).0.is_none(), "{gate}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_remainder_reuses_only_the_source_for_its_own_target() {
        for later in ["none", "before", "after"] {
            let cp = plane();
            let mut id = next_id();
            let _ = cp.enqueue(&found(8000, 725, 728), false, "t", &mut id);
            let running = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            cp.record_frozen_source(8000, true, "source-728".into());
            if later == "before" {
                let _ = cp.enqueue(&found(8000, 725, 730), false, "save", &mut id);
                cp.record_frozen_source(8000, false, "source-730".into());
            }
            let _ = cp.enqueue_remainder(&running.task_id, &found(8000, 726, 728), "slice", &mut id);
            if later == "after" {
                let _ = cp.enqueue(&found(8000, 726, 730), false, "save", &mut id);
            }
            cp.finish(8000);
            let next = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            assert_eq!(next.start_sesno, 727);
            let expected = match later {
                "before" => (730, Some("source-730")),
                "after" => (730, None),
                _ => (728, Some("source-728")),
            };
            assert_eq!((next.end_sesno, next.frozen_source_token.as_deref()), expected, "{later}");
        }
    }

    #[test]
    fn deferred_model_work_does_not_hold_the_data_manifest_open() {
        let cp = plane();
        let mut id = next_id();
        let epoch_id = cp.begin_discovery();
        let window = DiscoveredBatch {
            epoch_id, model_start_sesno: Some(0), ..found(8000, 725, 727)
        };
        cp.install_manifest(epoch_id, [DataPhase::Design], false, []);
        let _ = cp.enqueue(&window, false, "t", &mut id);
        let (outcome, _) = cp.next_dispatch_with_model_stage(
            true, &LinkGateState::Open, |_| false, false, &mut id,
        );
        assert!(matches!(outcome, DispatchOutcome::Frozen { .. }));
        // An overlapping watch scan while the data half is writing must not
        // turn the deferred model-only row into a data-phase obligation.
        let repeated = DiscoveredBatch { model_start_sesno: None, ..window.clone() };
        let (joined, _) = cp.enqueue(&repeated, false, "t", &mut id);
        assert!(!joined.entered_epoch, "covered data reattached the deferred model");
        assert_eq!(joined.info.epoch_id, 0);
        cp.finish(8000);
        assert!(cp.data_ready(), "模型暂停时数据阶段应已完成");
        let later = cp.begin_discovery();
        cp.install_manifest(later, [], false, []);
        assert_eq!(cp.adopt_stale_rows(later).1, 0);
        assert!(cp.data_ready());
        assert_eq!(cp.snapshot().len(), 1);
        let next = cp.freeze_next(&LinkGateState::Open).0.unwrap();
        assert!(next.requests_full_model());
    }

    #[test]
    fn truncated_window_requeues_from_the_committed_end_with_its_full_rebuild() {
        for later in [None, Some(730)] {
            let cp = plane();
            let mut id = next_id();
            let window = DiscoveredBatch {
                model_start_sesno: Some(0), ..found(8000, 725, 728)
            };
            let _ = cp.enqueue(&window, false, "t", &mut id);
            let first = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            assert!(first.requests_full_model());
            if let Some(end) = later {
                let _ = cp.enqueue(&found(8000, 725, end), false, "later", &mut id);
            }
            let rest = DiscoveredBatch { applied_sesno: 726, ..window };
            let (next, _) = cp.enqueue_remainder(&first.task_id, &rest, "slice", &mut id);
            assert_ne!(next.info.task_id, first.task_id);
            assert_eq!(cp.snapshot().len(), 2);
            cp.finish(8000);
            let job = cp.freeze_next(&LinkGateState::Open).0.unwrap();
            assert!(job.requests_full_model());
            assert_eq!((job.start_sesno, job.end_sesno), (727, later.unwrap_or(728)));
        }
    }

    #[test]
    fn a_mixed_rebuild_beyond_the_frozen_end_survives_data_coverage() {
        for model_first in [false, true] {
            for floor in [None, Some(0), Some(724)] {
                let cp = plane();
                let mut id = next_id();
                let _ = cp.enqueue(&found(8000, 725, 726), false, "t0", &mut id);
                let _ = cp.freeze_next(&LinkGateState::Open);
                let model = DiscoveredBatch {
                    intent: BatchIntent::ModelOnly,
                    model_start_sesno: floor,
                    ..found(8000, 726, 726)
                };
                let data = found(8000, 726, 728);
                for request in if model_first { [&model, &data] } else { [&data, &model] } {
                    let _ = cp.enqueue(request, false, "t1", &mut id);
                }
                let queued = cp.snapshot().into_iter().find(|r| r.state == "queued").unwrap();
                assert_eq!(queued.intent, "apply_window");
                assert_eq!(queued.model_start_sesno, floor.or(Some(0)), "model_first={model_first}");
                let (_, effects) = cp.record_frozen_end(8000, 727, None);
                assert!(!effects.iter().any(|e| matches!(e, ControlEffect::FinishTaskSucceeded { .. })));
                cp.finish(8000);
                let applied = AppliedWatermark {
                    dbnum: 8000, initialized: true, owner_project: "P".into(),
                    db_type: "DESI".into(), file_path: "D:/proj/db8000".into(), applied_sesno: 728,
                };
                assert!(!cp.retire_covered_window(&queued.task_id, &applied).0);
                let job = cp.freeze_next(&LinkGateState::Open).0.expect("仍欠模型工作");
                assert_eq!(job.model_start_sesno, floor.or(Some(0)));
                assert_eq!(job.task_id, queued.task_id);
                assert_eq!(job.intent, BatchIntent::ModelOnly);
                assert_eq!(job.end_sesno, 728);
            }
        }
    }

    #[test]
    fn applied_data_alone_cannot_retire_explicit_roots_or_catalogue_stamps() {
        for with_root in [true, false] {
            let cp = plane();
            let mut data = found(8000, 726, 727);
            if with_root {
                data.regen_roots.push(regen("24384/24776", "EQUI"));
            } else {
                data.catalogue_stamps.insert(5052, 192);
            }
            let (queued, _) = cp.enqueue(&data, false, "t", next_id());
            let applied = AppliedWatermark {
                dbnum: 8000, initialized: true, owner_project: "P".into(),
                db_type: "DESI".into(), file_path: "D:/proj/db8000".into(), applied_sesno: 727,
            };
            assert!(!cp.retire_covered_window(&queued.info.task_id, &applied).0);
        }
    }

    #[test]
    fn rollback_is_independent_from_full_rebuild_in_either_order() {
        for model_first in [true, false] {
            for enabled in [true, false] {
                let cp = plane();
                let mut id = next_id();
                let rollback = DiscoveredBatch {
                    intent: BatchIntent::Reinitialize, ..found(8000, 731, 728)
                };
                let request = DiscoveredBatch {
                    intent: BatchIntent::ModelOnly, model_start_sesno: Some(0),
                    regen_roots: vec![regen("24384/24776", "EQUI")],
                    catalogue_stamps: BTreeMap::from([(6001, 12)]),
                    ..found(8000, 731, 731)
                };
                let (a, b) = if model_first { (&request, &rollback) } else { (&rollback, &request) };
                let (first, _) = cp.enqueue(a, false, "t", &mut id);
                if !model_first {
                    assert_eq!(cp.snapshot()[0].model_start_sesno, None);
                }
                let (second, _) = cp.enqueue(b, false, "t", &mut id);
                assert_eq!(first.info.task_id, second.info.task_id);
                let (dispatch, _) = cp.next_dispatch_with_model_stage(
                    true, &LinkGateState::Open, |_| false, enabled, &mut id,
                );
                let DispatchOutcome::Frozen { mut job, .. } = dispatch else { panic!("missing data") };
                assert_eq!(job.reinit_cause, Some(ReinitCause::Rollback));
                assert_eq!(job.has_model_request(), enabled);
                if !enabled {
                    assert_ne!(job.task_id, first.info.task_id);
                    cp.finish(8000);
                    job = cp.freeze_next(&LinkGateState::Open).0.unwrap();
                    assert_eq!(job.intent, BatchIntent::ModelOnly);
                    assert!(job.reinit_cause.is_none());
                }
                assert_eq!(job.task_id, first.info.task_id);
                assert!(job.requests_full_model());
                assert_eq!(job.regen_roots, request.regen_roots);
                assert_eq!(job.catalogue_stamps, request.catalogue_stamps);
            }
        }
    }

    #[test]
    fn reinitialize_preserves_queued_explicit_roots() {
        let cp = plane();
        let mut id = next_id();
        let cascade = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(727),
            regen_roots: vec![regen("24384/24776", "EQUI")],
            ..found(8000, 727, 728)
        };
        let _ = cp.enqueue(&cascade, false, "t1", &mut id);
        let reinit = DiscoveredBatch {
            intent: BatchIntent::Reinitialize,
            model_start_sesno: Some(0),
            ..found(8000, 727, 730)
        };
        let _ = cp.enqueue(&reinit, false, "t2", &mut id);

        let rows = cp.snapshot();
        assert_eq!(rows.len(), 1);
        let meta = cp
            .lock()
            .meta
            .get(&(8000, false))
            .cloned()
            .expect("queued meta");
        assert_eq!(meta.regen_roots, cascade.regen_roots);
    }

    #[test]
    fn covered_apply_window_with_regen_roots_keeps_them_behind_the_running_row() {
        let cp = plane();
        let mut id = next_id();
        let _ = cp.enqueue(&found(8000, 725, 728), false, "t1", &mut id);
        let _ = cp.freeze_next(&LinkGateState::Open);
        let covered = DiscoveredBatch {
            regen_roots: vec![regen("24384/24776", "EQUI")],
            ..found(8000, 725, 728)
        };
        let _ = cp.enqueue(&covered, false, "t2", &mut id);

        let meta = cp.lock().meta.get(&(8000, false)).cloned();
        assert_eq!(
            meta.map(|m| m.regen_roots),
            Some(vec![regen("24384/24776", "EQUI")])
        );
    }

    #[test]
    fn paused_model_stage_runs_data_and_preserves_the_original_model_request() {
        let cp = plane();
        let mut id = next_id();
        let model = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(0),
            regen_roots: vec![regen("24384/24776", "EQUI")],
            catalogue_stamps: BTreeMap::from([(5052, 192)]),
            ..found(8000, 726, 726)
        };
        let (pending, _) = cp.enqueue(&model, false, "t", &mut id);
        let _ = cp.enqueue(&found(8001, 726, 727), false, "t", &mut id);
        let dispatch = |enabled, id: &mut dyn FnMut() -> String| {
            cp.next_dispatch_with_model_stage(true, &LinkGateState::Open, |_| true, enabled, id)
        };
        let (DispatchOutcome::Frozen { job, .. }, _) = dispatch(false, &mut id) else {
            panic!("另一库应能提交数据");
        };
        assert_eq!(job.dbnum, 8001);
        cp.finish(8001);
        assert!(matches!(dispatch(false, &mut id).0, DispatchOutcome::Idle));
        let _ = cp.enqueue(&found(8000, 726, 727), false, "t", &mut id);
        let (DispatchOutcome::Frozen { job, .. }, effects) = dispatch(false, &mut id) else {
            panic!("同库合并的数据窗应能提交");
        };
        assert_eq!(job.intent, BatchIntent::ApplyWindow);
        assert_ne!(job.task_id, pending.info.task_id);
        assert_eq!(job.model_start_sesno, None);
        assert!(job.regen_roots.is_empty() && job.catalogue_stamps.is_empty());
        assert!(effects.iter().any(|e| matches!(e,
            ControlEffect::InsertQueuedTask { task_id, .. } if task_id == &job.task_id)));
        assert_eq!(cp.snapshot().len(), 2);
        let _ = cp.record_frozen_end(8000, 727, None);
        cp.finish(8000);
        assert!(matches!(dispatch(false, &mut id).0, DispatchOutcome::Idle));
        let (DispatchOutcome::Frozen { job, .. }, _) = dispatch(true, &mut id) else {
            panic!("恢复许可后仍能领取原请求");
        };
        assert_eq!(job.task_id, pending.info.task_id);
        assert_eq!(job.intent, BatchIntent::ModelOnly);
        assert_eq!((job.model_start_sesno, job.end_sesno), (Some(0), 727));
        assert_eq!(job.regen_roots, model.regen_roots);
        assert_eq!(job.catalogue_stamps, model.catalogue_stamps);
        cp.finish(8000);
        assert!(cp.snapshot().is_empty());
    }

    #[test]
    fn next_dispatch_checks_pause_then_link_gate_then_picks() {
        let cp = plane();
        let mut id = next_id();
        let _ = cp.enqueue(&found(8000, 0, 40), false, "t1", &mut id);
        let _ = cp.enqueue(&found(7997, 0, 92), false, "t2", &mut id);
        let _ = cp.tag_node_origin(
            7997,
            NodeOrigin {
                refno: "24381/535".into(),
                requested_at: "t3".into(),
                prerequisites: Vec::new(),
            },
        );
        cp.pause();

        let link_down = LinkGateState::Down {
            since_rfc3339: Some("t".into()),
            display: "down".into(),
        };
        let (d1, eff1) = cp.next_dispatch(true, &link_down, |_| false);
        assert!(matches!(d1, DispatchOutcome::Idle));
        assert!(eff1.iter().any(|e| matches!(e, ControlEffect::LogWarn(_))));

        let cells = HashMap::new();
        let rows = cp.panel_rows(&cells, &link_down);
        let row7997 = rows.iter().find(|r| r["dbnum"] == 7997).unwrap();
        let row8000 = rows.iter().find(|r| r["dbnum"] == 8000).unwrap();
        assert_eq!(row7997["pause_release"], "node_generate");
        assert_eq!(row7997["waiting_on_link"]["reason"], "down");
        assert!(row8000.get("waiting_on_link").is_none());

        let (d2, eff2) = cp.next_dispatch(true, &LinkGateState::Open, |_| false);
        assert!(matches!(d2, DispatchOutcome::Frozen { ref job, .. } if job.dbnum == 7997));
        assert!(eff2.iter().any(|e| matches!(e, ControlEffect::LogInfo(_))));
        assert!(matches!(cp.next_dispatch(true, &LinkGateState::Open, |_| false).0, DispatchOutcome::Idle));
    }

    #[test]
    fn single_lock_atomically_prevents_stale_epoch_dispatch_until_adopted() {
        let cp = plane();
        let mut id = next_id();
        let e1 = cp.begin_discovery();
        let mut f1 = found(7997, 0, 10);
        f1.epoch_id = e1;
        let _ = cp.enqueue(&f1, false, "t1", &mut id);
        cp.install_manifest(e1, [DataPhase::Design], false, []);

        let e2 = cp.begin_discovery();
        cp.install_manifest(e2, [], false, []);
        assert!(matches!(cp.freeze_next(&LinkGateState::Open).0, None));

        let (adopted, counted) = cp.adopt_stale_rows(e2);
        assert_eq!(adopted.len(), 1);
        assert_eq!(counted, 1);
        let (job, _) = cp.freeze_next(&LinkGateState::Open);
        assert_eq!(job.expect("adopted").dbnum, 7997);
    }

    #[test]
    fn failure_recording_and_release_drive_essential_health_and_barrier() {
        let cp = plane();
        let mut id = next_id();
        cp.begin_essential_startup();
        let t0 = Instant::now();
        let epoch = cp.begin_discovery();
        let mut meta = DiscoveredBatch {
            db_type: "SYST".into(),
            phase: DataPhase::Meta,
            epoch_id: epoch,
            ..found(8191, 10, 20)
        };
        let _ = cp.enqueue(&meta, false, "t1", &mut id);
        cp.install_manifest(epoch, [DataPhase::Meta], false, []);
        cp.record_essential_sweep(
            true,
            vec![Observation {
                dbnum: 8191,
                db_type: "SYST".into(),
                project: "P".into(),
                file: "syst".into(),
                file_sesno: Some(20),
                applied_sesno: Some(10),
                sighting: Sighting::Queued,
            }],
            Vec::new(),
            Vec::new(),
            t0,
        );

        let (streak, _) = cp.record_batch_failure(8191, 20, "io err", ParkCause::DataBatch, DataPhase::Meta, t0, "t1");
        assert_eq!(streak, 1);
        assert!(cp.batch_failure_backoff(8191, 20, t0 + Duration::from_secs(2)).is_some());
        assert!(cp.batch_failure_parked(8191, 20).is_none());

        let (s3, _) = {
            let _ = cp.record_batch_failure(8191, 20, "io err", ParkCause::DataBatch, DataPhase::Meta, t0, "t2");
            cp.record_batch_failure(8191, 20, "io err", ParkCause::DataBatch, DataPhase::Meta, t0, "t3")
        };
        assert_eq!(s3, 3);
        let blocker = failure::data_batch_failure_blocker(DataPhase::Meta, 8191, "P", "t1", "io err");
        let eff = cp.record_failure_barrier(epoch, ParkCause::DataBatch, s3, blocker);
        assert!(eff.iter().any(|e| matches!(e, ControlEffect::LogError(_))));
        assert!(cp.batch_failure_parked(8191, 20).is_some());

        let released = cp.release_batch_failure(8191).expect("released");
        assert!(released.parked);
        meta.file_latest_sesno = 21;
        let _ = cp.enqueue(&meta, false, "t4", &mut id);
        assert!(cp.batch_failure_peek_is_clear(8191, 21));
    }

    impl BatchControlPlane {
        fn batch_failure_peek_is_clear(&self, dbnum: u32, sesno: i32) -> bool {
            self.peek_batch_failure(dbnum, sesno)
                .is_none_or(|p| !p.parked)
        }
    }

    #[test]
    fn multiple_control_planes_run_isolated_without_global_test_guards() {
        let a = BatchControlPlane::new(ControlPlaneConfig {
            watch_policy: WatchPolicy::from_cli(vec![7998]),
            debug_dbnums: vec![7998],
            ..Default::default()
        });
        let b = BatchControlPlane::new(ControlPlaneConfig {
            watch_policy: WatchPolicy::from_config(vec![8000]),
            debug_dbnums: vec![8000],
            ..Default::default()
        });
        assert!(a.watch_admits(7998) && !a.watch_admits(8000));
        assert!(b.watch_admits(8000) && !b.watch_admits(7998));
        assert!(a.debug_trace_at(TracePoint::Scan, 7998, "t", || serde_json::json!({"ok": 1})).is_some());
        assert_eq!(b.debug_snapshot(None, 0)["returned"], 0);
    }

    #[test]
    fn dbnum_ingest_state_tracks_queue_and_data_ready() {
        let cp = plane();
        let mut id = next_id();
        let epoch = cp.begin_discovery();
        let mut f = found(7997, 0, 5);
        f.epoch_id = epoch;
        let _ = cp.enqueue(&f, false, "t1", &mut id);
        assert_eq!(cp.dbnum_ingest_state(7997), DbnumIngestState::Queued { state: "queued" });
        assert_eq!(
            cp.dbnum_ingest_state(6001),
            DbnumIngestState::DataFaceInitializing { phase: None }
        );
        cp.finish(7997);
        let settled = cp.begin_discovery();
        cp.install_manifest(settled, [], false, []);
        assert_eq!(cp.dbnum_ingest_state(6001), DbnumIngestState::Settled);
    }

    fn regen(refno: &str, noun: &str) -> RegenRoot {
        RegenRoot {
            refno: refno.to_owned(),
            noun: noun.to_owned(),
        }
    }

    fn node_origin(refno: &str) -> NodeOrigin {
        NodeOrigin {
            refno: refno.to_owned(),
            requested_at: "2026-12-07T16:00:00+08:00".to_owned(),
            prerequisites: Vec::new(),
        }
    }

    #[test]
    fn sim_same_dbnum_multiple_queued_events_coalesce_into_single_run() {
        let cp = plane();
        let mut id = next_id();
        let _ = cp.enqueue(&found(7997, 0, 5), false, "t0", &mut id);
        let (running_7997, _) = cp.freeze_next(&LinkGateState::Open);
        assert_eq!(running_7997.expect("running 7997").dbnum, 7997);

        let (e1, _) = cp.enqueue(&found(8000, 725, 726), false, "t1", &mut id);
        let (e2, _) = cp.enqueue(&found(8000, 725, 727), false, "t2", &mut id);
        let (other, _) = cp.enqueue(&found(8001, 10, 11), false, "t3", &mut id);
        let (e3, _) = cp.enqueue(&found(8000, 725, 728), false, "t4", &mut id);
        let (e4, _) = cp.enqueue(&found(8000, 725, 730), false, "t5", &mut id);

        assert_eq!(e1.outcome, Enqueued::New);
        assert_eq!(e2.outcome, Enqueued::Merged);
        assert_eq!(other.outcome, Enqueued::New);
        assert_eq!(e3.outcome, Enqueued::Merged);
        assert_eq!(e4.outcome, Enqueued::Merged);

        assert_eq!(e2.info.task_id, e1.info.task_id);
        assert_eq!(e3.info.task_id, e1.info.task_id);
        assert_eq!(e4.info.task_id, e1.info.task_id);
        assert_eq!(e4.info.position, 1);
        assert_eq!(other.info.position, 2);

        let rows = cp.snapshot();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].dbnum, 7997);
        assert_eq!(rows[0].state, "running");
        assert_eq!(rows[1].dbnum, 8000);
        assert_eq!(rows[1].state, "queued");
        assert_eq!((rows[1].start_sesno, rows[1].end_sesno), (726, 730));
        assert_eq!(rows[2].dbnum, 8001);
        assert_eq!(rows[2].state, "queued");
        assert_eq!((rows[2].start_sesno, rows[2].end_sesno), (11, 11));

        cp.finish(7997);
        let (frozen_8000, _) = cp.freeze_next(&LinkGateState::Open);
        let frozen_8000 = frozen_8000.expect("frozen 8000");
        assert_eq!(frozen_8000.dbnum, 8000);
        assert_eq!((frozen_8000.start_sesno, frozen_8000.end_sesno), (726, 730));

        let (frozen_8001, _) = cp.freeze_next(&LinkGateState::Open);
        assert_eq!(frozen_8001.expect("frozen 8001").dbnum, 8001);
        assert!(cp.freeze_next(&LinkGateState::Open).0.is_none());
    }

    #[test]
    fn sim_same_dbnum_running_absorbs_later_queued_events_at_freeze_point() {
        let cp = plane();
        let mut id = next_id();
        let _ = cp.enqueue(&found(8000, 725, 727), false, "t1", &mut id);
        let (running, _) = cp.freeze_next(&LinkGateState::Open);
        let running = running.expect("running 8000");
        assert_eq!((running.start_sesno, running.end_sesno), (726, 727));

        let (b1, _) = cp.enqueue(&found(8000, 725, 728), false, "t2", &mut id);
        let (b2, _) = cp.enqueue(&found(8000, 725, 729), false, "t3", &mut id);
        let (b3, _) = cp.enqueue(&found(8000, 725, 730), false, "t4", &mut id);

        assert_eq!(b1.outcome, Enqueued::BehindRunning);
        assert_eq!(b2.outcome, Enqueued::Merged);
        assert_eq!(b3.outcome, Enqueued::Merged);
        assert_eq!(b2.info.task_id, b1.info.task_id);
        assert_eq!(b3.info.task_id, b1.info.task_id);
        assert_eq!((b3.info.start_sesno, b3.info.end_sesno), (728, 730));

        let (_absorbed, effects) = cp.record_frozen_end(8000, 730, None);
        assert!(effects.iter().any(|effect| matches!(
            effect,
            ControlEffect::FinishTaskSucceeded { task_id, result, publish_event: true }
                if task_id == &b1.info.task_id && result["status"] == "absorbed_by_running"
                    && result.get("model_request_outcome").is_none()
                    && result.get("model_successor_task_id").is_none()
        )));
        let rows = cp.snapshot();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, "running");
        assert_eq!((rows[0].start_sesno, rows[0].end_sesno), (726, 730));

        cp.finish(8000);
        assert!(cp.freeze_next(&LinkGateState::Open).0.is_none());

        let cp_trim = plane();
        let mut id_trim = next_id();
        let _ = cp_trim.enqueue(&found(8000, 725, 727), false, "t1", &mut id_trim);
        let _ = cp_trim.freeze_next(&LinkGateState::Open);
        let (queued, _) = cp_trim.enqueue(&found(8000, 725, 731), false, "t2", &mut id_trim);
        assert_eq!(queued.outcome, Enqueued::BehindRunning);
        assert_eq!((queued.info.start_sesno, queued.info.end_sesno), (728, 731));

        let (_absorbed, trim_effects) = cp_trim.record_frozen_end(8000, 729, None);
        assert!(trim_effects.iter().any(|effect| matches!(
            effect,
            ControlEffect::SetQueuedStart { task_id, start_sesno: 730, .. }
                if task_id == &queued.info.task_id
        )));
        let rows_trim = cp_trim.snapshot();
        assert_eq!(rows_trim.len(), 2);
        assert_eq!(rows_trim[0].state, "running");
        assert_eq!((rows_trim[0].start_sesno, rows_trim[0].end_sesno), (726, 729));
        assert_eq!(rows_trim[1].state, "queued");
        assert_eq!((rows_trim[1].start_sesno, rows_trim[1].end_sesno), (730, 731));

        cp_trim.finish(8000);
        let (next, _) = cp_trim.freeze_next(&LinkGateState::Open);
        let next = next.expect("trimmed successor");
        assert_eq!((next.start_sesno, next.end_sesno), (730, 731));
    }

    #[test]
    fn sim_same_dbnum_freeze_point_absorbs_same_end_model_only_and_merges_metadata() {
        let cp = plane();
        let mut id = next_id();
        let running_model = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(725),
            ..found(8000, 725, 728)
        };
        let _ = cp.enqueue(&running_model, false, "t1", &mut id);
        let (running, _) = cp.freeze_next(&LinkGateState::Open);
        let mut running = running.expect("running 8000");

        let cascade = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(727),
            regen_roots: vec![regen("24384/24776", "EQUI")],
            catalogue_stamps: BTreeMap::from([(5052, 192)]),
            ..found(8000, 727, 728)
        };
        let (queued, _) = cp.enqueue(&cascade, false, "t2", &mut id);
        assert_eq!(queued.outcome, Enqueued::BehindRunning);
        assert_eq!(cp.snapshot().len(), 2);

        let (absorbed, effects) = cp.record_frozen_end(8000, 728, None);
        running.apply_frozen_end(728, &absorbed);

        assert_eq!(cp.snapshot().len(), 1);
        assert_eq!(absorbed.regen_roots, vec![regen("24384/24776", "EQUI")]);
        assert_eq!(absorbed.catalogue_stamps, BTreeMap::from([(5052, 192)]));
        assert_eq!(running.regen_roots, vec![regen("24384/24776", "EQUI")]);
        assert_eq!(running.catalogue_stamps, BTreeMap::from([(5052, 192)]));
        assert!(effects.iter().any(|effect| matches!(
            effect,
            ControlEffect::FinishTaskSucceeded { task_id, result, .. }
                if task_id == &queued.info.task_id && result["status"] == "absorbed_by_running"
                    && result["model_request_outcome"] == "handed_off"
                    && result["model_successor_task_id"] == running.task_id
        )));
        assert!(effects.iter().any(|effect| matches!(
            effect, ControlEffect::SetTaskDetail { task_id, detail }
                if task_id == &running.task_id && detail["model_request_kind"] == "roots"
        )));
        let running_meta = cp.lock().meta.get(&(8000, true)).cloned().expect("running meta");
        assert_eq!(running_meta.regen_roots, vec![regen("24384/24776", "EQUI")]);
        assert_eq!(running_meta.catalogue_stamps, BTreeMap::from([(5052, 192)]));

        let cp_cross = plane();
        let mut id_cross = next_id();
        let _ = cp_cross.enqueue(&found(8000, 725, 728), false, "t1", &mut id_cross);
        let _ = cp_cross.freeze_next(&LinkGateState::Open);
        let cross_cascade = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(727),
            regen_roots: vec![regen("24384/24776", "EQUI")],
            catalogue_stamps: BTreeMap::from([(5052, 192)]),
            ..found(8000, 728, 728)
        };
        let (cross_queued, _) = cp_cross.enqueue(&cross_cascade, false, "t2", &mut id_cross);
        assert_eq!(cross_queued.outcome, Enqueued::BehindRunning);
        let (cross_absorbed, _) = cp_cross.record_frozen_end(8000, 728, None);
        assert!(cross_absorbed.is_empty());
        assert_eq!(
            cp_cross.snapshot().len(),
            2,
            "ApplyWindow 在飞不得提前完结并吸收后继 ModelOnly"
        );
    }

    #[test]
    fn data_only_freeze_cannot_absorb_late_model_payloads_even_without_a_floor() {
        for with_root in [true, false] {
            let cp = plane();
            let mut id = next_id();
            let _ = cp.enqueue(&found(8000, 725, 727), false, "t1", &mut id);
            let (DispatchOutcome::Frozen { .. }, _) = cp.next_dispatch_with_model_stage(
                true, &LinkGateState::Open, |_| false, false, &mut id,
            ) else {
                panic!("应当先派发数据");
            };
            let mut successor = found(8000, 725, 728);
            if with_root {
                successor.regen_roots.push(regen("24384/24776", "EQUI"));
            } else {
                successor.catalogue_stamps.insert(5052, 192);
            }
            let (queued, _) = cp.enqueue(&successor, false, "t2", &mut id);
            assert_eq!(queued.outcome, Enqueued::BehindRunning);
            let (absorbed, effects) = cp.record_frozen_end(8000, 728, None);
            assert!(absorbed.is_empty(), "数据任务不能接收模型工作");
            assert!(!effects.iter().any(|e| matches!(e, ControlEffect::FinishTaskSucceeded { .. })));
            cp.finish(8000);
            let job = cp.freeze_next(&LinkGateState::Open).0.expect("模型工作仍可派发");
            assert_eq!(job.task_id, queued.info.task_id);
            assert_eq!(job.regen_roots, successor.regen_roots);
            assert_eq!(job.catalogue_stamps, successor.catalogue_stamps);
        }
    }

    #[test]
    fn sim_same_dbnum_freeze_point_absorption_preserves_queued_metadata_and_node_origin() {
        let cp = plane();
        let mut id = next_id();
        let _ = cp.enqueue(&found(8000, 725, 727), false, "t1", &mut id);
        let (running, _) = cp.freeze_next(&LinkGateState::Open);
        let mut running = running.expect("running 8000");

        let successor = DiscoveredBatch {
            regen_roots: vec![regen("24384/24776", "EQUI")],
            catalogue_stamps: BTreeMap::from([(5052, 192)]),
            ..found(8000, 725, 728)
        };
        let (queued, _) = cp.enqueue(&successor, false, "t2", &mut id);
        assert_eq!(queued.outcome, Enqueued::BehindRunning);
        let _ = cp.tag_node_origin(8000, node_origin("24384/24776"));

        let (absorbed, effects) = cp.record_frozen_end(8000, 730, None);
        running.apply_frozen_end(730, &absorbed);

        assert_eq!(cp.snapshot().len(), 1);
        assert_eq!(running.end_sesno, 730);
        assert_eq!(running.regen_roots, vec![regen("24384/24776", "EQUI")]);
        assert_eq!(running.catalogue_stamps, BTreeMap::from([(5052, 192)]));
        let running_meta = cp.lock().meta.get(&(8000, true)).cloned().expect("running meta");
        assert_eq!(running_meta.regen_roots, vec![regen("24384/24776", "EQUI")]);
        assert_eq!(running_meta.catalogue_stamps, BTreeMap::from([(5052, 192)]));
        assert_eq!(
            cp.node_origin_of(8000, true).map(|origin| origin.refno),
            Some("24384/24776".to_owned())
        );
        assert!(effects.iter().any(|effect| matches!(
            effect,
            ControlEffect::SetTaskDetail { task_id, detail }
                if task_id == &running.task_id
                    && detail["frozen_target_sesno"] == 730
                    && detail["origin"]["refno"] == "24384/24776"
        )));
    }

    #[test]
    fn sim_same_dbnum_freeze_point_protects_whole_library_model_only_and_apply_behind_model_only() {
        let cp_whole = plane();
        let mut id_whole = next_id();
        let _ = cp_whole.enqueue(&found(8000, 725, 728), false, "t1", &mut id_whole);
        let _ = cp_whole.freeze_next(&LinkGateState::Open);
        let whole_model = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(0),
            ..found(8000, 728, 728)
        };
        let _ = cp_whole.enqueue(&whole_model, false, "t2", &mut id_whole);
        let (absorbed, _) = cp_whole.record_frozen_end(8000, 729, None);
        assert!(absorbed.is_empty());
        let rows = cp_whole.snapshot();
        assert_eq!(rows.len(), 2, "整库或更早起点 ModelOnly 不得被窄增量批吞掉");
        assert_eq!(rows[1].intent, "model_only");
        assert_eq!((rows[1].start_sesno, rows[1].end_sesno), (1, 728));

        let cp_none_whole = plane();
        let mut id_none_whole = next_id();
        let narrow_model = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(725),
            ..found(8000, 725, 728)
        };
        let _ = cp_none_whole.enqueue(&narrow_model, false, "t1", &mut id_none_whole);
        let _ = cp_none_whole.freeze_next(&LinkGateState::Open);
        let none_whole = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: None,
            ..found(8000, 725, 728)
        };
        let _ = cp_none_whole.enqueue(&none_whole, false, "t2", &mut id_none_whole);
        let (none_absorbed, _) = cp_none_whole.record_frozen_end(8000, 728, None);
        assert!(none_absorbed.is_empty());
        assert_eq!(
            cp_none_whole.snapshot().len(),
            2,
            "model_start_sesno=None 的整库 ModelOnly 不得被窄 ModelOnly 吞掉"
        );

        let cp_apply = plane();
        let mut id_apply = next_id();
        let queued_model = DiscoveredBatch {
            intent: BatchIntent::ModelOnly,
            model_start_sesno: Some(720),
            ..found(8000, 725, 725)
        };
        let _ = cp_apply.enqueue(&queued_model, false, "t1", &mut id_apply);
        let _ = cp_apply.freeze_next(&LinkGateState::Open);
        let (behind_apply, _) = cp_apply.enqueue(&found(8000, 725, 727), false, "t2", &mut id_apply);
        assert_eq!(behind_apply.outcome, Enqueued::BehindRunning);
        let _ = cp_apply.record_frozen_end(8000, 728, None);
        let apply_rows = cp_apply.snapshot();
        assert_eq!(apply_rows.len(), 2, "ModelOnly 运行中不得吞掉后继 ApplyWindow");
        assert_eq!(apply_rows[1].intent, "apply_window");
        assert_eq!((apply_rows[1].start_sesno, apply_rows[1].end_sesno), (726, 727));
    }

    #[test]
    fn sim_same_dbnum_freeze_point_absorption_keeps_active_epoch_alive_until_running_finishes() {
        let cp = plane();
        let mut id = next_id();
        let _ = cp.enqueue(&found(8000, 725, 727), false, "t1", &mut id);
        let (running, _) = cp.freeze_next(&LinkGateState::Open);
        let mut running = running.expect("running 8000");

        let epoch = cp.begin_discovery();
        let mut active_queued = found(8000, 725, 728);
        active_queued.epoch_id = epoch;
        cp.install_manifest(epoch, [DataPhase::Design], false, []);
        let _ = cp.enqueue(&active_queued, false, "t2", &mut id);

        let (absorbed, _) = cp.record_frozen_end(8000, 729, None);
        assert_eq!(absorbed.epoch_id, Some(epoch));
        running.apply_frozen_end(729, &absorbed);
        assert_eq!(running.epoch_id, epoch);

        let init_mid = cp.initialization_snapshot();
        assert_eq!(init_mid.status, "running");
        assert!(!init_mid.data_ready, "活跃 epoch 行被 running 吸收后在 finish 前不得提前 data_ready");
        let rows = cp.snapshot();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].epoch_id, epoch);

        cp.finish(8000);
        let init_done = cp.initialization_snapshot();
        assert!(init_done.data_ready);
        assert_eq!(init_done.status, "data_ready");
    }

    #[test]
    fn retire_covered_window_for_stale_epoch_does_not_corrupt_new_epoch_manifest() {
        let cp = plane();
        let mut id = next_id();
        let epoch1 = cp.begin_discovery();
        let mut stale = found(8000, 1, 5);
        stale.epoch_id = epoch1;
        cp.install_manifest(epoch1, [DataPhase::Design], false, []);
        let (stale_outcome, _) = cp.enqueue(&stale, false, "t1", &mut id);

        let epoch2 = cp.begin_discovery();
        cp.install_manifest(epoch2, [DataPhase::Design], false, []);
        let applied = AppliedWatermark {
            dbnum: 8000,
            initialized: true,
            owner_project: "P".into(),
            db_type: "DESI".into(),
            file_path: "D:/proj/db8000".into(),
            applied_sesno: 5,
        };
        let (retired, _) = cp.retire_covered_window(&stale_outcome.info.task_id, &applied);
        assert!(retired);

        let snap = cp.initialization_snapshot();
        assert_eq!(snap.epoch_id, epoch2);
        assert_eq!(snap.status, "running");
        assert!(!snap.data_ready);
        assert_eq!(snap.current_phase, Some("design"));
        assert!(!cp.rescan_requested());
    }

    #[test]
    fn retire_covered_window_at_epoch_zero_preserves_steady_state() {
        let cp = plane();
        let mut id = next_id();
        cp.mark_data_ready_without_manifest();
        assert!(cp.mark_model_ready());

        let (e1, _) = cp.enqueue(&found(8000, 1, 5), false, "t1", &mut id);
        let _ = cp.enqueue(&found(8001, 1, 6), false, "t2", &mut id);
        let applied = AppliedWatermark {
            dbnum: 8000,
            initialized: true,
            owner_project: "P".into(),
            db_type: "DESI".into(),
            file_path: "D:/proj/db8000".into(),
            applied_sesno: 5,
        };
        let (retired, _) = cp.retire_covered_window(&e1.info.task_id, &applied);
        assert!(retired);

        let snap = cp.initialization_snapshot();
        assert!(snap.data_ready);
        assert!(snap.model_ready);
        assert_eq!(snap.status, "model_ready");
        assert!(!cp.rescan_requested());
    }

    #[test]
    fn inspect_stalls_respects_link_gate_and_pause_exemptions() {
        let cp = plane();
        let mut id = next_id();
        let _ = cp.enqueue(&found(30525, 1, 5), false, "t1", &mut id);
        let _ = cp.enqueue(&found(30511, 1, 5), false, "t2", &mut id);
        let link_down = LinkGateState::Down {
            since_rfc3339: Some("2026-12-10T12:00:00+08:00".into()),
            display: "down".into(),
        };

        assert!(cp
            .inspect_stalls(&HashMap::new(), &link_down, true, true, true, Some(5), 1_000, "2026-12-10T12:00:00+08:00")
            .is_empty());
        assert!(cp
            .inspect_stalls(&HashMap::new(), &link_down, true, true, true, Some(5), 1_300, "2026-12-10T12:05:00+08:00")
            .is_empty());

        cp.pause();
        let _ = cp.enqueue(&found(8000, 1, 5), false, "t3", &mut id);
        let _ = cp.tag_node_origin(
            8000,
            NodeOrigin {
                refno: "24381/1".into(),
                requested_at: "t3".into(),
                prerequisites: Vec::new(),
            },
        );

        assert!(cp
            .inspect_stalls(&HashMap::new(), &LinkGateState::Open, true, true, true, Some(5), 2_000, "2026-12-10T12:10:00+08:00")
            .is_empty());
        let emitted = cp.inspect_stalls(
            &HashMap::new(),
            &LinkGateState::Open,
            true,
            true,
            true,
            Some(5),
            2_060,
            "2026-12-10T12:11:00+08:00",
        );
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0]["dbnum"], serde_json::json!(8000));
        assert_eq!(emitted[0]["pause_exempt"], serde_json::json!(true));
    }
    #[test]
    fn repeated_rollback_hands_new_model_work_to_one_successor_without_rewinding_it() {
        for next_end in [None, Some(731)] {
            for with_roots in [false, true] {
                let cp = plane();
                let mut id = next_id();
                let mut rollback = DiscoveredBatch {
                    intent: BatchIntent::Reinitialize,
                    ..found(8000, 731, 726)
                };
                let _ = cp.enqueue(&rollback, false, "first", &mut id);
                let running = cp.freeze_next(&LinkGateState::Open).0.unwrap();
                assert!(!running.has_model_request());
                let next = next_end.map(|end| {
                    cp.enqueue(&found(8000, 726, end), false, "next", &mut id).0
                });
                if with_roots {
                    rollback.regen_roots.push(regen("24384/24776", "EQUI"));
                    rollback.catalogue_stamps.insert(7001, 12);
                } else {
                    rollback.model_start_sesno = Some(0);
                }
                let receipt = cp.enqueue(&rollback, false, "added", &mut id).0;
                assert_ne!(receipt.info.task_id, running.task_id);
                assert_eq!(cp.snapshot().len(), 2);
                if let Some(next) = next {
                    assert_eq!(receipt.info.task_id, next.info.task_id);
                }
                cp.finish(8000);
                let successor = cp.freeze_next(&LinkGateState::Open).0.unwrap();
                assert_eq!(successor.task_id, receipt.info.task_id);
                assert_eq!(successor.end_sesno, next_end.unwrap_or(726));
                assert_eq!(successor.intent, if next_end.is_some() {
                    BatchIntent::ApplyWindow
                } else {
                    BatchIntent::ModelOnly
                });
                assert_eq!(successor.model_start_sesno, Some(if with_roots { 726 } else { 0 }));
                assert_eq!(successor.regen_roots, rollback.regen_roots);
                assert_eq!(successor.catalogue_stamps, rollback.catalogue_stamps);
                assert_eq!(successor.reinit_cause, None);
                cp.finish(8000);
                assert!(cp.snapshot().is_empty());
            }
        }
    }

    #[test]
    fn duplicate_rollback_reports_the_running_task_without_overwriting_its_successor() {
        for target in [0, 726] {
            for successor in [None, Some(BatchIntent::ApplyWindow), Some(BatchIntent::ModelOnly)] {
                let cp = plane();
                let mut id = next_id();
                let mut rollback = DiscoveredBatch {
                    intent: BatchIntent::Reinitialize,
                    model_start_sesno: Some(0),
                    previous_observed_sesno: 731,
                    ..found(8000, 0, target)
                };
                let first = cp.enqueue(&rollback, false, "first", &mut id).0;
                let running = cp.freeze_next(&LinkGateState::Open).0.unwrap();
                cp.record_frozen_source(8000, true, "current".into());
                let next = successor.map(|intent| {
                    let mut request = found(8000, target, target + 2);
                    request.intent = intent;
                    if intent == BatchIntent::ModelOnly {
                        request.model_start_sesno = Some(target);
                        request.regen_roots.push(RegenRoot {
                            refno: "24384/24776".into(),
                            noun: "EQUI".into(),
                        });
                        request.catalogue_stamps.insert(7001, 12);
                    }
                    let queued = cp.enqueue(&request, true, "next", &mut id).0;
                    cp.record_frozen_source(8000, false, "next".into());
                    (queued, request)
                });
                rollback.epoch_id = 99;
                let (receipt, effects) = cp.enqueue(&rollback, false, "again", &mut id);
                assert_eq!(receipt.outcome, Enqueued::AlreadyCovered, "{target} {successor:?}");
                assert_eq!(receipt.info.task_id, first.info.task_id);
                assert_eq!(receipt.info.position, 0);
                assert_eq!(receipt.info.start_sesno, running.start_sesno);
                assert_eq!(receipt.info.end_sesno, target);
                assert_eq!(receipt.info.epoch_id, running.epoch_id);
                assert_eq!(receipt.info.reinit_trigger, Some("rollback"));
                assert!(!receipt.entered_epoch);
                assert!(effects.iter().all(|effect| matches!(
                    effect, ControlEffect::WakeWorkers | ControlEffect::PrintLine(_)
                )));
                cp.finish(8000);
                if let Some((queued, request)) = next {
                    let rows = cp.snapshot();
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0].state, "held");
                    assert_eq!(rows[0].epoch_id, request.epoch_id);
                    let _ = cp.enqueue(&request, false, "release", &mut id);
                    let job = cp.freeze_next(&LinkGateState::Open).0.unwrap();
                    assert_eq!(job.task_id, queued.info.task_id);
                    assert_eq!(job.intent, request.intent);
                    assert_eq!(job.end_sesno, target + 2);
                    assert_eq!(job.frozen_source_token.as_deref(), Some("next"));
                    assert_eq!(job.regen_roots, request.regen_roots);
                    assert_eq!(job.catalogue_stamps, request.catalogue_stamps);
                } else {
                    assert!(cp.snapshot().is_empty());
                }
            }
        }
    }

}
