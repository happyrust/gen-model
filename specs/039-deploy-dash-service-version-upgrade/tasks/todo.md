# Task Breakdown: 部署面板服务表「版本」列规范化展示与行内升级图标完善

**Spec**: `specs/039-deploy-dash-service-version-upgrade/spec.md`  
**Plan**: `specs/039-deploy-dash-service-version-upgrade/tasks/plan.md`  

---

## Tasks

- [x] **T001 — 并发改动预检**：检查 `tools/deploy-dash` 当前工作区未提交修改（`c3-actions.js`、`upgrade_http.rs`），确保后续打包与编译与之完全兼容。
  - **验收标准**：清晰掌握工作区并发 diff，不丢失、不回退任何已有改动。

- [x] **T002 — 新增升级图标与版本列样式**：在 `tools/deploy-dash/web/build/b-body.html` 增加 `#i-upgrade` SVG `<symbol>`，在 `tools/deploy-dash/web/build/a-head.html` 完善 `.ver-main`、`.ver-sub`、`.ver-badge`（支持内嵌图标与 `.same` 态）及 `.ver-up-btn`（常态浅色常显、行悬停/聚焦提亮、触屏常显、`aria-disabled` 锁止）。
  - **验收标准**：SVG 符号唯一闭合，CSS 选择器符合现有低特异性风格且深浅色变量齐全。

- [x] **T003 — 实现四类服务版本提纯去重与单元格渲染**：在 `tools/deploy-dash/web/build/c2-status.js` 实现 `splitCleanServiceVersion`、`compactServiceBuildTag`、`normalizeServiceVersionCell`、`renderServiceVersionCell`，接入 `svcRow` 与 `renderStatus` 的 `ctx.downTip`。
  - **验收标准**：`database` / `backend` / `rs_server` / `frontend` 四种真实数据零重复主副行、严格 ≤ 2 行，常态及 `一致` / `可回滚` / `待重启` 态常驻 `.ver-up-btn`，`upgrade` / `changed` 差异态渲染带升级图标的胶囊，悬停 `data-tip` 展示完整原始构建详情。

- [x] **T004 — 补齐点击委托禁用态守卫**：在 `tools/deploy-dash/web/build/i-init.js` 的 `[data-up]` 点击委托中增加 `aria-disabled="true"` 拦截，并确认按钮点击不冒泡触发整行筛日志。
  - **验收标准**：`aria-disabled="true"` 时点击 `[data-up]` 不调用 `openUpgradeModal`；正常点击打开对应服务页签且不触发 `setLogSource`。

- [x] **T005 — 打包单文件并补齐单元测试**：运行 `node tools/deploy-dash/web/build/build.js --write` 生成 `dashboard.html`，并在 `tools/deploy-dash/tests/web-unit.js` 新增覆盖四类服务版本规范化、行内升级图标、对比差异/一致/可回滚/待重启状态、未安装兜底及禁用态点击拦截的测试。
  - **验收标准**：`build.js --write` 与 `--check` 零报错，`node tools/deploy-dash/tests/web-unit.js` 全量用例 100% 通过。

- [x] **T006 — 编译无界面代理并无损热更新本地运行面板**：通过 `with-build-lock.ps1` 编译 `deploy-agent` 与 `deploy-dash` Release 二进制，热替换当前 `127.0.0.1:8600` 运行中的代理进程并核验 4 个业务服务零中断及首页新版本列代码生效。
  - **验收标准**：编译零错误，`127.0.0.1:8600` 返回新内嵌 `dashboard.html` 且 `/v1/status` 四个服务运行正常（PID 未变）。

---

## Iteration 2 Tasks（对比待升级服务器版本号与双端详情直显）

- [x] **T007 — 新增跨服务器版本对比状态机与选择器**：在 `c1-core.js`、`b-body.html`、`c0-servers.js`、`g2-upgrade-cmp.js`、`i-init.js` 中增加同步的「对比服务器」下拉框（`#cmp-server-select` / `#up-peer-select`）、远端/本机自动配对逻辑、`loadPeerServerVersions` 拉取及「+ 添加待升级服务器…」直连对比流程。
  - **验收标准**：远端站点自动对比本机面板，本机面板可选任一待升级服务器或新增对比服务器，拉取结果实时更新卡片摘要与表格。

