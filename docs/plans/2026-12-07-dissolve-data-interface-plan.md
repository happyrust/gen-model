# 拆解并彻底删除 `src/data_interface` 开发方案

- 日期 2026-12-08。状态 2026-12-08 经 Plannotator 二次审阅无批注，用户批准按 Q1–Q4 推荐选项 A 实施（分支 `dissolve-data-interface`）。基于提交 `e13a00fe`（`v0.1.63-r23`，分支 `refactor`）。
- 相对 `0a409c1c` 合并同步摘要。已快速合并 `origin/refactor` 的 10 个新提交（`0a409c1c..e13a00fe`），核心变化包括 `1d0f6841` 已修复 `python/src/exec_api.rs` 原有的 5 处签名断口（本方案已验证 `forge check -p aios-py` 当前全绿）、`a3e8264a` 扩充了 `window_root_plan`/`cable_endpoint`/`structural_connection`/`reverse_reference`/`increment_host`/`task_registry`（使目录总行数增至 138,988 行）、`5f32f0c9` 清理了 OCC 残留并删除旧脚本与 `ADR-030`。主架构 6 波拆分与 55 节点主 SCC 格局保持不变。
- 术语按 `/codebase-design` 口径统一使用 **module**、**interface**、**implementation**、**depth**、**deep**、**shallow**、**seam**、**adapter**、**leverage** 与 **locality**。
- 文内数据标注来源。**实测** 指在本会话代码库或独立临时工作树 `.tmp-di-proto` 上跑出的精确输出。**读代码** 指直接读取仓库文件与行号所得。**推断** 指基于前述测量对工程代价或最终收敛形态的判断。

---

## 1. 一页结论

