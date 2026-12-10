# `dissolve-fast-model-v2` 运行时热路径、并发写回与可观测性优化计划

- 日期：2026-12-10
- 状态：修订中（2026-12-10）。上一版已于 2026-12-10 经 Plannotator 批准；本修订把落地方式改为 cherry-pick 现成实现，并补充性能基线、输出一致性验收和 Phase 2A 的测量门禁。
- 目标基线：本地 `dissolve-fast-model-v2` worktree（`D:/work/plant-code/old/_dissolve-fast-model-v2/gen-model`，当前 `HEAD`：`4538e6a75`）
- 来源分支：`perf/bake-world-bounds-aabb`（worktree `wt-perf-world-bounds`），提交 `c1bf992bc` 至 `d94c852bb` 共 5 个（含两端，即 `git log c1bf992bc^..d94c852bb` 的结果）。来源分支的基点 `58f01daee` 已在本分支历史中。旧分支上的计划文档提交 `d90fe5ef7` 不移植。

| 来源提交 | 内容 | 对应阶段 | 处理方式 |
|---|---|---|---|
| `c1bf992bc` | 直接读取 Manifold 包围盒生成 `world_bounds` | Phase 1A | 原样移植，只解决路径冲突 |
| `7f0b8fe9e` | 有界规范网格缓存与已验网格文件轻检短路径 | Phase 1B + 1C | 移植后把两份缓存整体搬进 `src/model/mesh_store.rs` |
| `3eafea68a` | `ModelMemoryStore` 按 `ScopeKey` 分锁 | Phase 2A | 先测锁争用，达标才移植，否则跳过 |
| `fb34f85a5` | 写回按库轮转、几何体量封顶、背压钩子 | Phase 2B | 移植后删除 `wait_if_backpressured` |
| `d94c852bb` | 结构化 tracing 与慢 span 告警 | Phase 3 | 移植后补 `filter::Targets` 过滤，确认不安装 `LogTracer` |

---

## 1. 背景与 `dissolve-fast-model-v2` 架构适配要点

本地 `dissolve-fast-model-v2` 已完成 `fast_model` 巨石拆解，并合入了 `refactor` 最新提交（含 `queue_stall` 治理与 `fix/refactor-ci-baseline`），形成了严格的 5 级分层架构与机械守卫（`scripts/check_repo_invariants.py`）：

```text
e3d_direct  →  store_ops  →  model_domain  →  (model / room / spatial / history)  →  runtime_exec
```

来源分支基于 `refactor` 的旧目录（`src/fast_model/*`、`src/data_interface/*`）实现，移植到本分支时有 4 项架构差异与守卫约束必须对齐（路径对应关系见第 5.2 节）：

1. **`model::idle_release` 不得依赖 `model::service`（`check_domain_seams()`）**：
   - 本分支已经把 `element_mesh` 下沉到 `src/model/mesh_store.rs:514`（同时被 `model::service::delta_publish` 和 `model::mesh_lod1` 复用）。
   - 因此 Phase 1B（规范图元 `PlantMesh` 缓存）与 Phase 1C（已验网格文件元数据轻检短路径）统一放在 `src/model/mesh_store.rs`；`src/model/idle_release.rs` 只调用 `crate::model::mesh_store::*`，满足 `check_domain_seams()` 与 `check_sealed_seams()`。
2. **`model::memory_store` 叶子模块不变量（`check_memory_store_leaf()`）**：
   - `model::memory_store` 在 `DOMAIN_GROUP` 内只允许引用 `model::types` 与 `model::ptset_rows`。Phase 2A 的测量打点和（如果移植）按 `ScopeKey` 分锁都必须封闭在 `src/model/memory_store.rs` 内部，不新增跨模块边。
3. **`src/tracing_telemetry.rs` 零层依赖（`check_layer_direction()` Rule 2）**：
   - 根级辅助模块如果反向引用高层（如 `runtime_exec`），所有低层模块都将无法调用它。`src/tracing_telemetry.rs` 只依赖 `std`、`serde`、`log`、`tracing`、`tracing-subscriber`（全部为仓库已有依赖，不改 `Cargo.toml`），对全部 5 个分层开放。
