# Feature Specification: 部署面板服务表「版本」列规范化展示与行内升级图标完善

**Feature Branch**: `refactor`  
**Created**: 2026-11-18  
**Status**: Approved（已确认全部按推荐项推进）  
**Input**: 用户附服务表「版本」列截图并询问：「服务这里的版本号+升级图标是否已经实现了。使用 spec driven skills 帮我完善」

---

## 0. 现状核查结论（回答「是否已经实现」）

核查当前代码（`tools/deploy-dash/web/build/{a-head.html,b-body.html,c2-status.js,g1-sha256.js,g2-upgrade-cmp.js,i-init.js}`、`tools/deploy-dash/deploy-agent/src/svc_upgrade.rs` 及桌面端 `tools/deploy-dash/deploy-dash/src/ui/services.rs`），结论为 **「后端探测与弹窗升级链路已实现，但服务表『版本』列的行内升级图标未实现，且版本号展示未做去重与规范化」**：

### 已实现的部分
1. **版本探测与对比能力已就位**：`GET /v1/status` 返回进程运行态 `s.version`；`GET /v1/services/versions` 返回各服务磁盘已安装产物信息 `installed`（`version`、`build_id`、`short_sha`、`bytes`、`built_at`、`exists`）、服务端暂存 `staged`、版本差异 `diff` 与回滚备份 `backup`。
2. **弹窗与外部入口已就位**：服务卡片顶栏「对比本地包…」「版本推送…」、行尾 `…` 菜单中的「版本与升级…」、单服务分块推送/立即升级/回滚弹窗（`openUpgradeModal(svc)`），以及表格对 `[data-up]` 属性的点击委托（`i-init.js:31`）均已打通。
3. **条件胶囊标签（`.ver-badge`）部分实现**：仅当用户在前端做过本地包/路径对比、或服务端存在 `staged` 暂存（`rawDiff` 非空），或存在 `.bak` 备份（显示 `可回滚`）时，版本号右侧才会渲染胶囊按钮。

### 尚未实现与截图中暴露的缺陷
1. **常态下缺少行内「升级图标」快捷入口**：在未预选对比包且无 `.bak` 备份的日常状态下，`c2-status.js:940-946` 计算出的 `badge` 为空字符串 `""`，整列没有任何升级图标或可点击按钮，用户必须点行尾 `…` 菜单才能进入该服务的升级页签；即便有 `可回滚` 胶囊时，也缺少直观的升级图标入口。
2. **主副版本号严重重复、冗长且折成 3 行**：
   - `database`：主行原样输出 `surrealdb-2.1.4+20250317.45013fc9`，未按设计稿（`_scratch/deploy-upgrade-plan/pencil/ps-s6-2.js`）提纯为语义主版本 `2.1.4`；
   - `backend`：主行 `0.1.46`，副行又拼出 `0.1.46+gd2806fde20d5.1794904792.dirty · #8ae74f53 · 229.1 MB`，`0.1.46` 前缀重复且过长导致副行折成两行（单格堆成 3 行）；
   - `rs_server`：`s.version` 与 `inst.build_id` 均为 `rs-server 7a07673-dirty`，主行与副行**一字不差重复两遍**；
   - `frontend`：主行 `plant3d-web 0.2.11 (nginx)`，副行 `0.2.11 (be2b5b92) · #6e9c6994 · 40.0 MB`，`0.2.11` 重复出现且固定词 `(nginx)` 占据主版本视觉重心。
3. **进程运行版本与磁盘安装版本不一致无警示**：若磁盘二进制已被外部替换但服务尚未重启（`s.version` 与 `inst.version` 规范化后不同），当前仅取 `s.version || inst.version`，未提示「磁盘已换包、需重启生效」。
4. **缺少完整元信息悬停汇总，且 `[data-up]` 未拦截禁用态**：精简主副行后，完整原始版本串、构建号、文件路径与更新时间需要统一的悬停 `data-tip` 承接；同时 `i-init.js:31` 点击 `[data-up]` 时尚未校验 `aria-disabled="true"`。

