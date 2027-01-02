# 部署面板 ↔ stack 代理 · 线上协议（`schema = 1`）

- 依据：`output\gui-20261112\REMOTE-ACCESS-DESIGN.md` 第 4 节（2026-11-12 20:08 批准，第 10 节 14 条全按推荐）。本文是正式版，**和设计有出入的地方以本文为准**，出入逐条列在第 9 节，正文里用「〔出入〕」标出。
- 类型：`tools\deploy-dash\deploy-dash-proto\src\*.rs`（Rust 名字就是本文的名字）。服务端实现：`tools\deploy-dash\deploy-agent`。
- 样例：每个端点一份 `tests\fixtures\*.json`，也以常量暴露在 `deploy_dash_proto::fixtures::*`；单测把每份解析成类型再序列化回去，必须逐字段相等（`tests\fixtures.rs`）。
- 规矩：**只加字段不改版本**；改含义、删字段才把 `schema` 加一。2026-11-12 20:40 起冻结（类型名和字段只加不改）。
- 22:0x 只加（`schema` 仍是 1）：摘要的 `stack` 多 `first_run`、`lock_command`（3.3）；模拟数据的 `/v1/ping` 能冒充别的协议版本（6.7）；夹具多一份 `status-summary-starting.json`。
- 2026-11-19 只加（`schema` 仍是 1，Spec 038）：新端点 `GET /v1/rooms`（6.11）；`caps` 多 `rooms`（3.2）；状态的 `backend` 多 `room_generation`（3.3）；夹具多一份 `rooms.json`。
- 2026-11-19 只加（`schema` 仍是 1，Spec 042）：新端点 `GET /v1/sites` 和带站点的路径写法 `/v1/sites/<名字>/…`（6.12）；新建站点 `POST /v1/sites`、向导缺省值 `GET /v1/sites/new-defaults`、任务种类 `create_site`（6.12.1）；能力名 `sites.v1`；错误码 `site_not_found`、`site_exists`、`site_code_taken`、`site_port_conflict`、`site_dir_exists`、`site_name_invalid`、`site_path_too_long`、`upgrading`；夹具多 `sites.json`、`site-new-defaults.json`、`site-create-request.json`、`site-create-accepted.json`。
- 2026-11-19 只加（`schema` 仍是 1，Spec 041）：`jobs_summary.rows[]` 的 `state` 多 `held`，行上平铺一组可缺省的格子（库类型、会话区间、来源、在等谁、节点带出、系统库进度、入库进度），`task_id` 开始填；`jobs_summary` 多 `recent`、`done_24h`（3.3）；夹具多一份 `jobs-summary-progress.json`。
- 2026-11-20 只加（`schema` 仍是 1，Spec 042）：已有的站点改配置时对照别的站点（6.12.2）；`ConfigSummary` 多 `project_name_locked`（6.3）；错误码 `site_name_readonly`；`PUT /v1/config/services`、`PUT /v1/config/project` 多几种 409（`site_port_conflict`、`site_exists`、`site_code_taken`、`site_name_readonly`）。
- 2026-11-20 定稿（Spec 042，T023）：多站点这一组名字在规范和计划里原来标的是「提议」——6.12–6.12.2 的路径、类型名、字段、错误码，能力名 `sites.v1`，任务种类 `create_site`。真机验收过了（`specs\042-deploy-dash-multi-site\acceptance\t022-report.md`），用户确认照现在的名字定稿，一个没改；这几节反引号里的类型名、带下划线的字段名和错误码、能力名，一共 53 个，逐个到 proto 和代理的源码里找过，都找得到。从此和别的部分一样守上面那条规矩，只加不改。同一天 6.4.1 补了一句说明（`projects[].code` 是三位工程代码，不是整数的工程代号），接口没动。
- 2026-11-20 只加（`schema` 仍是 1，Spec 043）：`jobs_summary.rows[]` 的行上多一格可缺省的 `waiting_on_link`（排着的行在等库连接，3.3）。
- 2026-11-20 只加（`schema` 仍是 1，Spec 043）：行上的 `progress` 多两格可缺省的 `dependency_done`、`dependency_total`（目录依赖已写成 / 总笔数，3.3）。
- 2026-11-20 只加（`schema` 仍是 1，Spec 043）：`services[].reason_code` 多 `db_disconnected`（后端有应答、只是连不上数据库；老面板读成 `Unknown`），这时后端那一格仍是 `bad`、`backend` 仍是 `null`，`jobs_summary` 照常给（3.3）。
- 2026-11-21 文档追上实现（`schema` 仍是 1，接口没动）：升级签名照 `73ea7e28e`（2026-11-16）的做法写清——有升级密钥才验，没有时看 `[upgrade] require_key`，缺省 `false` 只凭令牌（第 1 节的鉴权和 403、第 2 节和第 5 节表里的「要签名」、5.1 第 6 条、6.8、6.9、第 9 节第 28 条）；6.12 补上免令牌模式下带站点路径的说法；6.4 和第 1 节的 403 写明路径不在 `browse_roots` 里时用的错误码；6.10 写明整包升级以后免令牌还留不留。
- 2026-11-22 只加（`schema` 仍是 1，Spec 045）：服务守护——快照多一节可缺省的 `watchdog`（3.3）；新端点 `GET` / `PUT /v1/watchdog`、`POST /v1/watchdog/resume`（6.13）；能力名 `watchdog.v1`（3.2）；审计动作 `watchdog.set`、`watchdog.resume`、`watchdog.restart`、`watchdog.pause`（第 7 节）；模拟故障多 `database_exit`、`backend_exit`、`frontend_exit`、`rs_server_start_fail`（6.6）；夹具多一份 `watchdog.json`。这一组名字照规范附录 A，动手前列给用户看过、照现在的写，规范 045 验收以后定稿。
- 2026-11-22 定稿（Spec 045，检查点 G）：服务守护这一组名字在规范里原来标的是「提议」（附录 A）——6.13 的路径、类型名、字段和取值，能力名 `watchdog.v1`，审计动作 `watchdog.*`，模拟故障名，夹具 `watchdog.json`。成功标准逐条对过（`specs\045-deploy-dash-service-watchdog\acceptance\success-criteria.md`；守护在本机的沙盒安装上验过，见同目录的 `watchdog-report.md`），用户确认照现在的名字定稿，一个没改；6.13 和上面那条修改记录反引号里的名字，一共 100 个，逐个到 proto、代理、面板和网页的源码里找过，都找得到。从此和别的部分一样守上面那条规矩，只加不改。开机自启要重启机器的那部分验收还没做，它不碰协议。同一天第 7 节的安装类子命令补上 `install-boot-start`（和另外三个一样缺省只打印、加 `--apply` 才执行），接口没动。
- 2026-11-23 定稿（Spec 046）：异地协同——`SiteSummary` 多可缺省的 `code`（6.12）；能力名 `collab.v1`、`broker.v1`（3.2）；`/v1/collab/*` 转发、`/v1/collab/group`、`/v1/broker/*`（6.14）；错误码 `collab_unsupported`、`broker_not_installed`、`broker_port_taken`；夹具 `collab-forward.json`、`collab-group.json`、`collab-group-put.json`、`broker-status.json`、`broker-start.json`、`broker-account-put.json`、`broker-account-delete.json`。名字以规范 046 第 8.3 节为准。
- 2026-11-24 只加（`schema` 仍是 1，Spec 047）：能力名 `collab.activity.v1`（3.2，每个站点都报）；`GET /v1/collab/activity`（6.14，查询参数 `recent`，超时 10 秒，不记审计，应答 `data` 同规范 047 第 4.1 节）；夹具 `collab-activity.json`。
- 2026-12-04 只加（`schema` 仍是 1）：同步记录（中继事件）——能力名 `collab.events.v1`（3.2，每个站点都报）；`GET /v1/collab/events`（6.14，查询参数 `limit`、`kind`、`dbnum`、`peer`、`before`、`after` 原样转发，超时 10 秒，不记审计，应答 `data` 是 `{ events, oldest_id, limit }`）。没有夹具。
- 2026-11-26 只加（`schema` 仍是 1，ADR-109）：数据管理——新端点 `/v1/db/*`（6.15）；能力名 `db.v1`、`db.write.v1`（3.2）；错误码 `db_write_disabled`（403）；审计动作 `db.query`、`db.write`（第 7 节）；`agent.toml` 多 `db_write`（缺省 `true`）；夹具 `db-info.json`、`db-tables.json`、`db-table.json`、`db-records.json`、`db-count.json`、`db-record.json`、`db-query-request.json`、`db-query.json`、`db-query-parse-error.json`、`db-write-request.json`。
- 2026-11-26 只加（`schema` 仍是 1，ADR-108）：新端点 `GET /v1/project`、`GET /v1/project/elements`（6.16）；任务种类 `reinit_meta`（5.1）；`caps` 多 `project`（3.2）；队列行的 `pause_release` 多一个取值 `manual_reinit`（人工点名的必备数据重新初始化，增量同步暂停时照样执行）；夹具多两份 `project-meta.json`、`project-elements.json`。
- 2026-12-16 增加只读 `GET /v1/increment-view` 和能力 `increment_view`（6.20），复用 `NameDiffView` 外层结构，`schema` 仍是 1。
- 2026-11-27 只加（`schema` 仍是 1）：新端点 `GET /v1/name-diff`（6.17，名称口径：同一个库里名称相同就是同一个构件，网页「增量任务」页的「按名称」一档用）；`caps` 多 `name_diff`（3.2）；夹具多一份 `name-diff.json`。
- 2026-11-26 只加（`schema` 仍是 1，ADR-110）：状态的 `backend` 多三格可缺省的 `essential_verdict`、`essential_reason`、`essential_counts`（必备数据启动入库的结论，3.3）；队列行的 `pause_release` 多一个取值 `startup`（后端启动那一轮把必备数据库追到文件的最新会话，增量同步暂停时照样出队）。自动升级（6.8）换完文件、起服务以后的检查在 `essential_verdict = loading` 时接着等、`failed` 时不算通过。
- 2026-12-01 只加（`schema` 仍是 1，元数据规则库迁移）：新增站点作用域端点组 `/v1/meta-rules/*`（及 `/v1/sites/<名字>/meta-rules/*`），代理转发至对应站点 `rs-server` 的 `/api/v1/meta-rules/*`（附带 `X-Internal-Rules-Token` 与 `X-Operator`）；其中 `PUT /v1/meta-rules/sets/<id>/import-excel` 请求体上限 16 MiB、`PUT /v1/meta-rules/sets/<id>/import-dn` 请求体上限 2 MiB、`PUT /v1/meta-rules/sets/<id>/import-dq-material` 请求体上限 8 MiB，免令牌模式下所有 `/v1/meta-rules/*` 均须令牌；第二阶段新增 `GET /v1/meta-rules/sets/<id>/dq-materials`、`PUT`/`DELETE /v1/meta-rules/sets/<id>/dq-materials/<item_id>` 与 `PUT /v1/meta-rules/sets/<id>/import-dq-material`。
- 2026-12-02 只加（`schema` 仍是 1）：新端点 `GET /v1/rule-check/overview`（6.19，只读汇总后端 4 条规则目录端点与站点 `rule_check.toml` 外置配置状态）；`caps` 多 `rule_check`（3.2）；夹具多一份 `rule-check-overview.json`。
- 2026-12-03 只加（`schema` 仍是 1）：`jobs_summary.failures_24h[]` 多可缺省的 `id`（后端失败记录的编号，3.3）；`GET /v1/db-hex` 写进本文（6.18），多查询参数 `failure_id`、`view`，应答多 `source`、`failure_id`、`captured_at`、`note`。老代理、老后端、老面板都照旧能用。
- 文中主机一律写 `<服务器地址>`，没有真实地址、口令、令牌。

---

## 1. 通用约定

| 项 | 约定 |
|---|---|
| 传输 | HTTP/1.1，明文（第一版只在局域网用；TLS 留口，见设计第 6 节）。**每个连接一个请求**，应答一律 `Connection: close` |
| 编码 | `application/json; charset=utf-8`；字段名下划线小写；枚举值下划线小写 |
| 版本 | 每个应答顶层带 `schema`（整数，现在是 1）和 `agent_version`（`0.1.0`）。客户端不认识的 `schema` 按「版本对不上」提示 |
| 时间 | ISO 8601 带时区：`2026-11-12T19:20:03+08:00`。日志行的时刻另用 `HH:MM:SS.mmm`（代理收到那一行的本地时间） |
| 没有的值 | `null` 或空串，**不用 0 冒充**（进程不在时 `cpu_pct` 是 `null`、`pid` 是 0） |
| 未知字段 | 客户端一律忽略（serde 缺省就是） |
| 未知取值 | proto 的每个枚举都有 `Unknown` 兜底（`#[serde(other)]`），新代理多出来的取值不会让老面板整份解析失败 |
| 鉴权 | 除 `GET /v1/ping`、`POST /v1/auth/login`、`OPTIONS` 与内嵌面板静态页外都要 `Authorization: Bearer <会话令牌>`（通过 `POST /v1/auth/login` 传 `{ "username", "password" }` 获取，默认管理员账号密码为 `admin` / `admin`，可在 `agent.toml` `[auth]` 配置或 `PUT /v1/auth/password` 修改；另支持 `POST /v1/auth/logout` 退出注销与 `GET /v1/auth/me` 查询当前账号）。不带、带错一律 401，不区分（`no_auth = true` 时仅只读 `GET` 放行，写接口仍须登录；读盘的 `/v1/fs/probe`、`/v1/e3d/*` 和数据管理的 `/v1/db/*` 照旧要令牌，见 6.10、6.15）。涉及升级与程序推送的接口，服务器上有升级密钥（`upgrade.key`）时还须校验 HMAC-SHA256 签名头；没有密钥时看 `agent.toml` 的 `[upgrade] require_key`：缺省 `false` 只凭登录会话，`true` 一律拒绝（见第 6.8 节） |
| 客户端标识 | `X-Client: <计算机名>\<用户名>`：只进审计和任务的 `by`，不参与鉴权；代理去掉控制字符、截到 128 个字 |
| `Host` | 代理按它拼快照里的网页地址（第 3.3 节）；没有就用连接的本地地址 |
| 请求体 | 缺省上限 1 MiB；`PUT /v1/upgrade/sessions/<id>/blobs/<sha256>` 上限 **8 MiB**；`PUT /v1/services/upload` 上限 **4 MiB**。必须带唯一 `Content-Length`（重复 `Content-Length` → 400）；**不收分块**（`Transfer-Encoding` → 411）。请求头最大 16 KB（→ 431） |
| 缓存 | 应答都带 `Cache-Control: no-store` |

### 1.1 状态码

| 码 | 什么时候 |
|---|---|
| 200 | 正常 |
| 201 | 创建成功（`POST /v1/upgrade/sessions`） |
| 202 | 收下了（任务、新建站点、`/v1/refresh`、队列开关没等到确认、能取消的阶段里取消任务） |
| 304 | `GET /v1/status?since=<seq>` 等满长轮询、`seq` 还没变（**没有体**） |
| 400 | 请求认不出、参数不对（`bad_request`、`bad_manifest`）；新站点的名字不合法（`site_name_invalid`）、文件夹路径太长（`site_path_too_long`，6.12.1） |
| 401 | 令牌不对或没带（`unauthorized`），带 `WWW-Authenticate: Bearer realm="deploy-agent"` |
| 403 | 升级/推包被拒绝：要求密钥（`require_key = true`）而未生成升级密钥（`upgrade_disabled`）、指纹不匹配（`upgrade_key_mismatch`）、随机数失效（`upgrade_nonce`）、签名错误（`upgrade_signature`）、渠道或 `dirty` 策略拒绝（`channel_refused`）；读盘的路径不在 `browse_roots` 里（`/v1/fs/probe`、`/v1/e3d/*`，错误码是 `bad_request`，见 6.4）；数据管理的写模式被这台代理关掉（`db_write_disabled`，6.15） |
| 404 | 没有这个端点 / 任务（`not_found`）；非 mock 身份下的 `/v1/debug/*` 也是 404；会话不存在或过期（`session_state`）；内容不在清单中（`not_in_manifest`）；带站点的路径里没有这个站点（`site_not_found`，6.12） |
| 405 | 端点在、方法不对（`method_not_allowed`），带 `Allow` |
| 409 | 忙（`busy`，带 `busy_job_id`）、危险操作没带 `confirm`（`confirm_required`）、有服务在跑或状态未就绪不许改配置（`services_running`）、后端没在跑（`backend_down`）、后端拒绝（`rejected`）、非发布包（`not_managed`）、会话状态不符（`session_state`）、分块偏移不匹配（`offset_mismatch`，同时返回 `have` 与 `ErrorBody` 字段）、无备份可回滚（`nothing_to_rollback`）、代理种类不匹配（`agent_kind_mismatch`）；新建站点被拒绝：重名（`site_exists`）、工程代号被用了（`site_code_taken`）、端口冲突（`site_port_conflict`）、文件夹已经在了（`site_dir_exists`）、正在升级或换回（`upgrading`，带 `busy_job_id`），见 6.12.1；已有的站点改配置被拒绝：端口撞了别的站点（`site_port_conflict`）、工程名或工程代号和别的站点重了（`site_exists`、`site_code_taken`）、建好的站点换工程名（`site_name_readonly`），见 6.12.2；异地协同：发布包里没有 mosquitto（`broker_not_installed`）、broker 端口被别的进程占着（`broker_port_taken`）、还没有 broker 账号就启动（`rejected`）、组定义或站点快照不符（`collab.conflict`）、最后一名成员不能普通移出（`collab.last_member`）、中继归属或状态不符（`collab.broker_conflict`），见 6.14 |
| 411 / 413 / 431 | 分块请求体 / 体太大 / 头太大 |
| 422 | 升级分块收齐但 SHA-256 校验失败（`hash_mismatch`），服务端会删除 `.part` |
| 428 | 缺少协同操作前置条件（`collab.precondition_required`），请核对代理和后端版本，见 6.14 |
| 501 | 这一版不支持（`not_supported`）：后端不支持单独停服务时，或非可安全中断阶段的取消任务；只对默认站点开放的接口带着别的站点来（6.12）；只管默认站点一个的代理收到新建站点的两个接口（6.12.1）；后端没有异地协同（`collab_unsupported`，6.14） |
| 503 | 代理刚起、还没有第一份快照（`not_ready`） |
| 504 | `/v1/fs/probe` 5 秒没探完（掉线的网络盘）；`/v1/e3d/projects` 10 秒、`/v1/e3d/mdbs` 60 秒没读完 |
| 507 | 磁盘空间不足（`disk_full`）：升级放不下，或者新建站点时拷不下一份程序 |

### 1.2 错误体 `ErrorBody`

所有非 2xx（304 除外）的应答体：

```json
{ "schema": 1, "agent_version": "0.1.0", "error": "busy", "message": "另一个任务（17）在跑，等它结束再操作", "busy_job_id": 17 }
```

`error` 取值见 `deploy_dash_proto::error_code`（`unauthorized`、`bad_request`、`not_found`、`method_not_allowed`、`busy`、`confirm_required`、`services_running`、`backend_down`、`rejected`、`payload_too_large`、`headers_too_large`、`not_supported`、`not_ready`、`internal`、`collab_unsupported`、`broker_not_installed`、`broker_port_taken`、`db_write_disabled`、`version_mismatch`）、`deploy_dash_proto::upgrade_error_code`（`upgrade_disabled`、`upgrade_key_mismatch`、`upgrade_nonce`、`upgrade_signature`、`channel_refused`、`bad_manifest`、`not_managed`、`session_state`、`not_in_manifest`、`offset_mismatch`、`hash_mismatch`、`disk_full`、`nothing_to_rollback`、`agent_kind_mismatch`）及 `deploy_dash_proto::site_error_code`（`site_not_found`、`site_exists`、`site_code_taken`、`site_port_conflict`、`site_dir_exists`、`site_name_invalid`、`site_path_too_long`、`upgrading`、`site_name_readonly`，另有和升级共用的 `disk_full`、`not_managed`；见 6.12、6.12.1、6.12.2）。`message` 是给人看的中文，可以直接显示。`409 offset_mismatch` 同时返回 `ErrorBody` 字段和 `UpgradeBlobAck` 字段（`have`、`complete`、`sha256`、`schema`、`agent_version`）。〔出入〕设计稿 409 的体只有 `{ "busy_job_id" }`，这里统一成 `ErrorBody`。

### 1.3 游标（日志、提示、任务输出共用）

- 行号从 1 起，每个来源各自单调递增。
- 请求 `after=<n>`：要 `n` **之后**的行（`n` 是客户端手里最后一行的行号；从头要传 0）。
- 应答 `next`：这次给到的最后一行的行号；没有新行时等于 `after`。下次原样当 `after` 传回来。
- `reset: true`：客户端先清空这个来源再填。三种情况：`after` 比环里最老的一行还老（离线太久，`dropped` = 中间丢了几行）；`after` 比最新的还新（代理重启过，编号从头来了）；没给 `after`（给最后 `max` 行）。
- `more: true`：环里还有更新的行（受 `max` 限制没给完），马上再要一次。
- `oldest` / `newest`：环里最老、最新一行的行号（空环都是 0）。
- 代理重启后编号从头来；`instance` 变了也说明重启过。

〔出入〕设计稿只写了「`after` 比最老的还老 → `reset`」；`next` 的确切含义、`more`、`oldest`、`newest`、「没给 `after` 给最后几行」是这里定的。

### 1.4 长轮询

- 状态：`GET /v1/status?since=<seq>`，`since` 等于当前 `seq` 时挂着，`seq` 一变马上回（实现：事件进来后攒 30 毫秒再发布，发布后挂着的请求立刻醒；单测要求从事件到应答 < 100 毫秒）；25 秒还没变回 304。`since` 和当前不等（包括比当前大：代理重启过）→ 马上回。
- 日志：`GET /v1/logs?...&wait=<秒>`（0–25，缺省 0 = 不等）。`after` 等于该来源最新行号时挂着，来新行就回；到点回空的 `lines`（200，不是 304）。〔出入〕设计稿说「`after` 等于 `next` 时挂最多 25 秒」，这里改成显式的 `wait`，免得只想看一眼的请求被挂住。
- 同一个客户端对一台代理同时最多需要一个状态长轮询；代理最多同时处理 128 个连接。

---

## 2. 端点一览

