# AvevaMarineSample Full 4-Engine Live Verification Report

Verification ran against the standalone `AvevaMarineSample` (`AMS`, `MDB=ALL`) stack on `http://127.0.0.1:8032` using the `aios-database 0.1.57` release binary (`2026-12-02 03:06:52 +08:00`).

## Summary

- Rule catalog endpoints exposed `143` rules (`82` spatial, `19` BRAN, `21` rooms, `21` attrs).
- Scoped spatial evaluation (`scope=24381/46775`, `82` rules) completed in `7831 ms` for AABB and `8101 ms` with `precise=1` (`precise_status=full`, `172` candidate pairs).
- Full AMS spatial evaluation (`82` rules) completed in `9990 ms` for AABB and `75191 ms` with `precise=1` (`precise_status=partial`, `358487` total pairs, `58487` capped pairs, `0` accounting mismatches).
- Precision accounting across all refinable full-AMS rules summed to `106831` AABB findings (`41713` cleared, `2933` dedup-merged, `62185` kept, `3261` unavailable, `79809` capped rule-pair slots).
- BRAN topology `bran/run-all` scanned `1490` branches (`1396` checked, `94` missing dependency DB, `0` failed) in `8209 ms`.
- Single-branch check `bran/run?refno=24381_145170` evaluated `12` applicable rules across `26` chain elements.
- Room semantics covered `211` rooms and `1107` in-room equipment items, switching `cabinets_matched` live from `0` to `187` upon writing a temporary `rule_check.toml` suffix override and reverting cleanly to `0` after file deletion.
- Attribute rules `attrs/run` evaluated `21` rules (`5065` total violations in `20925 ms`), and `attrs/run?rules=hvac-006` returned cleanly with `0` violations.

## Post-Review Binary Verification

After removing static global caches in `load_negative_openings`, adding session-epoch `NEG_MEMO`, and aligning `rule_check.toml` precedence (`RULE_CHECK_CONFIG`, `dirname($DB_OPTION_FILE)/rule_check.toml`, `./rule_check.toml`, `./resource/rule_check.toml`), a refreshed release binary (`2026-12-02 04:14:29 +08:00`, `290559488` bytes) was verified against the same `AvevaMarineSample` stack (`127.0.0.1:8032`).

- `bran/run-all` verified `1490` branches (`1396` checked, `94` missing dependency DB, `0` failed) in `5776 ms`.
- `run` (full AABB) verified `82` rules in `34676 ms`.
- `run?scope=24381/46775&precise=1` returned `82` rules with `precise_status=full` (`172` candidate pairs, `23129 ms`).
- `rooms/run` reported `211` rooms, `201` bounded rooms, and `1107` in-room equipment items; hot-reloading `work/backend/rule_check.toml` with `["MT", "CQ", "BC"]` shifted `cabinets_matched` from `0` to `308` and reverted to `0` on removal.
- `attrs/run` returned `21` rules and `5065` violations across both cold (`83680 ms`) and warm (`83767 ms`) runs under `NEG_MEMO`.

## Post-Perf-Fix Verification

After replacing per-attribute global DICT metadata snapshots in `DirectTreeService::uda_attr_value` with a per-service `uda_bucket` cache (10s TTL), precomputing `TreeMetadata::epoch` without path cloning, adding a 2s TTL cache and single-per-request loading for `ScopeNamingConfig` across `run_with`, `evaluate_attrs`, and `bran/run-all`, gating `load_negative_openings`, excluding `NBOX`/`NCYL`/`NXTR` negative openings from general spatial `AnyOther`/`AnyOtherExcept` and `WalkwayClearance` targets, fixing `bran/run-all` whole-group failure/missing-DB branch accounting (`group_len`), and removing the `SPLN` spool fallback from `resolve_yksx_tag`, the refreshed release binary at `533bc7a44` (`2026-12-02 11:53:51 +08:00`, `290395136` bytes; local benchmark artifact `ams_post_perf_fix.json`) was verified against the same `AvevaMarineSample` stack (`127.0.0.1:8032`):

- `attrs/run` evaluated `21` rules and `5065` violations in `7960 ms` first run (`wall_ms: 8079.6 ms`, after prior spatial requests had warmed shared memos; `2.6x` faster than the `20925 ms` baseline and `10.5x` faster than `83680 ms`) and `7256 ms` repeat (`wall_ms: 7493.7 ms`, `2.9x` faster than `20925 ms` and `11.5x` faster than `83767 ms`).
- `attrs/run?rules=hvac-006` completed in `96 ms` (`checked_items: 0`, `violation_total: 0`).
- `run` (full AABB, `82` rules) completed in `4944 ms` (`wall_ms: 5652.4 ms`, down from `9990 ms`).
- `run?scope=24381/46775&precise=1` completed in `13786 ms` (`wall_ms: 13795.1 ms`, `82` rules, `precise_status=full`), down `40%` from the `23129 ms` regressed build while remaining `1.7x` above the `8101 ms` original baseline. This run executed as the first full-rule request right after the `layout-001` readiness probe while DB `7333` background reinitialization was active, and no warm repeat was captured.
- `bran/run-all` scanned `1490` branches (`1396` checked, `94` missing dependency DB, `0` failed, `accounting_match=true`) in `5297 ms`. AMS exercises normal accounting without whole-group failure; whole-group failure `group_len` accounting in `handlers.rs` was verified by code inspection (not covered by a handler unit test), and branch/negative-opening behavior changes below are covered by `cargo test` unit tests (`src/fast_model/rule_check/mod.rs` and `attr_rules.rs`).
- `rooms/run` ran in `765 ms` baseline (`cabinets_matched: 0`), switched to `308` upon writing `work/backend/rule_check.toml` (`["MT", "CQ", "BC"]`), and reverted cleanly to `0` on file removal.

Following independent review of `533bc7a44`, commit `46f92c1fb` added `AttrRuleKind::VerticalLadderDiscClearance` (`elec-012`) back into `rule_needs_negative_openings`, tightened spatial `load_negative_openings` gating to `rules_need_negative_openings`, unified per-request `ScopeNamingConfig` wiring across `inst-020`, `bran/run`, and `evaluate_raw_scoped`, updated the `attr_rules.rs` module doc (`21` rules), and added non-vacuous unit tests for `elec-012` (`NBOX` hole detection) and `AnyOther`/`AnyOtherExcept` negative-opening exclusion. Commit `46f92c1fb` was verified by filtered unit test subsets across both default `project_hd` and `project_hh` (`data_interface::direct_tree::`: `2 passed, 0 failed, 5 ignored`; `fast_model::spatial_query::`: `27 passed, 0 failed`; `fast_model::rule_check::`: `156 passed, 0 failed, 1 ignored`), `cargo check --bin aios-database` (`hd`), `cargo check --features console`, and all 3 legacy guard scripts (`PRODUCTION_LEGACY_SCAN_OK`, `SOURCE_HAS_NO_PDMS_IO`, `SOURCE_HAS_NO_PARSE_PDMS_DB`); no release binary rebuild or live AMS re-benchmark was run on `46f92c1fb`.
