# AIOS 部署面板（deploy-dash）网页面板 Vue 3 移植方案（Spec 048）

- **版本**：v2.10，2026-11-26。v2 已经批准（plannotator，无批注）；v2.1 到 v2.8 是 M0 到 M6 实施中按实测结果和你后来的决定做的更新；v2.9 是切换以后为「数据管理」页（ADR-109）放开的依赖规矩和体积预算；v2.10 是加「项目管理」页（ADR-108）带来的页签、样式和走查出口。v1 原稿存在 `drafts/plan-v1.md`，改动见文末「修订记录」。
- **工作树**：`D:\work\plant-code\old\wt92-dash-vue\gen-model`
- **分支**：`feat/048-deploy-dash-vue`，基于 `origin/refactor @ dc288f4b9`（2026-11-24 已从 `1970f4906` 变基，T001）。
- **最终产物**：`tools/deploy-dash/deploy-agent/src/dashboard.html`。单文件，`server.rs` 用 `include_str!` 内嵌，Rust 端不改。
- **数字出处**：§2 的数字由 `web-vue/scripts/inventory.mjs` 在变基后的工作树上量出，随时可以重跑。
- **进度**：M0 到 M6 已完成，2026-11-26 切换到新页面（`30a1c0dda`），同日随 feat/048 合入主线，此后网页默认是 Vue 版、旧页面标为弃用，见 §5；九条验收标准的结果在
  `acceptance/final-2026-11-26.md`；逐项任务在 `tasks.md`。清理提交（M6 第 3 步）等观察期以后，不在本次里。M1 出口起，执行过程在 Goally 看板上逐条认领、跑检查、带证据收口。

---

## 0. 需要先定的 9 个决策

每项都给了默认选项，后文按默认选项写。不同意哪一项，直接在那一行批注，我按你的选择改后面的章节。

| 编号 | 要定什么 | 默认选项 | 备选 | 选默认的理由 |
|---|---|---|---|---|
| D1 | 路线 | 整体重写，M6 一次切换；之前旧页面照常发布 | 渐进替换：Vue 做外壳，旧脚本逐个视图退场 | 旧页面在 M6 前一行不改，线上没有风险；代价是切换那一下要靠对拍把关。如果旧面板这段时间还要持续加功能，应改选备选 |
| D2 | 过渡期旧面板怎么管 | 只收缺陷修复；每个改动记进 `legacy-changes.md`，在对应里程碑移植 | 完全冻结；或不限制 | 上游这几天就有 2 个面板提交，不立规矩新旧会越走越远 |
| D3 | 构建产物 | 继续提交 `dashboard.html`，关闭压缩 | 压缩后提交；或不提交、构建时生成 | Rust 构建不依赖 Node；不压缩时 diff 可读，两条分支改不同组件多数能自动合并 |
| D4 | `domain/` 的文件形式 | 纯 JS 的 ES 模块，函数体逐字节照搬，类型由编译器从 JS 推断 | 改写成 TS | 「原样保留」可以用脚本逐字节核对；`web-unit.js` 现有的取函数方式还能用 |
| D5 | 走查场景 | 4 份场景先修到在旧页面上跑通并录成基线（已做，见 §2.4），之后不再为适配新页面而改；新页面保留它们依赖的 id、属性、类名和 12 个全局名 | 改写场景去适配新页面 | 这是唯一能原样跨过重写的现成保护 |
| D6 | 视图和弹窗的显隐 | 常驻 DOM，用 `.hidden` 类切换 | `v-if` 加 `<KeepAlive>` | 和旧行为一致，切页不丢草稿；场景就是按 `.hidden` 判断显隐的 |
| D7 | 样式 | 旧 CSS 原样搬成全局样式，类名不改，本期不用 scoped | 拆进各组件的 scoped 样式 | 结构和类名不变，截图才能逐像素对拍 |
| D8 | 现有 `web-vue/` 脚手架 | 按本方案重建；已写的 7 个视图模板里的标记可以复用 | 在现有脚手架上接着做 | 现有脚手架是另一套架构，见 §2.7 |
| D9 | 依赖版本 | 用 2026-11-24 的最新稳定版做候选，M0 验证通过后写死在锁文件里 | 沿用 v1 写的 Vite 6、Pinia 2 | v1 的版本号已经落后两个大版本 |

---

## 1. 目标与范围

### 1.1 要解决的问题

旧面板由 `web/build/` 下的 20 个 JS 分片、一份标记、两份样式拼成单个 HTML。问题有三个：

1. 740 个顶层函数和 130 个顶层 `let` 共用一个作用域，跨文件隐式耦合。
2. 视图靠拼 HTML 字符串和按 id 改 DOM 来维护（`innerHTML =` 48 处、`setHtml(` 44 处），容易丢焦点、状态不同步。
3. 7 个视图、8 个弹窗和各种浮层平铺在 1,025 行的 `b-body.html` 里，没有组件边界。

### 1.2 目标

- 用 Vue 3 组件和 Pinia store 重写视图层和状态层。
- 纯逻辑函数逐字节照搬进 `domain/`，不改写。
- 对用户、对代理接口、对浏览器里已保存的数据，行为都不变。

### 1.3 不做的事

- 不改 Rust 端：路由、接口、协议都不动。
- 不做新旧页面并存或灰度开关（那需要改 Rust 路由）。
- 不改视觉设计，不改文案，不加新功能。
- 不引入 UI 组件库、路由库、请求库、工具库。运行时依赖只有 `vue` 和 `pinia`。v2.9 起有一个例外：「数据管理」页的 SurrealQL 编辑器用 CodeMirror 6（§3.1、ADR-109）。
- 不把 `web-unit.js` 整体改写成 Vitest。保留下来的部分继续用原来的写法。

### 1.4 约束

1. 单文件、零外部请求，断网可用。
2. 纯逻辑函数的函数体与旧分片逐字节一致，由脚本核对（§3.4）。
3. 测试保护不留空档：M6 之前旧页面和它的 1265 条断言原封不动；M6 切换时，每条旧断言都有记录在案的去向（§4.2）。
4. 页面契约不变（§3.6）：元素 id、`data-*`、状态类、存储键、无障碍属性。
5. 不用原生 `alert`、`confirm`、`prompt` 和原生 `title` 提示；尊重 `prefers-reduced-motion`。

---

## 2. 现状盘点

### 2.1 规模

| 项 | 数量 |
|---|---|
| JS 分片 | 20 个，15,069 行 |
| 样式 | `a-head.html` 538 行，`a2-extra.css` 480 行 |
| 标记 | `b-body.html` 1,025 行 |
| 拼好的 `dashboard.html` | 17,137 行，867,703 字节 |
| 顶层函数 | 740 个（含 1 个类） |
| 顶层状态 | `let` 130 个；`const` 48 个，其中 5 个当可变状态用 |
| 元素 id | 446 个 |
| 内联事件处理 | 标记里 166 处，脚本生成的标记里 9 处 |
| 视图 / 弹窗 | 7 个 / 8 个 |
| `await api(` 调用点 | 84 处 |
| 单测 `tests/web-unit.js` | 4,892 行，运行时 1265 条断言，当前全部通过 |
| 走查场景 | 4 份，238 步 |

### 2.2 函数分三类

- **照搬**：不读写顶层可变状态，不碰 DOM、存储、网络，也不拼 HTML 字符串。只用定时器做等待的算在内；用 `URL`、`TextEncoder`、`crypto` 这类浏览器和 Node 都有的运行时全局的也算在内。
- **改签名**：逻辑是纯的，只是读了顶层状态或 `location` 这类环境值。把读到的东西改成入参后进 `domain/`。
- **重写**：碰 DOM、存储、网络，或者拼 HTML 字符串。由 store、组件和模板取代。

| 分片 | 行数 | 函数 | 照搬 | 改签名 | 重写 |
|---|---:|---:|---:|---:|---:|
| `c0-servers.js` | 1,584 | 80 | 13 | 8 | 59 |
| `c1-core.js` | 549 | 41 | 20 | 2 | 19 |
| `c2-status.js` | 1,897 | 119 | 50 | 18 | 51 |
| `c3-actions.js` | 446 | 33 | 3 | 4 | 26 |
| `d-dbnums.js` | 239 | 17 | 4 | 1 | 12 |
| `d2-rooms.js` | 565 | 41 | 24 | 1 | 16 |
| `e-jobs.js` | 132 | 6 | 0 | 0 | 6 |
| `e2-queue.js` | 331 | 23 | 16 | 0 | 7 |
| `f-svc.js` | 52 | 5 | 0 | 2 | 3 |
| `f2-config.js` | 1,014 | 46 | 12 | 1 | 33 |
| `f3-site.js` | 917 | 45 | 5 | 1 | 39 |
| `g1-sha256.js` | 385 | 16 | 16 | 0 | 0 |
| `g-upgrade-open.js` | 365 | 15 | 4 | 2 | 9 |
| `g2-upgrade-cmp.js` | 589 | 19 | 0 | 1 | 18 |
| `g3-upgrade-exec.js` | 572 | 15 | 2 | 0 | 13 |
| `h-upgrade-progress.js` | 30 | 4 | 0 | 0 | 4 |
| `i-init.js` | 170 | 2 | 0 | 0 | 2 |
| `j-collab.js` | 3,234 | 188 | 76 | 22 | 90 |
| `j2-collab-topo.js` | 653 | 12 | 9 | 0 | 3 |
| `j3-collab-live.js` | 1,345 | 13 | 6 | 2 | 5 |
| **合计** | **15,069** | **740** | **260** | **65** | **415** |

按函数体行数算：照搬 4,440 行，改签名 622 行，重写 8,876 行。也就是说，能原样带走的是三成左右的代码，其余要重写。v1 写的「领域纯函数 100% 原样保留」只对这 260 个函数成立。

