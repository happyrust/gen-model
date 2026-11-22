# Task Breakdown: deploy-dash 服务守护与开机自启（Spec 045）

**Spec**: `specs/045-deploy-dash-service-watchdog/spec.md`  
**Plan**: `specs/045-deploy-dash-service-watchdog/tasks/plan.md`  
**Status**: 实施中（2026-11-22 用户同意开工，从阶段 A 做起；做完的任务打勾）

## 怎么读

- 任务号从 T201 起，免得和 042（T001–）、044（T101–）混。按依赖顺序排，一个任务一组提交。
- 阶段 A、B、C 写到可以直接动手的粒度。阶段 D、E 是任务级，开工前按当时的代码再细化一次：别的线还在改这块。阶段 F 和 A–E 互不依赖，B 以后哪里插都行。
- 标着「**先问**」的，是要先给用户看、用户点头才往下做的事（规范第 12 节「先问再做」）。
- 每个任务都要守规范第 12 节的 Always 和 Never，下面不再逐条重复。括号里的 SC、R、US、Q 是规范的条目，P 是计划第 0 节的决定。
- **Size**：S 是一两处、一个文件；M 是一个模块里的几处，或者两三个文件；L 是碰事件泵、任务表这种所有站点都走的地方，或者文件多。只说深浅，不估时间。
- 简称和 044 的任务清单一样，命令原文在规范第 8 节：
  - **拼装**：`node tools/deploy-dash/web/build/build.js --write`，再 `--check`
  - **网页单测**：`node tools/deploy-dash/tests/web-unit.js`
  - **接口检查**：`tools/deploy-dash/tests/webcheck.ps1`（对模拟代理）
  - **走查**：`node tools/deploy-dash/tests/web-walk.js` 加场景文件
  - **Rust 测试**：只经 `output\ops\with-build-lock.ps1` 跑；动了协议包时 `-CargoArgs` 里多带 `-p,deploy-dash-proto`。测完把 `target/debug` 里带界面的桌面面板 exe 按 `--features gui` 重编回去
- 路径省略了前缀 `tools/deploy-dash/` 的，都在这个目录下。

---

## 阶段 A — W1 判定（只加，没人调）

做法见计划 2.1。这一阶段加的代码还没有人调，代理的行为不变。

- [x] **T201 — `agent.toml` 的 `[watchdog]` 一节**
  - **Acceptance**:
    - `AgentToml` 加 `watchdog` 一节，五个键：`enabled`（缺省 true）、`confirm_samples`（3）、`window_minutes`（10）、`max_restarts`（3）、`backoff_secs`（`[0, 30, 120]`）。
    - `DEFAULT_TOML` 加这一节，每个键一行中文注释，换行照现有的 `\r\n`。
    - 没有这一节：全用缺省。值不合理（连续 0 次、窗口 0、最多 0 次、退避是空的）：写一行代理日志，这个键用缺省，代理照常起。
    - `AgentConfig` 里放换算好的 `WatchdogConfig`（时长用 `Duration`），测试能直接改。
  - **Verify**: Rust 测试：缺省、照用、写错各一条；现有 config 测试不改全过。
  - **Files**: `deploy-agent/src/config.rs`、`deploy-agent/src/watchdog.rs`（新，先放配置）、`deploy-agent/src/lib.rs`（`mod watchdog`）、`deploy-agent/src/server.rs`（起来时把没采用的值写进代理日志）
  - **Depends**: — · **Size**: S

- [x] **T202 — 判定的主干：数次数、交任务、等**
  - **Acceptance**:
    - 样本、动作、状态的类型照计划 2.1。
    - 只有启用的、状态是 `not_running` 的服务才数；连续 3 份样本才出 `Restart`；中间正常或者换了状态一次就清零。
    - `stopped`、停用、远端数据库、`health_failed`、`port_taken`、`db_disconnected`：不动手，回 `idle`。
    - 有任务在跑（不管是谁的）：`waiting`，不出 `Restart`；在跑的是守护自己交的：`restarting`。
    - `lock_busy()` 以后这一轮不算交过，下一份样本再试，不重新数 3 次。（实际叫 `not_submitted(svc, why)`：锁被占着、别的任务先进去了都走它。）
    - 开关关着：什么都不出，所有服务 `idle`。
    - 一轮最多出一个 `Restart`。只用传进来的时刻。
  - **Verify**: Rust 测试，每条一个用例（喂样本序列）。
  - **Files**: `deploy-agent/src/watchdog.rs`
  - **Depends**: T201 · **Size**: M

- [x] **T203 — 限流、退避、暂停和恢复（SC-4、Q5）**
  - **Acceptance**:
    - `finished` 成功：回 `idle`，下次再挂从头数；失败：进 `waiting`，退避到了直接再交（P4）。
    - 退避从上一次守护交的任务结束算：第 1 次 0 秒、第 2 次 30 秒、第 3 次 2 分钟（取配置）。
    - 10 分钟里（按提交时刻，P5）已经交了 3 次，第 4 次该交时出 `Pause`，状态 `paused`，之后不再交。
    - 三种恢复：看到它正常；`resume(svc)`；开关关了再开（清掉所有暂停）。
    - `view()` 给出每个服务的状态、原因、窗口里的次数、暂停原因、最近一次（时间、任务号、结果）。
  - **Verify**: Rust 测试：一个一起就退的服务按时间喂，交任务的时刻正好是 0、30 秒后、2 分钟后，第 4 次变暂停；三种恢复各一条。
  - **Files**: `deploy-agent/src/watchdog.rs`
  - **Depends**: T202 · **Size**: M

- [x] **T204 — 依赖和原来的进程号（SC-5、US-8、P6、P7）**
  - **Acceptance**:
    - 依赖表用 `state::dependencies`。
    - 数据库和后端都 `not_running`：先交数据库；数据库正常以前后端 `waiting`；数据库正常以后交后端。
    - 依赖是 `stopped`：这个服务 `blocked`，出一次 `Remind`；它或依赖的状态变了以后再遇到才再提醒。
    - 依赖停用或是远端库：算满足。依赖在起着、等着、检查不过：`waiting`。
    - `Restart` 带的进程号：守护上次看到它有进程时的号；没见过就不带。
  - **Verify**: Rust 测试，每条一个用例。
  - **Files**: `deploy-agent/src/watchdog.rs`
  - **Depends**: T203 · **Size**: M
  - T202–T204 都在 `observe()` 这一个函数里，合成一个提交。

- [x] **T205 — `watchdog.json` 的读写（Q7、P10、P11）**
  - **Acceptance**:
    - 存：开关（没点过就不写，用 `agent.toml` 的缺省）、暂停的服务（什么时候、为什么）、最近 20 条自动重启（时间、服务、原来的进程号、任务号、结果）。带版本号。计数不存。
    - 写：先写临时文件再换名。
    - 读：文件不在就全用缺省；坏了或读不了：返回「没有」加一句原因，调用方写日志，不报错。
    - 位置是 `<站点根>\run\gui\watchdog.json`，`site_paths` 加一项。
  - **Verify**: Rust 测试：存了再读一样；坏文件；文件不在。
  - **Files**: `deploy-agent/src/watchdog.rs`、`deploy-agent/src/config.rs`
  - **Depends**: T204 · **Size**: S

**检查点 A**: 规范第 11 节第一行列的每一种都有测试；现有测试不改全过；代理行为没变。

> 2026-11-22 过了：`cargo test -p deploy-agent` 全过（库 274 个另 1 个原就忽略、开发用的可执行文件 2 个、接口测试 80 个），现有测试一个没改。守护自己的测试 16 个、配置 1 个。`deploy-dash` 没动，只通过 `AgentConfig::new` / `load` 用代理，这次是加字段，没跑它的测试。

---

## 阶段 B — W2 接进代理

做法见计划 2.2。这一阶段做完，守护就在干活了：现有的任务列表和通知看得到它交的任务。

