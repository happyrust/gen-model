# 测试覆盖差集：`core3d-partial-update-test-cases.md` 用例矩阵 vs `tests/increment_replay/`（2026-10-27）

> 口径：矩阵 = `docs/specs/core3d-partial-update-test-cases.md`（434 行，编号 C<层>-<序号>，规则 R1–R29 见 `core3d-partial-update-conformance.md`）；
> 代码 = `tests/increment_replay/`（harness `main.rs` 2732 行 + `cases/*.json` 8 条）。
> 「实测位置」一栏是对工作区 `src/`、`tests/` 的 `grep`（函数名精确匹配；`.scratch/` 镜像与备份不算），行号按 2026-10-27 的脏工作区；**2026-11-16 增补**：C2/C3/C4 缺口的 lib 落点已补（见 §1 各行），判定列已改。
> 两套编号互不引用：`tests/*.rs` 与 `cases/*.json` 里没有任何 `C<n>-<m>` 字样；矩阵里没有任何 `INC-*` 编号。

## 0. 结论数字

| 差集 | 口径 | 条数 |
|---|---|---|
| A 矩阵有、代码无 | 严格：只看 `tests/increment_replay/` | **26 / 26**（矩阵 26 条可测用例，回放目录一条都不承载；`cases/*.json:3` 的 `registry` 全是 `INC-*`） |
| A 矩阵有、代码无 | 实测：全仓找矩阵声明的落点函数 | ~~**11 条缺 + 1 条半缺**~~ **2026-11-16 补落后剩 1 条半缺**（C2-4：矩阵 ✅ 的旧落点文件已退役，新架构等价语义由 `batch_queue.rs` reinitialize 吞并测试覆盖，旧「九行五种」口径无对应物；**2026-11-24 增补**：C3-1/2/3/5 离线 mem 库 e2e 契约已落 `tests/increment_c3_and_room_e2e.rs`，真实 E3D live 录制仍归环境轨）。补落前原状：缺 C2-1 C2-2 C2-3 C2-4 C2-5 C3-1 C3-2 C3-3 C3-5 C4-1 C4-2、半缺 C3-4 取证篇 |
| B 代码有、矩阵无 | `tests/increment_replay/` 的用例与钉 | **9 条**（8 条回放用例 + 1 条运行目录源码钉） |

矩阵 26 条可测用例 = C0 ×3、C1 ×11（含 C1-3b）、C2 ×5、C3 ×5、C4 ×2；C4-3 是判断项不计。已落在 lib 测试里的 15 条（C0-1..3、C1-1..C1-10）+ **2026-11-16 新增 10 条 lib 落点与 1 篇取证文**（C2-1/2/3/5、C3-1/2/3/5、C4-1/2、C3-4 取证篇；C2-4 半落）在回放目录同样为「无」，只是不在「实测缺」里。

## 1. 差集 A：矩阵有、代码无

