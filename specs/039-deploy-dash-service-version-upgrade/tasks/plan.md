# Implementation Plan: 部署面板服务表「版本」列规范化展示与行内升级图标完善

**Spec**: `specs/039-deploy-dash-service-version-upgrade/spec.md`  
**Branch**: `refactor`  
**Date**: 2026-11-18  

---

## 1. 架构与方案设计（Technical Architecture）

本功能完全收敛在 Web 监控面板前端分片（`tools/deploy-dash/web/build/*`）与内嵌打包产物（`tools/deploy-dash/deploy-agent/src/dashboard.html`），无需改动后端 Rust HTTP 接口契约，零侵入业务栈 `stack.ps1`。

### 1.1 版本号与构建摘要规范化模型（映射 `FR-001` ~ `FR-003`）

在 `tools/deploy-dash/web/build/c2-status.js` 中提取三个顶层纯函数（遵循 `function name(...) { ... \n}\n` 格式以便 `tests/web-unit.js` 的 `grab()` 直接抽取测试）：

1. `splitCleanServiceVersion(raw)`：
   - 剥离冗余服务名前缀 `/^(?:surrealdb|aios[-_]database|rs[-_]server|plant3d[-_]web)\s*[-:]?\s*/i`；
   - 剥离容器与平台固定后缀 `/\s+(?:for\s+windows\b.*|on\s+x86_64\b.*)$/i` 与 `/\s*\((?:nginx|static)\)\s*$/i`；
   - 若匹配标准语义版本前缀 `/^v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?)(?:(?:\+|\s+)(.+))?$/`，拆出 `main = m[1]`、`build = m[2] || ''`；否则保留 `main = cleaned`、`build = ''`（适配 `7a07673-dirty` 等纯提交标识）。

2. `compactServiceBuildTag(rawBuild, mainVer)`：
   - 先做同款噪音剥离与外层括号剥离 `(...)`；
   - 若以 `mainVer` 开头并紧跟 `+` / 空白 / `(`，剥去重复的 `mainVer` 前缀；
   - 若结果为空或与 `mainVer` 不区分大小写相等（如 `rs-server 7a07673-dirty`），返回 `''` 实现彻底去重；
   - 对 `git describe` 加时间戳构建串 `/^(g[0-9a-f]{7,40})(?:\.\d{9,12})?(?:[.-](dirty))?$/i` 收敛为 `<前9位如gd2806fde或前8位> + (dirty ? '·dirty' : '')`（对 10~40 位纯十六进制哈希收敛为前 8 位），保留如 `20250317.45013fc9` 等日期构建号原貌。

3. `normalizeServiceVersionCell(svc, vEntry)`：
   - 综合 `s.version`（进程运行态）与 `vEntry.installed`（磁盘探测态）：
     - 主版本 `main`：优先取 `runSplit.main`，为空时取 `diskSplit.main`；若均为空则返回 `'—'`；
     - 换包未重启判定 `restartNeeded`：当 `hasProc(svc)` 为真、且 `runSplit.main` 与 `diskSplit.main` 均非空且不相等时，置 `restartNeeded = true`，生成提示 `运行中 <runMain> · 磁盘已装 <diskMain>，重启该服务后生效`；
     - 副行数组 `subParts`：
       - 若 `!runningVer && inst && inst.exists === false`，推入 `'未安装'`；
       - 否则依次推入非空去重后的 `buildTag`（`!restartNeeded` 时取 `compactServiceBuildTag(inst.build_id || runSplit.build, main)`；`restartNeeded` 时推入 `'磁盘 ' + diskSplit.main`）、`'#' + inst.short_sha`、`(inst.bytes / 1048576).toFixed(1) + ' MB'`；
     - 悬停详情 `tip`（利用 `.tip` 已有的 `white-space: pre-line` 多行排版）：汇总原始 `运行版本`、`磁盘版本`、`构建标识`、`文件校验 (#short_sha · MB)`、`构建/修改时间`。

### 1.2 行内升级图标与状态胶囊协同布局（映射 `FR-004` ~ `FR-007`）

1. **SVG 图标（`b-body.html`）**：
   - 新增 `<symbol id="i-upgrade" viewBox="0 0 24 24"><circle cx="12" cy="12" r="9"/><path d="m16 12-4-4-4 4M12 16V8"/></symbol>`（圆圈上升箭头，与顶栏上传图标视觉同族但更贴合行内精巧「升级」语义）。

