# 任务清单：AIOS 部署面板网页面板 Vue 3 移植（Spec 048）

方案见 `plan.md`，规格见 `spec.md`。路径除写明的以外都相对 `tools/deploy-dash/`。

- `[x]` 已完成，`[ ]` 未完成。
- `[P]` 可以和同一里程碑里别的 `[P]` 任务并行（不改同一个文件，没有先后依赖）。
- M2 到 M6 先列到「做什么、动哪些文件」这一层，轮到那个里程碑开工时再细化：先读它要接替的旧分片，补齐走查场景，再拆。
- 每个里程碑的固定收尾：台账（`function-map.md`、`test-ledger.md`、`state-map.md`、`dom-contract.md`）填到这个里程碑；
  `mutations.mjs` 加不少于新用例 5% 的改坏项并跑通；代理模式和内嵌模式各跑一遍走查，请求对拍、截图对拍，结果记进 `acceptance/`；
  `verify-dom-contract.mjs --write`。下面不再逐个里程碑重复写。
- M1 出口起用 Goally 看板编排执行。看板上的任务（CT-n）比这里粗一点，每个标题后面的括号写了对应关系。每条看板任务有验收条件和一条能跑的检查命令，收口要带证据。
- 里程碑出口的判定命令：`node tools\deploy-dash\tests\walk-verdict.js <内嵌模式的结果目录> --milestone <M几>`，要过什么写在 `tests/walk-plan.json`。

## M0 基线和保护（已完成，2026-11-24；看板 CT-1）

- [x] T001 变基到 `origin/refactor @ dc288f4b9`
- [x] T002 [P] `specs/048-deploy-dash-vue/spec.md`；`docs/adr/ADR-106-….md`
- [x] T003 [P] 盘点脚本 `web-vue/scripts/inventory.mjs`、`scripts/lib/{legacy,survey}.mjs`、`scripts/lib/unit-trace.cjs`；四份台账骨架
- [x] T004 重建工程骨架：`web-vue/{package.json,package-lock.json,vite.config.ts,vitest.config.ts,tsconfig.json,eslint.config.js,index.html}`，`src/{main.ts,App.vue}`
- [x] T005 `web-vue/scripts/gate.mjs`：单文件、无外部资源、体积预算、两次构建一致
- [x] T006 `web-vue/src/domain/*.js`（13 个文件，260 个函数）、`scripts/domain-manifest.json`、`scripts/verify-domain-sync.mjs`
- [x] T007 [P] 对拍工具：`tests/walk-all.ps1`、`tests/web-walk.js` 的 `--reqlog`、`tests/reqlog-diff.js`、`tests/shot-diff.js`
- [x] T008 旧页面基线：`specs/048-deploy-dash-vue/acceptance/baseline/`、`acceptance/baseline-2026-11-24.md`
- [x] T009 CI：`.github/workflows/windows-tests.yml` 的 `deploy-dash-checks`
- [ ] T010 推送后确认 CI 上构建的产物和本机逐字节相同（要等推送；目前只在本地提交）

## M1 外壳与基础设施（已完成，2026-11-24；看板 CT-2、CT-3）