| 用例 | 覆盖规则 | 矩阵声明落点（`core3d-partial-update-test-cases.md`） | 实测位置 | `tests/increment_replay/` | 判定 |
|---|---|---|---|---|---|
| C0-1 | R0-1 | :76-86 `generation_root.rs::core_noun_granularity_snapshot_is_complete_and_self_consistent` | `src/data_interface/generation_root.rs:853` | 无 | lib 已落，回放无 |
| C0-2 | R0-1 | :88-99 `core_bits_are_queryable_and_unknown_nouns_stay_conservative` | `src/data_interface/generation_root.rs:979` | 无 | lib 已落，回放无 |
| C0-3 | R0-2 | :101-113 同 C0-1 + `is_primitive_ors_both_bits_and_keeps_them_separate` | `generation_root.rs:853`、`:1001` | 无 | lib 已落，回放无 |
| C1-1 | R9 R14 | :117-124 `significant_bit_resolves_to_itself_and_to_nearest_significant_owner` | `generation_root.rs:1625` | 无 | lib 已落，回放无 |
| C1-2 | R9 | :126-131 `delivery_unit_outranks_the_significant_bit` | `generation_root.rs:1658` | 无 | lib 已落，回放无 |
| C1-3 | R9 | :133-143 `unknown_noun_falls_back_to_the_hand_written_list` | `generation_root.rs:1688` | 无 | lib 已落，回放无 |
| C1-3b | R9 | :145-155 `the_significant_over_point_override_only_moves_aidtex`；`model_impact.rs::every_non_significant_point_container_is_skipped_as_a_generation_root`；`direct_enumeration_already_lists_aidtex_under_zone_as_exactly_one_root` | `generation_root.rs:1737`；`src/data_interface/model_impact.rs:1896`；`generation_root.rs:1779` | 无 | lib 已落，回放无 |
| C1-4 | R11 | :157-168 `core3d_reference.rs::c1_4_significant_member_walk_stops_at_non_significant_nodes` | `src/data_interface/core3d_reference.rs:455` | 无 | lib 已落，回放无 |
| C1-5 | R11 | :170-176 `c1_5_primitive_member_walk_covers_the_whole_subtree` | `core3d_reference.rs:473` | 无 | lib 已落，回放无 |
| C1-6 | R13 | :178-186 `c1_6_core_discards_elements_that_are_neither_significant_nor_primitive`；生产侧 `model_update_plan.rs::no_geometry_entry_gate_only_removes_model_work` | `core3d_reference.rs:708`；`src/data_interface/model_update_plan.rs:1300` | 无 | lib 已落，回放无 |
| C1-7 | R21 | :188-197 `c1_7_ancestor_delete_marks_every_qualifying_ancestor_to_the_top` | `core3d_reference.rs:495` | 无 | lib 已落，回放无 |
| C1-8 | R21 | :199-204 `c1_8_already_marked_ancestor_is_skipped_not_terminating` | `core3d_reference.rs:520` | 无 | lib 已落，回放无 |
| C1-9 | R17 R18 R19 | :206-216 `c1_9_is_pending_uses_a_different_rule_per_state` | `core3d_reference.rs:565` | 无 | lib 已落，回放无 |
| C1-10 | R20 | :218-224 `c1_10_dedup_key_normalises_non_primitives_to_their_significant_owner` | `core3d_reference.rs:627` | 无 | lib 已落，回放无 |
| **C2-1** | R2 | :228-234 `model_update_plan.rs::xgeometry_subtree_changes_produce_no_work_items` | **2026-11-16 已落** `model_update_plan.rs` tests：`xgeometry_subtree_changes_produce_no_work_items`（`XgeometryGateOverride` 开/关两侧断言，含「重建腿不在门内」明账与门外对照组）；近似物 `window_root_plan.rs:2814 xgeometry_observation_uses_the_correct_window_side` 仍只钉双端观察口径 | 无 | ~~缺~~ **lib 已落** |
| **C2-2** | R17–R20 | :236-242 `ancestor_regen_absorbs_descendant_work_items` | **2026-11-16 已落** `model_update_plan.rs` tests：`ancestor_regen_absorbs_descendant_work_items`（1×EQUI + 1000×NOZZ 同窗 → 恰一条 `RegenRoot(EQUI)`，`units` 也恰一） | 无 | ~~缺~~ **lib 已落** |
| **C2-3** | R19 R24 | :244-259 `delete_cleanup_rows_are_equivalent_with_or_without_the_descendant_item` | **2026-11-16 已落** `helper.rs` tests：`delete_cleanup_rows_are_equivalent_with_or_without_the_descendant_item`（两台 mem 库对拍 `[equi]` vs `[equi,nozz]`：六表最终行集合相等，sibling/nephew 不动；边表按端点对拍） | 无 | ~~缺~~ **lib 已落** |
| **C2-4** | R6 R29 | :261-276 **✅** `model_update_pending.rs::full_rebuild_drops_pending_incremental_work` + `model_rebuild.rs::stale_queue_is_discarded_before_the_rebuild_seeds_its_own_work` | `src/data_interface/model_update_pending.rs` **已不存在**（队列表随 ADR-071/072 退役：`src/data_interface/batch_scheduler.rs:67`、`src/lib.rs:2618`）；`stale_queue_…` 全仓无。**新架构等价语义已落**：`batch_queue.rs` `reinitialize_dominates_model_only_and_resets_the_model_floor`、`reinitialize_reaches_zero_promotes_queued_and_survives_running_coverage` + 2026-11-16 新增 `reinitialize_only_absorbs_its_own_dbnums_queued_work`（别的 dbnum 不动）；旧「九行五种去留」表口径无对应物 | 无 | **半落（语义迁移到 batch_queue，旧粒度无对应物）** |
| **C2-5** | R28 | :278-282 `regen_root_is_dropped_when_the_target_disappears` | **2026-11-16 已落** `increment_pipeline.rs` tests：`regen_root_is_dropped_when_the_target_disappears`（`reconcile_plan_with_live_set` 三处全管：`units.will_generate`、`work_items` 的 RegenRoot/Transform 条目、`design_refnos`；`DeleteCleanup` 幂等清理不受复核） | 无 | ~~缺~~ **lib 已落** |
| **C3-1** | R22 | :286-292 `tests/staged_regen_e2e.rs::absent_primitives_are_reclaimed_before_redraw` | **2026-11-16 同名 lib 测试已落** `model_db_adapter.rs` tests：`absent_primitives_are_reclaimed_before_redraw`（有回执重画后被删成员行清零）；反向对照由既有 `an_unreceipted_partial_projection_does_not_delete_nested_root_rows` 钉住。**2026-11-24 离线 mem 库 e2e 契约已落** `tests/increment_c3_and_room_e2e.rs`（`c3_1_receipted_redraw_reclaims_absent_primitive_and_unreceipted_partial_preserves_nested_root` + `c3_1_batched_persist_reclaims_stale_tube_and_element_without_touching_sibling_root`，覆盖回执回收/无回执保护/错配拒写/空投影清空/合块管身与兄弟根隔离）；真实 E3D live 录制仍归环境轨 | 无 | ~~缺~~ **lib + 离线 mem 库 e2e 已落（真实 E3D live 录制仍归环境轨）** |
| **C3-2** | R10 | :294-298 `member_of_changed_significant_leaves_exactly_one_row` | **2026-11-16 已落** `model_db_adapter.rs` tests：`member_of_changed_significant_leaves_exactly_one_row`（后代根先画、祖先根再画 → 该成员名下恰一行）；**2026-11-24 离线 mem 库 e2e 契约已落** `tests/increment_c3_and_room_e2e.rs`（`c3_2_descendant_then_ancestor_overlap_redraw_conserves_single_row_and_updates_geometry`，覆盖跨次与同批 `persist_roots_batched` 重叠提交单行守恒与几何刷新）；真实 E3D live 录制仍归环境轨 | 无 | ~~缺~~ **lib + 离线 mem 库 e2e 已落（真实 E3D live 录制仍归环境轨）** |
| **C3-3** | R25 | :300-306 `block_rows_and_primitive_rows_are_erased_independently` | **2026-11-16 已落** `model_db_adapter.rs` tests：`block_rows_and_primitive_rows_are_erased_independently`（按记录 id 的擦除不动 `inst_geo`/`tubi_relate`，连最后一个引用者删掉也不顺走共享图元行）；**2026-11-24 离线 mem 库 e2e 契约已落** `tests/increment_c3_and_room_e2e.rs`（`c3_3_block_and_primitive_rows_erase_independently_preserving_shared_inst_geo_and_tubi`，覆盖适配器记录级擦除、管身分支重置与 `delete_inst_relate_cascade` 引用计数回收均保共享 `inst_geo`）；真实 E3D live 录制仍归环境轨 | 无 | ~~缺~~ **lib + 离线 mem 库 e2e 已落（真实 E3D live 录制仍归环境轨）** |
| C3-4 | R23 | :308-320 参考模型半条 `core3d_reference.rs::c3_4_inactive_id_list_marks_every_primitive_absent` + `verification/` 取证篇 | 半条在 `core3d_reference.rs:784`；**2026-11-16 取证篇已落** `verification/2026-11-16-c3-4-idlist-active-static-verdict.md`（静态判词：`+0x18`=基类 `isValid`、构造函数写死；残余未知项=触发条件，移植纪律下不需要 live 抓）。注：conformance §R23 引用的 `2026-09-04-ida-core3d-partial-update-recheck.md` 在仓里**不存在**，取证篇如实注明转引来源 | 无 | ~~半缺~~ **已落（转引整理）** |
| **C3-5** | R5 | :322-328 `tests/issue7_e2e_increment.rs::dchc_code_does_not_scope_the_regeneration` | **2026-11-16 同名 lib 测试已落** `model_update_plan.rs` tests：`dchc_code_does_not_scope_the_regeneration`（HPOS/TPOS/BORE 三档 DCHC 1/2/4 先钉码不同，再钉 `RegenRoot` 集合逐位相同）；**2026-11-24 离线 mem 库 e2e 契约已落** `tests/increment_c3_and_room_e2e.rs`（`c3_5_different_dchc_codes_plan_identical_regen_roots_and_persist_identical_scope`，串联公开规划链至三台独立 mem SurrealDB 落库与回收逐表对拍零收窄）；真实 E3D live 录制仍归环境轨 | 无 | ~~缺~~ **lib + 离线 mem 库 e2e 已落（真实 E3D live 录制仍归环境轨）** |
| **C4-1** | R9 | :332-343 `model_impact.rs::report_noun_significance_reconciliation`（`#[ignore]`） | **2026-11-16 已落** `model_impact.rs` tests：`report_noun_significance_reconciliation`（`#[ignore]`，`--nocapture` 出 Markdown 四桶；首跑：universe 1931、少算仅 `AIDTEX` 1 条） | 无 | ~~缺~~ **lib 已落** |
| **C4-2** | R9 | :345-349 `report_noun_primitive_reconciliation`（`#[ignore]`） | **2026-11-16 已落** `model_impact.rs` tests：`report_noun_primitive_reconciliation`（`#[ignore]`；首跑：少算 27 条，集中于 DT*/KS*/PANE 等 civil/绘图 noun，待逐条落判喂 C4-3） | 无 | ~~缺~~ **lib 已落** |
| C4-3 | — | :351-355 判断项 | 不适用 | — | 不计 |

