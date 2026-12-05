//! 节点缺数据时、经人确认后带出所属库整库入库（Spec 041，ADR-103）。
//!
//! 三件事，都只读：
//! - [`evaluate`]：「库里有没有这个节点的数据」。生成预检与 `POST /api/v1/node/data-ingest` 共用这一份（FR-005）。
//! - [`preflight`]：入队之前那几道便宜的检查，顺序固定——判定 → 队列 → 失败账 → 「已是最新却缺行」→
//!   房间初始化门 → 执行范围 → 增量开关，任何一步有结论就停。生成预检走到底报 `would_enqueue`（前端据此问人），
//!   新接口走到底才扫描入队。失败账只窥视（[`crate::data_interface::batch_worker::peek_batch_failure`]）。
//! - 生成预检「数据」一块与新接口回执的取值、给人看的那句话。
//!
//! 不写 `pe` / 属性 / 属主边，不动水位、失败账、队列与暂停标志（FR-011、FR-042；生成预检只读，ADR-099）。
//! 文件级的门（文件身份、同号多文件、回退、前置系统库）要到扫描时才知道，只在新接口的回执里出现。
//!
//! 新接口（[`ingest_block`]）走到 `would_enqueue` 才调人工执行那份扫描与入队的节点来源（`manual_update.rs`）；
//! 那一侧逐库记进 [`NodeEnqueueLedger`]，这里把账翻成回执。本模块自己不入队。

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use e3d_io::refno::RefNo;
use serde::Serialize;

use crate::data_interface::batch_queue::BatchIntent;
use crate::data_interface::batch_scheduler::{EnqueuedBatchInfo, ManualEnqueueReceipt, NodeOrigin};
use crate::data_interface::batch_worker::BatchFailurePeek;
use crate::data_interface::dbnum_state::DbnumState;
use crate::sul_db_link::LinkWait;

/// 一次点查最多带几个记录号（选中节点 + 生成根，去重后）；超出的不查，回执标「已截断」。
pub const MAX_CHECKED: usize = 2000;

/// 读水位、点查 `pe` 合起来最多等多久。库一断，SDK 会把查询挂在自动重连上不返回；超时按「没查成」报，
/// 不让生成预检跟着挂住。
const EVALUATE_BUDGET: Duration = Duration::from_secs(5);

/// 判定的对象：节点所在的库、选中的节点、这次范围内的生成根（`/model/generate` 对同一个节点枚举出的那一批）。
#[derive(Debug, Clone)]
pub struct Target {
    pub dbnum: u32,
    /// 库类型（`DESI` / `ISOD`），执行范围按它判。
    pub db_type: String,
    pub selected: RefNo,
    pub roots: Vec<RefNo>,
    /// 库文件最新会话号：直读树的会话指纹，不读盘。
    pub file_latest_sesno: u32,
}

/// 「库里有没有这个节点的数据」的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 行都在。只是版本旧也算在（FR-003）。
    Present { checked: usize, truncated: bool },
    Missing(MissingReason),
    /// 没查成：不当「有」，也不当「没有」（FR-004）。
    Unknown { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingReason {
    /// 没有数据版本；或有数据版本、库里却一行 `pe` 都没有（ADR-021：水位要有数据支撑）。按首次导入排。
    NeverIngested,
    /// 入过库，但选中节点或生成根在库里查不到 `pe` 行。按增量排。
    NodeRowsMissing {
        checked: usize,
        missing: usize,
        truncated: bool,
    },
}

/// [`evaluate`] 的结果：结论与读到的库内数据版本（没读成为 `None`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    pub verdict: Verdict,
    pub applied_sesno: Option<i32>,
}

impl Evaluation {
    fn unknown(reason: String, applied_sesno: Option<i32>) -> Self {
        Self {
            verdict: Verdict::Unknown { reason },
            applied_sesno,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Present,
    Missing,
    Unknown,
    /// 本形态不入库（内存 / 读透）。
    NotApplicable,
    /// 开关关着。
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingKind {
    NeverIngested,
    NodeRowsMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// 生成预检：缺数据，各道只读检查都过了——人确认后新接口会去排。前端只在这时问。
    WouldEnqueue,
    /// 新接口：排上了。
    Enqueued,
    /// 这个库已有批次排着（不再排一条，FR-040）。
    AlreadyQueued,
    AlreadyRunning,
    /// 缺数据却排不了，原因见 `reason`。
    NotEnqueued,
    /// 不用排：数据在、没查成、本形态不入库、开关关着。
    #[serde(rename = "none")]
    NoAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    FirstImport,
    Incremental,
    /// 落到的那条批次是整库重建（重启恢复、回退检出或人工重新解析排的）。队列合并从不把重建降回普通窗口，
    /// 并进去的也按整库重建跑；扫描判出的「首次导入 / 增量」只在没落到这种行时作数。
    Reinitialize,
}

/// 「没排」的原因（FR-031），逐一可辨。前八个由入队前的只读检查给出（生成预检与新接口都有），
/// 其余要到扫描工程目录、入队时才知道，只在新接口的回执里出现。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    ParkedAfterFailures,
    UpToDateRowsMissing,
    RoomInitLoading,
    RoomInitDegraded,
    RoomInitBlocked,
    OutOfScope,
    ScopeUnresolved,
    DataIncrementalOff,
    NoCandidateFile,
    DuplicateFiles,
    FileIdentityBlocked,
    FileRolledBack,
    FileUnreadable,
    WatermarkUnreadable,
    PrerequisiteBlocked,
}

impl Reason {
    /// 给人看的那句话的主干；有细节的（门的说法、失败原因）跟在后面。
    pub fn describe(self) -> &'static str {
        match self {
            Self::ParkedAfterFailures => {
                "这个库的入库此前失败、已停自动重跑，这里不重试；修好原因后在部署面板按库执行"
            }
            Self::UpToDateRowsMissing => {
                "库内数据版本已是文件最新，却缺这个节点的行；要补得由人发起重新解析，这里不自动清库重建"
            }
            Self::RoomInitLoading => "房间参照模型正在初始化，等它完成后再排",
            Self::RoomInitDegraded => "房间参照模型有缺口，没人确认之前不入队",
            Self::RoomInitBlocked => "房间参照模型初始化受阻，不入队",
            Self::OutOfScope => "这个库不在本期执行范围内，不入队",
            Self::ScopeUnresolved => "解不出本期执行范围，不入队",
            Self::DataIncrementalOff => {
                "数据增量消费已关（data_incremental = false），排了也不会跑，不入队"
            }
            Self::NoCandidateFile => "工程目录里没找到这个库的文件，没有可排的批次",
            Self::DuplicateFiles => "这个库号在工程目录里对应了不止一个文件，被阻断",
            Self::FileIdentityBlocked => "库文件身份异常，被阻断",
            Self::FileRolledBack => "库文件回退了；这里不自动清库重建，请人工处理",
            Self::FileUnreadable => "库文件读不开",
            Self::WatermarkUnreadable => "这个库的入库状态读写失败（水位、扫描观察或有没有数据）",
            Self::PrerequisiteBlocked => "前置的系统库过不去，这次一行都不排",
        }
    }
}

/// 一个库的结论（生成预检「数据」一块里的一条；新接口回执同一个形状）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LibraryReceipt {
    pub dbnum: u32,
    pub verdict: VerdictKind,
    pub missing_reason: Option<MissingKind>,
    /// 点查了几个记录号、缺几个、有没有因为上限没查全。没点查（从没入库、没查成、不适用）时为 0 / false。
    pub checked: usize,
    pub missing: usize,
    pub truncated: bool,
    pub action: Action,
    pub intent: Option<Intent>,
    /// 在跑 / 排着 / 会并入的那条任务；新接口排上后是新任务。
    pub task_id: Option<String>,
    /// 新接口随这次带出或并入的系统库批次。
    pub prerequisites: Vec<Prerequisite>,
    /// 队列暂停中、这次被放行。
    pub released_under_pause: bool,
    pub reason: Option<Reason>,
    pub message: String,
    pub applied_sesno: Option<i32>,
    pub file_latest_sesno: u32,
    /// 失败账上这个库的那一页（FR-034）。
    pub last_failure: Option<LastFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Prerequisite {
    pub dbnum: u32,
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastFailure {
    pub reason: String,
    pub at: String,
    /// 与 `/health.batch_failures.<dbnum>.cause` 同一个词。
    pub cause: &'static str,
    pub streak: u32,
    /// 按巡检的规矩算，此刻是不是已停自动重跑。
    pub parked: bool,
}

impl From<&BatchFailurePeek> for LastFailure {
    fn from(peek: &BatchFailurePeek) -> Self {
        Self {
            reason: peek.last_reason.clone(),
            at: peek.last_at.clone(),
            cause: peek.cause.as_str(),
            streak: peek.streak,
            parked: peek.parked,
        }
    }
}

/// 生成预检的「数据」一块（FR-030）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DataIngestBlock {
    /// 开关 `node_generate_data_ingest`。
    pub enabled: bool,
    pub libraries: Vec<LibraryReceipt>,
}

impl LibraryReceipt {
    fn blank(target: &Target, verdict: VerdictKind, message: String) -> Self {
        Self {
            dbnum: target.dbnum,
            verdict,
            missing_reason: None,
            checked: 0,
            missing: 0,
            truncated: false,
            action: Action::NoAction,
            intent: None,
            task_id: None,
            prerequisites: Vec::new(),
            released_under_pause: false,
            reason: None,
            message,
            applied_sesno: None,
            file_latest_sesno: target.file_latest_sesno,
            last_failure: None,
        }
    }

    pub fn disabled(target: &Target) -> Self {
        Self::blank(
            target,
            VerdictKind::Disabled,
            "「节点缺数据时先解析保存」已关（node_generate_data_ingest），只生成模型、不入库".to_owned(),
        )
    }

    pub fn not_applicable(target: &Target) -> Self {
        Self::blank(
            target,
            VerdictKind::NotApplicable,
            "本形态不入库（内存 / 读透），只生成模型".to_owned(),
        )
    }

    fn judged(target: &Target, evaluation: &Evaluation) -> Self {
        let mut receipt = Self::blank(target, VerdictKind::Unknown, String::new());
        receipt.applied_sesno = evaluation.applied_sesno;
        match &evaluation.verdict {
            Verdict::Present { checked, truncated } => {
                receipt.verdict = VerdictKind::Present;
                receipt.checked = *checked;
                receipt.truncated = *truncated;
                let applied = evaluation.applied_sesno.unwrap_or_default();
                receipt.message = if i64::from(target.file_latest_sesno) > i64::from(applied) {
                    format!(
                        "库里有这个节点的数据，版本落后：库内 {applied}，文件最新 {}",
                        target.file_latest_sesno
                    )
                } else {
                    format!("库里有这个节点的数据（数据版本 {applied}）")
                };
            }
            Verdict::Missing(MissingReason::NeverIngested) => {
                receipt.verdict = VerdictKind::Missing;
                receipt.missing_reason = Some(MissingKind::NeverIngested);
            }
            Verdict::Missing(MissingReason::NodeRowsMissing {
                checked,
                missing,
                truncated,
            }) => {
                receipt.verdict = VerdictKind::Missing;
                receipt.missing_reason = Some(MissingKind::NodeRowsMissing);
                receipt.checked = *checked;
                receipt.missing = *missing;
                receipt.truncated = *truncated;
            }
            Verdict::Unknown { reason } => {
                receipt.message =
                    format!("没查成这个库有没有数据（{reason}）；这次不排入库，模型照常生成");
            }
        }
        receipt
    }

    /// 落到的那条是整库重建时，`intent` 照实报整库重建（见 [`Intent::Reinitialize`]）。
    fn rebuilding(mut self, rebuild: bool) -> Self {
        if rebuild {
            self.intent = Some(Intent::Reinitialize);
        }
        self
    }

