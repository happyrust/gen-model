# ADR-109：部署面板的「数据管理」页经代理走 SurrealDB 的 `/rpc`（CBOR）读写站点库、保住类型；缺省用库级只读账号，写模式用 root、每次确认并进审计

- 状态：**已接受**（2026-11-26。实施计划第二稿经 plannotator 批准：加写模式、用 CodeMirror、口令一类属性原样显示、直接提交到 `feat/048-deploy-dash-vue`；
  产物全部不压缩、预算放到 2.4 MB）。实施中，见文末「实施记录」。
- 日期：2026-11-26
- 沿用：ADR-106（网页面板由 Vue 组件构建成单个内嵌 HTML、运行时依赖只有 `vue` 与 `pinia`、产物不压缩）。本篇在它的依赖边界上开一个口子
  （决策 6）。项目管理页的 ADR-108 在后端隐去 `USER` 的口令属性，本页不隐去（决策 5），两边各管各的（两页现在都在
  `feat/048-deploy-dash-vue` 上，见 ADR-108 文末「Vue 版落地」）。
- 计划：`docs/plans/2026-11-26-deploy-dash-data-management-plan.md`。协议：`tools/deploy-dash/deploy-dash-proto/PROTOCOL.md` 6.15。

## 背景

- 用户要在部署面板里像 Surrealist 那样浏览站点数据库的表、执行查询（2026-11-26）。站点的 SurrealDB（2.1.4）只听 127.0.0.1，
  面板又常常是远程看别的服务器；库的 root 账号不能出服务器。浏览器到不了库，只能经代理。
- 实测（AMS 测试站点；凡要建东西的都在临时命名空间里做，做完已删）：
  - HTTP `/sql` 的 JSON 和 CBOR 答复里，记录 ID、时间、小数、时长、UUID 都成了字符串，值为 NONE 的字段直接不见；拿这样的答复改记录，
    会把记录链接写成字符串。`POST /rpc`（CBOR 请求体，`query` 方法）保住全部类型。
  - 库级 VIEWER 用户：`SELECT`、`INFO` 正常；`DEFINE` 报权限错；`CREATE`、`UPDATE`、`DELETE`（含子查询里的、`RETURN (UPDATE …)`）
    不报错、返回空、数据不变。Basic 认证要多带 `surreal-auth-ns` / `surreal-auth-db`，不带是 401。
  - `<record> $id` 由库自己解析记录 ID，夹带语句只得到「不能转成记录」的错误；`type::table($tb)` 可以把表名作变量。
  - 一段语句里有一处语法错误，整次一条都不执行，错误里带行列号和插入符。
  - CodeMirror 核心加 SurrealQL 语法（`@surrealdb/lezer`）用这套 Vite 打包，不压缩约 0.94 MB；官方 `@surrealdb/codemirror` 再多约 0.1 MB。
- 代理这边的 cargo 一律 `--offline --locked`，加不了新 crate。

## 决策

1. **通路：代理直连本站点 SurrealDB 的 HTTP `POST /rpc`（CBOR），不经后端，不用 `/sql`。** 后端的 HTTP 缺省听 0.0.0.0、没有令牌，
   不宜开「执行任意 SurrealQL」的口子；代理本来就是令牌把关的管理面，库又只听本机。找库的规矩和 `stack.ps1` 一致：地址、端口取
   `stack.toml` 的 `[database]`，root 账号只取后端 `DbOption.toml` 的 `v_user` / `v_password`（起库用的就是它），ns/db 取同一份的
   `surreal_ns` / `project_name`。CBOR 编解码代理自己写（`surreal_cbor.rs`，只用到几种主类型和 SurrealDB 的标签），本机 HTTP 调用也另写
   （带请求头、超时、答复大小上限）。
2. **给网页的是带类型标记的 JSON。** JSON 表达不了的值写成 `{ "$surreal": 种类, "q": SurrealQL 写法, "v": 普通写法 }`。`q` 照
   SurrealDB 自己的输出写（`⟨…⟩` 转义、`d"…"`、`1.5dec`、`1f`），库能原样读回，网页编辑记录、生成语句都用它。认不得或写不回去的值
   （NaN、无穷大、区间、不认识的标签）标成 `unknown`，含它的记录不许编辑。
