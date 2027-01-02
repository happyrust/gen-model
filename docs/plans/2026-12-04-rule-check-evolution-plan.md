# Rule-check ACCC evolution plan

本计划面向核电与流程工厂三维设计审图人员及 `gen-model` 后端维护者，将 `src/fast_model/rule_check/` 从 143 条内存 AABB 粗筛原型升级为可审计、低误报、支持增量差分与豁免闭环的自动合规校核系统。
审图人员将获得带三维几何见证点与精算精度等级的违规清单、模型数据完备度预检报告、跨改图差分状态与可审批豁免库。
维护者将获得 5 专业 E3D 真模回归预言机、分段管身与两阶段精算管线、统一异步编排任务与外置版本化规则包。
全栈按顺序交付 7 个可独立验证的 PR，分别为 `rc-01-layout-oracle`、`rc-02-segment-tubes-and-narrow-phase`、`rc-03-unified-checkrun-and-ids`、`rc-04-four-disciplines-oracles`、`rc-05-external-rule-pack`、`rc-06-fingerprint-diff-and-incremental` 和 `rc-07-waiver-db-and-review-handoff`。

## How to read this

One box is one unit of work. Every box names the evidence that checks it. A nested box is a sub-step of the box above it. Check a box only when its evidence exists, a file, a log line, a screenshot, a test run, or a SHA. The body is a how-to. The appendices explain and record.

The program runs `skills/poteto-mode/playbooks/autopilot-stack.md` from the installed plugin. 本计划包含前后耦合的数据契约与交互改造，且合并权限归属操作者，因此统一采用 `autopilot-stack`。操作者负责逐级合入整条栈，其中 `rc-05-external-rule-pack` 与 `rc-07-waiver-db-and-review-handoff` 涉及交互界面变化，须在 merge-ready 后通过人工视频与截图审阅门禁再合入。

Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

## Program checklist

### Arm the program

- [ ] State the protocol and this plan to the operator, then stop. Start execution only on the operator's explicit go.
- [ ] On the operator's go, write this exact text into the standing orders and restate it in your todolist. "Plan path `docs/plans/2026-12-04-rule-check-evolution-plan.md`, PR ids `rc-01-layout-oracle` -> `rc-02-segment-tubes-and-narrow-phase` -> `rc-03-unified-checkrun-and-ids` -> (`rc-04-four-disciplines-oracles`, `rc-05-external-rule-pack`, `rc-06-fingerprint-diff-and-incremental`) -> `rc-07-waiver-db-and-review-handoff`, verification rule Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Operator merges the stack bottom-up after review gates pass."
- [ ] Read these from the installed plugin at program start. Re-read them at every tick.
  - [ ] `skills/poteto-mode/playbooks/autopilot-stack.md`
  - [ ] `skills/swarm/SKILL.md`
  - [ ] `.agents/skills/verify/SKILL.md`
  - [ ] `skills/poteto-mode/playbooks/opening-a-pr.md`
  - [ ] `skills/thermo-nuclear-review/SKILL.md`
  - [ ] `skills/show-me-your-work/SKILL.md`
- [ ] Arm the hourly audit tick as a real `/loop` in dynamic mode, which schedules its own wake-up rather than blocking on a sleep. Never leave the cadence to memory.
- [ ] Use this tick prompt, verbatim. "Re-read the execution playbook from the installed plugin and the standing objective. Audit the operation against both and fix drift in this tick. Probe every active lane and judge progress by side effects only. Stand down a stuck lane and dispatch its replacement now. Then post a short status message to the operator in chat only when the audit found a tracked change that no earlier status message reported, such as a PR opened, a code-ready head, a round launched or closed, a verdict, a merge, a stuck agent and the action taken, a blocker added or cleared, or a decision only the operator can make. Name every such change and nothing else. Do not repeat a table, the merged list, or an unchanged blocker. If the audit found none, end the turn with no reply text. Either way, log this tick's row in your decision trail. The row names the items reported, or none."
- [ ] On the operator's hold or stand-down, send every owner a zero-writes order at once.

### Spawn owners

- [ ] Spawn one owner per PR with the full lifecycle the execution playbook names.
- [ ] Follow this dependency graph. Start dependent work only after its parent merges, or base it on the parent branch when the execution playbook stacks.
  - [ ] `rc-01-layout-oracle` is independent and first. It branches from `refactor`.
  - [ ] `rc-02-segment-tubes-and-narrow-phase` after `rc-01-layout-oracle`.
  - [ ] `rc-03-unified-checkrun-and-ids` after `rc-02-segment-tubes-and-narrow-phase`.
  - [ ] `rc-04-four-disciplines-oracles`, `rc-05-external-rule-pack`, and `rc-06-fingerprint-diff-and-incremental` after `rc-03-unified-checkrun-and-ids`.
  - [ ] `rc-07-waiver-db-and-review-handoff` after `rc-05-external-rule-pack` and `rc-06-fingerprint-diff-and-incremental`.
- [ ] Hold the file boundaries.
  - [ ] `rc-01-layout-oracle` touches only `scripts/e3d/rule_check_layout_suite/**` and `tests/fixtures/rule-check/**`.
  - [ ] `rc-02-segment-tubes-and-narrow-phase` touches only `src/fast_model/rule_check/mod.rs`, `src/fast_model/spatial_tube_index.rs`, `src/fast_model/surface_clearance.rs`, `src/fast_model/pipe_clearance.rs`, and `src/web_service/handlers.rs`.
  - [ ] `rc-03-unified-checkrun-and-ids` touches only `src/fast_model/rule_check/**`, `src/data_interface/tree_idx.rs`, `src/web_service/mod.rs`, `src/web_service/handlers.rs`, and `rs_surreal/rule_check/**`.
  - [ ] `rc-04-four-disciplines-oracles` touches only `scripts/e3d/rule_check_*_suite/**` and `tests/fixtures/rule-check/**`.
  - [ ] `rc-05-external-rule-pack` touches only `src/fast_model/rule_check/pack.rs`, `rs_surreal/rule_check/**`, `src/web_service/{mod.rs,handlers.rs}`, and `tools/deploy-dash/**`.
  - [ ] `rc-06-fingerprint-diff-and-incremental` touches only `src/fast_model/rule_check/**`, `src/data_interface/{increment_pipeline.rs,model_update_plan.rs}`, and `src/web_service/{mod.rs,handlers.rs}`.
  - [ ] `rc-07-waiver-db-and-review-handoff` touches only `src/fast_model/rule_check/waiver.rs`, `rs_surreal/rule_check/**`, `src/web_service/review/**`, and `src/web_service/{mod.rs,handlers.rs}`.
- [ ] Hold the review gate. `rc-05-external-rule-pack` and `rc-07-waiver-db-and-review-handoff` change an interaction. They wait for the operator's review in chat with screenshots and a video before merge.

### PR mechanics, for every PR

- [ ] Resolve the forge once. Default to `gh`; if `command -v origin` succeeds and Origin can resolve the repository, use `origin pr` for every PR operation. Record any fallback to `gh`. Never require `gt`.
- [ ] Open the PR ready, never draft, per **Opening a PR**. Use the run's built-in PR tool when it has one, else `origin pr create --status open --base <base-branch>` or `gh pr create --base <base-branch>` according to the resolved forge. A stack child targets its parent branch.
- [ ] Run the repo's lint and typecheck once before the PR-facing push. Push with hooks on.
  - [ ] Root crate check `cargo check --lib` and targeted `cargo test --lib fast_model::rule_check`.
  - [ ] For PRs touching `tools/deploy-dash/**`, run `RUSTUP_TOOLCHAIN=stable cargo test --manifest-path <repo>\tools\deploy-dash\Cargo.toml` from outside the `gen-model` directory tree, and run `npm run check` inside `tools/deploy-dash/web-vue`.
- [ ] Run `/deslop` before each commit and `/no-comments` before review.
- [ ] Dispatch independent review via `thermo-nuclear-review` using `invoke_subagent` with `Model: "inherit"`.
- [ ] Triage every review-bot and security-reviewer comment per `../references/bugbot-triage.md`.
- [ ] Before the code-ready report and babysit, and again after merge prep, record the base and head SHAs prepared by the topology owner under the execution playbook.

### Verdict and merge, for every PR

