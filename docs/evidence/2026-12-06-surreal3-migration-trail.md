# SurrealDB 3.3.5 迁移台账与门禁验证记录

## 1. 目标与隔离约束

- **工作目标**：在独立 Git worktree 中将核心引擎接入 SurrealDB `3.3.5`（同步验证 `rocksdb://` 与 `surrealkv://` 两种落盘存储），跑通 core 与 `gen-model` 核心能力门禁（裁剪开关 `--no-default-features --features "ws,gen_model,manifold,project_hd"`，暂不开启 `http_api` / `aios-review` / `python`），并与 `2.1.4-fork` 和 `4.0.2` 开展三版本同源性能对比。
- **独立目录与端口**：
  - `gen-model` Worktree：`/Users/dongpengcheng/work/plant-code/gen-model-surreal3`（分支 `perf/surreal-3`，起点 `994210d1`，最新代码提交 `64c0600abec71d58326331e8bdee43e62acac34f`）
  - `old-aios-core` Worktree：`/Users/dongpengcheng/work/plant-code/vendor/old-aios-core-surreal3`（分支 `perf/surreal-3`，起点 `2ed5ce3`，最新提交 `3d653d4da1055ccacedf2849ba49ed01bc86c`）
  - 压测专属端口与目录：`.surreal-bench/bin/surreal-3.3.5` 在独立端口 `18035` 运行，数据置于 `.surreal-bench/data_3way`；未触碰主仓库 `/Users/dongpengcheng/work/plant-code/gen-model`、在跑 `8009` 进程（PID `90435`）与 `/usr/local/bin/surreal`。

## 2. 从 4.0.2 切至 3.3.5 的精确兼容改动

1. **SDK 依赖版本号切换**：
   - 将 `old-aios-core-surreal3/Cargo.toml`、`gen-model-surreal3/Cargo.toml` 与子 crate（`aios-rule-check`、`aios-rvm-check`、`aios-surface-clearance`）的 `surrealdb` 从 `4.0.2` 切换为 `3.3.5`，并将 `[patch]` 指向 `../vendor/old-aios-core-surreal3`。
   - 为 `old-aios-core-surreal3/Cargo.toml` 显式补充 `surrealdb-types = "3.3.5"`，满足 `NamedAttrMap`、`NamedAttrValue`、`RefU64` 中 `kind!(...)` 宏展开所需作用域解析。
2. **SQL 解析器与 AST crate 差异（`surrealdb-expr` -> `surrealdb-syn` + `surrealdb-sql`）**：
   - 在 `3.3.5` 架构中，SQL 解析入口位于 `surrealdb_syn::parse(sql)`，对应 AST 节点（`Ast`、`TopLevelExpr`、`Expr`、`Data`、`IfelseStatement`、`AssignOperator`、`PostfixOperator`、`Part`、`Lookup` 等）位于 `surrealdb-sql = "3.3.5"`。
   - 更新 `gen-model-surreal3/Cargo.toml`、`src/data_interface/statement_check.rs`、`src/data_interface/pe_batch.rs`、`src/fast_model/room_model.rs`、`src/bin/e3d_persist_smoke.rs` 切换解析与 AST 路径。
   - 适配两处 AST 枚举差异：`TopLevelExpr::Begin` 在 `3.3.5` 为 unit variant（4.0 为 `TopLevelExpr::Begin(_)`）；`Part::Lookup` 在 `3.3.5` 名为 `Part::Graph`。
3. **空表查询容错与查询计划兼容性**：
   - `src/data_interface/write_state.rs`（`load_on`、`writing_states_on`、`load_all_on`）与 `src/data_interface/tree_idx.rs`（`state_on`）补充 `aios_core::rs_surreal::is_missing_table_error` 容错，避免尚未写入的元数据表在 `mem://` 场景直接报错。
   - `src/data_interface/unit_room_snapshot.rs` 中 `a_root_snapshot_counts_members_per_room_and_panel` 兼容 `3.3.5` 图边查找算子名称 `GraphEdgeScan`（4.0 中渲染为 `Values`，均无 `TableScan`）。
   - `src/fast_model/model_record_reader.rs` 中 `durable_cold_read_scopes_are_planned_through_indexes` 观察到重要差异：对照语句 `(anc CONTAINS ... OR in = ...) AND aabb.d != NONE AND world_trans.d != NONE` 在 `2.1.4` 与 `4.0.2` 下会退化为 `TableScan`，而在 `3.3.5` 下优化器保持为 `UnionIndexScan`（含 `idx_inst_relate_anc` 与 `idx_inst_relate_in` 两路 `IndexScan`）。已按原测试备注兼容 `UnionIndexScan` 计划断言。
