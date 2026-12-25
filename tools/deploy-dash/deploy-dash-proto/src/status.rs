//! `GET /v1/status`：状态快照（设计 4.2）。形状对齐面板的 `StackSnapshot` + `MetricSample` + `BackendJobs`
//! （`model.rs`），`AgentClient` 几乎是一对一填结构体。时间一律 ISO 8601 带时区的字符串，没有就是 `null`。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::common::{JobKindName, JobState, QueueState, ReasonCode, SvcName, SvcState};
use crate::jobs::JobProgress;
use crate::watchdog::WatchdogView;

/// 服务采样是否仍可用：独立于 HTTP 长轮询、指标、任务或日志的活动。
pub const SAMPLE_STALE_MS: u64 = 15_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleHealth {
    /// 只在本站实际收到新服务样本时增加；代理重启后从头计数。
    pub id: u64,
    /// 回应生成时距最近成功样本的毫秒数，按代理单调时钟计算。
    pub age_ms: u64,
    pub consecutive_failures: u32,
}

impl SampleHealth {
    pub fn fresh(&self) -> bool {
        self.consecutive_failures == 0 && self.age_ms <= SAMPLE_STALE_MS
    }
}

/// 完整快照（`summary=0`，缺省）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub schema: u32,
    pub agent_version: String,
    /// 代理这次运行的标识（启动时刻 + 进程号）。变了 = 代理重启过，`seq`、日志行号都从头编。
    pub instance: String,
    /// 每次快照有变化加一。`?since=<seq>` 等于它时最多挂 25 秒，仍没变回 304。
    pub seq: u64,
    pub generated_at: String,
    /// 老代理没有这一项，兼容读取。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_health: Option<SampleHealth>,
    /// 代理采一次样用了多少毫秒。
    pub elapsed_ms: u64,
    pub stack: StackInfo,
    /// 没配置（`first_run`）时是 `null`。
    pub project: Option<ProjectInfo>,
    pub lock: LockInfo,
    /// 正在跑的任务（`queued` / `running`）；没有是 `null`。
    pub job: Option<JobBrief>,
    /// 最近结束的一个任务；客户端看它的 `id` 变化来补 `JobFinished`。
    pub last_job: Option<JobBrief>,
    /// 固定四项，顺序：数据库、后端、rs-server、前端。
    pub services: Vec<ServiceStatus>,
    /// 整机指标；代理还没采到时是 `null`。
    pub host: Option<HostInfo>,
    /// 后端自报的健康；后端不是 `ok` 时是 `null`（不是空对象）。
    pub backend: Option<BackendHealth>,
    /// 后端任务摘要；后端不是 `ok` 时是 `null`。
    pub jobs_summary: Option<BackendJobsSummary>,
    pub guard: Guard,
    pub backend_config_generated: bool,
    /// 状态栏「后端程序」那一格的说明（面板 `StackSnapshot::backend_exe_note`）。
    pub backend_exe_note: String,
    pub drift: Vec<DriftItem>,
    /// 主机名已按请求的 `Host` 头重写（配了 `public_url` 时用它）。
    pub urls: Urls,
    /// `/v1/notices` 最新一条的编号；变了就去取。
    pub notice_seq: u64,
    /// `/v1/dbnums` 的列表每更新一次加一；变了就去取。
    pub dbnums_seq: u64,
    /// 每个日志来源最新一行的行号（键是来源名）；比客户端手里的大就去 `/v1/logs` 取。
    pub log_heads: BTreeMap<String, u64>,
    /// 服务守护（规范 045）；没有守护的老代理不发这个键。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchdog: Option<WatchdogView>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StackInfo {
    pub name: String,
    pub root: String,
    /// stack.ps1 的版本（`$script:StackVersion`）；读不到是空串。
    pub version: String,
    pub first_run: bool,
    /// stack.toml 合不合法；代理拿不准时是 `null`。
    pub config_valid: Option<bool>,
}

