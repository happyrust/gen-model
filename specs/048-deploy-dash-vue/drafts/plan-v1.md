# AIOS 部署面板（deploy-dash）Vue 3 架构重写详细开发方案（Spec 048）

- **工作树路径**：`D:\work\plant-code\old\wt92-dash-vue\gen-model`
- **开发分支**：`feat/048-deploy-dash-vue`（基于 `origin/refactor @ 1970f4906`）
- **目标产物**：`tools/deploy-dash/deploy-agent/src/dashboard.html`（单文件内嵌 HTML，零外部运行时依赖）

---

## 1. 背景与重写目标

### 1.1 现状痛点
当前内置 Web 控制台位于 `tools/deploy-dash/web/build/`，由 `a-head.html`、`a2-extra.css`、`b-body.html` 及 20 个原生 JS 分片（共 **17,102 行、737 个顶层函数、446 个 DOM id**）经 `build.js` 拼接为单个 `deploy-agent/src/dashboard.html`：
1. **全局命名空间拥挤**：737 个顶层函数与数十个 `let` 全局状态共享同一个顶层作用域，跨文件隐式耦合严重。
2. **手写 HTML 字符串与命令式 DOM 打补丁**：大量视图通过字符串拼接 `innerHTML` + 手工 `_h` 缓存或 `byId()` 局部改属性维护状态，新增交互（如表单联动、局部刷新、列表展开、拓扑动画）容易出现焦点的丢失或状态不同步。
3. **缺乏组件化封装**：7 个主页面、7 个大型模态框、气泡菜单（Popover）、悬浮提示（Tooltip）、通知（Toast）全部平铺在 1,025 行的 `b-body.html` 中，复用与维护成本高。

### 1.2 重写核心原则（铁律）
1. **单文件内嵌契约不变**：`deploy-agent/src/server.rs` 仍通过 `include_str!("dashboard.html")` 提供服务。Vue 工程构建后通过 `vite-plugin-singlefile` 将 JS/CSS/SVG 内联为单个 `dashboard.html`，**完全离线可用（零 CDN 依赖）**，Rust 代理端零改动。
2. **领域纯函数 100% 原样保留、不删减不改写**：现有 20 个 JS 分片中经过严格单测验证的纯算法函数（版本二进制分块扫描、SHA-256、首屏问题诊断 P1–P11、增量队列步骤映射、房间过滤排序、站点创建闸门、异地协同编排 `planSteps`/`collabRunSteps`、拓扑布局 `topoLayout`/`topoEdges`、实况合并 `liveMerge`/`liveEvents` 等）**原样完整迁移**到 `src/domain/`，不简化、不删减、不臆造接口。
3. **4,800+ 行现有单测（`tests/web-unit.js`）全量兼容**：提供领域函数导出桥接或直接供 `web-unit.js` 与 `Vitest` 双重验证，确保重写过程业务零回归。
4. **视觉与无障碍契约完全继承**：沿用现有 CSS 变量令牌体系（亮色 / 暗色双主题、`tabular-nums` 等宽数字、自定义 `data-tip`、禁止原生 `alert/confirm/prompt`、支持 `prefers-reduced-motion`）。

---

## 2. 现有代码全量盘点与映射表（20 个 JS 分片 → Vue 架构）