- [ ] A full swarm runs once, at the code-ready head. Another full swarm runs only for new behavior, a redesign, or a large new diff. A rebase, a merge-conflict resolution, or a minor fix gets a single verifier at the new head. Run each full swarm per `skills/swarm/SKILL.md`. One gates lane. The ten live lanes from the PR's **Verify, live** block. The perf lane from its **Verify, perf** block. Two or more audit lanes, each with its own focus, that read the diff and the receipts and distrust the PR body. The root audits the receipts in the merge-ready report before the verdict.
- [ ] Clean only when every lane is `PASS`. Findings go back to the owner, including a defect that a lane filed as a note. A new head gets a fresh verdict, except for results that stay valid under the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends each clean PR to the `autopilot-stack` chain in dependency order and verifies the patch-id rule from `playbooks/shipping.md`. Operator lands the verified chain bottom-up.

### Boot recipe, for every live lane

Each live lane runs in its own worktree at the PR head. Drive through the repo verification scripts and isolated HTTP service recorded in this boot recipe.

- [ ] `git fetch origin <head-branch> && git checkout <head SHA>`.
- [ ] Start isolated SurrealDB and `aios-database` HTTP server on ephemeral ports against the copied E3D sandbox dataset (`output/verify-work/<run-id>/`). Wait until `GET /health` returns HTTP 200 with `spatial_tree.state == "Ready"`.
- [ ] For `deploy-dash` UI lanes (`rc-05`), also launch via `pwsh .agents/skills/verify/helpers/verify-meta-rules.ps1 -Action launch -Mode mock -RunId <run-id> -AgentPort <port>` and drive through `node tools/deploy-dash/tests/web-walk.js`.
- [ ] Deliver API probes only through the suite PowerShell/Node scripts (`Invoke-LayoutRuleSuite.ps1`, `Invoke-RuleOracle.ps1`, `web-walk.js`). Capture read-only diagnostics (`/health`, `GET /api/v1/rule-check/*`, structured JSON diffs).
- [ ] Save every screenshot or rendered HTML diagnostic capture to `output/swarm-<pr-id>/worker-<n>/<slug>.png` and return the paths with the report.

## Establish the layout E3D golden fixture and regression oracle (rc-01-layout-oracle)

**Depends on.** None.

**Files.**

- [ ] Edit `scripts/e3d/rule_check_layout_suite/Invoke-LayoutRuleSuite.ps1`
- [ ] Create `scripts/e3d/rule_check_layout_suite/expected-cases.json`
- [ ] Create `scripts/e3d/rule_check_layout_suite/Invoke-LayoutOracle.ps1`
- [ ] Create `tests/fixtures/rule-check/layout-24-baseline.json`

**Build.**

- [ ] Commit the 7 static-checked PML macros (`00_setup_cata.mac` through `06_readback_audit.mac`) and `Invoke-LayoutRuleSuite.ps1` after running `-ResetSandbox` on the isolated copy under `.agent-tmp/e3d-rule-check-layout/project/aps`.
- [ ] Author `expected-cases.json` mapping all 24 layout rules (`#178` through `#201`) to their `must_trigger` element pairs, `must_pass` element pairs, expected `measured_mm` bounds, and known AABB-only false-positive baseline tags.
- [ ] Build `Invoke-LayoutOracle.ps1` that parses `06_readback_audit.log` refnos, calls `GET /api/v1/rule-check/run`, `GET /api/v1/rule-check/bran/run`, and `GET /api/v1/rule-check/attrs/run`, and emits a deterministic pass/fail matrix plus a seeded mutation self-check (`-VerifyOracleControls`).
- [ ] Record the pre-refinement AABB baseline report in `tests/fixtures/rule-check/layout-24-baseline.json` separating true detections from AABB false positives.

**You see.**

- [ ] `Invoke-LayoutRuleSuite.ps1 -ResetSandbox` finishes with all 7 steps `PASS`, `db250193` and `db250132` `sesno` incremented cleanly, and `0` baseline fingerprint diffs.
- [ ] `Invoke-LayoutOracle.ps1` outputs a machine-readable JSON matrix listing every layout rule's `must_trigger` hit rate, `must_pass` false-positive count, and baseline diff.
- [ ] Running `Invoke-LayoutOracle.ps1 -VerifyOracleControls` detects seeded missing-trigger, false-positive, and missing-input faults with non-zero exit code.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Run `pwsh -NoProfile -File scripts/e3d/rule_check_layout_suite/Invoke-LayoutRuleSuite.ps1 -CheckOnly` and verify exit code `0` with all 7 PML macros passing static discipline checks.
- [ ] Run `pwsh -NoProfile -File scripts/e3d/rule_check_layout_suite/Invoke-LayoutOracle.ps1 -VerifyOracleControls` against canned fixture JSON and verify every seeded mismatch is caught.
- [ ] Run `cargo test --lib fast_model::rule_check` and verify all 94 existing unit tests stay green.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run `Invoke-LayoutRuleSuite.ps1 -CheckOnly` and `GET /api/v1/rule-check/rules` at trunk and head. Trunk lacks the layout oracle, so record that fact and gate all 24 layout catalog rows plus the generated sandbox model health. Save `layout-lane1-regression.png`. Pass when catalog count equals 82 spatial rules and oracle report is emitted.
- [ ] Lane 2. Run `Invoke-LayoutRuleSuite.ps1 -ResetSandbox` on an isolated copy and verify zero edits to the baseline E3D directory. Save `layout-lane2-sandbox-build.png`. Pass when all 7 PML macros print `-DONE` and baseline fingerprint diff equals 0.
- [ ] Lane 3. Ingest the generated sandbox DB into isolated SurrealDB and run model generation. Save `layout-lane3-ingest.png`. Pass when `/health` reports `spatial_tree.state == "Ready"` and `06_readback_audit` refnos exist in `pe`.
- [ ] Lane 4. Execute `Invoke-LayoutOracle.ps1` on Group A spatial clearance rules (`layout-001` through `layout-008`, `layout-019`). Save `layout-lane4-group-a.png`. Pass when every `must_trigger` pair is classified and baseline false positives are enumerated in JSON.
- [ ] Lane 5. Execute `Invoke-LayoutOracle.ps1` on Group B instrument root-valve and boss rules (`03_group_b_inst.mac`). Save `layout-lane5-group-b.png`. Pass when all `must_trigger` and `must_pass` cases produce deterministic outcomes.
- [ ] Lane 6. Execute `Invoke-LayoutOracle.ps1` on Group C BRAN topology rules (`04_group_c_bran.mac`) via `/api/v1/rule-check/bran/run`. Save `layout-lane6-group-c.png`. Pass when weld gap, bend straight-run, and ATTA pad rules match expected verdicts.
- [ ] Lane 7. Execute `Invoke-LayoutOracle.ps1` on Group D walkway and pipe attribute rules (`05_group_d_path_attr.mac`) via `/api/v1/rule-check/attrs/run`. Save `layout-lane7-group-d.png`. Pass when PATH width/height, hydrogen pipe, and CL6000 olet cases match expected verdicts.
- [ ] Lane 8. Run `Invoke-LayoutOracle.ps1` twice consecutively without modifying the sandbox and diff outputs. Save `layout-lane8-idempotent.png`. Pass when the two JSON reports are byte-identical excluding `elapsed_ms`.
- [ ] Lane 9. Point `Invoke-LayoutOracle.ps1` at a missing refno map to test refusal on incomplete input. Save `layout-lane9-missing-input.png`. Pass when the oracle exits non-zero and prints `inconclusive` rather than `pass`.
- [ ] Lane 10. Render the baseline summary HTML report from `layout-24-baseline.json` in headless Chrome. Save `layout-lane10-baseline-report.png`. Pass when all 24 layout rule rows render with non-zero counts and no console errors.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. End-to-end runtime of `Invoke-LayoutOracle.ps1` over the 24 layout rules on the sandbox model, plus `/api/v1/rule-check/run` `elapsed_ms`.
- [ ] Probe. Run `Invoke-LayoutOracle.ps1` 3 times interleaved against trunk `/api/v1/rule-check/run` and head `/api/v1/rule-check/run` on the same sandbox SurrealDB instance.
- [ ] Baseline. Record trunk median `elapsed_ms` for `/api/v1/rule-check/run` on the layout sandbox first.
- [ ] Rule. Fail if head `/api/v1/rule-check/run` median regresses by more than 5 percent over trunk or if full `Invoke-LayoutOracle.ps1` exceeds 60 seconds.