- [x] **T206 — 探锁和不带请求的审计（R1、P8）**
  - **Acceptance**:
    - `sys.rs` 加 `stack_lock_busy(root)`：不建文件、不共享地打开 `<站点根>\run\stack.lock`，马上关。文件不在是没占；共享冲突是占着；别的错误也算占着，把错误带回去给调用方写日志。
    - `Shared` 加 `audit_local(site, action, args, job_id, result)`：`from_ip` 是 `local`，`client` 是「守护」，别的照 `audit`（`server.rs:418`）。
    - 审计里没有令牌、口令、密码（SC-12）。
  - **Verify**: Rust 测试：探锁三种（测试自己独占打开那个文件、放开、文件不在）；`audit_local` 写出来的一条字段对。
  - **Files**: `deploy-agent/src/sys.rs`、`deploy-agent/src/server.rs`
  - **Depends**: — · **Size**: S
  - 实际另外动了 `config.rs`（`site_paths::stack_lock`）和 `watchdog.rs`：「守护」这个发起人和来源 `local` 两个常量放在 `watchdog.rs`（`BY`、`FROM`），不在 `jobs.rs`。

- [x] **T207 — 守护挂到站点上，交启动任务（SC-1、SC-3、P1–P3、P9）**
  - **Acceptance**:
    - `Site` 多一份守护；站点打开时按 T201 的配置建，按 T205 读回开关和暂停。
    - 泵的快照分支调判定；有动作就交给这个站点的执行任务，泵自己不等锁、不等盘。
    - 执行任务按计划 2.2：探锁 → 拿提交锁 → 再看一次有没有任务、再问一次判定还该不该交 → 用 `plan` 拼，`by`「守护」、`from` `local`、`note` 写原因 → `started()`。
    - 交上以后发一条提示通知、写一行代理日志、记一条 `watchdog.restart`（`accepted`，带任务号）。
    - 暂停：警告通知、代理日志、`watchdog.pause` 审计。被人停的依赖挡住：警告通知一次。
    - 站点收掉（泵停）时执行任务也停。
  - **Verify**: Rust 测试全过（现有的不改）；T209 的接口测试。
  - **Files**: `deploy-agent/src/server.rs`、`deploy-agent/src/jobs.rs`（「守护」这个发起人的常量）
  - **Depends**: T205、T206 · **Size**: L
  - 实际：`jobs.rs` 没动（常量在 T206 放进了 `watchdog.rs`）。「再问一次判定」是 `watchdog.rs` 新加的 `confirm(svc, still_gone)`：开关关了、或者拿到提交锁时最新的快照里它已经不算没了，就当这次没交，配了单元测试。桌面面板 `--selftest-via-agent` / `--selftest-fleet` 起的模拟代理要关掉守护（它们注入 rs-server 退出后要看它一直红着），放在 T209 里做。

- [x] **T208 — 任务结果回到守护；存盘（SC-12、Q7）**
  - **Acceptance**:
    - 守护交的任务结束时（任务结束的事件；超时这类不走事件的，每份快照按任务号到任务表里核一次），把结果交给 `finished()`。被拒、超时、丢了都算失败。
    - 再记一条 `watchdog.restart`（`ok` 或 `failed`，带任务号）。
    - 开关、暂停、最近记录变了就存盘；代理重启以后暂停照旧。
    - 代理重启以后不追以前的任务（计数本来就不接着算）。
  - **Verify**: Rust 测试全过；T209 的接口测试。
  - **Files**: `deploy-agent/src/server.rs`
  - **Depends**: T207 · **Size**: M
  - 实际：泵在每份快照、每个任务结束的事件之后给执行任务发一个 `Settle`，执行任务按任务号到任务表里核（`settle_watchdog`），结束了交给 `finished()`，再记一条 `watchdog.restart`（`ok` / `failed`，参数是服务和那句结果）。怎么算起好了在 `job_outcome`（做完、退出码 0 才算），配了单元测试。执行任务每做完一件、要存盘的东西变了就存（`save_watchdog`）；泵停的时候等执行任务存完最后一次才算停完。另外 `watchdog.rs` 的判定加了一条：守护上一个任务的结果没回来之前不交下一个（不然上一条记录会一直停在「在跑」），配了单元测试。

- [x] **T209 — 模拟后端的故障和守护的接口测试（P21、R19）**
  - **Acceptance**:
    - 模拟后端加：后端、数据库、前端各一个「退出」，一个「rs-server 起不来」。照 `RsServerExit` 的走法，故障名只加不改；桌面面板的故障枚举要跟着加就一起加。
    - 新文件 `deploy-agent/tests/watchdog_api.rs`，照 `http_api.rs` 的搭法；测试配置里把退避调到零点几秒、窗口调短。
    - 用例：
      - rs-server 退出：十几秒内出现 `by` 是「守护」的启动任务，结束后服务正常；通知一条、审计两条（SC-1、SC-12）。
      - 停掉的服务不被起：停止任务结束后观察一段，没有守护的任务（SC-2）。
      - 有任务在跑时注入退出：不交；那个任务结束后才交（SC-3）。
      - 测试自己独占打开 `stack.lock`：不交；放开以后交（SC-3）。
      - 数据库和后端都退出：先数据库后后端；数据库是停掉的：后端不起，提醒只有一条（SC-5）。
      - rs-server 起不来：守护的任务不超过 3 个，之后暂停、警告通知一条（SC-4）。
      - 守护的提交和人的提交同时到：只有一个任务（R19）。
      - 代理重启以后暂停还在。
  - **Verify**: Rust 测试，连跑三遍结果一样（带时间的测试最怕时好时坏）。
  - **Files**: `deploy-agent/src/mock.rs`、`deploy-dash-proto/src/common.rs`（故障名）、`deploy-agent/src/server.rs`（故障接线）、`deploy-agent/tests/watchdog_api.rs`（新）
  - **Depends**: T208 · **Size**: L
  - 实际：故障名是 `database_exit`、`backend_exit`、`frontend_exit`、`rs_server_start_fail`（暂定，阶段 C 列协议名时一并确认；2026-11-22 已定稿，没有改）；只有代理自带的模拟后端认，桌面面板的模拟数据没有这几个，`agent_adapter.rs` 收到就丢掉。「rs-server 起不来」：起它的那一步失败，任务以退出码 1 结束，切固定场景才恢复。接口测试 9 个用例（`stack.lock` 那个只在 Windows 上跑）；「代理重启以后暂停还在」是让第二个代理从「全停」起来、一键启动时 rs-server 起不来，看守护不起它（开头就正常的话暂停会被清掉，看不出来）。写测试时发现判定的一处毛病，改了 `watchdog.rs`：有任务在跑时先等它结束再看依赖（不然人重启数据库的那几秒里会误报「数据库停着，不自动重启 rs-server」），配了单元测试。桌面面板 `selftest.rs` 起的模拟代理把守护关掉（T207 里说的）。接口测试连跑三遍都过。

**检查点 B**: 接口测试过；本机起模拟代理，手动注入一次 rs-server 退出，现有的网页上看得到守护交的任务和通知；全部 Rust 测试过。

---

## 阶段 C — W3 协议和接口

做法见计划 2.3。名字先按规范附录 A。