4. **与 `wt-memory-control` 的互补边界**：
   - 本分支当前尚未合入 `wt-memory-control`（RocksDB 封顶、`MdbReadStore` 上限、`CatalogueMeshCache::fork_shared`、`mimalloc`）。本计划新增的两份进程内缓存都有上限，并挂入 `src/model/idle_release.rs` 与 `/health.model_cache`，后续合入 `wt-memory-control` 不冲突。

---

## 2. 已确认决策

| 编号 | 决策项 | 选定方案 |
|---|---|---|
| Q1 | 提交落位 | 在本地 `D:/work/plant-code/old/_dissolve-fast-model-v2/gen-model` 的 `dissolve-fast-model-v2` 分支上提交（沿用上一版） |
| Q2 | 旧 worktree 清理 | 全部阶段落地并转绿后，再删除 `wt-perf-world-bounds` 与 `perf/bake-world-bounds-aabb` 分支（沿用上一版） |
| Q3 | 落地方式 | 从旧分支 cherry-pick `c1bf992bc` 至 `d94c852bb` 的现成实现，不重新实现；按第 5.1 节的顺序逐阶段推进，每个阶段转绿后才进入下一阶段（新，取代上一版“一次性全量落地”） |
| Q4 | Phase 2A | 保留，但先测量锁争用；测出达标证据才 cherry-pick `3eafea68a`，否则跳过并记录理由（新） |
| Q5 | Phase 2B 背压接口 | 删除 `wait_if_backpressured`，只保留按库轮转和几何体量封顶（新） |

---

## 3. 沿用的技术口径

| 口径项 | 方案 |
|---|---|
| `ensure_mesh_file` / `ensure_lines_file` 盘检短路 | 进程内有界已验表 + 元数据轻检 `(len, modified)` + 100ms racy-clean 保护窗；保留 ADR-087 D3 自愈契约。风险口径（修正）：`ensure_*` 在 `path.exists()` 为假时本来就会重写，所以 `mesh_purge` 删文件时联动失效只是为了缓存整洁，不承担正确性；真正的漏检场景是文件内容被替换、但长度和修改时间都没变（例如保留时间戳的备份恢复）。回退手段：`AIOS_MESH_VERIFY_CACHE=0` 恢复每次全量校验 |
| 结构化追踪深度 | 不新增第三方依赖，只复用现有 `tracing` + `tracing-subscriber`；默认不安装订阅器、零开销；支持 `AIOS_LOG_FORMAT=json` 与 `AIOS_SLOW_SPAN_MS=<N>` 慢阶段告警；订阅器用 `filter::Targets` 只放行本项目 target；不安装 `LogTracer`，`simplelog` 继续独占全局 logger |
| 实施阶段范围 | Phase 0（基线）、Phase 1（1A/1B/1C）、Phase 2（2A 视测量结果、2B 删减背压）、Phase 3；链接器验证（原 Phase 4）移出本轮 |

---

## 4. 分阶段实施方案

### 移植约定（适用于所有阶段）

- 逐个提交执行 `git cherry-pick -x <sha>`，保留来源提交号；不整段区间一次性移植。2B 和 3 在移植后追加的修改并入该阶段的同一个提交；2A 的测量打点是单独提交。
- 冲突按第 5.2 节目录映射表落位。每一项落位后，用 `git show <sha> -- <旧路径>` 与本分支对应新路径的 `git diff` 逐项核对，确认没有漏搬或多搬。
- 每个阶段提交前运行该阶段门禁和 `python scripts/check_repo_invariants.py --check-features`，全部通过才进入下一阶段。
- 所有测试在目标 worktree 内用默认特性和默认 `./target` 执行。如果某个来源提交或冲突解决涉及 `Cargo.toml` / `Cargo.lock`，先停下确认，再按仓库规则运行 `python3 scripts/sync_workspace_hack.py --generate --include-host` 与 `--check`。

---

### Phase 0：性能与一致性基线（无代码改动）