2. **单元格 DOM 结构（`renderServiceVersionCell(s, vEntry, localCmp, pathCmp, ctx)`）**：
   - 站点不可用守卫：`upOff = !!ctx.down`（`connState()` 为 `'error'` 或 `'token'` 时禁点并提示 `ctx.downTip || '现在拿不到状态'`；注意服务本身停止或未启用时**允许**点开推送新版本，与行尾 `…` 菜单一致）。
   - 状态组合：
     - **分支 A（存在可行动对比差异：`rawDiff` 且 `dm.cssCls` 为 `'upgrade'` 或 `'changed'`）**：
       渲染带内嵌升级小图标的高亮胶囊 `<button type="button" class="ver-badge ${dm.cssCls}" data-up="${n}"${upOffAttr} aria-label="${esc('版本与升级（' + svcTitle + '）：' + prefix + dm.label)}" data-tip="${esc(upOff ? upOffTip : (dm.summary || (prefix + dm.label)))}">${icon('upgrade', 'sm')}<span>${esc(compactBadgeText)}</span></button>`（避免同一行出现胶囊 + 独立图标两个升级按钮）。
     - **分支 B（常态 / 对比一致 `same` / 换包 `待重启` / 存在备份 `可回滚`）**：
       - 若 `rawDiff` 为 `same`：渲染安静胶囊 `<button type="button" class="ver-badge same" data-up="${n}"${upOffAttr} data-tip="${esc(upOff ? upOffTip : (dm.summary || '与所选包版本一致'))}">一致</button>`；
       - 否则若 `restartNeeded`：渲染告警胶囊 `<button type="button" class="ver-badge changed" data-up="${n}"${upOffAttr} data-tip="${esc(upOff ? upOffTip : verModel.restartTip)}">待重启</button>`；
       - 否则若 `vEntry && vEntry.backup && vEntry.backup.exists`：渲染 `<button type="button" class="ver-badge" data-up="${n}"${upOffAttr} data-tip="${esc(upOff ? upOffTip : '有一份升级前的备份，可以回滚')}">可回滚</button>`；
       - 紧随其后常驻渲染行内升级图标按钮：
         `<button type="button" class="icon-btn sm ver-up-btn" data-up="${n}"${upOffAttr} aria-label="${esc('版本与升级（' + svcTitle + '）')}" data-tip="${esc(upOff ? upOffTip : ('版本推送与升级（' + svcTitle + '）'))}">${icon('upgrade', 'sm')}</button>`。

3. **样式设计（`a-head.html`）**：
   - `.ver-main` 增加 `cursor: default`；
   - `.ver-badge` 改为 `display: inline-flex; align-items: center; gap: 3px; white-space: nowrap`，补充 `.ver-badge .ico{width:12px;height:12px}` 与 `.ver-badge.same{color:var(--muted)}`；
   - 新增 `.ver-up-btn`：`flex: none; width: 22px; height: 22px; border-radius: 5px; color: var(--muted); opacity: .78`，在 `tr.svc-row:hover .ver-up-btn` 提升至 `opacity: 1; color: var(--ink2)`，在 `.ver-up-btn:hover, .ver-up-btn:focus-visible` 呈现 `opacity: 1; background: var(--soft-hover); color: var(--accent-text)`；在 `@media (hover: none)` 下 `opacity: 1` 常显清晰态。

4. **点击委托守卫（`i-init.js`）**：
   - `services-tbody` 的 `click` 监听中：
     ```js
     const up = e.target.closest('[data-up]');
     if (up) {
       if (up.getAttribute('aria-disabled') === 'true') return;
       openUpgradeModal(up.dataset.up);
       return;
     }
     ```
   - 同时保留 `c2-status.js` 中 `renderStatus` 构造 `ctx` 时传入 `downTip`（区分 `'需要访问令牌'` 与 `'现在拿不到状态'`）。

---

## 2. 涉及文件映射（File Change Matrix）

| 文件 | 变更内容 | 风险与并发保护 |
|---|---|---|
| `tools/deploy-dash/web/build/b-body.html` | SVG `<symbol>` 列表新增 `#i-upgrade` | 当前无未提交改动 |
| `tools/deploy-dash/web/build/a-head.html` | 升级 `.ver-badge` 内联图标样式、新增 `.ver-up-btn` 常显/悬停/触屏/禁用态样式 | 当前无未提交改动 |
| `tools/deploy-dash/web/build/c2-status.js` | 新增 `splitCleanServiceVersion`、`compactServiceBuildTag`、`normalizeServiceVersionCell`、`renderServiceVersionCell` 并接入 `svcRow` 与 `ctx.downTip` | 当前无未提交改动 |
| `tools/deploy-dash/web/build/i-init.js` | `[data-up]` 点击委托增加 `aria-disabled === 'true'` 拦截 | 当前无未提交改动 |
| `tools/deploy-dash/deploy-agent/src/dashboard.html` | 运行 `node tools/deploy-dash/web/build/build.js --write` 重新打包（会一并保留工作区 `c3-actions.js` 的并发修改） | 先核查 `c3-actions.js` 当前改动确保兼容 |
| `tools/deploy-dash/tests/web-unit.js` | 新增 Spec 039 全场景单元测试 | 当前无未提交改动 |

---

## 3. 验证与上线计划（Verification & Rollout）

1. **静态与单测验证**：
   - 执行 `node tools/deploy-dash/web/build/build.js --write` 与 `--check` 确认打包成功且逐字节一致；
   - 执行 `node tools/deploy-dash/tests/web-unit.js` 验证既有单测与新增 Spec 039 单测全部通过。
