# Bevy 0.20.1 / glam 0.33 升级：服务端这条线的证据（2026-11-27）

对应 plant-ui 仓的计划 `docs/plans/2026-11-27-bevy-egui-upgrade-plannotator.md` 阶段一。本文只写 gen-model 与它的依赖仓（old-aios-core、e3d-model、plant-mbd、pipe-model、nalgebra fork、rust-ploop-processor）；plant-ui 那一半另记。

全部工作在成套 worktree `D:/work/plant-code/old/wt-bevy20/` 里做。各仓的升级分支在 2026-11-29 推到了 GitHub（§2.7），各仓的主线都没有动。日志在 `_logs/`，产物在 `_evidence/`，脚本在 `_scripts/`（路径都相对 `wt-bevy20/`）。

## 结论

- 这条线已经在 Bevy 0.20.1（crates.io 正式版，不再用 gitee fork）+ glam 0.33.12 上编过、测过，各层结果与升级前逐项相同。
- 落库字节没变。rkyv 归档布局（`.mesh` 文件、`trans:` / `aabb:` 记录 id 的输入）逐字节一致；语料目录里 118,452 个真实 `.mesh` 文件，新旧两版读出来的内容相同，重新序列化也还是原字节。
- 数值没变。服务端实际调用的 170 个 glam 函数（4,699 处）在 glam 0.29.3 与 0.33.12 之间逐位相同。升级本来会让 5 个函数的结果末位变掉（共 15 处调用），这 5 个已按旧算式留在本仓代码里；e3d-model 六个样例库全量生成（70,587 件）的产物与升级前逐字节相同。
- 连真库的一层在阶段四（2026-11-28）补了：隔离栈上对 AMS `dbnum=7997` 整库重生成，换依赖前后的程序落出的 11 张模型表逐行相同，15,508 个 `.mesh` 没有一个被重写（§2.6）。
- 2026-11-29 收口（§2.7）：升级分支并进了 GitHub 上最新的 `refactor`（`cb8ae599b`）；nalgebra、rust-ploop-processor 改用 GitHub，aios_core 的 rev 改到了新提交；各仓的升级分支都推到了 GitHub。合并后的树上，除了两类与升级无关的红（本地提交里对未提交代码的引用、GitHub 主线自己带着的 4 条结构测试），各层与合并前相同或更好。还没做的见「交接」。
- 2026-11-29 下午（§2.8）：e3d-model 的升级分支并进了它的 main（`88be3a7`），六个样例库的产物与 main 逐字节相同；gen-model 的升级分支上补了四个提交（悬空接线、`UpdatePlan` 新字段、4 条结构测试、读取集合），配并好的 e3d-model，CI 离线各层第一次全绿。这一轮的提交只在本地。

## 各仓的提交

| 仓 | 分支 | 提交（旧 → 新） |
|---|---|---|
| old-aios-core | `upgrade/bevy-0.20`，基点 `1d17e36` | `714f560` rkyv 包装；`e3e0766` Transform 入口与两处旧算式；`39d45a3` derive_more / `angle_to`；`f949901` 换依赖；`2a96a2f` nalgebra、rust-ploop-processor 改用 GitHub（2026-11-29） |
| e3d-model | `upgrade/glam-0.33`，基点 `aa7fc2b` | `629fb5d` `glam_pin`；`711f60b` glam 0.33；`88be3a7` 并入 main（`3352bb6`，2026-11-29 下午，未推） |
| plant-mbd | `upgrade/glam-0.33`，基点 `3dbf13a` | `cdf5de8` glam 版本要求放宽到 0.29–0.33 |
| gen-model | `upgrade/bevy-0.20`，基点 `b38334d05` | `f4a9a4e7b` 归档金标准；`09840b5b7` 改走 aios_core 入口、数值金标准；`6625d3dee` 换依赖；`06126bd70` rust-ploop-processor；`0cfa4d9ee` 并入 GitHub 的 `refactor`、`f607fdb54` 依赖改用 GitHub（2026-11-29）；`1d5601383` 去掉悬空接线、`382ce5102` `UpdatePlan` 新字段、`ef3182e27` 结构测试、`0e975d865` 读取集合（2026-11-29 下午，未推） |
| nalgebra（fork；2026-11-29 起在 `github.com/happyrust/nalgebra`） | `glam-0.33` | `b1ac7e0f` 加 `glam033` / `convert-glam033` |
| rust-ploop-processor（2026-11-29 起在 `github.com/happyrust/rust-ploop-processor`） | `glam-0.33` | `8c54e6e` glam 0.33 |

提交是按「先做在旧依赖上也成立的准备，最后一步才换依赖」排的：每个仓换依赖之前的提交在 glam 0.29.3 + bevy fork 上不改变任何结果（在基线副本上验过，见 §2.5），换依赖那一个提交只剩清单、锁文件和改名。

`Cargo.lock`（gen-model）：1065 → 1068 个包。Bevy 一族 13 个 crate 从 gitee fork 换成 0.20.1，bevy_log 等 7 个包退出；glam 由 0.29.3 换成 0.33.12（rvm-rs 自带的 0.30.10 不动）；hexasphere 15 → 19；wgpu-types 从 gitee fork 的 24 换成 crates.io 的 30；syn、log、wasm-bindgen 等十几个包是新依赖抬高的下限。逐包清单在 `_logs/stage1/gen-model-lock-diff.txt`。

## 1. 改了什么