| 方法 路径 | 作用 | 应答类型 | 夹具 |
|---|---|---|---|
| `GET /v1/ping` | 探活、版本协商（**不要令牌**） | `Ping` | `ping.json` |
| `GET /v1/info` | 代理和这套部署的静态信息 | `AgentInfo` | `info.json` |
| `GET /v1/sites` | 这台机器上的站点（6.12）〔新增〕 | `SiteList` | `sites.json` |
| `GET /v1/sites/new-defaults` | 新建站点向导的缺省值（6.12.1）〔新增〕 | `NewSiteDefaults` | `site-new-defaults.json` |
| `POST /v1/sites` | 新建一个站点（6.12.1）〔新增〕 | 202 `SiteCreateAccepted`；只校验时 200 `SiteCreateChecked` | `site-create-request.json`（请求）、`site-create-accepted.json` |
| `GET /v1/status?since=&summary=` | 状态快照（长轮询） | `StatusSnapshot` / `StatusSummary` | `status.json`、`status-summary.json` |
| `GET /v1/logs?source=&after=&max=&wait=` | 日志增量（`/v1/logs/<源>` 同义） | `LogsResponse` | `logs.json` |
| `GET /v1/notices?after=&max=` | 提示（面板的 `UiEvent::Notice`）〔新增〕 | `NoticesResponse` | `notices.json` |
| `POST /v1/jobs` | 下命令 | 202 `JobAccepted` | `job-request.json`（请求）、`job-accepted.json` |
| `GET /v1/jobs?limit=20` | 最近的任务（新的在前，重启后读回） | `JobList` | `jobs.json` |
| `GET /v1/jobs/<id>` | 一个任务 | `JobDetail`（任务字段平铺在顶层） | `job.json` |
| `GET /v1/jobs/<id>/output?after=&max=` | 任务输出增量 | `JobOutput` | `job-output.json` |
| `POST /v1/jobs/<id>/cancel` | 取消（仅升级类任务在 `wait_idle` 阶段、新建站点任务在拷程序的阶段可取消，其余 501） | 202 `OkResponse` / 501 | — |
| `POST /v1/queue/pause`、`/v1/queue/resume` | 增量同步关 / 开 | `QueueSwitch` | `queue-switch.json` |
| `GET /v1/dbnums` | 库列表 | `DbnumList` | `dbnums.json` |
| `GET /v1/rooms?fresh=` | 房间清单（按需读，不进状态轮询）〔新增〕 | `RoomList` | `rooms.json` |
| `GET /v1/project` | 必备数据库的状态表（按需读，不进状态轮询）〔新增〕 | `ProjectMeta` | `project-meta.json` |
| `GET /v1/project/elements?dbnum=&noun=&q=&start=&limit=` | 必备数据库在库里的元素一页（免令牌模式也要令牌）〔新增〕 | `MetaElementPage` | `project-elements.json` |
| `GET /v1/name-diff?dbnum=&a=&b=&from=&refno=&category=&unchanged=&rows=&limit=&cursor=` | 名称口径的结果：一批增量、两个会话之间、或以上一次提资为基准（按需读，不进状态轮询）〔新增〕 | `NameDiffView` | `name-diff.json` |
| `GET /v1/increment-view?dbnum=&site=&since=&until=&by_name=&by_unit=&ignore_coordinate_roundoff=&cursor=&limit=` | 按库、SITE、保存时间、名称和最小交付单元筛选增量 | `NameDiffView` | 模拟站点内置 |
| `GET /v1/db-hex?dbnum=&extent=&page=&offset=&length=&reason=&failure_id=&view=` | 失败库的二进制 Hex 排查：按失败记录看失败时保存的字节，或读当前文件（按需读，免令牌模式也要令牌，6.18）〔新增〕 | 后端的 `DbHexDump` 原样转回 | — |
| `GET /v1/rule-check/overview` | 规范校验只读概览：4 引擎规则目录与 `rule_check.toml` 查找/解析状态（6.19）〔新增〕 | `RuleCheckOverviewReply` | `rule-check-overview.json` |
| `GET /v1/config` | 配置摘要（白名单字段） | `ConfigSummary` | `config.json` |
| `PUT /v1/config/project` | 改 `[project]`，然后自动 `doctor` | 202 `JobAccepted` | `configure-request.json`（请求） |
| `PUT /v1/config/services` | 改服务端口与 `loopback_only` / `stack.name` / 房间开关与关键字，同步 `work\*\DbOption.toml` | 200 `OkResponse` | — |
| `GET /v1/services/versions` | 查询四服务已安装 / 暂存 / 备份版本 | JSON | — |
| `PUT /v1/services/upload` | 分块推包到单服务暂存区（上限 4 MiB，**有升级密钥时要 `svc_push` HMAC 签名**） | JSON | — |
| `POST /v1/services/compare-path` | 对比服务端允许目录内路径版本，可选暂存（**有升级密钥时要 `svc_push` HMAC 签名**） | JSON | — |
| `POST /v1/services/stage-clear` | 清空单服务暂存区（**有升级密钥时要 `svc_push` HMAC 签名**） | 200 `OkResponse` | — |
| `POST /v1/services/upgrade` | 应用单服务升级并健康检查（失败回滚，**有升级密钥时要 `svc_push` HMAC 签名**） | JSON | — |
| `POST /v1/services/rollback` | 回滚单服务到最近一次备份（**有升级密钥时要 `svc_push` HMAC 签名**） | JSON | — |
| `GET /v1/upgrade/inventory?files=0\|1` | 自动升级：查看当前已装版本、文件清单与密钥指纹 | `UpgradeInventory` | `upgrade-inventory.json` |
| `POST /v1/upgrade/nonce` | 自动升级：领一次性随机数（两分钟有效） | `UpgradeNonce` | `upgrade-nonce.json` |
| `POST /v1/upgrade/sessions` | 自动升级：开一个会话 | 201 `UpgradeSessionCreated` | `upgrade-session-created.json` |
| `GET /v1/upgrade/sessions/<id>` | 自动升级：查看会话状态与缺失列表 | `UpgradeSession` | `upgrade-session.json` |
| `PUT /v1/upgrade/sessions/<id>/manifest` | 自动升级：交清单（**有升级密钥时要 `manifest:<id>` HMAC 签名**） | `UpgradeSession` | `upgrade-manifest.json`、`upgrade-session.json` |
| `PUT /v1/upgrade/sessions/<id>/blobs/<sha256>?offset=<n>` | 自动升级：分块传内容（上限 **8 MiB**） | `UpgradeBlobAck` | `upgrade-blob-ack.json` |
| `GET /v1/upgrade/history?limit=10` | 自动升级：最近升级 / 换回历史 | `UpgradeHistory` | `upgrade-history.json` |
| `GET /v1/fs/probe?path=` | 探服务器上的一个路径 | `FsProbe` | `fs-probe.json` |
| `GET /v1/e3d/projects?root=` | E3D 根目录下认得出的工程（创建站点的下拉框） | `E3dProjectList` | `e3d-projects.json` |
| `GET /v1/e3d/mdbs?root=&project=` | 一个工程系统库里的 MDB | `E3dMdbList` | `e3d-mdbs.json` |
| `POST /v1/refresh` | 马上采一次样（`Command::RefreshNow`）〔新增〕 | 202 `OkResponse` | `refresh.json` |
| `GET /v1/watchdog` | 服务守护：快照里那一节加最近 20 次自动重启（6.13）〔新增〕 | `WatchdogResponse` | `watchdog.json` |
| `PUT /v1/watchdog` | 服务守护的开关（6.13）〔新增〕 | `WatchdogResponse` | — |
| `POST /v1/watchdog/resume` | 恢复一个暂停了自动重启的服务（6.13）〔新增〕 | `WatchdogResponse` | — |
| `POST /v1/debug/fault` | 注入故障（**只 mock**） | `DebugResponse` | `debug-fault.json`（请求）、`debug-response.json` |
| `POST /v1/debug/fixture` | 切固定场景（**只 mock**）〔新增〕 | `DebugResponse` | `debug-fixture.json`（请求） |
| `GET /v1/collab/status` 等 | 异地协同：转给本机后端（6.14）〔新增〕 | `CollabForward` | `collab-forward.json` |
| `GET /v1/collab/activity?recent=` | 异地协同实况：转给本机后端（6.14）〔新增〕 | `CollabForward` | `collab-activity.json` |
| `GET /v1/collab/events?…` | 某一成员的同步记录（中继事件）：转给本机后端（6.14）〔新增〕 | `CollabForward` | — |
| `GET /v1/collab/group` | 站点的协同组定义（6.14） | JSON（`group` 是 `CollabGroup`） | `collab-group.json` |
| `POST /v1/collab/management` | 预留、复核、按计划执行、释放或查询回执（6.14） | `CollabForward` | — |
| `GET /v1/broker/status` | 这台机器上的 mosquitto（6.14）〔新增〕 | `BrokerStatus` | `broker-status.json` |
| `POST /v1/broker/start`、`POST /v1/broker/stop` | 拉起 / 停下 broker（6.14）〔新增〕 | `BrokerStatus` | `broker-start.json`（start 的请求） |
| `GET /v1/broker/accounts` | 机器上的托管账号（6.14） | JSON | — |
| `POST /v1/broker/management` | 复核和变更托管账号（6.14） | JSON | — |
| `GET /v1/db/info` | 数据管理：库版本、ns/db、只读账号、能不能写（6.15）〔新增〕 | `DbInfo` | `db-info.json` |
| `GET /v1/db/tables` | 数据管理：表清单（6.15）〔新增〕 | `DbTables` | `db-tables.json` |
| `GET /v1/db/table?name=` | 数据管理：一张表的字段与索引（6.15）〔新增〕 | `DbTableInfo` | `db-table.json` |
| `GET /v1/db/records?table=&start=&limit=&order=&dir=&filter=` | 数据管理：一页记录（6.15）〔新增〕 | `DbRecordsPage` | `db-records.json` |
| `GET /v1/db/count?table=&filter=` | 数据管理：总数（6.15）〔新增〕 | `DbCount` | `db-count.json` |
| `GET /v1/db/record?id=` | 数据管理：一条记录（6.15）〔新增〕 | `DbRecord` | `db-record.json` |
| `POST /v1/db/query` | 数据管理：用只读账号执行 SurrealQL（6.15）〔新增〕 | `DbQueryResult` | `db-query-request.json`（请求）、`db-query.json`、`db-query-parse-error.json` |
| `POST /v1/db/write` | 数据管理：写模式，用 root 执行，要 `confirm`（6.15）〔新增〕 | `DbQueryResult` | `db-write-request.json`（请求） |
| `POST /v1/db/migration/connect` | 校验另一个库的只读账号，申请内存会话（6.15.1） | `DbMigrationConnected` | `db-migration-connected.json` |
| `POST /v1/db/migration/compare` | 比对源库和当前站点库（6.15.1） | `DbMigrationPlan` | `db-migration-plan.json` |
| `POST /v1/db/migration/preflight` | 检查操作、关联关系与校审附件（6.15.1） | `DbMigrationChecked` | — |
| `POST /v1/db/migration/start` | 复核计划，确认后提交迁移（6.15.1） | `JobAccepted` | `db-migration-accepted.json` |
| `POST /v1/db/migration/verify` | 迁移后复查目标数量和孔洞接口（6.15.1） | `JobDetail` | — |
| `POST /v1/db/migration/disconnect` | 释放会话和计划（6.15.1） | `OkResponse` | `refresh.json` |

错误体样例：`error-busy.json`、`error-unauthorized.json`。路径常量：`deploy_dash_proto::paths::*`。

上表的路径都不带站点，指的是默认站点；指定站点的写法 `/v1/sites/<名字>/<原有路径去掉 /v1/ 之后的部分>` 见 6.12。

没做（第二版）：`GET /v1/events`（SSE）、`GET /v1/fs/dirs`（白名单目录树）、`GET /v1/status/history`。

---

## 3. 状态

### 3.1 `GET /v1/ping`

```json
{ "agent": "deploy-dash-agent", "agent_version": "0.1.0", "schema": 1 }
```

只回这三样，不带套名、不带路径。模拟数据时 `schema` 可以用 `mock_ping_schema` 改掉（冒充老代理，见 6.7）；真实后端一律报真的。

### 3.2 `GET /v1/info`

`AgentInfo`：`agent`、`instance`（这次运行的标识，`<启动时刻>-<进程号>`；变了 = 代理重启过）、`name`、`root`、`stack_version`、`agent_started_at`、`listen`（实际在听的地址）、`caps`、`backend`（「真实服务（stack）」/「模拟数据」，同 `StackDriver::source_label`）、`mock`。

`caps` 现有：`status.long_poll`、`status.summary`、`logs`、`logs.wait`、`notices`、`jobs`、`jobs.output`、`jobs.cancel`、`queue`、`dbnums`、`rooms`（有 `GET /v1/rooms`；给不给得出清单看那个端点答复里的 `state`，见 6.11）、`project`（有 `GET /v1/project`、`GET /v1/project/elements` 与任务 `reinit_meta`；后端给不给得出看答复里的 `state`，见 6.16）、`name_diff`（有 `GET /v1/name-diff`；后端给不给得出看答复里的 `state`，见 6.17）、`increment_view`（有 `GET /v1/increment-view`，见 6.20）、`rule_check`（有 `GET /v1/rule-check/overview`，见 6.18）、`config`、`config.project`、`config.services`、`services.versions`、`services.push`、`fs.probe`、`refresh`、`upgrade.v1`、`upgrade.skip_installed`（收升级清单时只要这次要换、盘上又没有的内容，现状里多给 `installed_sha256`、`release_json_sha256`，见 `docs/UPGRADE-DESIGN.md` 4.1、4.4）；当后端支持单服务停起时含 `jobs.stop_single`；mock 身份另有 `debug.fault`、`debug.fixture`；管得了多个站点的代理另有 `sites.v1`（6.12）；有服务守护的代理另有 `watchdog.v1`（6.13，每个站点都报）；有异地协同转发的代理另有 `collab.v1`（6.14，每个站点都报）；有协同条件写的代理另有 `collab.management.v1`（6.14，每个站点都报）；有协同实况转发的代理另有 `collab.activity.v1`（6.14，每个站点都报，不进只对默认站点开放的那一组）；托管 mosquitto 的代理另有 `broker.v1`（6.14，只在默认站点的 `/v1/info` 报，带着别的站点来问时拿掉）；有数据管理的代理另有 `db.v1`（6.15，每个站点都报），支持跨库迁移的另有 `db.migration.v2`（6.15.1），开着写模式的另有 `db.write.v1`（6.15，`agent.toml` 的 `db_write = false` 时不报）。老面板据此知道新代理多了什么。

### 3.3 `GET /v1/status?since=<seq>&summary=0|1`

形状对齐面板的 `StackSnapshot` + `MetricSample` + `BackendJobs`（`model.rs`），样例见 `status.json`。字段：

| 字段 | 说明 | 面板那边 |
|---|---|---|
| `schema`、`agent_version` | | |
| `instance` | 代理这次运行的标识〔新增〕 | 变了就清本地游标 |
| `seq` | 快照每变一次加一 | `since` 用它 |
| `generated_at`、`elapsed_ms` | 最近一次成功的服务采样时刻、用时（不随其他发布刷新） | `StackSnapshot.generated_at / elapsed_ms` |
| `sample_health`（可选，完整和摘要共有） | `id` 仅成功采样时递增；`age_ms` 为回应时距该样本的单调时钟年龄；`consecutive_failures` 为此后连续采集失败次数。任一失败或年龄超过 15 秒，应显示状态未知，不续画趋势。 | 老代理不发时用 `generated_at` 判断；304 只表示代理可达，不提供新样本。 |
| `stack` | `{ name, root, version, first_run, config_valid }`；`config_valid` 代理拿不准时是 `null`〔出入：设计写的是布尔〕 | `name`、`root`、`stack_version`、`first_run` |
| `project` | `[project]`；没配置是 `null` | `project` |
| `lock` | `{ held, command, pid, since }` | `lock` |
| `job` | 正在跑的任务摘要（`queued` / `running`），没有是 `null` | `JobStarted` |
| `last_job` | 最近结束的任务摘要〔新增〕 | 看它的 `id` 变化补 `JobFinished`，详情去 `GET /v1/jobs/<id>` |
| `services[]` | **固定四项、固定顺序**：数据库、后端、rs-server、前端 | `services` + `MetricSample.per_svc` |
| `host` | `{ cores, mem_total_gb, commit_free_gb, disks[] }`；还没采到是 `null` | `MetricSample` 其余字段 |
| `backend` | 后端自报的健康；后端不是 `ok` 时是 `null` | `backend` |
| `jobs_summary` | 后端任务；后端不是 `ok` 时是 `null`，只是连不上数据库（后端那一格 `db_disconnected`）时照常给 | `BackendJobs` |
| `guard` | 护栏线，0 = 没配 | `guard` |
| `backend_config_generated`、`backend_exe_note`、`drift[]` | | 同名 |
| `urls` | `{ frontend, backend, ops, rs_server }`（主机名已重写，见下） | `urls`（多一个 `rs_server`） |
| `notice_seq` | `/v1/notices` 最新一条的编号〔新增〕 | 变了就去取 |
| `dbnums_seq` | 库列表每更新一次加一〔新增〕 | 变了就去取 `/v1/dbnums` |
| `log_heads` | 每个日志来源最新的行号，键是来源名〔新增〕；跟着快照发布，最多晚一个采样周期 | 比手里的大就去取 |
| `watchdog` | 服务守护 `{ enabled, services[] }`（6.13）〔新增〕；没有守护的老代理不发这个键，客户端读成「没有」 | 守护的开关、每个服务的一句 |

`services[]` 每项：`name`（`database` / `backend` / `rs_server` / `frontend`）、`title`、`enabled`、`state`（`ok` / `stopped` / `waiting` / `bad` / `disabled`）、`reason_code`（`""` / `not_running` / `health_failed` / `port_taken` / `unreadable` / `waiting_storage_version` / `db_disconnected`；最后这个只落在后端那一格：后端有应答、只是连不上数据库，那一格仍是 `bad`，`jobs_summary` 照常给）、`reason`、`checked`、`next`、`port`、`pid`（进程不在是 0）、`ours`、`started_at`（可为 `null`）、`version`、`log`、`cpu_pct`、`mem_gb`（进程不在或没采到是 `null`）。

`host.disks[]`：`{ drive, role, free_gb, total_gb }`，`role` 是 `root`（运行目录所在盘）、`system`（系统盘）；同一个盘只给一项、`role` 写 `root,system`。面板的 `MetricSample.disk` / `sys_disk` 按 `role` 取（`root,system` 两边都填它）。

`jobs_summary`：`{ paused, running, queued, held, rows[], failures_24h[], upgrade, recent[], done_24h }`（后两个可缺省）。`rows[]`：`{ dbnum, state（running / queued / held）, intent, phase, since, task_id }`，`task_id` 是后端的任务号，不知道是空串。`held` 是重扫发现、等这个库来一次真实触发或后端空闲时才跑的行（Spec 041）：老面板读成 `Unknown`、不列这一行，挂起数照旧看 `held`。行上再平铺一组可缺省的格子（`QueueRowExtra`，后端没报的、老代理的都不发）：`db_type`；`start_sesno`、`end_sesno`、`model_start_sesno`（会话区间，只生成模型的行看后一个）；`source`（`node_generate` 节点带出 / `manual` 人工 / `rollback` 重启恢复 / `rescan` 巡检 / `trigger` 文件变更）；`waiting_on`（挡着它的更早阶段的库号，排着的行也可能有）；`origin_refno`（节点带出时点的节点号）；`pause_release`（`node_generate` / `essential`（Meta 库首载）/ `prerequisite` / `manual_reinit`（人工重新初始化必备数据）/ `startup`（后端启动那一轮把必备数据库追到文件的最新会话，ADR-110）：队列暂停时照样出队）；`prerequisites`（`{ total, done, failed, running_dbnum? }`，节点带出的库带上的系统库）；`progress`（在跑那一行的入库进度 `{ stage, started_at, data_done, data_total, dependency_done, dependency_total, units_done, units_total, units_failed }`，各格可缺省，总数出来前只有已完成的数；`stage` 是后端的步骤名，中文对照在网页；`dependency_done` / `dependency_total` 是 Spec 043 加的目录依赖一段，数的是事务笔数，后端在依赖事务渲完、总数定下之后才两格一起发，不算进 `data_done`）；`waiting_on_link`（Spec 043，排着的行在等库连接：后端的派发门关着，行留在队里、不记失败，连上并落定后按原顺序出队；`{ reason, since?, until? }`，`reason` 是 `unknown` 启动后还没探到 / `down` 断着 / `settling` 刚恢复等落定，`since` 是断开或恢复的时刻，`until` 是落定的时刻；被暂停挡着的行不发）。`recent[]`：近 24 小时做完的数据任务，新的在前，至多 20 条（`RECENT_MAX`）：`{ dbnum, ok, intent?, start_sesno?, end_sesno?, at?, ms?, note? }`，`ok` 是后端 `succeeded` / `partial`，`note` 是失败原因或「新增 1 · 修改 1 · 模型 2 根」。`done_24h`：`{ ok, failed }`。这两个由代理每 30 秒读一次后端的任务列表算出：每页 160 条、往回最多翻 4 页，一天里任务特别多的现场 `done_24h` 会少算；任务列表没读到时 `done_24h` 不发。样例在 `jobs-summary-progress.json`。`failures_24h[]`：`{ at, dbnum, message, id? }`，新的在前（后端 `/api/v1/batch-failures` 的次序）；`id` 是后端失败记录的编号（如 `bf-20261203T130914.123-5100-1`），`GET /v1/db-hex?failure_id=` 按它打开那一条（6.18），老后端的记录和队列停滞没有、不发；`upgrade`：`{ done, total }` 或 `null`〔出入：设计稿把 `upgrade` 放在 `backend` 里，这里跟 `model::BackendJobs` 放〕。`backend.requests_total` 后端现在没有，是 `null`（模拟数据有）。

`backend.room_generation`〔新增〕：房间模型的代号（后端健康接口的 `room_build.resident.generation`），每换一代就变；后端没报是空串，空串不发。它和 `/v1/rooms` 答复里的 `generation` 是同一个值：客户端拿两者比，不一样就把手里的清单标成「已过期」并重读；代理拿它判断留着的那一份还能不能直接给（6.11）。只加不改：老代理不发，客户端读成空串（`#[serde(default)]`），空串一律当「不知道」，不比。

