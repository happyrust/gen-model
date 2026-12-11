# 内存控制开发计划：SurrealDB RocksDB 封顶与 aios-database 常驻/峰值收敛

- 日期：2026-12-10
- 状态：已批准（Plannotator 2026-12-10），实施中
- 目标分支：`refactor`（独立 `git worktree` 开发，保持同级 `vendor/` 软链）

## 背景与实测基线

根据任务管理器截图与最新代码核查，设计库数据解析与模型初始化完成并处于空载态后，两核心进程内存持续停在高位（实测）：

- 代码基线：`gen-model` 位于 `fe6bd7f89`（`0.1.65-r25`），`vendor/e3d-io` 位于 `cb6c2c9`，`vendor/e3d-model` 位于 `09129ba`（v0.1.42），`vendor/old-aios-core` 位于 `aabb3cb`（v0.2.2）。`tools/deploy-dash` 通过 `stack.ps1` 与 `stack.sh` 统一拉起服务与执行初始化（实测）。
- `surreal.exe`（`2.1.4+20250317.45013fc9`）占用 `9,972.2 MB`（实测）。全部启动脚本（`scripts/stack/stack.ps1`、`scripts/stack/linux/stack.sh`、`scripts/New-LocalRelease.ps1`）未注入任何 `SURREAL_ROCKSDB_*` 内存上限。SurrealDB 2.1.4 默认将 `SURREAL_ROCKSDB_BLOCK_CACHE_SIZE` 设为 `max((系统内存 / 2) - 1 GiB, 16 MiB)`，32 GB 宿主机对应上限约 15 GiB 且填满后不收缩（实测，源于官方默认值文档）。同时 Write Buffer 默认上限最高 1 GiB，最大打开 SST 文件数默认 1024，`tree_idx` 入库又增大了库侧写入与缓存体量。
- `aios-database.exe` 占用 `3,322.3 MB`（实测），根因分为常驻缓存无界、并发重复构建、全库物化峰值与 Windows 堆碎片四类：
  1. `MdbReadStore` 元素缓存调用 `.with_element_cache()` 且上限为 0（不限，`src/data_interface/mdb_read_store.rs`）。
  2. `GENERATION_INPUT_CACHE` 库数上限 `model_generation_input_max_dbnums` 默认为 0（不限），空闲回收 `AIOS_MODEL_IDLE_OVERLAY_ROOTS` 默认为 0（不动 overlay），且 `model_idle_release.rs` 未清理 `CLOSURE_CACHE`（200,000 条 / 256 MiB）、`WINDOW_PLAN_CACHE`（8 窗各持两份 `DbSet`）、`HISTORICAL_INPUT_CACHE`、`ResidentRooms` 上一代模型、`e3d-model` 的 CSG `MEMO` 与 `TLS_WORLD_MATRIX`（每常驻线程最多 `16_384` 条）。
  3. 模型生成 16 路并发 worker（`src/fast_model/e3d_model_service.rs`）通过 `CachePool` 各自调用 `CatalogueMeshCache::default()`，未复用 `vendor/e3d-model` 已实现的 `fork_shared()`，导致目录 `Manifold` 分片与设计侧挤出池 `extrusions` 在并发 worker 间重复构建最多 16 份（实测代码路径，体量推断）。
  4. 出厂模板 `scripts/templates/DbOption.factory.toml` 将 `sync_chunk_size` 设为 `100_0000`（100 万条），`persist_writer.rs` 属性写入队列 `QUEUE_CAPACITY = 100`，`tree_idx::render_ingest` 与 `cata_dependency::render_dependency_transactions_unpersisted` 均在内存一次性生成整库 SQL `Vec<String>` 再送队列，且 `dbnum_initialize.rs` 末尾执行 `model.tree_boxes.clone()`，叠加 `stack.ps1` 全局注入的 `RUST_MIN_STACK=134217728`（128 MiB），共同拉高峰值与栈保留（实测）。
  5. `Cargo.toml` 未引入 `mimalloc`，Windows 默认系统堆（LFH）在零散长期对象（`GLOBAL_AABB_TREE`、`ResidentRooms`、`MdbMemoryStore` 等）存活时无法通过 `HeapCompact(GetProcessHeap(), 0)` 反提交空页，造成空闲期私有工作集滞留（推断，结合 `docs/plans/2026-12-01-model-generation-speedup-plan.md` 空闲两小时仍占 1,781 MB 的历史实测）。

