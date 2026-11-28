# Spec: 异地协同组网集成进部署面板 — V1

**Feature Directory**: `specs/046-collab-networking/`  
**Created**: 2026-11-23  
**Status**: Approved（2026-11-23 用户在计划「异地协同组网集成」上点了 Build，即接受计划里的「关键设计决定」六条，记在第 5 节；接口契约第 8 节由本规范定稿，M1–M6 照它实现）  
**Input**: 计划文件「异地协同组网集成」（M0–M6）。原意：把 plant-web-server 加固分支的中继移植进 gen-model 后端，由部署代理托管 mosquitto 并转发协同接口，在部署面板网页新增「异地协同」页，按项目把多台服务器上的同工程站点一次编成协同组。台账查看、健康矩阵、告警放到后续。  
**Plan / Tasks**: `tasks/plan.md`、`tasks/todo.md`（2026-11-23）  
**Baseline**: gen-model 行号核对于 `refactor` 分支 `ec78155d5`（2026-11-23）；中继源码核对于 `plant-web-server-hardening` 工作树的 `src/relay/`（37 个文件）与 `src/standalone_services.rs`（`RemoteSyncService` 1592–2685 行）；部署包脚本核对于 `plant-collab-monitor/scripts/pack/`。路径都相对各自仓库根；第 2 节表里 `relay/` 开头的指加固分支的 `src/relay/`，`deploy-agent/`、`deploy-dash-proto/`、`web/` 开头的省掉了 `tools/deploy-dash/`。别的工作线还在提交，行号对不上时以函数名为准。  
**范围**: 三块。一，后端内置中继（数据面 + `/api/v1/collab/*` 控制面）。二，部署代理转发协同接口、托管机器级 mosquitto、存组定义。三，部署面板网页「异地协同」页：组网向导、全组下发与激活、组状态表。

---

## 0. 结论先说

1. 中继整套搬进 gen-model 后端进程（`src/relay/`），不搬 `monitor/`（约 6700 行，路由本来就没接）。后端只知道「我是哪个组的哪个成员」，不移植 `RemoteSyncService` 的多环境卡和站点表。
2. 中继的配置不进 `DbOption.toml`，单独放 `work/backend/relay/relay.toml`。这样改配置、激活都不用重启后端，升级也不会碰它。
3. 台账沿用加固分支的 SQLite（新增 `rusqlite`，bundled）。这是「持久层只有 SurrealDB」的一次例外，写进 ADR-105。
4. MQTT 主题按组隔离：`Sync/E3d/<group_id>`、`Sync/E3d/<group_id>/manifest/<location>`；每组一个 broker 账号，ACL 限到本组前缀。代价：不能和还在跑旧协同包的 plant-web-server 站点混组。
5. 控制接口只收回环（`/api/v1` 没有鉴权，而这组接口要收发密钥）；只有 CBA 下载对外，靠共享密钥派生的限时令牌校验。
6. 中继把对端的库文件落盘以后，后端现有的文件监视会自己把它排进增量，不新增入队接口。
7. 协同组是面板层的概念：组定义落在每个成员站点的 `run/gui/collab.json`，任何一台都能还原；里面不存任何密钥。密钥只写不回显，要换就全组轮换。
8. 第 8 节的接口契约是两路并行实现（后端 M1–M3、代理与网页 M4–M5）的唯一依据。改字段名、路径、错误码要先改这一节。

---

## 1. ASSUMPTIONS I'M MAKING