1. **依赖**：`bevy_transform` / `bevy_math` / `bevy_ecs` / `bevy_reflect` 换成 crates.io 的 0.20.1；glam 0.29 → 0.33；hexasphere 15 → 19；nalgebra fork 的互转特性 `glam029` → `glam033`。e3d-model 与 plant-mbd 除版本号外源码没有编译级改动。
2. **rkyv 0.7 留着**（计划 D7）。glam 0.30 起自带的 rkyv 实现是 rkyv 0.8，上游 `Transform` 也没有 rkyv 派生，所以 aios_core 新增 `rkyv_glam`（`GlamArchive`、`TransformArchive`），31 个类型的 90 个字段挂上 `#[with(...)]`，布局与原先逐字节一致。
3. **fork 私有 API 收回本仓**：`Transform::transform_vec3` / `is_nan` 进 `aios_core::TransformExt`；`trans:` 记录 id 的哈希走 `aios_core::gen_transform_hash`。
4. **5 个 glam 函数留旧算式**（§3.3）。
5. **跟着改名的 API**：`compute_matrix` → `to_matrix`；bevy_reflect 的 `Struct` / `DynamicStruct` / `Array` / `List` 搬进子模块；`Resource` 本身已是 `Component`，`VirtualHoleData` 不再双派生；旧 `Event` 拆成 `Event` + `Message`，原先派生 `Event` 的 8 个类型两个都派生。

## 2. 验证

都是「升级前跑一遍、升级后跑一遍、逐项比」。升级前用的是一整套不动的基线副本（`wt-bevy20/base/`）。同一台机器，同一工具链（nightly 1.102.0，2026-11-18）。

### 2.1 gen-model：CI `offline-increment-regression` 的各层

gen-model `refactor` 的 HEAD 自己编不全（带 `http_api` 的 `aios-database` 与 lib 测试缺主目录里未提交的改动），所以两套都跑了：干净 HEAD，以及主目录未提交状态的快照（`upgrade/wip-snapshot`，只为验证，不合并）。

| 层 | 干净 HEAD：前 → 后 | 快照：前 → 后 |
|---|---|---|
| `cargo check --bin aios-database`（带 `http_api`） | 编不过 → 编不过（同一处 `db_tree`，与升级无关） | 过 → 过 |
| 文档测试（生产路径不许回放旧会话） | 1 → 1 | 1 → 1 |
| 三道护栏脚本 | 过 → 过 | 过 → 过 |
| 增量契约（5 个测试目标） | 35 → 35 | 35 → 35 |
| `db8000_two_delete_fixture` | 6 → 6 | 6 → 6 |
| `db_session_fixture_selfcheck` | 16 → 16 | 16 → 16 |
| `db8000_session_pairs` | 20 → 20 | 20 → 20 |
| `baseline_stream_8000` + `read_through_rows_parity` | 10 → 10 | 10 → 10 |
| `increment_cases_registry` | 5 → 5 | 10 → 10 |
| lib 测试（`project_hd`） | 编不过 → 编不过（同一处 `root_name_mismatch`） | 3329 过 / 2 败 / 169 忽略 → 相同 |
| lib 测试（`project_hh`） | 同上 | 3325 过 / 2 败 / 169 忽略 → 相同 |
| Python 单测 | 过 → 过 | 过 → 过 |

两个失败的 lib 测试升级前后是同一对：`data_interface::cata_dependency::tests::all_three_write_points_persist_catalogue_dependencies`、`data_interface::model_impact::tests::the_generation_read_set_mirrors_e3d_model_and_the_model_side_modules`。

### 2.1.1 CI 之外的

| 项 | 升级前 | 升级后 |
|---|---|---|
| CI 不跑的 15 个集成测试目标（MBD 查询、原生 refno 守卫、取证探针，开真实样例库） | 132 过 / 0 败 / 4 忽略 | 逐目标相同 |
| pipe-model 的测试 | 72 过 | 72 过 |
| `tools/aios-patch` 的 `cargo check` | 过 | 过 |
| `python/`（aios-py）的 `cargo check` | 编不过 | 编不过，同样的两处（`OnDemandModelResult.generated_root_refnos`、一处参数个数），与升级无关 |
| aios_core 单独 `cargo check`（缺省特性；`render` 特性） | 过；过 | 过；过 |
| plant-mbd 自己的测试（glam 0.29 → 0.33） | 673 过 | 673 过 |

这 15 个集成测试要开真实样例库，模板目录得用本机真的那一份；照 CI 那样把 `AIOS_E3D_TEMPLATE_DIR` 指到仓内的裁剪副本会有 46 个测试失败（升级前后一样），那不是代码问题。

### 2.2 e3d-model：README 列的门

| 门 | 升级前 | 升级后 |
|---|---|---|
| `cargo test --lib` | 934 过 / 0 败 / 6 忽略 | 937 / 0 / 6（多的 3 条是 `glam_pin` 的单测） |
| 四道静态守卫 | 20 / 20 | 20 / 20 |
| `cargo clippy --all-targets --no-deps -- -D warnings` | 0 告警 | 0 告警 |
| `cargo test --release --tests`（55 个集成与真库门，不设 `E3D_SKIP_REAL_GATES`） | 1146 / 0 / 19 | 1149 / 0 / 19 |
| 六个样例库全量生成，36 个产物文件 | — | 与升级前逐字节相同 |

### 2.3 归档字节