- **基线提交**：`4538e6a75`（任何 cherry-pick 之前）。
- **运行条件**：固定一份真实数据集，在本地运行目录记录数据集标识、提交号、构建配置、持久层档位和相关环境变量。之后每次对比运行（各阶段补充验收和总验收）都必须使用同一份数据集、同一台机器、同一构建配置和同一组环境变量。
- **采集内容**
  1. 开启 `bench_probe`，整库生成一次，记录以下打点的总耗时和调用次数：`bake.world_bounds`、`bake.element_mesh`、`bake.ensure_mesh_file`、`mesh.verify_existing`、`mesh.publish`、`bake.room_edges`。
  2. 整库总耗时，以及运行期间 `/health.model_cache` 报告的峰值提交内存。
  3. 一致性基准（同一次运行）：
     - 所有 `.mesh` / `.lines` 文件的 SHA-256 清单，按相对路径排序；
     - 每个几何体的 `world_bounds`，按几何体标识排序，用 `f32::to_bits()` 的位模式保存，便于逐位比较；
     - `room_edges` 导出，排序后保存。
- **热基线补跑**：`mesh.verify_existing` 只在产物文件已存在时触发。如果这次运行里它的调用次数为 0，就在已有产物上再整库跑一次作为热基线；Phase 1C 的收益按热基线对比。
- **产物存放**：本地运行目录（例如 `<运行目录>/perf-baseline/4538e6a75/`），不进仓库。本文档只记录采集方法、对比口径和第 6 节的汇总数值。
- **门禁**：三类一致性基准齐全；上述打点都有非零调用次数（或已补跑热基线）。

---

### Phase 1A：直接读取 Manifold 包围盒，消除重复的 `manifold_to_plant_mesh`

- **来源提交**：`c1bf992bc`
- **冲突落点**：`src/model/service/delta_publish.rs:133-141`（旧路径 `src/fast_model/e3d_model_service/delta_publish.rs`）。`crates/aios-mesh-tessellate/src/manifold_csg.rs` 路径未变，预期可直接应用。
- **目标文件**
  - `crates/aios-mesh-tessellate/src/manifold_csg.rs`
  - `src/model/service/delta_publish.rs`
- **具体改动**（与上一版相同）
  1. 在 `manifold_csg.rs` 新增 `pub fn manifold_world_aabb(solid: &Manifold) -> Option<Aabb>` 与 `pub fn manifolds_world_aabb(solids: &[Manifold]) -> Option<Aabb>`，直接读取 `Manifold::bounding_box()`（由 `manifold-rust` 在构造、布尔、变换后预计算并缓存的精确 `f64` 顶点包围盒），按 `f64 as f32` 投影，跳过 `to_mesh_f64()` 导出、位置 `HashMap` 建表与折痕平滑法线计算。
  2. `bake_element` 中的 `bake.world_bounds` 切换为上述两个函数，空 AABB 的报错文案与语义不变。
  3. 逐位（`f32::to_bits()`）一致性单元测试，覆盖空体、立方体、球体、旋转缩放平移、布尔差集、挤出体及含空部件的多部件组合。
- **门禁**
  - `cargo test -p aios-mesh-tessellate`
  - `cargo test --lib -- model::service::tests`
- **补充验收**：在 Phase 0 同一数据集上整库重跑，`world_bounds` 与 Phase 0 逐位一致。如果有差异，记录差异几何体数量和最大偏差，并确认 `room_edges` 与 Phase 0 完全一致；`room_edges` 也有变化则回退本阶段。

---

### Phase 1B + 1C：规范图元网格缓存与已验网格文件轻检短路径

- **来源提交**：`7f0b8fe9e`
- **冲突落点**
  - 旧分支把两份缓存放在 `delta_publish.rs` 一侧；本分支 `element_mesh` 已在 `src/model/mesh_store.rs:514`，两份缓存整体搬进 `src/model/mesh_store.rs`，`src/model/service/delta_publish.rs` 不保留缓存代码。
  - `src/fast_model/model_idle_release.rs` → `src/model/idle_release.rs`，只调用 `crate::model::mesh_store::*`。
  - `src/data_interface/mesh_purge.rs` → `src/runtime_exec/mesh_purge.rs`。
  - `crates/aios-server/src/handlers/health_gate.rs` 的 `model_cache_health`。
