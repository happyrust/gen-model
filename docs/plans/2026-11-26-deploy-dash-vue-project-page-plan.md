# 实施计划：把「项目管理」页并进 Vue 面板（feat/048）——后端与代理照搬 ADR-107 / ADR-108，网页用 Vue 重写

- 状态：已交付（本地提交，未推送）。§6 三问 2026-11-26 按推荐：独立页签排在「房间」后、直接本地提交到 `feat/048-deploy-dash-vue`、真机用 feat/048 编的 release
  后端——你那时不在，客户端自动回复「按推荐继续」；要改哪一条说一声。
- 日期：2026-11-26
- 来由：你 2026-11-26 选定「把项目管理页并进 Vue 面板这条线（wt92 的 feat/048）：后端和代理的提交照搬，网页那一页用 Vue 重写」。
- 追踪：GitHub issue #389（Vue 面板功能盘点、这份计划的任务与进度）；剩下的活与发现的问题拆成子 issue #390–#393。
- 这一稿之前只读过仓库：试摘用 `git merge-tree` 做，没有改任何分支和工作树。

## 1. 现状

### 1.1 两条线

- **Vue 面板** `feat/048-deploy-dash-vue`（wt92）：基于 `origin/refactor @ dc288f4b9`，上面是 Spec 048（已切换到 Vue）和数据管理页（ADR-109）。
- **项目管理页** `feat/project-management-page-refactor`（`gen-model-project-page` 工作树）：基于本地 `refactor`（`434d09f38`），
  上面是 ADR-107（站点启动即把 SYST 等 Meta 库放进库里）4 个提交、项目管理页计划 1 个、ADR-108（项目管理页）6 个，共 11 个。
- 两条线在 `bf6116a71`（11-23）分叉：本地 `refactor` 往后多 15 个提交（PBS 一组等），`origin/refactor` 多 99 个（异地协同合并等）。
  这次只摘那 11 个提交，不合并哪一边的 `refactor`，PBS 那一组不带。

### 1.2 试摘结果（`merge-tree`，按顺序串起来摘到 feat/048 上）

| 提交 | 内容 | 结果 |
|---|---|---|
| `bb9d7d704` | ADR-107：Meta 库不受准入门、暂停中放行首载 | 冲突：`dashboard.html` |
| `55ef31c14` | ADR-107 文档、安装包配置 | 干净 |
| `0322b7f61` | ADR-107：暂停中首载跑完换阶段重扫 | 干净 |
| `4d73d3f7b` | ADR-107 证据与 changelog | 冲突：`changelog.md` |
| `790823c24` | 项目管理页计划 | 干净 |
| `e7f580e88` | ADR-108 后端：`/api/v1/project/meta*`、暂停中放行人工 Meta 重新解析 | 冲突：`src/web_service/mod.rs`（只是上下文里多一行 `pbs`） |
| `a7156adab` | ADR-108 面板：代理 `/v1/project*`、任务 `reinit_meta`、协议、桌面版、旧网页 | 冲突：`dashboard.html`、`server.rs`、`PROTOCOL.md`、`DASHBOARD-DESIGN.md`、旧网页三份分片 |
| `dc1d6daef` | ADR-108、接口规格、CONTEXT、changelog | 冲突：`changelog.md` |
| `f76d02893` | 「库里比文件新」算异常；协议样例与路径常量 | 冲突：`PROTOCOL.md`、协议 `lib.rs`、`fixtures.rs` |
| `ca56c4af7` | 真机修复：口令键名、COMM 大属性、本机时区 | 干净 |
| `e80965dd7` | ADR-108 与计划的实施记录 | 干净 |

- 后端的改动（`batch_queue.rs`、`batch_scheduler.rs`、`increment_manager.rs`、`handlers.rs`、`batch_worker.rs`、`initialization_phase.rs`、
  新模块 `project_meta.rs`）除 `mod.rs` 那一行外都能干净合上；这些提交新加的代码里没有用到 PBS 的东西。编不编得过要在 T1 里真编一次才知道。