---

## 1. 目标与背景（Objective）

在不改动后端 API 契约的前提下，完善部署面板服务表「版本」列（`td.col-ver`）的信息层级与行内升级交互：
1. 将四个核心服务（`database`、`backend`、`rs_server`、`frontend`）的版本展示提纯为**「一行干净主版本 + 一行不重复的精简构建/哈希/体积摘要」**，消除重复文本与三行折行，完整原始信息收纳进悬停提示；
2. 在每行「版本」列补齐直观、键盘可达的**行内升级图标按钮**，一键打开对应服务的「版本与升级」弹窗页签，并与「可升级差异胶囊 / 待推暂存 / 可回滚 / 待重启生效」状态自然协同。

---

## 2. 用户场景与验收测试（User Scenarios & Testing）

### User Story 1 - 一眼看清干净主版本号与无重复构建摘要（Priority: P1）

运维或开发人员打开部署面板「概览与日志」页查看服务表时，无需在一长串重复前缀和三行折行文字里辨认版本号，即可直观看到四个服务当前运行的规范化主版本号、短哈希与体积；需要排查具体构建细节时，悬停即可查看完整原始版本串与构建元数据。

**Independent Test**: 在包含 `surrealdb-2.1.4+20250317.45013fc9`、`0.1.46` / `0.1.46+gd2806fde20d5.1794904792.dirty`、`rs-server 7a07673-dirty`、`plant3d-web 0.2.11 (nginx)` / `0.2.11 (be2b5b92)` 四种真实返回数据的快照下渲染服务表，检查主副行文本、行数与 `data-tip`。

**Acceptance Scenarios**:

1. **Given** `database` 返回 `s.version = "surrealdb-2.1.4+20250317.45013fc9"`、`short_sha = "b3ed7518"`、`bytes = 46032486`，**When** 渲染版本列，**Then** 主行显示 `2.1.4`，副行单行显示 `20250317.45013fc9 · #b3ed7518 · 43.9 MB`（不重复 `surrealdb-2.1.4`），悬停提示包含完整原始版本串。
2. **Given** `backend` 返回 `s.version = "0.1.46"`、`inst.build_id = "0.1.46+gd2806fde20d5.1794904792.dirty"`、`short_sha = "8ae74f53"`，**When** 渲染版本列，**Then** 主行显示 `0.1.46`（若带 `.dirty` 则在构建摘要保留 `gd2806fd·dirty`），副行不再重复 `0.1.46+` 且单行省略不折行。
3. **Given** `rs_server` 返回 `s.version = "rs-server 7a07673-dirty"`、`inst.build_id = "rs-server 7a07673-dirty"`、`short_sha = "8764d775"`，**When** 渲染版本列，**Then** 主行显示 `7a07673-dirty`（若有语义版本如 `0.3.2` 则显示 `0.3.2`），副行仅显示 `#8764d775 · 41.2 MB`，绝不重复第二遍 `rs-server 7a07673-dirty`。
4. **Given** `frontend` 返回 `s.version = "plant3d-web 0.2.11 (nginx)"`、`inst.build_id = "0.2.11 (be2b5b92)"`、`short_sha = "6e9c6994"`，**When** 渲染版本列，**Then** 主行显示 `0.2.11`，副行显示 `be2b5b92 · #6e9c6994 · 40.0 MB`（不再重复 `0.2.11` 或固定后缀 `(nginx)`）。

---

### User Story 2 - 仅在需要升级或首次部署时亮起行内升级图标直达对应弹窗（Priority: P1）

用户在服务表查看版本列时，常态或对比完全一致的服务行保持安静清爽、不展示多余的升级图标；一旦检测到需要升级（新版本、同版本新构建/哈希、待推暂存）或目标程序尚未安装需要首次部署，版本号旁立即亮起 `#i-upgrade` 升级图标入口，点击一步打开「版本推送与升级」弹窗并切到当前服务页签。

