# 041 节点生成带出解析保存（含入库进度条）任务

**状态**：已批准（2026-11-19，用户：「按你推荐的方案做。没有明确推荐的，你结合当前情况选最合适的继续，并简要说明理由。」；
推荐项是批准、从 P0 开始）。做完一条勾一条。

依据：[spec.md](./spec.md)（2026-11-19 批准；进度条部分同日随计划批准）与 [plan.md](./plan.md)（2026-11-19 批准）。路径都相对本仓根
（`d:\work\plant-code\old\gen-model`）。`[P]` = 可与同组其它 `[P]` 任务并行。

**定位纪律**：这棵树别人也在改。本功能要动的文件里，2026-11-19 批准时（HEAD `a22c9fb57`）带着别人未提交改动的有：
`src/web_service/handlers.rs`（70 处）、`src/data_interface/manual_update.rs`（16 处）、`batch_queue.rs`（1 处）、`batch_worker.rs`（2 处）、
`e3d_collector.rs`（6 处）、`scripts/stack/stack.ps1`（19 处）、`docs/specs/web-service-api.md`（14 处）、`CONTEXT.md`（2 处）。
行号活不过一小时——下面一律用函数名 / 字面量定位。动每份共享文件之前先看 `git diff -- <文件>`，不回退、不改写别人的块。
别人那段不起作用的补写代码（`root_attribute_backfill.rs` 及其调用）只读不改。
（2026-11-19 修订：用户定删掉，P2 实测前已删去只属于它的 4 处、不提交；可套回的补丁在
`output\spec041\patches\root-attribute-backfill-removed.patch`。此后全量测试不再有那 1 条已知失败。见 spec「已定事项」第 6 项。）

**cargo**：一律经编译锁（`output\ops\with-build-lock.ps1`，`-Jobs 2`），不用 `cargo clean`。下文只写 cargo 参数；后端在仓根跑，
面板的三个包在 `tools/deploy-dash` 这个工作区里跑。`node` 的两条命令（网页单测、`build.js`）不占编译锁。

