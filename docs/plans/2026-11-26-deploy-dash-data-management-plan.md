# 实施计划：部署面板「数据管理」页——照 Surrealist 浏览、查询、修改站点数据库（Vue 版）

- 状态：已批准（2026-11-26，第二稿），已实施（§7）。第一轮四问你选了加写模式、用 CodeMirror、口令原样显示、直接提交到
  `feat/048-deploy-dash-vue`，为此补测了 §1.2 末尾几条；第二轮体积预算选了「全部不压缩，预算放到 2.4 MB」。
- 日期：2026-11-26
- 来由：用户 2026-11-26「参考 `D:\work\plant-code\surrealist` 的数据库查看表和查询功能的实现，在部署监控面板里加上数据管理功能，
  可以和这个一样进行数据查询以及表单的浏览；放在 vue 的工作树里实施」。
- 工作树与分支：`D:\work\plant-code\old\wt92-dash-vue\gen-model`，直接提交到 `feat/048-deploy-dash-vue`（Q4）。Vue 版 M6 已于
  2026-11-26 切换，内嵌的 `dashboard.html` 就是 Vue 产物。工作区里那条不是我的未提交改动（删了 `CLAUDE.md`）不碰：每次提交前看
  `git status`，只按路径提交自己的文件。

## 1. 现状

### 1.1 Surrealist 怎么做（3.9.13，React + Mantine + CodeMirror）

表浏览（`src/screens/surrealist/pages/Connection/views/explorer/`）：

- 左边表清单（`src/screens/surrealist/components/TablesPane`）：取自 `INFO FOR DB` 的结构，按普通表 / 视图 / 关系表排，
  可搜索、置顶；右键：看记录、新建记录、看定义、清空表、删表。
- 右边记录页（`ExplorerPane`）：`SELECT * FROM 表 [WHERE 过滤] [ORDER BY 列 方向, id 方向] LIMIT n START m`；总数
  `SELECT count() AS count FROM 表 [WHERE …] GROUP ALL`；对空列排序取不到行时退回不排序（`hooks.tsx`）。过滤是一段 WHERE 子句，
  先用 SurrealQL 的 wasm 校验语法。可多选（复制 ID / JSON、批量删除）；右键：复制、生成 SELECT / UPDATE / DELETE 语句、删除。
- 表格（`src/components/DataTable`）：列 = 结构里定义的字段 ∪ 这一页数据里出现的键，`id`、`in`、`out` 在前、其余按字母；
  列头点击循环 升序 / 降序 / 不排；标出被索引的列；一页最多画 100 行；点格子打开该记录的检查器；`DataCell` 按值的类型画。
- 记录检查器里以 SurrealQL 写法编辑整条记录，类型（记录链接、时间等）靠 SDK 的 CBOR 保住。

查询（`views/query/`）：

- 多个查询标签页、历史、收藏（带标签）；CodeMirror 的 SurrealQL 编辑器：高亮、格式化、Ctrl+Enter 执行、只执行选中部分；
  变量面板（JSON）。
- 结果区：按语句列出「Query N：X 条，用时 T」，显示方式有合并 / 单条 / 表格 / 图 / 实时，可导出。
- 浏览器里用 SDK 直连 SurrealDB（WebSocket、CBOR 保留类型）。

### 1.2 部署面板与站点数据库

- Vue 版（Spec 048）：运行时依赖只有 `vue`、`pinia`，不引 UI 库、请求库、工具库（方案 §1.3）；单文件、零外部请求
  （§1.4）；产物不压缩（D3：提交进库的 `dashboard.html` 要能看 diff、能自动合并），体积预算 1.3 MB（§3.8），现在
  `dist/index.html` 1.21 MB。页签在 `TopHeader.vue` 与 `uiStore.VIEWS`；HTTP 一律走 `services/apiClient.ts`（令牌、站点路径改写、
  401、切换后作废的答复）；`domain/` 是从旧页面搬来、有同步校验的，新功能的纯函数照「协同」的先例放在视图目录下
  （`views/collab/statusModel.ts`）。
- 浏览器到不了库：站点的 SurrealDB（2.1.4）只听 127.0.0.1，面板又常常是远程看别的服务器；库账号（`stack.toml` `[database]`
  或后端 `work/backend/DbOption.toml` 的 `v_user` / `v_password`，缺省 root）不能出服务器。
