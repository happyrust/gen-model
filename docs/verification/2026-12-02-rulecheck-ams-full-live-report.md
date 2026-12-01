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