- `tests/rkyv_layout_golden.rs`：金标准录于升级之前（glam 0.29.3、bevy fork `9d8f7921`），60 行。钉住的有 `Transform` / `Aabb` / 关系体字符串的归档字节与 `gen_bytes_hash`（也就是 `trans:` / `aabb:` / `geo_relate` 的记录 id）、`PlantMesh`（`.mesh`）的字节，以及 aios_core 里全部 31 个带 glam / `Transform` 字段的 rkyv 类型各一份样本。升级后照过。
- rkyv 的派生把字段类型的约束放在 `where` 子句里，字段漏了包装并不在定义处报错。第一遍清点就这样漏了两个（`Sphere.center`、`NamedAttrValue::Vec3Type`），是金标准测试编不过才发现的。现在 `aios_core/src/rkyv_glam.rs` 末尾有一张编译期清单：本库 74 个派生了 rkyv 的类型逐个要求仍能归档、序列化、读回，漏项在编译 aios_core 时就报。`ShapeInstancesData`、`PdmsInstanceMeshData` 不在清单里——它们的 `HashMap<RefnoEnum, _>` 字段要求 `ArchivedRefnoEnum: Hash`，这两个派生在升级之前就实例化不出来（在基线副本上验过）。
- 真实语料：`gen-model/assets/meshes` 下 118,452 个 `.mesh` 文件（1.76 GB）。新旧两版各读一遍，逐文件记「读不读得出、读出内容的摘要、重新序列化是否还是原字节」：两版都是 118,452 个全部读出、全部原字节，两份清单逐字节相同（`_evidence/mesh-corpus/`）。

### 2.4 数值金标准

`tests/numeric_golden.rs`，位模式录于升级之前，升级后逐位比对：

- 矩阵拆成 `Transform`（`aios_core::transform_from_mat4`）4,096 例：任意旋转、绕坐标轴 90° 的整数倍、单位 / 等比 / 不等比 / 镜像缩放、带负零与大坐标的平移。
- 弯头摆放（`RotateInfo::cal_rotate_info`）2,048 例。

这份测试确实拦得住：把被测函数换回 glam 0.33 自己的实现，矩阵分解 16 块全红、弯头摆放 8 块全红（`_logs/stage1/golden-03-*.log`、`golden-04-*.log`）。

### 2.5 换依赖之前的提交在旧依赖上不改变结果

在基线副本上把 old-aios-core 检到 `39d45a3`、e3d-model 检到 `629fb5d`、gen-model 快照上叠 `09840b5b7`，依赖仍是 glam 0.29.3 + bevy fork：两份金标准照过；e3d-model `cargo test --lib` 937 / 0 / 6，六个样例库的 36 个产物文件与基线逐字节相同。也就是说，留旧算式的那几个函数在旧 glam 上算出来的就是旧 glam 自己的结果。

### 2.6 连真库整库重生成（阶段四合龙，2026-11-28）

阶段一没有起数据库栈（见 §4 第 1 条）。阶段四用隔离栈脚本 `_scripts/stage4-stack.ps1`（`127.0.0.1:8909` SurrealDB 2.1.4 fork + `127.0.0.1:8922` `aios-database`，运行目录 `wt-bevy20/_stack/stage4`），在已正常停机的真实工程冷库 `ams-acceptance-v0.1.56-r10`（AMS `/ALL`，含已初始化的 `dbnum=7997`、15,508 个 `.mesh`、空间树快照 `63,007` 条 / `epoch 516`）上，每轮从只读母本重新冷拷一份干净副本，分别用升级前与升级后的 `aios-database`（debug，经编译锁构建）各跑了整库重生成并逐表对拍（`_scripts/stage4-backend-regen.ps1`、`_scripts/stage4-db-dump.py`）。

启动后因进程携带的生成器指纹（`e3d-model` / `e3d-io` / `e3d-attlib`）与母本库内记录的库级落款不一致，三轮均由后端自动排入 `dbnum=7997` 的整库模型重生成（`intent=model_only`，`model_start_sesno=0 → 517`，`reason=model_generator_changed`）：

| 轮次 | 程序与依赖 | 耗时（任务 id） | 根数 / 失败 / 告警 | `.mesh` 文件 / 新写 | 空间树条数（epoch / flush 次） |
|---|---|---|---|---|---|
| 升级前对照（`base`） | `base/gen-model`（`0.1.53+gbef8dc8679fc.1795776691.dirty`，`e3d-model 0.1.0@g629fb5da231e`，glam 0.29.3，bevy fork `9d8f7921`） | 233s（`db-20261128-232123-000000`） | 6,772 / 0 / 52 | 15,508 / 0 | 58,476（`895` / 368） |
| 升级后第一次（`upgraded`） | `gen-model-wip` @ `37190af6b`（`0.1.53+g37190af6bee6.1795871886`，`e3d-model 0.1.0@g711f60b799e4`，glam 0.33.12，bevy 0.20.1） | 231s（`db-20261128-215027-000000`） | 6,772 / 0 / 52 | 15,508 / 0 | 58,547（`894` / 367） |
| 升级后第二次（`upgraded2`） | 同上（sha256 `ab8bf6ac18b3ae02`，验证复现稳定性） | 240s（`db-20261128-233040-000000`） | 6,772 / 0 / 52 | 15,508 / 0 | 58,602（`890` / 364） |

「升级前对照」用的程序是 §2.5 做对照时在基线副本上编出来的那一份（`base/gen-model/target/debug/aios-database.exe`，2026-11-27 18:52）：依赖还是 glam 0.29.3 与 bevy fork，已带换依赖之前的那几个提交。

注：三轮的 52 条告警均为 `dbnum=7997: 未产管=…`（隐式管身共轴/反向门判定，非失败）；三轮重生成后常驻房间参照模型均为 `ready`（211 间房 / 226 面板）。

#### 落库表逐行比对

三轮完成后各以只读 `SELECT` 规范导出 13 张模型与派生表（键排序、按 id 或投影列排序后算未压缩内容 SHA-256），交叉比对报告见 `_evidence/stage4-backend/dbrows-compare-{base-vs-upgraded,upgraded-vs-upgraded2,base-vs-upgraded2}.txt`：

