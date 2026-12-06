# 全栈应用迁移 SurrealDB 3.3.5 (RocksDB, sync=every) 实测性能与兼容性对比报告

- 日期: 2026-12-06
- 对比基线: `surreal-2.1.4-fork` (RocksDB, `Wait for disk sync acknowledgement: false`) vs `surreal-3.3.5` (RocksDB, 默认 `Sync mode: every transaction commit`, Grouped commit 启用)
- 测试数据集: `db8000-sesno24-26.zip` 对等双库 (`ns=bench`, `db=fullstack`), 含 `pe=6549`, `pe_owner=6542`, `inst_relate=400`, `room_relate=400`, `room_panel_relate=4`, `WORL`/`MDB`/`DB` 及 301 条属性表记录
- 压测方法: 全部为 `--release` 产物, 每套件 5 轮配对交替执行 (奇数轮先 2.1 后 3.3.5, 偶数轮先 3.3.5 后 2.1), 全程无 `cargo`/`rustc` 并发任务 (`NONE`), 校验全量返回行数与规范化 JSON/载荷 SHA-256 逐字节一致 (`parity_ok=true`, `errors=0`)

## 1. rs-server 服务端性能对比 (5 轮配对交替)

- 系统负载 (`uptime`): `16:21  up 161 days, 15:41, 3 users, load averages: 19.63 24.83 36.41` -> `16:21  up 161 days, 15:42, 3 users, load averages: 16.40 23.45 35.43`

| 工况 | 负载定义 | 2.1.4-fork 中位数 [min..max] (ms) | 3.3.5 中位数 [min..max] (ms) | 比值 (3.3.5/2.1) | 行数 (2.1/3.3.5) | 错误数 | SHA-256 等价 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: |
| R1 | 房间写入与回读 (`POST /save_room_data` x20 + `GET /get_room_data`) | 125.317 [124.200..129.670] | 2593.283 [2587.202..2606.037] | 20.694x (慢 1969.38%) | 20 / 20 | 0 / 0 | PASS |
| R2 | 属性点查 (`GET /get_att/handle/{refno}` x100) | 35.725 [34.353..156.761] | 57.952 [51.720..1540.941] | 1.622x (慢 62.22%) | 25 / 25 | 0 / 0 | PASS |
| R3 | 子节点查询 (`GET /get_tree/children/handle/ALL/DESI/{refno}` x50) | 1484.327 [1477.329..1507.893] | 2254.521 [2049.836..2420.489] | 1.519x (慢 51.89%) | 3970 / 3970 | 0 / 0 | PASS |

- 进程峰值资源 (`ps`):
  - 2.1.4-fork 臂: `rs-server` (PID `28582`) 峰值 CPU `6.0%` / RSS `84.97 MB`; `surreal` (PID `36290`) 峰值 CPU `78.6%` / RSS `75.62 MB`; 压测客户端 `20.7%` / `30.02 MB`。
  - 3.3.5 臂: `rs-server` (PID `28583`) 峰值 CPU `13.5%` / RSS `91.55 MB`; `surreal` (PID `36294`) 峰值 CPU `108.4%` / RSS `139.41 MB`; 压测客户端 `5.2%` / `30.05 MB`。

## 2. plant-ui-data 数据层性能对比 (5 轮配对交替, 每轮 `--iters 5`)

- 系统负载 (`uptime`): `16:24  up 161 days, 15:44, 3 users, load averages: 12.29 18.49 31.19` -> `16:24  up 161 days, 15:44, 3 users, load averages: 12.27 18.38 31.07`