`backend.essential_verdict` / `essential_reason` / `essential_counts`〔新增，ADR-110〕：必备数据（SYST / DICT / COMM / MISC 等）启动入库的结论，取自后端健康接口的 `essential_data` 一格。后端每次启动都要把这些库入到文件的最新会话，不看增量同步开关；没全部入库，站点不算起好。`essential_verdict`：`ready` 全部入库 / `loading` 还在入库（后端的这一步还没出结论）/ `failed` 没有全部入库（有库入库失败、文件读不出，或等到上限还没入完；这时 `backend.status` 是 `degraded`）/ `off` 这种形态不入库（数据直接读库文件）。`essential_reason`：后端给的那句原因，还在入库时说在等谁，没全部入库时点名卡在哪个库、为什么，最多 600 字。`essential_counts`：`{ total, reached, failed, behind }`——账上几个库、入到了启动时文件最新会话的、入库失败或读不出的、启动之后文件又有新会话还没跟上的（增量同步关着就停在这，不算没入库）。只加不改：三格都可缺省，空串、没有计数时不发；老后端没有这一格、老代理不发，客户端读成空串，空串一律当「不知道」，不显示这一行、也不据此报红。升级换完文件起服务以后的检查认这一格：`loading` 时不判、接着等（到检查的时限还在入库算没过，原因写「还在入库，没等到结论」），`failed` 不算通过、原因用 `essential_reason`；空串与 `off` 照原来的判。

**`summary=1`**（`StatusSummary`，样例 `status-summary.json`、`status-summary-starting.json`）：只回 `schema`、`agent_version`、`instance`、`seq`、`generated_at`、`stack.name`、`stack.first_run`、`stack.lock_command`、`job`、`services[]` 的 `name / state / reason_code`、`host.commit_free_gb`、`host.disks[]` 的 `drive / role / free_gb`。给左侧服务器列表和顶部汇总用。

- `stack.first_run`：同完整快照的 `stack.first_run`——这套还没配置过（`stack.toml` 不在，或 `[project]` 没填工程名）。面板显示「未配置」。
- `stack.lock_command`：占着 `run\stack.lock` 的那条 stack 命令（`up`、`down`、`init`……）；没占锁是空串，占着锁但读不出命令名是 `unknown`。同完整快照的 `lock.held` / `lock.command`（`LockInfo::held_command`）。没有代理任务时（例如有人在服务器上直接跑了 `stack up`）后台那几台也能据此显示「启动中」「停止中」。
- 这两个字段 22:0x 才加（只加不改，`schema` 不升）：老代理不发，客户端读成 `false` / 空串（`#[serde(default)]`）；老面板读新代理的摘要，多出来的字段忽略。

**`urls` 按请求重写**：快照里的回环地址（`127.x`、`localhost`、`[::1]`、`0.0.0.0`）换成客户端连上来用的主机名（`Host` 头去掉端口）；代理配置 `agent.toml` 的 `public_url` 配了就用它的主机名，不看 `Host`；已经不是回环地址的（例如 stack.toml 里 rs-server 配的 `public_url`）原样不动。端口和路径不动。

**还没有快照**（代理刚起）：不带 `since` 时最多等 3 秒，仍没有回 503 `not_ready`。

---

## 4. 日志与提示

### 4.1 `GET /v1/logs?source=<源>&after=<行号>&max=<n>&wait=<秒>`