3. **缺省只读，由库保证。** 代理用 root 在库里建一个库级 VIEWER 用户 `deploy_dash_viewer`（口令随机，存站点的
   `run/gui/db_viewer.json`，不出代理）。表浏览和不在写模式下的查询都用它。建不起来就报原因，不拿 root 顶替。只读下写语句不报错、
   不生效，所以查询页常驻一句提示，结果卡上写「只读，没有生效」。
4. **写模式：root 执行，进入要确认，每次执行都确认、进审计。** 开着时页面顶上一条红色横幅；闲置 15 分钟、切服务器或站点、
   刷新页面都退出，只存在内存里。每次执行先弹窗列出目标（服务器、站点、ns/db）和全部语句。代理端 `POST /v1/db/write` 要
   `confirm: true`（否则 409），审计 `db.write`。`agent.toml` 的 `db_write = false` 可以整台关掉：不报 `db.write.v1`、页面上的
   「写模式」按钮置灰并说明原因、接口 403。表浏览里的编辑、新建、删除也是先生成语句、走同一个确认框；编辑保存前重读这条记录，变了就在确认框里提示
   （仍是后写的覆盖先写的，不加锁）。不提供清空表、删表的按钮。
5. **口令一类属性原样显示。** 数据管理是要令牌的管理员工具，看的是库里的原样。审计只记语句（截断，过一遍代理的隐去规则），
   不记结果。
6. **查询编辑器用 CodeMirror 6，Vue 面板的运行时依赖为此放开。** 另允许 `@codemirror/state`、`view`、`commands`、`language`、
   `autocomplete`、`search`，`@lezer/highlight`，`@surrealdb/lezer`（连带 `@lezer/common`、`@lezer/lr` 等），版本写死；ESLint 规定只有
   `views/data/sqlEditor.ts` 能引它们。不用 `@surrealdb/codemirror`：它多带 lint 和内嵌的 JavaScript 语法，主题还得自己配。产物仍不压缩，
   体积预算 1.3 MB 放到 2.4 MB。运行时包的许可证全文随产物走（`index.html` 开头的注释），仓库里另有
   `web-vue/THIRD-PARTY-NOTICES.md`。
7. **接口都要令牌，免令牌模式下也一样。** 读不到时 HTTP 200 加 `state` / `reason`（同 `/v1/rooms`）。大结果有限额：表浏览一律分页，
   每条语句最多给 1000 行，答复最多 8 MB，查询 60 秒、总数 10 秒超时；只读时没写 LIMIT 的 SELECT 先问一句。

## 后果

- **好处**：不用离开面板、不用把库账号交给人，就能看站点库里的表和记录、查数据、改个别记录；类型不丢，改完的记录链接仍是记录链接。
- **代价一：代理多了一个「在站点库上执行任意 SurrealQL」的口子。** 只读那一路靠库的权限兜底；写那一路靠令牌、确认、审计和
  `db_write` 开关。`PROTOCOL.md` 第 7 节「能做的事的上限」相应改写。
- **代价二：库里多了一个库级用户 `deploy_dash_viewer`。** 只读角色，口令只在代理；要删用 root 执行
  `REMOVE USER deploy_dash_viewer ON DATABASE`（代理下次用时会再建）。
- **代价三：自由查询能拖慢库。** 代理的超时和截断只护住代理和浏览器，库那边还是会算完；后端同时在用这个库。
- **代价四：网页大了一倍。** 产物从约 1.21 MB 到 2.25 MB（`@codemirror/view` 一个包就约 0.5 MB）。走内网，一次加载。
- **代价五：自己写的 CBOR 编解码要自己维护。** SurrealDB 换大版本时要重测标签和写法；实测的答复字节已经进了单测。
- **代价六：编辑记录没有锁。** 保存前重读只能提醒「打开以后被改过」，确认以后后写的覆盖先写的。

