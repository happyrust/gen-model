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
- `run?scope=24381/46775&precise=1` returned `82` rules with `precise_status=full` (`172` candidate pairs, `23129 ms`).
- `rooms/run` reported `211` rooms, `201` bounded rooms, and `1107` in-room equipment items; hot-reloading `work/backend/rule_check.toml` with `["MT", "CQ", "BC"]` shifted `cabinets_matched` from `0` to `308` and reverted to `0` on removal.
- `attrs/run` returned `21` rules and `5065` violations across both cold (`83680 ms`) and warm (`83767 ms`) runs under `NEG_MEMO`.

## Post-Perf-Fix Verification

After replacing per-attribute global DICT metadata snapshots in `DirectTreeService::uda_attr_value` with a per-service `uda_bucket` cache (10s TTL), precomputing `TreeMetadata::epoch` without path cloning, adding a 2s TTL cache and per-batch loading for `ScopeNamingConfig`, excluding `NBOX`/`NCYL`/`NXTR` negative openings from general spatial `AnyOther`/`AnyOtherExcept`/`WalkwayClearance` paths, and removing the `SPLN` spool fallback from `resolve_yksx_tag`, the newly built release binary (`2026-12-02 11:53:51 +08:00`, `290395136` bytes) was verified against the same `AvevaMarineSample` stack (`127.0.0.1:8032`):

- `attrs/run` evaluated `21` rules and `5065` violations in `7960 ms` cold (`wall_ms: 8079.6 ms`) and `7256 ms` warm (`wall_ms: 7493.7 ms`), cutting latency by >10x versus `83680 ms` and ~2.9x versus the pre-refactor `20925 ms` baseline.
- `attrs/run?rules=hvac-006` completed in `96 ms` (`checked_items: 0`, `violation_total: 0`).
- `run` (full AABB, `82` rules) completed in `4944 ms` (`wall_ms: 5652.4 ms`, down from `9990 ms`).
- `run?scope=24381/46775&precise=1` completed in `13786 ms` (`wall_ms: 13795.1 ms`, `82` rules, `precise_status=full`, down 40% from `23129 ms`; executed as the cold first request immediately upon `Ready` while DB `7333` background reinitialization was active).
- `bran/run-all` scanned `1490` branches (`1396` checked, `94` missing dependency DB, `0` failed, `accounting_match=true`) in `5297 ms`.
- `rooms/run` ran in `765 ms` baseline (`cabinets_matched: 0`), switched to `308` upon writing `work/backend/rule_check.toml` (`["MT", "CQ", "BC"]`), and reverted cleanly to `0` on file removal.
