# 实施计划：部署面板「项目管理」页——查看 SYST 等必备数据、手动重新初始化

- 日期：2026-11-26
- 工作树 / 分支：`D:\work\plant-code\old\_meta-build\gen-model`，新分支 `feat/project-management-page`，起点
  `fix/meta-data-at-startup-pbs-r3`（`2b3d781f4`＝`pbs/acceptance-0.1.55` 的 `82b22b854` 加 ADR-107 的四个提交）。
  本功能依赖 ADR-107（准入门、暂停放行），所以叠在它上面；交付时同样的提交再摘到 `refactor` 上的 `fix/meta-data-at-startup` 之后。
- 来由：用户要求「在部署监控面板里加手动重新初始化的功能，类似房间标签页；加个项目管理页，可以查看 SYST 等数据」。
- 已定（2026-11-26 选择题）：加在现行网页面板（`web/build` 拼出的 `dashboard.html`）；增量同步暂停时，人工点的 Meta
  重新初始化照做；数据查看范围是 Meta 整组，默认选中 SYST。
- 状态：2026-11-26 经 Plannotator 审过，无批注批准；§6 两题按推荐定：元素明细要登录，这次不加「和文件对一遍」。

## 1. 现状

### 1.1 SYST 等必备数据怎么进库（ADR-107 之后）

- 范围是 Meta 阶段整组（`DataPhase::of_db_type(..) == Meta`）：主项目的 SYST、COMM、MISC、GLB、GLOB 与 MDB 范围内的 DICT，
  样例工程 17 个库（SYST 是 `amssys`，库号 8191）。
- 站点每次启动的首轮重扫对每个库做发现；库里没有水位的 Meta 库，准入门 `automatic_discovery_admits` 按库类型直接放行，
  排成首载批次（窗口 `1..=文件最新会话`）。设计库在 `auto_initialize_new_dbnums = false` 时照旧等手动初始化。
- worker 按阶段先跑 Meta，走基线入库：`pe` 行、以 noun 命名的属性表（`USER`、`TEAM`、`MDB`、`DB`……，行键
  `type::thing(noun, refno)`）、`ATT_UDA`、`pe_owner` 父子边；收尾在 `dbnum_watermark` 上盖应用水位。Meta 库没有模型面。
  AMS 样例：SYST 1512/1512、`pe` 1207 行、351 ms；17 个库约 11 秒。
- 增量同步暂停时只放行「Meta 库从没应用过的首载」（`pause_release = essential`）；Meta 的增量窗口、回退重建、设计库都听暂停。
- 进程内另有一份 MDB 声明：启动时 db-manager 直接读 SYS 文件，只放内存。库里的 SYST 是给要从库里读的人用的。

### 1.2 缺什么

| 需要 | 现状 | 缺口 |
| --- | --- | --- |
| 看 Meta 库状态 | `/api/v1/dbnums` 有 Meta 行；面板「设计库」页只列 DESI / ISOD（`d-dbnums.js` 的 `isDesignDb`），协议 `DbnumRow` 只有 6 格 | 没有页面；缺水位、文件最新会话、写状态、队列状态 |
| 看库里的 SYST 内容 | `/api/v1/query` 的 `e3d.element.*` 是 e3d 直读文件，不读库；`/tree/*` 也是直读文件，根只列 DESI / ISOD | 没有从库里读的接口 |
| 手动重新初始化 Meta 库 | `POST /api/v1/dbnums/{dbnum}/data/reinitialize`（人工重新解析）已有：传 SYST 只把这一个库改成整库重建，其余 Meta 库只追新会话，设计库不动 | ① 范围门用的是 `watch_scope::admits(dbnum)`，没有 SYS meta 豁免，站点配了 `watch_dbnums` 时传 SYST 直接 400；② 增量同步暂停时它一直排着；③ 一次一个库、每次都扫一遍工程；④ 面板代理没有对应任务 |
| 看进度 | 「增量任务」页能看到队列行 | `pause_release` 没有「人工重新初始化」这一档 |