**Review gate.** None. `rc-01-layout-oracle` is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Independent `thermo-nuclear-review` verdict recorded.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under `playbooks/autopilot-stack.md` and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `rc-01-layout-oracle` to the stack for the operator to land bottom-up.

## Wire per-segment tube index and two-phase narrow-phase refinement (rc-02-segment-tubes-and-narrow-phase)

**Depends on.** `rc-01-layout-oracle`.

**Files.**

- [ ] Edit `src/fast_model/spatial_tube_index.rs`
- [ ] Edit `src/fast_model/surface_clearance.rs`
- [ ] Edit `src/fast_model/pipe_clearance.rs`
- [ ] Edit `src/fast_model/rule_check/mod.rs`
- [ ] Edit `src/web_service/handlers.rs`

**Build.**

- [ ] Extend `spatial_tube_index.rs` to index per-segment `tubi_relate` boxes (`TubeSegmentItem { bran, segment_key, aabb }`) reusing `spatial_tree_tubes.rs` / `tubi_relate` rows instead of collapsing each BRAN to one union AABB, and make `rule_check::run` read `spatial_tube_index::current()` rather than re-scanning SurrealDB per request.
- [ ] Upgrade `UNIT_MESHES` and `LEAF_MESHES` in `surface_clearance.rs` from whole-map `.clear()` on capacity to bounded LRU eviction (`lru` or segmented cache), and expose an internal `refine_pair` entrypoint supporting `TargetKind::Any` and accurate vertical `accuracy_class` reporting (distinguishing `"exact-surface"` from `"vertical-aabb"` fallback).
- [ ] Split `rule_check::evaluate` into two explicit stages. Stage 1 (`collect_coarse_candidates`) retains every failing broad-phase candidate per source item (sorted by ascending `d_aabb`) so a closer AABB decoy cannot mask a true surface violation, and flags `CmpOp` variants (`Lte`, `Range`, `Eq`, `OneOf`) that require margin-expanded probes.
- [ ] Implement async Stage 2 (`refine_candidates`) that routes pipe-to-pipe pairs (`TUBI` x `TUBI`) to `pipe_clearance::pipe_pair` (passing `source_insulation_mm` and `target_insulation_mm`) and all other pairs to `surface_clearance::surface_clearance` or `surface_clearance_vertical` (subtracting effective insulation thickness when `expand_by_insulation` is set), stopping per source item once `d_aabb >= best_exact`.
- [ ] Enrich `ViolationJson` with `accuracy_class`, `witness` (`source_point`, `target_point`, optional `normal`, `method`), and `penetration_mm`, and sort violations by worst `margin_mm` ascending before truncating at `MAX_VIOLATIONS_PER_RULE`.
- [ ] Update `tests/fixtures/rule-check/layout-24-baseline.json` with post-refinement verified accuracy numbers and assert false-positive elimination on bent-pipe and skewed-member layout cases.

**You see.**

- [ ] `GET /api/v1/rule-check/run` returns `accuracy_class` (`"exact-analytic"`, `"exact-surface"`, or `"approximate-aabb"` fallback with warning) and 3D `witness` coordinates on every spatial violation.
- [ ] Bent L-shaped and U-shaped pipe `must_pass` fixtures in `rule_check_layout_suite` drop from AABB false positives to 0 violations while all `must_trigger` fixtures stay detected.
- [ ] Worst penetrations and tightest clearance breaches appear first in `violations` even when `violation_total > 500`.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Add unit tests in `src/fast_model/rule_check/mod.rs` covering single-nearest AABB masking (decoy at `d_aabb=0, d_surface=300mm` plus true hit at `d_aabb=20mm, d_surface=20mm`), `Lte`/`Range` probe soundness, insulation subtraction under narrow-phase, and worst-margin truncation order. Run `cargo test --lib fast_model::rule_check`.
- [ ] Add LRU eviction and vertical fallback `accuracy_class` tests in `src/fast_model/surface_clearance.rs`. Run `cargo test --lib fast_model::surface_clearance`.
- [ ] Add per-segment tube index fold tests in `src/fast_model/spatial_tube_index.rs`. Run `cargo test --lib fast_model::spatial_tube_index`.
- [ ] Run `cargo test --lib fast_model::pipe_clearance`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run `Invoke-LayoutOracle.ps1` at trunk and head on the identical layout sandbox model. Save `narrow-lane1-regression.png`. Pass when head keeps 100 percent of trunk `must_trigger` hits and eliminates all AABB union-box false positives on `must_pass` cases.
- [ ] Lane 2. Query `layout-005` (pipe-to-pipe) on two crossing bent pipes whose BRAN union boxes overlap but physical cylinders clear by 120 mm. Save `narrow-lane2-bent-pipes.png`. Pass when `violation_total == 0` and no false violation is reported.
- [ ] Lane 3. Query `layout-005` on two crossing insulated pipes violating 50 mm outer-surface clearance. Save `narrow-lane3-insulated-hit.png`. Pass when `accuracy_class == "exact-analytic"`, `witness.source_point` and `witness.target_point` distance matches `measured_mm` within 1 mm, and insulation thickness is deducted.
- [ ] Lane 4. Query `layout-001` (pipe-to-wall/column) on a pipe near a wall with real `.mesh` files. Save `narrow-lane4-mesh-wall.png`. Pass when `accuracy_class == "exact-surface"` and `witness` includes wall face normal.
- [ ] Lane 5. Query `layout-004` (vertical clearance to ceiling) and verify Z-overlap collapse plus accurate `accuracy_class`. Save `narrow-lane5-vertical.png`. Pass when penetrating pipe reports `measured_mm == 0.0` with collapsed Z witness points.
- [ ] Lane 6. Test decoy masking on a fixture where a diagonal member has `d_aabb = 0` (exact 250 mm) and a second member has exact 30 mm clearance. Save `narrow-lane6-decoy-masking.png`. Pass when the 30 mm violation is reported and not masked by the diagonal decoy.
- [ ] Lane 7. Remove one `.mesh` file in the isolated copy and run `layout-001`. Save `narrow-lane7-missing-mesh-fallback.png`. Pass when the pair degrades gracefully to `"approximate-aabb"` with an explicit warning and never panics or drops the rule.
- [ ] Lane 8. Trigger more than 500 violations on a dense test fixture and inspect `violations[0]` and `violations[499]`. Save `narrow-lane8-margin-sort.png`. Pass when `violations` is monotonically non-decreasing in `margin_mm` and `truncated == true`.
- [ ] Lane 9. Run 2000 distinct refined pairs sequentially and inspect `surface_clearance::cache_sizes()` diagnostics. Save `narrow-lane9-lru-cache.png`. Pass when `LEAF_MESHES` stays bounded at cap with zero whole-map wipes.
- [ ] Lane 10. Query `GET /api/v1/rule-check/run?rules=layout-001` twice after startup and inspect SurrealDB query logs. Save `narrow-lane10-tube-cache-hit.png`. Pass when the second run serves from `spatial_tube_index::current()` with zero full `tubi_relate` table scans.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Wall-clock `elapsed_ms` for `GET /api/v1/rule-check/run` across all 82 spatial rules on the layout sandbox, plus per-pair narrow-phase p95 latency and `LEAF_MESHES` cache hit ratio.
- [ ] Probe. Run 5 interleaved iterations of `GET /api/v1/rule-check/run` against trunk and head after one warmup iteration on the same sandbox dataset.
- [ ] Baseline. Record trunk median `elapsed_ms` (AABB-only) and trunk false-positive count on the layout sandbox first.
- [ ] Rule. Fail if narrow-phase added latency exceeds 15 ms p95 per refined candidate pair, if `LEAF_MESHES` hit ratio on warm repeat runs is below 90 percent, or if total sandbox `elapsed_ms` exceeds 15 seconds.

**Review gate.** None. `rc-02-segment-tubes-and-narrow-phase` is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Independent `thermo-nuclear-review` verdict recorded.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under `playbooks/autopilot-stack.md` and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `rc-02-segment-tubes-and-narrow-phase` to the stack for the operator to land bottom-up.

## Add unified CheckRun orchestration, batch BRAN, and IDS readiness pre-check (rc-03-unified-checkrun-and-ids)

**Depends on.** `rc-02-segment-tubes-and-narrow-phase`.

**Files.**

