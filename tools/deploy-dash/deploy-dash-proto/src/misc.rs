//! 其余端点：`/v1/ping`、`/v1/info`、`/v1/config`、`/v1/config/project`、`/v1/fs/probe`、`/v1/e3d/*`、`/v1/dbnums`、`/v1/rooms`、
//! `/v1/queue/*`、`/v1/refresh`、`/v1/debug/*`（只 mock），以及统一的错误体。

use serde::{Deserialize, Serialize};

use crate::common::{FaultName, FixtureName, SvcName, SvcState};
use crate::status::{DriftItem, ProjectForm, ProjectInfo};

/// `GET /v1/ping`：不要令牌。只回这三样，不带套名、不带路径。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    pub agent: String,
    pub agent_version: String,
    pub schema: u32,
}

/// `GET /v1/info`：代理和这套部署的静态信息。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub schema: u32,
    pub agent_version: String,
    pub agent: String,
    pub instance: String,
    pub name: String,
    pub root: String,
    pub stack_version: String,
    pub agent_started_at: String,
    /// 代理实际在听的地址（`127.0.0.1:8600` 这种）。
    pub listen: String,
    /// 能力清单，老面板据此知道新代理多了什么（如 `jobs.output`、`fs.probe`、`debug`）。
    pub caps: Vec<String>,
    /// 后端的说明（「模拟数据」「真实服务（stack）」，同 `StackDriver::source_label`）。
    pub backend: String,
    /// 是 mock 身份（`/v1/debug/*` 只在 mock 下开）。
    pub mock: bool,
    /// 本机非回环局域网 IPv4 候选列表（供在 `127.0.0.1` 面板分享本站点配置时一键选用可达 IP）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lan_ips: Vec<String>,
}

/// `GET /v1/config`：配置摘要（白名单字段，设计 4.5）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_archive_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<crate::ResourceSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_advice: Option<crate::ResourceAdvice>,
    pub schema: u32,
    pub agent_version: String,
    /// 没有 stack.toml 或没填时是 `null`。
    pub project: Option<ProjectInfo>,
    pub project_defaults: Option<ProjectInfo>,
    pub services: Vec<ServiceConfig>,
    pub listen: ListenConfig,
    #[serde(default)]
    pub database: DatabaseConfigSummary,
    #[serde(default)]
    pub rs_server: RsServerConfigSummary,
    pub guard: GuardConfig,
    pub init: InitConfig,
    pub backend_config: BackendConfigInfo,
    pub fs: FsConfig,
    /// 老代理不报，按「有房间、关键字不知道」读。
    #[serde(default)]
    pub rooms: RoomsConfig,
    /// 这个站点的工程名是不是已经锁了（规范 042：站点的名字就是工程名，建好之后不能改）。锁了的站点写工程参数时
    /// `name` 只能照原样带回来，换了回 `409 site_name_readonly`。没锁时不带这一项；老代理不报，按没锁读。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub project_name_locked: bool,
}

/// 本站点的房间配置（后端配置的 `room_enabled` / `room_key_word` / `room_noun` / `room_panel_depth` / `room_name_rule`）：
/// `stack.toml` 的 `[backend.config_set]` 写了就是它，没写读生成的后端配置，再没有按出厂模板。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomsConfig {
    /// 本站点有没有房间；关了后端不建房间模型、不算房间归属。
    #[serde(default = "default_rooms_enabled")]
    pub enabled: bool,
    /// 房间节点名称里要含的关键字（含任一个即可）；空 = 不知道（没有生成的后端配置也没有模板）。
    #[serde(default)]
    pub key_words: Vec<String>,
    /// 房间节点类型（如 `FRMW`、`SBFR`）；`None` = 未在配置中显式指定（按后端默认）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_noun: Option<String>,
    /// 面板取房间节点下第几层（1..=8）；`None` = 未在配置中显式指定（按后端默认）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_depth: Option<u32>,
    /// 房间号提取正则（留空按 `-` 分割取最后一段）；`None` = 未在配置中显式指定。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_rule: Option<String>,
    /// 房间号命名规则正则（如 `^[A-Z]\d{3}$`；空串 `""` = 显式不校验；`None` = 未在配置中显式指定）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_rule: Option<String>,
}

