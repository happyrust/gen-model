---
name: verify-increment-control-plane
description: Formally verify `crates/aios-increment` (`BatchControlPlane`, `PhaseCoordinator`, and `batch_queue`) phase barriers, epoch isolation, reinitialize intent preservation, and model-ready gates using bounded explicit-state model checking on the real Rust code and the TLA+ protocol model. Use whenever editing `crates/aios-increment/src/phase.rs`, `batch_queue.rs`, or `control_plane.rs`, or debugging queue dispatch / barrier / model-ready ordering races.
---

# Verify `aios-increment` Control Plane

Formally verify the in-process incremental control plane and phase barrier state machine in `crates/aios-increment` across arbitrary interleavings up to bounded depths, rather than relying only on hand-written scenario tests.

## Coverage & Sync Commit

- `sync_commit`: `355107a341542b6f30dcf4e121250bc255d979fe`
- Covered production files and symbols:
  - `crates/aios-increment/src/phase.rs` — `PhaseCoordinator` (`begin_discovery`, `install_manifest`, `allows_dbnum`, `reconcile_pending`, `mark_failed`, `adopt_rows`, `lift_scoped_blockers`, `begin_full_model`, `end_full_model`, `open_model_phase`, `mark_model_ready`, `begin_room_resident_gate`, `release_room_resident_gate`, `begin_startup_reconcile`, `settle_startup_reconcile`, `begin_startup_rooms`, `settle_startup_rooms`)
  - `crates/aios-increment/src/batch_queue.rs` — `enqueue`, `freeze_next_with_pause_exemptions`, `mark_startup_essential`, `mark_startup_room`
  - `crates/aios-increment/src/control_plane.rs` — `BatchControlPlane` (`enqueue`, `adopt_stale_rows`, `next_dispatch`, `retire_covered_window`, `record_frozen_end`, `finish`, `tag_node_origin`, `pause`, `resume`, `mark_phase_failed`, `lift_scoped_blockers`, `begin_full_model`, `end_full_model`, `mark_model_ready`)
- Verification artifacts:
  - Rust explicit-state BMC on real code: `crates/aios-increment/tests/formal_control_plane_bmc.rs`
  - TLA+ protocol model & view: `docs/formal/increment-control-plane/IncrementControlPlane.tla`, `docs/formal/increment-control-plane/IncrementControlPlane.cfg`, `docs/formal/increment-control-plane/view.mjs`

Check whether your changes touch covered code or whether code has drifted since `sync_commit`:

```bash
git diff 355107a341542b6f30dcf4e121250bc255d979fe..HEAD -- \
  crates/aios-increment/src/phase.rs \
  crates/aios-increment/src/batch_queue.rs \
  crates/aios-increment/src/control_plane.rs
```

Only advance `sync_commit` in this file after confirming that both `formal_control_plane_bmc.rs` and `IncrementControlPlane.tla` accurately describe the code at the new commit.

## Properties Verified

| Property | Plain-language promise & harm if broken | Check in Rust BMC | Check in TLA+ |
| --- | --- | --- | --- |
| `PhaseBarrierRespected` | Never dispatch a `Design` batch while an earlier `Meta` phase still has pending/running work or blockers. Breaking this runs geometry/model work against incomplete metadata. | `bmc_phase_barrier_and_epoch_isolation` | `PhaseBarrierRespected` |
| `PerDbnumMutualExclusion` & `TwoRowCap` | At most one `running` and one `queued` batch per `dbnum`, and never dispatch a `dbnum` that is already running. Breaking this races two writers on the same database. | `bmc_phase_barrier_and_epoch_isolation` | — |
| `StaleEpochNeverDispatched` | A queued batch stamped with a superseded `epoch_id` is never dispatched until explicitly adopted into the active epoch. Breaking this bypasses manifest blockers. | `bmc_phase_barrier_and_epoch_isolation` | Modeled via `AdoptStaleRows` & `DispatchAndFinishDesign` |
| `GatesEnforcedOnDispatch` | `LinkGateState::Down`, `paused` (without exemption), `model_in_flight`, and `room_resident_gate` (for non-`Meta` phases) each block dispatch. Breaking this mutates SurrealDB before gates clear. | `bmc_phase_barrier_and_epoch_isolation` | Modeled on `DispatchAndFinishDesign` |
| `ReinitializeIntentSurvivesOverlap` | A queued `Reinitialize` batch is never silently dropped by `record_frozen_end` or `retire_covered_window`. Breaking this skips required full-dbnum rebuilds. | `bmc_reinitialize_intent_survives_overlap` | — |
| `ModelReadyExcludesInFlight` | `model_ready` must never become `true` while `model_in_flight` is `true` (and implies `status == "model_ready"` and settled data/reconcile/room barriers). Breaking this unlocks post-processing mid-rebuild. | `bmc_model_ready_safety_under_full_model_inflight` (open finding) | `ModelReadyExcludesInFlight` |
| `BlockerKeepsEarliestPhase` | Failing a later phase (`Design`) must not overwrite `current_phase` forward past an unfinished earlier phase (`Meta`). Breaking this misreports phase barriers and hides earlier work. | `bmc_whole_phase_blocker_preserves_earlier_phase` (open finding) | `BlockerKeepsEarliestPhase` |
| `RetireKeepsPhaseInSync` | Retiring a covered queue row must keep `PhaseCoordinator` pending counts and `data_ready` in sync. Breaking this strands the coordinator in `status="running"` with an empty queue. | `bmc_retire_covered_window_keeps_phase_in_sync` (open finding) | `RetireKeepsPhaseInSync` |