/// `[project]` 那一节（面板 `model::ProjectInfo`）。`PUT /v1/config/project` 的请求体也是这个形状。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub e3d_root: String,
    pub name: String,
    pub dir: String,
    pub code: String,
    pub mdb: String,
    pub e3d_version: String,
}

/// 面板 `model::ProjectForm` 和 `ProjectInfo` 字段一样，线上是同一个形状。
pub type ProjectForm = ProjectInfo;

/// `run\stack.lock`（面板 `model::LockInfo`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockInfo {
    pub held: bool,
    pub command: String,
    pub pid: u32,
    pub since: String,
}

/// 快照里的任务摘要（详情走 `GET /v1/jobs/<id>`）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobBrief {
    pub id: u64,
    pub kind: JobKindName,
    pub state: JobState,
    /// 界面上的叫法，如「一键启动」「停止rs-server」（同 `model::JobKind::label`）。
    pub label: String,
    /// `start` / `stop` / `restart` 针对的服务；别的任务是 `null`。
    pub service: Option<SvcName>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// 谁发的：`X-Client` 头（`<计算机名>\<用户名>`）；代理自己起的是 `agent`。
    pub by: String,
    pub exit_code: Option<i32>,
    pub message: String,
    /// 起停类任务的进度（从服务状态推出来，不解析文字输出）；新建站点的任务报自己拷到第几个文件；别的任务是 `null`。
    pub progress: Option<JobProgress>,
}

/// 一个服务（面板 `model::ServiceSnap` + `MetricSample::per_svc` 那一格）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceStatus {
    pub name: SvcName,
    pub title: String,
    pub enabled: bool,
    pub state: SvcState,
    pub reason_code: ReasonCode,
    pub reason: String,
    pub checked: String,
    pub next: String,
    pub port: u16,
    /// 进程不在时是 0。
    pub pid: u32,
    /// 是不是本套（stack）起的。
    pub ours: bool,
    pub started_at: Option<String>,
    pub version: String,
    pub log: String,
    /// 进程不在、或者还没采到时是 `null`（面板显示「—」）。
    pub cpu_pct: Option<f64>,
    pub mem_gb: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HostInfo {
    pub cores: u32,
    pub mem_total_gb: f64,
    pub commit_free_gb: f64,
    /// 运行目录所在盘（`role` 含 `root`）、系统盘（含 `system`）；同一个盘只给一项，`role` 写 `root,system`。
    pub disks: Vec<DiskStatus>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskStatus {
    pub drive: String,
    pub role: String,
    pub free_gb: f64,
    pub total_gb: f64,
}

/// 后端 `/api/v1/health` 的摘要（面板 `model::BackendHealth`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendHealth {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<crate::RuntimeResources>,
    pub status: String,
    pub degraded_sections: Vec<String>,
    pub mdb_closure_status: String,
    pub worker_alive: bool,
    pub worker_idle_secs: u64,
    /// 后端现在没有请求计数，模拟数据里有；没有是 `null`。
    pub requests_total: Option<u64>,
    /// 队列暂停 = 增量同步关。
    pub queue_paused: bool,
    pub storage_caught_up: bool,
    /// 房间参照模型（`/api/v1/health` 的 `room_build.resident.status`）。
    /// `ready` / `loading` / `degraded` / `blocked` / `unsupported` / `disabled`；空串 = 老代理没报，或健康接口里没有这一节。
    /// 缺省不写出：老快照往返仍和原文一致。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub room_status: String,
    /// 房间模型的代号（`room_build.resident.generation`）：每换一代就变。房间清单（`GET /v1/rooms`）带着它所属那一代的代号，
    /// 两者不等说明清单是上一代的。空串 = 后端没报，或老代理没带。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub room_generation: String,
    /// 当前加载或重算阶段，如 `source-snapshot`、`mesh-warm`、`edge-recompute`。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub room_phase: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub room_rooms: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub room_panels_ready: u32,
    /// `resident.registered_panels`。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub room_panels_total: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub room_edge_recompute_in_flight: bool,
    /// `alignment_debt.owed_dbnums` 的个数；没有债是 0。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub room_owed_dbnums: u32,
    /// 最多 16 条。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub room_problems: Vec<String>,
    /// `last_failure.reason`，或 `unsupported` 的 `reason`，或 `blocked` 时的第一条问题。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub room_error: String,
    /// 当前阶段的进度（已完成 / 总数）：`source-snapshot`、`edge-recompute` 数的是库，`panel-generate` 数的是面板块数，
    /// `mesh-warm` 数的是网格；别的阶段不报数，两格都是 0。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub room_progress_done: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub room_progress_total: u32,
    /// 房间认定的三个数（`room_build.resident.funnel`）；老后端不报。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_funnel: Option<RoomFunnel>,
    /// 现行的房间认定规则（`room_build.resident.rule`）；老后端不报。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_rule: Option<RoomRule>,
    /// 最近一次「重新初始化房间模型」的回执摘要（`room_build.reinit`）；没做过、或老后端不报。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_reinit: Option<RoomReinit>,
    /// 必备数据（SYST / DICT / COMM / MISC 等）启动入库的结论（`/api/v1/health` 的 `essential_data.verdict`，ADR-110）：
    /// `ready` 全部入库 / `loading` 还在入库 / `failed` 没有全部入库 / `off` 这种形态不入库。
    /// 空串 = 老后端没有这一格，或老代理没带。缺省不写出：老快照往返仍和原文一致。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub essential_verdict: String,
    /// 后端给的那句原因（`essential_data.reason`）：还在入库时说在等谁，没全部入库时说卡在哪个库、为什么。最多 600 字。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub essential_reason: String,
    /// 逐库的计数（`essential_data` 的 `total` / `reached` / `failed` / `behind`）；后端没报这一格、或这种形态不入库时没有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub essential_counts: Option<EssentialCounts>,
}