**Independent Test**: 分别在常态（已安装且无差异）与待升级/未安装状态下渲染服务表，断言常态无 `#i-upgrade` 图标，待升级/未安装行展示 `#i-upgrade` 且点击激活对应 `#up-svc-tabs .seg-btn.active`，不误触发底部日志源筛选。

**Acceptance Scenarios**:

1. **Given** 四个服务处于常态（已安装且无对比差异），**When** 查看「版本」列主行，**Then** 仅展示干净主版本号，**不渲染** `.ver-up-btn` 或 `#i-upgrade` 升级图标（手动选包仍可从顶栏或行尾 `…` 菜单进入）。
2. **Given** 某服务存在可升级版本差异或目标未安装，且当前日志筛选在「全部」，**When** 用户点击该行版本列的升级图标入口，**Then** 立即打开 `svc-upgrade-modal` 并激活对应页签，且日志筛选保持「全部」不变。
3. **Given** 用户通过键盘 `Tab` 键导航到待升级胶囊或首次部署图标按钮并按 `Enter` 或 `Space`，**When** 触发激活，**Then** 按钮显示清晰的 `:focus-visible` 焦点环并正常打开对应服务的升级页签。

---

### User Story 3 - 差异对比、暂存待推、可回滚与换包未重启状态联动（Priority: P2）

当用户通过「对比本地包… / 对比服务器」扫描了目标与参考版本、或服务端已有暂存包/可回滚备份、或磁盘程序已更新但运行中进程尚未重启时，版本列严格遵循「仅需升级时展示升级图标」原则，用克制且语义明确的状态胶囊呈现。

**Independent Test**: 分别注入 `localComparisons`（`update_available` / `up_to_date` / 较旧候选包）、`vEntry.staged`、`vEntry.backup.exists = true` 以及 `s.version != inst.version`（运行中），验证胶囊样式、图标显隐与点击行为。

**Acceptance Scenarios**:

1. **Given** 本地包或参考服务器对比发现 `backend` 可从 `0.1.46` 升至 `0.1.47`（或同版本新构建哈希），**When** 渲染版本列，**Then** 主行展示内嵌 `#i-upgrade` 升级图标的胶囊（如 `本地包 → 0.1.47`），悬停说明变更摘要，点击打开 `backend` 升级页签。
2. **Given** 对比结果与线上 SHA-256 完全一致（`up_to_date`），**When** 渲染版本列，**Then** 仅显示安静灰底 `一致` 胶囊，**不展示升级图标**。
3. **Given** 无待推对比差异但 `vEntry.backup.exists === true`，**When** 渲染版本列，**Then** 仅显示 `可回滚` 胶囊，**不额外展示升级图标**。
4. **Given** 服务进程运行中（`hasProc(s) === true`），且运行态规范化主版本与磁盘 `inst` 规范化主版本不一致，**When** 渲染版本列，**Then** 渲染 `待重启` 警告色胶囊（不挂升级图标，悬停展示「运行中 X · 磁盘已装 Y，重启后生效」）。

---

### User Story 4 - 直观看到「对比待升级服务器 / 候选包」的版本号与双端详情（Priority: P1，迭代补充）

用户在准备升级某台目标服务器时，仅看到单边当前版本号还不够笃定——需要在服务表「版本」列和升级弹窗中直接看到**与待升级目标服务器（或本机基准站点 / 候选发布包）对比的明确版本号、构建号与短哈希差异**，从而在动手推送前百分百确认「哪台服务器、从哪个版本升到哪个版本、构建与哈希差在哪里」。

**Independent Test**: 配置两台站点（本机面板 `127.0.0.1:8600` 与远端待升级服务器 `10.0.0.12:8600`）或加载候选包/服务端暂存包，验证服务表工具栏「对比服务器」选择器、版本列双端版本号变迁胶囊（`A → B`）与对比副行（`.ver-cmp`）、以及升级弹窗页签版本号和左右双卡主机名与详情展示。

