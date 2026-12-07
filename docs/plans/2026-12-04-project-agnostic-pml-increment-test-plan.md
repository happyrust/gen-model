# 项目无关的 PML 增量更新测试（实证修订版开发计划）

> 状态：**已拍板，按 PR-1 起步实施**（2026-12-04 用户确认第 8 节全部 7 项按推荐选项 A 执行）。
> 修订日期与口径：2026-12-04，`refactor` 分支工作树。本文按 7 条实验泳道（`output/pml-portable-proto/*`）的实测与代码证据重写，替代同日初稿。
> 目标不变：PML 驱动增量测试，`init` 段不计入增量，任何 E3D 项目都能直接跑，不再整份备份工程；核心判据以 E3D 导出的 RVM 和属性为准。
> 上游引用：`scripts/e3d/increment_suite/README.md`、`scripts/e3d/increment_fixture/README.md`、`docs/specs/incr-gen-audit-aux/pml-increment-suite-design.md`、`docs/plans/2026-10-25-incremental-update-automated-test-suite-plan.md`。

---

## 0. 一句话与核心变更

每条 PML 增量用例固定为七段：`P0 预检 -> P1 init -> P2 基线核对 -> P3 apply -> P4 核对 -> P5 restore -> P6 核对 -> P7 teardown`。只有 `P3 apply` 与 `P5 restore` 两个 `SAVEWORK` 窗口计入增量判定，窗口区间一律按实测 `[sesno_before, sesno_after]` 推进。

相比初稿，本轮 7 条实验泳道直接推翻或修正了 7 处关键前提：

1. **后端属性读口（Q2 已定）**。`POST /api/v1/query` 的 `e3d.element.attributes` 实为拉起活 `des.exe` 执行 PML `Q`（循环论证且撞锁）。后端已有现成只读 HTTP 接口 `GET /api/v1/element/attributes-at?dbnum=&refno=&sesno=`，覆盖 100% E3D 可查 `generation_reads` 属性；在 `rocksdb`/`ingest` 模式下必须补一层 SurrealDB 持久键薄校验，防止直读 `.db` 掩盖摄入漏写。
2. **ADMIN 建库机制（Q1/Q-A5 重大纠偏）**。`des.exe -ModuleArgs` 不能进 ADMIN，E3D 3.1 目录里的 `adm.exe` 与 `mon.exe` 逐字节相同（实为 AVEVA Monitor）。真正的 ADMIN 属于独立产品 **AVEVA Administration 1.8**（`adm.exe -batch -tty`，`AVEVA_PRODUCT=ADMIN`，必须用 `FINISH` 替代 `QUIT`）。兄弟工作树 `gen-model-incr-live-74a9` 已有 `run_admin_entrymacro.bat` + `launch_admin_batch.ps1` + `adm:` 路由，需先合入 `refactor`。
3. **测试 SITE 原点语义（Q3 已获历史真机实证）**。2026-12-03 同日 3 轮真机 TTY 日志（`n=3`，0 差异）证实 `SITE POS` 与 `ZONE POS` 向子件叠加传播，采用 `SITE POS = {{SITE_ORIGIN}}` + 子件相对局部坐标。仅剩非零 `SITE POS` 的窄口径 RVM 导出待活体复测。
4. **RVM 判据与容差（WP-4 校准）**。`rvm_verify import` 快照已含图元参数与 `matrix3`，但 `compare.rs` 按设计只判 L1 成员清单 + L3 平移/AABB + L4 双向表面距离（需 `--rvm` 且开 `manifold`，已在 `Cargo.toml` 默认开启）。容差不是笼统的 `1 mm`，而是 **1 / 1 / 12 / 30 mm**（平移 / AABB / 表面 p95 / 表面 Hausdorff）。现有唯一离线同状态对（`725` 对 `730`）偏差全为 `0.000 mm`，暂保 `1 mm` 待活体 3 次导出复测。
5. **属性白名单与危险查询隔离（WP-3 纠偏）**。真值源必须是 `desvir.dat` + `attlib.dat`（`all_attr_info.json` 存在 171 处类型压扁与 5 个非字典脏属性）。初稿起步集在 11/17 个 noun 上与模板冲突（例如 `BRAN` 无 `POS`/`ORI`/`SPRE`，用 `HPOS`/`TPOS`/`PSPE`/`ISPE`/`HSTU`）。高风险查询（`SITE` 的 `POS/ORI/DESC/PURP`，`BRAN`/`PIPE` 的 `DESC/PURP`）已拆入独立探针宏防 E3D 崩溃丢日志。
6. **用例规模、分桶与自动逆向边界（WP-6 修正）**。实际盘点为 **195 例**（`increment_fixture` 10 组 + `increment_suite` 185 例，含 `T6-name-keyed` 8 例；非旧口径 11 / 177）。基线标量自动逆向 PML 仅覆盖 **Tier A 97/195（49.7%）**，Tier B/C（98 例）保持手写权威。
7. **变异门禁与房间盲区（M16 新发现）**。`cargo-mutants` 未安装且全量 4 模块需 15–35 小时，改用「零编译第一层负向/钩子门（100% 击杀）+ 10 项精选源码金丝雀门（>=90% 击杀）」。变异分析同时暴露 **M16 盲区**：若只查 E3D RVM 与 E3D `Q` 属性，后端漏算 `room_relate` 将逃逸（0% 击杀），需由用户拍板房间用例是否加挂后端房间边对拍。

---

## 1. 实证证据总账（7 条泳道汇总）

所有实验均遵守 `output/pml-portable-proto/FENCES.md`：零业务代码改动、零正式工程写入、零外部进程干扰。