- [ ] Create `rs_surreal/rule_check/rule_check_tables.surql`
- [ ] Create `src/fast_model/rule_check/orchestrator.rs`
- [ ] Create `src/fast_model/rule_check/readiness.rs`
- [ ] Create `src/fast_model/rule_check/store.rs`
- [ ] Edit `src/fast_model/rule_check/mod.rs`
- [ ] Edit `src/fast_model/rule_check/bran_rules.rs`
- [ ] Edit `src/data_interface/tree_idx.rs`
- [ ] Edit `src/web_service/mod.rs`
- [ ] Edit `src/web_service/handlers.rs`

**Build.**

- [ ] Define SurrealDB SCHEMALESS tables (`rule_check_run`, `rule_check_rule_summary`, `rule_check_finding`) in `rs_surreal/rule_check/rule_check_tables.surql` using `DEFINE TABLE IF NOT EXISTS` and `DEFINE INDEX IF NOT EXISTS`, obeying SurrealDB 2.1.4 fork rules (subquery before `ORDER BY ... LIMIT ... START`, no indexed `count() GROUP ALL` with unindexed `AND` predicates, guard `NONE` before `type::string`).
- [ ] Expose `pub(crate)` batch BRAN enumeration over `SITE`/`ZONE` roots via `tree_idx::multi_filter_deep_children_on(..., &["BRAN"])` and over whole `dbnum` via `pe_dbnum_noun`, then add bounded concurrent `bran_rules::run_batch` so all 19 BRAN rules execute across a project scope instead of one `refno`.
- [ ] Implement `readiness.rs` (IDS Model Readiness Pre-Check) classifying every rule execution into a typed enum `RuleExecutionStatus { Passed, Failed, Uncheckable, Degraded }` with structured `SkippedStats { missing_attr, missing_mesh, missing_room, tree_not_ready }`, eliminating silent 0-violation false passes.
- [ ] Implement `orchestrator.rs` managing a unified async `CheckRun` state machine (`Queued -> Preparing -> Running -> Completed | Failed | Cancelled`) registered with `TaskRegistry`, snapshotting `(dbnum, applied_sesno, model_sesno)` from `DbnumState::list_registered()` and rejecting or flagging `dbnum_write_state.status == 'writing'`.
- [ ] Expose `POST /api/v1/rule-check/runs`, `GET /api/v1/rule-check/runs/{run_id}`, `GET /api/v1/rule-check/runs/{run_id}/findings` (paginated by discipline, rule, status, and severity), and `POST /api/v1/rule-check/runs/{run_id}/cancel` in `src/web_service/{mod.rs,handlers.rs}`, keeping existing 10 legacy GET endpoints intact as thin wrappers during migration.

**You see.**

- [ ] `POST /api/v1/rule-check/runs` with a `scope` (`project`, `dbnum`, or `site_refnos`) returns HTTP 202 with `run_id`, and `GET /api/v1/rule-check/runs/{run_id}` progresses cleanly to `Completed` with all 4 engines (143 rules) summarized in one response.
- [ ] Every persisted `rule_check_run` record contains exact `model_version` (`dbnum`, `applied_sesno`, `model_sesno`) and `rule_pack_version`.
- [ ] Deleting `INSU` attributes or running without rooms marks affected rules `Uncheckable` with exact `skipped_stats` counts instead of reporting `Passed`.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Add unit tests in `src/fast_model/rule_check/readiness.rs` verifying `Passed`, `Failed`, `Uncheckable`, and `Degraded` transitions on missing attributes, missing rooms, and unready spatial trees. Run `cargo test --lib fast_model::rule_check::readiness`.
- [ ] Add state-machine and cancellation unit tests in `src/fast_model/rule_check/orchestrator.rs`. Run `cargo test --lib fast_model::rule_check::orchestrator`.
- [ ] Add SurrealDB `mem://` persistence and pagination tests in `src/fast_model/rule_check/store.rs` (including the SurrealDB 2.1.4 inner-subquery pagination test). Run `cargo test --lib fast_model::rule_check::store`.
- [ ] Run `cargo test --lib data_interface::tree_idx`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run the 4 legacy `/api/v1/rule-check/*` endpoints on trunk and head, plus `POST /api/v1/rule-check/runs` on head (recording trunk lacks unified runs). Save `run-lane1-regression.png`. Pass when legacy endpoints return identical violations and unified run matches their union.
- [ ] Lane 2. Submit `POST /api/v1/rule-check/runs` scoped to `/RC-LAYOUT-A-SPACE` and poll until `Completed`. Save `run-lane2-site-scope.png`. Pass when `rules_run` covers spatial, BRAN, room, and attr engines and findings match `Invoke-LayoutOracle.ps1`.
- [ ] Lane 3. Submit a batch BRAN run over all BRANs in `db250132` without passing a single BRAN `refno`. Save `run-lane3-batch-bran.png`. Pass when all created layout BRANs are enumerated via `tree_idx` and evaluated concurrently.
- [ ] Lane 4. Restart the `aios-database` server after a `Completed` run and call `GET /api/v1/rule-check/runs/{run_id}/findings`. Save `run-lane4-persistence.png`. Pass when findings, `model_version`, and summaries survive process restart intact.
- [ ] Lane 5. Paginate `/findings?page=1&page_size=10` and `page=2` sorted by worst `margin_mm`. Save `run-lane5-pagination.png`. Pass when pages have zero overlap, deterministic tiebreak by `id`, and exact total count.
- [ ] Lane 6. Run against a site stripped of `INSU` and `:Firezone` attributes. Save `run-lane6-ids-uncheckable.png`. Pass when insulation and firezone rules report `status == "uncheckable"` with `skipped_stats.missing_attr > 0`.
- [ ] Lane 7. Run against an instance with no rooms built. Save `run-lane7-missing-rooms.png`. Pass when room rules report `status == "uncheckable"` while spatial and BRAN rules complete normally.
- [ ] Lane 8. Submit a full-project run and immediately call `POST /api/v1/rule-check/runs/{run_id}/cancel`. Save `run-lane8-cancel.png`. Pass when status transitions to `Cancelled` within 2 seconds and no orphan blocking tasks remain.
- [ ] Lane 9. Simulate an active `dbnum_write_state.status == "writing"` row and trigger a run. Save `run-lane9-write-guard.png`. Pass when the run flags `Degraded` with the writing `dbnum` named in `warnings` rather than silently mixing watermarks.
- [ ] Lane 10. Submit two concurrent `POST /api/v1/rule-check/runs` requests on disjoint scopes. Save `run-lane10-concurrency.png`. Pass when both complete without lock-order deadlock or cross-run finding leakage.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. End-to-end duration of `POST /api/v1/rule-check/runs` covering all 143 rules on the layout sandbox, plus `GET /runs/{run_id}/findings?page=1&page_size=50` p95 latency.
- [ ] Probe. Run 5 interleaved full runs comparing sequential legacy 4-endpoint execution on trunk against unified `POST /api/v1/rule-check/runs` on head, and measure 20 paginated finding reads.
- [ ] Baseline. Record trunk total time across the 4 legacy GET calls on the sandbox dataset first.
- [ ] Rule. Fail if unified `CheckRun` is slower than 1.15x trunk 4-endpoint sum, if SurrealDB finding persistence adds more than 1.5 seconds for 5,000 findings, or if paginated `GET /findings` p95 exceeds 150 ms.

**Review gate.** None. `rc-03-unified-checkrun-and-ids` is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Independent `thermo-nuclear-review` verdict recorded.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under `playbooks/autopilot-stack.md` and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `rc-03-unified-checkrun-and-ids` to the stack for the operator to land bottom-up.

## Build E3D golden suites for the remaining four disciplines (rc-04-four-disciplines-oracles)

**Depends on.** `rc-03-unified-checkrun-and-ids`.

**Files.**

- [ ] Create `scripts/e3d/rule_check_inst_suite/Invoke-InstRuleSuite.ps1`
- [ ] Create `scripts/e3d/rule_check_inst_suite/expected-cases.json`
- [ ] Create `scripts/e3d/rule_check_elec_suite/Invoke-ElecRuleSuite.ps1`
- [ ] Create `scripts/e3d/rule_check_elec_suite/expected-cases.json`
- [ ] Create `scripts/e3d/rule_check_hvac_suite/Invoke-HvacRuleSuite.ps1`
- [ ] Create `scripts/e3d/rule_check_hvac_suite/expected-cases.json`
- [ ] Create `scripts/e3d/rule_check_hyd_suite/Invoke-HydRuleSuite.ps1`
- [ ] Create `scripts/e3d/rule_check_hyd_suite/expected-cases.json`
- [ ] Create `scripts/e3d/Invoke-AllRuleOracles.ps1`
- [ ] Create `tests/fixtures/rule-check/all-143-coverage-matrix.json`

