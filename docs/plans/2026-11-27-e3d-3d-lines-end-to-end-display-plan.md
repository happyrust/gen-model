# E3D 3D 线段全链路绘制开发计划（`e3d-model` → `e3d-sdk` → `gen-model` → `plant-ui` / `plant3d-web`）

- 日期：2026-11-27
- 状态：**已完成（D1–D7 全 5 期落地 + 真实库 / 桌面端 / 浏览器端到端实测验收通过，2026-11-28）**
- 替代与演进：吸收并升级 `docs/plans/2026-10-23-marker-lines-glb-display-plan.md`（原草稿仅覆盖 `SNOD` + 37 组且假设前端走 GLB；本计划基于 2026-11-27 现网基线，纳入 Round 14–21 全部 10 类 3D 线段、`e3d-sdk` ABI v2 `LineEntry`、已落地的 `mesh-purge` 与 `.mesh` / `meshes/batch` 架构，并同步覆盖 `plant-ui` Bevy 桌面端与 `plant3d-web` Three.js Web 端）。

---

## 1. 现状基线与断点清单

基线版本：`e3d-model@af5d984`、`e3d-sdk@0ea5998`、`e3d-sdk-ffi@a7250ba`、`bindings@0897e15`、`gen-model@refactor`、`plant-ui`、`plant3d-web`。

| 层级 | 现网事实 | 当前断点 |
|---|---|---|
| `e3d-model` | 已输出 10 类 3D 线段：`GenerationOutcome::marks`（`REFGLN` 含 `GRIDCY×GRIDPL`、`REFGAR`、`AIDLIN`/`AIDCIR`/`AIDARC`、`TRNCUR` 53 条/4,752 段、`SNOD`/`RNODE`/`CNODE`、无规格 `CABLE`、无 `SPRE` `SCTN`/`GENSEC`、无 `FTHICK` `STRFLT`）+ `GeneratedElement::degenerate_parts`（目录 `LINE` 含 `REPRE CL ON` 15 步 Bezier）+ `is_invalid_tubi` | ① `IncrementOutcome` 不含 `marks` 增删；② `catalogue.rs` 在 `solids.is_empty()` 时跳过纯 `LINE` 目录件；③ `SLINE` 计入 `ignored_lines`；④ `gen_ams`/`update_ams` 的 `.obj` 只写三角面 `f` 未写 `l` 线 |
| `e3d-sdk` / FFI / C# / Python | 全量 `meshes()` 已零拷贝透出 `MeshSet::lines`（`LineEntry.points` 为 `(n, 2, 3)` `f32` mm） | `meshes_changed*` 增量只带回挂在实体上的目录 `LINE`，缺 `mark_upserts` / `line_removals` |
| `gen-model` | `is_invalid_tubi` 与 `/api/v1/spatial/centerline` 已通；`e3d_mesh_store`、`.mesh` 直连、`POST /api/v1/meshes/batch`、`mesh-purge` 已落地 | `e3d_model_service.rs::generate_snapshot_from_set` **丢弃了 `outcome.marks` 和 `degenerate_parts`**；`ProjectedGeometry` / `inst_relate` 仅支持三角网，无独立线框存储与 HTTP 出口 |
| `plant-ui` (Bevy) | `crates/plant-ui-view3d` 已有成熟 `PrimitiveTopology::LineList` 批渲染（`is_invalid_tubi` 虚线、地面网格、尺寸线、房间面板轮廓）与 PBR/E3D 无光照线材质 | 只渲染 `is_invalid_tubi`，未接 E3D 线框数据源与图层开关 |
| `plant3d-web` (Three.js) | 已用 `THREE.LineSegments` / `LineDashedMaterial` / `MeshLine` 绘制批注云线、选框与包围盒 | `DTXLayer` 仅打包三角网 GPU 纹理，模型加载链无独立线框图层；`is_invalid_tubi` 画琥珀色实体 |

---

## 2. 硬不变量（不可妥协）