- 后端的库：命名空间 = `surreal_ns`（项目代号，样例 1516），库名 = `project_name`（样例 AvevaMarineSample）。
- 实测（样例工程 AMS 测试站点，127.0.0.1:8509；凡要建东西的都在临时命名空间里做，做完已删）：
  - HTTP `POST /sql` 带 `surreal-ns` / `surreal-db` 与 Basic 认证可用；答复是每条语句一项 `{ status, time, result }`。
  - `INFO FOR DB` 列出 118 张表、41 KB；库里没有任何库级用户。
  - `SELECT count() FROM pe GROUP ALL` 23780 行 14 ms；不存在的表返回空结果、不报错。
  - `/sql` 上**整段里有一处语法错误，整次请求 400、一条都不执行**，`information` 带行列号与插入符。
  - USER 的原始记录里 `PASS`（口令串）与 `PASEXT` 照原样在（项目管理页 ADR-108 在后端把它们隐去）。
  - 库级 VIEWER 用户：Basic 认证只带 `surreal-ns` / `surreal-db` 是 401，要再带 `surreal-auth-ns` / `surreal-auth-db`（说明账号
    在哪一层）。带上以后 `SELECT`、`INFO FOR DB` 正常；`DEFINE TABLE` 报「IAM error: Not enough permissions」；`DELETE`、子查询里的
    `CREATE`、`RETURN (UPDATE …)` **不报错、返回空，数据一条不变**（用 root 复查过）。
  - **`/sql` 丢类型**：JSON 和 CBOR 两种答复里，记录 ID、时间、小数、时长、UUID 都成了字符串，值为 NONE 的字段直接不见；
    `<string>` 转换出来的是显示用文字（字符串不加引号，`中文` 回填就是解析错误），不能回填。所以拿这些答复改记录，
    记录链接会被写成字符串。
  - **`POST /rpc` 保住类型**（CBOR 请求体，`query` 方法，参数 `[语句, 变量]`）：记录 ID 标签 8（`[表, 键]`）、小数 10、
    时间 12（`[秒, 纳秒]`）、时长 14、UUID 37；多条语句逐条 `{ result, status, time }`；语法错误回
    `{ error: { code: -32000, message } }`，message 里带行列号和插入符。VIEWER 走 `/rpc` 同样要带 `surreal-auth-*`，读正常、
    `DELETE` 回空数组且库里不变。
  - 记录 ID 以文字作变量、语句写 `<record> $id`：数字键（`probe_t:1`）、标识符键（`probe_t:abc_1`）、数组键
    （`probe_o:[probe_t:2, 0]`）都由库解析对；夹带语句（`probe_t:1; REMOVE TABLE probe_t`）只得到「不能转成记录」的错误。
    表名用 `type::table($tb)` 也可以作变量。
  - CodeMirror 体积（用本工作树的 Vite 8.3.8 打包）：核心 + SurrealQL 语法（`@surrealdb/lezer`，自带高亮标记）不压缩 937 KB、
    压缩 626 KB；改用官方 `@surrealdb/codemirror`（多带 lint 与 `@lezer/javascript`）1,035 KB / 717 KB。`@codemirror/view` 一个包
    就 500 KB，省不掉。
  - 许可证：CodeMirror、Lezer 是 MIT；`@surrealdb/lezer` 的上游仓库（github.com/surrealdb/codemirror）是 Apache-2.0，npm 包里
    没带许可证文件。
  - 代理不发 CSP 头，CodeMirror 运行时注入样式不受限。`gate.mjs` 第 6 项要求产物里的样式与 `src/styles/` 下三份生成的样式
    逐字一致，加第四份手写样式要把它列进去。

### 1.3 缺什么

- 代理到库的通路：带账号、按站点、受令牌保护、保住类型。
- 读写分开：缺省只读要由库保证；写要有明确的入口、确认与审计。
- Vue 端的页面、状态与编辑器。
- 大结果的限额：库是生产库，后端同时在用。

## 2. 目标与不做的

目标：

- 新页签「数据管理」，两块：「表浏览」与「查询」，口径照 Surrealist（§1.1）。
- 缺省只读（VIEWER 账号）；另有「写模式」：用 root 执行，进入要确认，每次执行都要确认、进审计；写模式下表浏览里能新建、
  编辑、删除记录（Q1）。
- 查询编辑器用 CodeMirror：SurrealQL 高亮、补全（Q2）。
- 口令一类属性原样显示（Q3）。
- 通路：浏览器 → 面板代理（令牌）→ 本站点 SurrealDB 的 HTTP `/rpc`。多站点、远程服务器照现有站点路径走。