矩阵 §1「已有的同规格测试」:49-55 五条全在：`model_impact.rs:1642 core_primary_list_snapshot_is_complete_and_self_consistent`、`:1547 b_evt_03_member_diff_only_runs_for_primary_list_types`、`:2223 exemption_tables_match_the_dictionary_change_class`、`generation_root.rs:1080 components_resolve_to_their_nearest_delivery_unit`、`:1381 structural_children_resolve_to_renderable_parent`。
矩阵 §8「2026-09-06 新增自动验收」:414-431 八条全在：`generation_root.rs:1532 significant_over_point_only_promotes_aidtex_when_enabled`、`window_root_plan.rs:2814`、`:2843 nested_root_observation_counts_roots_and_repeated_subtree_coverage`、`:3342 preview_and_execution_share_the_effective_planner_dispatch`、`model_db_adapter.rs:4957`、`:4994`、`:9080`，以及上表 C1-1/2/3/3b 五个名字。

## 2. 差集 B：代码有、矩阵无

| 回放用例 / 钉 | 登记表编号（`tests/fixtures/increment_cases.json`） | 钉的是什么（运行期 O2 / O3 / O5 裁判） | 矩阵对应 |
|---|---|---|---|
| `tests/increment_replay/cases/ams8000-equi-move-chain.json:3` | INC-B06 C03 C04 D01 D04 F02 F03 F04 G02 H01 H04 I01 I02 I04 I05 | 整根位移 `kind=transform`、DBMDAT-only 窗 `AlreadyAvailable`、冷重启后 `/model/records` 逐字段相等（`restart`）、保存中途被看见的补排链（`race`）、回退 `reinitialize`、`/tasks?before=` 翻页与 `/tasks/{id}/changes`、预算门 | 无 |
| `cases/ams8000-equi-room-cross.json:3` | INC-G01 G02 I01 I02 I04 I05 | 跨房位移回执 `rooms_changed`、库上 `room_relate` 边 present / absent（`room_edges`）、链尾整库重建逐边相等（`rebuild_edges_equal`） | 无 |
| `cases/ams8000-equi-rotate-chain.json:3` | INC-A06 C08 D01 G01 | 只动方位 → `transform`、转后与整库重建逐条 / 逐边相等（`rebuild_records_equal`）；登记表 :30 仍 `partial`（已录未跑） | 无 |
| `cases/ams8000-equi-fail-inject.json:3` | INC-F05 H05 | `AIOS_TEST_FAIL_ROOTS` 必败根 → 任务 `partial`、模型水位不推、清钩子重启后补上 | 无 |
| `cases/ams8000-equi-data-fail-park.json:3` | INC-H02 | `AIOS_TEST_FAIL_DATA_ENDS` → 数据批次 parked、`applied_sesno` 不推、新会话清账 | 无 |
| `cases/ams8000-catalogue-stamp-only.json:3` | INC-E02 | `seed` 钉库级落款 → 周期拍 `stamp_only` 空任务盖落款 → 下一拍安静 | 无 |
| `cases/ams8000-catalogue-out-of-scope.json:3` | INC-E03 | 域外落后库只进 `/health.catalogue_reconcile.behind_out_of_scope_libraries`，不排根、不打日志 | 无 |
| `cases/db8000-two-delete.json:3` | INC-B01 I01 I02 I04 I05 J01 J02 | 跨会话父子删除净窗口、`/update/execute` 202 回执形状、`/health` 新格 | 无 |
| `tests/increment_replay/main.rs:2697-2732 the_service_under_test_runs_from_the_run_directory_with_staged_surql_scripts` | （harness 自钉，不在登记表） | 被测服务 CWD 是运行目录、不是仓根；`stage_surreal_scripts` 先于 `spawn_server`（详见 `run-dir-change-review.md`） | 无 |

