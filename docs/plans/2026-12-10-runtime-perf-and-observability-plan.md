# 运行时热路径、并发写回与可观测性优化开发计划

- 日期：2026-12-10
- 状态：已批准（Plannotator 2026-12-10）
- 目标分支：`refactor`（按仓库约定在独立 `git worktree` 开发，保持同级 `vendor/` 软链）

---

## 1. 背景与已有计划的边界对齐

近期主线与并行 worktree 已分别推进了若干大型治理，为避免重复造轮子或产生大面积合并冲突，本计划先明确边界：

| 并行工作流 | 已有范围（本计划**不重复**） | 与本计划的协同关系 |
|---|---|---|
| `wt-memory-control`（`docs/plans/2026-12-09-memory-control-plan.md`） | SurrealDB RocksDB 内存封顶、`/health.model_cache` 内存账本、`MdbReadStore` 上限、`CatalogueMeshCache::fork_shared`、`model_idle_release` 扩展与条件引入 `mimalloc` | 本计划新增的 canonical 网格缓存须挂入同一 `model_idle_release` 空闲释放链与 `/health.model_cache` 账本 |
| `wt-queue-stall-fix`（`docs/plans/2026-12-10-queue-stall-false-positive-plan.md`） | 队列停滞看门狗误报与监控代理聚合 | 本计划的写回队列指标仅作只读背压与诊断暴露，不干扰停滞告警口径 |
| `dissolve-fast-model-v2` | 拆解 `src/fast_model` → `src/model`、`src/room`、`src/spatial`、`src/history` | 下文所有涉及 `src/fast_model/*` 的路径均同步标出拆分后的 `src/model/*` 目标路径，建议协调合入顺序 |

排除上述已覆盖项后，通过直接审计当前源码热路径，确认以下 **3 类本轮纳入治理的高收益优化空间**（按投入产出比排序；开发/CI 链接器提速已明确移出本轮范围）：

1. **网格烘焙热路径存在明显重复计算与重复盘检（实证）**
   - `src/fast_model/e3d_model_service/delta_publish.rs:112-120`：每个元素在计算 `world_bounds` 时调用 `manifold_to_plant_mesh(&element.solid)`（或 `manifolds_to_plant_mesh`），内部完整执行 `to_mesh_f64()`、构建顶点位置 `HashMap` 计算折痕平滑法线、分配全部顶点/法线/索引数组（`crates/aios-mesh-tessellate/src/manifold_csg.rs:64-120`），**仅仅为了读取首循环就已算出的 `aabb`**，随后立即丢弃整个 `PlantMesh`。
   - `delta_publish.rs:1061-1068`：每个规范图元实例（`Some(instance)`）每次都会重新执行 `manifold_to_plant_mesh(&*canonical)` 并重算 SHA-256 `canonical_mesh_id`。
   - `src/fast_model/e3d_mesh_store.rs:114-121`：`ensure_mesh_file` 每次命中已存在文件都会触发磁盘 `path.exists()` + `read_mesh_file()` 反序列化 + 逐位比对，在 16 路并发生成复用的高频标准图元上产生大量重复 NTFS I/O 与反序列化开销。
2. **投影内存仓大锁与异步写回管线调度偏粗（实证）**
   - `src/fast_model/model_memory_store.rs:1129`：`ModelMemoryStore` 使用单一全局 `RwLock<HashMap<ScopeKey, ScopeState>>`，所有历史视图、实时查询与批量提交/逐出在全局竞争同一把锁。
   - `src/fast_model/model_write_behind.rs:895-938`：`worker_loop` 单飞串行刷盘，`take_due_roots` 每批线性扫描整个 `pending` 表挑首个到期 `dbnum`，且固定 `ROOTS_PER_FLUSH = 512` / `POLL_INTERVAL = 250ms`，缺少按字节/行预算自适应分批及对上游的背压观测。