| 表 | 行数 | `base` vs `upgraded` | `upgraded` vs `upgraded2` | `base` vs `upgraded2` | 说明 |
|---|---|---|---|---|---|
| `inst_relate` | 49,103 | 相同 | 相同 | 相同 | `e1f8771fad876ddd` |
| `inst_info` | 15,531 | 相同 | 相同 | 相同 | `e8ddbf7c4192f53c` |
| `geo_relate` | 15,531 | 相同 | 相同 | 相同 | `9d5246df69baceec` |
| `tubi_relate` | 4,635 | 相同 | 相同 | 相同 | `82c2ae37e445f87e` |
| `room_relate` | 59,060 | 相同 | 相同 | 相同 | `73e4f6b3815e9062` |
| `room_panel_relate` | 226 | 相同 | 相同 | 相同 | `1f0e954816539c61` |
| `room_panel_anchor` | 226 | 相同 | 相同 | 相同 | `5af25ba78c061f91` |
| `aabb` | 53,772 | 相同 | 相同 | 相同 | `034daae307c3fd4a` |
| `trans` | 54,670 | 相同 | 相同 | 相同 | `ded186f3c3b0318b` |
| `inst_geo` | 34 | 相同 | 相同 | 相同 | `d682806914719e41` |
| `cal_equi` | 995 | 相同 | 相同 | 相同 | `1be9af01349c0f87` |
| `pe_ptset` | 11,689 | 仅 `written_at` 不同 | 仅 `written_at` 不同 | 仅 `written_at` 不同 | 11,689 条均只有写入时间戳不同，其余字段逐位相同 |
| `nearest_relate`（投影 `in, out, dist`） | 1,244 | 1 行差 1 ULP | **相同**（`b816146c3aa3f563`） | 1 行差 1 ULP | 仅 `pe:24381_109810 → FLOOR:24381_38695`：`base` 为 `564.99994`（`e08d9d91c5c11c04`），升级后两轮均为精确值 `565` |

- **`.mesh` 网格文件**：`src/fast_model/e3d_mesh_store.rs`（`ensure_mesh_file`）按内容摘要寻址，盘上已有且校验一致即返回 `MeshWrite::Reused`、不重写。三轮重生成后均为 15,508 个文件、0 个新写，说明升级前后生成的网格内容哈希与母本既有语料全部一致。
- **`nearest_relate` 1 行 1 ULP 说明**：差异仅落在设备 `pe:24381_109810`（子件最小 `z = 645.0`）到楼板 `FLOOR:24381_38695`（顶面 `z = 80.0`，理论净距 `565.0 mm`）：`base` 得出 `564.99994`，升级后两轮均稳定得出 `565`（差 1 个 `f32` 末位即 `0.00006 mm`）。射线精筛经 `AccelerationTree::get_tri_mesh`（`trans.to_matrix()`）与 `parry3d` 三角网格求交；1 ULP 的确切指令级来源未进一步定位，但升级后两轮完全一致且更贴近精确几何值。

#### 空间树条数逐轮波动的原因（升级前既有，与升级无关）

三轮落出的 `inst_relate` 均为精确相同的 49,103 行（49,103 个不重复 `in` refno），但空间树快照条数从母本 `63,007` 分别变为 `58,476`（`base`）、`58,547`（`upgraded`）、`58,602`（`upgraded2`）。经源码核查与直接解码 `r10` 母本和 `base` 重生成后两份快照证实，这是**升级前既有的重复入树行为**（`base/gen-model` 与 `gen-model-wip` 的 `model_db_adapter.rs`、`aabb_tree.rs` diff 均为 0 行）：

1. 7997 的 6,772 个生成根里包含嵌套结构容器（`STRU` → `FRMW` → `TMPL`），共享子构件（例：`24381/565` 同属 `STRU 24381/553`、`FRMW 24381/557`、`TMPL 24381/563` 三个根；`24381/62216` 同属 `STRU 24381/62209` 与 `FRMW 24381/62210`）。SurrealDB 中 `inst_relate` 按 refno 键覆盖，所以表里恒为 1 行。
2. 落库侧 `persist_projected_roots_batch`（`src/fast_model/model_db_adapter.rs:1569, 1698, 1856, 1928`）把本批 flush 内所有根的 `tree_boxes` 直接 `extend` 进 `boxes_all`（未按 refno 去重），再经 `aabb_tree::converge_tree_after_persist` 交给 `AccelerationTree::sync_refnos`（`old-aios-core/src/accel_tree/acceleration_tree.rs:330-353`）。`sync_refnos` 先按 refno 清一次旧条目，随后对 `bboxes` 逐条 `tree.insert` 且同样不对本批同 refno 去重。
3. 三轮的 424 个生产批次（`op=1..424`）根名单完全一致，但后台 flush 每次按当时已攒进内存投影的根整批落盘，批数与每批根数随实时时序略变（368 / 367 / 364 次 flush，末批分别为 122 / 117 / 115 根，`db_epoch` 分别停在 895 / 894 / 890）。嵌套祖先根若落入**同一批 flush**，共享子件的相同 `(refno, aabb)` 会被插入 2 或 3 份；落入**不同批 flush**，后一批的 `sync_refnos` 会先摘掉前一批的旧条目，最终只留 1 份。
4. 解码二进制快照实证：`r10` 母本（63,007 条）与 `base` 重生成后快照（58,476 条）的**去重 refno 集合均为精确相同的 49,103 个**（与 `inst_relate` 49,103 行一一对应，互差 0 个 refno），多出部分全部是同一 `(refno, aabb)` 的重复副本（`r10` 多 13,904 条 / 13,606 个 refno，最高 3 份；`base` 多 9,373 条 / 9,291 个 refno，最高 3 份；如 `24381/565` 在 `r10` 占 3 份、`base` 中三祖先根分落 op 221/223/226 占 1 份，而 `24381/62216` 两祖先根同在 op 246 占 2 份）。射线查询侧（`query_nearest_below_bounded`）已按 refno 合并重复盒，不影响查询正确性。

#### 起栈记录的两处环境要点（供后续复跑参考）