---

## 已确认决策

| 编号 | 决策项 | 选定方案 |
|---|---|---|
| Q1 | `surreal.exe` 默认 `SURREAL_ROCKSDB_BLOCK_CACHE_SIZE` | 固定默认 `1 GiB`（`1073741824`），加上写缓冲 256 MiB 约 1.3 至 1.5 GB，装进每站点 `[database] memory_limit_mb = 2048` 的硬上限（同一台服务器要跑多个站点）；`stack.toml` 的 `[database.env]` 仍可覆写 |
| Q2 | `aios-database` 默认阈值落位 | 同步收紧代码默认与 `DbOption.factory.toml`（`model_generation_input_max_dbnums = 2`、`model_element_cache_max_entries = 100_000`、`model_overlay_max_roots = 10_000`、`AIOS_MODEL_IDLE_OVERLAY_ROOTS = 2000`、`sync_chunk_size = 10_000`） |
| Q3 | `mimalloc` 全局分配器替换（Phase 4） | 纳入本轮作为 Phase 4（先完成 Phase 1 至 3 并记录实测，确认剩余堆碎片大于 300 MB 后合入独立 PR） |
| Q4 | `vendor/e3d-model` 协同修改 | 同步联动修改 `vendor/e3d-model`，公开 `CatalogueMeshCache::fork_shared()`、`csg::memo::forget()` 与 `clear_world_matrix_cache()` |

---

## 目标与验收线

| 验收指标 | 当前基线 | 目标上限 | 对应阶段 |
|---|---|---|---|
| `surreal.exe` 初始化完成空闲 60 秒后私有内存 | 9,972.2 MB（实测） | <= 2 GB（1 GiB Block Cache 档，`memory_limit_mb = 2048` 硬上限兜底） | Phase 1 |
| `aios-database.exe` 初始化完成空闲 60 秒后私有内存 | 3,322.3 MB（实测） | <= 1.2 GB（Phase 1 至 3），<= 0.8 GB（含 Phase 4） | Phase 2 至 4 |
| 正确性不变量 | 基准线 | 初始化与增量产物逐字不变，未落盘 overlay 根一条不丢，`READBACK` 与房间边逐边一致 | 全阶段 |
| 可观测性 | 仅覆盖 overlay、element_cache、historical | `/health.model_cache` 覆盖全部百 MB 级常驻结构与进程内存读数 | Phase 0 |

---

## 分阶段实施方案

### Phase 0：现场基线采数与观测补齐（`/health` 内存账本）

在动任何缓存上限前，先补齐 `/health.model_cache` 对所有百 MB 级常驻结构的观测，确保每一项优化都能对账。

1. **目标文件**
   - `crates/aios-server/src/handlers/health_gate.rs`
   - `src/data_interface/cata_closure_cache.rs`
   - `src/fast_model/e3d_model_service/window_plan.rs`
   - `src/data_interface/mdb_read_store.rs`
   - `src/data_interface/mdb_memory_store.rs`
   - `src/fast_model/room_resident.rs`
   - `src/process_diagnostics.rs`
2. **具体改动**
   - 在 `health_gate::model_cache_health` 下新增以下只读快照节点（查时现算，不落库，遵守 `HEALTH_SECTION_BUDGET`）：
     - `process_memory`：`working_set_mb`、`commit_mb`（复用 `crate::process_diagnostics::process_memory()`）。
     - `mdb_read_store`：汇总已装载 provider 的 `opened_dbnums`、`cached_elements`、`max_entries`。
     - `cata_closure_cache`：透出 `closure_cache().stats()` 中的 `entries`、`bytes`、`max_entries`、`max_bytes`、`hits`、`misses`、`evicted`。
     - `window_plan_cache`：透出 `WINDOW_PLAN_CACHE` 当前条数与 `WindowPlanCache::CAPACITY`。
     - `resident_rooms`：透出常驻模型代数、`meshes` 数量与 `mesh_bytes`（复用 `ResidentRooms::stats()` 与 `MeshCache` 统计）。
     - `aabb_tree_entries`：通过 `try_read()` 非阻塞读取 `GLOBAL_AABB_TREE` 条数（锁忙时返回 `null`，绝不阻塞 `/health`）。
     - `mdb_memory_store_elements`：透出 `MdbMemoryStore` 已装载元素数。