- [x] **T210 — 协议类型和快照里的一节（SC-11）**
  - **Acceptance**:
    - `deploy-dash-proto/src/watchdog.rs`（新）：能力名、快照的 `WatchdogView`、接口的请求和应答、重启记录；状态和结果的枚举带 `Unknown`。
    - `StatusSnapshot` 加 `watchdog: Option<…>`，没有就不发。
    - 快照经 `Extras`、`assemble` 带出 `view()`。
    - 夹具：新快照；没有 `watchdog` 的老快照照样解；未知状态读成 `Unknown`。
  - **Verify**: Rust 测试（带 `-p,deploy-dash-proto`）。
  - **Files**: `deploy-dash-proto/src/watchdog.rs`（新）、`deploy-dash-proto/src/status.rs`、`deploy-dash-proto/src/lib.rs`、`deploy-dash-proto/tests/fixtures/`、`deploy-agent/src/state.rs`、`deploy-agent/src/server.rs`
  - **Depends**: T208 · **Size**: M
  - 实际：协议在新文件 `deploy-dash-proto/src/watchdog.rs`：能力名 `watchdog.v1`，守护的 `by`（「守护」）和 `from`（`local`）也挪到这里、代理改成引用；状态、结果两个枚举带 `Unknown`（新代理多出来的值读成它）；一次重启 `WatchdogRestart`、每个服务一项 `WatchdogService`、快照那一节 `WatchdogView`、三个接口共用的应答 `WatchdogResponse`（那一节加 `recent`）、两个请求体；路径常量 `paths::WATCHDOG`、`paths::WATCHDOG_RESUME`。每个服务的 `last` 和 `recent` 是同一个形状，所以比名单多 `service`、`pid` 两个字段。代理每次发快照都带上 `view()`；守护的任务结果核完马上再发一次，「上次自动重启」不用等下一轮采样。快照里「怀疑、等待」会晚一轮（守护在快照发出以后才看这一轮的样本），交任务、提醒、暂停时都马上再发，所以没动泵的顺序。夹具 `watchdog.json`（后端自动重启过一次、rs-server 暂停、前端怀疑），协议测试加 4 个（夹具往返、老快照没有这一节、未知取值、请求体），守护单测 1 个，接口测试第一个用例加快照一节的断言。

- [x] **T211 — 开关和恢复的接口（SC-6、Q5）**
  - **Acceptance**:
    - `/v1/info` 的能力里有 `watchdog.v1`，每个站点都有。
    - `GET /v1/watchdog`：快照那一节，加最近 20 条。
    - `PUT /v1/watchdog` `{"enabled": false}`：要令牌；存盘；记审计 `watchdog.set`；回和 GET 一样的内容。
    - `POST /v1/watchdog/resume` `{"service": "backend"}`：要令牌；服务名不认识回 400；没暂停回 200、什么都不改；记审计 `watchdog.resume`。
    - 带站点的写法 `/v1/sites/<名字>/watchdog…` 能用；方法不对回 405；免令牌只读模式下写的两个照现有规矩拒绝。
    - 接口测试补上：关掉以后注入故障，一段时间内没有守护的任务，服务照样是「进程不在」；开关在代理重启后照旧；暂停以后点恢复。
  - **Verify**: Rust 测试；接口检查（`webcheck.ps1` 加几行）。
  - **Files**: `deploy-agent/src/server.rs`、`deploy-agent/tests/watchdog_api.rs`、`tests/webcheck.ps1`
  - **Depends**: T210 · **Size**: M
  - 实际：三个处理函数在 `server.rs`，路由表、`allowed()` 各加两行；带站点的写法和 405 跟着同一张表走，没有另写。能力名排在 `refresh` 后面，默认站点和登记的站点都报。三个接口回的都是 `View::response()`：快照那一节加 `recent`（新的在前）。开关和恢复都是改完判定、记审计、存盘、重发快照才回，回的就是 GET 那份。以前只有执行任务那一处存 `watchdog.json`，现在接口也存，`Site` 加一把异步锁 `watchdog_save`，一次一个：后存的不会被先存的盖掉，接口回话时盘上已经是最新的。恢复：服务名不认识回 400、不记审计（`#[serde(other)]` 读出来的 `unknown` 也算不认识）；没暂停回 200，不存盘、不重发快照，审计结果写 `not_paused`。免令牌只读模式没改代码：两个写接口照现有规矩 401，`GET /v1/watchdog` 算只读查看照样放行。比清单多动了三个文件：`deploy-agent/src/watchdog.rs`（`View::response` 和它的单测断言）、`tests/http_api.rs`（免令牌那条用例加 3 行）、`tests/sites_api.rs`（登记的站点也报能力名；站点 A 关掉开关，默认站点不跟着变；免令牌模式下带站点的两个写接口也拒绝）。接口测试 `watchdog_api.rs` 加 3 个：关掉以后注入 `rs_server_exit`，8 秒内没有守护的任务、服务还是「进程不在」、四个服务都是 `idle`，回的和 GET 一样、回之前已存盘、审计一条；开关在代理重启后照旧，打开以后马上起回来；`max_restarts = 1` 暂停以后，对没暂停的后端点恢复 200 不变，坏请求 400、方法不对 405，用带站点的写法恢复 rs-server：窗口次数清零、盘上 `paused` 空了、审计两条（`not_paused`、`ok`），守护接着起、又暂停。代理测试全过（单元 281、接口 34 + 9 + 7 + 4 + 26 + 12），没有警告。`webcheck.ps1` 加 8 项，对着重新编译的模拟代理跑全过：39 项（原有 31 项没改）。

- [x] **T212 — `PROTOCOL.md` 加「服务守护」一节；先问：名字（Q9）**
  - **Acceptance**:
    - 一节写清：能力名、快照字段、三个接口、错误码、审计动作、守护交的任务长什么样、模拟故障名。端点一览、能力名各加一行。
    - **先问**：把这一批名字（加上阶段 F 的子命令和参数名）列给用户看一次，用户说改就改，验收以后定稿。（2026-11-22 已定稿，没有改。）
  - **Verify**: 对着代码核一遍。
  - **Files**: `deploy-dash-proto/PROTOCOL.md`
  - **Depends**: T211 · **Size**: S
  - 实际：新加 6.13 一节，写了能力名、怎么判（`[watchdog]` 五个键和缺省值）、快照字段（每个状态和结果的意思、`reason` 的样子、快照里「怀疑、等待」晚一轮）、三个接口的请求和应答、错误码、审计动作（含守护自己记的两种和各自的 `args`）、守护交的任务长什么样、三种通知。另外：开头的改动记录一行；端点一览三行；3.2 能力名；3.3 字段表 `watchdog` 一行；6.6 故障名加 4 个和一段说明；第 7 节审计动作；第 9 节出入表第 29 条。没有新错误码。名字 2026-11-22 在阶段 B 的汇报里一次列给用户看过（连阶段 F 的子命令 `install-boot-start`），用户选了「就用这些」；文档里写明规范验收以后定稿（2026-11-22 已定稿，没有改，见检查点 G）。核对：缺省值对 `WatchdogConfig::default`、键名对 `config.rs`；几句原话（「进程不在（连续第 n 次）」「X停着，不自动重启Y」「进程 N 不在了」「已起好」「退出码 n」、结果最多 200 字）对 `watchdog.rs`、`server.rs`；审计 `args` 和通知标题对 `server.rs`；故障名对 `mock.rs`；夹具 `watchdog.json` 是 `WatchdogResponse`。

**检查点 C**: 名字列过；老快照夹具过；全部 Rust 测试过。

---

## 阶段 D — W4 网页面板（任务级，开工前再细化）

做法见计划 2.4。