不做：

- 清空表、删表、导入导出整库的按钮（写模式下要做可以自己写语句）。
- 图模式、实时（LIVE）模式、设计器、结构编辑、变量面板（可以在查询里写 `LET`）。
- 切换命名空间 / 库：固定看站点后端用的那个 ns/db。
- 原生桌面版（deploy-dash GPUI）与旧网页（`web/build`，Spec 048 D2 只收缺陷修复）。

## 3. 设计决定

- **D1 通路**：代理直连本站点 SurrealDB 的 HTTP `POST /rpc`（CBOR，`query` 方法），不经后端，也不用 `/sql`（丢类型，§1.2）。
  后端的 HTTP 缺省听 0.0.0.0、没有令牌，不宜开「执行任意 SurrealQL」的口子；代理本来就是令牌把关的管理面，库又只听本机。
  库端口取 `stack.toml` `[database] port`；账号取 `stack.toml` `[database] user / password`，没写取后端 `DbOption.toml` 的
  `v_user` / `v_password`（和 `stackcfg.rs` 现有的取法同一顺序）；ns/db 取同一份 DbOption 的 `surreal_ns` / `project_name`。
  库没在跑时回 `state = db_down`。
  - CBOR 编解码代理自己写（只用到 map / array / 文字 / 整数 / 浮点 / 标签几种，几百行带单测），不加新 crate：cargo 一律
    `--offline --locked`，改不了 `Cargo.lock`。
  - 给网页的是「带类型标记的 JSON」：普通值照常；特殊值写成 `{"$surreal": 种类, "q": SurrealQL 写法}`，例如
    `{"$surreal":"record","q":"pe:13292_0"}`、`{"$surreal":"datetime","q":"d'2024-01-01T00:00:00Z'"}`、
    `{"$surreal":"decimal","q":"1.5dec"}`。值是整数的浮点、超出 ±2^53 的整数、NONE、UUID、时长、表名、字节、几何、区间同样标记。
    本身就带 `$surreal` 键的对象再包一层，免得认错。认不得的标签标成 `unknown`，含它的记录不许编辑。
  - 本机 HTTP 调用另写：带请求头、超时、答复大小上限（现有 `send_backend_json` 不能带请求头）。
- **D2 缺省只读**：代理第一次用某站点的库时，用 root 执行一次
  `DEFINE USER OVERWRITE deploy_dash_viewer ON DATABASE PASSWORD $pw ROLES VIEWER`（ns/db 同 D1，口令随机，存代理 `run/gui/` 下、
  不出代理）。表浏览和不在写模式下的查询一律用这个账号（带 `surreal-auth-ns` / `surreal-auth-db`）。写语句由库自己挡住：定义类
  报权限错，增删改不报错但不生效（§1.2），所以只读时查询页常驻一句「只读：写语句不会生效，要改数据请进写模式」。
  口令文件丢了或认证失败就重建一次（OVERWRITE）；建不起来就报原因，只读这一路不可用，不拿 root 顶替。
- **D3 写模式**（Q1）：
  - 入口：页面右上「写模式」开关。打开时确认一次（「用 root 直接改 <站点> 的生产库，后端同时在写」）；开着时页面顶部一条
    红色横幅「写模式 · root」。闲置 15 分钟、切站点 / 服务器、刷新页面都自动退出；只存在内存里。
  - 每次执行都确认：确认框写明目标（服务器、站点、ns/db）和要执行的全部语句（条数 + 原文，长的可滚动）。表浏览里的新建 /
    编辑 / 删除也是先生成语句、进同一个确认框。
  - 代理端：`POST /v1/db/write { sql, confirm: true }`，没带 `confirm` 回 409 `confirm_required`（同现有危险操作）；用 root 经
    `/rpc` 执行；每次都进审计（动作 `db.write`：语句原文截 4 KB、逐条状态与条数），代理日志记一行。代理配置 `db_write`
    （缺省开）可以整台关掉：关了不报 `db.write.v1` 能力，页面不显示开关，接口回 403。
  - 编辑记录：抽屉里「编辑」打开 CodeMirror，内容是这条记录去掉 `id` 的 SurrealQL 写法（由 D1 的类型标记生成，类型不丢）；
    保存生成 `UPDATE <id> CONTENT <内容>`。保存前重读一次这条记录，和打开时不一样就在确认框里提示「打开以后被改过」。
    新建：`CREATE <表> CONTENT <内容>`；删除：`DELETE <id>[, <id>…]`（可多选）。