1. **线体分离、零统计污染**：E3D 线框 **绝不进入** `ProjectedGeometry`、`inst_relate`、`tubi_relate`、`GLOBAL_AABB_TREE`（空间树）、房间归属、碰撞/净距（`/nearby`、`nearest-clearance`、`surface-clearance`）与体积表；由独立表/投影 `ProjectedLine` 按构造隔离，并用静态/集成守卫测试钉死。
2. **纯线框根视为有效产物**：`GRIDWLD /GRID`（`ams251007` 31,618 条 `REFGLN`）、`AIDGRO`、纯地形等高线根等只产线不出实体的根，计入 `RootReceipt.published_line_count`，不再进水位欠账或连败判死。
3. **零破坏向后兼容**：`gen-model` 在 `/api/v1/health` 宣告 `capabilities.model_lines: true`；老客户端完全不受影响，新客户端连老后端自动探测降级；`e3d-sdk-ffi` 保持既有 183 个 C ABI 符号零破坏。
4. **大场景合批绘制**：服务端与前端按 `(root/dbno, LineKind)` 聚合为紧凑 `Float32Array` 线段批（`ams251007` 31,618 条线 ≈ 760 KB），两端 3D 视口单批 Draw Call 绘制，禁止逐条线段建节点。

---

## 3. 核心架构决策点（请在 Plannotator 中批注；未批注即按推荐）

| ID | 决策项 | 备选方案 | 推荐与理由 |
|---|---|---|---|
| **D1** | `LineKind` 语义分类 | (a) 5 档：`grid`（`REFGLN`/`REFGAR`）、`drafting_aid`（`AIDLIN`/`AIDCIR`/`AIDARC`）、`terrain`（`TRNCUR`）、`node`（`SNOD`/`RNODE`/`CNODE`）、`centreline`（目录 `LINE`/`SLINE`、无规格 `CABLE`、无 `SPRE` `SCTN`/`GENSEC`、无 `FTHICK` `STRFLT`）；(b) 不分类 | **(a)**：前端可按专业图层独立显隐与分色；默认开启 `grid` + `drafting_aid` + `terrain`，`node` / `centreline` 默认关闭可一键开启。 |
| **D2** | `gen-model` 存储与传输形态 | (a) 独立 `ProjectedLine` + 内容寻址 `<id>.lines` 文件（独立 SHA-256 域，复用原子写-校-修）+ 独立查询路由 `POST /api/v1/model/lines`（支持单根与 `generation_roots[]` 批量）；(b) 塞进 `PlantMesh` / `.mesh` / `DTXLayer` | **(a)**：`.mesh` 与 `DTXLayer` 是冻结三角网契约，混入线段会污染校验与下游所有空间/体积统计；独立路由与文件按构造隔离。 |
| **D3** | `POST /api/v1/model/lines` 线格式 | (a) 同时支持 JSON（默认，便于排查）与 8 字节对齐二进制流（`format=bin` 或 `Accept: application/octet-stream`，零拷贝直建 `Float32Array`）；(b) 纯 JSON | **(a)**：31,618 条轴网线二进制流仅 ~760 KB、解码 < 1 ms 且零 GC；保留 JSON 便于 curl 与单测。 |
| **D4** | 增量更新是否包含线框 | (a) `e3d-model::increment` 与 `e3d-sdk::MeshDelta` 同步支持 `mark_upserts` / `mark_removals`（含 `GRIDPL`/`GRIDCY`/`TRNCLG`/`TRNCEL`/`GENPRI` 级联）；(b) 仅全量生成，不做线框增量 | **(a)**：保证改 `AIDLIN.ZLEN`、移 `GRIDPL` 或调 `TRNCLG.ELEVAT` 时视口线框实时同步，闭环增量等价性。 |
| **D5** | `plant3d-web` 渲染层与 `is_invalid_tubi` | (a) 与 `DTXLayer` 并行的 `LineOverlayLayer`（`THREE.Group` + 合批 `THREE.LineSegments`，1px，禁用 raycast 拾取与 X 光替换）；`is_invalid_tubi` 暂维持现有琥珀色实体不破既有测试；(b) 引入 `Line2` 粗线并把 `is_invalid_tubi` 改虚线 | **(a)**：与 `DTXLayer` 解耦、首版轻量稳健，不破既有测试；后续需要粗线或拾取可独立升级。 |
| **D6** | `plant-ui`（Bevy）渲染层 | (a) 复用 `plant-ui-view3d` 既有 `PrimitiveTopology::LineList` 批渲染，按 `(scope_root, LineKind)` 合成单 `Mesh`，复用无光照 PBR/E3D 线材质；(b) 逐条线段 spawn 实体 | **(a)**：与 `dimension_line_mesh` 同款模式，3 万条网格线仅 1 个 Draw Call。 |
| **D7** | 开工范围与 `gen-model` 分支策略 | (a) 全 5 期按序推进；`gen-model` 在当前 `refactor` 工作区增量开发（严禁触碰无关既有改动）；(b) 先做 Phase 1–2（`e3d-model` + `e3d-sdk`）；(c) `gen-model` 另起 worktree | **(a)** 或按你批注指定具体期数与分支策略。 |