| 泳道 | 回答的问题 | 关键实测结论（含证据路径） | 状态 |
|---|---|---|---|
| `rvm-oracle-noise` | 离线同状态噪声底线、1 mm 容差合理性 | 仓库仅存 10 份快照、1 对整份同状态（`ams8000-equi-move-chain` `725` 对 `730`）。AABB 6 分量 + 33 数值分量偏差全为 `0.000 mm`（`n=2` 复跑 SHA256 `dc04fe89d433c08d`）；正对照 `+0.001 mm` 100% 检出；float32 ULP 在 <1 km 时 <= 0.0625 mm。证据：`output/pml-portable-proto/rvm-oracle-noise/REPORT.md`、`compare_pairs.py` | 完成并已复核 |
| `rvm-oracle-code` | 快照字段、三个 RVM 入口统一、无几何元素判定 | 快照含 `kind`/`detail`/`transform.matrix3`（带 0.001 米制缩放）；判定统一收口到 `rvm_verify compare`（L1+L3+L4，1/1/12/30 mm），`rvm_generated_obj_compare` 降为下钻诊断；必须显式传 `--url/--ns/--db/--user/--password/--rvm/--report` 及 import `--scope narrow --root-refno`；退出码 1 混淆差异与报错，需靠 `--report` 存在性区分；删除腿 `compared==0` 必红需读报告自判。证据：`output/pml-portable-proto/rvm-oracle-code/REPORT.md` | 完成并已复核 |
| `attr-dictionary` | 17 noun 字典属性、与 `model_impact` 交集、TTY 日志证据 | `desvir.dat` + `attlib.dat` 得 722 条 `(noun, attr)`（665 模板 + 57 隐式），`DCHC` 0 不一致；`all_attr_info.json` 有 171 处类型差异 + 5 个非字典名；`must_cover` 394 条、`generation_reads` 150 对（45 唯一属性）；已生成确定性探针 `probe_attrs.mac`（403 安全）与 `probe_attrs_risky.mac`（8 高风险），`n=2` 6 文件逐字节一致。证据：`output/pml-portable-proto/attr-dictionary/REPORT.md`、`attr-candidates.json`、`run.ps1` | 完成并已复核 |
| `backend-attr-source` | Q2 后端属性读口实测选型 | `e3d.element.attributes` 实为活 E3D TTY（`src/e3d_query.rs:299-310`）；既有 `GET /api/v1/element/attributes-at`（20.99 ms，`n=99`）与 `POST /api/v1/element/attributes`（10.85 ms）33/33 全等，覆盖 100% E3D 可查 `generation_reads`；但直读 `.db` 绕过 SurrealDB（常驻 `dbnum=7352` 实测文件 sesno 60 vs 库 sesno 57）；SurrealDB 主键点查 31.19 ms，精确匹配持久非 UDA 键 15/15（`pe_owner` 全扫 130.72 ms 禁用）。证据：`output/pml-portable-proto/backend-attr-source/REPORT.md`、`probe_backend_attrs.py` | 完成并已复核 |
| `case-buckets` | 全量用例分桶与自动逆向 PML 可行性 | 实盘 **195 例**（fixture 10 + suite 185），与 `Get-SuiteManifest.ps1` 185/185 全等；发现 1 处大小写重键（`T3-ident.json` `/AIOS-SUITE-EQ-B` vs `/aios-suite-eq-b`）；6 桶人工抽检 6/6 无误，`n=2` 逐字节一致；自动逆向分三档：Tier A 97（49.7%）、Tier B 19（9.7%）、Tier C 79（40.5%）；选出 5 个 Batch 2a 理想原型。证据：`output/pml-portable-proto/case-buckets/REPORT.md`、`classify_cases.py`、`buckets.csv` | 完成并已复核 |
| `mutation-survey` | 现有测试钩、变异成本、16 项变异目录与门禁 | 7 个 `AIOS_TEST_*` 钩受 `AIOS_ALLOW_TEST_HOOKS=1` 控（`model_refresh.rs:68-75`），`AIOS_FAILPOINT` 无门禁直接 `abort()`；无一钩子注入静默语义错；`cargo-mutants` 未装（exit 101）；4 核心模块 6,813 非测试行 / 189 函数 -> 推算 399–706 变异（15–35 小时）；产出 16 项变异（M01–M16），暴露前置闸遮蔽规律与 M16 房间盲区。证据：`output/pml-portable-proto/mutation-survey/REPORT.md`、`raw/analyze_modules.py` | 完成并已复核 |
| `e3d-physics` | 入口配置、SITE POS、会话步数、ADMIN 与空白工程 | 有效私有副本在 `D:\work\plant-code\incr-live-20261203\`（`local.json` 等 3 份，均缺 `rvm_verify_exe`）；3 轮真机日志证 `SITE/ZONE POS` 叠加传播；1,324 份运行记录证 AMS 写 `{1:60, 2:587, 3:3}`、APS 写 `71/71 +1`、ADMIN 还原 `633/633 +1`；证 `des.exe` 无 ADMIN，真 ADMIN 在 Administration 1.8；证 `ProjectCreation.exe` 无静默 CLI。活体 Q-A2 RVM / Q-A3 / Q-A5 因外部 `des.exe`（PID 57296）占用而 `BLOCKED`。证据：`output/pml-portable-proto/e3d-physics/REPORT.md` | 离线完成，活体 `BLOCKED` |

---

## 2. 架构设计（已由实验钉死的核心契约）

### 2.1 七段流程与三方对账

| 阶段 | 动作 | 计入增量 | 阶段标记与核心产物 |
|---|---|---|---|
| **P0 预检（只读）** | 读目标配置（`-Target` / `-LocalConfig` / `INCR_SUITE_LOCAL_CONFIG`）；查无残留 `{{RUN_PREFIX}}`；宿主库模式校验目标库为可写 DESI 并读 WORLD refno；专用库模式记录所有业务库文件 SHA256；跑目录探针与 UDA 探针 | 否 | `preflight.json`（含 `business_db_sha256_before`） |
| **P1 init（幂等）** | 专用库模式：经 Administration 1.8 `adm:` 建测试 DESI 库（显式 `DBNO`）并 `ADD` 进 MDB，再在 DESIGN 建测试 SITE（设 `POS {{SITE_ORIGIN}}`）。宿主库模式：直接在目标库 WORLD 下建测试 SITE。全部只用基本体自建，先删同名残留再建 | 否 | `init` 结束会话号记为起点 `S` |
| **P2 基线核对** | 后端在 `S` 追平/全量；E3D 窄口径导出测试 SITE RVM 并采集局部基线白名单 `Q` 属性；两边对拍。失败判「基线不成立」，不计增量失败 | 否 | `baseline/`（RVM + `attrs-e3d-S.json` + `attrs-backend-S.json`） |
| **P3 apply** | 执行改动 PML，恰好 1 个 `SAVEWORK`；实测会话推进 `[S, T]`（不硬编码 `+2`/`+1`） | **是** | `apply` 窗口 `S -> T` |
| **P4 核对** | 等后端双水位齐 `T`；跑**三方对账** + **RVM 判据** + **属性判据**（及房间补充判据，若启用） | **是** | `after-apply/` |
| **P5 restore** | 经 TTY 跑还原 PML（Tier A 默认由基线差集自动生成局部绝对写回，Tier B/C 走手写 `restore` 宏），恰好 1 个 `SAVEWORK`；实测 `[T, R]` | **是** | `restore` 窗口 `T -> R` |
| **P6 核对** | 同 P4，叠加变形关系 1：`after-restore` 的 RVM 与属性按名等于 `P2 baseline`（重建逆只比几何与属性，不比 refno） | **是** | `after-restore/` |
| **P7 teardown（幂等）** | 删所有 `{{RUN_PREFIX}}` 元素；专用库模式按配置 `DELETE DB` 或留库复用；运行残留查询（必为 0）；专用库模式复核业务库 SHA256 逐字节不变，并用 ADMIN `CHECK DB`（原 DICE）校验数据完整性 | 否 | `teardown.json`（含 `business_db_sha256_after`、`check_db.log`） |

**三方对账规则（每个计入增量窗口必跑）**：

对账三方 = **(1) PML 意图**（用例声明的修改目标与变更类）vs **(2) 库文件真实变更**（`db_session_fixture inspect` 读出 `[sesno_before, sesno_after]` 实际写入的 refno 与属性）vs **(3) 后端规划根**（增量日志/任务回执中的 `regen`/`transform`/`delete` 根）。

| 不一致组合 | 判定归因 | 处理方式 |
|---|---|---|
| `(1) != (2)`（PML 意图与库会话记录不符，如 `delta==0` 或改错元素） | **宏缺陷 / 空操作（Macro Bug）** | 判 `macro_invalid`，不归责后端 |
| `(1) == (2)` 但 `(2) != (3)`（库真变了，后端漏规划或错分桶） | **增量规划缺陷（Planner Bug）** | 记入三方对账告警；再由 RVM/属性判据确认是否漏算结果 |
| `(1) == (2) == (3)` 但 RVM 或属性判红 | **生成 / 落库缺陷（Gen/Ingest Bug）** | 判增量失败，附结构化 diff |

### 2.2 裁判校准规范（RVM 与属性）

1. **RVM 裁判（单一入口 `rvm_verify compare`）**：
   - 比较层级：沿用 `CompareSummary::passed()` = **L1 成员清单 + L3 世界平移/窄口径 AABB + L4 双向表面距离**。L2 图元参数保留为信息项，不进门槛（RVM 与生成侧原语分解不同源）。`rvm_generated_obj_compare` 仅作 `surface_mismatch` 人工下钻诊断。
   - 容差：**平移 `1.0 mm` / AABB `1.0 mm` / 表面 p95 `12.0 mm` / 表面 Hausdorff `30.0 mm`**。`1.0 mm` 待解阻后跑完 `Q-A3` 3 次多图元+旋转导出再决定是否微调。
   - 必传参数：import 显式传 `--dbnum`、`--scope narrow`、`--root-refno <测试 SITE refno>`、`--out`；compare 显式传 `--snapshot`、`--rvm`、`--url`、`--ns`、`--db`、`--user`、`--password`、`--report`（日志打码凭据）。构建必须启用 `--features rvm_verify`（`manifold` 已在默认 feature 中）。
   - 退出码与特殊腿：每次 compare 前删旧报告；`exit=0` 为通过，`exit=1` 且报告存在为「有差异」，`exit=1` 无报告或 `exit=101` 为「程序出错」。删除后无几何腿（`compared == 0`）不能看退出码，改为读报告判 `compared == 0 && missing_in_gen == 0 && extra_in_gen == 0`。`aabb_blind` 腿（BRAN HPOS、NBOX、空设备、无 CATREF 的 NOZZ、对称体旋转）在 RVM 侧标 `blind_delegated`，由属性判据主判。
   - 坐标偏移扣除：`rvm_verify compare` 两边均为绝对世界坐标，**不减** `{{SITE_ORIGIN}}`；仅 `Compare-SuiteRvmTruth.ps1` 比对相对期望值时减一次 `{{SITE_ORIGIN}}`。

2. **属性裁判（字典推导 + 混合读口）**：
   - 白名单真值源：从 `tests/fixtures/e3d-templates/{attlib.dat,desvir.dat}` 经 `exmap_dispatch` 导出并按 noun 过滤，禁止以 `all_attr_info.json` 作为类型权威。
   - 起步白名单：每个 noun 取「经模板过滤后的 `plan_seed` + 非 `Unknown` 的 `generation_reads`」（排除内部存储字段 `RATM`/`RATS`/`UDAFTB`/`WDATUX`/`LOCK` 及 `UDTYPE`/`UNIPAR`）。修正 `BRAN`（用 `HPOS`/`TPOS`/`PSPE`/`ISPE`/`HSTU` 替代 `POS`/`ORI`/`SPRE`）、`PIPE`/`FRMW`（无 `POS`/`ORI`）、`BOX`/`CYLI`/`NBOX`（无 `DESC`）。
   - E3D 采集安全纪律：所有 `Q` 查询宏必须按 noun 白名单生成，仅采通过实测的条目。高风险 8 项（`SITE` 的 `POS/ORI/DESC/PURP`，`BRAN`/`PIPE` 的 `DESC/PURP`）单独由 `probe_attrs_risky.mac` 逐条隔离验证，未证实前严禁进主白名单。
   - 后端读口（混合架构）：
     - **主口（零后端代码改动，兼容 `rocksdb` 与 `mem://`）**：调用既有 `GET /api/v1/element/attributes-at?dbnum=&refno=&sesno=`，钉死窗口会话 `S`/`T`/`R`。长度统一 mm、角度统一度、局部 `POS`/`ORI`（`Rz*Ry*Rx` 转矩阵与 E3D `Y IS ... AND Z IS ...` 做矩阵等价比对）、引用按规范化 refno 或反查名字比对、删除件按 `exists: false` 判定。
     - **必选伴随摄入校验（仅 `rocksdb`/`ingest` 模式）**：通过 SurrealDB 主键点查（`pe:{id}` 核 `sesno`/`deleted`/`owner` + `<NOUN>:{id}` 核持久键集合与值匹配 `attributes-at` 中 `origin in ("stored","explicit")`），禁用 `pe_owner WHERE in=` 全表扫。防止直读 `.db` 掩盖增量摄入漏写（封堵 M14 逃逸）。

3. **变形关系（Metamorphic Relations）**：
   - **MR-1 往返不变性**：`apply` 后接 `restore`，`P6` 的 RVM 与白名单属性按名等于 `P2 baseline`。
   - **MR-2 同窗无关顺序无关性**：同一窗口内对两个独立子树的修改，交换先后顺序后最终 RVM 与属性相等。
   - **MR-3 窗口合并/拆分等价性**：一次推完 `[S, T]` 与复用 `replay-step --half` / 分窗推进 `[S, M] + [M, T]` 的最终 RVM 与属性相等。

4. **崩溃幂等与中途杀 TTY 演练**：
   - `init` 先按 `{{RUN_PREFIX}}` 检查并清理同名残留再建；`teardown` 对不存在的对象带 `ONERROR CONTINUE` 幂等删除并复检残留为 0；专用库模式异常中断后可由 `P0` 识别孤儿测试库（带固定前缀名与 `DBNO`）并自动回收。
   - 必做演练：在 `init` 中途和 `apply` 写前/写后分别强杀测试自启的 TTY 子进程，验证重跑 `teardown` + `P0 预检` 能干净恢复至 0 残留且不影响下一次运行。

---

## 3. 多阶段实施路线图（PR 顺序与依赖图）

将原 WP-1 至 WP-8 与 4 个里程碑重组为 **9 个可独立验收的 PR**，严格遵循「先合入 ADMIN 通道与入口目标化 -> 建最小闭环（M1）-> 上属性与专用库及第一层变异门（M2）-> 批量迁自建用例、自动逆向与第二层变异门（M3）-> 目录探针、跨库与空白模板终验（M4）」。

```mermaid
flowchart LR
  PR1["PR-1 入口目标化与静态契约"] --> PR2["PR-2 宿主库便携 init/teardown 与 RVM 单入口"]
  PR1 --> PR3["PR-3 合入 Admin 1.8 adm 路由与专用库生命周期"]
  PR2 --> PR4["PR-4 M1 闭环：fixture 10 组 AMS/APS 宿主库 RVM + 变形关系"]
  PR2 --> PR5["PR-5 WP-3 属性白名单与混合对拍 + 第一层变异门"]
  PR3 --> PR5
  PR4 --> PR6["PR-6 WP-7 实测会话起点与回放骨架 + 三方对账"]
  PR5 --> PR6
  PR5 --> PR7["PR-7 M3 批迁 Batch 2/3/5a + Tier A 自动逆向 + 第二层变异门"]
  PR6 --> PR7
  PR5 --> PR8["PR-8 WP-5 运行时目录与 UDA 探针 + 最小自建 BRAN"]
  PR3 --> PR8
  PR7 --> PR9["PR-9 M4 批迁 Batch 4/5b + 空白模板工程 + DICE 终验"]
  PR8 --> PR9
```

---

## 4. 逐 PR 规格与验收框（单元 / 实跑 / 性能）

> 说明：本机实测 D 盘可用空间已恢复至 **130 GB**（原初稿 1% 已过时）；但可提交内存余量为 **9.12 GB**，低于 `Invoke-SuiteMacro.ps1` 缺省 `-MinCommitGB 14`，本机实跑须显式传 `-MinCommitGB 8` 与 `-LocalConfig`。

### PR-1：运行器从「私有副本」升级为「目标模式」与静态契约加固
- **依赖**：无。
- **可改文件**：`scripts/e3d/increment_suite/Invoke-SuiteMacro.ps1`、`scripts/e3d/increment_suite/SuiteManifest.ps1`、`pml_increment_contract/**`、`scripts/e3d/increment_suite/README.md`。
- **核心改动**：
  1. `Invoke-SuiteMacro.ps1` 新增 `-Target <名>` 与 `INCR_SUITE_LOCAL_CONFIG` 环境变量回落，与现有 `-Copy` 并存；`-Target` 走 P0 预检（不查 `.private-copy.json`）。
  2. 新模式仅允许占位符 `{{WORLD_REFNO}}`、`{{RUN_PREFIX}}`、`{{LOG_PATH}}`、`{{SITE_ORIGIN}}`、`{{CATA_*}}`，遇到 `{{WORLD_ANCHOR}}` 直接报错。
  3. 在入口 `-CheckOnly` 与 `pml_increment_contract` 同步加静态规则：仅许导航至 `={{WORLD_REFNO}}`、`{{RUN_PREFIX}}*`、`{{CATA_*}}`；禁 `COPY` 非前缀元素；写步恰 1 个 `SAVEWORK`；DESIGN 步禁 `QUIT`/`FINISH`（ADMIN 步强制 `FINISH`）。
  4. 为每步记录显式阶段标记 `phase`（`preflight`/`init`/`baseline`/`apply`/`restore`/`teardown`/`probe`/`export`）。