- **D4 代理接口**（能力名 `db.v1`，写另有 `db.write.v1`；**免令牌模式也要令牌**；读不到时 HTTP 200 + `state` / `reason`，
  同 `/v1/rooms`）：
  - `GET /v1/db/info`：库版本、ns、db、只读账号就绪与否、能不能写、表数。
  - `GET /v1/db/tables`：表清单（名称、种类：解析 `INFO FOR DB` 里的 `DEFINE TABLE` 文字，`TYPE RELATION` 是关系表、`AS SELECT`
    是视图）。字段与索引按需取：`GET /v1/db/table?name=`（`INFO FOR TABLE`）。
  - `GET /v1/db/records?table=&start=&limit=&order=&dir=&filter=`：
    `SELECT * FROM type::table($tb) [WHERE 过滤] [ORDER BY 列 方向] LIMIT $limit START $start`。表名作变量；列名加反引号转义；
    `filter` 是 WHERE 子句，原样拼进去（只读账号兜底，长度上限 2 KB）；`limit` 缺省 50、上限 200；取 `limit + 1` 行判断有没有
    下一页。对空列排序取不到行时照 Surrealist 退回不排序。
  - `GET /v1/db/count?table=&filter=`：总数，单独一条、10 秒超时，超时回 `state = timeout`（页面写「总数没数出来」，分页照
    `limit + 1` 走）。
  - `GET /v1/db/record?id=`：`SELECT * FROM ONLY <record> $id`（§1.2：由库解析 ID，夹带不了语句）。
  - `POST /v1/db/query { sql }`（只读账号）与 `POST /v1/db/write { sql, confirm }`（root）：逐条语句
    `{ status, time, result, rows, truncated }`；语法错误回 `state = parse_error` 与原文（行列号、插入符）。每条结果最多 1000 行、
    整个答复最多 8 MB、60 秒超时，超了标 `truncated`。查询文字截 2 KB 进审计，写的截 4 KB。
- **D5 口令类属性原样显示**（Q3）：数据管理页不隐去，它是要登录的管理员工具；项目管理页（ADR-108）的隐去不变。审计只记语句、
  不记结果；语句文字进审计前过一遍代理现有的 `redact`（含 password 等字样整段隐去），所以 `DEFINE USER … PASSWORD …` 这类
  写语句在审计里只剩动作与条数。
- **D6 页面结构**：
  - 页签「数据管理」排在「房间」（有协同时在「协同」）后、「设置」前；`uiStore.VIEWS` 加 `data`；进页才读，不进状态轮询
    （同房间页）；常驻 DOM、`.hidden` 切换（Spec 048 D6）。
  - 文件：`views/data/DataView.vue`（两块切换）、`DbTablesPane.vue`、`DbRecordsPane.vue`、`DbRecordDrawer.vue`、`DbQueryPane.vue`、
    `DbResultPane.vue`、`DbTable.vue`（照 Surrealist `DataTable` 的列规则）、`DbWriteConfirm.vue`、`SqlEditor.vue`；CodeMirror 只在
    `views/data/sqlEditor.ts` 里引（建编辑器、主题、快捷键、补全），组件单测里换成假的；纯函数 `views/data/model.ts`；
    `stores/dataStore.ts`；样式 `styles/data.css`（第四份、手写，`main.ts` 里排在 `collab.css` 后，`gate.mjs` 第 6 项把它列进去）。
    不动 `domain/`。
- **D7 表浏览**：
  - 左：表清单（搜索、按种类分组、本机记住置顶）。
  - 右：记录表。WHERE 过滤（回车生效）；列头点击循环排序；一页 25 / 50 / 100 / 200；刷新；总数异步。列 = 字段定义 ∪ 这一页
    出现的键，`id`、`in`、`out` 在前。
  - 值按 SurrealQL 写法显示：真是记录 ID 的才可点（D1 有标记），点了开那条记录；对象 / 数组折叠显示项数；长文本截断。
  - 点行开记录抽屉：SurrealQL / JSON 两种看法；复制；「在查询里用」把 `SELECT * FROM <id>` 放进查询编辑器。写模式下多
    「编辑」「删除」，表头多「新建记录」，行可多选删除。
