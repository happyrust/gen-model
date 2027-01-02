---- MODULE IncrementControlPlane ----
\* Formal protocol model of `crates/aios-increment` (`PhaseCoordinator` + `BatchControlPlane`).
\* Mirrors the fixed Rust state machine with PhaseBarrierRespected, ModelReadyExcludesInFlight,
\* BlockerKeepsEarliestPhase, and RetireKeepsPhaseInSync enforced.

EXTENDS Naturals

CONSTANTS MaxEpoch

VARIABLES
    epoch,            \* u64: active discovery epoch (0..MaxEpoch)
    status,           \* "discovering" | "running" | "blocked" | "data_ready" | "model_running" | "model_ready"
    currentPhase,     \* "none" | "meta" | "design"
    metaPending,      \* 0..1: pending/running meta units in current epoch
    desiPending,      \* 0..1: pending/running design units in current epoch
    desiRowEpoch,     \* 0..MaxEpoch: epoch stamped on queued design batch (0 = absent)
    desiRowState,     \* "none" | "queued" | "running" | "retired"
    wholeDue,         \* a full-library request has not yet been dispatched
    modelOnly,        \* the data window was covered, the model task still remains
    dataReady,        \* BOOLEAN
    modelPhaseOpen,   \* BOOLEAN
    modelInFlight,    \* BOOLEAN
    modelReady,       \* BOOLEAN
    wholeDesiBlocker, \* BOOLEAN: whole-phase blocker on Design
    lastDispatchBad   \* BOOLEAN: witness if a dispatch violated phase barrier or epoch isolation

vars == <<epoch, status, currentPhase, metaPending, desiPending, desiRowEpoch,
          desiRowState, dataReady, modelPhaseOpen, modelInFlight, modelReady,
          wholeDesiBlocker, lastDispatchBad, wholeDue, modelOnly>>

Init ==
    /\ epoch = 0
    /\ status = "discovering"
    /\ currentPhase = "none"
    /\ metaPending = 0
    /\ desiPending = 0
    /\ desiRowEpoch = 0
    /\ desiRowState = "none"
    /\ dataReady = FALSE
    /\ modelPhaseOpen = TRUE
    /\ modelInFlight = FALSE
    /\ modelReady = FALSE
    /\ wholeDesiBlocker = FALSE
    /\ lastDispatchBad = FALSE
    /\ wholeDue = FALSE
    /\ modelOnly = FALSE

MinPhase(mp, dp, hasDesiBlocker) ==
    IF mp > 0 THEN "meta"
    ELSE IF dp > 0 \/ hasDesiBlocker THEN "design"
    ELSE "none"

\* crates/aios-increment/src/phase.rs :: PhaseCoordinator::begin_discovery
BeginDiscovery ==
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ epoch < MaxEpoch
    /\ epoch' = epoch + 1
    /\ status' = "discovering"
    /\ currentPhase' = "none"
    /\ metaPending' = 0
    /\ desiPending' = 0
    /\ dataReady' = FALSE
    /\ modelReady' = FALSE
    /\ modelPhaseOpen' = FALSE
    /\ wholeDesiBlocker' = FALSE
    /\ desiRowState' = IF desiRowState = "retired" THEN "none" ELSE desiRowState
    /\ UNCHANGED <<desiRowEpoch, modelInFlight, lastDispatchBad>>

\* crates/aios-increment/src/phase.rs :: PhaseCoordinator::install_manifest
\* combined with BatchControlPlane::enqueue for a Meta+Design round (epoch 1) or Design-only round.
InstallMetaAndDesignManifest ==
    /\ UNCHANGED wholeDue
    /\ modelOnly' = FALSE
    /\ epoch > 0
    /\ status = "discovering"
    /\ metaPending' = 1
    /\ desiPending' = 1
    /\ desiRowEpoch' = epoch
    /\ desiRowState' = "queued"
    /\ wholeDesiBlocker' = FALSE
    /\ currentPhase' = "meta"
    /\ dataReady' = FALSE
    /\ modelReady' = FALSE
    /\ modelPhaseOpen' = TRUE
    /\ status' = "running"
    /\ UNCHANGED <<epoch, modelInFlight, lastDispatchBad>>