| 工况 | 负载定义 | 2.1.4-fork 中位数 [min..max] (ms) | 3.3.5 中位数 [min..max] (ms) | 比值 (3.3.5/2.1) | 行数 (2.1/3.3.5) | 错误数 | SHA-256 等价 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: |
| connect | WebSocket 握手并鉴权 (`plant_ui_data::connect`) | 32.470 [31.485..35.913] | 19.824 [18.437..20.481] | 0.611x (快 38.95%) | 1 / 1 | 0 / 0 | PASS |
| P1 | 采样命名元素 (`sample_named_elements(200)` x5) | 72.330 [70.389..78.038] | 46.821 [44.032..49.678] | 0.647x (快 35.27%) | 200 / 200 | 0 / 0 | PASS |
| P2 | 批量查 noun (`nouns_of(200)` x5) | 32.422 [29.742..33.441] | 9.098 [7.923..10.270] | 0.281x (快 71.94%) | 200 / 200 | 0 / 0 | PASS |
| P3 | 前缀索引范围扫 (`search_names_by_prefix("/1", 100)` x10) | 63.836 [59.829..65.642] | 35.085 [31.280..39.980] | 0.550x (快 45.04%) | 100 / 100 | 0 / 0 | PASS |
| P4 | 房间面板与归属 (`all_panel_rooms` + `element_rooms` x5) | 102.443 [99.854..105.977] | 11.409 [10.758..14.592] | 0.111x (快 88.86%) | 6 / 6 | 0 / 0 | PASS |
| P5 | 名称语料全量拉取 (`name_index::load_corpus(&[8000])` 1815 条 x5) | 215.558 [214.525..219.489] | 140.135 [136.054..147.704] | 0.650x (快 34.99%) | 1815 / 1815 | 0 / 0 | PASS |
| P6 | 实例 ANC 索引+平表读取 (`query_inst_refnos_by_root_anc` + `query_insts_flat` 800 条 x5) | 115.148 [111.327..118.656] | 106.150 [100.870..111.690] | 0.922x (快 7.81%) | 800 / 800 | 0 / 0 | PASS |

- 进程峰值资源 (`ps`):
  - 2.1.4-fork 臂: 独立 CLI 客户端峰值 CPU `6.4%` / RSS `19.16 MB`; `surreal` 峰值 CPU `76.0%` / RSS `208.02 MB`。
  - 3.3.5 臂: 独立 CLI 客户端峰值 CPU `7.0%` / RSS `17.73 MB`; `surreal` 峰值 CPU `91.5%` / RSS `243.02 MB`。

## 3. plant3d-web 后端 (`gen-model http_api` + `aios-review`) 性能对比 (5 轮配对交替)

- 注: `W_HTTP2` 采用 `GET /api/v1/tree/roots?source=db` (直连 SurrealDB), 规避本地无 E3D 原始目录时 `direct_tree` 的非数据库前置拦截。
- 系统负载 (`uptime`): `16:26  up 161 days, 15:47, 3 users, load averages: 11.48 15.87 28.20` -> `16:27  up 161 days, 15:47, 3 users, load averages: 12.07 15.52 27.57`

| 工况 | 负载定义 | 2.1.4-fork 中位数 [min..max] (ms) | 3.3.5 中位数 [min..max] (ms) | 比值 (3.3.5/2.1) | 行数 (2.1/3.3.5) | 错误数 | SHA-256 等价 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | :---: |
| W_HTTP1 | 健康检查 (`GET /api/v1/health` x20) | 591.542 [589.669..596.542] | 124.206 [106.093..170.071] | 0.210x (快 79.00%) | 1 / 1 | 0 / 0 | PASS |
| W_HTTP2 | 库源模型树根层 (`GET /api/v1/tree/roots?source=db` x30) | 581.454 [563.294..603.222] | 146.273 [122.947..173.536] | 0.252x (快 74.84%) | 3 / 3 | 0 / 0 | PASS |
| W_HTTP3 | 库源前缀搜索 (`GET /api/v1/search?query=/1&limit=100&source=db` x30) | 248.279 [235.830..287.550] | 149.597 [141.494..164.273] | 0.603x (快 39.75%) | 100 / 100 | 0 / 0 | PASS |
| W_HTTP4 | 库源树子节点 (`GET /api/v1/tree/children?refno=24384/47&source=db` x30) | 1301.222 [1280.897..1350.864] | 362.637 [342.751..372.378] | 0.279x (快 72.13%) | 124 / 124 | 0 / 0 | PASS |
| W_HTTP5 | 三维校审健康检查+任务 CRUD 事务闭环 (`health` x5 + `POST/GET/DELETE` x10) | 759.953 [744.955..769.305] | 2213.866 [2193.734..2246.881] | 2.913x (慢 191.32%) | 2 / 2 | 0 / 0 | PASS |

