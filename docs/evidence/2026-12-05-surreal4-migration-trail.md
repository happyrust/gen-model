# SurrealDB 4.0.2 迁移与性能对比台账

## 1. 目标与决策阈值（Phase A）

- **目标**：在独立 worktree 与分支 `perf/surreal-4` 上，将核心引擎（`old-aios-core` + `gen-model` 在 `--no-default-features --features "ws,gen_model,manifold,project_hd"` 下的 workspace crate）从 SurrealDB `2.1.4`（RocksDB）升级至 `4.0.2`（SurrealKV），并与 `2.1.4` 完成同源端到端性能对比。
- **范围裁剪**：第一阶段暂关 `http_api` / `aios-review` / `python`，先产出口径一致的性能结论，再决定是否补齐全仓。
- **决策阈值**：若 SurrealDB `4.0.2` 在端到端写入吞吐或核心读查询延迟中位数上提升 >= 15%，且无语义或稳定性硬阻断，则建议推进全仓补齐；若提升 < 15%、退化或存在硬阻断，则归档结论并保持主线在 `2.1.4`。

## 2. 环境与隔离红线

- 主工作区：`/Users/dongpengcheng/work/plant-code/gen-model`（保持 `refactor` 干净不改）
- Surreal 4 Worktree：`/Users/dongpengcheng/work/plant-code/gen-model-surreal4`（分支 `perf/surreal-4`）
- 2.1.4 基线 Worktree：`/Users/dongpengcheng/work/plant-code/gen-model-bench-21`（分支 `bench/surreal-2.1-baseline`，干净起点 `18399fec`）
- `old-aios-core` 分支副本：`/Users/dongpengcheng/work/plant-code/vendor/old-aios-core-surreal4`（分支 `perf/surreal-4`，起点 `272c21b499832c8a35d47c3669041f138d7c7dd6`）
- 基准二进制与临时数据目录：`/Users/dongpengcheng/work/plant-code/.surreal-bench/`（独立端口：`2.1.4` -> `18021`，`4.0.2` -> `18040`；严禁触碰 8009 进程与 `/usr/local/bin/surreal`）

## 3. 阶段验证日志