- **目标文件**
  - `src/model/mesh_store.rs`
  - `src/runtime_exec/mesh_purge.rs`
  - `src/model/idle_release.rs`
  - `crates/aios-server/src/handlers/health_gate.rs`
- **具体改动**
  1. **Phase 1B（规范图元缓存）**
     - 在 `src/model/mesh_store.rs` 新增有界 `CanonicalPlantMeshCache`（默认上限 `4_096`，环境变量 `AIOS_CANONICAL_MESH_CACHE_LIMIT` 可配，`0` 关闭），按 `PrimitiveMeshKey` 缓存 `(Arc<PlantMesh>, String)`。
     - `element_mesh(element: &GeneratedElement)` 返回类型改为 `anyhow::Result<(Arc<PlantMesh>, String)>`。已核实两个调用方 `src/model/service/delta_publish.rs:144` 和 `src/model/mesh_lod1.rs:465` 只做只读访问，通过 `Deref` 兼容。
     - 公开 `canonical_plant_mesh_cache_stats()` 与 `forget_canonical_plant_mesh_cache()`。
  2. **1B 缓存键核实项（移植时完成）**：查清 `canonical_primitive_mesh(key)` 的输出是否受运行时选项影响（例如 `RES_TOL_MM`、细分策略开关）。
     - 受影响：缓存键并入这些选项，或者在选项变更时清空缓存；
     - 不受影响：在 `CanonicalPlantMeshCache` 类型上用一行注释写明这个不变量。
  3. **Phase 1C（已验网格文件轻检短路径）**
     - 在 `src/model/mesh_store.rs` 新增有界 `VerifiedMeshFileCache`（默认 `32_768` 条），记录 `(len, modified, racy)`（100ms racy-clean 保护窗，防止同一时间刻度内原地等长覆写漏检）；`ensure_mesh_file` 与 `ensure_lines_file` 入口先做一次 `metadata()` 轻检，失配时剔除缓存并落回原有 `verify_*` → `repair_*` 自愈路径（保留 ADR-087 D3 契约）。
     - 公开 `invalidate_verified_mesh_path(&Path)`、`invalidate_verified_mesh_cache()` 与 `verified_mesh_cache_stats()`；支持 `AIOS_MESH_VERIFY_CACHE=0` 关闭。
     - 在 `src/runtime_exec/mesh_purge.rs` 删除 `.mesh` / LOD1 `.mesh` / `.lines` 文件前调用 `crate::model::mesh_store::invalidate_verified_mesh_path(&path)`。
  4. **1C 风险说明（修正）**
     - `ensure_*` 在 `path.exists()` 为假时本来就会重写，所以 `mesh_purge` 里的失效调用只是为了缓存整洁，不是正确性所必需。
     - 真正的漏检场景：文件内容被替换，但长度和修改时间都没变（例如保留时间戳的备份恢复）。这时轻检命中缓存，跳过 `verify_*`。
     - 回退手段：设置 `AIOS_MESH_VERIFY_CACHE=0` 恢复每次全量校验。
  5. **空闲回收与观测**
     - 在 `src/model/idle_release.rs::release()` 中，于 `forget_all_generation_inputs()` 之后、`enforce_root_limit(...)` 之前调用 `crate::model::mesh_store::forget_canonical_plant_mesh_cache()` 与 `invalidate_verified_mesh_cache()`（遵守 `forget < overlay < compact` 顺序与 `check_domain_seams()`）。
     - 在 `crates/aios-server/src/handlers/health_gate.rs::model_cache_health` 中新增 `canonical_mesh_cache` 与 `verified_mesh_cache` 两项只读快照。
- **门禁**
  - `cargo test --lib -- model::mesh_store model::mesh_lod1 model::idle_release runtime_exec::mesh_purge`
  - `cargo test -p aios-server -- health`
- **补充验收**
  - mesh / lines 文件哈希清单与 Phase 0 完全一致。
  - `bake.element_mesh` 和 `mesh.verify_existing` 的耗时较基线明显下降（`mesh.verify_existing` 按热基线对比），实测数值记入第 6 节。