- **验收框**：
  - **单元**：`pml_increment_contract` 单测全过；注入 3 个故意违规宏（含 `{{WORLD_ANCHOR}}`、COPY 生产件、双 `SAVEWORK`）100% 报具体行号与规则名。
  - **实跑**：AMS 与 APS 目标各跑一次 `-Target ... -DryRun -CheckOnly` 均通过（exit 0）。
  - **性能**：静态检查扫描 195 例全集耗时基线 <= 5 s，超过 15 s 判失败。

### PR-2：便携宿主库 `init`/`teardown` 宏库与 RVM 单入口校准
- **依赖**：PR-1。
- **可改文件**：`scripts/e3d/increment_suite/portable/*_host.mac`、`scripts/e3d/increment_suite/Export-SuiteRvmTruth.ps1`、`scripts/e3d/increment_suite/Compare-SuiteRvmTruth.ps1`、`scripts/e3d/increment_suite/rvm-truth.json`、`tests/increment_replay/harness.rs`（仅补 `--report` 传参）、`src/bin/rvm_verify.rs`（可选：明确错误码 2 或由运行器按 `--report` 判）。
- **核心改动**：
  1. 新建 `portable/init_host.mac` 与 `portable/teardown_host.mac`（幂等清残留 + 仅基本体自建 + `SITE POS {{SITE_ORIGIN}}` + 相对局部坐标）。
  2. `Export-SuiteRvmTruth.ps1` 移除硬编码 AMS 锚点/库号/路径；`rvm-truth.json` 仅留口径与相对 `{{SITE_ORIGIN}}` 的期望；`Compare-SuiteRvmTruth.ps1` 先减原点再比。
  3. 统一 RVM 判定包装：显式传全量 `import`/`compare` 参数，支持 `compared==0` 删除腿判定与 `blind_delegated` 标注，日志打码凭据。
- **验收框**：
  - **单元**：PowerShell/Python 契约单测验证参数拼装（无默认 AMS 常量泄漏）、`--report` 区分差异 vs 报错、删除腿 `compared==0` 分支逻辑、原点单次扣除逻辑。
  - **实跑**：活体补齐 `Q-A2`（非零 `SITE POS` 窄口径 RVM 导出确认 AABB 偏移精确等于 `SITE_ORIGIN`）与 `Q-A3`（同状态 3 次多图元 RVM 导出经 `compare_pairs.py --pair` 重算噪声底线）；在私有副本跑 1 轮 `init_host -> teardown_host` + 中途杀 TTY 演练，残留必为 0。
  - **性能**：单次 `rvm_verify compare` 耗时基线 <= 10 s（单测试 SITE），超过 30 s 判失败；同状态 3 次导出 AABB p99 > 0.5 mm 触发容差复审。

### PR-3：合入 Administration 1.8 `adm:` 通道与专用测试库生命周期
- **依赖**：PR-1。
- **可改文件**：`scripts/e3d/run_admin_entrymacro.bat`、`scripts/e3d/launch_admin_batch.ps1`、`scripts/e3d/increment_suite/Invoke-SuiteMacro.ps1`、`scripts/e3d/increment_suite/portable/*_dedicated_*.mac`。
- **核心改动**：
  1. 从兄弟工作树 `gen-model-incr-live-74a9` 审慎移植 `run_admin_entrymacro.bat`、`launch_admin_batch.ps1` 及 `Invoke-SuiteMacro.ps1` 的 `adm:` 路由与 `admin_install_dir` / `admin_env` 支持。
  2. 实现 `init_dedicated_admin.mac`（`CREATE DB <team>/<name> DESI ACCESS Multiwrite CLAIM IMPLICIT DBNO <n>` + `SET MDB` + `ADD` + `CURRENT` + `FINISH`）、`init_dedicated_design.mac`、`teardown_dedicated_design.mac`、`teardown_dedicated_admin.mac`（`DELETE DB` + `CHECK DB` 完整性检查 + `FINISH`）。
  3. 专用库模式 P0/P7 自动记录并比对目标工程所有业务库文件 SHA256。
- **验收框**：
  - **单元**：静态契约检查所有 `adm:` 宏以 `FINISH` 结尾且不含 `QUIT`，显式声明 `DBNO`，不触碰非前缀库名。
  - **实跑**：补齐 `Q-A5` 活体闭环（建库 -> ADD -> DESIGN 写 `/AIOS-PT-*` -> 删 SITE -> `DELETE DB` -> `dblist` 前后零差异 -> 业务库文件 SHA256 逐字节一致 -> `CHECK DB` 0 错误）。若目标无 ADMIN 许可，清晰降级提示改用宿主库模式。
  - **性能**：单次 `adm:` 建库或删库会话基线 <= 45 s，超过 120 s 判失败。

### PR-4（里程碑 M1 收口）：`increment_fixture` 10 组便携 RVM 闭环与变形关系
- **依赖**：PR-2。
- **可改文件**：`scripts/e3d/increment_fixture/**`（或便携包装清单）、`scripts/e3d/increment_suite/Run-PortableIncrement.ps1`。
- **核心改动**：
  1. 以 `increment_fixture` 实际 **10 组场景**（Batch 1）打通七段编排脚本 `Run-PortableIncrement.ps1`（宿主库模式，零私有副本依赖）。
  2. 接入 MR-1（`apply + restore == baseline`）与 MR-2（同窗两件无关改动换序等价）检查。
- **验收框**：
  - **单元**：编排状态机单测（含 P2 基线失败短路、阶段标记输出、假绿三判据）。
  - **实跑**：10 组场景在 AMS 与 APS 的宿主库模式下 RVM（1/1/12/30 mm）全过，MR-1 100% 通过，残留为 0。
  - **性能**：单场景全周期（init 复用，含 apply+restore+2 次导出+2 次 compare）基线 <= 180 s，超过 360 s 判失败；10 组整批 <= 30 min。

### PR-5（里程碑 M2 收口）：WP-3 属性白名单与混合对拍 + 第一层变异门禁
- **依赖**：PR-2、PR-3。
- **可改文件**：`scripts/e3d/increment_suite/attr-whitelist.json`、`scripts/e3d/increment_suite/Compare-SuiteAttrs.ps1`（或 Python 脚本 `compare_attrs.py`）、`scripts/e3d/increment_suite/Run-PortableIncrement.ps1`（接入属性判据与专用库模式）。
- **核心改动**：
  1. 活体执行 `probe_attrs.mac`（403 安全查询）与逐条隔离的 `probe_attrs_risky.mac`（8 项），将实测证据回写 `attr-whitelist.json`（每项带 `noun`、`attlib_type`、`compare_rule`、`probe_evidence`）。
  2. 实现后端混合取数：主口调用 `GET /api/v1/element/attributes-at?dbnum=&refno=&sesno=`，`rocksdb`/`ingest` 模式自动叠加 SurrealDB 主键点查（`pe:{id}` + `<NOUN>:{id}`）核对持久键；`ORI` 按 `Rz*Ry*Rx` 旋转矩阵等价比对，`POS` 按局部 mm 容差比对，引用按 refno/名字规范化比对。
  3. 落地**第一层变异门禁**（6 项 JSON 数据级负向对照 + M01 `AIOS_TEST_FAIL_DATA_ENDS` + M02 `AIOS_TEST_FAIL_ROOTS` 隔离模式 + M04 延迟假红哨兵）。
- **验收框**：
  - **单元**：`compare_attrs` 单测覆盖 6 项数据负向对照（100% 转红）、`ORI` 矩阵等价、未命名元素 `NAME` 规则、`exists: false` 删除判定。
  - **实跑**：Batch 1（10 组）在 AMS 专用库模式与宿主库模式均通过 RVM + 属性双判据；专用库模式业务库 SHA256 零变动；第一层变异门禁达 **100%（8/8 击杀）且 0% 假红**（M02 隔离模式实证仅 RVM 红、属性绿）。
  - **性能**：后端属性采集单元素 `attributes-at` 基线 <= 30 ms（实测 20.99 ms）、SurrealDB 主键点查 <= 50 ms（实测 31.19 ms），均值超过 100 ms 判失败；第一层 6 项数据负向对照总耗时 <= 10 s。

### PR-6：WP-7 实测会话起点、三方对账与回放骨架衔接
- **依赖**：PR-4、PR-5。
- **可改文件**：`scripts/e3d/increment_suite/New-SuiteReplayCase.ps1`、`scripts/e3d/increment_suite/Verify-TriPartyReconciliation.ps1`（或 Python）。
- **核心改动**：
  1. 起点 `S` 改按阶段标记 `init` 最后一条实测 `sesno_after` 取值；回放骨架 `steps` 仅收 `apply`/`restore` 步，窗口区间一律用实测 `[sesno_before, sesno_after]`，移除任何 `+2`/`+1` 假设。
  2. 接入 `db_session_fixture inspect` 三方对账与 MR-3（单窗 vs `replay-step --half` 拆窗等价性）。
- **验收框**：
  - **单元**：回放骨架生成器单测覆盖 AMS `+1`/`+2`/`+3` 与 APS `+1` 样本；三方对账单测覆盖全部 3 类不一致归因。
  - **实跑**：从一次便携运行生成的回放骨架直接喂给 `Run-L2Replay.ps1` 跑绿，且 `steps` 中不含 `init`；MR-3 在至少 2 条链上通过。
  - **性能**：单窗口 `db_session_fixture inspect` 三方对账基线 <= 5 s，超过 20 s 判失败。

### PR-7（里程碑 M3 收口）：Batch 2 / 3 / 5a 迁移 + Tier A 自动逆向 + 第二层变异门禁
- **依赖**：PR-5、PR-6。
- **可改文件**：`scripts/e3d/increment_suite/manifest.d/*.json`、`scripts/e3d/increment_suite/suite-manifest.json`、迁移后的基本体 `.mac`、`scripts/e3d/increment_suite/New-AutoRestoreMacro.py`、第二层变异驱动脚本（可选增加 `AIOS_TEST_MUTANT` 钩子受 `test_hook_var` 门控）。
- **核心改动**：
  1. 按 `case-buckets` 实证分桶迁移：Batch 2（38 例，含把 `2b` 7 例的 `setup_8000` COPY 改为纯 `NEW`）、Batch 3（57 例纯自建含 `3b` 22 例 T4/T5 自建 DESI，4 例 UDA 加 `requires: ["uda"]`；原本在 T3 中依赖 `BRAN-R`/`=13244/` 的 10 例划归 Batch 4）、Batch 5a（7 例纯 DESI 专用双库用例）。修正 `T3-ident.json` 大小写重键。
  2. 实现 Tier A 自动逆向生成器（仅采局部 `Q` 属性、按 `baseline` vs `after_apply` 差集写回绝对值），先在 5 个理想原型（`C01-move`、`C01-rot-u`、`C01-compound`、`B01-resize`、`A02-box-pos`）活体验证通过，再默认启用覆盖全部 97 例 Tier A（Tier B/C 保留手写权威）。
  3. 落地**第二层 10 项精选源码变异金丝雀门**（`M05–M12`, `M14`, `M16`，离线回放零 E3D 启动）。