- **D8 查询**：
  - 编辑器用 CodeMirror（Q2）：`@surrealdb/lezer` 的 SurrealQL 高亮（颜色取面板明暗主题的变量）、行号、括号配对与自动补全、
    撤销、查找（Ctrl+F）、补全关键字和本库表名；Ctrl+Enter 执行，有选中时只执行选中。
  - 多标签页、历史（最近 50 条）、收藏（命名），存浏览器本机，按服务器 + 站点分。
  - 结果按语句一条一卡：状态、用时、条数、截断提示；表格 / SurrealQL / JSON 三种看法；复制、下载 CSV（本机生成）。
  - 语法错误：卡片里原样显示，编辑器里把出错位置标出来。
  - 只读时 SELECT 没有 LIMIT 先确认一次（库是生产库）；写模式下每次执行都走 D3 的确认框，按钮写「以 root 执行…」。
- **D9 依赖与体积**（Q2）：
  - 新增运行时依赖（锁定版本）：`@codemirror/state`、`view`、`commands`、`language`、`autocomplete`、`search`，`@lezer/highlight`，
    `@surrealdb/lezer`（连带 `@lezer/common`、`@lezer/lr` 等）。不用 `@surrealdb/codemirror`：多 100 KB（lint、内嵌 JavaScript
    语法），主题还得自己配。
  - Spec 048 的「运行时只依赖 vue、pinia」改成「另允许上面这几个编辑器包，只能在 `views/data/sqlEditor.ts` 里引」（ESLint 加
    一条限制）；体积预算见 §6。
  - 许可证：MIT 与 Apache-2.0 全文放进 `index.html` 的一段注释（约 13 KB，随产物走），仓库里另放 `web-vue/THIRD-PARTY-NOTICES.md`。
- **D10 并发与作废**：沿用 `apiClient` 的纪元与 `guarded()`：切站点 / 服务器时在途的答复作废、写模式退出；同一块连点只采纳
  最后一次。已经发出去的写照样会执行，答复作废也照样进审计；确认框没点确定之前切换，就作废这次写。
- **D11 模拟**：`deploy-agent-dev --mock` 给 `/v1/db/*` 内置样例：几张表、几十条带各种类型的记录、一条语法错误、只读下被挡住的
  写语句；写接口真改内存里的样例，走查能看到效果。网页单测与走查用它。
- **D12 文档**：ADR-109（D1–D5、D9；编号查过各分支，109 未被占用）、`PROTOCOL.md` 6.15（项目管理页的分支已占 6.14）、
  Spec 048 `plan.md`（依赖规矩与体积预算）、`DASHBOARD-DESIGN.md`、`changelog.md`。

## 4. 任务

cargo 一律经构建锁（`D:\work\plant-code\old\gen-model\output\ops\with-build-lock.ps1`，`--offline --locked`），不用 `cargo clean`。
网页在 `tools/deploy-dash/web-vue` 里跑 `npm run check`。只按路径提交自己的文件到 `feat/048-deploy-dash-vue`，本地提交，不推送。

### 阶段 1：代理与协议

#### T1 CBOR 与库连接

**说明**：按 D1、D2。新模块 `deploy-agent/src/surreal_cbor.rs`（编解码、带类型标记的 JSON、特殊值的 SurrealQL 写法）与
`deploy-agent/src/db_access.rs`（取配置、本机 HTTP、`/rpc` 调用、只读账号）。

**验收**：

- [x] 用 §1.2 实测抓到的答复字节做样例：记录 ID（数字、标识符、数组键）、时间、小数、时长、UUID、NONE、语法错误、多条语句
  都解对；特殊值的 SurrealQL 写法能被库原样读回（T10 真机验）。
- [x] 从站点配置取出端口、ns、db、root 账号（口令不进日志、不进答复）。
- [x] 第一次用时建只读账号；口令文件丢了或 401 时重建一次；建不起来时说清原因、不拿 root 顶替。
- [x] 本机 HTTP 调用：带请求头、超时、答复大小上限（超了断开并报「结果太大」）。

**验证**：单测，加一个假的 SurrealDB（tokio 起的小服务，回放实测字节），覆盖：正常、语法错误、401 重建、超时、超大。
**规模**：L。

#### T2 `/v1/db/*` 端点

**说明**：按 D3、D4、D11。路由、允许的方法表、能力名、免令牌模式也要令牌、`confirm`、`db_write` 开关、审计、模拟样例。

**验收**：

- [x] 列名转义、`INFO FOR DB` 解析出表种类、按语句截断、审计文字隐去，都有单测。
- [x] `tests/http_api.rs`：不带令牌 401（含免令牌模式）；写不带 `confirm` 409；`db_write = false` 时 403 且不报能力；模拟站点的
  各条接口各一条；库没在跑时 `db_down`。