## 备选

- **经后端转发**：后端已经连着库，但它的 HTTP 缺省听 0.0.0.0、不要令牌，在它上面开执行任意语句的口子风险大。
- **用 `/sql`**：最简单，但类型全丢，没法安全地改记录。
- **加 CBOR crate**：`--locked` 下改不了 `Cargo.lock`；用到的 CBOR 子集也小。
- **只读也用 root，靠页面判断语句是不是写**：省一个库用户，但页面的判断总有漏的（子查询里的写、`RETURN (UPDATE …)`），
  只读要由库保证才可靠。
- **口令属性隐去**（同 ADR-108）：要在代理里认字段名，和「原样看库」矛盾；用户选了原样显示。
- **编辑器单独预压缩、预算 2.0 MB**：压缩过的那一块在 `dashboard.html` 里看不了 diff，用户没选。
- **不引编辑器，用文本框**：产物不变大，但没有高亮、补全、撤销、查找，也标不出语法错误的位置；用户选了 CodeMirror。

## 实施记录

- 2026-11-26：代理与协议 `4615a2300`（`surreal_cbor.rs`、`db_access.rs`、`db_admin.rs`、`db_mock.rs`，协议类型与 10 份夹具）。
  `tools/deploy-dash` 整个 workspace 的 `cargo test` 全过。
- 2026-11-26：网页 `ce1392361`（表浏览、查询、写模式）。`npm run check` 全过（Vitest 34 个文件 1198 条），产物 2,254,742 字节。
  模拟站点上用 ego lite 走查五轮通过：浏览、查询、语法错误、写模式改和删、没有 LIMIT 的确认、深色主题。
- 和计划的出入：
  - 纯函数放在 `stores/dataModel.ts`，不是计划写的 `views/data/model.ts`：ESLint 分层不许 stores 引 views，而 store 要用这些函数。
  - 写确认框在 `modals/DbWriteModal.vue`，和别的弹窗放在一起，不是计划写的 `views/data/DbWriteConfirm.vue`。
  - root 账号只取后端 `DbOption.toml`，不先看 `stack.toml` 的 `[database] user / password`：`stack.ps1` 起库、探库都只用
    DbOption 的账号，照它取才是同一个库。
  - 列名照 SurrealDB 自己的写法用 `⟨…⟩` 转义，不是计划写的反引号：和 `q` 的写法一致。
  - 代理关掉写模式时，「写模式」按钮置灰、悬停说明原因，不是计划写的不显示：人能看出是这台代理关掉了，不会以为页面没这个功能。按钮认的是
    `/v1/db/info` 的 `write_allowed`，和 `db.write.v1` 同源。
  - 顶栏多一个页签以后，手机宽度下的横向溢出（Spec 048 登记的旧问题 L1）从 400 变成 458（视口 390）；那条走查断言本来就不过，
    判定不变。L1 修不修仍由用户定。
  - 许可证清单是 15 个包（多了 `@codemirror/language` 带进来的 `@codemirror/streamparser`；它现在打包时被摇掉了，照样列上），
    注释约 19 KB（计划估 13 KB）。
- 2026-11-26：Spec 048 的 9 份走查场景 286/287，和基线一样只差 L1；请求和旧页面一致（不进这一页就不发 `/v1/db/*`）。超差的
  21 张截图逐张定位后登记成 `walk-plan.json` 的新出口 `M6-data`，判定通过。
- 2026-11-26：真机（AMS 测试站点，release 代理）。只读浏览与查询、写模式在专用表 `dash_write_check` 上新建、改、删、删表都通过；
  root 用 `type::is::*` 复查，记录链接、时间、小数改完仍是原类型；只读下的 DELETE 没有生效；记录 ID 里夹带的 `REMOVE TABLE` 只得到
  「不能转成记录」；审计里每次查询和写都有。库里留下 `deploy_dash_viewer`。证据在 `docs/evidence/2026-11-26-deploy-dash-data-page.md`
  （仓库忽略）。
- 1440 宽时顶栏左边第一个站点标签出了省略号（多了一个页签）。
