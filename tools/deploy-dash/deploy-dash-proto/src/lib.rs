//! 部署面板 ↔ stack 代理的线上协议（`schema = 1`）。
//!
//! 规格见同目录 `PROTOCOL.md`（由 REMOTE-ACCESS-DESIGN.md 第 4 节整理，出入处已标注）。
//! 这里只放 serde 类型和常量：不依赖 GPUI、tokio，面板（客户端）和代理（服务端）共用一份。
//!
//! 规矩：
//! - 只加字段不改版本；改含义、删字段才把 [`SCHEMA`] 加一。客户端遇到不认识的字段一律忽略（serde 缺省就是）。
//! - 每个枚举都有 `Unknown` 兜底，老面板遇到新代理多出来的取值不会整份解析失败。
//! - 时间一律 ISO 8601 带时区的字符串；没有的值写 `null` 或空串，不用 0 冒充。
//!
//! 面板那边只加 path 依赖就能用：`serde_json` 从这里 re-export（`deploy_dash_proto::serde_json`）。

pub use serde;
pub use serde_json;

mod collab;
mod common;
mod db;
mod db_legacy_export;
mod db_migration;
mod jobs;
mod level;
mod logs;
mod meta_rules;
mod misc;
mod release_order;
mod resources;
mod rs_forward;
mod rule_check;
mod sites;
mod status;
mod upgrade;
mod watchdog;

pub use collab::*;
pub use common::*;
pub use db::*;
pub use db_legacy_export::*;
pub use db_migration::*;
pub use jobs::*;
pub use logs::*;
pub use meta_rules::*;
pub use misc::*;
pub use release_order::*;
pub use resources::*;
pub use rs_forward::*;
pub use rule_check::*;
pub use sites::*;
pub use status::*;
pub use upgrade::*;
pub use watchdog::*;

/// 协议版本。每个应答顶层都带。
pub const SCHEMA: u32 = 1;
/// `GET /v1/ping` 的 `agent` 字段。
pub const AGENT_NAME: &str = "deploy-dash-agent";
/// 代理缺省端口（设计第 10 节第 5 条）。
pub const DEFAULT_PORT: u16 = 8600;
/// 管理员默认登录账号（未单独配置时）。
pub const DEFAULT_ADMIN_USERNAME: &str = "admin";
/// 管理员默认登录密码（未单独配置时）。
pub const DEFAULT_ADMIN_PASSWORD: &str = "admin";
/// 客户端标识头（给审计用，不参与鉴权）：`<计算机名>\<用户名>`。
pub const HEADER_CLIENT: &str = "X-Client";
/// 每个日志来源的环形缓冲行数。
pub const LOG_RING_LINES: usize = 5000;
/// 长轮询最多挂多少秒。
pub const LONG_POLL_MAX_SECS: u64 = 25;
/// `GET /v1/logs` 的 `max` 缺省值和上限。
pub const LOGS_MAX_DEFAULT: usize = 800;
pub const LOGS_MAX_LIMIT: usize = 5000;