| 现有分片 | 行数 | 核心职责 | Vue 重写归属（Domain 纯函数 + Store + 组件） |
|---|---:|---|---|
| `a-head.html` + `a2-extra.css` | 1,010 | CSS 变量令牌、亮暗主题、基础布局与协同拓扑样式 | `src/styles/tokens.css`, `base.css`, `collab.css` + 各组件 `<style scoped>` |
| `b-body.html` | 1,025 | SVG 图标库、顶栏、侧边栏、7 大视图骨架、7 大模态框 | `src/components/icons/SvgSprite.vue` + 布局组件 + 7 视图组件 + 7 模态框组件 |
| `c0-servers.js` | 1,584 | 多服务器/多站点管理、分享链接编解码、批量导入与连通探测 | `domain/servers.ts` + `stores/fleetStore.ts` + `SidebarFleet.vue` / `ShareSitesModal.vue` / `ImportSitesModal.vue` |
| `c1-core.js` | 549 | HTTP `api()` 封装、401 令牌弹窗拦截、Modal 焦点管理、Toast、Tooltip | `services/apiClient.ts` + `stores/uiStore.ts` + `AppToast.vue` / `AppTooltip.vue` / `ConfirmModal.vue` |
| `c2-status.js` | 1,897 | `/v1/status` 轮询、15 分钟历史刻度、首屏结论 P1–P11、服务表、底部状态栏 | `domain/statusEval.ts` + `stores/statusStore.ts` + `HeroBar.vue` / `KpiGrid.vue` / `ServiceTable.vue` |
| `c3-actions.js` | 446 | 日志流增量拉取、来源/级别/关键字过滤、虚拟/自动滚底、视图切换 | `stores/logStore.ts` + `views/overview/LogPanel.vue` |
| `d-dbnums.js` | 239 | 设计库列表、DESI/ISOD 过滤、5 列排序、2000 库上限护栏、一键初始化与生成模型 | `domain/dbnums.ts` + `stores/dbnumsStore.ts` + `views/dbnums/DbnumsView.vue` |
| `d2-rooms.js` | 565 | 房间清单按需读取、所在库筛选、空房间过滤、房间规则热配置与提取预览 | `domain/rooms.ts` + `stores/roomsStore.ts` + `views/rooms/RoomsView.vue` / `RoomRulePanel.vue` |
| `e-jobs.js` | 132 | 代理任务记录表（`/v1/jobs`）、任务输出查看与运行中任务横幅 | `stores/jobsStore.ts` + `views/jobs/JobsView.vue` / `JobBanner.vue` |
| `e2-queue.js` | 304 | 增量任务页（`/v1/status.jobs_summary`）、三进度条、步骤条、队列与最近完成 | `domain/queue.ts` + `views/queue/QueueView.vue` / `QueueRunningCard.vue` |
| `f-svc.js` | 52 | 单服务启动 / 停止 / 重启 / 看门狗恢复动作 | `stores/statusStore.ts` actions + `ServiceRowMenu.vue` |
| `f2-config.js` | 1,014 | 5 分组设置表单（通用/数据库/后端/rs-server/前端）、两边配置漂移表、只保存与重部署 | `domain/config.ts` + `stores/configStore.ts` + `views/config/ConfigView.vue` |
| `f3-site.js` | 917 | 创建站点向导闸门（`siteCreateGate`）、目录探测、工程/MDB 下拉读取、新建站点进度 | `domain/siteGate.ts` + `modals/CreateSiteModal.vue` |
| `g1-sha256.js` | 385 | 纯 JS SHA-256、本地单文件 2MB 跨分块版本与 commit 扫描（`analyzeLocalSingleFile`） | `domain/sha256.ts`（100% 原样保留） |
| `g-upgrade-open.js` + `g2-upgrade-cmp.js` + `g3-upgrade-exec.js` + `h-upgrade-progress.js` | 1,556 | 版本对比与推送升级弹窗（单文件 / 前端目录 / 整包发布目录）、HMAC 签名上传、回滚 | `domain/upgrade.ts` + `stores/upgradeStore.ts` + `modals/UpgradeModal.vue` |
| `j-collab.js` + `j2-collab-topo.js` + `j3-collab-live.js` | 5,233 | 异地协同总览、5 步教学向导、4 步组网向导、拓扑布局与 SVG 连线、同步实况与时间轴 | `domain/collab/*.ts` + `stores/collabStore.ts` + `views/collab/*.vue` |
| `i-init.js` | 170 | 启动循环（状态轮询、日志轮询、10s 多站点探测、URL hash 导入与令牌消费） | `App.vue` `onMounted` + `composables/usePollingLoops.ts` |

---

## 3. 技术栈与工程目录结构

### 3.1 技术选型
- **核心框架**：Vue `3.5.x`（Composition API + `<script setup lang="ts">`）
- **状态管理**：Pinia `2.x`（按业务域拆分 Store，清晰隔离响应式状态与定时器）
- **构建工具**：Vite `6.x` + `vite-plugin-singlefile`（将编译后的 JS、CSS 内联输出为单个 `dashboard.html`）
- **类型与校验**：TypeScript（允许渐进类型化，`src/domain/` 完整保留原 JS 纯函数并配 `.d.ts` 声明，确保与 `tests/web-unit.js` 无缝共享）
- **单元测试**：
  - 保持 `node tools/deploy-dash/tests/web-unit.js` 100% 运行通过；
  - 新增 `Vitest` + `@vue/test-utils` 测试关键 Vue 组件交互。

### 3.2 目录结构（`tools/deploy-dash/web-vue/`）