**Build.**

- [ ] Author isolated E3D PML fixture macros and `expected-cases.json` for Instrumentation (30 rules covering `InstrumentDevice`, `InstrumentTubing`, `HighEnergyPipe`, `PairExclusion`, and `ITUB` insulation).
- [ ] Author isolated E3D PML fixture macros and `expected-cases.json` for Electrical (55 rules covering cable-tray voltage layers `MV/LV/C/M`, switchgear cabinet row clustering, battery room aisles, exit spacing, and `:Firezone` safety trains).
- [ ] Author isolated E3D PML fixture macros and `expected-cases.json` for HVAC (20 rules) and Hydraulic (14 rules covering sprinkler wall/slab clearance, bend straight runs, and ATTA weld gaps).
- [ ] Build `Invoke-AllRuleOracles.ps1` calling unified `POST /api/v1/rule-check/runs` across all 5 suites and writing `tests/fixtures/rule-check/all-143-coverage-matrix.json` verifying every one of the 143 rule IDs has at least one `must_trigger` and one `must_pass` real-model case.

**You see.**

- [ ] `Invoke-AllRuleOracles.ps1 -CheckOnly` passes static PML discipline checks across all 5 suites.
- [ ] `all-143-coverage-matrix.json` reports `143 / 143` rules verified with `0` uncovered rule IDs, `0` false negatives, and any real-model defects filed as concrete bugs before closing the PR.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Run `pwsh -NoProfile -File scripts/e3d/Invoke-AllRuleOracles.ps1 -CheckOnly` and verify all 5 suites pass static macro and JSON schema validation.
- [ ] Run `pwsh -NoProfile -File scripts/e3d/Invoke-AllRuleOracles.ps1 -VerifyOracleControls` and verify seeded mismatches fail cleanly.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run `Invoke-LayoutOracle.ps1` on trunk and head, and record that trunk lacks the 4 new discipline suites while gating `Invoke-AllRuleOracles.ps1` on head. Save `four-lane1-regression.png`. Pass when layout results match and coverage reaches 143/143.
- [ ] Lane 2. Run `Invoke-InstRuleSuite.ps1 -ResetSandbox` and verify all 30 instrumentation rules (`must_trigger` and `must_pass`). Save `four-lane2-inst.png`. Pass when 30/30 instrumentation rules pass oracle assertions.
- [ ] Lane 3. Run `Invoke-ElecRuleSuite.ps1 -ResetSandbox` on electrical spatial and tray-stacking rules. Save `four-lane3-elec-tray.png`. Pass when MV/LV/C/M tray clearance and layer sequence rules match expected verdicts.
- [ ] Lane 4. Run `Invoke-ElecRuleSuite.ps1` on room semantics rules (face-to-face, back-to-back, single-row, multi-row cabinet aisles, and exit counts). Save `four-lane4-elec-rooms.png`. Pass when all 21 room rules match expected verdicts.
- [ ] Lane 5. Run `Invoke-ElecRuleSuite.ps1` on `:Firezone` and CNPE naming rules. Save `four-lane5-elec-firezone.png`. Pass when diffuse/local firezone highlights and naming checks match expected verdicts.
- [ ] Lane 6. Run `Invoke-HvacRuleSuite.ps1 -ResetSandbox` and verify all 20 HVAC rules. Save `four-lane6-hvac.png`. Pass when 20/20 HVAC rules pass oracle assertions.
- [ ] Lane 7. Run `Invoke-HydRuleSuite.ps1 -ResetSandbox` and verify all 14 hydraulic rules. Save `four-lane7-hyd.png`. Pass when 14/14 hydraulic rules pass oracle assertions.
- [ ] Lane 8. Inspect original E3D baseline directory fingerprints after running all 4 new suites. Save `four-lane8-baseline-untouched.png`. Pass when baseline file diff count equals 0.
- [ ] Lane 9. Verify `all-143-coverage-matrix.json` against `GET /api/v1/rule-check/rules`, `/bran/rules`, `/rooms/rules`, and `/attrs/rules`. Save `four-lane9-catalog-parity.png`. Pass when the rule ID sets are identical with zero gaps or extras.
- [ ] Lane 10. Render the 143-rule coverage report in headless Chrome. Save `four-lane10-matrix-ui.png`. Pass when all 5 discipline summary cards show 100 percent positive and negative oracle coverage.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Total execution time of `Invoke-AllRuleOracles.ps1` (HTTP evaluation phase excluding E3D sandbox copy) and peak RSS memory of `aios-database` across all 143 rules.
- [ ] Probe. Run 3 consecutive HTTP oracle passes over the populated 5-discipline sandbox against `POST /api/v1/rule-check/runs` and record wall clock and peak RSS.
- [ ] Baseline. Record `rc-03` single-discipline layout run time and baseline idle RSS first.
- [ ] Rule. Fail if 5-discipline full 143-rule HTTP evaluation exceeds 45 seconds or if process RSS grows by more than 512 MB across repeated runs (leak check).

**Review gate.** None. `rc-04-four-disciplines-oracles` is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Independent `thermo-nuclear-review` verdict recorded.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under `playbooks/autopilot-stack.md` and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `rc-04-four-disciplines-oracles` to the stack for the operator to land bottom-up.

## Externalize versioned rule packs and deploy-dash management UI (rc-05-external-rule-pack)

**Depends on.** `rc-03-unified-checkrun-and-ids`.

**Files.**

- [ ] Create `src/fast_model/rule_check/pack.rs`
- [ ] Edit `rs_surreal/rule_check/rule_check_tables.surql`
- [ ] Edit `src/fast_model/rule_check/{mod.rs,bran_rules.rs,room_rules.rs,attr_rules.rs,orchestrator.rs}`
- [ ] Edit `src/web_service/{mod.rs,handlers.rs}`
- [ ] Edit `tools/deploy-dash/deploy-dash-proto/src/lib.rs`
- [ ] Create `tools/deploy-dash/deploy-dash-proto/src/rule_packs.rs`
- [ ] Create `tools/deploy-dash/deploy-agent/src/rule_packs.rs`
- [ ] Edit `tools/deploy-dash/deploy-agent/src/server.rs`
- [ ] Create `tools/deploy-dash/web-vue/src/stores/rulePacksStore.ts`
- [ ] Create `tools/deploy-dash/web-vue/src/views/rule-packs/RulePacksView.vue`
- [ ] Edit `tools/deploy-dash/web-vue/src/App.vue`
- [ ] Create `tools/deploy-dash/tests/walk-rule-packs.json`

**Build.**

- [ ] Define `RulePackBundle` in `src/fast_model/rule_check/pack.rs` combining per-rule `enabled` toggles, spatial `threshold_mm` overrides, `BranRuleConfig`, `RoomRuleConfig`, `AttrRuleConfig`, `revision: u64`, and canonical SHA-256 `checksum_sha256` (matching the `meta_rules.rs` revision and checksum pattern).
- [ ] Persist `rule_pack`, `rule_pack_revision`, and `site_rule_pack_binding` in SurrealDB with optimistic `expected_revision` CAS returning HTTP `409 revision_conflict` on stale writes, plus atomic rollback to any historical revision.
- [ ] Wire `orchestrator.rs` and all 4 rule engines to resolve the active `RulePackBundle` at run start instead of hardcoding `::default()` and compile-time `threshold_mm`, stamping `(rule_pack_id, revision, checksum_sha256)` on every `rule_check_run`.
- [ ] Expose `/api/v1/rule-check/packs` CRUD, `/packs/{id}/revisions`, `/packs/{id}/rollback`, and `/packs/bind` in `gen-model`, forward them through `deploy-agent`, and add the **规则校验包** management view in `tools/deploy-dash/web-vue` with preview/apply diff and revision drawer.

**You see.**

