//! 服务守护（规范 045）：快照里的 `watchdog` 一节、`GET` / `PUT /v1/watchdog`、`POST /v1/watchdog/resume`，
//! 以及这一组接口的能力名。
//!
//! - 守护在代理里：stack 管的服务被外部关掉（记录还在、进程没了）时交一个单服务启动任务把它起回来，人停的不起。
//! - 守护交的任务种类还是 `start`；`by` 是 [`WATCHDOG_BY`]，`from` 是 [`WATCHDOG_FROM`]，`note` 写原因。
//!   审计里守护自己动手的条目也这么写，动作是 `watchdog.restart`、`watchdog.pause`。
//! - 带站点的写法照 042：`/v1/sites/<名字>/watchdog`、`/v1/sites/<名字>/watchdog/resume`。

use serde::{Deserialize, Serialize};

use crate::common::SvcName;

/// `caps` 里的这一项表示代理有服务守护：快照里有 `watchdog` 一节，有开关和恢复的接口。每个站点都报。
/// 没有这一项的代理不自动重启，客户端不显示守护的东西。
pub const CAP_WATCHDOG: &str = "watchdog.v1";

/// 守护交的任务的 `by`、审计里守护自己动手的条目的 `client`。
pub const WATCHDOG_BY: &str = "守护";

/// 守护做的事不是哪个请求来的：它交的任务的 `from`、审计里它的条目的 `from_ip` 都写这个。
pub const WATCHDOG_FROM: &str = "local";

/// 一个服务在守护眼里的状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogState {
    /// 没事：在跑、是停着的（人停的或者没启用），或者开关关着。
    Idle,
    /// 看到进程不在，还没连续够次数。
    Suspect,
    /// 要起，在等：别的任务、依赖、退避，或者正在交任务。
    Waiting,
    /// 守护交的任务在起它。
    Restarting,
    /// 它依赖的服务是停着的：不起，提醒过一次。
    Blocked,
    /// 窗口里自动重启的次数到顶了还是不行：不再起，等人处理（`POST /v1/watchdog/resume`，或者手动启动它）。
    Paused,
    #[default]
    #[serde(other)]
    Unknown,
}

/// 一次自动重启的结果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchdogResult {
    /// 任务还没结束。
    Running,
    /// 任务做完、退出码 0。
    Ok,
    /// 别的退出码、后端没接、取消了、没等到结果。
    Failed,
    /// 不知道：代理中途重启过。
    #[default]
    #[serde(other)]
    Unknown,
}

/// 一次自动重启（快照里每个服务的 `last`、`GET /v1/watchdog` 的 `recent`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchdogRestart {
    /// 交任务的时刻。
    pub at: String,
    pub service: SvcName,
    /// 被关掉的那个进程号；守护没见过它有进程是 `null`。
    pub pid: Option<u32>,
    pub job_id: u64,
    pub result: WatchdogResult,
    /// 结果那句话（「已起好」「退出码 1：…」）；任务还没结束是空串。
    pub result_text: String,
}

/// 快照里一个服务的守护状态。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchdogService {
    pub service: SvcName,
    pub state: WatchdogState,
    /// 为什么是这个状态，给人看（「进程不在（连续第 2 次）」「数据库停着，不自动重启后端」）；没什么好说的是空串。
    pub reason: String,
    /// 窗口里（缺省 10 分钟）已经自动重启了几次。
    pub restarts_in_window: u32,
    pub paused: bool,
    /// 暂停的原因；没暂停是空串。
    pub paused_reason: String,
    /// 最近一次自动重启；没有过是 `null`。
    pub last: Option<WatchdogRestart>,
}

/// 快照里的 `watchdog` 一节（`GET /v1/status`）。老代理不发，客户端读成「没有」。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchdogView {
    /// 开关。关着时每个服务都是 `idle`。
    pub enabled: bool,
    /// 固定四项，顺序同快照的 `services`：数据库、后端、rs-server、前端。
    pub services: Vec<WatchdogService>,
}

impl WatchdogView {
    pub fn service(&self, svc: SvcName) -> Option<&WatchdogService> {
        self.services.iter().find(|s| s.service == svc)
    }
}

/// `GET /v1/watchdog`、`PUT /v1/watchdog`、`POST /v1/watchdog/resume` 的应答：快照那一节，外加最近 20 次自动重启（新的在前）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogResponse {
    pub schema: u32,
    pub agent_version: String,
    #[serde(flatten)]
    pub view: WatchdogView,
    #[serde(default)]
    pub recent: Vec<WatchdogRestart>,
}

/// `PUT /v1/watchdog` 的请求体。开关关了再开，暂停都清掉。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogSetRequest {
    pub enabled: bool,
}

/// `POST /v1/watchdog/resume` 的请求体：恢复一个暂停了的服务，窗口里的次数从头数。服务名不认识回 `400`，
/// 没暂停回 `200`、什么都不改。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchdogResumeRequest {
    pub service: SvcName,
}
