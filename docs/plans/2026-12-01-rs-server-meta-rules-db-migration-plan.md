# rs-server 元数据规则入库与 deploy-dash 管理计划

为运维与工艺发布人员提供按站点绑定的可编辑元数据规则库，并通过 `deploy-dash` 监控面板支持增删改、Excel 导入与实时热更新。
所有在线发布与预览接口只读取经 `RuleStore` 编译发布的不可变内存快照，消除散落启动缓存与直接读盘旁路。
各站点独立持有 SurrealDB 规则主存与 `rs-server` 运行时，`deploy-agent` 仅做站点级鉴权反代，`deploy-dash` 提供跨站点规则包复制。
交付范围分为 7 个顺序可验证单元，按依赖关系依次为 `PR-0`、`PR-1`、`PR-2`、`PR-3`、`PR-4`、`PR-5`、`PR-6`。

## How to read this

One box is one unit of work. Every box names the evidence that checks it. A nested box is a sub-step of the box above it. Check a box only when its evidence exists, a file, a log line, a screenshot, a test run, or a SHA. The body is a how-to. The appendices explain and record.

The program runs `skills/poteto-mode/playbooks/autopilot-stack.md` from the installed plugin. The operator merges each reviewed stack bottom-up, and `PR-5` and `PR-6` are the operator's review-gated items that stop at merge-ready.

Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

## Program checklist

### Arm the program

- [ ] State the protocol and this plan to the operator, then stop. Start execution only on the operator's explicit go.
- [ ] On the operator's go, write this exact text into the standing orders and restate it in your todolist. "d:/work/plant-code/old/gen-model/docs/plans/2026-12-01-rs-server-meta-rules-db-migration-plan.md, PR-0 through PR-6, Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked., operator merges bottom-up, done when EQUI and BRAN payloads from DB match Excel baseline with zero field diff and deploy-dash UI CRUD hot-reloads per site."
- [ ] Read these from the installed plugin at program start. Re-read them at every tick.
  - [ ] `skills/poteto-mode/playbooks/autopilot-stack.md`
  - [ ] `skills/swarm/SKILL.md`
  - [ ] `d:/work/plant-code/old/gen-model/.agents/skills/verify/SKILL.md`
  - [ ] `skills/poteto-mode/playbooks/opening-a-pr.md`
  - [ ] `skills/show-me-your-work/SKILL.md`
- [ ] Arm the hourly audit tick as a real `/loop` in dynamic mode, which schedules its own wake-up rather than blocking on a sleep. Never leave the cadence to memory.
- [ ] Use this tick prompt, verbatim. "Re-read the execution playbook from the installed plugin and the standing objective. Audit the operation against both and fix drift in this tick. Probe every active lane and judge progress by side effects only. Stand down a stuck lane and dispatch its replacement now. Then post a short status message to the operator in chat only when the audit found a tracked change that no earlier status message reported, such as a PR opened, a code-ready head, a round launched or closed, a verdict, a merge, a stuck agent and the action taken, a blocker added or cleared, or a decision only the operator can make. Name every such change and nothing else. Do not repeat a table, the merged list, or an unchanged blocker. If the audit found none, end the turn with no reply text. Either way, log this tick's row in your decision trail. The row names the items reported, or none."
- [ ] On the operator's hold or stand-down, send every owner a zero-writes order at once.

### Spawn owners

- [ ] Spawn one owner per PR with the full lifecycle the execution playbook names.
- [ ] Follow this dependency graph. Base each child PR on its parent branch under `autopilot-stack.md`.
  - [ ] `PR-0` branches from `gen-model` current base (`refactor`).
  - [ ] `PR-1` starts in `rs-server` (`develop`) after `PR-0` lands the shared `/verify` harness.
  - [ ] `PR-2` stacks on `PR-1` in `rs-server`.
  - [ ] `PR-3` stacks on `PR-2` in `rs-server`.
  - [ ] `PR-4` stacks on `PR-0` in `gen-model` and integrates against `PR-3` binary.
  - [ ] `PR-5` stacks on `PR-4` in `gen-model`.
  - [ ] `PR-6` runs across `rs-server` (`PR-3` head) and `gen-model` (`PR-5` head).
- [ ] Hold the file boundaries. Each PR touches only the files listed in its **Files.** block.
- [ ] Hold the review gate. `PR-5` and `PR-6` change user-facing interaction and parity evidence. Both wait for the operator's review in chat with screenshots and a video before merge.

### PR mechanics, for every PR

- [ ] Resolve the forge once. Default to `gh`; if `command -v origin` succeeds and Origin can resolve the repository, use `origin pr` for every PR operation. Record any fallback to `gh`. Never require `gt`.
- [ ] Open the PR ready, never draft, per **Opening a PR**. Use the run's built-in PR tool when it has one, else `origin pr create --status open --base <base-branch>` or `gh pr create --base <base-branch>` according to the resolved forge. A stack child targets its parent branch.
- [ ] Run repo lint, typecheck, and targeted tests once before the PR-facing push. Push with hooks on.
- [ ] Run `/deslop` before each commit and `/no-comments` before review.
- [ ] Triage every review-bot and security-reviewer comment per `../references/bugbot-triage.md`.
- [ ] Before the code-ready report and babysit, and again after merge prep, record the base and head SHAs prepared by the topology owner under the execution playbook.

### Verdict and merge, for every PR

- [ ] A full swarm runs once, at the code-ready head. Another full swarm runs only for new behavior, a redesign, or a large new diff. A rebase, a merge-conflict resolution, or a minor fix gets a single verifier at the new head. Run each full swarm per `skills/swarm/SKILL.md`. One gates lane. The ten live lanes from the PR's **Verify, live.** block. The perf lane from its **Verify, perf.** block. Two or more audit lanes, each with its own focus, that read the diff and the receipts and distrust the PR body. The root audits the receipts in the merge-ready report before the verdict.
- [ ] Clean only when every lane is `PASS`. Findings go back to the owner, including a defect that a lane filed as a note. A new head gets a fresh verdict, except for results that stay valid under the patch-id rule in `playbooks/shipping.md`.
- [ ] The root appends each verified PR to the base-branch stack and the operator lands the verified contiguous stack bottom-up per `playbooks/shipping.md`.

### Boot recipe, for every live lane

Each live lane runs in its own isolated worktree and temp port set at the PR head. Drive through `.agents/skills/verify/SKILL.md` and the helper commands recorded below.

- [ ] Check out the exact `rs-server` and `gen-model` head SHAs in the lane worktrees without touching shared running services.
- [ ] Launch isolated SurrealDB, `rs-server`, and `deploy-dash-agent` instances on ephemeral ports via `pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action launch` and wait for `doctor` green.
- [ ] Drive UI scenarios only through `node tools/deploy-dash/tests/web-walk.js` and API scenarios through `pwsh` HTTP calls with `agent.token`.
- [ ] Save every screenshot and JSON diff artifact under `output/verify-evidence/<pr-id>/worker-<n>/` and run `teardown` while preserving all evidence files.

