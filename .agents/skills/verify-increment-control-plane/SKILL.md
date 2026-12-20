---
name: verify-increment-control-plane
description: Formally verify `crates/aios-increment` (`BatchControlPlane`, `PhaseCoordinator`, and `batch_queue`) phase barriers, epoch isolation, reinitialize intent preservation, and model-ready gates using bounded explicit-state model checking on the real Rust code and the TLA+ protocol model. Use whenever editing `crates/aios-increment/src/phase.rs`, `batch_queue.rs`, or `control_plane.rs`, or debugging queue dispatch / barrier / model-ready ordering races.
---

# Verify `aios-increment` Control Plane

Formally verify the in-process incremental control plane and phase barrier state machine in `crates/aios-increment` across arbitrary interleavings up to bounded depths, rather than relying only on hand-written scenario tests.

## Coverage & Sync Commit

- `sync_commit` (historical checkpoint) `355107a341542b6f30dcf4e121250bc255d979fe`
- The working tree also covers explicit model requests on top of `db268482c3bb50f52cff2ceec804ba679d74fbb2`. Check uncommitted changes alongside any later commits.
- Covered production files and symbols:
  - `crates/aios-increment/src/phase.rs` — `PhaseCoordinator` (`begin_discovery`, `install_manifest`, `allows_dbnum`, `reconcile_pending`, `mark_failed`, `adopt_rows`, `lift_scoped_blockers`, `begin_full_model`, `end_full_model`, `open_model_phase`, `mark_model_ready`, `begin_room_resident_gate`, `release_room_resident_gate`, `begin_startup_reconcile`, `settle_startup_reconcile`, `begin_startup_rooms`, `settle_startup_rooms`)
  - `crates/aios-increment/src/batch_queue.rs` — `enqueue`, `freeze_next_with_pause_exemptions`, `mark_startup_essential`, `mark_startup_room`
  - `crates/aios-increment/src/control_plane.rs` — `BatchControlPlane` (`enqueue`, `adopt_stale_rows`, `next_dispatch`, `retire_covered_window`, `record_frozen_end`, `finish`, `tag_node_origin`, `pause`, `resume`, `mark_phase_failed`, `lift_scoped_blockers`, `begin_full_model`, `end_full_model`, `mark_model_ready`)
- Verification artifacts:
  - Rust explicit-state BMC on real code: `crates/aios-increment/tests/formal_control_plane_bmc.rs`
  - Phase protocol model in `docs/formal/increment-control-plane/IncrementControlPlane.{tla,cfg}` with `view.mjs`
  - Queue protocol model in the same directory in `ModelRequestQueue.{tla,cfg}` with `queue-view.mjs`

Check whether your changes touch covered code or whether code has drifted since `sync_commit`:

```bash
git diff 355107a341542b6f30dcf4e121250bc255d979fe -- \
  crates/aios-increment/src/phase.rs \
  crates/aios-increment/src/batch_queue.rs \
  crates/aios-increment/src/control_plane.rs
```

Advance `sync_commit` only after the Rust checker and both protocol models have been compared with the code at the new commit.

## Properties Verified

| Property | Plain-language promise & harm if broken | Check in Rust BMC | Check in TLA+ |
| --- | --- | --- | --- |
| `PhaseBarrierRespected` | Never dispatch a `Design` batch while an earlier `Meta` phase still has pending/running work or blockers. Breaking this runs geometry/model work against incomplete metadata. | `bmc_phase_barrier_and_epoch_isolation` | `PhaseBarrierRespected` |
| `PerDbnumMutualExclusion` & `TwoRowCap` | At most one `running` and one `queued` batch per `dbnum`, and never dispatch a `dbnum` that is already running. Breaking this races two writers on the same database. | `bmc_phase_barrier_and_epoch_isolation` | — |
| `StaleEpochNeverDispatched` | A queued batch stamped with a superseded `epoch_id` is never dispatched until explicitly adopted into the active epoch. Breaking this bypasses manifest blockers. | `bmc_phase_barrier_and_epoch_isolation` | Modeled via `AdoptStaleRows` & `DispatchAndFinishDesign` |
| `GatesEnforcedOnDispatch` | `LinkGateState::Down`, `paused` (without exemption), `model_in_flight`, and `room_resident_gate` (for non-`Meta` phases) each block dispatch. Breaking this mutates SurrealDB before gates clear. | `bmc_phase_barrier_and_epoch_isolation` | Modeled on `DispatchAndFinishDesign` |
| `ReinitializeIntentSurvivesOverlap` | A queued `Reinitialize` batch is never silently dropped by `record_frozen_end` or `retire_covered_window`. Breaking this skips required full-dbnum rebuilds. | `bmc_reinitialize_intent_survives_overlap` | — |
| `ModelReadyExcludesInFlight` | `model_ready` must never become `true` while `model_in_flight` is `true` (and implies `status == "model_ready"` and settled data/reconcile/room barriers). Breaking this unlocks post-processing mid-rebuild. | `bmc_model_ready_safety_under_full_model_inflight` | `ModelReadyExcludesInFlight` |
| `BlockerKeepsEarliestPhase` | Failing a later phase (`Design`) must not overwrite `current_phase` forward past an unfinished earlier phase (`Meta`). Breaking this misreports phase barriers and hides earlier work. | `bmc_whole_phase_blocker_preserves_earlier_phase` | `BlockerKeepsEarliestPhase` |
| `RetireKeepsPhaseInSync` | Retiring a covered queue row must keep `PhaseCoordinator` pending counts and `data_ready` in sync. Breaking this strands the coordinator in `status="running"` with an empty queue. | `bmc_retire_covered_window_keeps_phase_in_sync` | `RetireKeepsPhaseInSync` |
| `EpochGatePreserved` | A covered data window with an explicit model request becomes an independent epoch-zero task. Its old epoch may finish while the model stage is disabled. | `bmc_whole_model_preserves_the_window_and_epoch_until_dispatch`, `bmc_zero_epoch_model_requests_respect_an_active_data_phase` | `EpochGatePreserved`, `WholeModelPreserved` |
| Verified handoff | A superseded window transfers its original model floor, roots and catalogue stamps to a distinct successor at the actual data watermark. | bmc_verified_yield_keeps_model_floor_and_contiguous_data | YieldWindow, ModelRequestPreserved |
| `ModelRequestPreserved` | Data coverage alone cannot complete an explicit model request. Disabling model dispatch must leave the request queued and permit the data half to run. | `bmc_model_request_survives_data_coverage_and_stage_changes` | `ModelRequestPreserved`, `ModelGate`, `DataCanRun`, `ModelCanResume` |