- 后端在 wt92 里能编：`vendor` 是链接，surrealdb 走 git 依赖的本地缓存（覆盖到 `../surrealdb` 的那段是注释掉的）。

### 1.3 旧网页上的那一页（`web/build/d3-project.js`，388 行）

- 上：必备数据库状态表，一库一行（库号、类型、文件、文件最新会话、库里水位、状态、元素数、最后写入、「重新初始化…」）；卡片头是
  「重新初始化全部必备数据…」和重新读取；摘要一句（工程、MDB、库数、已入库 / 未入库 / 落后 / 异常各几个）；说明条（读透形态、暂停中、后端告警）。
- 下：选中库「库里的数据」——按 noun 的筛选片（带行数）、名称搜索、一页 50 行的元素表（名称、类型、编号、父、会话）、翻页、
  点一行展开全部属性（名称、类型、父在前）；「已隐去 …」「… 的值太长」两句说明。
- 纯函数 8 个（旧 `web-unit.js` 里有用例）：`projLibState`、`projDefaultLib`、`projAttrText` / `projAttrRows`、`projUnavailableText`、
  `projReinitText`、`projElementsPath`、`projElemNoteTexts`、`projTime`。
- 读取：进页才读、切服务器作废、后发的为准；能力表没有 `project` 时不发请求；元素明细 401 时不弹登录框、页内给「登录」。
- 重新初始化：危险确认框 → 任务 `reinit_meta`（`dbnums` 不给是全部）→ 跳到「增量任务」。
- 旧网页另有两处纯逻辑改动，而且它们在 Vue 版的 `domain/`（和旧分片逐字节同步）里：队列状态 `qStatus` 的「放行」提示认
  `essential`（ADR-107）和 `manual_reinit`（ADR-108）；任务名 `JOB_NAME` 加 `reinit_meta: '重新初始化必备数据'`。

### 1.4 Vue 面板这边

- 顶栏现在 8 个页签；1440 宽时左边第一个站点标签已经出省略号，手机宽度横向溢出 458（L1，你定了以后再说）。
- 现成可用的：`apiClient` 的 `silentAuth`（401 不弹框）；房间页「重新初始化房间模型」的危险确认加任务的写法；切服务器 / 站点的清空钩子。
- AMS 测试站点现在：代理是 feat/048 的 release（有数据管理、没有 `/v1/project`），后端是项目管理那条线编的（有 `/api/v1/project/meta`）。

## 2. 目标与不做的

目标：

- feat/048 上有 ADR-107 与 ADR-108 的后端、代理、协议、桌面版、文档改动（摘过来，记原提交号）。
- Vue 面板有「项目管理」页，功能和旧网页那一页一样（§1.3）；纯函数原样搬（ADR-108「没做的」第 3 条就是这么定的）。
- 队列页的「放行」提示、任务记录的任务名认得新的两种放行和 `reinit_meta`。

不做：

- 合并本地或远端的 `refactor`；PBS 等其余提交不带。
- 旧网页（`web/build`）上的项目管理页：feat/048 上旧网页已经退场，只保留到清理提交。
- ADR-108 里说了不做的：设计库的重新初始化入口、CATA、编辑 SYST 数据、「和文件对一遍」。
- 顶栏与 L1（你 2026-11-26 定了以后再说）。

## 3. 设计决定