## 2. 目标与不做的

目标：

- **G1**：网页面板新增「项目管理」页签，三块：项目概况、必备数据（Meta 库）状态表、数据查看（库 → noun 分组 → 元素列表 → 属性）。
- **G2**：在这一页手动重新初始化 Meta 库，单库或全部；增量同步暂停时照做；进度在「增量任务」页看得到，「任务记录」里留一行。
- **G3**：只读部分进页才读、不进状态轮询（与房间页同一纪律，ADR-102）；写操作要令牌、要确认、进审计。
- **G4**：重新解析接口的范围门对 SYS meta 与发现、调试限定同口径，监听名单不再挡 SYST。

不做：

- 设计库（DESI / ISOD）的重新初始化入口；CATA 的查看与整库入库。
- 编辑 SYST 数据——这一页只读，唯一的写操作是重新初始化。
- 桌面版界面（deploy-dash 原生 UI）与 Vue 版面板（Spec 048）。Vue 版落地时照 ADR-106「纯逻辑原样搬」移植。
- 读透形态（`store_mode = mem`）：它不摄入数据，页面说明原因、按钮置灰，接口回 409。
- 出包、升级现场站点；现有站点和它们的库全程不碰。

## 3. 设计决定

- **D1 范围**：Meta 阶段整组，与 ADR-107 同一组；页面默认选中 SYST。（已定）
- **D2 `GET /api/v1/project/meta`**（只读）：项目身份（project / mdb / namespace）、数据面形态、队列是否暂停，以及 Meta 库逐行：
  库号、类型、文件名与路径、文件最新会话、应用水位、`initialized`、`write_state`、`excluded` / `anomaly`、队列里这个库的行
  （状态、意图、`task_id`，没有为 `null`）、未删除元素数、按 noun 计数。取数不走 `dbnum_statuses` 全量（整工程约 50 秒，
  系统库又只在全量形态里出现）：Meta 库名单取进程内 MDB 声明与登记表里 Meta 类型的行，文件最新会话读这十几个文件的头，
  水位与写状态读 `dbnum_watermark` / `dbnum_write_state`，队列取快照，元素数一条
  `SELECT dbnum, noun, count() FROM pe WHERE dbnum IN $meta AND deleted != true GROUP BY dbnum, noun`。
- **D3 `GET /api/v1/project/meta/{dbnum}/elements?noun=&q=&limit=&start=`**（只读）：只收 Meta 库，别的 400。从 `pe` 取一页
  （名称子串、不分大小写；按名称排序；`limit` 缺省 50、上限 500），再按 `type::thing(noun, id)` 取这一页的属性行，
  `->pe_owner.out` 取 owner。属性键名匹配 `PASSW|PWD|SECRET|TOKEN`（不分大小写）的一律不出，回执 `redacted` 列出被隐去的键名。
  不存在的 noun 回空页，不报错。
- **D4 批量重新初始化 `POST /api/v1/project/meta/reinitialize { "dbnums": [...] }`**：缺省＝全部 Meta 库；名单里有非 Meta 库 → 400；
  一次扫描、一次入队，走现成的 `enqueue_manual_update_with(selected, reinitialize = true)`，回执与 `/update/execute` 同形。
  清库仍只在 worker 冻结点做（`wipe_dbnum_for_reinit`）。单库接口 `POST /dbnums/{dbnum}/data/reinitialize` 保留。
- **D5 范围门**：两条重新解析入口都改用带 SYS meta 豁免的判定 `watch_scope_admits(db_type, dbnum)`（发现、调试限定已经这么判）；
  先按库号查出库类型，查不到照旧按库号判。