impl Default for RoomsConfig {
    fn default() -> Self {
        Self {
            enabled: default_rooms_enabled(),
            key_words: Vec::new(),
            room_noun: None,
            panel_depth: None,
            extract_rule: None,
            name_rule: None,
        }
    }
}

fn default_rooms_enabled() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseConfigSummary {
    #[serde(default = "default_database_host")]
    pub host: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password_set: bool,
}

impl Default for DatabaseConfigSummary {
    fn default() -> Self {
        Self { host: default_database_host(), user: String::new(), password_set: false }
    }
}

fn default_database_host() -> String {
    "127.0.0.1".into()
}

/// `rs-server` 的布置平台数据中心接口与 MySQL 业务库配置摘要（绝不回传明文密码或令牌）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RsServerConfigSummary {
    #[serde(default)]
    pub plat_url: String,
    #[serde(default)]
    pub plat_ukey_set: bool,
    /// 布置平台材料库地址（只填主机名或 IP，端口在 `puhua_database_port`）
    #[serde(default)]
    pub puhua_database_ip: String,
    #[serde(default)]
    pub puhua_database_port: String,
    #[serde(default)]
    pub puhua_database_user: String,
    #[serde(default)]
    pub puhua_database_password_set: bool,
    #[serde(default)]
    pub mysql_ip: String,
    #[serde(default)]
    pub mysql_port: String,
    #[serde(default)]
    pub mysql_user: String,
    #[serde(default)]
    pub mysql_password_set: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceConfig {
    pub name: SvcName,
    pub enabled: bool,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenConfig {
    pub loopback_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GuardConfig {
    pub min_commit_free_gb: f64,
    pub abort_commit_free_gb: f64,
    pub max_backend_gb: f64,
    pub min_disk_free_gb: f64,
    pub protect_ports: Vec<u16>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InitConfig {
    pub dbnums: Vec<u32>,
    pub auto_new: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendConfigInfo {
    pub generated: bool,
    pub drift: Vec<DriftItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsConfig {
    pub browse_roots: Vec<String>,
}

/// `PUT /v1/config/project` 的请求体：就是 `project` 那个对象，外加 `confirm`（危险操作，必须 `true`）。
/// 成功回 `202`（`JobAccepted`，任务 `configure`：写 `[project]`，再自动跑 `doctor`，报告在 `result.doctor`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigureRequest {
    #[serde(flatten)]
    pub project: ProjectForm,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub note: String,
}

/// `GET /v1/fs/probe?path=<路径>`：只探「在不在 / 是不是目录 / 读不读得了」，不列目录、不回文件名。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsProbe {
    pub schema: u32,
    pub agent_version: String,
    pub path: String,
    pub exists: bool,
    pub is_dir: bool,
    pub readable: bool,
}

/// `GET /v1/e3d/projects?root=<E3D 根目录>`：根目录下认得出的 E3D 工程（文件夹里有 `xxx000\xxxsys` 系统库），
/// 按名字排。只回这些文件夹的名字和代码，别的子目录和文件一概不回。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct E3dProjectList {
    pub schema: u32,
    pub agent_version: String,
    pub root: String,
    pub projects: Vec<E3dProject>,
}

/// 一个 E3D 工程。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct E3dProject {
    /// 根目录下的文件夹名，即 `[project] name`。
    pub name: String,
    /// 三位工程代码，大写（`acw000` 的 `ACW`）。
    pub code: String,
}

/// `GET /v1/e3d/mdbs?root=<E3D 根目录>&project=<文件夹名>`：这个工程的系统库里声明的 MDB，
/// 名字不带前导 `/`、按名字排。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct E3dMdbList {
    pub schema: u32,
    pub agent_version: String,
    pub project: String,
    pub mdbs: Vec<String>,
}

/// 一个库（面板 `model::DbnumRow`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbnumRow {
    pub dbnum: u32,
    pub initialized: bool,
    /// DESI / ISOD …
    pub db_type: String,
    /// 这个库 WORLD 下的根（SITE / APPLDW）的名字，取前两个；没有就是空串。
    pub name: String,
    pub file_size: u64,
    /// 已生成的件数；数不出来是 `null`。
    pub pieces: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_verdict: Option<String>,
}