2. **Release 编译与运行中热更新**：
   - 通过 `output\ops\with-build-lock.ps1` 编译 `deploy-dash-agent.exe`（`--release`）；
   - 将新编译的 `deploy-dash-agent.exe` 热替换至 `D:\work\plant-code\old\gen-model\releases\plant3d-web-offline-v0.2.11-backend-v0.1.46-20261117\bin\deploy-dash-agent.exe`，仅重启 `8600` 监控代理进程，保持 `database`、`backend`、`rs_server`、`frontend` 四个服务 PID 零中断；
   - 请求 `http://127.0.0.1:8600/` 与 `/v1/status` 校验新页面已内嵌 `#i-upgrade`、`ver-up-btn` 与 `normalizeServiceVersionCell` 且鉴权与状态正常。

---

## 4. 第二轮迭代：跨服务器 / 候选包双端版本号对比直显设计（映射 `FR-009` ~ `FR-011`）

### 4.1 跨站点版本对比状态机（`c1-core.js` + `g2-upgrade-cmp.js` + `c0-servers.js`）
1. 状态变量：
   - `CMP_SERVER_KEY = 'aios_dash_cmp_server'`；
   - `cmpServerPref`：读取 `localStorage` 用户偏好（`''` 自动、`__none__` 不对比、`__local__` 本机面板、或远端服务器 `origin`）；
   - `peerCompare = { base: null, host: '', role: '', loading: false, err: '', versions: {}, runVersions: {} }`：
     - 当 `activeBase !== ''`（正在管理远端待升级服务器）且 `cmpServerPref === ''` 时，自动配对 `peerBase = ''`（本机面板 `location.host`，`role = 'ref'`）；
     - 当 `activeBase === ''`（正在看本机面板）时，若 `cmpServerPref` 指向已存远端服务器则用之；若 `cmpServerPref === ''` 且已保存恰好 1 台远端服务器，自动选为 `peerBase`（`role = 'target'`，即「待升级服」）；否则保持未选并在下拉框提供 `+ 添加待升级服务器…`；
   - `loadPeerServerVersions(silent)`：并行拉取 `api('/v1/services/versions', { silentAuth: true }, peerBase)` 与 `api('/v1/status?summary=1', { silentAuth: true }, peerBase)`，缓存进 `peerCompare`，刷新服务表、卡片头 `#pkg-cmp-summary` 与升级弹窗。
   - 在 `server-modal` 新增服务器后若来自「对比服务器 → 添加待升级服务器…」（`addingForCompare = true`），可自动设为 `cmpServerPref` 立即拉取对比（不强行切走当前面板）。

### 4.2 服务表「版本」列双端版本号变迁胶囊与对比明细行（`c2-status.js` + `a-head.html`）
1. 纯函数 `describeCandidateComparison(svcName, curVm, curInst, candInfo, rawDiff, sourcePrefix, reverseArrow)`：
   - 统一提纯候选端版本号 `candVm = normalizeServiceVersionCell({ name: svcName, version: candInfo._runVer || candInfo.version || '' }, { installed: candInfo })`；
   - 生成显式带版本号的胶囊文案：
     - 若对端未安装：`${sourcePrefix}：未安装 → ${curVm.main}`（或 `${sourcePrefix}：待首次部署 ${candVm.main}`）；
     - 若 SHA-256 完全一致：`${sourcePrefix} ${candVm.main} · 一致`（`cssCls = 'same'`）；
     - 若主版本不同：按升级方向拼装 `fromVer → toVer`（本机对比远端待升级服 `reverseArrow = true` 时为 `待升级服：${candVm.main} → ${curVm.main}`；远端服对比本机或本地选包时为 `${sourcePrefix}：${curVm.main} → ${candVm.main}`）；
     - 若主版本相同但构建或哈希不同：`${sourcePrefix}：${candVm.main} (${fromSha} → ${toSha})`；
   - 生成单行对比明细 `.ver-cmp`（如 `待升级服 10.0.0.12: 0.1.44 · #3f91a02c · 225.4 MB` 或 `待升候选: 0.1.46 · gd2806fd·dirty · #8ae74f53`），以及合并进 `data-tip` 的双端完整对照块。

### 4.3 升级弹窗主机身份、页签版本号与一键切服（`b-body.html` + `g-upgrade-open.js`）
1. 页签 `syncUpgradeTabs()`：为 `database` / `backend` / `rs_server` / `frontend` 四个页签渲染当前规范化版本号小字（`<span class="seg-ver">0.1.46</span>`，有差异时标示 `0.1.44→0.1.46`）。
2. 左卡标题 `#up-cur-title`：动态显示 `当前服务器 (${curHost}) 线上版本`；`up-cur-ver` 同时展示规范化主版本与运行串（若不同）。
3. 右卡与横幅：当未选本地文件/路径/暂存且 `peerCompare.base !== null` 时，右卡标题显示 `对比服务器 (${peerCompare.host}) 线上版本` 并填满 6 项详情（版本号、构建/Commit、目标路径、大小、时间、SHA-256）；若 `peerCompare.role === 'target'`（当前在本机看远端待升级服），横幅提供按钮 `switchToPeerServerUpgrade()` 一键切换到该远端服务器并停留在同一服务升级页签。