```text
tools/deploy-dash/
├── deploy-agent/src/dashboard.html      # 最终单文件构建产物（由 Vite 构建生成并校验）
├── tests/web-unit.js                    # 现有 4800+ 行单测（保持全绿）
├── web/build/                           # 现有分片源码（过渡期保留用于对拍与 web-unit.js 兼容）
└── web-vue/                             # 新增 Vue 3 工程根目录
    ├── index.html                       # Vite 入口 HTML
    ├── package.json
    ├── tsconfig.json
    ├── vite.config.ts                   # 配置 vite-plugin-singlefile 输出至 ../deploy-agent/src/dashboard.html
    ├── scripts/
    │   └── verify-singlefile.mjs        # 构建后门禁检查（无外部资源引用、无原生 alert/confirm/title=、体积检查）
    └── src/
        ├── main.ts                      # Vue + Pinia 挂载入口
        ├── App.vue                      # 顶栏 + 侧边栏 + 主视图切换 + 全局模态框/浮层挂载点
        ├── styles/
        │   ├── tokens.css               # 亮/暗双主题 CSS 变量（原 a-head.html 变量）
        │   ├── base.css                 # 通用卡片、表格、按钮、徽章、表单网格样式
        │   └── collab.css               # 异地协同、拓扑画布、实况动效样式（原 a2-extra.css）
        ├── domain/                      # 【100% 纯函数层，原样移植，零 DOM 依赖】
        │   ├── servers.ts               # 地址规范化、分享口令编解码、导入解析
        │   ├── statusEval.ts            # 首屏状态判定、P1-P11 问题排序、磁盘/内存趋势计算
        │   ├── queue.ts                 # qPct, qSteps, qBars, qStatus, qTableRows
        │   ├── dbnums.ts                # isDesignDb, compareDbnums, uninitializedDbnums
        │   ├── rooms.ts                 # 房间过滤、排序、规则提取纯函数
        │   ├── config.ts                # 端口与项目配置校验纯函数
        │   ├── siteGate.ts              # siteCreateGate 站点向导闸门
        │   ├── sha256.ts                # 纯 JS SHA-256 与 2MB 分块二进制扫描 analyzeLocalSingleFile
        │   ├── upgrade.ts               # 版本对比、HMAC 请求头计算、升级进度格式化
        │   ├── collabPlan.ts            # validateCollabPlan, collabCandidates, mergeGroups, planSteps, collabRunSteps
        │   ├── collabTopo.ts            # topoLayout, topoEdges, topoEdgeState
        │   └── collabLive.ts            # livePollMs, liveFallback, liveMerge, liveEvents, collabGuideModel
        ├── services/
        │   └── apiClient.ts             # 统一请求客户端（多服务器 base、site 参数、Bearer token、401 自动唤起登录框）
        ├── stores/
        │   ├── uiStore.ts               # 当前激活页签 curView、深浅主题、侧边栏折叠、Toast 队列、Confirm Promise、Tooltip/Popover
        │   ├── fleetStore.ts            # 已保存服务器列表、当前目标服务器 activeBase 与当前站点 curSite、10s 巡检状态
        │   ├── statusStore.ts           # /v1/status 快照、15 分钟历史槽、服务版本对比缓存、正在运行的后台任务
        │   ├── logStore.ts              # 日志环形缓冲、来源/级别/搜索词、暂停状态與增量游标
        │   ├── dbnumsStore.ts           # 设计库列表、勾选集合、排序状态、房间门禁确认状态
        │   ├── roomsStore.ts            # 房间列表、所在库过滤、房间规则草稿与预览结果
        │   ├── configStore.ts           # 5 大设置分组表单状态、drift 差异表、保存/重部署动作
        │   ├── upgradeStore.ts          # 升级弹窗目标服务、本地文件/目录解析结果、升级密钥（仅内存）、上传与升级日志
        │   └── collabStore.ts           # 异地协同候选工程、5 步教学状态、4 步向导草稿、内存密钥、组状态快照与 2s/10s 实况引擎
        ├── components/
        │   ├── icons/
        │   │   ├── SvgSprite.vue        # 全套内联 SVG symbol 定义
        │   │   └── AppIcon.vue          # <AppIcon name="check" size="sm" />
        │   ├── common/
        │   │   ├── StatusPill.vue       # .st-pill (ok / warn / bad / off / dis)
        │   │   ├── AppTooltip.vue       # 全局自定义悬浮提示（替代原生 title）
        │   │   ├── AppPopover.vue       # 浮层菜单（服务更多操作、顶栏更多问题列表、配置漂移浮层）
        │   │   ├── AppToast.vue         # 右下角通知栈（支持操作按钮与 sticky）
        │   │   └── ConfirmModal.vue     # 异步 Promise 确认框（替代原生 confirm）
        │   └── layout/
        │       ├── TopHeader.vue        # 顶部品牌栏、7 页签导航、服务器/站点下拉、创建站点、主题切换、登录按钮
        │       ├── FleetSidebar.vue     # 左侧多服务器/多站点树列表、分享与导入入口
        │       ├── HeroStatusRow.vue    # 首屏状态结论、头号问题点名与一键修复、一键启动/停止/自检、增量同步开关
        │       ├── JobBanner.vue        # 正在执行的任务进度横幅
        │       └── FooterBar.vue        # 底部运行目录、组件版本与刷新周期状态栏
        ├── views/
        │   ├── overview/
        │   │   ├── OverviewView.vue     # 概览主视图
        │   │   ├── KpiCardsGrid.vue     # 服务、后端任务、磁盘、内存 4 张磁贴（含刻度条与迷你进度）
        │   │   ├── ServicesCard.vue     # 4 行服务状态表 + 自动重启开关 + 本地包对比入口
        │   │   ├── RoomSummaryCard.vue  # 概览页房间模型摘要卡
        │   │   └── LogCard.vue          # 实时合并日志面板（来源/级别/搜索/自动滚底）
        │   ├── queue/
        │   │   ├── QueueView.vue        # 增量任务主视图（4 张 KPI + 正在跑卡片 + 队列表 + 最近完成 + 怎么读）
        │   │   └── QueueRunningCard.vue # 正在跑的库（解析保存/目录依赖/生成模型三进度条 + 步骤条）
        │   ├── dbnums/
        │   │   └── DbnumsView.vue       # 设计库视图（搜索、表头排序、房间门禁提示、2000 库护栏、批量初始化/生成）
        │   ├── rooms/
        │   │   ├── RoomsView.vue        # 房间视图（搜索、所在库下拉、只看无构件、房间表）
        │   │   └── RoomRulePanel.vue    # 房间规则热配置与提取预览组件（Rooms 页与 Config 页共用！）
        │   ├── collab/
        │   │   ├── CollabView.vue       # 异地协同容器（根据 stage 切换列表/向导/组状态）
        │   │   ├── CollabOverview.vue   # 入口总览（KPI + 5 步快速教学向导 + 协同组卡 + 可组网工程表 + Broker 主机卡）
        │   │   ├── CollabWizard.vue     # 4 步组网向导（① 成员与 Broker → ② 分库与地址含拓扑预览 → ③ 预检 → ④ 下发进度）
        │   │   ├── CollabStatus.vue     # 组状态页（列表/拓扑切换、右栏正在同步五段进度、组定义卡、底部 10 分钟时间轴）
        │   │   └── CollabTopoCanvas.vue # 响应式拓扑画布组件（SVG 连线 + 飞点动画 + 机器分组框 + 节点卡片）
        │   ├── config/
        │   │   └── ConfigView.vue       # 设置视图（5 分组导航、表单网格、两边配置差异表、保存与重新部署）
        │   └── jobs/
        │       └── JobsView.vue         # 任务记录视图（任务历史表 + 选中任务输出终端面板）
        └── modals/
            ├── CreateSiteModal.vue      # 创建站点向导弹窗（含目标服务器探测、E3D 工程/MDB 下拉、端口预设、防火墙命令）
            ├── UpgradeModal.vue         # 版本对比与推送升级弹窗（5 页签、双栏属性对比、本地/远端暂存、HMAC 升级与回滚）
            ├── ServerConnectModal.vue   # 连接/编辑单台服务器弹窗
            ├── ShareSitesModal.vue      # 分享站点配置弹窗（勾选站点、回环 IP 替换提示、生成口令与链接）
            ├── ImportSitesModal.vue     # 粘贴链接/口令批量导入站点弹窗（含并发连通性探测预览）
            ├── TokenLoginModal.vue      # 账号密码登录弹窗（401 自动触发或手动切换账号）
            └── CollabOpModal.vue        # 异地协同危险操作确认框（解散组输入确认、移出成员、轮换全组密钥）
```

