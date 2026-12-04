# AvevaMarineSample Merged Acceptance Report (2026-12-02)

Local end-to-end acceptance ran against the real `AvevaMarineSample` (`AMS`, `MDB=ALL`, `1516`) dataset on an isolated RocksDB SurrealDB instance using the exact merged commits.

- Backend (`happyrust/gen-model`): `84e325a1cf19eb2d043afab8717a9393579eb8e3` (`PR #504` + `PR #511`)
- Frontend (`happyrust/plant3d-web`): `7b98c7c6b44b9ccf4f3b4ea5f9b3ca708a60b9e9` (`PR #237`)
- Monitoring (`deploy-dash`): built from merged `84e325a1cf19eb2d043afab8717a9393579eb8e3` (`deploy-dash-agent`)
- Browser Viewport: headless Chromium `1600x960` (`0` page errors)

## 1. Real AMS Four-Engine Results

| Scenario / Endpoint | Elapsed (`ms`) | Wall (`ms`) | Measured Output |
| --- | --- | --- | --- |
| Spatial scoped AABB (`scope=24381/46775`) | 3339 | 3349.6 | `82` rules, `102` violations, `tree_state=Ready` |
| Spatial scoped precise (`scope=24381/46775&precise=1`) | 1835 | 1838.7 | `precise_status=full`, `172` pairs, `aabb=110 -> cleared=8, dedup_merged=6 -> kept=96`, `unavailable=0`, `capped=0` |
| Spatial full AMS AABB | 3268 | 3297.7 | `82` rules, `101537` violations, `tree_state=Ready` |
| Spatial full AMS precise (`precise=1`) | 31061 | 31091 | `precise_status=full`, `261383` pairs, `aabb=103168 -> cleared=48143, dedup_merged=2386 -> kept=52639`, `unavailable=1315`, `capped=0` |
| BRAN full AMS (`bran/run-all`) | 5036 | 5051.4 | `1396 / 1396` checked, `0` skipped, `0` missing DB, `0` failed, `19` rules, `3920` violations |
| BRAN single branch (`refno=24381_145170`) | — | 24.2 | `26` elements, `12` applicable rules, `2` violations |
| Rooms baseline (no `rule_check.toml`) | 143 | 145 | `211` rooms (`201` bounded, `201` with items, `1107` equipment), `cabinets_matched=0`, `0` violations |
| Rooms hot-reload (`cabinet_name_suffixes=["MT","CQ","BC"]`) | 557 | 589.6 | `cabinets_matched=308` (`187 MT + 72 CQ + 49 BC`), `38747` findings |
| Rooms reverted (file removed, TTL reload) | 136 | 139.3 | `cabinets_matched=0`, `0` violations |
| Attrs / firezone full AMS (`attrs/run`) | 2197 | 2208.4 | `21` rules, `3777` violations |
| Attrs single rule (`rules=hvac-006`) | 29 | 31.4 | `1` rule, `0` violations |

## 2. Deploy-Dash Monitoring Matrix (`01`-`08`)

| Screenshot | Verified Scenario & Assertive State |
| --- | --- |
| `01-dash-offline.png` | Backend stopped. Card displays `后端离线`. Candidate badge shows `存在（未核验）` without claiming `生效`. |
| `02-dash-live-overview.png` | Automatic transition `stopped -> ok` upon backend startup without reload. Card shows `全部就绪`, `143 条`, `已加载配置`. |
| `03-dash-live-catalog.png` | Rule catalog shows `143 / 143` rules (`82/19/21/21`), active `[dirname(DB_OPTION_FILE)]` badge `生效`, `[rooms]`/`[scope_naming]` summaries. |
| `04-dash-filters-precise.png` | Filters by `空间净距 (82)`, keyword `layout-02`, and `仅看精确复核规则`, narrowing to `4 / 143` rows with `等价` badges. |
| `05-dash-config-parse-error.png` | Malformed TOML reports `解析失败` with sanitized byte-offset diagnostic (`字节偏移 6..7`), falling back to built-in defaults. |
| `06-dash-config-missing-explicit.png` | Explicit `RULE_CHECK_CONFIG` pointing to a missing path reports `显式配置缺失` and marks `[RULE_CHECK_CONFIG]` as `缺失`. |
| `07-dash-config-default-only.png` | Deleting `rule_check.toml` transitions live to `默认内置配置` (`使用内置默认配置`) without backend restart. |
| `08-dash-legacy-8022.png` | Legacy `0.1.56` backend reports `后端版本不支持读取`, warning banner `#rc-config-legacy-banner`, and `存在（后端不读取）`. |

## 3. Plant3D-Web Rule Check Panel (`09`-`14`)

| Screenshot | Verified UI Workflow on Live AMS |
| --- | --- |
| `09-p3w-ams-catalog.png` | Dock opens with `143 条` rules across 4 engines, discipline counts, scope inputs, and equivalence tags. |
| `10-p3w-ams-spatial-precise.png` | Scoped `24381/46775` with `精确复核` renders `估算 110 → 精算剔除 8 · 合并 6 → 保留 96 · 缺网格 0 对` and `96` violations. |
| `11-p3w-ams-bran-all.png` | Unscoped `BRAN 全项目` evaluates `全项目 BRAN 已检 1396 / 1396 根`, reporting `违规 1676` / `提醒 190` / `半自动 8`. |
| `12-p3w-ams-rooms-override.png` | Hot-reloaded `rule_check.toml` activates electrical cabinet checks (`违规 2161` listed, `38747` total across `21` room rules). |
| `13-p3w-ams-attrs.png` | Full AMS attributes/firezone evaluation renders `违规 2039` (`其中火灾分区 101`) with 3D color-legend controls. |
| `14-p3w-ams-rooms-zero-diag.png` | After removing `rule_check.toml`, panel displays `房间语义 0 间命中 · 共 211 间` plus `常见设备后缀 MT(187)、ZZZL(87)、CQ(72)`. |