    /// 「缺什么」那半句：从没入库，或查了几个、缺几个。
    fn lack(&self, counted: bool) -> String {
        match self.missing_reason {
            Some(MissingKind::NodeRowsMissing) if counted => format!(
                "库里缺这个节点的数据（查了 {} 个{}、缺 {} 个）",
                self.checked,
                if self.truncated { "，只查了前一部分" } else { "" },
                self.missing
            ),
            Some(MissingKind::NodeRowsMissing) => "库里缺这个节点的数据".to_owned(),
            _ => "这个库没有入库数据".to_owned(),
        }
    }

    /// 排的是哪一种：增量到哪一版、首次导入、整库重建到哪一版。
    fn how(&self) -> String {
        match self.intent {
            Some(Intent::Incremental) => format!("增量到文件最新版本 {}", self.file_latest_sesno),
            Some(Intent::Reinitialize) => format!("整库重建到文件最新版本 {}", self.file_latest_sesno),
            _ => "首次导入，整库".to_owned(),
        }
    }

    fn already(mut self, action: Action, task_id: String) -> Self {
        let work = if self.intent == Some(Intent::Reinitialize) {
            "整库重建"
        } else {
            "解析保存"
        };
        self.message = if action == Action::AlreadyRunning {
            format!("这个库正在{work}（任务 {task_id}）")
        } else {
            format!("这个库已排着等{work}（任务 {task_id}）")
        };
        self.action = action;
        self.task_id = Some(task_id);
        self
    }

    fn refused(mut self, reason: Reason, detail: Option<String>) -> Self {
        self.message = match detail.filter(|detail| !detail.trim().is_empty()) {
            Some(detail) => format!("{}：{detail}", reason.describe()),
            None => reason.describe().to_owned(),
        };
        self.action = Action::NotEnqueued;
        self.reason = Some(reason);
        self
    }

    fn would_enqueue(mut self, merge_into: Option<String>) -> Self {
        let mut message = format!("{}，可以先解析保存（{}）", self.lack(true), self.how());
        if let Some(task_id) = &merge_into {
            message.push_str(&format!("；会并入已排着的任务 {task_id}"));
        }
        self.message = message;
        self.action = Action::WouldEnqueue;
        self.task_id = merge_into;
        self
    }

    /// 新接口入队之后的结论（FR-031 – FR-033）。`queue` 是入队之后这个库的队列行：暂停与否、被哪条覆盖。
    /// 前置库排不了时目标库一行都没排，原因带出前置库号。
    fn settle(mut self, outcome: NodeEnqueueOutcome, queue: QueueFact) -> Self {
        let (placement, task_id, prerequisites) = match outcome {
            NodeEnqueueOutcome::Refused(refusal) if refusal.dbnum == self.dbnum => {
                if let Some(failure) = &refusal.failure {
                    self.last_failure = Some(LastFailure::from(failure));
                }
                return self.refused(refusal.reason, Some(refusal.detail));
            }
            NodeEnqueueOutcome::Refused(refusal) => {
                let mut detail = format!("前置库 {}：{}", refusal.dbnum, refusal.reason.describe());
                if !refusal.detail.trim().is_empty() {
                    detail.push_str(&format!("：{}", refusal.detail));
                }
                return self.refused(Reason::PrerequisiteBlocked, Some(detail));
            }
            NodeEnqueueOutcome::Placed {
                placement,
                task_id,
                prerequisites,
            } => (placement, task_id, prerequisites),
        };
        let mut settled = match (placement, &queue.queued, &queue.running) {
            (Placement::AlreadyCovered, Some(row), _) => self
                .rebuilding(row.rebuild)
                .already(Action::AlreadyQueued, row.task_id.clone()),
            (Placement::AlreadyCovered, None, Some(running)) => self
                .rebuilding(queue.running_rebuild)
                .already(Action::AlreadyRunning, running.clone()),
            (Placement::AlreadyCovered, None, None) => {
                self.message = "这个库已有批次覆盖到文件最新版本，不再排".to_owned();
                self.action = Action::AlreadyRunning;
                self
            }
            (Placement::New | Placement::Merged, _, _) => {
                if queue.rebuilds(task_id.as_deref()) {
                    self.intent = Some(Intent::Reinitialize);
                }
                let (lead, how) = (self.lack(false), self.how());
                let task = task_id
                    .as_deref()
                    .map(|task_id| format!("，任务 {task_id}"))
                    .unwrap_or_default();
                self.message = if placement == Placement::New {
                    format!("{lead}，已排入库（{how}{task}）")
                } else {
                    format!("{lead}，已并入排着的批次（{how}{task}）")
                };
                self.action = Action::Enqueued;
                self.task_id = task_id;
                self
            }
        };
        if !prerequisites.is_empty() {
            let named: Vec<String> = prerequisites
                .iter()
                .map(|prerequisite| format!("{}（任务 {}）", prerequisite.dbnum, prerequisite.task_id))
                .collect();
            settled
                .message
                .push_str(&format!("；一并带出前置库 {}", named.join("、")));
        }
        settled.prerequisites = prerequisites;
        if queue.paused && settled.action != Action::AlreadyRunning {
            // 打上标记的行放行；探队列时它可能已经出队在跑了。
            settled.released_under_pause = match (&queue.queued, &queue.running) {
                (Some(row), _) => row.tagged,
                (None, Some(running)) => settled.task_id.as_deref() == Some(running.as_str()),
                (None, None) => false,
            };
            settled.message.push_str(if settled.released_under_pause {
                "；队列暂停中，节点带出的这几批照样放行，其余批次仍等恢复"
            } else {
                "；已排队，队列暂停中"
            });
        }
        if let Some(wait) = queue
            .link_wait
            .filter(|_| settled.action != Action::AlreadyRunning)
        {
            settled.message.push_str(&format!("；{wait}"));
        }
        settled
    }
}

/// 队列里这个库此刻的行（队列层保证同一个库至多一行排着、一行在跑）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueFact {
    /// 在跑的那条的任务号。
    pub running: Option<String>,
    /// 在跑的那条是整库重建（`reinitialize`）。
    pub running_rebuild: bool,
    pub queued: Option<QueuedRow>,
    pub paused: bool,
    /// 派发门因库连接关着时在等什么（Spec 043 FR-022）；连着并已落定是 `None`。
    pub link_wait: Option<LinkWait>,
}