3. **全链路结构化 `tracing` 尚未接通（实证）**
   - `Cargo.toml` 已声明 `tracing = "0.1.40"` 与 `tracing-subscriber = { version = "0.3.18", features = ["registry", "json"] }`，但 `crates/aios-server/src/main.rs` 仍主要依赖 `log` 与 `println!`，缺乏贯穿 HTTP → `model::service` → `window_root_plan` → `bake_element` → `write_behind` → `room::recompute` 的统一结构化 span 与慢阶段告警。

---

## 2. 已确认决策

| 编号 | 决策项 | 选定方案 |
|---|---|---|
| Q1 | 分支切出与实施节奏 | **分两波落地**：Wave A 先基于当前 `refactor` 切独立 worktree 落地 **Phase 1A**（`aios-mesh-tessellate` + `world_bounds`），改动面极小、最快验证提速收益；Wave B 待 `dissolve-fast-model-v2` 合入 `refactor` 后，直接基于 `src/model/*` 与 `src/room/*` 新路径落地 **Phase 1B / 1C、Phase 2、Phase 3** |
| Q2 | `ensure_mesh_file` 盘检短路策略 | **进程内已验集合 + 元数据轻检 `(len, mtime)`**，并在 `mesh_purge` 时主动失效；保留 `AIOS_MESH_VERIFY_CACHE=0` 开关退回全量校验 |
| Q3 | 结构化追踪与慢阶段诊断深度 | **仅复用现有 `tracing` + `tracing-subscriber`**（零新增依赖），默认零额外开销，通过环境变量按需开启 JSON 日志与慢阶段阈值告警（`AIOS_SLOW_SPAN_MS`） |
| Q4 | 本轮实施范围 | 纳入 **Phase 1、Phase 2、Phase 3**；原 Phase 4（开发与 CI 高速链接器验证）移出本轮，后续按需单开 |

---

## 3. 目标与验收线

| 验收维度 | 量化目标 / 不变量 | 对应阶段 |
|---|---|---|
| 单库全量模型生成耗时（`bake_element` 阶段） | `bake.world_bounds` 耗时下降 ≥ 70%；含大量标准图元的库 `bake.element_mesh` + `bake.ensure_mesh_file` 总耗时下降 ≥ 40% | Phase 1 |
| 几何与产物正确性不变量 | 与基线逐位对比：世界 AABB（`f32` 逐位一致）、`.mesh` / `.lines` 内容摘要、房间边与 RVM 对拍结果 100% 一致 | Phase 1–2 |
| 并发读写延迟（压测场景） | 批量增量写入期间，`GET /api/v1/spatial/*` 与历史查询 P99 延迟不因其他 `ScopeKey` 写锁产生尖刺 | Phase 2 |
| 写回队列稳定性 | 多库并发写回按 `dbnum` 有序推进，无饥饿；未 ACK 积压指标可在 `/health` 可见 | Phase 2 |
| 观测开销与可诊断性 | 默认关闭 JSON/详细追踪时吞吐回归 < 1%；开启 `AIOS_SLOW_SPAN_MS` 后可定位单根/单批慢阶段 | Phase 3 |
| 仓库守卫红线 | 通过 `python3 scripts/check_repo_invariants.py --check-features`；不触碰 `[profile.dev]` 调试信息红线 | 全阶段 |

---

## 4. 分阶段实施方案

### Phase 1：网格烘焙热路径去冗余

#### 1A. 专职世界包围盒提取，消除双倍 `manifold_to_plant_mesh`（Wave A — 立即基于 `refactor` 独立 worktree 落地）
- **目标文件**
  - `crates/aios-mesh-tessellate/src/manifold_csg.rs`
  - `src/fast_model/e3d_model_service/delta_publish.rs`（拆分后：`src/model/service/delta_publish.rs`）