分类口径：用 `build.js` 自带的作用域分析器按自由变量做静态分析，调用关系按传递闭包算。每个函数的分类和原因列在 `function-map.md`，个别函数需要人工改判时在那里改。

### 2.3 现有单测

`web-unit.js` 不按模块导入函数。它用正则从 `web/build/*.js` 的源码里取函数文本，放进 23 个 vm 上下文执行，DOM、请求、存储都是假的。按每条断言实际调用到的旧函数归类：

| 类别 | 断言数 | 占比 |
|---|---:|---:|
| 只调用了「照搬」类函数 | 570 | 45% |
| 调用了「改签名」类函数 | 69 | 5% |
| 调用了「重写」类函数 | 548 | 43% |
| 没有调用函数，查的是标记、样式、源码或文档的文本 | 78 | 6% |

有 178 条断言用的是前一条算出的结果，本身没有调用函数，按前一条归类，所以各类数字有十位数以内的误差。

要移植的三类断言按里程碑分布如下。分段号是 `web-unit.js` 里 `// ── … ──` 小标题的顺序；逐条的台账在 `test-ledger.md`。

| 里程碑 | 对应分段 | 改签名 | 改写 | 文本 |
|---|---|---:|---:|---:|
| M1 外壳 | 1、14、15、17 | 34 | 73 | 1 |
| M2 概览、任务 | 4–7、9、20、21 | 28 | 109 | 11 |
| M3 设计库、房间、设置 | 10、18、25 | 2 | 138 | 7 |
| M4 站点、升级 | 11–13、19 | 2 | 150 | 10 |
| M5 异地协同 | 22–24 | 0 | 9 | 10 |
| 跨 M2–M4 | 8（服务菜单、设置分组、升级弹窗混在一段里） | 3 | 69 | 39 |
| **合计** | | **69** | **548** | **78** |

### 2.4 走查场景和它依赖的页面契约

走查由 `tests/web-walk.js` 驱动无头 Chrome，按 4 份场景执行：`walk.json` 135 步、`walk2.json` 40 步、`walk-plantui.json` 22 步、`walk-watchdog.json` 41 步。238 步里有 95 步在页面里执行 JS。场景对页面的依赖有限而且明确：

- 92 个元素 id（旧页面共 446 个）。
- 6 个 `data-*` 属性。
- 16 个类名，其中 `hidden`、`active`、`on`、`off` 等用来判断状态。
- 12 个页面全局名，用得最多的是 `getActiveToken()`（29 处）和 `curSite`（8 处）。
- 场景会临时替换 `window.fetch`，用来记录和改写页面发出的请求。

完整名单在附录 A。场景没有覆盖异地协同页、分享弹窗和导入弹窗，增量任务页也没有断言（用到的 id 里没有 `q-*`、`collab-*`、`site-share-*`、`site-import-*`）。缺口清单在 `acceptance/baseline-2026-11-24.md`。

**这些场景在 M0 之前已经跑不通。** 提交 `a33eb9254`（2026-11-23）把令牌框改成了账号密码登录，场景没有跟着改，登不进去，`walk.json` 只过 8/50。T008 只修了三份场景里登录的那几步，其余没动。修完后旧页面的基线是 61/62：`walk.json` 32/33、`walk2.json` 8/8、`walk-plantui.json` 6/6、`walk-watchdog.json` 15/15。剩下的一条是旧页面自己在手机宽度下横向溢出（视口 390，页面宽 400）。

### 2.5 浏览器里存的数据

旧页面用 9 个 localStorage 键和 1 个 sessionStorage 前缀，名单在附录 B。其中 `aios_agent_token` 存的是访问令牌。升级密钥、协同共享密钥、Broker 口令不落盘。

### 2.6 现有门禁和 CI

`build.js` 现有的检查见 §4.1 的对照表。CI 在 `.github/workflows/windows-tests.yml` 的 `deploy-dash-checks` 里依次跑 `node --check tests/web-walk.js`、`build.js --check`、`web-unit.js`。Node 版本是 22，没有安装依赖的步骤。

### 2.7 v1 时期 `web-vue/` 脚手架的状态（T004 已重建）

下面是重建之前的情况，留作记录。T004 已按本方案重建工程；旧的模板、store、样式挪到了 `drafts/scaffold-v0/`，后面的里程碑可以复用其中的标记。

- `src/domain/` 里是 20 个旧分片的逐字节拷贝，包含全部 DOM 代码和 `i-init.js`。
- `stores/dashboardStore.ts` 通过 `window.__getDashboardRuntimeState()` 和 `window.switchView()` 与旧运行时双向同步。`QueueView.vue` 把旧标记连同原来的 id 搬进模板，事件转调 `window.toggleQueue()`。这是让旧脚本继续改 DOM 的做法，和本方案相反。
- `package.json` 的构建脚本调用 `scripts/assemble-singlefile.mjs`，这个文件不存在。工程里没有 `vite.config.ts`、`main.ts`、`App.vue`，没有锁文件。
- `node_modules` 是指向 `D:\work\plant-code\old\plant-collab-monitor\node_modules` 的目录联接，借的是另一个项目的依赖。

---

## 3. 目标架构

### 3.1 技术栈

| 包 | 版本 | 用途 |
|---|---|---|
| `vue` | 3.5.46 | 运行时，`<script setup lang="ts">` |
| `pinia` | 4.1.0 | 状态 |
| `vite` | 8.3.8 | 构建 |
| `@vitejs/plugin-vue` | 6.0.11 | 编译单文件组件 |
| `vite-plugin-singlefile` | 2.3.4 | 把 JS、CSS 内联进一个 HTML |
| `typescript` / `vue-tsc` | 6.0.3 / 3.3.14 | 类型检查。没有用 TS 7：`typescript-eslint` 8.74 要求 TS 低于 6.1 |
| `vitest` / `@vue/test-utils` / `happy-dom` | 5.1.1 / 2.6.0 / 21.0.4 | store 和组件测试 |
| `eslint` / `eslint-plugin-vue` / `typescript-eslint` | 10.15.0 / 10.12.1 / 8.74.0 | 源码层门禁 |
| `acorn` / `globals` | 8.19.0 / 17.14.0 | 盘点和同步脚本解析旧分片；ESLint 的全局名表 |
| `@codemirror/state` / `view` / `commands` / `language` / `autocomplete` / `search` | 6.7.6 / 6.44.0 / 6.11.2 / 6.13.1 / 6.20.4 / 6.7.3 | 运行时：「数据管理」页的 SurrealQL 编辑器（v2.9，ADR-109） |
| `@lezer/highlight` / `@surrealdb/lezer` | 1.2.5 / 1.1.0 | 运行时：编辑器的高亮标记、SurrealQL 语法 |

这组版本已在 M0 装好并跑通全部门禁，锁在 `package-lock.json` 里。`@vue/devtools-api` 8.2.1 是 `pinia` 4 的必需对等依赖，一并写死。

编辑器那两行是 v2.9 加的：只能在 `src/views/data/sqlEditor.ts` 里引（§3.3）；连带装进来的 `@lezer/common`、`@lezer/lr`、`@codemirror/streamparser`、`style-mod`、`w3c-keyname`、`crelt`、`@marijn/find-cluster-break` 不直接引。15 个运行时包的许可证全文放在 `index.html` 开头的注释里随产物走，仓库里另有 `web-vue/THIRD-PARTY-NOTICES.md`；升级这些包要把两处一起重新生成。

- `package.json` 里版本写死，不带 `^`。`package-lock.json` 进库。安装只用 `npm.cmd ci`。
- Node：CI 用 22（`eslint` 10 要求不低于 22.13）。本机现在是 26.1。
- 命令一律写 `npm.cmd`。这台机器的 PowerShell 执行策略不允许运行 `npm.ps1`。

### 3.2 目录

```text
tools/deploy-dash/
├── deploy-agent/src/dashboard.html   # 发布产物。M6 之前由旧 build.js 生成，M6 起由 gate.mjs 写入
├── web/build/                        # 旧分片。M6 之前不动，M6 清理提交里删除
├── tests/                            # web-unit.js、web-walk.js、场景；新增对拍工具
└── web-vue/
    ├── index.html
    ├── package.json  package-lock.json  .nvmrc
    ├── vite.config.ts  vitest.config.ts  tsconfig.json  eslint.config.js
    ├── scripts/
    │   ├── lib/                      # 旧分片的静态分析、盘点计算、单测跟踪，供下面几个脚本共用
    │   ├── domain-manifest.json      # domain 照搬哪些名字
    │   ├── dom-contract.json         # 页面契约名单和实现进度
    │   ├── inventory.mjs             # 盘点：函数分类、断言分类、契约名单，生成台账骨架
    │   ├── gate.mjs                  # 产物门禁：静态检查，--check，--write
    │   ├── verify-domain-sync.mjs    # domain 函数与旧分片逐字节一致（M6 清理时删除）
    │   ├── sync-styles.mjs           # 样式和图标从旧分片原样生成并校验（M6 清理时删除）
    │   ├── mutation-check.mjs  mutations.mjs   # 改坏抽查：故意改坏一处实现，确认对应用例会失败
    │   └── verify-dom-contract.mjs   # 契约里的 id、data-*、类名在模板里都还在
    ├── tests/                        # Vitest
    │   └── domain/   stores/   components/
    └── src/
        ├── main.ts
        ├── App.vue
        ├── compat/walkBridge.ts      # 走查用的 12 个全局名。唯一允许往 window 上挂东西的文件
        ├── styles/                   # tokens.css  base.css  collab.css，旧 CSS 原样搬运
        ├── domain/                   # 纯 JS 的 ES 模块，见 §3.4
        ├── services/apiClient.ts
        ├── composables/              # usePolling  useLatest  useDocumentVisibility  useChunkedList
        ├── stores/                   # 11 个 store，见 §3.5；另有 boot.ts（启动顺序与全页循环）、guarded.ts、storageKeys.ts
        ├── components/
        │   ├── icons/                # SvgSprite  AppIcon
        │   ├── common/               # StatusPill  AppTooltip  AppPopover  AppToast  ConfirmModal  ModalFrame（弹窗的外框）
        │   └── layout/               # TopHeader  FleetSidebar  HeroStatusRow  JobBanner  FooterBar
        ├── views/
        │   ├── overview/             # OverviewView  KpiCardsGrid  ServicesCard  ServiceRowMenu  RoomSummaryCard  LogCard
        │   ├── queue/                # QueueView  QueueRunningCard
        │   ├── dbnums/               # DbnumsView
        │   ├── rooms/                # RoomsView  RoomRulePanel（设置页共用）
        │   ├── collab/               # CollabView  CollabOverview  CollabWizard  CollabStatus  CollabTopoCanvas
        │   ├── config/               # ConfigView
        │   └── jobs/                 # JobsView
        └── modals/                   # CreateSite  Upgrade  ServerConnect  ShareSites  ImportSites  TokenLogin  CollabOp
```