- **验收框**：
  - **单元**：自动逆向生成器单测验证 5 原型生成宏与手写语义等价、空白/零值格式无崩溃、不盲写未改属性。
  - **实跑**：Batch 2 / 3 / 5a 在 AMS（双模式）与 APS 上跑绿，每条迁完标 `portable: true`；5 原型自动逆向活体 5/5 绿；第二层 10 项变异有效击杀率 **>= 90%（>= 9/10）**，RVM 类（M05–M12）与属性类（M14）均不得整类逃逸（若用户决定不加房间判据，M16 显式归档为已知盲区）。
  - **性能**：10 项变异若走单次编译 `AIOS_TEST_MUTANT` 方案总耗时 <= 10 min（基线 ~5 min）；若走独立源码补丁增量编译总耗时 <= 45 min（基线 28–45 min），超时判失败。

### PR-8：WP-5 运行时目录 / UDA 探针与最小自建 BRAN
- **依赖**：PR-3、PR-5。
- **可改文件**：`scripts/e3d/increment_suite/portable/probe_catalogue.mac`、`probe_uda.mac`、`setup_pipe_portable.mac`、运行器 `requires` 跳过逻辑。
- **核心改动**：
  1. 只读探针宏（带 `ONERROR CONTINUE`）在目标项目动态查找可用管道 SPEC/SPRE（如 50/100 通径）、支架 CATREF、桥架规格及 LEXICON UDA，输出 JSON 填入 `{{CATA_*}}`。
  2. 声明 `requires` 的用例探针未命中时记 `skipped` 并写清原因，不判失败。
  3. 先跑通 1 条「纯探针规格从零自建带 `HREF`/`TREF`/`HPOS` 的最小 `BRAN`」原型，再用于替代 9 处 `=13244/...` 与 13 处 `COPY /C-OR-1R345-C`。
- **验收框**：
  - **单元**：探针输出解析与 `requires` 跳过逻辑单测全过（覆盖命中、部分命中、零目录三种输入）。
  - **实跑**：AMS 探到目录并跑通最小自建 `BRAN` 原型；无目录项目（或空白模板工程）干净记 `skipped`，零崩溃。
  - **性能**：目录 + UDA 只读探针单次耗时基线 <= 30 s，超过 90 s 判失败。

### PR-9（里程碑 M4 收口）：Batch 4 / 5b 迁移、空白模板工程终验与 `CHECK DB` 闭环
- **依赖**：PR-7、PR-8。
- **可改文件**：剩余 Batch 4（68 例，含将 `4b` 15 例 APS 直改生产件改写为 run-owned setup）与 Batch 5b（9 例跨库支吊架）宏与清单；极小空白模板工程构建文档与回归脚本；`scripts/e3d/increment_suite/README.md`；`changelog.md`。
- **核心改动**：
  1. 迁完 Batch 4a/4b 与 Batch 5b；明确将 2 例 Paragon CATA 5052 用例（`C1-cata-scom-param`、`C4-nondesi-cata-meta`）归类为 `Outlier`（非 DESIGN-only 范围）。
  2. 用 Administration 1.8 一次性构建并归档一份极小空白模板工程（仅含最小 `sys`/`com`/`misc` 库与可重定位 `evars`，体积几百 KB），在不修改任何宏的前提下，以原生便携套件跑通全部非目录依赖批次。
- **验收框**：
  - **单元**：全量 `classify_cases.py` 核验所有非 Outlier 用例 `portable: true`、零 `{{WORLD_ANCHOR}}`、零硬编码 refno、零 `COPY` 生产件。
  - **实跑**：
    - 空白模板工程：Batch 1 + 2 + 3 + 5a **宏原样一字不改 100% 跑绿**，Batch 4 / 5b / UDA 干净 `skipped`，跑完 `CHECK DB`（DICE）0 错误。
    - AMS 与 APS：有目录项跑绿，专用库模式业务库文件前后 SHA256 100% 一致，`CHECK DB` 0 错误。
  - **性能**：空白模板工程单轮冒烟（Batch 1 10 组）总耗时 <= 25 min；模板归档体积 <= 5 MB。

---

## 5. 里程碑退出条件与判定工具

| 里程碑 | 包含 PR | 退出条件 | 客观判定工具 / 证据 |
|---|---|---|---|
| **M1** | PR-1, PR-2, PR-4 | Batch 1（10 组）在 AMS 与 APS 宿主库模式下 RVM 全过；零私有副本依赖；完成 `Q-A2` RVM、`Q-A3` 3x 噪声与杀 TTY 演练 | `pml_increment_contract`、`rvm_verify compare`（`--report`）、`compare_pairs.py`、残留检查报告 |
| **M2** | PR-3, PR-5 | Batch 1 叠加属性白名单混合对拍（`attributes-at` + SurrealDB 点查）全过；专用库模式跑通且业务库 SHA256 零变化；第一层变异门禁 8/8（100%）击杀、0 假红 | `compare_attrs`、`sha256sum` 前后比对、ADMIN `CHECK DB`、第一层变异门禁报告 |
| **M3** | PR-6, PR-7 | Batch 2（38）+ Batch 3（61）+ Batch 5a（7）迁完；回放骨架起点与三方对账通过；Tier A 5 原型活体与 97 例自动逆向就绪；第二层 10 项变异 >= 90% 有效击杀 | `New-SuiteReplayCase.ps1` + `Run-L2Replay.ps1`、`db_session_fixture inspect`、第二层变异门禁报告 |
| **M4** | PR-8, PR-9 | 目录/UDA 探针与 Batch 4（68）+ Batch 5b（9）迁完；空白模板工程原样跑绿且目录用例干净跳过；AMS/APS 双项目全过且 `CHECK DB` 0 错 | 空白模板工程实跑日志、ADMIN `CHECK DB` 日志、`classify_cases.py` 零违规报告 |

---

## 6. 实证闭环与待补测项台账

### 6.1 2026-12-04 活体 E3D 3.1 + ADMIN 1.8 已证实项（隔离私有副本 `D:\work\plant-code\incr-live-20261203\project\{ams,aps}`）

1. **Q-A2 活体 RVM 偏移实证（已证，AMS + APS 双项目）**：
   - AMS 宿主库（`db 8000`，`WORLD_REFNO=16192/0`，`SITE_ORIGIN=E 500000 N 500000 U 0`）：`output/live-portable-smoke/runs/LIVE/20261204-181251-ams-host-e2e-qa2-qa3`（10/10 全过）。
   - AMS 专用库（`db 6991`，`WORLD_REFNO=15183/0`，`SITE_ORIGIN=E 600000 N 600000 U 0`）：`output/live-portable-smoke/runs/LIVE/20261204-183249-ams-ded-6991-full-lifecycle`（10/10 全过）。
   - APS 宿主库（`db 250132`，`WORLD_REFNO=2013278484/0`，`SITE_ORIGIN=E 500000 N 500000 U 0`）：`output/live-portable-smoke/runs/LIVE/20261204-183543-aps-host-e2e-cross-project`（8/8 全过，原样运行同一套便携宏零改动）。
   - 结论：二进制 RVM `CNTB` 世界平移精确叠加 `SITE_ORIGIN`，`EQ-A`/`BOX-A1` 在 apply 步严格偏移 `+500.0 mm E` 并在 restore 步精确回位，`EQ-NBX` 纹丝不动；`probe_residue.mac` 全部返回 `PORTABLE-RESIDUE-COUNT 0`。
2. **Q-A3 同状态多次导出与还原字节级确定性（已证）**：
   - `20261204-181251-ams-host-e2e-qa2-qa3` 连续 3 次同状态导出（`02`/`03`/`04-export.rvm`，各 5,280 B）及还原后导出（`08-export.rvm`，5,280 B），`MODL..END:` 全量二进制 **100% 字节一致**（仅 `HEAD` 含步号与时间戳）。
   - `20261204-182827-ams-ded-6991-e2e` 与 `20261204-183543-aps-host-e2e-cross-project` 的 baseline vs restore RVM（各 5,280 B）同样 `MODL..END:` **100% 字节一致**。
3. **Q-A5 活体 ADMIN 1.8 专用库建库/挂载/写测/删库/`CHECK SYSTEM` 闭环（已证）**：
   - `20261204-183249-ams-ded-6991-full-lifecycle` 单批 10/10 全过：`CREATE TEAM` + `CREATE DB AIOSPT/PTDESI1 DBNO 6991` + `ADD` + `CURRENT 1` → DESIGN 自建/移动/还原/拆场/零残留 → `REMOVE` + `DELETE DB`（`ams6991_0001` 彻底消失）+ `CHECK SYSTEM`（`Database has no structural errors`）。
   - 活体新发现并已固化到代码与契约：
     - E3D `CREATE DB` 强制 `DBNO` 在 `1..7000`（否则报 `(1,252)`）。
     - `ADD <db>` 仅把库加入 MDB DEFERRED 列表，必须紧跟 `CURRENT <db> 1` 才能被 DESIGN `/ALL` 看到。
     - `PURP`/`GTYP` 是无引号 E3D WORD 属性（加引号会触发 `(2,10)` 与 `0xC0000005` 崩会话）；`DESC`/`FUNC` 是带引号 STRING。
     - E3D 打开 `/ALL` 时会在每个挂载业务库的 page-0 偏移 `380..383` 递增 4 字节大端打开计数，且 ADMIN `(1,267)` 触发 `EXPUNGE` 时会在偏移 `384..387` 递增 4 字节 `EXPUNGE` 纪元计数；其余页头（`0..379`、`388..2047`）及全部数据页（`2048..EOF`）在全部 AMS 业务库上 **100% SHA256 字节零变化**（已由 `Get-E3dDbContentSha256` 严格校验）。
4. **跨项目回放骨架阶段切窗（已证）**：
   - `New-SuiteReplayCase.ps1` 直读 APS 活体批次 `20261204-183543-aps-host-e2e-cross-project`，自动取 `start=97`（剔除 `init` `96->97`），`steps=[98, 99]`（剔除 `teardown` `99->100`），回读全部 16 个便携元素 refno。
5. **PR-7 Batch 2 全量迁移与 Tier A 自动逆向活体往返（已证）**：
   - 确定性迁移杠杆 `scripts/e3d/increment_suite/tools/migrate_portable_batch2.py` 生成全部 38 例 Batch 2（31 例 `2a` + 7 例 `2b`，77 份便携宏）及 `portable/portable-manifest.json`，零 `/AIOS-SUITE-`、零 `{{WORLD_ANCHOR}}`、零生产 `COPY`、零硬编码 refno，100% 通过 Rust 契约与 PowerShell 校验。
   - APS 活体 38 步批次 `20261204-211718-aps-batch2b-rooms` 全过（涵盖 `A02-equi-copy`、`B01-cyli-size`、`C06-nozz-move`、`G01-room-member`、`G02-pane-move`、`G03-pave-move`、`G04-frmw-rename`、`G06-sibling-frmw-delete`），8/8 还原后 RVM `MODL..END:` 100% 字节一致，`PORTABLE-RESIDUE-COUNT 0`。
   - Tier A 自动逆向活体闭环（`20261204-212118-aps-tier-a-capture` + `20261204-212247-aps-tier-a-autorestore`）：实采真实 E3D `probe_local_attrs.mac` 日志，经 `new_auto_restore.py --from-probe-logs` 自动生成恢复宏并在 APS 活体执行，全部 67 个非 `HEAD` RVM 块 payload 100% 字节还原一致，`PORTABLE-RESIDUE-COUNT 0`。