\* crates/aios-increment/src/phase.rs :: PhaseCoordinator::install_manifest([]) (settled manifest)
InstallEmptyManifest ==
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ epoch > 0
    /\ status = "discovering"
    /\ metaPending' = 0
    /\ desiPending' = 0
    /\ wholeDesiBlocker' = FALSE
    /\ currentPhase' = "none"
    /\ dataReady' = TRUE
    /\ modelReady' = FALSE
    /\ modelPhaseOpen' = TRUE
    /\ status' = "data_ready"
    /\ UNCHANGED <<epoch, desiRowEpoch, desiRowState, modelInFlight, lastDispatchBad>>

\* crates/aios-increment/src/control_plane.rs :: BatchControlPlane::adopt_stale_rows
AdoptStaleRows ==
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ epoch > 0
    /\ desiRowState = "queued"
    /\ desiRowEpoch # 0
    /\ desiRowEpoch # epoch
    /\ desiRowEpoch' = epoch
    /\ desiPending' = 1
    /\ currentPhase' = MinPhase(metaPending, 1, wholeDesiBlocker)
    /\ dataReady' = FALSE
    /\ modelReady' = FALSE
    /\ status' = IF wholeDesiBlocker /\ currentPhase' = "design" THEN "blocked" ELSE "running"
    /\ UNCHANGED <<epoch, metaPending, desiRowState, modelPhaseOpen, modelInFlight,
                   wholeDesiBlocker, lastDispatchBad>>

\* crates/aios-increment/src/phase.rs :: PhaseCoordinator::reconcile_pending (Meta finished)
CompleteMetaPhase ==
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ epoch > 0
    /\ status = "running"
    /\ currentPhase = "meta"
    /\ metaPending > 0
    /\ metaPending' = 0
    /\ currentPhase' = MinPhase(0, desiPending, wholeDesiBlocker)
    /\ dataReady' = (currentPhase' = "none")
    /\ status' = IF currentPhase' = "none" THEN "data_ready"
                 ELSE IF currentPhase' = "design" /\ wholeDesiBlocker THEN "blocked"
                 ELSE "running"
    /\ UNCHANGED <<epoch, desiPending, desiRowEpoch, desiRowState, modelPhaseOpen,
                   modelInFlight, modelReady, wholeDesiBlocker, lastDispatchBad>>

\* crates/aios-increment/src/control_plane.rs :: BatchControlPlane::next_dispatch + finish
DispatchAndFinishDesign ==
    /\ wholeDue' = FALSE
    /\ modelOnly' = FALSE
    /\ epoch > 0
    /\ status = "running"
    /\ desiRowState = "queued"
    /\ desiRowEpoch = epoch
    /\ currentPhase = "design"
    /\ ~modelInFlight
    /\ ~wholeDesiBlocker
    /\ lastDispatchBad' = (metaPending > 0 \/ desiRowEpoch # epoch)
    /\ desiRowState' = "none"
    /\ desiRowEpoch' = 0
    /\ desiPending' = 0
    /\ currentPhase' = MinPhase(metaPending, 0, wholeDesiBlocker)
    /\ dataReady' = (currentPhase' = "none")
    /\ status' = IF currentPhase' = "none" THEN "data_ready" ELSE "running"
    /\ UNCHANGED <<epoch, metaPending, modelPhaseOpen, modelInFlight, modelReady, wholeDesiBlocker>>