- [x] T101 在旧页面上补 M1 范围的走查：`tests/walk-shell.json`（38 条断言）；`tests/walk-all.ps1` 增加 `shell` 一轮和 `-Vue` 开关
- [x] T102 [P] 样式和图标搬运：`web-vue/scripts/sync-styles.mjs` 生成 `src/styles/{tokens,base,collab}.css` 和 `src/components/icons/SvgSprite.vue`；`styles:check` 接进 `npm run check`
- [x] T103 [P] `src/domain/{core,servers,status}.js` 的手写段：改成入参的函数；`scripts/verify-domain-sync.mjs` 认手写段里的 `import`
- [x] T104 `src/services/apiClient.ts`：站点路径改写、令牌、401、纪元（依赖 T103）
- [x] T105 [P] `src/stores/{uiStore,storageKeys,guarded}.ts`
- [x] T106 `src/stores/fleetStore.ts`（依赖 T104、T105）
- [x] T107 `src/stores/statusStore.ts` 的轮询与连接部分；`src/stores/jobsStore.ts` 的下任务（依赖 T106）
- [x] T108 `src/stores/boot.ts`：启动顺序、每秒的时刻、10 秒巡检、登录以后的重新同步（依赖 T106、T107）
- [x] T109 [P] 通用组件：`src/components/icons/AppIcon.vue`，`src/components/common/{ModalFrame,ConfirmModal,AppTooltip,AppPopover,AppToast}.vue`（依赖 T105）
- [x] T110 [P] 布局组件：`src/components/layout/{TopHeader,FleetSidebar,FooterBar,HeroStatusRow,JobBanner}.vue`（依赖 T106、T107）。`HeroStatusRow` 只接连接状态，`JobBanner` 只占位
- [x] T111 [P] `src/modals/TokenLoginModal.vue`；7 个视图的空容器 `src/views/*/*View.vue`
- [x] T112 `src/App.vue`、`src/main.ts`（挂在 `body` 上）、`index.html`（图标、主题脚本）、`src/compat/walkBridge.ts`；`scripts/gate.mjs` 随之调整，并增加「样式原样进产物」
- [x] T113 单测移植（旧单测分段 1、14、15、17）：`web-vue/tests/domain/shell.test.ts`、`tests/services/apiClient.test.ts`、`tests/stores/{fleetStore,statusStore,jobsStore}.test.ts`、`tests/components/{shell,overlays}.test.ts`
- [x] T114 改坏抽查：`web-vue/scripts/mutation-check.mjs`、`scripts/mutations.mjs`（13 处）
- [x] T115 对拍：`tests/reqlog-diff.js` 忽略预检请求、增加 `--paths`；代理模式下跑 `walk-shell.json`，请求对拍、截图对拍
- [x] T116 出口：内嵌模式跑一遍（38/38）；`tests/walk-plan.json`、`tests/walk-verdict.js`（出口判定）；`acceptance/m1-2026-11-24.md`；台账和方案进度；`verify-dom-contract.mjs --write`

没有在 M1 做、改到后面的：

- `StatusPill` 组件推到 M2，和服务表一起做（M1 没有用到它的地方）。
- 顶栏「异地协同」页签什么时候出现（M5）、「增量任务」页签上的角标（M2）。
- 顶栏和侧栏上通向 M4 弹窗的入口（创建站点、连接或导入、分享、编辑服务器）先接到 `uiStore.notYet()`，点了给一句说明。

## M2 概览与日志、增量任务、任务记录（已完成，2026-11-25；看板 CT-4 到 CT-11）

- [x] T201 在旧页面上补走查：增量任务页、日志的来源和级别筛选、任务输出（`tests/walk-overview.json`），更新基线。实际做的比这句多：概览首屏、四张卡、服务表和行菜单、日志、增量任务页、自检和任务记录、现场故障、都停着、一键启动、强行停止，47 条断言；旧页面两遍都是 47/47。同时加了结构对拍（`dom` 操作、`tests/dom-diff.js`、`walk-verdict.js` 第五项）
- [x] T202 `src/domain/status.js`、`queue.js` 手写段：本里程碑要用的改签名函数（`histNote`、`tickCells`、`diskTrend`、`noteStateSince`、`waitingMs`、`serviceWebUrl`、`plantUiLinks`、`hasWatchdogCap` 等）
- [x] T203 `src/stores/statusStore.ts` 补全：15 分钟历史（sessionStorage）、问题与首屏结论、通知、任务盯守与自检结论、服务动作（启停重启、打开网页）、增量同步开关、服务守护
- [x] T204 [P] `src/stores/logStore.ts`：日志缓冲（800 行）、来源、级别、关键字、增量游标、跟随滚动
- [x] T205 [P] `src/stores/jobsStore.ts` 补全：任务记录、任务输出、进行中的任务横幅
- [x] T206 [P] `src/composables/{usePolling,useLatest,useDocumentVisibility}.ts`
- [x] T207 `src/components/layout/HeroStatusRow.vue` 补全、`JobBanner.vue`；`src/components/common/StatusPill.vue`
- [x] T208 [P] `src/views/overview/{OverviewView,KpiCardsGrid,ServicesCard,ServiceRowMenu,RoomSummaryCard,LogCard}.vue`
- [x] T209 [P] `src/views/queue/{QueueView,QueueRunningCard}.vue`（含耗时对比条）；顶栏页签上的角标
- [x] T210 [P] `src/views/jobs/JobsView.vue`
- [x] T211 单测移植：旧单测分段 4–7、9、20、21，分段 8 里服务菜单的部分
- [x] T212 出口：`walk-watchdog.json`、`walk-plantui.json` 全部通过，`walk.json` 里概览相关的步骤通过，新补的场景通过。
      2026-11-25 内嵌模式通过，见 `acceptance/m2-2026-11-25.md`。出口前把走查改成每一轮清空模拟根里的任务记录和守护记录，
      用新增的 `tests/walk-baseline.ps1` 重录了旧页面五轮基线（为什么见 `acceptance/baseline-2026-11-24.md` 的「重录」一节）