## Create project verification skill (PR-0)

**Depends on.** None.

**Files.**

- [ ] Create `d:/work/plant-code/old/gen-model/.agents/skills/verify/SKILL.md`.
- [ ] Create `d:/work/plant-code/old/gen-model/.agents/skills/verify/features/README.md`.
- [ ] Create `d:/work/plant-code/old/gen-model/.agents/skills/verify/features/deploy-dash-meta-rules.md`.
- [ ] Create `d:/work/plant-code/old/gen-model/.agents/skills/verify/features/rs-server-preview-parity.md`.
- [ ] Create `d:/work/plant-code/old/gen-model/.agents/skills/verify/helpers/verify-meta-rules.ps1`.

**Build.**

- [ ] Author `.agents/skills/verify/SKILL.md` with YAML frontmatter `name: verify` and sections for Launch, Doctor, Drive, Evidence, Cleanup, and Helpers per `create-verification-skill`.
- [ ] Implement `verify-meta-rules.ps1` supporting `-Action launch`, `-Action doctor`, `-Action capture-baseline`, `-Action diff-preview`, and `-Action teardown` with PID-scoped teardown and ephemeral port allocation.
- [ ] Wrap `tools/deploy-dash/tests/webcheck.ps1`, `tools/deploy-dash/tests/walk-embedded.ps1`, and `tools/deploy-dash/tests/web-walk.js` inside the Drive recipe with explicit evidence directory `output/verify-evidence/`.
- [ ] Seed `features/README.md`, `features/deploy-dash-meta-rules.md`, and `features/rs-server-preview-parity.md` with user POV flows and `Gotchas`.

**You see.**

- [ ] Running `pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action doctor` prints `OK` with PID, port, and build version lines and exits with code 0.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] PowerShell AST syntax check and helper parameter dry-run pass cleanly. Run `pwsh -NoProfile -Command "$null = [System.Management.Automation.Language.Parser]::ParseFile('.agents/skills/verify/helpers/verify-meta-rules.ps1', [ref]$null, [ref]$err); if ($err.Count) { exit 1 }"`.
- [ ] Verify skill YAML frontmatter (`name: verify` and non-empty `description`) and feature map headings via a one-shot Node check script.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run `tools/deploy-dash/tests/webcheck.ps1` via the new verify wrapper on mock agent at trunk and head. Save `output/verify-evidence/pr0/worker-1/webcheck.png`. Pass when all mock checks exit 0 and trunk baseline matches head.
- [ ] Lane 2. Launch and doctor cold-start on empty temp dir with isolated ports. Save `output/verify-evidence/pr0/worker-2/launch-doctor.png`. Pass when `doctor` confirms `deploy-dash-agent` and `rs-server` ready within 30s.
- [ ] Lane 3. Mock `walk-embedded.ps1 -Rounds shell` via CDP `web-walk.js`. Save `output/verify-evidence/pr0/worker-3/cdp-shell.png`. Pass when `walk-verdict.js` exits 0 with zero console errors.
- [ ] Lane 4. Capture trunk Excel baseline of `GET /api/metadata/codebook` from `rs-server` (`resource/布置密码本-新元数据标准映射.xlsx`). Save `output/verify-evidence/pr0/worker-4/codebook-baseline.png`. Pass when JSON contains 71 object classes.
- [ ] Lane 5. Capture trunk Excel baseline of `POST /api/metadata/previews` for `EQUI` and `BRAN` (`PIPE`, `ELEC`, `INST`, `HVAC`). Save `output/verify-evidence/pr0/worker-5/preview-baseline.png`. Pass when archive JSON files exist and are non-empty.
- [ ] Lane 6. Port collision safety check when target port is already bound. Save `output/verify-evidence/pr0/worker-6/port-conflict.png`. Pass when `launch` fails fast with non-zero exit code without killing existing processes.
- [ ] Lane 7. Two parallel isolated verify runs on distinct temp roots and port offsets. Save `output/verify-evidence/pr0/worker-7/parallel-isolation.png`. Pass when both `doctor` checks pass without cross-talk.
- [ ] Lane 8. Run `teardown` after a simulated failure in Drive step. Save `output/verify-evidence/pr0/worker-8/teardown-recovery.png`. Pass when spawned PIDs exit and ports become free.
- [ ] Lane 9. Verify evidence survival after `teardown`. Save `output/verify-evidence/pr0/worker-9/evidence-survival.png`. Pass when screenshots and JSON baselines remain intact in `output/verify-evidence/`.
- [ ] Lane 10. Cold-read skill audit by an uninvolved worker following only `.agents/skills/verify/SKILL.md`. Save `output/verify-evidence/pr0/worker-10/cold-read.png`. Pass when the worker completes Launch, Doctor, Drive, and Cleanup with zero external hints.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. `doctor` probe latency and mock-stack boot-to-ready time (`ms`).
- [ ] Probe. Run `verify-meta-rules.ps1 -Action launch` then 5 consecutive `doctor` calls on trunk vs head.
- [ ] Baseline. Record manual `webcheck.ps1` boot time as trunk reference.
- [ ] Rule. `doctor` p95 must stay under 500 ms and launch-to-ready must stay under 15000 ms for mock stack.

**Review gate.** None. PR-0 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under the execution playbook and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `PR-0` to the `gen-model` verified stack for bottom-up landing.

## Build rs-server rule domain model and golden Excel importer (PR-1)

**Depends on.** PR-0.

**Files.**

- [ ] Create `d:/work/plant-code/old/rs-server/src/meta_rules/mod.rs`.
- [ ] Create `d:/work/plant-code/old/rs-server/src/meta_rules/model.rs`.
- [ ] Create `d:/work/plant-code/old/rs-server/src/meta_rules/snapshot.rs`.
- [ ] Create `d:/work/plant-code/old/rs-server/src/meta_rules/importer.rs`.
- [ ] Create `d:/work/plant-code/old/rs-server/src/meta_rules/parity_tests.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/main.rs` to declare `mod meta_rules;`.

**Build.**