/// 端点路径。
pub mod paths {
    pub const PING: &str = "/v1/ping";
    pub const AUTH_LOGIN: &str = "/v1/auth/login";
    pub const AUTH_LOGOUT: &str = "/v1/auth/logout";
    pub const AUTH_ME: &str = "/v1/auth/me";
    pub const AUTH_PASSWORD: &str = "/v1/auth/password";
    pub const INFO: &str = "/v1/info";
    /// `?since=<seq>&summary=0|1`
    pub const STATUS: &str = "/v1/status";
    /// `?source=<源>&after=<行号>&max=<n>&wait=<秒>`；`/v1/logs/<源>` 是同义写法（设计稿的写法）。
    pub const LOGS: &str = "/v1/logs";
    /// `?after=<n>&max=<n>`
    pub const NOTICES: &str = "/v1/notices";
    /// `POST` 下命令；`GET ?limit=20` 最近任务；`/v1/jobs/<id>`、`/v1/jobs/<id>/output`、`/v1/jobs/<id>/cancel`。
    pub const JOBS: &str = "/v1/jobs";
    pub const QUEUE_PAUSE: &str = "/v1/queue/pause";
    pub const QUEUE_RESUME: &str = "/v1/queue/resume";
    pub const DBNUMS: &str = "/v1/dbnums";
    /// `?fresh=1`：不用代理留着的那一份，重新读。
    pub const ROOMS: &str = "/v1/rooms";
    /// 必备数据库的状态表（ADR-108）：进页才读，代理不缓存。
    pub const PROJECT: &str = "/v1/project";
    /// `?dbnum=<库号>&noun=&q=&start=&limit=`；免令牌模式也要令牌。
    pub const PROJECT_ELEMENTS: &str = "/v1/project/elements";
    /// `?dbnum=<库号>&extent=&page=&offset=&length=&reason=`：失败/异常数据库二进制 Hex 诊断（免令牌模式也要令牌）。
    pub const DB_HEX: &str = "/v1/db-hex";
    /// `?dbnum=<库号>&a=&b=&from=&refno=&category=&unchanged=&rows=&limit=&cursor=`：名称口径（gen-model ADR-098）。
    pub const NAME_DIFF: &str = "/v1/name-diff";
    /// `GET`：只读查看当前站点规范校验规则目录、`rule_check.toml` 与就绪状态。
    pub const RULE_CHECK_OVERVIEW: &str = "/v1/rule-check/overview";
    pub const CONFIG: &str = "/v1/config";
    pub const CONFIG_APPLY: &str = "/v1/config/apply";
    pub const CONFIG_PROJECT: &str = "/v1/config/project";
    /// `?path=<路径>`
    pub const FS_PROBE: &str = "/v1/fs/probe";
    /// `?root=<E3D 根目录>`
    pub const E3D_PROJECTS: &str = "/v1/e3d/projects";
    /// `?root=<E3D 根目录>&project=<文件夹名>`
    pub const E3D_MDBS: &str = "/v1/e3d/mdbs";
    /// `POST`：马上采一次样（面板 `Command::RefreshNow`）。
    pub const REFRESH: &str = "/v1/refresh";
    /// 只 mock。
    pub const DEBUG_FAULT: &str = "/v1/debug/fault";
    /// 只 mock。
    pub const DEBUG_FIXTURE: &str = "/v1/debug/fixture";
    /// `?files=0|1`：这台现在装的是什么（设计 4.2）。
    pub const UPGRADE_INVENTORY: &str = "/v1/upgrade/inventory";
    /// `POST`：领一次性随机数（设计 4.3）。
    pub const UPGRADE_NONCE: &str = "/v1/upgrade/nonce";
    /// `POST`：开一个会话（设计 4.4）；`/v1/upgrade/sessions/<id>` 看状态，
    /// `/v1/upgrade/sessions/<id>/manifest` 交清单（`PUT`），`/v1/upgrade/sessions/<id>/blobs/<sha256>?offset=<n>` 传内容（`PUT`）。
    pub const UPGRADE_SESSIONS: &str = "/v1/upgrade/sessions";
    /// `?limit=10`：最近的升级 / 换回（设计 4.7）。
    pub const UPGRADE_HISTORY: &str = "/v1/upgrade/history";
    /// `GET`：这台机器上的站点（规范 042）；`POST`：新建一个站点。`/v1/sites/<名字>/<原有路径去掉 /v1/ 之后的部分>`
    /// 是指定站点的写法，名字按 UTF-8 做百分号编码；不带站点的原有路径指默认站点。
    pub const SITES: &str = "/v1/sites";
    /// `GET`：新建站点向导的缺省值（建议的一组空闲端口等）。它后面只有一段，不会被当成「叫 new-defaults 的站点」。
    pub const SITES_NEW_DEFAULTS: &str = "/v1/sites/new-defaults";
    /// `GET`：服务守护的样子和最近几次自动重启（规范 045）；`PUT`：开关。
    pub const WATCHDOG: &str = "/v1/watchdog";
    /// `POST`：恢复一个暂停了的服务。
    pub const WATCHDOG_RESUME: &str = "/v1/watchdog/resume";
    /// 异地协同（规范 046）。不带站点 = 默认站点；`/v1/sites/<名字>/collab/…` 是指定站点。
    /// 后端正文在应答的 `data` 里。`inbox/<id>/retry` 的 `<id>` 是一段路径。
    pub const COLLAB_STATUS: &str = "/v1/collab/status";
    pub const COLLAB_CONFIG: &str = "/v1/collab/config";
    pub const COLLAB_ACTIVATE: &str = "/v1/collab/activate";
    pub const COLLAB_STOP: &str = "/v1/collab/stop";
    pub const COLLAB_PEERS: &str = "/v1/collab/peers";
    pub const COLLAB_DOCTOR: &str = "/v1/collab/doctor";
    pub const COLLAB_TEST_BROKER: &str = "/v1/collab/test-broker";
    pub const COLLAB_INBOX: &str = "/v1/collab/inbox";
    pub const COLLAB_PUSH: &str = "/v1/collab/push";
    pub const COLLAB_PULL: &str = "/v1/collab/pull";
    /// 组定义，落在站点的 `run/gui/collab.json`，不转给后端。
    pub const COLLAB_GROUP: &str = "/v1/collab/group";
    /// 协同实况（规范 047）。查询参数 `recent` 原样转发。与 [`crate::COLLAB_ACTIVITY`] 同一份。
    pub const COLLAB_ACTIVITY: &str = crate::COLLAB_ACTIVITY;
    /// 同步记录（中继事件）。查询串原样转发。与 [`crate::COLLAB_EVENTS`] 同一份。
    pub const COLLAB_EVENTS: &str = crate::COLLAB_EVENTS;
    /// 机器级 mosquitto。只认不带站点的路径。
    pub const BROKER_STATUS: &str = "/v1/broker/status";
    pub const BROKER_START: &str = "/v1/broker/start";
    pub const BROKER_STOP: &str = "/v1/broker/stop";
    pub const BROKER_ACCOUNTS: &str = "/v1/broker/accounts";
    /// 数据管理（ADR-109）。带站点的写法 `/v1/sites/<名字>/db/…`；免令牌模式下也要令牌。
    pub const DB_INFO: &str = "/v1/db/info";
    pub const DB_TABLES: &str = "/v1/db/tables";
    /// `?name=<表>`
    pub const DB_TABLE: &str = "/v1/db/table";
    /// `?table=<表>&start=<n>&limit=<n>&order=<列>&dir=asc|desc&filter=<WHERE 子句>`
    pub const DB_RECORDS: &str = "/v1/db/records";
    /// `?table=<表>&filter=<WHERE 子句>`
    pub const DB_COUNT: &str = "/v1/db/count";
    /// `?id=<记录 ID 的 SurrealQL 写法>`
    pub const DB_RECORD: &str = "/v1/db/record";
    /// `POST`：只读账号执行。
    pub const DB_QUERY: &str = "/v1/db/query";
    pub const DB_MIGRATION_CONNECT: &str = "/v1/db/migration/connect";
    pub const DB_MIGRATION_COMPARE: &str = "/v1/db/migration/compare";
    pub const DB_MIGRATION_PREFLIGHT: &str = "/v1/db/migration/preflight";
    pub const DB_MIGRATION_START: &str = "/v1/db/migration/start";
    pub const DB_MIGRATION_VERIFY: &str = "/v1/db/migration/verify";
    pub const DB_MIGRATION_DISCONNECT: &str = "/v1/db/migration/disconnect";
    pub const DB_LEGACY_EXPORT_PREVIEW: &str = "/v1/db/legacy-export/preview";
    pub const DB_LEGACY_EXPORT_START: &str = "/v1/db/legacy-export/start";
    pub const DB_LEGACY_EXPORT_PROGRESS: &str = "/v1/db/legacy-export/progress";
    pub const DB_LEGACY_EXPORT_CANCEL: &str = "/v1/db/legacy-export/cancel";
    pub const DB_LEGACY_EXPORT_RECOVER: &str = "/v1/db/legacy-export/recover";
    /// `POST`：root 执行，要 `confirm: true`。
    pub const DB_WRITE: &str = "/v1/db/write";
    /// `GET`：启动后端前检查目标数据库 `storage_version:current` 与期望版本是否一致。
    pub const DB_STORAGE_VERSION: &str = "/v1/db/storage-version";
    /// `POST`：写入或强制覆写目标数据库 `storage_version:current`。
    pub const DB_STORAGE_VERSION_STAMP: &str = "/v1/db/storage-version/stamp";
    /// 元数据规则库管理（站点作用域 `/v1/meta-rules/...` 或 `/v1/sites/<名字>/meta-rules/...`）；免令牌模式下也要令牌。
    pub const META_RULES_STATE: &str = "/v1/meta-rules/state";
    pub const META_RULES_SETS: &str = "/v1/meta-rules/sets";
    pub const META_RULES_BINDING: &str = "/v1/meta-rules/binding";
    /// `rs-server` `/forward` 测试人员清单（站点作用域 `/v1/rs-server/users` 或 `/v1/sites/<名字>/rs-server/users`）；免令牌模式下也要令牌。
    pub const RS_SERVER_USERS: &str = "/v1/rs-server/users";
}