3. **验证方法**
   - 为新增只读统计函数补单元测试。
   - 本地拉起服务查询 `GET /health`，确认响应耗时仍在 2 秒预算内且所有新字段非空、数值可对账。

### Phase 1：`surreal.exe` RocksDB 内存封顶与冗余 `RUST_MIN_STACK` 清理

在不修改 SurrealDB 二进制的前提下，通过所有发布与开发启动脚本注入受控的 RocksDB 环境变量，并清理已不再需要的全局栈覆盖。

1. **目标文件**
   - `scripts/stack/stack.ps1`（`Get-ServiceSpec` 的 `database` 分支第 2230 至 2245 行，以及 `backend` 分支第 2259 行）
   - `scripts/stack/linux/stack.sh`（第 774 行附近启动数据库参数组装处）
   - `scripts/New-LocalRelease.ps1`（生成 `Start-AMS.ps1` 与 `Start-Surreal.ps1` 的片段）
   - `scripts/stack/stack.example.toml`（补充 `[database.env]` 注释说明）
   - `scripts/stack/tests/generate.tests.ps1`
2. **具体改动**
   - 在生成 `database` 服务启动环境表时注入以下默认环境变量，并保持 `stack.toml` 的 `[database.env]` 优先级更高（用户显式配置覆盖默认）：
     - `SURREAL_ROCKSDB_BLOCK_CACHE_SIZE`：`1073741824`（1 GiB）。
     - `SURREAL_ROCKSDB_WRITE_BUFFER_SIZE`：`67108864`（64 MiB）。
     - `SURREAL_ROCKSDB_MAX_WRITE_BUFFER_NUMBER`：`4`（写缓冲上限 256 MiB）。
     - `SURREAL_ROCKSDB_MAX_OPEN_FILES`：`256`（限制 SSTable 常驻索引与布隆过滤器内存）。
     - `SURREAL_ROCKSDB_BACKGROUND_FLUSH`：`true`。
   - 保留已有的 `SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE=0`。
   - 数据库进程另设内存硬上限 `[database] memory_limit_mb`（缺省 2048，0 = 不设）：Windows 由 `__spawn` 进程把自己放进带 `JOB_OBJECT_LIMIT_PROCESS_MEMORY` 的 Job、子进程继承；Linux 用 `systemd-run --scope -p MemoryMax=`，无 systemd 时警告并不设。发布包自带的 `Start-AMS` / `Start-Surreal` 只降缓存、不设硬上限。
   - 移除或下调 `scripts/stack/stack.ps1` 第 2259 行的 `RUST_MIN_STACK=134217728`（`crates/aios-server/src/main.rs` 与 `src/fast_model/concurrency.rs` 已对全局 Rayon 池、Tokio 运行时与 `geometry-cpu-N` 私有池显式设定 `64 MiB` 栈，避免普通 I/O 线程池也按 128 MiB 保留栈空间）。
3. **验证方法**
   - 执行 PowerShell 脚本测试 `scripts/stack/tests/generate.tests.ps1` 与 `scripts/stack/tests/release.tests.ps1`。
   - 真机重启 `surreal.exe`，跑完同一测试库全量初始化与模型生成，对比 `surreal.exe` 峰值内存、空闲 60 秒内存及初始化耗时变化。

### Phase 2：`aios-database` 无界缓存封顶、并发池共享与峰值流式化

消除读取路径上的无界缓存，共享并发几何池，并将全库初始化阶段的块攒积与整库物化改造为流式释放。

