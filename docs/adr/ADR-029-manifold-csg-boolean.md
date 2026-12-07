# ADR-029：设计布尔改走本地 manifold-csg

状态：Accepted（2026-08-15）。内核选择（决策 1 的 manifold-csg）与决策 4 已被 ADR-113 取代（2026-12-01）：设计布尔与三角化改走
e3d-model 的 `e3d_model::csg`（纯 Rust 的 manifold-rust），aios-core 的 `manifold-sys` 已删。

关联：ADR-002（几何权威在 core3d / 已解析参数）；生产布尔入口
`apply_insts_boolean_manifold` / `apply_cata_neg_boolean_manifold`。

## 背景

设计布尔原先走旧 `manifold-sys`（aios-core `ManifoldRust`），在网格上做差集。

本地已有 `D:\work\plant-code\old\manifold-csg`（manifold3d 安全绑定，f64
`MeshGL64`、`batch_difference`、2D 挤出）。旧 `manifold-sys` 是另一份 FFI，
量化截断、手动 alloc。

## 决策

1. **第 1 刀（本期）**：设计/目录负体布尔只走 path 依赖
   `../manifold-csg/crates/manifold-csg`。gen-model 的
   `manifold_bool.rs` 不再调用 `ManifoldRust`。
2. **本期不动三角化。** SweepSolid（WALL / GENSEC 沿 SPINE 扫掠）在
   manifold-csg 里没有等价物，脊线网格器另行排期。
3. **空布尔结果不得覆盖已有 `booled_id` 网格。**
4. **不在本期改 aios-core 的 `manifold-sys` 依赖。** 布尔入口只在本仓换实现；
   aios-core 仍可编译旧 FFI，gen-model 不再使用。第 2 刀再把挤出类三角化
   迁到 `CrossSection::extrude`，并在 aios-core 删 `manifold-sys`。

## 后果

- 布尔与三角化职责分离：切洞失败只归因到布尔一侧。
- 首次编译会构建 manifold3d C++（或使用 `MANIFOLD_CSG_LIB_DIR` 预编译库）。
- `.mesh` 由索引网格写出（不再按三角打散顶点）；对拍读 `PlantMesh` 顶点即可。
- SweepSolid / snout / torus 等的三角化留待第 2 / 第 3 刀迁移。

## 否决方案

- 先改 aios-core 再改本仓：本仓布尔是唯一生产调用点，先换调用点即可验证。

## 2026-08-19 Oracle 审核修订

布尔失败采用显式 `GeometryFailurePolicy`：活动暂存窗口为 `Required` 并阻断水位；窗口外按需、延迟及基线后补为 `BestEffortFallback`，保留诊断和旧几何而不形成永久死信。

> **2026-09-03 对照（ADR-056 D1 / spec 035 T121）**：「活动暂存窗口为 `Required` 并阻断水位」一档随暂存层退役消失，
> `failure_policy` 在增量路径上固定为 `BestEffortFallback`——模型生成失败进 `model_update_pending` 重试账，不阻断水位。