- [x] **T213 — 网页：开关、每个服务的一句、恢复（SC-7、SC-11）**
  - **Acceptance**:
    - 有 `watchdog.v1` 才出，老代理不出。
    - 服务区标题旁的开关；没令牌、只读、连不上时置灰并提示原因；点了走 `PUT`。
    - `watchdogLine` 写成纯函数：关、暂停、被挡住、最近一次自动重启几种文案。
    - 服务菜单在暂停时多「恢复自动重启」，走 `POST …/resume`。
  - **Verify**: 拼装；网页单测（加：开关出不出、各种文案、恢复项出不出）。
  - **Files**: `web/build/c2-status.js`、`web/build/c3-actions.js`、`web/build/b-body.html`、`tests/web-unit.js`
  - **Depends**: T211 · **Size**: M
  - 实际：`c2-status.js` 加 `hasWatchdogCap`、`watchdogToggleView`（纯函数：出不出、开没开、置灰的原因——要令牌、拿不到状态、正在读取、状态里没有守护一节、没有令牌只能看）、`renderWatchdogToggle`、`watchdogLine`（纯函数，句子短、长短稳定，细节都在提示里：开关关着且进程不在写「自动重启关着」；暂停写「自动重启已暂停」标黄，提示里写原因、怎么恢复和最近一次；依赖停着写代理给的原因去掉末尾的服务名（「数据库停着，不自动重启」）标黄；怀疑、等待、正在起写「自动重启：确认中／等待中／正在起」，代理给的原因在提示里；其余有最近一次就写「10:12 自动重启：已起好」，没起来且服务还没好才标黄（后来手动起好了就只是历史，不标黄），提示里有完整时刻、进程号、任务号和代理的原话）、`watchdogLineHtml`。这一句放在服务表状态格下面；`renderServices`、`renderEmpty` 画开关；`openSvcMenu` 在开关开着、这个服务暂停时多「恢复自动重启」（恢复不是任务，有任务在跑也能点；没令牌、拿不到状态置灰）。`c3-actions.js` 加 `toggleWatchdog`（`PUT /v1/watchdog`）、`resumeWatchdog`（`POST /v1/watchdog/resume`），401 交给填令牌的框。另改：`i-init.js` 菜单分发、`a-head.html` 这一句的样式（`width:0;min-width:100%` 不参与列宽，句子变了状态列不跳；一行写不下省略）、`deploy-agent/src/dashboard.html`（拼装结果）。网页单测加 50 条（开关 10、一句 22、菜单 8、页面标记 4、开关和恢复发的请求 6），全部 1017 条通过；`build.js --check` 一致。走查截图时发现原来的长句（「03:02 自动重启（任务 #8）：已起好」「自动重启已暂停：原因」）把状态列撑宽、右边几列跟着跳，改成了上面的短句。

- [x] **T214 — 走查场景；先问：截图**
  - **Acceptance**:
    - 走查场景（模拟环境）：注入 rs-server 退出，看到通知和守护的任务，卡片恢复正常；关掉开关再注入，卡片一直红；连续注入到暂停，点恢复。
    - **先问**：截几张图（开关、暂停的一行、恢复菜单）给用户看，按意见改字和样子。
  - **Verify**: 走查过。
  - **Files**: `tests/walk-watchdog.json`（新）或 `tests/walk.json`
  - **Depends**: T213 · **Size**: S
  - 实际：`tests/walk-watchdog.json`（新，40 步）。开关开着注入 rs-server 退出，守护交的启动任务（`by` 守护、写了「进程 N 不在了」）6–7 秒把它起回来，通知「自动重启rs-server」带任务号，那一句「HH:MM 自动重启：已起好」；关掉开关再注入，15 秒后还是红的、写「自动重启关着」；再打开就起回来；注入「起不来」后按缺省退避重试，159 秒暂停，发「rs-server暂停自动重启」警告，那一句「自动重启已暂停」标黄；菜单里「恢复自动重启」点了就恢复、有提示。两处实测这一句不改状态列宽。全部 15 项通过，截图 wd1–wd5（`target/test-run/shots-wd`）。代理要用 `deploy-agent-dev --mock`：`deploy-dash-agent --mock` 走桌面面板的模拟数据，不认 `rs_server_start_fail`。另改：`tests/web-walk.js` 的 `shot` 支持 `sels`（只截这些元素合起来的一块；块在可视区里不开 `captureBeyondViewport`，免得 resize 把菜单关了）；`tests/walk-plantui.json` 注入 rs-server 退出前关掉自动重启、收尾再打开（6 项全过）。看图时改了 T213 的两处样子：那一句改短、不撑宽列（bbe39a839）；最近一次没起来但服务后来好了就不标黄（60533ad71）。截图交给用户（给的是文件路径），用户按推荐定稿：状态下面用短句，细节在悬停提示里；没有其它改字或改样子的意见。

**检查点 D**: 用户看过截图；网页单测、走查过。

---

## 阶段 E — W5 桌面面板（任务级，开工前再细化）

- [x] **T215 — 桌面面板：开关、一句、恢复（SC-7）**
  - **Acceptance**:
    - `data/remote.rs` 读能力名和快照的 `watchdog`；`model.rs` 放进模型；`app.rs` 服务表里出同样的一句、开关、「恢复」。
    - 直连模式不出；连老代理不出。文案和网页一样。
  - **Verify**: Rust 测试（`remote.rs` 解析的单测）；对着模拟代理手看一次。
  - **Files**: `deploy-dash/src/data/remote.rs`、`deploy-dash/src/model.rs`、`deploy-dash/src/app.rs`
  - **Depends**: T211 · **Size**: M
  - 实际：`model.rs` 加 `Watchdog`、`SvcWatch`、`WatchRestart` 等类型和纯函数 `watch_line`，文案照网页 `watchdogLine`：开关关着且进程不在写「自动重启关着」；暂停写「自动重启已暂停」标黄；依赖停着写代理给的原因到「不自动重启」为止，标黄；怀疑、等待、正在起写「自动重启：确认中／等待中／正在起」；其余有最近一次就写「HH:MM 自动重启：已起好」，没起来且服务还没好才标黄；原因、怎么恢复、完整时刻、进程号、任务号和代理的原话都在悬停提示里。`StackSnapshot.watchdog` 只在代理报了 `watchdog.v1` 时给（`remote.rs` 按能力名过滤），直连、模拟数据、老代理都是 `None`，开关、那一句、恢复项都不出。`data/mod.rs` 加 `Command::SetWatchdog`、`ResumeWatchdog`，`remote.rs` 走 `PUT /v1/watchdog`、`POST /v1/watchdog/resume`；没做成的提示和网页 `actErrText` 一样（「打开自动重启没做成：…」），恢复成功提示「rs-server 恢复自动重启了：进程不在时接着替它起」。`ui/services.rs`：开关放在服务表表头右端（桌面没有服务区标题），拿不到状态时置灰；那一句在状态格下面，一行写不下省略；行 ⋮ 菜单在开关开着、这个服务暂停时多「恢复自动重启」，拿不到状态置灰。Rust 测试加 6 条（`watch_line` 4 条；`remote.rs` 2 条：没报能力名的代理不给守护、快照解析，开关和恢复发的请求和提示），全部通过（199 + 175）。带界面的 exe 重编回 `target/debug/deploy-dash.exe`。对着 `deploy-agent-dev --mock` 手看：悬停开关有说明；在面板上点关，代理随即关，注入 rs-server 退出后一直红、写「自动重启关着」，再点开约 2 秒起回来；注入「起不来」后约 2 分钟暂停，那一句标黄，菜单里点「恢复自动重启」有成功提示、代理解除暂停。手看时发现那一句的悬停提示不限宽，一百多字一整行冲出窗口，改成限宽 520 折行（0d65f7c37）。截图 d1–d10（`plant-ui/.agent-tmp/shots-045-t215`）。

**检查点 E**: 手看过；Rust 测试过；带界面的 exe 重编回去了。

---

## 阶段 F — W6 代理自己：锁、安静退出、开机自启（和 A–E 互不依赖）

做法见计划 2.6。