- **P1 摘提交**：上表 11 个提交按原顺序 `git cherry-pick -x`（说明里自带「摘自哪个提交」）。冲突按这几条解，解过的提交在说明末尾加一句怎么解的：
  - `dashboard.html`：取 feat/048 的（Vue 产物），最后 `gate.mjs --write` 重新生成。
  - 旧网页 `web/build`：只留 `qStatus`（`e2-queue.js`）和 `JOB_NAME`（`c3-actions.js`）两处纯逻辑，并把 `web-vue/src/domain/` 里的
    同名函数改成一样（`domain:check` 逐字节核对）；`d3-project.js`、`b-body.html`、`a2-extra.css`、`build.js`、`c0-servers.js`、
    `c3-actions.js` 的页签接线、旧 `web-unit.js` 的用例不带。
  - `src/web_service/mod.rs`：两边各加的那一行都留。
  - `server.rs`：路由、方法表、能力名合并；`/v1/project/elements` 加进「免令牌模式也要令牌」那一组（和 `/v1/fs`、`/v1/e3d`、
    `/v1/db` 放在一起）。
  - 协议 `lib.rs`、`tests/fixtures.rs`：两边的路径常量、样例都留，样例清单数跟着改。
  - `PROTOCOL.md`：项目管理那一节由 6.14 改叫 6.16（6.14 是异地协同、6.15 是数据管理），文中引用一并改。
  - `DASHBOARD-DESIGN.md`：项目管理那一节放到第 23 节（第 20–22 节已是协同与数据管理），文件名、取数路径按 Vue 实现改写。
  - `changelog.md`：按日期放。
- **P2 Vue 页面**：
  - `stores/projectModel.ts`：§1.3 的 8 个纯函数和两个常量原样搬，只加类型标注，函数体不改（放在 stores 下是因为 store 要用，同数据管理页）。
  - `stores/projectStore.ts`：读状态、读元素页（纪元作废、后发为准、`silentAuth`）、选库、noun、搜索、翻页、展开、重新初始化；切服务器 / 站点清空。
  - `views/project/ProjectView.vue`（状态表、说明、摘要、全部重新初始化、重新读取）与 `views/project/ProjectBrowse.vue`（noun 片、搜索、元素表、
    翻页、属性展开）；元素 id 沿用旧网页的（`view-project`、`project-libs-body`、`project-filter`…），以后写走查场景少改。
  - 样式：尽量用现有的类；旧网页 `a2-extra.css` 里的那 10 行放进新的 `styles/project.css`（第五份手写样式，`gate.mjs` 的源样式清单加上）。
  - 页签位置见 Q1；进页才读，不进状态轮询；代理的能力表没有 `project` 时页内说「面板服务版本较旧」，不发请求。
  - 重新初始化：危险确认（文字用 `projReinitText`）→ 任务 `reinit_meta` → 跳到「增量任务」。
- **P3 两处纯逻辑**：`qStatus`、`JOB_NAME` 在旧分片和 `domain/` 两份同改；Vitest 补对应用例。
- **P4 两页对口令的处理不一样，写明白**：项目管理页照 ADR-108 由后端隐去口令类属性；数据管理页照 ADR-109 原样显示。两篇 ADR 各加一句互相指向。
- **P5 文档**：ADR-108 实施记录加「Vue 版落地（feat/048）」；PROTOCOL 6.16；DASHBOARD-DESIGN 第 23 节；Spec 048 `plan.md` v2.10（多一个页签、
  第五份样式）；changelog。

## 4. 任务

cargo 一律经构建锁、`--offline --locked`，不用 `cargo clean`。只提交到本地，不推送；每次提交前看 `git status`，不碰 `CLAUDE.md` 的删除。

### 阶段 1：摘提交

#### T1 摘 11 个提交并解冲突

**说明**：按 P1。先摘 ADR-107 的 4 个，编后端跑用例；再摘计划和 ADR-108 的 6 个。

**验收**：

- [x] 后端 `aios-database` 编得过；ADR-107 / ADR-108 自己的用例和库内回归用例全过（项目管理那条线上跑过的那一组）。
- [x] `tools/deploy-dash` 整个 workspace 的 `cargo test` 全过（新加的 `/v1/project*` 用例、样例往返、桌面版）。
- [x] 编不过时只补最小的一点（不带 PBS），记进 §7；补不了就停下来问你。（代码没补，只补了两个目录联接，见 §7。）

