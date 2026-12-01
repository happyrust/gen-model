---
name: verify
description: Project verification skill for deploy-dash UI/API and rs-server metadata publishing parity. Use whenever verifying deploy-dash changes, meta-rules CRUD, or rs-server EQUI/BRAN payload parity.
---

# Verify deploy-dash and rs-server

Drive `deploy-dash` and `rs-server` as an operator does: launch isolated instances on ephemeral ports, check readiness, drive real HTTP/UI flows, capture durable evidence, and tear down only spawned PIDs.

## Launch

Start an isolated verification stack with no impact on running user services.

```powershell
pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action launch -Mode mock -RunId smoke -AgentPort 18695
```

- **Mock mode** prepares an isolated mock root via `tools/deploy-dash/tests/mock-root.ps1` and launches `tools/deploy-dash/target/debug/deploy-dash-agent.exe --mock`. Build it first if absent:
  ```powershell
  cargo build -p deploy-dash --offline --locked --manifest-path tools/deploy-dash/Cargo.toml
  ```
- **Real mode** launches isolated `bin/surreal.exe`, `../rs-server` binary, and `deploy-dash-agent.exe` against a copied or empty temp directory using `-Mode real -SurrealPort <p1> -RsPort <p2> -AgentPort <p3> -RsServerExe <exe>`.
- Temp runtime files live under `output/verify-work/<run-id>/`. State is written to `output/verify-work/<run-id>/state.json`.
- If a target port is already bound, `launch` aborts immediately without killing unknown processes.

## Doctor

Run before driving any test when anything looks off:

```powershell
pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action doctor -StateFile output/verify-work/smoke/state.json
```

Doctor checks:
1. Every spawned PID recorded in `state.json` is alive.
2. `GET /v1/ping` responds HTTP 200.
3. `GET /v1/info` with `run/gui/agent.token` responds HTTP 200 and matches expected mode.
4. In `real` mode, `rs-server` `GET /api/metadata/meta` and `GET /api/metadata/codebook` respond HTTP 200.

Result is saved to `output/verify-evidence/<run-id>/doctor.json`.

## Drive

### API and mock smoke checks

```powershell
pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action webcheck -StateFile output/verify-work/smoke/state.json
```

### Browser CDP UI walk

Use headless Chrome (`C:\Program Files\Google\Chrome\Application\chrome.exe`) with `tools/deploy-dash/tests/web-walk.js`:

```powershell
node tools/deploy-dash/tests/web-walk.js 19333 tools/deploy-dash/tests/walk-shell.json --agent-port 18695 --mock-root output/verify-work/smoke/mock --shots output/verify-evidence/smoke/shots
```

For embedded production parity, use `pwsh tools/deploy-dash/tests/walk-embedded.ps1 -Rounds shell -Port 18695`.

### EQUI and BRAN JSON payload parity check

Compare a baseline JSON payload against a candidate JSON payload recursively:

```powershell
pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action diff-json -Baseline <base.json> -Candidate <cand.json> -EvidenceDir output/verify-evidence/smoke
```

## Evidence

- All durable proof files live in `output/verify-evidence/<run-id>/` (`doctor.json`, `webcheck.log`, `diff-report.json`, and `shots/*.png`).
- Evidence standards: exercise the real UI or HTTP endpoint, verify persisted side effects and follow-up read responses, and never treat a clean exit without saved evidence as verified.

## Cleanup

Tear down only processes spawned by this run and delete temp work files while preserving evidence:

```powershell
pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action teardown -StateFile output/verify-work/smoke/state.json
```

Never kill by broad process name (`rs-server.exe` or `deploy-dash-agent.exe`). Always pass `-StateFile` so only tracked PIDs stop and `output/verify-evidence/<run-id>/` survives intact.

## Helpers

- [verify-meta-rules.ps1](helpers/verify-meta-rules.ps1): unified launcher, doctor, webcheck wrapper, JSON structural comparator, and PID-scoped teardown.
- Feature map index: [features/README.md](features/README.md).
