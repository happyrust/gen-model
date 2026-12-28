//! `POST /v1/jobs`、`GET /v1/jobs`、`GET /v1/jobs/<id>`、`GET /v1/jobs/<id>/output`（设计 4.4）。
//! 控制类请求都是任务：立刻回 `202 { job_id }`，之后看任务；同一时刻只跑一个，忙时回 `409 { busy_job_id }`。

use serde::{Deserialize, Serialize};

use crate::common::{JobKindName, JobState, SvcName};
use crate::logs::LogLine;
use crate::status::ProjectForm;

/// `POST /v1/jobs` 的请求体。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRequest {
    pub kind: JobKindName,
    #[serde(default)]
    pub args: JobArgs,
    /// 危险操作（`down`、`stop`、运行中的 `restart`、`init`、`rebuild_rooms`、`reinit_meta`、`configure`）要 `true`，否则 409 `confirm_required`。
    #[serde(default)]
    pub confirm: bool,
    /// 发起人的备注，原样进审计。
    #[serde(default)]
    pub note: String,
}

/// 各 `kind` 的参数，按需填，没用到的不写。
/// `up`：`no_init`（缺省 true，代理只会跑 `up -NoInit`）；`down`：`force`；
/// `start` / `stop` / `restart`：`service`（`stop` 还可 `force`）；`init`、`preview_update`、`incremental_update`：`dbnums`；
/// `init` 还可 `allow_degraded_rooms`（房间模型有缺口时确认继续，代理会给 `stack init` 加上 `-AllowDegradedRooms`）；
/// `configure`：`project`；`upgrade` / `rollback` / `upgrade_agent`：`upgrade`；`rebuild_rooms` 没有参数；
/// `reinit_meta`：`dbnums` 可不给（= 本项目全部必备数据库），给了只能是 SYST / COMM / MISC / GLB / GLOB / DICT。
/// `create_site`（不经这个接口提交，是 `POST /v1/sites` 建出来的任务）：`project` 是新站点的工程参数。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_low_memory_once: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_init: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<SvcName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbnums: Option<Vec<u32>>,
    /// `init`：房间参照模型是 `degraded` 时，确认忽略缺口继续生成。缺省当 false。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_degraded_rooms: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectForm>,
    /// 升级类任务（`upgrade` / `rollback` / `upgrade_agent`）的参数。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<crate::upgrade::UpgradeJobArgs>,
}

/// `202`：任务已收下。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobAccepted {
    pub schema: u32,
    pub agent_version: String,
    pub job_id: u64,
    pub job: JobInfo,
}

/// 一个任务。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobInfo {
    pub id: u64,
    pub kind: JobKindName,
    pub args: JobArgs,
    pub state: JobState,
    /// 界面上的叫法（同 `model::JobKind::label`）。
    pub label: String,
    /// 结束了才有；`down`、单服务升级 / 回滚在后端忙时是 6（什么都没停，看 `busy_reasons`）。
    pub exit_code: Option<i32>,
    pub message: String,
    pub busy_reasons: Vec<String>,
    /// 代理收下的时刻。
    pub queued_at: String,
    /// 后端真正开始的时刻；`queued` / `rejected` 时是 `null`。
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// `X-Client` 头（`<计算机名>\<用户名>`）；代理自己起的是 `agent`。
    pub by: String,
    /// 客户端地址（只有 IP）。
    pub from: String,
    pub confirm: bool,
    pub note: String,
    pub output_lines: u64,
    pub output_file: String,
    pub progress: Option<JobProgress>,
    /// 结束了才有。
    pub result: Option<JobResult>,
    /// 一键初始化逐库进度与错误账本（`kind == init` 时由支持 `jobs.init_report` 的代理维护）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init: Option<InitReport>,
    /// 跨库迁移的逐表进度，结束或中断后仍可查看。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<crate::DbMigrationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration_acceptance: Option<crate::DbMigrationAcceptance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_export: Option<crate::MirrorReceipt>,
}

/// 一键初始化遇到单库失败跳过但其余库成功时的退出码（避开既有 0/2/3/4/5/6）。
pub const EXIT_PARTIAL: i32 = 7;

/// 一键初始化的整轮终态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InitOutcome {
    #[default]
    Running,
    Succeeded,
    Partial,
    Failed,
    Cancelled,
    #[serde(other)]
    Unknown,
}

/// 一键初始化单库状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InitDbState {
    #[default]
    Pending,
    AlreadyInitialized,
    Queued,
    Running,
    Succeeded,
    Partial,
    Failed,
    Blocked,
    SkippedByUser,
    Cancelled,
    #[serde(other)]
    Unknown,
}

impl InitDbState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            InitDbState::AlreadyInitialized
                | InitDbState::Succeeded
                | InitDbState::Partial
                | InitDbState::Failed
                | InitDbState::Blocked
                | InitDbState::SkippedByUser
                | InitDbState::Cancelled
        )
    }

    pub fn is_issue(self) -> bool {
        matches!(
            self,
            InitDbState::Partial | InitDbState::Failed | InitDbState::Blocked | InitDbState::SkippedByUser
        )
    }
}

/// 一键初始化单库异常或跳过的发生阶段。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InitFailureStage {
    #[default]
    Preflight,
    Enqueue,
    Prerequisite,
    DataIngest,
    ModelGen,
    RoomAlign,
    UserSkipped,
    BackendAbort,
    #[serde(other)]
    Unknown,
}