| 阶段 | 状态 | 验证命令与摘要 | 备注 |
|---|---|---|---|
| Phase 1 | VERIFIED | 创建 `gen-model-surreal4`（分支 `perf/surreal-4`）与 `old-aios-core-surreal4`（分支 `perf/surreal-4`，`272c21b`）；下载 `surreal-2.1.4` / `surreal-4.0.2` 至 `.surreal-bench/bin/` 并通过 `18021` (`rocksdb://`) 与 `18040` (`surrealkv://`) 冒烟测试（`RETURN 1 + 1;` 返回 `[2]`） | 8009 进程未受影响 |
| Phase 2 | VERIFIED | 主仓干净 `18399fec`：`cargo check --lib` 通过（39.25s）；`baseline_stream_8000` 6/6 通过（4.20s）；`increment_c3_and_room_e2e`（`RUST_MIN_STACK=16777216`）14/14 通过（0.48s）；`fork_surreal_compat`（mem-only）22 passed / 3 ignored。从 `~/.cargo/git/checkouts/surrealdb-999fa41ce1d0fe63/45013fc` 编译出 `surreal-2.1.4-fork`（`2.1.4+20250317.45013fc9e`）后，在 `gen-model-bench-21` 跑通 `AIOS_SURREAL_EXE=.../surreal-2.1.4-fork AIOS_COMPAT_REQUIRE=1 RUST_MIN_STACK=16777216 cargo test --lib --no-default-features --features "ws,gen_model,manifold,project_hd" test::fork_surreal_compat:: -- --test-threads=2`：22 passed, 0 failed, 3 ignored（6.95s），全部 `dual_*` 一致性通过。 | `2.1.4-fork` 含上游 #5485/#5513，`ast_payload` 双跑基线已锁实 |
| Phase 3 | VERIFIED | `old-aios-core-surreal4` 升级至 `surrealdb 4.0.2`，60 个文件（`.surql` 与核心模块）迁移完成并提交至 `perf/surreal-4`。`cargo check --lib --features "gen_model,project_hd"` 通过（7.62s）；8 个 `resource/surreal/*.surql` 全部通过 `surreal-4.0.2 validate`。通过在 `.cargo/config.toml` 加入 `-Z next-solver=no` 解除 `surrealdb-diskann v0.61.0` 在 `nightly 1.102.0` 的测试编译阻塞；完成 4.0 语义适配后 12 组离线单测（37 个测试：`inst_meta_compat_tests` 8/8、`room_name_tests` 4/4、`model_storage` 5/5、`direct` 4/4、`inst` 1/1、`ssc_setting` 10/10、`named_attvalue` 1/1、`heat_dissipation` 3/3、`test_refno` 1/1、`test_attmap` 1/1）全部通过。 | 注：2 项无关旧测试（`test_des_json` 含 null 样本、`test_styp` 读旧 `DbOption.toml`）未作改动；全仓 `http_api` / 8009 外部服务测试不在离线范围 |
| Phase 4 | VERIFIED | 完成 `gen-model-surreal4` 核心库、`aios-rule-check`/`aios-rvm-check`/`aios-surface-clearance`、`surrealdb-expr 4.0.2` AST 解析校验以及 `IndexedResultsSerdeExt` 兼容适配并提交至 `perf/surreal-4`。实测门禁全绿：`cargo check --lib --no-default-features --features "ws,gen_model,manifold,project_hd"` 通过（0 errors）；`statement_check::tests` 10/10（0.04s）；`baseline_stream_8000` 6/6（3.68s）；`increment_c3_and_room_e2e` 14/14（7.81s）；12 项核心 `EXPLAIN` 索引单测 12/12（1.29s）；`test::fork_surreal_compat::`（连 `surreal-4.0.2`）22 passed, 0 failed, 3 ignored（13.27s）。 | 详见下方第 6~10 条关键差异；`http_api`/`aios-review`/`python` 暂按计划延后 |
| Phase 5 | VERIFIED | 在 `gen-model-bench-21` 与 `gen-model-surreal4` 实现同协议 `src/bin/surreal_perf_bench.rs`（`ws_roundtrips = 673`、`error_count = 0`），两仓均完成 `--release` 构建并通过 `.surreal-bench/run_compare.sh` 完成 5 轮落盘 A/B（`rocksdb://` vs `surrealkv://`）+ 3 轮 `memory` 对照 + 1 轮独立 CPU/RSS 限制因子剖析。双端库容（`pe=6540`, `pe_owner=6538`, `tree_idx=6540`, `inst_relate=400`, `room_relate=400`）与 `Q1~Q4` 结果行数/SHA-256 及索引 `EXPLAIN` 100% 匹配。 | 详见 `scripts/bench_surreal21_vs_40.sh` 与 `summarize_surreal_bench.py` |
| Phase 6 | VERIFIED | 撰写完整性能对比报告 `docs/evidence/2026-12-05-surreal4-perf-comparison.md`，汇总分项中位数/P95/波动、`memory` 对照、瓶颈归因及迁移决策建议（基于读侧 +82.8%~+87.7% 但写侧 -176%~-595% 且复杂存储函数 -129%，建议暂缓全仓迁移并先归档验证结论）。 | 待终检各工作区红线 |

## 4. SurrealDB 2.1.4 -> 4.0.2 核心差异台账

