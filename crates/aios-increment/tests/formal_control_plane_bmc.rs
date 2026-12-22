use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use aios_increment::{
    AppliedWatermark, BatchControlPlane, BatchIntent, ControlPlaneConfig, DataPhase,
    DiscoveredBatch, DispatchOutcome, LinkGateState, NodeOrigin, PhaseBlocker,
};

const META_DB: u32 = 8191;
const DESI_DB: u32 = 7997;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DbTarget {
    Meta,
    Desi,
}

impl DbTarget {
    fn dbnum(self) -> u32 {
        match self {
            Self::Meta => META_DB,
            Self::Desi => DESI_DB,
        }
    }

    fn db_type(self) -> &'static str {
        match self {
            Self::Meta => "SYST",
            Self::Desi => "DESI",
        }
    }

    fn phase(self) -> DataPhase {
        match self {
            Self::Meta => DataPhase::Meta,
            Self::Desi => DataPhase::Design,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    BeginDiscovery,
    InstallManifest {
        has_meta: bool,
        has_desi: bool,
        held: bool,
        meta_blocker: bool,
    },
    Enqueue {
        db: DbTarget,
        reinit: bool,
        end_sesno: i32,
        use_current_epoch: bool,
        hold: bool,
    },
    RequestModel { mixed: bool, floor: Option<i32> },
    DispatchDataOnly,
    AdoptStaleRows,
    TogglePause,
    TagNodeOrigin(DbTarget),
    NextDispatch {
        link_open: bool,
    },
    RecordFrozenEnd {
        db: DbTarget,
        new_end: i32,
    },
    RetireCoveredWindow(DbTarget),
    Finish(DbTarget),
    MarkFailedWholeDesign,
    MarkFailedScopedMeta,
    LiftScopedMeta,
    BeginRoomResidentGate,
    ReleaseRoomResidentGate,
    BeginFullModel,
    EndFullModel,
    OpenModelPhase,
    MarkModelReady,
    BeginStartupReconcile,
    SettleStartupReconcile,
    BeginStartupRooms,
    SettleStartupRooms,
    InstallDesiManifestAndEnqueue,
    OverlayWholeModel,
}

impl Action {
    fn describe(self) -> String {
        match self {
            Self::BeginDiscovery => "begin_discovery()".to_owned(),
            Self::InstallManifest {
                has_meta,
                has_desi,
                held,
                meta_blocker,
            } => format!(
                "install_manifest(meta={has_meta}, desi={has_desi}, held={held}, meta_blocker={meta_blocker})"
            ),
            Self::Enqueue {
                db,
                reinit,
                end_sesno,
                use_current_epoch,
                hold,
            } => format!(
                "enqueue(db={}, intent={}, end_sesno={end_sesno}, current_epoch={use_current_epoch}, hold={hold})",
                db.dbnum(),
                if reinit { "Reinitialize" } else { "ApplyWindow" }
            ),
            Self::AdoptStaleRows => "adopt_stale_rows(active_epoch)".to_owned(),
            Self::RequestModel { mixed, floor } => format!("request_model(mixed={mixed}, floor={floor:?})"),
            Self::DispatchDataOnly => "next_dispatch(model_enabled=false)".to_owned(),
            Self::TogglePause => "toggle_pause()".to_owned(),
            Self::TagNodeOrigin(db) => format!("tag_node_origin({})", db.dbnum()),
            Self::NextDispatch { link_open } => {
                format!("next_dispatch(link_open={link_open})")
            }
            Self::RecordFrozenEnd { db, new_end } => {
                format!("record_frozen_end(db={}, end_sesno={new_end})", db.dbnum())
            }
            Self::RetireCoveredWindow(db) => {
                format!("retire_covered_window(db={})", db.dbnum())
            }
            Self::Finish(db) => format!("finish(db={})", db.dbnum()),
            Self::MarkFailedWholeDesign => {
                "mark_phase_failed(active_epoch, PhaseBlocker::new(Design, ...))".to_owned()
            }
            Self::MarkFailedScopedMeta => format!(
                "mark_phase_failed(active_epoch, PhaseBlocker::new(Meta, ...).scoped_to({META_DB}))"
            ),
            Self::LiftScopedMeta => format!("lift_scoped_blockers(active_epoch, {META_DB})"),
            Self::BeginRoomResidentGate => "begin_room_resident_gate()".to_owned(),
            Self::ReleaseRoomResidentGate => "release_room_resident_gate()".to_owned(),
            Self::BeginFullModel => "begin_full_model()".to_owned(),
            Self::EndFullModel => "end_full_model()".to_owned(),
            Self::OpenModelPhase => "open_model_phase()".to_owned(),
            Self::MarkModelReady => "mark_model_ready()".to_owned(),
            Self::BeginStartupReconcile => "begin_startup_reconcile()".to_owned(),
            Self::SettleStartupReconcile => "settle_startup_reconcile()".to_owned(),
            Self::BeginStartupRooms => "begin_startup_rooms()".to_owned(),
            Self::SettleStartupRooms => "settle_startup_rooms()".to_owned(),
            Self::OverlayWholeModel => "enqueue(ModelOnly, floor=0, epoch=0)".to_owned(),
            Self::InstallDesiManifestAndEnqueue => {
                "install_manifest([Design]) + enqueue(db=7997, end_sesno=1, current_epoch)".to_owned()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CanonicalQueueRow {
    dbnum: u32,
    phase: &'static str,
    epoch_id: u64,
    intent: &'static str,
    model_start_sesno: Option<i32>,
    state: &'static str,
    start_sesno: i32,
    end_sesno: i32,
    blocked_by_phase: Option<&'static str>,
    has_node_origin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CanonicalBlocker {
    phase: &'static str,
    dbnum: Option<u32>,
    dbnum_scoped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CanonicalState {
    epoch_id: u64,
    status: &'static str,
    current_phase: Option<&'static str>,
    data_ready: bool,
    model_ready: bool,
    model_in_flight: bool,
    model_phase_open: bool,
    startup_reconcile_pending: bool,
    startup_rooms_pending: bool,
    paused: bool,
    room_resident_gate: bool,
    rescan_requested: bool,
    phases: Vec<(&'static str, usize, usize, usize, usize, usize)>,
    blockers: Vec<CanonicalBlocker>,
    queue: Vec<CanonicalQueueRow>,
}

struct ModelHarness {
    plane: BatchControlPlane,
    room_resident_gate: bool,
    seq: AtomicU64,
}

impl ModelHarness {
    fn new(startup_autorun: bool) -> Self {
        Self {
            plane: BatchControlPlane::new(ControlPlaneConfig {
                startup_autorun,
                ..Default::default()
            }),
            room_resident_gate: false,
            seq: AtomicU64::new(0),
        }
    }

    fn next_task_id(&self) -> String {
        let id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("bmc-task-{id}")
    }

    fn state(&self) -> CanonicalState {
        let init = self.plane.initialization_snapshot();
        let queue = self
            .plane
            .snapshot()
            .into_iter()
            .map(|r| CanonicalQueueRow {
                dbnum: r.dbnum,
                phase: r.phase,
                epoch_id: r.epoch_id,
                intent: r.intent,
                model_start_sesno: r.model_start_sesno,
                state: r.state,
                start_sesno: r.start_sesno,
                end_sesno: r.end_sesno,
                blocked_by_phase: r.blocked_by_phase,
                has_node_origin: self
                    .plane
                    .node_origin_of(r.dbnum, r.state == "running")
                    .is_some(),
            })
            .collect();
        let phases = init
            .phases
            .into_iter()
            .map(|(k, c)| (k, c.total, c.pending, c.running, c.failed, c.blocked))
            .collect();
        let blockers = init
            .blocked_by
            .into_iter()
            .map(|b| CanonicalBlocker {
                phase: b.phase.as_str(),
                dbnum: b.dbnum,
                dbnum_scoped: b.dbnum_scoped,
            })
            .collect();
        CanonicalState {
            epoch_id: init.epoch_id,
            status: init.status,
            current_phase: init.current_phase,
            data_ready: init.data_ready,
            model_ready: init.model_ready,
            model_in_flight: init.model_in_flight,
            model_phase_open: init.model_phase_open,
            startup_reconcile_pending: init.startup_reconcile_pending,
            startup_rooms_pending: init.startup_rooms_pending,
            paused: self.plane.is_paused(),
            room_resident_gate: self.room_resident_gate,
            rescan_requested: self.plane.rescan_requested(),
            phases,
            blockers,
            queue,
        }
    }

    fn apply(&mut self, action: Action) -> Result<(), String> {
        let before_init = self.plane.initialization_snapshot();
        let before_queue = self.plane.snapshot();
        let before_paused = self.plane.is_paused();
        let before_gate = self.room_resident_gate;

        match action {
            Action::BeginDiscovery => {
                let _ = self.plane.begin_discovery();
            }
            Action::InstallManifest {
                has_meta,
                has_desi,
                held,
                meta_blocker,
            } => {
                let epoch = before_init.epoch_id;
                let mut phases = Vec::new();
                if has_meta {
                    phases.push(DataPhase::Meta);
                }
                if has_desi {
                    phases.push(DataPhase::Design);
                }
                let mut blockers = Vec::new();
                if meta_blocker {
                    blockers.push(PhaseBlocker::new(DataPhase::Meta, "meta blocked"));
                }
                let _ = self.plane.install_manifest(epoch, phases, held, blockers);
            }
            Action::Enqueue {
                db,
                reinit,
                end_sesno,
                use_current_epoch,
                hold,
            } => {
                let epoch_id = if use_current_epoch {
                    before_init.epoch_id
                } else {
                    0
                };
                let found = DiscoveredBatch {
                    project: "P".to_owned(),
                    dbnum: db.dbnum(),
                    db_type: db.db_type().to_owned(),
                    phase: db.phase(),
                    epoch_id,
                    intent: if reinit {
                        BatchIntent::Reinitialize
                    } else {
                        BatchIntent::ApplyWindow
                    },
                    model_start_sesno: None,
                    path: PathBuf::from(format!("P/db{}", db.dbnum())),
                    file_name: format!("db{}", db.dbnum()),
                    applied_sesno: 0,
                    file_latest_sesno: end_sesno,
                    previous_observed_sesno: 0,
                    first_pending_sesno_time: None,
                    file_latest_sesno_time: None,
                    reinit_requested: reinit,
                    regen_roots: Vec::new(),
                    catalogue_stamps: Default::default(),
                };
                let (_outcome, _effects) =
                    self.plane
                        .enqueue(&found, hold, "2026-12-07T00:00:00Z", || {
                            self.next_task_id()
                        });
            }
            Action::RequestModel { mixed, floor } => {
                let found = DiscoveredBatch {
                    project: "P".to_owned(),
                    dbnum: DESI_DB,
                    db_type: "DESI".to_owned(),
                    phase: DataPhase::Design,
                    epoch_id: 0,
                    intent: if mixed { BatchIntent::ApplyWindow } else { BatchIntent::ModelOnly },
                    model_start_sesno: floor,
                    path: PathBuf::from(format!("P/db{DESI_DB}")),
                    file_name: format!("db{DESI_DB}"),
                    applied_sesno: if mixed { 1 } else { 2 },
                    file_latest_sesno: 2,
                    previous_observed_sesno: 1,
                    first_pending_sesno_time: None,
                    file_latest_sesno_time: None,
                    reinit_requested: false,
                    regen_roots: Vec::new(),
                    catalogue_stamps: Default::default(),
                };
                let _ = self.plane.enqueue(&found, false, "t", || self.next_task_id());
                for queued in before_queue.iter().filter(|r| r.dbnum == DESI_DB
                    && r.state != "running" && r.epoch_id != 0)
                {
                    if !self.plane.snapshot().iter().any(|r| r.dbnum == DESI_DB
                        && r.state != "running" && r.epoch_id == queued.epoch_id
                        && r.phase == queued.phase)
                    {
                        return Err("ModelMergeKeepsDataEpoch: a model request detached a data row".to_owned());
                    }
                }
                let required = floor.unwrap_or(0);
                if !self.plane.snapshot().iter().any(|row| {
                    row.dbnum == DESI_DB && row.end_sesno >= 2
                        && row.model_start_sesno.is_some_and(|start| start <= required)
                }) {
                    return Err(format!("ModelRequestPreserved: missing floor {required} at 2"));
                }
            }
            Action::DispatchDataOnly => {
                let (outcome, _) = self.plane.next_dispatch_with_model_stage(
                    true, &LinkGateState::Open, |_| false, false, || self.next_task_id(),
                );
                if let DispatchOutcome::Frozen { job, .. } = outcome {
                    if job.has_model_request() {
                        return Err("ModelGate: dispatched model work while disabled".to_owned());
                    }
                } else if before_queue.iter().all(|row| row.state != "running")
                    && before_queue.iter().any(|row| row.intent == "apply_window")
                {
                    return Err("ModelGate: blocked a runnable data window".to_owned());
                }
            }
            Action::AdoptStaleRows => {
                let _ = self.plane.adopt_stale_rows(before_init.epoch_id);
            }
            Action::TogglePause => {
                if before_paused {
                    let _ = self.plane.resume();
                } else {
                    self.plane.pause();
                }
            }
            Action::TagNodeOrigin(db) => {
                let _ = self.plane.tag_node_origin(
                    db.dbnum(),
                    NodeOrigin {
                        refno: "24381/1".to_owned(),
                        requested_at: "2026-12-07T00:00:00Z".to_owned(),
                        prerequisites: Vec::new(),
                    },
                );
            }
            Action::NextDispatch { link_open } => {
                let link = if link_open {
                    LinkGateState::Open
                } else {
                    LinkGateState::Down {
                        since_rfc3339: Some("2026-12-07T00:00:00Z".to_owned()),
                        display: "down".to_owned(),
                    }
                };
                let (outcome, _effects) = self.plane.next_dispatch(true, &link, |_| false);
                if let DispatchOutcome::Frozen { job, .. } = outcome {
                    if !link_open {
                        return Err(format!(
                            "GatesEnforcedOnDispatch violated: dispatched dbnum={} while LinkGateState::Down",
                            job.dbnum
                        ));
                    }
                    if before_queue
                        .iter()
                        .any(|r| r.dbnum == job.dbnum && r.state == "running")
                    {
                        return Err(format!(
                            "PerDbnumMutualExclusion violated: dispatched dbnum={} while already running",
                            job.dbnum
                        ));
                    }
                    if job.epoch_id != 0 && job.epoch_id != before_init.epoch_id {
                        return Err(format!(
                            "StaleEpochNeverDispatched violated: dispatched dbnum={} with epoch {} != active epoch {}",
                            job.dbnum, job.epoch_id, before_init.epoch_id
                        ));
                    }
                    if before_init.current_phase == Some("meta")
                        && job.phase == DataPhase::Design
                    {
                        return Err(format!(
                            "PhaseBarrierRespected violated: dispatched Design dbnum={} while current_phase=meta",
                            job.dbnum
                        ));
                    }
                    if before_init.model_in_flight {
                        return Err(format!(
                            "GatesEnforcedOnDispatch violated: dispatched dbnum={} while model_in_flight=true",
                            job.dbnum
                        ));
                    }
                    if before_gate && job.phase != DataPhase::Meta {
                        return Err(format!(
                            "GatesEnforcedOnDispatch violated: dispatched {:?} dbnum={} while room_resident_gate active",
                            job.phase, job.dbnum
                        ));
                    }
                    if before_paused {
                        let any_node_tagged = before_queue.iter().any(|r| {
                            r.state == "queued"
                                && self.plane.node_origin_of(r.dbnum, false).is_some()
                        });
                        let is_node_tagged = before_queue.iter().any(|r| {
                            r.dbnum == job.dbnum
                                && r.state == "queued"
                                && r.task_id == job.task_id
                        }) && self.plane.node_origin_of(job.dbnum, true).is_some();
                        if !any_node_tagged && job.phase != DataPhase::Meta && !is_node_tagged {
                            // Also allow startup_essential / startup_room if ever used; here none are marked.
                            return Err(format!(
                                "GatesEnforcedOnDispatch violated: dispatched non-exempt dbnum={} while paused",
                                job.dbnum
                            ));
                        }
                    }
                }
            }
            Action::RecordFrozenEnd { db, new_end } => {
                let queued_was_reinit = before_queue.iter().any(|r| {
                    r.dbnum == db.dbnum() && r.state == "queued" && r.intent == "reinitialize"
                });
                let (_absorbed, _effects) = self.plane.record_frozen_end(db.dbnum(), new_end, None);
                if queued_was_reinit {
                    let still_has_reinit = self.plane.snapshot().iter().any(|r| {
                        r.dbnum == db.dbnum() && r.state == "queued" && r.intent == "reinitialize"
                    });
                    if !still_has_reinit {
                        return Err(format!(
                            "ReinitializeIntentSurvivesOverlap violated: record_frozen_end({}, {}) dropped queued Reinitialize",
                            db.dbnum(),
                            new_end
                        ));
                    }
                }
            }
            Action::RetireCoveredWindow(db) => {
                let queued_row = before_queue
                    .iter()
                    .find(|r| r.dbnum == db.dbnum() && r.state == "queued")
                    .cloned();
                if let Some(row) = queued_row {
                    let watermark = AppliedWatermark {
                        dbnum: db.dbnum(),
                        initialized: true,
                        owner_project: "P".to_owned(),
                        db_type: db.db_type().to_owned(),
                        file_path: format!("P/db{}", db.dbnum()),
                        applied_sesno: 2,
                    };
                    let (retired, _effects) =
                        self.plane.retire_covered_window(&row.task_id, &watermark);
                    if retired && row.intent == "reinitialize" {
                        return Err(format!(
                            "ReinitializeIntentSurvivesOverlap violated: retire_covered_window retired a Reinitialize row for dbnum={}",
                            db.dbnum()
                        ));
                    }
                }
            }
            Action::Finish(db) => {
                self.plane.finish(db.dbnum());
            }
            Action::MarkFailedWholeDesign => {
                self.plane.mark_phase_failed(
                    before_init.epoch_id,
                    PhaseBlocker::new(DataPhase::Design, "design whole-phase failure"),
                );
            }
            Action::MarkFailedScopedMeta => {
                self.plane.mark_phase_failed(
                    before_init.epoch_id,
                    PhaseBlocker::new(DataPhase::Meta, "meta scoped failure").scoped_to(META_DB),
                );
            }
            Action::LiftScopedMeta => {
                let _ = self.plane.lift_scoped_blockers(before_init.epoch_id, META_DB);
            }
            Action::BeginRoomResidentGate => {
                self.plane.begin_room_resident_gate();
                self.room_resident_gate = true;
            }
            Action::ReleaseRoomResidentGate => {
                self.plane.release_room_resident_gate();
                self.room_resident_gate = false;
            }
            Action::BeginFullModel => {
                let _ = self.plane.begin_full_model();
            }
            Action::EndFullModel => {
                self.plane.end_full_model();
            }
            Action::OpenModelPhase => {
                let _ = self.plane.open_model_phase();
            }
            Action::MarkModelReady => {
                let _ = self.plane.mark_model_ready();
            }
            Action::BeginStartupReconcile => {
                self.plane.begin_startup_reconcile();
            }
            Action::SettleStartupReconcile => {
                self.plane.settle_startup_reconcile();
            }
            Action::BeginStartupRooms => {
                self.plane.begin_startup_rooms();
            }
            Action::SettleStartupRooms => {
                self.plane.settle_startup_rooms();
            }
            Action::OverlayWholeModel => {
                let found = DiscoveredBatch {
                    project: "P".to_owned(),
                    dbnum: DESI_DB,
                    db_type: "DESI".to_owned(),
                    phase: DataPhase::Design,
                    epoch_id: 0,
                    intent: BatchIntent::ModelOnly,
                    model_start_sesno: Some(0),
                    path: PathBuf::from(format!("P/db{DESI_DB}")),
                    file_name: format!("db{DESI_DB}"),
                    applied_sesno: 1,
                    file_latest_sesno: 1,
                    previous_observed_sesno: 1,
                    first_pending_sesno_time: None,
                    file_latest_sesno_time: None,
                    reinit_requested: false,
                    regen_roots: Vec::new(),
                    catalogue_stamps: Default::default(),
                };
                let _ = self.plane.enqueue(&found, false, "t", || self.next_task_id());
                let snapshot = self.plane.snapshot();
                let queued = snapshot.iter().find(|r| r.dbnum == DESI_DB && r.state == "queued")
                    .ok_or("WholeModelPreserved: model request vanished")?;
                if queued.model_start_sesno != Some(0) {
                    return Err("WholeModelPreserved: whole-library floor lost".into());
                }
                if let Some(prior) = before_queue.iter()
                    .find(|r| r.dbnum == DESI_DB && r.state == "queued" && r.epoch_id != 0)
                    && (queued.epoch_id != prior.epoch_id || queued.phase != prior.phase
                        || queued.intent != prior.intent)
                {
                    return Err("EpochGatePreserved: overlay changed a gated row".into());
                }
            }
            Action::InstallDesiManifestAndEnqueue => {
                let epoch_id = before_init.epoch_id;
                let _ = self
                    .plane
                    .install_manifest(epoch_id, [DataPhase::Design], false, []);
                let found = DiscoveredBatch {
                    project: "P".to_owned(),
                    dbnum: DESI_DB,
                    db_type: "DESI".to_owned(),
                    phase: DataPhase::Design,
                    epoch_id,
                    intent: BatchIntent::ApplyWindow,
                    model_start_sesno: None,
                    path: PathBuf::from(format!("P/db{DESI_DB}")),
                    file_name: format!("db{DESI_DB}"),
                    applied_sesno: 0,
                    file_latest_sesno: 1,
                    previous_observed_sesno: 0,
                    first_pending_sesno_time: None,
                    file_latest_sesno_time: None,
                    reinit_requested: false,
                    regen_roots: Vec::new(),
                    catalogue_stamps: Default::default(),
                };
                let (_outcome, _effects) =
                    self.plane
                        .enqueue(&found, false, "2026-12-07T00:00:00Z", || {
                            self.next_task_id()
                        });
            }
        }
        if !matches!(action, Action::Finish(DbTarget::Desi))
            && before_queue.iter().any(|r| r.dbnum == DESI_DB && r.model_start_sesno == Some(0))
            && !self.plane.snapshot().iter().any(|r| r.dbnum == DESI_DB
                && r.model_start_sesno == Some(0))
        {
            return Err("WholeModelPreserved: request disappeared before completion".into());
        }
        // 每一步都核对仍未执行的模型范围。仅完成运行行可消耗该行的请求。
        for row in before_queue.iter().filter(|row| row.dbnum == DESI_DB) {
            let Some(floor) = row.model_start_sesno else { continue };
            if row.state == "running" && matches!(action, Action::Finish(DbTarget::Desi)) {
                continue;
            }
            if !self.plane.snapshot().iter().any(|next| {
                next.dbnum == row.dbnum && next.end_sesno >= row.end_sesno
                    && next.model_start_sesno.is_some_and(|start| start <= floor)
            }) {
                return Err(format!("ModelRequestPreserved: lost model range {floor}..{}", row.end_sesno));
            }
        }
        Ok(())
    }
}

fn check_two_row_cap(harness: &ModelHarness) -> Result<(), String> {
    let snap = harness.plane.snapshot();
    for db in [META_DB, DESI_DB] {
        let queued = snap
            .iter()
            .filter(|r| r.dbnum == db && r.state != "running")
            .count();
        let running = snap
            .iter()
            .filter(|r| r.dbnum == db && r.state == "running")
            .count();
        if queued > 1 || running > 1 {
            return Err(format!(
                "TwoRowCap violated for dbnum={db}: queued={queued}, running={running}"
            ));
        }
    }
    Ok(())
}

fn run_bmc<FActions, FInv>(
    label: &str,
    startup_autorun: bool,
    max_depth: usize,
    max_states: usize,
    next_actions: FActions,
    check_state: FInv,
) where
    FActions: Fn(&ModelHarness) -> Vec<Action>,
    FInv: Fn(&ModelHarness) -> Result<(), String>,
{
    let initial = ModelHarness::new(startup_autorun);
    if let Err(err) = check_state(&initial) {
        panic!("[{label}] initial state violated invariant: {err}");
    }
    let mut visited: HashSet<CanonicalState> = HashSet::new();
    visited.insert(initial.state());
    let mut frontier: VecDeque<Vec<Action>> = VecDeque::new();
    frontier.push_back(Vec::new());

    let mut max_seen_depth = 0usize;
    while let Some(path) = frontier.pop_front() {
        max_seen_depth = max_seen_depth.max(path.len());
        if path.len() >= max_depth || visited.len() >= max_states {
            continue;
        }

        let mut base = ModelHarness::new(startup_autorun);
        for &act in &path {
            base.apply(act)
                .expect("prefix path already validated before enqueueing");
        }
        let actions = next_actions(&base);

        for act in actions {
            let mut next = ModelHarness::new(startup_autorun);
            for &prev in &path {
                next.apply(prev)
                    .expect("prefix path already validated before enqueueing");
            }
            if let Err(err) = next.apply(act) {
                let mut trace = path.clone();
                trace.push(act);
                panic!(
                    "[{label}] invariant violation after {} explored states (depth {}): {err}\nCounterexample trace:\n{}",
                    visited.len(),
                    trace.len(),
                    trace
                        .iter()
                        .enumerate()
                        .map(|(i, a)| format!("  {}. {}", i + 1, a.describe()))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
            }
            if let Err(err) = check_state(&next) {
                let mut trace = path.clone();
                trace.push(act);
                panic!(
                    "[{label}] state invariant violation after {} explored states (depth {}): {err}\nState: {:?}\nCounterexample trace:\n{}",
                    visited.len(),
                    trace.len(),
                    next.state(),
                    trace
                        .iter()
                        .enumerate()
                        .map(|(i, a)| format!("  {}. {}", i + 1, a.describe()))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
            }
            let st = next.state();
            if visited.insert(st) {
                if visited.len() >= max_states {
                    break;
                }
                let mut next_path = path.clone();
                next_path.push(act);
                frontier.push_back(next_path);
            }
        }
    }

    println!(
        "[BMC PASS] {label}: explored {} distinct states up to depth {} (bound max_depth={max_depth}, max_states={max_states})",
        visited.len(),
        max_seen_depth
    );
}

#[test]
fn bmc_phase_barrier_and_epoch_isolation() {
    run_bmc(
        "bmc_phase_barrier_and_epoch_isolation",
        true,
        6,
        3000,
        |h| {
            let init = h.plane.initialization_snapshot();
            let snap = h.plane.snapshot();
            let mut acts = Vec::new();
            if init.epoch_id < 2 {
                acts.push(Action::BeginDiscovery);
            }
            if init.epoch_id > 0 {
                acts.push(Action::InstallManifest {
                    has_meta: true,
                    has_desi: true,
                    held: false,
                    meta_blocker: false,
                });
                acts.push(Action::InstallManifest {
                    has_meta: false,
                    has_desi: true,
                    held: false,
                    meta_blocker: true,
                });
                acts.push(Action::AdoptStaleRows);
                acts.push(Action::MarkFailedScopedMeta);
                acts.push(Action::LiftScopedMeta);
            }
            for db in [DbTarget::Meta, DbTarget::Desi] {
                acts.push(Action::Enqueue {
                    db,
                    reinit: false,
                    end_sesno: 1,
                    use_current_epoch: init.epoch_id > 0,
                    hold: false,
                });
                if snap.iter().any(|r| r.dbnum == db.dbnum() && r.state == "running") {
                    acts.push(Action::RecordFrozenEnd { db, new_end: 1 });
                    acts.push(Action::RecordFrozenEnd { db, new_end: 2 });
                    acts.push(Action::Finish(db));
                }
            }
            if snap.iter().any(|r| r.dbnum == DESI_DB && r.state == "queued") {
                acts.push(Action::TagNodeOrigin(DbTarget::Desi));
            }
            acts.push(Action::TogglePause);
            acts.push(Action::NextDispatch { link_open: true });
            acts.push(Action::NextDispatch { link_open: false });
            acts.push(Action::BeginRoomResidentGate);
            acts.push(Action::ReleaseRoomResidentGate);
            acts.push(Action::BeginFullModel);
            acts.push(Action::EndFullModel);
            acts
        },
        check_two_row_cap,
    );
}

#[test]
fn bmc_zero_epoch_model_requests_respect_an_active_data_phase() {
    run_bmc(
        "bmc_zero_epoch_model_requests_respect_an_active_data_phase",
        true, 7, 3000,
        |h| {
            let init = h.plane.initialization_snapshot();
            if init.epoch_id == 0 {
                return vec![Action::BeginDiscovery];
            }
            if init.phases.is_empty() {
                return vec![Action::InstallManifest {
                    has_meta: true, has_desi: true, held: false, meta_blocker: false,
                }];
            }
            let mut acts = vec![
                Action::RequestModel { mixed: false, floor: Some(0) },
                Action::RequestModel { mixed: false, floor: Some(1) },
                Action::NextDispatch { link_open: true },
            ];
            for db in [DbTarget::Desi, DbTarget::Meta] {
                acts.push(Action::Enqueue {
                    db, reinit: false, end_sesno: 2, use_current_epoch: true, hold: false,
                });
            }
            acts
        },
        check_two_row_cap,
    );
}

#[test]
fn bmc_model_request_survives_data_coverage_and_stage_changes() {
    run_bmc(
        "bmc_model_request_survives_data_coverage_and_stage_changes",
        true, 7, 3000,
        |h| {
            let mut acts = vec![
                Action::Enqueue { db: DbTarget::Desi, reinit: true, end_sesno: 2, use_current_epoch: false, hold: false },
                Action::RequestModel { mixed: false, floor: None },
                Action::RequestModel { mixed: false, floor: Some(1) },
                Action::RequestModel { mixed: true, floor: Some(0) },
                Action::RequestModel { mixed: true, floor: Some(1) },
                Action::NextDispatch { link_open: true },
                Action::DispatchDataOnly,
                Action::RetireCoveredWindow(DbTarget::Desi),
            ];
            for end_sesno in [1, 2] {
                acts.push(Action::Enqueue {
                    db: DbTarget::Desi, reinit: false, end_sesno, use_current_epoch: false, hold: false,
                });
            }
            if h.plane.snapshot().iter().any(|r| r.state == "running") {
                acts.push(Action::RecordFrozenEnd { db: DbTarget::Desi, new_end: 2 });
                acts.push(Action::Finish(DbTarget::Desi));
            }
            acts
        },
        check_two_row_cap,
    );
}

#[test]
fn bmc_reinitialize_intent_survives_overlap() {
    run_bmc(
        "bmc_reinitialize_intent_survives_overlap",
        true,
        7,
        3000,
        |h| {
            let snap = h.plane.snapshot();
            let mut acts = vec![
                Action::Enqueue {
                    db: DbTarget::Desi,
                    reinit: false,
                    end_sesno: 1,
                    use_current_epoch: false,
                    hold: false,
                },
                Action::Enqueue {
                    db: DbTarget::Desi,
                    reinit: true,
                    end_sesno: 1,
                    use_current_epoch: false,
                    hold: false,
                },
                Action::Enqueue {
                    db: DbTarget::Desi,
                    reinit: false,
                    end_sesno: 2,
                    use_current_epoch: false,
                    hold: false,
                },
                Action::NextDispatch { link_open: true },
            ];
            if snap.iter().any(|r| r.dbnum == DESI_DB && r.state == "running") {
                acts.push(Action::RecordFrozenEnd {
                    db: DbTarget::Desi,
                    new_end: 1,
                });
                acts.push(Action::RecordFrozenEnd {
                    db: DbTarget::Desi,
                    new_end: 2,
                });
                acts.push(Action::Finish(DbTarget::Desi));
            }
            if snap.iter().any(|r| r.dbnum == DESI_DB && r.state == "queued") {
                acts.push(Action::RetireCoveredWindow(DbTarget::Desi));
            }
            acts
        },
        check_two_row_cap,
    );
}

#[test]
fn bmc_model_ready_safety_under_full_model_inflight() {
    run_bmc(
        "bmc_model_ready_safety_under_full_model_inflight",
        true,
        6,
        2000,
        |h| {
            let init = h.plane.initialization_snapshot();
            let mut acts = Vec::new();
            if init.epoch_id < 1 {
                acts.push(Action::BeginDiscovery);
            } else {
                acts.push(Action::InstallManifest {
                    has_meta: false,
                    has_desi: false,
                    held: false,
                    meta_blocker: false,
                });
            }
            acts.push(Action::OpenModelPhase);
            acts.push(Action::BeginFullModel);
            acts.push(Action::EndFullModel);
            acts.push(Action::MarkModelReady);
            acts.push(Action::BeginStartupReconcile);
            acts.push(Action::SettleStartupReconcile);
            acts.push(Action::BeginStartupRooms);
            acts.push(Action::SettleStartupRooms);
            acts
        },
        |h| {
            let init = h.plane.initialization_snapshot();
            if init.model_in_flight && init.model_ready {
                return Err("ModelReadyExcludesInFlight violated: model_ready=true while model_in_flight=true".to_owned());
            }
            if init.model_ready && init.status != "model_ready" {
                return Err(format!(
                    "ModelReadyStatusConsistent violated: model_ready=true while status={}",
                    init.status
                ));
            }
            if init.model_ready
                && (!init.data_ready || init.startup_reconcile_pending || init.startup_rooms_pending)
            {
                return Err(format!(
                    "ModelReadyBarriers violated: model_ready=true with data_ready={}, reconcile={}, rooms={}",
                    init.data_ready, init.startup_reconcile_pending, init.startup_rooms_pending
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn bmc_whole_phase_blocker_preserves_earlier_phase() {
    run_bmc(
        "bmc_whole_phase_blocker_preserves_earlier_phase",
        true,
        5,
        1500,
        |h| {
            let init = h.plane.initialization_snapshot();
            let mut acts = Vec::new();
            if init.epoch_id < 1 {
                acts.push(Action::BeginDiscovery);
            } else {
                acts.push(Action::InstallManifest {
                    has_meta: true,
                    has_desi: true,
                    held: false,
                    meta_blocker: false,
                });
                acts.push(Action::Enqueue {
                    db: DbTarget::Meta,
                    reinit: false,
                    end_sesno: 1,
                    use_current_epoch: true,
                    hold: false,
                });
                acts.push(Action::Enqueue {
                    db: DbTarget::Desi,
                    reinit: false,
                    end_sesno: 1,
                    use_current_epoch: true,
                    hold: false,
                });
                acts.push(Action::MarkFailedWholeDesign);
                acts.push(Action::MarkFailedScopedMeta);
            }
            acts
        },
        |h| {
            let init = h.plane.initialization_snapshot();
            let meta_active = init
                .phases
                .get("meta")
                .is_some_and(|c| c.pending + c.running > 0)
                || init.blocked_by.iter().any(|b| b.phase == DataPhase::Meta);
            if meta_active && init.current_phase == Some("design") {
                return Err(
                    "BlockerKeepsEarliestPhase violated: current_phase moved to design while meta phase still has pending/running work or blockers".to_owned(),
                );
            }
            Ok(())
        },
    );
}

#[test]
fn bmc_retire_covered_window_keeps_phase_in_sync() {
    run_bmc(
        "bmc_retire_covered_window_keeps_phase_in_sync",
        true,
        5,
        1500,
        |h| {
            let init = h.plane.initialization_snapshot();
            let snap = h.plane.snapshot();
            let mut acts = Vec::new();
            if init.epoch_id < 1 {
                acts.push(Action::BeginDiscovery);
            } else {
                if init.phases.is_empty() && snap.is_empty() {
                    acts.push(Action::InstallDesiManifestAndEnqueue);
                }
                if snap.iter().any(|r| r.dbnum == DESI_DB && r.state == "queued") {
                    acts.push(Action::RetireCoveredWindow(DbTarget::Desi));
                }
                acts.push(Action::NextDispatch { link_open: true });
                if snap.iter().any(|r| r.dbnum == DESI_DB && r.state == "running") {
                    acts.push(Action::Finish(DbTarget::Desi));
                }
            }
            acts
        },
        |h| {
            let init = h.plane.initialization_snapshot();
            let snap = h.plane.snapshot();
            let active_rows = snap
                .iter()
                .filter(|r| r.epoch_id == init.epoch_id)
                .count();
            if init.epoch_id > 0
                && init.status == "running"
                && active_rows == 0
                && init.blocked_by.is_empty()
                && !init.data_ready
                && !h.plane.rescan_requested()
            {
                return Err(format!(
                    "RetireKeepsPhaseInSync violated: status=running with 0 active rows, no blockers, data_ready=false, rescan_requested=false (current_phase={:?})",
                    init.current_phase
                ));
            }
            Ok(())
        },
    );
}

#[test]
fn bmc_whole_model_preserves_the_window_and_epoch_until_dispatch() {
    run_bmc(
        "bmc_whole_model_preserves_the_window_and_epoch_until_dispatch",
        true,
        8,
        5000,
        |h| {
            let init = h.plane.initialization_snapshot();
            let rows = h.plane.snapshot();
            let mut acts = vec![Action::OverlayWholeModel];
            if init.epoch_id < 2 {
                acts.push(Action::BeginDiscovery);
            }
            if init.epoch_id > 0 {
                if init.status == "discovering" {
                    acts.push(Action::InstallDesiManifestAndEnqueue);
                    acts.push(Action::InstallManifest {
                        has_meta: true, has_desi: true, held: false, meta_blocker: true,
                    });
                }
                acts.push(Action::AdoptStaleRows);
                if !rows.iter().any(|r| r.state == "running") {
                    acts.push(Action::Enqueue {
                        db: DbTarget::Desi, reinit: false, end_sesno: 2,
                        use_current_epoch: true, hold: false,
                    });
                    acts.push(Action::RetireCoveredWindow(DbTarget::Desi));
                }
            }
            if rows.iter().any(|r| r.state == "queued") {
                acts.push(Action::NextDispatch { link_open: true });
            }
            if rows.iter().any(|r| r.state == "running") {
                acts.push(Action::RecordFrozenEnd { db: DbTarget::Desi, new_end: 2 });
                acts.push(Action::Finish(DbTarget::Desi));
            }
            acts
        },
        check_two_row_cap,
    );
}

#[test]
fn bmc_verified_yield_keeps_model_floor_and_contiguous_data() {
    let mut paths=0;
    for floor in [None,Some(0),Some(1)] {
        for queued in [None,Some(0),Some(1)] {
            for advanced in [3,4] {
                let h=ModelHarness::new(true);
                let found=DiscoveredBatch {
                    project:"P".into(),dbnum:DESI_DB,db_type:"DESI".into(),phase:DataPhase::Design,
                    epoch_id:0,intent:BatchIntent::ApplyWindow,model_start_sesno:floor,
                    path:PathBuf::from("P/db7997"),file_name:"db7997".into(),applied_sesno:1,
                    file_latest_sesno:2,previous_observed_sesno:1,first_pending_sesno_time:None,
                    file_latest_sesno_time:None,reinit_requested:false,regen_roots:Vec::new(),
                    catalogue_stamps:std::collections::BTreeMap::from([(6001,1)]),
                };
                let _=h.plane.enqueue(&found,false,"t",||h.next_task_id());
                let first=h.plane.freeze_next(&LinkGateState::Open).0.unwrap();
                h.plane.record_frozen_source(DESI_DB,true,"obsolete".into());
                if queued.is_some() {
                    let next=DiscoveredBatch{model_start_sesno:queued,file_latest_sesno:4,..found.clone()};
                    let _=h.plane.enqueue(&next,false,"t",||h.next_task_id());
                }
                let next=DiscoveredBatch{file_latest_sesno:advanced,..found};
                let (out,_)=h.plane.enqueue_remainder(&first.task_id,&next,"t",||h.next_task_id());
                assert_ne!(out.info.task_id,first.task_id);
                assert_eq!(h.plane.snapshot().len(),2);
                assert!(h.plane.freeze_next(&LinkGateState::Open).0.is_none());
                h.plane.finish(DESI_DB);
                let job=h.plane.freeze_next(&LinkGateState::Open).0.unwrap();
                assert_eq!(job.start_sesno,2);
                assert!(job.frozen_source_token.is_none());
                assert_eq!(job.end_sesno,if queued.is_some(){4}else{advanced});
                assert_eq!(job.model_start_sesno,floor.into_iter().chain(queued).min());
                assert_eq!(job.catalogue_stamps.get(&6001),Some(&1));
                paths+=1;
            }
        }
    }
    assert_eq!(paths,18);
}

/// 对实际队列穷举三次发现及其间所有冻结位置，检查退队和冻结吸收。
#[test]
fn bmc_model_requirements_survive_data_coverage() {
    use aios_increment::{
        BatchControlPlane, BatchIntent, ControlPlaneConfig, DataPhase, DiscoveredBatch,
        LinkGateState, AppliedWatermark, RegenRoot,
    };
    let mut checked = 0;
    for code in 0..125 {
        for split in 1..=3 {
            let cp = BatchControlPlane::new(ControlPlaneConfig {
                startup_autorun: true,
                ..Default::default()
            });
            let mut full = false;
            let mut explicit = false;
            let mut earliest = None;
            let mut running = None;
            for i in 0..3 {
                let kind = code / 5_i32.pow(i) % 5;
                let intent = if kind == 0 {
                    BatchIntent::ApplyWindow
                } else {
                    BatchIntent::ModelOnly
                };
                let floor = match kind {
                    1 => Some(0),
                    2 => Some(1),
                    3 => Some(2),
                    _ => None,
                };
                full |= kind == 1 || kind == 4;
                explicit |= kind == 3;
                if kind == 2 {
                    earliest = Some(1);
                }
                let found = DiscoveredBatch {
                    project: "P".into(),
                    dbnum: 7997,
                    db_type: "DESI".into(),
                    phase: DataPhase::Design,
                    epoch_id: 0,
                    intent,
                    model_start_sesno: floor,
                    path: "f".into(),
                    file_name: "f".into(),
                    applied_sesno: 2,
                    file_latest_sesno: if kind == 0 { 3 } else { 2 },
                    previous_observed_sesno: 2,
                    first_pending_sesno_time: None,
                    file_latest_sesno_time: None,
                    reinit_requested: false,
                    regen_roots: if kind == 3 {
                        vec![RegenRoot {
                            refno: "24381/1".into(),
                            noun: "EQUI".into(),
                        }]
                    } else {
                        vec![]
                    },
                    catalogue_stamps: if kind == 3 {
                        [(7000, 12)].into_iter().collect()
                    } else {
                        Default::default()
                    },
                };
                let (outcome, _) = cp.enqueue(&found, false, "now", || format!("task-{i}"));
                if running.is_none() && (full || explicit || earliest.is_some()) {
                    let applied = AppliedWatermark {
                        dbnum: 7997,
                        initialized: true,
                        owner_project: "P".into(),
                        db_type: "DESI".into(),
                        file_path: "f".into(),
                        applied_sesno: 3,
                    };
                    assert!(
                        !cp.retire_covered_window(&outcome.info.task_id, &applied).0,
                        "retired code={code} split={split} i={i}"
                    );
                }
                if i + 1 == split {
                    running = cp.freeze_next(&LinkGateState::Open).0;
                }
            }
            let mut job = running.unwrap_or_else(|| panic!("missing code={code} split={split}"));
            let (absorbed, _) = cp.record_frozen_end(7997, 3, None);
            job.apply_frozen_end(3, &absorbed);
            cp.finish(7997);
            let next = cp.freeze_next(&LinkGateState::Open).0;
            let jobs = [Some(job), next];
            let has = |p: fn(&aios_increment::FrozenBatch) -> bool| jobs.iter().flatten().any(p);
            if full {
                assert!(
                    has(|j| j.model_start_sesno == Some(0)),
                    "full code={code} split={split} {jobs:?}"
                );
            } else if earliest.is_some() {
                assert!(
                    has(|j| j.model_start_sesno == Some(1)),
                    "floor code={code} split={split} {jobs:?}"
                );
            }
            if explicit {
                assert!(
                    has(|j| !j.regen_roots.is_empty() && j.catalogue_stamps.get(&7000) == Some(&12)),
                    "roots code={code} split={split} {jobs:?}"
                );
            }
            checked += 1;
        }
    }
    println!("[BMC PASS] {checked} ordered queue schedules");
}

#[test]
fn bmc_split_remainder_never_discards_unapplied_sessions() {
    use aios_increment::{
        BatchControlPlane, BatchIntent, ControlPlaneConfig, DataPhase, DiscoveredBatch,
        LinkGateState, RegenRoot,
    };
    let mut checked = 0;
    for floor in [None, Some(0), Some(1)] {
        for committed in 2..=4 {
            for next in [None, Some(5), Some(6)] {
                for peer in [false, true] {
                    let cp = BatchControlPlane::new(ControlPlaneConfig {
                        startup_autorun: true,
                        ..Default::default()
                    });
                    let request = DiscoveredBatch {
                        project: "P".into(),
                        dbnum: 7997,
                        db_type: "DESI".into(),
                        phase: DataPhase::Design,
                        epoch_id: 0,
                        intent: BatchIntent::ApplyWindow,
                        model_start_sesno: floor,
                        path: "f".into(),
                        file_name: "f".into(),
                        applied_sesno: 1,
                        file_latest_sesno: 5,
                        previous_observed_sesno: 1,
                        first_pending_sesno_time: None,
                        file_latest_sesno_time: None,
                        reinit_requested: false,
                        regen_roots: Vec::new(),
                        catalogue_stamps: Default::default(),
                    };
                    let _ = cp.enqueue(&request, false, "t", || "initial".into());
                    let _running = cp.freeze_next(&LinkGateState::Open).0.unwrap();
                    if let Some(target) = next {
                        let later = DiscoveredBatch {
                            file_latest_sesno: target,
                            model_start_sesno: None,
                            ..request.clone()
                        };
                        let _ = cp.enqueue(&later, false, "t", || "later".into());
                    }
                    if peer {
                        let targeted = DiscoveredBatch {
                            intent: BatchIntent::ModelOnly,
                            model_start_sesno: Some(5),
                            regen_roots: vec![RegenRoot {
                                refno: "24381/1".into(),
                                noun: "EQUI".into(),
                            }],
                            ..request.clone()
                        };
                        let _ = cp.enqueue(&targeted, false, "t", || "peer".into());
                    }
                    let rest = DiscoveredBatch {
                        applied_sesno: committed,
                        ..request
                    };
                    let _ = cp.enqueue_remainder(&_running.task_id, &rest, "t", || "tail".into());
                    cp.finish(7997);
                    let job = cp
                        .freeze_next(&LinkGateState::Open)
                        .0
                        .expect("unapplied tail");
                    assert_eq!(job.intent, BatchIntent::ApplyWindow);
                    assert_eq!(job.start_sesno, committed + 1);
                    assert_eq!(job.end_sesno, next.unwrap_or(5));
                    assert_eq!(job.model_start_sesno, floor.or(peer.then_some(5)));
                    assert_eq!(job.regen_roots.len(), usize::from(peer));
                    checked += 1;
                }
            }
        }
    }
    assert_eq!(checked, 54);
    println!("[BMC PASS] {checked} split-window schedules");
}