**Acceptance Scenarios**:

1. **Given** 用户在本机面板（如 `0.1.46`）选择了待升级目标服务器 `10.0.0.12:8600`（如运行 `0.1.44`），**When** 查看服务表「版本」列，**Then** 主行展示变迁胶囊 `待升级服：0.1.44 → 0.1.46`，对比明细行展示 `目标服 10.0.0.12: 0.1.44 · #<sha> · <MB>`，悬停提示完整列出双端服务器地址、版本、构建号与文件校验。
2. **Given** 用户已将当前管理站点切到远端待升级服务器 `10.0.0.12:8600`（`0.1.44`），**When** 查看服务表，**Then** 默认自动与本机面板（`127.0.0.1:8600`，`0.1.46`）对比，主行展示 `0.1.44` 与胶囊 `对比本机：0.1.44 → 0.1.46`，对比明细行展示 `本机 127.0.0.1:8600: 0.1.46 · gd2806fd·dirty · #8ae74f53`。
3. **Given** 用户通过本地包、路径对比或服务端 `staged` 暂存做对比，**When** 渲染版本列，**Then** 胶囊不再仅显示笼统的「有新版本 / 内容有差异」，而是明确显示双端版本号或短哈希变迁（如 `本地包：0.1.44 → 0.1.46` 或 `待推：0.1.46 (#3f91a02c → #8ae74f53)`），并附候选构建摘要行。
4. **Given** 用户点击任意服务升级图标打开「版本对比与推送升级」弹窗，**When** 查看弹窗，**Then** 顶部四个服务页签直接附带该服务当前版本号（有差异时标示 `→ 新版本`），左卡标题明确标出当前目标服务器地址与运行/磁盘双态版本，右卡在未选本地文件时自动展示所选对比服务器的完整版本详情，并在本机视角下提供一键「切到该目标服务器执行升级」入口。

---

### Edge Cases

- **服务未启用（`enabled === false`）或已停止（`stopped`）**：`s.version` 为空时自动回退使用磁盘 `inst.version` 提纯展示；升级图标按钮依然可用（允许先换包再启用/启动，与 `…` 菜单行为一致）。
- **磁盘目标文件不存在（`inst.exists === false` 且无运行版本）**：主版本显示 `—`（副行显示 `未安装`），升级图标按钮可用且悬停提示「首次部署 / 推送程序」。
- **站点离线或缺少访问令牌（`ctx.down === true` / `connState` 为 `error` 或 `token`）**：行内升级图标与胶囊置 `aria-disabled="true"` 并给出对应原因提示，`i-init.js` 拦截 `aria-disabled="true"` 的 `[data-up]` 点击，避免弹出空白报错弹窗。
- **窄屏响应式（`< 760px`）**：保持现有表格响应式策略隐藏 `.col-ver`，用户仍可通过行尾 `…` →「版本与升级…」完成操作。

---

## 3. 功能需求（Functional Requirements）

- **FR-001（主版本规范化纯函数）**：前端新增纯函数 `normalizeServiceVersion(svcName, runningVer, installedInfo)`，消除组件名前缀与容器后缀噪音：
  - 剥离已知服务前缀/后缀：`surrealdb-`、`rs-server `、`plant3d-web `、尾随 `(nginx)` 等；
  - 若字符串包含标准语义版本 `X.Y.Z`（如 `surrealdb-2.1.4+20250317.45013fc9`、`0.1.46+gd2806...`），主版本提纯为 `X.Y.Z`（若仅有 git 描述如 `7a07673-dirty` 则保留 `7a07673-dirty`）；
  - 未获取到任何版本时返回 `—`。