1. **SDK 类型体系重构**：`surrealdb::sql::*` 移除，替换为 `surrealdb::types::*`（`Thing` -> `RecordId` 含 `table`/`key` 字段且用 `.to_sql()`，移除 `Display`；`Value::Strand` -> `Value::String`；`Response` -> `IndexedResults`；`opt::auth::Root` 字段为 `String`；`Value::into_t::<T>()` 与 `SurrealValue` trait）。
2. **工具链与传递依赖**：`surrealdb-idx` 传递依赖 `surrealdb-diskann v0.61.0` 在 `rustc 1.102.0-nightly` 下触发 trait solver 错误（`index.rs:507`）；在 `.cargo/config.toml` 配置 `-Z next-solver=no`（与 `surrealdb-idx` 文档标注一致）后正常编译。
3. **未定义表查询从空集变为报错**：SurrealDB 4.0 对未 `DEFINE TABLE` / 未写入的表执行 `SELECT` 或读取字段返回 `"The table '<name>' does not exist"`（2.1.4 返回空集）。已在 `common.surql` 与 `pdms_inst::INST_RELATE_INDEX_SQL` 补齐全部模型/房间/UDA 基础表声明，并在元信息/就绪检查/`queue_control` 查询接入 `is_missing_table_error` 容错。
4. **数组 RecordId 区间扫描词法序翻转**：2.1.4 中长数组排在短前缀前，需写 `tree_idx:[P, NONE]..=[P]`；4.0.2 恢复标准字典序（短数组在前），改为 `tree_idx:[P]..=[P, ..]` 与 `type::record('tree_idx', $path..=array::append($path, {}))`（已用 `EXPLAIN` 验证走 `RecordIdScan` 主键区间扫描）。
5. **SurrealQL 内置函数名变化与多跳展平**：`type::thing(` -> `type::record(`、`type::is::*` -> `type::is_*`、`string::is::numeric` -> `string::is_numeric`；三跳图遍历 `<-pe_owner.in` 在 4.0.2 中自动展平，不再像 2.x 那样因嵌套数组导致过滤落空。
6. **数组字段包含索引必须显式展平 `[*]`**：在 4.0.2 中 `DEFINE INDEX ... COLUMNS anc` 仅索引整个数组值本身，导致 `anc CONTAINS` / `CONTAINSANY` 退化成 `TableScan`。经核实 `surrealdb-core-4.0.2/src/exec/index/analysis.rs`，必须改为 `COLUMNS anc[*]`（已更新 `INST_RELATE_INDEX_SQL` 与双跑测试并实测走 `idx_inst_relate_anc`）。
7. **`EXPLAIN` 输出格式重构**：2.1 的扁平步骤数组（`Iterate Table` / `Iterate Index` / `Iterate Edges`）改为 4.0 的结构化执行算子树 JSON（`TableScan` / `IndexScan` / `UnionIndexScan` / `RecordIdScan` / `Values`），依赖 `EXPLAIN` 文本的索引门禁断言已同步适配。
8. **`GROUP BY` 聚合写法收紧**：2.1 下在 `SELECT ... GROUP BY` 中直接写 `array::first(field)` 可工作；4.0.2 下对非集合标量列返回 `[null]`（`[NONE]`），必须改写为 `array::first(array::group(field))`（已修复 `fn_query_room_code.surql` 的 `fn::room_vote_codes`）。
9. **`record::id()` 严格参数校验**：4.0.2 中若 `<-pe_owner.in` 因空边或悬空关系产出 `NONE` / `[NONE]`，直接传入 `record::id()` 会报 `Expected 'record' but found '[NONE]'` 错误；已在 `fn::subtree_depth` 与 `fn::room_code`（`BRAN`）等处前置 `type::is_record` 过滤。
10. **`RecordId::ToSql` / `<string>` 转义与 `serde` 标签变化**：4.0.2 对数字开头字符串 key（如 `24383_8201`）在 `ToSql` 与 `<string>record_id` 输出时自动加反引号（``pe:`24383_8201` ``）；同时 `surrealdb::types::Value` 的 serde 外部标签从 `"Thing"` / `"Strand"` 变为 `"RecordId"` / `"String"`。