---

## 4. 任务拆解与验收标准（Tasks & Checkpoints）

### Phase 1：`e3d-model` 生成与增量补全

#### Task 1.1：纯 `LINE` 目录件与 `SLINE` 出线
- **说明**：将目录 `SLINE` 接入 `catalogue_line_parts`（与 `LINE` 同走 `CRCURV`）；当目录件无正体（`solids.is_empty()`）但有有效 `DegenerateCatalogueShape::Line` 时，通过 `CatalogueMemberBuild::mark_lines` 交由 `pipeline.rs` 发出 `EmitEvent::Mark`，不再被丢弃。
- **涉及文件**：`vendor/e3d-model/src/catalogue.rs`、`vendor/e3d-model/src/pipeline.rs`
- **估算规模**：Small（2 文件）
- **验收标准**：
  - [x] `SLINE` 与 `LINE` 同口径产线，不再静默归入 `ignored_lines`。
  - [x] 纯 `LINE` 目录件（及 `LEVEL 0 + REPRE CL ON` 仅中心线场景）在 `GenerationOutcome::marks` 中产出对应 `MarkLines`。
  - [x] 既有 `rvm-check` / `repre_insu_prof_cl_e3d31_real` / `drafting_aids_real` 0 回归。

#### Task 1.2：`UpdatePlan` / `IncrementOutcome` 线框增量与级联
- **说明**：在 `UpdatePlan` 增加 `regenerate_marks` / `remove_marks`，在 `IncrementOutcome` 增加 `mark_upserts: Vec<MarkLines>` / `mark_removals: Vec<RefNo>`；规划器追踪 `Category::Wireframe` 与 `exports_mark_as_lines` 的直接增删改，并对 `GRIDPL`/`GRIDCY`（经 `GRDREF` 反向表及子成员）、`TRNCLG`/`TRNCEL`/`GENPRI`（经属主/同 `TRNMOD` 扫描）级联对应 `REFGLN`/`REFGAR`/`TRNCUR`；同步补齐 `gen-model` 中 `UpdatePlan` 初始化器。
- **涉及文件**：`vendor/e3d-model/src/increment.rs`、`vendor/e3d-model/src/cross_db_increment.rs`、`vendor/e3d-model/tests/increment_lines_real.rs`（新增）、`gen-model` 对应 `UpdatePlan` 构造点
- **估算规模**：Medium（4–6 文件）
- **依赖**：Task 1.1
- **验收标准**：
  - [x] 修改 `AIDLIN.ZLEN` / `AIDARC.SWEEP`、移动 `GRIDPL.POS`、修改 `TRNCLG.ELEVAT`、删除 `REFGAR` 后，`Full(base) ⊕ Increment_lines == Full(target)` 逐端点严格等价。
  - [x] 4 项静态守卫（`noun_coverage` / `attribute_reads_guard` / `ancestor_reads_guard` / `reference_reads_guard`）全绿。