**验证**：`cargo test -p deploy-agent`。**依赖**：T1。**规模**：M。

#### T3 协议与样例

**说明**：`deploy-dash-proto` 加 `DbInfo`、`DbTables`、`DbTableInfo`、`DbRecordsPage`、`DbCount`、`DbRecord`、`DbQueryRequest`、
`DbWriteRequest`、`DbQueryResult`；`tests/fixtures/db-*.json` 往返；`PROTOCOL.md` 6.15（含带类型标记的 JSON）。

**验证**：`cargo test -p deploy-dash-proto`。**规模**：S。

#### 检查点 1

- [x] `tools/deploy-dash` 整个 workspace `cargo test` 全过。

### 阶段 2：Vue 页面

#### T4 依赖与规矩

**说明**：按 D9。`npm install --save-exact` 加编辑器包（`package.json`、`package-lock.json`）；ESLint 限定只在 `sqlEditor.ts` 里引；
Spec 048 `plan.md` 改依赖规矩；`gate.mjs` 改体积预算、样式比对加 `data.css`；许可证注释与 `THIRD-PARTY-NOTICES.md`。

**验证**：`npm run check` 照旧全过。**规模**：S。

#### T5 纯函数 `views/data/model.ts`

**说明**：带类型标记的值 → 显示文字 / SurrealQL 写法 / 普通 JSON / CSV；列合并与排序（`id`、`in`、`out` 先）；排序三态；编辑、
新建、删除生成语句；LIMIT 提醒判定；历史去重与上限；从错误文字里取行列。

**验证**：vitest，每个函数覆盖边角，特别是 SurrealQL 写法（转义、中文、嵌套、各特殊类型）。**规模**：M。

#### T6 `stores/dataStore.ts`

**说明**：表清单、记录页、总数、单条记录、执行查询、写（确认流程、保存前重读比对）；写模式的进入、闲置退出、切换退出；
纪元 / `guarded()`；历史与收藏存本机（`storageKeys.ts` 登记新键）。

**验证**：vitest（假 `api`、假时钟）。**依赖**：T5。**规模**：M。

#### T7 视图、编辑器与页签

**说明**：按 D6–D8；`TopHeader.vue` 加页签、`uiStore.VIEWS` 加 `data`、`App.vue` 挂 `DataView`；`styles/data.css`（含暗色）。

**验收**：

- [x] 模拟代理下：切到「数据管理」→ 表清单 → 点表看记录 → 过滤 / 排序 / 翻页 → 点行看记录 →「在查询里用」→ 执行 → 三种看法 →
  语法错误标出位置 → 只读下写语句「没有生效」说清。
- [x] 写模式：进入时确认 → 横幅 → 编辑一条（类型不丢）、新建、多选删除，每次都过确认框 → 闲置与切换时自动退出。
- [x] 不在这一页时不发任何 `/v1/db/*` 请求。

**依赖**：T2、T4、T6。**规模**：L。

#### T8 门禁

**说明**：`npm run check` 全过（lint、类型、单测、域同步、样式、DOM 契约、台账、`gate.mjs`）；`gate.mjs --write` 更新
`dashboard.html`；Spec 048 的走查场景照样跑通（新页签不影响旧场景）。

**规模**：S。

#### 检查点 2

- [x] 模拟代理走查截图；产物体积在新预算内。

### 阶段 3：文档与真机

#### T9 文档

**说明**：按 D12。**规模**：S。

#### T10 真机

**说明**：本分支 release 代理接 AMS 测试站点（`_scratch\ams-syst-check`，8509 / 8522），用 ego lite 走一遍并截图。

**验收**：

- [x] 读：表清单与 `INFO FOR DB` 一致；`pe`、`USER` 能浏览、过滤、排序、翻页；USER 的 `PASS`、`PASEXT` 原样显示；记录链接可点。
- [x] 查询：多条语句、语法错误标出位置、只读下 `DELETE …` 不生效（root 复查库里不变）、大结果截断。
- [x] 写模式只在测试站点库里的一张专用表（`dash_write_check`）上做：新建一条带记录链接 / 时间 / 小数的记录 → 在抽屉里改另一个
  字段 → root 复查类型都还在（`type::is::*`）→ 删除 → 删表。审计里每一次都有。
- [x] 现有站点和它们的库全程不碰；只读用户留在测试站点的库里（记入证据）。