- 进程峰值资源 (`ps`):
  - 2.1.4-fork 臂: `aios-database` (PID `60129`) 峰值 CPU `7.5%` / RSS `105.02 MB`; `surreal` (PID `36290`) 峰值 CPU `69.0%` / RSS `230.48 MB`; Node 客户端 `35.9%` / `140.56 MB`。
  - 3.3.5 臂: `aios-database` (PID `60130`) 峰值 CPU `13.3%` / RSS `105.91 MB`; `surreal` (PID `36294`) 峰值 CPU `93.4%` / RSS `284.88 MB`; Node 客户端 `15.7%` / `145.28 MB`。

## 4. 瓶颈与现象归因

1. **读路径与索引扫描全面加速 (1.08x 到 8.98x)**: `plant-ui-data` 全部 7 项指标以及 `plant3d-web` 全部 4 项读接口 (`W_HTTP1`..`W_HTTP4`) 中 `3.3.5` 全线优于 `2.1.4-fork`。其中 `W_HTTP1` 快 79.00% (4.76x)、`W_HTTP2` 快 74.84% (3.98x)、`W_HTTP4` 快 72.13% (3.59x)、`P4` 房间归属查询快 88.86% (8.98x)、`P2` `nouns_of` 快 71.94% (3.56x)。
2. **默认 `every` 强同步下的单条小事务写入瓶颈**: `rs-server` R1 (`20` 次独立 1-item `POST /save_room_data` 事务写) 为 `2593.283ms` vs `125.317ms` (20.694x), `W_HTTP5` (10 轮 `POST` + `DELETE` 共 20 次事务写) 为 `2213.866ms` vs `759.953ms` (2.913x)。原因在于 `surreal-3.3.5` 默认 `Sync mode: every transaction commit`, 每次单条小事务都触发 macOS APFS 物理磁盘 `fsync` 落盘 (平均 ~73ms 到 ~123ms/tx), 而 `2.1.4-fork` 启动配置为 `Wait for disk sync acknowledgement: false`。生产场景维持 `every` 可保证崩溃零丢数, 应通过批量合并写入分摊 `fsync` 成本。
3. **旧图边遍历写法退化 vs 平表直查加速**: `rs-server` R3 (`/get_tree/children/handle`) 中 `3.3.5` 慢 51.89% (`2254.521ms` vs `1484.327ms`), 因其底层仍逐子节点计算 `array::len(in<-pe_owner)` 与子查询 `his_pe`; 而在采用直查优化路径的 `gen-model` `W_HTTP4` (`/api/v1/tree/children?source=db`) 上, 同样返回 124 个节点时 `3.3.5` 反而快 72.13% (`362.637ms` vs `1301.222ms`)。

## 5. 全栈迁移捕获并修复的 SurrealDB 3.3.5 语义差异

1. **v2 函数与类型谓词退役**: 全面清理 `type::thing(` -> `type::record(`、`meta::id(` -> `record::id(`、`type::is::*` -> `type::is_*`、`string::is::*` -> `string::is_*`, 以及三元运算符改写 `IF ... { ... } ELSE { ... }` (覆盖 `rs-server` 73 处、`plant-ui` + `vendor/rs-core` + `.surql` 76 处、`aios-review` 与 `gen-model` 全域)。
2. **`BEGIN/COMMIT` 语句索引偏移**: SurrealDB 3.3.5 的响应索引将 `BEGIN TRANSACTION` 计为 `0`、`COMMIT TRANSACTION` 计为末位, 需调整 `take` 索引 (`aios-review/src/records.rs` `4`, `web_service/handlers.rs` `saturating_sub(2)`)。
3. **`math::max([])` 返回 `-Infinity`**: 空数组聚合不再回落 `NONE` 而序列化为 JSON `null`, 改写为有序切片兜底 (`ORDER BY ... DESC LIMIT 1)[0] ?? 0`) 修复 `REVIEW_DIMENSION_VERSION_CONFLICT`。
4. **未定义空表显式报错**: 查询从未创建过的表 (`DB`, `his_pe`, `data_face_signature`, `room_panel_anchor` 等) 在 3.3.5 直接抛 `The table '...' does not exist` 而不再隐式返回空数组, 需保证 DDL 预先 `DEFINE TABLE IF NOT EXISTS`。
5. **`FROM <-pe_owner` 图边 ID 与嵌套子查询作用域变化**: `FROM {}<-pe_owner` 中 `in->pe_owner.id[0]` 在 3.3.5 返回终点记录而不是边 ID, 且子查询 `type::record("his_pe", record::id(in.refno))` 内 `in` 为 `NONE`。统一修复为 `record::id(id)[1]` 与 `$parent.in.refno` (`vendor/old-aios-core-surreal3` 与 `plant-ui-surreal3/vendor/rs-core` 共 4 处), `rs-server` 冒烟随即恢复逐字节等价。