组件和 store 的名字以这棵树为准，全文不再出现别的叫法。

### 3.3 分层规则

| 层 | 可以依赖 |
|---|---|
| `domain/` | 只能依赖同目录文件。不引 `vue`、`pinia`，不碰浏览器全局 |
| `services/` | `domain/` |
| `composables/` | `vue` |
| `stores/` | `services/`、`domain/`、`composables/` |
| `components/`、`views/`、`modals/` | `stores/`、`domain/`、`composables/` |
| `compat/` | `stores/`、`services/`、`domain/`，只做转出 |

由 ESLint 的 `no-restricted-imports` 按目录配置来把关。

v2.9 起另有一条：`@codemirror/*`、`@lezer/*`、`@surrealdb/*` 只许 `views/data/sqlEditor.ts` 引，组件单测里把它换成假的。「数据管理」页的纯函数放在 `stores/dataModel.ts`，不放视图目录：`dataStore` 要用它们，而 `stores/` 不许引 `views/`。

### 3.4 domain 层：照搬，加同步检查

260 个「照搬」类函数按主题分到 13 个文件，它们用到的 9 条顶层常量声明一并照搬，共 269 个名字。照搬哪些名字记在 `scripts/domain-manifest.json`。

| domain 文件 | 来自 | 名字数 |
|---|---|---:|
| `servers.js` | `c0-servers.js` | 14 |
| `core.js` | `c1-core.js` | 20 |
| `status.js` | `c2-status.js`、`c3-actions.js` | 55 |
| `dbnums.js` | `d-dbnums.js` | 4 |
| `rooms.js` | `d2-rooms.js` | 30 |
| `queue.js` | `e2-queue.js` | 16 |
| `config.js` | `f2-config.js` | 12 |
| `siteGate.js` | `f3-site.js` | 5 |
| `sha256.js` | `g1-sha256.js` | 16 |
| `upgrade.js` | `g-upgrade-open.js`、`g3-upgrade-exec.js` | 6 |
| `collabPlan.js` | `j-collab.js` | 76 |
| `collabTopo.js` | `j2-collab-topo.js` | 9 |
| `collabLive.js` | `j3-collab-live.js` | 6 |

**写法约束。** 为了让同步检查和 `web-unit.js` 的取函数方式都能用：

1. 只用顶格写的 `export function` 和 `export const`。不用 `export default`、`export { }`、重新导出。
2. `import` 只引同目录文件，一行一条。
3. 模块顶层没有副作用。
4. 函数名在整个 `domain/` 里唯一。

**同步检查 `verify-domain-sync.mjs`。** 每个 domain 文件开头是一段 `<auto-generated>`，由脚本按清单从 `web/build/*.js` 逐字节取出声明、加上 `export` 生成；模块之间的 `import` 也由它按引用关系推出来。校验时重新生成一遍，和磁盘上的比对，不一致就失败。它有两个作用：证明照搬是真的；旧分片里这些函数一旦被改（缺陷修复、上游合入），CI 立刻失败，同一个提交里运行 `npm.cmd run domain:sync` 同步过来。自动生成段后面可以接手写的代码。检查跑到 M6 旧分片删除为止。

**改签名的 65 个函数。** 轮到所属里程碑时，以显式入参的形式写在 domain 文件的自动生成段后面，并在 `function-map.md` 的「去向」里登记新签名。它们不参加逐字节比对，改用 Vitest 按原用例重测。

**严格模式。** ES 模块按严格模式执行，旧分片是普通脚本。旧门禁已经保证没有隐式全局变量。其余差异（`this`、`arguments`）用 ESLint 的 `no-invalid-this`、`prefer-rest-params` 在 `domain/` 上扫一遍，命中的函数人工确认。

**类型。** 不对 `domain/` 开 `checkJs`，因为照搬的代码不允许为了过类型检查而改函数体。未定义名字由 ESLint 的 `no-undef` 把关，允许的全局名和分类用的是同一份名单。TS 代码直接导入这些 JS 文件，`allowJs` 让编译器从 JS 推断类型，不另外生成声明文件。

**不进 domain 的纯函数。** 30 个只拼 HTML 字符串的纯函数（如 `qRowHtml`、`roomsRowHtml`、`collabStepTipHtml`）由模板取代，已计入「重写」。

### 3.5 状态与并发

**11 个 store。**

| store | 主要接管 | 职责 |
|---|---|---|
| `uiStore` | `c1-core`、`c3-actions` | 当前视图、主题、侧栏折叠、通知队列、确认框、提示与菜单 |
| `fleetStore` | `c0-servers` | 服务器列表与持久化、当前目标（服务器加站点）、纪元、站点清单、10 秒巡检 |
| `statusStore` | `c2-status`、`f-svc` | 状态轮询快照、15 分钟历史、首屏结论、服务动作、服务守护 |
| `logStore` | `c3-actions` | 日志缓冲（保留 800 行）、来源、级别、关键字、增量游标、跟随滚动 |
| `jobsStore` | `e-jobs` | 任务记录、任务输出、进行中的任务横幅 |
| `dbnumsStore` | `d-dbnums` | 库列表、勾选、排序、初始化与生成 |
| `roomsStore` | `d2-rooms` | 房间清单、筛选、规则草稿与预览 |
| `configStore` | `f2-config` | 设置表单、两边配置差异、保存与重部署 |
| `siteStore` | `f3-site` | 创建站点向导：闸门、工程与 MDB 下拉、新建进度 |
| `upgradeStore` | `g-*`、`h-*` | 版本对比、本地包解析、上传、升级、回滚。升级密钥只在内存 |
| `collabStore` | `j-*` | 协同总览、向导草稿、组状态、实况引擎。密钥只在内存 |

130 个顶层 `let` 逐个去向哪里，记在 `state-map.md`（T003 出骨架，各里程碑填实）。去向只有四种：某个 store 的字段、组件局部状态、模块内私有变量、删除（比如只为省 DOM 写入而存在的缓存）。

**并发规则。** 旧代码靠纪元计数器丢弃迟到的响应：`switchEpoch` 出现 176 次，另有十余个序号计数器。新代码把它收成 6 条规则：

- **S1 单一切换入口。** 切换服务器或站点只走 `fleetStore.switchTarget(base, token, site)`，它把 `fleetStore.epoch` 加一。对应旧的 `switchTargetServer`。
- **S2 请求带纪元。** `apiClient` 的请求默认绑定当前目标，发出时记下纪元；响应回来时纪元已变，就抛出 `StaleResponse`。它不是普通错误，不弹提示。显式指定了服务器或站点的请求（跨服务器探测、和另一台对比、导入预览）不绑定纪元，用 `useLatest` 保证只采纳最后一次的结果。
- **S3 写状态前过守卫。** store 的异步动作统一用 `guarded()` 包一层，由它吞掉 `StaleResponse`。动作里不手写忽略错误的 `try/catch`。
- **S4 切换即清。** 纪元变化时，各 store 清掉属于旧目标的数据。旧代码里散落的重置语句集中到各 store 的 `resetForTarget()`。
- **S5 轮询不重叠。** `usePolling` 在上一次完成后再排下一次。周期和暂停条件逐个照抄旧实现，清单记在 `state-map.md` 的轮询一节。标签页是否可见由 `useDocumentVisibility` 提供，它监听 `visibilitychange` 写进一个 ref。
- **S6 大对象不做深层代理。** 轮询快照、房间行、库列表、日志行、协同实况一律用 `shallowRef` 整体替换。传给 `domain/` 函数的是原始对象。

**显隐。** 7 个视图和 8 个弹窗常驻 DOM，用 `.hidden` 类切换。视图第一次被切到时才取数，和旧行为一致。契约里的元素（附录 A）不用 `v-if` 控制显隐。

**大列表。** 房间表沿用分批渲染（`useChunkedList`），模拟数据可到 5000 间。日志保留 800 行。性能指标见 SC-7。

### 3.6 页面契约

新页面必须保持以下 9 条。前 6 条由走查场景依赖，名单在附录 A。