\* crates/aios-increment/src/control_plane.rs :: BatchControlPlane::retire_covered_window
\* Removes the queued row and reconciles pending phase counts for the active epoch.
RetireCoveredDesignWindow ==
    /\ ~wholeDue
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ epoch > 0
    /\ desiRowState = "queued"
    /\ desiRowState' = IF desiRowEpoch = epoch THEN "retired" ELSE "none"
    /\ desiRowEpoch' = 0
    /\ IF desiRowEpoch = epoch THEN
          /\ desiPending' = 0
          /\ currentPhase' = MinPhase(metaPending, 0, wholeDesiBlocker)
          /\ dataReady' = (currentPhase' = "none")
          /\ status' = IF currentPhase' = "none" THEN
                          IF modelReady THEN "model_ready" ELSE "data_ready"
                       ELSE IF currentPhase' = "design" /\ wholeDesiBlocker THEN "blocked"
                       ELSE status
       ELSE
          UNCHANGED <<status, currentPhase, desiPending, dataReady>>
    /\ UNCHANGED <<epoch, metaPending, modelPhaseOpen, modelInFlight, modelReady,
                   wholeDesiBlocker, lastDispatchBad>>

\* ModelOnly(epoch=0) merges into an existing gated Design request.
\* Standalone ungated jobs and the reverse order are exercised in the Rust BMC.
OverlayWholeModel ==
    /\ desiRowState = "queued"
    /\ ~wholeDue
    /\ wholeDue' = TRUE
    /\ desiRowEpoch' = desiRowEpoch
    /\ UNCHANGED <<epoch, status, currentPhase, metaPending, desiPending, desiRowState,
                   dataReady, modelPhaseOpen, modelInFlight, modelReady, wholeDesiBlocker,
                   lastDispatchBad, modelOnly>>

KeepModelAfterCoveredWindow ==
    /\ desiRowState = "queued"
    /\ wholeDue /\ ~modelOnly
    /\ modelOnly' = TRUE
    /\ desiRowEpoch' = 0
    /\ IF desiRowEpoch = epoch THEN
          /\ desiPending' = 0
          /\ currentPhase' = MinPhase(metaPending, 0, wholeDesiBlocker)
          /\ dataReady' = (currentPhase' = "none")
          /\ status' = IF dataReady' THEN "data_ready" ELSE status
       ELSE UNCHANGED <<status, currentPhase, desiPending, dataReady>>
    /\ UNCHANGED <<epoch, metaPending, desiRowState, modelPhaseOpen, modelInFlight,
                   modelReady, wholeDesiBlocker, lastDispatchBad, wholeDue>>

DispatchStandaloneModel ==
    /\ modelOnly /\ wholeDue /\ desiRowEpoch = 0
    /\ ~modelInFlight /\ ~wholeDesiBlocker /\ metaPending = 0 /\ status # "discovering"
    /\ modelOnly' = FALSE /\ wholeDue' = FALSE /\ desiRowState' = "none"
    /\ UNCHANGED <<epoch, status, currentPhase, metaPending, desiPending, desiRowEpoch,
                   dataReady, modelPhaseOpen, modelInFlight, modelReady, wholeDesiBlocker, lastDispatchBad>>

\* crates/aios-increment/src/phase.rs :: PhaseCoordinator::mark_failed (whole-phase Design blocker)
\* Recomputes current_phase via MinPhase so earlier pending/blocked phases keep priority.
MarkDesignWholePhaseFailed ==
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ epoch > 0
    /\ status \in {"running", "data_ready"}
    /\ ~wholeDesiBlocker
    /\ wholeDesiBlocker' = TRUE
    /\ currentPhase' = MinPhase(metaPending, desiPending, TRUE)
    /\ status' = IF currentPhase' = "design" THEN "blocked" ELSE status
    /\ dataReady' = FALSE
    /\ modelReady' = FALSE
    /\ UNCHANGED <<epoch, metaPending, desiPending, desiRowEpoch, desiRowState,
                   modelPhaseOpen, modelInFlight, lastDispatchBad>>

\* crates/aios-increment/src/phase.rs :: PhaseCoordinator::begin_full_model
BeginFullModel ==
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ dataReady
    /\ ~modelInFlight
    /\ modelInFlight' = TRUE
    /\ status' = "model_running"
    /\ modelReady' = FALSE
    /\ UNCHANGED <<epoch, currentPhase, metaPending, desiPending, desiRowEpoch, desiRowState,
                   dataReady, modelPhaseOpen, wholeDesiBlocker, lastDispatchBad>>