- [ ] Updating `layout-001` threshold from `100 mm` to `150 mm` in `deploy-dash` increments `revision`, recomputes `checksum_sha256`, and immediately changes the next `CheckRun` verdict without recompiling Rust.
- [ ] Concurrent edits with a stale `expected_revision` return HTTP `409` with `{ "error": "revision_conflict" }` and show a reload prompt in `RulePacksView.vue`.
- [ ] Rolling back a pack restores the exact prior `checksum_sha256` and threshold behavior.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Add `RulePackBundle` validation, threshold override, CAS conflict, and rollback unit tests in `src/fast_model/rule_check/pack.rs`. Run `cargo test --lib fast_model::rule_check::pack`.
- [ ] Add `deploy-agent` proxy and mock CAS tests in `tools/deploy-dash/deploy-agent/src/rule_packs.rs`. Run `RUSTUP_TOOLCHAIN=stable cargo test -p deploy-agent --manifest-path d:\work\plant-code\old\gen-model\tools\deploy-dash\Cargo.toml rule_packs` from outside the `gen-model` directory.
- [ ] Add Vitest store tests in `tools/deploy-dash/web-vue/tests/stores/rulePacksStore.test.ts` and run `npm run check` inside `tools/deploy-dash/web-vue`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Walk `tools/deploy-dash/tests/walk-meta-rules.json` at trunk and head, and record that trunk lacks `RulePacksView.vue` while gating `walk-rule-packs.json` on head. Save `pack-lane1-regression.png`. Pass when existing `meta-rules` view is unchanged and new rule-pack view loads cleanly.
- [ ] Lane 2. Create a custom rule pack cloned from built-in defaults via `RulePacksView.vue`. Save `pack-lane2-create.png`. Pass when the new pack appears with `revision == 1` and a valid 64-hex `checksum_sha256`.
- [ ] Lane 3. Edit `layout-001` threshold to `250 mm` and bind the pack to the active site, then run `POST /api/v1/rule-check/runs`. Save `pack-lane3-threshold-override.png`. Pass when the `200 mm` layout fixture now triggers `layout-001` and run metadata records `revision == 2`.
- [ ] Lane 4. Disable `layout-005` in the bound pack and re-run. Save `pack-lane4-disable-rule.png`. Pass when `layout-005` is excluded from executed rules without affecting other rules.
- [ ] Lane 5. Update `BranRuleConfig` bend straight-run table entry and verify `hyd-007` reflects the override on a live BRAN run. Save `pack-lane5-bran-table.png`. Pass when `hyd-007` threshold matches the updated table value.
- [ ] Lane 6. Update `AttrRuleConfig` CNPE naming pattern and verify `elec-026` applies the custom rule. Save `pack-lane6-attr-table.png`. Pass when `elec-026` verdicts reflect the edited naming pattern.
- [ ] Lane 7. Send two concurrent PUT updates with the same `expected_revision`. Save `pack-lane7-cas-conflict.png`. Pass when the second write returns HTTP `409` `revision_conflict` and UI displays the conflict banner.
- [ ] Lane 8. Trigger rollback to `revision == 1` from the revision drawer. Save `pack-lane8-rollback.png`. Pass when `revision` advances to `3` with `checksum_sha256` equal to revision 1 and `layout-001` threshold returns to `100 mm`.
- [ ] Lane 9. Submit invalid JSON (negative threshold or NaN) to the pack API. Save `pack-lane9-invalid-input.png`. Pass when the boundary rejects the payload with HTTP `400` and leaves persisted revision untouched.
- [ ] Lane 10. Restart `aios-database` and `deploy-dash-agent` and reload `RulePacksView.vue`. Save `pack-lane10-restart-persist.png`. Pass when the bound pack, revision history, and checksum persist identically.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Pack resolution latency at `CheckRun` start and `GET /v1/rule-packs` response time in `deploy-agent`.
- [ ] Probe. Run 50 interleaved `GET /api/v1/rule-check/packs` and `CheckRun` pack-resolution probes on head and compare against trunk `CheckRun` startup overhead.
- [ ] Baseline. Record `rc-03` `CheckRun` preparation latency before pack loading first.
- [ ] Rule. Fail if bound pack lookup adds more than 10 ms to `CheckRun` startup or if `GET /v1/rule-packs` p95 exceeds 50 ms.

**Review gate.** The operator reviews before merge.