- 后端工作目录需具备 `resource/surreal/*.surql`，否则连库加载公共函数时即报 `os error 3` 退出（`_scripts/stage4-stack.ps1` 已由 `Copy-BackendResource` 从与后端同版的 `resource` 目录拷贝）。
- 经后台代理进程链拉起的进程会继承忽略 `Ctrl+C` 的控制台标记，导致向 `surreal.exe` 发 `Ctrl+C` 无法优雅停机；`_scripts/stage4-stack.ps1` 已在拉起前调用 `SetConsoleCtrlHandler(IntPtr.Zero, false)` 清除该标记，并在 6 秒未见日志确认时改发 `Ctrl+Break` 兜底。

### 2.7 收口：并入 GitHub 上的主线，依赖改用 GitHub（2026-11-29）

用户 01:38「先帮我合并，这些依赖如果是在 gitee的，可以帮我上传到github ，改用 github」；01:44 选的做法是先做成分支：升级分支与 GitHub 上的 `refactor` 合好、验过，连同依赖仓的升级分支推到 GitHub，主目录与共用的 vendor 目录不动。

做了的：

- `0cfa4d9ee`：`origin/refactor`（`cb8ae599b`，比升级分支多 212 个提交）并进 `upgrade/bevy-0.20`。冲突 6 个文件，都出在本地 `refactor` 那 18 个没推的提交与 GitHub 之间，与升级的提交无关：`src/web_service/mod.rs` 的模块声明取两边的并集；`tools/deploy-dash` 的版本号（本地 0.1.7、GitHub 0.1.8）与 `dashboard.html`（GitHub 上已是 `web-vue` 的构建产物）取 GitHub 的，合并后 `tools/deploy-dash` 整个目录与 GitHub 的逐文件相同。
- `f607fdb54`：`nalgebra` 改指 `github.com/happyrust/nalgebra` 并钉到 `b1ac7e0f`；两段指向本地克隆的临时 `[patch]` 删掉，留一段把 gitee 的 nalgebra 地址并到同一个 GitHub 提交的（gitee 上的 parry fork 自己的清单里还指着 gitee）；`aios_core` 的 rev 改到 `2a96a2f`，根清单、`python/`、`pipe-model/` 三处一致。`Cargo.lock` 只多 3 行 `source = `。
- old-aios-core `2a96a2f`：它自己的清单里 nalgebra、rust-ploop-processor 改指 GitHub。单独在这个仓里 `cargo check --locked --all-targets` 通过，`cargo tree -i nalgebra` 只有一份。
- 推到 GitHub 的分支：old-aios-core `upgrade/bevy-0.20`（`2a96a2f`）、e3d-model `upgrade/glam-0.33`（`711f60b`）、plant-mbd `upgrade/glam-0.33`（`cdf5de8`）、gen-model `upgrade/bevy-0.20`；nalgebra、rust-ploop-processor 的 `glam-0.33` 在 `github.com/happyrust` 下的同名仓里。old-aios-core 的升级分支是在本地的 `codex/libgm-snout-caliber`（`1d17e36`）上做的，那个分支比 GitHub 上的多 9 个 PBS 的提交，它们作为祖先一起推上去了。

合并后的树上各层（`_logs/gen-model-merge/summary.txt`，每次 cargo 经编译锁，脚本 `_scripts/genmodel-gate-locked.ps1`；旁边的依赖仓：old-aios-core `2a96a2f`、e3d-model `711f60b`、plant-mbd `cdf5de8`，e3d-io / e3d-attlib 是主目录那两份），与合并前干净提交那一轮（`_logs/gen-model-stage1/`）对照：

| 层 | 合并前的干净提交 | 合并后 |
|---|---|---|
| 01-check-bin（带 `http_api` 的二进制） | 编不过 | 编不过，同样的错误 |
| 02-doc-legacy | 1 过 | 1 过 |
| 03–05 三道守卫、14 Python 单测 | 过 | 过 |
| 06–11 | 35 / 6 / 16 / 20 / 10 / 5 过 | 相同 |
| 12-lib-hd / 13-lib-hh | 编不过（`CompareReport` 缺字段） | 3316 过 / 5 败 / 161 忽略；3312 / 5 / 161 |

红的两类，都不是升级带来的：

- **01-check-bin 的 6 个错误**：本地提交 `5d950b0d4` 把 `src/web_service/mod.rs` 的整个工作副本扫进了提交，带进了对从未提交的代码的引用（`data_interface::db_tree::DbTreeError` 三处、`handlers::rooms_rule_{get,put,preview}` 三处，这些只在主目录的工作区里）；GitHub 上对应的提交 `dc288f4b9` 没有这几行。合并没有动它们：那是没做完的活的接线，在这个分支上拿掉，主目录将来并进这个分支时接线会跟着丢。把这两处临时拿掉再 check（`_scripts/genmodel-check-without-dangling-refs.ps1`，跑完原样恢复）：通过，0 个错误。也就是说，除了这 6 处悬空引用，带 `http_api` 的二进制连同 GitHub 新增的代码，在升级后的依赖上都编得过。
- **库测试败的 5 条**：4 条是 GitHub 的 `refactor` 自己带着的，都是读源码文本的结构测试，没跟上它最后几个提交的改动——`manual_update::tests` 的 3 条（`a_manual_execute_opens_its_epoch_inside_the_activation_gate_and_stale_rows_are_adopted`、`a_node_enqueue_shares_the_manual_scan_and_branches_only_where_it_must`、`the_manual_receipt_says_what_the_dispatch_gate_waits_for`）读的 `manual_update.rs` 与 GitHub 的逐字节相同；`increment_manager::tests::meta_rows_swept_before_the_startup_verdict_are_marked_startup_essential` 读的那一段（`enqueue_discovered` 到 `sweep_holds_rows`）也逐字节相同，测试要的 `adopted.push((found.phase, hold && !must));` 在 GitHub 的文件里是 0 处（那里写的是 `hold && !(must || room_must)`）。另 1 条 `model_impact::tests::the_generation_read_set_mirrors_e3d_model_and_the_model_side_modules` 升级前后一直失败（§4 说的「两个 lib 测试」之一）：`generation_read_set.json` 与旁边 e3d-model 的数据漂开了。原先失败的另一条 `cata_dependency::tests::all_three_write_points_persist_catalogue_dependencies` 在合并后的树上过了。