**完成判据**：每条任务回到 spec.md 的成功标准与 plan.md 的阶段门。每个阶段门把只属于 041 的改动导成补丁存到
`output\spec041\patches\`（不进库）。没有用户明确确认不提交代码；推送要用户明确说。

**新代码放哪**：判定、回执组装、入队编排放新文件 `src/data_interface/node_generate_ingest.rs`；进度计数与采样器放新文件
`src/data_interface/ingest_progress.rs`。共享文件里只留接线。

**只在隔离环境实测**：独立端口的库 18209、后端 18222、面板服务 18650（与 038 用的环境 (b) `output\spec036\env-b\` 是同一组端口，
两套不能同时开）。不碰 8600 / 8022 / 8009、`releases\`、任何服务器。地址、账号、口令、令牌不进任何文档、日志、命令输出。

## 实现时必须守住的现有约定（不改）

- 暂停只由队列层的一个谓词扩出一个例外：持久化的暂停标志、`set_paused_persistent`、暂停 / 恢复接口、面板开关一行不改；
  没有标记的行在暂停时一条都不出队（ADR-011 §9 与它的修订）。
- `DiscoveredBatch`（近 30 处字面量，分在 9 个文件）、`FrozenBatch`、`ManualEnqueueOptions`、`scheduler.enqueue` 的签名不动；
  放行标记放在调度器的行元数据里；队列行结构不加字段，进度在接口那一层按任务号合并。
- `manual_update.rs` 里钉「激活门内开新一轮、顺序、无 `.await`」的那条（`enqueue_manual_update_with` 到 `execute_one_dbnum` 之间）
  继续通过：挪出来的内层函数仍放在这两个函数之间，顺序与唯一性不变。人工入口的行为与现有测试不变（FR-050）。
- `stream_baseline` 留在原位置，`e3d_collector.rs` 的两条源码钉（共用四个调用、收集器不碰库）继续成立。
- 节点生成一侧不写 `applied_sesno` / `model_sesno`，不写任何 `pe` / 属性 / 属主边行，也不只写一片（FR-011）；水位只由带出的那条
  入库批次按现有收尾推进。
- 判定不调 `batch_failure_parked`（它会清账、会消耗「首次告知」），只用新加的只读窥视函数。节点来源不调 `release_model_retry`、
  `reset_batch_failure`，遇到文件回退不自动清库重建（FR-016、FR-041）。
- 拼进 SurrealQL 的外部字符串过 `dbnum_state::escape_surql_str`；拼进去的记录号只由数字构成，仍过一遍格式校验。
- 节点生成接口的请求体、已有回执字段、状态码不变，只多一格 `data_ingest`（FR-052）；被拒的请求（格式不对、节点不存在、409）不判。
- 只有 `model_generate` 与 `generate_group_scope` 两处调用 `node_generate_ingest::run`：显示查询、整库模型接口、启动续跑、
  增量与初始化内部的生成都不触发（FR-042）。
- 模型树前端按 `kind` 解析 `task_progress` 事件：进度数字不塞进这个事件，本期只走查询接口，不经 WebSocket 推。
- 面板协议「只加字段不改版本」（`PROTOCOL.md`）：新格子都带 `serde(default, skip_serializing_if)`，`schema` 不升；现有样例的往返测试不改。
- 网页只改 `tools/deploy-dash/web/build/` 下的分片，`deploy-agent/src/dashboard.html` 只由 `build.js --write` 生成；`build.js` 的静态检查
  要过（不用原生 `alert(` / `confirm(` / `prompt(`，提示用 `data-tip`，顶层函数与标识符不重名，用到的元素 id 在标记里且不重复）。
  网页单测用 `grab()` 按名字抠函数：要测的函数写成顶层 `function 名字(…) {`、以单独一行的 `}` 结束。

## P0：基线、隔离环境、实测、决策记录草稿（不改产品代码）

- [x] T001 基线快照。记 HEAD、`git status --porcelain` 的行数、本功能要动的每个文件的 `git diff --numstat` 与在飞块所在的函数名；
      把要动的现有文件当时的内容各存一份到 `output\spec041\baseline\`（保持相对路径）；写导补丁的小脚本
      `output\spec041\export-patch.ps1`（对着留底用 `git diff --no-index` 逐个文件比，新文件整份算，输出到
      `output\spec041\patches\<阶段>.patch`）。新建证据文档 `docs/evidence/2026-11-19-spec041-node-generate-data-ingest.md`，§0 记基线。
      数清 `TaskEntry` 的字面量（计划写的是 `task_registry.rs` 7 处、`task_history_log.rs` 测试助手 1 处）与面板 `QueueRow` 的字面量。
- [x] T002 [P] 逐条读会碰到的源码钉（plan.md P0 列的：`batch_worker.rs` 钉 `idle_round` 的两条、`handlers.rs` 钉 `model_generate` 的四条、
      `on_demand_model.rs` 一条、`manual_update.rs` 钉入队入口的两条、`e3d_collector.rs` 两条、`baseline_ingest.rs` 与
      `cata_dependency.rs` 各一条），按测试名记进证据 §1：哪些形状不能动、哪些断言要有意改；结论补进 plan.md「有意改动的现有断言」。
- [x] T003 [P] 基线测试留底：后端数据面相关单元测试（`test --lib` 按 `manual_update`、`increment_manager`、`batch_queue`、
      `batch_scheduler`、`batch_worker`、`persist_writer`、`baseline_ingest`、`dbnum_initialize`、`task_registry`、`e3d_collector`、
      `options`、`on_demand_model` 过滤）；面板 `node tools/deploy-dash/tests/web-unit.js`（应 500 过 / 0 败）、
      `node tools/deploy-dash/web/build/build.js --check`（应一致）、面板三个包 `test`（应 598 / 0 / 2）。记通过 / 失败 / 忽略数；
      基线里已经失败的逐条记名（`root_attribute_backfill` 那 1 条），之后不算本功能的回归。
      **结果（2026-11-19）**：面板三项已留底（500 过、组装一致、598 / 0 / 2）；后端在 `..\vendor\plant-mbd` 快进到
      3dbf13a 后补跑（HEAD `747650165`，全量不过滤）：3456 过 / 1 败（`root_attribute_backfill` 那 1 条）/ 171 忽略，见证据 §4。
- [x] T004 隔离环境：先看环境 (b) 在不在跑、里面的库入没入过库，决定重建它还是另起目录；用样例工程起一套全新的（至少有一个从没入过库的库），
      增量同步关着；`/api/v1/health` 可读、房间模型就绪。做法与目录记进证据 §2（不写地址、账号、口令）。
- [x] T005 实测（SC-010；SC-009 的对照）：在隔离环境按现有做法（面板按库执行）初始化一个从没入过库的样例库——总用时、解析保存与
      模型生成各自的用时、后端峰值内存；量一次工程目录扫描的耗时；量节点生成接口当前的耗时（缓存命中与不命中各几次）。记进证据 §3。
- [x] T006 [P] 复查编号与位置：`docs/adr/` 下一个可用编号（预计 ADR-103；100 已被别处预留）；接口文档 §4.1、§4.4、§4.5、§4.8、§4.12
      （「按需生成不进数据批次队列」那一句）的位置；`CONTEXT.md` 相关词条的现有写法；`scripts/stack/package/stack.default.toml` 的
      `[init]` 段与 `scripts/stack/package/INSTALL.zh.md` 里讲 `[init]` 的那一段。
- [x] T007 起草 ADR-103（节点生成带出入库、暂停时的放行、进度口径）与 ADR-011 的「2026-11-19 修订：暂停的一个例外」，ADR-064 加一行指针
      （只写文档；边界 Always：先写决策记录再改代码）。
- [x] T008 P0 阶段门：证据里有基线与实测数；源码钉的结论写回 plan.md；导补丁 `p0.patch`。实测数**不论大小都回报**（已定事项：改产品代码
      之前实测并回报）；整库入库超过 10 分钟或峰值内存超过机器内存的一半，停在这里等用户定。
      **结果**：两条都没超（7333 从请求到做完 8.3 分钟、后端峰值 3.0 GB），见证据 §3.5；后端基线已补（T003）。

## P1：开关、判定、回执（开关关：行为不变）

- [x] T101 `src/options.rs`：`node_generate_data_ingest()`，照 `auto_initialize_new_dbnums` 的写法（配置键 `node_generate_data_ingest`、
      环境变量 `AIOS_NODE_GENERATE_DATA_INGEST` 覆盖、纯函数 `effective_*`、测试用覆盖守卫），代码缺省关。测试：缺省关、配置开、环境变量覆盖。
      **结果**：环境变量 > 配置 > 缺省关，认不出的环境变量值当没设；守卫 `NodeGenerateDataIngestOverride`；两条测试。
- [x] T102 新文件 `node_generate_ingest.rs` 的取值类型与回执组装：`Verdict`（`Present` / `Missing(NeverIngested | NodeRowsMissing{checked,
      missing, truncated})` / `Unknown{reason}`）；回执 `data_ingest` 一格（`enabled` + 按库的 `libraries[]`，字段与取值照 plan.md 第 5 节：
      `verdict`、`missing_reason`、`action`、`intent`、`reason`、`message`、两个版本、`last_failure` 等）。纯函数测试覆盖每一种取值。
      **结果**：`src/data_interface/node_generate_ingest.rs`。回执字段全量、取值名由测试钉住（`the_wire_names_are_frozen`）；`action` 多一个
      `would_enqueue`（见 T105 结果），`enqueue_not_wired` 这个中间态没有用上。
- [x] T103 判定 `evaluate(dbnum, selected, generation_roots)`：`DbnumState::read` 读不到 → `Unknown`；`applied_sesno <= 0` →
      `NeverIngested`（不查 `pe`）；否则选中节点与生成根去重（上限 2000，超出标「已截断」）后一条 `record::exists` 点查；有缺再用
      `dbnum_has_any_pe_row` + `has_data_backing` 区分「水位在、整库没行」（按从没入库处理）；查询出错 → `Unknown`；只是版本旧 →
      `Present` 并带两个版本（文件最新版本取直读树的 `session_fingerprint`，不读盘）。测试：语句拼装（去重、截断、格式校验拒绝非数字）与
      各分支的纯函数部分。
      **结果**：另加一道 5 秒总预算（库一断 SDK 会把查询挂在自动重连上），超时 → `Unknown`；各分支用注入的三步查询测，数得出「没水位不点查」
      「行都在不探整库」。点查键与现有点查同一拼法 `pe:<a>_<b>`。
- [x] T104 失败账的只读窥视函数：规则同巡检（失败之后文件又有新会话的不算停），带出最近一次失败。测试：窥视前后账与「首次告知」都不变。
      **结果**：`batch_worker::peek_batch_failure` / `BatchFailurePeek`；测试 `peeking_at_the_failure_ledger_changes_nothing`。
- [x] T105 （已改，见文末「确认框带来的改动」）`handlers.rs` 接线（`model_generate`、`generate_group_scope`）：只对被受理的请求判定；受理、后台生成任务起出去的那一刻同时起
      判定任务，应答前取它的结果拼进回执（节点生成失败或 120 秒超时照样判——A8）。开关关 → `disabled`；不是「落盘（摄入）+ 外部持久层」
      → `not_applicable`；开关开 → 判定并写回执，`action` 暂为 `not_enqueued: enqueue_not_wired`（部署包的开关到 P6 才写开，这个中间态不出厂）。
      两个函数里没有别人的在飞块，动之前再核一次。
      **结果（按文末修订做）**：节点生成接口没接线。生成预检 `node_model_status` 应答多 `data_ingest`，与文件侧判定并发算
      （`tokio::join!`）；`NodeScope` 加 `db_type`。为了让预检就能说「排得上 / 排不上、为什么」（FR-030、FR-075），入队前那几道便宜的
      检查做成一条只读的链 `preflight`：队列（在跑 → `already_running`；排着且未挂起、未暂停 → `already_queued`；否则记下会并入的
      任务）→ 失败账已停 → 增量而文件不比水位新（`up_to_date_rows_missing`）→ 房间初始化门 → 执行范围 → 数据增量开关，有结论就停；
      走到底报 `action = would_enqueue`。前端只在 `verdict = missing` 且 `action = would_enqueue` 时问。P2 的新接口走同一条链，走到底
      才扫描入队；文件级的门只在新接口回执里。失败账每次都窥一眼（`last_failure`，FR-034）。房间门与范围的取法经 `Probes` 放在接口层
      （`web_service/node_model_status.rs` 的 `LiveProbes`：`check_room_init_gate(false)`、按请求的 MDB 解 `update_scope` 再 `admits`）。
- [x] T106 （已改，见文末）测试：开关关时回执除新增一格外逐字段不变；源码钉「只有这两处调用 `node_generate_ingest::run`」；现有按需生成的回归测试
      （T002 记下的名字）照旧通过。
      **结果**：源码钉 `only_the_precheck_calls_the_judgement`（判定与检查链只有 `fast_model/node_model_status.rs` 调，P2 加新接口那一处；
      `handlers.rs` 一处不提 `node_generate_ingest`）；序列化测试补 `data_ingest`（开关关 → `enabled = false`、`disabled`、`none`）；开关关时
      一样不查（`a_disabled_switch_asks_nothing`）；现有预检与接口钉全过。
- [x] T107 P1 阶段门：`test --lib node_generate_ingest`、`test --lib options`、按需生成的回归测试；`check`。导补丁 `p1.patch`。
      **结果**（HEAD `104c586e2`，日志 `output\spec041\logs\p1a-*`）：后端全量 3470 过 / 1 败 / 171 忽略，比基线多 14 条、正是新加的，
      失败的是基线里已有的那条。其中 `node_generate_ingest` 11 条、`options` 97 条、按需生成 `on_demand_model` 20 条、预检两处
      （`fast_model` / `web_service` 的 `node_model_status`）15 条全过。`cargo check --lib` 通过。两份 `Cargo.lock` 不变。
      补丁 `output\spec041\patches\p1.patch`（累计：P0 的文档 + P1 的代码）。

## P2：入队入口（节点来源），不含暂停放行

- [x] T201 `manual_update.rs`：`enqueue_manual_update_with` 的函数体整体挪进一个带来源参数的内层函数（位置见上面的约定），
      原入口变成传「人工」来源的包装，行为不变。
      **结果**：内层函数 `enqueue_from_scan(…, source)`，来源 `EnqueueSource`（人工 / 节点）；`enqueue_manual_update_with` 传人工来源。
      人工执行的现有测试（`manual_update` 140 条）全过。
- [x] T202 新入口 `enqueue_node_generation_ingest(project, mdb, dbnum, origin)`，与人工入口共用内层函数。节点来源的五处不同：不清失败账、
      不放开模型重试、已停的库跳过并带出上次失败、文件回退不自动清库重建（只报 `file_rolled_back`）、每个库给出结构化结果
      （`out_of_scope`、`no_candidate_file`、`duplicate_files`、`file_identity_blocked`、`file_rolled_back`、`file_unreadable`、
      `watermark_unreadable`、`up_to_date_rows_missing`、`parked_after_failures`、`prerequisite_blocked`、`enqueued`、`merged`、
      `already_covered`）。「全排或不排」：目标库排不出行，或任何一个系统库被阻断 / 回退 / 已停，就一行不排、不开新一轮初始化。
      处理层不触发人工入口附带的三件事（元件库版本对账、生成器对账、模型追平重排）。
      **结果**：`enqueue_node_generation_ingest` 只点名目标库，前置库按子集规则一起带出。分叉只在 `source` 的几处：回退记下就跳过
      （在改写成整库重建之前）；模型侧重试只对人工放；失败账只对人工清；停自动重跑的库在定窗口之前跳过；逐库「没排」记进
      `NodeEnqueueLedger`，目标库或任何前置库记过一条，就在活动闸之前整次早退（一行不排、不开新一轮）。只对目标库算「没排」的跳过：
      已是最新、配置为仅记录并跳过（前置库这样不挡，与人工执行一样）。实施时定下两处取值：`file_unreadable` 在 P2 的扫描入队
      里没有产生处，取值留着；`watermark_unreadable` 放宽为「这个库的入库状态读写失败（水位、扫描观察或有没有数据）」，三处读写
      失败都归它。
- [x] T203 `node_generate_ingest.rs` 的编排（plan.md 第 3 节的顺序，任一步有结论就停）：开关 / 形态 → 判定 → 队列快照（在跑 →
      `already_running`；排着且带标记，或排着、无标记、队列没暂停且没挂起 → `already_queued`；排着、无标记、队列暂停或行挂起 → 往下走）
      → 失败账窥视（`parked_after_failures`）→ `check_room_init_gate(false)`（`room_init_loading` / `room_init_degraded` /
      `room_init_blocked`）→ 执行范围（`update_scope` + `admits`，`out_of_scope`）→ `options::data_incremental()` 关 →
      `data_incremental_off` → 扫描 + 入队。情形 (b) 文件没有更新的会话 → `up_to_date_rows_missing`，不清库。
      **结果**：编排是 `node_generate_ingest::ingest_block`：与预检同一份判定、同一条只读检查链（P1 的 `preflight`），走到
      `would_enqueue` 才调入队，其余结论原样带回、不入队。首次导入还是增量取预检那份判定（`intent`）。入队之后再看一眼这个库的
      队列行：回执给 `enqueued` / `merged` / `already_covered`（按入队之后的队列事实：被哪条在跑 / 排着的批次覆盖）、任务号、前置库
      各自的任务号；`released_under_pause` 在 P3 之前恒为 false。
- [x] T204 （已改，见文末）`handlers.rs` 把判定接到入队；队列暂停时行只是排着，回执如实写「已排队，队列暂停中」（放行在 P3）。
      **结果（按文末修订做）**：`POST /api/v1/node/data-ingest`，请求体 `{"refno": "a/b", "project"?, "mdb"?}`。处理函数在
      `src/web_service/node_model_status.rs`，与预检同一套记录号解析与错误映射（缺、空都回 `INVALID_REFNO`）；开关关、本形态不入库、
      排不了都回 200，结论在 `data_ingest.libraries[0]`（`action` / `reason` / `message`）。入口 `fast_model::node_model_status::node_data_ingest`
      只定库、不读模型侧文件；路由表只在 POST 上挂一次；`handlers.rs` 不碰。入队走共用的 `BatchScheduler::enqueue`，真实触发
      照旧给进程上弦（`arm_auto_work`）；人工执行之后那三件事不做。
- [x] T205 测试：人工入口的现有测试全部照旧通过；节点来源每一种结果各一条；「已停的库不清账」「回退不清库」「系统库过不去则一行不排、
      不开新一轮」；钉激活门顺序的那条继续通过。
      **结果**：新增 10 条。`node_generate_ingest` 7 条：`the_ledger_enqueues_all_or_nothing`、
      `the_outcome_names_the_target_before_its_prerequisites`、`the_outcome_reads_where_the_target_landed`、`only_a_would_enqueue_reaches_the_enqueue`、
      `the_receipt_says_where_the_enqueue_went`、`a_refused_enqueue_names_the_library_that_blocked_it`、源码钉 `only_the_new_endpoint_enqueues_for_a_node`。
      接口层 2 条：`both_endpoints_parse_the_refno_the_same_way`、`the_new_endpoint_is_routed_once_as_a_post`。`manual_update` 源码钉 1 条
      `a_node_enqueue_shares_the_manual_scan_and_branches_only_where_it_must`（回退在改写成整库重建之前跳过、模型重试只对人工放、停自动重跑的库
      在定窗口之前跳过、失败账只对人工清、全排或不排的早退在活动闸之前）。扫描入队要真实工程文件，「每一种结果」在这一层用账本
      与回执的纯函数测，逐一注入留到 T603（SC-007）。人工执行的现有测试与钉激活门顺序的那几条照旧通过。
- [x] T206 （已改，见文末）隔离环境，增量同步**开着**：对一个没入过库的库做节点生成 → 入库做完；与另一套全新环境里按库初始化的结果比对各表行数
      （SC-002 第一遍）；量触发那一次接口多等的时间（SC-009）。多等超过 2 秒先回报（D4 的备选：设上限，超时回执写「还在判」并指向健康信息）。
      **结果**（2026-11-19 13:55 – 14:20，后端 `0.1.47+gfe378b1f0e3f` 调试版，日志 `output\spec041\logs\t206*`，证据 §8）：预检 97 ms；
      新接口 105 ms 返回（SC-009 ✓），一次排 18 批（7997 + 17 个前置库，各带任务号）；18 批全成，共 259.5 秒；7997 终态已初始化、
      448/448、in_sync；再调 3 次都回 `none`、队列 0。SC-002 第一遍：同一份程序、全新库走手动初始化（`t206m`），以及先在节点上
      生成再调新接口（`t206g`，与 P0 同样的起始状态），三遍 18 个库的「初始化完成」汇总行除耗时外逐字一致（7997：pe 170086、
      根 6772、记录 69173、房间边 67955，两路写入字节相同），215 间房逐间构件数一致（合计 57733）。与 P0（03:26 编的发布版）对照：
      17 个前置库一致；7997 房间边 67942 → 67955（+13），其余一致。同程序的三遍对照排除了 041 的改动与 P0 的起始状态，
      差在程序版本，不在 041 范围；之后各阶段对行数用 `t206m` 的数做参照。整体比 P0 慢 2 – 3 倍是因为调试版。
- [x] T207 P2 阶段门：`test --lib manual_update`、`test --lib increment_manager`、`test --lib batch_scheduler`；比对结果进证据。导补丁 `p2.patch`。
      **结果**：三组都在全量里跑过且全过（`manual_update` 140、`increment_manager` 83、`batch_scheduler` 22，日志 `rab-*`）。全量
      3475 过 / 0 败 / 171 忽略（删掉 `root_attribute_backfill` 之后；删之前 `p2x` 是 3480 / 1 / 171，那 1 条正是它自带的测试）。
      比对结果进证据 §8。补丁 `output\spec041\patches\p2.patch`（对着 P1 提交之后重拍的留底导）。

## P3：暂停时的放行、健康信息、重启语义

- [x] T301 `batch_queue.rs`：新函数 `freeze_next_with_pause_exemptions(queue, paused, in_flight_empty, is_exclusive, is_eligible,
      is_pause_exempt)`；`freeze_next_concurrent` 变成传 `|_| false` 的包装，现有调用与测试不动。暂停且谓词为假的行像挂起行一样跳过；
      没暂停时谓词不参与。测试（纯函数）：暂停时无标记的行一条不出队；带标记的出队；前置阶段的行出队、同阶段无标记的不出队；没暂停时谓词不参与。
      **结果**：照写，现有暂停测试与 `pausing_blocks_freeze_but_not_enqueue` 未改、照过。新测试 3 条：
      `a_paused_queue_releases_only_the_exempt_rows`、`under_pause_the_earlier_phase_goes_and_the_same_phase_waits`、
      `without_a_pause_the_exemption_is_never_asked`（没暂停时谓词一问就 panic）。
- [x] T302 `batch_scheduler.rs`：`RowMeta` 加 `node_origin: Option<NodeOrigin>`（并入时保留；详情每次重写时一并写出
      `"origin": {"kind": "node_generate", "refno": …, "requested_at": …}`）；`next_dispatch` 传入的谓词 = 这一行带标记，或它的阶段
      早于队列里某条排着的带标记行的阶段；三个小方法：给某库排着的行打标记、把运行行的标记带给补排的余量行、读行注记。打标记之后唤醒一次
      工作循环（空闲时 30 秒才自己醒一次，`IDLE_WAKE`；不唤醒保证不了 SC-012 的 10 秒）。测试：打标记、收编、详情写出来源、并入保留标记。
      **结果**：`NodeOrigin` 记节点号、请求时刻与这次带出 / 并入的前置库任务号；详情由共用的组装函数写出，入队并入与打标记
      都带 `origin`。方法 `tag_node_origin`（已有标记不覆盖，打完唤醒）、`inherit_node_origin`、`node_origin_of`，另加
      `node_rows_wait_under_pause` 给工作循环用。队列快照的行不加字段（理由见 plan.md「P3 实施时定下的几处」）。测试 3 条：
      `a_node_tag_lands_on_the_queued_row_and_survives_a_merge`、`under_pause_only_tagged_rows_and_their_earlier_phases_dispatch`、
      `the_window_remainder_inherits_the_running_rows_tag`。
- [x] T303 `batch_worker.rs`：空闲轮第一步（阶段重扫）抽成共用函数，主循环在「暂停且有带标记的行在等」时也调它；`requeue_window_remainder`
      补排后调「继承标记」。钉 `idle_round` 的两条按 T002 的结论处理（plan.md「有意改动的现有断言」第 2 条）。测试：余量继承标记。
      **结果**：共用函数 `rescan_for_phase_or_scope` 放在 `idle_round` 之前；主循环加一个「暂停且有带标记的行排着」的分支（panic 隔离）；
      余量补排之后继承标记。钉 `idle_round` 的两条没改、照过；新钉 `node_rows_keep_moving_under_pause`。余量继承的测试在调度器层
      （上一条第 3 个）。
- [x] T304 入队路径收编：排着、无标记、队列暂停或行挂起的行 → 并入并打标记（不新增行）；入队成功后在激活门内（没有 `.await`）
      给目标行打标记，记下来源（节点号、请求时刻）与这次带出的系统库任务号。
      **结果**：预检第 3 步对带标记的排着行在暂停时也报 `already_queued`（`released_under_pause = true`）；无标记且暂停或挂起的行
      走入队路径（共用的 `enqueue` 并入，不新增行），入队循环之后、收养之前在激活门里打标记。入队入口多一个 `origin` 参数，
      HTTP 层给节点号与请求时刻，前置库任务号由账本按回执算。回执的 `released_under_pause` 按入队之后的队列事实写。
      测试：`a_tagged_row_is_released_under_pause`、`the_tag_names_the_node_and_the_prerequisites_it_brought`。
- [x] T305 `/health` 新增 `node_generate_ingest` 块：开关、是否适用、此刻被放行在跑 / 在等的库（带 `blocked_by_phase` 与挡它的库）、
      最近 8 次判定（库、节点、时刻、结论、任务号与任务当前状态）；队列暂停而有放行的批次在跑时写明（US2 场景 5）。系统库那一步失败时
      设计库行不开始是现有行为（阶段协调器的阻断），这一块与队列快照的 `blocked_by_phase` / `blockers` 照实写出是谁挡的。
      **结果**：`/health` 两套应答（库连得上 / 断开）各一处，不进 `degraded` / `blocking_conditions`；键见 plan.md。最近 8 次判定
      存在进程内（预检与新接口各记，功能关 / 不适用不记）。测试 `the_health_block_keeps_the_last_eight_judgements`。P1 的源码钉
      `only_the_precheck_calls_the_judgement` 有意放宽：`handlers.rs` 只许在两套 `/health` 里各读一次本功能块（原来是一处都不许提）。
- [x] T306 隔离环境，增量同步**关着**：SC-001、SC-003、SC-004（含入库进行中重启）、SC-006、SC-011、SC-012；情形 (b)（SC-005，用带后续保存的
      样例文件或增量回放数据）；D1 那种状态走一遍。各条结果进证据。
      **结果**：三轮七遍（`t306a` – `t306g`，证据 §9.1）。SC-001、SC-004、SC-005、SC-006、SC-011、SC-012 成立；SC-003 正常路径成立，
      重启路径不成立（重启后的整库重建期间节点模型记录读空 10 – 104 秒，§9.2 第 1 条，待定）。情形 (b) 用影子工程根 + 会话夹具
      把 7997 从 447 推到 448：新接口收编巡检排的增量并放行，12.6 秒做完，抽样 300 个没变的元素逐字不变。D1 实测：重启后排的是
      整库重建而不是那条增量（plan.md D1 已补），预检措辞与任务详情的 `intent` 因此不准（§9.2 第 3 条）。预检冷启动 2.0 – 4.2 秒，
      开关关时同样 2.0 秒（§9.2 第 4 条）。
- [x] T307 P3 阶段门：`test --lib batch_queue`、`batch_scheduler`、`batch_worker`（相关过滤）；隔离环境结果进证据。导补丁 `p3.patch`。
      **结果**：三组都在全量里跑过且全过（`batch_queue` 33、`batch_scheduler` 25、`batch_worker` 80，另 `node_generate_ingest` 21，
      日志 `p3g-*`）。全量 3491 过 / 0 败 / 171 忽略；比 P2 门多 16 条，其中 10 条是 P3 新加的，另 6 条是工作树里别人的改动带的
      （`increment_manager` 2、`rule_check::room` 4）。两份 Cargo.lock 不变。隔离环境结果进证据 §9。补丁
      `output\spec041\patches\p3.patch`（对着 P2 提交之后重拍的留底导）。
- [x] T308 P3 实测发现的两处小修（证据 §9.2 第 3 条，2026-11-19 定）：
      1. `batch_scheduler.rs` 的 `enqueue` 只按排队行重写任务详情。被在跑那条盖住、又没有排队行的触发，回执照旧指向在跑的任务，
         但不再拿这次触发的意图改写它的详情（原来会把整库重建行的 `intent` / `reinit_trigger` 冲成 `apply_window`，冻结后的右端也会被改低）。
      2. `node_generate_ingest.rs` 的 `intent` 加 `reinitialize`。预检与回执落到整库重建那条行上时（在跑的、排着的、要并进去的）报它，
         措辞说「整库重建」；被拦下时仍报扫描判出的 `first_import` / `incremental`；原有措辞一字不变。
      **结果**：新加 2 条测试（`a_trigger_covered_by_the_running_row_leaves_its_detail_alone`、
      `landing_on_a_rebuild_row_reports_a_rebuild`），序列化名的测试里另钉 `reinitialize`。全量 3494 过 / 0 败 / 171 忽略（日志 `t308-*`）；
      比 P3 门多 3 条：2 条是这里加的，1 条是别人的提交带的（`options` 的房间开关）。补丁 `output\spec041\patches\t308.patch`。
      SC-003 的重启路径（§9.2 第 1 条）记为已知缺口，041 不修：要改的是整库重建与模型读路的共用路径（人工「重新解析」也走它），
      超出本期，不另开任务。§9.2 第 4、5 条是现有行为，照收。

## P4：入库进度的数字（后端）

- [x] T401 新文件 `ingest_progress.rs`：一组原子计数（解析保存的总数与已存数，模型的总数 / 已完成 / 失败），挂在数据任务的任务上下文里；
      随任务生灭的采样器每秒把计数抄进任务行，任务收尾前再抄最后一次；只在数值变大时写，总数只在首次出现时写（FR-062）；任务上下文之外
      全部是空操作（同 `set_active_task_stage` 的做法）。测试：采样只增不减；上下文外空操作。
      **结果**：计数是 `IngestProgress`（task-local `scoped` / `current`），采样器是 `Run`（`Run::start` 按 `batch_worker::active_task_id()`
      找行，任务之外不起采样器；drop 时停采样、同步再抄一次，抄的时候读数与写行串在一把锁里）。只有第一条基线流（叶子文件）认领
      数据计数；分子封顶在分母。`dbnum_initialize::initialize` 在两条 lane 起好之后 `Run::start`，数据、模型两半各自 `scoped`，
      lane 排空后 drop。测试 6 条（只增不减、封顶、只认第一条流、作用域内外、任务外不抄、采样器边跑边抄并在末尾再抄）。
- [x] T402 `task_registry.rs`：`TaskEntry` 加 `data_progress: Option<{done, total, unit}>` 与 `units_failed: Option<u32>`（缺席不序列化），
      两个设置函数；字面量各处同步（T001 数的那些）。测试：缺席不序列化；有值时的形状。
      **结果**：`DataProgress { done, total, unit: "elements" }`、`set_data_progress` / `set_units_failed`（变了才写，写时刷
      `stage_last_progress_at`）；7 处字面量都补了，任务历史用 `blank()` 不动。另加一条：`set_unit_totals` 不低于已完成数——
      初始化收尾段「本窗工作单 0 根」（`run_unit_worklist` 开头与两个不生成的分支）会把采样器写好的分母打回 0，
      到对齐那句才回来（写实测脚本前核流程时发现）；普通任务开头已完成是 0，行为不变。测试 1 条。
- [x] T403 `e3d_collector.rs`：加 `stream_baseline_with_progress`（多一个「索引读完」回调，拿到 `index.entries.len()`），`stream_baseline`
      变成它的包装，仍在原位置。别人的 6 处在飞块不在这个函数里，动之前再核一次。
      **结果**：回调在 `enumerate_target_index` 之后、第一块之前；`stream_baseline` 仍在 `collect_net_window` 之前，现有的位置钉照过。
- [x] T404 `persist_writer.rs`：`WriteJob` 加 `units`（`with_units(n)`，缺省 0），写者写成功一笔才把 `units` 加进通道计数；
      `baseline_ingest.rs` 的 `dispatch_chunk` 给每笔元素事务分配元素数（块内均摊、块末对齐，被跳过的记录记在块的第一笔上）；目录依赖闭包与
      父层补缺的事务 `units = 0`（FR-064）。测试：块内均摊之和等于块的元素数；写成功才累加、失败不加。
      **结果**：`Lane::written_units()` 交出写者的计数；一块一笔事务都没渲出来时整块直接算数（`add_data_done`）。块的元素数含 WORL，
      各块元素 + 跳过之和就是索引条数。测试 3 条（`chunk_units` 之和；写者只数写成的、失败那笔的 5 条不算；
      `StopWriting` 的 lane 坏一笔之后交进来的都不算，T407 时加）。
- [x] T405 `dbnum_initialize.rs`：模型半边开工时写总数（枚举并放行的根数），每渲染并交出一片累加已完成，失败另记；`batch_worker.rs` 首次导入
      收尾那段从「逐个加一」改为「按清单长度对齐」（plan.md「有意改动的现有断言」第 1 条）；增量那一路不动。测试：收尾对齐不重复计数。
      **结果**：总数是放行后去重的根数；每笔模型事务带上它的根数，模型 lane 写成才加（与数据段同一口径；T407 时从「交出即算」改过来，
      见 T407），房间算不出、渲染失败、死信与没回报的根记失败（同时算完成）。
      收尾对齐抽成 `align_initialization_units`（总数 / 完成 / 失败按回执清单设置），测试 1 条（采样器已写过、工作单空、对齐后不加倍；
      没有失败时不写失败格）。
- [x] T406 `handlers.rs` 的 `queue_snapshot`：按任务号给每一行并上 `stage`、`started_at`、`data_progress`、`units_done`、`total_units`、
      `units_failed` 与行注记 `origin`、`origin_refno`、`pause_release`；顶层 `node_generate_ingest.active[]`（`state`、
      `prerequisites: {total, done, failed, running_dbnum}`，按带出的系统库任务号逐个查——D3 的口径）；`/health` 的同名块用同一个构造函数。
      队列表另要的两格也在这里并上（plan.md 第 6 节「队列表的另三格」）：`source`（重扫与真实触发之分记在 `RowMeta`）、
      `waiting_on`；会话区间用行上已有的 `start_sesno` / `end_sesno`。
      测试：有 / 无任务行时的合并；五种来源各一；被挡的行带库号、不被挡的不带。
      **结果**：`BatchScheduler::panel_rows`（队列行结构不动，只在应答里并）与 `node_generate_ingest::queue_block` / `active_libraries`。
      `waiting_on` 的口径按实现改了（队里更早阶段、没挂起的行 + 协调器 `blocked_by` 里更早阶段、有库号的），见 plan.md 第 6 节；
      源码钉 `only_the_precheck_calls_the_judgement` 放宽到队列快照可以再读一次本功能块。测试 5 条（来源六行、暂停放行、
      在等谁、进度格子合并、`active[]` 按任务状态数系统库），健康块键名那条加了 `active`。
- [x] T407 隔离环境：SC-013（每 2 秒读一次任务信息、记整条曲线，结束后与 `pe` 行数对账；失败不补满）、SC-014（采集前后各 3 次首次导入的
      总用时中位数）。
      **结果**：三份调试版（`p3` = P4 之前、`p4` = 第一版、`p4b` = 这里改过的），每轮全新的库、人工初始化 7997（18 批），
      证据 §10。SC-013：各轮各任务 0 违例；成功轮 7997 数据 170085 = 索引条数 = `pe` 行数、模型 6772 = 回执根数、失败 0。
      停库（结束隔离库进程）几轮：数据那一半停库后不再涨（t407k、t407o）；模型那一半第一版「交出就算」在库没了以后
      补满到 6772（t407m：在飞的那笔等满两次期限、转入 `StopWriting`，之后交进来的照样算完成），改成模型 lane 写成才算
      （T404、T405 的结果），t407n 停在 2496 / 6772 不动。数据到 95% 停库（t407v）：停库时 7997 已在 `drain_lanes`（事务都已交给 lane），数据读到 166972、下一次 167960
      （停库前写成、还没抄到的），之后到 30 分钟窗口末一直 167960 / 170085、模型 6772 / 6772；任务一直 `running`、没有
      `error`，后端日志停库后一行没有，没等到失败的收尾。
      SC-014：p4b 与 p3 交替各 3 轮，总用时中位数 268.2 / 285.0 s（− 5.9%），7997 一批 209.2 / 227.9 s（− 8.2%），没有变慢；
      同机一直有别人的编译，逐轮负载见证据。另发现：停库后任务一直 `running`、没有 `error`，`/health` 顶层仍是 `ok`
      （不是 P4 引入的，证据 §10.2 第 1 条）；按代码是属性 lane 逐笔等满两次期限（每笔 60 s 起）、排空才失败，但 t407v
      只剩排空、30 分钟也没失败，卡在哪没查。记为文末 F001、另开一项。
- [x] T408 P4 阶段门：`test --lib ingest_progress`、`persist_writer`、`baseline_ingest`、`dbnum_initialize`、`task_registry`、`e3d_collector`；
      SC-013、SC-014 的数进证据，SC-014 超过 5% 先回报。导补丁 `p4.patch`。
      **结果**：六组都在全量里跑过且全过（`ingest_progress` 6、`persist_writer` 12、`baseline_ingest` 12、`dbnum_initialize` 7、
      `task_registry` 23、`e3d_collector` 8 + 1 忽略，日志 `p4e-*`）。全量 3510 过 / 0 败 / 171 忽略；比 T308 门多 16 条，按名字对过都是
      P4 加的，没有消失的、也没有结果变了的。两份 Cargo.lock 前后不变。SC-013、SC-014 的数进了证据 §10，SC-014 没有超。
      补丁 `output\spec041\patches\p4.patch`（对着 P4 开工前的留底 `baseline-p4\` 导，别人在飞的块不算进来）；
      单独套在 HEAD 的干净检出上 `cargo build --lib --locked --offline` 也通过，不靠别人没提交的改动。

## P5：面板上的进度条

- [x] T501 数据格式：`deploy-dash-proto/src/status.rs` 的 `QueueRow` 加可缺省的格子（进度那几格，另加队列表的 `start_sesno`、`end_sesno`、
      `source`、`waiting_on`），`schema` 不升；`PROTOCOL.md` 同步，另加一份带进度的样例；
      现有样例的往返测试不改、照旧通过。
      **结果**：队列行平铺一组可缺省的格子 `QueueRowExtra`（`db_type`、`start_sesno` / `end_sesno` / `model_start_sesno`、`source`、
      `waiting_on`、`origin_refno`、`pause_release`、系统库进度 `prerequisites`、入库进度 `progress`：步骤、开始时刻、数据与模型的
      已完成 / 总数、模型失败数）；`state` 多 `held`（挂起），`task_id` 开始填；给「增量任务」页另加 `jobs_summary.recent`
      （最近完成，最多 20 行）与 `done_24h`（近 24 小时成 / 败数）。`schema` 仍是 1，`PROTOCOL.md` 同步。新样例
      `tests/fixtures/jobs-summary-progress.json` 与测试 `jobs_summary_with_progress`：往返不变；老代理不发时读成缺省值；
      老面板读新样例不出错（挂起的行落到 `Unknown`）。现有样例的往返测试没改、照旧通过。
- [x] T502 取数：`deploy-dash/src/data/stack.rs` 的 `push_backend_jobs` 认新增的格子 → `deploy-dash/src/model.rs` 的 `QueueRow` 加可缺省的
      `progress` → `deploy-dash/src/agent_adapter.rs` 的 `backend_jobs` → `deploy-agent/src/backend.rs` 的 `QueueRowState` →
      `deploy-agent/src/state.rs` 的 `jobs_summary_wire`；另三处同步：`deploy-dash/src/data/remote.rs`、`deploy-dash/src/watch.rs`、
      两份模拟数据（各放一条带进度的在跑行）。测试：`stack.rs` 的解析（有 / 无格子）。
      **结果**：照列的路径接通；队列行与任务列表的解析在 `json.rs`，`model.rs` 的 `QueueRow` 带同一组格子（`extra`）。
      `push_backend_jobs` 另读任务列表给「最近完成」与近 24 小时（30 秒一次）。T506 截图时又改两处：在跑的任务一从队列里
      消失就马上重读任务列表（原来最长要等 30 秒；没读到就留着旧名单下一轮再读）；失败行的原因按后端
      `batch_worker::failure_reason` 的顺序取（批次消息 → 错误 → 没生成成的根 → 告警最后一条），原来解析前就失败的批
      会写「后端没有给出原因」。另修自检（`selftest.rs`）：队里常驻挂起的行，原来等「队里有东西」会立刻通过，改成只认
      在跑与排队的行。测试：队列行有 / 无格子的解析、最近完成、失败原因的取法、在跑任务的名单（不计等着的行与没有任务号的行）。
- [x] T503 网页：`web/build/b-body.html`（「后端任务」卡片里加一块进度区）、`a2-extra.css`（沿用上传进度条的样式）、`c2-status.js`（在跑的
      那一行两条进度条，各带「已完成 / 总数」与百分比，下面一行写步骤名、已用时间；节点带出的写「节点 … 带出」与「系统库 3 / 5」；
      没有总数只写步骤名与已用时间；没有进度格子时与现在一样；步骤名的中文对照放网页这边）；`node web/build/build.js --write` 重新生成。
      版式按 2026-11-19 的设计稿（plan.md 第 7 节「网页版式」）：新开「增量任务」页放在跑卡片与队列表（含会话区间、来源、在等谁）、
      暂停时的横幅与「放行」行；概览卡片只放迷你进度条与「看队列 →」。
      **结果**：「增量任务」页的脚本是新文件 `web/build/e2-queue.js`（`build.js` 加一行认它），页面结构在 `b-body.html`。
      页签排在「概览与日志」后面，带排队 + 挂起的批数；四张统计卡；在跑卡片两根进度条（已完成 / 总数与百分比，百分比
      向下取整、不超过 100%）、步骤条、开始时刻与已用时间，节点带出写「节点 … 带出」与「系统库 N / M」；队列表带
      会话区间、来源、在等谁；最近完成与「怎么读」；暂停时黄色横幅与「恢复增量同步」，节点带出的行写「放行」
      排最前。概览「后端任务」卡片（`c2-status.js`）加「看队列 →」，在跑的库有进度时把曲线换成两根小条。没有进度
      格子时照旧：概览画曲线，在跑卡片不画条、不画步骤条。样式在 `a2-extra.css`。步骤名的中文对照与步骤条在网页这边：
      按意图（初始化 / 重新解析 / 增量 / 补模型）画，认不出的步骤不画步骤条、照原样写步骤名。T506 截图时补了两处：步骤条
      缺「目录依赖」一格（到这一步整条不见、脚注露出 `dependency_closure`）；首次导入的「解析保存」「生成模型」并行，
      过了那一步两边都可能还在写，改成哪边的数没满就不给哪格打勾。与设计稿不同的两处：「挂起」只指重扫发现、
      等真实变更或后端空闲才跑的批（「等系统库 N」写在状态栏里，排队的行也可能有）；暂停起始时刻后端没给，不显示。
- [x] T504 `tests/web-unit.js` 加用例：有两组数、只有一组、没有总数、没有格子、节点带出、系统库进度、数值不超过 100%、
      解析中（数据已存 0、步骤 `ingest_and_generate`，plan.md 第 7 节）；
      队列表：五种来源、会话区间（含 `model_only`）、在等谁、暂停时只有节点带出的行写「放行」。
      **结果**：新加 57 条，网页单测共 656 条全过（P5 开工时 599 条）。样例直接读 `deploy-dash-proto` 的
      `jobs-summary-progress.json`，代理发什么网页就读什么。上面列的都有（另有总数是 0、系统库有失败的、暂停中放行的库、
      不估剩余时间）；步骤条：首次导入、目录依赖那一步什么时候打勾、增量、整库重建、只生成模型、认不出的步骤、
      后端会报的步骤名都有中文；队列表另有挂起的排最后、字转义、空表；最近完成（成功、失败与原因、没读到任务列表
      不说「没有」）；页签位置与切页。
- [x] T505 桌面版（D2）：同一组数字接进现有任务行的文字（`deploy-dash/src/ui/kpi.rs`、`ui/sheets.rs`），不加新控件。
      **结果**：两处任务行的文字从步骤名换成 `QueueRow::status_text()`：有进度时是一句话（`RowProgress::brief`，
      「解析保存 75% · 模型 61% · 失败 2」；没有总数只写已完成的数；数据还是 0 而在解析那一步时写「解析中」），
      没有进度格子时照旧写步骤名；挂起的行不进表。没加控件。带界面的编译检查见 T507。
- [x] T506 隔离环境：SC-015（节点带出一次、按库「生成模型」一次、失败一次，各截图）；SC-016（新面板连不报进度的后端或模拟数据，显示与现在
      一样、不报错）。截图进证据。
      **结果**：证据 §11。截图在 `output\spec041\shots\t506\`，脚本每张都记了页面状态（`<轮>-index.txt`），各轮都没有页面报错。
      SC-015（后端 p4b）：① 节点带出：7997（SITE 24381/535）先跑 17 个系统库（队列行写「系统库 N / 17」），再跑 7997（标「节点 … 带出」），
      两条进度条一路往前，6772 根全成，这一批 387 秒；② 在「设计库」页按库「生成模型」：7327（6,217 根，119 秒），另有 8000、
      7330、7324 各一次；③ 失败：8000 原打算用 `AIOS_TEST_FAIL_ROOTS` 注入，可它在这条首次导入的路上不生效（954 根全成），
      7330 以前的 4 根真实失败也不再复现，改用 `AIOS_TEST_FAIL_DATA_ENDS=7331:29`：7331 在解析前就记成失败，「近 24 小时」
      写「1 失败 · 库 7331」，最近完成那行写失败与原因。SC-016：换上 P4 之前的后端 p3（队列行没有任何进度格子），它启动时
      自己排的 5 批「只生成模型」照常显示在在跑卡片、队列表与最近完成，没有进度条与步骤条，页面不报错。没用模拟数据：
      模拟数据的在跑行都带进度，表示不了不报进度的后端；老面板读新样例、新面板读老样例由 T501 的往返测试钉住。
      截图中发现、已在 P5 里改掉的四处显示问题见 T502、T503；不在 041 范围的四条发现见证据 §11.2，记为文末 F002 – F005。
- [x] T507 P5 阶段门：网页单测、`build.js --check`、面板三个包 `test` 与 `check -p deploy-dash --features gui`；导补丁 `p5.patch`。
      **结果**：都在 P5 的单独检出（`75d93592e` + P5 的改动）里跑，cargo 经编译锁、`-Jobs 2`。网页单测 656 条全过；
      `build.js --check` 一致；面板三个包 624 过 / 0 败 / 3 忽略（比 T506 中途那次多 2 条，正是截图时加的「在跑任务的名单」
      与「失败原因的取法」）；`check -p deploy-dash --features gui` 通过，只有原有的 `LOCAL_EXCLUDED` 未使用告警
      （`data/upgrade.rs`，P5 没动）；另跑 `--no-default-features` 与 `--features watch-driver` 两种，都通过、没有告警。
      日志 `output\spec041\logs\p5-test-3.log*`、`p5-check-*-2.log*`。
      **并到最新主线后重跑**：其间主线进了面板的 9 个提交（日志级别、单服务升级弹窗、042 的站点表与 `/v1/sites`、免令牌模式的
      路由、置灰按钮的说明、服务日志单独读、认旧版本号），P5 的检出改到 `a6cce6ad8` 上。文本合并只在 `deploy-dash-proto/PROTOCOL.md`
      的改动记录处冲突，两行都留；编译时多一处语义冲突：`deploy-dash-proto/tests/fixtures.rs` 的样例名单 `COVERED` 两边各加了一个
      （主线 `sites.json`、P5 `jobs-summary-progress.json`），长度改成 39。重跑：网页单测 658 条全过（主线自己 601 条，P5 加 57 条）；
      `build.js --check` 一致（9857 行，504,384 字节）；面板三个包 663 过 / 0 败 / 3 忽略（多出的 39 条来自主线那 9 个提交）；
      `check` 三种都通过，告警同上。日志 `p5r-*.log*`、`p5r-gate.txt`。补丁 `output\spec041\patches\p5.patch` 按 `a6cce6ad8`
      导出，在主线上 `git apply --check` 通过（证据 §11.3）。

## P6：部署配置、文档、端到端证据

- [x] T601 `scripts/stack/stack.ps1`：`[init]` 认 `on_node_generate`（已知键、读取、渲染成后端的 `node_generate_data_ingest`、自检里核对
      `/health` 的开关与配置一致）；`scripts/stack/package/stack.default.toml` 写 `on_node_generate = true` 与注释（大库的代价、怎么关）；
      `scripts/stack/tests/generate.tests.ps1` 加断言；`scripts/stack/package/INSTALL.zh.md` 加一段。`stack.ps1` 有别人的在飞块，只加自己的。
      **结果**：`stack.ps1` +23 / −1，只加了自己的块：`[init]` 认 `on_node_generate`（已知键、布尔），不写 = 关（与后端代码缺省一致）；
      渲染后端配置时写 `node_generate_data_ingest`；早先生成、没有这一键的后端配置，`stack.toml` 也是关就不算漂移，要开时照常报漂移并多一句
      只改这一行的办法（stack 不替人改后端配置，沿用原来的规矩）；`smoke` 加一项核对 `/health` 的 `node_generate_ingest.enabled` 与配置一致
      （老后端没有这一块记跳过；`applicable = false` 时注明开关不起作用；不一致时点出后端配置那一行与压过它的 `AIOS_NODE_GENERATE_DATA_INGEST`）；
      `show-config` 多一行。`package/stack.default.toml` 写开并注释（整库入库的耗时与内存、怎么关）；`stack.example.toml` 加注释掉的一行与说明；
      `INSTALL.zh.md` §5 末加一段（框里三个选择、代价、怎么关、起过之后再改怎么办）；后端模板 `scripts/templates/DbOption.factory.toml` 加注释
      （即 T602 里「`DbOption.toml` 示例加一行注释」）。测试：`config` 新增一条（不写 = 关、写 true = 开、带引号报错）；`generate` 改行数断言
      （多一个键）并新增一条（写成 `node_generate_data_ingest`；老配置关时不提醒，要开时提醒且不改文件）；`syntax` 新增一条（包里缺省配置写开、
      三份样例配置不写）。`Run-StackTests.ps1` 在 Windows PowerShell 5.1.26100 下 120 条全过、3 条跳过（真起 nginx 的三条，没给 `-Nginx`），
      日志 `output\spec041\logs\p6-stack-tests-ps51.log`；改前留底 `output\spec041\baseline-p6\`。
- [x] T602 （已改，见文末）文档：ADR-103、ADR-011 的修订、ADR-064 的指针定稿；`docs/specs/web-service-api.md` 的 §4.1（健康信息新块）、§4.4（任务行新格子）、
      §4.5（回执新格子）、§4.8（队列快照新格子、暂停的例外）、§4.12（「按需生成不进数据批次队列」改写为「节点生成自己仍不进队列；库里缺它的
      数据时会带出一条入库批次」）；`CONTEXT.md` 加词条；`DbOption.toml` 示例加一行注释。接口文档与 `CONTEXT.md` 有别人的在飞块，只加自己的段落。
      **结果**：按文末改过的说法做。接口文档对 P6 留底 +168 / −1，只加了自己的段落，别人的在飞块一处没碰：§4.1 加
      `node_generate_ingest`（开关与环境变量的先后、`applicable`、放行中的行、`running_under_pause` / `note`、最近 8 次判定）；§4.4 加
      「入库进度」（`data_progress`、`units_failed`；只增不减、封顶、收尾对齐）；§4.5 不加格子，§4.5.3 的应答样例与字段表加
      `data_ingest`，写了逐字段说明、`action` 五种、只读检查的顺序、`reason` 15 种；新开 §4.5.4 `POST /api/v1/node/data-ingest`
      （请求、回执样例、与人工执行的五处不同、暂停时只放行这一库、错误表）；§4.8 加「暂停的一个例外」、`rows[]` 并上的格子与注记、
      顶层 `node_generate_ingest.active`；§4.12 那一句改为「自己不进数据批次队列 … 入库只在人确认之后经 §4.5.4 排」。字段都对着代码
      核过（`node_generate_ingest.rs`、两份 `node_model_status.rs`、`batch_scheduler.rs` 的 `panel_rows`、`task_registry.rs`、
      `ingest_progress.rs`、`handlers.rs`、`options.rs`）。`CONTEXT.md` +4：「节点带出入库」，放在「基线未落库的按需产物」之后。
      ADR-103 状态写已实施、补实施记录（各端文件、提交号、与本文的三处出入、证据指针）；ADR-011 文末修订标已实施、写出实施位置
      与对外说法；ADR-064 的指针补一句已实施。`DbOption.toml` 示例的注释随 T601 加在 `scripts/templates/DbOption.factory.toml`。
- [x] T603 端到端：用部署包的缺省配置（开关开、增量同步关）在隔离环境从头走一遍 US1 – US5，逐条填 plan.md「验收对照」的出处；SC-007 的
      每一种「没排」逐一注入；SC-008 的不变项逐一核对。
      结果（2026-11-20 00:35 – 01:07，证据 §13.3）：两轮。t603a 真工程根、全新库，首次导入 306 s 做完，SC-001 / 002 / 003 / 004 /
      006 / 012 成立，SC-008 各项不变；t603b 影子工程根，新建 ZONE 带出增量 13.7 s 做完、抽样没变的行不变（SC-005）。SC-007
      六种都注入到了；其中「库不在范围」验出报错原因（监听限定外的库预检说可以排、新接口报 `no_candidate_file`），当场改成
      两边经 `AiosDBManager::exclusion` 报 `out_of_scope`、带门的原话（`node_generate_ingest.rs`、`web_service/node_model_status.rs`、
      `manual_update.rs` 选库循环两处、接口文档 §4.5.3；plan.md 设计 §3 第 6 步、ADR-103 实施记录第 4 条），重编后重做通过。
      顺带记了两条不属 041 的观察（队列一直暂停时存储版本记录不写；队列有行时 `stack down` 退出 6）。
- [x] T604 全量测试一遍（后端 `test`、面板三个包、网页单测、`build.js --check`、`scripts\stack\tests\Run-StackTests.ps1`），与 P0 的基线对比：
      除基线已知的那 1 条外全部通过。
      **结果**（01:10 – 01:19，证据 §13.4）：后端全量 3510 过 / 0 败 / 171 忽略（基线 3456 / 1 / 171；基线那 1 条测的代码
      11-19 已被删掉，这次不在了）；面板三个包 663 过 / 0 败 / 3 忽略；网页单测 658 条全过；`build.js --check` 一致（9857 行，
      504,384 字节）；`Run-StackTests.ps1`（Windows PowerShell 5.1）120 过、3 跳过（真起 nginx 的三条）；两份 `Cargo.lock` 前后不变。
      日志 `output\spec041\logs\t604-*`。
- [x] T605 P6 阶段门：证据文档齐；接口文档、ADR、`CONTEXT.md` 与实现一致；导补丁 `p6.patch`。回报、请示提交：用临时索引只提交 041 的块，
      提交后核对 `git diff HEAD -- <文件>` 只剩别人的块；不用 `git add .`，不切分支，不改 `.specify/feature.json`。
      **结果**：证据 §13.1 – §13.4 齐。接口文档（§4.1、§4.4、§4.5.3、§4.5.4、§4.8、§4.12）、ADR-103 / 011 / 064、`CONTEXT.md`
      对着代码再核一遍，一致；只改了 `node_generate_ingest.rs` 原因枚举上的一句注释（「前七个」→「前八个」，接口文档本来就对）。
      补丁 `output\spec041\patches\p6.patch`（18 个文件 +452 / −43；`stack.ps1`、接口文档、`CONTEXT.md` 对留底 `baseline-p6` 算，
      `manual_update.rs` 对「HEAD 加别人的在飞块」算，其余对 HEAD），用临时索引在 `e32e29960` 上试提交通过；试提交之后
      工作区对它只剩别人的块（`CONTEXT.md` +16、接口文档 +211 / −10、`stack.ps1` +290 / −12、`manual_update.rs` +128 / −88）。
      顺带记了后续 F007。2026-11-20 用户定：提交；节点带出的入库不绕 `watch_dbnums`（ADR-103 实施记录第 4 条）。

## 确认框带来的改动（2026-11-19 确认，选 (A)；与上面各条冲突处以本节为准）

对应规格「2026-11-19 修订：显示模型前先问」（US6、FR-070 – FR-076、SC-017 – SC-019）与 plan.md「确认框带来的改动」。
阶段顺序：P1 → P2 → P3 → P4 → P5 → P7 → P6（原定 P7 在 P4 之前；2026-11-19 用户要先在监控面板看到进度与队列，
挪到 P5 之后，见 plan.md 同一节）。上面 T105 / T106 / T204 / T206 / T602 做的时候按下面改过的说法做：

- T105 / T106 改为：接到生成预检（`node_model_status`），应答多一块「数据」；节点生成接口不接线；源码钉改为「只有预检与新接口调判定」。
  开工前先读预检自己的源码钉。
- T204 改为：新增 `POST` 接口（暂名 `/api/v1/node/data-ingest`，请求只有 `refno`）调入队入口、写回执；路由表加一行。
  T206 里的「对节点生成」改为「调新接口」。
- T602 的接口文档：§4.5 不加格子；改为 §4.5.3 加「数据」一块、新接口单开一节；§4.12 那一句改为「节点生成自己不进队列；
  入库只在人确认之后经新接口排」。
- 新增 P7（现排在 P5 之后、P6 之前）：
  - [x] T701 plant3d-web 留底：记 HEAD 与未提交项数，要动的文件各存一份到 `output\spec041\baseline-web\`，记下它们的在飞块；
        跑一遍 `vitest run`（相关文件）与 `node scripts/type-check.mjs` 留底。
        **结果**：22:24，主树 `main` HEAD `c9d0805d`、未提交 153 项（都是别人的）。留底 16 份文件与 `MANIFEST.tsv`，T705 改状态条之前
        补拍 3 份（`ViewerPanel.vue`、`useModelLoadStatus.ts` 与它的测试），共 19 份；带别人在飞改动的两份是 `genModelV1Api.ts`
        +31 / −7、`ViewerPanel.vue` +28 / −64，块存在 `INFLIGHT.diff`、`INFLIGHT-ViewerPanel.diff`。相关 10 个测试文件 336 条全过；
        type-check 0 条错误（日志 `output\spec041\logs\t701-*`）。主树有别人的改动，构建与导补丁放在单独的工作树
        `D:\work\plant-code\old\plant3d-web-041-p7`（分离在 `c9d0805d`）。
  - [x] T702 `genModelV1Api.ts`：预检应答的「数据」一块（缺席 = 旧后端）、新接口的客户端；接口客户端测试。
        **结果**：预检应答多可缺省的 `data_ingest`（类型照后端回执：逐库的判定、动作、意图、任务号、原因、前置库、一句话）；
        新接口客户端只发一个节点（`refno` 转成 `a/b`）、带身份；排不上也是 200（结论在回执里），业务错误走信封，旧服务端
        没有这条路由是裸 404。`genModelV1Api.test.ts` 28 → 30 条。
  - [x] T703 `nodeModelStatus.ts` / `nodeModelFacts.ts`：事实里多一块（驼峰）；`generationFill.ts`：纯函数「要不要问、问什么、按钮的后果」，
        每一种不弹框的情形、合成一个框、本页不再问各一条测试。
        **结果**：`nodeModelStatus.ts` 把「数据」一块带进节点状态，`nodeModelFacts.ts` 取节点所在的库、改成驼峰（`dataIngest`；
        旧后端为 `null`）。`generationFill.ts` 加纯函数 `decideDataIngestPrompt`（问不问；不问时状态条说什么）、
        `describeDataIngestConfirm`（三个选择与各自的后果，和「要生成多少」合成一个框，右键重新生成的说法）、
        `describeDataIngestReceipt` / `describeDataIngestFailure`（选了之后状态条上那一句）、`dataIngestChoiceOf`；`generationFillState.ts`
        记「这一页选过直接生成的库」（按库不分节点，刷新页面后忘掉）。测试：`generationFill` 44 → 53（问不问 3 条，其中
        不弹框的七种情形分在后两条；框里的说法 4 条；回执与失败 2 条）、`generationFillState` 6 → 7、`nodeModelStatus` 42 → 43、
        `nodeModelFacts` 11 → 12。
  - [x] T704 `useModelGeneration.ts`：显示流程与右键重新生成接上；与 `confirmFill` 合成一个框；「先解析保存」调新接口、状态条写回执、
        接着生成显示；「直接生成」按库记在本页。
        **结果**：显示（含补齐）与右键「重新生成模型」都先看「数据」一块，缺数据、排得上才弹框；「先解析保存」先调新接口、
        再照常生成显示，不等入库，回执留在状态条；新接口没调成（含旧后端没有这条路由）写原因、照常生成；「直接生成」不调
        新接口、按库记在这一页；「取消」不生成、不入库；要生成的单元超过阈值时一个框问两件事；右键重新生成选「先解析保存」
        先排上再带 `force` 生成，预检没问到就不问。测试：`useModelGeneration.genModelV1` 188 → 203（新 describe「生成之前问
        『先解析保存』」，其中两组是 `it.each`）。T705 截图时又把回执挪到状态框单独一行（`useModelLoadStatus.ts` 的 `note`、
        `ViewerPanel.vue` 一处，`useModelLoadStatus.test.ts` 加 2 条，见 T705）。
  - [x] T705 隔离环境：`www` 换成本地构建的产物；用浏览器走 SC-017 – SC-019，截图进证据。
        **结果**：证据 §12.1。没有替换随包的 `www`：隔离环境另开随包的 nginx（18652）当前端，新前端放 `www-p7`、旧前端那一轮
        指回 `www`。截图脚本 `output\spec041\t705-shots.mjs`（无界面 Edge）按计划点、记页面上的字与请求、对新接口请求次数，
        七轮共 31 张；除 `a` 的 1 处（脚本找不到虚拟滚动外的行，已改）和中途停掉的 `a2`（选的节点已有模型，换库重拍为 `a3`），
        都达到期望。SC-017：缺数据可排（SITE 24381/535 等）是唯一弹框的情形，21 个单元时一个框问两件事；已在排、在跑、
        排不上（`data_incremental = false`）、没查成（拦掉预检）、功能关（开关缺省关）、旧后端（p0）都不弹、照常生成，已排着 /
        在跑 / 排不上三种在状态条上写明。SC-018：7999 选「直接生成」后队列没有新批次、同库别的节点不再问。SC-019：新前端 + p0、
        旧前端 0.2.11 + p4b（开关开）都不弹框、不发新接口请求、照常生成。截图时发现状态条上的回执被进度文案盖掉、挤掉，
        改成单独一行（证据 §12.2 第 1 条）；不在 041 范围的一条记为文末 F006。环境已恢复（`[frontend]` 关、开关开、后端 p4b），
        各轮的库留底在 `output\spec041\env\t705{a,d,e}-state\`。
  - [x] T706 P7 阶段门：`vitest run`（相关文件）、`node scripts/type-check.mjs`；导补丁 `p7-web.patch`。
        **结果**：`output\spec041\t706-gate.ps1`（23:44 – 23:46，日志 `output\spec041\logs\t706-*`）：工作树与主树各跑一遍，相关
        11 个文件（加 `useModelLoadStatus.test.ts`）378 条全过，type-check 0 条错误。补丁 `output\spec041\patches\p7-web.patch`：
        对 `c9d0805d`，15 个文件 +879 / −26，75,912 字节，sha256 `1195253fb60f0eb8…`；工作树对 HEAD 正是这 15 个文件；在工作树上
        反向套用、用临时索引在 `c9d0805d` 上正向套用都检查通过。本地 `main` 比 `origin/main`（`36930687`）落后 66 个提交，
        另在工作树 `plant3d-web-041-p7o` 里把补丁三方合并到 `36930687`（23:49 – 23:58）：3 处冲突都是两边各加各的，已解；
        `sayDataIngest` 改走上游的 `toast()`（「取最新」的 quiet 重载不弹）。相关 168 个测试文件 2522 条全过（多出的 31 条正是
        P7 加的），type-check、eslint 都是 0；补丁 `p7-web-origin.patch`（15 个文件 +880 / −27，证据 §12.4）。2026-11-20 用户定：
        在 `plant3d-web-041-p7o` 开本地分支 `feat/041-node-data-ingest-confirm` 提交 `614f14e2`（父 `36930687`），没有推。
- （已选 (A)，「选 (B) 时另加」的那条不做。）
- P4 不另加：P0 实测里「依赖闭包」那一长段其实是在等整库模型生成，模型进度条照常在走（见 plan.md 同一节末条）。

## 范围外的后续（041 不做，另开一项）

- [x] F001 库进程没了以后，任务不报错地挂在「进行中」（T407 发现，证据 §10.2 第 1 条；不是 041 引入的）。
      现象：库没了以后任务行一直 `running`、没有 `error`；`/health` 的 `sul_db.connected = false`、读库的四个分项降级，
      但顶层 `status` 仍是 `ok`、`blocking_conditions` 空。实测见 T407 的结果（t407k、t407o 三成处停库，t407v 95% 处停库）。
      原因（2026-11-20 补查，只读：读代码、对当时的日志与进度曲线，没有重跑；证据 §10.2 第 1 条「补查」）：三处叠在一起。
      （1）写入 lane 不认「库连接已断」，每笔事务照样等满期限（30 s 起，按大小加到 180 s 封顶），超时再试一次才记错；
      错只记在 lane 的账上，排空时才进日志。属性 lane（`Continue`）剩下的每一笔都这样等，约 60 s 一笔。t407v 停库时
      还剩 71 笔：3 笔元素事务，加 68 笔不计条数的 CATA 依赖闭包与 `cata_dependency_state`（闭包要等整库流完才算，
      排在最后），约 71 分钟才排空。进度停在 98.75% 看不出后面还有这 68 笔，成功轮里这一段约 12 秒。
      （2）排空以后的失败出口 `wipe_and_bail`（`dbnum_initialize.rs`）先清库再让任务失败，清库
      `fast_delete::wipe_dbnum_for_reinit_on` 没有期限：库不回来，任务就一直 `running`，停在 `drain_lanes`。
      （3）三成处停库时，解析端把剩下的块交完（t407k 按 60 s 一笔估约 11 分钟）进依赖闭包，`cata_closure.rs` 的
      `load_dbnum_files_from_watermark_on` 读库没有期限，无限期卡住；步骤名 `dependency_index` 读完才记，所以一直显示
      `ingest_and_generate`；解析端的 sender 不掉，lane 关不上，连失败日志也不会有。这一条是推断：没有实测走到
      这一读的时刻，与 t407k 停库后 36 分钟一直是这一步对得上。
      建议（要动核心写入路径，另开一项，先定规格再动代码）：① 库连接探活失败或写入报传输错误时，lane 提前收尾，
      在飞与排队的事务直接记失败，不再逐笔等期限；② 失败出口给清库加期限，清不了也让任务失败（写入标记仍是
      `writing`，下次启动整库重来，ADR-072 D1）；③ 闭包读库加期限；④ 进度把依赖闭包那一段算进去或单独显示；
      ⑤ `/health` 在 `sul_db` 断开时顶层不报 `ok`（降级或进 `blocking_conditions`），任务行带上「库连接已断」。
      宪法 III：静默失效是最高级缺陷。
      2026-11-20：由 Spec 043 接手并实施（`specs/043-db-link-loss-fail-fast/`，ADR-104）。① 照做，只认常驻探活判的断开
      （单笔写入报错只记账）；② 改成断着时失败出口不清库、直接失败，写入标记留 `writing`（批次收尾也不再把它收成
      `finished`）；③ 没有逐处加期限，改成整库初始化整段与库连接竞速；④ 单列「目录依赖 a / b 笔」，步骤名先于读库换上；
      ⑤ 照做：库断时顶层 `degraded`，回执、失败账与日志带「库连接已断」。另加了库断着不派发新任务、恢复后落定
      180 秒再开工。隔离实测停库后数据阶段 13.9 – 20.0 秒、模型阶段 20.0 – 22.0 秒失败（043 证据 §6.5、§6.10）；
      还开着的几项见 ADR-104「实施记录」。
- [ ] F002 后端一时没应答，网页面板就说「后端没在跑」（T506 发现，证据 §11.2 第 1 条；不是 041 引入的，041 的「增量任务」页受它影响）。
      现象：7997 进入目录依赖之后后端约 32 秒没应答（21:22:5x），面板代理问后端 5 秒没应答就当成后端没在跑，在跑卡片与
      队列一起消失，后端回来才复原。建议：照桌面版（`watch.rs` 331 – 345 行）的做法，写「后端忙（N 秒没应答）」、保留上一次
      读到的任务；卡顿本身另查。
- [ ] F003 测试开关 `AIOS_TEST_FAIL_ROOTS` 在首次导入的路上不生效（T506 发现，证据 §11.2 第 2 条；不是 041 引入的）。
      它只在 `model_refresh::generate_roots_report_on_source`（`model_refresh.rs:258`）里，首次导入走 `ingest_and_generate`
      不经过它，点名的根照常生成成功；靠它注入失败的回放用例（ams8000-equi-fail-inject、INC-F05 / H05）在这条路上静默不注入。
      建议：首次导入生成模型那一处也认这个开关；在那之前，用到它的回放用例先确认走的不是首次导入。
- [ ] F004 起止都落在两次轮询之间的任务，「最近完成」最长晚 30 秒（T506 发现，证据 §11.2 第 3 条）。
      7331 那批 3 毫秒就失败，面板代理每 2 秒读一次队列、从没见过它在跑，要等 30 秒的定时读任务列表才有它。
      建议：后端在队列快照里带上最近结束的任务号，代理见到变化就重读。影响小，可与 F002 一起做。
- [ ] F005 面板页头「后端任务近 24 小时失败 N 次」把挂起也算成失败（T506 发现，证据 §11.2 第 4 条；P5 之前就这样）。
      它数的是 `/api/v1/batch-failures` 近 24 小时的全部记录（`deploy-dash/src/data/stack.rs` 读这个接口那段），接口里除了
      `batch_failure` 还有 `batch_park`、`queue_stall`、`side_effect_dead_letter`；7331 失败一次记了失败与挂起两条，页头写 2 次，
      「增量任务」页的「近 24 小时」写 1 失败。建议：页头只数 `batch_failure`，挂起另写（挂起那条的原因在 `last_reason`）。
- [ ] F006 首次导入的批没有元素级变化清单，模型树前端读它得 404（T705 发现，证据 §12.2 第 3 条；不是 041 引入的）。
      批次做完后，plant3d-web 原有的更新提示（`useGenModelV1UpdateNotice.ts`，P7 没动它）照例读
      `GET /api/v1/tasks/<任务号>/changes`，首次导入的批回 404（`not_found`：「没有元素级变化清单」），浏览器控制台多一条资源 404；
      前端随后照常刷新节点状态、提示重载，没有可见影响。建议：前端对 `intent = first_import` 的批不读变化清单（整库刷新），
      或后端对这种批回空清单并注明「首次导入，整库」。影响小，只记录。
- [ ] F007 队列一直暂停着，库版本记录（D-7）就不写（T603 发现，证据 §13.3「其它观察」；不是 041 引入的）。
      后端只在队列没暂停时的空闲轮里、模型首次就绪那一下写这条记录（`batch_worker.rs` 空闲轮的门）。t603a 的脚本在后端
      健康后 0.1 秒就暂停队列，早于平时启动后约 0.2 秒写下的那一刻，之后几次重启队列都暂停着，整轮都没有这条记录。
      一键部署起 rs-server 之前要等这条记录（`wait_storage_version`），按代码推，「全新的库、一起来就暂停」的部署 rs-server
      会起不来（没实测）。人手暂停赶不上这 0.2 秒，实际碰到的机会小。
      建议：写记录不看暂停标志（写记录不动数据，不违背暂停的用意）。