4. **压测程序调整**：
   - 仅更新 `src/bin/surreal_perf_bench.rs` 默认 `--engine-label` 为 `"surreal-3.3.5"`，其余 schema 初始化、入库语句、计算管线、`Q1~Q4` SQL、`EXPLAIN` 索引校验及 SHA-256 规范化保持与 `2.1.4-fork`、`4.0.2` 严格同源。

## 3. 门禁与实测验证结果

| 验证项 | 命令/范围 | 实测结果 | 备注 |
|---|---|---|---|
| 二进制落盘冒烟 | `surreal-3.3.5 start`（端口 `18035`） | `rocksdb://` 与 `surrealkv://` 均通过 | 均同时内置支持 |
| 内置 `.surql` 语法校验 | `surreal-3.3.5 validate resource/surreal/*.surql` | 8/8 `OK` | 零改动即通过 |
| `aios_core` 编译 | `cargo check --lib --features "gen_model,project_hd"` | 0 errors（7.24s） | 补 `surrealdb-types` 后一次过 |
| `aios_core` 离线单测 | `inst_meta_compat_tests` (8/8), `room_name_tests` (4/4), `model_storage` (5/5), `direct` (6/6), `query_insts_uses_the_staged_read_database` (1/1), `heat_dissipation` (3/3), `ssc_setting` (11/14) | 离线 38 项全通过 | 另 4 项 `inst`/`geom` 需外部库连接报 `Connection uninitialised`，`ssc_setting::test_set_*` 3 项缺当前目录 `DbOption.toml` |
| `gen-model` 编译与压测二进制 | `cargo check --lib` / `--bin surreal_perf_bench`；`cargo build --release --bin surreal_perf_bench` | 0 errors；release 耗时 8m23s | 仅启 `ws,gen_model,manifold,project_hd` |
| `statement_check::tests` | `cargo test --lib ... statement_check::tests` | 10 passed, 0 failed（0.02s） | `surrealdb-syn` + `surrealdb-sql` |
| `baseline_stream_8000` | `cargo test --test baseline_stream_8000` | 6 passed, 0 failed（4.07s） | 核心解析数据流全通 |
| `increment_c3_and_room_e2e` | `RUST_MIN_STACK=16777216 cargo test --test increment_c3_and_room_e2e` | 14 passed, 0 failed（0.96s） | 增量与房间计算端到端全通 |
| 核心 `EXPLAIN` 索引单测 | `slice_predicates`, `spooled_cleanup`, `bracketed_roots`, `durable_cold_read_scopes`, `flat_and_cursor`, `durable_tube_rows`, `cascade_target_probe`, `unit_room_snapshot::` (3 项), `durable_root_sesno_queries`, `the_plant_ui_instance_subquery` | 12/12 passed, 0 failed | 含上述 `GraphEdgeScan` 与 `UnionIndexScan` 适配 |
| `fork_surreal_compat` 双跑对拍 | `AIOS_SURREAL_EXE=.../surreal-3.3.5 AIOS_COMPAT_REQUIRE=1` | 22 passed, 0 failed, 3 ignored（11.70s） | 3 项 ignored 为人工大表基准与 2.x fork 专有重启测试 |

注：离线跑 `subtrees_come_from_the_index` 与 `write_state::tests` 尾部 3 项无预定义表的 `mem://` 单测时，因裸内存库未执行 `DEFINE TABLE tree_idx` / `dbnum_write_state` 会触发缺表错误，未改写无关生产写逻辑；真实压测走 `init_staging_schema` 定义全表后 33 轮全程 `error_count == 0`。