GitHub 这 212 个提交新增的 Rust 代码（37,754 行）按文本筛过：没有用到 §3.3 那 5 个留了旧算式的 glam 函数，也没有用到 §1 第 5 条改了名的接口；用到 glam 的新代码只有 `DMat4::from_translation`、`DVec3::new` / `from_array`、向量相减这几样。这是文本筛查，不是 §3.2 那种编译器普查。

这一步没有做的：没有从合并后的分支编出后端起栈（二进制在提交过的代码上编不出来）；§2.1.1 那 15 个 CI 之外的集成测试（要 `http_api`）没有跑；glam 调用点普查没有在合并后的树上重跑；deploy-dash 的 web-vue 检查没有跑（目录与 GitHub 的相同）。

### 2.8 e3d-model 并入它的 main；gen-model 配上之后 CI 离线各层全绿（2026-11-29 下午）

用户 2026-11-29 下午：「先不管规则检验的分支。先保证我们的库的升级的分值能够正常的合并进来。」选的做法：e3d-model 的升级分支并入本地 main（连同本地没推的 24 个提交），gen-model 去掉悬空接线、配并好的 e3d-model 重跑各层；只在 wt-bevy20 的升级分支上本地提交，各库主线与主目录不动，不推送。查出新问题后用户说「先帮我修复这些问题。」

e3d-model（`upgrade/glam-0.33`）：

- `88be3a7`：本地 main（`3352bb6`，包含 GitHub 上的 main，另有 24 个本地提交；比升级分支多 44 个）并进来。冲突只有 `changelog.md`：取 main 的那份，升级那一节放回最上面。并完相对 main 只多升级本身那 7 个文件。
- glam 调用点普查（§3.2 的做法，编译器逐处列出）在并好的树上重跑：库加二进制用到 79 个 glam 函数、约 2,500 处调用，两版结果不同的 0 个。main 新代码里的 `inverse` / `determinant` 都在 4×4 矩阵上（两版逐位相同），不用改走 `glam_pin`。
- 门（`_scripts/e3dmodel-merge-verify.ps1`，每次 cargo 经编译锁）：本地 main 用 glam 0.29 跑对照组，并好的树用 glam 0.33。库测试 969 → 972（多的 3 条是 `glam_pin` 的单测），守卫 20 → 20，clippy 0 → 0 告警，真库测试 1222 / 0 / 17 → 1225 / 0 / 17；六个样例库全量生成，36 个产物文件逐字节相同（`_logs/e3d-model-main-3352bb6/`、`_logs/e3d-model-merge-88be3a7/`）。

gen-model（`upgrade/bevy-0.20`；补丁 `_scripts/patches/genmodel_s6_0[1-4]0_*.py`，提交说明 `_scripts/replay/messages/genmodel_stage6_0*.txt`）：

- `1d5601383`：拿掉 `5d950b0d4` 误带进来的两处接线（§2.7 说的 6 个错误）。带 `http_api` 的二进制在提交过的代码上编得过了。
- `382ce5102`：e3d-model main 在 11-27 到 11-28 给 `increment::UpdatePlan` 加了 `regenerate_marks` / `remove_marks` / `foreign_targets` / `touched_cable_anchors`，gen-model 所有提交过的分支都没跟上（GitHub 上的 `refactor` 与 e3d-model 的 main 本来就对不上）。构造 `UpdatePlan` 的 12 处（库代码 1、测试 11）把这四个字段填空值，行为与配旧 e3d-model 时相同；把线框记号接进 gen-model 自己的窗口规划是功能活，没做。
- `ef3182e27`：GitHub 的 `refactor` 自己带着的 4 条结构测试跟上 `cb8ae599b`：`manual_update.rs` 在 `enqueue_from_scan` 与 `execute_one_dbnum` 之间加的 `enqueue_startup_room_dbnums` 落进了三条测试切出的函数体，切片改成停在新函数前；`enqueue_discovered` 把排着的启动房间库也算带标记、队里有它们也拨清单，测试改钉新写法。只改测试。
- `0e975d865`：读取集合随 e3d-model main 重生成（升级前就红的那条 lib 测试）。`e3d_model` 一半 209 → 250（e3d-model main 11-26 到 11-28 的 14 个提交带进 41 个读点），模型面一半 11 → 8（`51e91ffa6` 起结构连接按 `raw_dchc_code(3)` 认摆放属性，不再写 `BFORI` / `ORI` / `POS`；三者 DCHC=3，元数据门第一票就不放行），并集 211 → 251。新进的 DCHC=0 六个——`CLGREF`（TRNCUR 等高线）、`PDAREF` / `WTHREF` / `NBORE`（管壁厚表）、`SWING`（HRGATE 门）、宽收的名词名 `RESTRI`——元数据门从此不再放行它们的变化。钉名单、条数与放行数的测试跟着改。

配并好的 e3d-model（`88be3a7`）跑 CI 离线各层（`_scripts/genmodel-gate-locked.ps1`），与并入前那一轮对照：