- **C1 元素 id。** 附录 A 的 92 个 id 必须保留，含义不变。其余旧 id 默认也保留，删掉的在 `dom-contract.md` 里登记原因。复用的组件用 `idPrefix` 属性保留原来的两套 id，比如 `RoomRulePanel` 的 `rm-*` 和 `cfg-*`。
- **C2 `data-*` 属性。** `data-view`、`data-act`、`data-svc`、`data-pop-act`、`data-site`、`data-upgrade-key`，取值不变。
- **C3 类名。** `hidden`、`active`、`on`、`off`、`warn`、`bad`、`err` 表示状态。`pop-item`、`seg-btn`、`site-kid`、`site-kid-name`、`site-kid-tag`、`st-pill`、`toast`、`wd-line`、`why` 是场景用来定位的。
- **C4 单例浮层。** `#pop`（菜单）、`#tip`（提示）、`#toasts`（通知栈）各只有一个。
- **C5 全局名。** 12 个，只在 `compat/walkBridge.ts` 里挂到 `window`。函数：`getActiveToken`、`api`、`loadAgentInfo`、`switchView`、`isLocalServiceRunning`、`createAndStartSite`。只读取值：`curSite`、`siteRows`、`agentInfo`、`siteMode`、`curView`。对象：`Tip`，带 `hide()`。
- **C6 请求走 `window.fetch`。** `apiClient` 每次调用时取 `window.fetch`，不在模块加载时缓存引用，不用 XHR。否则场景替换 `window.fetch` 就不起作用。
- **C7 存储键。** 附录 B 的键名和值的格式不变。
- **C8 主题。** 主题在 `document.documentElement` 上的表示方式照旧。
- **C9 无障碍。** 8 个弹窗保留 `role="dialog"`、`aria-modal`、焦点圈定、关闭后焦点归还。禁用的操作用 `aria-disabled` 加 `data-tip` 说明原因。
- **C10 输入框的值以页面上的为准（M1 新增）。** 场景会直接改输入框的 `value`、不派发 `input` 事件。表单输入框不用 `v-model`，动手那一刻从元素上读值。详见 `dom-contract.md`。

`verify-dom-contract.mjs` 静态检查 C1–C3 的名单在模板里都还在，缺一个就失败。

### 3.7 安全规则

- 禁止 `v-html`、`innerHTML`、`outerHTML`、`insertAdjacentHTML`，ESLint 报错级。旧代码靠约 357 处 `esc()` 防注入，新代码靠模板插值的自动转义。
- 所有动态的 `href`、`src` 经过 `domain/` 的 `safeUrl`。
- 升级密钥、协同共享密钥、Broker 口令只放在 store 的内存里：不持久化，不进 URL，不进日志。访问令牌沿用旧行为，存 `aios_agent_token`。
- 分享链接、导入口令、其他代理返回的文本都按不可信内容处理，只走插值。

### 3.8 构建与产物

- `vite.config.ts` 要点：`outDir` 是 `web-vue/dist`；`minify: false`、`cssMinify: false`；不拆分代码块，不生成 sourcemap；`target` 取 `es2022`。
- 不把 `outDir` 指到 `deploy-agent/src`。那是 Rust 源码目录，一旦带上 `emptyOutDir` 会被清空。
- `gate.mjs` 负责产物这一层：`dist/` 里只有一个 HTML；没有外部的 `<script src>`、`<link href>`、`@import`、`url()`；只有 LF，没有 BOM；体积不超预算；连续构建两次逐字节相同。`--check` 比对 `dist/index.html` 和 `dashboard.html`；`--write` 把前者拷成后者。
- 体积预算在 M0 量出空壳的底数后写进 `gate.mjs`，目标是不超过现在的 1.5 倍（约 1.3 MB）。v2.9 起放到 2.4 MB：「数据管理」页加了 CodeMirror（不压缩约 0.94 MB），仍不压缩，`dashboard.html` 照旧能看 diff、能自动合并（ADR-109，你 2026-11-26 选的）；加完是 2,254,742 字节。产物里的样式和源样式逐字比对那一项，源样式加上手写的 `styles/data.css`（第四份，旧页面没有它）和 `styles/project.css`（第五份，v2.10）；加完「项目管理」页是 2,290,688 字节。
- M6 之前，`dashboard.html` 仍由旧 `build.js` 生成，Vue 产物只在 `web-vue/dist/`，不进库。`tools/deploy-dash/.gitignore` 加上 `web-vue/node_modules/` 和 `web-vue/dist/`。
- 开发联调：`tests/mock-root.ps1` 准备模拟根目录，起模拟代理（走查脚本缺省连 18691 端口），`npm.cmd run dev` 把 `/v1` 代理过去。

---

## 4. 门禁与测试

### 4.1 旧门禁由什么接替

| `build.js` 现有检查 | 新的接替 |
|---|---|
| `node --check` 语法 | `vite build` 和 `vue-tsc --noEmit` |
| 未定义名字（AST 作用域分析，含内联事件） | `.vue` 和 `.ts`：`vue-tsc`。`domain/*.js`：ESLint `no-undef` |
| 顶层函数、标识符重名 | ES 模块自身报错；`domain/` 另由同步检查保证全目录唯一 |
| `byId('x')` 在标记里有对应 id | 不再适用。改为 `verify-dom-contract.mjs` |
| 标记里 id 重复 | `verify-dom-contract.mjs` 顺带统计模板里的静态 id |
| 没有 `alert`、`confirm`、`prompt` | ESLint `no-alert` 和 `no-restricted-globals` |
| 没有原生 `title` | ESLint `vue/no-restricted-static-attribute`、`vue/no-restricted-v-bind`，以及禁止给 `.title` 赋值 |
| 类名没有对应样式（提醒） | 保留为提醒，脚本比对模板里的类名和 CSS 选择器 |
| 产物逐字节一致 | `gate.mjs --check` |
| （新增）没有外部资源 | `gate.mjs` |
| （新增）不直接写 HTML | ESLint `vue/no-v-html`，禁用 `innerHTML` 等属性 |
| （新增）`domain/` 不碰浏览器 | ESLint `no-restricted-globals`，只对 `src/domain/` 生效 |
| （新增）照搬的函数没被改动 | `verify-domain-sync.mjs` |
| （新增）不往 `window` 上挂东西 | ESLint 禁止在 `src/compat/` 之外给 `window` 的属性赋值 |
| （新增）样式和图标没被改动 | `sync-styles.mjs` 核对源样式和旧分片逐字节一致；`gate.mjs` 核对产物里的样式和源样式一致 |

这些检查都作用在源码上。v1 打算在构建产物里查 `title=` 和 `alert(`，但模板编译后属性变成了渲染函数里的对象键，在产物里大多查不到。

### 4.2 单测迁移

| 类别 | 断言数 | 怎么处置 |
|---|---:|---|
| 照搬 | 570 | 留在 `web-unit.js`，M6 之前一个字不改。M6 清理时把取函数的来源从 `web/build/` 改指 `domain/` |
| 改签名 | 69 | 函数进 `domain/` 时，在 `web-vue/tests/domain/` 里按原用例名重写。旧断言留到 M6 |
| 改写 | 548 | 按原用例名在 Vitest 里重写。请求次序、守卫、状态流转写成 store 测试；文字、置灰、显隐写成组件测试 |
| 文本 | 78 | 逐条处置。查文档的保留；查 CSS 的改指新的 CSS 文件；查标记的改成契约检查或组件测试；查旧 JS 写法的改成行为测试，或登记删除理由 |

- **台账 `test-ledger.md`。** 一行一条旧断言：名字、类别、涉及的旧函数、去向、新测试的文件和用例名、状态。骨架由 `inventory.mjs` 生成。M6 的出口要求台账里没有「未处置」的行。
- **用例名沿用旧断言的名字**，方便在台账里对上。
- **移植质量抽查。** 每个里程碑抽 5% 的新用例，故意改坏实现，确认它会失败。对应宪法第 VI 条「若回退到旧写法就会红」。脚本是 `web-vue/scripts/mutation-check.mjs`，改坏项记在 `scripts/mutations.mjs`。
- **M6 之前 `web-unit.js` 不动。** 旧页面还在发布，这 1265 条断言仍然护着它。

### 4.3 走查对拍

- **基线。** 已录（2026-11-24）：旧页面 61/62。结果、请求记录、截图和截图波动表在 `acceptance/baseline/`，说明在 `acceptance/baseline-2026-11-24.md`。旧页面跑了两遍，断言结果完全相同。
- **先补场景，再写代码。** 每个里程碑开工前，先在旧页面上把本里程碑范围的走查步骤补齐并跑通。缺口见 §2.4，M5 需要新写 `walk-collab.json`。
- **代理模式（日常用）。** `vite preview` 托管构建产物，把 `/v1` 代理到模拟代理；`web-walk.js` 用 `--var AGENT_URL=…` 指过去。个别依赖页面地址的步骤在这种模式下可能不过，名单在 T007 确认后固定下来。
- **内嵌模式（里程碑出口用）。** 临时把 Vue 产物写进 `dashboard.html`，经 `with-build-lock.ps1` 编出模拟代理，跑完用 `git checkout` 还原。出口以这种模式的结果为准。
- `tests/walk-all.ps1` 把准备模拟根目录、起代理、起 Chrome、跑场景、收结果串成一条命令，分轮跑。守护那一轮用 `deploy-agent-dev --mock`，因为场景要注入的故障只有它认；其余的轮用 `deploy-dash-agent --mock`。
- **出口判定。** `tests/walk-plan.json` 写明每一轮跑哪些场景，以及每个里程碑的出口要过哪些轮、请求比哪些接口、哪些截图差异已经登记了原因。`tests/walk-verdict.js <结果目录> --milestone <M几>` 按它判定一次走查：跑的是当前的构建产物（比 sha256）、断言不比基线差、请求一致、截图超差的都已登记、页面结构不一样的都已登记，五项全过退出码才是 0。没登记的截图超差算不过，这样 SC-6 要求的「逐张登记原因」就有了去处。
- **结构对拍（M2 起）。** 截图只能说明「看起来一样」，契约 C1–C3 要的是「元素、类名、属性一样」。场景里新加一种 `dom` 操作，把指定的几块页面规整成文本存下来（数字换成 `#`，属性和类名排序，藏着的元素只记一行，规则写在 `web-walk.js` 里），`tests/dom-diff.js` 拿新页面的和旧页面基线的逐行比。M2 以后新补的场景都带这一项；早先录的几轮（main、plantui、watchdog、shell）基线里没有结构记录，不比。