- [ ] Define branded domain types `RuleSetId`, `Revision`, `InternalClassCode`, `DatacenterClassCode`, `RuleSetStatus`, `IdePreSymPolicy`, `CodebookClassRule`, `CodebookAttrRule`, `NominalDiameterRule`, `RuleBundle`, and `ImportPreviewReport` in `model.rs`.
- [ ] Implement `RuleSnapshot::compile(&RuleBundle)` in `snapshot.rs` producing pre-compiled `old_to_new`, `new_to_old`, `ide_pre_sym_by_class`, `dn_in_to_mm`, `dn_mm_to_in`, and `codebook_view` (`Vec<CodebookObject>`).
- [ ] Implement `import_codebook_xlsx_bytes(&[u8])` in `importer.rs` using `calamine`, preserving 13-sheet header scanning, `class_code()` bracket stripping, `STUCL` first-class normalization with warning, `PARTF` skipped-row reporting, `PARTEC` duplicate reverse attribute tolerance, and seeding `IdePreSymPolicy` for the 15 `"++"` classes and `MGMT_THR_DIM_MOD`.
- [ ] Implement `import_nominal_diameter_bytes(&[u8])` in `importer.rs` handling UTF-8 BOM, fraction-inch priority, `28" -> 600` collision warning, and explicit `prefer_reverse` flag matching `nominal_diameter.rs:45-47`.
- [ ] Add `parity_tests.rs` comparing `read_code_book_mapping` and `read_nominal_diameter_mapping` outputs plus `EQUI` (`COMP_LOCATION`, `MGMT_THR_DIM_MOD`) and `BRAN` (`SEGMA`, `ITEMAA..D`, `ITEMC19`, `ERECB`, `SEGMB`, `HVBR`) JSON payloads against `RuleSnapshot::compile` output.

**You see.**

- [ ] `cargo test --bin rs-server meta_rules::` passes with zero failures, printing parity summary `71 classes, 1478 attrs, 66 DN pairs, 0 payload diffs`.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Run `cargo test --bin rs-server meta_rules:: -- --nocapture` and assert EQUI and BRAN payload parity plus `STUCL`, `PARTF`, `PARTEC`, and `600 -> 24` edge cases.
- [ ] Run existing `cargo test --bin rs-server code_book::tests`, `nominal_diameter::tests`, and `metadata_web::tests::codebook_` to confirm zero regression.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run `code_book::tests`, `nominal_diameter::tests`, and `metadata_web::tests::codebook_` on trunk and head. Save `output/verify-evidence/pr1/worker-1/trunk-unit-parity.png`. Pass when all existing tests pass identically on both commits.
- [ ] Lane 2. Run `parity_tests` against real `resource/布置密码本-新元数据标准映射.xlsx` and capture full class/attr diff report. Save `output/verify-evidence/pr1/worker-2/xlsx-parity.png`. Pass when `old_to_new` keys, attr counts (1,478), and values have 0 diffs.
- [ ] Lane 3. Verify `STUCL` handling (`PE_MEM_PIT` kept, `SUR_PIN`/`HAS_STE_COV` surfaced as warnings instead of corrupt reverse class). Save `output/verify-evidence/pr1/worker-3/stucl-warning.png`. Pass when warning count >= 3 and compiled forward map matches legacy.
- [ ] Lane 4. Verify `PARTF` (20 right-shifted rows) produces structured `skipped_rows` entries without aborting import. Save `output/verify-evidence/pr1/worker-4/partf-skip.png`. Pass when 20 skipped rows are itemized in `ImportPreviewReport`.
- [ ] Lane 5. Verify `PARTEC` duplicate reverse attr (`PE_PAR_HORADJCONPLA`, `TRY_WIT`) compiles without unique-key panic. Save `output/verify-evidence/pr1/worker-5/partec-dup.png`. Pass when compilation succeeds and forward map matches legacy.
- [ ] Lane 6. Verify `NominalDiameterRule` import on real `resource/公称直径对照表.txt` yields `dn_mm_to_in["600"] == "24"` and flags `28" -> 600` warning. Save `output/verify-evidence/pr1/worker-6/dn-600.png`. Pass when all 66 entries match `nominal_diameter.rs` output.
- [ ] Lane 7. Verify `EQUI` (`COMP_LOCATION` + `MGMT_THR_DIM_MOD`) conversion produces byte-identical JSON between legacy and `RuleSnapshot` (`PBS_COD`, `IDE_PRE_SYM="="`, `MGMT_THR_DIM_MOD` skip). Save `output/verify-evidence/pr1/worker-7/equi-json-parity.png`. Pass when serialized JSON matches field-for-field.
- [ ] Lane 8. Verify `BRAN` (`SEGMA`, `ITEMAA..D`, `ITEMC19`, `ERECB`, `SEGMB`, `HVBR`) conversion produces identical JSON including `"++"` `IDE_PRE_SYM` on `ERECAA..AD`. Save `output/verify-evidence/pr1/worker-8/bran-json-parity.png`. Pass when serialized JSON matches field-for-field.
- [ ] Lane 9. Verify `import_codebook_xlsx_bytes` rejects corrupted bytes and missing-header sheets cleanly with structured errors. Save `output/verify-evidence/pr1/worker-9/corrupt-xlsx.png`. Pass when importer returns `Err` without panic.
- [ ] Lane 10. Verify `RuleSnapshot::to_codebook_reply` matches `metadata_web::codebook::read_code_book_names` object and attribute names. Save `output/verify-evidence/pr1/worker-10/codebook-names.png`. Pass when all 71 objects and names match.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Real 1.2 MB workbook parse + `RuleSnapshot::compile` latency (`ms`) vs trunk `read_code_book_mapping`.
- [ ] Probe. Run benchmark unit harness 10 iterations interleaved between trunk `read_code_book_mapping` and head `import_codebook_xlsx_bytes` + `RuleSnapshot::compile`.
- [ ] Baseline. Record trunk `read_code_book_mapping` median latency first.
- [ ] Rule. Import + compile must stay under 1500 ms total and within 1.25x of trunk parse time; `RuleSnapshot::compile` alone must stay under 15 ms.

**Review gate.** None. PR-1 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under the execution playbook and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `PR-1` to the `rs-server` verified stack.

## Persist rules in SurrealDB and cut over rs-server runtime reads (PR-2)

**Depends on.** PR-1.

**Files.**

- [ ] Create `d:/work/plant-code/old/rs-server/src/meta_rules/repo.rs`.
- [ ] Create `d:/work/plant-code/old/rs-server/src/meta_rules/store.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/main.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/datacenter/data_center.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/datacenter/gy.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/datacenter/gy_fixing.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/datacenter/dq.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/datacenter/yk.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/datacenter/tf.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/datacenter/draft.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/datacenter/increment.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/handle_api/hole_datacenter.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/metadata_web/codebook.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/metadata_web/preview.rs`.

**Build.**