harness 层的机制（不单独计条，矩阵同样没有对应概念）：`restart` `main.rs:786`、`race` `:141`、`seed` `:87`、`watch_dbnums` `:80`、`budget_gate` `:53`、`room_edges` `:240`、`rebuild_edges_equal` `:67`、`rebuild_records_equal` `:72`、`records_equal` `:121`、`generate_prime` `:221`、`rooms_changed` `:234`、`known_red` `:92` / `:173`、`latest_terminal_task` `:1033`。

## 3. 两套编号的交叉关系

| 事实 | 出处 |
|---|---|
| 登记表 56 条：`has` 41 / `partial` 6 / `todo` 7 / `corpus` 2；`partial` = C08 F03 I01 I02 I04 I05，`todo` = B07 C05 C06 G03 H03 I03 I06，`corpus` = C07 E04。**2026-11-17 更新**：95 条（新增 M 组 26 + T 组 4 + H03 等），`has` 92 / `partial` 0 / `todo` 0 / `corpus` 2 / `wontfix` 1；U01–U07、A09、C05、C06、D06 凭 lib 语义钉 + suite/P 系实况资产翻 has，G03 凭 `ams8000-room-structure-chain` 回放绿翻 has，I06 凭边目标查询钉 + 实测 p50 29ms（populated store 60 采样）翻 has，F03 凭 task-changes items 对拍（入 nightly live 轨）翻 has，T04 凭 `ams7741-merge-window` 回放绿翻 has（顺带修出两处真缺陷：模型基锚 Exact(被并会话) 停跑、启动退化不落账），I03 凭 `amssys-sys-batch` 实测 620/736ms ≤2000 + `sys_batch_ms` 预算门翻 has（顺带修出两处真缺陷：meta 库模型覆盖门永假、harness 对 /dbnums 缺席的 meta 库无水位兜底）。**2026-11-24 增补**：96 条（含 `INC-G05` 跨库成员房间边清理 `#361`），`has` 93 / `corpus` 2 / `wontfix` 1；新增 `tests/increment_edge_cases.rs`（11 条离线边界契约用例，挂接 18 条 `INC-*`）与 `tests/increment_c3_and_room_e2e.rs`（14 条 C3-1/2/3/5 与 CT-D8 房间增量 mem 库端到端用例，挂接 9 条 `INC-*`），`has` 守门拆账（`scripts/increment_cases_report.py --summary`）：CI 自动守门 74 / 本机影子根 14 / 本机真数据 5 / 仅手工证据 0（详情见 §7） | `tests/fixtures/increment_cases.json` |
| 登记表只登记 `lib:` / `l3:` / `replay:` / `script:` / `vendor:` 五类载体，没有 `matrix:`；矩阵的 15 条已落 lib 测试一条都没登记进 INC-* | `tests/increment_cases_registry.rs:1-3`；`increment_cases.json` 全文无 `c1_` / `core3d_reference` 字样 |
| 矩阵的裁判是 core 规则（R1–R29，参考模型 `core3d_reference.rs`），回放的裁判是 O1–O5（两端全量 / 库上行 / 回执水位 / RVM / 预算）；唯一在概念上相邻的是 C2-4 R6「全量重建清队列」↔ INC-B06 / H04「回退 → reinitialize 整库重建」，但前者落点已退役、后者判的是水位与行 | 矩阵 :261-276；`increment_cases.json:20,58` |

## 4. 建议（本次只记，不改矩阵；`docs/specs/` 其它文件不在本次可改范围）

1. 矩阵 §4 C2-4 的 ✅ 与落点 `model_update_pending.rs` 已失效，§5 C3-1 / C3-5 声明的 `tests/*e2e*.rs` 从未建立——**2026-11-16 缺口本体已按建议补在 lib（见 §1 各行新落点）**；矩阵文档本身的改口（`✅`/落点列改挂现有测试）仍待办，属 `docs/specs/` 范围外未动。
2. C3-1 / C3-2 / C3-3 / C3-5 的输入形状（同一窗口里删 primitive + 改根上另一属性）可以作为 L2 回放链录制，录到 8000 的影子工程根上成本最低。**lib 语义层（`model_db_adapter.rs` / `model_update_plan.rs`）与离线 mem 库 e2e 契约（`tests/increment_c3_and_room_e2e.rs`）均已盖**，真实 E3D live 录制仍归环境轨。
3. ~~登记表加 `matrix:` 载体前缀，把 C0 / C1 的 15 条 lib 测试登记进来~~ **已兑现（2026-11-16）**：`increment_cases_registry.rs` 的 `resolve()` 新增 `matrix:` 前缀（解析面同 `lib:`，单列标记矩阵出处）；`increment_cases.json` 新增 **M 组 26 条**（INC-M01–M26，C0×3 + C1×11 + C2×5 + C3×5 + C4×2，层恒 L0，`matrix:`/`fixture:` 承载），C3-4 的取证篇以 `fixture:` 挂入；`every_plan_group_is_registered` 已把 M 列入必在组。「测试被删先红」现在护住矩阵全部 26 条可测用例。

## 5. C4 对账落判（2026-11-16，C4-3 判断项的输入）

`report_noun_significance_reconciliation` / `report_noun_primitive_reconciliation` 首跑数据
（`cargo test --lib -- --ignored report_noun --nocapture`；universe 各 1931 noun，0 unknown）：

### C4-1 significant：少算 1 条 → **有意为之**