/// 必备数据逐库的计数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EssentialCounts {
    /// 账上一共几个必备数据库。
    pub total: u32,
    /// 入到了启动时文件的最新会话的。
    pub reached: u32,
    /// 入库失败（已停止自动重试）或文件读不出的。
    pub failed: u32,
    /// 启动之后文件又有新会话、还没跟上的（增量同步关着就停在这，不算没入库）。
    pub behind: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// 房间认定的三个数：候选节点 → 名称含关键字 → 房间号合规。「0 间房」时靠它说清卡在哪一步。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomFunnel {
    pub candidates: u64,
    pub keyword_hits: u64,
    pub compliant: u64,
}

/// 现行的房间认定规则。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomRule {
    /// 房间节点的类型，如 `FRMW`。
    pub room_noun: String,
    /// 面板取房间节点下第几层。
    pub panel_depth: u32,
    /// 名称里要含的关键字（含任一个即可）。
    pub key_words: Vec<String>,
    /// 房间号提取正则；`None` = 默认按 `-` 分割取最后一段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extract_rule: Option<String>,
    /// 房间号命名规则的正则原文；`None` = 不校验房间号（老后端也不报）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_rule: Option<String>,
    /// 房间号规则的中文说明。
    pub name_rule_text: String,
}

/// 「重新初始化房间模型」一趟的回执摘要。三段（清理 / 重新生成 / 重算）是写好的一句话，网页与桌面版原样显示；
/// 空串 = 这一段还没做到。没有的格子不写出。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoomReinit {
    /// `running` / `succeeded` / `failed` / `interrupted` / `completed_at_startup`（中途被中断，后端重启后补齐了）。
    pub state: String,
    /// 做到（或停在）哪一阶段：`clear` / `source-snapshot` / `panel-generate` / `mesh-warm` / `edge-recompute` / `done`。
    /// 被中断的一趟重启后读回来总是 `clear`（库里只记了「清过」），不能当成停下的位置。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub stage: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub started_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub finished_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// 失败或被中断的原因（最多 600 字）。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// 这一趟清过房间数据没有。清过而没做完 = 房间数据缺着，要补齐。
    #[serde(skip_serializing_if = "is_false")]
    pub cleared: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub clear: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub generate: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub recompute: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rooms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panels: Option<u32>,
    /// 逐库重算了多少个库；清单还没定、或这一趟只补了收尾时没有。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub libraries: Option<u32>,
    #[serde(skip_serializing_if = "is_zero")]
    pub libraries_failed: u32,
    /// 后端重启后的补齐：`recompute`（逐库重算）/ `finish-only`（只补收尾）；没补过是空串。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub startup_action: String,
    /// 补齐用时；补齐还在做时没有。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup_duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub startup_error: String,
}