没有在 M2 做、改到后面的：

- 分段 9 里 15 条房间门禁的用例（`roomGateText`、`syncRoomGate`）随设计库页在 M3 处置。
- 顶栏「异地协同」页签仍在 M5；三张顶栏截图的登记到那时去掉。

## M3 设计库、房间、设置（已完成，2026-11-25；看板 CT-12 到 CT-17）

- [x] T301 在旧页面上补走查：设计库的勾选、排序、生成；设置的保存和保存并重新部署（`tests/walk-settings.json`），更新基线。
      2026-11-25：另加了房间页的筛选和规则预览、设置页的分组导航和跨站点端口冲突，43 条断言；旧页面两遍都是 43/43，
      基线说明在 `acceptance/baseline-2026-11-24.md` 的追加一节
- [x] T302 [P] `src/stores/dbnumsStore.ts`、`src/views/dbnums/DbnumsView.vue`
- [x] T303 [P] `src/stores/roomsStore.ts`、`src/composables/useChunkedList.ts`、`src/views/rooms/{RoomsView,RoomRulePanel}.vue`（`RoomRulePanel` 用 `idPrefix` 保留 `rm-*` 和 `cfg-*` 两套 id）
      2026-11-25：属性叫 `prefix`；「所在库」弹层是 `components/pops/RoomsLibsPop.vue`。房间页这一半的 SC-7 已经量过（首屏 0.72 倍、输入筛选 0.87 倍），
      记录和为达标做的三处改动见 `acceptance/sc7-rooms-2026-11-25.md`，量法是 `tests/rooms-perf.ps1`
- [x] T304 `src/stores/configStore.ts`、`src/views/config/ConfigView.vue`：5 个分组的导航、两边配置差异表、只保存、保存并重新部署、跨站点端口冲突
      2026-11-25：等任务做完的 `waitJobDone` 放进了 `jobsStore`（M4 的向导和升级也要用）；数据库 IP 的缺省值 `defaultHostIp` 按新签名写进 `domain/servers.js`
- [x] T305 单测移植：旧单测分段 10、18、25，分段 8 里设置分组的部分
      2026-11-25：分段 10 移植 109 条、18 移植 27 条、25 移植 9 条，分段 8 里设置的 76 条（分段 8 只剩 M4 的 5 条）；
      `ledger-check.mjs --milestone M3` 通过，`mutations.mjs` 加了 m3-01 到 m3-21，`mutation-check.mjs --only m3` 21 处都被抓到
- [x] T306 出口：`walk.json` 里房间和设置相关的步骤通过；5000 间房达到 SC-7（首屏和输入筛选不超过旧页面的 1.2 倍）
      2026-11-25：内嵌模式出口判定通过（`walk-verdict.js … --milestone M3`），SC-7 在嵌入产物上 0.96 / 1.02 倍，记录见 `acceptance/m3-2026-11-25.md`

## M4 站点与升级弹窗（已完成，2026-11-25；看板 CT-18 到 CT-23）

- [x] T401 在旧页面上补走查：连接服务器、分享、导入（`tests/walk-servers.json`），更新基线。`walk.json` 第 76 步用 `button[onclick='openSiteModal()']` 找「创建站点」按钮，
      新页面没有内联事件属性：场景里这一步的选择器换成 `button[aria-label='创建站点']`（旧页面的按钮本来就带这个属性，旧页面不改），在旧页面上重跑确认结果不变。2026-11-24 已定按这个办法做
      2026-11-25：`walk-servers.json` 41 条断言，旧页面两遍 41/41、请求和结构一致，录进基线（servers 一轮）；换选择器后 main 一轮 32/33 + 8/8、请求和原基线一致。
      写场景时发现旧页面一处问题，记为 `legacy-changes.md` 的 L8