## 6. 各分支构建与测试验证汇总

- `rs-server-surreal3` (`perf/surreal-3`): `cargo check --all-targets` 0 错误; `cargo build --release --bin rs-server` 成功; 最终改动后复测 `room::tests` (`6 passed; 0 failed; 0 ignored; 166 filtered out`) 与 `surql::tests` (`1 passed; 0 failed; 0 ignored; 171 filtered out`) 全部通过。
- `plant-ui-surreal3` (`perf/surreal-3`): 14 个受影响的 `.surql` 文件通过 `surreal-3.3.5 validate` (`OK`); `cargo check --workspace` 0 错误; `cargo build --release -p plant-ui-data --example surreal_data_perf_bench` 成功; 最终改动后复测 `cargo test -p plant-ui-data --lib` (`42 passed; 0 failed; 0 ignored`) 全部通过。
- `gen-model-surreal3` (`perf/surreal-3`): `cargo check --features "ws,gen_model,manifold,project_hd,http_api"` 0 错误; `cargo build --release --features "ws,gen_model,manifold,project_hd,http_api" --bin aios-database` 成功; 最终改动后复测 `cargo test -p aios-review --lib` (`187 passed; 0 failed; 0 ignored`) 全通过; `cargo test --lib --features "ws,gen_model,manifold,project_hd,http_api" web_service::` 结果为 `277 passed; 9 failed; 6 ignored; 3283 filtered out` (9 个失败为已知的 6 个 `group_*` JSON 键序差异与 3 个 `mem://` 模式缺表用例, 与核心业务接口无关)。

## 7. 针对性优化、单测清零与五轮配对复测

### 7.1 `gen-model` 剩余 9 个 `web_service::` 失败单测清零

- **6 个 `group_*` JSON 键序契约失败**: 根因为迁移升级移除 `surrealdb 2.1.4` 后不再传递激活 `cedar-policy-validator` -> `serde_json/preserve_order`, 导致 `serde_json::Map` 退回 `BTreeMap` 按键字典序排序。在 `Cargo.toml` 显式为 `serde_json` 启用 `"preserve_order"` feature 后全部恢复。
- **2 个 `room_rebuild_regression_*` 事务中止**: 根因为 SurrealDB 3.3.5 在 `BEGIN TRANSACTION` 内执行针对未建空表 (`room_panel_anchor` 等) 的 `SELECT`/`DELETE` 会整事务回滚 (`-32003`)。在 `web_service/handlers.rs` 的 `clear_room_rebuild_edges_on` 事务前补齐幂等 `DEFINE TABLE IF NOT EXISTS` 后通过。
- **1 个 `marker_lines_never_enter_spatial_tree_rooms_or_volumes`**: 根因为 `mem://` 新库尚无 `inst_relate`/`model_line` 时 `slice_sources_on` 与 `render_root_clear` 报错退出。在 `fast_model/model_db_adapter.rs` 增加 `slice_sources_status_on` 区分空表与真实错误并按存在条件预定义 `pe_ptset`/`model_line` 后通过。
- **最终代码改动后全量单测计数**:
  - `rs-server-surreal3`: `room::tests` `7 passed; 0 failed; 0 ignored; 166 filtered out`, `surql::tests` `1 passed; 0 failed; 0 ignored; 172 filtered out`。
  - `plant-ui-surreal3`: `cargo test -p plant-ui-data --lib` `42 passed; 0 failed; 0 ignored`。
  - `gen-model-surreal3`: `cargo test -p aios-review --lib` `187 passed; 0 failed; 0 ignored`; `cargo test --lib --features "ws,gen_model,manifold,project_hd,http_api" web_service::` `286 passed; 0 failed; 6 ignored; 3283 filtered out` (`0 failed`)。