---

## 4. 关键技术设计细节

### 4.1 单文件构建与 `build.js` 门禁衔接
1. **Vite 单文件打包**：
   - 使用 `vite-plugin-singlefile` 配置 `inlinePattern: ['**/*.js', '**/*.css']`，`assetsInlineLimit: 100000000`，确保编译产物只有单个 HTML 文件。
   - 构建脚本将产物写入 `tools/deploy-dash/deploy-agent/src/dashboard.html`。
2. **门禁兼容（`build.js --write` / `build.js --check`）**：
   - 升级 `tools/deploy-dash/web/build/build.js`（或提供双模式）：
     - 继续对 `src/domain/` 下的纯函数执行语法与导出检查，保证 `node tools/deploy-dash/tests/web-unit.js` 100% 绿灯；
     - 检查最终 `deploy-agent/src/dashboard.html` 不含外部 `<script src="...">` 或 `<link rel="stylesheet" href="...">`、不含原生 `alert(` / `confirm(` / `prompt(`、不含原生 `title="` 属性，且磁盘文件与构建输出逐字节一致。

### 4.2 组件化带来的直接收益
1. **消除重复模板与同步 Bug**：
   - 例如「房间规则配置与预览」此前在 `view-rooms`（`rm-*` 前缀）和 `view-config`（`cfg-*` 前缀）中各写了一遍 DOM 和同步函数 `syncRoomsConfig(prefix)`；在 Vue 中直接抽象为同一个 `<RoomRulePanel v-model="ruleDraft" />` 组件，零 ID 冲突。
   - 例如「拓扑画布」在向导第 2 步「将组成的网」预览与组状态「拓扑实况」中直接复用同一个 `<CollabTopoCanvas :layout="layout" :edges="edges" :faces="faces" :reduced-motion="reducedMotion" />` 组件！