| 层 | 并入前（`_logs/gen-model-merge/`） | 并上 e3d-model（`_logs/gen-model-merge3/`） | 四个提交之后（`_logs/gen-model-merge4/`） |
|---|---|---|---|
| 01-check-bin（带 `http_api`） | 编不过（悬空引用） | 过 | 过 |
| 02-doc-legacy | 1 过 | 1 过 | 1 过 |
| 03–05 三道守卫、14 Python 单测 | 过 | 过 | 过 |
| 06–11 | 35 / 6 / 16 / 20 / 10 / 5 过 | 相同 | 相同 |
| 12-lib-hd / 13-lib-hh | 3316 / 5 / 161；3312 / 5 / 161 | 相同，红的还是那 5 条 | 3321 / 0 / 161；3317 / 0 / 161 |

`gen-model-merge3` 那一轮已带上 `1d5601383` 与 `382ce5102`。并 e3d-model 的 main 没有带来新的红；四个提交之后是这条分支第一次全绿。

这一步没有做的：合并后的后端没有起栈（§5）；CI 之外的集成测试（§2.1.1）没有跑。

## 3. 数值是怎么查的

### 3.1 两个版本逐函数对拍

`_probe/glam-drift`：同一个程序同时链接 glam 0.29.3 与 0.33.12，对每个函数喂同一批输入（两万组，输入由程序自己生成，不经过 glam），比结果的位模式。1,037 个用例，覆盖向量、四元数、矩阵、仿射变换的 f32 / f64 两套，含运算符。本机（Windows、nightly 1.102）的结果：996 例逐位相同，41 例不同（`_evidence/glam-drift/windows-nightly-1.102.txt`）。

不同的那些，按算式变化归类：

| 函数 | 变化 |
|---|---|
| `Mat4::to_scale_rotation_translation`（f32；`Transform::from_matrix` 就是它） | 改成先取 3×3 再走 `Mat3A` / `Quat::from_mat3a`；约八分之一的输入末位差 1–2 ulp |
| `Mat3` / `Mat3A` / `DMat3` 的 `determinant`、`inverse`；`Affine3A` / `DAffine3` 的 `inverse` | 行列式由 `z · (x × y)` 改成 `x · (y × z)` |
| 各向量类型的 `project_onto`、`reject_from` | 先乘倒数改成先除 |
| `look_to_rh` / `look_to_lh` | 不再替调用方归一化方向（传非单位向量结果完全不同） |
| `f32` / `f64` 的 `lerp`、`remap`（`FloatExt`） | 算式改写 |
| `rotate_towards`、`DQuat::is_near_identity`、`Vec3A` / `Vec4` 的 `round` | 行为修正 |

`f64` 的 `DMat4::to_scale_rotation_translation` 两版相同，所以 `persisted_transform`（房间判定与落库用的那一个）本来就不受影响。

`min` / `max` 一族要单说：在 Linux + rustc 1.83 上对拍，两版对正负零的取法不同（数值相等，只差零的符号位）；在本机这套工具链上没有这个差别。换工具链出包时要留意。

### 3.2 调用点普查

把 glam 每个浮点函数标成 deprecated，让编译器把调用点逐处列出来（`_scripts/glam-census/`），不靠文本搜索。范围是 gen-model 的库与全部二进制目标，连同它拉进来的 aios_core、e3d-model、plant-mbd、pipe-model、nalgebra fork、rust-ploop-processor 的库目标；带 `http_api` 的那一份在快照上另跑了一遍。

最终状态（`_evidence/glam-census-server-final/`）：

| crate | 用到的 glam 函数 | 调用处 |
|---|---|---|
| aios-database（gen-model） | 95 | 635 |
| aios_core | 87 | 638 |
| e3d-model | 77 | 2,261 |
| plant-mbd | 38 | 1,086 |
| nalgebra（互转） | 21 | 50 |
| rust-ploop-processor | 7 | 21 |
| pipe-model | 5 | 8 |
| 合计（去重） | 170 | 4,699 |

与 §3.1 的结果一对：170 个函数全部在对拍里有用例，全部逐位相同。带 `http_api` 的那份（4,697 处）结论相同。

### 3.3 留旧算式的 5 个函数

第一遍普查（还没动代码时）找到被用到又不逐位相同的函数 5 个、调用 15 处：

| glam 函数 | 调用处 | 现在走 |
|---|---|---|
| `Mat4::to_scale_rotation_translation`（经 `Transform::from_matrix`） | aios_core 6 处（世界变换、本地变换）、gen-model 3 处（`model_memory_store`、`room_resident`） | `aios_core::transform_from_mat4` |
| `Mat3::inverse` | aios_core 1 处（`RotateInfo::cal_rotate_info`，弯头的圆心与半径） | `prim_geo::helper::mat3_inverse` |
| `DMat3::determinant` | e3d-model 1 处（`solid` 接缝标架的镜像判定） | `e3d_model::glam_pin` |
| `DMat3::inverse` | e3d-model 3 处（`solid` 接缝标架 2 处、`elmodl` 附着角 1 处） | 同上 |
| `DVec3::reject_from` | e3d-model 1 处（`solid` 地板清理） | 同上 |

为什么不让它跟着 glam 变：这些结果进记录 id（`trans:` 是变换字节的哈希）、进落库几何，房间判定还要求现算的与库里读回的逐位相同；e3d-model 的产物要求逐字节可复现，烘焙网格按内容哈希寻址。末位一变，同一份输入就落成新的 id、新的网格。

旧算式都是用 glam 0.33 里逐位未变的基本运算（点积、叉积、向量乘标量、`Quat::from_mat3` 等）重写的，对拍里各有用例（`shim …`，20 例，全部 0 差异），仓内各有金标准守着（§2.4、`glam_pin` 的单测）。

### 3.4 不钉会怎样