/// `GET /v1/dbnums`：库列表（代理里合成，数据库口令只在代理里用）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbnumList {
    pub schema: u32,
    pub agent_version: String,
    /// 这份列表是什么时候拿到的；还没拿到过是 `null`（这时 `dbnums` 是空的，代理已经去要了，过一会儿再取）。
    pub at: Option<String>,
    pub seq: u64,
    pub dbnums: Vec<DbnumRow>,
}

/// 一间在册房间（`GET /v1/rooms` 的一行）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomRow {
    /// 房间节点的编号，如 `24381_100`。
    pub refno: String,
    pub room_num: String,
    /// 没有名称是空串。
    pub name: String,
    /// 所在的库；后端答不出是 `null`。
    pub dbnum: Option<u32>,
    pub panel_count: u32,
    /// 登记的边界面板编号。缺省表示后端没有提供完整清单。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel_refnos: Option<Vec<String>>,
    /// 同一代登记面板中没有可用几何的编号。缺省表示未知。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_panel_refnos: Option<Vec<String>>,
    /// 归属构件数（按库里的归属关系去重，不含管道分支本身和直管段）；不知道是 `null`，不是 0。
    pub member_count: Option<u64>,
    /// 按成员所属设计库汇总。老后端或无法确定时不提供，确定没有构件时给空对象。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_counts_by_dbnum: Option<std::collections::BTreeMap<String, u64>>,
}

/// 读一次房间清单的结果：代理的 `BackendEvent::Rooms` 直接带它，[`RoomList`] 把它摊在顶层。
///
/// `state` / `counts` 是字符串不是枚举（取值见 [`rooms_state`]、[`rooms_counts`]）：将来加新值不用升版本，
/// 客户端对不认识的值按「读不到房间清单：原因」处理。`state` 不是 `ok` 时没有清单：`rooms` 是空的、
/// `counts` 是 `unknown`、`owed_dbnums` 是 `null`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomsRead {
    pub state: String,
    /// 一句原因。`state` 是 `ok` 时非空表示房间模型有缺口（后端给的那句），清单照常。
    pub reason: String,
    /// 这份清单是哪一代房间模型的（同状态里的 `backend.room_generation`）；后端没给是空串。
    pub generation: String,
    pub counts: String,
    /// 构件数给不出时的原因；`counts` 是 `ready` 时是空串。
    pub counts_reason: String,
    /// 房间归属还欠着重算的库号；`null` = 不知道（不是「没有」，没有是 `[]`）。
    pub owed_dbnums: Option<Vec<u32>>,
    /// 次序即后端给的次序，代理不重排。
    pub rooms: Vec<RoomRow>,
}

/// [`RoomsRead::state`] 的取值。
pub mod rooms_state {
    /// 有清单（可能是 0 行）。
    pub const OK: &str = "ok";
    /// 后端没有运行。
    pub const BACKEND_DOWN: &str = "backend_down";
    /// 房间模型正在初始化（含重新初始化）。
    pub const INITIALIZING: &str = "initializing";
    /// 房间模型初始化未通过。
    pub const BLOCKED: &str = "blocked";
    /// 这个后端不支持房间计算。
    pub const UNSUPPORTED: &str = "unsupported";
    /// 房间计算在配置里关着。
    pub const DISABLED: &str = "disabled";
    /// 这个版本的后端没有房间清单接口。
    pub const BACKEND_TOO_OLD: &str = "backend_too_old";
    /// 当前数据来源不提供房间清单。
    pub const NOT_PROVIDED: &str = "not_provided";
    /// 读取出错（含代理等到点也没有结果），原因在 `reason`。
    pub const ERROR: &str = "error";
}

/// [`RoomsRead::counts`] 的取值。
pub mod rooms_counts {
    /// 每间房都有构件数。
    pub const READY: &str = "ready";
    /// 数不出（比如归属关系不落库），或者根本没有清单；每间房的 `member_count` 是 `null`。
    pub const UNKNOWN: &str = "unknown";
    /// 数的时候出错或超时；每间房的 `member_count` 是 `null`。
    pub const FAILED: &str = "failed";
    /// 后端太旧，不给构件数；每间房的 `member_count` 是 `null`。
    pub const UNSUPPORTED: &str = "unsupported";
}