- [ ] Implement SurrealDB `SCHEMAFULL` schema initialization and CRUD repository in `repo.rs` (`meta_rule_set`, `meta_rule_binding`, `meta_codebook_class`, `meta_codebook_attr`, `meta_nominal_diameter`, `meta_rule_revision`).
- [ ] Implement `RuleStore` in `store.rs` holding `RwLock<Arc<RuleSnapshot>>` + write `tokio::sync::Mutex<()>`, cold-start bootstrap from `resource/` when `meta_rule_set` is empty, and DB-wins loading when binding already exists.
- [ ] Wire `Extension<Arc<RuleStore>>` in `main.rs` and replace all static `CodeBookOldToNew`, `CodeBookNewToOld`, `DnInToMm`, and `DnMmToIn` extractors across `gy.rs`, `gy_fixing.rs`, `dq.rs`, `yk.rs`, `tf.rs`, `draft.rs`, `increment.rs`, and `hole_datacenter.rs` with a single `rule_store.snapshot()` clone at each request entry.
- [ ] Remove hardcoded 15-class `IDE_PRE_SYM` switch in `data_center.rs` in favor of `RuleSnapshot` `ide_pre_sym_by_class` lookup (preserving fallback parity when legacy `into_new_type` helper is called directly in old unit tests).
- [ ] Delete permanent `CODEBOOK_CACHE` in `metadata_web/codebook.rs` and wire `GET /api/metadata/codebook` to `rule_store.snapshot().to_codebook_reply()`.
- [ ] Refactor `RealPayloadBuilder` in `metadata_web/preview.rs` to hold `Arc<RuleStore>` and remove per-request `load_nominal_diameter(NOMINAL_DIAMETER_PATH)` disk read on `(Pipe, Bran)` previews.

**You see.**

- [ ] `rs-server` startup logs `meta_rules bootstrapped from local resource` on an empty SurrealDB and `meta_rules loaded active binding rule_set=<id> rev=<n>` on subsequent restarts.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Run `cargo test --bin rs-server` (full non-ignored suite) and new unit tests covering `RuleStore::swap`, request-pinned snapshot isolation during concurrent swap, DB-wins restart precedence, and `CODEBOOK_CACHE` removal.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run `POST /api/metadata/previews` for `EQUI` (`Pipe`, `Elec`, `Inst`, `Hvac`) against trunk and head on identical SurrealDB data. Save `output/verify-evidence/pr2/worker-1/equi-preview-parity.png`. Pass when JSON payloads match with 0 field diffs.
- [ ] Lane 2. Run `POST /api/metadata/previews` for `BRAN` (`Pipe`, `Elec`, `Inst`, `HVAC`) against trunk baseline JSON. Save `output/verify-evidence/pr2/worker-2/bran-preview-parity.png`. Pass when every `objectModelCode`, `attributes`, `operate`, and `version` field matches with 0 diffs.
- [ ] Lane 3. Cold-start `rs-server` against an empty SurrealDB namespace and inspect SurrealDB tables (`meta_rule_set`, `meta_rule_binding`, `meta_codebook_class`, `meta_codebook_attr`, `meta_nominal_diameter`, `meta_rule_revision`). Save `output/verify-evidence/pr2/worker-3/cold-bootstrap.png`. Pass when counts are 1 set, 1 binding, 71 classes, 1,478 attrs, 66 DN rows, 1 revision.
- [ ] Lane 4. Modify local `resource/布置密码本-新元数据标准映射.xlsx` after bootstrap, restart `rs-server`, and check `GET /api/metadata/codebook`. Save `output/verify-evidence/pr2/worker-4/db-wins-restart.png`. Pass when DB rules win and edited local Excel does not overwrite DB.
- [ ] Lane 5. Temporarily rename `resource/公称直径对照表.txt` after bootstrap and run `(Pipe, Bran)` preview containing `WELD` (`ITEMC19`). Save `output/verify-evidence/pr2/worker-5/dn-from-db.png`. Pass when `ITEMC19` resolves from DB snapshot without reading disk TXT.
- [ ] Lane 6. Call `GET /api/metadata/codebook` before and after an in-process `RuleStore` test swap. Save `output/verify-evidence/pr2/worker-6/codebook-live-view.png`. Pass when response reflects the new snapshot immediately without restart.
- [ ] Lane 7. Call `POST /set_datacenter_increment_record` with a `PE_EQP_DD_LOC` payload. Save `output/verify-evidence/pr2/worker-7/increment-reverse.png`. Pass when reverse lookup resolves `COMP_LOCATION` via `RuleSnapshot` and writes `datacenter_version`.
- [ ] Lane 8. Call `POST /get_datacenter_hole_data` with sample hole keys. Save `output/verify-evidence/pr2/worker-8/hole-datacenter.png`. Pass when response converts `STUCXL`/`STUCXM` with `"++"` `IDE_PRE_SYM` via `RuleSnapshot`.
- [ ] Lane 9. Call `POST /get_bran_data_room_code` and `POST /send_room_code_to_data_center`. Save `output/verify-evidence/pr2/worker-9/draft-room.png`. Pass when `COMP_LOCATION` converts to `PE_EQP_DD_LOC` identically to trunk.
- [ ] Lane 10. Stress test concurrent preview requests while swapping `RuleStore` snapshot mid-flight. Save `output/verify-evidence/pr2/worker-10/concurrent-pinning.png`. Pass when zero panics occur and each response is internally consistent to one revision.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. `GET /api/metadata/codebook` p95 latency and `POST /api/metadata/previews` (`Pipe` + `Bran`) p95 latency (`ms`).
- [ ] Probe. Measure 20 sequential requests on trunk vs head after warmup on the same SurrealDB snapshot.
- [ ] Baseline. Record trunk `GET /api/metadata/codebook` and `(Pipe, Bran)` preview p95 latencies first.
- [ ] Rule. `GET /api/metadata/codebook` must stay under 20 ms and `(Pipe, Bran)` preview must not regress more than 5% vs trunk.

**Review gate.** None. PR-2 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under the execution playbook and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `PR-2` to the `rs-server` verified stack.

## Expose rs-server meta-rules management HTTP API with token guard (PR-3)

**Depends on.** PR-2.

**Files.**

- [ ] Create `d:/work/plant-code/old/rs-server/src/meta_rules/http.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/meta_rules/mod.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/main.rs`.
- [ ] Edit `d:/work/plant-code/old/rs-server/src/storage_upgrade.rs` if `/api/v1/meta-rules/*` route gating rules need explicit policy.

**Build.**

- [ ] Implement `/api/v1/meta-rules/*` Axum router in `http.rs` covering `state`, `sets` CRUD, `binding`, `classes` CRUD, `attrs` CRUD, `nominal-diameters` CRUD, `import-excel?mode=preview|apply&strategy=replace|merge`, `import-dn?mode=preview|apply`, `export-bundle`, `import-bundle`, `revisions`, and `rollback`.
- [ ] Enforce `X-Internal-Rules-Token` matching `RS_SERVER_RULES_TOKEN` (and loopback-only guard when token env is unset in dev) on all write endpoints and management reads, plus `X-Operator` audit recording in `meta_rule_revision`.
- [ ] Enforce `expected_revision` optimistic locking returning `409`, bound-set deletion protection returning `409 rule_set_in_use`, and pre-commit `RuleSnapshot::compile` validation returning `422` without altering live snapshot on invalid edits.
- [ ] Trigger immediate atomic `RuleStore` snapshot swap whenever the active bound rule set is mutated, bound, imported-apply, or rolled back.

**You see.**