### 7.2 `rs-server` 3.3.5 优化前后五轮配对复测 (`R1` / `R1_batch` / `R2` / `R3`)

- **改动点**:
  1. `rs-server/src/room.rs`: `build_upsert_query` 在 `records.len() > 1` 时外包 `BEGIN TRANSACTION; ... COMMIT TRANSACTION;` 确保批量写入单次提交原子性, 并在压测脚本补充 `R1_batch` (`POST /save_room_data` 一次写入 20 条 + `GET /get_room_data`)。
  2. `get_children_ele_nodes` (同步于 `vendor/old-aios-core-surreal3` 与 `plant-ui-surreal3/vendor/rs-core` 共 4 处): 去除死字段 `his_pe` 子查询 (改用 `NONE as mod_cnt`, 下游 `into_handle_struct` 固定 `version: 0`) 及冗余 `record::exists(in.id)`。排查过程曾尝试改写 `array::len((SELECT VALUE id FROM in<-pe_owner))`, 因初版微基准未做预热与交替配对产生 cache 冷热错觉, 后续在 `:18035/sql` 做 5 轮交替 SQL 复核发现嵌套子查询 (`94.58ms`) 反而慢于原 `array::len(in<-pe_owner)` (`87.22ms`), 故及时回退子查询改写、仅保留干净减项 (`82.20ms`)。
- **测试条件**: `3.3.5-before` (`127.0.0.1:18081`) vs `3.3.5-after` (`127.0.0.1:18085`), 共用外部 `surreal-3.3.5` RocksDB (`Sync mode: every transaction commit`), 无 `cargo`/`rustc` 并发。
- **系统负载 (`uptime`)**: `18:25  up 161 days, 17:46, 3 users, load averages: 15.01 20.95 21.33` -> `18:26  up 161 days, 17:47, 3 users, load averages: 14.26 19.75 20.86`。

| 工况 | 3.3.5 优化前中位数 [min..max] (ms) | 3.3.5 优化后中位数 [min..max] (ms) | 比值 (后/前) | 变化 | 行数 | 错误数 | SHA-256 等价 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | :---: |
| R1 (逐条写 x20 + 读) | 2757.721 [2592.071..3041.518] | 2805.783 [2646.793..3145.104] | 1.017x | -1.74% (持平) | 20 / 20 | 0 / 0 | PASS |
| R1_batch (单批写 20 条 + 读) | 169.931 [162.950..220.197] | 173.047 [162.331..201.099] | 1.018x | 相比逐条 R1 快 16.214x (-93.83%) | 20 / 20 | 0 / 0 | PASS |
| R2 (点查 x100) | 58.613 [51.800..74.679] | 106.350 [48.665..1692.300] | 1.814x | 新进程首轮冷启后第 5 轮 48.665ms | 25 / 25 | 0 / 0 | PASS |
| R3 (子节点 x50) | 2594.791 [2251.220..2747.596] | 1969.404 [1478.412..2219.862] | 0.759x | 快 24.10% | 3970 / 3970 | 0 / 0 | PASS |

- **进程峰值资源 (`ps`)**:
  - `3.3.5-before` 臂: `rs-server` (PID `87691`) 峰值 CPU `14.0%` / RSS `27.64 MB`; `surreal` (PID `79597`) 峰值 CPU `107.1%` / RSS `118.47 MB`; 压测客户端 `21.5%` / `30.11 MB`。
  - `3.3.5-after` 臂: `rs-server` (PID `65205`) 峰值 CPU `15.2%` / RSS `91.72 MB`; `surreal` (PID `79597`) 峰值 CPU `107.4%` / RSS `118.47 MB`; 压测客户端 `6.4%` / `30.12 MB`。

### 7.3 `gen-model` (`http_api` + `aios-review`) `W_HTTP5` 事务合并与五轮配对复测

- **改动点**: `gen-model-surreal3/crates/aios-review/src/tasks.rs` 将 `create_task` 中的 `review_tasks` 插入、`review_form_model` 循环写入与 `review_forms` 回填/状态同步合并进单个 `BEGIN TRANSACTION; ... COMMIT TRANSACTION;`, 并将 `delete_task` 中的 `review_tasks` 软删与 `review_forms` 级联标记合并进单个事务。
- **系统负载 (`uptime`)**: `18:27  up 161 days, 17:47, 3 users, load averages: 13.49 19.12 20.60` -> `18:28  up 161 days, 17:48, 4 users, load averages: 20.60 19.99 20.81`。