1. **2A. 给 `MdbReadStore` 元素缓存设上限**
   - 目标文件：`src/data_interface/mdb_read_store.rs`（第 349 至 355 行）、`src/fast_model/element_versions.rs`（第 375 行）、`src/options.rs`、`src/options/tests.rs`。
   - 具体改动：
     - 在 `src/options.rs` 新增配置键 `mdb_read_cache_max_entries` 与环境变量 `AIOS_MDB_READ_CACHE_MAX_ENTRIES`，默认 `50_000`（`0` 为不限），统一走 `effective_count_limit`。
     - 将 `MdbReadProvider::assemble` 中的 `.with_element_cache()` 替换为 `.with_element_cache_limit(crate::options::mdb_read_cache_max_entries())`。
     - 核查 `src/fast_model/element_versions.rs` 第 375 行的 `.with_element_cache()`，按同一上限接入 `.with_element_cache_limit(...)`。
2. **2B. 收紧既有缓存默认上限与基线分块尺寸**
   - 目标文件：`src/options.rs`、`scripts/templates/DbOption.factory.toml`、`src/versioned_db/baseline_ingest.rs`、`src/data_interface/persist_writer.rs`、`src/options/tests.rs`。
   - 具体改动（同步收紧代码默认值与出厂模板）：
     - `baseline_ingest.rs`：`DEFAULT_CHUNK_ELEMENTS` 从 `10_0000` 降为 `10_000`。
     - `DbOption.factory.toml`：`sync_chunk_size` 从 `100_0000` 降为 `10_000`。
     - `persist_writer.rs`：属性写入队列 `QUEUE_CAPACITY` 从 `100` 降为 `32`（或在 `Lane` 发送前按待写 SQL 总字节设 `64 MiB` 背压），防止解析速度远超写库速度时队列滞留数百 MB SQL 字符串。
     - `src/options.rs` 与 `DbOption.factory.toml` 同步调整默认值：`MODEL_GENERATION_INPUT_MAX_DBNUMS_DEFAULT = 2`、`MODEL_ELEMENT_CACHE_MAX_ENTRIES_DEFAULT = 100_000`、`MODEL_OVERLAY_MAX_ROOTS_DEFAULT = 10_000`。
     - 同步更新 `src/options/tests.rs` 中校验 `DbOption.factory.toml` 与代码默认一致的断言。
3. **2C. `tree_idx`、`cata_dependency` 与 `tree_boxes` 峰值流式化**
   - 目标文件：`src/data_interface/tree_idx.rs`、`src/data_interface/cata_dependency.rs`、`src/versioned_db/baseline_ingest.rs`、`src/data_interface/dbnum_initialize.rs`。
   - 具体改动：
     - 将 `tree_idx::render_ingest` 与 `cata_dependency::render_dependency_transactions_unpersisted` 改为按批流式生成并立即 `send_async` 送入属性 lane，不再一次性在内存中拼出整库事务文本 `Vec<String>`。
     - 将 `dbnum_initialize.rs` 第 357 行的 `model.tree_boxes.clone()` 改为 `std::mem::take(&mut model.tree_boxes)`，消除初始化收尾时的全库空间盒数组复制。
4. **2D. 并发 worker 共享 `CatalogueMeshCache`**
   - 目标文件：`../vendor/e3d-model/src/catalogue/mod.rs`、`src/fast_model/e3d_model_service.rs`。
   - 具体改动：
     - 在 `vendor/e3d-model` 中将 `CatalogueMeshCache::fork_shared(&self)` 提升为 `pub`。
     - 在 `e3d_model_service.rs` 的 `produce_slices` 与 `lod1_cache` 中以同一份主 `CatalogueMeshCache` 调用 `fork_shared()` 喂给每个 worker，使 16 个并发 worker 通过 `Arc` 共享 `shards` 与 `extrusions`，消除最多 16 倍的重复几何构建与驻留峰值。
