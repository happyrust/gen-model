# rs-server Preview and Publishing Parity

## Sub-features

- `GET /api/metadata/codebook` reflecting active database rule snapshot without stale cache.
- `POST /api/metadata/previews` for `EQUI` (`Pipe`, `Elec`, `Inst`, `Hvac`) and `BRAN` (`Pipe`, `Elec`, `Inst`, `Hvac`).
- `WELD` nominal diameter lookup (`ITEMC19`) backed by database `NominalDiameterRule`.
- Live atomic snapshot swap on active rule mutation, binding switch, or revision rollback.

## How to get to it (user POV)

Users inspect rule mappings in `rs-server` `/metadata` or `/meta-data`, preview `EQUI` and `BRAN` payloads by `refno` via `POST /api/metadata/previews`, and publish via `/get_gy_equi_data`, `/get_gy_bran_data`, `/get_dq_bran_data`, `/get_yk_bran_data`, and `/get_tf_bran_data`.

## Driving the real two-site E2E & diff-json check

1. Run `pwsh -NoProfile -File tools/deploy-dash/tests/meta-rules-e2e.ps1 -RsServerExe <path-to-rs-server.exe>` to boot two isolated real sites (`surreal.exe` x2 + `rs-server.exe` x2 + `deploy-dash-agent.exe`), upload real `布置密码本-新元数据标准映射.xlsx` and `公称直径对照表.txt`, assert 0-diff `GET /api/metadata/codebook` `objects` parity, verify `< 1s` hot-reload, site isolation, cross-site copy, rollback, and restart DB-wins persistence.
2. Evidence files are preserved in `output/verify-evidence/pr6-e2e/` (`e2e-summary.json`, `diff-report.json`, `codebook-baseline.json`, `codebook-candidate.json`).
3. For manual `EQUI` / `BRAN` payload parity comparisons, save baseline and candidate JSONs and run `pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action diff-json -Baseline <base.json> -Candidate <cand.json> -EvidenceDir <dir>` and require exit code 0.

## Gotchas

- Preview tasks are asynchronous (`POST /api/metadata/previews` returns task id; poll `GET /api/metadata/previews/{id}` until terminal status).
- `布置密码本-新元数据标准映射.xlsx` contains `STUCL` (`SUR_PIN`/`HAS_STE_COV` in class column) and `PARTF` (20 right-shifted rows); importers normalize `STUCL` to `PE_MEM_PIT` with warnings and report `PARTF` as skipped rows.
- `公称直径对照表.txt` has `24" -> 600` and `28" -> 600`; reverse lookup `dn_mm_to_in["600"]` must remain `"24"`.