impl RoomReinit {
    /// 后端重启后正在补齐这一趟：状态还是「失败 / 被中断」，补齐已经开张、还没有结果。
    pub fn completing(&self) -> bool {
        matches!(self.state.as_str(), "interrupted" | "failed") && !self.startup_action.is_empty() && self.startup_error.is_empty() && self.startup_duration_ms.is_none()
    }

    /// 这一趟还没收尾（含重启后的补齐）。
    pub fn in_progress(&self) -> bool {
        self.state == "running" || self.completing()
    }
}

impl BackendHealth {
    /// 房间这边此刻在忙：模型在装载、逐库重算在飞，或一趟重新初始化（含重启后的补齐）还没收尾。
    /// 忙的时候界面显示「初始化中」、生成模型要挡住，不论 `room_status` 写的是什么。
    pub fn room_busy(&self) -> bool {
        self.room_status == "loading" || self.room_edge_recompute_in_flight || self.room_reinit.as_ref().is_some_and(RoomReinit::in_progress)
    }

    /// 生成模型之前的房间门禁。空状态（老后端没报）放行。
    pub fn room_init_block(&self, allow_degraded: bool) -> Option<&'static str> {
        room_init_block(&self.room_status, self.room_busy(), allow_degraded)
    }

    /// 必备数据还在入库：后端报了这一格，结论还没出。这时候判「站点起没起好」为时过早（升级自检会接着等）。
    /// 老后端不报（空串）不算。
    pub fn essential_loading(&self) -> bool {
        self.essential_verdict == "loading"
    }

    /// 必备数据没有全部入库（后端的结论是 `failed`）：站点不算起好。老后端不报（空串）不算。
    pub fn essential_failed(&self) -> bool {
        self.essential_verdict == "failed"
    }
}

/// 同 [`BackendHealth::room_init_block`]。`edge` 为真时按「正在初始化」挡，不论 `status` 写的是什么；
/// 调用方手里有整份健康摘要时传 [`BackendHealth::room_busy`]。
pub fn room_init_block(status: &str, edge: bool, allow_degraded: bool) -> Option<&'static str> {
    if status == "loading" || edge {
        Some("房间参照模型正在初始化中，请等待完成后再生成模型")
    } else if status == "blocked" {
        Some("房间参照模型初始化未通过，请先执行「重新初始化房间模型」")
    } else if status == "degraded" && !allow_degraded {
        Some("房间参照模型存在缺口，请先重新初始化房间模型或勾选确认忽略缺口继续")
    } else {
        None
    }
}

/// 后端任务（面板 `model::BackendJobs`）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BackendJobsSummary {
    pub paused: bool,
    pub running: u32,
    pub queued: u32,
    pub held: u32,
    pub rows: Vec<QueueRow>,
    /// 近 24 小时的失败，新的在前（后端 `/api/v1/batch-failures` 的次序）。
    pub failures_24h: Vec<FailureRow>,
    /// 库版本升级进度（已完成, 总数）；没有在升级是 `null`。设计稿放在 `backend` 里，这里跟 `model::BackendJobs` 放。
    pub upgrade: Option<UpgradeProgress>,
    /// 近 24 小时做完的数据任务，新的在前，至多 [`RECENT_MAX`] 条（Spec 041；老代理不发）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<DoneRow>,
    /// 近 24 小时做完的数据任务数（Spec 041；老代理不发，没读到任务列表也不发）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_24h: Option<DoneCount>,
}