---

### Phase 2A：先测量锁争用，达标后再移植按 `ScopeKey` 分锁

- **来源提交**：`3eafea68a`（约 1400 行），只在步骤 3 判定达标后移植。
- **冲突落点**：`src/model/memory_store.rs`、`src/model/memory_store/tests.rs`（旧路径 `src/fast_model/model_memory_store.rs` 和 `tests.rs`）。

**步骤 1：测量提交（独立提交，测完可以保留为常驻打点）**

- 在 `ModelMemoryStore` 现有的 `read()` / `write()` 辅助函数里加入锁等待计时，按 Scope 种类（Current / 历史）和读写类型分 4 个桶，输出到 `bench_probe`。
- 用 `check_memory_store_leaf()` 确认没有新增领域内依赖边。
- 门禁：`cargo test --lib -- model::memory_store`、`python scripts/check_repo_invariants.py --check-features`。

**步骤 2：真实负载测量**

- 负载至少包含整库生成，以及同时进行的历史版本查询。
- 记录每个桶的次数、等待总量、p50、p99，以及同次运行的 `produce_slices` 墙钟时间。

**步骤 3：判定**

继续移植的条件（两条同时满足）：

1. 历史 Scope 的访问确实与 Current 写操作并发发生；
2. 这类跨 Scope 锁等待满足以下任一条件：
   - 总量超过 `produce_slices` 墙钟时间的 2%；
   - p99 超过 1ms。

**步骤 4a：达标**

- cherry-pick `3eafea68a`，内容与上一版相同：
  1. `ModelMemoryStore.scopes` 从 `RwLock<HashMap<ScopeKey, ScopeState>>` 改为 `RwLock<HashMap<ScopeKey, Arc<RwLock<ScopeState>>>>`。
  2. 通过 `scope_entry` / `scope_or_insert` / `with_scope_read` / `with_scope_write` / `with_scope_write_or_insert` 固定锁序：外层短读锁克隆 `Arc` → 立即释放外层锁 → 只锁目标 Scope；只有新 Scope 首次创建或 `drop_scope` / `reset` 时短暂获取外层写锁，并在外层写锁之外析构被移除的 `ScopeState`。
  3. `historical_footprint()` 先在外层短读锁下快照 `Vec<(String, Arc<RwLock<ScopeState>>)>`，放锁后逐个读取。
  4. 多线程跨 Scope 并发测试 `per_scope_locking_allows_concurrent_current_writes_and_historical_reads`。
- 门禁：`cargo test --lib -- model::memory_store`。
- 复测：在步骤 2 的同一负载下，跨 Scope 锁等待确实下降，前后数值记入第 6 节。

**步骤 4b：不达标**

- 跳过 `3eafea68a`，在第 6 节记录测量数据和放弃理由。

---

### Phase 2B：`ModelWriteBehind` 按库轮转与几何体量封顶

- **来源提交**：`fb34f85a5`，移植后删减背压接口。
- **冲突落点**：`src/model/write_behind.rs`（旧路径 `src/fast_model/model_write_behind.rs`）。
- **保留**
  1. `State` 中的轮转游标 `last_flushed_dbnum: Option<u32>`；`take_due_roots` 通过 `BTreeMap::range` / `range_mut` 在到期 `dbnum` 间公平轮转（O(log N + K)，消除全表线性扫描与大库号饥饿）。
  2. 保留 `ROOTS_PER_FLUSH = 512`，增加 `GEOMETRIES_PER_FLUSH = 8_192` 单批几何体量封顶；单根超限时仍放行 1 根，保证大 SITE 根不饥饿。
  3. 跳过 `PendingStatus::Persisting` 状态。
  4. `WriteBehindSnapshot` 中的 `pending_geometries` 与 `pending_dbnums`（透出到 `/health.model_cache.write_behind`）。
- **删除**
  - `wait_if_backpressured(max_pending_roots, timeout)` 及其测试；如果来源提交里的 `durable` 通知只为这个接口新增，一并删除。
  - 单测从 3 条减为 2 条：多库轮转公平性、单根超限放行。
  - 提交信息去掉 “add backpressure hook”。删除后在仓库内搜索 `wait_if_backpressured`，确认没有残留引用。