#### Task 1.3：`gen_ams` / `update_ams` 可选 OBJ 线框导出（`--obj-lines`）
- **说明**：为 `gen_ams` 与 `update_ams` 增加 `--obj-lines` 开关（默认关，保持既有 `.obj` 逐字节兼容），开启时将 `marks` 与 `degenerate_parts` `Line` 写出标准 OBJ `v`/`l` 记录（或独立 `lines.obj`）。
- **涉及文件**：`vendor/e3d-model/src/bin/gen_ams.rs`、`vendor/e3d-model/src/bin/update_ams.rs`
- **估算规模**：Small（2 文件）
- **验收标准**：
  - [x] 默认行为与现有输出完全一致；开启 `--obj-lines` 后 Blender / MeshLab 可直接加载显示全部 3D 线段。

#### Checkpoint 1（Phase 1 完成）
- [x] `cargo clippy --all-targets -- -D warnings`（0 告警）
- [x] `cargo test --lib` + 4 项静态守卫 + `drafting_aids_real` + `increment_lines_real` + `increment_cross_db_and_cata_real` + `repre_insu_prof_cl_e3d31_real` 全绿

---

### Phase 2：`e3d-sdk` / `e3d-sdk-ffi` / C# / Python 增量透出

#### Task 2.1：`e3d-sdk` `MeshDelta` 合并 `mark_upserts` 与 `line_removals`
- **说明**：`mesh_delta_from_outcome` 同时合并 `outcome.mark_upserts` 与 `outcome.upserts` 的线段，`MeshDelta` 增加 `line_removals: Vec<String>`，`LineEntry` 增加 `kind` 语义分类。
- **涉及文件**：`vendor/e3d-sdk/src/graphics/mesh.rs`、`vendor/e3d-sdk/src/graphics/manager.rs`、`vendor/e3d-sdk/tests/real_db_gate.rs`
- **估算规模**：Small（3 文件）
- **依赖**：Task 1.2

#### Task 2.2：C ABI (`e3d-sdk-ffi`) 与 C# / Python 绑定同步
- **说明**：增量暴露 `line_removals` 与 `LineKind`（保持既有 183 函数 ABI 零破坏），`cbindgen` 更新 `e3d_sdk.h`，C# 跑 `Generate-PInvoke.ps1` 并补 `LineRemovals`，Python 经 `maturin develop --release` 透出并扩充 Conformance 用例。
- **涉及文件**：`vendor/e3d-sdk-ffi/src/graphics.rs`、`vendor/e3d-sdk-ffi/include/e3d_sdk.h`、`vendor/bindings/csharp/E3d.Sdk/*`、`vendor/bindings/python/src/graphics.rs`
- **估算规模**：Medium（5+ 文件）
- **依赖**：Task 2.1

#### Checkpoint 2（Phase 2 完成）
- [x] `e3d-sdk` / `e3d-sdk-ffi` clippy 0 告警 + 全部测试通过
- [x] C# `Generate-PInvoke.ps1 -Check` + `dotnet test` 全绿；Python `pytest` 全绿；`Run-Smoke.ps1` 全绿

---

### Phase 3：`gen-model` 线框存储、生命周期、隔离守卫与 HTTP API

#### Task 3.1：独立线框数据模型、`<id>.lines` 内容寻址存储与持久化
- **说明**：定义 `LineKind` 与 `ProjectedLine`；在 `e3d_mesh_store.rs` 新增 `<meshes_dir>/<line_id>.lines` 二进制内容寻址读写/校验/修复（魔数 `E3DL` + version + count + `f32` 扁平坐标）；在 `model_memory_store.rs` 增加按 `ProjectionScope` 分区的 `lines` 存储与 `RootReceipt.published_line_count`；在 `model_db_adapter.rs` 同步持久层适配器。
- **涉及文件**：`gen-model/src/fast_model/e3d_mesh_store.rs`、`gen-model/src/fast_model/model_memory_store.rs`、`gen-model/src/fast_model/model_db_adapter.rs`
- **估算规模**：Medium（3 文件）
- **依赖**：Task 1.2
- **验收标准**：
  - [x] 内容寻址摘要覆盖 `kind` + 全部端点；损坏 `.lines` 文件原地原子修复；并发发布只写一次。
  - [x] `published_geometry_count == 0 && published_line_count > 0` 的根视为有效已生成。