- [x] T402 [P] `src/modals/{ServerConnectModal,ShareSitesModal,ImportSitesModal}.vue`；`fleetStore` 补上分享、导入、编辑服务器；`stores/boot.ts` 的 `openPendingImport` 接到导入弹窗
      2026-11-25：侧栏、顶栏下拉框、设置页「换一台服务器…」、对比下拉框的「添加…」都接到真的弹窗；用例 `tests/stores/fleetShare.test.ts`（51 条）、
      `tests/components/serverModals.test.ts`（16 条）。新页面（代理模式）跑 `walk-servers.json` 41/41，请求和 6 份结构与基线一致。
      写用例时发现旧页面一处问题，记为 `legacy-changes.md` 的 L9
- [x] T403 `src/stores/siteStore.ts`、`src/modals/CreateSiteModal.vue`；`walkBridge.ts` 补上 `siteMode`、`createAndStartSite`
      2026-11-25：`f3-site.js` 逐个函数对照写进 `siteStore`（闸门、工程和 MDB 下拉、端口预设、首次配置和新建站点两条路、进度和完成页），弹窗只画和读写输入框（契约 C10）；
      顶栏「创建站点」和概览「开始配置…」接到向导。用例 `tests/stores/siteStore.test.ts`（分段 11 的 35 条、分段 13 的 98 条，同名）、
      `tests/components/createSite.test.ts`（8 条）。`walk.json` 第 102 步改了值就在同一步里读提示，新页面要下一拍才画出来：
      拆成改值和读提示两步，旧页面上重跑 main 一轮，结果和请求与基线相同
- [x] T404 `src/stores/upgradeStore.ts`、`src/modals/UpgradeModal.vue`：本地包解析、对比、签名上传、升级、回滚；移除服务器时清掉它的升级密钥和版本清单；
      编辑服务器改了地址时升级密钥跟着挪到新地址（`fleetStore.onServerEdit` 的 `moved` 钩子，在 `boot.ts` 登记）
      2026-11-25：四个旧分片逐个函数对照写进 `upgradeStore`，弹窗只画和读写输入框（契约 C10）；什么时候重画和旧实现一样，状态轮询里服务的运行状态变了也重画。
      升级密钥只在内存里（不进 store 的状态）；分块上传走 `apiClient.rawUpload`。服务行的版本标签、行菜单、「服务」卡片的「对比本地包…」
      「版本推送…」接到真的弹窗，三个入口在别的站点上置灰。用例 `tests/stores/upgradeStore.test.ts`（35 条）、`tests/components/upgrade.test.ts`（19 条），
      旧单测分段 8 的 5 条、分段 19 的 25 条、第 822 条按原名。新页面（代理模式）跑 main 一轮 33/33 + 8/8，两份请求记录和基线一致。
      顺带改正 M2 的一处不同：换服务器时旧实现会清掉「服务」标题旁那行摘要，新页面之前没清
- [x] T405 把 M1 接到 `uiStore.notYet()` 的入口全部接到真的弹窗
      2026-11-25：创建站点、开始配置、连接 / 导入 / 分享 / 编辑服务器、对比下拉框的「添加…」、版本标签、行菜单的「版本与升级…」、
      「对比本地包…」「版本推送…」都接到了真的弹窗，`src/` 里已经没有地方调 `notYet`（函数本身留着，M5 以后的占位还可以用）
- [x] T406 单测移植：旧单测分段 11、13、19，分段 8 里升级弹窗的部分，分段 17 留下的第 822 条
      2026-11-25：分段 11、13 已随 T403 移植（133 条）；分段 8 里升级弹窗的 5 条、分段 19 的 25 条、第 822 条已随 T404 移植。
      分段 19 里讲日志的 4 条（890–893）移到 `tests/stores/logStore.test.ts`。`ledger-check.mjs --milestone M4` 通过（已移植 672 行）；
      改坏抽查加了 M4 的 18 条（`scripts/mutations.mjs` 的 m4-01 到 m4-18，不少于新用例的 5%），全部被对应的用例抓到。
      先写的一条（首次配置写服务设置时去掉 `site: ''`）没有用例抓得到：还没配置过的服务器上当前站点一定是默认站点，
      改了看不出不同，换成了「新站点建好后读配置读成默认站点的」
- [x] T407 出口：`walk.json` 的创建站点全流程通过，`walk2.json` 全部通过，新补的场景通过
      2026-11-25：内嵌模式出口判定通过（`walk-verdict.js … walk-m4-embedded2 --milestone M4`）：`walk.json` 33/33、`walk2.json` 8/8、`walk-servers.json` 41/41，
      之前的五份场景没有退步，记录见 `acceptance/m4-2026-11-25.md`。查截图时定位了旧页面的 L1（撑宽页面的是顶栏页签行）