### 4.4 请求对拍

`web-walk.js` 增加 `--reqlog <文件>`，通过 CDP 记录发往 `/v1/` 的每个请求：方法、路径、排序后的查询串、请求体。`tests/reqlog-diff.js` 比对新旧两份日志：

- 写请求（GET 以外）：逐条比对，顺序、路径、查询串、请求体都要一致。
- 读请求：按「方法、路径、查询键的集合」比对，新页面不得出现旧页面没有的组合，也不得缺少。轮询的次数不比。
- 时间戳、随机数、签名这类每次都变的字段只比有没有，不比值；路径里的任务号不比具体的数。
- 浏览器替跨源请求发的预检（OPTIONS）不是页面自己发的，先后也没有定数，不参加比对。
- 里程碑期间用 `--paths <正则>` 只比已经做完的接口（没做到的页面不会发它们的请求）；M6 全量对拍时不加。
- 旧页面自己跑两遍，四个场景的请求记录按这套规则比都一致，说明规则不会误报。

### 4.5 截图对拍

场景里每个 `shot` 步骤的截图和基线逐像素比对，`tests/shot-diff.js` 输出差异比例。基线里有 40 张截图，含亮色和暗色主题、1440×900 和 390×844 两种尺寸。

旧页面自己跑两遍，截图也不逐像素相同：页面上有时刻、任务号和日志。两遍之间任务记录页差 2.5%，带日志面板的概览差 0.6% 到 0.85%，其余大多在 0.5% 以内。所以每张图允许的差异是「阈值加这张图自己的波动」，波动表在 `acceptance/baseline/shot-noise/`。阈值见 SC-6。

### 4.6 CI

`deploy-dash-checks` 在现有步骤之后增加：`npm.cmd ci`、lint、类型检查、Vitest、构建、`gate.mjs` 的静态检查、`verify-domain-sync.mjs`、`verify-dom-contract.mjs`。现有三步保留到 M6。M6 的切换提交把一致性检查从 `build.js --check` 换成 `gate.mjs --check`。

---

## 5. 里程碑

依赖关系：M0 之后是 M1，M1 之后是 M2；M3、M4、M5 在 M2 之后可以并行；M6 最后。

M1 到 M5 每个里程碑都按同一个流程走：先在旧页面上补走查步骤并更新基线；写 store 和组件，同时按台账移植用例；代理模式下跑场景、请求对拍、截图对拍；出口用内嵌模式跑一遍，结果记进 `acceptance/`。

### M0 基线和保护

这一阶段不写任何界面，也不改旧页面。

| 编号 | 任务 | 主要文件 | 依赖 |
|---|---|---|---|
| T001 | 变基到当前 `origin/refactor` | 整个分支 | 无 |
| T002 | 补 `spec.md`，内容取自本文件 §1 和 §6；写 ADR「部署面板引入 Vue 3 与 Vite 构建链」 | `specs/048-deploy-dash-vue/spec.md`、`docs/adr/` | T001，可并行 |
| T003 | 盘点脚本入库，重跑并更新 §2；生成 `test-ledger.md`、`state-map.md`、`dom-contract.md` 的骨架 | `web-vue/scripts/inventory.mjs`、`specs/048-deploy-dash-vue/` | T001，可并行 |
| T004 | 重建工程骨架：依赖写死版本并生成锁文件；`vite`、`vitest`、`tsconfig`、`eslint` 配置；空壳应用能构建出单文件 | `web-vue/` | T001 |
| T005 | `gate.mjs`，并证明两次构建逐字节一致、CI 与本机一致 | `web-vue/scripts/gate.mjs` | T004 |
| T006 | 把 260 个函数照搬进 `domain/`；`verify-domain-sync.mjs` | `web-vue/src/domain/`、`web-vue/scripts/` | T004 |
| T007 | 对拍工具：`walk-all.ps1`、`web-walk.js` 的 `--reqlog`、`reqlog-diff.js`、`shot-diff.js` | `tools/deploy-dash/tests/` | T001，可并行 |
| T008 | 录旧页面基线；列出走查覆盖的缺口 | `specs/048-deploy-dash-vue/acceptance/baseline/` | T007 |
| T009 | CI 增加 `web-vue` 的步骤 | `.github/workflows/windows-tests.yml` | T004–T006 |

**进度（2026-11-24）**：T001 到 T009 都已完成。还差一项要等推送后才能确认：CI 上构建出的产物和本机逐字节相同（空壳应用在本机的 sha256 开头是 `a48334bac0b20d42`）。

T008 的两点说明：为了在这棵工作树里编 Rust，建了目录联接 `D:\work\plant-code\old\wt92-dash-vue\vendor`，指向 `D:\work\plant-code\old\vendor`，和 wt91 的做法一样；`tests/` 下改了 `web-walk.js`（加 `--reqlog`，不加这个参数时行为不变）和三份场景的登录步骤，新增了 `walk-all.ps1`、`reqlog-diff.js`、`shot-diff.js`。

T004 的做法：原来的 `web-vue/node_modules` 是目录联接，用 `cmd /c rmdir` 只删了联接本身（用 `Remove-Item -Recurse` 会把另一个项目的依赖清掉）。`src/domain/` 里那 20 个和旧分片相同的拷贝已删除；旧的模板、store、样式挪到了 `drafts/scaffold-v0/`。

出口：

- `web/build/` 和 `dashboard.html` 相对变基后的基线没有任何改动；`build.js --check` 和 `web-unit.js`（1265 条）照旧通过。
- 空壳应用连续构建两次逐字节相同，CI 上的产物和本机的相同。
- 同步检查通过；基线包齐全；三份台账骨架已生成。
- `vite-plugin-singlefile` 在 Vite 8 上可用。不可用就在 `gate.mjs` 里自己做内联：构建只产出一个 JS 和一个 CSS，内联逻辑很短。

### M1 外壳与基础设施

- **范围。** 样式搬运；图标；`apiClient`（站点路径改写、令牌、401、纪元）；`uiStore`；`fleetStore`（含 10 秒巡检和站点清单）；启动顺序（`#token=` 和 `#import=` 的消费排在第一个请求之前）；通用组件；`TokenLoginModal`；`TopHeader`、`FleetSidebar`、`FooterBar`；7 个视图的空容器；`walkBridge.ts`；主题切换。
- **单测移植。** 分段 1、14、15、17。
- **出口。** 令牌登录、切视图、切主题、侧栏站点清单、切换服务器和站点这些走查步骤在新页面上通过。切换后迟到的响应被丢弃的用例通过。

**进度（2026-11-24）**：M1 已完成，出口通过。新补的场景 `walk-shell.json`（38 条断言）在旧页面、新页面代理模式、新页面内嵌模式下都是 38/38；M1 做完的接口上请求和基线一致；14 张截图 11 张在容差内，3 张顶栏整条的差异已登记（缺 M2 的角标和 M5 的页签）。旧单测分段 1、14、15、17 移植了 107 条，1 条推到 M4；Vitest 共 223 条；13 处改坏全部被抓到。详见 `acceptance/m1-2026-11-24.md`。

### M2 概览与日志、增量任务、任务记录

- **范围。** `statusStore`（轮询、15 分钟历史、首屏结论）；`HeroStatusRow`、`KpiCardsGrid`、`ServicesCard`、`ServiceRowMenu`、`RoomSummaryCard`；`logStore` 和 `LogCard`；`jobsStore`、`JobBanner`、`JobsView`；`QueueView`、`QueueRunningCard`，包括变基带进来的耗时对比条。
- **单测移植。** 分段 4–7、9、20、21，以及分段 8 里服务菜单的部分。
- **出口。** `walk-watchdog.json` 和 `walk-plantui.json` 全部通过；`walk.json` 里概览相关的步骤通过；新补的增量任务页场景通过。

**进度（2026-11-25）**：M2 已完成，出口通过（内嵌模式）。`walk-shell.json` 38/38、`walk-overview.json` 47/47、`walk-plantui.json` 6/6、
`walk-watchdog.json` 15/15，`walk.json` 里 M2 要的 13 条全过；请求一致；overview 一轮 17 张截图全在容差内，19 份结构记录和基线相同。
旧单测分段 4–7、9、20、21 和分段 8 的服务菜单移植完（分段 9 的房间门禁 15 条随设计库页推到 M3）；Vitest 共 523 条；21 处改坏全部被抓到。
出口前发现模拟环境带着历史（任务记录、守护记录），走查改成每一轮清空，旧页面基线重录。详见 `acceptance/m2-2026-11-25.md`。

### M3 设计库、房间、设置

- **范围。** `dbnumsStore` 和 `DbnumsView`；`roomsStore`、`RoomsView`、`RoomRulePanel`；`configStore` 和 `ConfigView`（5 个分组的导航、两边配置差异表、只保存、保存并重新部署、跨站点端口冲突）。
- **单测移植。** 分段 10、18、25，以及分段 8 里设置分组的部分。
- **出口。** `walk.json` 里房间和设置相关的步骤通过；5000 间房达到 SC-7。

**进度（2026-11-25）**：M3 已完成，出口通过（内嵌模式）。新补的 `walk-settings.json` 43/43，`walk.json` 里 M3 要的 14 条全过，
之前的四份场景没有退步；请求一致；settings 5 份、overview 19 份结构记录和基线相同；超容差的截图都登记了原因。
5000 间房时新页面（嵌在代理里）的首屏和输入筛选是旧页面的 0.96 倍和 1.02 倍。旧单测分段 10、18、25 和分段 8 的设置部分移植完；
 Vitest 共 817 条；21 处改坏全部被抓到。房间表为了达到 SC-7 加了行缓存、重画时整体换表身。详见 `acceptance/m3-2026-11-25.md`。