## Scope, Bounds & Exclusions

- **Rust BMC bounds**: 2 representative databases (`8191` `SYST`/`Meta`, `7997` `DESI`/`Design`), `epoch_id <= 2`, `sesno` in `{1, 2}`, BFS depths 5–7 with per-test state caps (1,500–3,000 distinct canonical states).
- **TLA+ bounds**: `MaxEpoch = 2`, 1 `Meta` unit + 1 `Design` unit (63 distinct states, 168 steps).
- **Explicitly excluded**:
  - `DataPhase::Catalogue` intermediate three-phase ordering (`Meta < Catalogue < Design`) is represented by two-phase `Meta < Design` ordering.
  - `BatchIntent::ModelOnly`, `WatchPolicy` dbnum filtering, `BatchFailureLedger` backoff/park timers, and async SurrealDB / Tokio I/O in `src/data_interface/batch_worker/runner.rs` or `increment_manager.rs` are not executed by these checks.

## How to Run

### 1. Run the Rust bounded model checker against the real code

Run the active regression guardrails (must pass on every change):

```bash
cargo test -p aios-increment --test formal_control_plane_bmc -- --nocapture
```

Run all checks including open baseline findings:

```bash
cargo test -p aios-increment --test formal_control_plane_bmc -- --include-ignored --nocapture
```

### 2. Run the TLA+ model with `/statechart`

Invoke the pstack `/statechart` skill on `docs/formal/increment-control-plane/IncrementControlPlane.tla` together with `IncrementControlPlane.cfg` and `view.mjs`, writing output to a fresh scratch directory outside the repo. Always follow `/statechart` to read the resulting counterexamples and Mermaid diagram.

## Interpreting Failures: Real Bug vs. Modeling Error

1. **Inspect the counterexample trace first**: Both the Rust BMC and `/statechart` print the exact sequence of actions leading to the violation.
2. **Real bug**: If every action in the trace is a valid production call sequence from `src/data_interface/increment_manager.rs`, `manual_update.rs`, or `batch_worker/runner.rs`, and the violated invariant still describes a real system promise, it is a real bug. Report it with the shortest trace; never weaken the invariant or model to make it pass.
3. **Modeling error**: If an invariant failed only because the test harness or TLA+ model split an atomic production sequence (for example, modeling `install_manifest` without its paired `enqueue` in `increment_manager.rs`) or allowed an impossible argument combination, fix the harness/model step to match the real caller boundary.
4. **Intended behavior change**: When a code change intentionally alters phase gating or model-ready semantics:
   - Update the affected invariants and action transitions in `crates/aios-increment/tests/formal_control_plane_bmc.rs` and `docs/formal/increment-control-plane/IncrementControlPlane.tla` (+ `view.mjs` if states/actions change).
   - Re-run both checks and confirm any new guard fails on a broken variant before advancing `sync_commit`.

## Known Baseline Findings (at `355107a341542b6f30dcf4e121250bc255d979fe`)

Three checks fail on the unmodified baseline and are marked `#[ignore = "open formal finding; run with -- --include-ignored"]` in `formal_control_plane_bmc.rs` so normal `cargo test` runs stay usable without hiding the defects:

1. **`ModelReadyExcludesInFlight`**: `begin_discovery()` -> `install_manifest(meta=false, desi=false)` -> `begin_full_model()` -> `mark_model_ready()`. `PhaseCoordinator::mark_model_ready` (`phase.rs`) does not check `!self.model_in_flight`, allowing `model_ready = true` and `status = "model_ready"` while full-model generation is still running.
2. **`BlockerKeepsEarliestPhase`**: `begin_discovery()` -> `install_manifest(meta=true, desi=true)` -> `mark_phase_failed(epoch, PhaseBlocker::new(Design, ...))`. `PhaseCoordinator::mark_failed` (`phase.rs`) unconditionally assigns `self.current_phase = Some(phase)` for whole-phase blockers instead of keeping the minimum phase across pending work and blockers.
3. **`RetireKeepsPhaseInSync`**: `begin_discovery()` -> `install_manifest([Design]) + enqueue(7997)` -> `retire_covered_window(7997)`. `BatchControlPlane::retire_covered_window` (`control_plane.rs`) removes the queue row without calling `phase.reconcile_pending`, leaving `phases["design"].pending == 1`, `data_ready == false`, and `status == "running"` with an empty queue.

When any of these is fixed in `crates/aios-increment/src/`, remove `#[ignore]` on the corresponding test in `formal_control_plane_bmc.rs`, verify it passes, update `IncrementControlPlane.tla` to reflect the fixed code, re-run `/statechart`, and advance `sync_commit`.