- **门禁**
  - `cargo test --lib -- model::write_behind`

---

### Phase 3：不新增依赖的结构化 `tracing` 与慢阶段诊断

- **来源提交**：`d94c852bb`
- **冲突落点**：`src/data_interface/window_root_plan.rs` → `src/model/window_root_plan.rs`；`src/fast_model/e3d_model_service.rs` → `src/model/service.rs`；`src/fast_model/model_write_behind.rs` → `src/model/write_behind.rs`；`src/data_interface/room_recompute.rs` → `src/room/recompute.rs`；另有 `src/lib.rs`、`crates/aios-server/src/main.rs`、`crates/aios-server/src/handlers/health_gate.rs`。`write_behind.rs` 若与 2B 删减后的代码冲突，以本分支删减后的版本为准，只补 span。
- **目标文件**
  - `src/tracing_telemetry.rs`（新增，纯底层，无层依赖）
  - `src/lib.rs`
  - `crates/aios-server/src/main.rs`
  - `crates/aios-server/src/handlers/health_gate.rs`
  - `src/model/window_root_plan.rs`
  - `src/model/service.rs`
  - `src/model/write_behind.rs`
  - `src/room/recompute.rs`
- **具体改动**（与上一版相同）
  1. 新增 `src/tracing_telemetry.rs`，复用现有 `tracing` + `tracing-subscriber`：
     - 默认不安装全局订阅器（零额外开销，不改变既有 `simplelog` 控制台和文件输出）。
     - `AIOS_LOG_FORMAT=json` 开启 stderr 结构化 JSON 输出。
     - `AIOS_SLOW_SPAN_MS=<N>`（`N > 0`）启用 `SlowSpanLayer`，捕获 span 初始与后补字段，关闭 span 时耗时超阈值则输出 `[slow-span]` 告警并累计 `slow_spans_total`。
  2. 在 `crates/aios-server/src/main.rs` 启动入口调用 `aios_database::tracing_telemetry::init_from_env()`，在 `/health.model_cache.telemetry` 暴露只读状态。
  3. 在 4 条核心链路挂 span（保持 `src/model/service.rs` 中 `pub(crate) async fn produce_slices(` 签名行不变，以兼容源码扫描单测）：
     - `model.window_root_plan`（`src/model/window_root_plan.rs::plan_window_roots`）
     - `model.produce_slices`（`src/model/service.rs::produce_slices`）
     - `write_behind.persist_batch`（`src/model/write_behind.rs::persist_batch`）
     - `room.recompute`（`src/room/recompute.rs::recompute_dbnum_room_edges_tracked`）
- **补充约束**
  1. 订阅器用 `filter::Targets` 只放行本项目的 target（`aios_database`、`aios_server` 等），避免 surrealdb 等依赖的 span 刷屏。
  2. 不安装 `LogTracer`，保持 `simplelog` 独占全局 logger；如果来源提交里有，删掉。
  3. 不改 `Cargo.toml`。已核实现有依赖中的 `tracing-subscriber` 带 `registry`、`json` 特性，所以不需要运行 `sync_workspace_hack.py`。
- **门禁**
  - `cargo test --lib -- tracing_telemetry model::window_root_plan::tests model::write_behind::tests`
  - `cargo test -p aios-server -- health`

---

## 5. 执行顺序、目录映射与验收矩阵

### 5.1 执行顺序

```mermaid
flowchart TD
  P0[Phase0 基线采集] --> A[1A world_bounds]
  A --> B[1B+1C mesh缓存]
  B --> M[2A 锁争用测量]
  M -->|达标| S[2A 分锁]
  M -->|不达标| X[跳过 2A]
  S --> W[2B 轮转封顶]
  X --> W
  W --> T[Phase3 tracing]
  T --> V[整库一致性+性能对比]
```

### 5.2 目录映射

cherry-pick 解决冲突时依据此表；每一项落地前都用 `git diff` 核对一遍。