- [ ] Sending `PUT /api/v1/meta-rules/sets/<id>/classes/<code >` with a valid token returns HTTP 200 with incremented `revision`, logs `meta_rules hot_swap`, and `GET /api/metadata/codebook` reflects the change on the very next request.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Run `cargo test --bin rs-server meta_rules::http -- --nocapture` covering `tower::ServiceExt::oneshot` tests for token auth rejection (401), optimistic lock conflict (409), delete active set block (409), Excel preview vs apply, DN CRUD, JSON bundle export/import, and rollback.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Import `resource/布置密码本-新元数据标准映射.xlsx` via `PUT /api/v1/meta-rules/sets/<new>/import-excel?mode=apply`, bind it, and compare `EQUI`/`BRAN` preview against trunk archive. Save `output/verify-evidence/pr3/worker-1/api-import-parity.png`. Pass when 0 field diffs occur.
- [ ] Lane 2. Send unauthenticated and wrong-token requests to `/api/v1/meta-rules/*` write endpoints. Save `output/verify-evidence/pr3/worker-2/token-guard.png`. Pass when server returns 401 and leaves active snapshot unchanged.
- [ ] Lane 3. Create a second rule set, edit one `COMP_LOCATION` attr code, bind it, and query `POST /api/metadata/previews` for `EQUI`. Save `output/verify-evidence/pr3/worker-3/live-equi-hot-swap.png`. Pass when `EQUI` preview immediately emits the edited attribute code without restarting `rs-server`.
- [ ] Lane 4. Edit a `NominalDiameterRule` (`80 -> "3_TEST"`) in the active set and run `(Pipe, Bran)` preview with a `WELD`. Save `output/verify-evidence/pr3/worker-4/live-dn-hot-swap.png`. Pass when `ITEMC19` immediately reflects `"3_TEST"`.
- [ ] Lane 5. Submit a write request with stale `expected_revision`. Save `output/verify-evidence/pr3/worker-5/optimistic-lock-409.png`. Pass when server returns 409 and does not mutate DB or snapshot.
- [ ] Lane 6. Attempt `DELETE /api/v1/meta-rules/sets/<active_id>`. Save `output/verify-evidence/pr3/worker-6/delete-bound-409.png`. Pass when server returns `409 rule_set_in_use`.
- [ ] Lane 7. Run `import-excel?mode=preview` on `布置密码本-新元数据标准映射.xlsx` then check active snapshot. Save `output/verify-evidence/pr3/worker-7/excel-preview-dry.png`. Pass when preview returns `STUCL` and `PARTF` warnings and active snapshot `revision` does not change.
- [ ] Lane 8. Upload corrupted bytes to `import-excel?mode=apply` while a valid set is active. Save `output/verify-evidence/pr3/worker-8/invalid-import-safe.png`. Pass when server returns 422 and active `EQUI` preview remains unaffected.
- [ ] Lane 9. Call `POST /api/v1/meta-rules/sets/<id>/rollback` to revision 1 and verify `EQUI`/`BRAN` preview plus `rs-server` restart persistence. Save `output/verify-evidence/pr3/worker-9/rollback-restart.png`. Pass when preview restores original payload and survives restart.
- [ ] Lane 10. Call `export-bundle` on Set A and `import-bundle` as Set B, then verify byte-equal compiled snapshots. Save `output/verify-evidence/pr3/worker-10/bundle-roundtrip.png`. Pass when checksums match identically.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Single-attribute CRUD hot-swap latency (`ms`) and full 1.2 MB Excel `import-excel?mode=apply` latency (`ms`).
- [ ] Probe. Execute 10 single-attribute `PUT` updates and 3 full Excel `apply` uploads against live `rs-server` + SurrealDB.
- [ ] Baseline. Record `PR-2` startup bootstrap time as reference for full import.
- [ ] Rule. Single-attribute CRUD commit + swap p95 must stay under 100 ms, and full 1.2 MB Excel `apply` must stay under 3000 ms.

**Review gate.** None. PR-3 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under the execution playbook and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `PR-3` to the `rs-server` verified stack.

## Wire deploy-dash-proto, deploy-agent site proxy, and stack.ps1 token (PR-4)

**Depends on.** PR-0, PR-3.

**Files.**

- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-dash-proto/src/meta_rules.rs`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/meta_rules.rs`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-dash-proto/src/lib.rs`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-dash-proto/PROTOCOL.md`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/lib.rs`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/server.rs`.
- [ ] Edit `d:/work/plant-code/old/gen-model/scripts/stack/stack.ps1`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/webcheck.ps1`.

**Build.**

- [ ] Add `schema = 1` additive structs and path constants (`META_RULES_STATE`, `META_RULES_SETS`, `META_RULES_BINDING`, `META_RULES_IMPORT_EXCEL`, `META_RULES_IMPORT_DN`, `META_RULES_BUNDLE`) in `deploy-dash-proto/src/meta_rules.rs` without altering any existing `schema = 1` contract.
- [ ] Implement site-scoped HTTP/1.1 proxy in `deploy-agent/src/meta_rules.rs` forwarding `/v1/meta-rules/*` and `/v1/sites/<site>/meta-rules/*` to that site's `127.0.0.1:<rs_port>/api/v1/meta-rules/*`, injecting `X-Internal-Rules-Token` from `<site_root>/run/gui/rs_rules.token` and `X-Operator`, supporting up to 16 MiB binary body pass-through for Excel/DN imports, and providing an in-memory mock handler when running under `--mock`.
- [ ] Update `scripts/stack/stack.ps1` `Get-ServiceSpec` and `Initialize-RsServerFiles` to generate `<site_root>/run/gui/rs_rules.token` per site and pass `RS_SERVER_RULES_TOKEN` into `rs-server.exe`, keeping `stack.ps1` template sync non-destructive to DB rules.
- [ ] Extend `tools/deploy-dash/tests/webcheck.ps1` with mock `/v1/meta-rules/*` and multi-site routing assertions.

**You see.**

- [ ] `cargo test --manifest-path tools/deploy-dash/Cargo.toml --offline --locked` passes with zero new crates, and `pwsh tools/deploy-dash/tests/webcheck.ps1` prints `OK` for site-scoped meta-rules proxy checks.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Run `cargo test --manifest-path tools/deploy-dash/Cargo.toml --offline --locked` covering proto serialization, URL path routing, mock CRUD/import, and offline `rs-server` 503 error mapping.
- [ ] Run PowerShell parser validation on `scripts/stack/stack.ps1`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run full `tools/deploy-dash/tests/webcheck.ps1` on trunk and head against mock agent. Save `output/verify-evidence/pr4/worker-1/webcheck-regression.png`. Pass when all legacy and new checks pass.
- [ ] Lane 2. Query `GET /v1/meta-rules/state` on default site against real `rs-server` via `deploy-agent`. Save `output/verify-evidence/pr4/worker-2/default-site-state.png`. Pass when HTTP 200 returns active `rule_set_id` and `revision`.
- [ ] Lane 3. Query and mutate `/v1/sites/<siteB>/meta-rules/*` on a named secondary site. Save `output/verify-evidence/pr4/worker-3/named-site-proxy.png`. Pass when Site B `rs-server` updates while Site A remains unchanged.
- [ ] Lane 4. Send `/v1/meta-rules/*` requests without Bearer token and under `--no-auth` mode. Save `output/verify-evidence/pr4/worker-4/auth-enforcement.png`. Pass when missing token returns 401 on writes and sensitive reads.
- [ ] Lane 5. Stop Site A `rs-server` and call `GET /v1/meta-rules/state`. Save `output/verify-evidence/pr4/worker-5/rs-offline-503.png`. Pass when `deploy-agent` returns structured `503 rs_server_offline` JSON.
- [ ] Lane 6. Stream full 1.2 MB `布置密码本-新元数据标准映射.xlsx` via `PUT /v1/meta-rules/sets/<id>/import-excel?mode=preview` through `deploy-agent`. Save `output/verify-evidence/pr4/worker-6/xlsx-proxy-upload.png`. Pass when full file reaches `rs-server` without truncation and returns 71 classes.
- [ ] Lane 7. Verify `stack.ps1` generates distinct `run/gui/rs_rules.token` files per site and starts `rs-server.exe` with `RS_SERVER_RULES_TOKEN`. Save `output/verify-evidence/pr4/worker-7/stack-token-isolation.png`. Pass when Site A token fails against Site B `rs-server`.
- [ ] Lane 8. Verify `deploy-agent` rejects oversized payloads above 16 MiB cleanly. Save `output/verify-evidence/pr4/worker-8/oversize-413.png`. Pass when HTTP 413 returns and `deploy-agent` stays responsive.
- [ ] Lane 9. Verify cross-site bundle transfer via `deploy-agent` (`GET /v1/meta-rules/.../export-bundle` -> `POST /v1/sites/<siteB>/meta-rules/sets/import-bundle`). Save `output/verify-evidence/pr4/worker-9/cross-site-bundle.png`. Pass when Site B compiles identical snapshot checksum.
- [ ] Lane 10. Verify `rs-server` restart via `stack.ps1` does not overwrite Site A DB binding with template `resource/`. Save `output/verify-evidence/pr4/worker-10/stack-restart-db-wins.png`. Pass when Site A keeps custom DB revision after `stack.ps1` restart.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Added proxy latency (`ms`) of `deploy-agent` over direct `rs-server` call for JSON CRUD and 1.2 MB binary Excel upload.
- [ ] Probe. Time 10 `GET /v1/meta-rules/state` and 3 `import-excel?mode=preview` calls via `deploy-agent` interleaved with direct `rs-server` calls.
- [ ] Baseline. Record `PR-3` direct `rs-server` latency as baseline.
- [ ] Rule. Proxy overhead must stay under 15 ms for JSON CRUD and under 100 ms for 1.2 MB binary upload.

**Review gate.** None. PR-4 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under the execution playbook and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `PR-4` to the `gen-model` verified stack.

## Build deploy-dash Vue Meta Rules management UI (PR-5)

**Depends on.** PR-4.

**Files.**

- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/stores/metaRulesStore.ts`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/MetaRulesView.vue`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/RuleSetBar.vue`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/ClassMappingTable.vue`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/NominalDiameterTable.vue`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/ImportExcelModal.vue`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/RevisionDrawer.vue`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/meta-rules/CopyFromSiteModal.vue`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/tests/stores/metaRulesStore.test.ts`.
- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/walk-meta-rules.json`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/App.vue`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/stores/uiStore.ts`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/stores/boot.ts`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/services/apiClient.ts`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/views/shell/` navigation bar component.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/scripts/dom-contract.json`.
- [ ] Build and update `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/dashboard.html` via `web-vue` build output.

**Build.**

- [ ] Add `metaRulesStore` in Pinia integrated with `boot.ts` `targetHooks` (resets state on server/site switch) and `apiClient.ts` `epoch` stale-response cancellation plus `rawUpload` support for site-prefixed binary imports.
- [ ] Register persistent `meta-rules` view in `uiStore.ts` and `App.vue` using existing CSS variables and design tokens (no external UI framework or router added).
- [ ] Implement `RuleSetBar` (create, clone, rename, delete, switch active binding), `ClassMappingTable` (search/filter, add/edit/delete class and attribute rows, `ide_pre_sym` selector), and `NominalDiameterTable` (CRUD + `prefer_reverse` flag).
- [ ] Implement `ImportExcelModal` two-step flow (`preview` displaying `STUCL`/`PARTF`/`28"->600` warnings and counts before `apply`), `CopyFromSiteModal` (pull JSON bundle from another site on the same host or another fleet host), and `RevisionDrawer` (history list + one-click rollback).
- [ ] Rebuild `web-vue` single-file bundle, run `gate.mjs`, and refresh `deploy-agent/src/dashboard.html`.

**You see.**

- [ ] Navigating to the Meta Rules tab in `deploy-dash` displays the active site's rule set, 71 object classes, 1,478 attributes, and 66 DN rows, and updates live after CRUD or Excel import.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Run `npm --prefix d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue run check` (`eslint`, `vue-tsc`, `vitest`, `domain:check`, `styles:check`, `dom:check`, `ledger:check`, `gate`).
- [ ] Run `cargo build -p deploy-dash --offline --locked --manifest-path d:/work/plant-code/old/gen-model/tools/deploy-dash/Cargo.toml`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run existing `walk-embedded.ps1 -Rounds main,shell` at trunk and head. Save `output/verify-evidence/pr5/worker-1/existing-views-regression.png`. Pass when all existing views pass with zero DOM or network regressions.
- [ ] Lane 2. Drive `MetaRulesView` tab, search `COMP_LOCATION`, edit `COMP53` target attribute name, and save via CDP `web-walk.js`. Save `output/verify-evidence/pr5/worker-2/class-attr-crud.png`. Pass when table updates and toast confirms revision increment.
- [ ] Lane 3. Add and delete a custom object class and attribute row via UI modals. Save `output/verify-evidence/pr5/worker-3/class-add-delete.png`. Pass when row persists across page reload and disappears after delete.
- [ ] Lane 4. Add, edit `prefer_reverse`, and delete a `NominalDiameterRule` row in `NominalDiameterTable`. Save `output/verify-evidence/pr5/worker-4/dn-crud.png`. Pass when DN table updates and persists.
- [ ] Lane 5. Upload `布置密码本-新元数据标准映射.xlsx` in `ImportExcelModal`, inspect preview warning list (`STUCL`, `PARTF`), then click Apply. Save `output/verify-evidence/pr5/worker-5/excel-import-modal.png`. Pass when preview displays warnings and Apply refreshes rule counts.
- [ ] Lane 6. Create a new rule set, switch active binding in `RuleSetBar`, and verify top banner reflects new active name and revision. Save `output/verify-evidence/pr5/worker-6/ruleset-switch.png`. Pass when `GET /v1/meta-rules/state` matches UI badge.
- [ ] Lane 7. Switch active site in `FleetSidebar` / `#target-site-select` while on `MetaRulesView`. Save `output/verify-evidence/pr5/worker-7/site-switch-isolation.png`. Pass when previous site's data clears immediately and new site's rule set loads with zero cross-site leak.
- [ ] Lane 8. Open `CopyFromSiteModal`, copy a rule set from Site A into Site B, and bind it in Site B. Save `output/verify-evidence/pr5/worker-8/cross-site-copy.png`. Pass when Site B shows copied rule set.
- [ ] Lane 9. Open `RevisionDrawer` and execute one-click rollback to revision 1. Save `output/verify-evidence/pr5/worker-9/rollback-drawer.png`. Pass when revision increments and prior values restore in table.
- [ ] Lane 10. Stop `rs-server` while viewing `MetaRulesView`, verify offline guidance banner, and verify SC-1/SC-8 (`netlog` only hits self and `/v1/*`; zero secrets in `localStorage`). Save `output/verify-evidence/pr5/worker-10/offline-and-sc1-sc8.png`. Pass when offline banner renders cleanly and `walk-verdict.js` exits 0.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Embedded `dashboard.html` file size (`KB`) and `MetaRulesView` render-to-interactive time (`ms`) for 71 classes and 1,478 attributes.
- [ ] Probe. Measure built `dashboard.html` byte size and CDP performance timing for switching to `MetaRulesView` on trunk vs head.
- [ ] Baseline. Record trunk `dashboard.html` byte size first.
- [ ] Rule. `dashboard.html` growth must stay under +350 KB raw and `MetaRulesView` mount/render must finish under 150 ms.

**Review gate.** The operator reviews before merge.

- [ ] Copy representative screenshots from Lanes 2, 5, 7, 9 into `output/verify-evidence/pr5/pr5-review-*.png`.
- [ ] Record a 30 to 60 second video walking through site selection, Excel preview/import, class/attr edit, and rollback in `deploy-dash` UI, saved as `output/verify-evidence/pr5/pr5-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's click.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under the execution playbook and the patch-id rule in `playbooks/shipping.md`.
- [ ] Operator lands `PR-5` after visual review approval.

## Verify multi-site E2E parity and close acceptance (PR-6)

**Depends on.** PR-5.

**Files.**

- [ ] Create `d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/meta-rules-e2e.ps1`.
- [ ] Edit `d:/work/plant-code/old/gen-model/.agents/skills/verify/features/deploy-dash-meta-rules.md`.
- [ ] Edit `d:/work/plant-code/old/gen-model/.agents/skills/verify/features/rs-server-preview-parity.md`.
- [ ] Edit `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-dash-proto/PROTOCOL.md` with finalized examples.

**Build.**

- [ ] Implement `meta-rules-e2e.ps1` orchestrating two live isolated sites (Site A and Site B) backed by real SurrealDB, `rs-server`, and `deploy-dash-agent`, driving `deploy-dash` UI via `web-walk.js` and comparing `rs-server` `POST /api/metadata/previews` payloads field-by-field against trunk Excel baselines.
- [ ] Update `/verify` feature maps with exact selectors and verified gotchas discovered across `PR-1` through `PR-5`.

**You see.**

- [ ] Running `pwsh tools/deploy-dash/tests/meta-rules-e2e.ps1` outputs `PASS: EQUI 0 diffs, BRAN 0 diffs, Site A hot-reload < 1s, Site B isolated` and exits with code 0.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Run `cargo test --bin rs-server` in `rs-server`.
- [ ] Run `cargo test --manifest-path d:/work/plant-code/old/gen-model/tools/deploy-dash/Cargo.toml --offline --locked` and `npm --prefix d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue run check`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Capture trunk `rs-server` Excel-mode `EQUI` preview JSON and compare against head DB-mode after UI import of `布置密码本-新元数据标准映射.xlsx`. Save `output/verify-evidence/pr6/worker-1/equi-e2e-parity.png`. Pass when every `EQUI` field matches trunk with 0 diffs.
- [ ] Lane 2. Compare trunk `BRAN` (`PIPE`, `ELEC`, `INST`, `HVAC`) preview JSON against head DB-mode after UI import of both Excel and `公称直径对照表.txt`. Save `output/verify-evidence/pr6/worker-2/bran-e2e-parity.png`. Pass when every `BRAN` field including `ITEMC19` and `"++"` `IDE_PRE_SYM` matches with 0 diffs.
- [ ] Lane 3. Edit an `EQUI` attribute mapping in Site A via `deploy-dash` UI and immediately trigger `POST /api/metadata/previews` on Site A `rs-server`. Save `output/verify-evidence/pr6/worker-3/site-a-hot-reload.png`. Pass when Site A preview reflects the new attribute code in under 1s with no restart.
- [ ] Lane 4. While Site A runs modified rules, trigger `EQUI` and `BRAN` previews on Site B. Save `output/verify-evidence/pr6/worker-4/site-b-isolation.png`. Pass when Site B still emits original Excel-equivalent payloads.
- [ ] Lane 5. Edit `80 -> "3_LIVE"` in Site A DN table via `deploy-dash` UI and trigger `(Pipe, Bran)` preview. Save `output/verify-evidence/pr6/worker-5/site-a-dn-hot-reload.png`. Pass when `WELD` `ITEMC19` changes live without restart.
- [ ] Lane 6. Use `deploy-dash` UI `CopyFromSiteModal` to copy Site A's custom rule set to Site B and bind it in Site B. Save `output/verify-evidence/pr6/worker-6/cross-site-bind.png`. Pass when Site B preview switches to match Site A custom mapping.
- [ ] Lane 7. Use `deploy-dash` UI `RevisionDrawer` to roll Site A back to imported Excel revision 1. Save `output/verify-evidence/pr6/worker-7/ui-rollback-parity.png`. Pass when Site A `EQUI` and `BRAN` previews return to 0-diff against trunk Excel baseline.
- [ ] Lane 8. Restart Site A `rs-server` via `stack.ps1` with template `resource/` present and re-run `EQUI` and `BRAN` previews. Save `output/verify-evidence/pr6/worker-8/restart-db-persistence.png`. Pass when Site A keeps DB binding and 0-diff parity without template overwrite.
- [ ] Lane 9. Attempt uploading an invalid workbook via UI while Site A publishes continuously. Save `output/verify-evidence/pr6/worker-9/bad-upload-safety.png`. Pass when UI displays error and active `EQUI`/`BRAN` preview remains unbroken.
- [ ] Lane 10. Cold-run `.agents/skills/verify/SKILL.md` end-to-end checklist across both features on clean temp sites. Save `output/verify-evidence/pr6/worker-10/verify-skill-e2e.png`. Pass when all steps pass and evidence survives teardown.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. End-to-end `EQUI` + `BRAN` preview p95 latency (`ms`) and `rs-server` resident RSS (`MB`) on real site DB vs trunk.
- [ ] Probe. Run `meta-rules-e2e.ps1` preview benchmark probe interleaved between trunk `rs-server` and head `rs-server` on identical site DB snapshot.
- [ ] Baseline. Record trunk `rs-server` preview p95 and steady-state RSS first.
- [ ] Rule. End-to-end preview p95 must stay within +5% of trunk and RSS delta must stay under +20 MB.

**Review gate.** The operator reviews before merge.

- [ ] Copy final EQUI/BRAN 0-diff parity report screenshots and UI screenshots into `output/verify-evidence/pr6/pr6-review-*.png`.
- [ ] Record a 30 to 60 second video showing two sites running side by side, UI edit in Site A, immediate `rs-server` preview change in Site A, Site B isolation, and rollback, saved as `output/verify-evidence/pr6/pr6-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's click.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA across both repositories.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under the execution playbook and the patch-id rule in `playbooks/shipping.md`.
- [ ] Operator lands `PR-6` and closes the program.

## Close the program

- [ ] Every box above is checked with its evidence.
- [ ] Reply to the operator with the report `playbooks/autopilot-stack.md` names.

## Appendix A. Prototype evidence

No throwaway prototype branch was created during planning because empirical source inspection and live unit/file runs settled all structural questions.

- `rs-server` real workbook audit (`resource/布置密码本-新元数据标准映射.xlsx` and `resource/公称直径对照表.txt`) ran read-only on `develop` and measured 1,478 mapped attributes, 71 `old_to_new` classes, 70 `new_to_old` classes, 135 incomplete skipped rows, 0 duplicate `(old_object_code, old_attr_code)` pairs, `STUCL` (`PE_MEM_PIT`, `SUR_PIN`, `HAS_STE_COV`) multi-class anomaly, `PARTF` 20 shifted rows, `PARTEC` duplicate reverse attribute, and `28" -> 600` collision with `24" -> 600`.
- `cargo test --bin rs-server` passed on `code_book::tests` (4/4), `nominal_diameter::tests` (2/2), `metadata_web::tests::codebook_` (7/7), `preview_equi` (2/2), and `unmapped_instances` (1/1).
- Adopted Option A defaults pending operator go, including Phase 1 scope (codebook + nominal diameter; electrical bulk material `.xls` deferred to Phase 2 on the same `RuleSnapshot`), per-site SurrealDB ownership with one-click cross-site copy, data-driven `ide_pre_sym`, cold-start bootstrap from `resource/` when DB is empty (with DB-wins precedence thereafter), immediate live swap with revision rollback, and two-step Excel preview warnings for dirty rows.

## Appendix B. Alternatives rejected

- **Option B (Host-centralized SQLite in `deploy-agent` pushing snapshots to `rs-server`)** was rejected as default because `deploy-agent/Cargo.toml` enforces zero new crates (`rusqlite` and `calamine` are absent from `tools/deploy-dash/Cargo.lock`), and dual persistence requires a cross-process sync state machine (`InSync`, `PendingPush`, `Failed`) plus version-pinning guards for multi-site safety. Option A keeps a single writer (`rs-server` + site `SUL_DB`), zero new dependencies, and natural cross-host fleet compatibility.
- **External MySQL/TiDB rule store** was rejected because offline standalone sites run without MySQL configured (`scripts/stack/stack.ps1` leaves MySQL empty by default), whereas SurrealDB is mandatory for every `rs-server` site.
- **Runtime SurrealQL expression evaluation from Excel note columns** was rejected because production `rs-server` only consumes the 4 compiled lookup maps plus `ide_pre_sym`, while extraction logic lives in Rust and `resource/surreal/*.surql`.

## Appendix C. Risks

- **Hidden bypass caches (`PR-2`).** `metadata_web/codebook.rs` `CODEBOOK_CACHE`, `metadata_web/preview.rs` `RealPayloadBuilder` disk TXT reload, `increment.rs`, and `hole_datacenter.rs` must all cut over in `PR-2` so live edits affect publishing, previews, and callbacks uniformly.
- **Excel dirty rows breaking strict constraints (`PR-1`, `PR-2`).** `STUCL` and `PARTF` anomalies would fail naive unique indexes on `(rule_set_id, new_object_code, new_attr_code)` or strict row rejection. Schema places `datacenter_code` on `meta_codebook_class` and unique indexes only on `(rule_set_id, internal_code)` and `(rule_set_id, internal_class_code, internal_attr_code)`.
- **Template overwrite on restart (`PR-2`, `PR-4`).** `stack.ps1` syncs `resource/` on startup. Cold-start bootstrap runs only when `meta_rule_set` is empty, guaranteeing restart DB-wins behavior.
- **Unauthenticated rule mutation (`PR-3`, `PR-4`).** `/api/metadata/*` is currently unauthenticated on `rs-server`. All `/api/v1/meta-rules/*` write endpoints require `X-Internal-Rules-Token` (`RS_SERVER_RULES_TOKEN`) injected by `deploy-agent` after verifying the operator Bearer token.
- **Missing project `/verify` skill (`PR-0`).** Neither `gen-model` nor `rs-server` has `.agents/skills/verify/SKILL.md` today. `PR-0` builds it upfront over `web-walk.js` and `webcheck.ps1` so every subsequent PR shares one reproducible live driver.

## Appendix D. Links and reading list

- `d:/work/plant-code/old/rs-server/src/datacenter/code_book.rs`
- `d:/work/plant-code/old/rs-server/src/datacenter/nominal_diameter.rs`
- `d:/work/plant-code/old/rs-server/src/datacenter/data_center.rs`
- `d:/work/plant-code/old/rs-server/src/datacenter/gy.rs`
- `d:/work/plant-code/old/rs-server/src/datacenter/gy_fixing.rs`
- `d:/work/plant-code/old/rs-server/src/datacenter/increment.rs`
- `d:/work/plant-code/old/rs-server/src/handle_api/hole_datacenter.rs`
- `d:/work/plant-code/old/rs-server/src/metadata_web/codebook.rs`
- `d:/work/plant-code/old/rs-server/src/metadata_web/preview.rs`
- `d:/work/plant-code/old/gen-model/scripts/stack/stack.ps1`
- `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/server.rs`
- `d:/work/plant-code/old/gen-model/tools/deploy-dash/deploy-agent/src/sites.rs`
- `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/stores/fleetStore.ts`
- `d:/work/plant-code/old/gen-model/tools/deploy-dash/web-vue/src/services/apiClient.ts`
- `d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/web-walk.js`
- `d:/work/plant-code/old/gen-model/tools/deploy-dash/tests/webcheck.ps1`