/// `GET /v1/rooms[?fresh=1]`：房间清单。代理按需去读（最近一次的结果还能用就直接给），读清单不改状态序号。
/// HTTP 状态一律 200，读不到时看 `state` 与 `reason`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomList {
    pub schema: u32,
    pub agent_version: String,
    /// 这次结果是代理什么时候收到的；等到点也没有结果时是 `null`。
    pub at: Option<String>,
    /// 代理每收到一次读取结果加一。
    pub seq: u64,
    #[serde(flatten)]
    pub read: RoomsRead,
}

impl RoomsRead {
    /// 没有清单的结果：`state` 不是 `ok`，带一句原因。
    pub fn unavailable(state: &str, reason: impl Into<String>) -> Self {
        Self { state: state.to_string(), reason: reason.into(), counts: rooms_counts::UNKNOWN.to_string(), ..Self::default() }
    }

    pub fn is_ok(&self) -> bool {
        self.state == rooms_state::OK
    }
}

/// 一个必备数据库按 noun 的行数。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaNounCount {
    pub noun: String,
    pub rows: u64,
}

/// 必备数据库在数据队列里的一行（排队的、在跑的各至多一行）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaQueueRow {
    pub task_id: String,
    /// `queued` / `running` / `held`。
    pub state: String,
    /// `apply_window` / `reinitialize` …
    pub intent: String,
    /// `reinitialize` 行才有：`manual` / `rollback`。
    pub reinit_trigger: Option<String>,
    pub start_sesno: i64,
    pub end_sesno: i64,
}

/// 这个库最近一次写库任务的标记（后端 `dbnum_write_state`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaWriteState {
    /// `writing`（正在写，或上一次死在写库中途）/ `finished`。
    pub status: String,
    pub intent: String,
    pub start_sesno: i64,
    pub end_sesno: i64,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

/// 一个必备数据库（`GET /v1/project` 的一行）。字段同后端 `GET /api/v1/project/meta`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaLibRow {
    pub dbnum: u32,
    /// SYST / COMM / MISC / GLB / GLOB / DICT。
    pub db_type: String,
    /// 库文件所属的项目；DICT 可以来自 MDB 引用的别的项目。
    pub project: String,
    pub file_name: String,
    pub file_path: String,
    /// 文件头上此刻的最新会话（读不到时是登记表里上次扫描的观察值，`warnings` 里有一句）。
    pub file_latest_sesno: i64,
    /// 库里的应用水位；0 = 没入过库。
    pub applied_sesno: i64,
    pub applied_sesno_time: Option<String>,
    pub initialized: bool,
    /// 从没被任务写过是 `null`。
    pub write_state: Option<MetaWriteState>,
    pub queue: Vec<MetaQueueRow>,
    pub excluded: bool,
    pub excluded_reason: Option<String>,
    pub excluded_detail: Option<String>,
    /// 库里未删除的元素行数；数不出来是 `null`，不是 0。
    pub elements: Option<u64>,
    /// 按 noun 的行数，多的在前。
    pub nouns: Vec<MetaNounCount>,
}

/// [`ProjectMeta::state`] 与 [`MetaElementPage::state`] 的取值。
///
/// 是字符串不是枚举：将来加新值不用升版本，客户端对不认识的值按「读不到：原因」处理。
pub mod project_state {
    /// 读到了（可能是 0 行）。
    pub const OK: &str = "ok";
    /// 后端没有运行。
    pub const BACKEND_DOWN: &str = "backend_down";
    /// 这个版本的后端没有项目管理接口。
    pub const BACKEND_TOO_OLD: &str = "backend_too_old";
    /// 这套部署不提供（只看的部署等）。
    pub const NOT_PROVIDED: &str = "not_provided";
    /// 读取出错，原因在 `reason`。
    pub const ERROR: &str = "error";
}