**规模**：M。

#### 检查点 3：交付

- [x] 全部用例与门禁过；本地提交到 `feat/048-deploy-dash-vue`（只含自己的文件），不推送；证据写进 `docs/evidence/`。

## 5. 风险

| 风险 | 影响 | 应对 |
| --- | --- | --- |
| 写模式误操作改坏生产库 | 高 | 缺省只读；进写模式要确认，开着时红色横幅，闲置 15 分钟退出；每次执行列出全部语句与目标再确认；不提供清空表 / 删表按钮；审计；代理配置可整台关掉 |
| 自由查询拖垮生产库（没有 LIMIT 的大 SELECT） | 高 | 只读时没有 LIMIT 先确认；表浏览一律分页；代理 60 秒超时与 8 MB 截断只护住代理和浏览器，库端还是会算完 |
| 编辑记录时后端同时改了它 | 中 | 保存前重读比对，变了就在确认框里提示；仍是后写的覆盖先写的（不加锁），写进说明 |
| 自己写的 CBOR 还原类型出错，把数据写坏 | 中 | 用实测字节做单测；认不得的类型不许编辑；真机用 `type::is::*` 复查 |
| 只读账号建不起来（root 口令不对、库版本不支持角色） | 中 | `db/info` 写清原因，只读这一路不可用；不拿 root 顶替 |
| 只读下写语句不报错、返回空，人以为改成了 | 中 | 常驻提示；只读下结果为空的写语句，卡片写「只读，没有生效」 |
| 产物体积：现 1.21 MB，加编辑器后约 2.2 MB | 中 | §6 定预算；页面自己的代码另压 |
| 口令类属性原样出现在页面上 | 中 | 要登录才能用；审计只记语句；项目管理页照旧隐去 |
| 第三方许可证 | 低 | D9：全文随产物走 |
| 在库里多了一个库级用户 `deploy_dash_viewer` | 低 | 只读角色、口令只在代理；ADR 与安装说明写明，要删用 `REMOVE USER` |
| 直接提交到 `feat/048`，带上别人的未提交改动 | 低 | 每次提交前看 `git status`，按路径提交 |
| 新页签影响 Spec 048 的走查场景（页签顺序 / 数量） | 低 | 跑全部场景；需要时登记 |
| 与 `feat/project-management-page` 合并冲突（`server.rs`、`PROTOCOL.md`） | 低 | 节号用 6.15、能力名不同；合并时按块解 |

## 6. 需要你定的

都定了：

- 第一轮：Q1 加写模式 → D3；Q2 CodeMirror → D8、D9；Q3 原样显示 → D5；Q4 直接提交到 `feat/048` → 头部。
- 第二轮：产物体积预算全部不压缩、放到 2.4 MB（守住 Spec 048 D3「提交进库的 `dashboard.html` 要能看 diff、能自动合并」）。
  另一个选项是编辑器单独预压缩、预算 2.0 MB，没选。

## 7. 实施记录

证据的细节在 `docs/evidence/2026-11-26-deploy-dash-data-page.md`（仓库忽略）。

- **阶段 1（T1–T3，`4615a2300`）**：`surreal_cbor.rs`、`db_access.rs`、`db_admin.rs`、`db_mock.rs`，协议类型与 10 份夹具。
  检查点 1：`tools/deploy-dash` 整个 workspace 的 `cargo test` 全过（代理库 348 条另 1 条忽略、`http_api` 40 条，协议 18 + 28 条，
  桌面面板 208 + 185 条，其余各组全过）。
- **阶段 2（T4–T8，`ce1392361`）**：`npm run check` 全过（Vitest 34 个文件 1198 条），产物 2,254,742 字节。
- **检查点 2**：模拟代理上 ego lite 走查五轮通过。Spec 048 的 9 份场景全跑（`walk-all.ps1`）286/287，和基线一样只差 L1；
  `walk-verdict.js --milestone M6` 断言、请求、页面结构、SC-1、SC-8 都过，只有 21 张截图超差。逐张定位：顶栏多了一个页签、时刻和用时、
  手机宽度重排。登记成 `walk-plan.json` 的新出口 `M6-data`（M6 的登记不动），判定通过。`walk-verdict.js` 的存储检查认
  `storage.localPrefixes`，附录 B 多的 `aios_dash_data:` 前缀照抄进去。