**规模**：M–L（后端编译较重）。

#### 检查点 1

- [x] 后端与面板的 Rust 用例全过，摘过来的提交都带原提交号。

### 阶段 2：Vue 页面

#### T2 队列与任务名（P3）

**验收**：`domain:check` 过；放行提示与任务名各有用例。**规模**：S。

#### T3 `stores/projectModel.ts` 与用例

**验收**：旧 `web-unit.js` 里项目管理的断言全部搬成 Vitest 用例并通过；函数体和旧网页一致（逐个对过）。**规模**：S。

#### T4 `stores/projectStore.ts` 与用例

**验收**：进页读、自动选 SYST、切库、noun、搜索、翻页、元素 401（页内登录、不弹框）、能力表没有 `project`、切服务器作废、
重新初始化（取消不发、确定发 `reinit_meta`、成功跳队列）都有用例。**规模**：M。

#### T5 视图、样式与页签

**验收**：组件用例（渲染、点选、展开、登录提示）；`shell.test.ts` 的页签顺序；不在这一页时不发 `/v1/project*`。**规模**：M。

#### T6 门禁与走查

**验收**：

- [x] `npm run check` 全过；`gate.mjs --write` 更新 `dashboard.html`，在 2.4 MB 预算内。
- [x] Spec 048 走查全跑，断言和请求不比基线差；顶栏变化带来的截图差异逐张定位、登记到新出口 `M6-project`（`M6-data` 不动），判定通过。
- [x] 模拟代理上 ego lite 走一遍：状态表 → 选 SYST → noun → 搜索 → 翻页 → 展开属性 → 重新初始化确认 → 跳队列；存截图。

**规模**：M。

#### 检查点 2

- [x] 网页门禁与走查全过。

### 阶段 3：文档与真机

#### T7 文档（P5）

**规模**：S。

#### T8 真机

**说明**：后端用哪一份见 Q3。feat/048 的 release 代理换到 AMS 测试站点，用 ego lite 走。

**验收**：

- [x] 状态表和后端 `/api/v1/project/meta` 一致；SYST 默认选中；USER 的 `PASS`、`PASEXT` 被隐去并有说明；COMM 大属性只给开头。
- [x] 增量同步暂停时重新初始化 SYST：队列页写「放行」和新提示、任务记录写「重新初始化必备数据」；水位回到文件最新会话、元素数不变。
- [x] 数据管理页照常（抽查浏览与查询）。
- [x] 现有站点全程不碰；证据写进 `docs/evidence/`。

**规模**：M。

#### 检查点 3：交付

- [x] 全部用例与门禁过；本地提交到 feat/048（只含自己的文件），不推送。

## 5. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 摘过来的后端在 feat/048 上编不过（两条线各自多了 99 / 15 个提交） | 中 | T1 先摘 ADR-107 编一次；只补最小的一点并记录；补不了就停下来问 |
| 解冲突解错（`server.rs` 的路由与令牌规则、协议节号） | 中 | 按 P1 的规矩；`http_api` 用例钉住「免令牌也要令牌」那一组 |
| 旧分片和 `domain/` 没同步 | 低 | `domain:check` 逐字节核对 |
| 顶栏更挤（若加第 9 个页签） | 中 | Q1 |
| 两页对口令的处理不一样，让人困惑 | 低 | P4：两篇 ADR 互相指向，项目管理页的说明条照旧 |
| 真机换后端影响测试站点 | 低 | 只动 `ams-syst-check`，原程序先备份 |
| 以后 feat/048 和项目管理那条线都合入 refactor 时会重复 | 低 | 摘的提交带原提交号；合并时 git 能认出内容相同的改动，剩下的冲突就是这次解过的那几处 |

## 6. 需要你定的

:::question
「项目管理」在 Vue 面板里放在哪里？