- **具体改动**
  1. 在 `crates/aios-mesh-tessellate/src/manifold_csg.rs` 新增：
     - `pub fn manifold_world_aabb(solid: &Manifold) -> Option<Aabb>`
     - `pub fn manifolds_world_aabb(parts: &[Manifold]) -> Option<Aabb>`
  2. 实现仅遍历 `solid.to_mesh_f64()` 返回的 `props` 顶点坐标并按完全相同的 `Vec3::new(q.x as f32, q.y as f32, q.z as f32)` 规则归并 `Aabb`（若 `n_props < 3 || tri.len() < 3 || props.len() < n_props` 返回 `None`，与现有 `PlantMesh::default()` 语义逐位等价），彻底跳过 `source_vertices` / `source_f64` 分配、面遍历、位置 `HashMap` 建表与折痕法线计算。
  3. 修改 `delta_publish.rs` 中 `bake_element` 的 `world_bounds` 计算路径，改为直接调用 `manifold_world_aabb` / `manifolds_world_aabb`。
  4. **进一步检查**：评估 `solid.bounding_box()`（若底层 `manifold` C++ 接口提供且与 `to_mesh_f64` 顶点 `f32` 投影严格等价）是否可进一步省去 FFI 网格导出；若存在边界误差（如退化三角形过滤或未引用顶点），则坚持使用 `props` 遍历确保 100% 逐位一致。
- **验证方法**
  - 新增属性/回归测试：对标准图元、布尔结果、多部件 `parts` 与退化空实体断言 `manifold_world_aabb(s) == manifold_to_plant_mesh(s).aabb`（`f32::to_bits()` 逐位相等）。
  - 使用现有 `bench_probe` 对比全库初始化中 `bake.world_bounds` 耗时变化。

#### 1B. 规范图元（`PrimitiveMeshKey`）网格与摘要有界复用（Wave B — `dissolve-fast-model-v2` 合入后）
- **目标文件**
  - `src/model/service/delta_publish.rs`
  - `src/model/idle_release.rs`
  - `crates/aios-server/src/handlers/health_gate.rs`
- **具体改动**
  1. 为 `canonical_primitive_mesh(instance.key)` 上层建立有界进程内缓存（如默认上限 `4_096` 条、基于 `DashMap` 或分片 LRU，存储 `(Arc<PlantMesh>, String)` 即网格本体 + `canonical_mesh_id`）。
  2. `element_mesh` 命中 `Some(instance)` 时优先读取缓存，避免对同一标准图元重复执行 `manifold_to_plant_mesh` 与 SHA-256 哈希；同时调整 `bake_element` 下游引用为 `&PlantMesh` / `Arc<PlantMesh>`，避免额外克隆。
  3. 接入 `model_idle_release::release()`：空闲回收时同步清空该缓存并在 `/health.model_cache` 暴露条目数，防止违背 `wt-memory-control` 的常驻内存收敛目标。
- **验证方法**
  - 单元测试验证缓存命中与未命中路径产出完全相同的 `mesh_id`、顶点与法线字节，以及 `idle_release` 后条目归零。

#### 1C. `ensure_mesh_file` / `ensure_lines_file` 已验键短路径（Wave B，元数据轻检 `(len, mtime)`）
- **目标文件**
  - `src/model/mesh_store.rs`
  - `src/runtime_exec/mesh_purge.rs`
- **具体改动**
  1. 维护进程内有界已验表 `VERIFIED_MESH_FILES`（`DashMap<PathBuf, VerifiedFileStamp>`，上限可配，满时淘汰防无界增长），记录成功写入或校验通过的 `(len, modified)` 指纹。
  2. 在 `ensure_mesh_file` / `ensure_lines_file` 入口处：
     - 命中已验表且磁盘元数据（`len`、`modified`）一致时直接返回 `Ok(MeshWrite::Reused)`，跳过整文件读取、rkyv 反序列化与逐位对比。
     - 元数据不符或读取失败时，清除该键并落回原有 `verify_mesh_file` → `repair_mesh_file` 自愈路径（完整保留 ADR-087 D3 契约）。
  3. 在 `mesh_purge` 删除网格文件时调用 `invalidate_verified_mesh_cache()`，确保清理后的重建绝不误判命中。
  4. 提供环境变量 `AIOS_MESH_VERIFY_CACHE=0` 随时回退为全量校验模式。