没有在 M4 做、改到后面的：

- 顶栏「异地协同」页签仍在 M5。shell 一轮三张顶栏截图、main 一轮 `w14-dark`、`w15-phone`、`w24-jobs-after` 的登记到那时去掉；
  `w03-overview`（模拟日志）、`w19c-back-default`（侧栏的悬停提示）另有原因，到时按那一次的结果重写。

## M5 异地协同（已完成，2026-11-25；看板 CT-24 到 CT-29）

- [x] T501 在旧页面上写 `tests/walk-collab.json`（总览、向导四步、组状态的列表和拓扑、实况），录基线
      2026-11-25：56 条断言（总览和 5 步教学向导、新建、组状态和三个操作弹窗、拓扑实况、改分库 / 地址、加成员），旧页面两遍 56/56、请求和 7 份结构一致。
      用三台独立的模拟代理（`walk-all.ps1` 在 collab 一轮另起两个）；中继的三个接口和密钥用的随机数在场景里处理；`reqlog-diff.js` 加 `--writes-by-origin`
      （下发时各成员并发），和组定义里两个时刻只比键一起登记在 `walk-plan.json` 的 `reqlog`。见 `acceptance/baseline-2026-11-24.md` 的 M5 一节
- [x] T502 `src/stores/collabStore.ts`：总览、向导草稿、组状态、实况引擎；共享密钥和 Broker 口令只在内存
      2026-11-25：逐个函数对照 `j-collab.js`、`j3-collab-live.js` 里碰状态和网络的部分；改签名的 18 个函数写进 `domain/collabPlan.js` 的手写段。
      状态是一份不做深层响应的普通对象，改完 `render()`，重画时机和旧实现一样；密钥只在模块私有的 `secrets` 里。页面输入框按契约 C10 由协同页登记读写
      （`bindCollabDom`），操作弹窗开关复用 `uiStore.showModal` / `hideModal`。`tests/stores/collabStore.test.ts` 28 条。写用例时发现旧页面的 L10、确认 L11，
      新页面保持同样的表现（见 `legacy-changes.md`）
- [x] T503 [P] `src/views/collab/{CollabView,CollabOverview,CollabWizard,CollabStatus,CollabTopoCanvas}.vue`；`src/modals/CollabOpModal.vue`；顶栏「异地协同」页签的显隐
      2026-11-25（看板 CT-26）：总览和 5 步教学向导、四步向导、操作弹窗、页签显隐和 `collabStore.boot()` 已接上；外壳按旧的外壳键重建，
      旧实现只在外壳画出来时拼一次的部分在组件 setup 里取快照，输入框的 value 属性用 `v-value-attr` 只在挂上时写一次；
      拓扑挂载移植到 `views/collab/topoMount.ts`（分库预览已用）。`tests/components/collabWizard.test.ts` 17 条，其中 6 条按旧断言原名。
      组状态（`CollabStatus`、拓扑实况）在 CT-27
      2026-11-25（看板 CT-27）：组状态的顶栏、指标、成员列表和展开、最近同步 / 正在同步、组定义、拓扑和详情条、实况条写完；
      拓扑的布局和连线随重画算并记进 `s.topoCache`，`CollabTopoCanvas.vue` 在重画后用 `topoMount.ts` 就地更新（轮询时元素不重建），
      减少动态效果时不流动、不显示飞点。`tests/components/collabStatus.test.ts` 9 条，其中 3 条按旧断言原名
- [x] T504 单测移植：旧单测分段 22、24
      2026-11-25（看板 CT-28）：分段 22 已移植 8 行、不动 105 行，分段 24 已移植 6 行、不动 23 行，没有未处置（`ledger-check.mjs --milestone M5`）。
      查照搬函数 `collabRunDeploy`、`collabPrecheck` 请求的 5 条文本断言留在 `web-unit.js`（理由写在台账）；四步合成重放经
      `collabStore.probe` 按旧样例移植。`mutations.mjs` 加 m5-01 到 m5-16，全部被对应用例抓到（抓漏的两项先补严了用例）
- [x] T505 出口：`walk-collab.json` 通过；拓扑实况轮询时节点和连线原地更新、动画不重启；开启减少动态效果时没有动画
      2026-11-25：内嵌模式出口判定通过（`walk-verdict.js … walk-m5-embedded --milestone M5`）：`walk-collab.json` 56/56，之前的 8 份场景没有退步，
      请求连 `/v1/collab` 一起比都一致，结构逐行相同；原地更新和减少动态效果由 `collabStatus.test.ts` 看着。记录见 `acceptance/m5-2026-11-25.md`