- [x] **T008 — 版本列显式双端版本号变迁胶囊与对比明细行**：在 `c2-status.js` 与 `a-head.html` 中实现 `describeCandidateComparison` 与 `.ver-cmp` 样式，使本地包、路径对比、服务端暂存及跨服务器对比均在版本列显式呈现 `A → B` 版本号（或短哈希变迁）及单行对比详情，并在 `data-tip` 完整列出双端元数据。
  - **验收标准**：任何对比态下均能直接看到双方明确版本号与短哈希，无对比时界面保持简洁两行。

- [x] **T009 — 升级弹窗页签版本号、主机身份与对端详情卡补全**：在 `b-body.html` 与 `g-upgrade-open.js` 中为四个服务页签附加当前版本号，左卡标题显示目标服务器地址并兼顾运行串/磁盘串，未选本地包时右卡展示对比服务器详情并在本机视角提供一键切到待升级服务器按钮。
  - **验收标准**：打开升级弹窗即可一眼确认目标服务器 IP、各服务版本号及对端版本全部 6 项详情。

- [x] **T010 — 重新打包并补充跨服务器/候选包版本对比单测**：运行 `node tools/deploy-dash/web/build/build.js --write` & `--check`，在 `tests/web-unit.js` 补充双方向服务器对比（本机看远端待升级服、远端服对比本机）、本地包/暂存显式版本号胶囊及弹窗渲染单测。
  - **验收标准**：`build.js --check` 一致，`web-unit.js` 100% 通过。

- [x] **T011 — 重编代理并无损热更新 `127.0.0.1:8600`**：通过 `with-build-lock.ps1` 编译并热更新运行面板，验证 4 个业务服务零中断。
  - **验收标准**：`127.0.0.1:8600` 新界面生效且四个业务服务 PID 不变。

---

## Iteration 3 Tasks（对比明细两行收敛与弹窗对称确认栏精修）

- [x] **T012 — 对比明细两行收敛、弹窗头部防折行与对称服务器确认栏 + 字段差异高亮**：
  - 服务表「版本」列去除主行重复版本号，胶囊收敛为 `待升级服 0.1.44` / `本机 → 0.1.46` / `待推 → 0.2.12`，对比明细以 `.cmp-seg` 内嵌合并进第 2 行，严格保持 ≤ 2 行不撑高表格；
  - 升级弹窗顶部页签改用精巧差异圆点 `.seg-dot`（版本号收纳至页签 `data-tip`）防止标题栏折行；
  - 升级弹窗顶部新增左右对称的「目标服务器（待升级）⇄ 对比参考」确认栏（`#up-srv-bar`），与下方左右两张版本对比卡一一对应；
  - 右卡对版本号、构建号、体积正负变化量（`fmtBytesWithDelta`）及 SHA-256 自动做差异高亮（`.is-diff` / `.is-warn`）与一致标记（`.is-same`），并通过 `build.js --check` 与 `web-unit.js` 全量单测。

---

## Iteration 4 Tasks（升级图标按需展示收敛）

- [x] **T013 — 升级图标收敛为「仅在需要升级/首次部署时展示」**：
  - 更新 `c2-status.js`（`describeCandidateComparison.needsUpgrade` 与 `renderServiceVersionCell`）：常态（已安装且无差异）、版本一致（`same`）、仅可回滚/待重启以及候选版本低于当前线上时均不展示 `#i-upgrade` 图标；仅当存在新版本/新构建差异或目标程序未安装需要首次部署时展示升级图标；
  - 更新 `a-head.html` 中 `.ver-up-btn` 首次部署按钮强调色、`tests/web-unit.js` 全部分支断言与 `spec.md`，打包并无损热更新运行面板。
