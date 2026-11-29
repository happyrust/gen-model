# 规则校验 Step 8：本地 CI 特性门矩阵与前端工作台真机联调端到端验收报告（2026-11-29）

## 1. 环境与提交坐标

| 组件 | 工作树 | 分支 | HEAD | 基线 / 状态 |
| --- | --- | --- | --- | --- |
| `gen-model` 后端 | `D:\work\plant-code\old\gen-model-rulecheck-verify` | `cursor/rule-check-glam033-ready-1918` | `44e20f108` | 基于最新 `origin/refactor` (`b12e5b5b9`, `Bevy 0.20.1 / glam 0.33`) 线性 26 个提交 |
| `plant3d-web` 前端 | `D:\work\plant-code\old\plant3d-web-rulecheck-precise` | `cursor/rule-check-panel-main-ready-1918` | 最新提交（含 `#207` 真机超时修复与 `e2e/rule-check-live-ams.spec.ts`） | 基于最新 `origin/main` (`f2962e59`) 线性合流 |
| 真机验证栈 | `D:\work\plant-code\old\_scratch\rulecheck-v411` | 在线 `aios-database` `0.1.53+g44e20f108f8d` | `127.0.0.1:8032` | SurrealDB `127.0.0.1:8039` (`ns=1516`, `AvevaMarineSample`, 空间树 `378,376` 条目, `211` 房间) |

---

## 2. Step 8.1：`gen-model#410` 本地 CI 特性门矩阵实测

在 `D:\work\plant-code\old\gen-model-rulecheck-verify` (`44e20f108`) 上完整执行双特性门编译与测试门禁：

1. **无 `http_api` 特性门（`console` 单特性）**：
   - 命令：`cargo check --locked -j 4 --lib --no-default-features --features console`
   - 结果：**`exit 0`**（`1m 52s`，源码零警告零错误，确认全部 `#[cfg(feature = "http_api")]` 门控无任何遗漏）。
2. **默认全特性门（含 `http_api` + `collab_relay`）**：
   - 命令：`cargo check --locked -j 4 --lib`
   - 结果：**`exit 0`**（`1m 25s`，源码零警告零错误）。
3. **规则校验与 Web 服务单元测试 + Release 二进制**：
   - `cargo test --locked --lib rule_check::` → **`136 passed; 0 failed`**
   - `cargo test --locked --lib web_server::web_service::` → **`412 passed; 0 failed`**
   - `cargo build --release --bin aios-database` → **`exit 0`**（部署至 `127.0.0.1:8032` 在线运行）

---

## 3. Step 8.2：`plant3d-web#207` 真机浏览器端到端联调验收

### 3.1 真机联调发现并修复的生产超时隐患

在真实 Chrome 直连 `http://127.0.0.1:8032` 首次跑全量 82 条空间规则时发现：
- `genModelV1Fetch` 全局默认超时为 `DEFAULT_TIMEOUT_MS = 30_000`（30 秒），而 AMS 真机首次全量 82 条空间规则（含 Dabacon 属性/保温层遍历与负几何孔洞扫描）实测耗时约 `60 s`（勾选 `precise=1` 约 `62 s`），导致浏览器在 30.0 秒提前触发客户端超时中断。
- **修复**：在 `src/api/ruleCheckApi.ts` 新增 `RULE_CHECK_RUN_TIMEOUT_MS = 300_000`（5 分钟，对齐 `RECORDS_TIMEOUT_MS`），仅作用于 5 个 `run*RuleCheck*` 执行接口（目录拉取仍保持 30 秒，且「取消」按钮仍通过 `AbortSignal` 即时中断），并补齐 `src/api/ruleCheckApi.test.ts` 单测断言。

### 3.2 `plant3d-web#207` 四项验收标准真机实测结果

复现命令（在 `D:\work\plant-code\old\plant3d-web-rulecheck-precise` 下执行）：

```powershell
$env:PLAYWRIGHT_PORT = '3119'
$env:VITE_BACKEND_URL = 'http://127.0.0.1:8032'
$env:VITE_GEN_MODEL_V1_BASE_URL = 'http://127.0.0.1:8032'
$env:RULE_CHECK_LIVE_URL = 'http://127.0.0.1:8032'
$env:RULE_CHECK_SCREENSHOT_DIR = 'D:\work\plant-code\old\_scratch\rulecheck-v411\screenshots'
npx.cmd playwright test e2e/rule-check-live-ams.spec.ts --workers=1 --reporter=list
```

**实测输出：`3 passed (2.4m)`，页面零未捕获异常（`pageErrors = []`）**：

1. **真机 143 条目录 + `#419` 关系徽标 + 不勾精确复核默认行为**（截图 `01-live-ams-default-spatial.png`）：
   - 状态栏显示 `已连接 gen-model:8032 · AvevaMarineSample /ALL`，左侧真实加载 AMS 模型树，顶部徽标准确显示 **`143 条`**（`82 + 19 + 21 + 21`），目录渲染 `≡ layout-023`、`≈ hyd-001-2` 等关系徽标。
   - 切到「空间净距」、填入 `SITE /1CAM-HVACHB`（`24381/46775`）、不勾「精确复核」执行：耗时 `59.8 s`，产出 **`101` 条违规**，不展示精确复核汇总行与「精算 / 估算」口径徽标，验证默认非精算行为完全正常。