/// [`BackendJobsSummary::recent`] 的上限。
pub const RECENT_MAX: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueRow {
    pub dbnum: u32,
    pub state: QueueState,
    pub intent: String,
    pub phase: String,
    pub since: Option<String>,
    /// 后端的任务号；不知道是空串。
    pub task_id: String,
    #[serde(flatten)]
    pub extra: QueueRowExtra,
}

/// 队列一行里 Spec 041 加的格子，平铺在 [`QueueRow`] 里。都可缺省：老代理不发、后端没报的也不发；
/// 老面板读新代理，多出来的忽略。取值照后端 `GET /api/v1/queue` 的同名格子。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueRowExtra {
    /// 库类型（`DESI`、`CATA`、`DICT` …）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub db_type: String,
    /// 会话区间。`model_only` 的行看 `model_start_sesno`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_sesno: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_sesno: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_start_sesno: Option<i64>,
    /// 谁排的：`node_generate`（节点带出）/ `manual`（人工）/ `rollback`（重启恢复）/ `rescan`（巡检）/
    /// `trigger`（文件变更）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// 挡着它的更早阶段的库号。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_on: Vec<u32>,
    /// `waiting_on` 里已经失败或停跑（出现在队列顶层 `blockers` 里）的库号。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_on_blocked: Vec<u32>,
    /// 节点带出时点的节点号（`24381/535`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub origin_refno: String,
    /// 队列暂停时照样出队：`node_generate`（节点带出的库）/ `prerequisite`（它要的系统库）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub pause_release: String,
    /// 节点带出的库带上的系统库走到哪了。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prerequisites: Option<PrereqProgress>,
    /// 在跑的那一行的入库进度。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<RowProgress>,
    /// 排着的行在等库连接（Spec 043）：后端的派发门关着，连上并落定后按原顺序出队。被暂停挡着的不发。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_on_link: Option<LinkWaitRow>,
}

/// 队列行在等库连接的哪一步（Spec 043），取值照后端的 `waiting_on_link`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkWaitRow {
    /// `unknown`（启动后还没探到）/ `down`（断着）/ `settling`（刚恢复，等落定）。
    pub reason: String,
    /// 断开（`down`）或恢复（`settling`）的时刻，RFC 3339。断着而没记下断开时刻的不发。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// 落定的时刻，只有 `settling` 有。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
}

/// 在跑那一行的入库进度（Spec 041）。后端没报的格子缺席；总数还没出来时只有已完成的数。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowProgress {
    /// 后端的步骤名（`ingest_and_generate`、`drain_lanes` …），中文对照在网页。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// 解析保存：已存 / 总数（元素）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_done: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_total: Option<u64>,
    /// 目录依赖：已写成 / 总数（事务笔数，Spec 043）。后端只在总数定下后报，不算进解析保存。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_done: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_total: Option<u64>,
    /// 生成模型：已完成 / 总数 / 其中失败（根）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_done: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub units_failed: Option<u64>,
}

/// 节点带出的库带上的系统库：一共几个、做完几个、失败几个、此刻在跑哪个（Spec 041）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrereqProgress {
    pub total: u32,
    pub done: u32,
    pub failed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_dbnum: Option<u32>,
}

/// 近 24 小时做完的一个数据任务（Spec 041）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneRow {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub task_id: String,
    pub dbnum: u32,
    /// 整个任务成功。部分完成仍计入失败统计。
    pub ok: bool,
    /// 匹配当前库和会话窗口的入库回执，旧代理缺席。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_applied: Option<bool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub intent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_sesno: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_sesno: Option<i64>,
    /// 收口的时刻。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// 从开始到收口的毫秒数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u64>,
    /// 失败的原因，或成功时变了多少（「新增 1 · 修改 1 · 模型 2 根」）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// 近 24 小时做完的数据任务数（Spec 041）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoneCount {
    pub ok: u32,
    pub failed: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailureRow {
    pub at: Option<String>,
    pub dbnum: u32,
    pub message: String,
    /// 后端失败记录的 `id`，`GET /v1/db-hex?failure_id=` 按它打开那一条。老后端的记录和队列停滞没有，不发。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeProgress {
    pub done: u32,
    pub total: u32,
}