1. 一个协同组 = 一个工程代号（`project_code`）+ 若干成员站点 + 一台 broker 主机。一个站点同一时刻最多属于一个组。
2. 成员站点是部署面板里已经建好的站点（规范 042），站点名即工程名；同一台服务器上可以有同工程的多个站点（本机双站点验收就是这种）。
3. 每个成员站点的后端都是带 `collab_relay` 特性编出来的 gen-model；工程文件（E3D 库文件）在后端本机盘上，后端对它有写权限。
4. broker 用 mosquitto（Windows 版），由部署代理在 broker 主机上托管，exe 随发布包放在 `bin\mosquitto\`。不做 TLS。
5. 成员之间网络可达：每个成员能连 broker 主机的 MQTT 端口；每个成员的后端 HTTP 端口能被其他成员访问（下载 CBA）。防火墙由管理员手工放行，面板只给命令。
6. 面板到代理、代理到后端都在局域网内明文传输；broker 口令和共享密钥经这条路下发，安全级别与现有面板令牌相同（R3）。
7. 「自有库」由人在向导里分配，同一个库号在全组只能属于一个成员；没分到自有库的成员只收不发。
8. 现有的 `mqtt` 特性（`sync_publisher`、`mqtt_service`）与本功能无关，M6 才在确认后退役；M1–M5 期间两者并存但互不调用。

---

## 2. 现状核查

| # | 事实 | 出处 | 意味着什么 |
|---|---|---|---|
| F1 | 加固分支的中继由 `start` / `stop` / `status` 三个入口驱动，配置每次激活从 `DB_OPTION_FILE` 指向的 toml 重读，扩展键（口令、密钥、清单周期）由 `extra.rs` 读同一份 toml 的顶层键 | `relay/mod.rs` `start`、`relay/extra.rs` `from_toml` | 配置结构可以整体换成我们自己的 `relay.toml`；`start` 的「连接参数不变就沿用订阅」逻辑原样保留 |
| F2 | 中继直接依赖 `aios_core::options::DbOption`（取 `mqtt_host/port`、`location`、`location_dbs`、`project_code`、`file_server_host`、`project_name`、`manual_db_nums`）与 `aios_core::Datetime` | `relay/context.rs`、`relay/mqtt_msg.rs` | 换成自有配置结构和 `chrono` 时间即可脱钩 |
| F3 | 线格式 `SyncE3dFileMsg`：`file_names`、`file_hashes`、`file_server_host`、`location`、`timestamp`、`file_sesnos`、`file_urls`、`sig`；发布在 `Sync/E3d`，QoS 2，retain | `relay/mqtt_msg.rs`、`relay/file_sync.rs:332` | 第 8.2 节在它上面加 `group_id`、换主题 |
| F4 | 对账清单 `Manifest`：`version`、`location`、`project_code`、`location_dbs`、`file_server_host`、`pws_version`、`generated_at`、`owned[]`、`held[]`、`sig`；主题 `Sync/E3d/manifest/<location>`，retain；订阅 `Sync/E3d/manifest/+`（QoS 1） | `relay/manifest.rs:43–84`、`relay/file_sync.rs:864` | 同上 |
| F5 | 签名：去掉顶层 `sig` 后按键名排序的规范化 JSON 做 HMAC-SHA256，小写 hex；下载令牌 `t = HMAC(secret, "<path>\n<e>")`，有效 24 小时 | `relay/signing.rs` | 原样沿用 |
| F6 | MQTT client id = `{location}-{project_code}-{role}`；订阅端 clean session，keepalive 30 秒 | `relay/context.rs:51`、`relay/mqtt_msg.rs:160` | client id 要加组标识，否则两组同名 location 会在 broker 上互踢 |
| F7 | 预检 `doctor` 返回 `{id, status: ok/warn/fail/skip, message, fix}`，含 `config.*`、`project.*`、`broker.*`、`advertise.*`、`security.*`、`relay.active`、`mqtt.*`、`inbox.dead`、`peers.conflicts` | `standalone_services.rs:2261–2424` | 第 8.1.7 节去掉与环境卡、管理员口令有关的项，加组相关的项 |
| F8 | 启动自恢复：账面有 active 环境、没有人工停止标记、中继没在跑，就拉起；失败每 30 秒重试；人工停止写 `relay_operator_stop.json` | `relay/resume.rs`、`relay/stop_mark.rs` | 没有环境卡以后，「意图」改存 `work/backend/relay/state.json` |
| F9 | 收包落盘：三项校验 → 旧文件改名 `<文件>.bak.s<旧 sesno>` → `.incoming` 改名上位；外库副本缺省设只读 | `relay/file_sync.rs:615–745`、`relay/extra.rs` | 落盘是两次 rename，中间文件短暂不存在（R1） |
| F10 | 后端的 `/api/v1/setup/*` 已不限回环；统一错误体是 `{code, message, detail}` | `src/web_service/setup.rs:12`、`src/web_service/mod.rs:182` | 协同控制接口要自己按 TCP 对端判回环；错误体沿用 `ApiError` |
| F11 | 后端配置 `get_db_option()` 进程内只读一次 | gen-model `src/options.rs` | 中继配置放进 `DbOption.toml` 就得重启才生效 |
| F12 | `Cargo.toml` 写明持久层只有 SurrealDB；`default` 特性不含 `mqtt`；`scripts/mission-gate.ps1` 写死了特性列表 | `Cargo.toml:23–38`、`scripts/mission-gate.ps1:32–33` | 新特性 `collab_relay` 进 `default`，门禁脚本要补 |
| F13 | 代理转发后端的先例：`send_backend_json` 向本机后端发短 HTTP 请求；`h_config_rooms_preview` 先看后端在不在跑 | `deploy-agent/src/server.rs:3650`、`:3812` | `/v1/collab/*` 照这个写 |
| F14 | `SiteSummary` 只有 `name`、`is_default`、`state`、`dir`、`ports`、`version`、`services`，没有工程代号 | `deploy-dash-proto/src/sites.rs:54` | 网页按工程代号找同工程站点做不到，要加 `code` |
| F15 | 代理的能力名挂在 `/v1/info` 的 `caps`；只对默认站点有效的能力在带站点的 info 里被去掉 | `deploy-agent/src/server.rs:2730–2766` | `collab.v1` 每个站点都报；`broker.v1` 是机器级，只在默认站点报 |
| F16 | 代理错误体 `ErrorBody {schema, agent_version, error, message, busy_job_id}`，已有码 `bad_request`、`not_found`、`busy`、`backend_down`、`rejected`、`not_supported`、`internal` 等 | `deploy-dash-proto/src/misc.rs:402`、`:446–474` | 协同只新加三个码（第 8.3.5 节） |
| F17 | 每个站点的代理文件放 `<站点根>\run\gui\`（如 `watchdog.json`） | `deploy-agent/src/config.rs:413` | 组定义放 `run\gui\collab.json` |
| F18 | 旧部署包里 mosquitto 的配置：口令认证、`listener <端口> 0.0.0.0`、`persistence false`，用 `mosquitto_passwd` 生成口令文件 | `plant-collab-monitor/scripts/pack/setup.ps1:334–372` | 代理生成配置照它，外加 ACL |

---

## 3. Objective

**要做成什么**：在部署面板里，选一个工程，勾几台服务器上的同工程站点，指定一台 broker，分好每站的自有库，一次下发、激活，各站的 E3D 库文件就开始互相同步；对端落盘后本站后端自动做增量。

**为谁做**：管多地服务器的人。现在每站各自建环境卡、各自激活、靠人记 location 和库号，容易配错又看不见。

**怎么算成功**：第 10 节。最要紧三条：自有库出新会话一分钟内对端落盘；配错（库号重叠、location 重名、口令错、密钥不一致）预检能指出是哪一项；密钥任何地方都读不回来。

### User Stories

**US-1 一次编组（P1）** 在「异地协同」页选工程「SCB」，勾两台服务器上的三个 SCB 站点，选第一台做 broker，给每站起 location、分自有库，点「下发并激活」。每个成员一行进度，两分钟内都变成「已连通，看到其余 2 个成员」。

**US-2 配错能看出来（P1）** 两个成员分了同一个库号、或 location 相同、或某台的口令 / 密钥不对：向导在下发前就拦（前两种），或下发后组状态表那一行显示预检失败的具体项和改法（后两种）。

**US-3 局部失败局部重试（P1）** 三个成员里一个因为后端没开而失败，另外两个照常激活；把它的后端起来以后点那一行的「重试」，只重做它。

**US-4 看组状态（P1）** 组状态表每成员一行：中继状态、两条 MQTT 连接、对端滞后、死信数、预检结果。可以停止、移出成员、解散组、拉齐、推送。

**US-5 重启不丢（P1）** 后端重启后，上次是激活的就自己恢复；上次是人停的就不恢复。broker 主机的代理重启后，broker 自己起回来。

**US-6 换浏览器也能看（P2）** 另一台电脑上的面板连上这些服务器，打开「异地协同」页，组还在、成员还在，因为组定义存在每个成员站点上。

---

## 4. 能力切分

| 块 | 内容 | 动哪里 | 单独验收 | 依赖 |
|---|---|---|---|---|
| M1 | 中继数据面移植：去掉 `DbOption` 依赖、路径显式化、主题按组隔离、台账进 `work/backend/relay/` | `src/relay/`（新）、`Cargo.toml` | 能。`cargo test --lib relay::`、CBA 往返测试 | — |
| M2 | 控制面 `/api/v1/collab/*`、CBA 令牌下载、启动自恢复、`collab_relay` 特性 | `src/web_service/collab.rs`（新）、`src/web_service/mod.rs`、启动链 | 能。接口测试 | M1 |
| M3 | 本机双站点 + mosquitto 验收，压写回与读文件相撞 | 沙盒、`scripts/stack/` 的沙盒样例做法 | 能。验收记录 | M2 |
| M4a | 代理协议：`collab.v1`、`SiteSummary.code`、`/v1/collab/*` 转发、组定义 | `deploy-dash-proto`、`deploy-agent/src/server.rs` | 能。代理接口测试（后端用桩） | 第 8 节定稿（不等 M2 实现） |
| M4b | 代理托管 mosquitto：`broker.rs`、`/v1/broker/*`、升级停起、打包 | `deploy-agent/src/broker.rs`（新）、`upgrade_run.rs`、`scripts/stack/New-StackRelease.ps1` | 能。单测 + 真 mosquitto 一次 | — |
| M5 | 网页「异地协同」页 | `web/build/j-collab.js`（新）等 | 能。网页单测、走查（模拟代理） | M4a、M4b |
| M6 | 退役旧 `mqtt` 代码（先问）、文档 | 见计划 | — | M1–M5 |

M1–M3 与 M4–M5 可以两路并行：代理和网页照第 8 节对着桩做，不等后端实现。

---

## 5. 关键设计决定（2026-11-23 已接受）

| # | 决定 | 理由 | 代价 |
|---|---|---|---|
| D1 | 中继移进后端进程，作为 `src/relay/` 模块，由特性 `collab_relay` 控制 | 部署单元少一个；工程目录解析、文件监视、发布包都现成 | 后端进程多几个常驻任务；中继崩会不会拖后端要靠任务隔离（tokio 任务 panic 不传播） |
| D2 | 中继配置独立成 `work/backend/relay/relay.toml`，同目录放 `relay.sqlite`、`state.json`、`archives/`、`temp/` | `get_db_option()` 只读一次，`DbOption.toml` 只在建站时生成；独立文件才能不重启就激活；升级不碰 `work/`；不改 `stack.ps1` | 多一份配置文件；doctor 要同时看两份 |
| D3 | 台账沿用 SQLite（`rusqlite`，bundled） | 加固分支约 2400 行 SQL，改写成 SurrealDB 等于重写；台账是中继私有的本地账，不是业务数据 | 违背「持久层只有 SurrealDB」，ADR-105 记例外；Windows 上要能编 bundled sqlite |
| D4 | 主题按组隔离：`Sync/E3d/<group_id>`、`Sync/E3d/<group_id>/manifest/<location>`；每组一个 broker 账号，ACL 只放本组前缀 | 一台 broker 可以服务多个组（多个工程），组之间看不到彼此的消息 | 不能与旧协同包站点混组 |
| D5 | 控制接口只收回环；CBA 下载对外，用共享密钥派生的限时令牌 | `/api/v1` 无鉴权；控制接口要收密钥 | 浏览器不能直连后端操作协同，必须经代理 |
| D6 | 依赖对齐到 gen-model：`reqwest` 0.11、`dpcsync` 用现钉的 rev、`rumqttc` 0.24、`toml` 0.8；特性 `collab_relay` 并入 `default`，`scripts/mission-gate.ps1` 等写死特性列表的脚本补上 | 发布脚本用 `--features http_api`（追加在 default 上），不改发布脚本就进包 | `dpcsync` 两边 rev 不同，CBA 字节兼容要靠 M1 的往返测试兜（R2） |

---

## 6. Current Behavior → New Behavior

| 场景 | 现在 | 做完以后 |
|---|---|---|
| 两地协同同一工程 | 要另装 plant-web-server 协同包，每站建环境卡、手填 location / 库号 / broker | 在部署面板一页里编组、下发、激活 |
| 对端库文件落到本站 | 协同包落盘，gen-model 不知道 | 后端自己的中继落盘，文件监视排增量 |
| 配错 | 看协同包日志或监控台 | 向导前置校验 + 每成员预检项 |
| 后端重启 | — | 按 `state.json` 的意图自恢复 |
| broker | 手工装 mosquitto 服务 | broker 主机的代理托管，代理重启后恢复，升级时停起 |
| 老面板连新代理 | — | 照常；看不到「异地协同」页 |
| 新面板连老代理 / 老后端 | — | 没有 `collab.v1` 的站点不列为候选；后端不支持时提示「后端版本不支持异地协同」 |

---

## 7. Tech Stack 与 Commands

- 后端：Rust（gen-model，包名 `aios-database`），axum；新增 `rusqlite`（bundled）、`rumqttc` 0.24、`hmac`、`sha2`（已有就复用）。
- 代理与协议：Rust（`tools/deploy-dash`）。
- 网页：原生 JS 片段，`build.js` 拼成 `dashboard.html`。
- broker：mosquitto（Windows 版，含 `mosquitto_passwd.exe`）。

```powershell
# 后端中继单测（经构建锁）
pwsh -NoProfile -File output\ops\with-build-lock.ps1 -Who collab -WorkDir <仓库上级目录> `
  -Log <仓库>\output\collab-test.log -CargoArgs 'test,--lib,relay::,--manifest-path,<仓库>\Cargo.toml' -Jobs 2

# 代理、协议测试与网页：同规范 045 第 8 节
node tools/deploy-dash/web/build/build.js --write
node tools/deploy-dash/web/build/build.js --check
node tools/deploy-dash/tests/web-unit.js
```

Rust 的构建和测试只经 `output\ops\with-build-lock.ps1`。

---

## 8. 接口契约

本节是定稿的契约。约定：

- 时间一律 RFC 3339 字符串（UTC 或带时区偏移），没有值是 `null`。
- 「秘密字段」指 `broker.password`、`shared_secret`。秘密字段**只写不回显**：任何 GET 应答、状态、日志、审计、任务输出、`collab.json`、`broker.json` 里都不出现它的值，只出现 `*_set: bool`。
- 名字格式（下文称「标识格式」）：`^[A-Za-z0-9][A-Za-z0-9_-]{0,31}$`。`group_id`、`location` 都用它：它们要进 MQTT 主题和 client id，不能含 `/`、`+`、`#`、空白。比较时不分大小写。

### 8.1 后端 `/api/v1/collab/*`

**通用规则**

- 只在带 `collab_relay` 特性的构建里挂路由；没有这个特性时这些路径整组 404（代理据此判「后端不支持」）。
- 除 8.1.13（CBA 下载）外，所有路由**只收回环**：按 TCP 对端地址（`ConnectInfo`）判断，`127.0.0.0/8` 与 `::1` 放行，其余回 403 `collab.loopback_only`。不看 `X-Forwarded-For` 之类的头。
- 成功应答是下面写的 JSON 对象本身（不套信封）；失败沿用 `ApiError`：`{"code": "...", "message": "...", "detail": null 或对象}`。
- 写操作（PUT/DELETE config、activate、stop）在进程内串行（一把异步锁）；并发来的排队，不回 409。
- 请求体上限 64 KiB。

**错误码一览（后端）**

| HTTP | `code` | 什么时候 |
|---|---|---|
| 400 | `collab.invalid_config` | 配置字段不合法；`detail = {"field": "<字段路径>", "reason": "<人话>"}` |
| 400 | `collab.invalid_param` | 查询参数不合法；`detail = {"param": "..."}` |
| 400 | `collab.secret_required` | 第一次写配置时没给秘密字段，或给了空串 |
| 403 | `collab.loopback_only` | 非回环来源调控制接口 |
| 403 | `collab.token_invalid` | CBA 下载没带令牌、令牌过期或对不上 |
| 404 | `collab.not_configured` | 还没有 `relay.toml`（activate、DELETE config、archives 用） |
| 404 | `collab.inbox_not_found` | 收件箱没有这行，或这行不是 `dead` / `pending` |
| 404 | `collab.archive_not_found` | CBA 文件不在 |
| 409 | `collab.project_mismatch` | 配置的 `project_code` 与本后端 `DbOption.toml` 的 `project_code` 不同（不分大小写） |
| 409 | `collab.not_active` | push / pull 时中继没在跑 |
| 422 | `collab.start_failed` | 激活失败（工程根不可用、索引建不起来、配置读不了）；`message` 写原因 |
| 500 | `internal` | 其他 |

#### 8.1.1 成员配置结构 `MemberConfig`

落盘文件：`<DbOption.toml 所在目录>/relay/relay.toml`。stack 部署里就是 `<站点根>/work/backend/relay/relay.toml`。同一目录还有：`relay.sqlite`（台账、收件箱、文件索引、对端清单、hash 缓存）、`state.json`（意图，8.1.4）、`archives/`（本站发布的 CBA）、`temp/`（压缩与下载的临时文件）。目录不存在时第一次 PUT 配置创建它。

`relay.toml` 键名（顶层，无表；写盘用 `toml_edit`，未知键保留，写前落 `relay.toml.bak`）：

| 键 | 类型 | 缺省 | 含义 | 校验 |
|---|---|---|---|---|
| `schema` | 整数 | `1` | 文件格式版本 | 只认 1 |
| `group_id` | 字符串 | — | 协同组标识 | 标识格式，必填 |
| `project_code` | 字符串 | — | 工程代号 | 非空；与 `DbOption.toml` 的 `project_code` 不分大小写相等，否则 409 `collab.project_mismatch` |
| `location` | 字符串 | — | 本成员在组内的名字；进消息、主题、client id | 标识格式，必填 |
| `location_dbs` | 整数数组 | `[]` | 本成员的自有库号；空 = 只收不发 | 每项 1–2147483647，不重复 |
| `broker_host` | 字符串 | — | 本成员连 broker 用的主机名或 IP | 非空，不含 `://`、`/`、空白 |
| `broker_port` | 整数 | `1883` | broker 端口 | 1–65535 |
| `broker_username` | 字符串 | — | broker 账号，约定为 `collab-<group_id>` | 非空 |
| `broker_password` | 字符串 | — | broker 口令（秘密） | 非空；首次必给 |
| `shared_secret` | 字符串 | — | 全组共享密钥：消息与清单签名、下载令牌（秘密） | 至少 32 个字符；首次必给 |
| `advertise_base` | 字符串 | — | 本成员后端对其他成员可达的基址，形如 `http://<主机>:<后端端口>`；CBA 地址 = 它 + `/api/v1/collab/archives` | `http://` 或 `https://` 开头，有主机和端口，无路径、查询串 |
| `manifest_interval_secs` | 整数 | `300` | 对账清单周期发布间隔 | ≥ 10 |
| `detect_interval_secs` | 整数 | `30` | 本站库文件变化的检测周期 | ≥ 1 |
| `require_signature` | 布尔 | `true` | 无签名 / 验签失败的消息与清单拒收 | — |
| `readonly_copies` | 布尔 | `true` | 外库副本落盘后设只读 | — |
| `backup_keep` | 整数 | `2` | 落盘时保留的 `.bak` 旧版本数 | 0–20 |
| `inbox_max_attempts` | 整数 | `12` | 收件箱重试上限，超过标死信 | 1–100 |
| `updated_at` | 字符串 | — | 最近一次 PUT 的时刻，由后端写 | 不接受客户端写 |

不读任何环境变量覆盖这些键（加固分支的 `RELAY_*` 不移植），免得「文件里写的」和「实际生效的」不一致。

#### 8.1.2 `GET /api/v1/collab/config`

应答 200：

```json
{
  "configured": true,
  "config_path": "<绝对路径>/relay.toml",
  "backend_project_code": "SCB",
  "backend_project_name": "SCB",
  "config": {
    "group_id": "scb-main",
    "project_code": "SCB",
    "location": "site-a",
    "location_dbs": [6000, 6001],
    "broker": { "host": "<broker 主机>", "port": 1883, "username": "collab-scb-main", "password_set": true },
    "shared_secret_set": true,
    "advertise_base": "http://<本机对外主机>:<后端端口>",
    "archives_url": "http://<本机对外主机>:<后端端口>/api/v1/collab/archives",
    "manifest_interval_secs": 300,
    "detect_interval_secs": 30,
    "require_signature": true,
    "readonly_copies": true,
    "backup_keep": 2,
    "inbox_max_attempts": 12,
    "updated_at": "2026-11-23T09:00:00Z"
  }
}
```

| 字段 | 类型 | 含义 |
|---|---|---|
| `configured` | bool | `relay.toml` 存在且能解析 |
| `config_path` | string | 文件路径（给人看） |
| `backend_project_code` / `backend_project_name` | string | 本后端 `DbOption.toml` 里的值，向导用来核对 |
| `config` | object \| null | 没配置是 `null`；解析失败也是 `null`，并多一个 `parse_error: string` |
| `config.archives_url` | string | 只读，由 `advertise_base` 派生 |

#### 8.1.3 `PUT /api/v1/collab/config`

请求体 `MemberConfigInput`（`deny_unknown_fields`）：

```json
{
  "group_id": "scb-main",
  "project_code": "SCB",
  "location": "site-a",
  "location_dbs": [6000, 6001],
  "broker": { "host": "<broker 主机>", "port": 1883, "username": "collab-scb-main", "password": "<口令>" },
  "shared_secret": "<密钥>",
  "advertise_base": "http://<本机对外主机>:<后端端口>",
  "manifest_interval_secs": 300,
  "detect_interval_secs": 30,
  "require_signature": true,
  "readonly_copies": true,
  "backup_keep": 2,
  "inbox_max_attempts": 12,
  "check_only": false
}
```

- 必填：`group_id`、`project_code`、`location`、`broker.host`、`broker.username`、`advertise_base`。其余缺省见 8.1.1。
- 秘密字段：缺省或 `null` = 保留文件里原值；给字符串 = 替换；空串 = 400 `collab.secret_required`。文件里还没有值时必须给，否则 400 `collab.secret_required`。
- `check_only: true`：只校验（含 `project_code` 核对），不写盘，应答同下但 `saved: false`。
- 写盘不影响正在跑的中继；新配置在下一次 `activate` 时生效。

应答 200：

```json
{ "saved": true, "active": true, "pending_activation": true, "config": { "...": "同 8.1.2 的 config" } }
```

| 字段 | 类型 | 含义 |
|---|---|---|
| `saved` | bool | 写盘了没有（`check_only` 时为 false） |
| `active` | bool | 中继此刻在不在跑 |
| `pending_activation` | bool | 中继在跑、且跑的配置与刚保存的不同（要再 activate 才生效） |

错误：400 `collab.invalid_config` / `collab.secret_required`，409 `collab.project_mismatch`。

#### 8.1.4 `DELETE /api/v1/collab/config`

退出协同：先 stop（若在跑），再删 `relay.toml`、`state.json`；`relay.sqlite`、`archives/` 留着（再加入时台账接着用），外库副本的只读属性不动。应答 200 `{"removed": true, "was_active": bool}`；没配置时 404 `collab.not_configured`。

`state.json`（意图，后端读写，客户端不碰）：`{"version": 1, "intent": "active" | "stopped", "changed_at": "<时刻>"}`。activate 成功写 `active`；stop 写 `stopped`；没有文件 = 从未激活。

#### 8.1.5 `POST /api/v1/collab/activate`

请求体 `{}`（可空）。读 `relay.toml` → 校验 → 建文件索引 → 起轮询、订阅、收件箱 worker（已在跑就按加固分支 `start` 的规矩重新激活：连接参数——`broker_host`、`broker_port`、`location`、`group_id`、`broker_username`、`broker_password`——没变就沿用订阅）→ 写 `state.json` 为 `active`。同步完成，可能要几十秒（首次建索引），调用方超时至少 120 秒。

应答 200：`{"active": true, "activated_at": "<时刻>", "reused_subscriber": bool, "status": <8.1.7 的应答>}`。

错误：404 `collab.not_configured`、409 `collab.project_mismatch`、422 `collab.start_failed`。失败时 `state.json` 不改。

#### 8.1.6 `POST /api/v1/collab/stop`

停轮询、订阅、收件箱 worker，写 `state.json` 为 `stopped`。没在跑也成功（幂等）。应答 200 `{"active": false, "stopped_at": "<时刻>"}`。

#### 8.1.7 `GET /api/v1/collab/status`

```json
{
  "configured": true,
  "active": true,
  "intent": "active",
  "intent_changed_at": "...",
  "group_id": "scb-main",
  "location": "site-a",
  "project_code": "SCB",
  "location_dbs": [6000, 6001],
  "activated_at": "...",
  "publisher":  { "state": "connected", "state_changed_at": "...", "last_error": null, "last_error_at": null },
  "subscriber": { "state": "connected", "state_changed_at": "...", "last_error": null, "last_error_at": null },
  "watch": { "running": true, "last_round_at": "...", "interval_secs": 30 },
  "subscription": { "running": true, "last_message_at": "..." },
  "manifest": { "last_published_at": "...", "last_error": null, "owned_count": 2 },
  "inbox": { "pending": 0, "running": 0, "retrying": 0, "dead": 0, "done": 12 },
  "resume": { "state": "done", "attempts": 1, "reason": null, "last_error": null, "updated_at": "..." },
  "conflicts": [],
  "backend_version": "x.y.z"
}
```

| 字段 | 类型 | 含义 |
|---|---|---|
| `configured` | bool | 同 8.1.2 |
| `active` | bool | 中继此刻在跑 |
| `intent` | `"active"` \| `"stopped"` \| `"never"` | `state.json` 的意图；没文件是 `never` |
| `group_id`、`location`、`project_code`、`location_dbs` | | 在跑时取激活时的配置，没在跑取文件现状，没配置是 `null` |
| `publisher` / `subscriber` | object \| null | 两条 MQTT 连接；没在跑是 `null`。`state` 取 `connected` / `disconnected` / `not_running`；`last_error` 只在 `disconnected` 时有值 |
| `watch` | object \| null | 本站变化检测轮询 |
| `subscription` | object \| null | 订阅任务最近一条消息时刻 |
| `manifest` | object \| null | 本站清单最近一次发布 |
| `inbox` | object | 收件箱计数，没配置也给（全 0） |
| `resume` | object | 启动自恢复：`state` 取 `idle` / `skipped` / `retrying` / `done` |
| `conflicts` | array | 冲突登记簿，每项 `{kind, location, ...}`，`kind` 取 `duplicate_location` / `mqtt_flapping` / `dbnums_overlap` |
| `backend_version` | string | 后端版本 |

#### 8.1.8 `GET /api/v1/collab/peers`

```json
{
  "own": { "location": "site-a", "location_dbs": [6000, 6001] },
  "relay_active": true,
  "items": [
    {
      "location": "site-b",
      "project_code": "SCB",
      "group_id": "scb-main",
      "location_dbs": [7000],
      "file_server_host": "http://<对端>/api/v1/collab/archives",
      "relay_version": "x.y.z",
      "generated_at": "...",
      "received_at": "...",
      "age_secs": 42,
      "stale": false,
      "outcome": "ok",
      "detail": null,
      "owned": [ { "dbnum": 7000, "file_name": "scb7000_0001", "sesno": 5 } ],
      "held_count": 3,
      "lag": [ { "dbnum": 6000, "mine": 33, "theirs": 33, "lag": 0, "status": "synced" } ],
      "behind_count": 0
    }
  ],
  "total": 1,
  "warnings": [],
  "generated_at": "..."
}
```

- `outcome` 取 `ok` / `rejected`；`rejected` 时 `detail` 写原因（验签不过、未签名、组不对）。
- `stale`：`age_secs > 3 × manifest_interval_secs`。
- `lag[].status` 取 `synced` / `behind` / `ahead` / `never_received` / `no_local_watermark`；`lag` 是我的每个自有库「我的水位 − 对方水位」。
- `behind_count` = `status` 为 `behind` 或 `never_received` 的个数。
- `warnings[]` 每项 `{kind, location, dbnums?}`，`kind` 同 8.1.7 `conflicts`。
- 解析不了的对端清单：那一项只有 `location`、`outcome`、`detail`、`received_at`、`age_secs`、`parse_error: true`。

#### 8.1.9 `GET /api/v1/collab/doctor`

没配置、没激活也能调。应答：

```json
{
  "checks": [ { "id": "broker.connect", "status": "fail", "message": "...", "fix": "..." } ],
  "summary": { "ok": 9, "warn": 1, "fail": 1, "skip": 2 },
  "latency_ms": 812
}
```

`status` 取 `ok` / `warn` / `fail` / `skip`；`fix` 可为 `null`。检查项（`id` 固定，顺序固定）：

| `id` | fail / warn 的条件 |
|---|---|
| `config.file` | `relay.toml` 不在（fail）或解析失败（fail） |
| `config.project_code` | 与后端 `DbOption.toml` 不同（fail） |
| `config.location` | 不合标识格式（fail） |
| `config.location_dbs` | 空（warn：只收不发） |
| `project.roots` | 工程根不可用（fail） |
| `project.index` | 自有库号在本站文件索引里找不到（warn）；索引还没建（skip） |
| `project.own_writable` | 自有库文件是只读的（fail） |
| `broker.connect` | 真 CONNECT 失败（fail），`message` 区分连不上 / 口令错（CONNACK 4、5） |
| `broker.acl` | 用本成员账号 SUBSCRIBE `Sync/E3d/<group_id>/manifest/+` 被拒（fail） |
| `advertise.self` | GET `<advertise_base>/api/v1/collab/archives/` 不是 2xx（fail） |
| `advertise.loopback` | `advertise_base` 是回环地址（warn：只适合本机多站点） |
| `security.signature` | `require_signature = false`（warn） |
| `relay.active` | `intent = active` 但没在跑（fail，带 `resume.last_error`）；`intent = stopped`（warn）；`never`（skip） |
| `mqtt.publisher` / `mqtt.subscriber` | 在跑但没连上（fail）；没在跑（skip） |
| `inbox.dead` | 有死信（warn） |
| `peers.conflicts` | 有 `duplicate_location` / `dbnums_overlap` / `mqtt_flapping`（fail）；还没收到任何对端清单（skip） |
| `peers.signature` | 有对端清单 `outcome = rejected`（fail，`message` 点名哪个 location，`fix` 提示「多半是共享密钥不一致，轮换全组密钥」） |
| `peers.stale` | 有对端 `stale`（warn） |

M3 要验证的四种配错分别落在：库号重叠 → `peers.conflicts`（dbnums_overlap）；location 重名 → `peers.conflicts`（duplicate_location）；口令错 → `broker.connect`；密钥不一致 → `peers.signature`。

#### 8.1.10 `POST /api/v1/collab/test-broker`

请求体（都可选；缺的取 `relay.toml`；`password` 缺省取文件里的）：

```json
{ "host": "<broker 主机>", "port": 1883, "username": "collab-scb-main", "password": "<口令>", "group_id": "scb-main" }
```

做一次真 CONNECT（超时 5 秒）；给了 `group_id`（或文件里有）再 SUBSCRIBE `Sync/E3d/<group_id>/manifest/+` 看 SUBACK。应答 200（探测失败也是 200）：

```json
{ "reachable": true, "auth": "password", "connack": 0, "subscribe_ok": true, "message": "已连接", "latency_ms": 37 }
```

| 字段 | 类型 | 含义 |
|---|---|---|
| `reachable` | bool | TCP 连上且 CONNACK 返回 0 |
| `auth` | `"password"` \| `"anonymous"` | |
| `connack` | int \| null | CONNACK 返回码；TCP 都没连上是 `null` |
| `subscribe_ok` | bool \| null | 没测（没 group_id 或没连上）是 `null` |
| `message` | string | 人话 |

参数不合法 400 `collab.invalid_param`。

#### 8.1.11 `GET /api/v1/collab/inbox?state=<状态>&limit=<n>`

`state` 可选，取 `pending` / `running` / `done` / `dead` / `superseded`；`limit` 1–500，缺省 100。应答：

```json
{
  "items": [ {
    "id": "...", "msg_id": "...", "location": "site-b", "file_name": "scb7000_0001", "dbnum": 7000,
    "url": "<去掉查询串的下载地址>", "declared_hash": "...", "declared_sesno": 5, "msg_timestamp": "...",
    "target_path": null, "state": "dead", "attempts": 12, "next_retry_at": "...",
    "last_error": "...", "last_status": "...", "created_at": "...", "updated_at": "..."
  } ],
  "counts": { "pending": 0, "running": 0, "retrying": 0, "dead": 1, "done": 12 },
  "limit": 100
}
```

`url` 去掉查询串（令牌）后返回。参数不合法 400 `collab.invalid_param`。

#### 8.1.12 `POST /api/v1/collab/inbox/{id}/retry`、`POST /api/v1/collab/push`、`POST /api/v1/collab/pull`

- `inbox/{id}/retry`：把 `dead` 或等待退避的 `pending` 行拨回立刻可取。应答 `{"id": "...", "state": "pending"}`；404 `collab.inbox_not_found`。
- `push`：唤醒轮询，立刻重发本站清单（并补齐版本化 CBA）。应答 `{"requested": true}`；409 `collab.not_active`。
- `pull`：按已收到的全部对端清单重新对账，落后或缺的入收件箱。应答 `{"peers": 2, "queued": 3}`；409 `collab.not_active`。

#### 8.1.13 `GET /api/v1/collab/archives/{name}`（对外）

- **不限回环**。只此一条。
- `name` 必须匹配 `^[A-Za-z0-9._-]+\.cba$`（不含 `/`、`\`、`..`），否则 404 `collab.archive_not_found`。文件取自 `relay/archives/<name>`。
- 查询串必须带 `e`（unix 秒）和 `t`（令牌），校验照 `signing.rs` 的 `verify_download`：`t == hex(HMAC-SHA256(shared_secret, "<name>\n<e>"))`、`e ≥ 当前秒`、常量时间比较。不过回 403 `collab.token_invalid`。
- 没配置（没有 `relay.toml` 或没有 `shared_secret`）回 404 `collab.not_configured`。不存在「不配密钥就放行」这一档。
- 成功 200，`Content-Type: application/octet-stream`，带 `Content-Length`，流式读文件。
- `GET /api/v1/collab/archives/`（根，不带名字、不要令牌）回 200 `{"ok": true}`，只供 `advertise.self` 自检和其他成员探活；不列目录。

#### 8.1.14 启动自恢复

后端（带特性、非设置模式）启动后起一个任务：`relay.toml` 能解析且 `state.json` 的 `intent = active` 就调 activate；失败记进 `resume`，每 30 秒重试，直到成功或有人 activate / stop / DELETE config。`intent = stopped` 或没有文件就不恢复（`resume.state = skipped`）。

### 8.2 MQTT 主题、ACL、消息与签名

**主题**

| 用途 | 主题 | 发布 | 订阅 |
|---|---|---|---|
| 增量广播 | `Sync/E3d/<group_id>` | QoS 2，retain | QoS 2 |
| 对账清单 | `Sync/E3d/<group_id>/manifest/<location>` | QoS 2，retain | 过滤器 `Sync/E3d/<group_id>/manifest/+`，QoS 1 |

`<group_id>`、`<location>` 原样（不改大小写）放进主题。

**client id**：`collab:<group_id>:<location>:pub`（发布端，clean session = false）与 `collab:<group_id>:<location>:sub`（订阅端，clean session = true）。keepalive 30 秒。用 `:` 分隔，因为标识格式里没有 `:`，不会撞。

**broker 账号与 ACL**（由代理生成，8.3.4）：

- 每组一个账号：用户名 `collab-<group_id>`，全组成员共用。
- `allow_anonymous false`。
- ACL 文件里每个账号两行，此外什么都没有：

```text
user collab-<group_id>
topic readwrite Sync/E3d/<group_id>
topic readwrite Sync/E3d/<group_id>/#
```

**增量消息 `SyncE3dFileMsg`**（JSON，UTF-8）：

| 字段 | 类型 | 含义 |
|---|---|---|
| `group_id` | string | 本组标识（新增） |
| `location` | string | 发送成员 |
| `file_names` | string[] | 库文件名（不含目录），如 `scb6000_0001` |
| `file_hashes` | string[] | 与 `file_names` 一一对应，源文件 Blake2b-512 小写 hex |
| `file_sesnos` | u32[] | 一一对应，文件最新会话号；0 = 未声明 |
| `file_urls` | string[] | 一一对应，带令牌的版本化下载地址 `<archives_url>/<名>.s<sesno>.cba?e=<秒>&t=<令牌>` |
| `file_server_host` | string | 发送成员的 `archives_url`（字段名沿用加固分支） |
| `timestamp` | string | 发送时刻，RFC 3339（加固分支是 SurrealDB 时间类型，改成字符串） |
| `sig` | string | 签名 |

**对账清单 `Manifest`**：

| 字段 | 类型 | 含义 |
|---|---|---|
| `version` | u32 | `2`（加了 `group_id`、改了 `relay_version`） |
| `group_id` | string | 本组标识 |
| `location` | string | 发送成员 |
| `project_code` | string | 工程代号 |
| `location_dbs` | u32[] | 发送成员的自有库 |
| `file_server_host` | string | 发送成员的 `archives_url` |
| `relay_version` | string | 发送成员后端版本（原 `pws_version`） |
| `generated_at` | string | RFC 3339 |
| `owned` | object[] | 每个自有库 `{dbnum, file_name, project, rel_path, sesno, hash, url}`；`url` 带令牌；`rel_path` 相对工程根、`/` 分隔 |
| `held` | object[] | 本站全部水位 `{dbnum, file_name, sesno}` |
| `sig` | string | 签名 |

**签名与令牌**（沿用 `signing.rs`，不改算法）：

- 签名：消息 JSON 去掉顶层 `sig`，对象键按字典序递归排序，数组保持顺序，标量按 serde_json 默认输出；对这串字节做 HMAC-SHA256（密钥 = `shared_secret`），小写 hex，填进 `sig`。
- 验签：按收到的字段原样算（多出来的未知字段也参与），常量时间比较。
- 下载令牌：`t = hex(HMAC-SHA256(shared_secret, "<name>\n<e>"))`，`e = 发送时刻 + 86400`。

**接收规则**（每条都落台账，`outcome` 写明）：

1. 解析不了：丢弃，记 warn。
2. 验签：`require_signature = true` 时无签名或验签不过一律拒收（`rejected`）。
3. `group_id` 不等于本组（不分大小写）：拒收（`rejected: group_mismatch`）。
4. `location` 等于本站：回声，丢弃；但 `file_server_host` 不是本站的 → 记 `duplicate_location` 冲突。
5. 库号属于本站 `location_dbs`：不收（自有库只有本站能写）。
6. 其余照加固分支：入收件箱 → 下载 → 校验 hash 与 sesno → `.bak` 旧版 → 上位。

### 8.3 部署代理

#### 8.3.1 能力名与 `SiteSummary.code`

- `collab.v1`：代理有 `/v1/collab/*`（含 `/v1/collab/group`）。每个站点都报（带站点、不带站点的 `/v1/info` 都有）。有它不代表后端支持，后端支持与否看 `/v1/collab/status` 的结果。
- `broker.v1`：代理有 `/v1/broker/*`。机器级：只在默认站点的 `/v1/info` 报（进 `default_only` 名单）。不论 mosquitto 装没装都报，装没装看 `/v1/broker/status` 的 `installed`。
- `SiteSummary` 加一个字段（只加）：`code: string`，这个站点工程参数里的工程代号，原样（不改大小写）；读不到配置或没填是空串。老客户端忽略；老代理不发，新客户端读成空串。

#### 8.3.2 `/v1/collab/*` 转发（按站点）

路径照规范 042：不带站点 = 默认站点，带站点 = `/v1/sites/<名字>/collab/...`。都要令牌；写操作记审计。代理把请求转成对本机后端（`127.0.0.1:<该站点后端端口>`）的同名路径。

| 代理 | 后端 | 超时 | 审计动作 |
|---|---|---|---|
| `GET /v1/collab/status` | `GET /api/v1/collab/status` | 10 s | — |
| `GET /v1/collab/config` | `GET /api/v1/collab/config` | 10 s | — |
| `PUT /v1/collab/config` | `PUT /api/v1/collab/config` | 10 s | `collab.config`（`check_only` 不记） |
| `DELETE /v1/collab/config` | `DELETE /api/v1/collab/config` | 30 s | `collab.leave` |
| `POST /v1/collab/activate` | `POST /api/v1/collab/activate` | 120 s | `collab.activate` |
| `POST /v1/collab/stop` | `POST /api/v1/collab/stop` | 30 s | `collab.stop` |
| `GET /v1/collab/peers` | `GET /api/v1/collab/peers` | 10 s | — |
| `GET /v1/collab/doctor` | `GET /api/v1/collab/doctor` | 30 s | — |
| `POST /v1/collab/test-broker` | `POST /api/v1/collab/test-broker` | 15 s | — |
| `GET /v1/collab/inbox` | `GET /api/v1/collab/inbox`（查询串原样） | 10 s | — |
| `POST /v1/collab/inbox/<id>/retry` | `POST /api/v1/collab/inbox/<id>/retry` | 10 s | `collab.inbox_retry` |
| `POST /v1/collab/push` | `POST /api/v1/collab/push` | 10 s | `collab.push` |
| `POST /v1/collab/pull` | `POST /api/v1/collab/pull` | 30 s | `collab.pull` |

CBA 下载不经代理（成员后端之间直连）。

**成功应答**（后端 2xx）：

```json
{ "schema": 1, "agent_version": "...", "site": "<站点名，默认站点未配置时为空串>", "data": { "...": "后端正文原样" } }
```

**失败应答**一律是代理的 `ErrorBody`：

| 情况 | HTTP | `error` | `message` |
|---|---|---|---|
| 站点后端没在跑（按最近一次快照） | 409 | `backend_down` | 「后端未运行」 |
| 后端对 `/api/v1/collab/status` 回 404（没编特性或版本太旧） | 501 | `collab_unsupported` | 「后端版本不支持异地协同」 |
| 后端 4xx | 后端的状态码 | 后端的 `code`（如 `collab.project_mismatch`） | 后端的 `message` |
| 后端 5xx、连不上、超时 | 502 | `internal` | 原因 |
| 有任务在跑时的写操作（PUT/DELETE config、activate、stop） | 409 | `busy` | 带 `busy_job_id` |

后端 4xx 的 `detail` 放进 ErrorBody 不了，代理把它序列化后接在 `message` 末尾（`（字段 broker.port：…）`）。模拟后端（`site.mock`）要能答这组路由，走查用。

**秘密**：`PUT /v1/collab/config` 的请求体原样转给后端；代理不落盘、不进日志。审计条目只记 `{group_id, location, location_dbs, broker_host, broker_port, password_set: bool, shared_secret_set: bool, check_only}`。

#### 8.3.3 `/v1/collab/group`（组定义，按站点）

文件：`<站点根>\run\gui\collab.json`。代理只读写这个文件，不碰后端。

| 方法 | 路径 | 请求 | 应答 |
|---|---|---|---|
| GET | `/v1/collab/group` | — | 200 `{schema, agent_version, site, group: CollabGroup \| null}`；文件读不懂时 `group: null` 且多一个 `parse_error` |
| PUT | `/v1/collab/group` | `{"group": CollabGroup, "expect_rev": u64 \| null}` | 200 `{schema, agent_version, site, group}`（落盘后的）。`expect_rev` 不是 `null` 且与文件里的 `rev` 不同：409 `rejected`，`message` 带现有 `rev`。审计 `collab.group` |
| DELETE | `/v1/collab/group` | — | 200 `{removed: bool}`。审计 `collab.group_delete` |

`CollabGroup`（文件内容即此对象，UTF-8，无 BOM）：

```json
{
  "schema": 1,
  "group_id": "scb-main",
  "project_code": "SCB",
  "rev": 3,
  "updated_at": "2026-11-23T09:00:00Z",
  "updated_by": "<面板客户端名>",
  "broker": {
    "server": "<broker 主机在面板里的服务器标识>",
    "host": "<成员连 broker 用的主机名>",
    "port": 1883,
    "username": "collab-scb-main"
  },
  "members": [
    {
      "server": "<服务器标识>",
      "agent_url": "http://<主机>:<代理端口>",
      "site": "SCB",
      "location": "site-a",
      "location_dbs": [6000, 6001],
      "broker_host": "<该成员连 broker 用的主机名>",
      "advertise_base": "http://<主机>:<后端端口>",
      "joined_at": "2026-11-23T09:00:00Z"
    }
  ]
}
```

- 不含任何秘密字段；代理收到带 `password`、`shared_secret`、`token` 这几个键（任意层级）的组定义回 400 `bad_request`。
- `rev` 由客户端递增（每次改组 +1）；代理只做 `expect_rev` 比较，不自己改 `rev`。
- 代理校验：`group_id`、各 `location` 合标识格式；`location` 不分大小写互不相同；各成员 `location_dbs` 两两不相交；`members` 非空。不过回 400 `bad_request`。
- 同一份组定义写到每个成员站点；broker 主机不是成员时不写它。

#### 8.3.4 `/v1/broker/*`（机器级 mosquitto）

只认不带站点的路径；带站点（`/v1/sites/<名>/broker/...`）回 404 `not_found`。都要令牌。

文件布局（`<安装根>` = 代理的根）：

| 路径 | 内容 |
|---|---|
| `<安装根>\bin\mosquitto\mosquitto.exe`、`mosquitto_passwd.exe` | 程序，随发布包 |
| `<安装根>\run\broker\mosquitto.conf` | 代理生成：`listener <port> <bind>`、`allow_anonymous false`、`password_file`、`acl_file`、`persistence true`、`persistence_location`、`log_dest file` |
| `<安装根>\run\broker\passwd` | `mosquitto_passwd` 生成的口令文件（哈希） |
| `<安装根>\run\broker\acl` | 8.2 的 ACL |
| `<安装根>\run\broker\data\` | 持久化（retain 消息跨 broker 重启保留） |
| `<安装根>\run\broker\broker.json` | 代理的账：`{schema:1, desired:"running"\|"stopped", bind, port, accounts:[{username, group_id, created_at}], pid, started_at}`，无口令 |
| `<安装根>\logs\broker.log` | mosquitto 日志 |

| 方法 | 路径 | 请求 | 应答 / 错误 | 审计 |
|---|---|---|---|---|
| GET | `/v1/broker/status` | — | 200 `BrokerStatus`（下） | — |
| POST | `/v1/broker/start` | `{"port": 1883, "bind": "0.0.0.0"}`（都可选，缺省取 `broker.json`，再缺省 1883、`0.0.0.0`） | 200 `BrokerStatus`；没装 409 `broker_not_installed`；端口被别的进程占 409 `broker_port_taken`（`message` 带占用者的 pid 和程序名）；一个账号都没有 409 `rejected`（「先建账号」）。已在跑且端口、绑定没变：幂等，回现状 | `broker.start` |
| POST | `/v1/broker/stop` | — | 200 `BrokerStatus`；`desired` 记 `stopped`，代理重启后不再拉起 | `broker.stop` |
| GET | `/v1/broker/accounts` | — | 200 `{schema, agent_version, accounts: [{username, group_id, created_at}]}` | — |
| PUT | `/v1/broker/accounts` | `{"group_id": "scb-main", "password": "<口令>"}` | 200 `{schema, agent_version, username, created: bool, reloaded: bool}`。建或改账号 `collab-<group_id>`，重写 `passwd` 与 `acl`；broker 在跑就重启它让配置生效（`reloaded: true`）。口令少于 16 个字符 400 `bad_request` | `broker.account`（只记 group_id 和 created） |
| DELETE | `/v1/broker/accounts` | `{"group_id": "scb-main"}` | 200 `{removed: bool, reloaded: bool}` | `broker.account_delete` |

`BrokerStatus`：

```json
{
  "schema": 1, "agent_version": "...",
  "installed": true,
  "version": "2.0.x",
  "running": true,
  "pid": 1234,
  "started_at": "...",
  "desired": "running",
  "bind": "0.0.0.0",
  "port": 1883,
  "port_owner": null,
  "accounts": [ { "username": "collab-scb-main", "group_id": "scb-main", "created_at": "..." } ],
  "last_error": null,
  "firewall": { "rule_name": "AiosCollabBroker-1883", "command": "<放行入站端口的 PowerShell 命令>" }
}
```

| 字段 | 含义 |
|---|---|
| `installed` | `bin\mosquitto\mosquitto.exe` 在 |
| `port_owner` | 端口被别的进程占着时 `{pid, name}`，否则 `null` |
| `firewall.command` | 给管理员复制的命令；代理不代办（同建站完成页的做法） |

行为：

- 代理启动时：`desired = running` 且记的进程不在（按 pid + 启动时间核对）就拉起；失败写 `last_error`，不重试刷屏（每 60 秒一次）。
- 整包升级换文件前停 broker，换完按 `desired` 拉起（`upgrade_run.rs`）。
- broker 进程与代理不是父子关系，代理退出不影响它。

#### 8.3.5 新增错误码（代理）

只加三个：`collab_unsupported`（501）、`broker_not_installed`（409）、`broker_port_taken`（409）。其余沿用已有码。

#### 8.3.6 协议类型与路径常量

`deploy-dash-proto` 新文件 `collab.rs`：`CAP_COLLAB = "collab.v1"`、`CAP_BROKER = "broker.v1"`；路径常量；`CollabForward<T>`（`{schema, agent_version, site, data}`）、`CollabGroup`、`CollabGroupMember`、`CollabGroupBroker`、`PutGroupRequest`、`BrokerStatus`、`BrokerStartRequest`、`BrokerAccount`、`PutBrokerAccountRequest`、`DeleteBrokerAccountRequest`；后端正文按 `serde_json::Value` 透传，协议包不复制后端结构。夹具各一份。`PROTOCOL.md` 加一节「异地协同」，标「2026-11-23 定稿」。

### 8.4 网页组网向导

页面：「异地协同」视图（`web/build/j-collab.js`），在 `VIEWS` 里新增 `collab`。面板里连着的服务器有一台报 `collab.v1` 才显示入口。

**数据来源**：每台已连服务器 `GET /v1/info`（caps）、`GET /v1/sites`（含 `code`）；候选站点 `GET /v1/sites/<名>/collab/status`、`/collab/config`、`/collab/group`、`/dbnums`；broker 候选 `GET /v1/broker/status`。

**步骤**

1. **选工程**：把所有服务器上 `code` 非空、且所在服务器报 `collab.v1` 的站点按 `code`（去首尾空白、不分大小写）分组列出。已有组的工程（某个站点的 `collab/group` 非空）显示组名和成员数，进入「组状态」而不是向导；也可以「加成员」进向导（已有组模式）。
2. **勾成员**：列出该工程的全部站点（服务器 / 站点 / 后端是否在跑 / 后端是否支持）。至少勾 2 个。下列站点不可勾并写明原因：后端没在跑；后端 `collab_unsupported`；已经属于别的组（`collab/config` 里 `group_id` 不同）。
3. **指定 broker 主机**：从报 `broker.v1` 的服务器里单选一台（不必是成员所在服务器）；端口缺省 1883；`installed = false` 的不可选。`group_id` 缺省取工程代号小写，可改；与该 broker 上已有账号的 `group_id` 相同而工程不同时报冲突。
4. **每个成员定 location 与自有库**：
   - `location` 缺省 `<服务器标识>-<站点名>` 规范化（非标识字符换 `-`、截到 32 个）。
   - 自有库从该成员的 `/dbnums` 清单勾选。
   - `broker_host`：成员和 broker 在同一台服务器上取回环地址，否则取 broker 服务器在面板里的连接主机名；可改。
   - `advertise_base`：`http://<该成员服务器的连接主机名>:<该站点后端端口>`；可改。
5. **前置校验**（纯函数，`web-unit.js` 覆盖），不过不能进下一步：
   - `group_id`、每个 `location` 合标识格式；
   - `location` 不分大小写互不相同；
   - 每个成员的 `location_dbs` 内部不重复，成员之间两两不相交（报出重叠的库号和两个成员）；
   - 至少一个成员有自有库；
   - 所有成员的 `code` 相同（不分大小写）；
   - 同一台服务器上的成员 `advertise_base` 互不相同。
6. **生成密钥并逐台预检**：
   - 先在浏览器里生成 `shared_secret`（32 字节随机数的 hex，64 个字符）和 broker 口令（24 字节随机数的 hex），只放在页面内存里，不进 `localStorage`、不进日志。
   - 预检（只读，并发）：每个成员 `PUT collab/config`（`check_only: true`，带上刚生成的两个秘密，满足「首次必给」；不落盘）；broker 主机 `GET /v1/broker/status`（`installed = true`，`port_owner` 为空或就是本 broker）。任何一项失败，标在那一行，不能下发。
7. **下发并激活**（编排顺序）：
   1. 用第 6 步生成的两个秘密。
   2. broker 主机：`PUT /v1/broker/accounts`（`group_id`、口令）→ `POST /v1/broker/start`。任一步失败：整体停止，一个成员都不动。
   3. 所有成员并发，各自依次：`PUT /v1/sites/<名>/collab/config`（完整配置含两个秘密）→ `PUT /v1/sites/<名>/collab/group`（同一份组定义，`rev` = 旧值 + 1，`expect_rev` = 旧值或 `null`）→ `POST .../collab/test-broker` → `POST .../collab/activate`。
   4. 收敛等待：每 5 秒并发取各成员 `collab/status` 与 `collab/peers`，直到每个成员 `publisher.state` 与 `subscriber.state` 都是 `connected`、`peers.total = 成员数 − 1`、`warnings` 为空。120 秒还没收敛：标「未收敛」，自动取那几个成员的 `collab/doctor` 显示 fail / warn 项。
   
   每个成员一行进度，显示走到哪一步、失败在哪一步、错误的 `message`。

**失败与重试语义**

- 成员之间互不回滚：一个失败，其他照常。
- 「重试」只重做失败的那个成员，从它失败的那一步起。所有步骤幂等：同值重写配置没有副作用；对已激活的成员再 activate = 重新激活（连接参数没变沿用订阅）；`PUT group` 用同一 `rev` 重写不加号。
- 页面刷新或关闭以后，内存里的密钥没了：之后的重试和「加成员」都走**轮换**——重新生成两个秘密，重下发 broker 账号和全部成员配置，再逐个 activate。轮换期间消息会短暂验签失败，收敛后恢复。
- broker 步骤失败可以单独重试，成功后再继续第 3 步。

**组状态与操作**（组状态表）

- 数据：每 10 秒取各成员 `collab/status`、`collab/peers`；`doctor` 只在点开那一行或收敛失败时取。
- 每行：服务器 / 站点 / location / 自有库 / 中继状态（`active` + `intent`）/ 两条连接 / 对端滞后（`behind_count` 合计与最大 `lag`）/ 死信数 / 最近预检结果。
- 操作：
  - **停止**：全组成员 `POST collab/stop`。
  - **启动**：全组成员 `POST collab/activate`。
  - **推送** / **拉齐**：全组成员 `POST collab/push` / `collab/pull`。
  - **移出成员**：该成员 `POST collab/stop` → `DELETE collab/config` → `DELETE collab/group`；其余成员 `PUT collab/group`（去掉它，`rev` + 1）；提示「建议轮换密钥」，点了就走轮换。
  - **解散组**：全组成员 `stop` → `DELETE collab/config` → `DELETE collab/group`；broker 主机 `DELETE /v1/broker/accounts`。要输入组标识确认。
- 还原：打开页面时读所有同工程站点的 `collab/group`，按 `group_id` 归并、取 `rev` 最大的那份；成员之间 `rev` 不一致时那一行标「组定义不一致」，提供「以最新的覆盖」（对落后的成员 `PUT collab/group`）。

### 8.5 契约的可变与不可变

- 只加不改：以后加字段不破坏旧客户端；删字段、改名、改语义要发新能力名（`collab.v2`）。
- 后端错误码、代理错误码、能力名、主题格式、`relay.toml` 键名、`collab.json` 结构，以本节为准。实现中发现非改不可，先改本节、再改代码。

---

## 9. Boundaries

**Always**

- 秘密字段只写不回显（8 节约定）；日志里出现 broker 口令或共享密钥算缺陷。
- 控制接口按 TCP 对端判回环；下载必须带令牌。
- 外库（不在本站 `location_dbs` 里的库）只由中继写；本站自有库中继只读、只发。
- 每次改网页片段后重新拼装并检查；Rust 构建和测试只经构建锁脚本。

**Ask first**

- 改第 8 节的任何名字。
- M6 删除旧 `mqtt` 代码。
- 改 `scripts/stack/stack.ps1`（本规范假设不改）。
- 在真机上装 broker、改防火墙、开端口；推送；建问题单。

**Never**

- 把秘密写进 `DbOption.toml`、`collab.json`、`broker.json`、审计、任务输出、文档。
- 让控制接口在非回环来源下可用，或者给下载接口留「不配密钥放行」的路。
- 中继改写本站自有库文件。
- 代理代办防火墙规则。

---

## 10. Success Criteria

| 编号 | 标准 | 怎么验 |
|---|---|---|
| SC-1 同步时延 | A 的自有库提交一个新会话后，B 在 60 秒内落盘（`detect_interval_secs = 30`）；B 的增量队列在落盘后 30 秒内出现该库 | M3 本机双站点，连做 10 次，全部达标 |
| SC-2 配错能指出 | 库号重叠、location 重名、broker 口令错、共享密钥不一致四种，各自在 doctor 里对应项（8.1.9 末段）为 `fail`；出现后不超过 1 个 `manifest_interval_secs`，或对端 `push` 后 30 秒内 | M3 逐种构造 |
| SC-3 访问控制 | 非回环来源调 13 条控制路由，100% 回 403 `collab.loopback_only`；下载不带令牌、令牌过期、换文件名、换密钥，100% 回 403 | 后端接口测试 |
| SC-4 自恢复 | `intent = active` 时重启后端，60 秒内 `active = true`；`intent = stopped` 时重启，5 分钟内不激活 | 接口测试 + M3 |
| SC-5 秘密不外泄 | 用哨兵口令和哨兵密钥走完一遍向导，在所有 GET 应答、后端日志、代理日志、审计、`collab.json`、`broker.json` 里搜哨兵串，命中 0 次 | 接口测试 + 走查 |
| SC-6 写回不撞读 | 对同一外库连续落盘 200 次，期间后端文件监视与增量读取 0 次报错、0 次把 `.incoming` / `.bak.*` 当库文件入队 | M3 压测 |
| SC-7 CBA 兼容 | 压缩后克隆回原文件，字节完全相同；对 3 个不同大小的真库文件各做一次 | M1 单测 |
| SC-8 向导时长 | 2 台服务器 3 个成员，从点「下发并激活」到全部收敛 ≤ 120 秒 | 走查（模拟）+ 真机一次 |
| SC-9 局部重试 | 一个成员失败、重试成功的全过程中，其他成员的 `activated_at` 不变 | 走查 |
| SC-10 broker 托管 | 代理重启后 10 秒内 broker 恢复（`desired = running` 时）；整包升级前后 broker 各停起一次；端口被占时 start 回 409 且 `run\broker\` 下文件不变 | 代理测试 + 真机一次 |
| SC-11 兼容 | 现有测试不改全过；老面板连新代理照常；新面板连老代理不出入口；后端不带特性时代理回 501 `collab_unsupported` | 现有测试、网页单测、代理测试 |
| SC-12 门禁 | `scripts/mission-gate.ps1` 带 `collab_relay` 编过；发布包里 `aios-database.exe` 带协同路由 | 门禁一次、发布包冒烟 |

---

## 11. Out of Scope

- 台账查看、健康矩阵、告警中心（加固分支 `monitor/` 约 6700 行）；拓扑图与同步实况已另立 `specs/047-collab-topology-live/spec.md`。
- MQTT 的 TLS；面板到代理、代理到后端的加密。
- 桌面端（gpui）的协同面板：照房间页先例只做网页。
- 与还在跑旧协同包（plant-web-server）的站点混组；旧格式消息的兼容。
- 一个站点同时属于多个组；一个组跨多个工程代号。
- 多台 broker、broker 集群、broker 桥接。
- 每成员独立 broker 账号（这一版每组一个账号，成员之间不能互相限权）。
- 自动放行防火墙；自动发现服务器。
- 外库副本只读属性的批量清除（移出成员后的善后，写进安装说明）。

---

## 12. 风险

| 编号 | 风险 | 怎么压住 |
|---|---|---|
| R1 | 写回库文件与后端读文件相撞：落盘两次 rename 之间文件短暂不存在，文件监视落定只有 350 毫秒 | M3 专门压（SC-6）；不够就让中继落盘期间登记「正在写」，文件监视跳过该文件；`.incoming`、`.bak.*` 不当库文件 |
| R2 | CBA 格式兼容：两边 `dpcsync` rev 不同，未做字节对比 | M1 先写往返测试（SC-7）；组内各成员版本一致（向导显示 `backend_version`，不一致标黄） |
| R3 | 明文传输：口令与密钥经面板在局域网明文下发 | 与面板令牌同级别；写进安装说明；不入任何持久化的地方 |
| R4 | 后端端口要对其他成员开放才能下载 CBA | 预检 `advertise.self`；向导给防火墙命令 |
| R5 | 激活首次建索引慢，代理转发超时 | activate 超时 120 秒；超时后页面改为轮询 `status` 判结果 |
| R6 | 一组共用一个 broker 账号，组内某成员泄露口令就能冒充别的成员 | 签名兜底（冒充要同时有共享密钥）；单独账号放进以后 |
| R7 | 轮换密钥期间验签短暂失败，产生 `rejected` 记录和 doctor 红项 | 收敛判据等轮换完成；`peers.signature` 只看最近一份清单 |
| R8 | 工作量：后端移植约 1 万行 | M1 只搬、少改；改动点集中在配置、路径、主题三处 |
| R9 | 别的工作线也在改 `server.rs`、网页片段、`Cargo.toml` | 小步提交；`dashboard.html` 只由拼装脚本生成 |

---

## 13. 与别的规范和文档的关系

- **042（多站点）**：带站点路径与默认站点规则照用；`SiteSummary` 只加 `code`。
- **045（服务守护）**：后端被守护重启后，中继按 8.1.14 自恢复；守护不认识中继。
- **ADR-105**：D1–D4、D6 里与持久层、进程边界、主题、配置位置有关的决定。
- **ADR-069**：`/api/v1/setup/*` 的回环限定已放开；协同控制接口单独按回环限定，不受它影响。
- **CONTEXT.md**：协同组、成员站点、中继、自有库、外库副本、对账清单六个词条。