## Scope, Bounds & Exclusions

- **Rust BMC bounds**: 2 representative databases (`8191` `SYST`/`Meta`, `7997` `DESI`/`Design`), `epoch_id <= 2`, `sesno` in `{1, 2}`, BFS depth limits 5–8 with per-test state caps (1,500–5,000 distinct canonical states).
- The phase model bounds `MaxEpoch` to 2, with one Meta unit and one Design unit. TLC explores 94 states and 270 steps.
- Reinitialization preserves the explicit floor. The queue model uses one Design database, one fixed target and floors representing full, incremental and no explicit request. TLC explores 90 states and 674 steps. It checks dispatch eligibility and request retention. It makes no fairness or eventual completion guarantee.
- The two phases abstract away the Catalogue phase. Watch filters, retry timers, the contents of explicit root and catalogue payloads, source files, async I/O and process restarts require other tests. Use the control-plane unit tests for payloads and the isolated increment replays for service behavior.

## How to Run

### 1. Exercise the production queue

All nine bounded checks are active. The verified-yield check explores 18 paths through real queue operations and verifies successor coverage, payload retention and token invalidation. The three historical failures for model readiness, phase blockers and retirement are regression tests.

```bash
cargo test --locked -p aios-increment --lib --test formal_control_plane_bmc --test stress_control_plane -- --include-ignored --nocapture
```

### 2. Run all three models with `/statechart`

Run from the repository root in PowerShell with a JDK, Node and the statechart skill installed. Set `TLA2TOOLS` to the local TLC jar if needed. Keep all generated files in a fresh scratch directory.

```powershell
$tool = Join-Path $HOME '.agents/skills/statechart/scripts/statechart.ts'
$work = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
New-Item -ItemType Directory -Path $work | Out-Null
Copy-Item -Path 'docs/formal/increment-control-plane/*' -Destination $work
Push-Location -LiteralPath $work
try {
    node --disable-warning=ExperimentalWarning $tool IncrementControlPlane.tla --config IncrementControlPlane.cfg --view view.mjs --out phase
    if ($LASTEXITCODE) { throw 'phase check failed' }
    node --disable-warning=ExperimentalWarning $tool ModelRequestQueue.tla --config ModelRequestQueue.cfg --view queue-view.mjs --out queue
    if ($LASTEXITCODE) { throw 'queue check failed' }
    node --disable-warning=ExperimentalWarning $tool IncrementRecovery.tla --config IncrementRecovery.cfg --view recovery-view.mjs --out recovery
    if ($LASTEXITCODE) { throw 'recovery check failed' }
    Get-Content phase/report.md, queue/report.md, recovery/report.md, phase/chart.mmd, queue/chart.mmd
} finally { Pop-Location }
```

Review all three reports and the available charts. The recovery model reaches 532 states and exceeds the default 500-state chart budget. Check DataFirst, NoStaleCompletion, NoStaleSettlement, NoFalseReady and PreserveRequest in the report. Phase view hides `Done` self-loops. Both charts collapse transitions within a label.

## Interpreting Failures: Real Bug vs. Modeling Error

1. **Inspect the counterexample trace first**: Both the Rust BMC and `/statechart` print the exact sequence of actions leading to the violation.
2. **Real bug**: If every action in the trace is a valid production call sequence from `src/runtime_exec/increment_manager.rs`, `manual_update.rs`, or `batch_worker/runner.rs`, and the violated invariant still describes a real system promise, it is a real bug. Report it with the shortest trace; never weaken the invariant or model to make it pass.
3. **Modeling error**: If an invariant failed only because the test harness or TLA+ model split an atomic production sequence (for example, modeling `install_manifest` without its paired `enqueue` in `increment_manager.rs`) or allowed an impossible argument combination, fix the harness/model step to match the real caller boundary.
4. **Intended behavior change**: When a code change intentionally alters phase gating or model-ready semantics:
   - Update the Rust checker, relevant TLA+ model and its view together.
   - Run all checks again. Confirm a broken variant triggers each new guard in a scratch copy before advancing `sync_commit`.