- **D6 暂停口径**（已定「照做」）：`batch_queue` 加 `is_manual_meta_reinit(batch)`＝Meta 且 `intent = Reinitialize` 且
  `reinit_requested`；`PauseExemptions` 放行它，队列行注记 `pause_release = "manual_reinit"`。重解析做完后的换阶段由 ADR-107
  「暂停中照做换阶段重扫」接住。设计库的人工重解析、Meta 的回退重建（`reinit_requested = false`）仍听暂停；暂停标志不动；
  `startup_autorun = false` 的挂起不改（同 ADR-107）。
- **D7 面板引擎**（`tools/deploy-dash/deploy-dash`）：`Command` 加 `ProjectMeta`、`MetaElements { dbnum, noun, q, start, limit }`、
  `ReinitMeta { dbnums }`；`data/stack.rs` 调后端，`data/remote.rs` 走代理，`data/mock.rs` 给演示数据（17 个 Meta 库、SYST 的
  noun 分组）；`agent_adapter.rs` 映射。读的结果走专用通道、不进状态快照（同 `room_list.rs`）。
- **D8 面板代理与协议**：`GET /v1/project`（短缓存，`?fresh=1` 强制重读）、`GET /v1/project/elements?dbnum=&noun=&q=&start=&limit=`
  （直通、不缓存）；任务种类 `reinit_meta`（`args.dbnums` 可空＝全部），列进 `needs_confirm`，后端没在跑时拒绝并说清，进审计。
  协议结构 `ProjectMeta`、`MetaLibRow`、`MetaElementPage` 与 `JobKindName::ReinitMeta`；`PROTOCOL.md` 记契约。后端太旧
  （`/project/meta` 回 404）时页面说「后端版本没有项目管理接口」。
- **D9 网页**：页签名「项目管理」，放在「设计库」与「房间」之间；新分片 `d3-project.js`（`build.js` 清单里排在 `d2-rooms.js` 后）；
  `switchView` 加 `project`；`JOB_NAME.reinit_meta = '重新初始化必备数据'`；`e2-queue.js` 认 `manual_reinit`。
  行状态判定（纯函数，进 `web-unit.js`）：未入库（水位 0、不在队里）/ 已入库（水位＝文件最新）/ 落后 N 个会话 / 排队中 /
  写入中（`write_state = writing` 且在跑）/ 上次没写完（`writing` 且不在跑）/ 被排除 / 异常。
  重新初始化的确认框（危险样式）写明：清掉这个库在库里的数据，按当前文件重新解析；设计库不动；增量同步暂停中也会执行；
  提交后跳到「增量任务」。
- **D10 文档**：`docs/specs/web-service-api.md` 新增 §4.7.4（三条 `project/meta` 接口），并给单库重新解析接口补一小节
  （现在只在 §4.9 末尾提了一句，契约只写在 handler 注释里），写清新的范围门；
  新增 ADR-108（105、106 已被别的分支占用，107 是上一项）；`CONTEXT.md` 的「初始化准入门」词条补一句人工重新初始化的暂停口径；
  `tools/deploy-dash/docs/DASHBOARD-DESIGN.md` 加「项目管理」一节；`changelog.md` 记一条。

## 4. 任务

cargo 一律经构建锁：`D:\work\plant-code\old\gen-model\output\ops\with-build-lock.ps1 -Jobs 2`，`--offline --locked`，不用
`cargo clean`。下文只写 cargo 参数。面板的 Rust 部分在 `tools/deploy-dash` 自己的 workspace 里跑。

### 阶段 1：后端

#### T1 重新解析的范围门认 SYS meta

**说明**：`dbnum_data_reinitialize` 开头按库号查库类型，改用 `watch_scope_admits(db_type, dbnum)`。

**验收**：

- [ ] 监听名单只含某个 DESI 时：对 SYST 8191 的请求 202；对名单外的 DESI 仍 400，原因原文不变。
- [ ] 没配监听名单时行为逐位不变。