- **FR-002（副行构建摘要去重与单行截断）**：副行（`.ver-sub`）依次组合「不与主版本重复的精简构建标识（如 `gd2806fd·dirty`、`be2b5b92`、`20250317.45013fc9`）」「`#<short_sha>`」「`<MB> MB`」：
  - 若 `inst.build_id` 去除组件前缀及主版本前缀后为空或与主版本完全相同（如 `rs_server` 的 `rs-server 7a07673-dirty`），绝不重复推入副行；
  - `.ver-sub` 强制单行省略（`white-space: nowrap; overflow: hidden; text-overflow: ellipsis`），保证每行「版本」单元格严格不超过 2 行文本。
- **FR-003（完整元信息悬停提示）**：在 `.ver-main`（或 `.ver` 文本容器）上挂载结构化 `data-tip`，汇总非空的原始运行版本、磁盘版本、完整 `build_id`、短哈希、体积与文件修改/构建时间，确保精简展示不丢失任何排障信息。
- **FR-004（按需展示升级图标 `#i-upgrade`）**：在 `b-body.html` SVG 符号表中提供语义清晰的升级图标（圆圈上箭头 `#i-upgrade`）；遵循「**升级图标只有在需要升级的时候才展示**」原则：
  - **常态（已安装且无对比差异）**与**对比完全一致态（`same`）**：**不渲染任何行内升级图标**（手动发起单服务选包仍可通过顶栏「对比本地包… / 版本推送…」或行尾 `…` →「版本与升级…」进入）；
  - **需要升级或首次部署时**：当存在版本更新或构建差异（`cmpMeta.cssCls` 为 `upgrade` 或 `changed`，含跨服务器对比、本地包对比、路径对比、服务端暂存）时，渲染内嵌 `#i-upgrade` 图标的胶囊按钮；当目标程序尚未安装（`inst.exists === false && !s.version`）时，渲染 `.ver-up-btn` 首次部署图标按钮。
- **FR-005（状态胶囊与安静设计协同）**：
  - 当存在 `upgrade` / `changed` 差异时：渲染带 `#i-upgrade` 图标的可点击 `.ver-badge`（不重复左侧主版本号，如 `待升级服 0.1.44`、`本机 → 0.1.46`、`待推 → 0.2.12`）；
  - 当对比一致（`same`）时：仅显示安静灰底 `一致` 胶囊（不带升级图标）；
  - 当无对比差异但运行态与磁盘版本不一致时显示 `待重启` 胶囊，存在备份时显示 `可回滚` 胶囊（均不额外附带升级图标）。
- **FR-006（严格两行高度锁定）**：对比明细以 `.cmp-seg` 内嵌合并进第 2 行 `.ver-sub`（单行省略），确保无论是否处于对比状态，每个服务行版本格始终 **≤ 2 行**，绝不撑高第 3 行。
- **FR-007（禁用态拦截与行点击隔离）**：`i-init.js` 中 `[data-up]` 点击委托增加 `if (up.getAttribute('aria-disabled') === 'true') return;` 守卫；点击 `.ver-up-btn` 或 `.ver-badge` 不得触发 `tr.svc-row` 的日志源筛选。
- **FR-008（打包产物同步与单测覆盖）**：运行 `node tools/deploy-dash/web/build/build.js --write` 更新内嵌 `tools/deploy-dash/deploy-agent/src/dashboard.html`，并在 `tools/deploy-dash/tests/web-unit.js` 新增针对 4 种真实版本串规范化去重、常态升级图标、对比差异态、可回滚态、换包未重启态及 `aria-disabled` 拦截的断言测试。
- **FR-009（跨服务器版本对比选择器与自动配对）**：在服务卡片工具栏及升级弹窗内提供同步的「对比服务器」下拉框（`#cmp-server-select` / `#up-peer-select`）：
  - 当当前管理远端服务器（`activeBase !== ''`）时，默认自动配对对比 `本机面板`（`location.origin`），亦可切换为其他已保存站点或关闭对比（`__none__`）；
  - 当当前在本机面板（`activeBase === ''`）时，支持选择任一已保存的待升级服务器（若仅保存了 1 台远端服务器且用户未显式关闭，自动选为默认对比目标），并提供 `+ 添加待升级服务器…` 快捷入口；
  - 通过 `GET <peer>/v1/services/versions` 与 `GET <peer>/v1/status?summary=1`（`silentAuth: true`）拉取对端四个服务的运行态与磁盘版本，并在卡片头 `#pkg-cmp-summary` 汇总差异计数。