1. **核心问题**。[src/data_interface](file:///Users/dongpengcheng/work/plant-code/gen-model/src/data_interface/mod.rs) 不是纯数据访问层，而是堆积了 144 个 `.rs` 文件、138,988 行代码、8 个数据语料文件与 118 个顶层子模块的巨型混合目录（实测）。427 条生产级内部依赖边将其锁在 1 个 55 节点强连通分量（SCC）内，并与 `src/fast_model` 形成 338 处对 315 处的三明治双向耦合（实测）。
2. **减法优先于搬迁**。`PdmsDataInterface`（[interface.rs](file:///Users/dongpengcheng/work/plant-code/gen-model/src/data_interface/interface.rs)）只有 `AiosDBManager` 唯一 **adapter**（[tidb_manager.rs](file:///Users/dongpengcheng/work/plant-code/gen-model/src/data_interface/tidb_manager.rs) 第 59 至 465 行），全仓唯一调用方是本身零调用的死模块 `db_manager.rs`，其余 7 处引用均为死 `use`（读代码）。`mod.rs` 另有 8 条纯转发 `pub use` 与薄壳（读代码）。在基线 `86153fff` 的原型实测中，删除这批死代码与转发壳可直接净减 695 行。
3. **少量低成本外科解环即可打穿大环**。把 6 组底层无状态原语下沉并把 3 处运行时状态依赖转为探针或显式参数，即可把主 SCC 从 55 个节点降至 37 个节点，一次性解放包含最热点 `tree_idx`（16 次提交）在内的 18 个核心子模块，同时把 `fast_model` 对 `increment_manager` 的反向引用清零（实测于基线 `86153fff`，在 `e13a00fe` 上对应边全部仍在）。
4. **物理形态选择有明确实测分界线**。新增一个 workspace crate 需修改 4 份清单与 `scripts/sync_workspace_hack.py` 硬编码 `HACK_CONSUMERS`，单次特性同步耗时 57.06s，首次接入重编 45 个单元耗时 65.49s（实测）。建议采用“**纯底层簇入 crate、库耦合与编排簇留根包顶层 module**”混合架构，按 Wave 0 至 Wave 5 共 6 个独立 PR 渐进落地后彻底删除 `src/data_interface`。
5. **待拍板事项**。第 9 节列出 Q1 至 Q4 四个偏好与边界问题，需用户在 Plannotator 中批注确认。

---

## 2. 现状与三项原型实测

### 2.1 当前代码拓扑与耦合热点（`e13a00fe` 实测）

- **目录体量**。`src/data_interface` 含 144 个 `.rs` 文件（138,988 行）、8 个 JSON/TXT 文件与 118 个顶层子模块（含 6 个同名目录与 `.rs` 文件对，分别是 `batch_worker`、`increment_manager`、`manual_update`、`room_recompute`、`tree_idx`、`window_root_plan`）。
- **内部环路**。全代码 537 条内部边形成 1 个 70 节点 SCC。剔除测试代码后，427 条生产边形成 3 个 SCC，分别是 55 节点主 SCC、5 节点 MDB 作用域小环（`extract_family`、`mdb_closure`、`mdb_membership`、`project_paths`、`update_scope`）以及 2 节点属性读透小环（`element_attributes`、`read_through`）。另有 2 节点 `direct_tree <-> group_membership` 与 2 节点 `cata_closure <-> cata_closure_cache` 在解开主 SCC 边后会浮出。
- **跨边界与全局状态依赖**。在生产代码文件中，44 个文件直接访问全局 `SUL_DB`，42 个文件直接调用 `e3d_io`，31 个文件引用 `crate::fast_model`，22 个文件引用 `AiosDBManager`（其 8 个 `impl` 块分散在 7 个文件内），9 个文件直接访问 `ModelMemoryStore::global()`。
- **外部消费面**。在根目录以外，`crates/aios-server`（24 个文件 341 处，涉及 57 模块）、`python/`（4 个文件 98 处，涉及 40 模块）、`src/bootstrap.rs`（66 处，涉及 29 模块）、`tests/`（15 个文件 61 处，涉及 23 模块）、`tools/aios-probes`（14 个文件 46 处，涉及 20 模块）、`src/versioned_db`（3 个文件 42 处，涉及 18 模块）与 `src/query_service.rs`（21 处，涉及 10 模块）直接引用 `data_interface` 内部符号。目前 `forge check -p aios-py` 在 `e13a00fe` 下已能正常编译通过（耗时 1m35s）。
- **近 150 次提交变更热点 Top 10**。`tree_idx`（16 次）、`batch_worker`（11 次）、`increment_manager`（11 次）、`helper`（11 次）、`window_root_plan`（10 次）、`manual_update`（10 次）、`on_demand_model`（9 次）、`room_recompute`（8 次）、`generation_root`（6 次）、`startup_reconcile`（6 次）。

### 2.2 实验 A，薄壳与假想 seam 清零原型（基于 `86153fff` 实测）

在独立临时 worktree 中执行四项减法并运行全链路检查（对应模块与调用点在 `e13a00fe` 上完全存在）。

- 删除 `interface.rs`、`db_manager.rs`、`mesh_manager.rs`、`tx_limits.rs` 与 `tidb_manager.rs` 中 407 行 `impl PdmsDataInterface for AiosDBManager`，清理 6 个文件里的死 `use`。
- 剥离 `mod.rs` 中的 8 条纯转发 `pub use`（`ele_data`、`db_file_header`、`frozen_source`、`direct_attmap`、`direct_index`、`scosel`、`scosel_eval`、`db_hex_inspect`、`statement_check`）。
- 在 `crates/aios-server/Cargo.toml` 与 `tools/aios-probes/Cargo.toml` 补齐直连 crate 依赖，并将全仓 100 个文件内的调用路径直接迁至 `aios_e3d_record`、`aios_scosel`、`aios_db_hex`、`aios_increment` 与 `crate::options::data_tx_limits`。
- **实测结果**。累计改动 100 个文件，+234 / -929 行（净减 695 行）。`python3 scripts/check_repo_invariants.py --check-features` 通过；`forge check --lib --tests` 耗时 **1.42s** 通过；`forge check -p aios-server -p aios-probes` 耗时 **80.58s** 通过。
- **连带发现**。`examples/mbd_object_respond.rs` 仍引用已退役的 `web_service`（跑 `--all-targets` 会报 E0432/E0433），`aios-py` 原有的 5 处签名断口已由远端提交 `1d0f6841` 修复，但迁移时仍需同步更新 `python/` 中 4 个文件 98 处引用以防再度漂移。

### 2.3 实验 B，B1 原语下沉与 B2 状态探针反转解环原型（基于 `86153fff` 实测）

复原临时 worktree 后，在不改动核心业务算法的前提下验证两条解环 **seam**。

- **B1 原语下沉**。新建纯底层 `primitives.rs`，接收 `remote_io`/`remote_io_permits`/`try_remote_io`、`RANGE_END`/`range_of`、`pe_thing_to_refno`、`is_loop_container_noun`、`CataDbLocator` 与 `ReadVia`/`read_in_order`。将 `mdb_route_directory.rs:526` 改为直调 `aios_increment::discovery::is_candidate_db_file`，将 `fast_model/{e3d_model_service, room_resident, room_topology}` 改为直调 `primitives::remote_io`。
- **B2 显式参数与探针反转**。对仅有 1 处测试调用的 `increment_host::inspect_and_record_stalls`（在 `e13a00fe` 位于第 746 行）改为显式传入 `worker_liveness`，直接切断 `increment_host -> batch_worker`。对受源码字符串契约护栏约束的 `pe_hierarchy` 与 `model_read_route`，通过 `primitives` 注册只读 `RunningBatchProbe` 反转对 `TaskRegistry::global()` 的依赖，保留外部签名稳定，同时补充无全局状态的 `route_for_with` 供纯测试使用。
- **实测结果**。合计修改 24 个文件，+56 / -220 行。主 SCC 从 **55** 个节点直接降至 **37** 个节点（一次性解放 `tree_idx`、`direct_store`、`pe_hierarchy`、`generation_root`、`model_read_route`、`model_impact`、`mdb_route_directory` 等 18 个模块），`fast_model -> increment_manager` 引用（在 `e13a00fe` 仍为 3 文件 9 处）降至 **0**。`check_repo_invariants.py --check-features` 通过，`forge check --lib` 耗时 **23.33s**，`forge check -p aios-server` 耗时 **1.58s**。
- **护栏约束发现**。仓内存在对特定方法调用文本的源码级单元测试断言，在 `e13a00fe` 分别位于 `on_demand_model.rs:1790`、`model_dbnum_ensure.rs:930`、`helper.rs:1201`、`pe_hierarchy.rs:722` 与 `increment_manager/tests/part1.rs:150`（读代码）。修改签名或移动文件时必须同步更新对应断言。

### 2.4 实验 C，根包顶层 module（C1）与独立 workspace crate（C2）量化对比（实测）

以零 `SUL_DB`、零 `fast_model`、仅依赖 `aios_core`/`e3d_io`/`aios-e3d-record` 的 5 文件纯底层簇（`refno_route`、`project_locator`、`db_generation`、`dabacon_tag_summary`、`db_file_registry`，合计 646 生产行）为试金石，在同一热身缓存环境下实测两种物理形式。

| 对比维度 | C1，根包顶层 `src/e3d_routing/` | C2，独立 `crates/aios-e3d-routing` |
| --- | --- | --- |
| 清单与守卫改动 | 零 `Cargo.toml` 改动，仅改 `src/lib.rs` | 改 4 个 `Cargo.toml` 并修改 `scripts/sync_workspace_hack.py` 内 `HACK_CONSUMERS` |
| 特性统一维护成本 | 零额外同步命令 | `sync_workspace_hack.py --generate --include-host` 耗时 **57.06s** |
| 首次全仓适配重编 | `forge check` 25.14s | `forge check --lib` 重编 45 个单元耗时 **65.49s**（新 crate 特性哈希切分） |
| 改动目标自身增量检查 | 归入 `aios-database --lib`，耗时 **4.70s** | 单独 `forge check -p aios-e3d-routing` 耗时 **1.33s** |
| 改动实现后下游联合检查 | `forge check -p aios-server` **0.65s** | `forge check -p aios-database --lib` **6.18s**，`aios-server` **7.64s** |
| 依赖边界强制力 | 靠代码评审与脚本自律 | Cargo 编译期硬禁止逆向依赖，可受 `check_repo_invariants.py` `pure_crates` 守护 |

**基于实验的量化推荐**。只有满足“零 `SUL_DB`、零 `fast_model`、接口稳定且存在多方独立消费或纯逻辑单测”的底层簇才应进入独立或现有纯 crate。强耦合 `SUL_DB`、高频与调度层共变或仅服务于宿主运行时的簇，留在根包顶层 **module** 维护成本更低。

---

## 3. 目标架构与分层 DAG

拆解完成后，`src/data_interface` 目录删除，系统收敛为严格向下的有向无环分层结构。

本节的图与表已按完工状态改写（2026-12-08）。开工前的版本在 `64cf76057` 及更早的提交里。各模块的实际归属见 4.7。

```mermaid
flowchart TB
  SRV[crates/aios-server &amp; tools/aios-probes] --> RE
  SRV --> MD
  SRV --> ED

  subgraph ROOT[根包 aios-database 顶层深 modules]
    RE[runtime_exec\n宿主·队列·按需与初始化·整库清理·存储升级]
    RS[fast_model / 房间域\nroom_recompute + room_reverse + room_resident]
    FM[fast_model\n几何生成与内存投影·窗口选根·覆盖对账]
    MD[model_domain\n影响判定·更新计划·单元归并·二级分组·DirectTree·CataClosure]
    SO[store_ops\nSurrealDB 事务·tree_idx·pe_hierarchy·任务账本·写车道]
    ED[e3d_direct\nDirectStore·MDB路由·读透·基础原语与注册口]
  end

  RE --> RS
  RE --> FM
  RE --> MD
  RE --> SO
  RE --> ED
  RS --> MD
  RS --> SO
  RS --> ED
  FM --> MD
  FM --> SO
  FM --> ED
  MD --> SO
  MD --> ED
  SO --> ED

  subgraph CRATES[独立纯 workspace crates]
    ER[aios-e3d-record\n头文件·FrozenSource·EleData·直读索引·路由]
    SC[aios-scosel\nSCOSel 编解码与求值]
    HX[aios-db-hex\n二进制 Hex 诊断]
    IC[aios-increment\n控制面状态机·pe_batch·write_state·task_end]
  end

  ED --> ER
  ED --> IC
  MD --> SC
  SO --> IC
  RE --> IC
  RE --> HX
```

各目标 **module** 的 **interface** 职责与依赖分类如下。

| 目标 **module** | 依赖分类 | 核心 **interface** 职责（对外收敛面） | 内部隐藏的 **implementation** 复杂性 |
| --- | --- | --- | --- |
| `aios-e3d-record`（扩展并入纯路由） | `in-process` | `refno_dbnum`、文件头、冻结源、`EleData`、文件注册表、`FileIdentity`、项目定位器 | 卷序列号文件身份、位解码、路径探测超时与缓存 |
| `src/e3d_direct/` | `in-process` | `DirectStore`、`MdbRouteDirectory`、`E3dCollector`、`ElementAttributes`、读透、MDB 范围、`mirror_spool`、`pe_batch` 的宿主半边；`primitives` 放上层注册进来的进度汇报口、源令牌提供者和几个纯函数 | `e3d-io` 会话池、read-through 兜底队列、MDB 成员闭包 |
| `src/store_ops/` | `local-substitutable` | `tree_idx`、`pe_hierarchy`、`element_batch`、`persist_writer`、`dbnum_state`、`sesno_range`、`read_via`、`relate_delete`、任务账本（`task_registry`、`task_history_log`）、写车道与并发配额（`model_write_lanes`、`concurrency`、`model_connection`） | 写入 lane 通道、写前状态标记回退、SurrealQL 分块限制 |
| `src/model_domain/` | `local-substitutable` | `generation_root`、`ModelImpact`、`ModelReadRoute`、`model_update_plan`、`unit_rollup`、`rigid_motion`（判据与线格式）、正反向级联、`group_*`、`DirectTreeService`、`CataClosureResolver`、`model_concurrency`、`increment_tail` | DCHC/PLCF/WNOEVT 字典表、`SCOSEL` 解析、CATA LRU 闭包缓存、内存账本退避 |
| `src/fast_model/` | `local-substitutable` | 几何生成与内存投影；窗口选根与覆盖对账（`window_root_plan`、`model_coverage`、`cross_db_handoff`、`name_keyed_ledger`、`model_source`）；`rigid_republish`；单元回执快照与变化清单；`batch_queue`（入队口的 trait，`IncrementHost` 实现）；房间域 `room_sync/` 与 `room_resident` | 投影存储、面板锚点失效判定、跨房双边重写、整库兜底重算 |
| `src/runtime_exec/` | `ports & adapters` | `AiosDBManager`（`db_manager_host`）、`IncrementHost`、`ensure_batch_worker`、`manual_update`、`on_demand_model`、`dbnum_initialize`、`startup_reconcile`、`fast_delete`、`storage_upgrade`、`window_landing`、`dbnum_consistency`、`node_model_status`、`model_scope_regen`、`delete_helper`、`schema_install` | 目录 watch 扫盘、任务队列派发、锁序控制（根锁到库锁）、崩溃恢复 |

---

## 4. 118 个子模块与 8 个数据语料文件完整去向映射表

经校验，下表覆盖 `e13a00fe` 中 `src/data_interface` 全部 118 个顶层 `.rs` 子模块与 8 个非 `.rs` 文件。

4.1 到 4.6 是开工前的计划，原样保留。完工时有 23 个模块的层与计划不同，另有 3 处改名或合并，见 4.7。

### 4.1 Wave 0，删除或直接指向源 crate（8 模块 + 8 条 `pub use` + 1 语料）

| 原模块或语料 | 处理方式 | 目标位置 |
| --- | --- | --- |
| `interface.rs` | 整文件删除 | 无（死 trait，零有效调用） |
| `db_manager.rs` | 整文件删除 | 无（`GeoEnum` 与两方法全仓零调用） |
| `mesh_manager.rs` | 整文件删除 | 无（ArangoDB 时代注释空壳，零调用） |
| `tx_limits.rs` | 删壳迁入 `options` | `aios_increment::tx_limits` + `crate::options::data_tx_limits` |
| `tidb_manager.rs`（L59-465 `impl PdmsDataInterface`） | 删死实现段 | 剩余 `AiosDBManager` 结构体定义在 Wave 5 迁入 `src/runtime_exec/` |
| `mod.rs` 8 条 `pub use`（`ele_data`、`db_file_header`、`frozen_source`、`direct_attmap`、`direct_index`、`scosel`、`scosel_eval`、`db_hex_inspect`、`statement_check`） | 删转发，调用方直连 | 源 crate `aios_e3d_record`、`aios_scosel`、`aios_db_hex`、`aios_increment` |
| `candidate_probe.rs` | 移入 `tests` 或删无用辅助 | 仅服务测试/探针，检查调用后归入测试辅助或 `runtime_exec` 内部 |
| `pe_batch.rs`、`write_state.rs`、`task_end.rs` 中纯类型重导出 | 剥离纯类型转发 | 调用方直连 `aios_increment::{pe_batch, write_state, task_end}`，仅保留宿主胶水于 Wave 2/5 |
| `e3d_tty_parity_corpus.txt` | 归档或清理 | 全仓无活跃引用，迁入 `tests/fixtures/` 或确认后删除 |

### 4.2 Wave 1，`e3d_direct` 底层直读与路由域（29 模块）

其中前 5 个纯底层模块推荐视 Q1 决策并入 `aios-e3d-record`（或 `aios-e3d-direct`），其余 24 个归入 `src/e3d_direct/`（或纯同步读取部分随 `aios-e3d-direct` 抽离）。

| 子模块 | 目标分组 | 迁移说明 |
| --- | --- | --- |
| `refno_route`、`project_locator`、`db_generation`、`dabacon_tag_summary`、`db_file_registry` | `aios-e3d-record`（建议）或 `src/e3d_direct/` | 零 `SUL_DB`、零 `fast_model`，`db_file_registry` 仅依赖 `db_file_header` |
| `direct_store`、`direct_tree`、`direct_pipe_catalog`、`direct_spec_catalog`、`pipe_model_adapter` | `src/e3d_direct/` | 断 `direct_store -> CataDbLocator` 与 `direct_tree -> generation_root` 回边 |
| `e3d_collector`、`ele_ops`、`model_source` | `src/e3d_direct/` | 提供窗口原始元素收集与文件版本号读口 |
| `element_attributes`、`read_through` | `src/e3d_direct/` | 同处一域消解原 2 节点 `element_attributes <-> read_through` 环 |
| `uda_keys`、`uda_catalog_provider` | `src/e3d_direct/` | UDA 属性键与字典提供者 |
| `cata_closure`、`cata_closure_cache`、`cata_cascade_window`、`on_demand_db` | `src/e3d_direct/` | 合并解环，剔除对 `increment_pipeline` 的事务包装依赖与对 `dbnum_state` 的反向引用 |
| `mdb_route_directory`、`mdb_read_store`、`mdb_memory_store` | `src/e3d_direct/` | `mdb_route_directory` 直调 `aios_increment::discovery::is_candidate_db_file` |
| `project_paths`、`mdb_closure`、`mdb_membership`、`extract_family`、`update_scope` | `src/e3d_direct/` | 原 5 节点独立小环同居 `e3d_direct` 内，统一由 `mdb_scope` 子模块对外收敛 |

### 4.3 Wave 2，`store_ops` 数据面落盘与索引域（20 模块）

| 子模块 | 目标位置 | 迁移说明 |
| --- | --- | --- |
| `tree_idx`、`pe_hierarchy` | `src/store_ops/` | `tree_idx` 断开 `fast_delete` 与 `pe_hierarchy`；`pe_hierarchy` 经探针/参数解除 `TaskRegistry` 耦合 |
| `fast_delete`、`element_batch`、`persist_writer`、`mirror_spool`、`window_landing`、`increment_tail` | `src/store_ops/` | `DATA_COMMIT_SERIAL` 迁入 `store_ops`，彻底切断对 `batch_worker` 与 `projection_removal` 的回边 |
| `dbnum_state`、`dbnum_consistency`、`sesno_range`、`data_face_signature`、`database_writer_lock` | `src/store_ops/` | 库级水位、锁与落款契约，`dbnum_consistency` 剥离对 `increment_host`/`manual_update` 的依赖 |
| `embedded_surql`、`digest`、`structs`、`parse_error`、`geom_error` | `src/store_ops/` | SurrealQL 脚本与基础错误类型（`geom_error` 被 `fast_model` 14 处引用，随 `store_ops` 位于 `fast_model` 下层） |
| `storage_version_reconcile`、`storage_upgrade` | `src/store_ops/` | `storage_upgrade` 将触发重初始化的回调交给上层 `runtime_exec`，自身保留纯版本写回与状态检查 |
| `pe_batch`、`write_state`（宿主部分） | `src/store_ops/` | 仅保留带 `&SUL_DB` 或 `surreal_retry` 的宿主包装函数 |

### 4.4 Wave 3，`model_domain` 模型规划、级联与分组域（26 模块 + 7 语料）

| 子模块或语料 | 目标位置 | 迁移说明 |
| --- | --- | --- |
| `generation_root`、`generation_flight`、`model_type_scope` | `src/model_domain/` | 依靠 B1 下沉的 `ReadVia` 与 `is_loop_container_noun` 切断向 `helper` 与 `model_impact` 的回边 |
| `model_impact` + 5 个 JSON（`wnoevt_flags.json`、`plcf_flags.json`、`dictionary_change_class_attr_names.json`、`dchc_change_classes.json`、`generation_read_set.json`） | `src/model_domain/` | 属性影响矩阵与字典快照同处一域，`include_str!` 路径零修改即可随迁 |
| `window_root_plan`、`model_update_plan`、`model_coverage`、`model_root_ledger`、`model_read_route`、`model_scope_regen` | `src/model_domain/` | 将 `DeliveryUnitSummary`、`load_base_graph_on` 等纯规划类型从 `manual_update` 收归本域；`model_read_route` 不再直连 `TaskRegistry` |
| `reverse_reference`、`structural_connection`、`cable_endpoint`、`cross_db_handoff`、`rigid_motion`、`cata_dependency` | `src/model_domain/` | `cata_dependency` 与 `cross_db_handoff` 改为参数传入当前窗口/退避时钟，断 `batch_worker` 与 `startup_reconcile` 依赖 |
| `group_exec`、`group_membership`、`group_write`、`group_write_task` | `src/model_domain/` | 保持 `CONTEXT.md` 的 `GPITEM`/`SCOSEL` 与 `resolved` 序列化不变量 |
| `datacenter_delete_reader`、`datacenter_read_set`（含 `datacenter_read_set.json` 与 `name_diff_pure_metadata_snapshot.txt`）、`name_keyed_ledger` | `src/model_domain/` | 交付单元删除只读口与名称口径计算 |
| `task_change_list`、`unit_geometry_snapshot`、`unit_room_snapshot` | `src/model_domain/` | 元素变化清单与单元回执前后快照，剥离 `task_registry`/`task_history_log` 直接引用改为注入 |

### 4.5 Wave 4，`room_sync` 房间域收敛（3 模块）

| 子模块 | 目标位置 | 迁移说明 |
| --- | --- | --- |
| `room_recompute`、`room_reverse`、`room_read_through` | `src/fast_model/` 房间子域（例如 `src/fast_model/room_sync/`） | 与 `room_resident`、`room_edge_recompute`、`room_model`、`room_topology`、`room_anchor_sync` 并置；`lock_dbnum_task` 改为上层注入 |

### 4.6 Wave 5，`runtime_exec` 宿主编排收口与测试归位（29 模块 + 5 测试文件）

| 子模块 | 目标位置 | 迁移说明 |
| --- | --- | --- |
| `increment_host`、`task_registry`、`task_history_log`、`batch_failure_log`、`ingest_progress`、`task_effects`、`sweep_log`、`task_end`（宿主部分） | `src/runtime_exec/` | `increment_host` 与 `task_registry` 统一运行状态，显式传参 `worker_liveness` |
| `batch_worker`、`increment_manager`、`increment_pipeline`、`manual_update`、`dbnum_initialize`、`node_generate_ingest` | `src/runtime_exec/` | 调度、扫盘与管道编排主力，彻底位于所有领域模块之上 |
| `startup_reconcile`、`generator_reconcile`、`model_concurrency`、`model_rebuild`、`model_refresh`、`model_dbnum_ensure`、`on_demand_model`、`projection_removal`、`window_repair`、`mesh_purge` | `src/runtime_exec/` | 模型启动对账、按需单根/整库生成与投影清理锁序控制（`mesh_purge` 由 `on_demand_model` 与外部调用共享） |
| `tidb_manager`（结构体）、`db_model`、`db_tree`、`helper` | `src/runtime_exec/`（其中 `helper` 仅存级联删除与批删辅助，改名 `delete_helper`；`tidb_manager` 改名 `db_manager_host` 并合并 `db_model` 与 `db_tree` 上的 `impl AiosDBManager`） | 消除 `AiosDBManager` 跨 7 文件碎片化 `impl` |
| `direct_window_replay_parity`、`issue10_direct_add_node`、`projection_removal_contract`、`table_parity`、`core3d_reference` | `tests/` 或各对应新模块 `#[cfg(test)]` 下 | `core3d_reference` 为参考测试模型，与 4 个纯测试模块一并移出生产目录 |

### 4.7 完工时的实际归属（2026-12-08）

归属只按一条判据定：一个模块落在它引用到的最高层，下层的生产代码不点上层的名字。按这条判据，下面这些模块没有落在 4.1 到 4.6 写的位置。

| 模块 | 计划 | 实际 | 提交 |
|---|---|---|---|
| `direct_tree` | `e3d_direct` | `model_domain` | `b707de3cb` |
| `cata_closure`、`cata_closure_cache`、`on_demand_db` | `e3d_direct` | `model_domain` | `5da5b83d7` |
| `model_source` | `e3d_direct` | `fast_model` | `db18d2eca` |
| `mirror_spool`、`pe_batch`（宿主半边） | `store_ops` | `e3d_direct` | `324d332c7` |
| `fast_delete` | `store_ops` | `runtime_exec` | `cb13bbbc2` |
| `storage_upgrade` | `store_ops` | `runtime_exec` | `0ef65143e` |
| `dbnum_consistency`、`window_landing` | `store_ops` | `runtime_exec` | `627280ca8` |
| `increment_tail`（宿主半边） | `store_ops` | `model_domain` | `3f6b03b84` |
| `window_root_plan`、`model_coverage`、`cross_db_handoff` | `model_domain` | `fast_model` | `8d2d45de9` |
| `name_keyed_ledger` | `model_domain` | `fast_model` | `3ff61fe0e` |
| `task_change_list`、`unit_geometry_snapshot`、`datacenter_delete_reader` | `model_domain` | `fast_model` | `3970a719d` |
| `model_scope_regen` | `model_domain` | `runtime_exec` | `9404430e6`，第 10 节的决定 |
| `task_registry`、`task_history_log` | `runtime_exec` | `store_ops` | `e038376bb` |
| `model_concurrency` | `runtime_exec` | `model_domain` | `52bbd9d60` |

4.2 里那 5 个纯底层模块（`refno_route`、`project_locator`、`db_generation`、`dabacon_tag_summary`、`db_file_registry`）按建议进了 `crates/aios-e3d-record`。

改名与合并，照 4.6 的写法做了：

| 原模块 | 现在 | 提交 |
|---|---|---|
| `tidb_manager` 与 `db_model` | 合成 `runtime_exec::db_manager_host` | `bcacaf00c` |
| `helper` | `runtime_exec::delete_helper` | `3c753f295` |
| `direct_window_replay_parity`、`issue10_direct_add_node`、`projection_removal_contract`、`table_parity`、`core3d_reference` | 文件在 `src/runtime_exec/tests/`，只在测试构建里编译，模块路径与测试名不变 | `ee3a07106` |

`candidate_probe` 留在 `runtime_exec`。4.1 写的是移入测试或删掉，但 `manual_update` 的生产代码在用它。

拆的过程中新建的模块，计划里没有：

| 模块 | 内容 | 来处 |
|---|---|---|
| `e3d_direct::primitives` | 上层在任务入口注册进来的进度汇报口与源令牌提供者，几个纯函数 | 新建 |
| `store_ops::read_via`、`store_ops::commit_locks` | 读口的选择；数据提交串行锁与库号任务锁 | 从 `helper`、`batch_worker` 下沉 |
| `store_ops::relate_delete` | 实例关系级联删与房间归属清理的语句 | 从 `helper` 下沉 |
| `store_ops::model_connection`、`model_write_lanes`、`concurrency` | 模型面的连接、写车道、并发配额 | 后两个原在 `fast_model` |
| `model_domain::unit_rollup` | 交付单元归并的内核，41 个条目 | 从 `manual_update/rollup.rs` 抽出 |
| `model_domain::room_trigger` | 房间触发的纯判据 | 新建 |
| `fast_model::batch_queue` | 入队口的 trait，`IncrementHost` 实现它 | 新建 |
| `fast_model::rigid_republish` | 刚体前移里碰投影记录的两个函数 | 从 `rigid_motion` 上移 |
| `runtime_exec::schema_install` | 生产 schema 的安装口 | 从 `table_parity` 拆出 |
| `runtime_exec::node_model_status` | 节点模型状态与生成预检 | 原在 `fast_model` |

---

## 5. 关键解环 Seam 与跨簇回边手术清单

在实验 B 切断第一批 15 条回边（使主 SCC 从 55 降至 37）的基础上，在 `e13a00fe` 上实测需继续切断以下 46 条跨簇向上违规边，使 5 大核心领域形成严格无环 DAG（读代码 + 实测）。

1. **Wave 1 遗留向上边清零（`e3d_direct` 不得指向 `store_ops` / `model_domain` / `runtime_exec`）**。
   - `direct_tree.rs` 引用 `generation_root` 与 `group_membership`（2 边）→ 将分组根判定纯规则或 noun 谓词下沉至 `primitives` / `aios-e3d-record`。
   - `cata_closure.rs` 引用 `increment_pipeline::wrap_in_transaction` 与 `dbnum_state`（2 边）→ 事务包装改用 `aios_increment::pe_batch` 原语，水位写检查作为参数或由上层 `cata_dependency` 完成。
   - `element_attributes.rs` 与 `read_through.rs` 引用 `mirror_spool`（2 边）→ 将 `mirror_spool` 只写/缓冲契约归入 `e3d_direct` 读取通道或上提由 `runtime_exec` 注入缓冲写口。
   - `update_scope.rs` 引用 `sesno_range`（1 边）→ `sesno_range` 纯区间结构下沉至 `aios-increment` 或 `e3d_direct`。
2. **Wave 2 遗留向上边清零（`store_ops` 不得指向 `model_domain` / `runtime_exec`）**。
   - `fast_delete.rs` 引用 `batch_worker::{DATA_COMMIT_SERIAL, try_lock_dbnum_task}`（`fast_delete.rs:1212`）、`projection_removal::clear_dbnum`、`cata_dependency`、`model_read_route`（`fast_delete.rs:1229`）、`model_root_ledger`、`mesh_purge` → 将 `DATA_COMMIT_SERIAL` 锁挪入 `store_ops`，其余删除编排与任务锁上移至 `runtime_exec` 组合调用。
   - `dbnum_consistency.rs` 与 `storage_upgrade.rs` 引用 `increment_host`/`manual_update`/`task_registry`/`tidb_manager`/`model_root_ledger` → 分离纯库水位一致性计算（留 `store_ops`）与任务排队/重初始化动作（上移 `runtime_exec`）。
   - `window_landing.rs` 与 `increment_tail.rs` 引用 `cata_dependency`、`increment_pipeline`、`model_update_plan`、`batch_worker` → 纯窗口落盘数据只接收算好的待写入数据，不主动回调规划或任务上下文。
   - `pe_hierarchy.rs` 引用 `helper` 与 `task_registry` → 使用 `primitives::ReadVia` 与 `RunningBatchProbe`。
3. **Wave 3 遗留向上边清零（`model_domain` 不得指向 `room_sync` / `runtime_exec`）**。
   - `window_root_plan.rs:32` 与 `model_update_plan.rs:13` 引用 `manual_update`（如 `DeliveryUnitSummary`、`load_base_graph_on`、`build_owner_overlay`）→ 将这些纯数据结构与只读图构建函数下沉迁入 `model_domain`。
   - `window_root_plan.rs` 引用 `room_recompute`（1 处）→ 由上层 `runtime_exec` 或 `room_sync` 订阅窗口结果后判定房间重算需求。
   - `cata_dependency.rs` 与 `model_scope_regen.rs` 引用 `batch_worker::active_data_window()` / `on_demand_model` / `tidb_manager` → 在 **seam** 处以显式参数 `Option<DataWindow>` 传入，清零反向引用。
   - `cross_db_handoff.rs:556` 引用 `startup_reconcile::all_chasing_backing_off` 与 `increment_host` → 退避判定函数原本只依赖内存账本 `model_root_ledger`，直接迁入 `model_root_ledger` 即可断边。
   - `task_change_list.rs`、`model_coverage`、`datacenter_delete_reader`、`generation_root`、`model_read_route` 引用 `task_registry`/`task_history_log`/`increment_pipeline`/`increment_host`/`model_concurrency`/`helper` → 将任务元信息或探针反转作为显式依赖下沉。
4. **Wave 4 遗留向上边清零（`room_sync` 不得指向 `runtime_exec`）**。
   - `room_recompute.rs`（L1497、1781、1791）调用 `batch_worker::lock_dbnum_task`，且引用 `increment_host`/`task_registry` → 把库级任务互斥锁抽成 `store_ops` 或 `runtime_exec` 持有的注入锁守卫，房间重算只接收已加锁的上下文。

---

## 6. 分六波实施计划（Wave 0 至 Wave 5）

每波对应一个独立可合入、可独立回滚的 PR，验证全绿后再开启下一波。

1. **PR 1，Wave 0 减法清壳与死 seam 删除**。落地实验 A 改动（删 `interface.rs`、`db_manager.rs`、`mesh_manager.rs`、`tx_limits.rs`、407 行 `impl PdmsDataInterface`、8 条 `mod.rs` 转发），剥离 `pe_batch`/`write_state`/`task_end` 中的纯类型重导出，清理或归档 `e3d_tty_parity_corpus.txt` 与 `candidate_probe.rs`，同步更新 `aios-server`、`tools/aios-probes` 与 `python/` 引用。验证 `check_repo_invariants.py --check-features`、`forge check --lib --tests`、`forge check -p aios-server -p aios-probes -p aios-py` 及核心单元测试。
2. **PR 2，Wave 1 原语下沉与 `e3d_direct` 独立**。落地实验 B（建立基础原语与探测缝），随后将 29 个底层直读/路由模块拆出至目标 crate（`aios-e3d-record` / `aios-e3d-direct`）与 `src/e3d_direct/`，切断 Wave 1 全部向上违规边，迁移 `tests/refno_native_guards.rs` 与 `increment_manager/tests/part1.rs` 中的 `include_str!` 路径。验证主 SCC 降至 37 以下且 `fast_model -> runtime_exec` 为 0。
3. **PR 3，Wave 2 迁出 `store_ops` 数据面与 `tree_idx`**。将 20 个存储与索引模块迁至 `src/store_ops/`，将 `DATA_COMMIT_SERIAL` 与纯水位一致性下沉，上移投影清理编排。验证 `tree_idx` 与 `fast_delete` 的 `kv-mem` 集成测试全绿且 `store_ops` 零向上引用。
4. **PR 4，Wave 3 迁出 `model_domain` 规划、级联与分组**。将 26 个模型域模块及 7 个 JSON/TXT 语料文件迁至 `src/model_domain/`，把 `DeliveryUnitSummary` 等规划类型从 `manual_update` 下沉，收敛 `group_membership` 外部引用至 `aios-server` 与 `python/`。验证全套增量契约测试（`tests/increment_edge_cases.rs`、`tests/increment_c3_and_room_e2e.rs`、`tests/db8000_*`）全绿。
5. **PR 5，Wave 4 收敛 `room_sync` 至 `fast_model` 房间域**。将 `room_recompute`、`room_reverse`、`room_read_through` 迁入 `src/fast_model/room_sync/`，把 `lock_dbnum_task` 锁守卫上移至 `runtime_exec`。验证 `aios-server` 房间回归测试与 `room_recompute` 测试全绿。
6. **PR 6，Wave 5 收口 `runtime_exec` 并彻底删除 `src/data_interface`**。将剩余 26 个调度模块与 `mesh_purge` 合并迁入 `src/runtime_exec/`，收拢 `AiosDBManager` 的 `impl` 至最多 2 个内聚文件，将 4 个纯测试模块归入 `tests/`，迁移所有硬编码路径守卫与脚本，删除 `src/data_interface/` 与 `src/lib.rs` 的 `pub mod data_interface;`，跑完第 8 节全套机械验收门禁。

---

## 7. 硬编码路径守卫、脚本、文档与 ADR 同步清单

1. **Rust 源码路径守卫与 `include_str!` 测试**（`e13a00fe` 读代码核对）。
   - [src/data_interface/mod.rs](file:///Users/dongpengcheng/work/plant-code/gen-model/src/data_interface/mod.rs) L324-557：`legacy_pdms_io_guard`、`legacy_parse_pdms_db_guard` 与 `sys_metadata_has_no_bootstrap_of_its_own`（读取 `src/data_interface/manual_update.rs`）→ 迁至 `tests/repo_source_guards.rs`（或 `src/runtime_exec/mod.rs`），更新文件路径指向 `src/runtime_exec/manual_update.rs`。
   - `tests/refno_native_guards.rs:18`（`include_str!("../src/data_interface/refno_route.rs")`）→ Wave 1 时更新为新路径。
   - `src/data_interface/increment_manager/tests/part1.rs:150`（`include_str!("../../dabacon_tag_summary.rs")`）→ Wave 1 时更新为新路径。
   - `src/data_interface/on_demand_model.rs:1790`、`model_dbnum_ensure.rs:930`、`helper.rs:1201`、`pe_hierarchy.rs:722` 等源码文本匹配契约测试 → 同步更新函数路径或改为对行为接口的测试。
2. **仓库脚本**（`e13a00fe` 实测）。
   - `scripts/check-production-no-legacy.ps1:6`（列出 `'src/data_interface'` 扫描根目录）→ 改为新顶层目录及新建 crate。
   - `scripts/Rollback-IncludedProjectScanScope.ps1:19,24`（校验 `src/data_interface/project_paths.rs` git blob）→ 随 Wave 1 更新路径或标注历史脚本。
   - `scripts/Check-LegacyPdmsIo.ps1:13`、`scripts/Check-LegacyParsePdmsDb.ps1:13`、`scripts/e3d/reconcile_noun_granularity.py:8` 与 `scripts/e3d/increment_suite/manifest.d/*.json` → 更新注释引用路径至 `model_domain` / `runtime_exec`。
3. **领域不变量与文档**（读代码）。
   - [CONTEXT.md](file:///Users/dongpengcheng/work/plant-code/gen-model/CONTEXT.md) 第 5 行将 `data_interface::refno_route::refno_dbnum()` 更新为新模块/crate 路径。
   - `docs/adr/` 中记录 `src/data_interface/*` 的既有 ADR（包括 ADR-002、003、010、012、032、035、053、055、056、058、061、072、076、077、079、085、089、090、103、107、114）按 Q3 决定附加路径映射表或索引说明。

---

## 8. 机械验收门槛清单

Wave 6 收尾后，以下全部检查必须一次性通过才算完工。

1. **目录与引用清零**。`test ! -d src/data_interface` 为真；`rg -n "data_interface" src/ crates/ tests/ tools/ scripts/` 在源码与可执行脚本中返回 0 条活跃引用。
2. **依赖图与表面积**。用本次盘点脚本复测新顶层目录间生产 SCC 数量为 `0`；`fast_model` 对 `runtime_exec` 的引用数为 `0`；`PdmsDataInterface` 引用数为 `0`。
3. **仓库机械守卫**。`python3 scripts/check_repo_invariants.py --check-features` 退出码 `0`。
4. **Workspace 全量编译**。`forge check --lib --tests`、`forge check -p aios-server`、`forge check -p aios-probes`、`forge check -p aios-py` 均退出码 `0`。
5. **契约与回归测试**。运行 `forge test --lib` 与集成测试套件（至少覆盖 `refno_native_guards`、`increment_edge_cases`、`increment_c3_and_room_e2e`、`db8000_two_delete_fixture`、`db8000_session_pairs` 及迁移后的 `legacy_*_guard` / `sys_metadata_has_no_bootstrap_of_its_own`），全部通过。

---

## 9. 待确认问题（请在 Plannotator 中批注）

### Q1. 目标物理形态选择（实验 C 后续拍板）

- **推荐选项 A（混合分层，性价比最高）**。把完全无 `SUL_DB`、无 `fast_model` 的底层路由与纯文件读取原语（`refno_route`、`project_locator`、`db_generation`、`dabacon_tag_summary`、`db_file_registry` 及纯 E3D 收集器）并入现有 `aios-e3d-record` 或新建 1 个 `aios-e3d-direct` crate；将 `store_ops`、`model_domain`、`fast_model/room_sync`、`runtime_exec` 保留为根包 `aios-database` 内的顶层深 **module**。理由是可避免为强耦合 `SUL_DB` 的模块额外承担 57s `sync_workspace_hack` 与 4 处清单维护税，同时核心纯读原语仍享 1.33s 单独检查速度。
- **备选选项 B（多 crate 拆分）**。将 `e3d_direct`、`store_ops`、`model_domain` 全部拆成独立 workspace crate。代价是需修改多处 `HACK_CONSUMERS`、`pure_crates` 白名单与跨 crate 特性对齐，且因 `SUL_DB` 全局静态仍在 `aios_core`，无法获得纯 crate 编译隔离红利。

### Q2. 外部消费方迁移节奏与 `aios-py` 同步门禁

- **推荐选项 A（同波次直迁 + 同步门禁 `aios-py`）**。遵循“迁移调用方并当波删除旧接口”，不保留任何 `data_interface` 过渡 `pub use` 别名；既然远端 `1d0f6841` 已恢复 `aios-py` 编译通过，后续每个 PR 均需同步更新 `aios-server`、`tools/aios-probes` 与 `python/` 的 4 个文件 98 处引用，并跑 `forge check -p aios-py` 防止再度漂移。
- **备选选项 B（仅保证 `default-members` 或保留过渡重导出）**。每波只在 `aios-database`/`aios-server`/`aios-probes` 改路径，或在根 `lib.rs` 保留 1 个波次的 `#[deprecated] pub use`。

### Q3. 领域词汇表 `GLOSSARY.md` 与历史 ADR 更新策略

- **推荐选项 A（新建 `GLOSSARY.md` + 修订 `CONTEXT.md` + 为历史 ADR 加集中映射索引）**。新建 `GLOSSARY.md` 固化本轮拆分出的 6 个深 **module** 域名及 `/codebase-design` 术语映射，更新 `CONTEXT.md` 中 `refno_route` 路径；历史已定稿 ADR 不逐篇改写正文，而是在 `docs/adr/README.md`（或新路径映射表）记录旧 `src/data_interface/*` 到新位置的对应关系。
- **备选选项 B（只改 `CONTEXT.md`）**。不新建 `GLOSSARY.md`，仅同步更新 `CONTEXT.md` 与受影响脚本。

### Q4. 实施启动点确认

- **推荐选项 A（从 PR 1 Wave 0 开始，直接落地已验证的实验 A + 实验 B1 原语下沉准备）**。PR 1 风险最小、已做过完整原型实测（净减 695 行且全绿），可立即清理死代码并验证所有消费方。
- **备选选项 B（先跳过 Wave 0 死代码清壳，先抽某一个特定子域）**。例如先单独抽离 `tree_idx` 或 `group_membership`。
---

## 10. Wave 3 执行记录（2026-12-08）

实测，分支 `dissolve-data-interface`，Windows，`RUST_MIN_STACK=16777216`。

| 提交 | 内容 | 向上引用 |
|---|---|---:|
| `1b7c7504a` | 26 个模块和 7 个数据文件搬到 `src/model_domain/`，不改行为 | 26 |
| `c873ecab6` | 修第 1 波留下的护栏路径（`e3d_direct/e3d_collector.rs`） | 26 |
| `1950198fd` | `all_chasing_backing_off` 挪进 `model_root_ledger` | 25 |
| `eb5bd53e5` | `DATACENTER_DELETE` 定义挪到 `datacenter_delete_reader` | 24 |
| `b1ea48ec9` | 控制面类型直接从 `aios-increment` 取 | 23 |
| `cb16aeb11` | 数据窗口作为参数传入 `cata_dependency` 的两个入口 | 21 |
| `3636a2839` | 房间触发的 9 个纯判据挪到 `model_domain::room_trigger` | 13 |
| `068dcfef0` | `task_change_list::attach_to_task` 改用回调报条数 | 12 |

每个提交都过了 `forge check --lib --tests` 和库单测。库单测 2818 条：2814 过，1 条失败，3 条忽略。失败的是 `the_generation_read_set_mirrors_e3d_model_and_the_model_side_modules`，搬之前就失败，主线 CI 上也失败（GitHub #408 那条线）。

「向上引用」指 `src/model_domain/` 的非测试代码里出现的 `crate::data_interface::<模块>`，按出现次数数。

### 还剩 12 处，建议的切法

| 指向 | 处数 | 在哪 | 建议 |
|---|---:|---|---|
| `manual_update` | 5 | `model_update_plan.rs` 4，`window_root_plan.rs` 1 | `DeliveryUnitSummary`、`load_base_graph_on`、`build_owner_overlay`、`propagate_deletes_to_descendants`、`merge_net_change_details` 都在 `manual_update/rollup.rs`（1866 行）。这个文件的生产代码还引用 `increment_host`、`batch_worker`、`increment_manager`、`increment_pipeline`、`node_generate_ingest`、`tidb_manager` 各 1 次，所以不能整文件搬。要先把这 5 项和它们用到的类型拆成一个纯模块，再搬进模型域 |
| `increment_host` | 3 | `cross_db_handoff.rs`、`model_coverage/reconcile.rs`、`model_scope_regen.rs` | 都是拿 `IncrementHost` 入队或等待。改成返回「要入队的批」，由调用方入队；或在模型域定一个小 trait，宿主实现它 |
| `on_demand_model`、`tidb_manager`、`batch_worker` | 3 | 都在 `model_scope_regen.rs` | 这个模块是执行体，不是规划。建议把它留给 Wave 5 的 `runtime_exec`，不进模型域。这样连同它的 1 处 `increment_host` 一起消掉 4 处 |
| `model_concurrency` | 1 | `model_coverage/reconcile.rs` | 只是记一次 Surreal 读耗时。把记耗时的函数和它的计数器下沉到 `store_ops`，或改成调用方传回调 |

测试代码里另有 9 处向上引用（`manual_update` 5、`increment_host` 3、`increment_pipeline` 1），没有计入上表。

### 前两波留下的

实测（搬迁前）：`src/store_ops/` 还有 53 行引用 `data_interface`，`src/e3d_direct/` 还有 14 行。第 2 节和第 6 节写的「零向上引用」还没有达到。

### 决定（2026-12-08）：`model_scope_regen` 归 `runtime_exec`

用户定的。它是执行体，不是规划。第 4.4 节原来把它列在 Wave 3，现在改列 Wave 5。它先回到 `src/data_interface/`，等 Wave 5 随其余宿主模块一起进 `src/runtime_exec/`。模型域里没有模块引用它，所以搬回去不产生新的向上引用。这一步消掉 4 处，剩 8 处。
## 11. Wave 4、Wave 5 执行记录与剩余工作（2026-12-08）

| 提交 | 内容 |
|---|---|
| `9404430e6` | `model_scope_regen` 改归 `runtime_exec`（见第 10 节的决定） |
| `8f926caab` | Wave 4：`room_recompute`、`room_reverse`、`room_read_through` 搬到 `src/fast_model/room_sync/` |
| `6c8e65f6e` | Wave 5：`src/data_interface/` 整个改名为 `src/runtime_exec/`，引用全部改写 |

### 现在的目录（实测）

| 目录 | 模块数 |
|---|---:|
| `src/e3d_direct/` | 25 |
| `src/store_ops/` | 24 |
| `src/model_domain/` | 26 |
| `src/fast_model/room_sync/` | 3 |
| `src/runtime_exec/` | 35 |

`src/data_interface/` 已不存在。`src`、`crates`、`tools`、`scripts`、`python`、`examples` 里没有 `data_interface` 这个名字。`tests/fixtures/` 里还有 14 处，都在历史补丁和一份说明里，没有改。

### 第 8 节门槛的状态

| 门槛 | 状态 |
|---|---|
| 8.1 目录与引用清零 | 达到 |
| 8.2 层间无环，`fast_model` 对 `runtime_exec` 的引用为 0 | **没达到**，见下表 |
| 8.3 `check_repo_invariants.py` | 通过。`--check-features` 失败，主线上同样失败 |
| 8.4 编译 | `forge check --lib --tests` 通过 |
| 8.5 测试 | 库单测 1 条失败，是搬之前就失败的读取集合镜像护栏 |

### 8.2 的实测：层间向上引用 169 处

口径：非测试代码里的 `crate::<层>::<模块>`，按出现次数数。层的高低是 `e3d_direct` < `store_ops` < `model_domain` < `fast_model` < `runtime_exec`。五层现在都在一个环上。

| 从 | 到 | 处数 | 主要指向 |
|---|---|---:|---|
| `fast_model` | `runtime_exec` | 42 | `increment_host` 12，`task_registry` 9，`batch_worker` 6 |
| `model_domain` | `fast_model` | 36 | `e3d_model_service` 21，`model_memory_store` 8 |
| `store_ops` | `model_domain` | 21 | `cata_dependency` 10，`model_root_ledger` 5，`model_read_route` 5 |
| `store_ops` | `runtime_exec` | 20 | `increment_host` 8，`manual_update` 3，`task_registry` 3 |
| `store_ops` | `fast_model` | 17 | `aabb_tree` 4，`room_anchor_sync` 3，`model_write_lanes` 3 |
| `e3d_direct` | `store_ops` | 10 | `parse_error` 7，`mirror_spool` 2，`pe_batch` 1 |
| `model_domain` | `runtime_exec` | 8 | `manual_update` 5，`increment_host` 2，`model_concurrency` 1 |
| `e3d_direct` | `runtime_exec` | 7 | `batch_worker` 的两个进度函数 |
| `e3d_direct` | `model_domain` | 4 | `cata_dependency` 2 |
| `e3d_direct` | `fast_model` | 4 | `spatial_discipline` 2 |

复测命令：`python output/wave3/layer_edges.py .`（脚本在本机 worktree 的忽略目录里，没有进仓库）。

### 还没做的

1. 上表 169 处向上引用。这是剩下的主要工作，每一组都要先定反转的做法。
2. 第 6 节第 6 项的整理：`AiosDBManager` 的 `impl` 收到最多 2 个文件，4 个纯测试模块归入 `tests/`，`legacy_*_guard` 迁到 `tests/repo_source_guards.rs`。
3. 第 7 节的文档：ADR 里的旧路径，`.github/context-cold.md`，`DbOption*.toml` 里的注释。
4. 读取集合镜像护栏（GitHub #408）。
5. 这条分支还没有提 PR 合入 `refactor`。

## 12. 层间引用清理的执行记录与下一步计划（2026-12-08）

本节末尾的计划已经做完，结果在第 13 节。下面是当时的记录，原样保留。

结论：目录拆解做完了，分层还没闭合。层间向上引用从 169 处降到 30 处，`e3d_direct` 已经没有向上引用。分支头 `e038376bb`。

### 第 8 节门槛的状态（在 `e038376bb` 上实测）

| 门槛 | 状态 | 依据 |
|---|---|---|
| 8.1 目录与引用清零 | 达到 | `src/data_interface` 不存在；`src/ crates/ tests/ tools/ scripts/` 里的 14 处提及全在 `tests/fixtures` 的数据文件里 |
| 8.2 层间无环，`fast_model` 对 `runtime_exec` 的引用为 0 | 没达到 | 向上引用 30 处，`store_ops`、`model_domain`、`fast_model`、`runtime_exec` 还在一个环上；`fast_model -> runtime_exec` 7 处。`PdmsDataInterface` 引用 0 |
| 8.3 仓库机械守卫 | 不带 `--check-features` 通过，带上退出码 1 | 第三方包的特性差异，特殊包（`aios_core`、`surrealdb`）差异为 0；主工作区同样是 1，不是这条分支带来的 |
| 8.4 编译 | 达到 | `forge check --lib --tests` 与三个包的检查退出码 0 |
| 8.5 测试 | 库单测 2815 过、1 条失败；集成测试 64 条全过 | 失败的是读取集合镜像护栏（GitHub #408），主线上同样失败 |

门槛之外：`check-production-no-legacy.ps1` 通过，Python 套件 60 条通过，`forge check --examples` 只有 `mbd_object_respond` 不过（它用的 `web_service` 早已不在）。

### 这一段做了什么（`bd177a25f` 之后 15 个提交）

口径与第 11 节相同（`output/wave3/layer_edges.py`）。139 处按做法分：

| 做法 | 降了多少 |
|---|---|
| 整个模块按实际依赖换层（16 个模块） | 103 |
| 小件从定义处直接取（任务锁、`DataPhase`、常量、测试钩） | 20 |
| 下层不再点名增量宿主（改收控制面，或 `fast_model::batch_queue::BatchQueue`） | 9 |
| CATA 闭包的进度汇报改走下层自己的汇报口 | 7 |

**与第 4 节目标表不同的地方。** 下面 16 个模块的归属按实际依赖定了，没有按第 4 节的表。换之前用模块级依赖图（`output/wave3/module_graph.py try`）试算过，新增的向上引用为 0 才换。

| 模块 | 计划里在 | 现在在 | 理由 |
|---|---|---|---|
| `pe_batch`、`mirror_spool` | store_ops | e3d_direct | 读透通道在用，自己不依赖上层（第 5 节第 1 条允许） |
| `cata_closure`、`cata_closure_cache`、`on_demand_db` | e3d_direct | model_domain | 与 `cata_dependency` 互相调用，还写 `parse_error` 台账 |
| `direct_tree` | e3d_direct | model_domain | 它用生成根与分组的规则，下层没人用它 |
| `fast_delete`、`storage_upgrade` | store_ops | runtime_exec | 是编排，要拿任务锁、调宿主（第 5 节第 2 条的方向） |
| `model_concurrency` | runtime_exec | model_domain | 不依赖任何层，被下层用 |
| `window_root_plan`、`model_coverage`、`cross_db_handoff`、`name_keyed_ledger` | model_domain | fast_model | 它们调用模型服务与内存库，模型服务也调用它们 |
| `model_source` | e3d_direct | fast_model | 它从模型服务取 MDB 成员清单 |
| `task_registry`、`task_history_log` | runtime_exec | store_ops | 进程级的任务表，各层都读，自己不依赖上层；与任务锁 `commit_locks` 放在一起。第 3 节的图把「任务账本」画在 runtime_exec，这一条与图不同 |

**顺带修掉的缺陷。** Wave 1 加的「有没有数据批次在跑」探针从没人注册，这条分支上它一直回答「没有」。`24f39505d` 先补了注册，`e038376bb` 随任务登记表下沉把探针删掉、恢复成直接调用。教训：用注册式探针切依赖，必须同时有一条测试验注册。现存的一个（依赖进度汇报口）在进入任务域之前注册，有测试钉着顺序。

### 剩下的 30 处

| 组 | 处数 | 在哪 |
|---|---|---|
| `store_ops -> model_domain / runtime_exec` | 10 | `dbnum_consistency` 4，`window_landing` 3，`increment_tail` 2，`dbnum_state` 1 |
| `model_domain -> fast_model` | 6 | `direct_tree` 2（`LineageStep`），`datacenter_delete_reader`、`rigid_motion`、`task_change_list`、`unit_geometry_snapshot` 各 1 |
| `model_domain / fast_model -> manual_update` | 5 | `model_update_plan` 4，`window_root_plan` 1，都是汇总核心（净变更、属主图、单元汇总） |
| `fast_model -> runtime_exec` 其余 | 6 | `node_model_status` 3，`helper` 的两个函数 2，清理权限令牌 1 |
| `store_ops -> fast_model` | 3 | `read_via` 用写车道 |

### 下一步计划

**阶段 A：把 30 处切到 0。** 七个单元，每个单元编译检查后单独提交，每两三个单元跑一次全量库单测再推送。完成判据：`layer_edges.py` 报 0，环上的层为空。

| 单元 | 处数 | 做法 | 侵入程度 |
|---|---|---|---|
| A1 | 3 | `node_model_status` 整个换到 runtime_exec，下层没人用它 | 只改路径 |
| A2 | 7 | `dbnum_consistency`、`window_landing` 整个换到 runtime_exec（A1 之后下层没人用它们） | 只改路径 |
| A3 | 3 | `session_time_rfc3339` 下沉到 `primitives`；当前任务的源令牌改由任务域入口注册的提供者给，与进度汇报口同一处注册、同样带测试；`increment_tail` 换到 model_domain | 两处小改加一次换层 |
| A4 | 3 | 写车道 `model_write_lanes` 与 `concurrency` 下沉到 store_ops，其中开连接的那一处改成传入 | 两个模块换层加一处签名 |
| A5 | 5 | 把 `manual_update/rollup.rs` 里的汇总核心抽成 `model_domain::unit_rollup`：41 个条目、948 行，只依赖模型域及以下（`output/wave3/item_closure.py` 实测）；原处 `pub use` 保持路径 | 这一阶段最大的一刀 |
| A6 | 6 | `LineageStep`、`owner_chain_t` 下沉；`unit_geometry_snapshot`、`datacenter_delete_reader` 换到 fast_model；`rigid_motion` 里碰投影几何的函数随使用者上移，纯类型留下 | 小 |
| A7 | 3 | `helper` 的两个渲染函数下沉到 store_ops；清理权限令牌的类型挪到内存库模块，用源码护栏保证只有 `projection_removal` 构造它 | 小 |

**阶段 B：第 6 节第 6 项的整理。**

1. `AiosDBManager` 的 `impl` 现在散在 4 个文件（`db_model`、`increment_manager`、`manual_update`、`on_demand_model`），计划要求最多 2 个。
2. 只为测试存在的 5 个模块还在 `src/runtime_exec`：`direct_window_replay_parity`（1596 行）、`core3d_reference`（509）、`issue10_direct_add_node`（232）、`table_parity`（181）、`projection_removal_contract`。按第 4 节移到 `tests/` 或对应模块的 `#[cfg(test)]` 下。
3. `legacy_*_guard` 与 `sys_metadata_has_no_bootstrap_of_its_own` 在 `src/runtime_exec/mod.rs`。第 7 节允许这个位置，不动。

**阶段 C：三处原有的红。** 第 8 节按字面要求全绿，这三处不是本分支带来的，要定怎么处理。

1. 读取集合镜像护栏（#408）。本地有修复分支 `fix/read-set-runtime-union-408`。建议并进来。
2. `check_repo_invariants.py --check-features`。先查明这 26 条差异是不是只在 Windows 目标上出现，是的话在门槛里写明在哪个平台上跑。
3. 示例 `mbd_object_respond`。不在门槛里，建议单独删或修。

**阶段 D：文档与合入。**

1. 第 3 节的图与第 4 节的表按上面 16 个模块的实际归属改写。
2. 第 7 节的文档：还在用的文档里的旧路径（`.github/context-cold.md`、`DbOption*.toml` 的注释、活着的 ADR）。历史记录与 `verification/` 下的快照不改。
3. 第 8 节全套门槛在最终头上一次跑完，结果写进本节。
4. 提 PR 合入 `refactor`。

### 风险

- A5 搬动 948 行，源码文字护栏可能钉着 `rollup.rs` 里的片段，要跟着改。
- A3 新增一个注册式提供者。注册点与测试照进度汇报口的做法来，不再出现漏注册。
- 每次换层都会改 `aios-server`、`aios-probes`、`aios-py` 里的路径，靠三个包的编译检查兜住。按目录清单扫描的检查（`check-production-no-legacy.ps1`）要跟着改清单，`41d87af78` 补过一次。

---

## 13. 完工记录（2026-12-08）

结论：拆解做完了，分层闭合了。层间向上引用从 169 处降到 0，五层没有一层在环上。库单测第一次全绿。门槛在代码头 `83650c62d` 上跑，它之后只有文档提交。

### 第 8 节门槛（在 `83650c62d` 上实测）

| 门槛 | 状态 | 依据 |
|---|---|---|
| 8.1 目录与引用清零 | 达到 | `src/data_interface` 不存在。`src/ crates/ tests/ tools/ scripts/` 里 14 处提及全在 `tests/fixtures` 的历史补丁与说明里，代码与脚本里 0 处 |
| 8.2 层间无环 | 达到 | 向上引用 0 处，环上的层为空，`fast_model -> runtime_exec` 0 处，`PdmsDataInterface` 0 处 |
| 8.3 仓库机械守卫 | 达到，有一处要说明 | `check_repo_invariants.py` 退出码 0（4349 个文件）。`--check-features` 按生成平台（`--features-target aarch64-apple-darwin`）退出码 0，差异 0 条；在本机 Windows 上不带参数退出码 1，见下文 |
| 8.4 编译 | 达到 | `forge check --lib --tests` 退出码 0；`-p aios-server -p aios-probes -p aios-py` 退出码 0 |
| 8.5 测试 | 达到 | `forge test --lib` 退出码 0：2817 过、0 失败、3 忽略。集成测试 5 个文件 64 条全过。`legacy_pdms_io_guard`、`legacy_parse_pdms_db_guard`、`sys_metadata_has_no_bootstrap_of_its_own` 共 7 条在库单测里，全过 |

门槛之外：`check-production-no-legacy.ps1` 通过；Python 套件 60 条通过（跳过 1 条）；`forge check --examples` 只有 `mbd_object_respond` 不过，与主线相同。

**8.3 的说明。** `--check-features` 用 `cargo tree` 按宿主平台解特性，而 `aios-workspace-hack` 是在 macOS 上生成的。同一棵树按三个平台各跑一次：`aarch64-apple-darwin` 0 条差异，`x86_64-unknown-linux-gnu` 1 条（`mio`），Windows 宿主 26 条，特殊包差异都是 0。`refactor` 头（`e13a00fe1`）在 Windows 上同样是 26 条，不是这条分支带来的。`b00064470` 给两个脚本加了指定平台的参数，不带参数时行为不变。复测：`python scripts/check_repo_invariants.py --check-features --features-target aarch64-apple-darwin`。

**8.2 的复测。** 口径已经进仓库：`python scripts/check_repo_invariants.py` 现在会检查层的方向（`e26345e8e`）。两条规则：下层的生产代码不写 `crate::<上层>::`；也不写一个自己引用了上层的根级模块。第二条在加进去的当时抓到一处：`fast_model::spatial_rooms` 经 `crate::query_service` 间接依赖 `runtime_exec`，`fdf0bef88` 修掉。这条检查在 Windows CI 的守卫步骤里会跑。

### 第 12 节之后做了什么（`64cf76057` 之后 21 个代码提交）

| 阶段 | 提交 | 内容 | 向上引用 |
|---|---|---|---:|
| A1 | `bfa186a7a` | `node_model_status` 换到 runtime_exec | 30 → 27 |
| A2 | `627280ca8` | `dbnum_consistency`、`window_landing` 换到 runtime_exec | 27 → 20 |
| A3 | `3f6b03b84` | 源令牌改由任务入口注册的提供者给；`increment_tail` 换到 model_domain | 20 → 17 |
| A4 | `3e2c2baf3` | 写车道、并发配额、开连接的函数下沉到 store_ops | 17 → 14 |
| A5 | `02ce026c3` | 归并内核 41 个条目抽成 `model_domain::unit_rollup` | 14 → 9 |
| A6 | `7d25b989e`、`8416af2c9`、`3970a719d` | `LineageStep` 下沉；刚体前移的记录半边上移；三个模块换到 fast_model | 9 → 3 |
| A7 | `c0178d1d0`、`a5f4755ac` | 删除语句下沉到 `store_ops::relate_delete`；删除凭证的类型挪到存储模块 | 3 → 0 |
| 护栏 | `663e5bc06`、`a7a5d4717` | 35 处源码护栏把 `unit_rollup.rs` 加进所读的文本（提交说明里写成了 36）；按目录清单扫描的检查补 4 个文件 | |
| B | `bcacaf00c`、`3c753f295`、`ee3a07106` | 管理器的定义与构造合成 `db_manager_host`；`helper` 改名 `delete_helper`；5 个测试模块移到 `runtime_exec/tests/`，拆出 `schema_install` | |
| C | `23bb0870e`、`2fcdb13e7`、`b00064470` | 读取集合镜像跟上 e3d-model；快照头的计数；特性检查可指定平台 | |
| 门槛外的收口 | `fdf0bef88`、`e26345e8e`、`83650c62d` | 房间对齐判据挪回 fast_model；层方向检查进守卫脚本；6 个配置文件注释里的旧路径 | |

文档：第 3 节的图与表改写，新增 4.7（实际归属）与 `docs/adr/README.md`（133 个旧路径的去向，由 git 改名记录生成）。

### 与第 12 节计划的出入

| 项 | 计划 | 实际 | 原因 |
|---|---|---|---|
| A4 | 开连接的那一处改成传入 | 开连接的函数下沉成 `store_ops::model_connection`，读连接池与写车道共用 | 函数只读配置和连库，没有上层依赖；传入要改两条调用链的签名 |
| A6 | `owner_chain_t` 下沉 | `task_change_list` 整个换到 fast_model，`owner_chain_t` 不动 | 模块图试算没有新增向上引用；`owner_chain_t` 的位置有源码护栏钉着 |
| A7 | 只有删除入口能造删除凭证 | 还是只有它能造，但保证的方式变了：原来靠私有字段（编译期），现在靠护栏 `only_the_removal_entry_issues_the_authority`（测试期） | 同一个 crate 里可见性限定不到上层的某一个模块 |
| B1 | `impl AiosDBManager` 最多 2 个文件 | 5 个：定义与构造（`db_manager_host`）、扫盘（`increment_manager`）、手动更新（`manual_update`）、按需模型（`on_demand_model`）、批处理看门狗（`batch_worker`） | 后四个各是一个独立子系统或后台入口，均直接操作管理器字段；收成 2 个文件要么产生巨型单文件，要么把方法改成带 `&AiosDBManager` 参数的自由函数，耦合不变。五个文件都在最上层，计划要消掉的跨层散落已经没有了 |
| B2 | 5 个模块移到 `tests/` 或 `#[cfg(test)]` | 移到 `src/runtime_exec/tests/`。`table_parity` 里的 `init_schema_on` 拆成生产模块 `schema_install` | 探针 `initialize_ams_dbnums` 在用这个函数；它们用到 crate 内部接口，进不了顶层 `tests/` |
| C1 | 并入 #408 的修复分支 | 没有并。修的是另一处 | #408 的 11 个名字 `refactor` 上已经有了。护栏红的原因是 e3d-model `37944b5`（2026-12-06）去掉了 `DBNO`、`PROJ`，这边的镜像没有跟。第 11、12 节把它记成 #408 是记错了 |
| C3 | 示例 `mbd_object_respond` 删或修 | 没有动 | 不在门槛里；它用的 `web_service` 与 `axum` 依赖早已不在 |
| D2 | `.github/context-cold.md` 的旧路径 | 没有动 | 它是 SigMap 生成的文件，上次生成在 2026-09-19（8.49.2）。本机装的是 8.77.1，重生成会改写所有生成的上下文文件，不只是路径。要不要重生成由人定 |
| Q3 | 新建 `GLOSSARY.md` | 没有建，只建了 `docs/adr/README.md` | 五层的职责已经写在第 3 节，层的方向由守卫脚本检查；`CONTEXT.md` 里的 `refno_route` 路径早已改过 |

### 风险与后续

- 删除凭证从编译期保证退到了测试期保证。护栏扫的是整个 `src/`，删掉这条测试就没有保证了。
- 层方向检查在 `e483734a7` 已改成只屏蔽 `#[cfg(test)]` 项并支持 `use crate::{a, b}`、`super::` 越界链与根级再导出，原盲区已关闭。
- `tidb_manager`、`helper`、`db_model` 这三个模块名没有了，还没合入的分支改到它们会冲突。
- e3d-model 的读取集合再变，镜像护栏会再红。这是它的用处。这次改了三处：`generation_read_set.json`、条数断言、快照头。
- `aios-workspace-hack` 在 Linux 上差 1 条、Windows 上差 26 条，只影响编译缓存的命中，不影响行为。要三个平台都是 0，生成脚本得按平台分段写依赖，这次没做。

---

## 14. 审后加固与大环拆解收口（2026-12-08）

基于 `d90a021fa` 之后追加两批收口：第一批 `b555ead54..e483734a7` 修复审后问题并补全层检查覆盖；第二批 Waves 1–4 清理残留失效目标并拆解 `runtime_exec` 与 `fast_model` 内部大环。

### 第一批：审后 7 项修复（`b555ead54..e483734a7`）

| 提交 | 内容 |
|---|---|
| `b555ead54` | 恢复 Wave 1 从 `helper` 意外删掉的 6 条测试与断言 |
| `7a8643d87` | 修复停滞看门狗将 `worker_liveness` 写死为 `(true, Some(0))` 的回归缺陷，并补充源码护栏 |
| `9946c974b` | 将 `e3d_direct::ele_ops` 中隐藏在测试模块后的 `ElementRows::hierarchy` 向上引用迁至 `store_ops::tree_idx::Element::from_pe` |
| `fc7dab622` | 将 `fmt_elapsed` 从 `bootstrap` 移至 `bench_probe`，切断 `fast_model` 经由根重导出对顶层的间接依赖 |
| `269717eee` | 加固 `RemovalAuthority` 构造护栏并把 `model_connection` 纳入连接宽度护栏 |
| `7ce9041f1` | 删除 `model_domain::model_read_route` 中已无调用方的 `route_for_with` |
| `e483734a7` | 重写 `check_repo_invariants.py` 的 `check_layer_direction`，只屏蔽 `#[cfg(test)]` 项并支持分组导入、`super::` 越界链与根重导出 |

### 第二批：失效目标清零与内部大环拆解（Waves 1–4）

| 提交 | 波次 | 内容 | 结构变化 |
|---|---|---|---|
| `c8fcb9970` | Wave 1 | 删除引用退役 `web_service` 的 `examples/mbd_object_respond.rs` 与死测试目录 `src/test/test_gen_model/`，移除 `cata_model.rs` 失效 `init_chrome_tracing` 调用，将 `src/test` 纳入 `#[cfg(test)]`，清理 `increment_host.rs` 最后 1 处 `data_interface` 注释及 `runtime_exec/mod.rs` 孤立注释 | `extra-features` 与 `--examples` 恢复全绿；`src/ crates/ tools/ python/ scripts/` 字面提及归 0 |
| `b6672669f` | Wave 2A | 将 `task_context.rs` 升格为 `runtime_exec` 纯叶模块并迁入 `WorkerLiveGuard`、`worker_liveness`、`TaskEnv` 与 `DURABLE_FLUSH_BUDGET`，同步更新全部调用方及 9 处 `include_str!` 路径守卫 | 切断所有内部模块对 `batch_worker` 的任务上下文回边 |
| `600173719` | Wave 2B | 将 `delete_helper` 事务包装改走 `e3d_direct::primitives`，解除 `generator_reconcile <-> startup_reconcile` 互指 | `delete_helper` 内部出度清零，`runtime_exec` 主 SCC 降至 19 节点 |
| `964803700` | Wave 2C | 抽出零 `runtime_exec` 依赖的 `batch_types.rs`（批次/单元状态类型、文件候选、数据支撑探针、反向索引语句构造、按需模型状态/锁），将 `root_failure_is_retryable` 迁入 `increment_host.rs`，将 `exec_watcher` / `spawn_exec_watcher` 迁入 `batch_worker.rs` | `runtime_exec` 内部生产 SCC 从 22 节点收敛至 2 节点（仅余 `increment_pipeline <-> window_landing`） |
| `465eff20f` | Wave 3 | 抽出零 `fast_model` 依赖的 `model_types.rs`（`LineKind`、`PersistMedium`、`is_negative_noun`、`ModelFileTarget`、`ModelTarget` 及纯坐标变换渲染），将 `manifest_entry` / `manifest_hash` / `manifest_hash_of` 迁入 `model_memory_store.rs` 并更新 `rigid_motion.rs` 守卫锚点 | `model_memory_store` 在 `fast_model` 仅余纯叶依赖 `model_types` / `ptset_rows`，**`fast_model` 主 SCC 从 33 节点降至 21 节点** |
| `30c5f6176` | Wave 4 | 在 `scripts/check_repo_invariants.py` 新增 `check_runtime_exec_dag()` 与 `check_memory_store_leaf()` 机械守卫，同步本方案第 14 节 | 两项结构不变量纳入常规 CI 门禁 |
| 本次提交 | Wave 4B | 将 `PERSIST_TX_CHUNK`、`persist_transaction_batches`、`terminal_persist_batches`、`invalidate_caches` 从 `increment_pipeline` 下沉至 `window_landing`（保留原调用点委托），修复 `_layer_submodule_edges()` 跳过子目录 `mod.rs`、嵌套花括号截断、`crate::{...}` 与多级 `super::` 深度盲区，清理残留未用与重复导入 | **`runtime_exec` 内部模块路径生产 SCC 真正清零（0 SCC）**；`check_runtime_exec_dag()` 仅检查模块路径引用边，不含跨文件 inherent `impl AiosDBManager` 方法互调 |