#### Task 3.2：`e3d_model_service` 生成/增量接通 + `mesh_purge` 清理 + 统计隔离守卫
- **说明**：`GeneratedSnapshot` 保留 `marks`，全量与增量落盘同步投影 `outcome.marks` 与 `degenerate_parts` `Line`；`mesh_purge.rs` 在范围清理/强制重生成时按引用计数安全回收无引用 `.lines` 文件；新增源码与集成守卫 `marker_lines_never_enter_spatial_tree_rooms_or_volumes`。
- **涉及文件**：`gen-model/src/fast_model/e3d_model_service.rs`、`gen-model/src/data_interface/mesh_purge.rs`、`gen-model/src/fast_model/aabb_tree.rs`（仅测试钉）
- **估算规模**：Medium（3–4 文件）
- **依赖**：Task 3.1
- **验收标准**：
  - [x] 空间树、房间归属、`/nearby`、`nearest-clearance`、`surface-clearance`、体积表对含线框库的输出与改前逐字一致。
  - [x] 删除含线框子树后 `.lines` 文件与行被正确回收，跨根共享 `.lines` 不被误删。

#### Task 3.3：Web Service `POST /api/v1/model/lines` 与能力宣告（+ 可选 GLB `LINES`）
- **说明**：在 `/api/v1/health` 的 `capabilities` 增加 `model_lines: true`；实现 `POST /api/v1/model/lines`（支持 `generation_root` / `generation_roots[]`、可选 `kinds` 过滤、JSON 与 8 字节对齐二进制流）；可选在 `mesh_glb.rs` 增加 `lines_to_glb`（`mode: 1 LINES`）；更新 `docs/specs/web-service-api.md`。
- **涉及文件**：`gen-model/src/web_service/mod.rs`、`gen-model/src/web_service/handlers.rs`、`gen-model/src/web_service/model_lines.rs`（新增）、`gen-model/src/web_service/mesh_glb.rs`、`gen-model/docs/specs/web-service-api.md`
- **估算规模**：Medium（4–5 文件）
- **依赖**：Task 3.2
- **验收标准**：
  - [x] 真库实测：`aps250212_0001` 生成后 `/api/v1/model/lines` 返回 53 条 `TRNCUR`（4,752 段）；`ams251007_0001` 返回 31,618 条 `REFGLN`，二进制流解码耗时 < 5 ms。

#### Checkpoint 3（Phase 3 完成）
- [x] `cargo check --all-targets`（含服务端全特性）exit 0
- [x] `cargo test --lib -- e3d_mesh_store model_memory_store model_lines mesh_purge spatial room_resident model_impact` 全绿

---

### Phase 4：`plant-ui`（Bevy 桌面端）线框绘制接入

#### Task 4.1：客户端能力探测与 `/api/v1/model/lines` 拉取
- **说明**：`HealthCapabilities` 增加 `model_lines: bool`；在 `model_update_api.rs` / `read_face/service.rs` / `data.rs` 中，随 `ModelLoad::Scopes` / `Replace` 并行拉取线框批次，老后端自动跳过。
- **涉及文件**：`plant-ui/crates/plant-ui/src/lib.rs`、`plant-ui/crates/plant-ui/src/task_queue.rs`、`plant-ui/crates/plant-ui-app/src/{model_update_api.rs, read_face/service.rs, data.rs}`
- **估算规模**：Medium（5 文件）
- **依赖**：Task 3.3

#### Task 4.2：Bevy `PrimitiveTopology::LineList` 合批渲染与图层开关
- **说明**：在 `plant-ui-view3d` 按 `(scope_root, LineKind)` 将线段合并为单个 `LineList` `Mesh`，挂到模型场景根，复用无光照 PBR/E3D 线材质按 `LineKind` 着色、不挂拾取碰撞组件；随节点眼睛显隐与清理同步生命周期，工具栏补 5 类线框开关。
- **涉及文件**：`plant-ui/crates/plant-ui-view3d/src/{lib.rs, look_materials.rs}`、`plant-ui/crates/plant-ui-app/src/main.rs`
- **估算规模**：Medium（3 文件）
- **依赖**：Task 4.1