/// `GET /v1/project`：必备数据库（SYST / COMM / MISC / GLB / GLOB / DICT）的状态表（ADR-108）。
/// 代理进页才问后端，不缓存、不进状态轮询；HTTP 状态一律 200，读不到时看 `state` 与 `reason`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectMeta {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub project: String,
    pub mdb: String,
    pub namespace: String,
    /// `ingest` / `read-through`（读透形态不摄入数据，`libraries` 是空的）。
    pub data_face: String,
    pub queue_paused: bool,
    pub libraries: Vec<MetaLibRow>,
    pub warnings: Vec<String>,
}

/// 一个元素（`GET /v1/project/elements` 的一行）。口令一类的属性后端已经隐去。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaElementRow {
    /// `a_b`。
    pub refno: String,
    pub name: String,
    pub noun: String,
    pub sesno: Option<i64>,
    /// 父元素的 refno；库顶的元素没有。
    pub owner: Option<String>,
    pub attributes: serde_json::Map<String, serde_json::Value>,
}

/// `GET /v1/project/elements?dbnum=&noun=&q=&start=&limit=`：一个必备数据库在库里的元素一页。
/// 要登录（免令牌模式也要）：SYST 里有 USER 一类账户信息。HTTP 状态一律 200，读不到时看 `state` 与 `reason`。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetaElementPage {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    pub dbnum: u32,
    pub db_type: String,
    pub noun: Option<String>,
    pub q: Option<String>,
    pub start: u64,
    pub limit: u64,
    pub total: u64,
    pub items: Vec<MetaElementRow>,
    /// 这一页里被隐去的属性键名。
    pub redacted: Vec<String>,
    /// 这一页里值太长、只给了开头的属性键名（数组前 64 项、字符串前 2000 字）。
    pub truncated: Vec<String>,
}

/// `GET /v1/name-diff?dbnum=&a=&b=&from=&refno=&category=&unchanged=&rows=&limit=&cursor=`：名称口径的结果
/// （gen-model ADR-098：同一个库里名称相同就是同一个构件，不看参考号）。网页「增量任务」页的「按名称」一档用。
/// 代理进页才问后端 `GET /api/v1/name-diff`，不缓存、不进状态轮询；HTTP 状态一律 200，读不到时看 `state` 与 `reason`
/// （取值同 [`project_state`]）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NameDiffView {
    pub schema: u32,
    pub agent_version: String,
    pub state: String,
    pub reason: String,
    /// 后端回的错误码（`SESSION_NOT_FOUND`、`INVALID_VERSION_PAIR`、`DB_NOT_INGESTED`、`COMPUTATION_TIMEOUT` 等）；
    /// 读到了、或者后端没给错误码时是空串。
    pub code: String,
    /// 后端的应答原样带过来（后端接口文档 §4.17 的 `NameDiffReport`），代理不解释里面的字段；读不到时是 `null`。
    pub report: Option<serde_json::Value>,
}

/// `POST /v1/queue/pause|resume` 的应答。`paused` 是后端确认后的状态；
/// 代理 20 秒内没等到确认时 `pending: true`、`paused: null`，结果看之后的快照。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueSwitch {
    pub schema: u32,
    pub agent_version: String,
    pub paused: Option<bool>,
    pub pending: bool,
}

/// `POST /v1/debug/fault`（只 mock）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugFault {
    pub fault: FaultName,
}

/// `POST /v1/debug/fixture`（只 mock）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugFixture {
    pub fixture: FixtureName,
}

/// `/v1/debug/*` 的应答。切场景、注入「现场故障」时带上 15 分钟历史（面板 `UiEvent::HistorySeed`）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DebugResponse {
    pub schema: u32,
    pub agent_version: String,
    pub ok: bool,
    pub history_seed: Option<HistorySeed>,
}

/// 过去 15 分钟的历史，每 `step_secs` 秒一点（面板 `model::HistorySeed`）。
/// `states` / `cpu` / `mem` 每个服务一组，按 数据库、后端、rs-server、前端 的顺序。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistorySeed {
    pub step_secs: u32,
    pub states: Vec<Vec<StateAgo>>,
    /// `null` = 当时没有进程。
    pub cpu: Vec<Vec<Option<f64>>>,
    pub mem: Vec<Vec<Option<f64>>>,
    pub disk: Vec<f64>,
    pub commit: Vec<f64>,
    pub queue: Vec<f64>,
}