### M4 站点与升级弹窗

- **范围。** `ServerConnectModal`、`ShareSitesModal`、`ImportSitesModal`；`siteStore` 和 `CreateSiteModal`；`upgradeStore` 和 `UpgradeModal`（本地包解析、对比、签名上传、升级、回滚）。
- **单测移植。** 分段 11、13、19，以及分段 8 里升级弹窗的部分。
- **出口。** `walk.json` 的创建站点全流程通过；`walk2.json` 全部通过；新补的分享和导入场景通过。

**进度（2026-11-25）**：M4 已完成，出口通过（内嵌模式）。`walk.json` 整份 33/33（创建站点全流程在内）、`walk2.json` 8/8、新补的 `walk-servers.json` 41/41，
之前的五份场景没有退步；除了异地协同以外的接口请求一致；overview 19 份、settings 5 份、servers 6 份结构记录和基线相同；超容差的截图都登记了原因
（顶栏还缺「异地协同」页签；旧页面整段重画侧栏带出来的一个悬停提示；模拟日志随时刻变）。旧单测分段 11、13、19 和分段 8 的升级部分移植完；
Vitest 共 1083 条；18 处改坏全部被抓到。查截图时定位了旧页面的 L1：撑宽页面的是顶栏页签行。详见 `acceptance/m4-2026-11-25.md`。

### M5 异地协同

- **范围。** `collabStore`；`CollabOverview`（含 5 步教学向导）；`CollabWizard`（4 步，支持新建、加成员、改分库地址三种模式）；`CollabStatus`；`CollabTopoCanvas`；`CollabOpModal`；实况引擎。
- **单测移植。** 分段 22、24。这一块的逻辑大多是「照搬」类，要移植的断言只有 19 条。
- **出口。** 新写的 `walk-collab.json` 通过；拓扑实况轮询时节点和连线原地更新，动画不重启；开启减少动态效果时没有动画。

**进度（2026-11-25）**：M5 已完成，出口通过（内嵌模式）。新补的 `walk-collab.json` 56/56，之前的八份场景不比基线差；
请求连 `/v1/collab` 一起比，九份场景全部一致；overview 19 份、settings 5 份、servers 6 份、collab 7 份结构记录和基线相同；超容差的两张截图登记了原因。
拓扑实况轮询时卡片和连线就地更新、不重建，系统要求减少动态效果时不流动。旧单测分段 22、24 移植完；Vitest 共 1144 条；
16 处改坏全部被抓到。写新页面时又发现旧页面三个问题（L10 到 L12），新页面保持同样的表现。详见 `acceptance/m5-2026-11-25.md`。

### M6 切换与清理

1. **全量对拍。** 内嵌模式下跑全部场景、请求对拍、截图对拍；用旧页面建好的浏览器配置直接打开新页面，验证存储兼容。
2. **切换提交。** 只做两件事：`gate.mjs --write` 把 Vue 产物写进 `dashboard.html`；CI 的一致性检查换成 `gate.mjs --check`。回滚就是回退这一个提交。
3. **清理提交。** 观察期过后再做，观察期多长由你定，建议至少经过一次真实部署。内容：删除 `web/build/` 和同步检查；`web-unit.js` 按台账删掉已移植的断言，取函数的来源改指 `domain/`；更新 `DASHBOARD-DESIGN.md`（第 19、20 节的文件指向，新增一节讲 Vue 架构和开发联调）和 `changelog.md`。
4. **Rust 全量测试**，经 `with-build-lock.ps1`。

**进度（2026-11-26）**：M6 的第 1、2、4 步已完成；第 3 步（清理提交）按 v2.3 的决定等观察期以后，不在本次里。
全量对拍通过：九份场景不比基线差（287 条断言过 286 条，没过的是 L1），请求不限接口全部一致，结构一致，超容差的截图登记了原因；
走查工具补了 SC-1、SC-8 的检查。存储兼容通过。切换提交是 `30a1c0dda`，`dashboard.html` 现在是 `f3d4fd05d4c1ab60`；
切换后用正常编出的代理跑全部场景和全量对拍一样，Rust 测试 869 条通过、0 失败。Vitest 共 1155 条；改坏抽查加了 m6-01 到 m6-05。
SC-7 的输入筛选在最终产物上完整量了六次，两次超过 1.2 倍（1.30、1.27）、四次在 1.05 倍以内，54 遍合在一起是 1.08 倍，每边改量 21 遍时三次都在 1.02 倍以内；判定按推荐改成每边 21 遍，SC-7 记为通过（可以改回）。SC-6 登记的 4 张截图等你确认。
九条验收标准的结果见 `acceptance/final-2026-11-26.md`，M6 的过程见 `acceptance/m6-2026-11-26.md`。

**合入主线（2026-11-26）**：feat/048 并入 `origin/refactor` 后合入主线。你定了：合入后默认用 Vue 版，旧页面作为弃用（deprecated）。
旧 `build.js` 的 `--write` / `--check` 改为拒绝执行并提示改用 `gate.mjs`，免得有人用旧页面盖掉 Vue 版；旧分片在观察期内只留作同步检查的来源
和 `web-unit.js` 的断言对象，不再加功能。第 3 步（清理提交）照旧等观察期以后。

方案批准后，按宪法的要求把各里程碑拆成带文件路径、标明能否并行的 `tasks.md`。

---

## 6. 验收标准

| 编号 | 标准 | 怎么验 |
|---|---|---|
| SC-1 | 产物是单个自包含的 HTML，运行时没有任何外部请求 | `gate.mjs`；走查里核对资源请求只有同源的 `/v1/*` |
| SC-2 | 发给代理的请求和旧页面一致 | §4.4 的请求对拍没有差异 |
| SC-3 | 走查场景不改就能通过 | 基线里的 4 份场景加上新补的场景，在新页面上的结果不比旧页面差（基线是 61/62），场景文件相对基线没有改动 |
| SC-4 | 测试保护没有缺口 | `test-ledger.md` 没有「未处置」的行；保留的 `web-unit.js` 断言、Vitest、Rust 测试全部通过 |
| SC-5 | 浏览器里已保存的数据继续可用 | 用旧页面建好的配置打开新页面，服务器列表、当前站点、登录状态、主题、侧栏状态都在 |
| SC-6 | 视觉一致 | 每张截图和基线的差异像素不超过「0.5% 加这张图在旧页面两遍运行之间的波动」；超出的逐张登记原因并经你确认 |
| SC-7 | 性能不退步 | 5000 间房时首屏和输入筛选的耗时不超过旧页面的 1.2 倍；日志追加和拓扑轮询期间输入框不丢焦点；产物体积不超预算 |
| SC-8 | 安全规则成立 | 源码里没有 `v-html`；三种密钥在任何存储里都找不到；走查结束后 localStorage 的键不超出附录 B |
| SC-9 | 无障碍不退步 | 8 个弹窗的焦点圈定、焦点归还、Esc 关闭有组件测试；源码里没有原生 `title` |

---

## 7. 风险与对策

| 风险 | 对策 |
|---|---|
| 一次切换带来回归 | 走查、请求、截图三重对拍；切换是单独一个提交，可以直接回退；旧分片在观察期内保留 |
| 重写期间旧面板继续变化 | D2 的登记规则；同步检查强制「照搬」类函数同步；变基后重录基线 |
| 用例移植走样，测试通过但没护住行为 | 用例名一一对应；每个里程碑 5% 的改坏抽查；出口以走查为准 |
| Vite 的产物在不同机器上不逐字节一致 | M0 就验证。不成立就改用 D3 的备选：不提交产物，由 CI 在 Rust 构建之前生成 |
| `vite-plugin-singlefile` 与 Vite 8 不兼容 | M0 验证；后备方案是在 `gate.mjs` 里自己内联 |
| 把响应式代理传进 `domain/` 函数，带来性能或相等性判断的问题 | 规则 S6；`domain/` 的入参一律是原始对象 |
| 大列表渲染变慢 | 分批渲染加 `shallowRef`；SC-7 的指标在 M3 出口就量 |
| 焦点管理和键盘操作退步 | C9 的组件测试；走查里的键盘步骤 |
| 代理模式下走查结果不稳定 | 里程碑出口一律用内嵌模式 |
| Windows 上的工具差异 | 命令写 `npm.cmd`；删目录联接用 `cmd /c rmdir` |

---

## 8. Constitution Check

对照 `.specify/memory/constitution.md` 的六条原则。

| 原则 | 是否适用 | 本方案怎么满足 |
|---|---|---|
| I 水位是承诺 | 不适用，本特性不碰增量链路 | 无 |
| II 一条规则只有一份实现 | 适用 | 「照搬」类函数过渡期有两份，但由同步检查强制逐字节相同，M6 删掉旧的一份。其余见下面的复杂度说明 |
| III 静默失效是最高级别缺陷 | 适用 | 门禁放在源码层，避免在编译产物上空转；台账不允许无记录地丢弃断言；`StaleResponse` 是有名字的专门类型，不用笼统的 `catch` 吞错 |
| IV 队列任务可消费、可收口、可复活 | 不适用 | 无 |
| V 标识只用真值 | 适用 | 页面只显示代理给的值，读不到时沿用旧页面的占位写法，不自造近似值 |
| VI 不变量由可执行的守护看住 | 适用 | 同步检查、契约检查、台账、改坏抽查 |

**复杂度说明**（宪法要求写明无法避免的原因）：