\* crates/aios-increment/src/phase.rs :: PhaseCoordinator::end_full_model
EndFullModel ==
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ modelInFlight
    /\ modelInFlight' = FALSE
    /\ status' = IF dataReady THEN "data_ready" ELSE status
    /\ UNCHANGED <<epoch, currentPhase, metaPending, desiPending, desiRowEpoch, desiRowState,
                   dataReady, modelPhaseOpen, modelReady, wholeDesiBlocker, lastDispatchBad>>

\* crates/aios-increment/src/phase.rs :: PhaseCoordinator::mark_model_ready
\* Checks data_ready, model_phase_open, and ~model_in_flight before entering model_ready.
MarkModelReady ==
    /\ ~wholeDue
    /\ UNCHANGED <<wholeDue, modelOnly>>
    /\ dataReady
    /\ modelPhaseOpen
    /\ ~modelInFlight
    /\ ~modelReady
    /\ modelReady' = TRUE
    /\ status' = "model_ready"
    /\ UNCHANGED <<epoch, currentPhase, metaPending, desiPending, desiRowEpoch, desiRowState,
                   dataReady, modelPhaseOpen, modelInFlight, wholeDesiBlocker, lastDispatchBad>>

\* Terminal stuttering action for TLC NoDeadlock check.
Done ==
    /\ \/ status = "model_ready"
       \/ status = "blocked"
       \/ desiRowState = "retired"
    /\ UNCHANGED vars

Next ==
    \/ BeginDiscovery
    \/ InstallMetaAndDesignManifest
    \/ InstallEmptyManifest
    \/ AdoptStaleRows
    \/ CompleteMetaPhase
    \/ DispatchAndFinishDesign
    \/ RetireCoveredDesignWindow
    \/ OverlayWholeModel
    \/ KeepModelAfterCoveredWindow
    \/ DispatchStandaloneModel
    \/ MarkDesignWholePhaseFailed
    \/ BeginFullModel
    \/ EndFullModel
    \/ MarkModelReady
    \/ Done

Spec == Init /\ [][Next]_vars

TypeOK ==
    /\ epoch \in 0..MaxEpoch
    /\ status \in {"discovering", "running", "blocked", "data_ready", "model_running", "model_ready"}
    /\ currentPhase \in {"none", "meta", "design"}
    /\ metaPending \in 0..1
    /\ desiPending \in 0..1
    /\ desiRowEpoch \in 0..MaxEpoch
    /\ desiRowState \in {"none", "queued", "running", "retired"}
    /\ dataReady \in BOOLEAN
    /\ modelPhaseOpen \in BOOLEAN
    /\ modelInFlight \in BOOLEAN
    /\ modelReady \in BOOLEAN
    /\ wholeDesiBlocker \in BOOLEAN
    /\ lastDispatchBad \in BOOLEAN
    /\ wholeDue \in BOOLEAN
    /\ modelOnly \in BOOLEAN

WholeModelPreserved ==
    /\ (wholeDue => desiRowState = "queued")
    /\ (modelOnly => (wholeDue /\ desiPending = 0 /\ desiRowEpoch = 0))

EpochGatePreserved ==
    wholeDue => ((desiRowEpoch = 0) <=> modelOnly)

ModelMergeKeepsDataEpoch ==
    (desiRowState = "queued" /\ ~modelOnly) => desiRowEpoch # 0

PhaseBarrierRespected ==
    ~lastDispatchBad

ModelReadyExcludesInFlight ==
    modelInFlight => ~modelReady

BlockerKeepsEarliestPhase ==
    (metaPending > 0) => (currentPhase # "design")

RetireKeepsPhaseInSync ==
    (desiRowState = "retired" /\ metaPending = 0 /\ ~wholeDesiBlocker) => dataReady

====