- [ ] Copy lane 2, lane 3, lane 7, and lane 8 screenshots into `output/review-media/rc-05-external-rule-pack-review-<slug>.png`.
- [ ] Record a 30 to 60 second video of editing a threshold, triggering a `CheckRun` verdict flip, and rolling back via the revision drawer in a lane worktree. Save it as `output/review-media/rc-05-external-rule-pack-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's click.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Independent `thermo-nuclear-review` verdict recorded.
- [ ] Operator review gate approved.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under `playbooks/autopilot-stack.md` and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `rc-05-external-rule-pack` to the stack for the operator to land bottom-up.

## Implement partial fingerprints, baseline diff, and incremental recomputation (rc-06-fingerprint-diff-and-incremental)

**Depends on.** `rc-03-unified-checkrun-and-ids`.

**Files.**

- [ ] Create `src/fast_model/rule_check/fingerprint.rs`
- [ ] Create `src/fast_model/rule_check/diff.rs`
- [ ] Create `src/fast_model/rule_check/incremental.rs`
- [ ] Edit `src/fast_model/rule_check/{mod.rs,bran_rules.rs,room_rules.rs,attr_rules.rs,orchestrator.rs,store.rs}`
- [ ] Edit `src/data_interface/increment_pipeline.rs`
- [ ] Edit `src/web_service/{mod.rs,handlers.rs}`

**Build.**

- [ ] Implement canonical `partial_fingerprint` in `fingerprint.rs` across all 4 engines (`SHA-256` over `rule_id`, canonicalized sorted element refno pair or primary refno, topological slot or room ID, and geometry context hash `geom_hash` for staleness detection).
- [ ] Implement SARIF-style `BaselineState { New, Unchanged, Absent }` comparison in `diff.rs` and expose `GET /api/v1/rule-check/runs/{run_id}/diff?baseline_run_id=<id>` plus `?baseline_state=new` filtering on `/findings`.
- [ ] Implement `incremental.rs` consuming `IncrResult::all_changed_refnos()` and `ModelUpdatePlan` dirty roots. Compute the dirty spatial cone by expanding each changed element's old and new AABB by the max rule probe radius, map affected BRANs and rooms, re-evaluate only the dirty slice, and merge cleanly onto the parent `CheckRun` snapshot while honoring lock order `DATA_COMMIT_SERIAL -> SPATIAL_STATE_SERIAL -> GLOBAL_AABB_TREE`.
- [ ] Add a built-in parity verification flag `POST /api/v1/rule-check/runs/{run_id}/verify-parity` that runs a full check on the same watermark and asserts exact fingerprint set equality with the incremental run.

**You see.**

- [ ] Every finding in all 4 engines carries a deterministic `fingerprint` and `geom_hash`.
- [ ] After moving one pipe in an E3D incremental session, `GET /runs/{new}/diff?baseline_run_id={old}` tags only the newly violated pair as `new`, the fixed pair as `absent`, and all untouched violations as `unchanged`.
- [ ] Incremental recomputation matches a full-scope recomputation 100 percent on fingerprint set and `measured_mm` while running in a fraction of the time.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Add symmetry and stability unit tests in `src/fast_model/rule_check/fingerprint.rs` (verifying `(a, b)` and `(b, a)` produce identical fingerprints for symmetric rules, and unrelated element moves do not perturb fingerprints). Run `cargo test --lib fast_model::rule_check::fingerprint`.
- [ ] Add `New` / `Unchanged` / `Absent` set-algebra tests in `src/fast_model/rule_check/diff.rs`. Run `cargo test --lib fast_model::rule_check::diff`.
- [ ] Add dirty-cone expansion, deleted-element cleanup, and cross-DB neighbor invalidation tests in `src/fast_model/rule_check/incremental.rs`. Run `cargo test --lib fast_model::rule_check::incremental`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Run full `CheckRun` at trunk (`rc-03`) and head on the layout sandbox, and record that trunk lacks diff and incremental endpoints while gating parity on head. Save `incr-lane1-regression.png`. Pass when full-run finding counts and values match trunk.
- [ ] Lane 2. Run baseline `CheckRun`, move one `PASS` pipe into a `FAIL` clearance position via E3D incremental session, run incremental `CheckRun`, and call `/diff`. Save `incr-lane2-move-new.png`. Pass when the moved pipe yields exactly 1 `new` finding and all other findings are `unchanged`.
- [ ] Lane 3. Move that pipe back to `PASS` via E3D incremental session and run incremental `CheckRun` plus `/diff`. Save `incr-lane3-move-fixed.png`. Pass when the previous violation is tagged `absent` and total active violations return to baseline.
- [ ] Lane 4. Delete a violating pipe in E3D and run incremental `CheckRun`. Save `incr-lane4-delete-cleanup.png`. Pass when every finding referencing the deleted refno disappears (`absent`) with zero stale ghost findings.
- [ ] Lane 5. Modify a wall `WALL` (target side, not source side) near a pipe and run incremental `CheckRun`. Save `incr-lane5-target-moved.png`. Pass when the expanded dirty cone catches the affected neighboring pipe even though the pipe itself did not change.
- [ ] Lane 6. Modify a BRAN fitting affecting `hyd-007` straight-run length and run incremental `CheckRun`. Save `incr-lane6-bran-dirty.png`. Pass when only the dirty BRAN is re-evaluated and its `hyd-007` finding updates accurately.
- [ ] Lane 7. Modify a cabinet in an electrical room and run incremental `CheckRun`. Save `incr-lane7-room-dirty.png`. Pass when only that room is re-evaluated and corridor findings match full-run parity.
- [ ] Lane 8. Run `POST /api/v1/rule-check/runs/{run_id}/verify-parity` across lanes 2 through 7. Save `incr-lane8-full-parity.png`. Pass when `missing_in_incremental == 0` and `extra_in_incremental == 0`.
- [ ] Lane 9. Change the bound `RulePackBundle` revision between two runs and trigger an incremental run. Save `incr-lane9-pack-change-fallback.png`. Pass when the orchestrator detects `rule_pack_version` drift and automatically falls back to full recomputation with an explicit notice.
- [ ] Lane 10. Query `/findings?baseline_state=new` on a run with 1 new finding and 200 unchanged findings. Save `incr-lane10-filter-new.png`. Pass when the endpoint returns exactly the 1 new finding.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Wall-clock duration of incremental `CheckRun` after a 1-branch E3D edit versus full `CheckRun` on the same 5-discipline sandbox model.
- [ ] Probe. Execute 5 interleaved single-branch incremental runs and full runs on the populated sandbox dataset.
- [ ] Baseline. Record median full `CheckRun` duration on the 5-discipline sandbox first.
- [ ] Rule. Fail if a single-branch incremental `CheckRun` exceeds 20 percent of the full `CheckRun` median or exceeds 3 seconds absolute.

**Review gate.** None. `rc-06-fingerprint-diff-and-incremental` is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Independent `thermo-nuclear-review` verdict recorded.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under `playbooks/autopilot-stack.md` and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `rc-06-fingerprint-diff-and-incremental` to the stack for the operator to land bottom-up.

## Add Waiver DB lifecycle and review system BCF handoff (rc-07-waiver-db-and-review-handoff)

**Depends on.** `rc-05-external-rule-pack` and `rc-06-fingerprint-diff-and-incremental`.

**Files.**

- [ ] Create `src/fast_model/rule_check/waiver.rs`
- [ ] Edit `rs_surreal/rule_check/rule_check_tables.surql`
- [ ] Edit `src/fast_model/rule_check/{orchestrator.rs,store.rs}`
- [ ] Edit `src/web_service/review/integration.rs`
- [ ] Edit `src/web_service/review/mod.rs`
- [ ] Edit `src/web_service/{mod.rs,handlers.rs}`

**Build.**

- [ ] Define `WaiverRecord` and state machine `WaiverStatus { UnderReview, Accepted, Rejected, Stale }` in `waiver.rs`, keyed by `fingerprint`, storing `geom_hash`, `rule_pack_checksum`, `justification`, `created_by`, `approved_by`, and `expires_at`.
- [ ] Apply waivers automatically during `CheckRun` finalization. If a finding's `fingerprint` matches an `Accepted` waiver with identical `geom_hash`, mark the finding suppressed (`suppression_status == "accepted"`). If `geom_hash` changed (element moved or resized), automatically transition the waiver to `Stale` and resurface the finding as active.
- [ ] Expose `POST /api/v1/rule-check/waivers`, `PATCH /api/v1/rule-check/waivers/{id}` (approve/reject with audit trail), and `GET /api/v1/rule-check/waivers`.
- [ ] Replace the empty `pub struct RuleItem {}` placeholder in `src/web_service/review/integration.rs` with a typed BCF-aligned `RuleItem` carrying `fingerprint`, `rule_id`, `discipline`, `measured_mm`, `threshold_mm`, `accuracy_class`, `witness` (`source_point`, `target_point`, `normal`), recommended 3D camera viewpoint (`eye`, `target`, `up`), `highlight_refnos`, and `waiver_status`.
- [ ] Wire `RuleCheckSource` into `src/web_service/review/integration.rs` so `POST /api/review/aux-data` returns persisted active findings for `model_refnos` (updating `total` and `data.rules`) and add `POST /api/v1/rule-check/findings/{id}/create-review-issue` to hand off a violation into the review workflow.

**You see.**

- [ ] Approving a waiver hides the violation from active findings on subsequent runs while keeping it auditable under `include_suppressed=true`.
- [ ] Moving the waived element in E3D flips its waiver from `Accepted` to `Stale` and brings the finding back to active review automatically.
- [ ] `POST /api/review/aux-data` populates `data.rules` with concrete `RuleItem` payloads including 3D witness coordinates and camera viewpoints instead of returning empty `[]`.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Add waiver lifecycle and `geom_hash` staleness transition unit tests in `src/fast_model/rule_check/waiver.rs`. Run `cargo test --lib fast_model::rule_check::waiver`.
- [ ] Add `aux-data` `RuleItem` serialization and `RuleCheckSource` query tests in `src/web_service/review/integration.rs`. Run `cargo test --lib web_service::review`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on the configured `swarm workers` model at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Call `POST /api/review/aux-data` with valid `UCode`/`UKey` headers at trunk and head. Trunk returns empty `data.rules: []`, so record that fact and gate non-empty `RuleItem` payloads plus unchanged `collision` contract on head. Save `waiver-lane1-regression.png`. Pass when `collision` shape is untouched and `data.rules` returns live findings.
- [ ] Lane 2. Submit a waiver request for one layout violation and verify initial `UnderReview` status does not suppress the active finding. Save `waiver-lane2-under-review.png`. Pass when the finding remains active until approved.
- [ ] Lane 3. Approve the waiver via `PATCH /api/v1/rule-check/waivers/{id}` and re-run `CheckRun`. Save `waiver-lane3-accepted-suppress.png`. Pass when active findings exclude the waived fingerprint and `include_suppressed=true` displays it with `suppression_status == "accepted"`.
- [ ] Lane 4. Move the waived pipe in the E3D sandbox by 15 mm and run an incremental `CheckRun`. Save `waiver-lane4-stale-resurface.png`. Pass when the waiver automatically transitions to `Stale` and the violation resurfaces in active findings.
- [ ] Lane 5. Reject a waiver with a reason and confirm the finding stays active with rejection audit history preserved. Save `waiver-lane5-reject.png`. Pass when `status == "rejected"` and audit history lists operator and timestamp.
- [ ] Lane 6. Call `POST /api/review/aux-data` filtering by a violating pipe's `model_refnos`. Save `waiver-lane6-aux-data-hit.png`. Pass when `data.rules` contains the exact matching `RuleItem` with non-null `witness` and camera viewpoint.
- [ ] Lane 7. Call `POST /api/review/aux-data` for a suppressed (waived) refno. Save `waiver-lane7-aux-data-waived.png`. Pass when `data.rules` omits active-only waived items unless explicitly requested.
- [ ] Lane 8. Call `POST /api/v1/rule-check/findings/{id}/create-review-issue` and read back the created review record via review APIs. Save `waiver-lane8-create-issue.png`. Pass when the review record persists in SurrealDB with linked `fingerprint`, `highlight_refnos`, and 3D viewpoint.
- [ ] Lane 9. Verify `review_persistence() == Refused` (`StoreMode::Mem`) behavior when ephemeral store is disallowed. Save `waiver-lane9-durability-gate.png`. Pass when waiver writes and review issue creation fail with HTTP `503` instead of silently losing state in memory.
- [ ] Lane 10. Render the 3D witness camera viewpoint and `RuleItem` review card in the client view. Save `waiver-lane10-viewpoint-render.png`. Pass when camera frames both `witness.source_point` and `witness.target_point` with highlighted refnos visible.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Waiver lookup and auto-staleness evaluation time during `CheckRun` finalization, plus `POST /api/review/aux-data` p95 response latency.
- [ ] Probe. Seed 1,000 persisted waivers in SurrealDB, run 5 interleaved `CheckRun` passes and 50 `POST /api/review/aux-data` calls on trunk and head.
- [ ] Baseline. Record `rc-06` `CheckRun` finalization time and trunk `aux-data` latency first.
- [ ] Rule. Fail if 1,000-waiver matching adds more than 50 ms to `CheckRun` finalization or if `POST /api/review/aux-data` p95 exceeds 120 ms.

**Review gate.** The operator reviews before merge.

- [ ] Copy lane 3, lane 4, lane 8, and lane 10 screenshots into `output/review-media/rc-07-waiver-db-and-review-handoff-review-<slug>.png`.
- [ ] Record a 30 to 60 second video showing waiver approval, automatic `Stale` resurface after model movement, and one-click review issue creation with 3D witness focus. Save it as `output/review-media/rc-07-waiver-db-and-review-handoff-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's click.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Independent `thermo-nuclear-review` verdict recorded.
- [ ] Operator review gate approved.
- [ ] Bugbot triage done.
- [ ] Base and verdict are current under `playbooks/autopilot-stack.md` and the patch-id rule in `playbooks/shipping.md`.
- [ ] Root appends `rc-07-waiver-db-and-review-handoff` to the stack for the operator to land bottom-up.