1. 「改签名」和「重写」两类逻辑在 M6 之前新旧各有一份。整体重写的路线下无法避免。缓解办法是 D2 的登记规则和每个里程碑出口的对拍。
2. 新页面保留 12 个全局名。这是为了让走查场景一个字不改。它们集中在一个文件里，等场景将来改成不依赖全局名之后可以删掉。

**流程上的偏离**：宪法要求先有 `spec.md` 再有方案，本特性是先有了方案。由 T002 补上。

---

## 9. 纪律

- Rust 的编译和测试都经过 `D:\work\plant-code\old\gen-model\output\ops\with-build-lock.ps1`。不使用 `cargo clean`。
- M6 之前，除了 D2 允许的缺陷修复，任何提交都不改 `web/build/` 和 `dashboard.html`。
- 改了 `web-vue/` 之后跑 `npm.cmd run check`，它依次跑 lint、类型检查、Vitest、构建、三个校验脚本。
- 改了旧面板之后照旧跑 `node tools/deploy-dash/web/build/build.js --write` 和 `node tools/deploy-dash/tests/web-unit.js`，再跑同步检查。
- 升级依赖单独提交，不和功能改动混在一起。
- 文档不写入访问端点、令牌或其他秘密。

---

## 附录 A 走查场景依赖的名单

**元素 id（92 个）**

```text
btn-create-site btn-open-upgrade btn-pkg-compare btn-refresh-versions btn-site-done btn-theme
btn-up-apply btn-up-rollback btn-up-stage-only
cfg-code cfg-name cfg-name-msg cfg-port-be cfg-port-db cfg-port-fe cfg-port-rs cfg-target-label
cmp-server-select confirm-body confirm-modal confirm-ok confirm-title conn-text fleet-rows
hero-count hero-fix-btn hero-title link-api link-be login-password pop preset-local
rooms-body rooms-notes rooms-summary services-card services-tbody
site-code site-dir site-done site-done-cmd site-done-ports site-done-title site-e3d-root
site-gate site-gate-config site-gate-text site-gate-title site-loopback site-mdb site-mdb-msg
site-modal site-modal-title site-msg site-name site-name-msg
site-port-be site-port-db site-port-fe site-port-rs site-select-wrap site-target-host
svc-upgrade-modal target-site-select tip toasts token-err token-modal token-modal-title
up-cur-bytes up-cur-path up-cur-sha up-cur-time up-cur-ver up-diff-banner up-file-single
up-key-input up-logs up-modal-title up-new-bytes up-new-path up-progress-pct up-progress-text
up-site-note up-svc-tabs view-config view-jobs view-overview view-rooms wd-desc wd-switch wd-toggle
```

场景的选择器里还出现了 `up-upgrade-key`、`upgrade-key-input`。它们不在旧的静态标记里，是运行时生成的，或者只是备选选择器，结论记在 `dom-contract.md`。

**`data-*` 属性（6 个）**：`data-act`、`data-pop-act`、`data-site`、`data-svc`、`data-upgrade-key`、`data-view`

**类名（16 个）**：`active`、`bad`、`err`、`hidden`、`off`、`on`、`pop-item`、`seg-btn`、`site-kid`、`site-kid-name`、`site-kid-tag`、`st-pill`、`toast`、`warn`、`wd-line`、`why`

**全局名（12 个，括号里是场景中的使用次数）**：`getActiveToken`（29）、`curSite`（8）、`api`（4）、`siteRows`（3）、`Tip`（3）、`loadAgentInfo`（2）、`agentInfo`（2）、`siteMode`（2）、`switchView`（2）、`curView`（2）、`isLocalServiceRunning`（1）、`createAndStartSite`（1）

## 附录 B 浏览器存储的键

| 存储 | 键 | 内容 |
|---|---|---|
| localStorage | `aios_agent_token` | 访问令牌 |
| localStorage | `aios_agent_username` | 登录用的账号名 |
| localStorage | `aios_dash_servers` | 已保存的服务器列表 |
| localStorage | `aios_dash_active_server` | 当前服务器 |
| localStorage | `aios_dash_cur_sites` | 每台服务器上次看的站点 |
| localStorage | `aios_dash_cmp_server` | 版本对比选的另一台服务器 |
| localStorage | `aios_dash_theme` | 主题 |
| localStorage | `aios_dash_sidebar_collapsed` | 侧栏是否折叠 |
| localStorage | `aios_collab_status_view` | 协同组状态页的列表或拓扑视图 |
| localStorage | `aios_dash_data:` 开头的键 | 「数据管理」页（v2.9，ADR-109）：查询标签页、历史、收藏、置顶的表、每页条数；键后面接服务器和站点。新页面才有，旧页面不读 |
| sessionStorage | `aios_dash_hist:` 开头的键 | 15 分钟状态历史 |

每个键的值的格式在 T003 从旧代码里抄出，记进 `state-map.md`。

---

## 修订记录

**v2.10（2026-11-26，切换以后）相对 v2.9 的改动**

- 加「项目管理」页（ADR-108）。它不在 Spec 048 的移植范围里，有单独的计划（`docs/plans/2026-11-26-deploy-dash-vue-project-page-plan.md`）：
  后端与代理是从项目管理那条线摘过来的提交，网页按本方案的分层用 Vue 重写，旧页面那一页的纯函数原样搬到
  `stores/projectModel.ts`（同数据管理页放在 stores 下：`projectStore` 要用）。
- 新页签排在「房间」后、「异地协同」前（顶栏九个页签），`tests/components/shell.test.ts` 的页签顺序跟着改；台账里移植过来的
  「异地协同 页签排在「房间」后面」名字不变，断言改成房间、项目管理、异地协同依次排。新元素的 id 沿用旧页面那一页的
  （`view-project`、`project-…`），不在附录 A 的名单里，名单不受影响。
- §3.8：源样式多一份手写的 `styles/project.css`，`gate.mjs` 的样式比对改成五份；产物 2,290,688 字节，仍在 2.4 MB 预算内。
- 走查多一个出口 `M6-project`（`walk-plan.json`），登记多一个页签带来的截图差异；`M6`、`M6-data` 的登记不动。
- 这一页不往浏览器里存东西，附录 B 不变。

**v2.9（2026-11-26，切换以后）相对 v2.8 的改动**

- 加「数据管理」页。它不在 Spec 048 的移植范围里，有单独的计划（`docs/plans/2026-11-26-deploy-dash-data-management-plan.md`）和 ADR-109；
  为它改了本方案的几处规矩：
  - §1.3、§3.1、§3.3：运行时依赖另允许 CodeMirror 6 的六个包、`@lezer/highlight`、`@surrealdb/lezer`，版本写死，只能在
    `views/data/sqlEditor.ts` 里引。
  - §3.8：体积预算从 1.3 MB 放到 2.4 MB，仍不压缩（你 2026-11-26 选的；另一个选项是编辑器单独预压缩、预算 2.0 MB）。
  - 附录 B：多一种 localStorage 键，`aios_dash_data:` 开头。
- 新页签排在「异地协同」后、「设置」前，`tests/components/shell.test.ts` 的页签顺序跟着改；新元素的 id 除了
  页签 `tab-data` 和视图 `view-data` 都以 `db-` 开头，都不在附录 A 的名单里，名单不受影响。

**v2.8（2026-11-26，M5、M6 出口）相对 v2.7 的改动**

- `walk-plan.json` 加 M5（collab 一轮，请求对拍连 `/v1/collab`）和 M6（八轮全量，请求不限接口）；另加 storage 一轮和 M6-storage，
  由新写的 `tests/storage-compat.ps1` 跑（要在两份场景之间换代理，`walk-all.ps1` 不跑它）。
- 出口判定从五项变成七项：`web-walk.js` 加 `--netlog`、`--storage`，`walk-verdict.js` 加 SC-1（页面只请求它自己和 `/v1/*`）
  和 SC-8（走完以后存储里的键不超出附录 B，三种密钥都不在存储里）。
- `walk-collab.json` 录基线以后改过一处注释（M5 出口），步骤和判断条件没有动；SC-3 记的「场景文件相对基线没有改动」在这一处上也要对照看。
- 页面契约名单里 `data-upgrade-key` 标 `absentInLegacy`：旧页面也没有这个属性，只是场景里的备选选择器，`--final` 不要求实现。
- 切换以后 `target\debug` 里就是新页面：`storage-compat.ps1`、`rooms-perf.ps1` 的旧页面一侧要用切换前的 `dashboard.html` 临时编出的代理，
  `walk-embedded.ps1` 不再需要。
- SC-7 房间页的量法从每边 9 遍改成 21 遍（只改遍数，标准还是 1.2 倍）。原因：这台机器上单遍波动有 50 毫秒左右，和 1.2 倍的余量同一个量级，
  9 遍取中位数压不住：最终产物上 9 遍六次里两次超限，21 遍三次都在 1.02 倍以内；跟踪诊断也没找到系统性慢的地方。
  2026-11-26 你无人值守时按我的推荐定的，不同意可以改回，细节见 `acceptance/final-2026-11-26.md` 的 SC-7。

**v2.7（2026-11-25，M4 出口）相对 v2.6 的改动**

- `walk-plan.json` 加 M4：多了 servers 一轮；请求对拍扩到除了 `/v1/collab` 以外的全部接口；`walk.json` 整份比，`walk2.json` 也比。
- 录基线以后场景又改了两处，都在旧页面上重跑过，断言结果和请求与基线相同（SC-3 记的「场景文件相对基线没有改动」在这两处上要对照看）：
  `walk.json` 找「创建站点」按钮改用 `button[aria-label='创建站点']`（v2.3 你定的）；第 102 步改了值就在同一步里读提示，新页面要下一拍才画出来，
  拆成改值和读提示两步（T403）。
