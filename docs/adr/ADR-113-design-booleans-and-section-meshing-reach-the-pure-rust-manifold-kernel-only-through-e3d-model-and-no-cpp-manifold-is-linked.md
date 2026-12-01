# ADR-113：设计布尔与参数化三角化只经 e3d-model 的 CSG 门面用纯 Rust 的 manifold-rust；本仓与 aios-core 不再链接 C++ Manifold

- 状态：**已接受**（2026-12-01。e3d-model 的迁移计划第五稿经 plannotator 批准：gen-model 自己的设计布尔一起迁、aios-core 的
  `manifold-sys` 一起删）。取代 ADR-029 的内核选择（决策 1 的 manifold-csg）与决策 4（aios-core 的 `manifold-sys` 先不动）。
- 日期：2026-12-01
- 沿用：ADR-029（设计布尔的入口、负体外让、空差集是失败）、ADR-030（参数化三角化走 `manifold_tessellate`）、ADR-093（生成器指纹的
  `RULE_TAGS`）。
- 计划与验收记录在 e3d-model 仓：`docs/plans/2026-11-30-manifold-rust-migration.md`（Phase 4b、4c、5），
  `docs/verification/2026-11-30-manifold-rust-phase*.md`。

## 背景

- 本仓的 CSG 有两处：设计与目录负体布尔（`fast_model/manifold_bool.rs` → `fast_model/manifold_csg.rs::subtract_negatives`：正体
  `batch_union`，负体按包围盒各向外让 `RES_TOL_MM` 后 `batch_difference`），参数化原语三角化（`fast_model/manifold_tessellate.rs`：
  `CrossSection::from_polygons_with_fill_rule(.., NonZero)` 后 `extrude` / `revolve`，单位箱、柱）。ADR-029 起两处都走 `manifold-csg`
  （C++ Manifold v3.5.2 的绑定，rev `2233c5a`）：构建要 cmake 与 C++ 编译器，或者预编静态库（`MANIFOLD_CSG_LIB_DIR`）。
- e3d-model 已把内核换成纯 Rust 的 manifold-rust 0.19.6（经 fork `happyrust/manifold-rust`），只经门面 `e3d_model::csg` 用。门面签名
  照 manifold-csg 0.4.0，并按 C++ v3.5.2 对齐了四处语义：惰性合批求值、`batch_union` / `compose` / `batch_difference` 是 C++ 的
  `BatchBoolean`、多环任意填充规则、带符号体积。换内核后 e3d-model 六个库整库生成快 14%、峰值内存持平（e3d-model
  `docs/verification/2026-11-30-manifold-rust-phase3.md`）。
- 于是本仓同时链接两个内核：e3d-model 带来的 manifold-rust 与自己的 manifold-csg。CI 为后者装 cmake、clang，设
  `LIBCLANG_PATH`、`CXXFLAGS`。aios-core 里还挂着更早的一份 C++ 绑定 `manifold-sys`（可选 feature `manifold`，`ManifoldRust` 等 FFI
  封装），没人开。

## 决定

**D1　本仓的 CSG 只经 `e3d_model::csg`。** `fast_model::manifold_csg`、`manifold_bool`、`manifold_tessellate` 与测试里的 `Manifold` /
`CrossSection` / `FillRule` 都是 `e3d_model::csg` 的类型。本仓不直接依赖 manifold-rust，`Cargo.toml` 里没有 `manifold-csg` /
`manifold-rust` 依赖。门面原先缺的 `batch_difference`（C++ `BatchBoolean(Subtract)`：第一个减去其余的并）在 e3d-model 补上。

**D2　`manifold` feature 留名、改成空。** 它仍管 `fast_model::manifold_csg` / `manifold_tessellate` 两个模块的门控，CI 与脚本里的
feature 清单不改。

**D3　删掉 `MeshSolid`。** 它是两个内核并存时让转网格函数同时收两种 `Manifold` 的桥。只剩一种实体，`manifold_to_plant_mesh` /
`manifolds_to_plant_mesh` / `manifolds_to_transformed_plant_mesh` 改回收具体类型。

**D4　生成器指纹追加 `csg-kernel-manifold-rust-v1`。** 本仓自己的布尔与三角化口径变了（ADR-093 实施约束 5）。部署后每个盖过
模型水位的 DESI 库整库重排一次；换 e3d-model 提交本来也触发这一次，标签让指纹自己写明原因。

**D5　构建不再要 C++ 工具链与 libclang。** CI 去掉 cmake、clang、libclang-dev、`LIBCLANG_PATH`、`CXXFLAGS`；`.cargo/config.toml` 去掉
`[env] LIBCLANG_PATH`。依赖树里 bindgen 只经 `tools/aios-patch` 的 gpui 进来，gpui 只在 macOS 上用它。

**D6　aios-core 删 `manifold-sys`。** old-aios-core 删 `manifold` feature、`manifold-sys` 依赖与 `src/csg/`。本机 `D:\work\plant-code`
下所有 Cargo.toml 都没开过这个 feature。合并后本仓 `aios_core` 的 `rev` 跟到 old-aios-core 的新提交。

## 选项与取舍

- **本仓直接依赖 manifold-rust**：要么把门面里的惰性合批与 C++ 合批规则再写一遍，要么接受即时求值与左折叠的批量并（切刀的剖分
  与 C++ 时代不同）。不如共用 e3d-model 那一份。
- **manifold-csg 留给本仓自己用**：两个内核并存，构建一直要 C++；同一份实体在两边的语义还可能分叉（体积带不带符号、`compose`
  求不求并）。
- **`fast_model::manifold_csg` 改名**：调用点约 24 处，`e3d_model_service.rs` 等大文件别的分支也在改，改名只会添冲突。模块名不变，
  模块文档写明内核来自哪里。

## 实施约束

1. 只经门面：`fast_model::manifold_csg` 的测试 `the_csg_kernel_is_reached_only_through_e3d_model` 扫 `src`、`tests`、`benches`、`examples`
   与 `Cargo.toml`，不许出现 crate 路径 `manifold_csg::` 与 `manifold_rust`，不许有 `manifold-csg` / `manifold-rust` 依赖。
2. 依赖树干净：`cargo tree -i manifold-csg-sys`（`manifold-csg`、`manifold-sys`、`cmake` 同样）找不到包。
3. 要用门面没有的 CSG 能力，在 e3d-model 的 `src/csg` 加，照 C++ v3.5.2 的语义写单测。

## 后果

- 设计布尔与参数化三角化写出的 `.mesh`、`baked_mesh_id` 变一次。几何验收照旧对 E3D 基准（`aios-database rvm-check`），见计划 Phase 5。
- 构建与 CI 不再要 C++ 编译器、cmake、LLVM；`MANIFOLD_CSG_LIB_*` 不再有用。
- `subtract_negatives`「整串差集攒着一次算」的前提不变：门面的惰性层按 C++ 的合批规则攒差集。

## 不做

- 不改 `fast_model::manifold_csg` 的模块名与公开函数名。
- 不改 `manifold` feature 的门控范围（`manifold_bool.rs` 本身不带门控，关掉 `manifold` 的构建本来就编不过，另起）。
