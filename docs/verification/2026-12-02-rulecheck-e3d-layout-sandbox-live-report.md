# E3D 3.1 APS Layout Sandbox Live Verification Report

Verification ran against a sandbox copy of E3D 3.1 `AvevaPlantSample` (`APS`, databases `250193` and `250132`). The baseline project directory suffered zero modifications (`0` files changed).

## Summary

- Binary verified was `aios-database 0.1.57` release build (`2026-12-02 03:06:52 +08:00`, `290151424` bytes).
- Offline rule tests passed across both `project_hd` and `project_hh` feature sets (`151 passed`, `0 failed`, `1 ignored`).
- E3D headless sandbox macro runner `Invoke-LayoutRuleSuite.ps1 -ResetSandbox` completed all `7` steps in `43.3s` (`db250193` session `11->12`, `db250132` session `40->45`, `327` audited elements, `0` E3D errors).
- Live HTTP suite `verify_aps.ps1` against `http://127.0.0.1:18032` passed `64/64` assertions with `0` failures.

## Live Endpoint Coverage

- Catalog endpoints returned `143` rules total (`82` spatial + `19` BRAN + `21` rooms + `21` attrs).
- Group A spatial rules (`A-01` through `A-18`) verified pipe/flange/valve clearance, `ISPE` `25mm` insulation expansion, `FBLI` and delimited `KD` predicates, same-`BRAN` exclusion on series valves, `-YC` equipment exclusion of own child primitives, and `precise=1` false-positive clearing (`layout-001` cleared `1` of `7` findings and kept `6`; `layout-004` cleared `1` of `2` findings and kept `1`; `unavailable=0`).
- Group B root valve and olet rules (`B-01` through `B-12`) verified `:MDSComment` UDA resolution, `H2O` non-gas classification, and lateral `+Y` `OLET` directional clearance.
- Group C BRAN topology rules (`C-01` through `C-15` plus `bran/run-all`) verified all `15` branches (`brans_total=15`, `brans_checked=15`, `brans_failed=0`), including Dabacon `FLOW BACK` reversal, inline `WELD` spacing (`60mm` fail vs `150mm` pass), unsplit pass-through `ATTA` axial projection (`layout-018` `0-weld` and `1-weld` fallbacks), downward vertical flow-meter rejection, and vertical valve `reminder` severity.
- Group D walkway and attribute rules (`D-01` through `D-11`) verified flush walkway exemption, interior blockage detection, `XLEN/YLEN/ZLEN` minimum dimensions (`45deg` diagonal included), `H2` short-radius and socket-weld restrictions, and `CL6000` `VM` olet vs standard butt-weld `TEE` exemption (`attrs/run` full pass in `120 ms`).

## Defects Fixed During Closure

1. Resolved UDA `:MDSComment` reads in `DirectTreeService::uda_attr_value` and `ElementAttributes::attr_string_of`.
2. Recognized Dabacon `FLOW BACK` (`"BACK"` / `"BACKWARD"` / `"BWD"`) in `is_backward_flow`.
3. Excluded same-`EQUI` child primitives in `evaluate_pairs_with_caches` via `is_same_equipment_member`.
4. Projected unsplit pass-through `ATTA` `pos` onto host straight `TUBI` segments in `BranchChain::from_query`.
5. Corrected inward `TDIR` directions and inline `WELD` `PTSE` definitions in the APS PML macro suite so E3D and `gen-model` generate matching `TUBI` segments.

## Post-Review Scope Note

Commit `f9419e2e2` isolated cross-MDB memoization (`NEG_MEMO`, `ispe_memo`), aligned `rule_check.toml` search precedence, and updated the verification docs without altering geometry or BRAN evaluation logic. Later commits (`533bc7a44`, `46f92c1fb`) replaced global UDA lookup with per-service `uda_bucket` caching (10s TTL), excluded `NBOX`/`NCYL`/`NXTR` negative openings from `AnyOther`/`AnyOtherExcept` and `WalkwayClearance` targets, and removed the `SPLN` spool fallback from `resolve_yksx_tag`. These follow-up behavior and accounting changes are verified by `cargo test` unit subsets (`156 passed, 0 failed, 1 ignored` in `fast_model::rule_check::` across `project_hd` and `project_hh`) and live `AvevaMarineSample` runs (`533bc7a44`); the APS sandbox HTTP suite was not re-run after `f9419e2e2`.