2. **原生 SVG + Vue 响应式拓扑渲染**：
   - 在 `CollabTopoCanvas.vue` 中直接用 `<svg :viewBox="...">` + `v-for="edge in edges" :key="edge.key"` 与 `<div v-for="node in layout.nodes" :key="node.key">` 绑定样式和坐标，Vue 的虚拟 DOM diff 天然按 `key` 原地更新属性，无需手写 200 行 `topoEnsureCard` / `topoEnsureEdge` / `topoDropMissing` DOM 操作代码，同时保留 `topoLayout` / `topoEdges` / `topoEdgeState` 纯函数供单测验证。
3. **响应式定时器与生命周期自动清理**：
   - 各视图专用的高频轮询（如拓扑视图的 2 秒 `activity` 轮询、小文件四步合成重放定时器、日志滚底监听）通过 Vue `onActivated` / `onUnmounted` 与 `watch(() => [uiStore.curView, collabStore.viewMode, document.hidden])` 自动启停和清理，彻底杜绝定时器泄漏和竞态覆盖。

---

## 5. 分阶段实施里程碑（M0 – M6）

### M0：脚手架搭建与 Domain 纯函数层 100% 抽离验证
- 在 `tools/deploy-dash/web-vue/` 初始化 Vue 3 + TypeScript + Pinia + Vite + `vite-plugin-singlefile` 工程。
- 将现有 20 个 JS 分片中的纯函数完整抽离至 `web-vue/src/domain/`，并建立桥接使 `node tools/deploy-dash/tests/web-unit.js` 直接针对 `domain/` 跑通全部现有断言（0 失败）。
- 打通 `npm run build` 生成单文件 `dashboard.html` 的流水线。

### M1：全局基础架构、设计令牌与外壳布局（Layout & Common）
- 迁移 `tokens.css`、`base.css`、`SvgSprite.vue`（全套内联图标）。
- 实现 `apiClient.ts`、`uiStore.ts`、`fleetStore.ts`。
- 实现通用基础设施组件：`StatusPill.vue`、`AppTooltip.vue`、`AppPopover.vue`、`AppToast.vue`、`ConfirmModal.vue`、`TokenLoginModal.vue`。
- 实现主外壳：`TopHeader.vue`、`FleetSidebar.vue`、`HeroStatusRow.vue`、`JobBanner.vue`、`FooterBar.vue`。