6. **PR-8 运行时目录/UDA 探针、隔离专用 MDB `/AIOSPT` 与最小自建 `BRAN` 原型（已证，AMS + APS 双项目）**：
   - 活体新发现并已固化到代码：E3D 探针中执行 `!!CE = !ref` 进入 `DICT`/`CATA` 库会导致 E3D 在退出时向 `ams5054_0001` 写入隐式会话；改为无 `!!CE` 导航直读 `!ptRef.UDNA/UTYP/ELEL` 与 `COLLECT ALL SPCO FOR $!ptSRef` 后，探针阶段全部 28 个业务库零字节变化。
   - 活体新发现并已固化到代码：专用库模式挂载 `/ALL` 时 `SAVEWORK` 会对同在 `/ALL` 中的可写业务库写空记账会话；`init_dedicated_admin.mac` 改为自动创建隔离 `/AIOSPT*` MDB（仅挂专用测试库 + `CATA`/`DICT`/`PROP` 只读参考库，零业务 `DESI` 库），`teardown_dedicated_admin.mac` 严格按 `/AIOSPT*` 前缀清理。
   - AMS 宿主库（`20261204-211412-ams-pr8-bran`，8/8）、APS 宿主库（`20261204-211616-aps-pr8-bran`，8/8，自动探到 `/FIRE` + `/FIRE/TUBE-1` 与 `:MDSComment`）与 AMS 隔离专用库 `/AIOSPT`（`20261204-215258-ams-ded-pr8-isolated-probes` 2/2 探到 `/DR07C` + `:SCRoomNo` + `20261204-215324-ams-ded-pr8-isolated` 9/9，`REF_DBS=38`，RVM `7040 -> 8800 -> 7040 B` 字节一致，全部 28 个业务库 `business_db_sha256_mismatches = []`）三轨全过。

7. **PR-9 极小空白模板工程、UDA-TEXT/`T6-name-keyed` 迁移与三工程 M4 活体收口（已证）**：
   - 修复 `scripts/e3d/run_admin_entrymacro.bat` 空/带引号 `L3_E3D_PID_FILE` 语法检查（剥离引号后 `if not defined E3D_PID_PATH goto skip_pid_dir`），并在无 `L3_E3D_PID_FILE` 的实跑中通过 ADMIN 1.8 `CHECK DB AIOSPT/PTDESI1`（`Database has no structural errors`，exit `0`）。
   - 用 ADMIN 1.8 剥离多余 DB/MDB 构建极小空白模板工程 `tests/fixtures/e3d-blank-project/PortableBlank.zip`（`408,023` B，`0.389 MB <= 5 MB`，SHA256 记录于 `SHA256SUMS`，仅有 `AIOSPT/PTDESI1 DBNO 101` 与 `/ALL`，零目录、零 UDA），并提供 fail-closed 校验解压脚本 `scripts/e3d/increment_suite/tools/New-PortableBlankProject.ps1`。
   - 升级 `probe_uda.mac` 优先选取 `TEXT` 类型且不含非法字符（含 `$$`、单双引号、点号、分号及数字/下划线前缀）的设备 UDA（并保持无 `!!CE`），在 `SuitePortable.ps1` 增加 `uda_text` 能力与 `P8-uda-equi-write` 原型（`uda_equi_write_apply.mac`/`uda_equi_write_restore.mac`）；扩展 `migrate_portable_batch2.py` 迁移全部 8 条 `manifest.d/T6-name-keyed.json` 用例（`batch: 3a-nk`，使用 `/Copy-of-{{RUN_PREFIX_STEM}}-` 保留 `NameKind::Auto` 首部 `/Copy-of-` 前缀），清单共 `48` 例、`93` 份迁移用例宏（另 4 份原型宏位于 `portable/` 根目录）。
   - **三工程 M4 活体实测全过**：
     - 空白模板工程 `blank_host`（由 `PortableBlank.zip` 现拆到 `blank-live`）：探针返回 `8293/0`、`CATA_FOUND=0`、`UDA_FOUND=0`（`20261204-222041-blank-probes` 3/3）；`P8-pipe-bran-minimal,P8-uda-equi-write -RunProbes` 干净 SKIP 退出 `0`（`20261204-222124-blank-skip-check-probes`）；10 条 Batch 2 + `3a-nk` 未改用例 `44/44` 全过（`20261204-222150-blank-m4-10cases`），`PORTABLE-RESIDUE-COUNT 0`，ADMIN `CHECK DB AIOSPT/PTDESI1` 零结构错误；`/Copy-of-{{RUN_PREFIX_STEM}}-` 前缀修复后重测 `S1-nk-copyof-box,S1-nk-copyof-equi` 14/14 全过（`20261204-224737-blank-copyof-fix`，生成 `/Copy-of-AIOS-PT-20261204224737-EQ-B`，`PORTABLE-RESIDUE-COUNT 0`）。
     - AMS 隔离专用库 `ams_ded`（`/AIOSPT`）：探到 `pipe_spec, uda, uda_text`（`:SCRoomNo`），跑通 `P8-pipe-bran-minimal,P8-uda-equi-write,S4-nk-box-recreate-resized,S3-nk-eqb-recreate-moved`（`20261204-222948-ams-ded-m4` `21/21` 全过）；拆场后 `ams6991_0001` 彻底删除，28 个业务库 `business_db_sha256_mismatches = []`，ADMIN `CHECK SYSTEM` 零结构错误。
     - APS 宿主库 `aps_host`（`/ALL`）：探到 `pipe_spec, uda, uda_text`（`:MDSComment`），跑通 `P8-uda-equi-write,S4-nk-box-recreate-resized,S1-nk-copyof-equi`（`20261204-223437-aps-host-m4` `16/16` 全过，`PORTABLE-RESIDUE-COUNT 0`），UDA 严格字符过滤复验全过（`20261204-225058-aps-uda-filter-check` 1/1，零 E3D 错误）。

8. **PR-10 清债、Stage A.1 `inst_relate` 实测规则与 Wave 1 Slice 1（`w1-t4-t5` 15 例迁移）全量活体闭环（已证）**：
   - **Unit 1 契约清债**：修复 `tests/fixtures/increment_cases.json` `plan` 字段指向，全量无过滤 `cargo test --manifest-path pml_increment_contract/Cargo.toml` 达 `22/22` 全绿（`17` 语料契约 + `5` 便携契约）。
   - **Unit 2 Stage A.1 `inst_relate` 实测裁决**：在现拆 `PortableBlank` DB `101` 上通过隔离 `surreal.exe` 与 `aios-database.exe 0.1.60`（`serve --watch-dbnum 101`、`AIOS_STORE_MODE=rocksdb`）实查，`pe` 与 `<NOUN>` 均入库，正体素 `BOX`（`16485_5`）生成 `inst_relate:16485_5`（`booled: true`），而空 `EQUI`（`16485_3`）与负实体 `NBOX`（`16485_6`）均不生成独立 `inst_relate`。该结论已固化入 `scripts/e3d/increment_suite/portable/oracle-rules.json`（禁止 blanket-ignore），消除第 6.2 节第 3 项未决盲区。
   - **Unit 3 Wave 1 Slice 1（`w1-t4-t5` 15 例）**：扩展 `Run-PortableIncrement.ps1` 支持按用例 `setup`/`export_root` 去重编排、扩展 `teardown_*.mac`/`probe_residue.mac` 清扫 WORLD 级 `GPWL`/`BBLOCK`、增加失败关闭的 `allow_noop_savework`（`noop:` + `Test-AcceptedNoopSaveworkDriverResult`）以承接 `W3-claim-unclaim-save`/`W3-claim-kept` 的合法零改动存盘，便携清单增至 `63` 例 / `126` 份迁移宏。6 项离线套件全部零失败（`migrate_portable_batch2.py --check` `127` 文件、`cargo test` `22/22`、`test_portable_increment.py` `15/15`、`Test-PortableRunner.ps1` `91/91`、`Test-PortableRvm.ps1` `11/11`、`Run-PortableIncrement -CheckOnly` `0`）。
   - **活体实测全过**：
     - `blank_host` 全量 `w1-t4-t5`（`20261205-010707-blank-w1-t4-t5`）：`69/69` 步全过（覆盖 `S1-small-create-ctl`、`W10-bulk-create-degraded`、`W3-claim-unclaim-save`、`W3-claim-kept`、4 例 `T5-p4` 与 7 例 `T5-p5`），最终 `probe_residue.log` 输出 `PORTABLE-RESIDUE-COUNT 0`（含 `GPWL` 与 `BBLOCK`）。
     - `ams_ded` `/AIOSPT` 代表性用例（`20261205-011414-ams-ded-w1-t4-t5`，`S1-small-create-ctl,A3-bpfitt-bfori-change,D2-flrcov-move,A13-grou-secondary-list`）：`26/26` 步全过，28 个业务库 `business_db_sha256_mismatches = []`，`ams6991_0001` 彻底清除，ADMIN `CHECK SYSTEM` 输出 `Database has no structural errors`。

9. **PR-11 Wave 1 Slice 2（`w1-t5-core` 9 例）与 PR-10 审查加固三工程活体闭环（已证）**：
   - **PR-10 4 项 Low 加固收口**：`Invoke-SuiteMacro.ps1` 静态拦截 `noop:` 与多库 `@db1+db2` 组合；`Run-PortableIncrement.ps1` 对 `legs` 剥离显式 `@db` 后缀；`teardown_dedicated_design.mac` 对齐 `/Copy-of-{{RUN_PREFIX_STEM}}-*` 站点清扫；`portable_contract.rs` 新增 `portable_manifest_references_exist_and_noop_requires_savework`（`portable_contract` `6/6`、全 crate `23/23`）。
   - **Wave 1 Slice 2（`w1-t5-core` `9` 例，完成 `20/20` 零目录 `T5`）**：在 `migrate_portable_batch2.py` 以 `_strip_section` 剥离 `ida_gaps/setup.mac`、`setup_p2.mac`、`setup_p3.mac` 中的 Wave 2/3 生产 `COPY` 节，确定性生成 `ida_gaps_setup_w1_p1/p2/p3.mac`，迁入 `A2-gtyp-attr-change`、`A12-attr-rule-set`、`D2-pohe-move`、`D2-pohe-vertex-move`、`D2-pltfrm-move`、`D2-polyhe-move`、`D9-cwbran-rpath-move`、`D10-zone-move-cable-posref` 与 `A7-reflist-routnd-change`，便携清单扩至 `72` 例 / `147` 份迁移宏。`6` 项离线门禁全绿（`migrate_portable_batch2.py --check` `148` 文件、`cargo test` `23/23`、`test_portable_increment.py` `15/15`、`Test-PortableRunner.ps1` `93/93`、`Test-PortableRvm.ps1` `11/11`、`Run-PortableIncrement -CheckOnly` `0`）。
   - **三工程活体全过**：
     - `blank_host` 全量 `w1-t5-core`（`20261205-021026-blank-w1-t5-core`）：`45/45` 步全过，`PORTABLE-RESIDUE-COUNT 0`。
     - `ams_ded` `/AIOSPT` 代表性用例（`20261205-021457-ams-ded-w1-t5-core`，`6` 例覆盖全部 `3` 组前置）：`34/34` 步全过，28 个业务库 `business_db_sha256_mismatches = []`，`ams6991_0001` 彻底清除，ADMIN `CHECK SYSTEM` 零结构错误。
     - `aps_host` 代表性用例（`20261205-022136-aps-host-w1-t5-core`，`A12-attr-rule-set,D2-pohe-move,D2-polyhe-move,D10-zone-move-cable-posref`）：`25/25` 步全过（`250132: 138 -> 151`），`PORTABLE-RESIDUE-COUNT 0`。