ADR-108 定的是独立页签、排在「房间」后面。可现在顶栏已经 8 个页签，再加一个，1440 宽时左边的站点标签会被挤得更窄，手机宽度溢出也更多。并进「数据管理」当第三块可以不加页签，但两件事的用处不同（一个看必备数据并重新初始化，一个是通用的数据库工具）。

- [x] 独立页签，排在「房间」后（和 ADR-108、旧网页一致；顶栏的拥挤和 L1 一起以后再说）
- [ ] 并进「数据管理」页，和「表浏览」「查询」并列为第三块「必备数据」（不加页签）

Recommended: 独立页签，排在「房间」后（和 ADR-108、旧网页一致；顶栏的拥挤和 L1 一起以后再说）
:::

:::question
代码提交到哪个分支？

这次会把 11 个后端、代理、文档提交摘进来，比数据管理页动得多。都是本地提交、不推送，摘的提交带原提交号。

- [x] 直接提交到 wt92 的 feat/048-deploy-dash-vue（和数据管理页一样）
- [ ] 从 feat/048 新开一个分支和工作树，验完再由你决定并不并

Recommended: 直接提交到 wt92 的 feat/048-deploy-dash-vue（和数据管理页一样）
:::

:::question
真机验证时，AMS 测试站点的后端用哪一份？

测试站点现在的后端是项目管理那条线编的，接口一样，但不是这次合出来的代码。用 feat/048 编的 release 后端才算验过合并结果，但 release 编译重、要排构建锁。

- [x] 编 feat/048 的 release 后端，换到测试站点上（原程序备份）
- [ ] 后端不换，只换代理；合并后的后端只靠用例验证

Recommended: 编 feat/048 的 release 后端，换到测试站点上（原程序备份）
:::

## 7. 实施记录