### M2：概览与日志页（Overview & Logs）+ 增量任务页（Queue）+ 任务记录页（Jobs）
- 实现 `statusStore.ts`、`logStore.ts`、`jobsStore.ts`。
- 完成 `OverviewView.vue`（4 张 KPI 磁贴、4 行服务状态表、单服务启停/重启/看门狗菜单、房间模型摘要卡、实时日志过滤与虚拟滚底面板）。
- 完成 `QueueView.vue`（增量同步暂停横幅、4 张队列 KPI、正在跑三进度条与步骤条、队列表、最近完成与耗时对比条）与 `JobsView.vue`。

### M3：设计库页（Dbnums）+ 房间页（Rooms）+ 设置页（Config）
- 实现 `dbnumsStore.ts`、`roomsStore.ts`、`configStore.ts`。
- 封装共用的 `<RoomRulePanel />` 组件（同时嵌入房间页与设置页）。
- 完成 `DbnumsView.vue`（含 5 列排序、2000 库上限护栏、房间缺口门禁勾选、一键初始化全部与生成模型）。
- 完成 `RoomsView.vue` 与 `ConfigView.vue`（含 5 分组滚动定位、两边配置差异表、只保存与保存并重部署）。

### M4：站点管理与版本推送升级模态框（Site & Upgrade Modals）
- 完成 `ServerConnectModal.vue`、`ShareSitesModal.vue`、`ImportSitesModal.vue`（含 URL `#import=` 与 `#token=` 自动消费）。
- 完成 `CreateSiteModal.vue`（含 `siteCreateGate` 分流、目标服务器探测、E3D 工程与 MDB 下拉读取、新建进度轮询与防火墙放行命令）。
- 完成 `UpgradeModal.vue`（含本地单文件 2MB 跨块 SHA-256 与版本提取、前端目录与整包目录对比、HMAC 签名上传、分步升级日志与一键回滚）。

### M5：异地协同全套视图与拓扑实况（Collab Overview / Wizard / Topology Live）
- 实现 `collabStore.ts`。
- 完成 `CollabOverview.vue`（含 4 张 KPI、5 步交互式快速组网教学向导、协同组卡片、可组网工程表、Broker 主机卡）。
- 完成 `CollabWizard.vue`（4 步向导：选成员与 Broker → 分库与地址 + 6 项实时前置校验 + `<CollabTopoCanvas>` 实时预览 → 预检 → 下发并激活流水线；完整支持 `create` / `add` / `edit` 三种模式）。
- 完成 `CollabStatus.vue`、`CollabTopoCanvas.vue` 与 `CollabOpModal.vue`（列表/拓扑切换、SVG 连线飞点与流动虚线动效、小文件 0/400/800/1400ms 四步合成回放、右栏五段进度、近 10 分钟 20 格时间轴、死信重试与增量任务跳转高亮）。

### M6：全量门禁测试、端到端走查与二进制打包验收
- 运行 `node tools/deploy-dash/tests/web-unit.js` 与 `Vitest` 组件测试，确保 100% 通过。
- 编译 `deploy-agent-dev.exe` 与 `deploy-dash-agent.exe`，运行 `cargo test --manifest-path tools/deploy-dash/Cargo.toml` 全套契约与 HTTP 集成测试（`http_api`、`sites_api`、`sites_create`、`broker_api`、`collab_api`）。
- 启动无头 Chrome 对 7 大主视图、亮/暗双主题、创建站点、版本升级、异地协同 4 步向导与拓扑实况进行全流程截图走查对拍。

---

## 6. 验收标准（Success Criteria）

- **SC-1（零外部依赖单文件）**：`deploy-agent/src/dashboard.html` 为单个自包含 HTML 文件，无任何外部 JS/CSS/字体/图片请求，断网内网环境可完整渲染全部页面与图标。
- **SC-2（功能与契约 100% 对齐）**：7 个主视图与 7 个模态框的所有 API 请求路径、查询串、请求体与现有协议（`PROTOCOL.md`）逐字段一致；密钥（升级密钥、协同共享密钥、Broker 口令）仅驻留 Pinia 内存，永不写入 `localStorage` / `sessionStorage`。
- **SC-3（单测与集成测试全绿）**：`web-unit.js` 全部现有纯函数单测 100% 通过；新增 Vue 组件单测通过；`deploy-dash` 工作空间下全部 Rust 集成测试 100% 通过。
- **SC-4（性能与体验提升）**：输入框打字、复选框勾选、拓扑 2 秒实况轮询、日志高频追加均由 Vue 细粒度响应式更新驱动，不再触发整块容器 `innerHTML` 重建，无输入框失焦或闪烁现象。