| noun | core sig | 我方 | 判词 |
|---|---|---|---|
| `AIDTEX` | true | 不当根（loop/point 容器豁免路径） | **有意为之**。`significant_over_point` 覆盖开关存在且默认关，只提 `AIDTEX` 一个（`generation_root.rs` `significant_over_point_only_promotes_aidtex_when_enabled`、`direct_enumeration_already_lists_aidtex_under_zone_as_exactly_one_root`；C1-3b 已盖） |

「我们多算」1755 条 = 操作化口径（凡非粗层级/非点容器都可能成 Normal 根）本就宽于 core 的 127 个 significant——方向是多做不是漏做，不计缺口。

### C4-2 primitive：少算 27 条 → **有意为之（口径差，非真缺口）**

27 条**全部**是 `primitive_a=false ∧ primitive_b=true`（bit-B 专属）。字典 `primitive` 旗标按定义只映射 `primitive_a`（dabacon field 659518，347 条与快照逐位相同）；`primitive_b`（field 196958940，112 条）是结构/面板族的第二个位——`generation_root.rs:164` 明记「字典 `primitive` 只等于 `primitive_a`，会漏掉整个结构族」，故生产判定走 `noun_is_primitive = a∨b`：**27 条在生产侧全部被盖住**。字典旗标本身不改（它是权威 flag 源，不是生产判定面）。

按族归组（判词同上，均为「有意为之」）：

| 族 | noun | 备注 |
|---|---|---|
| 面板 | `PANE` `UPANEL` | PANE extrusion=1，房间边界真用；a∨b 已盖 |
| 土建/结构 | `FLOOR` `GWALL` `SCREED` `WALL` `STWALL` `SCTN` `GENSEC` | 前三 extrusion=1、change class 640105 同族；SCTN/STWALL chg 821683，WALL/GENSEC chg 46619692 |
| 绘图域 | `DTFCSG` `DTHOLE` `DTPLAT` `DTPNCH` `DTPROF` `DTWELD` | Draft/出图 primitive，DESI 模型生成域外 |
| 辅助/其他 | `AIDGRO` `IBRCKT` `KSUEDS` `KSUFAS` `KSUNDS` `MFIX` `PFCRVS` `SCCRVS` `TRNCEL` `TRNCUR` `TRNPRI` `WLFITT` | 多为 gbh≠0 的辅助/子件 noun |

### C4-3 判断项结论

P2 对账差集收敛为 **0 个真缺口 + 1 个有意豁免（AIDTEX 开关）+ 27 个口径差**。
不需要为对账改代码；矩阵 §6 的 C4-1/C4-2 可改口 ✅（落点 `model_impact.rs` 两条 `#[ignore]` 报告），C4-3 判断完成——**不立项**。

## 6. CT 零覆盖 14 类分桶（2026-11-16，Task T1-1 盘点交付）

`increment-change-types.md` §6「什么都没有」14 类逐格核查后的真实缺口分布。
**结论先行：lib 层真缺口只有 3 类（A 桶）**——其余 7 类 gen-model 侧已有 lib 覆盖、
缺的是 E3D 证据列（B 桶），2 类是会话机制只能回放造（C 桶），2 类是 E3D 事件级
观测题（D 桶）。**2026-11-17：A 桶 3 类已落笔并登记（INC-T01/T02/T03，全绿）**。

### A 桶：lib 可测且尚缺（3 类）——✅ 已落笔

| 类 | 语义 | 实际落点 | 钉住的判定 |
|---|---|---|---|
| CT-A7 | 引用列表属性按普通属性处理 | `model_impact.rs` `ref_list_attributes_take_the_ordinary_classification_path`（INC-T01） | schema `att_type=ELEMENT∧SIZE>1` 的真实 ref-list 名按普通三票分两档：簿记档（DCHC=0∧不读）门放行 Skip、变更档（DCHC=4）A2 引用升级 DependencyCascade→Regen——零 reflist 特判 |
| CT-A9 | 回写规则落盘后=普通属性 | `model_impact.rs` `rule_written_attributes_are_ordinary_attribute_changes`（INC-T02） | PRTREF/DESP/SPRE（DCHC=4∧读）级联 Regen、DKEY（DCHC=0∧不读）过门 Skip；`metadata_only_tier` 混名照记档、单名照 `None`——无 provenance 分支 |
| CT-C4 | 非 DESI 库早退 | `window_root_plan.rs` `non_desi_windows_return_an_empty_plan`（INC-T03） | `db_type` 非 DESI（CATA/PADD/SYST）→ `build_model_update_plan_from_window` 在服务构造前返回 `Ok(空计划)`，乱填 dbnum/会话号不 I/O |

### B 桶：gen-model 侧 lib 已盖，缺 E3D 证据列（环境轨，7 类）

| 类 | 现有 lib 落点 | 缺的证据 |
|---|---|---|
| CT-S7 类型变化 | `window_root_plan.rs` `type_changed` 非元数据钉 + BRAN→ELBO/EQUI→SUBE 上卷测试（~5773/5835） | 语料普查（历史窗 noun 对频次，只读）→ 宏对 `CHANGETYPE TO` |
| CT-D2 P23 名词 | `a_placement_derived_anchor_never_qualifies_for_rigid_motion`（锚名词排除，~4776） | 宏对：移动 P23 元件（隔离副本） |
| CT-D5 结构关节 | `structural_connection.rs` 6+ mem 测试（backref 成立/不成立、开关关、读不出、STRU 门、同根并入） | `joint/` 宏对已写待跑（隔离副本） |
| CT-D6 电缆端点 | `cable_endpoint.rs` cross-db lookup / handoff mem 测试 | 宏对（隔离副本） |
| CT-D7 GENSEC datum | `datum_coordinate_helpers_regenerate_their_owner_geometry`（model_impact ~1968） | 宏对：挪 SPINE 点（隔离副本） |
| CT-D11 支撑件管外径 | `reverse_reference.rs` mem 测试（tableless 退化、空种子、计数桶、dbno 编码往返） | `support/` 宏对已写待跑（语料只在 APS） |
| CT-C3 跨库远端 | `cross_db_handoff.rs` 4 测试（分库归组、对端根折叠、model_only 批次形状、只跑一次时机） | 隔离副本宏对 |