/// 一键初始化单库记录。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InitDbRecord {
    pub dbnum: u32,
    pub name: String,
    pub state: InitDbState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<InitFailureStage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pieces: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_verdict: Option<String>,
}

/// 一键初始化的进度与故障账本。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct InitReport {
    pub outcome: InitOutcome,
    pub total: u32,
    pub succeeded: u32,
    pub already_initialized: u32,
    pub partial: u32,
    pub failed: u32,
    pub blocked: u32,
    pub skipped_by_user: u32,
    pub cancelled: u32,
    pub running: u32,
    pub queued: u32,
    pub pending: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_dbnum: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stalled_secs: Option<u64>,
    #[serde(default)]
    pub queue_temporarily_resumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_abort_reason: Option<String>,
    #[serde(default)]
    pub entries: Vec<InitDbRecord>,
}

impl InitReport {
    /// 按当前 `entries` 重算全部状态计数，保证账本与汇总严格一致。
    pub fn recount(&mut self) {
        self.total = self.entries.len() as u32;
        self.succeeded = 0;
        self.already_initialized = 0;
        self.partial = 0;
        self.failed = 0;
        self.blocked = 0;
        self.skipped_by_user = 0;
        self.cancelled = 0;
        self.running = 0;
        self.queued = 0;
        self.pending = 0;
        for entry in &self.entries {
            match entry.state {
                InitDbState::Succeeded => self.succeeded += 1,
                InitDbState::AlreadyInitialized => self.already_initialized += 1,
                InitDbState::Partial => self.partial += 1,
                InitDbState::Failed => self.failed += 1,
                InitDbState::Blocked => self.blocked += 1,
                InitDbState::SkippedByUser => self.skipped_by_user += 1,
                InitDbState::Cancelled => self.cancelled += 1,
                InitDbState::Running => self.running += 1,
                InitDbState::Queued => self.queued += 1,
                InitDbState::Pending | InitDbState::Unknown => self.pending += 1,
            }
        }
    }

    pub fn done_count(&self) -> u32 {
        self.succeeded
            + self.already_initialized
            + self.partial
            + self.failed
            + self.blocked
            + self.skipped_by_user
            + self.cancelled
    }

    pub fn issue_count(&self) -> u32 {
        self.partial + self.failed + self.blocked + self.skipped_by_user
    }

    pub fn failed_dbnums(&self) -> Vec<u32> {
        self.entries
            .iter()
            .filter(|e| e.state.is_issue())
            .map(|e| e.dbnum)
            .collect()
    }
}

/// `POST /v1/jobs/<id>/skip` 的请求体：可指定库号，缺省跳过当前正在运行的库。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobSkipRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dbnum: Option<u32>,
}

/// 起停类任务的进度：目标状态的服务数 / 要动的服务数，`step` 是正在等的那个服务。
/// 新建站点（`create_site`）：拷好的文件数 / 要拷的文件数，`step` 是正在做的那一步。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobProgress {
    pub done: u32,
    pub total: u32,
    pub step: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobResult {
    pub exit_code: i32,
    pub message: String,
    /// `doctor`（和 `configure` 之后自动跑的那次）的结果（面板 `UiEvent::Doctor`）。
    pub doctor: Option<DoctorReport>,
    /// `preview_update` 的结果（面板 `UiEvent::UpdatePreview`）。
    pub preview: Option<Vec<PreviewRow>>,
    /// 升级类任务（`upgrade` / `rollback` / `upgrade_agent`）的报告。
    ///
    /// 注意：和 `status::BackendJobs::upgrade`（库架构升级的进度 `UpgradeProgress`）**不是一回事**，
    /// 名字相近但一个在任务结果里、一个在快照里，不要互相覆盖。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrade: Option<crate::upgrade::UpgradeReport>,
    /// 一键初始化的终态报告（`kind == init` 时保留）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub init: Option<InitReport>,
}

/// 面板 `model::DoctorReport`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub can_start: bool,
    pub problems: Vec<DoctorProblem>,
    pub notes: Vec<String>,
}

/// 面板 `model::DoctorProblem`。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorProblem {
    pub what: String,
    pub checked: String,
    pub result: String,
    pub next: String,
    /// 对应 stack.toml 的键，如 `project.e3d_root`；没有就是空串。
    pub field: String,
}

/// 增量预览的一行：这个库有多少处变化（面板 `UiEvent::UpdatePreview` 的 `(u32, u32)`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewRow {
    pub dbnum: u32,
    pub changes: u32,
}

/// `GET /v1/jobs/<id>`：任务字段平铺在顶层（同设计 4.4 的样例）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobDetail {
    pub schema: u32,
    pub agent_version: String,
    #[serde(flatten)]
    pub job: JobInfo,
}

/// `GET /v1/jobs?limit=20`：新的在前。代理重启后从 `jobs\*.result.json` 读回。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct JobList {
    pub schema: u32,
    pub agent_version: String,
    pub jobs: Vec<JobInfo>,
}

/// `GET /v1/jobs/<id>/output?after=<行号>&max=<n>`：任务输出增量（游标同日志）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOutput {
    pub schema: u32,
    pub agent_version: String,
    pub job_id: u64,
    pub state: JobState,
    pub from: u64,
    pub next: u64,
    pub reset: bool,
    pub more: bool,
    pub lines: Vec<LogLine>,
}