10. **PR-12 Wave 1 Slice 3（`w1-t3-core` 23 例 + `w1-t3-uda` 3 例 = 26 例，Wave 1 `50/50` 闭环，已证）**：
    - **运行器与静态契约扩展**：`Invoke-SuiteMacro.ps1`、`SuitePortable.ps1`、`pml_increment_contract/src/lib.rs` 与 `tests/pml_increment_contract.rs` 新增 `RUN_PREFIX_LOWER`（含 `-Var` 保留拦截）；支持单步 `multisave:`（`multi_save_legs`，白名单限 `window_two_saves_apply.mac`，`portable_contract.rs` 静态核对）；`Run-PortableIncrement.ps1` 支持 `setup` 数组去重顺序展开；`migrate_portable_batch2.py` 将 `ident/setup_t3.mac` deterministically 拆分为零目录零 UDA 的 `ident_setup_t3_core.mac`（修正 `EQ-NZ` 兄弟锚点及 `T3-S2` 相对 `POS {{SITE_ORIGIN}}\nBY N 2000`）与增量补丁 `ident_setup_t3_uda.mac`（映射 `:EQNA` -> `{{UDA_EQUI_NAME}}` 并剥离 `:WEIGHT`），将 `W3-save-nochange`、`A11-same-value` 纳入 `allow_noop_savework`，便携清单扩至 `98` 例 / `198` 份迁移宏（Wave 1 `50/50` 完成，总待迁非 Outlier 降至 `87` 例）。
    - **`6` 项离线门禁全绿**：`migrate_portable_batch2.py --check`（`199` 文件、`98` 用例，exit `0`）、`cargo test --manifest-path pml_increment_contract/Cargo.toml`（`17 + 6 = 23` passed）、`python -m unittest -v tests/python/test_portable_increment.py`（`Ran 15 tests`，`OK (skipped=1)`）、`Test-PortableRunner.ps1`（`102/102` passed）、`Test-PortableRvm.ps1`（`11/11` passed）、`Run-PortableIncrement -Target blank_host -Batch w1-t3-core -CheckOnly`（`95` 步通过）。
    - **三工程活体全过**：
      - `blank_host`：`w1-t3-uda -RunProbes`（`20261205-092132-pr12-blank-uda-skip-probes`）探测无 `uda_text` 并干净跳过 `3/3`（exit `0`）；全量 `w1-t3-core`（`20261205-092152-pr12-blank-t3-core`）`95/95` 步全过，`PORTABLE-RESIDUE-COUNT 0`。
      - `ams_ded` `/AIOSPT`：`pr12-ams-ded-t3`（`20261205-093057-pr12-ams-ded-t3`，含全部 `3` 例 UDA 与核心高风险 `W1-two-saves-one-session`、`A1-rename-case-only`、`S5-zone-resite`、`S1-copyof-unit`）`35/35` 步全过，28 个业务库 `business_db_sha256_mismatches = []`，`ams6991_0001` 彻底删除，ADMIN `CHECK SYSTEM` 输出 `Database has no structural errors`。
      - `aps_host`：`pr12-aps-host-t3`（`20261205-093730-pr12-aps-host-t3`，含全部 `3` 例 UDA 与 `W1-two-saves-one-session`、`A1-rename-case-only`、`S5-zone-resite`）`28/28` 步全过（`250132: 151 -> 166`，`+15`，`meta_same_value` 触发 `158 -> 158` 并由 `noop:` 干净放行），`PORTABLE-RESIDUE-COUNT 0`。

11. **PR-13 Wave 2 Slice 1（`w2-pipe-core` `10` 例管道自建用例，Wave 2 进度 `10/29`，已证）**：
    - **探针与能力扩充**：`probe_catalogue.mac` 升级为对具备 `TUBE` + `2` 枚不同 `ELBO` `SPCO` 的 `PIPE` SPEC 优先打分早停并输出 `CATA_ELBO_SPRE_2`；`SuitePortable.ps1` `Parse-PortableProbeLog` 新增 `pipe_elbo` 与 `pipe_elbo_swap` 能力；`portable_contract.rs` 补充 `allow_noop_savework` 与 `multi_save_legs` 互斥及成员隶属断言。
    - **零生产 `COPY` / 零硬编码 `refno` 自建迁移**：`migrate_portable_batch2.py` 移除主清单 `suite-manifest.json` 全部 `8` 条管道用例隔离（仅余 `2` 条双库 Wave 4），联合 `T5` `S6-bran-reorder`、`A8-qualified-spre-clear` 迁入 `batch: "w2-pipe-core"`；通过 `_build_portable_bran_lines` 与 `pipe_setup_w2_8000.mac`、`ida_gaps_setup_w2_p1.mac`、`ida_gaps_setup_w2_p3.mac` 彻底替换 `/C-OR-1R345-C`、`=13244/*` 与 `/ACP1000-Trough/*`；便携清单扩至 `108` 例 / `221` 份迁移宏，总待迁非 Outlier 降至 `77` 例。
    - **`6` 项离线门禁全绿**：`migrate_portable_batch2.py --check`（`222` 文件、`108` 用例，exit `0`）、`cargo test --manifest-path pml_increment_contract/Cargo.toml`（`17 + 6 = 23` passed）、`python -m unittest -v tests/python/test_portable_increment.py`（`Ran 15 tests`，`14 passed`，`1 skipped`）、`Test-PortableRunner.ps1`（`105/105` passed）、`Test-PortableRvm.ps1`（`11/11` passed）、`Run-PortableIncrement -Target blank_host -Batch w2-pipe-core -CheckOnly`（`10/10` SKIP）。
    - **三工程活体全过**：
      - `blank_host`：`pr13-blank-w2-skip`（`20261205-104732-pr13-blank-w2-skip-probes`）探针干净跳过全部 `10/10` 管道用例（exit `0`）。
      - `ams_ded` `/AIOSPT`：`pr13-ams-ded-w2-pipe-core`（`20261205-104821-pr13-ams-ded-w2-pipe-core`，全量 `10` 例）探得 `pipe_spec, pipe_elbo, pipe_elbo_swap` 并 `60/60` 步全过，28 个业务库 `business_db_sha256_mismatches = []`，`ams6991_0001` 彻底删除，ADMIN `CHECK SYSTEM` 输出 `Database has no structural errors`。
      - `aps_host`：`pr13-aps-host-w2-pipe-core`（`20261205-105810-pr13-aps-host-w2-pipe-core`，全量 `10` 例）探得 `pipe_spec, pipe_elbo, pipe_elbo_swap`（`/FIRE` SPEC + 2 枚 `ELBO` SPCO）并 `59/59` 步全过（`250132: 166 -> 195`，`+29`），`PORTABLE-RESIDUE-COUNT 0`。

12. **PR-14 Wave 2 Slice 2（`w2-t3-pipe` `14` 例 + `w2-t3-uda` `2` 例 + `w2-pipeconn` `3` 例 = `19` 例，Wave 2 `29/29` 全量闭环，已证）**：
    - **探针与能力扩充**：`probe_catalogue.mac` 新增同口径 `NOZZ`+`PIPE` 组合探测输出 `CATA_NOZZ_CATR` 与 `CATA_NOZZ_PSPE`；`probe_uda.mac` 新增 `UDA_BEND_NAME`（限定 `BEND`/`ALL`）、`UDA_ZONE_NAME` 与 `UDA_ZONE_NAME_2` 并增加 `ULEN` 门限与非 `TEXT` 回退隔离；`SuitePortable.ps1` `Parse-PortableProbeLog` 注册 `pipe_nozz_conn`、`uda_bend_text`、`uda_zone_text`、`uda_zone_text_2`。
    - **迁移范围**：`migrate_portable_batch2.py` 迁入 `T3-ident`/`T3-ident2`/`T3-meta`/`T3-refs`/`T3-window` 全部 `16` 条管道与 UDA 成员/区域用例及 `T1-pipeconn` 全部 `3` 条自建管口连接用例（`ident_setup_t3_pipe.mac`、`pipeconn_setup_t1_8000.mac`、`W1-create-delete-unit` 纳入 `allow_noop_savework`），便携清单扩至 `127` 例 / `260` 份迁移宏（Wave 1 `50/50` + Wave 2 `29/29`，累计 `79 / 137`），总待迁非 Outlier 降至 `58` 例。
    - **`6` 项离线门禁全绿**：`migrate_portable_batch2.py --check`（`261` 文件、`127` 用例，exit `0`）、`cargo test --manifest-path pml_increment_contract/Cargo.toml`（`17 + 6 = 23` passed）、`python -m unittest -v tests/python/test_portable_increment.py`（`Ran 15 tests`，`14 passed`，`1 skipped`）、`Test-PortableRunner.ps1`（`108/108` passed）、`Test-PortableRvm.ps1`（`11/11` passed）、`Run-PortableIncrement -Who T1 -Label check-pr14 -Target blank_host -Batch w2-t3-pipe,w2-t3-uda,w2-pipeconn -CheckOnly`（`19/19` SKIP，exit `0`）。
    - **三工程活体全过**：
      - `blank_host`：`pr14-blank-w2-s2-r2`（`20261205-113844-pr14-blank-w2-s2-r2-probes`）探针返回零目录零 UDA，干净跳过全部 `19/19` 用例（exit `0`）。
      - `ams_ded` `/AIOSPT`：`pr14-ams-ded-w2-s2`（`20261205-111533-pr14-ams-ded-w2-s2`，`13` 例 `83/83` 全过）与 `probe_uda.mac` 最终修订复测 `pr14-ams-ded-w2-uda-r2`（`20261205-113959-pr14-ams-ded-w2-uda-r2`，`A10-uda-member,A10-uda-zone-reset` `19/19` 全过，探得 `:SCRoomNo` / `:CNPEdivco` / `:G_ICS`），28 个业务库 `business_db_sha256_mismatches = []`，`ams6991_0001` 彻底删除，ADMIN `CHECK SYSTEM` 输出 `Database has no structural errors`。
      - `aps_host`：`pr14-aps-host-w2-s2-r2`（`20261205-114322-pr14-aps-host-w2-s2-r2`，`11` 例代表集）探得 `/FIRE` + `/DEZFBR0DD` + `:MDSComment` + `:FABTARGET` + `:FABSOURCE` 并 `76/76` 步全过（`250132` 清理复跑后收口于 `261`，累计 `+123 / 500`），`PORTABLE-RESIDUE-COUNT 0`。