- **验证方法**
  - 保留并扩展 `mesh_store.rs` 现有损坏自愈测试：写入 → 命中短路复用 → 外部篡改文件（截断/改内容）→ 自动检测并走 `MeshWrite::Repaired` 修复。

---

### Phase 2：投影内存仓分锁与写回管线调度优化（Wave B）

#### 2A. `ModelMemoryStore` 按 `ScopeKey` 细化锁粒度
- **目标文件**
  - `src/model/memory_store.rs`
  - `src/model/memory_store/tests.rs`
- **具体改动**
  1. 将 `ModelMemoryStore.scopes` 从 `RwLock<HashMap<ScopeKey, ScopeState>>` 重构为 `RwLock<HashMap<ScopeKey, Arc<RwLock<ScopeState>>>>`（外层只保护 Scope 目录表，内层保护单个 Scope 状态）。
  2. 严格规定锁序（**先拿外层读锁克隆 `Arc` → 立刻释放外层锁 → 再拿内层读/写锁**），从结构上杜绝死锁。
  3. 仅在创建新 Scope（如历史会话视图）或销毁空 Scope 时短暂获取外层写锁；高频 `Database` 写入提交、`enforce_root_limit` 逐出与 `Historical` 并发读彻底解耦。
  4. 审视跨 Scope 汇总接口（如 `footprint()`），遍历时先快照 `Vec<(ScopeKey, Arc<RwLock<ScopeState>>)>` 再逐个读锁统计，避免长时间阻塞新 Scope 注册。
- **验证方法**
  - 运行 `memory_store` 全量单元测试。
  - 新增多线程并发压力测试：一边高频提交/驱逐 `Database` Scope，一边并发读写多个 `Historical` Scope 与调用 `footprint()`，验证无死锁、无数据竞争且历史读取延迟稳定。

#### 2B. `ModelWriteBehind` 按库分桶调度与背压观测
- **目标文件**
  - `src/model/write_behind.rs`
  - `crates/aios-server/src/handlers/health_gate.rs`
- **具体改动**
  1. **按 `dbnum` 分桶 + 轮转公平调度**：在 `State` 内维护按 `dbnum` 分组的待刷队列与轮转游标（round-robin），替代当前每批线性扫描整个 `pending` 表的做法，消除多库同时积压时的某单库饥饿。
  2. **按估算负载自适应封顶批次**：保留 `ROOTS_PER_FLUSH` 上限的同时，增加单批估算行数/字节上限（对齐 `initial_persist` 的 8 MiB 事务纪律），避免单批包含超大 SITE/ZONE 根时事务过大超时重试。
  3. **背压指标与软阈值接口**：暴露 `write_behind_pressure()`（含 `pending_roots`、`blocked_roots`、`persisting_roots`、`oldest_pending_age_ms`）到 `/health.model_cache`（非阻塞读），并提供 `wait_if_backpressured(max_pending_roots)` 钩子，允许大批量初始化/连续增量在写回严重积压时主动限流，防止未 ACK 根在内存中无限堆积。
- **验证方法**
  - 复用并扩展 `model_write_behind.rs` 现有异步测试夹具（新增多 `dbnum` 轮转公平性、大事务拆批与背压水位测试）。

---

### Phase 3：全链路结构化 `tracing` 与慢阶段诊断体系（Wave B，零新增依赖）

- **目标文件**
  - `crates/aios-server/src/main.rs`
  - `crates/aios-server/src/lib.rs`
  - `src/model/service.rs`
  - `src/model/window_root_plan.rs`
  - `src/model/write_behind.rs`
  - `src/room/recompute.rs`