### C 桶：会话机制 → 只能回放（影子根闸，2 类）

| 类 | 前置 | 回放形状 |
|---|---|---|
| CT-W6 MERGE CHANGES | ✅ **回放实证已落**（2026-11-17，`ams7741-merge-window`，INC-T04 has）：真并过会话的 `ams7741_0001`（链 {1,2,76..91}，3..75 并入 76）+ seed 水位 75。两层语义都演到——①数据/模型窗锚滑：`apply_one` 曾拿未解析的模型水位 `Exact(75)` 开窗**真停跑**（缺陷已修：滑到不晚于水位的最近留存会话 2，滑动记进任务 warnings），收集 `added=18 modified=2` 折叠重报被并区间、并触发 30% 比例护栏 `credential_advance_degraded`；②ModelOnly 启动退化：`push_while_down` + `model_sesno=75` → `reconcile_startup_window` 开窗 `Exact(75)` 失败 → `fell_back` 全根重排，`degraded` 原因现落 stdout+任务 warnings（修复前只活在内存 report 里被丢）。lib 钉 `a_merged_base_session_slides_the_window_open` / `a_merged_model_floor_slides_to_the_retained_anchor` | — |
| CT-W7 Extract flush | ✅ 代码核查已判（2026-11-17）：差分/收集路径无 claim 概念——claim/extract 是 per-MDB 瞬态、不落会话页；flush 若写会话，对消费方与普通会话无异。剩 E3D 侧一问（flush 到底写不写会话页）属 TTY 观测题 | 夹具里造 extract flush 会话链（钉「表现为主库普通会话」） |

### D 桶：E3D 事件级观测题（2 类，环境轨）

| 类 | 卡点 |
|---|---|
| CT-A12 规则变化 | 推断「落伪名属性或 opaque」待 TTY 坐实（设规则不执行 + SAVEWORK）；opaque → 保守级联的 gen-model 侧已由 `structural` 字段测试钉住 |
| CT-A13 次级列表 | 同上（落宿主记录 → 属性或 opaque），低优先 |

### 分桶复核口径

- 14 = A(3) + B(7) + C(2) + D(2)。
- B 桶「lib 已盖」判定标准：gen-model 对该类变更的分类/上卷/级联行为有具名 lib 断言；
  其 E3D ①②③ 证据列继续按总表 §7 宏对清单排队，不属于本盘点要补的缺口。
- A 桶 2026-11-17 已落笔：登记表 INC-T01/T02/T03（`lib:` 引用，change_types 已挂）。

## 7. 2026-11-23/24 增量测试加固与离线边界补齐

在不推翻既有历史基线的前提下，本轮针对审核项（R1/R3/R4）、文件事件快道（`#167`）及高风险漏算/误算/过度重建边界完成三项离线加固：

### 7.1 `tests/increment_edge_cases.rs`（11 条离线边界契约用例，CI 必绿）

零 E3D / 零影子根依赖，全部挂接为 `test:increment_edge_cases`（对应 `tests/fixtures/increment_cases.json` 中 18 条 `INC-*` 条目，使 `INC-C03` / `INC-C04` 同步获得 CI 自动守门，`has` 互斥 CI 守门由 70 升至 72）：

| 编号 / 主题 | 用例函数 | 钉住的边界 | 挂接 `INC-*` |
|---|---|---|---|
| CT-S4 | `ct_s4_delete_and_same_name_recreate_distinguishes_by_refno_not_name` | 删后同名重建按 refno 区分身份，旧根 `DeleteCleanup` 与新根 `RegenRoot` 并行保留，旧子件被旧根删除覆盖 | `INC-A02` |
| CT-A1 / CT-A2 | `ct_a1_and_ct_a2_metadata_gate_blocks_dchc0_generator_read_attrs_and_mixed_changes` | 纯元数据（NAME/DESC/PURP/FUNC/LCHKDA）、WNOEVT、GPREF、戳（CACHID/SPAMAP）放行；DCHC=0 但生成器读取属性（DIR/FILL/GTYP/COMPRE/PKEY/UKEY/VXREF）与混合属性/UDA 强制升级 `Regen`；门开/关对照 | `INC-A05`、`INC-A07` |
| CT-S3（折抵） | `ct_s3_same_window_create_modify_delete_cancels_without_ghost_work` | 同窗新建→修改→删除折叠为 `NetOp::Cancelled` 且 `model_affecting=false`，不产生幽灵重生成或清理 | `INC-A02`、`INC-U02` |
| CT-S3（祖先吸收） | `ct_s3_ancestor_deletion_propagates_to_modified_and_cancels_newly_added_descendants` | 祖先删除将早会话修改子件改写为 `Deleted`、将同窗新建子件改写为 `Cancelled`，不波及兄弟设备，窗口规划合为单条父级 `DeleteCleanup` | `INC-B01`、`INC-U02` |
| CT-A3（操作级） | `ct_a3_operation_impact_separates_pos_ori_from_bfori_geometry_attrs_and_point_containers` | 纯 POS/ORI（含元数据/戳）落 `TransformOnly`；`BFORI`（DCHC=3）刻意不进便宜路退回 `Regen`；POS 混 `DESP`/`SPRE`/`XLEN` 与点/环/标架容器（`PAVE`/`VERT`/`PLOO`/`POINTR`/`JLDATU`）改 `POS` 一律退回 `Regen` | `INC-C05` |
| CT-A3（根级 + 幂等闸） | `ct_a3_rigid_motion_classifier_and_republish_gate_enforce_all_exclusions_and_idempotency` | 安定刚体根通过，P23 排除 / `Other` 混合 / 级联扩展 / 未安定 / 退化窗全拒绝；`republish_gate` 守住 D7 回执 ≤ 基线放行与 target 跳过；`nearest_anchor` + `republish_records` 守住最近锚平移与零双重搬移 | `INC-C01`、`INC-C03`、`INC-C04`、`INC-C05` |
| CT-W3 | `ct_w3_stamp_only_accounting_sweep_is_deducted_from_candidate_ratio_guardrail` | 仅戳（`CACHID`/`SPAMAP`）整库扫写从 30% 候选比例护栏净扣不退化；净候选超阈 / `unresolved > 0` / `cascade_degraded` 必须退化，空库 0/0 不误报 | `INC-A06`、`INC-C04` |
| CT-C4 / C1-6 / C2-4 | `ct_c4_non_desi_phase_routing_no_geometry_entry_gate_and_reinit_dbnum_isolation` | `DataPhase::of_db_type` 路由 Meta/Catalogue/Design；无几何入口门（`GPWL`/`GPSET`/`GPITEM`）不误伤实体；`batch_queue::enqueue` 对 `Reinitialize` 按 `dbnum` 严格隔离吞并 | `INC-T03`、`INC-M10`、`INC-M18` |
| CT-S6 | `ct_s6_member_reorder_and_membership_delta_respect_primary_list_gate_and_buckets` | `classify_children_delta` 区分无变/纯换序/成员增删；`primaryList` 门控（`BRAN`/`EQUI` vs `TP`/`ROD`）与 `ChangeBucket::MemberChanged` 属主桶对称性 | `INC-A01`、`INC-U04`、`INC-U05` |
| C2 / R2 / R17–R20 | `c2_r2_xgeometry_gate_and_multi_root_dedup_with_cyclic_reverse_cascade` | XGEOMETRY 五态进出边界（双态在门内/门内增删挡下，搬入/搬出绝不挡）；同根多子件去重；带环反向引用传递级联（`TABITE -> SPCO -> {BRAN_1, BRAN_2}` 成环不死循环、元数据不级联） | `INC-M15`、`INC-M16` |
| CT-S5 | `ct_s5_cross_unit_reparent_and_delete_coverage_gap_audit` | 跨单元改挂双端统计（旧根 `moved_out=1`、新根 `moved_in=1, modified=1`）vs 同根内改挂不记移入移出；删除覆盖缺口审计（`uncovered_removed_units` + `delete_coverage_gap_warning`） | `INC-A01`、`INC-A02` |

