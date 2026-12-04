# Multi-Discipline Rule-Check Golden Oracles (143/143 Rules)

This directory extends `scripts/e3d/rule_check_layout_suite/` to cover all remaining built-in rule-check disciplines across all four engines (`spatial`, `bran`, `rooms`, `attrs`).

## Coverage Matrix

| Suite | Discipline | Rules | Engines | Fixture Status | Manifest |
| :--- | :--- | ---: | :--- | :--- | :--- |
| `layout` | 布置 (#178-#201) | 24 | `spatial`, `bran`, `attrs` | `e3d_verified` (`pml/*.mac`) | `../rule_check_layout_suite/expected-cases.json` |
| `inst` | 仪控 (#202-#231) | 30 | `spatial`, `bran`, `attrs` | `manifest_contract` | `inst/expected-cases.json` |
| `elec` | 电气 (#232-#286) | 55 | `spatial`, `rooms`, `attrs` | `manifest_contract` | `elec/expected-cases.json` |
| `hvac` | 通风 (#287-#306) | 20 | `spatial`, `bran`, `attrs` | `manifest_contract` | `hvac/expected-cases.json` |
| `hyd` | 水工 (#307-#320) | 14 | `spatial`, `bran` | `manifest_contract` | `hyd/expected-cases.json` |
| **Total** | **All 5 Disciplines** | **143** | **4 Engines** | **143/143 Rust Parity** | **309 Cases** |

Suites marked `e3d_verified` ship live-verified E3D PML macros under `pml/*.mac`, and `Invoke-AllRuleOracles.ps1` verifies every referenced name against those `.mac` files. Suites marked `manifest_contract` ship case-sensitive, Rust-catalog-verified oracle contracts ready to bind to E3D readback summaries once their discipline E3D fixtures are authored; adding `pml/*.mac` under a suite automatically activates full PML declaration verification.

## Usage

Validate static manifest schema, case-sensitive 143/143 cross-check against `RULES`, `BRAN_RULES`, `ROOM_RULES`, and `ATTR_RULES` in `src/fast_model/rule_check/`, and PML declaration parity for `e3d_verified` suites:

```powershell
pwsh -NoProfile -File scripts/e3d/rule_check_discipline_suites/Invoke-AllRuleOracles.ps1 -CheckOnly
```

Verify all 18 seeded mutation controls across all 5 suites and all 4 engines:

```powershell
pwsh -NoProfile -File scripts/e3d/rule_check_discipline_suites/Invoke-AllRuleOracles.ps1 -VerifyOracleControls
```

Replay against a live `rs-server` or saved snapshot directory (pre-flight refuses unscoped full-DB queries if `scope_sites` are missing from the readback summary, and routes `attrs/run` per `attrs_scope_mode` so `elec-042`/`elec-043` run without a SITE refno and `hvac-006` receives ordered support refnos):

```powershell
pwsh -NoProfile -File scripts/e3d/rule_check_discipline_suites/Invoke-AllRuleOracles.ps1 `
  -Discipline layout `
  -ReadbackSummary .agent-tmp/e3d-rule-check-layout/latest_readback_summary.json `
  -ServerUrl http://127.0.0.1:8080
```

## Exit Codes

- `0`: All checked rules and cases passed.
- `1`: One or more rule-check failures (`missed_trigger`, `false_positive`, `measurement_out_of_range`, `severity_mismatch`, `aabb_trap_not_seen`, or `trap_reproduced` under `-StrictTraps`).
- `2`: Static manifest error, case-sensitive Rust catalog drift, or invalid CLI invocation.
- `3`: Inconclusive run (missing readback refno or `scope_sites`, `tree_state != Ready`, `precise_status != full`, `brans_failed > 0`, `brans_missing_db > 0`, `brans_checked == 0`, `room_count == 0`, or `truncated == true`).