- [x] **T216 — 单实例锁跨会话（SC-10、R5、P12）**
  - **Acceptance**:
    - 按根给出两个名字：`Global\AiosDeployDashAgent-…` 和原来的 `Local\…`。
    - 一次拿两把，先 Global 后 Local；拿不全就都放；错误 5 算已占。建 Global 时出别的错：写一行日志，只用 Local，照常起。
    - 调用点都改：`lib.rs:113`、`server.rs:340`、`:665–671`，`takeover.rs:39`、`:53`，桌面面板 `main.rs:947`。
    - `sys.rs` 的测试改成新名字；加：同一个根拿两次，第二次拿不到；只占着 Local（模拟老代理）时也拿不到。
    - 文档 `PROTOCOL.md:605`、`docs/INSTALL-remote.zh.md:165` 跟着改。
  - **Verify**: Rust 测试；升级端到端测试（`tests/upgrade-e2e.ps1`）照跑。
  - **Files**: `deploy-agent/src/sys.rs`、`deploy-agent/src/lib.rs`、`deploy-agent/src/server.rs`、`deploy-agent/src/takeover.rs`、`deploy-dash/src/main.rs`、`deploy-dash-proto/PROTOCOL.md`、`docs/INSTALL-remote.zh.md`
  - **Depends**: — · **Size**: M
  - 实际：`sys.rs` 的 `instance_mutex_names` 按根给出 `InstanceNames { global, local }`（同一个 SHA-256 前 16 位）；`acquire_single_instance` 先 Global 后 Local，Local 不成时已经拿到的 Global 跟着 guard 一起放；183、5 都算已占（纯函数 `classify`）；建 Global 出别的错时只拿 Local，原因放在 `InstanceGuard::note`，代理起来时（`server.rs:838`）和补拿到锁时（`:722`）写一行警告进代理日志，面板直连写面板日志。调用点实际在 `lib.rs:117`、`:121`，`server.rs:355`、`:708–724`，`takeover.rs:39`、`:43`、`:53`，`main.rs:947`；文档 `PROTOCOL.md:651`（上面写的 :605 已经挤到这里）、`INSTALL-remote.zh.md:165`。`sys.rs` 改名 2 个测试、新加 4 个：只占着 Local（模拟老代理）时拿不到，而且失败后 Global 已经放了；别的会话占着 Global 时拿不到；错误 5 算已占；Global 名字建不了时退回 Local 并带 note。takeover 的测试改用 `InstanceNames::for_test`。代理 379 个测试、面板 199 + 175 个全过；升级端到端测试 `-Scene suite` 6 个场景全过。另做了一次新老代理互认（R5；脚本 `plant-ui/.agent-tmp/lock-xver.ps1`，沙盒 `target/test-run/lock-xver`）：拿 11-19 编的老代理（只认 Local）和新编的在同一个根上轮流起，先老后新、先新后老、新新三种，后起的都退出码 2，日志里没有退回只用 Local 的那一行。跨会话（会话 0 和登录会话）、提权和不提权互认要真机验（T225 的 SC-10、R16）。

- [x] **T217 — 已在跑时安静退出（R11、P13）**
  - **Acceptance**:
    - 新参数（暂名 `--quiet-if-running`，2026-11-22 定稿没改）：带上时，已经有代理在跑就退出码 0、不写日志、不打印。
    - 不带时照旧：退出码 2、原来的提示。
    - 三个入口都认，`--help` 里有。
  - **Verify**: Rust 测试（`run_inner` 这一层）。
  - **Files**: `deploy-agent/src/lib.rs`、`deploy-dash/src/headless_agent.rs`、`deploy-dash/src/main.rs`、`deploy-agent/src/bin/deploy-agent-dev.rs`
  - **Depends**: T216 · **Size**: S
  - 实际：`AgentConfig.quiet_if_running`（`config.rs:42`，缺省 false）。`lib.rs` 把拿单实例互斥量那一步拆成 `acquire_instance`（`:108`，规矩不变：带 `--takeover` 或有交接单时最多等 15 秒），`run_inner` 碰到已经在跑且带参数时返回 `Ok(())`（`:141`）。只在 `run_inner` 认参数不够：独立代理和面板 exe 的 `--agent` 都是先往 `agent-worker.log` 写一行「代理启动」再拿锁，所以这两个入口带参数且不是接管时，在清旧 exe、开日志之前先 `acquire_instance`（`headless_agent.rs:328`、`main.rs:541`）：已经在跑就退 0，拿到了以 `TakeoverGuard::Held` 交给 `run_agent_with_factory`；`deploy-agent-dev` 前面不写东西，设 `cfg.quiet_if_running` 靠 `run_inner`（`:189`）。三个入口都认，`--help` 里有，和子命令一起给时报错。自更新拼新代理的参数时不带它（`upgrade_http.rs:1436`），免得换回不认它的老版本时起不来。测试：`run_inner` 这一层 3 个（不带参数是 `AlreadyRunning`；带参数返回 Ok 且根下什么都没留；`acquire_instance` 只给一次、不要单实例时不拿），三个入口的参数测试各 1 个，`build_takeover_args` 1 个；代理 384、面板 200 + 176 个全过。拿编好的 exe 实测（`plant-ui/.agent-tmp/quiet-check.ps1`，沙盒 `target/test-run/quiet-check`）：先起的代理带参数照常起；三个入口带参数再起都是退出码 0、没有输出，`agent-worker.log` 里「代理启动」还是 1 行；不带参数退出码 2、原来那句。安装说明里写这个参数留给 T223。

- [x] **T218 — 面板拉起的代理退出码 2 时接着等（R7、P14）**
  - **Acceptance**:
    - `ensure_local_agent_with`：拉起的代理退出码是 2 时不马上报错，接着 ping 到期限；期间通了就用；到期限还不通，报现在那句。
    - 别的退出码照旧马上报。
  - **Verify**: Rust 测试：用传进去的 `spawn` 造一个马上退出码 2、过一会儿才有人应答 ping 的场景，再造一个一直没人应答的。
  - **Files**: `deploy-dash/src/data/remote.rs`
  - **Depends**: — · **Size**: S
  - 实际：`ensure_local_agent_with`（`remote.rs:418`）每轮先 ping、再看拉起的那个退没退：退出码 2 不报错，接着 ping 到期限；期间通了就用，拉起的那个已经退了时 `started` 是 false（应答的是这个根上原来那个代理，`main.rs` 那行日志不写「刚拉起」）；到期限还不通，报原来那句（「代理一起来就退了（退出码 2：这个根上已经有一个代理在跑，可它没在这个端口应答…）」）。别的退出码照旧马上报。测试 3 个（Windows 上用 `cmd /C exit N` 当拉起的代理）：退出码 2、0.8 秒后才有人应答 → 用上它且 `started` 是 false；退出码 2、一直没人应答 → 等满期限才报那句；退出码 1 → 马上报。假代理加 `start_at`，听在事先挑好、写进 agent.toml 的端口上。头一版 ping 通就跳出、没看拉起的那个，`started` 报成 true，测试抓到后改成每轮都看。面板 203 + 179 个测试全过，带界面的 exe 重编（04:19）。

- [x] **T219 — 任务 XML（P15–P17）**
  - **Acceptance**:
    - 一个纯函数生成 1.2 版任务 XML：开机型（开机触发、每 5 分钟、不限时长；S4U 或 Password），登录型（登录触发、每 5 分钟；交互令牌）。共同：不提权、已在跑就不再起、不限运行时长、用电池也照跑、错过了补跑、优先级 4。
    - 动作的拼法和 `agent_args` 一致，后面加 T217 的参数。
    - 用户名、路径里的 `&`、`<`、`"` 等都转义。XML 里没有密码。
  - **Verify**: Rust 测试：四种组合各一条；转义；没有密码。
  - **Files**: `deploy-agent/src/install.rs`
  - **Depends**: T217 · **Size**: M
  - 实际：`install.rs:303` `TaskKind`（`Boot { store_password }`、`Logon`）、`:312` `task_args`（`agent_args` 加 `--quiet-if-running`）、`:321` `task_xml(kind, user, exe, args, workdir)`、`:909` `xml_escape`。XML 用 1.2 版、声明 UTF-16，元素顺序照任务计划程序导出的样子；账户名由调用方传进来（T221 在提权前取）。「四种组合」只有三种有意义：计划 2.6 里登录型只用交互令牌，「登录型又存密码」没有用处，类型上写不出来。测试 3 个：三种各自的触发器、登录方式和共同设置；账户名、路径、参数里的 `&`、`'`、`<`、`"` 都转义，没有 `<Password>`；Windows 上把三份 XML 交给任务计划程序自己的解析器（`Schedule.Service` 的 `NewTask(0).XmlText`，只解析、不注册）读一遍，读回的触发器类型、每 5 分钟、不写时长、登录方式、不提权、IgnoreNew、电池、补跑、PT0S、优先级 4、命令和参数都和原文一样。顺带发现：无界面代理 `deploy-dash-agent.exe` 不认 `--agent`，它自己装的登录自启一起就退；改成认（不做什么），单独提交 07dc3aa67。代理库 387 个、面板 203 + 180 个测试全过。之后补了注册触发器（73c242760）：开机、登录触发器上的「每 5 分钟」要到下次开机、登录才开始算，装好到那时之间没人看着；加一个注册时触发、同样每 5 分钟的触发器，装好就起一次，这一次也就是 T221 的试跑。任务计划程序读回的触发器是「8 或 9 PT5M、7 PT5M」。