**验证**：`cargo test --lib --offline --locked -- web_service::handlers`。**依赖**：无。**文件**：`src/web_service/handlers.rs`。**规模**：XS。

#### T2 暂停中放行人工 Meta 重新初始化

**说明**：按 D6。

**验收**：

- [ ] 暂停中：Meta + `Reinitialize` + `reinit_requested` 的行出队，注记 `manual_reinit`。
- [ ] 暂停中：Meta 回退重建、设计库人工重解析、Meta 增量窗口都不出队；暂停标志不变。
- [ ] Meta 重解析排着或在跑时，设计库行不出队（阶段闸，钉成用例）。

**验证**：`cargo test --lib --offline --locked -- data_interface::batch_queue data_interface::batch_scheduler`。**依赖**：无。
**文件**：`src/data_interface/batch_queue.rs`、`src/data_interface/batch_scheduler.rs`。**规模**：S。

#### T3 `GET /api/v1/project/meta`

**说明**：按 D2，新模块 `src/web_service/project_meta.rs`，路由挂进 `mod.rs`。

**验收**：

- [ ] `mem://` 库上造 SYST、DICT、DESI 各一，SYST 已入库：回执只有 SYST、DICT 两行；SYST 的元素数与按 noun 计数对得上；DESI 不出现。
- [ ] 队列里有 SYST 的行时，那一行的 `queue` 格带状态、意图与 `task_id`。
- [ ] 读透形态回 `data_face = "read-through"`、`libraries` 照列但不查库，元素数为 `null`。
- [ ] 样例工程（17 个 Meta 库）上 1 秒内返回，不扫设计库文件。

**验证**：`cargo test --lib --offline --locked -- web_service::project_meta`。**依赖**：无。**文件**：`project_meta.rs`（新）、`mod.rs`。**规模**：M。

#### T4 `GET /api/v1/project/meta/{dbnum}/elements`

**说明**：按 D3。

**验收**：

- [ ] 分页、名称搜索、按 noun 过滤都对；`limit` 夹到 500。
- [ ] 口令类键名不出现，且列在 `redacted` 里。
- [ ] 非 Meta 库 400；不存在的 noun 回空页。

**验证**：同 T3。**依赖**：T3。**文件**：`project_meta.rs`、`mod.rs`。**规模**：M。

#### T5 `POST /api/v1/project/meta/reinitialize`

**说明**：按 D4、D5。

**验收**：

- [ ] 缺省：每个 Meta 库各一条 `intent = reinitialize` 的行，工程只扫一次。
- [ ] 名单里有 DESI → 400；读透形态 → 409；回执与 `/update/execute` 同形。

**验证**：同 T3，另跑 `data_interface::manual_update`。**依赖**：T1、T2。**文件**：`project_meta.rs`、`mod.rs`。**规模**：S。

#### 检查点 1

- [ ] 相关模块用例全过；`cargo build --release --offline --locked` 通过。

### 阶段 2：面板引擎、代理与协议

#### T6 协议结构与任务种类

**说明**：`deploy-dash-proto` 加 `ProjectMeta`、`MetaLibRow`、`MetaElementPage`、`JobKindName::ReinitMeta`；`PROTOCOL.md` 记两条读接口与新任务种类。

**验收**：

- [ ] 序列化与 `PROTOCOL.md` 示例逐字段一致（`tests/fixtures.rs` 加样例）。

**验证**：`cargo test -p deploy-dash-proto --offline --locked`。**依赖**：T3–T5 的回执形状。**规模**：S。

#### T7 引擎命令

**说明**：按 D7。

**验收**：

- [ ] `stack.rs` 三条命令打到后端的路径与请求体对；后端 404 时给出「后端版本没有项目管理接口」。
- [ ] `mock.rs` 演示数据能驱动整页；`agent_adapter.rs` 映射有用例。