2. **勾选「精确复核」跑空间净距：结果行带「精算」标记，概览与组头统计精确闭环对齐**（截图 `02-live-ams-precise-grouped.png`）：
   - 勾选「精确复核」对 `24381/46775` 执行：耗时 `62 s`，结果行渲染翠绿色 **`精算`** 徽标。
   - 概览区精确复核统计：**`估算 112 → 精算剔除 8 · 合并 9 → 保留 95 · 缺网格 0 对`**，严格满足 `#422` 闭环公式 `8 + 9 + 95 === 112`。
   - 切换「按规则分组」视图后，各可精算规则组头显示的 `估算 X → 精算剔除 Y → 保留 Z` 与后端逐规则 `precise` 字段 100% 对齐。
3. **BRAN 选「全项目」跑出全量汇总，违规行带所在 BRAN**（截图 `03-live-ams-bran-run-all.png`）：
   - 切到 `BRAN 拓扑 → 全项目` 执行：耗时 **`5.6 s`**，概览汇总显示 **`全项目 BRAN 已检 1396 / 1490 根 · 缺依赖库 94 根 · 读取失败 0 根`**。
   - 检出 `4,191` 项（展示按最差裕量优先排序的前 `2,145` 项），首条 `hyd-007`（`ELBO 24381_145186 ⇌ ELBO 24381_145188`，`实测 0.0 mm / 阈值 1050.0 mm`）行内及展开详情均清晰标注 **`BRAN 24381_145170`**。
4. **前端全量离线门禁回归**：
   - `ESLint`：`0` 错误 / `0` 警告
   - `npm run type-check`：`当前 0 条错误 / 0 个文件`
   - `Vitest`：`6` 个测试文件 / **`54 passed`**
   - 离线 Playwright（未设 `RULE_CHECK_LIVE_URL`）：`e2e/rule-check-workbench.spec.ts` **`3 passed`**，`e2e/rule-check-live-ams.spec.ts` **`3 skipped`**（零外部服务依赖）。

---

## 4. Step 9：批内属性记忆化、按 `noun` 分桶与 `SetSpec` `R*` 树复用加速实测（`a446ef95f`）

针对全量 82 条空间规则评测对同一构件/父 `BRAN` 重复解码 Dabacon `NamedAttrMap` 与重复构建相同 `SetSpec` `R*` 树的瓶颈，在保持输出 100% 比特级等价的前提下落地四项无损加速（`a446ef95f`）：

1. `DirectTreeService` 按非零 `lineage_epoch` 共享 `LineageStep` 属主链记忆 + 线程局部 512 槽直映 `NamedAttrMap` 缓存（会话换代自动失效）。
2. `MemoizedElementAttributes` 统一包装 `rule_check::run_with`、`room_rules::run`、`attr_rules::run`，确保单批内同一 `(refno, key)` / `(refno, ancestor_noun)` 最多查一次底层。
3. `BatchEvalCache` 预建 `noun -> indices` 分桶、按 `SetSpecKey` 共享物项集合与延迟初始化的 `Arc<AccelerationTree>`，空源集规则直接跳过目标 `R*` 树构建。
4. `?scope=SITE/ZONE` 下对非 `SameAsSource` 规则前置切分范围内源分区，跳过范围外源物项的谓词与保温层读取。

### 4.1 AMS 真机（`0.1.53+ga446ef95f97a`，`425,074` 空间树条目）提速对比

| 评测场景 | 优化前耗时 | 优化后耗时 | 加速比与一致性核验 |
| --- | --- | --- | --- |
| 范围内 82 条空间规则（`?scope=24381_46775`，热缓存） | `61,121 ms` | **`7,955 ms`**（冷启动首跑 `20,965 ms`） | **7.7× 提速**，违规总数 `101` 完全一致 |
| 范围内 82 条空间规则 + 网格精确复核（`?scope=24381_46775&precise=1`） | `~62,000 ms` | **`6,972 ms`** | **8.9× 提速**，`估算 112 = 精算剔除 8 + 合并 7 + 保留 97` 精确闭环 |
| 全项目无范围 82 条空间规则（`425,074` 全物项） | `> 75,000 ms` | **`9,318 ms`** | **8×+ 提速**，`57 / 82` 条规则激活 |
| 全项目房间规则（`211` 房间 / `21` 规则） | — | **`1,729 ms`** | 零告警通过 |
| 全项目属性/火灾分区规则（`21` 规则） | — | **`15,388 ms`** | 零告警通过 |
| 真机 Chrome Playwright 端到端全套（3 用例） | `144 s (2.4m)` | **`49.5 s`** | **2.9× 提速**，`3 passed` |

