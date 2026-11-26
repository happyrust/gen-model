# ADR-108：部署面板「项目管理」页——必备数据库进页才读、元素明细要登录，人工重新初始化走现成的重新解析，队列暂停时照样执行

- 状态：**已接受**（2026-11-26）。计划 `docs/plans/2026-11-26-project-management-page-plan.md` 经用户在 Plannotator 里审过、无批注批准，
  两道待定题按推荐值定。
- 日期：2026-11-26
- 修订：
  - ADR-107 决策 3（暂停只放行 Meta 首载）——再加一个例外：人工点名的 Meta 库重新解析。
  - 人工「重新解析」（`POST /api/v1/dbnums/{dbnum}/data/reinitialize`，2026-09-10 重新计算契约 C3）的范围门：改成与发现、
    调试限定同口径，SYS meta 不受监听限定。
- 沿用：ADR-102（房间清单进页才读、不进状态轮询）、ADR-103（暂停时放行人确认过的那一库）、ADR-107（Meta 阶段整组）、
  ADR-011 / ADR-056（数据批次一律独占）。
- 编号：动笔前复查过各分支，105（协同中继）、106（部署面板 Vue 版）、107（Meta 库启动入库）已被占用。

## 背景

- ADR-107 之后，站点每次启动都会把从没入过库的 SYST 等必备数据放进库里，但面板上看不到：「设计库」页只列 DESI / ISOD，
  面板协议的库行只有 6 格，没有水位、文件会话和写状态；`/api/v1/query` 的 `e3d.element.*` 与 `/tree/*` 读的是文件，看不到
  「库里到底有没有」。
- 用户 2026-11-26 要求：在部署监控面板里加一个「项目管理」页，类似房间标签页，能查看 SYST 等数据，并能手动重新初始化。
- 后端已经有人工重新解析：`enqueue_manual_update_with(selected, reinitialize = true)` 只把点名的库改成整库重建（清库在 worker
  冻结点），其余 Meta 库照「随批」规则只追新会话，设计库不动。缺的是：① 它的范围门用 `watch_scope::admits(dbnum)`，
  配了监听名单时 SYST 直接 400；② 一次一个库、每次扫一遍工程；③ 它不是首载，增量同步暂停时一直排着；④ 面板没有入口。

## 决策

1. **范围同 ADR-107 决策 1**：Meta 阶段整组（SYST / COMM / MISC / GLB / GLOB / DICT），页面默认选中 SYST。用户 2026-11-26 选定。
2. **两条只读接口**（`src/web_service/project_meta.rs`）：
   - `GET /api/v1/project/meta`：项目身份、数据面形态、队列是否暂停，以及 Meta 库逐行（文件、文件头上此刻的最新会话、
     应用水位、`initialized`、`write_state`、队列行、排除原因、未删除元素数、按 noun 计数）。名单取登记表里 Meta 类型的行，
     文件最新会话只读这十几个库自己的文件头；不走 `dbnum_statuses` 全量（那要扫整个工程，系统库又只在全量形态里出现）。
     元素数逐库一句 `GROUP BY noun`，走 `pe_dbnum_noun` 索引。
   - `GET /api/v1/project/meta/{dbnum}/elements?noun=&q=&limit=&start=`：只收 Meta 库；从 `pe` 取一页（名称升序，`limit` 缺省 50、
     上限 500），属性取 `pe.refno` 链着的 noun 属性行（`refno.*`，每 25 个元素一条语句），经 `NamedAttrMap` 按属性元数据解码。
     **属性键名含 PASS / PASEXT / PSW / PWD / SECRET / TOKEN（不分大小写）的一律不出**（样例工程里是 USER 的 `PASS`、
     `PASEXT` 与 USWL 的 `LCKPSW`），回执 `redacted` 列出被隐去的键名；值太长的（数组超过 64 项、字符串超过 2000 字，
     如 COMM 的 `UCURD`）只给开头，键名列在 `truncated`。
3. **批量重新初始化** `POST /api/v1/project/meta/reinitialize { dbnums? }`：缺省＝本项目全部没被排除的 Meta 库；名单里有别的库
   一个都不排、400 说清；一次扫描、一次入队，回执与 `/update/execute` 同形。单库接口保留，两条入口的范围门都改用
   `watch_scope_admits(db_type, dbnum)`（库类型取登记行，取不到只按库号判）。
4. **暂停时照做**（用户 2026-11-26 选定）：`batch_queue::is_manual_meta_reinit`＝Meta ∧ `Reinitialize` ∧ `reinit_requested`，
   `PauseExemptions` 放行它，队列行注记 `pause_release = manual_reinit`。回退检测排出来的 Meta 重建、设计库的人工重新解析、
   Meta 增量窗口仍听暂停；暂停标志不动。重新解析做完的换阶段由 ADR-107 决策 5 接住。理由：「项目管理」页上的重新初始化
   和房间页的重新初始化一样是人的显式动作，现场站点又多半暂停着，不放行就是「点了没反应」。