### 7.2 `increment_manager.rs`（`#167` 文件事件快道 4 条行为级单测）

在 `src/data_interface/increment_manager.rs` 补齐 4 条文件事件快道与远程 I/O 边界行为单测（`data_interface::increment_manager` 89/89 全绿）：
- `fast_path_preserves_other_dbs_blockers_shadowed_and_phase_totals`：快道触发时保留其他库的阻塞项、被遮蔽记录与阶段汇总计数；
- `fast_path_escalation_preserves_pre_event_baseline_for_leading_batches`：快道升级全扫时保留事件前基线，不丢失先导批次；
- `blocking_thread_panic_returns_error_without_wiping_manifest_or_extract_cache`：阻塞线程 panic 显式返回错误且不清空清单或提取缓存；
- `fast_path_stored_is_file_runs_through_remote_io_gate`：快道文件属性探针统一经由 `try_remote_io` 远程 I/O 闸口执行。

### 7.3 套件审核项 R1 / R3 / R4 落地摘要

- **R1（L2 回放不假绿）**：`tests/increment_replay/main.rs` 将 14 条回放链拆为独立 `#[test] #[ignore]` 函数（`replay_<case>`），补 `declared_replay_cases_match_cases_directory` 双向钉死 `DECLARED` 与 `cases/*.json`，无环境默认 `15 passed; 14 ignored`，带 `--include-ignored` 缺 `AIOS_REPLAY_PROJECT_ROOT` 时显式 `panic!`。
- **R3（登记表真测试与守门拆账）**：`tests/increment_cases_registry.rs` 将 `has_fn` 升级为属性级词法扫描（仅认真实 `#[test]` / `#[tokio::test]`，排除注释/字符串/普通函数，增 2 条正反例自测）；TH-4 `replay_cases_and_registry_references_match_bidirectionally` 钉住回放用例与登记表双向一致（另 2 条自测），登记表测试共 10 条全绿；`scripts/increment_cases_report.py --summary` 按最高自动门互斥拆账（挂接 `increment_c3_and_room_e2e` 后，`has` 93 条 = CI 74 / 本机影子根 14 / 本机真数据 5 / 仅手工证据 0）。
- **R4（薄弱回放用例断言加固）**：`ams7997-plan-chain.json`（4 步补 `unit_count: 0` 与 `plan_totals`）与 `amssys-sys-batch.json`（补 `unit_count: 0` 与 `warnings_contain`）补齐语义断言。

### 7.4 `tests/increment_c3_and_room_e2e.rs`（14 条离线端到端契约用例，CI 必绿）

零 E3D / 零影子根依赖，基于进程内嵌 `mem://` SurrealDB 与公开 API 补齐 C3 落库投影回收（5 条）与 CT-D8 房间增量边缘场景（5 条），挂接为 `test:increment_c3_and_room_e2e`（对应 9 条 `INC-*` 条目，使 `INC-G01` / `INC-G02` 同步获得 CI 自动守门，`has` 互斥 CI 守门由 72 升至 74），并已纳入 `.github/workflows/windows-tests.yml` 的 `offline-increment-regression`：