| 旧路径（`perf/bake-world-bounds-aabb`） | 新路径（`dissolve-fast-model-v2`） |
|---|---|
| `src/fast_model/e3d_mesh_store.rs` | `src/model/mesh_store.rs` |
| `src/fast_model/e3d_model_service.rs` | `src/model/service.rs` |
| `src/fast_model/e3d_model_service/delta_publish.rs` | `src/model/service/delta_publish.rs` |
| `src/fast_model/model_idle_release.rs` | `src/model/idle_release.rs` |
| `src/fast_model/model_memory_store.rs` 和 `tests.rs` | `src/model/memory_store.rs` 和 `tests.rs` |
| `src/fast_model/model_write_behind.rs` | `src/model/write_behind.rs` |
| `src/data_interface/mesh_purge.rs` | `src/runtime_exec/mesh_purge.rs` |
| `src/data_interface/window_root_plan.rs` | `src/model/window_root_plan.rs` |
| `src/data_interface/room_recompute.rs` | `src/room/recompute.rs` |

### 5.3 全链路验收与仓库守卫矩阵

| 检查项 | 命令或方法（均在目标 worktree 内使用默认特性与 `./target` 执行） | 通过标准 |
|---|---|---|
| 网格与包围盒回归 | `cargo test -p aios-mesh-tessellate` | 全绿，含逐位 AABB 与 ADR-113 门面守卫 |
| 模型/缓存/回收/清理 | `cargo test --lib -- model::service::tests model::mesh_store model::mesh_lod1 model::idle_release runtime_exec::mesh_purge` | 全绿，含并发写、损坏自愈、purge 失效与空闲清理 |
| 内存仓与写回 | `cargo test --lib -- model::memory_store model::write_behind` | 全绿，含多库轮转与单根超限放行；2A 已移植时另含跨 Scope 并发测试 |
| 追踪与窗口规划 | `cargo test --lib -- tracing_telemetry model::window_root_plan::tests` | 全绿 |
| 服务健康接口 | `cargo test -p aios-server -- health` | 全绿 |
| 机械不变量与分层守卫 | `python scripts/check_repo_invariants.py --check-features`（每个阶段落地后都运行） | 通过（含 `check_layer_direction`、`check_memory_store_leaf`、`check_sealed_seams`、`check_domain_seams`） |
| 输出一致性 | 用 Phase 0 同一数据集整库生成，对比 mesh / lines 哈希清单、`world_bounds`、`room_edges` | 哈希和 `room_edges` 必须完全一致；`world_bounds` 按 Phase 1A 补充验收的规则处理 |
| 性能对比 | 按 Phase 0 的打点逐项给出前后数值和整库总耗时 | 数值记入第 6 节；某阶段没有收益时注明 |

---

## 6. 实测记录（实施时填写）

### 6.1 打点与整库指标

| 指标（耗时 / 次数） | Phase 0 基线 | 1A 后 | 1B+1C 后 | 2A 后 | 2B 后 | 3 后 |
|---|---|---|---|---|---|---|
| `bake.world_bounds` | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| `bake.element_mesh` | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| `bake.ensure_mesh_file` | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| `mesh.verify_existing`（热基线） | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| `mesh.publish` | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| `bake.room_edges` | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| 整库总耗时 | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |
| 峰值提交内存（`/health.model_cache`） | 待测 | 待测 | 待测 | 待测 | 待测 | 待测 |

### 6.2 Phase 2A 锁等待测量

| 桶 | 次数 | 等待总量 | p50 | p99 |
|---|---|---|---|---|
| Current / 读 | 待测 | 待测 | 待测 | 待测 |
| Current / 写 | 待测 | 待测 | 待测 | 待测 |
| 历史 / 读 | 待测 | 待测 | 待测 | 待测 |
| 历史 / 写 | 待测 | 待测 | 待测 | 待测 |

- 同次运行 `produce_slices` 墙钟时间：待测
- 判定结论（移植 / 跳过）与理由：待填

---

## 7. 收尾

全部阶段落地、第 5.3 节矩阵全部通过后，删除 `wt-perf-world-bounds` worktree 与 `perf/bake-world-bounds-aabb` 分支（Q2）。