/// 多久以前（秒）是什么状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StateAgo {
    pub ago_secs: f64,
    pub state: SvcState,
}

/// 只回一个 `ok` 的应答（`POST /v1/refresh` 等）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OkResponse {
    pub schema: u32,
    pub agent_version: String,
    pub ok: bool,
}

/// 所有非 2xx（304 除外，它没有体）的应答体。`error` 是固定的代号（见 `error_code`），`message` 是给人看的中文。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub schema: u32,
    pub agent_version: String,
    pub error: String,
    pub message: String,
    /// 409 `busy`：正在跑的那个任务。
    pub busy_job_id: Option<u64>,
}

/// `POST /v1/auth/login`：使用账号密码登录（不需要先带令牌；默认管理员账号/密码为 `admin` / `admin`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

/// `POST /v1/auth/login` 的成功应答：返回短期会话令牌（后续请求放在 `Authorization: Bearer <token>`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginResponse {
    pub schema: u32,
    pub agent_version: String,
    pub username: String,
    pub token: String,
    pub expires_in_secs: u64,
}

/// `GET /v1/auth/me`：当前已登录账号信息。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMeResponse {
    pub schema: u32,
    pub agent_version: String,
    pub username: String,
}

/// `PUT /v1/auth/password`：修改当前管理员密码。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

/// 能力标识：`POST /v1/config/apply` 按变更影响面热更新配置与单服务选择性重启。
pub const CAP_CONFIG_APPLY: &str = "config.apply.v1";

/// `POST /v1/config/apply` 中的工程参数补丁（只传需改或当前表单的值）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectPatch {
    pub e3d_root: Option<String>,
    pub name: Option<String>,
    pub dir: Option<String>,
    pub code: Option<String>,
    pub mdb: Option<String>,
    pub e3d_version: Option<String>,
}

/// `POST /v1/config/apply` 中的房间规则补丁。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomsRulePatch {
    pub enabled: Option<bool>,
    pub key_words: Option<Vec<String>>,
    pub room_noun: Option<String>,
    pub panel_depth: Option<u32>,
    pub extract_rule: Option<String>,
    pub name_rule: Option<String>,
}

/// `POST /v1/config/apply` 的请求体：可只传某服务分组的字段，代理按实际变化推导受影响服务并选择性重启。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigApplyRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_archive_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<crate::ResourceSettings>,
    pub database: Option<u16>,
    pub backend: Option<u16>,
    pub rs_server: Option<u16>,
    pub frontend: Option<u16>,
    pub loopback_only: Option<bool>,
    pub database_host: Option<String>,
    pub database_user: Option<String>,
    pub database_password: Option<String>,
    pub rs_plat_url: Option<String>,
    pub rs_plat_ukey: Option<String>,
    pub rs_puhua_database_ip: Option<String>,
    pub rs_puhua_database_port: Option<String>,
    pub rs_puhua_database_user: Option<String>,
    pub rs_puhua_database_password: Option<String>,
    pub rs_mysql_ip: Option<String>,
    pub rs_mysql_port: Option<String>,
    pub rs_mysql_user: Option<String>,
    pub rs_mysql_password: Option<String>,
    pub project: Option<ProjectPatch>,
    pub rooms: Option<RoomsRulePatch>,
    pub dry_run: bool,
    pub confirm: bool,
    pub force: bool,
    pub note: String,
}

/// 一项实际发生变化的设置（不含密钥明文）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigFieldChange {
    pub key: String,
    pub label: String,
    pub group: String,
}

/// `POST /v1/config/apply` 的执行方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigApplyMode {
    #[default]
    NoChange,
    Hot,
    SavedStopped,
    SelectiveRestart,
    #[serde(other)]
    Unknown,
}

/// 变更影响面与重启计划（`dry_run` 与执行结果共用）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigApplyPlan {
    pub changed_fields: Vec<ConfigFieldChange>,
    pub affected_services: Vec<SvcName>,
    pub restart_services: Vec<SvcName>,
    pub unaffected_running: Vec<SvcName>,
    pub rooms_hot_update: bool,
    pub needs_confirm: bool,
    pub summary: String,
}

