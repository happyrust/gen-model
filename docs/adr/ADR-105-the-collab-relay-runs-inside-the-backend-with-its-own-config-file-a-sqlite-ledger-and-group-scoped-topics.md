# ADR-105：异地协同的中继移进后端进程；配置独立于 DbOption；台账用 SQLite（SurrealDB-only 的例外）；主题按组隔离

- 状态：**已接受**（2026-11-23，Spec 046）。计划「异地协同组网集成」的「关键设计决定」由用户点 Build 接受；接口契约见
  `specs/046-collab-networking/spec.md` 第 8 节。后端数据面与控制面已落地（2026-11-23），双站实跑见验收记录。
- 日期：2026-11-23
- 沿用：ADR-074 / ADR-083（持久层介质只有 `mem` 与 `rocksdb` 两档，均为 SurrealDB）、ADR-069（配置向导；`DbOption.toml`
  是配置真值）。
- 规格与计划：`specs/046-collab-networking/`。

## 背景

- 异地协同现在靠另装 plant-web-server 协同包：每站建环境卡、手填 location、自有库号、broker 地址，各自激活。
  完整的中继在 `plant-web-server-hardening` 分支 `src/relay/`（37 个文件约 1.7 万行，其中 `monitor/` 约 6700 行路由未接）。
- gen-model 自带的 `mqtt` 特性只是旧雏形（`sync_publisher`、`mqtt_service`），发布包不带，线格式与中继不同。
- 中继在加固分支里每次激活都从 `DB_OPTION_FILE` 指向的 toml 重读配置；gen-model 的 `get_db_option()` 进程内只读一次，
  `DbOption.toml` 由 stack 在建站时生成。
- 中继的台账（发布 / 接收记录、收件箱、水位、文件索引、对端清单、hash 缓存）在加固分支是 SQLite，约 2400 行 SQL。
  gen-model 的 `Cargo.toml` 写明持久层只有 SurrealDB。
- 加固分支的主题是全网一个 `Sync/E3d` 与 `Sync/E3d/manifest/<location>`，一台 broker 上只能跑一个协同网。

## 决策

1. **中继移进后端进程**。加固分支 `src/relay/` 的数据面（不含 `monitor/`、`runtime_config.rs`）搬进 gen-model
   `src/relay/`，控制面是新的 `/api/v1/collab/*`；特性 `collab_relay` 控制，并入 `default`。后端只持有「本站是哪个组的
   哪个成员」一份配置，不移植 `RemoteSyncService` 的多环境卡与站点表。对端库文件落盘后，由后端现有的文件监视排增量，
   不新增入队接口。
2. **中继配置独立于 DbOption**。放 `<DbOption.toml 所在目录>/relay/relay.toml`（stack 部署即
   `work/backend/relay/relay.toml`），同目录放 `relay.sqlite`、`state.json`（激活意图）、`archives/`、`temp/`。
   中继不读 `DbOption` 的 `mqtt_host`、`mqtt_port`、`location`、`location_dbs`、`file_server_host`，也不读环境变量覆盖；
   `project_code` 只用来核对（不同则拒绝），工程根取后端已有的工程目录解析。改配置、激活不重启后端；不改 `stack.ps1`。
3. **台账用 SQLite（`rusqlite`，bundled），作为「持久层只有 SurrealDB」的例外**。例外的边界：
   - 只限 `src/relay/`，只存中继私有的本地账；不存任何业务数据（模型、属性、房间、校审），也不被中继以外的模块读写。
   - 文件只有 `work/backend/relay/relay.sqlite`（实施时若表名冲突可分出第二个文件，同在 `relay/` 下）。
   - 删掉它中继能重建：水位从文件索引与对端清单补回，代价是一轮全量对账。
   - 不随 `store_mode` 变化：`mem` 档下台账照样落盘（中继要跨重启记住水位）。
4. **主题按组隔离**。增量广播 `Sync/E3d/<group_id>`，对账清单 `Sync/E3d/<group_id>/manifest/<location>`，订阅过滤器
   `Sync/E3d/<group_id>/manifest/+`；MQTT client id `collab:<group_id>:<location>:pub|sub`；消息与清单带 `group_id`，
   组不对就拒收。broker 每组一个账号 `collab-<group_id>`，ACL 只放 `Sync/E3d/<group_id>` 与 `Sync/E3d/<group_id>/#`，
   不允许匿名。签名与下载令牌沿用加固分支 `signing.rs`，算法不变。
5. **控制接口只收回环，下载对外但要令牌**。`/api/v1/collab/*` 除 `archives/*` 外按 TCP 对端判回环（`/api/v1` 没有鉴权，
   而这组接口收发 broker 口令与共享密钥）；浏览器经部署代理操作。CBA 下载用共享密钥派生的 24 小时令牌，没配密钥不放行。

## 后果

- 一个工程的异地协同只要 gen-model 后端加部署代理，不再另装 plant-web-server；部署面板可以一次编组、下发、激活。
- 后端进程多了轮询、订阅、收件箱三个常驻任务，以及一个 SQLite 文件；Windows 构建要能编 bundled sqlite。
- `DbOption.toml` 里的 `mqtt_*`、`location*`、`file_server_host` 对协同不再有意义（旧 `mqtt` 特性退役前仍由它读）。
- 与还在跑旧协同包的 plant-web-server 站点不能混组：主题、client id、消息字段都不同。迁移要整组一起换。
- 一台 broker 可以服务多个组（多个工程），组之间互不可见；但组内成员共用一个账号，成员之间不能互相限权，靠签名兜底。
- 激活意图存在 `state.json`：人停的不会被重启拉起来，激活过的重启后自恢复。
- 以后要把台账搬进 SurrealDB，就是改写 `ledger` / `ledger_query` / `inbox` / `manifest` 等的 SQL；本 ADR 不阻止，
  但在那之前新增的中继表仍落 `relay.sqlite`。

## 备选

- **中继留在 plant-web-server，部署面板去管它**：要多部署、多升级一个进程，工程目录要两边各配一次；而文件落盘后的
  增量本来就在 gen-model。
- **中继配置写进 `DbOption.toml`**：`get_db_option()` 只读一次，改了要重启后端；`DbOption.toml` 由 stack 生成，升级与
  重新生成会碰它；而且要和向导的「引导子集」争同一份文件。
- **台账改写成 SurrealDB**：约 2400 行 SQL 重写，`mem` 档下活不过重启，与「中继跨重启记住水位」相反；收益只是少一个依赖。
- **台账放 JSON 文件**：收件箱要按状态、重试时刻查询，要事务，文件做不好。
- **主题不分组、全网一个 `Sync/E3d`**：一台 broker 只能跑一个协同网；两个工程共用 broker 会互相收到对方的消息，靠
  `project_code` 过滤也挡不住 retain 消息覆盖。
- **每成员一个 broker 账号**：能把 `manifest/<location>` 的写权限限到本人，但账号数随成员增长、轮换更复杂；这一版不做，
  记在规范「不在范围」。
- **控制接口加鉴权而不限回环**：后端目前没有任何鉴权机制，为这一组接口单独引入一套，代价大于让浏览器经代理。

## 实施记录

- 2026-11-23：数据面在 `src/relay/`，台账、收件箱、文件索引、对端清单、hash 缓存合在一份 `relay.sqlite`。控制面是 `/api/v1/collab/*`。特性 `collab_relay` 进 `default`。双站实跑没有做完，记录在 `specs/046-collab-networking/acceptance/m3-local-2026-11-23.md`。