impl QueueFact {
    /// 这条任务此刻在队里（排着或在跑），而且是整库重建。
    fn rebuilds(&self, task_id: Option<&str>) -> bool {
        let Some(task_id) = task_id else {
            return false;
        };
        self.queued
            .as_ref()
            .is_some_and(|row| row.rebuild && row.task_id == task_id)
            || (self.running_rebuild && self.running.as_deref() == Some(task_id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedRow {
    pub task_id: String,
    /// 重扫排出来的积压，等这个库真的来一次增量才派发（`DataBatch::held`）。
    pub held: bool,
    /// 带着节点来源标记（队列暂停时照样出队，`BatchScheduler::tag_node_origin`）。
    pub tagged: bool,
    /// 整库重建（`reinitialize`）。并进来的触发不会把它降回普通窗口（`batch_queue::enqueue`）。
    pub rebuild: bool,
}

/// 房间初始化门没过。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRefusal {
    pub reason: Reason,
    pub detail: String,
}

impl GateRefusal {
    /// 房间初始化门的错误码（`room_init_loading` / `room_init_degraded` / `room_init_blocked`）→ 原因。
    /// 认不出的码按「受阻」报，原码写进细节。
    pub fn room_init(code: &str, message: impl Into<String>) -> Self {
        let message = message.into();
        let reason = match code {
            "room_init_loading" => Reason::RoomInitLoading,
            "room_init_degraded" => Reason::RoomInitDegraded,
            "room_init_blocked" => Reason::RoomInitBlocked,
            _ => {
                return Self {
                    reason: Reason::RoomInitBlocked,
                    detail: format!("{code}: {message}"),
                };
            }
        };
        Self {
            reason,
            detail: message,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeFact {
    Admitted,
    /// 带的是挡它的那一道门自己的说法（MDB 没声明 / 监听限定 / 调试限定 / 别的项目），与 `/dbnums` 的排除原因同一句。
    OutOfScope(String),
    /// 范围解不出来（带原因）。不当成「在范围内」。
    Unresolved(String),
}

/// [`preflight`] 要问的事。房间初始化门与执行范围的取法在 HTTP 层，生产实现放在那里；
/// 队列与失败账用 [`live_queue_fact`] / [`live_failure_fact`]。
pub trait Probes {
    fn queue(&self, dbnum: u32) -> QueueFact;
    /// 失败账上这个库的那一页，只读。
    fn failure(&self, dbnum: u32, file_latest_sesno: u32) -> Option<BatchFailurePeek>;
    fn room_gate(&self) -> Result<(), GateRefusal>;
    fn scope(&self, db_type: &str, dbnum: u32) -> impl Future<Output = ScopeFact> + Send;
    fn data_incremental(&self) -> bool;
}

/// 队列快照里这个库的行、暂停姿态与派发门在等的库连接。
pub fn live_queue_fact(dbnum: u32) -> QueueFact {
    let scheduler = crate::data_interface::batch_scheduler::BatchScheduler::global();
    let mut fact = QueueFact {
        paused: scheduler.is_paused(),
        link_wait: scheduler.link_wait(),
        ..QueueFact::default()
    };
    for row in scheduler.snapshot() {
        if row.dbnum != dbnum {
            continue;
        }
        let rebuild = row.intent == BatchIntent::Reinitialize.as_str();
        match row.state {
            "running" => {
                fact.running = Some(row.task_id);
                fact.running_rebuild = rebuild;
            }
            "queued" | "held" => {
                fact.queued = Some(QueuedRow {
                    task_id: row.task_id,
                    held: row.state == "held",
                    tagged: scheduler.node_origin_of(dbnum, false).is_some(),
                    rebuild,
                })
            }
            _ => {}
        }
    }
    fact
}

pub fn live_failure_fact(dbnum: u32, file_latest_sesno: u32) -> Option<BatchFailurePeek> {
    crate::data_interface::batch_worker::peek_batch_failure(
        dbnum,
        i32::try_from(file_latest_sesno).unwrap_or(i32::MAX),
    )
}

/// 一条点查：语句与它带了几个记录号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistenceProbe {
    pub statement: String,
    pub checked: usize,
    pub truncated: bool,
}

/// 选中节点在前、生成根在后，去重保序，最多 [`MAX_CHECKED`] 个，拼成一条按主键的点查。
pub fn existence_probe(selected: RefNo, roots: &[RefNo]) -> Result<ExistenceProbe, String> {
    let mut seen = HashSet::new();
    let distinct: Vec<RefNo> = std::iter::once(selected)
        .chain(roots.iter().copied())
        .filter(|refno| seen.insert((refno.word0, refno.word1)))
        .collect();
    let keys = distinct
        .iter()
        .take(MAX_CHECKED)
        .map(|refno| pe_key(*refno))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ExistenceProbe {
        statement: format!(
            "SELECT VALUE record::id(id) FROM [{}] WHERE record::exists(id);",
            keys.join(",")
        ),
        checked: keys.len(),
        truncated: distinct.len() > MAX_CHECKED,
    })
}

/// `pe:<a>_<b>`，与现有点查同一个拼法（`RefU64::to_pe_key`）。拼出来的键只许是数字，否则不拼进语句。
fn pe_key(refno: RefNo) -> Result<String, String> {
    let key = aios_core::RefU64::from_two_nums(refno.word0, refno.word1).to_pe_key();
    if is_numeric_pe_key(&key) {
        Ok(key)
    } else {
        Err(format!("记录号拼出了不认识的键 {key:?}，不拼进查询"))
    }
}

fn is_numeric_pe_key(key: &str) -> bool {
    let Some((a, b)) = key
        .strip_prefix("pe:")
        .and_then(|id| id.split_once('_'))
    else {
        return false;
    };
    [a, b]
        .iter()
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// 判定（FR-001 – FR-005）。读水位（经镜像）、按主键点查 `pe`，有缺再探整库有没有行；只读。
/// 任何一步读失败或超过 [`EVALUATE_BUDGET`] 都报「没查成」。
pub async fn evaluate(dbnum: u32, selected: RefNo, roots: &[RefNo]) -> Evaluation {
    let probe = match existence_probe(selected, roots) {
        Ok(probe) => probe,
        Err(reason) => return Evaluation::unknown(reason, None),
    };
    let judged = evaluate_on(DbnumState::read(dbnum), &probe, count_existing, || {
        crate::data_interface::manual_update::dbnum_has_any_pe_row(dbnum)
    });
    match tokio::time::timeout(EVALUATE_BUDGET, judged).await {
        Ok(evaluation) => evaluation,
        Err(_) => Evaluation::unknown(
            format!("读水位与点查 {} 秒内没有结果", EVALUATE_BUDGET.as_secs()),
            None,
        ),
    }
}

async fn evaluate_on<S, Q, QF, A, AF>(
    state: S,
    probe: &ExistenceProbe,
    count_existing: Q,
    has_any_row: A,
) -> Evaluation
where
    S: Future<Output = anyhow::Result<Option<DbnumState>>>,
    Q: FnOnce(String) -> QF,
    QF: Future<Output = anyhow::Result<usize>>,
    A: FnOnce() -> AF,
    AF: Future<Output = anyhow::Result<bool>>,
{
    let state = match state.await {
        Ok(state) => state,
        Err(error) => return Evaluation::unknown(format!("读水位失败: {error:#}"), None),
    };
    let applied = state.as_ref().map_or(0, |row| row.applied_sesno);
    if applied <= 0 {
        return Evaluation {
            verdict: Verdict::Missing(MissingReason::NeverIngested),
            applied_sesno: Some(applied),
        };
    }
    let present = match count_existing(probe.statement.clone()).await {
        Ok(present) => present,
        Err(error) => return Evaluation::unknown(format!("{error:#}"), Some(applied)),
    };
    let missing = probe.checked.saturating_sub(present);
    if missing == 0 {
        return Evaluation {
            verdict: Verdict::Present {
                checked: probe.checked,
                truncated: probe.truncated,
            },
            applied_sesno: Some(applied),
        };
    }
    let has_any = match has_any_row().await {
        Ok(has_any) => has_any,
        Err(error) => return Evaluation::unknown(format!("{error:#}"), Some(applied)),
    };
    let empty_baseline = state
        .as_ref()
        .and_then(|row| row.confirmed_empty_baseline_sesno);
    let verdict =
        if crate::data_interface::manual_update::has_data_backing(applied, has_any, empty_baseline) {
            Verdict::Missing(MissingReason::NodeRowsMissing {
                checked: probe.checked,
                missing,
                truncated: probe.truncated,
            })
        } else {
            Verdict::Missing(MissingReason::NeverIngested)
        };
    Evaluation {
        verdict,
        applied_sesno: Some(applied),
    }
}

async fn count_existing(statement: String) -> anyhow::Result<usize> {
    let mut response = aios_core::SUL_DB
        .query(statement)
        .await
        .map_err(|error| anyhow::anyhow!("点查 pe 失败: {error}"))?
        .check()
        .map_err(|error| anyhow::anyhow!("点查 pe 语句失败: {error}"))?;
    let rows: Vec<serde_json::Value> = response
        .take(0)
        .map_err(|error| anyhow::anyhow!("解析点查 pe 的结果失败: {error}"))?;
    Ok(rows.len())
}

/// 入队之前的只读检查（plan 第 3 节第 2 – 7 步）。失败账每次都窥一眼（带出「上次入库失败」，FR-034），
/// 其余按顺序问，有结论就停。走到底是 `would_enqueue`。
pub(crate) async fn preflight<P: Probes>(
    target: &Target,
    evaluation: Evaluation,
    probes: &P,
) -> LibraryReceipt {
    let failure = probes.failure(target.dbnum, target.file_latest_sesno);
    let mut receipt = LibraryReceipt::judged(target, &evaluation);
    receipt.last_failure = failure.as_ref().map(LastFailure::from);
    let (intent, checked, missing) = match evaluation.verdict {
        Verdict::Present { .. } | Verdict::Unknown { .. } => return receipt,
        Verdict::Missing(MissingReason::NeverIngested) => (Intent::FirstImport, 0, 0),
        Verdict::Missing(MissingReason::NodeRowsMissing {
            checked, missing, ..
        }) => (Intent::Incremental, checked, missing),
    };
    receipt.intent = Some(intent);

    let queue = probes.queue(target.dbnum);
    if let Some(task_id) = queue.running {
        return receipt
            .rebuilding(queue.running_rebuild)
            .already(Action::AlreadyRunning, task_id);
    }
    // 排着且带标记、或没标记但队列没暂停也没挂起：它自己会走到。没标记、又被暂停或挂起挡着的，并入并打标记。
    let (merge_into, merge_rebuild) = match queue.queued {
        Some(row) if row.tagged || (!row.held && !queue.paused) => {
            let mut receipt = receipt
                .rebuilding(row.rebuild)
                .already(Action::AlreadyQueued, row.task_id);
            receipt.released_under_pause = queue.paused && row.tagged;
            return receipt;
        }
        Some(row) => (Some(row.task_id), row.rebuild),
        None => (None, false),
    };
    if let Some(failure) = failure.filter(|failure| failure.parked) {
        return receipt.refused(Reason::ParkedAfterFailures, Some(failure.last_reason));
    }
    let applied = evaluation.applied_sesno.unwrap_or_default();
    if intent == Intent::Incremental && i64::from(target.file_latest_sesno) <= i64::from(applied) {
        return receipt.refused(
            Reason::UpToDateRowsMissing,
            Some(format!("数据版本 {applied}，查了 {checked} 个、缺 {missing} 个")),
        );
    }
    if let Err(refusal) = probes.room_gate() {
        return receipt.refused(refusal.reason, Some(refusal.detail));
    }
    match probes.scope(&target.db_type, target.dbnum).await {
        ScopeFact::Admitted => {}
        ScopeFact::OutOfScope(detail) => return receipt.refused(Reason::OutOfScope, Some(detail)),
        ScopeFact::Unresolved(error) => {
            return receipt.refused(Reason::ScopeUnresolved, Some(error));
        }
    }
    if !probes.data_incremental() {
        return receipt.refused(Reason::DataIncrementalOff, None);
    }
    receipt.rebuilding(merge_rebuild).would_enqueue(merge_into)
}

/// 生成预检的「数据」一块（FR-030）。开关关、本形态不入库时什么都不查；查询失败报「没查成」，
/// 不让预检本身失败。
pub(crate) async fn precheck_block<P: Probes>(target: &Target, probes: &P) -> DataIngestBlock {
    let (enabled, library) = checked(target, probes).await;
    remember(target, "precheck", &library);
    DataIngestBlock {
        enabled,
        libraries: vec![library],
    }
}

/// 新接口（`POST /api/v1/node/data-ingest`）的「数据」一块（FR-020）：与生成预检同一份判定、同一串只读检查，
/// 走到 `would_enqueue` 才调 `enqueue` 扫描入队；其余结论原样带回，不入队（FR-033）。
pub(crate) async fn ingest_block<P, E, F>(target: &Target, probes: &P, enqueue: E) -> DataIngestBlock
where
    P: Probes,
    E: FnOnce(u32) -> F,
    F: Future<Output = NodeEnqueueOutcome>,
{
    let (enabled, library) = checked(target, probes).await;
    let library = place(target, library, probes, enqueue).await;
    remember(target, "ingest", &library);
    DataIngestBlock {
        enabled,
        libraries: vec![library],
    }
}

async fn checked<P: Probes>(target: &Target, probes: &P) -> (bool, LibraryReceipt) {
    let enabled = crate::options::node_generate_data_ingest();
    let library = if !enabled {
        LibraryReceipt::disabled(target)
    } else if crate::options::data_face().is_read_through() {
        LibraryReceipt::not_applicable(target)
    } else {
        let evaluation = evaluate(target.dbnum, target.selected, &target.roots).await;
        if let Verdict::Unknown { reason } = &evaluation.verdict {
            log::warn!(
                "[node-generate-ingest] dbnum={} 没查成有没有数据: {reason}",
                target.dbnum
            );
        }
        preflight(target, evaluation, probes).await
    };
    (enabled, library)
}

/// 只读检查走到 `would_enqueue` 才入队；入队之后再看一眼这个库的队列行（暂停、被哪条覆盖）。
async fn place<P, E, F>(target: &Target, library: LibraryReceipt, probes: &P, enqueue: E) -> LibraryReceipt
where
    P: Probes,
    E: FnOnce(u32) -> F,
    F: Future<Output = NodeEnqueueOutcome>,
{
    if library.action != Action::WouldEnqueue {
        return library;
    }
    let outcome = enqueue(target.dbnum).await;
    library.settle(outcome, probes.queue(target.dbnum))
}

/// 节点来源入队时，一个库为什么没排（新接口；人工执行不记）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRefusal {
    pub dbnum: u32,
    pub reason: Reason,
    pub detail: String,
    /// 停自动重跑时失败账上的那一页。
    pub failure: Option<BatchFailurePeek>,
}

/// 节点来源扫描入队时逐库记下的「没排」（FR-031 – FR-033）。目标库是这次点名的库，其余都是按子集规则
/// 一起带出的前置库（元数据、元件库）。
#[derive(Debug)]
pub(crate) struct NodeEnqueueLedger {
    target: u32,
    refusals: Vec<LibraryRefusal>,
    origin: Option<NodeOrigin>,
}

impl NodeEnqueueLedger {
    pub(crate) fn new(target: u32) -> Self {
        Self {
            target,
            refusals: Vec::new(),
            origin: None,
        }
    }

    /// 哪个节点、什么时候要的：排上之后打在目标库的行上（[`Self::origin_for`]）。
    pub(crate) fn with_origin(mut self, origin: NodeOrigin) -> Self {
        self.origin = Some(origin);
        self
    }

    pub(crate) fn target(&self) -> u32 {
        self.target
    }

    /// 排上之后要打在目标库行上的标记：记下这次一并带出的前置库批次（新排或并入的，空任务号不记）。
    pub(crate) fn origin_for(&self, receipt: &ManualEnqueueReceipt) -> Option<NodeOrigin> {
        let origin = self.origin.clone()?;
        let prerequisites = receipt
            .enqueued
            .iter()
            .chain(&receipt.merged)
            .filter(|info| info.dbnum != self.target && !info.task_id.is_empty())
            .map(|info| (info.dbnum, info.task_id.clone()))
            .collect();
        Some(NodeOrigin {
            prerequisites,
            ..origin
        })
    }

    /// 这个库排不了。目标库就是它自己的原因；前置库排不了，整次一行都不排。
    pub(crate) fn refuse(&mut self, dbnum: u32, reason: Reason, detail: impl Into<String>) {
        self.refusals.push(LibraryRefusal {
            dbnum,
            reason,
            detail: detail.into(),
            failure: None,
        });
    }

    /// 只对目标库算「没排」的跳过：已是最新、配置为仅记录并跳过。前置库这样不挡，人工执行也照样排其余的库。
    pub(crate) fn skip(&mut self, dbnum: u32, reason: Reason, detail: impl Into<String>) {
        if dbnum == self.target {
            self.refuse(dbnum, reason, detail);
        }
    }

    /// 失败账上已停自动重跑：不清账、不重试（FR-034），原因用失败账上的最后一次。
    pub(crate) fn refuse_parked(&mut self, dbnum: u32, failure: BatchFailurePeek) {
        self.refusals.push(LibraryRefusal {
            dbnum,
            reason: Reason::ParkedAfterFailures,
            detail: failure.last_reason.clone(),
            failure: Some(failure),
        });
    }

    /// 全排或不排：记过一条「没排」、或这次没收集到目标库的行，就一行都不排、也不开新的一轮。
    pub(crate) fn enqueues_nothing(&self, collected: impl IntoIterator<Item = u32>) -> bool {
        !self.refusals.is_empty() || !collected.into_iter().any(|dbnum| dbnum == self.target)
    }

    /// 扫描入队之后的结论：先报目标库自己的原因，再报前置库的；都没有时看目标库落在哪。
    /// 既没记原因、回执里又找不到目标库，按「没有可排的批次」报，不当成排上了。
    pub(crate) fn into_outcome(self, receipt: &ManualEnqueueReceipt) -> NodeEnqueueOutcome {
        let target = self.target;
        let mut refusals = self.refusals;
        if let Some(at) = refusals.iter().position(|refusal| refusal.dbnum == target) {
            return NodeEnqueueOutcome::Refused(refusals.swap_remove(at));
        }
        if let Some(first) = refusals.into_iter().next() {
            return NodeEnqueueOutcome::Refused(first);
        }
        let task_of =
            |info: &EnqueuedBatchInfo| Some(info.task_id.clone()).filter(|task_id| !task_id.is_empty());
        let (placement, task_id) =
            if let Some(info) = receipt.enqueued.iter().find(|info| info.dbnum == target) {
                (Placement::New, task_of(info))
            } else if let Some(info) = receipt.merged.iter().find(|info| info.dbnum == target) {
                (Placement::Merged, task_of(info))
            } else if receipt.already_covered.contains(&target) {
                (Placement::AlreadyCovered, None)
            } else {
                return NodeEnqueueOutcome::Refused(LibraryRefusal {
                    dbnum: target,
                    reason: Reason::NoCandidateFile,
                    detail: receipt.warnings.last().cloned().unwrap_or_default(),
                    failure: None,
                });
            };
        let prerequisites = receipt
            .enqueued
            .iter()
            .chain(&receipt.merged)
            .filter(|info| info.dbnum != target)
            .map(|info| Prerequisite {
                dbnum: info.dbnum,
                task_id: info.task_id.clone(),
            })
            .collect();
        NodeEnqueueOutcome::Placed {
            placement,
            task_id,
            prerequisites,
        }
    }
}

/// 节点来源扫描入队的结果，新接口把它翻成回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeEnqueueOutcome {
    Refused(LibraryRefusal),
    Placed {
        placement: Placement,
        task_id: Option<String>,
        prerequisites: Vec<Prerequisite>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// 新排的一行（含排在运行行之后的）。
    New,
    /// 并进了已排着的行（挂起或暂停中的积压）。
    Merged,
    /// 区间已被在跑 / 排着的批次覆盖，没有新行。
    AlreadyCovered,
}

/// `/health` 留几次判定。
const RECENT_JUDGEMENTS: usize = 8;

/// 一次判定（生成预检或新接口），给 `/health.node_generate_ingest.recent`。只在进程内。
#[derive(Debug, Clone, Serialize)]
struct RecentJudgement {
    dbnum: u32,
    refno: String,
    at: String,
    /// `precheck`（生成预检）/ `ingest`（新接口）。
    via: &'static str,
    verdict: VerdictKind,
    action: Action,
    reason: Option<Reason>,
    task_id: Option<String>,
}

fn recent_judgements() -> &'static Mutex<VecDeque<RecentJudgement>> {
    static RECENT: OnceLock<Mutex<VecDeque<RecentJudgement>>> = OnceLock::new();
    RECENT.get_or_init(|| Mutex::new(VecDeque::with_capacity(RECENT_JUDGEMENTS)))
}

/// 记下一次判定；开关关、本形态不入库时没判，不记。
fn remember(target: &Target, via: &'static str, library: &LibraryReceipt) {
    if matches!(library.verdict, VerdictKind::Disabled | VerdictKind::NotApplicable) {
        return;
    }
    let judgement = RecentJudgement {
        dbnum: library.dbnum,
        refno: format!("{}/{}", target.selected.word0, target.selected.word1),
        at: chrono::Local::now().to_rfc3339(),
        via,
        verdict: library.verdict,
        action: library.action,
        reason: library.reason,
        task_id: library.task_id.clone(),
    };
    push_recent(
        &mut recent_judgements()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        judgement,
    );
}

fn push_recent(recent: &mut VecDeque<RecentJudgement>, judgement: RecentJudgement) {
    while recent.len() >= RECENT_JUDGEMENTS {
        recent.pop_front();
    }
    recent.push_back(judgement);
}

/// 此刻带着节点来源标记的库，每库一条（spec 041 T406，D3 的口径）：队列快照与 `/health` 的同名块共用。
///
/// `state`：`running`（在跑）/ `waiting_prerequisites`（被阶段闸挡着，或带出的系统库还没跑完）/ `queued`。
/// `prerequisites` 按带出时记下的系统库任务号逐个查任务行：成了（含 `partial`）算 `done`，败了算 `failed`，
/// 在跑的报 `running_dbnum`；任务行已经不在的按做完算——登记表只挤掉收了尾的行。
fn active_libraries(
    rows: &[crate::data_interface::batch_scheduler::QueueRow],
    origin_of: impl Fn(&crate::data_interface::batch_scheduler::QueueRow) -> Option<NodeOrigin>,
    registry: &crate::data_interface::task_registry::TaskRegistry,
) -> Vec<serde_json::Value> {
    use crate::data_interface::task_registry::TaskState;

    rows.iter()
        .filter_map(|row| {
            let running = row.state == "running";
            let origin = origin_of(row)?;
            let (mut done, mut failed, mut running_dbnum) = (0usize, 0usize, None);
            for (dbnum, task_id) in &origin.prerequisites {
                match registry.get(task_id).map(|entry| entry.state) {
                    None | Some(TaskState::Succeeded | TaskState::Partial) => done += 1,
                    Some(TaskState::Failed) => failed += 1,
                    Some(TaskState::Running) => {
                        running_dbnum.get_or_insert(*dbnum);
                    }
                    Some(TaskState::Queued | TaskState::Yielded) => {}
                }
            }
            let pending = origin.prerequisites.len() - done - failed;
            let state = if running {
                "running"
            } else if row.blocked_by_phase.is_some() || pending > 0 {
                "waiting_prerequisites"
            } else {
                "queued"
            };
            Some(serde_json::json!({
                "dbnum": row.dbnum,
                "task_id": row.task_id,
                "origin_refno": origin.refno,
                "requested_at": origin.requested_at,
                "state": state,
                "prerequisites": {
                    "total": origin.prerequisites.len(),
                    "done": done,
                    "failed": failed,
                    "running_dbnum": running_dbnum,
                },
            }))
        })
        .collect()
}

/// `GET /api/v1/queue` 里的 `node_generate_ingest` 块（spec 041 T406）：只有 `active`，与 `/health` 同名块同一个构造函数。
pub fn queue_block() -> serde_json::Value {
    use crate::data_interface::batch_scheduler::BatchScheduler;
    use crate::data_interface::task_registry::TaskRegistry;

    let scheduler = BatchScheduler::global();
    let origin_of = |row: &crate::data_interface::batch_scheduler::QueueRow| {
        scheduler.node_origin_of(row.dbnum, row.state == "running")
    };
    serde_json::json!({
        "active": active_libraries(&scheduler.snapshot(), origin_of, TaskRegistry::global()),
    })
}

/// `/health.node_generate_ingest`（FR-033）：开关、本形态适不适用、此刻带着节点标记在跑 / 在等的库（被哪个阶段、
/// 哪些前置库批次挡着）、队列暂停而有放行的批次在跑时写明（US2 场景 5）、最近几次判定与它们任务的当前状态。
/// 只读进程内的队列、阶段协调器与任务登记表，不碰库。
pub fn health_block() -> serde_json::Value {
    use crate::data_interface::batch_scheduler::BatchScheduler;
    use crate::data_interface::initialization_phase::InitializationCoordinator;
    use crate::data_interface::task_registry::TaskRegistry;

    let scheduler = BatchScheduler::global();
    let registry = TaskRegistry::global();
    let paused = scheduler.is_paused();
    let rows = scheduler.snapshot();
    let task_state = |task_id: &str| registry.get(task_id).map(|entry| entry.state.as_str());
    let released: Vec<serde_json::Value> = rows
        .iter()
        .filter_map(|row| {
            let origin = scheduler.node_origin_of(row.dbnum, row.state == "running")?;
            let waiting_on: Vec<serde_json::Value> = origin
                .prerequisites
                .iter()
                .filter_map(|(dbnum, task_id)| {
                    let queued = rows.iter().find(|other| &other.task_id == task_id)?;
                    Some(serde_json::json!({
                        "dbnum": dbnum,
                        "task_id": task_id,
                        "state": queued.state,
                    }))
                })
                .collect();
            Some(serde_json::json!({
                "dbnum": row.dbnum,
                "task_id": row.task_id,
                "state": row.state,
                "phase": row.phase,
                "refno": origin.refno,
                "requested_at": origin.requested_at,
                "blocked_by_phase": row.blocked_by_phase,
                "waiting_on": waiting_on,
            }))
        })
        .collect();
    let blockers = if released.is_empty() {
        Vec::new()
    } else {
        InitializationCoordinator::global().snapshot().blockers
    };
    let running_under_pause = paused && released.iter().any(|row| row["state"] == "running");
    let recent: Vec<serde_json::Value> = recent_judgements()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .rev()
        .map(|judgement| {
            let mut entry = serde_json::to_value(judgement).unwrap_or_default();
            entry["task_state"] = serde_json::json!(
                judgement.task_id.as_deref().and_then(|task_id| task_state(task_id))
            );
            entry
        })
        .collect();
    serde_json::json!({
        "enabled": crate::options::node_generate_data_ingest(),
        "applicable": !crate::options::data_face().is_read_through(),
        "queue_paused": paused,
        "released": released,
        "active": active_libraries(
            &rows,
            |row| scheduler.node_origin_of(row.dbnum, row.state == "running"),
            registry,
        ),
        "blockers": blockers,
        "running_under_pause": running_under_pause,
        "note": running_under_pause
            .then_some("队列暂停中：节点带出的批次照样在跑，其余批次等恢复"),
        "recent": recent,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::data_interface::batch_worker::ParkCause;

    const DBNUM: u32 = 7997;

    fn refno(id: u32) -> RefNo {
        RefNo::new(17496, id)
    }

    fn target(file_latest_sesno: u32) -> Target {
        Target {
            dbnum: DBNUM,
            db_type: "DESI".to_owned(),
            selected: refno(1),
            roots: vec![refno(2), refno(3)],
            file_latest_sesno,
        }
    }

    fn state(applied_sesno: i32, confirmed_empty_baseline_sesno: Option<i32>) -> DbnumState {
        DbnumState {
            dbnum: DBNUM,
            applied_sesno,
            confirmed_empty_baseline_sesno,
            ..DbnumState::default()
        }
    }

    fn evaluation(verdict: Verdict, applied_sesno: i32) -> Evaluation {
        Evaluation {
            verdict,
            applied_sesno: Some(applied_sesno),
        }
    }

    fn rows_missing(checked: usize, missing: usize) -> Verdict {
        Verdict::Missing(MissingReason::NodeRowsMissing {
            checked,
            missing,
            truncated: false,
        })
    }

    fn failure(parked: bool) -> BatchFailurePeek {
        BatchFailurePeek {
            parked,
            streak: 1,
            park_after: crate::data_interface::batch_worker::DATA_BATCH_PARK_AFTER,
            cause: ParkCause::DataBatch,
            end_sesno: 92,
            last_reason: "写入通道断开".to_owned(),
            last_at: "2026-11-19T10:00:00+08:00".to_owned(),
        }
    }

    #[derive(Default)]
    struct FakeProbes {
        queue: QueueFact,
        failure: Option<BatchFailurePeek>,
        room: Option<GateRefusal>,
        scope: Option<ScopeFact>,
        data_incremental_off: bool,
        calls: Mutex<Vec<&'static str>>,
    }

    impl FakeProbes {
        fn note(&self, call: &'static str) {
            self.calls.lock().unwrap().push(call);
        }

        fn calls(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Probes for FakeProbes {
        fn queue(&self, _dbnum: u32) -> QueueFact {
            self.note("queue");
            self.queue.clone()
        }

        fn failure(&self, _dbnum: u32, _file_latest_sesno: u32) -> Option<BatchFailurePeek> {
            self.note("failure");
            self.failure.clone()
        }

        fn room_gate(&self) -> Result<(), GateRefusal> {
            self.note("room_gate");
            self.room.clone().map_or(Ok(()), Err)
        }

        async fn scope(&self, _db_type: &str, _dbnum: u32) -> ScopeFact {
            self.note("scope");
            self.scope.clone().unwrap_or(ScopeFact::Admitted)
        }

        fn data_incremental(&self) -> bool {
            self.note("data_incremental");
            !self.data_incremental_off
        }
    }

    const ALL_GATES: [&str; 5] = ["failure", "queue", "room_gate", "scope", "data_incremental"];

    #[test]
    fn the_probe_dedupes_keeps_order_and_spells_numeric_keys() {
        let probe = existence_probe(refno(1), &[refno(1), refno(2), refno(2), refno(3)]).unwrap();
        assert_eq!(
            probe.statement,
            "SELECT VALUE record::id(id) FROM [pe:17496_1,pe:17496_2,pe:17496_3] WHERE record::exists(id);"
        );
        assert_eq!((probe.checked, probe.truncated), (3, false));

        let many: Vec<RefNo> = (1..=MAX_CHECKED as u32 + 500).map(refno).collect();
        let capped = existence_probe(refno(1), &many).unwrap();
        assert_eq!(capped.checked, MAX_CHECKED);
        assert!(capped.truncated, "超出上限的不查，并标已截断");
        assert_eq!(capped.statement.matches("pe:").count(), MAX_CHECKED);

        let exact: Vec<RefNo> = (2..=MAX_CHECKED as u32).map(refno).collect();
        assert!(!existence_probe(refno(1), &exact).unwrap().truncated, "刚好上限不算截断");
    }

    #[test]
    fn only_numeric_record_keys_reach_the_statement() {
        assert!(is_numeric_pe_key("pe:17496_1"));
        for rejected in [
            "pe:17496_1;DELETE pe",
            "pe:a_1",
            "pe:17496",
            "pe:_1",
            "pe:17496_",
            "pe:1_2_3",
            "pe_v:1_2",
            "pe:⟨17496_1⟩",
        ] {
            assert!(!is_numeric_pe_key(rejected), "{rejected} 不许拼进查询");
        }
    }

    async fn judge(
        state: anyhow::Result<Option<DbnumState>>,
        present: anyhow::Result<usize>,
        any_row: anyhow::Result<bool>,
    ) -> (Evaluation, usize, usize) {
        let probe = existence_probe(refno(1), &[refno(2), refno(3)]).unwrap();
        let point_queries = AtomicUsize::new(0);
        let any_row_queries = AtomicUsize::new(0);
        let evaluation = evaluate_on(
            async { state },
            &probe,
            |statement: String| {
                assert!(statement.contains("record::exists(id)"));
                point_queries.fetch_add(1, Ordering::SeqCst);
                async { present }
            },
            || {
                any_row_queries.fetch_add(1, Ordering::SeqCst);
                async { any_row }
            },
        )
        .await;
        (
            evaluation,
            point_queries.load(Ordering::SeqCst),
            any_row_queries.load(Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn the_judgement_covers_every_branch() {
        let (failed, point, _) = judge(Err(anyhow::anyhow!("镜像读不到")), Ok(0), Ok(true)).await;
        assert!(matches!(failed.verdict, Verdict::Unknown { ref reason } if reason.contains("镜像读不到")));
        assert_eq!((failed.applied_sesno, point), (None, 0), "水位没读成就不点查");

        for never in [Ok(None), Ok(Some(state(0, None)))] {
            let (verdict, point, _) = judge(never, Ok(0), Ok(true)).await;
            assert_eq!(verdict, evaluation(Verdict::Missing(MissingReason::NeverIngested), 0));
            assert_eq!(point, 0, "没有数据版本不查 pe");
        }

        let (present, _, any_row) = judge(Ok(Some(state(88, None))), Ok(3), Ok(true)).await;
        assert_eq!(
            present,
            evaluation(
                Verdict::Present {
                    checked: 3,
                    truncated: false
                },
                88
            )
        );
        assert_eq!(any_row, 0, "行都在就不探整库");

        let (point_failed, _, _) = judge(Ok(Some(state(88, None))), Err(anyhow::anyhow!("连不上")), Ok(true)).await;
        assert!(matches!(point_failed.verdict, Verdict::Unknown { .. }));
        assert_eq!(point_failed.applied_sesno, Some(88));

        let (rows, _, _) = judge(Ok(Some(state(88, None))), Ok(1), Ok(true)).await;
        assert_eq!(rows, evaluation(rows_missing(3, 2), 88));

        let (empty_library, _, _) = judge(Ok(Some(state(88, None))), Ok(0), Ok(false)).await;
        assert_eq!(
            empty_library,
            evaluation(Verdict::Missing(MissingReason::NeverIngested), 88),
            "水位在、整库没行：按从没入库处理"
        );

        let (confirmed_empty, _, _) = judge(Ok(Some(state(88, Some(88)))), Ok(0), Ok(false)).await;
        assert_eq!(
            confirmed_empty,
            evaluation(rows_missing(3, 3), 88),
            "确认过的空基线是有数据支撑的，缺行按增量"
        );

        let (probe_failed, _, _) = judge(Ok(Some(state(88, None))), Ok(0), Err(anyhow::anyhow!("探不到"))).await;
        assert!(matches!(probe_failed.verdict, Verdict::Unknown { .. }));
    }

    #[tokio::test]
    async fn present_or_unknown_stop_after_the_failure_peek() {
        let probes = FakeProbes {
            failure: Some(failure(false)),
            ..FakeProbes::default()
        };
        let present = preflight(
            &target(95),
            evaluation(
                Verdict::Present {
                    checked: 3,
                    truncated: false,
                },
                92,
            ),
            &probes,
        )
        .await;
        assert_eq!(present.verdict, VerdictKind::Present);
        assert_eq!(present.action, Action::NoAction);
        assert!(present.message.contains("版本落后"), "{}", present.message);
        assert_eq!(present.last_failure.as_ref().map(|failure| failure.parked), Some(false));
        assert_eq!(probes.calls(), ["failure"]);

        let probes = FakeProbes::default();
        let unknown = preflight(
            &target(95),
            Evaluation::unknown("连不上".to_owned(), None),
            &probes,
        )
        .await;
        assert_eq!((unknown.verdict, unknown.action), (VerdictKind::Unknown, Action::NoAction));
        assert!(unknown.message.contains("没查成"));
        assert_eq!(unknown.applied_sesno, None);
        assert_eq!(probes.calls(), ["failure"]);
    }

    #[tokio::test]
    async fn a_library_already_running_or_queued_is_not_asked_about() {
        let never = || evaluation(Verdict::Missing(MissingReason::NeverIngested), 0);

        let probes = FakeProbes {
            queue: QueueFact {
                running: Some("db-run".to_owned()),
                running_rebuild: false,
                queued: Some(QueuedRow {
                    task_id: "db-next".to_owned(),
                    held: false,
                    tagged: false,
                    rebuild: false,
                }),
                paused: false,
                link_wait: None,
            },
            ..FakeProbes::default()
        };
        let running = preflight(&target(92), never(), &probes).await;
        assert_eq!(running.action, Action::AlreadyRunning);
        assert_eq!(running.task_id.as_deref(), Some("db-run"));
        assert_eq!(running.intent, Some(Intent::FirstImport));
        assert_eq!(probes.calls(), ["failure", "queue"]);

        let probes = FakeProbes {
            queue: QueueFact {
                queued: Some(QueuedRow {
                    task_id: "db-next".to_owned(),
                    held: false,
                    tagged: false,
                    rebuild: false,
                }),
                ..QueueFact::default()
            },
            ..FakeProbes::default()
        };
        let queued = preflight(&target(92), never(), &probes).await;
        assert_eq!(queued.action, Action::AlreadyQueued);
        assert_eq!(queued.task_id.as_deref(), Some("db-next"));
        assert_eq!(probes.calls(), ["failure", "queue"]);

        for (held, paused) in [(true, false), (false, true)] {
            let probes = FakeProbes {
                queue: QueueFact {
                    running: None,
                    running_rebuild: false,
                    queued: Some(QueuedRow {
                        task_id: "db-held".to_owned(),
                        held,
                        tagged: false,
                        rebuild: false,
                    }),
                    paused,
                    link_wait: None,
                },
                ..FakeProbes::default()
            };
            let merged = preflight(&target(92), never(), &probes).await;
            assert_eq!(merged.action, Action::WouldEnqueue, "挂起或暂停中的行会被并入、放行");
            assert_eq!(merged.task_id.as_deref(), Some("db-held"));
            assert!(merged.message.contains("db-held"));
            assert_eq!(probes.calls(), ALL_GATES);
        }
    }

    #[tokio::test]
    async fn every_refusal_is_named_and_stops_the_chain() {
        let never = || evaluation(Verdict::Missing(MissingReason::NeverIngested), 0);

        let probes = FakeProbes {
            failure: Some(failure(true)),
            ..FakeProbes::default()
        };
        let parked = preflight(&target(92), never(), &probes).await;
        assert_eq!(parked.action, Action::NotEnqueued);
        assert_eq!(parked.reason, Some(Reason::ParkedAfterFailures));
        assert!(parked.message.contains("写入通道断开"));
        assert_eq!(parked.last_failure.as_ref().map(|failure| failure.cause), Some("data_batch"));
        assert_eq!(probes.calls(), ["failure", "queue"]);

        let probes = FakeProbes::default();
        let up_to_date = preflight(&target(92), evaluation(rows_missing(3, 1), 92), &probes).await;
        assert_eq!(up_to_date.reason, Some(Reason::UpToDateRowsMissing));
        assert_eq!(up_to_date.intent, Some(Intent::Incremental));
        assert!(up_to_date.message.contains("缺 1 个"), "{}", up_to_date.message);
        assert_eq!(probes.calls(), ["failure", "queue"]);

        let probes = FakeProbes {
            room: Some(GateRefusal::room_init("room_init_loading", "阶段：panels")),
            ..FakeProbes::default()
        };
        let room = preflight(&target(92), never(), &probes).await;
        assert_eq!(room.reason, Some(Reason::RoomInitLoading));
        assert!(room.message.ends_with("：阶段：panels"), "{}", room.message);
        assert_eq!(probes.calls(), ["failure", "queue", "room_gate"]);

        let watched_out = "本进程按 watch_dbnums [7331] 限定监听范围（来自配置），跳过数据库 7997";
        for (scope, reason, detail) in [
            (ScopeFact::OutOfScope(watched_out.to_owned()), Reason::OutOfScope, watched_out),
            (ScopeFact::Unresolved("MDB 没填".to_owned()), Reason::ScopeUnresolved, "MDB 没填"),
        ] {
            let probes = FakeProbes {
                scope: Some(scope),
                ..FakeProbes::default()
            };
            let refused = preflight(&target(92), never(), &probes).await;
            assert_eq!(refused.reason, Some(reason));
            assert!(refused.message.ends_with(&format!("：{detail}")), "{}", refused.message);
            assert_eq!(probes.calls(), ["failure", "queue", "room_gate", "scope"]);
        }

        let probes = FakeProbes {
            data_incremental_off: true,
            ..FakeProbes::default()
        };
        let off = preflight(&target(92), never(), &probes).await;
        assert_eq!(off.reason, Some(Reason::DataIncrementalOff));
        assert_eq!(probes.calls(), ALL_GATES);
    }

    #[tokio::test]
    async fn a_missing_library_that_passes_every_check_would_be_enqueued() {
        let probes = FakeProbes::default();
        let first = preflight(
            &target(92),
            evaluation(Verdict::Missing(MissingReason::NeverIngested), 0),
            &probes,
        )
        .await;
        assert_eq!(first.verdict, VerdictKind::Missing);
        assert_eq!(first.missing_reason, Some(MissingKind::NeverIngested));
        assert_eq!(first.action, Action::WouldEnqueue);
        assert_eq!(first.intent, Some(Intent::FirstImport));
        assert_eq!((first.task_id, first.reason, first.last_failure), (None, None, None));
        assert!(first.message.contains("首次导入"));
        assert_eq!(probes.calls(), ALL_GATES);

        let incremental = preflight(
            &target(95),
            evaluation(rows_missing(3, 1), 92),
            &FakeProbes::default(),
        )
        .await;
        assert_eq!(incremental.action, Action::WouldEnqueue);
        assert_eq!(incremental.intent, Some(Intent::Incremental));
        assert_eq!((incremental.checked, incremental.missing), (3, 1));
        assert_eq!((incremental.applied_sesno, incremental.file_latest_sesno), (Some(92), 95));
        assert!(incremental.message.contains("增量到文件最新版本 95"), "{}", incremental.message);
    }

    #[tokio::test]
    async fn a_disabled_switch_asks_nothing() {
        let _off = crate::options::NodeGenerateDataIngestOverride::set(false);
        let probes = FakeProbes::default();
        let block = precheck_block(&target(92), &probes).await;
        assert!(!block.enabled);
        assert_eq!(block.libraries.len(), 1);
        assert_eq!(block.libraries[0].verdict, VerdictKind::Disabled);
        assert_eq!(block.libraries[0].action, Action::NoAction);

        let calls = AtomicUsize::new(0);
        let ingest = ingest_block(
            &target(92),
            &probes,
            fake_enqueue(&calls, placed(Placement::New, "db-new", &[])),
        )
        .await;
        assert_eq!(ingest.libraries[0].verdict, VerdictKind::Disabled);
        assert_eq!(calls.load(Ordering::SeqCst), 0, "开关关着不入队");
        assert!(probes.calls().is_empty(), "开关关着什么都不查");
    }

    fn batch(dbnum: u32, task_id: &str) -> EnqueuedBatchInfo {
        EnqueuedBatchInfo {
            task_id: task_id.to_owned(),
            dbnum,
            db_type: "DESI".to_owned(),
            phase: "design",
            epoch_id: 7,
            intent: "apply_window",
            reinit_trigger: None,
            model_start_sesno: None,
            position: 1,
            start_sesno: 1,
            end_sesno: 92,
        }
    }

    fn placed(placement: Placement, task_id: &str, prerequisites: &[(u32, &str)]) -> NodeEnqueueOutcome {
        NodeEnqueueOutcome::Placed {
            placement,
            task_id: Some(task_id.to_owned()),
            prerequisites: prerequisites
                .iter()
                .map(|&(dbnum, task_id)| Prerequisite {
                    dbnum,
                    task_id: task_id.to_owned(),
                })
                .collect(),
        }
    }

    fn covered() -> NodeEnqueueOutcome {
        NodeEnqueueOutcome::Placed {
            placement: Placement::AlreadyCovered,
            task_id: None,
            prerequisites: Vec::new(),
        }
    }

    /// 假入队：记下被调了几次，交回事先给定的结果。
    fn fake_enqueue(
        calls: &AtomicUsize,
        outcome: NodeEnqueueOutcome,
    ) -> impl FnOnce(u32) -> std::future::Ready<NodeEnqueueOutcome> + '_ {
        move |dbnum| {
            assert_eq!(dbnum, DBNUM, "只点名节点所在的库");
            calls.fetch_add(1, Ordering::SeqCst);
            std::future::ready(outcome)
        }
    }

    #[test]
    fn the_ledger_enqueues_all_or_nothing() {
        let mut ledger = NodeEnqueueLedger::new(DBNUM);
        assert!(!ledger.enqueues_nothing([8191, DBNUM]), "目标库收集到了、谁都没拦：排");
        assert!(ledger.enqueues_nothing([8191]), "没收集到目标库：一行都不排");

        ledger.skip(8191, Reason::UpToDateRowsMissing, "数据版本 5");
        ledger.skip(8192, Reason::DuplicateFiles, "两个文件，配置为仅记录并跳过");
        assert!(!ledger.enqueues_nothing([DBNUM]), "前置库已是最新、按配置跳过，都不挡");

        ledger.refuse(8191, Reason::FileRolledBack, "文件最新会话 3 < 库内数据版本 5");
        assert!(ledger.enqueues_nothing([8192, DBNUM]), "前置库回退：一行都不排");

        let mut ledger = NodeEnqueueLedger::new(DBNUM);
        ledger.skip(DBNUM, Reason::UpToDateRowsMissing, "数据版本 92");
        assert!(ledger.enqueues_nothing([8191]));
        assert!(matches!(
            ledger.into_outcome(&ManualEnqueueReceipt::default()),
            NodeEnqueueOutcome::Refused(LibraryRefusal {
                dbnum: DBNUM,
                reason: Reason::UpToDateRowsMissing,
                ..
            })
        ));
    }

    #[test]
    fn the_outcome_names_the_target_before_its_prerequisites() {
        let mut ledger = NodeEnqueueLedger::new(DBNUM);
        ledger.refuse(8191, Reason::WatermarkUnreadable, "读取水位失败: 连不上");
        ledger.refuse_parked(DBNUM, failure(true));
        let NodeEnqueueOutcome::Refused(refusal) = ledger.into_outcome(&ManualEnqueueReceipt::default())
        else {
            panic!("记了原因就是没排");
        };
        assert_eq!((refusal.dbnum, refusal.reason), (DBNUM, Reason::ParkedAfterFailures));
        assert_eq!(refusal.detail, "写入通道断开");
        assert_eq!(refusal.failure, Some(failure(true)));

        let mut ledger = NodeEnqueueLedger::new(DBNUM);
        ledger.refuse(8191, Reason::FileRolledBack, "文件最新会话 3 < 库内数据版本 5");
        let receipt = ManualEnqueueReceipt {
            enqueued: vec![batch(DBNUM, "db-new")],
            ..ManualEnqueueReceipt::default()
        };
        assert!(
            matches!(
                ledger.into_outcome(&receipt),
                NodeEnqueueOutcome::Refused(LibraryRefusal {
                    dbnum: 8191,
                    reason: Reason::FileRolledBack,
                    ..
                })
            ),
            "前置库排不了，回执里有什么都不算排上"
        );

        let warning = "dbnum=7997: 在执行范围内，但本次扫描没有找到它的候选文件，没有可入队的批次";
        let silent = ManualEnqueueReceipt {
            warnings: vec![warning.to_owned()],
            ..ManualEnqueueReceipt::default()
        };
        assert_eq!(
            NodeEnqueueLedger::new(DBNUM).into_outcome(&silent),
            NodeEnqueueOutcome::Refused(LibraryRefusal {
                dbnum: DBNUM,
                reason: Reason::NoCandidateFile,
                detail: warning.to_owned(),
                failure: None,
            }),
            "没记原因又没排上：按没有可排的批次报，不当成排上了"
        );
    }

    #[test]
    fn the_outcome_reads_where_the_target_landed() {
        let receipt = ManualEnqueueReceipt {
            enqueued: vec![batch(8191, "db-sys"), batch(DBNUM, "db-new")],
            merged: vec![batch(8192, "db-cata")],
            ..ManualEnqueueReceipt::default()
        };
        assert_eq!(
            NodeEnqueueLedger::new(DBNUM).into_outcome(&receipt),
            placed(Placement::New, "db-new", &[(8191, "db-sys"), (8192, "db-cata")])
        );

        let receipt = ManualEnqueueReceipt {
            merged: vec![batch(DBNUM, "db-held")],
            ..ManualEnqueueReceipt::default()
        };
        assert_eq!(
            NodeEnqueueLedger::new(DBNUM).into_outcome(&receipt),
            placed(Placement::Merged, "db-held", &[])
        );

        let receipt = ManualEnqueueReceipt {
            already_covered: vec![DBNUM],
            ..ManualEnqueueReceipt::default()
        };
        assert_eq!(NodeEnqueueLedger::new(DBNUM).into_outcome(&receipt), covered());

        let receipt = ManualEnqueueReceipt {
            enqueued: vec![batch(DBNUM, "")],
            ..ManualEnqueueReceipt::default()
        };
        assert!(
            matches!(
                NodeEnqueueLedger::new(DBNUM).into_outcome(&receipt),
                NodeEnqueueOutcome::Placed { task_id: None, .. }
            ),
            "队列失步时的空任务号不报"
        );
    }

    #[tokio::test]
    async fn only_a_would_enqueue_reaches_the_enqueue() {
        let never = || evaluation(Verdict::Missing(MissingReason::NeverIngested), 0);
        let calls = AtomicUsize::new(0);

        let queued = FakeProbes {
            queue: QueueFact {
                queued: Some(QueuedRow {
                    task_id: "db-next".to_owned(),
                    held: false,
                    tagged: false,
                    rebuild: false,
                }),
                ..QueueFact::default()
            },
            ..FakeProbes::default()
        };
        let library = preflight(&target(92), never(), &queued).await;
        let kept = place(
            &target(92),
            library,
            &queued,
            fake_enqueue(&calls, placed(Placement::New, "db-new", &[])),
        )
        .await;
        assert_eq!((kept.action, kept.task_id.as_deref()), (Action::AlreadyQueued, Some("db-next")));

        let off = FakeProbes {
            data_incremental_off: true,
            ..FakeProbes::default()
        };
        let library = preflight(&target(92), never(), &off).await;
        let refused = place(
            &target(92),
            library,
            &off,
            fake_enqueue(&calls, placed(Placement::New, "db-new", &[])),
        )
        .await;
        assert_eq!(refused.reason, Some(Reason::DataIncrementalOff));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "排着的、被拦下的都不入队");

        let probes = FakeProbes::default();
        let library = preflight(&target(92), never(), &probes).await;
        let enqueued = place(
            &target(92),
            library,
            &probes,
            fake_enqueue(&calls, placed(Placement::New, "db-new", &[(8191, "db-sys")])),
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(enqueued.action, Action::Enqueued);
        assert_eq!(enqueued.intent, Some(Intent::FirstImport));
        assert_eq!(enqueued.task_id.as_deref(), Some("db-new"));
        assert_eq!(
            enqueued.prerequisites,
            [Prerequisite {
                dbnum: 8191,
                task_id: "db-sys".to_owned(),
            }]
        );
        assert_eq!(
            enqueued.message,
            "这个库没有入库数据，已排入库（首次导入，整库，任务 db-new）；一并带出前置库 8191（任务 db-sys）"
        );
        assert!(!enqueued.released_under_pause);
        let mut expected = ALL_GATES.to_vec();
        expected.push("queue");
        assert_eq!(probes.calls(), expected, "入队之后再看一眼队列行");
    }

    #[tokio::test]
    async fn the_receipt_says_where_the_enqueue_went() {
        let calls = AtomicUsize::new(0);
        let paused = FakeProbes {
            queue: QueueFact {
                paused: true,
                ..QueueFact::default()
            },
            ..FakeProbes::default()
        };
        let library = preflight(&target(95), evaluation(rows_missing(3, 1), 92), &paused).await;
        assert_eq!(library.action, Action::WouldEnqueue, "暂停中照样可以排");
        let merged = place(
            &target(95),
            library,
            &paused,
            fake_enqueue(&calls, placed(Placement::Merged, "db-held", &[])),
        )
        .await;
        assert_eq!((merged.action, merged.task_id.as_deref()), (Action::Enqueued, Some("db-held")));
        assert_eq!(
            merged.message,
            "库里缺这个节点的数据，已并入排着的批次（增量到文件最新版本 95，任务 db-held）；已排队，队列暂停中"
        );
        assert!(!merged.released_under_pause, "入队之后队里没有带标记的行：不算放行");

        let never = || evaluation(Verdict::Missing(MissingReason::NeverIngested), 0);
        for (queue, action, task_id) in [
            (
                QueueFact {
                    running: Some("db-run".to_owned()),
                    ..QueueFact::default()
                },
                Action::AlreadyRunning,
                Some("db-run"),
            ),
            (
                QueueFact {
                    queued: Some(QueuedRow {
                        task_id: "db-next".to_owned(),
                        held: false,
                        tagged: false,
                        rebuild: false,
                    }),
                    ..QueueFact::default()
                },
                Action::AlreadyQueued,
                Some("db-next"),
            ),
            (QueueFact::default(), Action::AlreadyRunning, None),
        ] {
            let library = preflight(&target(92), never(), &FakeProbes::default()).await;
            let after = FakeProbes {
                queue,
                ..FakeProbes::default()
            };
            let settled = place(&target(92), library, &after, fake_enqueue(&calls, covered())).await;
            assert_eq!((settled.action, settled.task_id.as_deref()), (action, task_id));
            assert!(!settled.message.is_empty());
        }
    }

    /// Spec 043 FR-022：库断着时节点确认照常排进队列，回执说明恢复后开工。
    #[tokio::test]
    async fn the_receipt_says_the_link_holds_the_row() {
        let calls = AtomicUsize::new(0);
        let since = chrono::Local::now();
        let down = FakeProbes {
            queue: QueueFact {
                link_wait: Some(LinkWait::Down { since: Some(since) }),
                ..QueueFact::default()
            },
            ..FakeProbes::default()
        };
        let library = preflight(&target(95), evaluation(rows_missing(3, 1), 92), &down).await;
        assert_eq!(library.action, Action::WouldEnqueue, "库断着照样可以排");
        let enqueued = place(
            &target(95),
            library,
            &down,
            fake_enqueue(&calls, placed(Placement::New, "db-new", &[])),
        )
        .await;
        assert_eq!(enqueued.action, Action::Enqueued);
        assert_eq!(
            enqueued.message,
            format!(
                "库里缺这个节点的数据，已排入库（增量到文件最新版本 95，任务 db-new）；\
                 库连接已断（自 {}），恢复后开工",
                since.format("%H:%M:%S")
            )
        );
    }

    #[tokio::test]
    async fn a_refused_enqueue_names_the_library_that_blocked_it() {
        let calls = AtomicUsize::new(0);
        let never = || evaluation(Verdict::Missing(MissingReason::NeverIngested), 0);
        let probes = FakeProbes::default();

        let library = preflight(&target(92), never(), &probes).await;
        let parked = LibraryRefusal {
            dbnum: DBNUM,
            reason: Reason::ParkedAfterFailures,
            detail: "写入通道断开".to_owned(),
            failure: Some(failure(true)),
        };
        let own = place(
            &target(92),
            library,
            &probes,
            fake_enqueue(&calls, NodeEnqueueOutcome::Refused(parked)),
        )
        .await;
        assert_eq!((own.action, own.reason), (Action::NotEnqueued, Some(Reason::ParkedAfterFailures)));
        assert_eq!(own.last_failure.as_ref().map(|failure| failure.parked), Some(true));
        assert!(own.message.ends_with("：写入通道断开"), "{}", own.message);

        let library = preflight(&target(92), never(), &probes).await;
        let rolled_back = LibraryRefusal {
            dbnum: 8191,
            reason: Reason::FileRolledBack,
            detail: "文件最新会话 3 < 库内数据版本 5".to_owned(),
            failure: None,
        };
        let prerequisite = place(
            &target(92),
            library,
            &probes,
            fake_enqueue(&calls, NodeEnqueueOutcome::Refused(rolled_back)),
        )
        .await;
        assert_eq!(prerequisite.action, Action::NotEnqueued);
        assert_eq!(prerequisite.reason, Some(Reason::PrerequisiteBlocked));
        assert_eq!(prerequisite.last_failure, None, "前置库的失败账不挂到目标库上");
        assert_eq!(
            prerequisite.message,
            format!(
                "{}：前置库 8191：{}：文件最新会话 3 < 库内数据版本 5",
                Reason::PrerequisiteBlocked.describe(),
                Reason::FileRolledBack.describe()
            )
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn the_wire_names_are_frozen() {
        let names = |values: Vec<serde_json::Value>| -> Vec<String> {
            values
                .into_iter()
                .map(|value| value.as_str().unwrap().to_owned())
                .collect()
        };
        let verdicts = [
            VerdictKind::Present,
            VerdictKind::Missing,
            VerdictKind::Unknown,
            VerdictKind::NotApplicable,
            VerdictKind::Disabled,
        ];
        assert_eq!(
            names(verdicts.iter().map(|value| serde_json::to_value(value).unwrap()).collect()),
            ["present", "missing", "unknown", "not_applicable", "disabled"]
        );
        let actions = [
            Action::WouldEnqueue,
            Action::Enqueued,
            Action::AlreadyQueued,
            Action::AlreadyRunning,
            Action::NotEnqueued,
            Action::NoAction,
        ];
        assert_eq!(
            names(actions.iter().map(|value| serde_json::to_value(value).unwrap()).collect()),
            ["would_enqueue", "enqueued", "already_queued", "already_running", "not_enqueued", "none"]
        );
        assert_eq!(serde_json::to_value(MissingKind::NodeRowsMissing).unwrap(), "node_rows_missing");
        assert_eq!(serde_json::to_value(Intent::FirstImport).unwrap(), "first_import");
        assert_eq!(serde_json::to_value(Intent::Reinitialize).unwrap(), "reinitialize");

        let reasons = [
            Reason::ParkedAfterFailures,
            Reason::UpToDateRowsMissing,
            Reason::RoomInitLoading,
            Reason::RoomInitDegraded,
            Reason::RoomInitBlocked,
            Reason::OutOfScope,
            Reason::ScopeUnresolved,
            Reason::DataIncrementalOff,
            Reason::NoCandidateFile,
            Reason::DuplicateFiles,
            Reason::FileIdentityBlocked,
            Reason::FileRolledBack,
            Reason::FileUnreadable,
            Reason::WatermarkUnreadable,
            Reason::PrerequisiteBlocked,
        ];
        let codes = names(reasons.iter().map(|value| serde_json::to_value(value).unwrap()).collect());
        assert_eq!(codes.iter().collect::<HashSet<_>>().len(), reasons.len(), "原因码逐一可辨");
        let texts: HashSet<&str> = reasons.iter().map(|reason| reason.describe()).collect();
        assert_eq!(texts.len(), reasons.len(), "每个原因都有自己的一句话");
        assert!(texts.iter().all(|text| !text.trim().is_empty()));

        let receipt = LibraryReceipt::not_applicable(&target(92));
        assert_eq!(receipt.verdict, VerdictKind::NotApplicable);
        let json = serde_json::to_value(&receipt).unwrap();
        let mut keys: Vec<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "action",
                "applied_sesno",
                "checked",
                "dbnum",
                "file_latest_sesno",
                "intent",
                "last_failure",
                "message",
                "missing",
                "missing_reason",
                "prerequisites",
                "reason",
                "released_under_pause",
                "task_id",
                "truncated",
                "verdict",
            ]
        );
        assert_eq!(json["action"], "none");
    }

    #[test]
    fn room_gate_codes_map_to_their_reasons() {
        assert_eq!(GateRefusal::room_init("room_init_degraded", "3 项缺口").reason, Reason::RoomInitDegraded);
        assert_eq!(GateRefusal::room_init("room_init_blocked", "受阻").reason, Reason::RoomInitBlocked);
        let unknown = GateRefusal::room_init("room_init_new", "新的门");
        assert_eq!(unknown.reason, Reason::RoomInitBlocked);
        assert_eq!(unknown.detail, "room_init_new: 新的门");
    }

    /// FR-005 / FR-042：判定、只读检查与新接口的编排只有 `fast_model/node_model_status.rs` 在调；
    /// `handlers.rs`（节点生成接口在那里）只在 `/health` 的两套应答里各读一次本功能块、在队列快照里读一次
    /// 进行中的库（T406），别处不碰它。
    #[test]
    fn only_the_precheck_calls_the_judgement() {
        let calls = [
            concat!("node_generate_ingest::", "evaluate("),
            concat!("node_generate_ingest::", "preflight("),
            concat!("node_generate_ingest::", "precheck_block("),
            concat!("node_generate_ingest::", "ingest_block("),
        ];
        assert_eq!(files_mentioning(&calls), ["fast_model/node_model_status.rs"]);
        let handlers = concat!(
            include_str!("../../crates/aios-server/src/handlers/element.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/health_gate.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/rooms.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/health.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/spatial.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/rule_check.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/update_tasks.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/history.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/model_gen.rs"),
            "\n",
            include_str!("../../crates/aios-server/src/handlers/dbnums.rs"),
        );
        let health = concat!(
            "\"node_generate_ingest\": aios_database::data_interface::",
            "node_generate_ingest::health_block()"
        );
        let queue = concat!(
            "\"node_generate_ingest\": aios_database::data_interface::",
            "node_generate_ingest::queue_block()"
        );
        assert_eq!(handlers.matches(health).count(), 2, "库连得上 / 断开两套 /health 应答各写一次");
        assert_eq!(handlers.matches(queue).count(), 1, "队列快照写一次");
        assert!(
            !handlers
                .replace(health, "")
                .replace(queue, "")
                .contains("node_generate_ingest"),
            "节点生成接口不判、不排（FR-042、FR-052）"
        );
    }

    /// FR-052：节点来源的入队只有新接口在调（入口定义在 `manual_update.rs`），节点生成接口不排。
    #[test]
    fn only_the_new_endpoint_enqueues_for_a_node() {
        assert_eq!(
            files_mentioning(&[concat!("enqueue_node_", "generation_ingest(")]),
            [
                "crates/aios-server/src/node_model_status.rs",
                "data_interface/manual_update.rs",
            ]
        );
    }

    /// `src` 与 `crates/aios-server/src` 下提到这些调用的文件（相对路径，排好序）。
    fn files_mentioning(calls: &[&str]) -> Vec<String> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let src = root.join("src");
        let server_src = root.join("crates/aios-server/src");
        let mut callers = Vec::new();
        let mut pending = vec![src.clone(), server_src.clone()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).expect("read src") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    pending.push(path);
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("read source");
                if calls.iter().any(|call| text.contains(call)) {
                    let rel = if path.starts_with(&src) {
                        path.strip_prefix(&src).unwrap().to_path_buf()
                    } else {
                        path.strip_prefix(root).unwrap().to_path_buf()
                    };
                    callers.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        callers.sort();
        callers
    }

    fn tagged_row(task_id: &str) -> QueuedRow {
        QueuedRow {
            task_id: task_id.to_owned(),
            held: false,
            tagged: true,
            rebuild: false,
        }
    }

    /// Spec 041 P3：排着且带标记的行算已排（暂停中也放行）；没标记、被暂停挡着的并入并打标记；入队之后按队列行
    /// 有没有标记如实写 `released_under_pause`。
    #[tokio::test]
    async fn a_tagged_row_is_released_under_pause() {
        let never = || evaluation(Verdict::Missing(MissingReason::NeverIngested), 0);
        let paused_with = |queued: Option<QueuedRow>, running: Option<&str>| FakeProbes {
            queue: QueueFact {
                paused: true,
                queued,
                running: running.map(str::to_owned),
                running_rebuild: false,
                link_wait: None,
            },
            ..FakeProbes::default()
        };

        let already = preflight(&target(92), never(), &paused_with(Some(tagged_row("db-node")), None)).await;
        assert_eq!((already.action, already.task_id.as_deref()), (Action::AlreadyQueued, Some("db-node")));
        assert!(already.released_under_pause, "带标记的行暂停中照样出队");

        let untagged = QueuedRow {
            tagged: false,
            ..tagged_row("db-held")
        };
        let merge = preflight(&target(92), never(), &paused_with(Some(untagged), None)).await;
        assert_eq!((merge.action, merge.task_id.as_deref()), (Action::WouldEnqueue, Some("db-held")));
        assert!(!merge.released_under_pause, "还没排，谈不上放行");

        let calls = AtomicUsize::new(0);
        let released = place(
            &target(92),
            merge.clone(),
            &paused_with(Some(tagged_row("db-held")), None),
            fake_enqueue(&calls, placed(Placement::Merged, "db-held", &[(8191, "db-sys")])),
        )
        .await;
        assert_eq!((released.action, released.task_id.as_deref()), (Action::Enqueued, Some("db-held")));
        assert!(released.released_under_pause);
        assert!(
            released
                .message
                .ends_with("；队列暂停中，节点带出的这几批照样放行，其余批次仍等恢复"),
            "{}",
            released.message
        );

        let started = place(
            &target(92),
            merge.clone(),
            &paused_with(None, Some("db-new")),
            fake_enqueue(&calls, placed(Placement::New, "db-new", &[])),
        )
        .await;
        assert!(started.released_under_pause, "探队列时已经出队在跑，也是放行了");

        let other_running = place(
            &target(92),
            merge,
            &paused_with(None, Some("db-other")),
            fake_enqueue(&calls, placed(Placement::New, "db-new", &[])),
        )
        .await;
        assert!(!other_running.released_under_pause, "在跑的是别的批次、队里又没有带标记的行：没放行");
        assert!(other_running.message.ends_with("；已排队，队列暂停中"));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    /// 落到整库重建那条行上时，预检与回执的 `intent` 照实报整库重建：在跑的、排着的、要并进去的都一样，
    /// 措辞跟着说整库重建。没落到批次（被拦下）时仍报扫描判出的类型。
    #[tokio::test]
    async fn landing_on_a_rebuild_row_reports_a_rebuild() {
        let rows = || evaluation(rows_missing(3, 1), 92);
        let rebuild_row = |task_id: &str| QueuedRow {
            rebuild: true,
            tagged: false,
            ..tagged_row(task_id)
        };

        let running = preflight(
            &target(95),
            rows(),
            &FakeProbes {
                queue: QueueFact {
                    running: Some("db-rebuild".to_owned()),
                    running_rebuild: true,
                    ..QueueFact::default()
                },
                ..FakeProbes::default()
            },
        )
        .await;
        assert_eq!((running.action, running.intent), (Action::AlreadyRunning, Some(Intent::Reinitialize)));
        assert_eq!(running.message, "这个库正在整库重建（任务 db-rebuild）");

        let queued = preflight(
            &target(95),
            rows(),
            &FakeProbes {
                queue: QueueFact {
                    queued: Some(rebuild_row("db-rebuild")),
                    ..QueueFact::default()
                },
                ..FakeProbes::default()
            },
        )
        .await;
        assert_eq!((queued.action, queued.intent), (Action::AlreadyQueued, Some(Intent::Reinitialize)));
        assert_eq!(queued.message, "这个库已排着等整库重建（任务 db-rebuild）");

        let paused = FakeProbes {
            queue: QueueFact {
                queued: Some(rebuild_row("db-rebuild")),
                paused: true,
                ..QueueFact::default()
            },
            ..FakeProbes::default()
        };
        let merge = preflight(&target(95), rows(), &paused).await;
        assert_eq!((merge.action, merge.intent), (Action::WouldEnqueue, Some(Intent::Reinitialize)));
        assert_eq!(
            merge.message,
            "库里缺这个节点的数据（查了 3 个、缺 1 个），可以先解析保存（整库重建到文件最新版本 95）；会并入已排着的任务 db-rebuild"
        );

        let calls = AtomicUsize::new(0);
        let after = FakeProbes {
            queue: QueueFact {
                queued: Some(QueuedRow {
                    tagged: true,
                    ..rebuild_row("db-rebuild")
                }),
                paused: true,
                ..QueueFact::default()
            },
            ..FakeProbes::default()
        };
        let settled = place(
            &target(95),
            merge,
            &after,
            fake_enqueue(&calls, placed(Placement::Merged, "db-rebuild", &[])),
        )
        .await;
        assert_eq!((settled.action, settled.intent), (Action::Enqueued, Some(Intent::Reinitialize)));
        assert!(
            settled
                .message
                .starts_with("库里缺这个节点的数据，已并入排着的批次（整库重建到文件最新版本 95，任务 db-rebuild）"),
            "{}",
            settled.message
        );

        let refused = preflight(
            &target(95),
            rows(),
            &FakeProbes {
                data_incremental_off: true,
                ..paused
            },
        )
        .await;
        assert_eq!(refused.reason, Some(Reason::DataIncrementalOff));
        assert_eq!(refused.intent, Some(Intent::Incremental), "没落到批次时仍报扫描判出的类型");
    }

    /// Spec 041 T406：带出的库一条一条列出，系统库按任务行的状态数——成（含 partial）、败、在跑的报库号，
    /// 任务行已经被挤掉的按做完算；系统库没跑完或被阶段闸挡着写「等系统库」，没带标记的行不列。
    #[test]
    fn active_libraries_count_prerequisites_by_task_state() {
        use crate::data_interface::batch_scheduler::QueueRow;
        use crate::data_interface::task_registry::{TaskRegistry, TaskState};

        let registry = TaskRegistry::default();
        for (task_id, dbnum) in [
            ("db-ok", 1112),
            ("db-partial", 1113),
            ("db-bad", 1114),
            ("db-run", 1115),
            ("db-wait", 1116),
        ] {
            registry.insert_queued_batch(task_id, "P", dbnum, "CATA", 1, None, 2, None);
        }
        registry.finish("db-ok", TaskState::Succeeded, serde_json::json!({}));
        registry.finish("db-partial", TaskState::Partial, serde_json::json!({}));
        registry.finish("db-bad", TaskState::Failed, serde_json::json!({}));
        registry.mark_started("db-run");

        let row = |dbnum: u32, state: &'static str, blocked: Option<&'static str>| QueueRow {
            task_id: format!("db-{dbnum}"),
            dbnum,
            db_type: "DESI".into(),
            phase: "design",
            epoch_id: 1,
            blocked_by_phase: blocked,
            intent: "apply_window",
            reinit_trigger: None,
            model_start_sesno: None,
            state,
            start_sesno: 1,
            end_sesno: 2,
        };
        let origin = |prerequisites: Vec<(u32, String)>| NodeOrigin {
            refno: "24381/535".into(),
            requested_at: "2026-11-19T15:00:00+08:00".into(),
            prerequisites,
        };
        let all = [
            (1112, "db-ok"),
            (1113, "db-partial"),
            (1114, "db-bad"),
            (1115, "db-run"),
            (1116, "db-wait"),
            (1117, "db-evicted"),
        ]
        .map(|(dbnum, task_id)| (dbnum, task_id.to_owned()))
        .to_vec();
        let rows = [
            row(7997, "queued", None),
            row(8000, "queued", None),
            row(7998, "running", None),
            row(7996, "queued", Some("catalogue")),
            row(7995, "queued", None),
        ];
        let active = active_libraries(
            &rows,
            |row| match row.dbnum {
                7997 => Some(origin(all.clone())),
                7998 => Some(origin(Vec::new())),
                7996 | 7995 => Some(origin(vec![(1112, "db-ok".to_owned())])),
                _ => None,
            },
            &registry,
        );
        let state_of = |dbnum: u32| {
            active
                .iter()
                .find(|library| library["dbnum"] == dbnum)
                .map(|library| library["state"].clone())
        };
        assert_eq!(active.len(), 4, "没带标记的 8000 不列");
        assert_eq!(state_of(8000), None);
        assert_eq!(active[0]["origin_refno"], "24381/535");
        assert_eq!(
            active[0]["prerequisites"],
            serde_json::json!({ "total": 6, "done": 3, "failed": 1, "running_dbnum": 1115 })
        );
        assert_eq!(state_of(7997), Some("waiting_prerequisites".into()));
        assert_eq!(state_of(7998), Some("running".into()));
        assert_eq!(
            active[1]["prerequisites"],
            serde_json::json!({ "total": 0, "done": 0, "failed": 0, "running_dbnum": null })
        );
        assert_eq!(
            state_of(7996),
            Some("waiting_prerequisites".into()),
            "系统库都做完了，阶段闸还挡着"
        );
        assert_eq!(state_of(7995), Some("queued".into()));
    }

    /// Spec 041 P3：`/health` 那一块的格子齐全；最近的判定只留 8 次，挨挤掉最早的。
    #[test]
    fn the_health_block_keeps_the_last_eight_judgements() {
        let block = health_block();
        for key in [
            "enabled",
            "applicable",
            "queue_paused",
            "released",
            "active",
            "blockers",
            "running_under_pause",
            "note",
            "recent",
        ] {
            assert!(block.get(key).is_some(), "缺 {key}: {block}");
        }
        assert!(queue_block()["active"].is_array());

        let mut ring = VecDeque::new();
        for dbnum in 1..=9 {
            push_recent(
                &mut ring,
                RecentJudgement {
                    dbnum,
                    refno: "24381/535".to_owned(),
                    at: String::new(),
                    via: "ingest",
                    verdict: VerdictKind::Missing,
                    action: Action::Enqueued,
                    reason: None,
                    task_id: None,
                },
            );
        }
        assert_eq!(ring.len(), RECENT_JUDGEMENTS);
        assert_eq!(ring.front().map(|judgement| judgement.dbnum), Some(2));
        assert_eq!(ring.back().map(|judgement| judgement.dbnum), Some(9));
    }

    /// Spec 041 P3：打在目标库行上的标记记下节点、时刻与这次一并带出的前置库批次；没给来源（人工执行）就不打。
    #[test]
    fn the_tag_names_the_node_and_the_prerequisites_it_brought() {
        let receipt = ManualEnqueueReceipt {
            enqueued: vec![batch(8191, "db-sys"), batch(DBNUM, "db-new"), batch(8193, "")],
            merged: vec![batch(8192, "db-cata")],
            ..ManualEnqueueReceipt::default()
        };
        assert_eq!(NodeEnqueueLedger::new(DBNUM).origin_for(&receipt), None);
        let origin = NodeOrigin {
            refno: "24381/535".to_owned(),
            requested_at: "2026-11-19T15:00:00+08:00".to_owned(),
            prerequisites: Vec::new(),
        };
        assert_eq!(
            NodeEnqueueLedger::new(DBNUM)
                .with_origin(origin.clone())
                .origin_for(&receipt),
            Some(NodeOrigin {
                prerequisites: vec![(8191, "db-sys".to_owned()), (8192, "db-cata".to_owned())],
                ..origin
            })
        );
    }
}