/// `POST /v1/config/apply` 的应答。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConfigApplyResponse {
    pub schema: u32,
    pub agent_version: String,
    pub ok: bool,
    pub mode: ConfigApplyMode,
    pub dry_run: bool,
    pub plan: ConfigApplyPlan,
    pub rooms_applied_live: bool,
    pub job_id: Option<u64>,
    pub job: Option<crate::jobs::JobInfo>,
    pub message: String,
}

/// `ErrorBody::error` 的取值。
pub mod error_code {
    /// 401：没带令牌或令牌不对（不区分两者）。
    pub const UNAUTHORIZED: &str = "unauthorized";
    /// 400：请求格式不对、参数不对。
    pub const BAD_REQUEST: &str = "bad_request";
    /// 404：没有这个端点、没有这个任务（非 mock 身份下的 `/v1/debug/*` 也是它）。
    pub const NOT_FOUND: &str = "not_found";
    /// 405：端点在，方法不对。
    pub const METHOD_NOT_ALLOWED: &str = "method_not_allowed";
    /// 409：另一个任务在跑（带 `busy_job_id`）。
    pub const BUSY: &str = "busy";
    /// 409：危险操作没带 `confirm: true`。
    pub const CONFIRM_REQUIRED: &str = "confirm_required";
    /// 409：有服务在跑，不能改配置。
    pub const SERVICES_RUNNING: &str = "services_running";
    /// 409：后端没在跑（队列开关这类要后端的操作）。
    pub const BACKEND_DOWN: &str = "backend_down";
    /// 409：房间参照模型还没就绪（正在初始化、未通过，或有缺口但没确认忽略）。
    pub const ROOM_GATE: &str = "room_gate";
    /// 409：后端（采样器）不接这个命令，`message` 是它给的原因。
    pub const REJECTED: &str = "rejected";
    /// 413：请求体太大。
    pub const PAYLOAD_TOO_LARGE: &str = "payload_too_large";
    /// 431：请求头太大。
    pub const HEADERS_TOO_LARGE: &str = "headers_too_large";
    /// 501：这一版不支持（如单独停一个服务要等 stack 的 `-Service`、取消任务）。
    pub const NOT_SUPPORTED: &str = "not_supported";
    /// 503：代理刚起，还没有第一份快照。
    pub const NOT_READY: &str = "not_ready";
    /// 500：代理内部出错。
    pub const INTERNAL: &str = "internal";
    /// 501：后端没编异地协同，或版本太旧（规范 046）。
    pub const COLLAB_UNSUPPORTED: &str = "collab_unsupported";
    /// 409：发布包里没有 mosquitto。
    pub const BROKER_NOT_INSTALLED: &str = "broker_not_installed";
    /// 409：broker 要听的端口被别的进程占着。
    pub const BROKER_PORT_TAKEN: &str = "broker_port_taken";
    /// 403：这台代理关掉了数据管理的写模式（`agent.toml` 的 `db_write = false`）。
    pub const DB_WRITE_DISABLED: &str = "db_write_disabled";
    pub const MIGRATION_SESSION_EXPIRED: &str = "migration_session_expired";
    /// 409：目标数据库存储版本号与当前后端期望版本不一致，非强制模式下拒绝覆盖。
    pub const VERSION_MISMATCH: &str = "version_mismatch";
}

#[cfg(test)]
mod dbnum_model_receipts {
    use super::DbnumRow;

    #[test]
    fn model_status_survives_the_wire_and_old_rows_stay_unconfirmed() {
        let mut raw = serde_json::json!({
            "dbnum": 7997, "initialized": true, "db_type": "DESI",
            "name": "room", "file_size": 42, "pieces": 100
        });
        let legacy: DbnumRow = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(legacy.model_verdict, None);
        assert_eq!(serde_json::to_value(&legacy).unwrap(), raw);
        for verdict in ["in_sync", "not_judged", "behind"] {
            raw["model_verdict"] = serde_json::json!(verdict);
            let row: DbnumRow = serde_json::from_value(raw.clone()).unwrap();
            assert_eq!(row.model_verdict.as_deref(), Some(verdict));
            assert_eq!(serde_json::to_value(&row).unwrap()["model_verdict"], verdict);
        }
    }
}
