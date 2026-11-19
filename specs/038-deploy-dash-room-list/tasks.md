# 038 部署监控面板的房间清单任务

**状态**：已批准（2026-11-19，随 [plan.md](./plan.md) 一并批准）。做完一条勾一条。

依据：[spec.md](./spec.md)（2026-11-18 批准；修订 2 于 2026-11-19 批准并已并入正文）与 [plan.md](./plan.md)。路径都相对本仓根
（`d:\work\plant-code\old\gen-model`）。`[P]` = 可与同组其它 `[P]` 任务并行。

**定位纪律**：这棵树别人也在改，本功能要动的文件里有 25 个带着未提交的改动（plan.md「基线」），行号活不过一小时——
下面一律用函数名 / 字面量定位。动每份共享文件之前先看 `git diff -- <文件>`，不回退、不改写别人的块。

**cargo**：一律经编译锁（`output\ops\with-build-lock.ps1`，`-Jobs 2`），不用 `cargo clean`。下文只写 cargo 参数；
面板的三个包在 `tools/deploy-dash` 这个工作区里跑。`node` 的两条命令（网页单测、`build.js`）不占编译锁。

**完成判据**：每条任务回到 spec.md 的成功标准与 plan.md 的阶段门。每个阶段门把只属于 038 的改动导成补丁存到
`output\spec038\patches\`（不进库）。没有用户明确确认不提交代码，任何情况不推送。

**新代码放哪**：后端的计数放新文件 `src/fast_model/spatial_room_counts.rs`；面板服务的缓存判定与请求处理放新文件
`tools/deploy-dash/deploy-agent/src/room_list.rs`；面板这边「后端应答 → 读取结果」的解析与取数线程放新文件
`tools/deploy-dash/deploy-dash/src/room_list.rs`；网页放新分片 `tools/deploy-dash/web/build/d2-rooms.js`。共享文件里只留接线。

**只在隔离环境实测**：环境 (b)（`output\spec036\env-b\`：数据库 18209、后端 18222、面板服务 18650）与模拟面板（18651）。
不碰 8600 / 8022 / 8009、`releases\`、任何服务器。地址、账号、口令、令牌不进任何文档、日志、命令输出。

## 实现时必须守住的现有约定（不改）

- `src/fast_model/spatial_rooms.rs` 测试段里钉取数写法的源码钉：生产段走图遍历 `->room_relate`，不出现
  `FROM room_relate WHERE in IN`；过滤已删除成员写成 `out.deleted != true`。抽共用拼装函数（T103）之后这几条原样通过；
  新文件同样遵守。T103 动手前逐条读一遍并记下测试名。
  （P1 实际：钉守的这几件事没变、三条断言原文没改，但语句抽走以后钉的落点跟着换到了 `panel_member_rows_sql`——
  「原样通过」做不到，理由与改法见 plan.md「有意改动的现有断言」第 6 条。）
- `src/web_service/room_rebuild_regression_tests.rs` 里钉欠账评估的几条（`AlignmentDebtSnapshot`、
  `alignment_debt_health`、`owed_outside_scope`）：本功能只调用 `owed_dbnums_in_scope()`，不改 `room_recompute.rs`。
- 不带 `member_counts` 的 `GET /api/v1/spatial/rooms` 响应逐字节不变；路由表（`src/web_service/mod.rs`）不动。
- 面板两对枚举同名同序（`deploy-agent/src/backend.rs` 文件头的说明、`deploy-dash/src/agent_adapter.rs` 的对照）：
  新变体紧跟 `ListDbnums` / `Dbnums`，两边位置一致。
- 面板协议「只加字段不改版本」（`PROTOCOL.md`）：新字段都带缺省，`schema` 不升。
- 网页只改 `tools/deploy-dash/web/build/` 下的分片，`deploy-agent/src/dashboard.html` 只由 `build.js --write` 生成。
  `build.js` 的静态检查要过：不用原生 `alert(` / `confirm(` / `prompt(`，不写 `.title =` 和 `title="`（提示用 `data-tip`），
  顶层函数与标识符不重名，用到的元素 id 必须在标记里且不重复。
- 网页单测用 `grab()` 按名字抠函数：要测的函数写成顶层 `function 名字(…) {`、以单独一行的 `}` 结束。
- `c2-status.js` 里 room 开头的那组函数与桌面版 `model.rs` 的 `room_view` 一组是「同一套判断、同一套话」：本功能不改这组函数，
  只在它们旁边加调用。
- 读清单不进状态：`Rooms` 事件不改状态序号、不唤醒状态长轮询；面板服务自己从不主动发 `ListRooms`。

## P0：基线与只读核对（不改产品代码）

- [x] T001 基线快照。记 HEAD、`git status --porcelain` 的行数、plan.md「基线」里列的每个文件的 `git diff --numstat`；把本功能要动的
      现有文件当时的内容各存一份到 `output\spec038\baseline\`（保持相对路径）；写导补丁的小脚本
      `output\spec038\export-patch.ps1`（对着留底用 `git diff --no-index` 逐个文件比，新文件整份算，输出到
      `output\spec038\patches\<阶段>.patch`）。新建证据文档 `docs/evidence/2026-11-19-spec038-room-list.md`，§0 记基线与
      各文件的在飞块（只记文件名与函数名）。
- [x] T002 [P] 基线测试留底：`node tools/deploy-dash/tests/web-unit.js`（应 286 过 / 0 败）、
      `node tools/deploy-dash/web/build/build.js --check`、面板三个包 `test`（036 收尾时 509 / 0 / 2）、
      `check -p deploy-dash --features gui`、后端 `test --lib spatial_rooms`（记通过 / 失败 / 忽略数）。与此处不符先查原因；
      基线里已经失败的逐条记名，之后不算本功能的回归。
- [x] T003 [P] 口径复核。确认环境 (b) 还在（`/api/v1/health` 可读、房间模型就绪）；重跑
      `output\spec038\caliber-check.ps1 -Reset` 与 `caliber-noun.ps1`：215 间 / 205 间有树 / 树合计 61,952 / 管道分支合计 1,520 /
      去掉管道分支后 205 间全等。数变了（房间模型换过代）以新数为准，同步改 plan.md 与 spec.md 修订 2 里的数字。
- [x] T004 [P] 只读核对两个前端的房间清单排序：是否原样沿用后端返回的次序（plant3d-web 的
      `src/composables/roomTreeNodes.ts` 及它取清单的那一处；另一个前端的位置见 Spec 037）。有前端自己重排 → 记进证据 §1
      并报用户；本期不改前端。**结果**：两个前端都自己按自然序重排（`useRoomTree.ts` 的 `compareRoomNum`、
      `room_tree.rs` 的 `compare_rooms`），plan.md D7 已更正为网页按同一排法排（证据 §1.2；已报用户）。
- [x] T005 [P] 读两处模拟数据源的房间状态机（`DEPLOY_DASH_MOCK_ROOM_STEP_MS`、固定场景 `Fixture`），列出它们各能进到哪些房间状态；
      「未通过」「0 间房」「后端停止」里缺哪一种，记下来由 T305 补。
- [x] T006 [P] 找齐接线点（清单进证据 §1）：穷举 `UiEvent` / `Command` / `BackendEvent` / `BackendCommand` 的 `match`；
      钉 `caps`、端点表、状态 fixture 的断言（含有没有逐字节往返的）；`deploy-dash` 对 `deploy-agent` 与协议包的依赖是哪几个
      可选特性、`events.rs` 在不带这些特性时能用哪些类型（决定读取结果的类型放哪、模拟清单能不能两处共用）；
      `deploy-dash/src/http.rs` 的错误长什么样（连接被拒与超时分不分得开）。
- [x] T007 [P] 复查：`docs/adr/` 下一个可用编号（预计 ADR-102）；接口文档 §4.13.4 的位置；036 的 T607 升版本号动了哪些文件
      （036 证据 10.8）以及当时编发布版用的参数；`CONTEXT.md` 里「房间归属」「房间代号」两条的现有写法。
- [x] T008 [P] 找到 036 P5 用的模拟面板起法与无头浏览器脚本（`output\spec036\` 下），确认还能在 18651 上起并截图；
      不行就记下替代办法。不开桌面窗口。

**阶段门 G0**：证据 §0 – §1 齐；基线数字与 plan.md 一致，或差异已查清；留底与导补丁脚本可用（空跑一次，补丁为空）。

## P1：后端按需给构件数

- [x] T101 `src/fast_model/spatial_tree_view.rs`：`const TUBE_UNIT_NOUNS` 改成 `pub(crate) const`，只改可见性。
- [x] T102 新文件 `src/fast_model/spatial_room_counts.rs`，在 `src/fast_model/mod.rs` 登记（该文件带别人的未提交改动，只加一行）。
      先写纯函数与单测：输入「房间及其面板」与「(面板, 成员, 成员 noun) 行」，输出每间房的构件数与四类不计入的合计。
      单测至少：① 同一成员挂在同一间房的两块面板上只算一次；② 同一成员属于两间房时两间各算一次；
      ③ noun 属于 `TUBE_UNIT_NOUNS` 的不计（大小写、首尾空白不敏感）；④ 负实体不计（用 `is_negative_noun`）；
      ⑤ 房间自己的面板作为成员出现时不计；⑥ noun 读不出的不计并进 `missing`；⑦ 没有面板的房间为 0；
      ⑧ 行里出现不属于任何房间的面板时忽略、不崩。依赖：T101。
- [x] T103 `src/fast_model/spatial_rooms.rs`：把 `resolve_members_durable` 里逐面板的查询片段抽成共用的拼装函数
      （可选带 `out.noun` 一列），`resolve_members_durable` 改为调用它，行为不变——现有测试与源码钉原样通过。
      实际：抽出来的是 `panel_member_rows_sql(panel_keys, with_noun)`；现有 6 条测试原样通过，源码钉的三条断言一字不改、
      落点改为抽出来的函数，另加逐字相等的用例钉住语句没变（plan.md「有意改动的现有断言」第 6 条）。
- [x] T104 `spatial_room_counts.rs`：取行（用 T103 的拼装函数；一条语句最多 200 块面板，分块顺序执行；`.check()` 不省）、
      计数、15 秒封顶（`tokio::time::timeout`）；读透形态（`crate::options::data_face().is_read_through()`）直接答
      `unknown`；出错 / 超时答 `failed` 并带原因（原因里不带连接串、账号一类的东西）；记 `elapsed_ms`；欠账库号调
      `crate::data_interface::room_recompute::owed_dbnums_in_scope()`，`None` 原样传成 `null`。不拿任何房间锁或库任务锁。
      依赖：T102、T103。
      实际：多一种 `failed`——读回的行里有记录号解析不了的，整次不给并说明条数（不悄悄丢行）；`excluded` 只在 `ready`
      时给；先读欠账库号（自带 2 秒封顶），剩下的时间给计数，合计不超过 15 秒（plan.md 设计 §1、§2 已同步）。
- [x] T105 `spatial_rooms.rs`：`RoomListItem` 加 `member_count: Option<Option<u64>>`、`RoomsResponse` 加
      `member_counts: Option<…>`，都带 `skip_serializing_if`；`room_list_items` / `list_rooms` 里这两处恒为 `None`。
      测试：`list_rooms` 的结果序列化后不含 `member_count`、`member_counts` 两个键（对 JSON 字符串断言）；
      带构件数时 `Some(None)` 序列化成 `null`。
- [x] T106 `src/web_service/handlers.rs`（带 +523/−115 的在飞改动，先看 diff）：请求结构 `SpatialRoomsReq`
      （身份 flatten + `member_counts`），`spatial_rooms` 按开关分两路——关：与现在完全相同的路径；开：`list_rooms` 之后
      在 async 里补构件数。开关用 `spatial_query::parse_flag`（与 `tubes` 同一个）。只动 `spatial_rooms` 函数与它的请求结构。
      依赖：T104、T105。
      实际：两路都走 `list_rooms_with_model`（`list_rooms` 是它的薄封装），开了才拿同一代模型的面板去数；
      非法的开关值答 400（与 `tubes` 一样）。
- [x] T107 源码钉（放新文件的测试段）：`spatial_room_counts.rs` 生产段含 `TUBE_UNIT_NOUNS` 与 `is_negative_noun`、
      不含字面量 `"BRAN"`；不含 `FROM room_relate WHERE in IN`；含 `owed_dbnums_in_scope`。依赖：T104。
- [x] T108 `test --lib spatial_room`（新老都过）与一次后端全量 `test --lib`；数字进证据 §2。依赖：T101 – T107。
- [x] T109 隔离环境实测。先存一份换之前不带参数的 `GET /api/v1/spatial/rooms` 响应；编发布版后端（参数照 T007 查到的），
      旧可执行文件另存，把新的换进环境 (b)，只重启 18222。写 `output\spec038\accept-counts.ps1`（由 `caliber-check.ps1` 改）：
      带 `member_counts=1` 读清单，对有树的 205 间逐间比房间树的 `count`，核对没有面板的 10 间为 0、合计、`excluded`；
      不带参数的响应与换之前逐字节比；带参数连读 5 次记用时。结果进证据 §2。依赖：T108。
      实际：11 项验收全过（三轮，结果逐字相同）；数一遍 3.8 – 5.8 秒，超过 3 秒，已报用户；试过把语句拆小并发，没有用，已撤回，
      源码与隔离环境都保持顺序执行（plan.md D12，证据 §2.5 – §2.7）；另量了计数期间状态刷新要读的四个后端接口，最慢一次 0.18 秒。

**阶段门 G1**：后端新老测试全过；205 间 0 处不等、没有面板的 10 间为 0、合计 61,952、`excluded.tube_units` 合计 1,520；
不带参数的响应换前换后逐字节相同；用时进证据，**超过 3 秒先报用户**。导补丁 `p1.patch`。
（2026-11-19 通过；`p1.patch` 已导出。留一项等用户决定：要不要另立一项，给后端另开数据库连接并行数。）

## P2：协议与面板服务

- [x] T201 协议包 `src/misc.rs`：`RoomRow`、`RoomsRead`、`RoomList`（字段见 plan.md 设计 §3；缺省给全，少字段也能解析）；
      `state` / `counts` 的取值做成常量；`src/lib.rs` 加 `paths::ROOMS`（`/v1/rooms`）并导出新类型。
- [x] T202 协议包 `src/status.rs`（带在飞改动）：`BackendHealth` 加 `room_generation: String`（缺省空串、空串不发），
      放在房间那一组字段里。
- [x] T203 [P] 协议包 `tests/fixtures/rooms.json`（一份 `ok`，带各种边角行）与 `tests/fixtures.rs` 的用例：解析与往返；
      少 `room_generation` 的旧状态 fixture 仍能解析；不认识的 `state` 取值能原样读成字符串。依赖：T201、T202。
- [x] T204 面板服务 `src/backend.rs`：`BackendEvent::Rooms(…)` 插在 `Dbnums` 之后，`BackendCommand::ListRooms` 插在
      `ListDbnums` 之后。**与 T301 同一步落地**：面板这边的两个枚举和所有穷举处同时补上臂（先空臂或回 `not_provided`），
      保证 `test --no-run` 与 `check -p deploy-dash --features gui` 都过。依赖：T201、T006。
- [x] T205 面板服务 `src/state.rs`：`Snap` 加最近一次读取结果、收到时刻、`rooms_seq`、在飞标记（发出时刻）。
      不进状态快照的拼装。
- [x] T206 新文件 `deploy-agent/src/room_list.rs`（在 `src/lib.rs` 登记）：纯函数「最近一次结果能不能直接用」
      （`ok`、不超过 60 秒、代号与状态一致或状态没有代号）加单测；请求处理：判定 → 需要就发 `ListRooms`
      （在飞不重复发；在飞超过 30 秒视为丢了、可再发）→ 用专用通道等到 `rooms_seq` 变化或 25 秒到点 → 拼 `RoomList`。
      等待上限做成可配，测试里调小。依赖：T204、T205。
- [x] T207 `src/server.rs` 接线（干净文件）：`Shared` 加专用通道；`BackendEvent::Rooms` 落账（写 `Snap`、`rooms_seq` 加一、
      通知专用通道、**不发布状态**）；`allowed()` 登记 `["v1", "rooms"]` 只认 GET；`route_authed()` 加这一条，`fresh` 从查询串取；
      `h_info` 的 `caps` 加 `rooms`。依赖：T206。
- [x] T208 `tests/http_api.rs` 新用例（用现有的脚本后端 `ScriptedBackend`）：① 首次 `GET /v1/rooms` 发出恰好一个 `ListRooms`，
      喂事件后拿到清单；② 一分钟内再读不再发命令；③ `fresh=1` 再发一次；④ 两个并发请求只发一个命令、都拿到结果；
      ⑤ 最近一次不是 `ok` 时下一次读会再发；⑥ 状态里的代号变了以后不复用；⑦ 没有事件时到点回 `error`；
      ⑧ 喂 `Rooms` 事件前后 `/v1/status` 的 `seq` 不变；⑨ 不带令牌 401、`POST` 回 405 且 `Allow: GET`；
      ⑩ `/v1/info` 的 `caps` 含 `rooms`；⑪ `backend_down` / `initializing` / `blocked` / `ok` 且 0 行四种结果原样到达（SC-005）。
      依赖：T207。
- [x] T209 [P] `deploy-dash-proto/PROTOCOL.md`：§2 端点表、§3.2 `caps`、§3.3 状态字段、§5.4 两张对照表、§6 新增 `GET /v1/rooms`
      一小节（什么时候直接给、等待上限、不进状态）。依赖：T201 – T207。
- [x] T210 `test -p deploy-dash-proto -p deploy-agent`；数字进证据 §3。依赖：T201 – T209。

**阶段门 G2**：协议包与面板服务的测试全过，T208 的 11 条都在；桌面窗口版能编译。导补丁 `p2.patch`。

> **G2 实施记录（2026-11-19，证据 §3）**：协议包 + 面板服务 265 通过 / 0 失败；三个包 539 通过 / 0 失败 / 2 忽略（基线 509 / 0 / 2，
> 多 30 条）；T208 的 11 条是 `rooms_01` … `rooms_11` 十一个函数；桌面窗口版、只看驱动、不带缺省特性三种组合都能编译。
> 与任务原文的出入：
> - T206：「能不能直接用」多一个条件——状态说后端在跑（plan.md D8）；等待上限放在 `deploy-agent/src/config.rs` 的
>   `AgentConfig.rooms_wait_max`（任务里没列这个文件）。
> - T204 / T301 / T302 / T306：面板包这边的枚举、适配器、`room_generation` 贯通、远程与只看驱动的作答都在这一步落地（plan.md D9）；
>   两处模拟与本机取数先放了临时的 `not_provided` 臂，T305 / T304 换掉；`NullDriver` 不改（plan.md D10）。
> - T209：新小节编号是 6.11（接在末尾，不改已有编号）；另补了文首变更记录、§8 一句、§9 出入表第 26 行。
> - **留给 T307 的尾巴**：桌面窗口版现在多 11 条「常量没有用到」的警告（面板自己的 `room_list.rs` 里的取值常量，要等 T303 / T304
>   才有人用）；T307 要核对它回到只有既有的 1 条。
> - T109（P1 的隔离环境验收）当时还没做（发布版后端在等机器空档），P2 不依赖它，先做了；T109 与 G1 已在 P3 期间补完（证据 §2.5 – §2.7）。

## P3：各数据来源

- [x] T301 面板 `src/data/mod.rs`：`Command::ListRooms`（`ListDbnums` 之后）；`src/events.rs`：`UiEvent::Rooms(…)`
      （`Dbnums` 之后）。读取结果的类型按 T006 的结论放：协议包的类型在 `events.rs` 里能直接用就直接用，否则在新文件
      `deploy-dash/src/room_list.rs` 里放面板自己的一份。`src/agent_adapter.rs` 两个方向各加一臂加单测（照 `Dbnums` 那条）。
      （与 T204 同一步落地。）
- [x] T302 状态里的代号贯通：`src/model.rs` 的后端健康信息加 `room_generation`；`src/json.rs` 的 `RoomSnap::apply` 把
      `generation` 写进去（`from_health` 已经在读）；`src/agent_adapter.rs` 带进协议；`src/data/remote.rs` 反方向带上。
      单测：健康信息里有 / 没有代号两种。这几份文件都带在飞改动，先看 diff。
- [x] T303 新文件 `deploy-dash/src/room_list.rs`：纯函数「后端应答 → 读取结果」加单测，逐条覆盖 plan.md 设计 §5
      第一行的映射：404；200 且 `status` 六种取值；有 / 没有 `member_counts` 键；`member_counts.status` 三种；
      `member_count` 为数 / `null` / 缺；`owed_dbnums` 为数组 / `null` / 缺；`dbnum`、`name` 为 `null`；其它 HTTP 状态；
      应答不是 JSON；连不上。
- [x] T304 `src/data/stack.rs` 接线：`Command::ListRooms` → 房间取数线程（新的通道加忙标记，搭法照 `trigger_dbnums` /
      `dbnums_loop`，线程体放 `room_list.rs`）；`backend_ok` 为假直接答 `backend_down`，不发请求；否则
      `http::get` 读 `/api/v1/spatial/rooms?member_counts=1`（20 秒超时）后交给 T303；**每个命令必出一个 `UiEvent::Rooms`**
      （忙的时候来的命令并到在飞的那一次）。依赖：T301、T303。
- [x] T305 两处模拟（`deploy-agent/src/mock.rs`、`deploy-dash/src/data/mock.rs`，各带五百多行在飞改动）：模拟清单两处各放一份、
      内容逐字相同（T006 结论：`deploy-dash` 不带 `remote` 特性时没有 `deploy-agent` 与协议包这两个依赖，反方向会成环，
      无法共用），并加一条默认特性下跑的对齐测试（两边造出的清单逐行相等，缺省行数与 5000 行各比一次）——固定十几行，含不同库同房间号、名称为空、所在库未知、0 构件、构件数未知；
      `DEPLOY_DASH_MOCK_ROOMS=<n>` 时造 n 行（房间号、库号、数字都由下标算出，可重现）；按模拟当时的房间状态作答
      （忙 → `initializing`，未通过 → `blocked`，后端停止 → `backend_down`，0 间房 → `ok` 且空清单）；T005 发现缺的状态
      在这里补入口。状态里的 `room_generation` 模拟也给，模拟的重新初始化跑完后换一个值。依赖：T301。
      实际：两份放在新文件 `deploy-agent/src/mock_rooms.rs` 与 `deploy-dash/src/data/mock_rooms.rs`（标记行之间 345 行逐字相同，
      一条测试逐行比两份源码，另一条比两边造出的清单），两个 `mock.rs` 只接线；固定清单 12 间房 / 40 块面板，与模拟的房间卡片
      对得上；多了 `counts=`、`owed=`、`fail-every=` 三个开关，重算边期间照真实后端给清单（plan.md D13）；T005 没有发现缺的状态，
      不用补入口。
- [x] T306 其余来源：`src/data/remote.rs`、`src/watch.rs`、`src/app.rs` 的 `NullDriver` 对 `ListRooms` 回 `not_provided`
      加一句原因；`app.rs` 两处事件 `match` 对 `Rooms` 不处理。依赖：T301。
- [x] T307 三个包 `test`、`check -p deploy-dash --features gui`；数字进证据 §4。依赖：T301 – T306。
      实际（证据 §4.3）：598 通过 / 0 失败 / 2 忽略（G2 时 539 / 0 / 2，多 59 条）；桌面窗口版能编译，警告回到既有的 1 条；
      只看驱动、不带缺省特性两种组合也能编译，0 条警告。
- [x] T308 隔离环境实测：编发布版面板服务，旧的另存，换进环境 (b)，只重启 18650。① `/v1/rooms` 215 行，逐行与后端一致；
      ② 停掉 18222 后读清单，一秒内答 `backend_down`，再把后端起回来；③ 连续读清单 20 次（`fresh=1`）期间 `/v1/status`
      的耗时与不读时对比；④ 首次读取计时 5 次；⑤ 换回旧后端（T109 留的那份）读一次：`counts = unsupported`、清单照常，
      再换回新后端。结果进证据 §4。依赖：T307、T109。
      实际（证据 §4.4）：① 215 行，12 项检查全过（换回新后端后又跑一遍，同样全过）；② 跑了四遍——状态发现后端停了之后
      39 次读取全部答 `backend_down`（0.8 – 44.6 毫秒），发现之前的一两秒如实作答（plan.md D14），后端每遍都起回来并核对过；
      ③ 跑了两遍，`/v1/status` 的应答中位 1.1 → 1.0 毫秒，状态序号每秒前进 0.49 → 0.49；④ 经面板服务 3.7 – 5.0 秒
      （中位 3.75 秒），直接问后端中位 3.86 秒；⑤ 旧后端上清单 215 行照常、`counts = unsupported`，已换回新后端。

**阶段门 G3**：三个包测试全过、桌面窗口版能编译；T308 五项都有数；读清单期间状态刷新无明显变慢。导补丁 `p3.patch`。

> **G3 实施记录（2026-11-19，证据 §4）**：三个包 598 通过 / 0 失败 / 2 忽略（G2 时 539 / 0 / 2，多 59 条：面板服务 7 条，
> 面板 26 条在两个程序里各跑一次）；桌面窗口版、只看驱动、不带缺省特性三种组合都能编译，G2 留的 11 条临时警告没有了。
> T308 五项都有数：逐行比对全过；读清单期间状态刷新没有变慢；经面板服务到后端一共读了 59 次，3.72 – 5.26 秒，
> 面板服务这一层不添时间，超过 5 秒的 2 次都在后端刚重启之后（SC-009 的 5 秒是目标值，plan.md D12）；旧后端上清单照常、
> 构件数标「不提供」。`p3.patch` 已导出并复核（面板三个包累计 29 个文件，+2,893 / −11）。
> 与任务原文的出入：
> - T308 ②：「停掉 18222 后读清单，一秒内答 `backend_down`」要从状态发现后端停了算起（状态每 2 秒探一轮）；发现之前的
>   一两秒有三种如实的答法：留着的清单照给、去问后端的报「连不上后端」、并到在路上那一次的拿同一个结果（plan.md D14）。
>   代码没有为此改，已报用户。
> - T308 ② 跑了四遍、两种场景（只读留着的 / 停后立刻重新读取）。头一遍有两条检查没过，都是检查本身的写法：一条没有排除
>   还在路上的读取，一条读的是后端启动后先空着的那个健康字段（`features.room.generation`）；改了测量脚本后重跑三遍都过，
>   产品代码没有改（证据 §4.4 ②）。
> - T308 ③ 跑了两遍，另用一个探针逐次记了状态序号变化的时刻：读取既不多触发、也不推迟状态刷新。
> - 换面板服务用的脚本（`output\spec038\swap-agent.ps1`）在最后一步卡住过，面板服务本身已经起来；再用之前要修。
> - T307 的测试与检查是上一段会话跑的，命令行没有留在日志里，证据按日志内容写。

## P4：网页「房间」页

- [x] T401 新分片 `web/build/d2-rooms.js` 的纯函数，先写单测（`tools/deploy-dash/tests/web-unit.js`，带 +263 的在飞改动，
      只追加一段，不动旧用例）：搜索匹配（四个字段、不分大小写、空词全中）；按库筛（多选、「未知」一项）；只看无构件
      （只留构件数为 0 的，未知不算）；三者叠加；房间号自然序（plan.md D7：`R43` < `R432`、`R2` < `R10`、字母不分大小写、
      同号按名称再按编号——用两个前端自己的那组例子，后端给的次序打乱了也排得回来）；四种排序正反（未知恒在最后、
      相等按自然序名次）；摘要（N / M / K / U）；
      库选项（去重、升序、「未知」在最后）；说明文字（plan.md 设计 §6 的表逐行；SC-005 的四句两两不同且非空）；旧清单留不留；
      过期判定；构件数一格（数 / 「未知」/ 「—」）；后端不给构件数时两项功能停用；5000 行筛选加排序的计时守护
      （阈值放宽到 200 毫秒，防抖动误报）。
- [x] T402 `web/build/b-body.html`（+3 在飞）：`#view-tabs` 里「设计库」后加 `data-view="rooms"` 的按钮；`#view-dbnums` 之后加
      `section#view-rooms`（结构见 plan.md 设计 §6）；房间卡片里 `#room-counts` 改成按钮。`web/build/a2-extra.css`
      （+8/−2 在飞）：可点表头、说明区、「已过期」标记、库筛选弹层、按钮式文字链的样式，尽量用现有类。
- [x] T403 `d2-rooms.js`：页面状态（最近一次结果、留着的旧清单、读取中、筛选与排序条件、自动重读用的记号）；
      收到清单时按自然序排一次、把名次记在行上（D7）；
      `loadRooms(fresh)`（`activeBase` / `switchEpoch` 防串；401 交给现有逻辑；404 当作面板服务太旧；`agentInfo.caps` 已知且
      不含 `rooms` 时不发请求直接写那句话）；`renderRooms()`；库筛选、排序、只看无构件、刷新、重试的事件处理；`resetRooms()`。
      依赖：T401、T402。
- [x] T404 接线：`web/build/build.js` 的 `JS_MODULES` 在 `d-dbnums.js` 后加 `d2-rooms.js`；`c3-actions.js`（+9/−4 在飞）的
      `VIEWS` 加 `'rooms'`、`switchView` 里进页读取；`c0-servers.js` 的 `switchTargetServer` 里 `resetRooms()`、当前在这一页就重读；
      `c2-status.js`（+172/−14 在飞）的 `renderStatus` 与 `renderEmpty` 里在 `syncRoomGate()` 旁各加一行 `syncRoomsView()`，
      `renderRoom` 里 `#room-counts` 没有文字时收起按钮。`roomView` 不改。依赖：T403。
      实际：没有文字时收起用的是样式 `#room-counts:empty`（`a2-extra.css`），`renderRoom` 没有改；其余照做，四个分片共 +7 / −1。
- [x] T405 `d2-rooms.js` 的 `syncRoomsView()`：照 `syncRoomGate` 的写法用一个记号去重；忙转闲重读、代号不等标过期并重读
      （同一代号只自动读一次）、不在这一页只记标记、忙的时候不读。单测：喂一串状态，断言触发读取的次数与时机
      （含「读回来代号还不等也不打转」「请求没回来就切服务器，结果被丢」）。依赖：T404。
- [x] T406 `node tools/deploy-dash/web/build/build.js --write` 再 `--check`；`node tools/deploy-dash/tests/web-unit.js` 全过；
      面板服务重新编（网页是嵌进去的）并跑 `test -p deploy-agent`。依赖：T401 – T405。
      实际（证据 §5.3）：网页单测 458 通过 / 0 失败（原有 286 + 新增 172）；`--check` 逐字节一致；`test -p deploy-agent`
      242 通过 / 0 失败 / 0 忽略，0 条警告；发布版面板服务 sha256 `afe27759…413c7d`。
- [x] T407 模拟面板（18651）走查并截图到 `output\spec038\shots\`：就绪清单；搜索；按库筛；只看无构件；四种排序；0 间房；
      初始化中（跑一趟模拟的重新初始化，看「完成后自动更新」与读取时间变化）；未通过；后端停止；后端不给构件数；
      读取出错后旧清单还在；两台服务器来回切；卡片上的房间数点进来。`DEPLOY_DASH_MOCK_ROOMS=5000` 下量「输入 → 表格更新完」
      20 次取最大；超过 0.15 秒按 plan.md 改成分批画并重量。结果进证据 §5。依赖：T406、T305。
      实际（证据 §5.4 – 5.6）：十组走查 54 张截图、0 处不符，上面列的 13 样都走到了，另加了四种说明（有欠账、欠账读不出、
      数的时候出错、读透形态）、版式（浅色 / 深色 / 窄窗口）和旧版面板服务。5000 行：整表一次写完最慢 0.70 秒，超过 0.15 秒，
      按 plan.md 改成分批画；重量三轮，头一批画出来最慢 0.069 / 0.096 / 0.077 秒，5000 行全部补齐 0.75 – 1.14 秒。
- [x] T408 [P] `tools/deploy-dash/docs/DASHBOARD-DESIGN.md` 加「房间」页一节（入口、列、摘要、筛选排序、各种说明、过期与自动重读、
      取数路径、不进状态轮询）；`tools/deploy-dash/tests/walk.json` 若仍在用，加一步点 `[data-view=rooms]`。
      实际：设计文档加了第 19 节（+154 行，另写了上千行的清单怎么画、不做的、怎么验）；`walk.json` 加了点进去、核对、截图三行，
      核对那一句在走查脚本里对真页面跑过；`walk.json` 原来那套走查工具本身这次没有跑。

**阶段门 G4**：网页单测全过（286 条旧的不动）、`build.js --check` 过；规格的三个用户故事在模拟面板上逐条走通并有截图；
5000 行不超过 0.2 秒；切换服务器不串。导补丁 `p4.patch`。

> **G4 实施记录（2026-11-19，证据 §5）**：网页单测 458 通过 / 0 失败（原有 286 条一行没动，新增 172 条），`build.js --check`
> 逐字节一致，`test -p deploy-agent` 242 / 0 / 0。模拟面板上十组走查 54 张截图、0 处不符：三个用户故事的 15 条验收情形逐条对上
> （证据 §5.4 的表；只有故事 3 第 2 条里「不支持房间计算」这一支没有走到，见下）；切换服务器不串（另一台晚 5.0 秒才答完的那次读取被丢掉）；旧版面板服务写明版本较旧。5000 行：整表一次写完
> 最慢 0.70 秒，按 plan.md 的退路改成分批画后，「输入到表格更新（头一批画出来）」三轮最慢 0.069 / 0.096 / 0.077 秒。
> `p4.patch` 已导出并复核（11 个文件，+1,874 / −4）。
> 与任务原文、plan.md 设计 §6 的出入：
> - **5000 行的读法**：G4 写「5000 行不超过 0.2 秒」。分批之后不超过 0.2 秒的是「结果出现在表里」；5000 行全部进页面仍要
>   0.75 – 0.9 秒（机器忙时 1.1 – 1.4 秒），分批没有让它变快，只是不再卡住页面。
> - **补画期间的停顿**：规格没有这一条，是我加量的。走查脚本原先的核对线是自定的 150 毫秒；终版第一遍（机器忙）量到
>   159.9 / 189.4 毫秒，两处不符。之后核对线改成 SC-008 的 200 毫秒、并把画最后一批的那一帧算进去，重跑 101.6 / 94.3。
>   线是看到结果之后改的，两遍的记录都留着（证据 §5.5）。
> - **批大小和表格画法没有再调**：探针量过，批再小单帧也短不过「整张表过一遍」的约 0.05 秒，总时间反而涨；边框改成不合并
>   能快约两成，但会和面板里别的表不一致。
> - **plan.md 设计 §6 字面之外定下的 15 处**（证据 §5.2 逐条）：① 构件数全读不出时摘要不写「有构件 0 间 · 无构件 0 间」；
>   ② 「匹配 x / N 间」只在收窄时写；③ 说明多三句（没启用房间计算、不认识的结果、答复读不懂）；④ 主句与原因说的是一回事时
>   只留一句；⑤ 数字不加千分位；⑥ 没有清单或 0 间时不画表；⑦ 卡片上的按钮没有字时用样式收起；⑧ 「读取于」用面板服务
>   拿到结果的时刻；⑨ 筛选一排固定在卡片头第二行，「匹配」跟在筛选项后；⑩ 说明区的留白与底色；⑪ 留着的旧清单是 0 间时
>   不写「下面是…读到的清单」；⑫ 口径那句写在表上方、列头另有提示，后端不给构件数时不写；⑬ 分批画之外另加「内容一样
>   不重写」「列宽定死」；⑭ 列头那句注分两段折行；⑮ 滚动位置：条件变了回表顶，条件没变、清单内容变了留在原地
>   （滚在深处时这一帧会长，第 3000 行上下约 0.26 秒）。
> - **没有走到的四种情形**：「不支持房间计算」（故事 3 第 2 条的第三支）「没启用」「后端太旧」「数据来源不提供」模拟面板进不到，
>   没有截图；页面上这几句话只有单测守着，接口那一层有 P2 / P3 的测试。
> - **两处已知的边角没有处理**（证据 §5.2 末）：页面认定面板服务太旧之后那台就地升级，要重新载入网页才变；读清单得 401
>   而状态一直正常时不自动补读。
> - 隔离环境 (b) 的 18650 上还是 P3 的面板服务（旧网页），新网页到 T504 再换上去；本阶段只向它发过 3 次读清单的 GET。

## P5：文档、终测、版本号

- [x] T501 [P] `docs/adr/` 新增 ADR-102（动笔前复查编号）：按需算的派生读、口径与理由（附样例数字）、未知不是 0、
      面板读清单不进状态轮询且每次必有答复、新旧混用的识别方式；写明没选的做法（数全部成员、逐间调房间树、把计数落库）。
      实际：复查时 102 空着（100 被另一份计划预留、101 是 036 的）。文件
      `docs/adr/ADR-102-room-member-counts-are-a-derived-read-counted-on-request-in-the-room-tree-caliber-unknown-is-never-zero-and-the-panel-reads-the-room-list-outside-status-polling.md`。
      六条决定（按需数不落库、口径、未知不是 0、读清单不进状态轮询且必有答复、代号原样比、新旧混用靠「有没有」来认）；没选的做法
      写了七种（点名的三种之外：后端缓存计数、不带开关也数、同一条连接上并发数、照搬设计库清单的取数方式）。
- [x] T502 [P] `docs/specs/web-service-api.md` §4.13.4（带 +167/−8 的在飞改动，先看 diff）：`member_counts` 开关、
      `member_count` 与 `member_counts` 两处字段、口径定义与 `excluded`、答不出的几种情形、`owed_dbnums` 的 `null`；
      示例补 `panel_refnos`。
      实际：别人在飞的块都在这份文档的前半（第 1569 行之前），§4.13.4 里没有；我的改动 +44 / −2。字段、取值、原因按代码逐项核对过：
      开关与 `tubes` 同一个解析（非法值 400）；没数成的原因是四种（读透、读库出错、超过 15 秒、记录号解析不了），不是计划写的三种；
      另加了一句「调用方怎么认旧后端」（看响应里有没有 `member_counts` 这个键）。
- [x] T503 [P] `CONTEXT.md`：新增「归属构件数」一条（定义、与房间树的关系、与关系条数的区别）；动之前看现有「房间归属」
      「房间代号」两条，别重复。
      实际：加在「房间归属」词条之后（+4 行），与 036 在飞的那一块不相邻；另写了「数不出是未知不是 0」和要避开的几种说法。
- [x] T504 终测与证据（环境 (b)，全链路，证据 §6）：SC-001（三处的数相等）；SC-002（真实清单存成文件，5 个查询词 × 3 组
      组合与独立脚本逐行比，四种排序正反）；SC-003（`accept-counts.ps1` 重跑）；SC-004（在环境 (b) 的面板上做一次重新初始化，
      量「回执完成 → 清单读取时间变化」，并看「已过期」）；SC-005（后端停止、初始化中两种实测；0 间房用 036 T604 的办法，
      验完改回并再初始化一次）；SC-007（旧后端一次；旧包里的面板服务以模拟身份起在另一个端口、加成第二台服务器一次，
      跨源配置照 `PROTOCOL.md` §6.10；起不来就用一个只回 404 的小桩并在证据里写明）；SC-009（T308 的两组数复测）。
      依赖：P1 – P4。
      实际：做了两轮。第一轮（P4 的面板服务）在真后端的长流程里查出两句过了时的话不会自己消失：后端停过又起来以后的
      「后端没有运行」；欠着重算的库补算完以后的「构件数可能不全」和整列的 0。改了页面的自动重读（plan.md D17，网页单测
      458 → 500），按 `tools/deploy-dash/Cargo.toml` 开头的办法重编面板服务换进环境 (b)，第二轮全部重测：模拟面板回归十组 54 张
      0 处不符；真后端长流程里两句话都自己消失（期间没有点过东西）；SC-001 三处都是 215；SC-002 用了 7 个查询词 × 4 组组合，
      37 组 2,397 行 0 失败；SC-003 205 间全部相等、合计 61,950 = 房间树合计；SC-004 5,258 / 5,153 毫秒；SC-005 后端停止、
      初始化中、0 间房三种在真后端上拍到（「初始化中」靠补跑的一组）；SC-007 旧后端一次（在 P4 的面板服务上）、旧面板服务以
      模拟身份起在 18652（起得来，没有用小桩）；SC-009 状态刷新不受影响，读取 3.9 – 5.2 秒（中位 4.5），5 秒的目标值没有每次达到。
      出入与发现（证据 §6.6、§6.9）：合计从 61,952 变成 61,950（重新初始化后两间房各少 1 个贴底面的构件，是 036 证据 §5.5
      记过的同一件事；两个脚本里写死的基准各有一项因此不过，基准没有改）；第二轮长流程里那次重新初始化失败了——点在后端
      启动收尾的十几秒里，是后端 036 的行为，只报告；补跑的一组等启动做完再点，成功；面板三个包此前几个阶段用错了工具链
      （证据 §6.2，已更正）。验完环境 (b) 已复原并核对（§6.8）：关键字改回、再初始化成功、临时端口和进程都清了。
- [ ] T505 升版本号：面板三个包 0.1.3；后端 0.1.48 与 `changelog.md` 条目；其余跟着版本号走的文件照 036 T607 的清单逐个改
      （改前 grep 核对）。依赖：T504。
- [ ] T506 全量测试：后端 `test --lib`、面板三个包 `test`、`check -p deploy-dash --features gui`、网页单测、`build.js --check`；
      脚本与 Python 的离线测试若被版本号波及也跑；数字进证据 §7，与基线逐项对比。依赖：T505。
      进展（11-19 09:46 – 09:58，先于 T505、版本号未升）：按正确的工具链跑完一遍并写进证据 §7——网页单测 500 / 0，
      `build.js --check` 一致；面板三个包（stable、仓库目录树之外起）598 / 0 / 2，`gui`、`watch-driver`、`--no-default-features`
      三种 `check` 都过；后端 3,452 / 1 / 171（失败的是基线即失败、不属于本功能的那一条）。按用例名与 P1、P3 逐条相同，
      与基线比只多不少、原有的结果没有变。脚本与 Python 的离线测试没有跑（版本号没动）。T505 定下来以后：升了版本号就把
      受波及的几项再跑一遍（`output\spec038\tmp\t506-run.ps1`），那时再打勾；不升就以这一遍为准。
- [ ] T507 收尾：plan.md 验收对照表填出处；复核 spec.md 正文（修订 2 已在批准当日并入：A4、FR-020、FR-021、SC-003、已定事项 3）
      与实际做出来的一致，实测数字有变就同步；
      清 `output\spec038\` 下的临时脚本（留底与补丁保留到提交之后）；向用户汇报，请示提交方式与要不要出包。依赖：T501 – T506。

**阶段门 G5**：验收对照表逐条有出处；全量测试数字进证据；向用户汇报并请示：怎么提交、要不要出包。

## 不在这份清单里

- 桌面窗口版的房间清单；面板里任何会改数据的房间操作。
- 出离线包；在任何服务器或本机线上那一套上安装或验证（要做先请示）。
- 改两个前端；Spec 037（两个前端的房间树过滤与查询）。
- 036 的提交（等别人先提交那几份文件，另行处理）。
- 写计划时顺带看到的两处疑点（网页查的能力名与面板服务发的对不上；设计库清单在后端不通时不作声）：只报告，不在这里改。