#### Checkpoint 4（Phase 4 完成）
- [x] `plant-ui` `cargo test` 全绿（含契约、老后端降级、`LineList` 合批单测）
- [x] 桌面实测加载 `aps250212`（地形 + 53 条等高线）与 `ams251007`（31,618 条轴网线），图层开关与隐藏清理正常

---

### Phase 5：`plant3d-web`（Three.js Web 端）线框绘制接入

#### Task 5.1：Web API 客户端、二进制流解码器与模型装载协同
- **说明**：`GenModelV1Capabilities` 新增 `model_lines?: boolean`；新增 `genModelV1ModelLines()` 与 8 字节对齐二进制流解码器（零拷贝 `Float32Array`）及金样单测；在 `useModelGeneration.ts` 中与 `records` 并行装载。
- **涉及文件**：`plant3d-web/src/api/genModelV1Api.ts`、`plant3d-web/src/model-source/genModelV1/*`、`plant3d-web/src/composables/useModelGeneration.ts`
- **估算规模**：Medium（4 文件）
- **依赖**：Task 3.3

#### Task 5.2：独立 `LineOverlayLayer`（`THREE.LineSegments`）与 UI 图层面板
- **说明**：新增与 `DTXLayer` 并行的 `LineOverlayLayer`，按 `(dbno, rootKey, LineKind)` 合批生成 `THREE.LineSegments`（E3D mm → design-world m 统一换算、1px、禁用 `raycast` 不参与拾取/X 光材质替换），严格在隐藏/卸载/重载时 `dispose()` 释放 GPU 缓冲；在显示设置面板增加 5 类线框开关。
- **涉及文件**：`plant3d-web/src/utils/three/lineOverlayLayer.ts`（新增）、`plant3d-web/src/composables/useDbnoInstancesDtxLoader.ts`（旁路协调）、显示面板 Vue 组件、对应 `vitest` 单测
- **估算规模**：Medium（4–5 文件）
- **依赖**：Task 5.1

#### Checkpoint 5（Phase 5 完成）
- [x] `plant3d-web` `vitest` 单测全绿（契约、二进制流解码、`LineOverlayLayer` 装卸/显隐/禁拾取、老后端降级）
- [x] 浏览器实测 `aps250212`、`ams251007`、`ams8000` 线框显示、开关切换与卸载无 GPU 泄漏

---

## 5. 依赖拓扑

```text
Phase 1 (e3d-model: 纯 LINE / SLINE / IncrementOutcome marks / --obj-lines)
   ├──► Phase 2 (e3d-sdk / FFI / C# / Python 增量线框透出)
   └──► Phase 3 (gen-model: ProjectedLine + .lines + /api/v1/model/lines + 隔离守卫)
           ├──► Phase 4 (plant-ui: Bevy LineList 合批绘制 + 图层开关)
           └──► Phase 5 (plant3d-web: Three.js LineOverlayLayer + 图层开关)
```

---

## 6. 风险与不做事项

- **风险**：
  1. `gen-model` `refactor` 当前存在用户未提交本地工作，Phase 3 动工前需按 D7 确认工作区或 worktree 策略，严禁影响无关改动。
  2. 大轴网（31,618 线）若走 JSON 逐点易产生内存峰值，必须以 D3 二进制流为主路径、两端按 `(root, kind)` 合批。
  3. 跨根共享 `.lines` 文件的回收必须复刻 `mesh-purge` 的引用检查，避免误删。
  4. 浏览器 WebGL `LineSegments` 线宽受驱动限制恒为 1px；首版以清晰合批 1px 为目标，粗线/虚线样式留待后续按需演进。