13. **PR-15 Wave 3 Slice 1（Wave 3 探针扩充 + `w3-cable` `2` 例 + `w3-support` `16` 例 = `18` 例，Wave 3 进度 `18/51`，已证）**：
    - **探针与运行时扩充**：`probe_catalogue.mac` 新增 `CATA_HSTU_2`（`pipe_hstu_swap`）与 `CATA_TEE_SPRE`（`pipe_tee`）；新增只读探针 `probe_stru.mac`、`probe_supp.mac` 与 `probe_cable.mac`（零 `!!CE =`、零 `SAVEWORK`、成对哨兵），分别输出 `CATA_STRU_*`（严格分离 `SBFI` 与通用 `FITT`）、`CATA_SUPP_*`（优先 `ANCI`/`SUPP`/`HGR`）与 `CATA_CABLE_SPEC`/`CATA_CWAY_SPEC`（仅筛选电缆/桥架 SPEC，`6–8s` 完成）；`SuitePortable.ps1` 与 `Run-PortableIncrement.ps1` 按选定用例所需能力按需加载探针并强制开启 `-RequireStru`/`-RequireSupp`/`-RequireCable` 失败关闭校验。
    - **自建零生产迁移**：`migrate_portable_batch2.py` 生成自建 `cable_setup_w3.mac`（`CWAY`/`CWBRAN`/`RTFEAT`/`RNODE`/`CABLE`/`EXTGEO`）与 `support_setup_w3.mac`（`PIPE`/`TEE` + `SUPPO`/`SUPC`/`ANCI`/`TRUNNI`/`PLAT`/`SCTN`），迁入全部 `2` 例 `w3-cable` 与 `16` 例单库 `w3-support`（含 `D11-compre-target-deleted`/`S4-compre-target-recreated` 4 腿链与 `C3-compre-bulk`/`S2-bulk-copy-only` 自建压舱复制到 `{{RUN_PREFIX}}-W3-SUPP-BULK`），便携清单扩至 `145` 例 / `298` 份迁移宏（Wave 1 `50/50` + Wave 2 `29/29` + Wave 3 `18/51`，累计 `97 / 137`），总待迁非 Outlier 降至 `40` 例。
    - **`6` 项离线门禁全绿**：`migrate_portable_batch2.py --check`（`299` 文件、`145` 用例，exit `0`）、`cargo test --manifest-path pml_increment_contract/Cargo.toml`（`17 + 6 = 23` passed）、`python -m unittest -v tests/python/test_portable_increment.py`（`Ran 15 tests`，`14 passed`，`1 skipped`）、`Test-PortableRunner.ps1`（`120/120` passed）、`Test-PortableRvm.ps1`（`11/11` passed）、`Run-PortableIncrement -Who T1 -Label check-pr15-r3 -Target blank_host -Batch w3-cable,w3-support -CheckOnly`（`18/18` SKIP，exit `0`）。
    - **三工程活体全过**：
      - `blank_host`：`pr15-blank-w3-s1-r2`（`20261205-124208-pr15-blank-w3-s1-r2-probes`）触发 `5/5` 探针，零能力干净跳过全部 `18/18` 用例（exit `0`）。
      - `ams_ded` `/AIOSPT`：`pr15-ams-ded-w3-s1`（`20261205-121228-pr15-ams-ded-w3-s1`，`17` 组唯一链路 `80/80` 全过）与大窗/T1-S7 修复复测 `pr15-ams-ded-w3-s1-r2`（`20261205-124459-pr15-ams-ded-w3-s1-r2`，`22/22` 全过），28 个业务库 `business_db_sha256_mismatches = []`，`ams6991_0001` 彻底删除，ADMIN `CHECK SYSTEM` 输出 `Database has no structural errors`。
      - `aps_host`：`pr15-aps-host-w3-s1`（`20261205-122804-pr15-aps-host-w3-s1`，`13` 例 `63/63`）与复测 `pr15-aps-host-w3-s1-r2`（`20261205-124930-pr15-aps-host-w3-s1-r2`，含 400×`EQUI/BOX` 超预算压舱与 `POS {{SITE_ORIGIN}}`，`21/21` 全过，`250132` 收口于 `304`，累计 `+166 / 500`），`PORTABLE-RESIDUE-COUNT 0`。

14. **PR-16 Wave 3 Slice 2（`w3-pjoi` `9` 例 + `w3-t5-stru` `4` 例 + `w3-t5-cmpf` `4` 例 = `17` 例，Wave 3 进度 `35/51`，已证）**：
    - **探针、目录细分与命名/报错门禁加固**：`probe_stru.mac` 剔除非 `FIXI` 建筑词条并将 `JOIN` 细分至 `CATA_STRU_JOIN_{SPRE,SPRE_2,CUT_SPRE}`、`CATA_STRU_PJOI_{SPRE,SPRE_2,CUT_SPRE}` 与 `CATA_STRU_PJOI_FREE_SPRE`（共增注册 `stru_joint_cut`、`stru_pjoi`、`stru_pjoi_swap`、`stru_pjoi_cut`、`stru_pjoi_free`）；`Invoke-SuiteMacro` 新增 `>50` 字符 `[name_too_long]` 静态拦截与 `Catalogue error` 行捕获；新增 `tools/verify_portable_run_semantics.py` 逐例核验二进制 RVM `CNTB`+`PRIM` 增量语义、`[EW]/[NS]/[UD]` 偏移、`Cutlength` 与还原净度。
    - **自建零生产迁移与几何修复**：`migrate_portable_batch2.py` 生成自建 `joint_setup_w3_pjoi.mac`、`joint_setup_w3_pjoi_free.mac`、`joint_setup_w3_pjoi_aps_cut.mac`、`ida_gaps_setup_w3_p1.mac`、`ida_gaps_setup_w3_p1_cut.mac` 与 `ida_gaps_setup_w3_p2.mac`（`GWALL ORI Y IS N AND Z IS U`、`HEIG 3600`、纵梁 `YDIR N`、短命名 `<=50` 字符、注释脱敏并迁入 `w3-pjoi` `9`、`w3-t5-stru` `4`、`w3-t5-cmpf` `4`，便携清单扩至 `162` 例 / `338` 份迁移运行宏，累计 `114 / 137`）。
    - **`6` 项离线门禁全绿**：`migrate_portable_batch2.py --check`（exit `0`）、`cargo test --manifest-path pml_increment_contract/Cargo.toml`（`17 + 6 = 23` passed）、`python -m unittest -v tests/python/test_portable_increment.py`（exit `0`）、`Test-PortableRunner.ps1`（`128/128` passed）、`Test-PortableRvm.ps1`（`11/11` passed）、`Run-PortableIncrement -Who T1 -Label check-pr16 -Target blank_host -Batch w3-pjoi,w3-t5-stru,w3-t5-cmpf -CheckOnly`（`17/17` SKIP，exit `0`）。
    - **三工程活体全过（含 RVM 语义核验）**：
      - `blank_host`：`pr16-blank-r3-probes`（`20261205-143827-pr16-blank-r3-probes`）探针干净跳过全部 `17/17` 用例（exit `0`，`101: 2 -> 2`）。
      - `ams_ded` `/AIOSPT`：`pr16-ams-ded-w3-s2-r5`（`20261205-144724-pr16-ams-ded-w3-s2-r5`，全量 `17` 例 `83/83` 步全过），`verify_portable_run_semantics.py` 证 `17/17` 语义 PASS 与 `restore_clean: true`，28 个业务库 `business_db_sha256_mismatches = []`，`ams6991_0001` 彻底删除，ADMIN `CHECK SYSTEM`（`20261205-150244-pr16-ams-check-system`）输出 `Database has no structural errors`。
      - `aps_host`：`pr16-aps-host-w3-s2-r3`（`20261205-150634-pr16-aps-host-w3-s2-r3`，`16` 可测例 PASS + `1` 例 `D5-ctl-pjoi-free` 干净 SKIP，`77/77` 步全过，`verify_portable_run_semantics.py` 证 `16/16` 语义 PASS，`250132: 340 -> 381`，累计 `+243 / 500`），`PORTABLE-RESIDUE-COUNT 0`。

15. **PR-17 Wave 3 Slice 3（`w3-joint2` `16` 例，Wave 3 `51/51` 全量闭环，已证）**：
    - **探针、目录细分与 RVM 语义核验加固**：`probe_stru.mac` 对 `JOIN` 新增 `LEVE[1] LE 5 AND LEVE[2] GE 1`、`GM GE 2 AND NGM GT 0` 及异类目 `CATREF.OWNER` 筛选（`AMS`/`APS` 同用 `/J1S2-PLH-PFI-PFI-001` vs `_VAR` 等真实双体+切割件），新增 `CATA_STRU_FIXI_END_SPRE` / `_2`（`NOT !ptFHasOsec` + 异 `GMREF`/`CATREF.OWNER`，注册 `stru_fixing_end`、`stru_fixing_end_swap`）与纯 `DESP` `NSCY` 只切 `PJOI` 探针 `CATA_STRU_PJOI_LOOSE_SPRE`（`GM==0, NGM>0` 且拒斥 `OPAR`/`APAR`/`LOHE`/`RPRO`，注册 `stru_pjoi_loose`，在 AMS 与 APS 上均精准选得 `/MDS_Joint-for-FT55`）；`Get-E3dDbContentSha256` 经二进制实证将页 0 掩码扩至 `380..387`（打开计数 `380..383` + `EXPUNGE` 纪元 `384..387`）；`verify_portable_run_semantics.py` 补充多腿逐腿 `vs_prev` 非零校验、`J2-LJ-FR1-SC3` 切割几何断言与 `PN5-PJ1` 退化断言（`>=1 -> 0` 图元）。
    - **自建零生产迁移与参数化**：`migrate_portable_batch2.py` 生成五子树自建基线 `joint_setup_w3_joint2.mac` 及独立切割关节叠加 `joint_setup_w3_joint2_loose.mac`（仅由 `D5-loosejoint-{desp,mixed,pnod}` 挂载，`DESP 200 200`；`loosejoint_become_apply` 切 `/MDS_Joint-for-FT55` 时同步设 `DESP 200 200`，`restore` 补回 `CUTB 0` 与 `DESP 20 10 270 280 0 0`；`D5-fixing-endatu` 归入 `ATTR_ONLY_ORACLE_IDS`），迁入全部 `16` 例 `w3-joint2`，便携清单扩至 `178` 例 / `372` 份迁移运行宏（Wave 1 `50/50` + Wave 2 `29/29` + Wave 3 `51/51`，累计 `130 / 137`，仅剩第 `4` 波双库 `7` 例）。
    - **`7` 项离线门禁全绿**：`migrate_portable_batch2.py --check`（`373` 文件、`178` 用例，exit `0`）、`cargo test --manifest-path pml_increment_contract/Cargo.toml`（`17 + 6 = 23` passed）、`python -m pytest tests/python/test_portable_increment.py tests/python/test_increment_budget.py`（`31 passed, 1 skipped`）、`Test-PortableRunner.ps1`（`131/131` passed）、`Test-PortableRvm.ps1`（`11/11` passed）、`Test-SuiteProcessTree.ps1`（`7/7` passed）、`Run-PortableIncrement -Who codex -Label check-pr17-r5 -Target blank_host -Batch w3-joint2 -CheckOnly`（`16/16` SKIP，exit `0`）。
    - **三工程活体全过（含 `16/16` 二进制 RVM 语义核验）**：
      - `blank_host`：`20261205-181500-pr17-r5-probes` 探针干净跳过全部 `16/16` 用例（exit `0`，`101: 2 -> 2`）。
      - `ams_ded` `/AIOSPT`：`20261205-181524-pr17-r5-probes` + `20261205-181830-pr17-r5`（`73/73` 步全过，`business_db_sha256_mismatches = []`，`verify_portable_run_semantics.py` 证 `16/16` PASS 与 `restore_clean: true`，`73-teardown_dedicated_admin.log` `CHECK SYSTEM` `Database has no structural errors`，`ams6991_0001` 彻底删除）。
      - `aps_host`：`20261205-182922-pr17-r5-probes` + `20261205-183039-pr17-r5`（`72/72` 步全过，`verify_portable_run_semantics.py` 证 `16/16` PASS 与 `restore_clean: true`，`250132: 417 -> 454`，累计 `+316 / 500`），`PORTABLE-RESIDUE-COUNT 0`。