| 工况 | 2.1.4-fork 中位数 [min..max] (ms) | 3.3.5 优化后中位数 [min..max] (ms) | 比值 (3.3.5/2.1) | 对比第 3 节基线比值变化 | 行数 | 错误数 | SHA-256 等价 |
| --- | ---: | ---: | ---: | --- | ---: | ---: | :---: |
| W_HTTP1 | 1095.168 [625.465..2025.317] | 491.784 [228.162..507.647] | 0.449x (快 55.10%) | 0.210x -> 0.449x | 1 / 1 | 0 / 0 | PASS |
| W_HTTP2 | 1334.734 [597.947..2332.350] | 503.301 [266.989..575.721] | 0.377x (快 62.29%) | 0.252x -> 0.377x | 3 / 3 | 0 / 0 | PASS |
| W_HTTP3 | 555.971 [286.833..733.070] | 428.237 [233.252..452.210] | 0.770x (快 22.97%) | 0.603x -> 0.770x | 100 / 100 | 0 / 0 | PASS |
| W_HTTP4 | 3012.760 [1358.043..3956.860] | 781.204 [505.615..875.155] | 0.259x (快 74.07%) | 0.279x -> 0.259x | 124 / 124 | 0 / 0 | PASS |
| W_HTTP5 | 1386.563 [774.752..1562.669] | 2362.089 [1775.817..2757.266] | 1.704x (慢 70.36%) | 2.913x -> 1.704x (大幅收敛) | 2 / 2 | 0 / 0 | PASS |

- **进程峰值资源 (`ps`)**:
  - `2.1.4-fork` 臂: `aios-database` (PID `73390`) 峰值 CPU `6.0%` / RSS `108.92 MB`; `surreal` (PID `73376`) 峰值 CPU `52.7%` / RSS `171.02 MB`; Node 客户端 `43.5%` / `129.16 MB`。
  - `3.3.5` 臂: `aios-database` (PID `73392`) 峰值 CPU `9.2%` / RSS `108.48 MB`; `surreal` (PID `79597`) 峰值 CPU `72.3%` / RSS `148.97 MB`; Node 客户端 `12.3%` / `119.61 MB`。
- **绝对值漂移与 `W_HTTP5` 单步剖析说明**:
  1. 18:27 到 18:28 期间测试机 `load` 升至 `20.60` (受机器长期外部常驻进程抢占影响), 使未做任何代码改动的 `2.1.4-fork` 对照组全量耗时亦上涨 `82%..131%` (`W_HTTP5` 从 `759.953ms` 升至 `1386.563ms`, `W_HTTP4` 从 `1301.222ms` 升至 `3012.760ms`), 并受脚本每 `150ms` 同步 `spawnSync('ps')` 叠加影响。看同场配对相对比值, `W_HTTP5` 的 `3.3.5/2.1` 差距已从 `2.913x` 收敛至 `1.704x`。
  2. 同环境下对双库 (`review_tasks` 均为 `106` 行) 执行真 token 独立 5 次分步测时 (`/api/review/health` x5 总计 `2.1` 为 `92.9ms`, `3.3.5` 为 `13.7ms`): `2.1.4-fork` 单周期 `POST` `[35.9, 34.6, 31, 34, 33.5]ms`、`GET` `[14.1, 12.3, 12.4, 11.7, 12.3]ms`、`DELETE` `[24, 22.9, 24.6, 23.9, 24.8]ms`; `3.3.5` 单周期 `POST` `[40.6, 41.9, 39.9, 42.3, 41.7]ms` (已接近追平 `2.1`), `GET` `[34.4, 39.3, 37.9, 40.6, 45.7]ms`, `DELETE` `[52.6, 63.9, 63.5, 59, 64.9]ms`。表明 `create_task` 事务合并已将写建任务延迟压平, `W_HTTP5` 剩余差距主要来自 `get_task`/`authorize_task_write`/`lookup_task_form_id`/`delete_task` 中 `WHERE record::id(id) = $id` 扫表与 `sync=every` 落盘 (留待后续按需将主键扫表改为 `type::record` 直查)。