5. **验证方法**
   - 运行 `forge test --lib options`、`forge test --lib mdb_read_store`、`forge test --lib baseline_ingest`、`forge test --lib persist_writer`、`forge test --lib tree_idx`、`forge test --lib e3d_model_service`。
   - 若修改 `vendor/e3d-model`，同步跑 `e3d-model` 单测与本地 RVM 一致性用例，确认产物逐位不变。

### Phase 3：扩展 `model_idle_release` 空闲回收面

把当前只清理 `GENERATION_INPUT_CACHE` 的空闲释放机制扩展到所有生成与解析遗留缓存，使任务完成 30 秒后常驻内存真正回落。

1. **目标文件**
   - `src/fast_model/model_idle_release.rs`
   - `src/fast_model/e3d_model_service/input_cache.rs`
   - `src/fast_model/e3d_model_service/window_plan.rs`
   - `src/data_interface/cata_closure_cache.rs`
   - `src/fast_model/room_resident.rs`
   - `src/fast_model/concurrency.rs`
   - `../vendor/e3d-model/src/csg/memo.rs` 与 `../vendor/e3d-model/src/transform.rs`
2. **具体改动**
   - 将 `model_idle_release::idle_overlay_roots_from` 的默认值从 `0` 改为 `2000`（显式设 `AIOS_MODEL_IDLE_OVERLAY_ROOTS=0` 仍可关闭）。
   - 在 `window_plan.rs` 新增 `forget_all_window_plans() -> usize`，锁内 `drain()` 条目并在锁外 `drop` 释放 `DbSet`。
   - 在 `room_resident.rs` 的 `ResidentRooms` 新增 `release_previous_generations() -> usize`，丢弃 `published.previous` 与 `latest.previous` 并调用 `prune_meshes()`；保留 `current` 代，保证房间归属接口可用且零冷启动延迟。
   - 在 `vendor/e3d-model` 暴露 `pub fn csg_memo_forget()` 与 `pub fn clear_world_matrix_cache()`，由 `concurrency.rs` 在 `cpu_pool()` 所有几何线程上派发清空 `TLS_WORLD_MATRIX`（空闲时执行，不影响计算）。
   - 在 `model_idle_release::release()` 中依次执行：
     1. `forget_all_generation_inputs()`（已有）。
     2. `forget_all_window_plans()`。
     3. `historical_input_cache().clear()`。
     4. `cata_closure_cache::closure_cache().clear()`（锁内摘表后锁外释放，记录清理前后的条目与字节数）。
     5. `ModelMemoryStore::global().enforce_root_limit(overlay_roots, crate::options::room_membership())`（仅 durable 模式下对已 ACK 根生效）。
     6. `ResidentRooms` 释放 `previous` 代并裁剪孤立面板网格。
     7. 清空 CSG `MEMO` 与 `geometry-cpu-*` 线程上的 `TLS_WORLD_MATRIX`。
     8. 整理堆内存归还系统。
   - 在 `IdleRelease` 回执结构体与控制台日志中补充上述新增回收计数。
   - 核查 `busy_now()`，确认正在跑数据解析或模型任务期间不会提前触发清理。
3. **验证方法**
   - 运行 `forge test --lib model_idle_release`、`forge test --lib window_plan`、`forge test --lib cata_closure_cache`、`forge test --lib room_resident`。
   - 真机运行单库初始化并静置 35 秒，核对 `[model-idle-release]` 日志、`/health.model_cache` 计数归零情况以及 `commit_before_mb -> commit_after_mb`。

### Phase 4（条件触发）：`mimalloc` 全局分配器与栈配置复核

若完成 Phase 1 至 3 后，实测 `aios-database.exe` 空闲 60 秒私有内存仍高于工作对象实际容量 300 MB 以上（表现为缓存计数已清零但 `commit_mb` 居高不下），启动本阶段。

1. **目标文件**
   - `Cargo.toml`
   - `crates/aios-server/Cargo.toml`
   - `crates/aios-server/src/main.rs`
   - `src/fast_model/model_idle_release.rs`