- **FR-010（版本列显式双端版本号变迁胶囊与对比明细行）**：
  - 无论对比来源是本地包、服务器路径、服务端 `staged` 暂存还是对端服务器，变迁胶囊均显式输出规范化版本号对比（如 `待升级服：0.1.44 → 0.1.46`、`对比本机：0.1.44 → 0.1.46`、`本地包：0.1.46 (#3f91a02c → #8ae74f53)`；SHA 完全一致时显示 `待升级服 0.1.46 · 一致`），彻底消除不含版本号的笼统标签；
  - 存在有效对比对象时，在单元格内补充单行省略的对比明细行 `.ver-cmp`（标明对端主机/来源、版本号、精简构建号与 `#short_sha`），悬停提示同时列出双端完整元数据。
- **FR-011（升级弹窗主机身份、页签版本号与双卡对端详情补全）**：
  - 升级弹窗顶部四个服务切换页签附带目标服务器当前规范化版本号（如 `后端 0.1.46`）；
  - 左卡标题明确显示当前操作的服务器地址（如 `当前服务器 (10.0.0.12:8600) 线上版本`），若运行态原始版本串与磁盘版本不同则同栏并列展示；
  - 当尚未选择本地文件/暂存包且存在跨服务器对比数据时，右卡自动展示对比服务器的完整版本、构建、路径、大小、时间与 SHA-256；若当前在本机视角对比某台远端待升级服务器，横幅提供一键「切到 `<目标服>` 执行升级」按钮，点击后直接切换管理目标至该远端服务器并保持当前服务升级页签打开。

---

## 4. 成功标准（Success Criteria）

- **SC-001**：在截图中 4 个服务的真实数据输入下，服务表「版本」列 **0 处主副行重复字符串**，无对比时每个单元格文本严格 **≤ 2 行**，单行高度稳定不撑裂表格。
- **SC-002**：遵循按需展示原则——常态、版本一致、仅可回滚/待重启及候选版本更旧时**零冗余升级图标**；一旦存在待升级版本/构建差异或服务未安装，升级图标自动亮出并支持 **1 次点击**直达对应服务升级页签。
- **SC-003**：`node tools/deploy-dash/web/build/build.js --write` 零报错生成 `dashboard.html` 且 `--check` 逐字节一致，`node tools/deploy-dash/tests/web-unit.js` 全部单测 **100% 通过**。
- **SC-004**：若重编 `deploy-dash-agent`，`cargo check` / `cargo build --release`（经构建锁）零新增警告与错误。
- **SC-005**：配置待升级服务器或候选包后，用户在服务表「版本」列与升级弹窗中**无需点开二级日志即可同时看到双方明确版本号、构建号与短哈希变迁（`A → B`）**，并在弹窗左卡标题确认目标服务器 IP/主机名。

---

## 5. 工程锚点与边界（Commands / Structure / Style / Boundaries）

### 构建与验证命令（Commands）
- 打包网页端单文件：`node tools/deploy-dash/web/build/build.js --write`（并用 `--check` 校验一致性）
- 运行网页端单元测试：`node tools/deploy-dash/tests/web-unit.js`
- （可选热更二进制时）编译无界面代理：在仓库上级目录通过 `output\ops\with-build-lock.ps1` 执行 `$env:RUSTUP_TOOLCHAIN='stable'; cargo build --manifest-path gen-model/tools/deploy-dash/Cargo.toml --release -p deploy-dash-agent`