5. **面板**：代理直连后端读（`GET /v1/project`、`GET /v1/project/elements`，不缓存、不进状态轮询，读不到时 HTTP 200 + `state`），
   重新初始化走任务 `reinit_meta`（危险操作要 `confirm`，后端没在跑时拒绝，进审计与任务记录）。能力表多一项 `project`。
   **元素明细要登录**（用户 2026-11-26 选定）：免令牌模式只放行只读 GET，`/v1/project/elements` 例外照样要令牌，
   状态表照常能看。网页新页签「项目管理」排在「房间」后面（Spec 038 钉了「房间紧跟设计库」）。

## 没做的

- 设计库的重新初始化入口、CATA 的查看与整库入库、编辑 SYST 数据。
- 「和文件对一遍」（按 noun 比文件里与库里的元素数）：水位等于文件最新会话已经说明库里是文件最新一版。用户 2026-11-26 选定这次不加。
- 桌面版界面（deploy-dash 原生 UI）。Vue 版面板（Spec 048）当时没做，后来在 `feat/048-deploy-dash-vue` 落地，照 ADR-106 把
  `d3-project.js` 的纯函数原样搬（见文末「Vue 版落地」）。
- 读透形态（`store_mode = mem`）：不摄入数据，状态接口回 `data_face = read-through` 与空表，元素与重新初始化回 409。

## 后果

- 重新初始化一个 Meta 库期间（清库到重载完）库里没有它的行；数据批次一律独占，期间没有别的数据批次并发，设计库任务排在
  它前后。SYST 在样例工程上不到 1 秒；DICT 视大小。
- 关着增量同步也会写库（人工点名的那几个库）；确认框与队列表的提示都写明。
- 面板读 SYST 元素会看到 USER 一类账户名与描述；口令类属性不出服务器，元素明细要登录。同一张表在「数据管理」页
  （ADR-109）里口令一类属性原样显示——那是要令牌的管理员工具，看库里的原样；两页各按自己的 ADR，这一页的说明条照旧写「已隐去 …」。

## 实施记录（2026-11-26）

- 代码：后端 `web_service/project_meta.rs`（三条接口）、`web_service/handlers.rs`（单库重新解析的范围门）、
  `batch_queue.rs` / `batch_scheduler.rs`（`is_manual_meta_reinit`、`PauseExemptions`、`manual_reinit`）；面板 `deploy-dash-proto`
  （`ProjectMeta`、`MetaElementPage` 等与两份样例）、`deploy-agent`（`/v1/project*`、任务 `reinit_meta`）、引擎 `Command::ReinitMeta`、
  网页 `d3-project.js`。
- 提交（`feat/project-management-page`，起点 ADR-107 那条线的 `2b3d781f4`）：`99f6da285` 计划、`a88793789` 后端、
  `b6859f1f1` 面板、`3f686b5e8` 文档、`5f617c012` 「异常」与协议样例、`e1c0cf5fe` 真机修复；同样的提交摘到了 refactor 线的
  `feat/project-management-page-refactor`（起点 `fix/meta-data-at-startup`）。
- 真机（样例工程 AMS，用最新包的面板新建站点）上发现并修了三处：USER 的口令键 `PASS` / `PASEXT` 与 USWL 的
  `LCKPSW` 原规则漏隐去；COMM 的 `UCURD`（几千项的引用数组）让大页把数据库连接撑断；「最后写入」显示 UTC。
  决策 2 按修复后的口径写。
- 暂停中重新初始化 SYST 约 1.3 秒（水位 1512 → 0 → 1512，行数不变），全部 17 个库约 29 秒，队列行注记 `manual_reinit`；
  监听名单只含 7997 时 SYST 的重新解析 202、名单外的设计库 400。
- 验证见 `docs/evidence/2026-11-26-project-management-page.md`（本地）与计划 §7。

### Vue 版落地（feat/048，2026-11-26）

- 计划 `docs/plans/2026-11-26-deploy-dash-vue-project-page-plan.md`。上面这些提交（ADR-107 四个、本篇的计划与六个，取 refactor 线那一份）
  按原顺序 `cherry-pick -x` 到 `feat/048-deploy-dash-vue`，没合并 refactor、不带 PBS；解过冲突的提交说明末尾写了怎么解的：
  `dashboard.html` 取 Vue 产物；旧网页只留 `qStatus` 与 `JOB_NAME` 两处纯逻辑（`d3-project.js` 等不带，feat/048 上旧网页已退场）；
  代理的「免令牌模式也要令牌」并进 `token_even_when_open`（和 `/v1/fs`、`/v1/e3d`、`/v1/db` 一组）；PROTOCOL 里这一节改叫 6.16，
  DASHBOARD-DESIGN 里放第 23 节。
- 网页：`web-vue/src/stores/projectModel.ts`（8 个纯函数原样搬，只加类型标注）、`stores/projectStore.ts`、`views/project/`、
  `styles/project.css`；页签排在「房间」后。和旧网页不同的两处：切换服务器以后正看着这一页就重读；能力表里没有 `project`
  时也作废在飞的读取。队列页的「放行」提示与任务名经 `domain/` 同步。
- 验证见 Vue 版计划 §7。