- **本期不做**：
  - 将线框转为细实体杆（已否决的旧方案 B）；
  - 线框参与拾取/选中/碰撞/房间/体积统计；
  - 修改 `plant3d-web` 既有 `is_invalid_tubi` 琥珀色告警体表现（除非你在 D5 批注要求同步改虚线）。

---

## 7. 批准栏（Plannotator）

- [x] **Approve**：按上述决策（D1–D7 推荐项）批准并实施完成

---

## 8. 实测验收记录（2026-11-28）

### 提交清单
- `vendor/e3d-model`：`1e0ee64`
- `vendor/e3d-sdk`：`56698e8`（41/41 passed）
- `vendor/e3d-sdk-ffi`：`8b6b98e`（186 C ABI 符号，6/6 passed）
- `vendor/bindings`：`745167e`（C# 14/14，Python 23/23，Smoke 17/17）
- `gen-model`：保留在当前 `refactor` 工作树（按 D7 不扰动既有本地修改；467 + 483 单元/集成测试全过；真库 `real_db_aps250212_and_ams251007_lines_pipeline_and_binary_stream` 通过）
- `plant-ui`：`2808433e3`、`c0eb5f27b`（工作区 946 passed, 0 failed + 实时服务端端到端测试通过）
- `plant3d-web`：`bf7544d9`、`c308eda8`、`3ce276ae`（`type-check` 0 错误、`vitest` 605 passed、`vite build` 通过）

### 真实服务与端到端实测结果（独立内存沙箱 `aios-database.exe --release`，端口 18122 / 18123 / 13122）
- **实时 HTTP + `PML1` 二进制流**：
  - `ams251007`（`2013287551/1` `/GRID`）：`31,618` 条 `REFGLN` / `31,618` 段，`PML1` 二进制流 `759,024 B`，零拷贝解码 **`0.025 ms`**（< 5 ms），`solid_records_total = 0`；
  - `aps250212`（`2013286756/1`）：`53` 条 `TRNCUR` / `4,752` 段，`PML1` 二进制流 `117,040 B`，零拷贝解码 **`0.063 ms`**，`spatial_tree.entries = 0`（零污染）；
  - `ams8000`（`24384/46` `/1RX03-PIPEBJ`）：`514` 实体对象 + `889` 条线框（`centreline: 500`, `node: 389`，共 `1,667` 段），`PML1` `53,856 B`，零拷贝解码 **`0.068 ms`**；`AMS spatial_tree.entries = 2,416`（仅实体，零线框进入空间树）。
- **浏览器实测（真实 Chrome + Playwright + Three.js `LineOverlayLayer`）**：
  - `ams251007`：单批 `THREE.LineSegments`（`batchCount=1`, `63,236` 顶点），自动毫米转米并居中取景，点击「查看工具设置 → 轴网」开关显隐正常，`raycastHits=0`，卸载 `BufferGeometry.dispose()` `1/1`；
  - `aps250212`：单批 `THREE.LineSegments`（`batchCount=1`, `9,504` 顶点），点击「等高线」开关正常，`raycastHits=0`，卸载 `dispose()` `1/1`；
  - `ams8000 /1RX03-PIPEBJ`：`514` 管道实体 + `2` 线框批（默认关，点击「中心线」开关后金色管中心线与管道实体精确叠加），`raycastHits=0`，卸载 `dispose()` `2/2`。
  - 实测报告与截图：`gen-model/.agent-tmp/lines-e2e/screenshots/{report.json, ams251007_grid_on_ui.jpg, aps250212_terrain_on.jpg, ams8000_pipe_lines_toggled_on_ui.jpg}`。
- **桌面端实测（`plant-ui` `live_model_lines_e2e_ams251007_aps250212_ams8000`）**：
  - 直连真实 `18122` / `18123` 服务完成能力探测、二进制流解码与 Bevy `PrimitiveTopology::LineList` 合批构建（`ams251007`: 1 Mesh / 63,236 顶点；`aps250212`: 1 Mesh / 9,504 顶点；`ams8000`: 2 Mesh / 3,334 顶点，全程 `0.12 s`）。