## M6 切换与清理（除 T604 外已完成，2026-11-26；看板 CT-30 到 CT-35；T604 对应的 CT-36 标为不在本次范围）

- [x] T601 全量对拍：内嵌模式下跑全部场景、请求对拍（不加 `--paths`）、截图对拍；用旧页面建好的浏览器资料夹直接打开新页面，验证存储兼容
      2026-11-26 全量对拍通过（`walk-verdict.js … walk-m6-embedded --milestone M6`）：九份场景不比基线差，请求不限接口全部一致，结构一致，
      截图超容差的 3 张登记了原因；走查工具补了 SC-1、SC-8 的走查部分（`web-walk.js --netlog`、`--storage`，判定第 6、7 项）。
      存储兼容通过（`walk-verdict.js … walk-m6-storage --milestone M6-storage`）：新加 `storage-compat.ps1` 和 storage 一轮（`walk-compat-old.json`、
      `walk-compat-new.json`），基线是旧页面换旧页面的对照跑两遍录的；关掉浏览器重开和同一个标签页刷新两种都跑了。记录见 `acceptance/m6-2026-11-26.md`
- [x] T602 源码里不再有 `notYet(` 的调用；`verify-dom-contract.mjs --final` 通过；`test-ledger.md` 没有「未处置」
      2026-11-26：`ledger-check.mjs --final && verify-dom-contract.mjs --final && npm.cmd run check` 全绿。「不再调 notYet」由 `overlays.test.ts` 扫源码看着；
      新加 `modalFocus.test.ts`：8 个弹窗逐个查焦点圈定、焦点归还、Esc 关闭（SC-9）；`data-upgrade-key` 是旧页面也没有的备选选择器，结论写进 `dom-contract.md`，
      名单里标 `absentInLegacy`；改坏抽查加 m6-01 到 m6-03。记录见 `acceptance/m6-2026-11-26.md`
- [x] T603 切换提交：`gate.mjs --write` 把产物写进 `deploy-agent/src/dashboard.html`；CI 的一致性检查换成 `gate.mjs --check`
      2026-11-26：切换提交 `30a1c0dda` 只动 `dashboard.html`（现在是 `f3d4fd05d4c1ab60`）和 `windows-tests.yml`，回滚就是回退它；`gate.mjs --check` 通过。
      正常编出的代理跑全部场景和全量对拍一样（`walk-m6-switched`），偶发截到的一个悬停提示登记在 `walk-plan.json`。记录见 `acceptance/m6-2026-11-26.md`
- [ ] T604 （不在本次执行范围，等观察期以后由你安排）清理提交：删 `web/build/`、`verify-domain-sync.mjs`、`sync-styles.mjs`；`tests/web-unit.js` 按台账删掉已移植的断言，取函数的来源改指 `web-vue/src/domain/`；
      更新 `DASHBOARD-DESIGN.md` 和 `changelog.md`
      2026-11-26 合入主线时先做了弃用标记（你定了：合入后默认用 Vue 版，旧的作为 deprecated）：旧 `build.js` 的 `--write` / `--check` 拒绝执行，
      `DASHBOARD-DESIGN.md`、ADR-106、`changelog.md` 记了一笔。删除仍等观察期
- [x] T605 Rust 全量测试，经 `output\ops\with-build-lock.ps1`
      2026-11-26：切换以后 `cargo test --offline --locked --workspace`（tools/deploy-dash）经构建锁跑完，16 段 869 条通过、0 失败、
      3 条本来就标了 `#[ignore]` 的要真实环境。输出存在 `acceptance/rust-test-2026-11-26.txt`
- [x] T606 验收报告（看板 CT-35）：九条验收标准逐条写怎么验、重跑的命令和结果；各里程碑验收记录的索引；没做的和留给你定的事
      2026-11-26：`acceptance/final-2026-11-26.md`。SC-7 在最终产物上重量了房间页（每边 9 遍时六次里有两次输入筛选超过 1.2 倍，如实写了；每边 21 遍时三次都在 1.02 倍以内，判定按推荐改成 21 遍，可以改回），补了日志追加和拓扑轮询期间
      输入框不丢焦点的两条用例和改坏抽查 m6-04、m6-05；切换以后重跑了一遍存储兼容。`plan.md` 升到 v2.8，补了 M5、M6 的进度