**验证**：`cargo test -p deploy-dash --offline --locked`。**依赖**：T6。**文件**：`data/mod.rs`、`data/stack.rs`、`data/remote.rs`、`data/mock.rs`、`agent_adapter.rs`。**规模**：M。

#### T8 代理路由与任务

**说明**：按 D8。

**验收**：

- [ ] `GET /v1/project`、`GET /v1/project/elements` 通；`reinit_meta` 不带 `confirm` 被拒、带了入任务表、写审计；后端没在跑时说清原因。
- [ ] 鉴权按 §6 Q1 的结论。

**验证**：`cargo test -p deploy-agent --offline --locked`（`tests/http_api.rs` 加用例）。**依赖**：T7。**文件**：`server.rs`、`backend.rs`、`jobs.rs`、`mock.rs`。**规模**：M。

#### 检查点 2

- [ ] `tools/deploy-dash` workspace 用例全过；`deploy-agent-dev`（mock）起来能取到 `/v1/project`。

### 阶段 3：网页

#### T9 页签与分片

**说明**：按 D9。改 `b-body.html`、`a2-extra.css`、`d3-project.js`（新）、`c3-actions.js`、`e2-queue.js`、`build.js`；
`node tools/deploy-dash/web/build/build.js --write` 重拼 `dashboard.html`，`--check` 逐字节一致。

**验收**：

- [ ] mock 代理下：切到「项目管理」→ 看到 Meta 表与 SYST 的 noun 分组 → 点 USER 看列表与属性 → 点「重新初始化 SYST…」→ 确认 → 跳到「增量任务」。
- [ ] 不在这一页时不发任何读请求。

**依赖**：T8。**规模**：M。

#### T10 网页单测

**说明**：`web-unit.js` 加 `d3-project.js` 纯函数的用例（行状态判定、noun 排序、属性显示过滤、确认文案）。

**验收**：

- [ ] 新用例全过；原有那条 AC-06.2 失败照旧（与本计划无关，干净 HEAD 上一样挂）。

**验证**：`node tools/deploy-dash/tests/web-unit.js`。**依赖**：T9。**规模**：S。

#### 检查点 3

- [ ] mock 走查录屏或截图；拼装一致；面板单测过。

### 阶段 4：文档与真机

#### T11 文档

**说明**：按 D10。**依赖**：T1–T10。**规模**：S（只文档）。

#### T12 真机