2. **具体改动**
   - 在工作区引入 `mimalloc`（或 `libmimalloc-sys`），在 `crates/aios-server/src/main.rs` 注册 `#[global_allocator]`。
   - 在 `model_idle_release::return_freed_memory_to_system()` 中调用 `mi_collect(true)` 主动向操作系统反提交空闲堆段。
   - 运行仓库要求的同步与守卫脚本：`python3 scripts/sync_workspace_hack.py --generate --include-host`、`python3 scripts/sync_workspace_hack.py --check`、`python3 scripts/check_repo_invariants.py --check-features`。
   - 单独验证 `process_diagnostics` 崩溃留痕测试（`each_way_of_aborting_looks_the_same_from_outside` 等），确认 `alloc_error_hook` 与 `mimalloc` 在 Windows MSVC 下兼容。
   - 压测大 SITE 布尔与深层递归，评估是否将 `main.rs` 与 `concurrency.rs` 的 `64 MiB` 线程栈进一步调优至 `32 MiB`。
3. **验证方法**
   - 运行 `forge test --lib process_diagnostics` 与崩溃留痕全套单测。
   - 真机执行大库初始化 + 35 秒空闲等待，确认私有工作集回落幅度满足目标验收线。

---

## 关键风险与避坑点

1. **配置契约强一致**：`src/options/tests.rs` 会断言 `DbOption.factory.toml` 与 `src/options.rs` 默认常量完全一致，修改默认值时必须同步两者与单测。
2. **RocksDB Block Cache 不可一味压太低**：Block Cache 过小会让 `RoomOnly` 整库冷读与大表索引扫描退化，Phase 1 后必须对照初始化总耗时与房间计算耗时。
3. **未落盘根保护不可破坏**：`ModelMemoryStore::enforce_root_limit` 严格只逐出已有 durable ACK 且房间代号已对齐的根（ADR-082 D1），且在 `mem` 档恒不动作。
4. **锁外析构与枚举顺序**：清理 `CLOSURE_CACHE` 与 `WINDOW_PLAN_CACHE` 时，必须在锁内取出容器或 `Arc`，放锁后再 `drop`，避免阻塞 HTTP 线程。共享 `CatalogueMeshCache::fork_shared()` 时只共享 `CatalogueMeshCache` 与设计挤出缓存（`e3d-model` 原本设计就是全批次共享，仅布尔参与者保留直建，不影响 RVM 输出）。
5. **Workspace 依赖与 vendor 守卫**：一旦修改 `Cargo.toml`、`Cargo.lock` 或 `vendor/e3d-model`，必须运行 `sync_workspace_hack.py` 与 `check_repo_invariants.py --check-features`，并按约定提交 vendor 指针。

---

## 验证与回滚矩阵

| 阶段 | 自动化门禁 | 真机对比指标 | 回滚方式 |
|---|---|---|---|
| Phase 0 | `forge test -p aios-server health` | `/health` 耗时 < 200 ms，账本字段齐全 | 仅只读观测，回退对应提交 |
| Phase 1 | `generate.tests.ps1`、`release.tests.ps1` | `surreal.exe` 峰值/空闲 RSS、初始化耗时 | 在 `stack.toml` `[database.env]` 覆写或清空环境变量 |
| Phase 2 | `forge test --lib options mdb_read_store baseline_ingest persist_writer tree_idx e3d_model_service` | `aios-database.exe` 解析与生成峰值 RSS、总耗时 | `DbOption.toml` 或环境变量写 `0` 还原旧上限；独立提交回退共享池 |
| Phase 3 | `forge test --lib model_idle_release window_plan cata_closure_cache room_resident` | 空闲 35 秒后 `commit_after_mb` 与缓存归零 | 设 `AIOS_MODEL_IDLE_RELEASE_SECONDS=0` 与 `AIOS_MODEL_IDLE_OVERLAY_ROOTS=0` |
| Phase 4 | `forge test --lib process_diagnostics`、`sync_workspace_hack.py --check`、`check_repo_invariants.py --check-features` | 空闲 60 秒私有内存与大 SITE 压测稳定无崩溃 | 独立 PR 回退 `#[global_allocator]` 与依赖 |