- [x] **T220 — `install-boot-start`：预览和三个入口（R4、P20）**
  - **Acceptance**:
    - 不带 `--apply`：只打印要做的事和要跑的脚本（照 `open-firewall`），什么都不改；`nothing_runs_without_apply` 把它加进去。
    - 打印里写清：要管理员确认一次；不存密码时要「作为批处理作业登录」的权限；工程在网络上时用 `--store-password`；会换掉登录自启。
    - 路径检查：安装根、`stack.toml` 里的路径有 `\\` 开头或在映射的网络盘上，提示。
    - 三个入口都接上，`--help` 里有。
  - **Verify**: Rust 测试（预览文本、路径检查）。
  - **Files**: `deploy-agent/src/install.rs`、`deploy-agent/src/bin/deploy-agent-dev.rs`、`deploy-dash/src/headless_agent.rs`、`deploy-dash/src/main.rs`
  - **Depends**: T219 · **Size**: M
  - 实际：`install.rs` 在 `task_xml` 后面加「开机自启」一节。`boot_path_warnings`（`:453`）看安装根和 `stack.toml` 里所有字符串：`\\`、`//`、`\\?\UNC\`，还有 `canonical_root` 去掉前缀后剩下的 `UNC\`，算网络共享；`\\?\D:` 算本地；`X:` 开头的问 `sys::is_network_drive`（`GetDriveTypeW`）是不是映射的网络盘；`stack.toml` 读不懂就只看安装根。只提醒、不拦：网络共享建议 `--store-password`；映射盘的盘符开机时就没有，存密码也没用，提示改写成 `\\服务器\共享\…`。`boot_start_script`（`:474`）在提权的 Windows PowerShell 里跑：同名 `Register-ScheduledTask -Xml` 换掉登录型；删启动文件夹里的快捷方式；等注册时起的那一次跑完，读 `LastTaskResult`。2.5 秒还没起就自己 `Start-ScheduledTask`，至少等 4 秒、最多 10 秒。这个任务起的代理还在跑时不试：IgnoreNew 下试也试不到新装的。`--store-password` 时弹 `Get-Credential`，密码只在那个进程里交给 `Register-ScheduledTask`。`install_boot_start_preview`（`:566`）打印要做的事、脚本、注意事项和路径提示。`install_boot_start`（`:640`）在提权前取账户名和启动文件夹的快捷方式：账户名用 `sys::current_user`（`GetUserNameExW`，拿不到退到 USERDOMAIN\USERNAME），快捷方式按 `%APPDATA%` 推。`--apply` 这一步先返回 `Outcome::Manual`，把脚本交给人在管理员窗口里跑；T221 接上提权执行。三个入口加 `install-boot-start` 和 `--store-password`（只给它，别处给了报错），`--help` 里有。测试：脚本内容；预览文字（两种账户方式、有无路径提示）；路径检查；用 Windows PowerShell 5.1 的 `Parser::ParseInput` 解析生成的两份脚本，没有语法错（先确认过它对残缺的脚本会报错）；`nothing_runs_without_apply` 把它加进去；三个入口的参数测试各 1 个。代理 393 个（解析测试是后加的，单独跑过）、面板 204 + 181 个测试全过。带界面的 exe 重编（04:38），用它实际打了一遍预览（临时根，不带 `--apply`）。提交 aff7ef3f9。

- [x] **T221 — `install-boot-start --apply`：提权、试跑、清快捷方式（R13、P17–P19）**
  - **Acceptance**:
    - 提权跑：用户名在提权前记下；脚本经 `-EncodedCommand`；结果写临时文件读回。用户在提权框点了「否」：说清楚、退出码非 0。
    - `--store-password`：提权脚本里弹 `Get-Credential`，密码不进参数、文件、日志。
    - 注册（同名，换掉登录型）、删启动文件夹的快捷方式、试跑一次读 `LastTaskResult`，把结果和下一步说清楚。
    - 拼出来的脚本有单元测试（只拼不跑）。
  - **Verify**: Rust 测试。真机上跑放到 T225。
  - **Files**: `deploy-agent/src/install.rs`
  - **Depends**: T220 · **Size**: M
  - 实际：注册、删快捷方式、试跑那段脚本在 T220 就拼好了（`boot_start_script`）；这里接上提权执行。`elevated_launcher`（`install.rs:546`）在普通的 Windows PowerShell 里用 `Process.Start`（`Verb = 'runas'`）起提权的 Windows PowerShell，`elevated_body`（`:526`）经 `-EncodedCommand` 交过去。不用 `Start-Process`：它把系统错误码丢了，分不出 UAC 里选了「否」（1223）和别的失败（开防火墙那条路把任何失败都当 1223）。提权那边把输出和报错一行一行收起来，跑完写临时文件（UTF-8），`execute_install_boot_start`（`:765`）读回、删掉。提权的窗口不藏，先说一句在做什么：存密码时的凭据框要有个看得见的主人。结论在 `boot_start_outcome`（`:589`，纯函数）：UAC 选「否」时说清楚「什么都没改」，退出码 1。没装上（比如凭据框点了取消）时把脚本交给人在管理员窗口里跑。装上了就按 `explain_trial`（`:570`）说试跑结果：0、267009、已有实例在跑（0x8004131F）算成了；0x80070569 缺「作为批处理作业登录」、0x8007052E 密码不对、0x80070005 拒绝访问、0x80070002/3 找不到、退出码 1，各有各的下一步，退出码 1。`Outcome` 加了 `Failed`：做了、结果不对，再跑同一段命令没用。`--apply` 时先把路径检查的提示打出来。`svc_upgrade::encode_base64` 改成 `pub(crate)` 拿来用。编码后的命令行约 1.2 万字符，实测过系统的启动接口（ShellExecuteEx，用 `Verb Open` 代替 `runas`，不弹 UAC）接得住 1.6 万字符。测试：启动脚本（runas、1223、等它跑完、长安装根时命令行仍小于 3 万字符）；解出来的 `-EncodedCommand` 正是包好的那层；试跑结果的说法；各种退出码和写回内容对应的结论；Windows PowerShell 5.1 解析四份脚本，没有语法错；不提权实跑包好的那层，输出和报错写回、退出码对。代理库 301 个测试全过。真弹 UAC 的那一步留给 T225。提交 44c8c9178。

- [x] **T222 — 登录自启加每 5 分钟；卸载两种都去掉（Q4）**
  - **Acceptance**:
    - `install-autostart` 改用登录型 XML（每 5 分钟、优先级 4），还是不要管理员。建不了计划任务时照旧退到启动文件夹的快捷方式，打印里说明这时没有每 5 分钟检查。
    - `uninstall-autostart`：先照常删；遇到拒绝访问（开机型是提权建的）就提权再删；快捷方式照旧删。
    - 现有测试 `autostart_is_current_user_at_logon_without_elevation` 跟着改，意思不变。
  - **Verify**: Rust 测试。
  - **Files**: `deploy-agent/src/install.rs`
  - **Depends**: T219 · **Size**: S
  - 实际：`autostart_script(xml)`（`install.rs:238`）按 `task_xml` 的登录型 `Register-ScheduledTask -Xml`，不提权；账户名和开机自启一样在 Rust 这边取（`sys::current_user`）。注册前经任务计划的 COM 接口看一眼同名任务：是开机型（触发器类型 8）、或者有却读不了（0x80070005，提权建的），就不动它，以 `BOOT_TASK_IN_THE_WAY`（`:231`）退出，让人先卸掉再装——不退到快捷方式，那就有两份自启。别的失败照旧退到启动文件夹的快捷方式，`shortcut_fallback`（`:808`）在打印里说明只在登录时起一次、没有每 5 分钟的检查；哪些算「建不了」在 `autostart_result`（`:799`）。快捷方式的参数不变（不带 `--quiet-if-running`）。`uninstall-autostart` 也改经 COM 删（`uninstall_script_for`，`:300`），「拒绝访问」和「不存在」（0x80070002）按错误码分，不看提示文字（`Unregister-ScheduledTask` 对读不了的任务只会说「找不到」）。拒绝访问时快捷方式照删，以 `TASK_NEEDS_ELEVATION`（`:292`）退出，`execute_uninstall_autostart`（`:826`）再提权跑 `unregister_task_script`（`:334`）；结论在 `elevated_uninstall_outcome`（`:854`，纯函数），UAC 选「否」时说清楚任务还在、把删它的那段交给人。提权那一层抽成 `run_elevated`（`:907`），和开机自启共用，`elevated_body` / `elevated_launcher` 多一个「在做什么」。测试：`autostart_is_current_user_at_logon_without_elevation` 跟着改，意思不变（当前账户、登录时、不提权、只起一个）；脚本解析改成写临时文件再 `ParseFile`（放在一条命令行里放不下了），Windows PowerShell 5.1 解析 7 份脚本；什么时候退到快捷方式、提权卸载各种退出码对应的结论；实跑卸载脚本删一个不存在的任务，按 0x80070002 认出来。另在 5.1 里只读地确认过：COM 报的「不存在」到 PowerShell 里是 `FileNotFoundException`、HResult 仍是 0x80070002。拒绝访问那条路本机不好安全地实跑（要么删别人的任务，要么改本机的计划任务），留到 T225。`install::` 的 24 个测试全过。提交 208a17fa4。

**检查点 F**: Rust 测试全过；升级端到端测试过。在哪台机器上装、本机改不改计划任务、什么时候重启，**先问**。

---

## 阶段 G — W7 文档和真机验收

- [x] **T223 — 文档**
  - **Acceptance**:
    - 安装说明：2.6（登录自启）改写；加「开机自启」一小节（两种账户方式怎么选、要管理员、批处理权限、网络路径、不要在任务计划程序里点结束、先升级代理再装、会话 0 里的服务怎么停）；第 5 节日志位置加上守护的记录在哪（`watchdog.json`、代理日志、审计）。
    - 设计文档第 6、10、17 节；第 17 节记一句：开机自启做的是代理，不是面板窗口。
    - `docs/UPGRADE-PLAN.md:158` 那个缺口标掉。
  - **Verify**: 对着代码核一遍。
  - **Files**: `docs/INSTALL-remote.zh.md`、`docs/DASHBOARD-DESIGN.md`、`docs/UPGRADE-PLAN.md`
  - **Depends**: T212、T222 · **Size**: S
  - 实际：安装说明 2.6 改写成登录自启（每 5 分钟、优先级正常、`--quiet-if-running`、建不了时退到快捷方式、遇到开机型不动、回滚老版要重装）；新加 2.7 开机自启（UAC、先升级代理、不存密码和 `--store-password` 对照表、批处理权限怎么开、映射盘和网络共享、试跑结果码和命令退出码、会话 0 里怎么停服务、要开窗口的站点改用登录自启、不要点「结束」、卸载提权），原来的 2.7 改成 2.8（别处没有引用这个编号）；第 5 节加 `watchdog.json`（最近 20 次）、`agent.log`、审计 `watchdog.restart` / `pause` / `set` / `resume`、任务发起者「守护」，`[watchdog]` 指到 `PROTOCOL.md` 6.13；6.1 加第 7、8 条，6.2 卸载先删自启再停代理；附录 A 更新命令表、加 `install-boot-start` 一行，补一句无界面代理也能跑这几个子命令。设计文档：头部记一行；6.1 加「自动重启开关」「恢复自动重启」两行；新 6.4 服务守护、10.3 每个服务那一句（文案对过 `c2-status.js` 的 `watchdogLine`）；第 17 节「不做」里的开机自启注明指面板窗口，代理那条加开机自启、加服务守护一条。`UPGRADE-PLAN.md:158` 划掉、写明已补，重启后不登录就起的真机验收留到 T225（验完回来改这句）。对着代码核过：命令和参数（`install.rs`、`headless_agent.rs`）、任务计划的设置（`task_xml`）、试跑结果码（`explain_trial`）、退出码（`print_or_apply`）、审计动作名和接口（`server.rs:1132`–`1276`）、`[watchdog]` 缺省值和采样间隔（`config.rs:204`）。提交 09cafe83f。

- [x] **T224 — 守护的真机验收（本机沙盒安装，Q10）**
  - **Acceptance**:
    - 在本机的沙盒安装上起真服务，不碰在用的站点。
    - 任务管理器结束后端：自动起回来（SC-1）。结束数据库和后端：顺序对（SC-5）。面板停止后端：一直停着；命令行 `stack down` 时不误起（SC-2）。命令行占着锁时不动（SC-3）。
    - 10 分钟里手动结束同一个服务 4 次：前 3 次起回来，第 4 次暂停；点恢复以后又管（SC-4）。
    - 审计、通知、任务列表、代理日志对得上，里面没有令牌和口令（SC-12）。
    - 写验收记录。
  - **Verify**: 验收记录。
  - **Files**: `specs/045-deploy-dash-service-watchdog/acceptance/watchdog-report.md`（新）
  - **Depends**: T214、T215 · **Size**: M
  - 实际：在和仓库并排的沙盒安装上验（release 包 plant3d-web-offline-v0.2.11-backend-v0.1.50，代理是 `5ea6d999c` 编的 release 无界面代理，127.0.0.1:18690；8600 上在用的没碰）。SC-1、SC-2（面板停后端、全部停止、命令行 `stack down`）、SC-3（命令行真跑 `stack up`、照 `stack.ps1` 的写法占锁两种）、SC-4（退避马上 / 30 秒 / 2 分钟，第 4 次暂停，点恢复又管）、SC-5（先起数据库；数据库是人停的就不起后端、只提醒一次）、SC-6（开关和暂停在代理重启后保持）、SC-12（审计、任务表、`recent`、代理日志、通知对得上，没有令牌和口令）全过：核对 116 条、112 条相符，4 条 FAIL 和两次没开始就停的都是验收脚本的错，当场写了说明并重做。从结束进程到守护交任务：rs-server 4.3 秒，后端 11.1 秒、数据库 10.6 秒（这两个不在时快照约 4 秒一份）。记下一处早就有的不一致：快照的 `lock` 不显示命令行占的锁，`PROTOCOL.md:198` 写的是会显示（守护自己探锁，不受影响，没改）。没验：单服务升级、手动启动解除暂停、任务失败、SC-7 的显示、登记的站点、远端数据库。记录在 `acceptance/watchdog-report.md`、`watchdog-checks.txt`，提交 96f4bad1d。

- [ ] **T225 — 开机自启的真机验收；先问：哪台机器、什么时候重启**
  - **Acceptance**:
    - 装开机型（缺省不存密码；那台机器的工程在网络上就存密码），试跑结果是 0。
    - 重启、不登录：5 分钟内从另一台机器能打开网页，关机前在跑的服务都起来了、关机前停掉的没起（SC-9）。
    - 登录后打开桌面面板，连上的是同一个代理，整台机器这个根的代理只有一个；再手工起一次代理，退出码 2（SC-10）。
    - 结束代理进程：5 分钟内回来；登录型也验一次（SC-8）。
    - 服务进程的优先级是「正常」（P16）。跑一次生成任务（R12）。在任务计划程序里对任务点一次「结束」，看服务是否一起没了、5 分钟内是否都回来（R14）。从登录后的命令行窗口停开机时起的服务，看 Ctrl+C 送不送得到（R6）。提权和不提权各起一次代理，都认得出对方（R16）。
    - 卸载：任务、快捷方式都没了。
    - 写进验收记录；没验到的（比如没有 2012 R2，R18）写明。
  - **Verify**: 验收记录。
  - **Files**: `specs/045-deploy-dash-service-watchdog/acceptance/boot-start-report.md`（新）
  - **Depends**: T221、T222、T224 · **Size**: M
  - 实际（本机、不重启的部分，2026-11-22）：在 T224 那套沙盒上用产品自己的命令装、验、卸（127.0.0.1:18690，8600 上在用的没碰）。登录型全过。开机型一装上就查出代码问题：会话 0 里 `Local\` 就是全局名字空间，单实例锁的 Global、Local 是同一个对象，代理拿到 Global 后再建 Local 回 183，当成已经有一个在跑，带 `--quiet-if-running` 就安静退出——开机自启从来没把代理起来过，装的时候试跑却报成了。修在 `sys.rs`（会话 0 里拿到 Global 就不再建 Local），提交 daeb9b1de。换上修好的代理后：任务定义对（S4U、不提权）；代理和服务在会话 0、当前账户、优先级正常（P16）；SC-8 两种都在 5 分钟内回来（登录型 278.2 秒、开机型 254.9 秒）；登录会话里手工再起退出码 2（SC-10 的后一半）；R16 两个方向都是退出码 2；R14 点「结束」只结束代理、服务不受影响，普通账户就能点；R6 普通窗口 `stack down` 一个都停不了（读不到程序路径），管理员窗口能停但数据库是强停；卸载时自己提权删了任务。核对 64 条，61 条相符，3 条 FAIL 是一处脚本的错（重做过）、上面那个代码问题、R6 的实际情况。安装说明 2.7、6.1、6.2 按实测改了（9b8a1d5c0；停代理改成点「结束」，和计划 R14 写的「不要点结束」相反）。没验：重启不登录就起（SC-9）、登录后打开桌面面板（SC-10 的前一半）、会话 0 里跑生成任务（R12）——留到重启验收，那时重装开机型；存密码、缺批处理权限、映射盘；UAC 里点「否」（这台机器管理员提权不提示）；2012 R2（R18）。记录在 `acceptance/boot-start-report.md`、`boot-start-checks.txt`，提交 62fa095e0。重启验收做完再打勾。
  - 实际（重启验收，重启前那一段，2026-11-22 08:51–08:58）：同一套沙盒，代理还是 `daeb9b1de` 编的那一份；沙盒 `agent.toml` 的 `listen` 先改成 18690（同机的面板和「开始」按它找代理）。重装开机型，试跑结果 267009，任务起的代理在会话 0，经它一键启动四个服务。R12 通过：会话 0 里初始化库 7352，15 秒、退出码 0、48 个模型件，没有要开窗口的地方；第一次挑的 6003 库文件不在本项目目录里，后端不排，记了 2 条 FAIL，换库重做。SC-10 前一半通过，有出入：这台机器上的 `deploy-dash.exe` 都是不带界面编的，用离线包的「开始」代替桌面面板——它认出已有的代理，只给网址、不另起，本根一个代理；再手工起一次退出码 2。经面板停了前端，记下重启前的样子。核对 31 条，29 条相符。记录在 `acceptance/reboot-report.md`、`reboot-checks.txt`，提交 e34bd9e3b。还差 SC-9：等用户重启机器（重启、不登录，锁屏停约 10 分钟再登录）。
  - 实际（不重启的模拟，2026-11-22 09:08–09:12）：等重启时，提权一下子结束会话 0 里的代理和三个服务（相当于断电；这台机器管理员提权不弹窗，只动程序在沙盒文件夹下的）。203 秒后任务每 5 分钟那一拍把代理起回来，在会话 0、父进程是任务计划；守护接着交了三个 start 任务（#31–#33，先数据库，后端等数据库那个做完才交），代理起来后 9.4 / 19.5 / 28.6 秒三个服务正常，人停的前端再等 25 秒也没起，审计、代理日志对得上。这一段 13 条全相符，重启验收一共 44 条、42 条相符；记录在 `acceptance/reboot-report.md` 第 2 节、`reboot-checks.txt` [94–125]，提交 2283c4c0f。和真重启差在开机触发、开机时的环境、进程号被重用；模拟以后重新记了重启前的样子，还是等用户重启验 SC-9。

**检查点 G**: SC-1–SC-12 逐条对照，每条写明怎么验的、结果是什么；规范附录 A 的名字定稿。

实际（不重启的部分，2026-11-22）：逐条对照写在 `acceptance/success-criteria.md`。SC-1–SC-8、SC-11、SC-12 通过：单服务升级以后不误起是按代码推定的，手动启动解除暂停只有单元测试，老面板连新代理没拿老版本实测；原有测试改了三处（`walk-plantui.json`、`sys.rs` 的锁测试、`install.rs` 里登录自启的测试），都是本规范有意改掉的行为。SC-10 后一半通过。SC-9、SC-10 前一半、R12 待重启验收。修完会话 0 的锁以后三个包的 Rust 测试（proto 43、代理 400、面板 385 个）和网页单测 1017 条全过。附录 A 的名字和实现对过，一个没改，只多了附录 A 没写到的；`PROTOCOL.md` 6.13 里的 100 个名字都在源码里找得到。名字定稿（2026-11-22）：定稿前把名字又列给用户看了一次，用户确认照现在的名字定稿，一个没改，开机自启的子命令和参数名一起定了。规范第 12 节和附录 A、计划 P13 和第 5 节、这张表里 T209、T212、T217 写着「暂定」「暂名」「验收以后定稿」的地方，`PROTOCOL.md` 头部的修改记录和第 9 节第 29 条，`acceptance/success-criteria.md` 第 4 节，都补了「已定稿」。重启验收重启前那一段（2026-11-22）：R12、SC-10 前一半通过（前一半用离线包的「开始」代替桌面面板），`success-criteria.md` 的结论、SC-9、SC-10 和第 5 节跟着改了；SC-9 还等重启。

---

## 依赖关系

```text
阶段 A–C（一条线）
T201 → T202 → T203 → T204 → T205 ─┐
T206 ─────────────────────────────┴→ T207 → T208 → T209
                                              └→ T210 → T211 → T212
阶段 D、E（都只等 T211，可以并行）
T211 → T213 → T214
T211 → T215
阶段 F（和上面互不依赖）
T216 → T217 → T219 → T220 → T221
                     └→ T222
T218（谁都不等）
阶段 G
T212、T222 → T223
T214、T215 → T224
T221、T222、T224 → T225
```

## 没排进来的

- 规范第 14 节的几条：卡死的自动重启、告警推送、面板窗口开机打开、做成 Windows 服务、直连模式的守护、守护 stack 以外的程序、在面板上调次数和退避。
- 人的停止打断守护的启动任务（Q6 定了这一版不做）。
- 重启次数跨代理重启接着算（Q7）。开机后专门等一会儿再起（Q8）。
- 按服务单独开关自动重启：这一版只有站点级的开关和「暂停」。
- 一台机器装了几个安装根时，计划任务同名会互相覆盖（现在的登录自启就这样，`install.rs:23` `TASK_NAME`）。要分开时任务名带上根，另说。
- 替账户开「作为批处理作业登录」的权限：工具不改安全策略，安装说明写怎么做（R13）。
- 腾讯云那台机器上的任何操作。