**说明**：隔离目录 `D:\work\plant-code\old\_scratch\project-page-e2e\`：全新空 SurrealDB + 本分支 release 后端 + 本分支面板代理，
配置抄 `pbs-rehearsal-r2` 的，只改端口、库地址和产物目录；库里预设队列暂停。

**验收**：

- [ ] 启动后页面上 17 个 Meta 库都是「已入库」，SYST 1512/1512，USER、TEAM、MDB、DB 有行。
- [ ] 点「重新初始化 SYST…」：暂停中照做，水位先归零再回到 1512，行数与之前一致，设计库不动。
- [ ] 点「重新初始化全部必备数据…」：17 条行跑完。
- [ ] 监听名单只含一个 DESI 时，SYST 的重新初始化照样能提交。
- [ ] 测试进程用完按 PID 停掉；现有站点（8482、8322 等）和它们的库全程不碰。

**依赖**：检查点 1–3。**规模**：M（只是运行与记录）。

#### 检查点 4：交付

- [ ] 全部用例过，release 构建过，真机记录写进 `docs/evidence/`。
- [ ] 本地提交，不推送；同样的提交摘到 `refactor` 上的同款分支（那条线自己编不过的话只验面板侧，同 ADR-107）。并到哪条线由你定。

## 5. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 重新初始化 DICT：清库到重载之间，设计库的 UDA 关联（`UdaKeyMap` / `ATT_UDA`）读不到 | 中 | 阶段闸：Meta 行排着或在跑时设计库行不出队（T2 钉用例）；缺省 `data_batch_workers = 1`；T12 核对 |
| 暂停中照做重解析，和「关了增量同步就不写库」的直觉相反 | 中 | 只放行人工点名的 Meta 重解析；确认框写明；队列行注记 `manual_reinit` |
| SYST 里有账户信息（USER 等）被面板读出 | 中 | 口令类属性一律隐去；读元素要不要登录见 Q1 |
| 大 DICT 元素多 | 低 | 分页、上限 500；计数一条 `GROUP BY` |
| Vue 版（Spec 048）落地时要移植 | 低 | 页面逻辑写成独立纯函数，照 ADR-106 原样搬 |
| 主工作区大量未提交改动；本地 `refactor` 与 `origin/refactor` 分叉 | 中 | 只在 `_meta-build` 工作树里做；并线由你定 |
| 面板与后端版本不配 | 低 | 代理收到 404 时页面说清，不报成「读失败」 |

## 6. 需要你定的

:::question
读 SYST 元素明细（含 USER 等账户信息，口令类属性已隐去）要不要登录才能看？

现在面板的只读页（设计库、房间）在免令牌模式下谁都能读，写操作一律要令牌。必备数据状态表只是库号、水位和行数，和其它只读页一样处理。

- [ ] 和其它只读页一样 — 免令牌模式下也能看元素明细
- [x] 元素明细要登录 — 状态表照常能看；点进元素列表时没登录就提示登录
Recommended: 元素明细要登录
:::

:::question
要不要在数据查看里加「和文件对一遍」（按 noun 比较文件里和库里的元素数）？

水位等于文件最新会话就已经说明库里是文件最新一版；逐 noun 对数要再直读一遍 SYS 文件，主要用来排查「水位对、行数不对」这种异常。

- [x] 这次不加 — 靠水位判断，页面上并排显示文件最新会话和库里水位
- [ ] 加 — 每个 Meta 库多一列「文件 / 库」元素数对照
Recommended: 这次不加
:::

## 7. 实施记录

- 分支 `feat/project-management-page`（工作树 `D:\work\plant-code\old\_meta-build\gen-model`，从 ADR-107 那条线拉出，含 pbs-r3 的后端提交），
  本地提交、未推送：`99f6da285` 计划；`a88793789` 后端 T1–T5；`b6859f1f1` 面板 T6–T10；`3f686b5e8` 文档 T11；
  `5f617c012` 补「异常」状态与协议样例；`e1c0cf5fe` 真机发现的三处修复。同样的提交摘到 refactor 线的
  `feat/project-management-page-refactor`（工作树 `D:\work\plant-code\old\gen-model-project-page`，起点 `fix/meta-data-at-startup`），
  无冲突；那条线的后端自己编不过（同 ADR-107），只验了面板侧的 `build.js --check` 与 `web-unit.js`。
- 验证：
  - 后端：`project_meta`、`batch_queue`、`batch_scheduler`、`handlers` 相关 77 条定向用例过；`--lib` 回归 823 条过。
    编测试时构建锁三次按内存红线停掉（可提交余量约 20 GB 起编、跌破 12 GB），改 `CARGO_PROFILE_TEST_DEBUG=0`、`-Jobs 1`
    后过，最低余量 13 GB。
  - 面板：`tools/deploy-dash` 整个 workspace 的用例全过（代理 312、HTTP 38、引擎 208 / 185、协议样例 27 等）；
    `node web/build/build.js --check` 逐字节一致；`web-unit.js` 项目管理 18 条全过，原有 AC-06.2 那条失败照旧。
  - 检查点 2、3（模拟代理 `deploy-agent-dev --mock`）：`caps` 有 `project`，`/v1/project` 回 5 个库（SYST 8191 1512/1512、47 行），
    `/v1/project/elements` 不带令牌 401、带令牌 USER 4 行且 `redacted = [PASSWORD]`；浏览器走查（状态表 → USER → 属性 →
    「重新初始化…」确认框 → 跳到「增量任务」→ 任务记录一行）截图在 `_scratch\project-page\shots\mock-0*.png`。
  - T12 真机：没有照计划在 `_scratch\project-page-e2e` 手工拼后端，而是用最新包（`20261126-pbs-r3`）的副本
    `_scratch\ams-syst-check` 换上本分支的后端与代理，在面板里「创建站点」建 AMS（只听本机，8509 / 8522 / 9598 / 3600）——
    这样代理走的是真实的 stack 驱动，也顺带完成了「部署新 AMS 站点、检查 USER 表」。页面操作用 ego lite（后台任务空间）。
    验收逐条：启动后 17 个 Meta 库全是「已入库」，SYST 1512 / 1512，USER 38、TEAM 67、MDB 50、DB 72；暂停中重新初始化 SYST
    水位 1512 → 0 → 1512、行数与之前一致、设计库没有批次；全部 17 个库约 29 秒跑完；监听名单只含 7997 时 SYST 的重新初始化
    202、名单外的 DESI 8000 400；现有站点没碰。记录在 `docs/evidence/2026-11-26-project-management-page.md`（本地）。
  - 真机发现并修了三处（`e1c0cf5fe`）：D3 的隐去规则漏了 E3D 真实的口令键 `PASS`、`PASEXT`、`LCKPSW`（规则改成
    PASS / PASEXT / PSW / PWD / SECRET / TOKEN）；COMM 的 `UCURD` 让 `limit` 大的页把数据库连接撑断（属性每 25 个元素一条语句、
    超长值只给开头并列入 `truncated`）；「最后写入」显示 UTC（改本机时间）。原单测没抓到第一处，是因为种子里的 `PASSWORD`
    不在 USER 元数据里、解码时就被丢了。
- 与计划不同的地方：
  - D9 页签位置：排在「房间」后面，不是「设计库」与「房间」之间——Spec 038 的网页单测钉了「房间紧跟设计库」。
  - D7 引擎只加 `Command::ReinitMeta`：两条读接口由代理直接问后端（同房间清单），网页走代理的 HTTP；桌面版不做这一页，
    引擎里的读命令没有使用方，就不加。
  - D8 `GET /v1/project` 不做短缓存、没有 `?fresh=1`：后端这条接口是逐库一句 `GROUP BY` 加读十几个文件头，每次进页现读。
  - D2 / D9 的「异常」：后端不带 `anomaly`（七类文件身份异常要拿登记身份对现场文件，那是 `dbnum_statuses` 全量那条路）；
    页面只认「库里水位比文件最新会话还大」（文件回退）一种。
  - T3 读透形态：实现成 `libraries = []` 加一句 warning，不是「照列但不查库」——读透形态不摄入，没有可看、可重新初始化的。
  - T2「Meta 重解析排着或在跑时设计库行不出队」没有另钉用例：数据批次一律独占（ADR-011 / ADR-056），
    `batch_worker::every_data_batch_takes_the_exclusive_lane` 与 `batch_queue::an_exclusive_head_waits_for_the_pool_and_is_never_overtaken`
    已经钉着。
  - T6「`tests/fixtures.rs` 加样例」第一次提交漏了，`5f617c012` 补上。
  - D3 的元素页多了 `truncated`（见上）；模拟数据与样例里的口令键名换成真实的 `PASEXT`、`PASS`。
  - 检查点 1 的 release 构建：可提交内存余量空闲时只有 18～21 GB，`-Jobs 2` 编后端会跌破 12 GB 红线被停掉；用 `-Jobs 1`、
    起编门槛 19.5 GB 编过（约 15 分钟）。红线没动。
  - 测试环境没有按 T12 「用完按 PID 停掉」：AMS 测试站点、它的面板代理（8600）与模拟代理（8661）留着给你看，要停的话在面板里
    「全部停止」。