## Close the program

- [ ] Every box above is checked with its evidence.
- [ ] All 7 PRs in the stack have clean independent `thermo-nuclear-review` verdicts and operator sign-off on review-gated PRs (`rc-05`, `rc-07`).
- [ ] Reply to the operator with the final stack report per `playbooks/autopilot-stack.md` and `skills/ketchup/SKILL.md`.

## Appendix A. Prototype evidence

本轮规划阶段在 `refactor` 分支当前工作区完成了以下静态与代码接缝验证（未修改业务代码）。

- **Layout PML 套件静态审查**。运行 `pwsh -NoProfile -File scripts/e3d/rule_check_layout_suite/Invoke-LayoutRuleSuite.ps1 -CheckOnly` 返回退出码 `0`，全部 7 支 PML 宏通过静态纪律审查（渲染目录 `.agent-tmp/e3d-rule-check-layout/runs/20261204-140446`）。
- **几何精算与管身索引实证**。代码核验确认 `src/fast_model/rule_check/mod.rs`（82 条规则）尚未调用 `surface_clearance.rs` 与 `pipe_clearance.rs`，`evaluate` 单最近候选筛选存在 AABB 遮挡真实违规的风险，`surface_clearance.rs` 的 `LEAF_MESHES`/`UNIT_MESHES` 满容后整表 `.clear()`。
- **数据水位与持久化接缝实证**。代码核验确认 `DbnumState` 区分 `applied_sesno` 与 `model_sesno`，`tree_idx` 已有 `multi_filter_deep_children_on` 但无整库直查 helper，`review` 模块仅使用 SurrealDB（`SUL_DB`），`review/integration.rs::RuleItem` 为空结构体。
- **尚待实证项**。`Invoke-LayoutRuleSuite.ps1 -ResetSandbox` 尚未在隔离 E3D 沙箱执行；Narrow-Phase 在全库真实模型上的端到端耗时与假阳性下降实测比例将在 `rc-01` 与 `rc-02` 实跑后补录。

## Appendix B. Alternatives rejected

- **继续停留在 AABB 粗筛并通过人工加白名单压制误报**。该路线无法消除拐弯管道并集盒与斜向构件造成的结构性误报，规则越多误报呈指数增长，且无法给出三维几何见证点，审图人员不会信任报告。
- **跳过真实 E3D 黄金模型、只补 Rust 内存 Stub 单测**。Stub 单测无法暴露 E3D 实库属性命名差异（如 `:YKSX`、`ISPE`、`INSU` 继承）、网格缺失与坐标系变换问题，已验证 94 个 Stub 单测并不能保证真模准确。
- **使用 SQLite 单独存储规则校核结果与豁免库**。本仓库 `rusqlite` 仅用于 `collab_relay`，审图模块（ADR-075）与模型元数据全部统一落在 SurrealDB。另起 SQLite 会割裂事务边界与部署备份，故统一采用 SurrealDB 表并遵守 2.1.4 分支查询约束。
- **将 7 个 PR 合并为 1 到 2 个巨型 PR 一次性重构**。巨型 PR 难以定位真模精度回归与性能退化来源，违反小步可验证原则。拆为 7 个 PR 后，每个 PR 都自带单测、10 通道实跑与性能门禁。

## Appendix C. Risks

- **无专用 `rule-check` 驱动技能（贯穿 `rc-01` 至 `rc-07`）**。当前 `.agents/skills/verify/SKILL.md` 仅覆盖 `deploy-dash` 与 `rs-server`。缓解方式是在 `rc-01` 与 `rc-04` 将 `Invoke-LayoutOracle.ps1` 及 `Invoke-AllRuleOracles.ps1` 固化为仓库级确定性驱动器，并在实跑后按需沉淀为项目 verify feature 文档。
- **E3D TTY 单会话串行锁瓶颈（`rc-01`、`rc-04`）**。`Invoke-LayoutRuleSuite.ps1` 依赖 `output/.e3d-session.lock` 串行执行，避免与增量套件并发抢占 E3D 进程。缓解方式是造模阶段串行生成一次沙箱库并复用快照，HTTP 校验阶段完全并行无锁。
- **精算网格缓存抖动与缺失 `.mesh` 文件（`rc-02`）**。若直接调用 `surface_clearance::run`，1,024 上限的整表 `.clear()` 会导致批量校核反复读盘建 BVH；缺失网格会报 `NoModelMesh`。缓解方式是在 `rc-02` 先升级 LRU 缓存，并对缺网格对显式降级为 `"approximate-aabb"` 加 warning。
- **SurrealDB 2.1.4 分支查询陷阱（`rc-03`、`rc-05`、`rc-07`）**。复合索引上 `ORDER BY ... LIMIT ... START` 会先截断后排序，索引 `count() GROUP ALL` 会丢弃非索引 `AND` 条件。缓解方式是在 `store.rs` 强制内层子查询过滤加 `id` 破平，并用 `mem://` 单测钉死分页正确性。
- **`deploy-dash` 独立工具链约束（`rc-05`）**。在 `gen-model` 目录下直接跑 `deploy-dash` Cargo 命令会继承 nightly `-Z threads=8` 配置报错。缓解方式是在 PR 门禁与 CI 中显式切换目录并设置 `RUSTUP_TOOLCHAIN=stable`。

## Appendix D. Links and reading list

- **修改前必读源码**。
  - `src/fast_model/rule_check/mod.rs`、`bran.rs`、`bran_rules.rs`、`room.rs`、`room_rules.rs`、`attr_rules.rs`
  - `src/fast_model/surface_clearance.rs`、`src/fast_model/pipe_clearance.rs`、`src/fast_model/spatial_tube_index.rs`、`src/fast_model/spatial_tree_tubes.rs`
  - `src/data_interface/tree_idx.rs`、`src/data_interface/dbnum_state.rs`、`src/data_interface/model_update_plan.rs`、`src/data_interface/increment_pipeline.rs`
  - `src/web_service/review/integration.rs`、`src/web_service/review/db.rs`、`tools/deploy-dash/deploy-agent/src/meta_rules.rs`
  - `scripts/e3d/rule_check_layout_suite/Invoke-LayoutRuleSuite.ps1`
- **架构评审与深度追问分配**。`rc-02-segment-tubes-and-narrow-phase`、`rc-03-unified-checkrun-and-ids`、`rc-06-fingerprint-diff-and-incremental` 在实现前运行 `skills/how/SKILL.md` 与 `skills/interrogate/SKILL.md` 对抗评审，重点核查两阶段剪枝完备性、脏锥体跨库失效边界与锁序安全。
- **决策轨迹**。执行阶段按 `skills/show-me-your-work/SKILL.md` 在 `.audit/rule-check-evolution.tsv` 维护每一步决策与验收证据记录。