/// 护栏线（面板 `model::Guard`）。0 = 没配。
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Guard {
    pub min_commit_free_gb: f64,
    pub abort_commit_free_gb: f64,
    pub max_backend_gb: f64,
    pub min_disk_free_gb: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftItem {
    pub key: String,
    pub want: String,
    pub have: String,
}

/// 网页地址（面板 `model::Urls` 多一个 `rs_server`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Urls {
    pub frontend: String,
    pub backend: String,
    pub ops: String,
    pub rs_server: String,
}

/// `GET /v1/status?summary=1`：左侧服务器列表和顶部汇总要的那几样。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusSummary {
    pub schema: u32,
    pub agent_version: String,
    pub instance: String,
    pub seq: u64,
    pub generated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_health: Option<SampleHealth>,
    pub stack: SummaryStack,
    pub job: Option<JobBrief>,
    pub services: Vec<SummaryService>,
    pub host: Option<SummaryHost>,
}

/// 摘要里的 `stack`。`first_run`、`lock_command` 是后加的（2026-11-12 21:5x，只加不改、`schema` 不升）：
/// 老代理不发，读出来是 false、空串。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryStack {
    pub name: String,
    /// 同完整快照的 `stack.first_run`：这套还没配置过（`stack.toml` 不在，或 `[project]` 没填工程名），面板显示「未配置」。
    #[serde(default)]
    pub first_run: bool,
    /// 占着 `run\stack.lock` 的那条 stack 命令（`up`、`down`、`init`……）；没占锁是空串，占着但读不出命令名是 `unknown`。
    /// 同完整快照的 `lock`（见 `LockInfo::held_command`）。后台那几台据此显示「启动中」「停止中」。
    #[serde(default)]
    pub lock_command: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryService {
    pub name: SvcName,
    pub state: SvcState,
    pub reason_code: ReasonCode,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SummaryHost {
    pub commit_free_gb: f64,
    pub disks: Vec<SummaryDisk>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SummaryDisk {
    pub drive: String,
    pub role: String,
    pub free_gb: f64,
}

impl LockInfo {
    /// 摘要里的 `lock_command`：占着锁时是命令名（读不出来写 `unknown`），没占锁是空串。
    pub fn held_command(&self) -> String {
        match (self.held, self.command.trim()) {
            (false, _) => String::new(),
            (true, "") => "unknown".into(),
            (true, c) => c.to_string(),
        }
    }
}

impl StatusSnapshot {
    pub fn service(&self, svc: SvcName) -> Option<&ServiceStatus> {
        self.services.iter().find(|s| s.name == svc)
    }

    /// 摘出 `summary=1` 的那几样。
    pub fn summary(&self) -> StatusSummary {
        StatusSummary {
            schema: self.schema,
            agent_version: self.agent_version.clone(),
            instance: self.instance.clone(),
            seq: self.seq,
            generated_at: self.generated_at.clone(),
            sample_health: self.sample_health,
            stack: SummaryStack { name: self.stack.name.clone(), first_run: self.stack.first_run, lock_command: self.lock.held_command() },
            job: self.job.clone(),
            services: self.services.iter().map(|s| SummaryService { name: s.name, state: s.state, reason_code: s.reason_code }).collect(),
            host: self.host.as_ref().map(|h| SummaryHost {
                commit_free_gb: h.commit_free_gb,
                disks: h.disks.iter().map(|d| SummaryDisk { drive: d.drive.clone(), role: d.role.clone(), free_gb: d.free_gb }).collect(),
            }),
        }
    }
}