| 类别 / 编号 | 用例函数 | 钉住的端到端契约 | 挂接 `INC-*` |
|---|---|---|---|
| C3-1（R22） | `c3_1_receipted_redraw_reclaims_absent_primitive_and_unreceipted_partial_preserves_nested_root` | 带回执整根重画回收缺失图元行与 `room_relate` 边；无回执局部投影保嵌套根；错配回执无副作用拒写；完整空投影合法清空 | `INC-M20`、`INC-F01` |
| C3-2（R10） | `c3_2_descendant_then_ancestor_overlap_redraw_conserves_single_row_and_updates_geometry` | 后代根先落库 + 祖先根后覆盖，以及同批 `persist_roots_batched` 重叠提交均严格单行守恒且刷新最新几何盒 | `INC-M21` |
| C3-3（R25） | `c3_3_block_and_primitive_rows_erase_independently_preserving_shared_inst_geo_and_tubi` | 记录级 `render_removals`、管身 `render_tube_branch_resets` 与 `delete_inst_relate_cascade` 引用计数回收均独立擦除且不误删共享 `inst_geo` | `INC-M22` |
| C3-5（R5） | `c3_5_different_dchc_codes_plan_identical_regen_roots_and_persist_identical_scope` | DCHC=1/2/4（`HPOS`/`TPOS`/`BORE`）经公开规划链产出一致 `RegenRoot`，串联至三台 mem 库落库与回收逐表终态一致、零收窄 | `INC-M24` |
| C3-1/2/3 综合 | `c3_1_batched_persist_reclaims_stale_tube_and_element_without_touching_sibling_root` | 合块持久化重画单根时管身变换覆写、被删子件及 `room_relate` 回收，兄弟根模型行/房间边与共享 `inst_geo` 零变动 | `INC-M20`、`INC-M21`、`INC-M22`、`INC-F01` |
| CT-D8 / RI-12 | `ct_d8_ri12_cross_room_move_and_straddle_edges_match_full_rebuild_endpoint_for_endpoint` | 跨房位移与跨双房边界（`NeedsPointCheck` 逐点兜底）增量重算与全量重建按 `(panel, element, room_num)` 逐边一致，`fn::room_code` 排序一致 | `INC-G01`、`INC-G02` |
| CT-D8 删父件 | `ct_d8_delete_parent_container_and_component_clears_room_edges_and_preserves_siblings` | `delete_inst_relate_subtree` 沿 `pe_owner` 清父子模型行 + `room_relate` + `GLOBAL_AABB_TREE` 并同事务递增 `spatial_epoch`，同房兄弟零波及 | `INC-G01` |
| CT-D8 面板变更 | `ct_d8_room_panel_topology_change_unregistration_and_idempotent_recompute` | `load_room_panel_map_from_pe` + `recalc_panel_membership` 验证 `FRMW` 失格退册原子清边、面板扩容逐边对拍与二次重算幂等 | `INC-G03` |
| CT-D8 局部隔离 | `ct_d8_local_component_change_isolates_unrelated_rooms_and_anchors` | 仅改局部区域构件时，未受影响房间的 `room_relate`、`room_panel_relate`、`room_panel_anchor` 及房间函数读数零变动 | `INC-G02` |
| CT-D8 锚点/软删 | `ct_d8_panel_anchor_fallback_and_deleted_member_filter_keep_room_queries_consistent` | 缺面板 `pe` 行时回退读取 `room_panel_anchor`；跨双房插入顺序无关的 `fn::room_code`/`room_height`/`room_top_height` 同步配对；软删构件即时过滤 | `INC-G04` |

另 4 条 `prod_pipeline_*` 不经测试替身，直接走生产落库管线（纯内存房间计算器 `MemoryRoomCalculator::from_memory_panels` 构造）：

| 主题 | 用例函数 | 钉住的端到端契约 |
|---|---|---|
| 合块持久化 × 跨房 | `prod_pipeline_persist_roots_batched_cross_room_move_and_straddle_matches_full_recompute` | `persist_roots_batched` 写入的房间边与整库重算逐边一致（跨房位移、跨界成员） |
| 定向 vs 整库重算 | `prod_pipeline_recompute_dbnum_room_edges_targeted_vs_all_parity_and_isolation` | `recompute_dbnum_room_edges` 定向与整库两种范围结果一致，且不波及范围外的根 |
| 投影收缩 / 清空 | `prod_pipeline_persist_roots_batched_shrink_and_empty_projection_reclaims_room_edges_with_sibling_isolation` | 投影收缩与完整空投影都回收房间边，兄弟根不动 |
| 保护集面板 | `prod_pipeline_missing_panel_protection_preserves_existing_edges_on_batched_persist` | 构件移出房间重画时普通面板旧边照常清理；指向在册无几何面板（`missing_panel_refnos` 保护集，ADR-073 D9）的存量边原样保留 |

### 7.5 L0 读取集守卫修复与 4 个回放脚本 R1 同步

- **`structural_connection.rs` 读取集守卫转绿**：移除重复硬编码的大写属性名数组 `PLACEMENT_ATTR_NAMES`，位姿判定改走 `model_impact::raw_dchc_code(attr) == Some(3)` 单一事实源（POS / ORI / BFORI），消除 L0 读取集守卫误报——该修复已随 #338 进入 `refactor`；本轮补 `ZONE` 改 `BFORI` 带动子孙展开的端到端正例。
- **4 个回放入口脚本 R1 同步**：`scripts/nightly-local.ps1`、`scripts/replay/Run-L2Replay.ps1`、`scripts/e3d/increment_suite/Invoke-SuiteReplay.ps1`、`scripts/mission-gate.ps1` 已统一适配 R1 拆分后的 `cargo test --test increment_replay -- --include-ignored --test-threads=1` 与单案直跑口径。

### 7.6 `pml_increment_contract` 入库并接入 CI

- 独立契约 crate（`pml_increment_contract/`，自带 `[workspace]`，只依赖 `serde` / `serde_json`，不进根 crate 依赖图）随本轮入库；根 `.gitignore` 补 `/pml_increment_contract/target/`（原有的 `/target` 只挡仓根那一份）。
- `windows-tests.yml` 的 `offline-increment-regression` 在登记表钉之后加一步 `cargo test --locked --manifest-path pml_increment_contract/Cargo.toml`：17 条纯文件契约（登记表形状与计划分组、变更类型编号与总表一致、套件主清单 / 清单片段形状与用例号不撞车、宏文件可达、日志与哨兵配对、占位符可识别、探针不存盘、apply / restore 配对、缺口记录带下一步），不接 E3D、不接库。