16. **PR-18 Wave 4（`w4-dual-db` `7` 例，全部 `137/137` 非 Outlier 用例闭环，已证）**：
    - **双专用库隔离生命周期与符号路由**：`SuitePortable.ps1`、`Invoke-SuiteMacro.ps1`、`Run-PortableIncrement.ps1` 与 `pml_increment_contract` 扩充 `dedicated_secondary` 校验、`dual_db` 能力与 `@primary`/`@secondary`/`@both` 符号路由（单库目标禁用且禁止 `-Var` 覆盖 `*_2` 受控变量），新增 `init_dedicated_admin_dual.mac`、`probe_world_dual.mac`、`init_dedicated_design_dual.mac`、`teardown_dedicated_design_dual.mac` 与 `teardown_dedicated_admin_dual.mac`，`Get-BusinessDbFileHashes` 同步排除主/次双专用库并校验 28 业务库零篡改；修复 `Invoke-SuiteMacro.ps1` 单元素 `dbs` 序列化为 JSON 数组 `["6991"]`。
    - **自建零生产迁移与跨库语义校验**：`migrate_portable_batch2.py` 生成双库自建基线 `w4_dual_db_setup_base.mac@both` 与 `w4_dual_db_setup_supp.mac@both`（`W4-SP-B1`/`B2` `PSPE`/`HDIR E`/`TDIR W`/`HCON OPEN`/`TCON OPEN`/动态 bore 与直通管段），迁入全部 `7` 例双库交叉用例（`F03-cross-db-copy`、`H03-companion-move`、`D8-room-panel-xdb`、`D8-room-rename-xdb`、`W9-two-db-one-save`、`C3-compre-hstu-xdb`、`D11-compre-both-libs`），便携清单扩至 `185` 例 / `388` 份迁移宏（Wave 1 `50/50` + Wave 2 `29/29` + Wave 3 `51/51` + Wave 4 `7/7` = `137/137` 非 Outlier 全清）；`verify_portable_run_semantics.py` 支持多根 `export_root` 聚合、`C3-compre-hstu-xdb` 主库单写入 + 副库 `6992` `apply/restore` 零会话推进 + `CompReference` 断言与 `D11-compre-both-libs` 双库会话推进校验。
    - **`8` 项离线门禁全绿**：`migrate_portable_batch2.py --check`（`389` 文件、`185` 用例，exit `0`）、`cargo test --manifest-path pml_increment_contract/Cargo.toml`（`17 + 7 = 24` passed）、`pytest tests/python/test_portable_increment.py tests/python/test_increment_budget.py`（`32 passed, 1 skipped`）、`Test-PortableRunner.ps1`（`151/151` passed）、`Test-PortableRvm.ps1`（`11/11` passed）、`Test-SuiteProcessTree.ps1`（`7/7` passed）、`Run-PortableIncrement -CheckOnly`（`blank_host` `7/7` SKIP；`ams_ded` `38` 步渲染全过）。
    - **三工程活体全过（含 `7/7` 双库 RVM 语义核验）**：
      - `blank_host`：`20261205-185255-pr18-blank-probes` 探针 `3/3`（`101: 2 -> 2`）干净跳过全部 `7/7` 用例（exit `0`）。
      - `aps_host`：`20261205-185322-pr18-aps-probes` 只读探针 `3/3`（`250132: 454 -> 454`，累计仍为 `+316 / 500`）干净跳过全部 `7/7` 用例（exit `0`）。
      - `ams_ded` `/AIOSPT`：`20261205-192816-pr18-ams-r3-probes`（`3/3` 探针，`probe_supp` `27s`）+ `20261205-192946-pr18-ams-r3`（双库 `6991 + 6992`，`53/53` 步全过，`business_db_sha256_mismatches = []`，`verify_portable_run_semantics.py` 证 `7/7` PASS、`failures = []` 与全员 `restore_clean = true`，`C3` 副库 `6992` `21 -> 21` / `22 -> 22` 零推进且 `W4-SP-B1` RVM 变更、`D11` 双库同推，ADMIN `CHECK SYSTEM` `Database has no structural errors`，`ams6991_0001` 与 `ams6992_0001` 彻底删除）。

### 6.2 仍待后续阶段按需扩充项

1. **Q-A3 多图元/旋转往返噪声基线（排入 M1 扩充）**：在多图元根与 `xform/rot_u`、`geom/cyli_size` 往返上实测 3 次独立会话导出，用 `compare_pairs.py --pair` 定最终 AABB 容差。
2. **347 项未测 `must_cover` 属性 + 8 项高风险属性活体探针（排入 PR-5 扩充）**：分别运行 `probe_attrs.mac` 与逐条隔离的 `probe_attrs_risky.mac`。
3. **生成侧对空设备与 `NBOX` 是否写 `inst_relate`（PR-10 已闭环）**：已在 `PortableBlank` DB `101` + `aios-database 0.1.60` + `surreal` 实查坐实二者均不写独立 `inst_relate`，并固化至 `scripts/e3d/increment_suite/portable/oracle-rules.json`（强制 `e3d_q_attrs`、`surreal_pe_row`、`surreal_noun_row` 与宿主 `booled` 复核，禁止 blanket-ignore）。
4. **第 `4` 波迁移（已闭环：`137/137` 非 Outlier 全量清零）**：Wave 1 `50/50`、Wave 2 `29/29`、Wave 3 `51/51`、Wave 4 `7/7` 已在 PR-18 全部迁入便携清单（共 `185` 例 / `388` 份迁移宏）并在双库隔离模式实测全绿（见第 6.1 节第 16 条）。

---

## 7. 风险与缓解（按实证更新）

| 风险 | 实证依据 | 缓解措施 |
|---|---|---|
| **宿主库永久残留会话记录** | E3D 库文件只追加不回退 | 报告明示新增会话数；每个目标首次启用宿主库须显式确认；支持 ADMIN 的项目优先用专用库模式 |
| **非法 `Q` 查询触发 E3D `0xC0000005` 崩溃丢日志** | `capture_root.mac:3`、`README.md:703,715` | 高风险 8 项已拆至 `probe_attrs_risky.mac` 逐条隔离；主白名单仅收实测通过项；只读宏带 `ONERROR CONTINUE`，写步不带 |
| **直读 `.db` 掩盖 SurrealDB 增量漏写** | `backend-attr-source` 实测 `dbnum=7352` 文件 60 vs 库 57 | `rocksdb`/`ingest` 模式下强制叠加 SurrealDB 主键点查（`pe` + `<NOUN>`） |
| **可提交内存不足触发入口拦截** | 实测系统可用提交内存 `9.12 GB < 14 GB` | 本机运行传 `-MinCommitGB 8`；并行度严锁 1 个 E3D 会话 |
| **M16 房间归属变更盲区** | `mutation-survey` 证漏算 `room_relate` 不影响 RVM 与 E3D `Q` 属性 | 见第 8 节偏好决策 #7，由用户决定是否为房间用例保留后端房间边对拍 |
| **硬编码会话步数导致假红或漏窗** | `e3d-physics` 实测 AMS 写 `{1:60, 2:587, 3:3}` | 全部按实测 `[sesno_before, sesno_after]` 推进 |

---

## 8. 需用户拍板的偏好项（实验无法决定）

以下 7 项属于产品口径、环境归属与运维策略，请拍板后即按 PR-1 起步：

1. **专用测试库的身份（team、库名、DBNO、所属 MDB）**
   - 选项 A（推荐）：全部写在本机配置（`-LocalConfig` / `INCR_SUITE_LOCAL_CONFIG`）的目标条目里，不入仓；强制显式指定未占用 `DBNO`（如 9900–9909 测试段）与前缀 team/db 名（如 `AIOSPT/PTDESI1`、`AIOSPT/PTDESI2`），加入目标常用 MDB（如 `/ALL`）。利：跨项目不冲突、不泄项目细节；弊：换机器需配一次目标条目。
   - 选项 B：在仓库定固定默认名与 `DBNO`。利：零配置；弊：极易与外部项目既有 `DBNO` 撞号。
2. **哪些真实项目允许用宿主库模式，以及可接受的会话残留上限**
   - 选项 A（推荐）：仅限无 ADMIN 权限的测试/预发项目启用宿主库模式，并在配置设单库累计会话告警阈值（如每次运行记录增量、超过 500 窗提示切换专用库或刷新库副本）；正式生产库严禁宿主库模式。
   - 选项 B：允许任意非生产项目无上限使用宿主库模式。利：省去管理；弊：库文件持续膨胀且无法回退。
3. **「增量算到 T == T 时刻全量生成」是否并入便携套件门禁**
   - 选项 A（推荐）：在 M3（PR-6/PR-7）将「增量 vs 全量」作为**离线 L2 回放门禁**与 E3D 判据并列（复用现有 `increment_replay` 整库重建对拍，不拖慢活体 E3D 运行）。利：严格区分「生成对」与「增量对」；弊：多一份回放耗时。
   - 选项 B：便携活体套件只认 E3D RVM + 属性，不把「增量 == 全量」放进门禁。利：模型最简；弊：无法单独证明增量状态与全量等价。
4. **M4 验收目标项目清单（空白模板工程之外）**
   - 选项 A（推荐）：空白模板工程 + **AMS**（有管道/设备/房间目录，双模式）+ **APS**（支吊架/结构/管件，不同会话步数）。利：三类特征全覆盖且本机已有环境；弊：需同时维护三套目标配置。
   - 选项 B：仅空白模板工程 + AMS。利：交付最快；弊：缺少非 AMS 真实项目实证。
5. **运行目录（`output/` 下 RVM、快照、rocksdb）的保留策略**
   - 选项 A（推荐）：按目标保留最近 **N=5 次**成功运行 + 最近 **10 次**失败运行，超限自动清理 rocksdb 与 `.rvm` 大文件（仅留 JSON 报告与摘要）。利：防 D 盘再次告急且保留排障现场；弊：需在运行器加 1 个清理步。
   - 选项 B：全部手工清理。利：零脚本改动；弊：单次全量含 rocksdb 占用大，易撑爆磁盘。
6. **私有副本老路径（`-Copy` 与 `.private-copy.json`）的退役时机**
   - 选项 A（推荐）：按批次渐进退役。M3 迁完自建批次后将 `-Copy` 标为废弃警告，M4 全部非 Outlier 用例在双项目与空白模板工程跑绿后彻底删除 `-Copy` 分支。利：迁移期可与旧基线对照；弊：过渡期维护两条参数路径。
   - 选项 B：M1 跑通后立即撤除 `-Copy`。利：代码最干净；弊：Batch 2–5 迁完前失去旧回归能力。
7. **房间类用例的 M16 盲区处理（本轮新发现）**
   - 选项 A（推荐）：房间类用例（`room-structure`、`G01`–`G04`）在 RVM + 属性之外，保留第三条轻量补充判据，即增量 `room_relate` 与 `POST /api/v1/rooms/rebuild` 逐边对拍（或将后端计算的房间归属作为扩展比对字段）。利：封堵 M16（100% 击杀漏算房间边）；弊：对房间用例引入一条非 E3D 真值判据。
   - 选项 B：严守「只认 E3D RVM 和 E3D `Q` 属性」，将 M16 显式记录为便携套件已知盲区，交由 L1/L2 离线房间回归兜底。利：黑盒口径最纯粹；弊：活体房间用例无法抓出后端漏算 `room_relate`。

---

## 9. 不在本计划内

- L2 回放接入远程 CI 与性能预算门。
- PML 无法触发的变更类型（设计文档覆盖矩阵 c 类 32 条）。
- Paragon CATA 库写入用例（`Outlier` 2 例：`C1-cata-scom-param`、`C4-nondesi-cata-meta`）的跨项目迁移。
- 页面验收轨道（`web/`）迁移，待 M2 稳定后另立计划。
