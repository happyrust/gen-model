//! 异地协同（规范 046 第 8.3 节，规范 047 的实况）：能力名、路径、组定义和机器级 broker 的类型。
//!
//! 后端正文不在这里复制，转发应答用 [`CollabForward`] 包一层，`data` 是后端 JSON 原样。
//! 秘密（broker 口令、共享密钥）不进这些类型的持久形状：组定义和 broker 账里都没有。

use serde::{Deserialize, Serialize};

/// 代理有 `/v1/collab/*`（含组定义）。每个站点的 `/v1/info` 都报。有它不代表后端支持。
pub const CAP_COLLAB: &str = "collab.v1";
/// 组变更须先预留并在执行端复核。仍需核对成员后端返回的 write_guard。
pub const CAP_COLLAB_MANAGEMENT: &str = "collab.management.v1";
/// 代理有 `GET /v1/collab/activity`。每个站点的 `/v1/info` 都报，不进只对默认站点开放的那一组。有它不代表后端支持。
pub const CAP_COLLAB_ACTIVITY: &str = "collab.activity.v1";
/// `GET /v1/collab/activity`（带站点是 `/v1/sites/<名字>/collab/activity`）。查询串原样转发。
pub const COLLAB_ACTIVITY: &str = "/v1/collab/activity";
/// 代理有 `GET /v1/collab/events`（某一成员的同步记录 / 中继事件）。每个站点都报，不进只对默认站点开放的那一组。
/// 有它不代表后端支持：老后端回 404，代理照转发规则报 501 `collab_unsupported`。
pub const CAP_COLLAB_EVENTS: &str = "collab.events.v1";
/// `GET /v1/collab/events`（带站点是 `/v1/sites/<名字>/collab/events`）。查询串（`limit`、`kind`、`dbnum`、`peer`、`before`、`after`）原样转发。
pub const COLLAB_EVENTS: &str = "/v1/collab/events";
/// 代理有 `/v1/broker/*`。机器级：只在默认站点的 `/v1/info` 报。装没装看 `installed`。
pub const CAP_BROKER: &str = "broker.v1";

/// `group_id`、`location` 的格式：要进 MQTT 主题和 client id，不能含 `/`、`+`、`#`、空白。
/// 比较时不分大小写，这里只判形状。
pub fn is_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

/// 转给后端的成功应答：`data` 是后端正文原样。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CollabForward<T> {
    pub schema: u32,
    pub agent_version: String,
    /// 站点名。默认站点还没配置时是空串。
    #[serde(default)]
    pub site: String,
    pub data: T,
}

/// 组定义里 broker 那一节。没有口令。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollabGroupBroker {
    /// broker 主机在面板里的服务器标识。
    pub server: String,
    /// 成员连 broker 用的主机名。
    pub host: String,
    pub port: u16,
    pub username: String,
}

/// 组里的一个成员。没有口令、没有共享密钥。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollabGroupMember {
    pub server: String,
    pub agent_url: String,
    pub site: String,
    pub location: String,
    pub location_dbs: Vec<u32>,
    /// 这个成员连 broker 用的主机名。
    pub broker_host: String,
    pub advertise_base: String,
    pub joined_at: String,
}

/// `run/gui/collab.json` 的内容，也是 `PUT /v1/collab/group` 里的 `group`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CollabGroup {
    pub schema: u32,
    pub group_id: String,
    pub project_code: String,
    /// 客户端每次改组加一。代理只拿它跟 `expect_rev` 比，不自己改。
    pub rev: u64,
    pub updated_at: String,
    pub updated_by: String,
    pub broker: CollabGroupBroker,
    pub members: Vec<CollabGroupMember>,
}

/// `PUT /v1/collab/group`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PutGroupRequest {
    pub group: CollabGroup,
    /// 不是 `null` 时必须和文件里的 `rev` 一样，否则 409。
    pub expect_rev: Option<u64>,
}

/// broker 上的一个账号。没有口令。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerAccount {
    pub username: String,
    pub group_id: String,
    pub created_at: String,
}

/// 端口被别的进程占着时是谁。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortOwner {
    pub pid: u32,
    /// 程序名（文件名），不是完整路径。
    pub name: String,
}

/// 给管理员复制的防火墙命令。代理不执行。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerFirewall {
    pub rule_name: String,
    pub command: String,
}

/// `GET /v1/broker/status` 和启停的应答。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerStatus {
    pub schema: u32,
    pub agent_version: String,
    pub installed: bool,
    /// mosquitto 的版本；没装或还没读到是空串。
    pub version: String,
    pub running: bool,
    pub pid: Option<u32>,
    pub started_at: Option<String>,
    /// `running` 或 `stopped`。
    pub desired: String,
    pub bind: String,
    pub port: u16,
    /// 端口被别的进程占着时有值。自己的 broker 占着是 `null`。
    pub port_owner: Option<PortOwner>,
    pub accounts: Vec<BrokerAccount>,
    pub last_error: Option<String>,
    pub firewall: BrokerFirewall,
}

/// `POST /v1/broker/start`。两项都可以不写。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrokerStartRequest {
    pub port: Option<u16>,
    pub bind: Option<String>,
}

/// `PUT /v1/broker/accounts`。口令不进 [`Debug`]。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutBrokerAccountRequest {
    #[serde(default)]
    pub group_id: String,
    #[serde(default)]
    pub password: String,
}

impl std::fmt::Debug for PutBrokerAccountRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PutBrokerAccountRequest").field("group_id", &self.group_id).field("password", &"***").finish()
    }
}

/// `DELETE /v1/broker/accounts`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeleteBrokerAccountRequest {
    pub group_id: String,
}