- **T9**：ADR-109；`PROTOCOL.md` 6.15（另改了开头的修改记录和第 1、1.1、1.2、2、3.2、6.10、7、9 节）；Spec 048 `plan.md` v2.9；
  `DASHBOARD-DESIGN.md` 第 22 节；`changelog.md`。
- **T10（真机）**：本分支的 release 代理换到 AMS 测试站点（原程序备份在 `_scratch\data-page\backup\`）。接口、只读浏览与查询、
  写模式（只在 `dash_write_check` 上：新建 → 只读 DELETE 不生效 → 抽屉里改 → 删除 → 删表）全部通过；root 用 `type::is::*` 复查类型都在；
  审计里每次查询和写都有；结束时表数、`USER`、`pe` 的条数和开始前一样。库里留下库级只读用户 `deploy_dash_viewer`。
  计划里待实测的三样也在真库上试过：`ORDER BY ⟨a-b⟩` 成立；`LIMIT $lim START $start` 作变量翻页对；
  `SELECT * FROM ONLY <record> $id` 取不存在的记录回空、夹带语句只得到「不能转成记录」。
- **和计划的出入**：
  - 纯函数在 `stores/dataModel.ts`，不是 `views/data/model.ts`：ESLint 分层不许 stores 引 views，而 store 要用它们。
  - 写确认框是 `modals/DbWriteModal.vue`（和别的弹窗放在一起），不是 `views/data/DbWriteConfirm.vue`。
  - root 账号只取后端 `DbOption.toml`（D1 写的是先看 `stack.toml` 的 `[database] user / password`）：`stack.ps1` 起库、探库都只用
    DbOption 的账号，照它取才是同一个库。
  - 列名用 SurrealDB 自己的 `⟨…⟩` 转义（D4 写的是反引号），和带类型标记的 `q` 一致。
  - 代理关掉写模式时「写模式」按钮置灰、说明原因（D3 写的是不显示）。
  - 许可证清单 15 个包（多了 `@codemirror/language` 带进来的 `@codemirror/streamparser`，现在打包时被摇掉了，照样列上），
    注释约 19 KB（D9 估 13 KB）。
  - 提示文字里不说「生产库」，说「站点在用的库」：测试站点上也说得通。
- **留下的**：
  - 顶栏多一个页签以后，手机宽度的横向溢出（L1）从 400 变成 458；1440 宽时左边第一个站点标签出了省略号。L1 修不修仍由你定。
  - 库级只读用户 `deploy_dash_viewer` 留在测试站点的库里。
- **补修（#394）**：表格下方的「共 N 条」在过滤条件带 `dbnum` 时不对。SurrealDB 2.1.4 的 `count() … WHERE … GROUP ALL`
  命中 `pe_dbnum_noun` 时只算索引键上的条件，和项目管理页 #391 是同一个坑。测试站点上 `pe` 过滤
  `dbnum = 8191 AND noun = 'USER'` 再加名称含 acco，表里 1 行却写「共 38 条」；`dbnum = 8191 AND sesno > 1000` 写 1207，
  实际 1 行。代理带过滤条件时改成对子查询计数（`d52099c65`），不带条件的整表计数不变。release 代理换到
  测试站点后（原程序备份在 `_scratch\project-vue\backup\`，只按 PID 停了代理），5 组条件的总数和行数逐条一致，
  `pe`、`USER`、`pe_owner` 的整表计数和换前同值，页面上同一条件写「共 1 条」。接口规格里 `dependency_rows`
  「要精确数」给的语句是同一个坑，一并改了（#395）。
- **补修（#399）**：带过滤条件再点列头排序时，第一页就不是排序后的前几行，翻页有重复和遗漏。同一版本在条件命中的
  索引上做 `ORDER BY … LIMIT … START` 会先按索引顺序截再排序（和项目管理页 #398 是同一个坑）。代理带过滤条件又要排序时
  改成子查询里过滤、外层按「这一列、id」排序截取、再取这一页的整条记录，不带条件的排序只补 id 第二排序键，不排序的不变
  （`c7da4de37`）。测试站点换上 release 代理后，`pe` 上 5 组条件逐页取完都不重不漏、有序（换前 USER 每页 7 缺 16 行、
  `dbnum = 8191` 按 name 缺 137 行、按 sesno 缺 155 行）；页面上 USER 每页 25 行按 name 排，换前第一页缺 CHULL、CHULLFWD、
  CHULLMID、WELDP 翻不到，换后从 ACCOM、ASSY、CHULL 起一个不少。
- §4 的勾选按本节的记录补上（2026-11-26，#394 时）。