### 涉及目录与文件结构（Project Structure）
- `specs/039-deploy-dash-service-version-upgrade/`：`spec.md`、`tasks/plan.md`、`tasks/todo.md`
- `tools/deploy-dash/web/build/a-head.html`（或 `a2-extra.css`）：`.ver*` 与 `.ver-up-btn` 样式
- `tools/deploy-dash/web/build/b-body.html`：`#i-upgrade` SVG 图标符号
- `tools/deploy-dash/web/build/c2-status.js`：`normalizeServiceVersion`（或置于版本工具模块）与 `svcRow` 第 6 列（`col-ver`）渲染
- `tools/deploy-dash/web/build/i-init.js`：`[data-up]` 点击委托的 `aria-disabled` 守卫
- `tools/deploy-dash/deploy-agent/src/dashboard.html`：`pack.js` 生成产物
- `tools/deploy-dash/tests/web-unit.js`：前端渲染与交互回归单测

### 代码风格（Code Style）
- 保持原生无框架 ES2020 模块分片结构与现有 CSS 变量体系（`--ink`、`--muted`、`--soft-hover`、`--accent-*`、`--warn-*`），不引入第三方依赖，不写行内 `onclick`（统一走 `data-up` 事件委托与 `esc()` 转义）。

### 边界（Boundaries）
- **Always（必须遵守）**：
  - 修改 `tools/deploy-dash/web/build/*` 前先执行 `git diff -- tools/deploy-dash` 核对工作区已有并发改动（当前 `c3-actions.js`、`upgrade_http.rs`、`dashboard.html` 有未提交修改），严禁覆盖无关改动；
  - 所有动态拼入 HTML / `data-tip` 的字段必须经过 `esc()` 转义；
  - 每次修改分片后必须执行 `pack.js` 与 `web-unit.js` 校验。
- **Ask first（需先确认）**：
  - 是否需要在本轮同步为默认关闭的桌面端 GPUI 界面（`deploy-dash/src/ui/services.rs`，`gui` feature）新增「版本」列；
  - 是否需要修改后端 `/v1/services/versions` JSON 字段结构（本规范默认不改后端契约）。
- **Never（严禁触碰）**：
  - 严禁触碰仓库中与 `deploy-dash` 无关的未提交改动（`src/**`、`specs/036..038`、`tests/increment_replay/**` 等）；
  - 严禁在热更新运行中的 `deploy-dash-agent.exe` 时中断当前正在运行的 4 个业务服务进程。

---

## 6. 默认假设与非目标（Assumptions & Out of Scope）

### 默认假设（Assumptions）
1. **默认聚焦 Web 监控部署面板**：您截图来自 Web 部署面板（且桌面端 `gui` feature 已默认关闭、服务表原本无版本列），默认本轮针对 Web 面板实现并在需要时热更新本地运行中的 `127.0.0.1:8600` 代理静态页。
2. **行内升级图标展示策略（Iteration 4 用户明确要求）**：**升级图标只有在需要升级（含首次部署未安装）的时候才展示出来**——常态、对比一致（`same`）、仅 `可回滚` / `待重启` 或候选包更旧时均不展示 `#i-upgrade` 图标；仅当检测到可升级新版本/新构建差异（内嵌于 `.ver-badge`）或目标未安装（`.ver-up-btn`）时展示。

### 非目标（Out of Scope / Deferred）
- 不改动单服务分块上传协议、整包升级事务状态机或 `stack.ps1` 启停逻辑；
- 不新增自动联网检查远端仓库新版本的能力（仍基于本地选包对比、服务端路径对比与手动点图标推送）。

---

## 7. 已拍板决议（Resolved Decisions）

1. **升级图标显隐**：严格执行**「仅在需要升级（或未安装需首次部署）时展示 `#i-upgrade` 图标」**；常态与一致态保持干净纯文本/安静胶囊，避免视觉干扰。
2. **生效范围**：完成代码与全量单测后，一并重编无界面代理（`deploy-dash-agent.exe`）并**无损热更新当前 `127.0.0.1:8600` 运行面板**（不中断现有 4 个运行中的业务服务）。