- **具体改动**
  1. **统一订阅器初始化**：在 `aios-server` 启动早期基于现有 `tracing` + `tracing-subscriber` 初始化 `tracing_subscriber::registry()`（兼容既有 `log` 通道，保证默认控制台格式与行为不变，不新增任何 crate 依赖）。
  2. **按环境变量开启低开销模式**：
     - `AIOS_LOG_FORMAT=json`：输出结构化 JSON 行（含 `request_id`、`dbnum`、`root`、`stage`、`elapsed_ms`）。
     - `AIOS_SLOW_SPAN_MS=<N>`（默认关闭，开启后按阈值生效）：挂载轻量自定义 `Layer`，仅当关键 span 超过阈值时输出一条带结构化上下文的 `WARN` 摘要，正常快请求零日志噪音。
  3. **核心路径关键 Span 埋点**：
     - HTTP 层：为关键生成/空间/房间端点附带 `request_id`、`route` span。
     - 模型层：`window_root_plan`、`produce_slices`、`bake_element`（聚合级，避免为每个小图元打逐条日志）、`persist_batch`、`room_recompute` 挂载带 `dbnum` / `root_count` 字段的 `tracing::info_span!`。
- **验证方法**
  - 单元测试验证自定义慢 span `Layer` 在超阈值时准确记录字段、未超阈值时零输出。
  - 本地运行单库增量测试，确认 `AIOS_LOG_FORMAT=json` 与默认模式日志均正常且 `RUST_LOG` 过滤生效。

---

## 5. 关键风险与避坑点

1. **包围盒逐位一致性风险（Phase 1A）**：`manifold_to_plant_mesh` 当前在 `n_props < 3 || tri.len() < 3` 时返回空 `PlantMesh`（`aabb = None`），新函数必须复刻同一空网格判定，不能仅看 `props.len()` 而对无三角形的孤立点云产出非空 AABB。
2. **缓存膨胀回流风险（Phase 1B / 1C）**：`wt-memory-control` 正在收紧常驻内存，本计划新增的 canonical 网格缓存与已验文件表**必须是有界容量**，且全部纳入 `model_idle_release` 清理与 `/health.model_cache` 观测。
3. **损坏网格自愈破坏风险（Phase 1C）**：必须保持 ADR-087 D3 契约；所有外部删除/清理入口（`mesh_purge`）必须联动失效缓存，且需有环境变量开关可一键关闭缓存。
4. **锁序与跨 `.await` 持锁风险（Phase 2A / 2B）**：`ModelMemoryStore` 内外层均为 `std::sync::RwLock`，绝不可跨越 `.await` 持锁；必须严格遵守「先外后内、拿 `Arc` 即放外锁」纪律。
5. **分支合入与仓库守卫**：本计划全程零新增第三方依赖；合入前须运行 `python3 scripts/check_repo_invariants.py --check-features`，Wave A（Phase 1A）提交保持独立小 diff，便于 `dissolve-fast-model-v2` 合入时自动对齐。

---

## 6. 验证与回滚矩阵

| 波次 / 阶段 | 自动化门禁 | 实测对比指标 | 回滚策略 |
|---|---|---|---|
| Wave A · Phase 1A | `cargo test -p aios-mesh-tessellate` + `delta_publish` 逐位 AABB 回归 | `bench_probe` 中 `bake.world_bounds` 耗时 | 独立提交回退 `world_bounds` 调用方 |
| Wave B · Phase 1B | `delta_publish` + `idle_release` 单测 | `bake.element_mesh` 耗时与 `/health.model_cache` | 独立提交或将缓存上限设为 `0` |
| Wave B · Phase 1C | `mesh_store` 并发写/损坏自愈/purge 联动单测 | `bake.ensure_mesh_file` 耗时与磁盘 IOPS | 环境变量 `AIOS_MESH_VERIFY_CACHE=0` 即刻关闭 |
| Wave B · Phase 2A | `memory_store` 单测 + 多 Scope 并发压测 | 高并发写入下历史/空间查询 P99 延迟 | 独立 PR 回退 `ScopeKey` 分锁改动 |
| Wave B · Phase 2B | `write_behind` 轮转公平与背压单测 | 多库积压吞吐、最大单事务字节与 `/health` 背压指标 | 独立提交回退调度器/背压阈值设为不限 |
| Wave B · Phase 3 | 慢 Span `Layer` 单测 + `aios-server` 启动集成测试 | 默认模式下吞吐开销 < 1%、慢请求日志可读性 | 关闭环境变量（默认无 JSON/慢 span 噪音） |