- `legacy-changes.md` 的 L1 定位了：撑宽页面的是顶栏页签行，样式照搬，M5 做完「异地协同」页签以后新页面和旧页面一样溢出。
- 截图对拍里有一处没有跟旧页面的差别：旧页面点侧栏站点以后整段重画侧栏，浏览器补发 `mouseover`，悬停提示自己冒出来；
  新页面复用按钮，要等鼠标动一下才出。按 SC-6 登记了，要不要跟由你定。

**v2.6（2026-11-25，M3 出口）相对 v2.5 的改动**

- 房间表的分批画（§3.5「大列表」）多了两条做法：行带 `v-memo`，补一批时已经画上的行不重画；`useChunkedList` 每重画一次给出一个新的号，
  表身用它做 key，重画时整个换掉。单元格「有就写字、没有就写灰色的 —」在 `<td>` 这一层分支。原因：第一版输入筛选是旧页面的 1.25 到 1.4 倍，达不到 SC-7。
- 新增 `tests/rooms-perf.ps1`、`tests/rooms-perf.js`：5000 间房的首屏和输入筛选，新旧页面轮流量。SC-7 的房间页部分以它在嵌入产物上的结果为准。
- 等任务做完的 `waitJobDone` 放进 `jobsStore`（M4 的向导和升级也要用），不在 `configStore`。
- `walk-plan.json` 加 M3：多了 settings 一轮，请求对拍多了设计库、房间、设置的接口，`walk.json` 要过的断言多了房间页那一条。

**v2.5（2026-11-25，M2 出口）相对 v2.4 的改动**

- 走查的跑法：`walk-all.ps1` 每一轮开头清掉模拟根里的任务记录（`run\gui\jobs`）和守护记录（`run\gui\watchdog.json`）。
  原因：代理起来时读回前几轮的历史，任务记录页的列宽、「任务」日志的开头、服务表里守护那一句都跟着历史变，同一个页面跑两遍也对不上。
  场景文件没有改。按新跑法在旧页面上重录了五轮基线，结果和原基线一样（合计 146/147）；任务记录页截图的波动从 2.5% 降到 0.5% 以内
  （§4.5 里的数是重录前的）。
- 新增 `tests/walk-baseline.ps1`：旧页面跑两遍，核对断言、请求、结构一致，量截图波动，写进基线。以后补场景、录基线都用它。
- 请求对拍不比发往别的服务器的请求的端口（模拟代理起在哪个端口是环境的事）。

**v2.4（2026-11-25，M2 开工）相对 v2.3 的改动**

- 新增 M2 的场景 `tests/walk-overview.json`（47 条断言），已在旧页面上录成基线（`acceptance/baseline-2026-11-24.md` 的追加一节）。`walk-plan.json` 多了 overview 一轮。
- 新增结构对拍（§4.3）：场景的 `dom` 操作、`tests/dom-diff.js`，`walk-verdict.js` 的判定从四项变成五项。原因：截图对拍看不出类名、属性、元素层次的差别，而这些正是契约 C1–C3 要保的。
- 写场景和读旧代码时又发现旧页面的两个问题（`legacy-changes.md` 的 L5、L6），按已定的办法处理：不修，新页面保持同样的表现，验收报告里单列。
- 版本读取和「和另一台服务器对比版本」的读这一半（`upgradeStore` 的一部分）从 M4 提前到 M2：旧页面一打开就读它们，服务表的「版本」一列和「服务」标题旁的摘要要用。对比本地包、推送、回滚和弹窗仍在 M4。

**v2.3（2026-11-24，M1 出口）相对 v2.2 的改动**

- 你定了的两件事（「按推荐继续，最后直到验收完毕」）：`walk.json` 里找「创建站点」按钮的选择器在 M4 开工前换成 `button[aria-label='创建站点']`，旧页面不改；旧页面自己的 4 个问题（`legacy-changes.md` 的 L1 到 L4）移植期间不修，新页面保持同样的表现，验收报告里单列。
- 执行改用 Goally 看板编排（你的要求）。剩下的工作分成 6 条泳道、36 条任务，每条有验收条件和一条能跑的检查命令，收口要带证据。`tasks.md` 和看板上的任务一一对应。
- 本次做到切换提交、Rust 测试和验收报告为止。清理提交（§5 M6 第 3 步）等观察期以后，不在本次里。
- 新增 `tests/walk-plan.json` 和 `tests/walk-verdict.js`（§4.3 的「出口判定」）。`walk-all.ps1` 改成从 `walk-plan.json` 读「每一轮跑哪些场景」，不写 `-Rounds` 时跑全部。

**v2.2（2026-11-24，M1 实施中）相对 v2.1 的改动**

- 状态轮询里和连接有关的部分（长轮询、连接状态、最近一份状态、当前站点好不好）从 M2 提前到 M1：登录、切换服务器和站点、右上角的连接状态都离不开它。`jobsStore` 的下任务也提前了，因为分段 15 的 3 条断言测的是它。`StatusPill` 推到 M2，和服务表一起做。
- 新增契约 C10：输入框的值以页面上的为准，不用 `v-model`。场景有 6 步直接改输入框的 `value` 而不派发事件。
- 应用直接挂在 `body` 上。旧样式把 `body` 当纵向弹性容器，顶栏、主体、页脚、各弹窗必须是它的直接子元素。
- 样式和图标由 `sync-styles.mjs` 从旧分片生成并校验，`gate.mjs` 再核对产物里的样式。原来只写了「原样搬」，没有写怎么保证。
- 请求对拍：浏览器的预检请求不参加比对；增加 `--paths`，里程碑期间只比已经做完的接口。
- 新增的工具：`tests/walk-shell.json`（M1 的场景，38 条断言）、`walk-all.ps1 -Vue`（代理模式一键跑）、`tests/walk-embedded.ps1`（内嵌模式一键跑，dashboard.html 只在编译那一会儿被改着）、`web-vue/scripts/mutation-check.mjs`（改坏抽查）。
- 场景对页面的依赖补查出一处 M0 漏掉的：`walk.json` 第 76 步用 `button[onclick='openSiteModal()']` 找按钮，新页面没有内联事件属性。怎么处理等你定，两个办法写在 `dom-contract.md`。
- 基线里的走查日志改名为 `.txt`。仓库忽略 `*.log`，M0 那次提交因此漏了这几份，M1 补上。
- 读旧代码时发现 4 个旧页面自己的问题，没有改，记在 `legacy-changes.md`。

**v2.1（2026-11-24，M0 实施中）相对 v2 的改动**

- 变基到 `dc288f4b9` 后重跑盘点，§2 的数字全部更新。函数 740 个：照搬 260、改签名 65、重写 415。断言 1265 条：照搬 570、改签名 69、改写 548、文本 78。
- 分类比 v2 细了两处：顶层常量的初始化表达式也参加分析；`new Intl.Collator()` 这类不可变对象不再算可变状态，所以房间排序那组函数从「改签名」改判为「照搬」。
- TypeScript 定为 6.0.3。`typescript-eslint` 8.74 要求 TS 低于 6.1，用不了 7.0.2。Node 的下限改为 22.13，这是 `eslint` 10 的要求。
- domain 文件改为由 `verify-domain-sync.mjs` 按清单生成，而不是手工复制后再比对；取消 `domain-sync-allow.json`，改签名的函数写在自动生成段后面。
- 不生成类型声明文件，TS 代码靠 `allowJs` 从 domain 的 JS 推断类型。
- 台账多了一份 `function-map.md`（740 个函数的分类、原因和去向）。
- 旧脚手架的模板、store、样式没有删除，挪到了 `drafts/scaffold-v0/`。
- D5 从「场景一个字不改」改为「先修到在旧页面上跑通并录成基线，之后不再改」。录基线时发现场景从 `a33eb9254` 起就登不进旧页面，只修了登录那几步。契约里的 id 随之从 91 个变成 92 个，场景从 236 步变成 238 步。
- SC-6 的截图阈值从固定的 0.5% 改为「0.5% 加这张图自己的波动」。旧页面跑两遍，任务记录页的截图就差 2.5%，固定阈值连旧页面自己都过不了。
- SC-3 从「全部通过」改为「不比旧页面差」。旧页面的基线是 61/62，剩下的一条是旧页面自己的问题。

**v2（2026-11-24）相对 v1 的改动**（其中的数字是变基前的，以 §2 为准）

- 新增 §0，把 9 个需要拍板的决策列在最前面。
- §2 的数字全部重新量过。更正了「20 个 JS 分片共 17,102 行」：分片是 15,042 行，17,102 是拼好的整个 HTML。新增函数三分类和逐条断言的分类。
- 「纯函数 100% 原样保留」收窄为 256 个「照搬」类函数，并用同步检查脚本保证。67 个改签名、414 个重写。
- 「现有单测全量兼容」改为：M6 之前旧单测不动；M6 时 548 条保留，其余 715 条按台账移植或逐条处置。
- `domain/` 从 `.ts` 改为纯 JS，原因见 D4。取消对 `domain/` 开 `checkJs` 的想法，改用 ESLint `no-undef`。
- 门禁从「在构建产物上查」改为「在源码上查」，并补上旧门禁每一项由什么接替的对照表。
- 新增状态与并发规则 S1–S6、页面契约 C1–C9、安全规则、持久化键名单。
- 新增走查对拍、请求对拍、截图对拍三种验证手段，以及「先在旧页面上补场景」的流程。
- M0 改为只搭保护、不写界面。`#token=` 和 `#import=` 的消费从 M4 提前到 M1。M6 拆成切换提交和清理提交。
- 统一了组件、store、脚本的名字。v1 里同一个东西有两个名字的地方都以 §3.2 为准；新增 `jobsStore`、`siteStore`、`ServiceRowMenu`、`composables/`。
- 依赖版本更新为当前最新稳定版，并要求写死版本、提交锁文件。
- 新增风险表、Constitution Check、纪律三节。