/// 每个端点的样例 JSON（`tests\fixtures\*.json` 的原文）。两端的单测引用这些常量，不写相对路径。
/// 占位符：`<服务器地址>`、`<根>`、`<计算机名>\<用户名>`、`<客户端地址>`；里面没有令牌。
pub mod fixtures {
    pub const PING: &str = include_str!("../tests/fixtures/ping.json");
    pub const INFO: &str = include_str!("../tests/fixtures/info.json");
    pub const STATUS: &str = include_str!("../tests/fixtures/status.json");
    pub const STATUS_SUMMARY: &str = include_str!("../tests/fixtures/status-summary.json");
    /// 有人在服务器上直接跑了 `stack up`：没有代理的任务，但锁被 `up` 占着（摘要的 `lock_command`）。
    pub const STATUS_SUMMARY_STARTING: &str = include_str!("../tests/fixtures/status-summary-starting.json");
    /// 状态里的 `jobs_summary` 带上 Spec 041 的格子：在跑的一行有进度、节点带出与系统库，排着的有会话区间与来源，
    /// 一行挂起在等系统库，近 24 小时做完的任务。
    pub const JOBS_SUMMARY_PROGRESS: &str = include_str!("../tests/fixtures/jobs-summary-progress.json");
    pub const LOGS: &str = include_str!("../tests/fixtures/logs.json");
    pub const NOTICES: &str = include_str!("../tests/fixtures/notices.json");
    pub const JOB_REQUEST: &str = include_str!("../tests/fixtures/job-request.json");
    pub const JOB_ACCEPTED: &str = include_str!("../tests/fixtures/job-accepted.json");
    /// `down` 退出码 6，带 `busy_reasons`。
    pub const JOB: &str = include_str!("../tests/fixtures/job.json");
    /// `configure`（带 doctor 报告）、`preview_update`（带预览）、被拒的 `stop` 各一个。
    pub const JOBS: &str = include_str!("../tests/fixtures/jobs.json");
    pub const JOB_OUTPUT: &str = include_str!("../tests/fixtures/job-output.json");
    pub const CONFIG: &str = include_str!("../tests/fixtures/config.json");
    pub const CONFIGURE_REQUEST: &str = include_str!("../tests/fixtures/configure-request.json");
    pub const FS_PROBE: &str = include_str!("../tests/fixtures/fs-probe.json");
    pub const E3D_PROJECTS: &str = include_str!("../tests/fixtures/e3d-projects.json");
    pub const E3D_MDBS: &str = include_str!("../tests/fixtures/e3d-mdbs.json");
    pub const DBNUMS: &str = include_str!("../tests/fixtures/dbnums.json");
    /// 一份 `ok` 的房间清单，带各种边角行（名称为空、所在库未知、不同库同房间号、0 构件、构件数未知）。
    pub const ROOMS: &str = include_str!("../tests/fixtures/rooms.json");
    pub const QUEUE_SWITCH: &str = include_str!("../tests/fixtures/queue-switch.json");
    pub const REFRESH: &str = include_str!("../tests/fixtures/refresh.json");
    pub const DEBUG_FAULT: &str = include_str!("../tests/fixtures/debug-fault.json");
    pub const DEBUG_FIXTURE: &str = include_str!("../tests/fixtures/debug-fixture.json");
    pub const DEBUG_RESPONSE: &str = include_str!("../tests/fixtures/debug-response.json");
    pub const ERROR_BUSY: &str = include_str!("../tests/fixtures/error-busy.json");
    pub const ERROR_UNAUTHORIZED: &str = include_str!("../tests/fixtures/error-unauthorized.json");
    // 自动升级（设计第 4 节）
    pub const UPGRADE_INVENTORY: &str = include_str!("../tests/fixtures/upgrade-inventory.json");
    /// `files=0`：不带文件清单、不算 digest 的那种。
    pub const UPGRADE_INVENTORY_BRIEF: &str = include_str!("../tests/fixtures/upgrade-inventory-brief.json");
    pub const UPGRADE_NONCE: &str = include_str!("../tests/fixtures/upgrade-nonce.json");
    pub const UPGRADE_SESSION_CREATED: &str = include_str!("../tests/fixtures/upgrade-session-created.json");
    pub const UPGRADE_MANIFEST: &str = include_str!("../tests/fixtures/upgrade-manifest.json");
    /// 只升代理、不升包（`release` 是 `null`）。
    pub const UPGRADE_MANIFEST_AGENT_ONLY: &str = include_str!("../tests/fixtures/upgrade-manifest-agent-only.json");
    pub const UPGRADE_SESSION: &str = include_str!("../tests/fixtures/upgrade-session.json");
    pub const UPGRADE_BLOB_ACK: &str = include_str!("../tests/fixtures/upgrade-blob-ack.json");
    pub const UPGRADE_HISTORY: &str = include_str!("../tests/fixtures/upgrade-history.json");
    /// 任务 `result.upgrade` 里的一份报告：成功、已换回、失败各一种写法。
    pub const UPGRADE_REPORT: &str = include_str!("../tests/fixtures/upgrade-report.json");
    pub const UPGRADE_REPORT_ROLLED_BACK: &str = include_str!("../tests/fixtures/upgrade-report-rolled-back.json");
    // 多站点（规范 042）
    /// 三个站点：配置好的默认站点、名字和文件夹名不一样的一个、文件夹不在了的一个（端口和服务数是 `null`）。
    pub const SITES: &str = include_str!("../tests/fixtures/sites.json");
    /// `POST /v1/sites` 的请求体（口令那一项是占位符）。
    pub const SITE_CREATE_REQUEST: &str = include_str!("../tests/fixtures/site-create-request.json");
    /// `POST /v1/sites` 的 `202`。
    pub const SITE_CREATE_ACCEPTED: &str = include_str!("../tests/fixtures/site-create-accepted.json");
    pub const SITE_NEW_DEFAULTS: &str = include_str!("../tests/fixtures/site-new-defaults.json");
    // 服务守护（规范 045）
    /// `GET /v1/watchdog`：后端自动重启过一次、起好了；rs-server 起不来暂停了；前端刚看到进程不在。
    pub const WATCHDOG: &str = include_str!("../tests/fixtures/watchdog.json");
    // 异地协同（规范 046）。口令那一项是占位符，不是哪台机器上的口令。
    /// `GET /v1/collab/status` 成功时的信封；`data` 是后端正文原样。
    pub const COLLAB_FORWARD: &str = include_str!("../tests/fixtures/collab-forward.json");
    /// `GET /v1/collab/activity` 成功时的信封；`data` 同规范 047 第 4.1 节。
    pub const COLLAB_ACTIVITY: &str = include_str!("../tests/fixtures/collab-activity.json");
    /// 一份组定义（`run/gui/collab.json` 的内容）。
    pub const COLLAB_GROUP: &str = include_str!("../tests/fixtures/collab-group.json");
    /// `PUT /v1/collab/group` 的请求体。
    pub const COLLAB_GROUP_PUT: &str = include_str!("../tests/fixtures/collab-group-put.json");
    /// `GET /v1/broker/status`。
    pub const BROKER_STATUS: &str = include_str!("../tests/fixtures/broker-status.json");
    /// `POST /v1/broker/start` 的请求体。
    pub const BROKER_START: &str = include_str!("../tests/fixtures/broker-start.json");
    /// `PUT /v1/broker/accounts` 的请求体（口令是占位符）。
    pub const BROKER_ACCOUNT_PUT: &str = include_str!("../tests/fixtures/broker-account-put.json");
    /// `DELETE /v1/broker/accounts` 的请求体。
    pub const BROKER_ACCOUNT_DELETE: &str = include_str!("../tests/fixtures/broker-account-delete.json");
    // 数据管理（ADR-109）
    pub const DB_INFO: &str = include_str!("../tests/fixtures/db-info.json");
    /// 普通表、关系表、视图各一张。
    pub const DB_TABLES: &str = include_str!("../tests/fixtures/db-tables.json");
    pub const DB_TABLE: &str = include_str!("../tests/fixtures/db-table.json");
    /// 一页记录，带各种类型标记的值。
    pub const DB_RECORDS: &str = include_str!("../tests/fixtures/db-records.json");
    pub const DB_COUNT: &str = include_str!("../tests/fixtures/db-count.json");
    pub const DB_RECORD: &str = include_str!("../tests/fixtures/db-record.json");
    pub const DB_QUERY_REQUEST: &str = include_str!("../tests/fixtures/db-query-request.json");
    /// 三条语句：一条被截断的结果、一条报错、一条只读下没生效的 `DELETE`。
    pub const DB_QUERY: &str = include_str!("../tests/fixtures/db-query.json");
    /// 语法错误：一条都没执行，带出错位置。
    pub const DB_QUERY_PARSE_ERROR: &str = include_str!("../tests/fixtures/db-query-parse-error.json");
    pub const DB_WRITE_REQUEST: &str = include_str!("../tests/fixtures/db-write-request.json");
    pub const DB_MIGRATION_CONNECTED: &str = include_str!("../tests/fixtures/db-migration-connected.json");
    pub const DB_MIGRATION_PLAN: &str = include_str!("../tests/fixtures/db-migration-plan.json");
    pub const DB_MIGRATION_ACCEPTED: &str = include_str!("../tests/fixtures/db-migration-accepted.json");
    // 项目管理（ADR-108）
    /// 暂停中：SYST 已入库；COMM 排着人工重新初始化、元素数没数出来（`null`）；DICT 首载在跑、0 行。
    pub const PROJECT_META: &str = include_str!("../tests/fixtures/project-meta.json");
    /// SYST 的 USER 一页（两行，共 4 行），口令已隐去。
    pub const PROJECT_ELEMENTS: &str = include_str!("../tests/fixtures/project-elements.json");
    /// 8000 库一批增量（会话 787 → 788）按名称口径的结果：一条支管整条删后同名重建（未修改、换号）、一个成员重建时改了尺寸、
    /// 一台设备改名（旧名删除、新名新增）。
    pub const NAME_DIFF: &str = include_str!("../tests/fixtures/name-diff.json");
    /// 规范校验只读概览（4 引擎目录、`rule_check.toml` 查找与白名单配置）。
    pub const RULE_CHECK_OVERVIEW: &str = include_str!("../tests/fixtures/rule-check-overview.json");
}

/// 把应答体解析成某个类型（客户端用；失败时的文字可以直接显示）。
pub fn decode<'a, T: serde::Deserialize<'a>>(body: &'a str) -> Result<T, String> {
    serde_json::from_str(body).map_err(|e| format!("代理的应答认不出来：{e}"))
}

/// 序列化成紧凑 JSON（本 crate 的类型都不会失败；万一失败给一个固定的错误体）。
pub fn encode<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("{{\"schema\":{SCHEMA},\"error\":\"internal\",\"message\":\"序列化失败\",\"busy_job_id\":null}}"))
}