实际试过：e3d-model 只改 glam 版本、不加 `glam_pin`，六个样例库里 `aps250110`、`aps250209` 两个库的 `generated.rvm` / `model.obj` / `elements.json` 变了——顶点与体积末位不同，`aps250209` 的 OBJ 多 3 行、RVM 长 160 字节（有元素的三角剖分变了）。加上 `glam_pin` 之后 36 个文件全部与升级前逐字节相同（`_scripts/e3dmodel-compare.ps1`）。

## 4. 没验的与要留意的

- 阶段四已补跑隔离真库栈上 AMS `dbnum=7997`（6,772 根）的新旧背靠背整库模型重生成（见 §2.6：11 张核心模型/房间表与 15,508 个 `.mesh` 逐位一致，`pe_ptset` 仅 `written_at` 不同，`nearest_relate` 1,244 行仅 1 行差 1 个 f32 末位）。**仍未验的**：人工/真实 E3D 文件会话推进的增量更新、`7997` 之外其余设计库的真库重生成，以及 `aios-database rvm-check` 全库对拍。
- Linux 出包（`linux-binary.yml`）没验。除了能不能编，还有 §3.1 说的 `min` / `max` 对正负零的取法：它跟工具链有关，换工具链出包之前，在那套工具链上把对拍程序跑一遍。
- Bevy 0.20 的 `Transform` 在 `serialize` 特性下多了 `#[serde(default)]`：反序列化时缺字段不再报错、取缺省值；序列化输出不变。没发现依赖「缺字段要报错」的地方，但没有逐处查。
- 升级前就红的：gen-model 干净 HEAD 编不全（悬空接线）与两个 lib 测试已经修好（§2.7、§2.8）；`python/`（aios-py）照旧编不过（`OnDemandModelResult.generated_root_refnos`、一处参数个数，与升级无关）。
- gen-model 除 `aios-database` 外还有十几个二进制目标，调用点普查与 `cargo check` 覆盖了它们，没有逐个运行。
- plant-ui 那条线的 `vendor/rs-core` 是另一份 aios_core，同一组改动要在计划的阶段三重放一遍；`_scripts/patches/aios_core_*.py` 与 `_scripts/rkyv_glam_with.py` 就是为重放留的。

## 5. 交接：收口时要做的

2026-11-29 做掉的（§2.7）：两个 fork 的分支推到了 GitHub（不是原先打算的 gitee），临时 `[patch]` 删掉；old-aios-core 的升级分支推了，aios_core 的 rev 改了（根清单、`python/`、`pipe-model/` 三处）；gen-model 的升级分支并进了 GitHub 上的 `refactor` 并推了。

2026-11-29 下午做掉的（§2.8）：原第 2 条（悬空接线）、原第 3 条（4 条结构测试）、原第 5 条里 e3d-model 那一半（并入 main、普查重跑），另外补了 `UpdatePlan` 的新字段与读取集合。

还没做的：

1. 这一轮（§2.8）的提交都只在本地：e3d-model `upgrade/glam-0.33` 到 `88be3a7`，gen-model `upgrade/bevy-0.20` 到本记录所在的提交。GitHub 上的这两个升级分支还停在 §2.7 推的那一版。
2. gen-model 的 `upgrade/bevy-0.20` 还只是一个分支，`refactor` 本身没有动，主目录（本地 `refactor` 加未提交的改动）没有切。把 GitHub 的 `refactor` 试合进主目录未提交状态的快照（`upgrade/wip-snapshot`），冲突是 18 个文件，比干净提交多出来的 12 个都在未提交的改动与 GitHub 的新提交之间，要改动的主人来解。§2.8 补的几处尽量与主目录未提交的改动逐字相同（`UpdatePlan` 测试那 11 处、读取集合的产物、DCHC=0 名单、条数 251、`3941 - 26`、模型面 8 个名字），这些地方并入时不冲突；`RootSubplan::into_update_plan` 那 1 处取主目录那一侧（那边把线框记号真正接进了增量计划），条数前的说明两边历史不同，由改动的主人取舍。主目录那份没提交的 `db_tree` / `rooms_rule_*` 将来提交时，要把 `src/web_service/mod.rs` 里那两处接线一起带上。
3. 合并后的后端没有起过栈。并进主线之前，在隔离栈上照 §2.6 的做法再走一遍。
4. e3d-model 并好的 `upgrade/glam-0.33` 进 main、plant-mbd 的升级分支进它的 main，都是快进；e3d-model 那一个会把本地 main 没推的 24 个提交一起带上 GitHub。
5. plant-ui 的升级并进它的主线之后，把 plant-mbd 的 glam 版本要求从 `>=0.29, <0.34` 收紧成 `0.33`（gen-model 的主目录也升完之后）。

## 6. 怎么复跑

```powershell
cd D:\work\plant-code\old\wt-bevy20\_scripts
pwsh -NoProfile -File genmodel-gate.ps1 -Tag <名字> -RepoDir gen-model-wip      # CI 离线各层
pwsh -NoProfile -File genmodel-gate-locked.ps1 -Tag <名字> -RepoDir gen-model   # 同样的各层，每次 cargo 经编译锁（§2.7 用的这个）
pwsh -NoProfile -File genmodel-extra.ps1 -Tag <名字> -RepoDir gen-model-wip     # CI 之外的集成测试
pwsh -NoProfile -File e3dmodel-gate.ps1 -Tag <名字>                             # e3d-model 的门 + 六库全量生成
pwsh -NoProfile -File e3dmodel-compare.ps1 -A baseline -B <名字>                # 产物逐文件比
pwsh -NoProfile -File e3dmodel-merge-verify.ps1                               # e3d-model 并 main：对照组与并好的树各跑一遍门，产物逐文件比（§2.8）
pwsh -NoProfile -File glam-census\run-census.ps1 -Consumer gen-model -Tag <名字> # 调用点普查
```

对拍程序在 `_probe\glam-drift`（`cargo run --release -- <结果.tsv>`）；基线副本在 `base\`。