- 来源（`LogSourceName`）：`database`、`backend`、`rs_server`、`frontend`（四个服务的日志文件尾）、`job`（stack 命令的输出和代理里业务流程的说明，面板 `LogSource::Job`）、`stack`（`<根>\logs\stack\` 最新文件的尾巴，代理自己读）、`agent`（代理自己的日志，面板可当 `LogSource::Panel` 显示）。〔出入〕设计的写法是 `/v1/logs/<源>`，这里以查询参数为准，路径写法也认。
- `max` 缺省 800、上限 5000；`wait` 见 1.4。每个来源的环 5,000 行。
- 应答 `LogsResponse`：`source`、`from`（这次第一行的行号，没有行是 0）、`next`、`reset`、`dropped`、`more`、`oldest`、`newest`、`file`（正在读的文件；`job` / `agent` 是空串）、`lines[]`、`instance`。
- 一行 `LogLine`：`{ n, t, level, text }`。`level`（`info` / `warn` / `error`）是代理按关键字猜的（同面板 `events::guess_level`），提示里照旧写明是猜的。
- **隐去在代理端做**：一行里含 `password`、`passwd`、`pwd=`、`pass`、`pasext`、`psw`、`secret`、`token`、`authorization`、`bearer `、`v_password`、`口令`、`密码`（不分大小写；`agent.toml` 的 `redact_keywords` 可改）就整行换成「（这一行可能含账号信息，已隐去）」再进环。〔出入〕设计说照 `stack.ps1` 的 `log_redact_pattern`（正则）；这一版用关键字表，没接那条正则。任务输出文件里也是隐去后的。

### 4.2 `GET /v1/notices?after=<n>&max=<n>`〔新增〕

后端发的提示（面板 `UiEvent::Notice`：「另一个任务在跑」「生成模型完成」「增量同步没关回去」……）。游标同 1.3，`max` 缺省 50，环里留最近 200 条。一条 `Notice`：`{ n, at, kind（info / success / warning / error）, title, message }`。快照里的 `notice_seq` 变了就来取。

任务被后端拒绝（`rejected`）时，原因同时出现在任务的 `message` 和这里的一条提示里——客户端只显示一次（照 stack.rs：被拒的任务只弹提示，不发开始 / 结束）。

---

## 5. 任务

### 5.1 `POST /v1/jobs`

请求体 `JobRequest`（样例 `job-request.json`）：

```json
{ "kind": "init", "args": { "dbnums": [7997, 8000] }, "confirm": true, "note": "" }
```

| `kind` | `args` | 后端命令（`BackendCommand` ↔ 面板 `Command`） | 要 `confirm: true` |
|---|---|---|---|
| `up` | `{ "no_init": true }`（可省，代理只会 `up -NoInit`） | `Up` | 否 |
| `down` | `{ "force": false }` | `Down { force }` | **是**（含 `force`） |
| `start` | `{ "service": "rs_server" }` | `StartService` | 否 |
| `stop` | `{ "service": …, "force": false }` | `StopService` | **是** |
| `restart` | `{ "service": … }` | `RestartService` | 服务在跑时**是** |
| `init` | `{ "dbnums": [u32…] }`（1–2000 个正整数） | `Init` | **是** |
| `reinit_meta` | `{ "dbnums": [u32…] }`（可省 = 本项目全部必备数据库；给了是 1–2000 个正整数，是不是必备数据库由后端判） | `ReinitMeta { dbnums }`〔新增〕 | **是** |
| `doctor` | `{}` | `Doctor` | 否 |
| `configure` | `{ "project": { … } }` | `Configure`，成功后接着 `Doctor` | **是** |
| `preview_update` | `{ "dbnums": […] }` | `PreviewUpdate`〔新增〕 | 否 |
| `incremental_update` | `{ "dbnums": […] }` | `IncrementalUpdate`〔新增〕 | 否 |
| `upgrade` | `{ "upgrade": { "session": "…", … } }` | 代理自跑（**有升级密钥时要 `job` HMAC 签名**） | **是** |
| `rollback` | `{ "upgrade": { … } }` | 代理自跑（**有升级密钥时要 `job` HMAC 签名**） | **是** |
| `upgrade_agent` | `{ "upgrade": { "session": "…", … } }` | 代理自跑（**有升级密钥时要 `job` HMAC 签名**） | **是** |

`args` 没用到的字段不写（序列化时省掉）。`note` 原样进审计（截到 500 字）。

任务种类还有一种 `create_site`（新建站点），不从这里收：它要的不只是任务参数（还有四个端口等服务设置），入口是 `POST /v1/sites`（6.12.1）。`POST /v1/jobs` 带 `kind = create_site` 回 400 `bad_request`。

危险操作名单按设计第 10 节第 9 条：`down`、`down -Force`、`stop`、运行中的 `restart`、`init`、`reinit_meta`、`configure`、`upgrade`、`rollback`、`upgrade_agent`；`up`、`start`、`doctor`、队列开关只记审计。**没带 `confirm: true` 回 409 `confirm_required`**〔出入：设计 4.4 写的是 400，按派工改成 409〕，也进审计（`result = confirm_required`）。

代理先在自己这里判断，判过了才交给后端（`BackendCommand`），顺序：

1. 参数不对 → 400 `bad_request`（例如 `init` 的库号列表是空的、`start` 没给 `service`、`kind` 不认识、`project` 里有引号 / 控制字符、`dir` 不是一段名字、`code` 不是整数）。
2. 危险操作没带 `confirm` → 409 `confirm_required`。
3. `configure` 时尚未采到首份快照或有服务在跑（任一 `pid` 不是 0）→ 409 `services_running`。
4. `stop`、运行中的 `restart`：后端声明不支持单服务停止（`AgentBackend::can_stop_single_service()` 为 false）→ 501 `not_supported`；真实模式下若后端支持单服务停止但依赖该服务的上游服务（`dependents(svc)`）仍在运行且未传 `force: true` → 409 `services_running`。
5. 真实后端、`init` / `reinit_meta` 时后端没在跑 → 409 `backend_down`。
6. 升级类任务（`upgrade`、`rollback`、`upgrade_agent`）：先过签名这一关（有升级密钥时校验 `X-Upgrade-*` HMAC 签名；没有密钥时看 `require_key`，见 6.8；不过回 `403`），再检查参数 / 会话就绪（`400`）或回滚备份是否存在（`409 nothing_to_rollback`）。
7. 同一时刻只跑一个任务：已有 `queued` / `running` 的 → 409 `busy`，带 `busy_job_id`。
8. 收下：代理编号（重启后接着编）、写结果文件、交给后端（或起后台线程执行升级）、记审计 → **202 `JobAccepted`** `{ job_id, job }`。

### 5.2 任务的状态

| `state` | 意思 |
|---|---|
| `queued` | 代理收下了、交给后端了，后端还没开始（后端可能正忙着采样） |
| `running` | 后端发了 `JobStarted` |
| `done` | 后端发了 `JobFinished`：看 `exit_code`（`down` 后端在忙时是 6、什么都没停，原因在 `busy_reasons[]`；`doctor` 有问题时是 4，报告在 `result.doctor`） |
| `rejected` | 后端没接：没开始就发了非「成功」的提示（例如「另一个任务在跑」「不能单独重启」），原因在 `message`，`exit_code` 是 `null` |
| `cancelled` | 已取消：升级类任务在 `wait_idle` 等待后端空闲阶段取消时落此状态（已恢复增量同步）；新建站点任务在拷程序的阶段取消时也落此状态（这次建的文件夹已经删掉，6.12.1） |
| `lost` | 代理重启过、不知道结果；或者收下 120 秒后端还没开始 |

〔出入〕设计只有 `running` / `done` / `cancelled` / `lost`；`queued`、`rejected` 是代理把「HTTP 当场回答」和后端的事件流对上时要的。

`configure` 是两步：写 `[project]` 成功（退出码 0）后自动跑 `doctor`，整个算一个任务：`exit_code` 是 doctor 的，`message` 是「配置已保存；<doctor 的话>」，报告在 `result.doctor`。〔出入〕设计说「回自动跑的 doctor 的 `job_id`」，这里是同一个任务号。

起停类任务（`up`、`down`、`start`、`stop`、`restart`）在跑时带 `progress { done, total, step }`：从服务状态推出来（不解析文字输出）——`total` 是要动的服务数，`done` 是已经到目标状态的，`step` 是正在等的那个服务。新建站点任务（`create_site`）在跑时也带 `progress`，是它自己报的：`total` 是要拷的文件数，`done` 是已经拷完的，`step` 是正在做的那一步（6.12.1）。

### 5.3 任务对象 `JobInfo`

`id`、`kind`、`args`、`state`、`label`（界面上的叫法，同 `model::JobKind::label`）、`exit_code`、`message`、`busy_reasons[]`、`queued_at`、`started_at`、`finished_at`、`by`（`X-Client`；代理自己起的是 `agent`；没带头是「（没带 X-Client）」）、`from`（客户端 IP）、`confirm`、`note`、`output_lines`、`output_file`、`progress`、`result`（结束了才有：`{ exit_code, message, doctor, preview }`）。

- `GET /v1/jobs/<id>`：`JobDetail` = `schema` + `agent_version` + 任务字段平铺（同设计 4.4 的样例）。代理内存里留最近 50 个，更老的 404。支持 `jobs.init_report` 能力的代理在 `kind = init` 时附带 `init: InitReport`（运行中随进度更新，结束时同时写入 `result.init`）；单库失败跳过但其余成功时 `exit_code = 7`（`EXIT_PARTIAL`），`init.outcome = "partial"`。
- `GET /v1/jobs?limit=20`：`JobList { jobs[] }`，新的在前，`limit` 1–50（列表省略 `init.entries` 明细，保留汇总计数）。
- `GET /v1/jobs/<id>/output?after=&max=`：`JobOutput { job_id, state, from, next, reset, more, lines[] }`，游标同 1.3（`after` 缺省 0 = 从头）。读回的老任务第一次被问到时从文件里读。
- `POST /v1/jobs/<id>/cancel`：升级类任务（在 `wait_idle` 阶段）、新建站点任务（在拷程序阶段）以及 `kind = init`（安全停止剩余未入队库，已入队完成的保留并恢复队列暂停）支持取消（回 202 `OkResponse`）；其余任务或不可中断阶段回 501 `not_supported`，均进审计。
- `POST /v1/jobs/<id>/skip`：支持 `jobs.skip` 能力的代理允许对正在运行的 `init` 任务发送可选 `{ "dbnum": u32 }`（缺省跳过当前库），将停滞库的等待标为 `skipped_by_user` 并继续推进后续库（回 202 `OkResponse`）。

落盘：`<根>\run\gui\jobs\<编号>.log`（一行一条：`HH:MM:SS.mmm<Tab>级别<Tab>正文`）和 `<编号>.result.json`（就是 `JobInfo`，收下时写一份、每次状态变化重写，先写 `.tmp` 再改名）。代理重启后读回最近 50 个，还是 `queued` / `running` 的标成 `lost`。〔出入〕设计写的文件名是 `<编号>-<命令>.out.log`，按派工用 `<编号>.log`。

### 5.4 面板这边怎么对上 `UiEvent`

| `UiEvent` | 从哪来 |
|---|---|
| `Snapshot` / `Metrics` / `BackendJobs` | `/v1/status`（`services[]` + `host` + `jobs_summary`） |
| `SnapshotFailed` | 客户端自己（连不上、超时） |
| `JobStarted` | 快照的 `job` 出现新 `id`，或 `POST` 的应答 / 跟进看到 `running` |
| `JobFinished` | 快照的 `last_job.id` 变了 → `GET /v1/jobs/<id>`；`rejected` 的不发开始 / 结束、只弹提示 |
| `LogLines` | `/v1/logs` |
| `Notice` | `/v1/notices` |
| `Doctor` | 任务的 `result.doctor` |
| `DownBusy` | `exit_code = 6` 的 `down` / `stop` 的 `busy_reasons` |
| `Dbnums` | `/v1/dbnums` |
| `Rooms`〔新增〕 | 面板的远程客户端不取：对 `ListRooms` 直接回 `state = not_provided`。房间清单由网页直接向那台服务器的 `/v1/rooms` 要（6.11） |
| `UpdatePreview` | `preview_update` 任务的 `result.preview` |
| `HistorySeed` | `/v1/debug/*` 应答的 `history_seed`（只 mock） |

| `Command` | 请求 |
|---|---|
| `Up` / `Down` / `StartService` / `StopService` / `RestartService` / `Init` / `Doctor` / `PreviewUpdate` / `IncrementalUpdate` | `POST /v1/jobs` |
| `Configure` | `PUT /v1/config/project`（或 `POST /v1/jobs` 的 `configure`） |
| `ListDbnums` | `GET /v1/dbnums` |
| `ListRooms`〔新增〕 | 不发请求（见上表的 `Rooms`）。代理那一侧反过来：收到 `GET /v1/rooms` 才向自己的数据来源发 `ListRooms` |
| `SetIncrements(on)` | `POST /v1/queue/resume`（开）/ `pause`（关） |
| `RefreshNow` | `POST /v1/refresh` |
| `InjectFault` / `Fixture` | `POST /v1/debug/fault` / `fixture`（只 mock） |

---

## 6. 其余端点

### 6.1 `POST /v1/queue/pause`、`POST /v1/queue/resume`

增量同步关 / 开（后端队列暂停 / 恢复出队）。请求体可空。代理先判：后端没在跑 → 409 `backend_down`；正在生成模型（`init` 任务在跑）→ 409 `busy`。然后交给后端，等快照里的 `backend.queue_paused` 翻过来：等到了回 200 `{ paused, pending: false }`；后端发了警告 / 错误提示 → 409 `rejected`（`message` 是它的话）；20 秒还没等到 → 202 `{ paused: null, pending: true }`，结果看之后的快照。都进审计。〔出入〕设计回 `{ "paused": bool }`，这里多了 `pending`。

### 6.2 `GET /v1/dbnums`

`DbnumList { at, seq, dbnums[] }`，一行 `{ dbnum, initialized, db_type, name, file_size, pieces }`（`pieces` 数不出来是 `null`）。一分钟内拿过就直接回缓存（不重复向后端请求）；超过一分钟或从没拿到过才让后端去要，从没拿到过时最多等 10 秒（真实后端没在跑时不等，回空列表、`at: null`）。数据库口令只在代理里用。

### 6.3 `GET /v1/config`、`PUT /v1/config/project`、`PUT /v1/config/services`

`GET /v1/config` → `ConfigSummary`：`project`、`project_defaults`（现在总是 `null`）、`services[] { name, enabled, port }`、`listen { loopback_only }`、`database { host, user, password_set }`、`guard { min_commit_free_gb, abort_commit_free_gb, max_backend_gb, min_disk_free_gb, protect_ports[] }`、`init { dbnums[], auto_new }`、`backend_config { generated, drift[] }`、`fs { browse_roots[] }`、`rooms { enabled, key_words[] }`、`project_name_locked`（这个站点的工程名是不是不许改了，见 6.12.2；`false` 时不写这个字段，老代理也没有，都按「能改」处理）。有 `stack.toml` 就读它的白名单字段（`[backend.env]`、`[rs_server.env]` 及数据库明文口令一概不读不发，`config_set` 只读房间那两项）；没有（mock、还没配置）就从快照里凑。`rooms` 是后端配置的 `room_enabled` / `room_key_word`：生成的 `work\backend\DbOption.toml` 里写了就是它，没写看 `[backend.config_set]`，再没有看 `config_template`；都没写是 `enabled: true`、`key_words: []`（老代理不报这一项，同样读法）。

`PUT /v1/config/project` 的请求体就是 `project` 那个对象，**外加 `confirm`**（和可选的 `note`），样例 `configure-request.json`：

```json
{ "e3d_root": "D:/<工程根>", "name": "<项目名>", "dir": "", "code": "1516", "mdb": "ALL", "e3d_version": "e3d31", "confirm": true, "note": "" }
```

走 5.1 的同一条路（任务 `configure`），回 202 `JobAccepted`。收下之前还要对照这台机器上别的站点（6.12.2）：工程名锁了的不许换名字（409 `site_name_readonly`），工程名、工程代号不能和别的站点重（409 `site_exists`、`site_code_taken`）。

`PUT /v1/config/services` 修改四服务端口、数据库连接（IP / 用户名 / 密码）、监听方式、站点名与房间设置，请求体 `{ database, backend, rs_server, frontend, loopback_only?, database_host?, database_user?, database_password?, stack_name?, reset_work?, room_enabled?, room_key_words? }`：

- 代理先拿 `submit` 锁：尚未采到第一份快照或有服务在跑 → 409 `services_running`；已有活跃任务 → 409 `busy`。
- 校验四端口非 0、互不重复、不与代理自身监听端口冲突、不在 `stack.toml` 与 `stack.default.toml` 的 `protect_ports` 中；`stack_name` 不得含 `"`、`\` 或控制字符（违反一律回 400 `bad_request`，不静默跳过）。
- 四个端口不能是这台机器上别的站点的服务端口（6.12.2）：撞了回 409 `site_port_conflict`，`message` 里逐个写明哪个端口、撞上了哪个站点的哪个服务。这一项排在不读盘就能查的那几项（端口是 0、有重复、撞了代理的端口、`stack_name` 等写法不对）之后，排在查自己的 `protect_ports` 和动笔之前；被拒绝时什么都没写。
- `room_enabled`（本站点有没有房间）、`room_key_words`（房间名称关键字）不传就不改；传了写进 `stack.toml` 的 `[backend.config_set]`（键名 `room_enabled` / `room_key_word`）。关键字去掉两头空白、丢掉空的、去重，至少一个、最多 16 个、每个最多 32 字，不许引号、反斜杠和控制字符，违反回 400 `bad_request`。后端下次启动才生效。
- 写入 `stack.toml`（无则从 `stack.default.toml` 生成），按 `reset_work` 清理或同步更新 `work\backend\DbOption.toml` 与 `work\rs-server\DbOption.toml`（`[backend.config_set]` 里的房间两项一并写进后端那份），发 `RefreshNow` 并回 200 `OkResponse`。

### 6.4 `GET /v1/fs/probe?path=<路径>`

`FsProbe { path, exists, is_dir, readable }`。**只探这三样，不列目录、不回文件名和大小**〔出入：设计稿回 `dir_count` 和最多 5 个子目录名 `sample`，按派工去掉〕。`readable`：目录以读权限打开句柄（要的是「列目录」的权限，但不真去列），文件以读打开。`path` 要是完整路径；不收 UNC（`\\服务器\共享`）和设备路径（`\\?\`、`\\.\`）——探 UNC 会让代理去连别的机器、还可能交出账户凭据；有控制字符、超过 1024 字 → 400。配了 `browse_roots` 时，`path` 要在其中一个或安装根的下面，否则 403，错误码是 `bad_request`；没配就不限。5 秒没探完 → 504。

### 6.4.1 `GET /v1/e3d/projects?root=<E3D 根目录>`、`GET /v1/e3d/mdbs?root=<E3D 根目录>&project=<文件夹名>`〔新增〕

创建站点时「工程名称」「MDB 名称」两个下拉框的选项。和 6.4 不列目录的规矩比，放开的只有一样：根目录下**认得出的 E3D 工程**的文件夹名——文件夹里要有 `xxx000\xxxsys`（三位字母数字加 `000` 的子目录、里面同代码的 `xxxsys` 文件，不分大小写）；别的子目录、文件名、大小一概不回。

- `projects` → `E3dProjectList { root, projects: [E3dProject { name, code }] }`：`name` 是文件夹名（写进 `[project] name`），`code` 是三位工程代码（大写），就是 `xxx000` 里的 `xxx`，**不是** `[project] code` 那个整数的工程代号；按名字排（不分大小写），最多看根目录下前 4000 项。
- `mdbs` → `E3dMdbList { project, mdbs }`：用和后端同一份读库代码（`e3d-io`）扫系统库里名词为 `MDB` 的元素，回名字（不带前导 `/`、按名字排，带 `"`、`\`、`/`、控制字符的不回）。按系统库文件的大小和修改时间缓存，文件一变就重读。
- 两个都要令牌，免令牌模式也一样（同 6.4）。`root` 的规矩同 6.4 的 `path`，配了 `browse_roots` 时要在里面，否则 403。`project` 要是一段文件夹名（不带 `\`、`/`、`:`，不是 `.`、`..`）。根目录读不了、工程里没有系统库、系统库读不出来 → 400 带原因；`projects` 10 秒、`mdbs` 60 秒没读完 → 504。
- 老代理没有这两个端点（404）：面板不出下拉框，照旧手填。

### 6.5 `POST /v1/refresh`〔新增〕

让后端马上采一次样（`Command::RefreshNow`），回 202 `{ ok: true }`。结果看下一份快照。

### 6.6 `POST /v1/debug/fault`、`POST /v1/debug/fixture`（只 mock）

只在 mock 身份（`AgentBackend::is_mock()`）下开，否则 404。请求体 `{ "fault": "rs_server_exit" | "field_incident" | "database_exit" | "backend_exit" | "frontend_exit" | "rs_server_start_fail" }`、`{ "fixture": "unconfigured" | "stopped" | "running_healthy" }`；不认识的取值 400。代理交给后端、等它推一轮快照（最多 1 秒），回 `DebugResponse { ok, history_seed }`：切场景和「现场故障」带 15 分钟历史（`HistorySeed { step_secs: 5, states[4][], cpu[4][], mem[4][], disk[], commit[], queue[] }`，每个服务一组、按 数据库 / 后端 / rs-server / 前端；`cpu` / `mem` 里 `null` = 当时没有进程；`states[i][k] = { ago_secs, state }`），别的是 `null`。都进审计。〔`/v1/debug/fixture` 是新增的：面板 `Command::Fixture` 只有 mock 认，自检截图要它〕

后四个故障是服务守护（6.13）测试用的〔新增〕：`database_exit`、`backend_exit`、`frontend_exit` 让那个服务「退出」（记录还在、进程没了，`bad` + `not_running`），和 `rs_server_exit` 一样；`rs_server_start_fail` 让 rs-server 退出，而且之后起它的那一步一直失败（任务以退出码 1 结束），切固定场景才恢复。只有代理自带的模拟后端认；桌面面板的模拟数据没有这几个，收到就丢掉。

### 6.7 `/v1/ping` 冒充别的协议版本（只 mock）〔新增〕

给面板自检「版本对不上」那几句提示用：代理配置 `mock_ping_schema = <n>` 时，`GET /v1/ping` 的 `schema` 报 `n`（例如 0 = 老代理，2 = 比面板新），别的端点照旧报 1。只在 mock 身份（`AgentBackend::is_mock()`）下有效；真实后端配了也不理，`agent.log` 记一句「mock_ping_schema 只在模拟数据时有效」。开法（起代理之前设好，运行中不能切）：

- `<根>\run\gui\agent.toml` 里写一行 `mock_ping_schema = 0`：`deploy-dash.exe --agent --mock` 和 `deploy-agent-dev --mock` 都认；
- 或者 `deploy-agent-dev --mock … --ping-schema 0`（盖过 `agent.toml`）。

起来时 `agent.log` 记一句「模拟：/v1/ping 报协议 0（…）」。缺省文件不写这一项。

### 6.8 自动升级（`/v1/upgrade/*`）

- 鉴权：除 `Bearer` 令牌外，要不要签名看服务器上有没有升级密钥（`<根>\run\gui\upgrade.key`，每次请求现读，换了立刻生效）和 `agent.toml` 的 `[upgrade] require_key`（缺省 `false`）：
  - 有密钥：**交清单**（`PUT /v1/upgrade/sessions/<id>/manifest`）、**下升级任务**（`POST /v1/jobs` 的 `upgrade` / `rollback` / `upgrade_agent`）和单服务推包（6.9 的写入操作）必须附带三个签名头：`X-Upgrade-Key-Id`、`X-Upgrade-Nonce`、`X-Upgrade-Signature`。
  - 没有密钥、`require_key = false`（缺省）：只凭令牌放行，不看签名头。
  - 没有密钥、`require_key = true`：领随机数（`POST /v1/upgrade/nonce`）、开会话、交清单、下升级任务、单服务推包一律回 `403 upgrade_disabled`。正式服务器建议这样配，再生成密钥（`docs/INSTALL-remote.zh.md` 1.2、2.4）。
- 签名文本四行（末尾无换行）：`aios-upgrade-v1\n<用途>\n<nonce>\n<请求体原始字节小写 sha256>`，算法为 `HMAC-SHA256(32字节密钥, 文本)` 输出小写 hex。用途：`manifest:<会话号>`、`job`、以及单服务推包 `svc_push:<METHOD> <路径>[?k=v&k=v]`（方法大写；路径去掉末尾 `/`；查询参数解码后按键排序，键和值按 RFC 3986 重新编码——只留 `A-Z a-z 0-9 - _ . ~`，其余字节写成大写 `%XX`；没有查询参数就不带 `?`）。
- 会话号只允许 1–64 个 `[A-Za-z0-9_-]`；内容散列只允许 64 位小写 hex；所有清单文件路径必须通过安全校验且校验 `release_json.sha256`、`agent.sha256`。
- `PUT /v1/upgrade/sessions/<id>/blobs/<sha256>?offset=<n>` 单块上限 **8 MiB**（`MAX_CHUNK_BYTES`）；`offset` 不等于服务端已收字节数时回 `409 offset_mismatch`（体同时包含 `ErrorBody` 字段与 `UpgradeBlobAck` 字段 `have` / `complete` / `sha256`）；收齐但 SHA-256 不对回 `422 hash_mismatch` 并删除 `.part`；磁盘不足回 `507 disk_full`。
- 升级过程记录写 `applied\<seq>-<session>\journal.jsonl`（每步先写并 `fsync` 再落盘）；代理崩溃重启时自动执行崩溃恢复（未完成 `upgrade` 回滚并恢复服务、未完成 `rollback` 接着完成）；回滚成功后写入 `ROLLED_BACK` 标记消费该备份，无备份回滚返回 `409 nothing_to_rollback`。
- `upgrade_agent`（及含 `agent` 的混合升级）在复制并校验 `.new` 后执行 `--self-test` 试跑（10 秒超时），写 `handover.json`、改名 `.old`、释放端口与单实例互斥量并拉起带 `--takeover <old_pid>` 的新进程；20 秒内新进程 `/v1/ping` 应答则旧进程退出，否则杀死新进程并完整回退。新进程启动时先核对**正在跑的 exe 的 sha256 是不是交接单里的新版**：对上才报成功、才（等旧进程的 20 秒过去后）删 `<exe>.old`；对不上（换名被退回、换到一半断电）报失败并保留 `<exe>.old`。同一次任务里已换过文件的，报告沿用那次的编号。
- mock 模式下支持 `agent.toml` 动态开关 `mock_upgrade_fail`（`down` / `swap` / `up` / `check` / `storage`）与 `mock_upgrade_busy_secs`。

### 6.9 单服务版本对比与推送升级（`/v1/services/*`）

- 读操作：`GET /v1/services/versions`（只需 Bearer 令牌），纯只读二进制扫描版本与 SHA-256（**严禁执行任何本地或上传二进制**）。
- 写入操作（有升级密钥时全部校验 `X-Upgrade-*` HMAC-SHA256，没有密钥时按 6.8 鉴权那一条的 `require_key` 规则；用途见 6.8：`svc_push:<METHOD> <路径>[?k=v&k=v]`（方法大写；路径去掉末尾 `/`；查询参数解码后按键排序，键和值按 RFC 3986 重新编码——只留 `A-Z a-z 0-9 - _ . ~`，其余字节写成大写 `%XX`；没有查询参数就不带 `?`）。签名因此绑着路由和 `service` / `rel_path` / `offset` / `total` / `reset` / `finalize`，换一个就 `403 upgrade_signature`；同名查询参数出现两次回 `400`）：
  - `PUT /v1/services/upload`：单块上限 **4 MiB**；必须提供 `total > 0`、`offset + body.len() <= total` 且 `total <= 512 MiB`。
  - `POST /v1/services/compare-path`：路径必须位于 `root` 或显式配置的工程根/浏览根目录内，禁止盘符根目录枚举，单次扫描上限 20,000 文件；`stage: false` 时候选结果放在 `candidate` 字段，不污染 `staged`。
  - `POST /v1/services/stage-clear`、`POST /v1/services/upgrade`、`POST /v1/services/rollback`：升级时按 `dependents(svc)` 停靠上游并在健康检查通过后恢复启动及清理暂存目录；无旧备份且启动失败时删除新写入目标。
  - 换文件、换回的目标必须落在安装根里面（`stack.toml` 里的绝对路径、带 `..` 的路径、经联接点绕出去的都不动手）；`compare-path` 找到的候选按解析后的真实位置再判一次允许范围，暂存时遇到符号链接 / 联接点就停。
  - `POST /v1/services/rollback` 成功后那份备份就用掉了；没有备份（没升过，或已换回过一次）回 `409 nothing_to_rollback`。
  - 换前端目录是两步改名；代理启动时若发现 `www` 不在而旁边有 `.www-old-<pid>`，会把它改回 `www`。

### 6.10 免令牌模式与跨源（`no_auth` / `cors_origins`）

- `agent.toml` 中 `no_auth = true`（缺省 `false`）：仅放行只读 `GET` 接口（读磁盘的 `/v1/fs/probe`、`/v1/e3d/*` 和读库的 `/v1/db/*` 除外，照旧要令牌）；写接口（`POST` / `PUT` 等）仍强制要求 `Bearer` 令牌。免令牌模式下**不输出任何 CORS 应答头**（含 `OPTIONS`）。
- 整包升级拉起的新代理不带命令行的 `--no-auth`，按缺省走令牌模式；`agent.toml` 里写的 `no_auth = true` 是配置，升级以后照旧生效。
- 令牌模式下按 `cors_origins` 控制跨源：空列表放行所有 `Origin`（`*`）；非空列表仅对命中来源回显 `Access-Control-Allow-Origin` 并带 `Vary: Origin`。允许的请求头含 `Authorization, Content-Type, X-Client, X-Upgrade-Key-Id, X-Upgrade-Nonce, X-Upgrade-Signature`。

### 6.11 `GET /v1/rooms?fresh=0|1`〔新增〕

房间清单：`RoomList`，样例 `rooms.json`。给网页的「房间」页用，只读。读取结果的主体（`RoomsRead`，代理的 `BackendEvent::Rooms` 直接带它）摊在顶层：

| 字段 | 说明 |
|---|---|
| `schema`、`agent_version` | |
| `at` | 这份结果是代理什么时候收到的；这一次到点没等到结果时是 `null` |
| `seq` | 代理每收到一次读取结果加一（和状态的 `seq` 无关） |
| `state` | `ok`（有清单）/ `backend_down`（后端没在跑）/ `initializing`（房间模型初始化中）/ `blocked`（未通过）/ `unsupported`（不支持房间计算）/ `disabled`（房间计算关着）/ `backend_too_old`（后端没有房间清单接口）/ `not_provided`（这个数据来源不给清单）/ `error`（其余读取失败，含到点没等到） |
| `reason` | 一句原因。`state = ok` 时非空表示房间模型有缺口（后端给的那句） |
| `generation` | 这份清单是哪一代房间模型的（同状态里的 `backend.room_generation`，3.3） |
| `counts` | 构件数给没给出来：`ready` / `unknown` / `failed` / `unsupported`（后端太旧，不给构件数） |
| `counts_reason` | 构件数给不出时的原因 |
| `owed_dbnums` | 还欠着重算的库号；`null` = 不知道（不是「没有」） |
| `rooms[]` | `{ refno, room_num, name, dbnum, panel_count, panel_refnos?, missing_panel_refnos?, member_count, member_counts_by_dbnum? }`：`dbnum` 不知道是 `null`，`member_count` 数不出来是 `null`（不用 0 冒充）。次序即后端给的次序，代理不重排 |

`panel_refnos` 是按后端顺序排列的登记边界面板编号数组，如 `["24381_231","24381_232"]`。仅在编号格式有效、无重复且数量与 `panel_count` 一致时返回。旧后端未提供或清单不完整时省略该字段。空数组表示明确登记了零块面板。登记编号可用于关联同一代房间模型的面板诊断结果，不表示面板几何已就绪。

可选字段 `missing_panel_refnos` 列出此房间登记面板中未取得可用几何的编号。后端使用同一份常驻模型生成清单与缺口。代理核对编号不重复且属于本行的 `panel_refnos`。空数组表示本房间没有未就绪面板。旧版本或数据异常时省略，客户端只显示已知缺口，不推断缺失编号。

分库统计字段 `member_counts_by_dbnum` 仅在构件数已知且每个构件均可路由时提供，例如 `{"7997":12,"8000":3}`。键是构件所在库的十进制库号，按与 `member_count` 一致的去重和排除规则汇总。各项之和等于该房间的构件数，确定没有构件时给 `{}`。老版本或统计不可用时缺省，客户端不得将缺省解释成零，也不能按房间自身的 `dbnum` 推断构件所在库。项目房间总数仍取整份清单长度。

`state`、`counts` 是字符串（常量在 `deploy_dash_proto::rooms_state` / `rooms_counts`）：不认识的取值客户端按「读不到房间清单：`reason`」处理，将来加新值不升 `schema`。`state` 不是 `ok` 时 `rooms` 是空数组、`counts` 是 `unknown`、`owed_dbnums` 是 `null`——**空数组不代表「没有房间」，要看 `state`**；`state = ok` 且 `rooms` 为空才是「没有符合规则的房间」。

**什么时候读**：清单不进状态快照，代理自己从不主动读；只有收到这个请求才可能向数据来源要一次（`ListRooms`，每个命令必有一个 `Rooms` 事件，读不到也要回）。

- 留着的最近一次结果同时满足下面四条就直接给：`state = ok`；读到不超过 60 秒；状态快照说后端在跑；它的 `generation` 和状态里的 `backend.room_generation` 一致（状态里没有代号就不比）。
- 否则让数据来源读一次并等结果；`fresh=1` 一律重新读。已有一次读取在飞就不重复发，只等同一个结果（在飞超过 30 秒没有回音视为丢了，可以再发）。
- 最多等 25 秒（盖过后端数构件的 15 秒封顶和取数线程的 20 秒超时）。到点没有结果回 `state = error`、`reason` 是「25 秒内没有读到结果」、`at: null`。
- 代理只留最近一次结果，不留更早的；「读取失败时保留上一次成功的清单」是客户端的事。

**状态码**：读得出读不出都是 200，原因在 `state` / `reason` 里；鉴权和 `/v1/dbnums` 同一条路；只认 `GET`，其余方法 405 并带 `Allow: GET`。

**不动状态**：读取结果走单独的通知，不发布快照——状态的 `seq` 不变，挂着的 `/v1/status` 长轮询不会被叫醒。

**新旧混用**：老代理没有这个端点（404），`caps` 里也没有 `rooms`，客户端据此写「那台服务器上的面板服务版本较旧，不提供房间清单」；新代理连不给构件数的旧后端时 `counts = unsupported`、每行 `member_count` 是 `null`；连没有房间清单接口的后端时 `state = backend_too_old`。

### 6.12 站点：`GET /v1/sites` 与带站点的路径〔新增〕

一台机器上可以有多个站点（Spec 042），按工程名区分。**默认站点**是安装根那一个；其余站点各占 `<根>\sites\` 下的一个文件夹，各有自己的配置、数据、端口和一份程序。

**不带站点的路径指默认站点。** 本文其余各节的路径都是这种写法，含义和行为不变，老客户端不用改。

**带站点的写法**：`/v1/sites/<名字>/<原有路径去掉 /v1/ 之后的部分>`，查询串照旧。例：`/v1/sites/%E7%A4%BA%E4%BE%8B%20%E4%BA%8C%E6%9C%9F/status?summary=1` 是站点「示例 二期」的 `/v1/status?summary=1`。

- `<名字>` 是站点名字（= 工程名）按 UTF-8 做百分号编码之后的**一段**（网页用 `encodeURIComponent`）。代理先按 `/` 切分、再解这一段；这一段里 `+` 就是加号，不当空格。解不出来（`%` 后面不是两位十六进制，或者解出来不是 UTF-8）回 400 `bad_request`。
- 名字不分大小写，不管首尾空白。不是这台机器上的站点回 404 `site_not_found`——和 `not_found` 分开：不认这种路径的老代理回的是 `not_found`。先认站点、再认端点：站点不在时，后面的端点有没有都回 `site_not_found`。
- `<名字>` 后面不能是空的：`/v1/sites/<一段>` 不是带站点的写法，这一层留给代理自己的接口。现在有 `/v1/sites/new-defaults` 一个（6.12.1），别的回 404 `not_found`。名字正好叫 `new-defaults` 的站点照样用带站点的写法找（`/v1/sites/new-defaults/status` 是它的状态）。
- 鉴权、方法、请求体（含大小上限）、应答都和去掉站点之后的那个路径一样（一律先过鉴权，再认站点名字：要令牌的请求不带令牌，站点在不在都是 401。免令牌模式（6.10）下只读 `GET` 不要令牌，带站点的也一样，这时站点不在回 404 `site_not_found`）。`/v1/ping`（不要令牌，答的是代理自己）和 `/v1/sites`、`/v1/sites/new-defaults` 自己没有带站点的写法，带了回 404 `not_found`。
- 推包签名（6.8 的 `svc_push:<METHOD> <路径>…`）里的路径是请求行里原样的那一条：带站点的写法连 `/v1/sites/<名字>` 一起签，名字按发来时的写法（不解码、不改大小写）。所以签给一个站点的请求不能挪到另一个站点，也不能在带站点和不带站点两种写法之间互换。审计里记的也是原样的路径。
- 默认站点配置过之后有名字，带它的名字和不带是一回事；没配置时它没有名字，只能用不带站点的路径。
- 认名字的顺序：先认登记的站点（默认站点以外的，按登记的名字），再看是不是默认站点现在的名字。

**`GET /v1/sites`**：`SiteList`，样例 `sites.json`。`sites[]` 里默认站点排第一条，其余按登记的先后：

| 字段 | 说明 |
|---|---|
| `name` | 站点名字，带站点的路径认的就是它。默认站点的是它现在的工程名，还没配置时是空串；其余站点的是登记的名字（创建时的工程名） |
| `is_default` | 是不是默认站点；一份清单里有且只有一个 |
| `state` | `configured`（配置过了）/ `unconfigured`（还没配置）/ `missing`（登记了，但文件夹不在了）；不认识的取值按「不知道」处理 |
| `dir` | 在 `<根>\sites\` 下的文件夹名（名字里文件夹名不能有的字符换成了 `_`，所以不一定和名字一样）；默认站点是空串 |
| `ports` | `{ database, backend, rs_server, frontend }`：配置里写的端口，服务没启用也列出来；读不到这个站点的配置是 `null` |
| `version` | 这个站点装的程序版本（它自己那份 `release.json` 里的 `version`）；不知道是空串 |
| `services` | `{ enabled, ok }`：启用了几个服务、其中几个正常（按代理最近一次采到的状态）；还没采到是 `null`，不是 0 |
| `code` | 工程参数里的工程代号，原样（不改大小写）。读不到或没填是空串；空串不写出这个键，老清单往返不变，新客户端按缺省读成空串（Spec 046） |

`/v1/sites` 认 `GET`（读清单）和 `POST`（新建站点，6.12.1），其余方法 405 并带 `Allow: GET, POST`。读清单不改任何站点的状态序号。

**代理起来时照登记表建站点**：登记表是 `<根>\sites\sites.toml`。文件夹在的站点各自建起来，各有自己的后端、状态序号、日志、提示和任务表，互不相干：任务号各站点各编各的，任务文件在站点自己的 `run\gui\jobs\` 下，一个站点有任务在跑不挡另一个站点收任务。

- 登记了但文件夹不在的：照样列在清单里，`state` 是 `missing`，`ports`、`services` 是 `null`，`version` 是空串；不建后端，登记不动，文件夹也不替它建回来。带它的名字来回 404 `site_not_found`，`message` 里写明是文件夹不在了。把文件夹放回原处、重启代理之后才认。
- 登记表读不懂（格式不对、版本比代理新、内容自相矛盾、文件夹名指到了 `sites\` 以外）：这次只当有默认站点一个，代理日志记一条错误，登记表原样不动。
- 代理自己的日志（`agent` 来源）只有一份，在默认站点上；说到别的站点的任务时，行首写明「站点「<名字>」：」。别的站点的 `agent` 来源是空的。

**只对默认站点开放的接口**：自动升级（6.8：`/v1/upgrade/*`，以及 `upgrade`、`rollback`、`upgrade_agent` 三种任务）和单服务版本对比与推送升级（6.9：`/v1/services/*`）换的是安装根里的程序和代理自己。带着别的站点的名字来一律 501 `not_supported`：不验签名，也不落到默认站点上。非 `GET` 的记审计（`action` 是 `site.default_only`，任务是 `job.<kind>`；`result` 是 `not_supported`）。用默认站点的名字来则和不带站点一样。

**`GET /v1/info` 带站点**：`name`、`root`、`stack_version`、`backend`、`mock` 说的是那个站点；`caps` 是带着这个站点的路径能用的那些——默认站点以外的站点不报 `services.versions`、`services.push`、`upgrade.v1`、`upgrade.skip_installed`，`jobs.stop_single`、`debug.*` 看它自己的后端。其余字段说的是代理自己，带哪个站点都一样。`/v1/fs/probe`、`/v1/e3d/*` 问的是这台机器，带哪个站点答的也都一样。

**能力**：`caps` 里有 `sites.v1` 表示这台代理管得了多个站点：能新建站点（6.12.1），带站点的路径能指到默认站点以外的站点。这一项说的是代理，带着哪个站点问 `/v1/info` 都一样。起代理时没带「给别的站点造后端」那一手的（只看不管的运行方式）不报这一项：它只有默认站点一个，登记表里有别的站点也不管，新建站点的两个接口回 501 `not_supported`。

**新旧混用**：老代理没有这些路径（404 `not_found`），`caps` 里也没有 `sites.v1`，客户端按「只有一个站点」处理，和今天一样。

### 6.12.1 新建站点：`GET /v1/sites/new-defaults`、`POST /v1/sites`〔新增〕

在这台机器上再建一个站点：在 `<根>\sites\` 下新建一个文件夹，照安装根那份 `release.json` 的清单拷一份程序进去，在里面生成它自己的配置，再登记到 `<根>\sites\sites.toml`。**只写两处**：新站点自己的文件夹、登记表。别的站点（含默认站点）的文件一个字节都不改；重名、撞端口、文件夹已经在了、磁盘不够、路径过长一律拒绝并说明原因，不覆盖、不合并、不自动改名。

两个接口答的都是代理自己，没有带站点的写法。`caps` 里有 `sites.v1` 的代理才有：只管默认站点一个的代理回 501 `not_supported`，更老的代理回 404 或 405。鉴权同别的接口；免令牌模式（6.10）下 `GET /v1/sites/new-defaults` 和别的只读接口一样放行，`POST /v1/sites` 照旧要令牌。

**`GET /v1/sites/new-defaults`**：`NewSiteDefaults`，样例 `site-new-defaults.json`。给向导预填用，只读。里面的值都不取自任何已有站点的配置：

| 字段 | 说明 |
|---|---|
| `can_create` | 这台机器能不能新建站点。只说一时半会儿不会变的情况：是不是发布包装出来的、磁盘够不够、登记表读不读得懂。有任务在跑、正在升级这类一会儿就过去的不算在内，提交时才说 |
| `reason`、`message` | `can_create` 是 `false` 时，`reason` 是错误码（`not_managed`、`disk_full`，登记表读不懂是 `internal`），`message` 是给人看的原因；否则都是空串 |
| `ports` | 建议的一组端口 `{ database, backend, rs_server, frontend }`：从缺省的 8009、8022、9098、3100 起，整组每次加 100，取头一组和各站点的端口、受保护端口、代理自己的端口都不冲突的（真实部署上还要这四个端口现在没有别的程序在听）；找不到是 `null` |
| `loopback_only`、`e3d_version`、`mdb`、`room_enabled` | 发布包带的缺省配置（`stack.default.toml`）里的值 |
| `disk_needed_bytes` | 拷一份程序要的磁盘空间：清单里各文件现在的大小之和，加 256 MiB 余量；算不出来是 0 |
| `disk_free_bytes` | 新站点所在的盘还剩多少；不知道是 0（不知道时不拦） |
| `version` | 新站点会带的程序版本（安装根那份 `release.json` 里的 `version`）；不知道是空串 |

只认 `GET`，其余方法 405 并带 `Allow: GET`。

**`POST /v1/sites`**：请求体 `CreateSiteRequest`，样例 `site-create-request.json`：

| 字段 | 说明 |
|---|---|
| `project` | 新站点的工程参数 `{ e3d_root, name, dir, code, mdb, e3d_version }`，写法和规矩同 `PUT /v1/config/project`。`name` 就是新站点的名字；`name`、`e3d_root`、`code`、`e3d_version` 不能空 |
| `services` | 四个端口 `database`、`backend`、`rs_server`、`frontend` 和 `loopback_only`，可选的 `database_host`、`database_user`、`database_password`、`room_enabled`、`room_key_words`。写法和规矩同 `PUT /v1/config/services`（没有 `stack_name`、`reset_work`）。可选项没写的用发布包缺省配置里的值，不取任何已有站点的值 |
| `start` | 建好之后接着向新站点提交一个 `up` 任务 |
| `check_only` | 只校验、不新建（向导在提交前用它指出冲突） |
| `note` | 备注，进审计和任务的 `note`（截到 500 字） |

数据库口令（`services.database_password`）只写进新站点自己的 `stack.toml`：任务记录、任务输出、提示、审计、代理日志和任何应答里都没有它，也不会写进别的站点的任何文件。

**校验**都在动磁盘之前，按下表的顺序，哪一项不过就拒绝，这时磁盘上没有新增或改动：

| 情况 | 应答 |
|---|---|
| 请求体认不出来 | 400 `bad_request` |
| 名字不合法：空的、超过 64 个字、带引号 / 斜杠 / 控制字符 | 400 `site_name_invalid` |
| 工程参数、服务设置不合规矩：必填的四项有空的、`code` 不是整数、端口是 0、四个端口有重复、主机 / 用户 / 房间关键字不合规矩 | 400 `bad_request` |
| 所填的 `mdb` 这个工程的系统库里没有（空着按 `ALL` 算；不分大小写）。`message` 里写明那里有哪些 MDB（最多列 12 个）。只在读得出这个工程的 MDB 清单时查，见表下的说明 | 400 `bad_request` |
| 正在升级或换回（整包升级、换回、升级代理、单服务升级和换回）：这期间安装根里的程序在被换 | 409 `upgrading`，带 `busy_job_id` |
| 这台不是发布包装出来的部署：安装根没有读得懂的 `release.json`、清单里列的文件不在磁盘上、清单里没有 `stack.default.toml` | 409 `not_managed` |
| 登记表读不懂 | 500 `internal`（登记表原样不动） |
| 已经有同名的站点：不分大小写、不管首尾空白；登记了但文件夹不在的站点的名字也算 | 409 `site_exists` |
| 名字推不出文件夹名（去掉结尾的点和空格之后什么都不剩） | 400 `site_name_invalid` |
| 名字推出来的文件夹名已经登记给别的站点 | 409 `site_dir_exists` |
| 新站点文件夹的完整路径有 180 个字符或更长 | 400 `site_path_too_long` |
| `<根>\sites\` 下已经有这个文件夹（登没登记都算） | 409 `site_dir_exists` |
| 工程代号已经被别的站点用了（都是数字时按数值比：`007` 和 `7` 是同一个） | 409 `site_code_taken` |
| 端口和别的站点的服务端口、哪个站点的受保护端口、代理自己的端口冲突；真实部署上还有：现在正被别的程序占着。`message` 里逐个写明哪个端口、撞上了谁 | 409 `site_port_conflict` |
| 磁盘空闲不够拷一份程序再加余量 | 507 `disk_full` |
| 默认站点有任务在跑（新建任务记在默认站点的任务表里，一次只跑一个） | 409 `busy`，带 `busy_job_id` |

别的站点占着什么，照各站点盘上的配置现读；默认站点另外还按代理最近一次采到的状态算（配置改了、服务还没照新配置重起时，新旧两边的都算占着）。

`mdb` 那一项：后端按名字找 MDB，找不到时启动（`up`）任务失败、rs-server 不会起，所以在建之前拦下。清单的读法和 6.4.1 的 `mdbs` 一样，工程文件夹取 `dir`，空着取 `name`。核对不了的不在这一步拦：`e3d_root` 不合 6.4 的规矩或者不在 `browse_roots` 里、根目录下没有这个工程、系统库读不出来、里面一个 MDB 也没有、60 秒没读完。`PUT /v1/config/project`（首次配置和改工程参数）不做这一项核对。

- 带 `check_only: true`：校验同上。过了回 **200 `SiteCreateChecked`** `{ site, dir, disk_needed_bytes, disk_free_bytes }`，什么都不建；不过回和真正提交时一样的拒绝。
- 不带 `check_only`、校验过了：收成一个任务，回 **202 `SiteCreateAccepted`** `{ job_id, job, site, dir }`，样例 `site-create-accepted.json`。`site` 是收拾过的名字（去掉了首尾空白），任务成功之后用 `/v1/sites/<site>/…` 找它；`dir` 是它在 `<根>\sites\` 下的文件夹名。

**新建任务**（`kind = create_site`）记在**默认站点**的任务表里——提交时新站点还不存在。用不带站点的 `/v1/jobs/<id>`、`/v1/jobs/<id>/output` 看进度和输出。`label` 是「新建站点「<名字>」」，`args` 里只有 `project`。按顺序做：

1. 建文件夹 `<根>\sites\<dir>\`，马上在里面放「正在创建」的标记（`.site-creating`，记着这一次任务的记号）。
2. 照安装根 `release.json` 的清单把程序拷进去：按清单的顺序，`release.json` 自己最后拷；每个文件拷完再读回来核对。清单之外的东西（配置、数据、日志、运行记录）不拷。磁盘上的文件和清单里记的哈希不一样的（比如单独升级过的服务程序）照样拷，任务输出里提醒一句。**只有这一步可以取消。**
3. 再对一遍名字、文件夹、工程代号、端口：拷程序要一阵子，这期间别的站点可能改了配置。
4. 在新文件夹里生成它自己的 `stack.toml`：照拷过去的 `stack.default.toml` 生成，写上请求里的端口、服务设置和工程参数，`[stack] name` 写成站点名字，当时别的站点的端口、它们各自 `protect_ports` 里的端口和代理的端口并进它自己的 `[guard] protect_ports`——新建时不许用的端口，以后这个站点改端口时照自己的名单也不许用。
5. 登记到 `<根>\sites\sites.toml`，把站点建起来（它自己的后端、状态、日志、任务表），去掉标记。登记上了站点就算建成，从这里往后不再删任何东西。
6. 请求带 `start: true` 的：替发起人向新站点提交一个 `up` 任务，记在新站点自己的任务表里（`by`、`note` 同新建任务，审计照常记 `job.up`）。提交不上不算新建失败，`message` 里写明要到这个站点里手动启动。

任务在跑时带 `progress { done, total, step }`：`total` 是要拷的文件数（含 `release.json`），`done` 是已经拷完的，`step` 是「正在拷 <路径>」「程序拷完了」「正在生成配置、登记」。

收场有三种，各在默认站点上发一条提示（4.2），提示的 `message` 和任务的一样：

| 结果 | `state` / `exit_code` | 提示 | 磁盘 |
|---|---|---|---|
| 建好了 | `done` / 0 | `success`「站点已建好」 | 多了新站点的文件夹，登记表多一条 |
| 没建成（拷贝出错、再对一遍时有了冲突、生成配置或登记出错、代理正在停） | `done` / 1 | `error`「新建站点没建成」 | 这次建的文件夹已经删掉 |
| 取消了 | `cancelled` / `null` | `info`「新建站点已取消」 | 这次建的文件夹已经删掉 |

- **取消**：`POST /v1/jobs/<id>/cancel`（不带站点），只在拷程序的那一步收（202 `OkResponse`），别的时候 501 `not_supported`。任务在下一个文件开始前、或者写完手上这一块之后停下。
- **清理只删这一次建的那个文件夹**：删之前确认它是 `<根>\sites\` 下的一个真文件夹（不是链接）、里面有「正在创建」的标记、标记里的记号是这一次任务的，对不上就不删。`<根>\sites\` 这个文件夹要是这一次才建出来的、清完又空了，也一并删掉——磁盘回到新建之前的样子。别的站点的文件、没有标记的文件夹一概不动。
- **代理中途停了**（或者清理时有文件被占着、没删干净）：没建完的文件夹带着标记留在原地。代理下次起来、开始收请求之前收拾：`<根>\sites\` 下带着标记的文件夹，没登记的整个删掉，已经登记的只去掉标记，代理日志各记一条。
- 建好的站点和别的站点一样：列在 `GET /v1/sites` 的最后，用带站点的路径启停、看状态和日志。

**审计**（第 7 节）：`action` 是 `site.create`，没有 `site` 一项（这是对代理自己的操作）。收下的 `result` 是 `accepted`，带 `job_id`，`args` 是 `{ name, dir, project, database, backend, rs_server, frontend, loopback_only, database_host, database_user, database_password_updated, room_enabled, room_key_words, start, note }`——口令只记给没给。被拒绝的 `result` 是错误码，`args` 只有 `{ name, code, ports }`（请求里要的名字、工程代号、四个端口）。带 `check_only` 的请求，过没过都不记。

### 6.12.2 已有的站点改配置：对照别的站点〔新增〕

一台机器上各站点的工程名、工程代号、服务端口互不相同（Spec 042）。新建时查过（6.12.1），建好之后改配置也查：一个站点（含默认站点）保存服务设置或工程参数时，代理对照这台机器上别的站点，撞了就拒绝，这时磁盘上什么都没改。原有的拒绝（`busy`、`services_running`、`confirm_required`、400 的各项）一条不变、先后不变，下面这些排在它们之后。

| 接口 | 情况 | 应答 |
|---|---|---|
| `PUT /v1/config/services` | 四个端口里有别的站点的服务端口 | 409 `site_port_conflict` |
| `PUT /v1/config/project`、`POST /v1/jobs` 的 `configure` | 这个站点的工程名已经锁了，请求里的 `name` 换了名字 | 409 `site_name_readonly` |
| 同上 | `name` 和别的站点重名：不分大小写、不管首尾空白；登记了但文件夹不在的站点的名字也算 | 409 `site_exists` |
| 同上 | `code` 已经被别的站点用了（都是数字时按数值比：`007` 和 `7` 是同一个） | 409 `site_code_taken` |
| 以上各个 | 登记表读不懂，没法对照 | 500 `internal`（什么都不改，登记表原样不动） |

带站点的写法（`/v1/sites/<名字>/config/…`）和不带的都一样查；「别的站点」是除了正在改的这一个以外的所有站点，它自己占着的不算冲突（比如只改四个端口里的一个）。

- **先后**。服务设置：`busy` → `services_running` → 不读盘就能查的写法（400）→ 别的站点的端口（`site_port_conflict`）→ 自己的 `protect_ports`（400）→ 写。工程参数：400 的各项 → `confirm_required` → `services_running` → `busy` → 工程名锁没锁（`site_name_readonly`）→ 重名（`site_exists`）→ 工程代号（`site_code_taken`）→ 收下。
- **端口**只和别的站点的四个服务端口比，跨服务也算（这个站点的后端端口不能是那个站点的网页端口）。撞了代理的端口、在自己的 `protect_ports` 里，照旧是 400（6.3）。别的站点的 `protect_ports` 不算冲突：那份名单是那个站点防着自己去用的（新建这个站点那一刻别的站点名单里有的端口，已经并进了它自己的名单，按自己的名单算）。`message` 里逐个写明哪个服务的哪个端口、撞上了哪个站点的哪个服务。
- **工程名什么时候锁**。站点的名字就是工程名，带站点的路径、登记表、文件夹名都跟着它，所以建好之后不能改；要用别的工程，新建一个站点。工程代号、工程文件夹这些别的参数照旧能改（`name` 原样带回来就行）。
  - 默认站点以外的站点：建好就锁。`name` 只能是它盘上现在的工程名或者登记的名字（去掉首尾空白后一字不差）。
  - 默认站点：还没配置（盘上的工程名是空的）时不锁，配置时取名；配置过之后就锁。发布包的缺省配置（`stack.default.toml`）里带着样例工程名的，默认站点的工程名还是那个样例名时不算配置过，还能改。
  - 只管默认站点一个的代理（`caps` 里没有 `sites.v1`）不锁，和原来一样。
  - 模拟数据的站点（`GET /v1/info` 的 `mock` 为 `true`）不读也不写 `stack.toml`，工程名只在状态里：上面说的「盘上现在的工程名」换成最近一次状态里的工程名（状态说还没配置就是空的），别的都一样。
  - `GET /v1/config` 的 `project_name_locked` 就是这个判断的结果：`true` 时界面把工程名显示成只读。
- **别的站点占着什么**：照各站点盘上的配置现读；改的不是默认站点时，默认站点另外还按代理最近一次采到的状态算（同 6.12.1）。还没落到盘上的也算：别的站点已经收下、还没做完的 `configure` 任务里的工程名和工程代号；正在新建、还没登记的站点要的名字、工程代号和四个端口。反过来，新建站点的校验（6.12.1）也把别的站点正在保存的工程名和工程代号算进去。
- **不会两边同时查过**：改工程参数、改服务设置、新建站点（收下的时候，以及登记前再对一遍到登记完）过同一把机器级的锁，一个一个来。两个站点同时要同一个工程代号或端口，先到的收下，后到的被拒绝。
- **只改自己的文件**：保存成功写的只有这个站点自己的 `stack.toml` 和它自己 `work\` 下的配置，别的站点的文件一个字节都不动。各站点 `[guard] protect_ports` 里别的站点的端口、别的站点名单里的端口都是新建那一刻写进去的，之后别的站点改了端口、改了名单不会回头补进去——挡住站点之间撞端口靠的是这一节的对照，不是那份名单。
- **审计**：被拒绝的 `config.services`，`result` 是错误码，`args` 是 `{ database, backend, rs_server, frontend }`（请求里要的四个端口）；被拒绝的 `job.configure`，`result` 是错误码，`args` 照常。

老代理没有这一节的检查，也不报 `project_name_locked`。

### 6.13 服务守护：`GET` / `PUT /v1/watchdog`、`POST /v1/watchdog/resume`〔新增〕

Spec 045。stack 管的服务被外部关掉（记录还在、进程没了：`state = bad`、`reason_code = not_running`）时，代理里的守护交一个单服务启动任务把它起回来；人停的（`stopped`）、停用的（`disabled`；用远端数据库时本机的数据库就是这样）、别的毛病（`health_failed`、`port_taken`……）一概不动。守护每个站点各一份；带站点的写法照 6.12：`/v1/sites/<名字>/watchdog`、`/v1/sites/<名字>/watchdog/resume`。类型在 `deploy-dash-proto\src\watchdog.rs`，路径常量 `paths::WATCHDOG`、`paths::WATCHDOG_RESUME`；能力名 `watchdog.v1`（`CAP_WATCHDOG`），每个站点都报，没有这一项的代理不自动重启，客户端不显示守护的东西。

**怎么判**（数在 `agent.toml` 的 `[watchdog]`：`enabled`、`confirm_samples`、`window_minutes`、`max_restarts`、`backoff_secs`，缺省是开、3、10、3、`[0, 30, 120]`）：

- 连续 3 份快照（约 6 秒）都是「进程不在」才动手，中间好一次从头数。
- 有任务在跑、`run\stack.lock` 被占着（有人在服务器上直接跑 stack 命令）时等；它依赖的服务也不在时先起依赖（比如先数据库、后后端），依赖是人停的就不起、提醒一次。
- 一轮只起一个；守护上一个任务的结果回来之前不交下一个。第 n 次离上一次结束至少等 `backoff_secs` 的第 n 项（马上、30 秒、2 分钟）。
- 10 分钟里自动重启了 3 次还起不住，再要起时就暂停这个服务、发一条警告通知。暂停存盘（`<站点根>\run\gui\watchdog.json`），代理重启以后照样暂停；窗口里的次数只在内存里，代理重启以后从头数。
- 暂停以后三种办法恢复：人手动把它启动成功、`POST /v1/watchdog/resume`、开关关了再开。

**快照里的 `watchdog`**（`WatchdogView`，3.3）：`{ enabled, services[] }`，`services` 固定四项，顺序同快照的 `services[]`。每项（`WatchdogService`）：

- `service`；`state`：`idle`（没事：在跑、是停着的，或者开关关着）、`suspect`（看到进程不在，还没连续够次数）、`waiting`（要起，在等别的任务、依赖、退避，或者正在交任务）、`restarting`（守护交的任务在起它）、`blocked`（依赖是人停的：不起，提醒过一次）、`paused`（暂停了）；不认识的取值读成 `unknown`。
- `reason`：为什么是这个状态，给人看（「进程不在（连续第 2 次）」「数据库停着，不自动重启后端」）；没什么好说的是空串。
- `restarts_in_window`：窗口里已经自动重启了几次。`paused`、`paused_reason`（没暂停是空串）。
- `last`：最近一次自动重启（`WatchdogRestart`），没有过是 `null`。

守护在快照发出以后才看这一轮的样本，所以快照里的 `suspect`、`waiting` 比服务状态晚一轮（约 2 秒）；交了任务、发了提醒、暂停、任务结果核完、点了开关或恢复，都马上再发一份快照。

`WatchdogRestart`：`{ at, service, pid, job_id, result, result_text }`。`at` 是交任务的时刻；`pid` 是被关掉的那个进程号，守护没见过它有进程是 `null`；`result`：`running`（任务还没结束）、`ok`（做完、退出码 0）、`failed`（别的退出码、后端没接、取消了、没等到结果）、`unknown`（代理中途重启过）；`result_text` 是结果那句话（「已起好」「退出码 1：…」，最多 200 字），任务还没结束是空串。

**`GET /v1/watchdog`** → `WatchdogResponse`（样例 `watchdog.json`）：`schema`、`agent_version`，快照那一节的 `enabled`、`services` 平铺在顶层，外加 `recent[]`：最近 20 次自动重启（`WatchdogRestart`），新的在前。免令牌模式（6.10）下和别的只读接口一样不要令牌。

**`PUT /v1/watchdog`**，请求体 `{ "enabled": false }`（`WatchdogSetRequest`）：要令牌。关了以后不再动手，每个服务回 `idle`；关了再开，暂停都清掉。点过开关，开关就记进 `watchdog.json`，代理重启以后照旧，不再跟着 `agent.toml`。存完盘、重发了快照才回，回的和 `GET` 一样。审计 `watchdog.set`：`args` 是 `{ enabled }`，`result` 是 `ok`。

**`POST /v1/watchdog/resume`**，请求体 `{ "service": "backend" }`（`WatchdogResumeRequest`）：要令牌。恢复一个暂停了的服务：暂停清掉、窗口里的次数从头数，守护接着管（还是不在就照常数够次数再起）；存完盘、重发了快照才回。没暂停回 200、什么都不改。回的和 `GET` 一样。审计 `watchdog.resume`：`args` 是 `{ service }`，`result` 是 `ok`，没暂停是 `not_paused`。

**错误**：请求体认不出、`service` 不是四个服务之一 → 400 `bad_request`，不记审计；没带令牌（免令牌模式下的两个写接口也一样）→ 401；方法不对 → 405（`/v1/watchdog` 带 `Allow: GET, PUT`，`/v1/watchdog/resume` 带 `Allow: POST`）；带站点的路径里没有这个站点 → 404 `site_not_found`。

**守护交的任务**：种类还是 `start`（不加新的任务种类），`args.service` 是那个服务，`by` 是「守护」（`WATCHDOG_BY`），`from` 是 `local`（`WATCHDOG_FROM`），`note` 写原因（「进程 12345 不在了」）。和人交的任务过同一把提交锁、进同一张任务表：两边同时到只收一个，人晚了回 409 `busy`，守护晚了这一轮就不交。守护的任务在跑时人点停止，和别的任务在跑时一样回 409 `busy`，不打断它。

**守护自己记的审计**：`from_ip` 是 `local`，`client` 是「守护」，`site` 照它登记的名字。`watchdog.restart`：交任务时一条，`result` 是 `accepted`，`args` 是 `{ service, pid, why }`；结果回来再一条，`result` 是 `ok` / `failed`，`args` 是 `{ service, message }`；两条都带 `job_id`。`watchdog.pause`：`result` 是 `paused`，`args` 是 `{ service, why }`。

**通知**（`/v1/notices`）：交任务时「自动重启<服务>」（`info`）；依赖是人停的「<服务>没有自动重启」（`warning`，同一件事只提醒一次）；暂停时「<服务>暂停自动重启」（`warning`）。

老代理没有这一节：不报 `watchdog.v1`，快照里没有 `watchdog`，这三个端点回 404。

### 6.14 异地协同：`/v1/collab/*`、`/v1/collab/group`、`/v1/broker/*`〔新增，2026-11-23 定稿〕

规范 046 第 8.3 节，实况见规范 047 第 4 节。四样能力：

- `collab.v1`（`CAP_COLLAB`）：代理有 `/v1/collab/*`（含组定义）。带站点、不带站点的 `/v1/info` 都报。有它只说明代理会转发，后端编没编协同看 `/v1/collab/status` 的结果。
- `collab.activity.v1`（`CAP_COLLAB_ACTIVITY`）：代理有 `GET /v1/collab/activity`（路径常量 `COLLAB_ACTIVITY`）。带站点、不带站点的 `/v1/info` 都报，不进只对默认站点开放的那一组。有它只说明代理会转发，后端有没有这个路由看调用结果（没有则 501 `collab_unsupported`，面板改走降级）。
- `collab.events.v1`（`CAP_COLLAB_EVENTS`）：代理有 `GET /v1/collab/events`（路径常量 `COLLAB_EVENTS`）。报法同 `collab.activity.v1`。后端没有这个路由时同样是 501 `collab_unsupported`。
- `collab.management.v1` 表示代理支持条件写。操作前还要逐站核实配置响应中的 `data.write_guard.protocol = 1`。涉及托管账号时另查机器级 `/v1/broker/status` 的 `write_guard.protocol = 1`。混合版本可查看，缺少条件时禁止退回旧写接口。
- `broker.v1`（`CAP_BROKER`）：代理有 `/v1/broker/*`。机器级，只在默认站点的 `/v1/info` 报（和升级那一组一样，带着别的站点来问时从 `caps` 里拿掉）。装没装 mosquitto 看 `GET /v1/broker/status` 的 `installed`，不看这项。

路径照 6.12：不带站点是默认站点，带站点是 `/v1/sites/<名字>/collab/…`。都要令牌。`/v1/broker/*` **只认不带站点的路径**；`/v1/sites/<名字>/broker/…` 回 404 `not_found`，不管那个站点在不在。CBA 下载不经代理。

**转发**（`CollabForward`：`{ schema, agent_version, site, data }`，`data` 是后端正文原样；`site` 是站点名，默认站点还没配置时是空串）。代理把请求转到 `127.0.0.1:<该站点后端端口>` 的同名路径，查询串在收件箱列表和实况上原样带上。

| 代理 | 后端 | 超时 | 审计 |
|---|---|---|---|
| `GET /v1/collab/status` | `GET /api/v1/collab/status` | 10 秒 | — |
| `GET /v1/collab/config` | `GET /api/v1/collab/config` | 10 秒 | — |
| `PUT /v1/collab/config`（仅 `check_only: true`） | `PUT /api/v1/collab/config` | 10 秒 | — |
| `GET /v1/collab/peers` | `GET /api/v1/collab/peers` | 10 秒 | — |
| `GET /v1/collab/doctor` | `GET /api/v1/collab/doctor` | 30 秒 | — |
| `POST /v1/collab/test-broker` | `POST /api/v1/collab/test-broker` | 15 秒 | — |
| `GET /v1/collab/inbox` | `GET /api/v1/collab/inbox`（查询串原样） | 10 秒 | — |
| `GET /v1/collab/activity` | `GET /api/v1/collab/activity`（查询串原样，`recent` 缺省由后端取 20，合法 1–50） | 10 秒 | — |
| `GET /v1/collab/events` | `GET /api/v1/collab/events`（查询串原样：`limit` 缺省 100、合法 1–500；`kind` 逗号分隔；`dbnum`；`peer`；`before` / `after` 是事件 id） | 10 秒 | — |
| `POST /v1/collab/inbox/<id>/retry` | `POST /api/v1/collab/inbox/<id>/retry` | 10 秒 | `collab.inbox_retry` |
| `POST /v1/collab/push` | `POST /api/v1/collab/push` | 10 秒 | `collab.push` |
| `POST /v1/collab/pull` | `POST /api/v1/collab/pull` | 30 秒 | `collab.pull` |

`GET /v1/collab/activity` 的 `data` 同规范 047 第 4.1 节：`generated_at`、`location`、`queued`、`in_flight`（没有正在处理的行时是 `null`；`stage` 是 `judge` / `download` / `verify` / `swap`；`bytes_total` 未知时是 `null`）、`published`（每条可带 `diff`：`{ inserted, deleted, modified }`，没有 diff 时是 `null`）、`landed`（`outcome` 是 `landed` / `skipped` / `dead` / `retrying`；可带 `increment`：`{ state, task_id }`，`state` 是 `queued` / `running` / `done`；`error` 已脱敏）。不记审计，有任务在跑也不回 `busy`。带站点的写法是 `/v1/sites/<名字>/collab/activity`。模拟站点按当前时间 12 秒一圈推进：`in_flight` 每 2 秒一拍，依次是 `judge`、`download`（约 25%、62%、95%）、`verify`、`swap`；上一笔 `landed` 的 `increment.state` 在同一圈里走 `queued`（0–4 秒）、`running`（4–8 秒）、`done`（8–12 秒）。应答里固定带 2 条含 `diff` 的 `published`，以及若干 `landed`。

成功是上面的信封。失败是 `ErrorBody`：快照里后端没在跑 → 409 `backend_down`（「后端未运行」）；后端对协同接口回 404 且 `code` 不是 `collab.` 开头（没编特性或版本太旧）→ 501 `collab_unsupported`（「后端版本不支持异地协同」）；后端处于设置模式时拒绝：后端回 503 `collab.setup_mode`（「后端处于设置模式，协同服务未就绪」）；老版本设置模式把未挂上的路径回成 200（正文 `mode` 为 `setup`）时，代理兜底拦截为非 200 错误，不再包成成功；后端 4xx → 原状态码、原 `code`、原 `message`，`detail` 接在 `message` 末尾（`（字段 broker.port：…）`，只有 `param` 时是 `（参数 …）`）；后端 5xx、连不上、超时 → 502 `internal`。站点有任务时配置预检和管理写入返回 409 `busy`。请求体上限 64 KiB。

**条件写与恢复**（2026-12-17，外层 `schema` 仍为 1）

旧版直接写配置、删除配置、激活、停止，以及直接 PUT 或 DELETE 组定义、托管账号均返回 428。配置预检、连接探测、收件箱重试和推拉保留原路由。代理不向旧后端转发无条件变更。后端通过独立的 `POST /api/v1/collab/management` 在生命周期锁内核对配置、运行身份和预留。配置与实际运行可能处于不同代次，`active` 单独不能证明刚保存的配置已生效。

每次操作生成 32 位十六进制 `operation_id`。站点请求体为 `{ operation_id, phase, plan, action?, input? }`。确认时固定 `plan` 内的 `site, project_code, group_id, location, kind, actions, expected, target, confirm`。其中 `expected` 使用读取到的完整 `{ group, write_guard }`，无组时显式传 `group: null`。目标组 `target` 必须通过成员、分库和工程检查。计划中不得携带密钥。

1. 对每个站点发送 `prepare`，检查 `prepared`、已完成的有序前缀 `completed` 和配置代次 `generation`。预留有效期为 300 秒。再逐站 `verify`，必要时复核中继。任一站拒绝就停止，释放已请求的预留。
2. 按 `actions` 顺序逐步 `apply`，每次仅提交一个 `action`。新建通常为 `config → group → activate`，轮换为 `config → activate`，启停为 `activate` 或 `stop`。只有 `config` 通过 `input` 传配置和密钥。激活后核对 `active`、`running_generation` 与 `config_generation` 均符合预期且 `pending_activation = false`。应答丢失时按本次保存的代次复查。
3. 移出和解散对退出站点执行 `stop → delete-config → delete-group`，保留同步台账与归档。移出时对剩余站点写入更高版本的组定义。最后一个成员必须走解散，`target: null` 并传入与组标识一致的 `confirm`。所有站点完成后再清理托管账号。
4. 无论成功与否均发送 `release`。用 `receipt` 查询本站最近一次操作的 `completed` 和 `reserved`。重试使用原操作号和原计划重新预留、复核，仅补未完成步骤。已完成的相同步骤返回 `replayed`。站点将操作号、计划和状态摘要、期限及已完成步骤保存到 `collab-operation.json`。并发变更或回执不匹配时先刷新核对。跨站没有全局事务，已成功的步骤会保留。

审计使用 `collab.management` 和 `broker.management`，不记原始请求。口令和共享密钥不得进入组定义、回执、日志和审计。

**组定义**存放在站点的 `run/gui/collab.json`。GET 返回 `{ schema, agent_version, site, group }`，不存在时 `group` 为 `null`，解析出错另带 `parse_error` 并禁止覆盖。写入前复核旧定义和版本，再用临时文件原子替换。组和成员标识必须符合 `^[A-Za-z0-9][A-Za-z0-9_-]{0,31}$`，位置不分大小写唯一。成员列表不能为空。库号在 1–2147483647 内，全组不可重复，允许只接收的成员。

**broker** 是安装根上的一个 mosquitto，不是某个站点的。程序在 `<安装根>\bin\mosquitto\`（`mosquitto.exe`、`mosquitto_passwd.exe`）。配置、口令文件、ACL、持久化在 `<安装根>\run\broker\`（`mosquitto.conf`、`passwd`、`acl`、`data\`、`broker.json`），日志在 `<安装根>\logs\broker.log`，启动失败的标准错误在 `<安装根>\logs\broker.err`。这几处升级不覆盖。`broker.json` 记 `{ schema, desired, bind, port, accounts, pid, started_at, started_ticks, last_error }`，没有口令。`desired` 是 `running` 或 `stopped`。

| 方法 | 路径 | 请求 | 应答 | 审计 |
|---|---|---|---|---|
| `GET` | `/v1/broker/status` | 查询串可不写；可带 `?port=<u16>` | `BrokerStatus` | — |
| `POST` | `/v1/broker/start` | `BrokerStartRequest`：`port`、`bind` 都可不写，缺省取 `broker.json`，再缺省 1883、`0.0.0.0` | `BrokerStatus` | `broker.start`（`args` 是 `{ port, bind }`） |
| `POST` | `/v1/broker/stop` | — | `BrokerStatus`；`desired` 记 `stopped`，代理重启后不再拉起 | `broker.stop` |
| `GET` | `/v1/broker/accounts` | — | `{ schema, agent_version, accounts }` | — |
| `POST` | `/v1/broker/management` | `{ operation_id, phase, group_id, project_code, kind, port, expected, ensure_running?, password? }` | 复核或操作回执 | `broker.management` |


中继请求使用同一操作号，`expected` 是确认时的中继 `write_guard`。`phase` 依次为 `verify`、`apply`，`kind` 可取 `create, edit, add, rotate, dissolve`。复核旧账本时，仅在本机唯一组定义、工程、账号和运行中继一致时记录归属。手动停止的已有中继不会在轮换时自动拉起。账号写入成功但 ACL 或重载失败时保留待完成回执，使用原请求重试。需要运行时必须同时检查 `running`、`desired`、`port` 和 `started` 或 `reloaded`。解散只删除相应账号，最后一个账号移除后停止中继。

账号名是 `collab-<group_id>`，全组成员共用。口令少于 16 个字符 → 400 `bad_request`。`group_id` 不合标识格式 → 400 `bad_request`。没装 mosquitto → 409 `broker_not_installed`。一个账号都没有就 `POST /v1/broker/start` → 409 `rejected`（「先建账号」）。端口被别的进程占着 → 409 `broker_port_taken`，`message` 里带占用者的 pid 和程序名。已经在跑、端口和绑定都没变：幂等，回现状。建或改账号时重写口令文件（`mosquitto_passwd`）和 ACL；broker 正在跑就重启它让配置生效（`reloaded: true`），重启失败 → 500 `internal`（账号已经写入）。ACL 每个账号三行、此外什么都没有：`user collab-<group_id>`、`topic readwrite Sync/E3d/<group_id>`、`topic readwrite Sync/E3d/<group_id>/#`。配置里 `allow_anonymous false`，并打开持久化。

`BrokerStatus` 的 `firewall.command` 是一条 `netsh advfirewall firewall add rule`（规则名 `AiosCollabBroker-<端口>`），给管理员复制。代理不执行。`port_owner` 只在端口被**别的**进程占着时有 `{ pid, name }`，自己的 broker 占着是 `null`。`GET /v1/broker/status` 可带 `?port=<u16>`：传入时 `port_owner` 改探这个端口（向导预检还没保存的新端口）；不传仍探已保存的端口。非法端口回 400 `invalid_input`。`version` 是 mosquitto 自报的版本；没装是空串。

代理启动时：`desired = running` 且记的进程不在（pid 加上启动时间对不上，或程序名不是 `mosquitto.exe`）就拉起。失败写 `last_error`，之后每 60 秒再试一次，同一种失败不反复记日志。整包升级换文件前停掉这个进程（不改 `desired`），换完或换回之后按 `desired` 拉起。broker 进程和代理不是父子关系，代理退出不影响它。

老代理没有这些路径（404 `not_found`），`caps` 里也没有 `collab.v1` / `collab.activity.v1` / `broker.v1`。

**和规范 046 对过、有意留下的差别**（以本段和代码为准，不另改规范）：

- 站点 `code` 为空不写出这个键（6.12 的 `SiteSummary` 表已经写了：空串按缺省读成空串）。
- `broker.json` 比规范 8.3.4 多 `last_error`、`started_ticks`（上面的字段已经列上）。
- 启动失败的标准错误在 `logs\broker.err`，不只 `logs\broker.log`。
- `mosquitto.conf` 里的路径写成正斜杠、不加引号：mosquitto 2.1 会把引号当成路径的一部分。安装根路径因此不能含空格，空格会被切成下一项。
- 口令经 `mosquitto_passwd -b` 写入，会短暂出现在该进程的命令行上。不进 `broker.json`、不进日志、不进审计。
- broker 正在跑时改账号或删账号，随后重启失败回 500 `internal`，账号变更已经写入（上一节已经写了改账号的那一种）。
- 查询串 `?mock=` 只被模拟站点的协同路由读取，用来换假场景。真实站点不解释它；收件箱那条仍把查询串原样转给后端。
- 后端（`/api/v1/collab/*`，除上面的设置模式外代理原样转发）：没有 `shared_secret` 时下载 CBA 回 404 `collab.not_configured`。对端水位或本站水位缺一边时，peers 里该项的 `lag` 是 `null`。回环检查也放行 IPv4 映射地址 `::ffff:127.0.0.1`。还没有被拒的对端清单时，doctor 的 `peers.signature` 是 `ok`。探测 broker 用的 MQTT client id 是 `probe-<进程号>-<时间戳>-<序号>`（进程内唯一，避免并发探测互踢）。对外时间是 RFC3339，UTC 写成带 `+00:00`，不写成 `Z`。
- 后端 `/api/v1/collab/archives/{name}` 支持 `GET` / `HEAD` 与 HTTP `Range`（`206 Partial Content` / `416`，`Accept-Ranges: bytes`）。

---

### 6.15 数据管理：`/v1/db/*`〔新增〕

ADR-109。网页的「数据管理」页照 Surrealist 浏览站点库里的表、执行 SurrealQL。代理直连本站点的 SurrealDB（HTTP `POST /rpc`，CBOR），不经后端；不用 `/sql`，它把记录 ID、时间、小数这些都变成字符串（实测）。类型在 `deploy-dash-proto\src\db.rs`，路径常量 `paths::DB_INFO`、`DB_TABLES`、`DB_TABLE`、`DB_RECORDS`、`DB_COUNT`、`DB_RECORD`、`DB_QUERY`、`DB_WRITE`、`DB_STORAGE_VERSION`、`DB_STORAGE_VERSION_STAMP`。数据管理支持以下四项能力，具体以站点上报为准。

- `db.v1`（`CAP_DB`）：有下面的读接口和 `POST /v1/db/query`。
- `db.migration.v2`（`CAP_DB_MIGRATION`）支持跨库比对和迁移，能否写入见 6.15.1。
- `db.legacy_export.v3`：完整镜像（取代未发布的 v2），不接受 mode、选表或续传，不读取或更新旧游标。

**旧库镜像**（`/v1/db/legacy-export/`，可带站点前缀，所有请求需令牌）：

- `POST preview`：只收 `target`（沿用迁移连接字段，独立旧库的库级 OWNER，仅限可信网络；模拟站点发空对象）。返回 `source`、`target`、`tables`、`excluded`、`digest`、`warnings`、`trial`、`writable` 和绑定站点、令牌及来源地址的 15 分钟一次性 `plan`。源业务记录用 VIEWER 读取。目标凭据仅在内存中使用。
- `POST start`：仅收 `plan`、`confirm:true`、`confirm_cleanup:true`、`writes_paused:true`、`backup_confirmed:true`、`confirm_trial`（必须与预览的 trial 相同）。需站点可写、代理允许写入、先停写两库并备份目标。镜像属性、模型、房间全清单；目标独有的范围内记录也将删除。保护校审、人工纠正、站点运行状态和函数，保留原表定义及索引。显式补建缺失表及暂存不属于最终业务事务。
- 缺完整性证据时，非空目标拒绝，独立空库仅能试导；同库、身份不符、写入未完成、危险表结构或未收尾的暂存阻断。范围取显式身份的完整 `GET /api/v1/dbnums` 返回的 `mirror_scope`（登记 MDB 的元素库及配置补充库），不使用面板缓存，不触发追平文件。未升级的后端无法给出完整证据。
- `GET progress?job_id=…`：未指定任务号时查询当前操作者最近的一次。阶段 `checking/staging/committing/verifying/cleanup/finished` 与业务提交 `not_started/unknown/rolled_back/committed` 分离；`cleanup_pending` 表示暂存尚未确认清理。逐表 total、target_count 是源行与原目标行；staged 是已核对暂存，inserted、cleared 只在确认提交后计入，generated 是额外兼容行，verified 是已通过独立回读的行数。只把非模拟、非试导、已提交、回读通过且暂存已清的成功任务视为正式验收。
- `POST cancel`：传 `job_id`、`confirm:true`。仅复核和暂存可取消；不允许通用任务取消绕过。
- `POST recover`：重新提交 `job_id`、`target`、`confirm:true`；核实目标摘要与本次随机暂存表的提交记录。已提交时仅补回读或清理，不重做导入。提交状态仍不明确时保留现场并阻止重复清库。代理重启后查 `GET /v1/jobs/<id>` 的脱敏 `legacy_export`，不持久化连接凭据或目标地址。
- `db.storage_version.v1`（`CAP_DB_STORAGE_VERSION`）：有 `GET /v1/db/storage-version` 和 `POST /v1/db/storage-version/stamp`。
- `db.write.v1`（`CAP_DB_WRITE`）：开着写模式（`agent.toml` 的 `db_write`，缺省 `true`），有 `POST /v1/db/write`。`db_write = false` 时不报这一项，`DbInfo.write_allowed` 是 `false`（网页据此把「写模式」按钮置灰、说明原因），`/v1/db/write`、`/v1/db/migration/start` 与 `/v1/db/storage-version/stamp` 回 403 `db_write_disabled`。

带站点的写法照 6.12：`/v1/sites/<名字>/db/…`，连的是那个站点的库。**都要令牌，免令牌模式（6.10）下也一样。**

**找库**（和 `stack.ps1` 一致）：地址是站点 `stack.toml` 的 `[database] host`（缺省 127.0.0.1；写 `0.0.0.0`、`::`、`localhost` 的连 127.0.0.1），端口 `[database] port`。root 账号只看后端配置 `<[backend] work_dir，缺省 work\backend>\DbOption.toml` 的 `v_user` / `v_password`（起库用的就是它）；命名空间与库是同一份的 `surreal_ns` / `project_name`。只看后端用的这一个 ns/db，不能换。

**只读账号**：读接口和 `POST /v1/db/query` 用库级 VIEWER 用户 `deploy_dash_viewer`。代理第一次用某个站点的库时用 root 建（`DEFINE USER OVERWRITE … ON DATABASE … ROLES VIEWER`），口令随机 24 个字，存在 `<站点根>\run\gui\db_viewer.json`，不出代理；文件丢了、ns/db 换了、库回 401 时重建一次。建不起来回 `auth_failed`，不拿 root 顶替。库级用户的 Basic 认证要带 `surreal-auth-ns` / `surreal-auth-db`（不带是 401，实测）。只读账号下 `DEFINE`、`REMOVE` 一类报权限错；`CREATE`、`UPDATE`、`DELETE` 不报错、返回空、数据不变（SurrealDB 2.1.4 实测）。这个用户留在库里，要删用 root 执行 `REMOVE USER deploy_dash_viewer ON DATABASE`。

**答复**：成功和「读不到」都是 HTTP 200，顶层带 `schema`、`agent_version`、`state`、`reason`（同 6.11 的做法）。`state`（`db_state`）：`ok`；`not_configured`（没有 `stack.toml`、后端配置还没生成、里面没有库账号或 ns/db）；`db_down`（连不上库）；`auth_failed`（库不认账号）；`parse_error`（整段有语法错误，一条都没执行）；`timeout`（到点没答复，库那边可能还在算）；`too_large`（库的答复超过 32 MB，代理断开）；`error`（别的，`reason` 是库的原话）。`state = ok` 时 `reason` 也可能有话（一页太大只给了前几行）。不认识的取值按 `error` 读。

**带类型标记的值**：记录和结果里的值是 JSON。普通值照常；JSON 表达不了的写成 `{ "$surreal": <种类>, "q": <SurrealQL 写法>, "v": <普通 JSON 的写法> }`（`DB_TYPED_MARK`、`db_value_kind`）。`q` 能被库原样读回，网页编辑记录、生成语句都用它；表名、记录键的转义照 SurrealDB 自己的写法（`⟨…⟩`，纯数字的字符串键也这么写）。

| 种类 | `q` | `v` |
|---|---|---|
| `record` | `pe:13292_0`、`pe:⟨123⟩`、`pe:["a", 1]` | 同 `q` |
| `datetime` | `d"2026-11-26T08:00:00Z"` | RFC 3339 |
| `duration` | `1h30m`（微秒写 `us`） | SurrealDB 的写法（微秒写 `µs`） |
| `decimal` | `11.50dec` | 数字的文字 |
| `uuid` | `u"…"` | UUID 的文字 |
| `none` | `NONE` | `null` |
| `table` | `type::table("pe")` | 表名 |
| `bytes` | `encoding::base64::decode("…")` | 数字数组 |
| `float` | `1f`（值是整数的浮点；JSON 的 `1.0` 到了网页会变成整数） | 数字 |
| `int` | 超出 ±2^53 的整数 | 数字的文字 |
| `geometry` | `(x, y)` 或 GeoJSON 对象 | GeoJSON |
| `object` | 没有；用户数据里本来就有 `$surreal` 键的对象包一层，内容在 `o` | 没有 |
| `unknown` | 没有（NaN、无穷大、区间、认不得的标签） | 给人看的文字 |

含 `unknown` 的记录网页不许编辑。

| 方法 路径 | 参数 / 请求体 | 应答 |
|---|---|---|
| `GET /v1/db/info` | — | `DbInfo`：`version`（库自报）、`ns`、`db`、`viewer_ready`（只读账号能用）、`write_allowed`（同 `db.write.v1`）、`tables`（表数） |
| `GET /v1/db/tables` | — | `DbTables`：`tables[]` 是 `{ name, kind, define }`，按名字排（不分大小写）；`kind`（`db_table_kind`）是 `normal`、`relation`（`DEFINE TABLE` 里有 `TYPE RELATION`）、`view`（有 `AS SELECT`）；取自 `INFO FOR DB` |
| `GET /v1/db/table?name=` | 表名 | `DbTableInfo`：`fields[]`、`indexes[]`，每项 `{ name, define }`；取自 `INFO FOR TABLE` |
| `GET /v1/db/records?table=&start=&limit=&order=&dir=&filter=` | `start` 缺省 0；`limit` 缺省 50、夹在 1–200；`order` 列名；`dir` 是 `asc`（缺省）或 `desc`；`filter` 是 WHERE 子句，最多 2 KB | `DbRecordsPage`：`table`、`start`、`limit`、`rows[]`、`has_more`、`sorted`（这一页按 `order` 排了没有）、`time`（库报的用时） |
| `GET /v1/db/count?table=&filter=` | 同上 | `DbCount`：`table`、`count`（没数出来是 `null`） |
| `GET /v1/db/record?id=` | 记录 ID 的写法，最多 2048 个字 | `DbRecord`：`id`、`record`（没有这条是 `null`） |
| `POST /v1/db/query` | `DbQueryRequest`：`{ sql }`，最多 256 KB | `DbQueryResult`，用只读账号 |
| `POST /v1/db/write` | `DbWriteRequest`：`{ sql, confirm }` | `DbQueryResult`，用 root |
| `GET /v1/db/storage-version` | — | `DbStorageVersionCheck`：对照库内 `storage_version:current` 与后端期望版本（`matched` / `missing` / `mismatch` / `unavailable`）；仅当 `version` 缺失且 `pe` 表无行时回 `missing`，已有 `pe` 数据或 `version` 字段损坏回 `mismatch`（`stored: null`） |
| `POST /v1/db/storage-version/stamp` | `DbStorageVersionStampRequest`：`{ force, confirm }` | `DbStorageVersionStampResult`：仅在 `version` 缺失且 `pe` 表为空时静默写入；已有不同版本、`version` 损坏、或缺版本号但 `pe` 表非空时非 `force` 一律回 409 `version_mismatch`，`force: true` 且 `confirm: true` 覆盖写入（用 `MERGE` 保留 `schema_version`） |

- **一页记录**：`SELECT * FROM type::table($tb) [WHERE (<filter>)] [ORDER BY <列> ASC|DESC] LIMIT $lim START $start`。表名、条数、起点都是变量；列名照上面的写法转义；`filter` 原样括起来拼进去，靠只读账号兜底。多取一行判断 `has_more`。第一页按某列排序取不到行时（空列）照 Surrealist 退回不排序，`sorted = false`。一页的 JSON 超过 8 MB 时只给前面的行，`has_more = true`，`reason` 写明。20 秒超时。
- **总数**：`SELECT count() AS count FROM type::table($tb) [WHERE (<filter>)] GROUP ALL`，单独一次请求、10 秒超时，超时回 `state = timeout`（页面写「总数没数出来」，翻页照 `has_more` 走）。
- **一条记录**：`SELECT * FROM ONLY <record> $id`。ID 作变量、由库自己解析（数字键、标识符键、数组键都对），夹带的语句只会得到「不能转成记录」的错误（实测）。
- **查询与写**：`DbQueryResult` 是 `{ mode, statements[], truncated, error_line, error_column, elapsed_ms }`；`mode`（`db_mode`）是 `read` 或 `write`；`elapsed_ms` 是代理量的。`statements[]` 逐条 `DbStatement`：`{ status, time, result, rows, truncated }`，`status` 是库的原话（`OK` / `ERR`），`result` 是带类型标记的值（报错的那条是错误文字），`rows` 是结果为数组时的条数。每条最多给 1000 行，整个答复最多 8 MB，超了截断、标 `truncated`；60 秒超时。整段有语法错误时 `state = parse_error`、`statements` 为空，`reason` 是库的原文（带 `--> [行:列]` 和插入符），`error_line` / `error_column` 是出错位置（从 1 起）。库端超时以后还会把语句算完。
- **写**：没带 `confirm: true` → 409 `confirm_required`；`db_write = false` → 403 `db_write_disabled`。执行以后代理日志记一行（几条语句、几条报错）。网页进写模式、每次执行都先弹窗确认（ADR-109），代理这边只认 `confirm`。

**存储版本预检与写入**：`GET /v1/db/storage-version` 通过配置中的 `[backend] exe`（默认 `bin/aios-database.exe`）运行 `version --json` 探测后端期望版本，并在同一次只读查询里读取 `storage_version:current` 与 `SELECT VALUE id FROM pe LIMIT 1;`；二进制缺失或探测失败时回 `status = unavailable`（绝不伪造版本），缺 `version` 且确定 `pe` 为空时才回 `status = missing`，缺 `version` 但 `pe` 非空（或无法证实为空）以及 `version` 格式损坏时均回 `status = mismatch`（`stored = null` 并附 `reason`）。`POST /v1/db/storage-version/stamp` 在只看模式（`--watch`）回 501 `not_supported`；`db_write = false` 回 403 `db_write_disabled`；`force: true` 缺 `confirm: true` 回 409 `confirm_required`；版本不一致、格式损坏、或缺失版本号但 `pe` 表非空且 `!force` 时在单条 SurrealQL 事务内原子判重并回 409 `version_mismatch`；写入用 `UPSERT storage_version:current MERGE $record` 保留 `schema_version` 等字段。

**错误**：缺参数、参数太长或含控制字符、`dir` 不是 `asc` / `desc`、`start` / `limit` 不是非负整数、过滤超过 2 KB、语句为空或超过 256 KB、请求体认不出 → 400 `bad_request`；没带令牌 → 401（免令牌模式也一样）；方法不对 → 405（七个读接口 `Allow: GET`，`query` / `write` / `storage-version/stamp` `Allow: POST`）；只看模式写版本 → 501 `not_supported`；关闭写模式 → 403 `db_write_disabled`；版本冲突 → 409 `version_mismatch`；带站点的路径里没有这个站点 → 404 `site_not_found`。

**审计**：读接口不记。`db.query` 的 `args` 是 `{ sql, statements, errors, truncated }`，`sql` 截 2 KB；`db.write` 同样的 `args`，`sql` 截 4 KB，`confirm` 记 `true`；被 403 / 409 挡下的写只记 `{ sql }`，`result` 是错误码。`db.storage_version.init_stamp` 与 `db.storage_version.force_stamp` 记录 `{ force, previous, current, written, ns, db }` 及相应错误码（`not_supported` / `db_write_disabled` / `confirm_required` / `version_mismatch`）。其余情况 `result` 是答复的 `state`。语句进审计前过一遍隐去规则（第 7 节；含口令字样的整段隐去），结果不进审计。

**口令一类的属性**（`USER` 表的 `PASS` 等）原样给，不隐去：数据管理是要令牌的管理员工具（ADR-109 第 5 条）。

**模拟站点**（`mock`）用内存里的样例库答同一组路由：`pe`（37 条，带记录链接、时间、小数、时长、整数型浮点、数组）、`pe_owner`（关系表）、`pe_stats`（视图）、`TEAM`、`USER`。过滤只认 `字段 = 值`、`!=`、`CONTAINS`；查询按分号切语句，开头的词不认得就回语法错误（带行列）；只读下写语句回空、不生效，`DEFINE` / `REMOVE` 回权限错；写模式真改内存里的样例（`CREATE`、`UPDATE … CONTENT / MERGE`、`DELETE`），代理重启后复原。

老代理没有这一组：不报 `db.v1`，`/v1/db/*` 回 404。

#### 6.15.1 跨库迁移

类型定义见 `src/db_migration.rs`。六个 POST 都需要令牌，可通过 6.12 的站点前缀选择目标。目标来自该站点配置。源库必须与目标不同。浏览器请求中不能指定目标、SQL 或建表定义。

1. `connect` 接收 `DbMigrationConnect { host, port, ns, db, user, password }`。代理固定源主机解析出的地址，通过 HTTP CBOR RPC 校验现有库级账号仅有 VIEWER 角色。源库只读。目标库沿用数据管理的只读账号机制。模拟站点用内置样例，传空对象。成功返回 `session`、来源和目标标签、站点可写标志 `writable`、`idle_seconds`。会话按目标站点、请求令牌和客户端 IP 隔离，每站点最多 12 个，闲置 900 秒回收。凭据和计划只在内存保存。
2. `compare` 接收 `{session}`，使旧计划失效，返回新 `plan` 及 `tables`。每一项的 `source`、`target` 为表类型、模式和行数，缺表为 `null`，计数失败为 `count: null`。`fields` 和 `indexes` 列差异名称。`eligible` 表示可选，`selected` 表示默认选择，`reason` 给出原因。禁止迁移 E3D 可重建数据、站点控制及已退役的生成状态。属性表按 noun 字典和两库 PE 的 noun 识别。业务表、独立诊断及交付台账默认选择，`parse_error`、`geom_error` 需手选。
3. v2 的 compare 还返回 category（create / existing / blocked / protected / target_only）。POST /v1/db/migration/preflight 接收 {session, plan, tables:[{name,action}]}，要求列全候选表，不可重复。缺表 create_import，已有表 clear_import，均可 skip。检查两库、记录、关系删除影响、附件清单，返回 {preflight,files,reuse,bytes,blocked}，blocked 非空时不可启动。POST /v1/db/migration/start 在相同参数上增加 preflight、confirm:true、backup_and_paused:true；一次性凭证绑定会话、计划、策略和附件清单。服务端重新校验权限、结构、行数、清空范围和附件；旧版 replace 不再接受。成功返回 HTTP 202 JobAccepted，站点互斥。
4. `disconnect` 接收 `{session}`。已受理任务独立运行。取消请用 `POST /v1/jobs/<id>/cancel`。

5. 支持 db.migration.verify.v1 时，verify 只收 {"job_id":编号}。代理读取本站点已结束的迁移任务，不使用浏览器提供的表清单、预期数量或地址。按 migration.target_digest 核对目标库，复用既有 VIEWER 读取表目录和行数，不建账号，不连源库。重查先清除上次结论。响应 HTTP 200 为扁平 JobDetail，必须检查 migration_acceptance.passed，不能用 HTTP 状态或写入退出码代替验收。未检查时无此字段。任务列表保留验收摘要；详情还含 tables（name、actual、passed、message）、apis（path、status、rows、passed、message）。checked_at 是检查时刻；matched/expected 是行数相符表数/本次导入表数。未执行或无法读取的检查不能通过。任务不存在或非迁移任务返回 404，旧报告缺目标标识、写入失败、取消、并发或未结束返回 409，结果未落盘返回 500。

   固定请求目标站点的 GET /get_hole_data_all，检测 JSON 数组与目标 hole_data 的 _key、Code；迁移了 HOLE_RECORD 时还请求 GET /get_hole_record，对照 ZIP 内 hole_record_data.json 中的 _key 和 data 摘要。单次请求限 45 秒、64 MiB，解压最多 256 MiB，总检查限 180 秒。只允许整个任务无未迁业务表、至少包含一张孔洞表、所有行数和接口都通过时给出通过结论。审计 db.migration.verify 不记录响应正文或凭据。

**执行和结果** 先核验并复制校审附件，按安全结构创建缺失表（普通/关系、严格/宽松模式、受支持的字段与索引），不执行源库原始 DDL；事件、视图、无法核实的结构或不兼容的表阻塞。原表仅在明确授权时清空，先边后顶点。按 ID 分页与 CBOR 分批事务导入，先普通记录后真实关系，回读核对。失败或取消停止，不自动恢复。GET /v1/jobs/<id> 的 migration.tables 兼容历史报告，新增 action、cleared（确认清空行数）、batches（已确认提交批次），migration.files / pending_file / outstanding 分别列新增附件、待核查文件及未迁业务表。0 仅表示写入结束，7 部分完成，1 失败；取消或 lost 需核查最后操作。详见 INSTALL-remote.zh.md §3.1。

审计 `db.migration.*` 记录动作和受理结果，成功提交时含表名、迁移策略及任务号，任务结束时 `db.migration.finish` 沿用提交者身份，记录结果和退出码。审计不记录连接信息、会话、计划、记录内容或数据库原始错误。

**错误** 缺少认证返回 401。关闭写模式或只看站点禁止提交，分别返回 403 `db_write_disabled` 或 `not_supported`。缺少确认返回 409 `confirm_required`。会话失效返回 409 `migration_session_expired`。计划过期、保护表、结构变动或连接校验失败返回 409 `rejected`。站点已有任务返回 409 `busy`。无效选表清单返回 400 `bad_request`。

---

### 6.16 项目管理：`GET /v1/project`、`GET /v1/project/elements`〔新增〕

网页「项目管理」页用（ADR-108）。必备数据库就是 Meta 阶段的库：SYST / COMM / MISC / GLB / GLOB / DICT。两条都是**进页才读**：代理直接问自己的后端
（`GET /api/v1/project/meta`、`GET /api/v1/project/meta/{dbnum}/elements`），不缓存、不进状态轮询，状态的 `seq` 不变。模拟站点给一份内置样例。

- `GET /v1/project` → `ProjectMeta { schema, agent_version, state, reason, project, mdb, namespace, data_face, queue_paused, libraries[], warnings[] }`；
  `libraries[]` 是 `MetaLibRow { dbnum, db_type, project, file_name, file_path, file_latest_sesno, applied_sesno, applied_sesno_time, initialized,
  write_state, queue[], excluded, excluded_reason, excluded_detail, elements, nouns[] }`，字段含义同后端接口文档 §4.7.4。
- `GET /v1/project/elements?dbnum=<库号>&noun=&q=&start=&limit=` → `MetaElementPage { schema, agent_version, state, reason, dbnum, db_type, noun, q,
  start, limit, total, items[], redacted[], truncated[] }`；`items[]` 是 `MetaElementRow { refno, name, noun, sesno, owner, attributes }`。`limit` 缺省 50、上限 500；
  口令一类的属性后端不出（样例工程里是 USER 的 `PASS`、`PASEXT` 与 USWL 的 `LCKPSW`），键名列在 `redacted`；值太长的（数组超过 64 项、
  字符串超过 2000 字，如 COMM 的 `UCURD`）只给开头，键名列在 `truncated`（老后端没有这一项，读成空表）。没给 `dbnum` 或不是正整数回 400。
- **状态码**：读得出读不出都是 200，看 `state`（取值见 `project_state`：`ok`、`backend_down`、`backend_too_old`、`not_provided`、`error`）与 `reason`。
  后端对不认识的路由回空体 404 → `backend_too_old`；后端带着话的 404（登记表里没有这个库）→ `error`，那句话放在 `reason`。
- **鉴权**：`/v1/project` 与其余只读接口一样；`/v1/project/elements` 在免令牌模式（6.10）下也要令牌（SYST 里有 USER 一类账户信息），
  带站点的写法同样。只认 `GET`，其余方法 405 并带 `Allow: GET`。
- **重新初始化**走任务 `reinit_meta`（5.1）：代理交给后端 `POST /api/v1/project/meta/reinitialize`，排进数据队列就算这个任务做完，
  结果句说排上了哪几个库、哪些被阻断；每个库的进度在状态的 `jobs_summary.rows[]` 里看（行上 `pause_release = manual_reinit` 表示增量同步暂停中照样执行）。
- **新旧混用**：老代理没有这两个端点（404），`caps` 里也没有 `project`，客户端据此写「面板服务版本较旧」；老代理收到 `reinit_meta` 回 400（`kind` 不认识）。

### 6.17 名称口径：`GET /v1/name-diff`〔新增〕

网页「增量任务」页的「按名称」一档用。名称口径（gen-model ADR-098）：同一个库里 E3D 存的名称相同就是同一个构件，不看参考号；
给每个有名构件一行（新增、删除、修改、未修改，另标换没换参考号）。**进页才读**：代理把查询串校验后转给自己的后端
`GET /api/v1/name-diff`（后端接口文档 §4.17），不缓存、不进状态轮询，状态的 `seq` 不变。只读：不写任何东西，也不触发入库或生成。
模拟站点给一份内置样例。

- **查询串**：`dbnum`（必给，正整数）。入口三选一：
  - `from` + `b`：一批增量的会话区间（队列行的 `start_sesno` → `end_sesno`），基准由后端取会话链上 `from` 之前最近的那个会话；
  - `a` + `b`：两个会话之间；
  - 都不给：以上一次提资为基准，目标取这个库已入库的那个会话。

  可选：`refno`（范围节点，多个用逗号分开）、`category`（`added` / `deleted` / `modified` / `unchanged`，逗号分开）、
  `unchanged`（`renumbered` 缺省，只出换了号的未修改行 / `all` / `none`）、`rows`（`0` 只要单元汇总）、`limit`、`cursor`。
  别的组合（缺 `dbnum`、`a` 或 `from` 没带 `b`、`a` 与 `from` 同给、数不是非负整数）代理直接回 400 `bad_request`，不去问后端。
- **应答** `NameDiffView { schema, agent_version, state, reason, code, report }`：`report` 是后端的应答原样（`counts`、`units[]`、`rows[]`、
  `duplicates[]`、`same_name_elsewhere[]`、`skipped`、`truncated`、`next_cursor`、`warnings[]` 等，字段含义见后端接口文档 §4.17），
  代理不解释、不增删字段；读不到时是 `null`。
- **状态码**：参数对的请求读得出读不出都是 200，看 `state`（取值同 `project_state`）与 `reason`。后端对不认识的路由回空体 404 →
  `backend_too_old`；后端带着话的错误（会话不在链上、这个库还没入库、算了 300 秒没算完……）→ `error`，那句话放在 `reason`，
  后端的错误码（`SESSION_NOT_FOUND`、`INVALID_VERSION_PAIR`、`DB_NOT_INGESTED`、`COMPUTATION_TIMEOUT` 等）放在 `code`。
  后端冷算最多 300 秒，代理等 320 秒。
- **鉴权**与其余只读接口一样，带站点的写法同样。只认 `GET`，其余方法 405 并带 `Allow: GET`。
- **新旧混用**：老代理没有这个端点（404），`caps` 里也没有 `name_diff`，客户端据此写「面板服务版本较旧」；老后端没有
  `/api/v1/name-diff`，`state` 是 `backend_too_old`；老后端不认 `from`（按缺省入口处理或回 400），那句话照实放在 `reason`。

### 6.18 二进制 Hex 排查：`GET /v1/db-hex`〔新增〕

`caps` 里有 `db_hex` 的代理才有。代理把查询参数转给本站点后端的 `GET /api/v1/db-hex`，应答原样转回，只补 `schema`、`agent_version`、`state`、`reason`。读磁盘，免令牌模式下照旧要令牌。不进状态轮询。

- **查询参数**：`dbnum`（必填，正整数）；`extent`（1–65535）、`page`、`offset`（十进制或 `0x` 十六进制）、`length`（夹在 16–4096）、`reason`（报错原话，截 512 字，后端据它定位）；`failure_id`（失败记录的 `id`，见 3.3 的 `failures_24h[]`；1–64 个 `[A-Za-z0-9._-]`）；`view`（`captured` 看失败时保存的字节 / `current` 读当前文件）。空值当没给；别的写法代理直接回 400 `bad_request`，不去问后端。
- **取哪份字节**：带 `failure_id`、`view` 不是 `current` 时，后端打开那条记录，给失败时保存的那段字节；`view = current` 时读那条记录对应的当前文件，位置看 `extent` / `page` / `offset`，都不给就按那条记录自动定位。不带 `failure_id` 时和以前一样：读当前文件，按 `reason` 猜位置。
- **哪些失败不留字节**：模型半边没生成成（原因取自单元清单，原话里没有页坐标）这类与库文件字节无关的失败，后端不保存现场、记录上没有可打开的 `captured`，带 `failure_id` 打开时给的是当前文件并带 `note`。面板对这类行（消息含「根没生成成：」）不显示「查看 Hex」，与队列停滞同一条规矩。
- **应答** `DbHexDump`：`dbnum`、`file_name`、`file_path`、`file_size`、`extent`、`page`、`page_count`、`page_size_words`、`page_size_bytes`、`page_size_assumed`、`offset`、`offset_hex`、`requested_length`、`actual_length`、`truncated`、`page_type_be`、`page_type_hex`、`page_kind`（可缺省）、`first_words_be`、`slice_sha256`、`diag_code`（可缺省，带尾部 `k=` CRC-8）、`highlights[]`（可缺省，高亮区间）、`header_fields[]`（可缺省，页首已知字段解码）、`auto_located_from`、`error_reason`、`lines[]`（`{ offset, offset_hex, hex, ascii, crc8? }`）、`text`；另有 `source`（`captured` 失败时保存的字节 / `current` 当前文件）、`failure_id`（按哪条记录打开的，可缺省）、`captured_at`（那段字节保存的时刻，RFC 3339，只有 `captured` 有）、`note`（给人看的一句话，可缺省，例如那条记录没存字节、给的是当前文件）。
- **状态码**：参数对的请求读得出读不出都是 200，看 `state` 与 `reason`；后端没有这个接口（空体 404）时 `state = backend_too_old`。
- **新旧混用**：老后端不认 `failure_id`、`view`，照旧读当前文件，应答里没有 `source`：客户端当 `current`，并写明显示的是当前文件、不是失败时保存的字节。老代理不转这两个参数，结果同老后端。老代理、老后端的 `failures_24h[]` 没有 `id`，客户端不带 `failure_id`，和以前一样。
- **模拟数据**：带 `failure_id`、`view` 不是 `current` 时回 `source = captured`（带 `failure_id`、`captured_at`，`truncated = false`）；别的情况回 `source = current`。

### 6.19 规范校验目录与配置：`GET /v1/rule-check/overview`〔新增〕

只读汇聚当前站点后端（`gen-model`）4 条规则目录端点（`spatial`：`/api/v1/rule-check/rules`、`bran`：`/api/v1/rule-check/bran/rules`、`rooms`：`/api/v1/rule-check/rooms/rules`、`attrs`：`/api/v1/rule-check/attrs/rules`）与 `rule_check.toml` 外置配置的发现和解析结果，用于部署面板概览就绪度卡与「规范规则」只读页；不缓存、不写磁盘、不触发校验执行。模拟站点按当前快照状态返回对应禁用/离线摘要，后端就绪时返回夹具 `rule-check-overview.json`。

- **应答** `RuleCheckOverviewReply { schema, agent_version, at, backend_enabled, backend_port, backend_reachable, total_rules, ready_engines, total_engines, engines[], rules[], config }`：
  - `engines[]`：`RuleCheckEngineStatus { engine, label, endpoint, state, rule_count, http_status, error }`；`state` 为 `ok`、`unsupported`（后端返回 404/405/501）、`offline`、`disabled`、`error`、`unknown`。仅当状态快照确认站点已配置（`!first_run`）且后端进程健康（`SvcState::Ok`）时才向后端发起目录请求；未配置或非 `Ok` 状态直接生成 `disabled` / `offline` 摘要，不盲探端口。
  - `rules[]`：`RuleCheckCatalogRow { engine, id, issue, discipline, title, requirement, unit, threshold_mm, precise_refinable, relation }`。
  - `config`：`RuleCheckConfigSummary { state, explicit, active_path, backend_supports_config, candidates[], sections[], warning, rooms_configured, rooms_summary, scope_naming_configured, scope_naming_summary }`：
    - `state`：`loaded`、`default_only`、`missing_explicit`、`parse_error`、`unknown`；`candidates[]` 为 `{ source, path, exists, active }`，`source` 依次可为 `RULE_CHECK_CONFIG`、`dirname(DB_OPTION_FILE)`、`backend_work_dir`、`backend_resource`。
    - `backend_supports_config`：`true` 表示已确认后端支持读取 `rule_check.toml`（目录返回 `precise_refinable` / `relation`）；`false` 表示旧版本后端（仍沿用内置默认参数）；`null` 表示后端未就绪或未知。
    - 查找仅读取 `[backend]` 的 `work_dir` 与 `[backend.env]` 中 `RULE_CHECK_CONFIG`、`DB_OPTION_FILE` 两个路径键（Windows 大小写不敏感、Linux 区分大小写，其余 `[backend.env]` 绝不读取也不回传）；`sections` 仅列出 `rooms` / `scope_naming` 已出现项；解析错误仅报字节偏移范围与脱敏错误说明，不回传源码行内容。
    - `[rooms]` 白名单含全部 11 项（5 个字符串列表 + `cabinet_row_gap_max_mm`、`cabinet_row_depth_tol_mm`、`exit_min_spacing_mm`、`exit_2_room_len_mm`、`exit_3_room_len_mm`、`door_search_margin_mm`），`[scope_naming]` 含全部 5 个字符串列表；列表保持 `Option<Vec<String>>` 以区分未配置（`null`）与显式置空（`[]`）。
- **状态码**：只要代理路由合法均返回 HTTP `200`（单引擎离线或老后端 404 记入对应 `engines[].state`），其余 HTTP 方法返回 `405` 并带 `Allow: GET`。
- **鉴权与新旧混用**：与 `GET /v1/config` / `GET /v1/rooms` 同口径（令牌模式需 Bearer，免令牌模式 `--no-auth` 下对 `GET` 放行，支持 `/v1/sites/<名字>/rule-check/overview`）。老代理没有该端点（404）且 `/v1/info` 的 `caps` 不含 `rule_check`，新版网页据此跳过请求并提示代理版本较旧；老后端未开放个别目录接口时对应引擎记 `unsupported`，若后端尚不支持读取 `rule_check.toml`（`backend_supports_config = false`）界面不得误标本地配置「已生效」。

---

### 6.20 增量筛选 `GET /v1/increment-view`

供「增量任务 → 增量筛选」按需查询，能力为 `increment_view`。与 6.17 使用相同的鉴权、站点前缀、只读方法、320 秒后端超时和 `NameDiffView` 外层结构。代理不缓存结果，不加入状态轮询。

- `jobs_summary.recent[].data_applied` 表示有同库、同窗口且状态为 `applied` 的数据回执。任务 `partial` 仍按原口径统计失败。筛选可选已入库的增量批次，略过首次导入、补模型、被合并或未应用的任务。旧代理缺少该字段时沿用 `ok`。
- 代理要求 `dbnum` 为正整数，缺少或非法时返回 400。其余只转发 `site`、`since`、`until`、`by_name`、`by_unit`、`ignore_coordinate_roundoff`、`a`、`from`、`b`、`cursor`、`limit`，组合由后端校验。这里的 `site` 是设计库里的 SITE 节点，代理站点仍由路径指定。
- `state=ok` 时 `report` 是 [模型服务 §4.19](../../../docs/specs/web-service-api.md) 的完整应答，使用 `items`、`total`、`next_cursor`。时间、批次和会话参数均省略时查看最近一次已应用保存。滚动翻页和切换勾选用实际的 `a`、`b`。
- `ignore_coordinate_roundoff=true` 仅用于按名称查看。启用后 `report.hidden_coordinate_roundoff` 必须为非负整数，零表示没有可忽略的变化。缺少该字段时界面提示检查版本或取消勾选，避免误把旧服务的精确结果当作已筛选的结果。
- 老后端没有路由时返回 `backend_too_old`。模型服务返回的会话、SITE 等业务错误保留 `reason`、`code`。不回退到其他对比接口。模拟站点固定保存时间，仅用于检查界面和请求传递。

## 7. 安全（服务端）

- **监听**：`<根>\run\gui\agent.toml` 的 `listen`，**缺省 `127.0.0.1:8600`**；远程要显式改成 `0.0.0.0:8600` 或某块网卡的地址（命令行 `--listen` 优先）。端口不许在保护名单里（本机已知别人的端口 + stack.toml `[guard] protect_ports`）。按安装根取名的单实例互斥量，一次拿两个：`Global\AiosDeployDashAgent-<根路径 SHA-256 前 16 位>`（整台机器一个，开机时起在会话 0 的代理和登录后起的互相看得见）和同一哈希的 `Local\…`（老代理只认它，升级交接时新老互相认得）；拿不全就都放，打开时被拒绝访问也算已占。第二个实例退出码 2。
- **防火墙、登录自启、开机自启**（安装类子命令，不过网）：`open-firewall`、`install-autostart`、`install-boot-start`、`uninstall-autostart` **缺省只打印**要执行的命令（`--dry-run` 同义），加 `--apply` 才执行。`open-firewall` 的规则只放入站 TCP 本端口、只限代理的 exe、只在 Domain / Private，对方地址缺省本网段 `remoteip=localsubnet`；`--remote-ip <网段>` 可以换成具体的地址、网段、范围，`any`、`/0`、比 IPv4 /8（IPv6 /7）还宽的都不收——没有「不限地址」。
- **令牌**：第一次起来时生成（32 字节系统随机数，base64url 不带 `=`，43 个字），写 `<根>\run\gui\agent.token`：先建空文件、把它的权限表整个换成「不继承、只有当前账户一条 `(F)`」（`SetNamedSecurityInfoW`；文件上原来直接写着的别人的权限也一并换掉。拿不到当前账户的 SID 时退回 `icacls /inheritance:r /grant:r <账户名>:(F)`，这时直接写着的条目去不掉），再写内容、改名就位〔出入：设计写 `:R`；这里给当前账户 `(F)`，换令牌要改写文件；别的账户一样没有任何权限〕。内存里只留 SHA-256，比较是常量时间（`subtle`）。令牌文件换了（`rotate-token`）代理自己重读，旧令牌立刻 401。令牌不进日志、不进审计、`Debug` 打成 `••••`。
- **401**：按来源 IP 轻量令牌桶限流（桶内短延迟、超阈值后立即拒绝不阻塞连接槽位），记审计（刷屏时每 20 次记一次）。
- **审计**：`<根>\logs\gui\agent-audit.jsonl`，一行一个 JSON `{ t, from_ip, client, action, args, job_id, confirm, result }`；满 10 MB 改名 `.1`（盖掉旧的 `.1`）。请求是带着某个登记的站点来的（6.12），`client` 后面多一个 `site`（登记的名字）；对默认站点的操作没有这一项，写出来和只有一个站点时一样。`action`：`job.<kind>`（含被 400 / 409 / 501 挡下的，`result` 写原因）、`job.cancel`、`queue.pause` / `queue.resume`、`debug.fault` / `debug.fixture`、`auth.401`、`site.default_only`（只对默认站点开放的写接口被带着别的站点来调，`args` 是方法和路径）、`site.create`（新建站点，含被拒绝的，`result` 写原因；`args` 见 6.12.1）、`watchdog.set` / `watchdog.resume`（服务守护的开关和恢复，见 6.13）、`collab.management` / `broker.management` / `collab.config` / `collab.leave` / `collab.activate` / `collab.stop` / `collab.inbox_retry` / `collab.push` / `collab.pull` / `collab.group` / `collab.group_delete`、`broker.start` / `broker.stop` / `broker.account` / `broker.account_delete`（异地协同，见 6.14；`collab.config` 在 `check_only` 时不记，`broker.account` 只记 `group_id` 和 `created`）、`db.query` / `db.write`（数据管理，见 6.15；语句截 2 KB / 4 KB、过一遍隐去规则，结果不进审计，读接口不记）、`db.migration.*`（跨库迁移，见 6.15.1）；服务守护自己动手的 `watchdog.restart`、`watchdog.pause` 不是哪个请求来的，`from_ip` 写 `local`、`client` 写「守护」（6.13）。`args` 是请求里的 `args`（没有口令：新建站点只记给没给口令；协同的口令和共享密钥不进审计）。
- **能做的事的上限**：只会把白名单命令交给后端（第 5 节那张表）、读白名单文件、探路径（不列目录）、转发队列开关、把 `/v1/collab/*` 转到本机后端、按 6.14 读写组定义和托管安装根里的 mosquitto、按 6.15 在本站点的库上执行 SurrealQL（缺省用只读账号；写模式用 root，每次都要 `confirm`、进审计，`db_write = false` 可以整台关掉）。没有「执行任意命令」「读任意文件」「写任意配置」的接口；站点库里的数据在写模式下可以任意改，这是有意给管理员的（ADR-109）。防火墙仍只给命令、不代办。
- 代理自己的日志：`<根>\logs\gui\agent.log`（满 10 MB 改名 `.1`），也进 `agent` 日志来源。

---

## 8. 代理侧接口（不过网，给面板的适配器看）

`deploy_agent::AgentBackend` 和面板的 `StackDriver` 一一对应：`start(sink: EventSink)` ↔ `start(events)`，`send(BackendCommand)` ↔ `send(Command)`，`shutdown()` ↔ `shutdown(keep_services)`（服务一律留着），`label()` ↔ `source_label()`，`is_mock()` ↔ `!is_real()`；另有带缺省实现的 `can_stop_single_service()`（缺省 true；真实驱动适配器在受控 `dependents` 检查下同样可放开）。`BackendEvent` 与 `UiEvent` 同名同序，`BackendCommand` 与 `Command` 同名同序，`deploy_agent::JobKind` 对 `model::JobKind`。入口：`run_agent(AgentConfig, Box<dyn AgentBackend>)`（阻塞，已有实例时返回 `AlreadyRunning`），`start_agent(…)`（异步，返回 `AgentHandle`，单测和嵌入用）。

`BackendCommand::ListRooms` ↔ `BackendEvent::Rooms(RoomsRead)`〔新增〕：每个命令必有一个事件，读不到也要回（带 `state` 和原因）；给不出清单的数据来源回 `state = not_provided`。这个事件不进状态快照，只给 `GET /v1/rooms`（6.11）；代理只在收到那个请求时发这条命令。

`BackendCommand::ReinitMeta { dbnums }` ↔ `Command::ReinitMeta { dbnums }`〔新增〕：`dbnums` 为 `None` 是全部必备数据库；完事以一对
`JobStarted` / `JobFinished { kind: ReinitMeta }` 回来。两条只读接口不走命令：代理直接问后端（6.16）。

---

## 9. 和设计第 4 节的出入（以本文为准）

| # | 设计第 4 节 | 本文 | 为什么 |
|---|---|---|---|
| 1 | `GET /v1/logs/<源>?after=` | `GET /v1/logs?source=<源>&after=`（路径写法也认） | 派工单的写法；两种都收 |
| 2 | 日志「`after` 等于 `next` 时挂最多 25 秒」 | 显式 `wait=<秒>`，缺省不等；到点回 200 空行 | 只想看一眼的请求不被挂住 |
| 3 | `after` / `next` 只举了例子 | 1.3 定死：`after` = 手里最后一行，`next` = 这次最后一行；加 `more`、`oldest`、`newest`；不给 `after` 给最后 `max` 行 | 客户端要能写对 |
| 4 | 危险操作没带 `confirm` 回 400 | 409 `confirm_required` | 派工单 |
| 5 | `/v1/fs/probe` 回 `exists`、`is_dir`、`dir_count`、`sample` | 只回 `exists`、`is_dir`、`readable` | 派工单：不列目录 |
| 6 | 409 体 `{ "busy_job_id" }`；没有统一错误体 | 所有错误都是 `ErrorBody { error, message, busy_job_id }` | 客户端一套解析 |
| 7 | 任务状态 `running` / `done` / `cancelled` / `lost` | 多 `queued`、`rejected` | 代理先收下、再看后端接不接 |
| 8 | `PUT /v1/config/project` 回自动 `doctor` 的 `job_id` | 同一个任务号，`configure` 两步做完才结束，报告在 `result.doctor`；请求体多 `confirm` | 一个确认框对一个任务 |
| 9 | 任务输出 `run\gui\jobs\<编号>-<命令>.out.log` | `<编号>.log` + `<编号>.result.json` | 派工单 |
| 10 | `POST /v1/jobs/<id>/cancel` 能取消（`up` 除外） | 仅升级类任务在 `wait_idle` 等待空闲阶段、新建站点任务在拷程序的阶段可取消，其余回 501 | `wait_idle` 可安全回退队列开关，拷程序时停下来只要删掉这次建的文件夹；其余阶段不可中断 |
| 11 | `stop` / `restart` 等丙路 `-Service`，没有前回 501 | 由 `can_stop_single_service()` 决定；真实模式可放开但受 `dependents` 运行检查保护 | 安全停服且保留兼容 |
| 12 | 没有 | 新增 `/v1/notices`、快照 `notice_seq` | `UiEvent::Notice` 要有去处 |
| 13 | 没有 | 新增 `/v1/refresh` | `Command::RefreshNow` |
| 14 | 只有 `/v1/debug/fault` | 新增 `/v1/debug/fixture`；两者应答带 `history_seed` | `Command::Fixture`、`UiEvent::HistorySeed`（自检要可重现） |
| 15 | 没有 | 快照新增 `instance`、`last_job`、`dbnums_seq`、`log_heads`；`job` 带 `label`、`service`、`progress` | 客户端少拉、能补 `JobFinished`、能看出代理重启 |
| 16 | `backend.upgrade` | `jobs_summary.upgrade { done, total }` | 跟 `model::BackendJobs` |
| 17 | `stack.config_valid` 布尔 | 可为 `null` | 代理（驱动）拿不准时不冒充 |
| 18 | `POST /v1/queue/*` 回 `{ paused }` | `QueueSwitch { paused, pending }`；后端拒绝 409 `rejected` | 后端慢时不假装知道结果 |
| 19 | `urls` 三项 | 多 `rs_server`；只重写回环地址 | 远程「打开网页」要它 |
| 20 | 隐去照 `log_redact_pattern` 正则 | 关键字表（可配） | 这一版没接那条正则 |
| 21 | `kind` 八种 | 多 `preview_update`、`incremental_update` | 对上 `Command::PreviewUpdate` / `IncrementalUpdate` |
| 22 | 令牌文件 ACL `:R` | 当前账户 `(F)`，别人无权限 | 代理要能换令牌 |
| 23 | `/v1/events`（SSE）、`/v1/fs/dirs` | 没做 | 设计本来就放第二版 |
| 24 | `summary=1` 只有套名、服务、磁盘 | 摘要的 `stack` 多 `first_run`、`lock_command` | 后台那几台分得出「未配置」「启动中」（fleet-ui 20:50 的请求） |
| 25 | 没有 | mock 的 `/v1/ping` 能报别的 `schema`（6.7） | 自检要测得到「老代理」那句 |
| 26 | 没有 | 新增 `GET /v1/rooms`（6.11）、`caps` 的 `rooms`、`backend.room_generation` | 网页的「房间」页要一份按需读的清单；不进状态轮询，读清单不拖慢状态刷新（Spec 038） |
| 27 | 没有 | 新增 `GET /v1/sites`、带站点的路径写法 `/v1/sites/<名字>/…`（6.12）、新建站点 `POST /v1/sites` 与 `GET /v1/sites/new-defaults`、任务种类 `create_site`（6.12.1）、已有站点改配置时的对照（6.12.2）、`ConfigSummary` 的 `project_name_locked`、能力名 `sites.v1`、站点这一组错误码 | 一台机器多个站点、按工程名区分（Spec 042）；不带站点的路径仍指默认站点，老客户端不受影响。2026-11-20 真机验收后定稿，名字没改 |
| 28 | 三种升级任务都要签名（4.6）；没有升级密钥就是没开升级（5.9） | 有升级密钥才验签名；没有时看 `[upgrade] require_key`：缺省 `false` 只凭令牌放行，`true` 回 `403 upgrade_disabled`（6.8） | `73ea7e28e`（2026-11-16）改成缺省不要密钥；正式服务器写 `require_key = true` 恢复「必须签名」 |
| 29 | 没有 | 新增服务守护：快照的 `watchdog`、`GET` / `PUT /v1/watchdog`、`POST /v1/watchdog/resume`（6.13）、能力名 `watchdog.v1`、审计 `watchdog.*`、四个模拟故障 | 服务被外部关掉（记录还在、进程没了）以后不用等人去点（Spec 045）；只加，老客户端不受影响。2026-11-22 成功标准对照后定稿，名字没改 |
| 30 | 没有 | 新增数据管理：`/v1/db/*`（6.15）、能力名 `db.v1` / `db.write.v1`、错误码 `db_write_disabled`、审计 `db.query` / `db.write`、`agent.toml` 的 `db_write` | 照 Surrealist 浏览站点库里的表、执行 SurrealQL（ADR-109）；只加，老客户端不受影响 |
| 31 | 没有 | 状态的 `backend` 多 `essential_verdict`、`essential_reason`、`essential_counts`（3.3）；队列行的 `pause_release` 多取值 `startup`；升级后的检查认必备数据的结论 | 后端每次启动都要把必备数据（SYST 等）入库，没入库站点不算起好（ADR-110）；面板要看得见这个结论。只加，老代理、老后端不发，客户端读成空串当「不知道」 |

### Windows 开机恢复扩展 boot_start.v1

本扩展只增加能力，不改变 schema 1。GET /v1/boot-start 返回本机任务及各站点本轮摘要，GET /v1/sites/{name}/boot-start 限制为指定站点。两者即使开启免令牌浏览也要求认证。参数 refresh=1 主动刷新，普通查询最多复用 30 秒的 Windows 快照。无远程注册或卸载入口。

- task 为 Windows 任务检查，含 state、kind、login、boot、uptime、matches、account_ok、enabled、repeat、running、valid、result、trial、shortcut_conflict。只返回判断和类型，不含账户名、命令行或目录。state 可能为 absent、logon、disabled、conflict、mismatch、unknown、configured。configured 仅表示任务定义符合条件。
- policy 为 previous 或 all-enabled。boot 和 deadline 是本轮系统启动与截止的 Unix 秒，未生成计划时为 null。pending 表示仍有待处理项。issue 为恢复异常，watchdog_save_error 指示日常守护保存异常。
- sites 每行包含 name 与 items。每项包含 service、phase、attempts、retry_at、job、reason。phase 取 waiting、starting、verifying、healthy、disabled、cancelled、failed、timeout。
- 原 PUT /v1/watchdog 与 POST /v1/watchdog/resume 持久化失败返回 HTTP 500 和 watchdog_save_failed，审计结果 failed，原设置不变。
- 详见 ../docs/WINDOWS-BOOT-RECOVERY.zh.md。

### Windows 站点资源配置

支持配套脚本的 Windows 代理在每站 /v1/info 的 caps 返回 config.resources.v1。GET /v1/config 返回当前 resources 和 resource_advice，GET /v1/sites/new-defaults 只返回新站 resource_advice。两者可带 simultaneous_sites 正整数和待核对的 database_host。推荐使用最近 15 秒内的有效主机样本，容量单位为 MiB。available_mb 为可提交余量加回本站受管数据库、后端的占用。推荐值在 recommended，按站的物理预算在 share_mb。

PUT /v1/config/services、POST /v1/sites 的 services 及 POST /v1/config/apply 可选 resources 对象。未提交的资源键保留原值。键有 database_memory_limit_mb、backend_memory_budget_mb、memory_enforce（布尔）、model_root_inflight_max、geometry_workers、data_batch_workers、model_read_connections。不接受任意环境变量。GET /v1/status 的 backend.resources 为后端上报的可选压力、预算（字节）和并发摘要。

自检的最低启动内存问题使用 field = guard.min_commit_free_gb。仅限 POST /v1/jobs 的 up 任务在 confirm=true 时接受 args.allow_low_memory_once=true，仅本次跳过最低启动线。