证据的细节在 `docs/evidence/2026-11-26-deploy-dash-vue-project-page.md`（仓库忽略）；脚本、日志、截图在 `D:\work\plant-code\old\_scratch\project-vue\`。
进度同步在 GitHub issue #389。

- **T1 摘提交**（11 个，都带 `-x`；有冲突的在提交说明末尾写了怎么解的）：
  - ADR-107：`6b5852571`（`dashboard.html` 用 feat/048 的）、`f8a98d14f`、`117cb6c1e`、`9445383dc`（changelog 按日期）。
  - 计划与 ADR-108：`d324c26e2`、`7835770c2`（`mod.rs` 两边都留，只加 `project_meta`）、`06c6ad1f9`、`07fbc897c`（changelog 按日期）、
    `13e210738`（协议样例两边都留，`COVERED` 61 → 63）、`05bb3f1af`、`30c8aa94b`。`06c6ad1f9` 的解法：`server.rs` 合路由、方法表与能力表，
    元素明细进「免令牌也要令牌」那一组（`reads_accounts` 并进 `token_even_when_open`）；PROTOCOL 项目管理那节改叫 6.16；
    DASHBOARD-DESIGN 那节放成第 23 节；旧网页只留 `e2-queue.js` 的放行提示和 `c3-actions.js` 的任务名。
  - `git range-diff` 对原提交：只差 `-x` 那行、解法说明和上面按 P1 的解法。
- **检查点 1**：
  - 后端：ADR-107 / ADR-108 那一组定向用例（`batch_queue`、`batch_scheduler`、`batch_worker`、`increment_manager`、`initialization_phase`、
    `web_service::handlers`）380 过、12 忽略；全量 lib 3774 过、0 失败、166 忽略（跳过读集对照那一条，见下），
    `project_meta` 7 条在内。构建锁按红线停过三次，第四次编过（余量最低 13.1 GB）。
  - 面板：`tools/deploy-dash` 整个 workspace 16 个测试程序 909 过、3 忽略（代理库 352、`http_api` 41、桌面版 209 / 186、协议 18 + 29）。
- **T2–T5（`3f33024d6`）**：`stores/projectModel.ts`（旧页面 8 个纯函数与 2 个常量，去掉类型后和 `d3-project.js` 逐个对过）、
  `stores/projectStore.ts`、`views/project/ProjectView.vue` 与 `ProjectBrowse.vue`、`styles/project.css`（旧页面这一页的 8 条样式原样搬，
  另加一个类替代行内样式）；页签排在「房间」后，`boot.ts` 登记进页、切换时清空与切换后重读；`domain/queue.js`、`status.js` 用
  `npm run domain:sync` 同步。用例：纯函数 17（和旧 `web-unit.js` 一一对应）、store 16、组件 9，队列与任务名各补一条。
- **T6 / 检查点 2**：`npm run check` 全过（Vitest 37 个文件 1243 条），`gate.mjs --check` 一致，产物 2,290,688 字节；
  Spec 048 台账 `--final` 1265 行、页面契约 `--final` 全部实现，旧 `web-unit.js` 1266 条全过。Spec 048 的 9 份走查场景 286/287，
  和基线一样只差 L1（手机宽度横向溢出 516 / 390；基线 400，M6-data 时 458）；31 张超差的截图逐张定位后登记成新出口
  `M6-project`（`df8479cca`），判定通过。模拟代理上 ego lite 走完状态表 → 选库 → 类型 → 搜索 → 展开属性 → 重新初始化确认 → 跳队列
  → 任务记录（11 张截图；模拟数据只有 10 行，翻页在真机上走）。
- **T7（`008d32812`）**：DASHBOARD-DESIGN 第 23 节、ADR-108 的 Vue 版落地记录与 ADR-109 互指、Spec 048 `plan.md` v2.10、changelog。
- **T8 真机**（AMS 测试站点 `_scratch\ams-syst-check`，别的站点没碰）：
  - 代理换成本分支的 release（构建锁，78 秒），原程序备份在 `_scratch\project-vue\backup\`；只按 PID 停了代理，用原参数起回。
  - `/v1/project` 的 17 个库和后端 `/api/v1/project/meta` 逐行一致；SYST 默认选中；USER 38 行隐去 `PASS`、`PASEXT` 并有说明；
    COMM 的 `UCURD` 只给开头；翻页 51–100 / 1207。
  - 增量同步暂停中（接手时就是，没动）重新初始化 SYST（1.4 秒）和全部 17 个（22 秒）：确认框带暂停说明，队列页「放行 12」、
    每行「人工 放行」与新提示，任务记录「重新初始化必备数据」；17 个库水位都回到文件最新会话，元素数与各类行数不变。
  - 数据管理页抽查（118 张表、`pe` 23780 条、查询）照常。
  - 后端换成本分支的 release（#390；构建锁 `-Jobs 1`，23 分 58 秒）：原程序备份在 `_scratch\project-vue\backup\`。代理的停止任务在
    rs-server 和前端还连着时不肯停（`services_running`），改成带 `force: true` 只停后端（4 秒）、换程序、经代理的启动任务起回（8 秒），
    库、rs-server、前端没停。新后端报 0.1.53（feat/048 的版本号；原来那份是 0.1.55）。
  - 换后端以后再走一遍，结果和换之前一样：`/v1/project` 17 个库与后端逐行一致；USER 隐去 `PASS`、`PASEXT`；COMM 的 `UCURD` 只给开头；
    翻页 51–100 / 1207；暂停中重新初始化 SYST（1.2 秒）和全部 17 个（18 秒，队列「放行 12」与新提示），水位都回到文件最新会话、
    元素数与各类行数逐库不变，任务记录「重新初始化必备数据」；数据管理页抽查照常。名称搜索的总数问题照旧（#391）。
- **检查点 3**：交付前重跑 `tools/deploy-dash` 整个 workspace 的 `cargo test`（909 过、3 忽略）、网页 `npm run check`（Vitest 1243 条）
  与 `gate.mjs --check`（`dashboard.html` 与构建产物逐字节一致）；后端代码自检查点 1 以后没再动。只提交到本地，不推送。
- **和计划不同的地方**：
  - wt92 缺后端 `include_bytes!` / `include_str!` 要用的两个目录：照 wt91 的布局补了目录联接 `wt92-dash-vue\plant-ui` 与
    `gen-model\vendor\shared`（`/vendor/` 在 `.gitignore` 里），代码没动。
  - 编后端测试时构建锁几次按内存红线停掉；加 `CARGO_PROFILE_TEST_DEBUG=0`、`CARGO_INCREMENTAL=0`、`-Jobs 1` 后编过，红线没动。
  - 全量 lib 里 `model_impact::the_generation_read_set_mirrors_e3d_model_and_the_model_side_modules` 失败：feat/048 的
    `generation_read_set.json`（11-24 同步）和共用 `vendor/e3d-model` 的 `attribute-read-set.json`（11-26 改过）漂开了，摘的提交没碰它们；
    验收只跳过这一条，重新同步读集（`output/gen_read_set.py`）不在本计划里。
  - 共用 vendor 一度因另一个任务没提交的改动编不过，后端全量 lib 与真机换后端等它提交干净以后才跑。
  - `ca56c4af7` 计划里写的是干净摘，实际旧网页那几处有冲突（那些文件已经不要了），按同样的规矩解。
  - 换服务器或站点时人还在这一页：立刻重读（旧页面要再点一次页签）；能力表里没有 `project` 时也作废在途的读。
  - DASHBOARD-DESIGN 第 23 节改写成 Vue 版放在文档提交里做；T2（队列与任务名）和页面合在同一个提交。
  - 走查缺省端口被数据管理页那次留下的模拟代理占着，按操作者的选择换端口跑；`walk-plan.json` 加 `ports` 登记，
    `reqlog-diff.js --ports` 把新记录里的端口换回基线的再比（不带这个参数时行为不变）。
- **发现、没在这次改的**：
  - 按名称搜索时元素页的 `total` 不算搜索条件（后端 `project_meta::elements_on`，旧网页同样有）：SurrealDB 2.1.4 的
    `count() … GROUP ALL` 只算有索引的条件，对子查询计数才对。操作者定了交给 ADR-108 那条线修，feat/048 之后再摘（#391、#392）。
    **已修**：ADR-108 那条线 `5703df928` / `d76283717`，摘到 feat/048 `486f7fba8`；测试站点换上后真机验过（「第 1–1 条，共 1 条」）。
  - 九个页签时 1440 左右宽的顶栏偏挤（服务器名出省略号、站点标签被截掉一截、「当前面板」看不到端口），Q1 的代价（#393）。
  - 数据管理页里 `GROUP BY` 加 `ORDER BY n DESC` 不起作用（SurrealDB 2.1.4），结果按分组键排；页面原样透传语句，没改。
- **补修（#398）**：元素翻页有重复、有元素永远翻不到。SurrealDB 2.1.4 在 `pe_dbnum_noun` 上做 `ORDER BY … LIMIT … START`
  会先按索引顺序截再排序，没有名字的元素并列时先后也不固定：真机 SYST 每页 50 翻完 1207 个重复 195 个，USER 每页 7 个
  第一页是 DRAFTADMIN…。改成子查询里过滤、外层按「名称、id」排序截取、再只为这一页取字段（ADR-108 那条线 `371e53bdf` /
  `3dc354682`，摘到 feat/048 `89c963f4e`；`common.surql` 记下这条规矩），内存库用例先红后绿。测试站点换上 feat/048 的
  release 后端（原程序备份在 `_scratch\project-vue\backup\`）后，SYST 每页 50 翻完 1207 个不重不漏，USER 每页 7 个第一页是
  ACCOM、ASSY、CHULL…。其余子系统里同类语句的审计另开 #400。
- **测试环境**：AMS 测试站点（代理与后端都是本分支的 release）、本次的模拟代理（`_scratch\project-vue\mock-root`）都留着；增量同步仍是接手时的暂停。
