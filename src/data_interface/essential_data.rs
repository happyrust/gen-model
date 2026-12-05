//! 必备数据启动入库的账与结论（ADR-110）。
//!
//! 「必备数据」是 Meta 阶段整组（SYST / DICT / COMM / MISC / GLB / GLOB，ADR-107 决策 1）。站点每次启动要把其中
//! 每个库入到「启动重扫那一刻文件的最新会话」。这个模块只记账、下结论，自己不排批次也不跑批次：
//!
//! - 启动主线在 Web 服务应答之前开账（[`begin_startup`]），走到「必备数据」那一步时轮询结论（[`poll_startup`]）；
//! - 重扫把它看到的每个 Meta 文件报进来（[`record_sweep`]），没扫成也报（[`record_sweep_failure`]）；
//! - 批次收口报应用到了哪个会话（[`note_applied`]）；
//! - `/health.essential_data` 读 [`health`]。
//!
//! 自动重试（各 2 次，第 3 次还不行就停）也只是记账与约时间，扫与排还是重扫和队列的事：
//!
//! - 入库失败：worker 记失败时报进来（[`note_failed`]），这里约一轮 10 秒 / 30 秒后的整面重扫把它重新排上；
//! - 文件读不出：重扫报来读不出的库（上次登记过的按路径认，[`seed_known`] / [`known_at`]）或认不出库号的系统库文件
//!   （[`is_system_file_name`]），还没入到目标的同样约 10 秒 / 30 秒后再扫；
//! - worker 主循环按时来取（[`take_due_retry`] / [`retry_wait`] / [`retry_lap_done`]）。
//!
//! 不经启动主线的入口（python 绑定、测试）不开账：[`startup_pending`] 对它们恒为假，队列那一侧的规矩与此前一样。

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::data_interface::initialization_phase::DataPhase;

/// 启动主线等结论的上限（秒）。到点还有库没入完就按没入库出结论，启动不再无声地停住。
pub(crate) const STARTUP_WAIT_CAP_SECS: u64 = 900;
/// 改上限的环境变量（秒，正整数）。真机对照里拿它把上限调短。
pub(crate) const STARTUP_WAIT_CAP_ENV: &str = "AIOS_STARTUP_ESSENTIAL_WAIT_SECS";

/// 必备数据库入库失败（或文件读不出）之后，下一次自动重试之前等多久：第 1 次失败后 10 秒，第 2 次后 30 秒。
/// 到期由 worker 主循环补一轮整面重扫（[`take_due_retry`]）；入库失败的库在到期之前别的发现轮不重排它
/// （`batch_worker::batch_failure_backoff`）。
pub(crate) const RETRY_BACKOFF_SECS: [u64; 2] = [10, 30];
/// 连着失败几次就停自动重试：自动重试 2 次，第 3 次还失败就停。数据批次失败账本对 Meta 相用的是同一个数
/// （`batch_worker::data_batch_park_after`）。
pub(crate) const PARK_AFTER: u32 = RETRY_BACKOFF_SECS.len() as u32 + 1;

/// 连着失败了 `streak` 次之后，下一次自动重试之前等多久；不再自动重试（到了 [`PARK_AFTER`]）或没失败过是 `None`。
pub(crate) fn retry_backoff(streak: u32) -> Option<Duration> {
    let index = usize::try_from(streak.checked_sub(1)?).ok()?;
    RETRY_BACKOFF_SECS
        .get(index)
        .map(|secs| Duration::from_secs(*secs))
}

/// 上一次运行登记过的一个必备数据库（启动时从水位登记表读来，[`seed_known`]）。重扫遇到连文件头都读不出的
/// 文件时拿它认人（[`known_at`]）：读不出头就不知道库号和类型，光靠这一轮的扫描它只会被当成无关文件跳过。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KnownLibrary {
    pub dbnum: u32,
    pub db_type: String,
    pub file: String,
}

/// 路径比对用的键：斜杠统一、不分大小写（Windows 的路径）。
fn path_key(path: &str) -> String {
    path.trim().replace('/', "\\").to_ascii_lowercase()
}

/// 主项目的系统库文件按文件名认：`<项目代号>sys` / `com` / `mis`（SYST / COMM / MISC）。文件头读不出时只剩文件名
/// 可认；字典库（DICT）的文件名与设计库一个样子，认不出，靠 [`known_at`]。
pub(crate) fn is_system_file_name(file_name: &str) -> bool {
    let name = file_name.to_ascii_lowercase();
    ["sys", "com", "mis"]
        .iter()
        .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
}

/// 这个库类型算不算必备数据。与初始化阶段同一个判定，不另列名单。
pub(crate) fn is_essential_type(db_type: &str) -> bool {
    DataPhase::of_db_type(db_type) == DataPhase::Meta
}

/// 重扫对一个 Meta 文件这一轮的裁决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sighting {
    /// 水位已覆盖文件的最新会话。
    UpToDate,
    /// 有窗口要入库（首载、增量或回退重建），已交给队列。
    Queued,
    /// 文件头或最新会话读不出。
    Unreadable(String),
    /// 文件身份冲突、判窗口失败：这一轮排不了。
    Blocked(String),
    /// 失败账本判停：这一轮不再排它。原因以失败账本为准，这里不存。
    Parked,
}

/// 重扫看到的一个 Meta 文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Observation {
    pub dbnum: u32,
    pub db_type: String,
    pub project: String,
    pub file: String,
    /// 文件最新会话；读不出是 `None`。
    pub file_sesno: Option<i32>,
    /// 这一轮看到的应用水位；这一轮没读到是 `None`（沿用账上的）。
    pub applied_sesno: Option<i32>,
    pub sighting: Sighting,
}

/// 重扫主循环里记一笔：不是 Meta 类型的文件不记。调用点散在十来处早退上，所以写成一句能说完的形状。
#[allow(clippy::too_many_arguments)]
pub(crate) fn sighted(
    seen: &mut Vec<Observation>,
    db_type: &str,
    dbnum: u32,
    project: &str,
    file: &str,
    file_sesno: Option<i32>,
    applied_sesno: Option<i32>,
    sighting: Sighting,
) {
    if !is_essential_type(db_type) {
        return;
    }
    seen.push(Observation {
        dbnum,
        db_type: db_type.to_ascii_uppercase(),
        project: project.to_string(),
        file: file.to_string(),
        file_sesno,
        applied_sesno,
        sighting,
    });
}

/// 一个库此刻的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LibraryState {
    /// 库里就是文件的最新会话。
    Current,
    /// 有批次在排，或者刚发现、马上要排。
    Queued,
    Running,
    /// 失败过，还在自动重试的次数之内。
    Retrying,
    /// 失败并已停止自动重试，或这一轮排不了（文件身份冲突等）。
    Failed,
    /// 文件头或最新会话读不出。
    Unreadable,
    /// 启动时入到过目标会话，之后文件又长了、还没跟上（增量同步关着时就停在这）。不算没入库。
    Behind,
}

impl LibraryState {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Retrying => "retrying",
            Self::Failed => "failed",
            Self::Unreadable => "unreadable",
            Self::Behind => "behind",
        }
    }

    /// 还会自己往前走：启动那一步等的就是这几种。
    const fn in_progress(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Retrying)
    }

    const fn is_problem(self) -> bool {
        matches!(self, Self::Failed | Self::Unreadable)
    }
}

/// 这一步的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    /// 不适用：读透形态不入库，或本进程不走启动主线。
    Off,
    /// 启动那一步还没出结论。
    Loading,
    /// 每个库都入到过启动重扫看到的文件会话，此刻没有库挂着失败。
    Ready,
    Failed,
}

impl Verdict {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

/// 队列里这个库的那一行（有两行时取在跑的）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowSight {
    Queued,
    Held,
    Running,
}

/// 失败账本上这个库的那一页。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FailureSight {
    pub streak: u32,
    pub parked: bool,
    pub reason: String,
}

/// 算状态时要对照的现场：队列、失败账本、增量同步开关、初始化清单此刻是不是挡着 Meta 相。
#[derive(Debug, Clone, Default)]
pub(crate) struct Sights {
    pub rows: BTreeMap<u32, RowSight>,
    pub failures: BTreeMap<u32, FailureSight>,
    pub paused: bool,
    /// Meta 相此刻被整相阻断挡着时，那几条阻断的原话（有文件连头都读不出、目录清单读不出、同号多文件……）；没挡着是空的。
    /// 挡着的时候这一相的行一条都出不了队，排着不等于在动。
    pub phase_blocked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Problem {
    Unreadable(String),
    Blocked(String),
}

#[derive(Debug, Clone)]
struct Library {
    dbnum: u32,
    db_type: String,
    project: String,
    file: String,
    /// 第一次看到时文件的最新会话：启动要入到的目标。那时读不出记 0，第一次读出来时补上。
    target_sesno: i32,
    file_sesno: i32,
    applied_sesno: i32,
    /// 入到过 `target_sesno`。之后文件再长也不翻回去。
    reached: bool,
    /// 启动那一步算它的账：首轮整面重扫就在册的，和启动那一步出结论之前才认出来的（文件起先被占着、重试时才读出来）。
    /// 出了结论之后才进范围的库不算启动没做完。
    startup_member: bool,
    problem: Option<Problem>,
    /// 连着几次读不出（文件头或最新会话）。读出来一次就清零。不是每轮整面重扫都算一次，见 `unreadable_next_at`。
    unreadable_streak: u32,
    /// 下一次读不出最早什么时候才算「又试了一遍」：上一次记数的时刻加退避（[`retry_backoff`]）。这之前的整面重扫
    /// 不记数——启动头几秒里重扫很密（SYST 入库后的范围刷新、换阶段），每轮都算的话两次重试几秒就用完了，等不到
    /// 文件被放开。它同时就是约好的那一轮重试重扫的到期时刻。没读不出过、或次数已经用完是 `None`。
    unreadable_next_at: Option<Instant>,
}

/// 一个库算好状态之后的那一行（`/health` 与启动播报都用它）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct LibraryRow {
    pub dbnum: u32,
    pub db_type: String,
    pub project: String,
    pub file: String,
    pub target_sesno: i32,
    pub file_sesno: i32,
    pub applied_sesno: i32,
    pub state: LibraryState,
    /// 失败账本上同一窗口连着失败了几次；没失败过是 0。
    pub attempts: u32,
    pub reason: String,
    #[serde(skip)]
    reached: bool,
    #[serde(skip)]
    startup_member: bool,
    /// 排着却出不了队：Meta 相被整相阻断挡着，这是那条阻断的原话。没被挡着是 `None`。
    #[serde(skip)]
    stalled_by: Option<String>,
}

#[derive(Debug, Clone)]
struct Settled {
    at: String,
    waited_ms: u64,
}

#[derive(Debug, Default)]
struct Startup {
    /// 启动主线走到「必备数据」那一步、开始等的时刻（第一次轮询）；还没走到是 `None`。上限从这一刻算：
    /// 账开得早（Web 服务应答之前），中间隔着空间树、设备派生量那几步，它们的耗时不该吃掉这一步的上限。
    wait_began: Option<Instant>,
    settled: Option<Settled>,
}

#[derive(Debug, Default)]
struct Book {
    /// `None` = 没开账：本进程不走启动主线，或读透形态。
    startup: Option<Startup>,
    /// 不适用时的那句话（读透形态）。
    off_reason: Option<String>,
    /// 至少有一轮整面重扫报过账。
    seeded: bool,
    /// 最近一轮重扫没扫成的原因；扫成一轮整面重扫就清掉。
    sweep_problem: Option<String>,
    /// 头读不出、认不出库号的主项目系统库文件（每轮整面重扫整份替换）。
    unidentified: Vec<String>,
    /// 连着几次有读不出头的系统库文件（记数的规矩与 [`Library::unreadable_streak`] 相同）。
    unidentified_streak: u32,
    /// 与 [`Library::unreadable_next_at`] 同一个意思，管读不出头的系统库文件这一拨。
    unidentified_next_at: Option<Instant>,
    /// 最近一轮整面重扫结束时挡着 Meta 相的整相阻断（原话）：有候选文件连头都读不出、目录清单读不出、同号多文件……
    /// 挡着的时候这一相的行一条都出不了队。每轮整面重扫整份替换。这一格只管「要不要约重试」；算状态时挡没挡着
    /// 现场问协调器（[`Sights::phase_blocked`]）——重扫报账之后才装清单，有行在跑时还不换清单。
    blocked: Vec<String>,
    /// 连着几次被挡着（记数的规矩与 [`Library::unreadable_streak`] 相同）。
    blocked_streak: u32,
    /// 与 [`Library::unreadable_next_at`] 同一个意思，管「Meta 相被挡着」这件事。
    blocked_next_at: Option<Instant>,
    libraries: BTreeMap<u32, Library>,
    /// 上一次运行登记过的必备数据库：规整过的文件路径（[`path_key`]）→ 身份。
    known: BTreeMap<String, KnownLibrary>,
    /// 数据批次失败过、还会自动重试的库：库号 → 退避到期的时刻。到期要补一轮重扫把它重新排上；各库各记各的——
    /// 一轮重扫只排得上退避到了期的库，没到期的要等它自己那一轮。
    failed_due: BTreeMap<u32, Instant>,
    /// 读不出的库、读不出头的系统库文件的下一轮重试重扫什么时候到期；没有在等的是 `None`。
    unreadable_due: Option<Instant>,
    /// 到期的那一轮重扫已经交给 worker、还没报账。这段时间里不能出结论。
    retry_in_flight: bool,
}

impl Book {
    fn pending(&self) -> bool {
        self.startup
            .as_ref()
            .is_some_and(|startup| startup.settled.is_none())
    }

    /// 启动那一步开始等的时刻：第一次问就是这一刻，之后不再挪。没开账是 `None`。
    fn wait_began(&mut self, now: Instant) -> Option<Instant> {
        let startup = self.startup.as_mut()?;
        Some(*startup.wait_began.get_or_insert(now))
    }

    /// 记下上一次运行登记过的必备数据库（文件路径 → 身份）。不是必备数据类型的、没有文件路径的不记。
    fn seed_known(&mut self, known: impl IntoIterator<Item = (String, KnownLibrary)>) {
        for (path, library) in known {
            if path.trim().is_empty() || !is_essential_type(&library.db_type) {
                continue;
            }
            self.known.insert(path_key(&path), library);
        }
    }

    /// 这个路径上的文件是不是上一次运行登记过的必备数据库。
    fn known_at(&self, path: &str) -> Option<KnownLibrary> {
        self.known.get(&path_key(path)).cloned()
    }

    /// 下一轮自动重试的重扫最早什么时候到期：失败过的库各自的退避、读不出的那一拨，取最早的。没有在等的是 `None`。
    fn retry_at(&self) -> Option<Instant> {
        self.failed_due
            .values()
            .copied()
            .chain(self.unreadable_due)
            .min()
    }

    /// 有一轮自动重试的重扫在等到期，或已经交给 worker、还没报账。
    fn retry_scheduled(&self) -> bool {
        self.retry_at().is_some() || self.retry_in_flight
    }

    /// 一个必备数据库的数据批次失败了（`streak` = 连着第几次）：失败账本上还没到停跑的次数就约一轮退避到期后的重扫，
    /// 到了（不再自动重试）就把这个库约过的那一轮也撤掉。
    fn note_failed(&mut self, dbnum: u32, streak: u32, now: Instant) {
        match retry_backoff(streak) {
            Some(wait) => {
                self.failed_due.insert(dbnum, now + wait);
            }
            None => {
                self.failed_due.remove(&dbnum);
            }
        }
    }

    /// 重试的重扫到期了没有。到期就交出去（只交一次），并记下「正在扫」，直到那一轮重扫报账（[`Self::record_sweep`]）
    /// 或 worker 那一圈走完（[`Self::retry_lap_done`]）。没到期的那几个库留在账上，等各自的那一轮。
    fn take_due_retry(&mut self, now: Instant) -> bool {
        if !self.retry_at().is_some_and(|at| at <= now) {
            return false;
        }
        self.failed_due.retain(|_, at| *at > now);
        if self.unreadable_due.is_some_and(|at| at <= now) {
            self.unreadable_due = None;
        }
        self.retry_in_flight = true;
        true
    }

    /// worker 做完了到期的那一轮重扫所在的那一圈。重扫正常报了账的话这里是空操作；它没报（panic 被隔离了）也不能
    /// 让「正在重试」一直挂着——启动那一步会一直等到上限。
    fn retry_lap_done(&mut self) {
        self.retry_in_flight = false;
    }

    /// 离下一轮重试的重扫还有多久；没有在等的是 `None`，已经到期是零。
    fn retry_wait(&self, now: Instant) -> Option<Duration> {
        self.retry_at()
            .map(|at| at.saturating_duration_since(now))
    }

    /// 读不出的库（还没入到目标的）、读不出头的系统库文件里，最早该重试的那一个什么时候到期；都不再重试（或没有这样的）
    /// 是 `None`。入到过目标的库不约重扫，等周期对账那一拍。
    fn transient_retry_at(&self) -> Option<Instant> {
        let libraries = self
            .libraries
            .values()
            .filter(|library| !library.reached)
            .filter(|library| matches!(library.problem, Some(Problem::Unreadable(_))))
            .filter_map(|library| library.unreadable_next_at);
        let unidentified = (!self.unidentified.is_empty())
            .then_some(self.unidentified_next_at)
            .flatten();
        // Meta 相被整相阻断挡着、而还有库没入到目标（或一个库都还没扫到）：约一轮重扫看阻断还在不在。库都入到了目标
        // 的站点上（重启），这条阻断挡的是别的库，不归这本账约重试。
        let blocked = (!self.blocked.is_empty()
            && (self.libraries.is_empty() || self.libraries.values().any(|library| !library.reached)))
        .then_some(self.blocked_next_at)
        .flatten();
        libraries.chain(unidentified).chain(blocked).min()
    }

    /// 这一轮整面重扫结束时 Meta 相有没有被整相阻断挡着（`blocked` = 那几条阻断的原话，没有就是空的）。要在
    /// [`Self::record_sweep`] 之前调：那里收尾时按这一格约重试。记数与约重试的规矩同读不出的库
    /// （[`Library::unreadable_next_at`]）。子集补扫看不到全貌，不动这一格。
    fn note_blocked(&mut self, full: bool, blocked: Vec<String>, now: Instant) {
        if !full {
            return;
        }
        self.blocked = blocked;
        if self.blocked.is_empty() {
            self.blocked_streak = 0;
            self.blocked_next_at = None;
        } else if self.blocked_next_at.is_none_or(|at| now >= at) {
            self.blocked_streak += 1;
            self.blocked_next_at = retry_backoff(self.blocked_streak).map(|wait| now + wait);
        }
    }

    fn record_sweep(
        &mut self,
        full: bool,
        observations: Vec<Observation>,
        unidentified: Vec<String>,
        now: Instant,
    ) -> Vec<u32> {
        if full {
            self.unidentified = unidentified;
            if self.unidentified.is_empty() {
                self.unidentified_streak = 0;
                self.unidentified_next_at = None;
            } else if self.unidentified_next_at.is_none_or(|at| now >= at) {
                // 上一次记数之后过够了退避才算「又试了一遍」，见 [`Library::unreadable_next_at`]。
                self.unidentified_streak += 1;
                self.unidentified_next_at =
                    retry_backoff(self.unidentified_streak).map(|wait| now + wait);
            }
        } else {
            for name in unidentified {
                if !self.unidentified.contains(&name) {
                    self.unidentified.push(name);
                }
            }
        }
        if observations.is_empty() && full && self.libraries.is_empty() {
            self.sweep_problem = Some(
                "这一轮重扫没有看到任何必备数据库文件（SYST 等），检查 project_path 与监控目录".to_string(),
            );
        }
        let reported = !observations.is_empty();
        // 启动那一步还没出结论时见到的库都算它的账：首轮重扫见到的，和之后才认出来的（文件起先被占着、重试时才读出来）。
        // 只认首轮的话，重试读出来的那个库还在入库，结论就报了 ready（真机对照 S5t 查出来的）。
        let first_roster = !self.seeded || self.pending();
        let mut sighted_now = std::collections::BTreeSet::new();
        for seen in observations {
            sighted_now.insert(seen.dbnum);
            let library = self.libraries.entry(seen.dbnum).or_insert_with(|| Library {
                dbnum: seen.dbnum,
                db_type: seen.db_type.clone(),
                project: seen.project.clone(),
                file: seen.file.clone(),
                target_sesno: 0,
                file_sesno: 0,
                applied_sesno: 0,
                reached: false,
                startup_member: first_roster,
                problem: None,
                unreadable_streak: 0,
                unreadable_next_at: None,
            });
            library.db_type = seen.db_type;
            library.project = seen.project;
            library.file = seen.file;
            if let Some(file_sesno) = seen.file_sesno {
                library.file_sesno = file_sesno;
                if library.target_sesno == 0 {
                    library.target_sesno = file_sesno;
                }
            }
            if let Some(applied_sesno) = seen.applied_sesno {
                library.applied_sesno = applied_sesno;
            }
            if !matches!(seen.sighting, Sighting::Unreadable(_)) {
                // 读出来了：读不出的次数清零。
                library.unreadable_streak = 0;
                library.unreadable_next_at = None;
            }
            library.problem = match seen.sighting {
                Sighting::Unreadable(reason) => {
                    // 只有整面重扫算（子集补扫不是「又试了一遍」），而且要过够了上一次之后的退避；上限 `PARK_AFTER` 封顶不再涨。
                    if full
                        && library.unreadable_streak < PARK_AFTER
                        && library.unreadable_next_at.is_none_or(|at| now >= at)
                    {
                        library.unreadable_streak += 1;
                        library.unreadable_next_at =
                            retry_backoff(library.unreadable_streak).map(|wait| now + wait);
                    }
                    Some(Problem::Unreadable(reason))
                }
                Sighting::Blocked(reason) => Some(Problem::Blocked(reason)),
                Sighting::UpToDate => {
                    library.applied_sesno = library.applied_sesno.max(library.file_sesno);
                    library.reached = true;
                    None
                }
                Sighting::Queued | Sighting::Parked => None,
            };
            if library.target_sesno > 0 && library.applied_sesno >= library.target_sesno {
                library.reached = true;
            }
        }
        if !full {
            return self.unblocked_unreadable_dbnums();
        }
        if reported {
            self.seeded = true;
            self.sweep_problem = None;
        }
        // 上一轮读不出、这一轮整面重扫里连文件都没见到的库（文件被拿走了、目录不可达）：退避到期了就照样算一次读不出。
        // 不算的话它约的那一轮重试永远「到期」——没人再报它，次数不长、到期时刻不挪——worker 会一圈接一圈地重扫。
        for library in self.libraries.values_mut() {
            if sighted_now.contains(&library.dbnum)
                || !matches!(library.problem, Some(Problem::Unreadable(_)))
            {
                continue;
            }
            if library.unreadable_streak < PARK_AFTER
                && library.unreadable_next_at.is_some_and(|at| now >= at)
            {
                library.unreadable_streak += 1;
                library.unreadable_next_at =
                    retry_backoff(library.unreadable_streak).map(|wait| now + wait);
            }
        }
        // 这一轮整面重扫用掉了在等的那次重试。还有读不出的（没到停的次数）就按它们各自的到期时刻约下一次——约的是
        // 记数那一刻定下的时刻，不是「这一轮重扫之后再等多久」：紧跟着的别的重扫不会把它往后拖。数据批次失败的重试由
        // worker 记失败时按库另约（[`Self::note_failed`]），不在这里动。
        self.retry_in_flight = false;
        self.unreadable_due = self.transient_retry_at();
        self.unblocked_unreadable_dbnums()
    }

    fn unblocked_unreadable_dbnums(&self) -> Vec<u32> {
        self.libraries
            .values()
            .filter(|library| {
                matches!(library.problem, Some(Problem::Unreadable(_)))
                    && (library.reached || library.unreadable_streak >= PARK_AFTER)
            })
            .map(|library| library.dbnum)
            .collect()
    }

    fn note_applied(&mut self, dbnum: u32, applied_sesno: i32) {
        // 入库成了：这个库约过的重试重扫作罢。
        self.failed_due.remove(&dbnum);
        let Some(library) = self.libraries.get_mut(&dbnum) else {
            return;
        };
        library.applied_sesno = applied_sesno;
        library.file_sesno = library.file_sesno.max(applied_sesno);
        library.problem = None;
        // 入库成了就是读出来了（人工重新初始化不经重扫，这里是它唯一的收口）：读不出的次数清零；此前文件一次都没
        // 读出来过、没有目标会话的，目标就是这一次入到的会话。
        library.unreadable_streak = 0;
        library.unreadable_next_at = None;
        if library.target_sesno == 0 {
            library.target_sesno = applied_sesno;
        }
        if applied_sesno >= library.target_sesno {
            library.reached = true;
        }
    }

    /// 逐库算好状态：队列、失败账本、增量同步开关看 `sights`。
    fn rows(&self, sights: &Sights) -> Vec<LibraryRow> {
        rows_of(&self.libraries, sights)
    }
}

fn rows_of(libraries: &BTreeMap<u32, Library>, sights: &Sights) -> Vec<LibraryRow> {
    libraries
        .values()
        .map(|library| {
            let failure = sights.failures.get(&library.dbnum);
            let (state, mut reason) = state_of(
                library,
                sights.rows.get(&library.dbnum).copied(),
                failure,
                sights.paused,
            );
            // 排着（或发现了还没排上）却出不了队：Meta 相此刻被整相阻断挡着。状态还是「在排」，原因里说清被什么挡着。
            let stalled_by = (state == LibraryState::Queued && !library.reached)
                .then(|| sights.phase_blocked.first().cloned())
                .flatten();
            if let Some(blocker) = &stalled_by {
                reason = format!("排着，被阻断挡住出不了队：{blocker}");
            }
            LibraryRow {
                dbnum: library.dbnum,
                db_type: library.db_type.clone(),
                project: library.project.clone(),
                file: library.file.clone(),
                target_sesno: library.target_sesno,
                file_sesno: library.file_sesno,
                applied_sesno: library.applied_sesno,
                state,
                attempts: failure
                    .map_or(0, |failure| failure.streak)
                    .max(library.unreadable_streak),
                reason,
                reached: library.reached,
                startup_member: library.startup_member,
                stalled_by,
            }
        })
        .collect()
}

/// 一个库此刻的状态与一句原因。先看队列与失败账本（它们比上一轮重扫新），再看重扫留下的话。
fn state_of(
    library: &Library,
    row: Option<RowSight>,
    failure: Option<&FailureSight>,
    paused: bool,
) -> (LibraryState, String) {
    if row == Some(RowSight::Running) {
        return (LibraryState::Running, String::new());
    }
    if let Some(failure) = failure.filter(|failure| failure.parked) {
        return (
            LibraryState::Failed,
            format!(
                "入库失败 {} 次，已停止自动重试：{}",
                failure.streak, failure.reason
            ),
        );
    }
    if let Some(row) = row {
        // 入到过目标的库又排了一行，是启动之后文件长出来的会话：听增量同步开关、听挂起，不归启动那一步管。
        if library.reached && (paused || row == RowSight::Held) {
            let why = if paused {
                "增量同步关着，文件的新会话还没入库"
            } else {
                "文件的新会话在等触发（startup_autorun = false）"
            };
            return (LibraryState::Behind, why.to_string());
        }
        return (LibraryState::Queued, String::new());
    }
    if let Some(failure) = failure {
        return (
            LibraryState::Retrying,
            format!("第 {} 次失败，等自动重试：{}", failure.streak, failure.reason),
        );
    }
    match &library.problem {
        Some(Problem::Unreadable(reason)) => {
            // 连着读不出不到 [`PARK_AFTER`] 轮整面重扫的算「等自动重试」：文件被占用、共享盘抖一下都是这个样子，下一轮
            // 多半就读出来了。还没入到目标的库按 10 秒、30 秒补重扫；入到过目标的等周期对账那一拍，这期间不改结论。
            let streak = library.unreadable_streak;
            if streak < PARK_AFTER {
                return (
                    LibraryState::Retrying,
                    format!("第 {} 次读不出，等自动重试：{reason}", streak.max(1)),
                );
            }
            return (
                LibraryState::Unreadable,
                format!("连着 {streak} 次读不出：{reason}"),
            );
        }
        Some(Problem::Blocked(reason)) => return (LibraryState::Failed, reason.clone()),
        None => {}
    }
    if library.applied_sesno >= library.file_sesno && library.reached {
        return (LibraryState::Current, String::new());
    }
    if library.reached {
        return (
            LibraryState::Behind,
            "文件的新会话还没入库".to_string(),
        );
    }
    (LibraryState::Queued, "已发现，等入队".to_string())
}

/// 启动那一步该不该出结论。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Settle {
    /// 还要等：在等什么。
    Wait(String),
    Now,
}

fn name_of(row: &LibraryRow) -> String {
    format!("{} {}（{}）", row.db_type, row.dbnum, row.state.as_str())
}

/// `retry_scheduled` = 有一轮自动重试的重扫在等或正在扫；`unidentified` = 读不出头的系统库文件。在排、在跑的库一直等；
/// 「等自动重试」的库、读不出头的文件、排着却被阻断挡住出不了队的库，只在真有重试在等时才等——没有了（次数用完、或
/// 那一轮重扫没扫成）就出结论：等下去不会有人再动它们，启动不该为此干等到上限。
fn settle_decision(
    seeded: bool,
    sweep_problem: Option<&str>,
    rows: &[LibraryRow],
    retry_scheduled: bool,
    unidentified: &[String],
    waited: Duration,
    cap: Duration,
) -> Settle {
    if waited >= cap {
        return Settle::Now;
    }
    if !seeded {
        if retry_scheduled {
            // 一个库都没扫到（目录清单读不出之类），但约了重试：等那一轮。
            return Settle::Wait("首轮重扫没扫到必备数据库，等自动重试".to_string());
        }
        // 首轮重扫明确没扫成：等下去不会变，直接出结论，原因就是重扫那句话。
        return if sweep_problem.is_some() {
            Settle::Now
        } else {
            Settle::Wait("首轮重扫还没报账".to_string())
        };
    }
    let mut waiting = rows
        .iter()
        .filter(|row| row.startup_member && !row.reached && row.state.in_progress())
        .filter(|row| {
            retry_scheduled
                || !(row.state == LibraryState::Retrying || row.stalled_by.is_some())
        })
        .map(name_of)
        .collect::<Vec<_>>();
    if retry_scheduled && !unidentified.is_empty() {
        waiting.push(format!(
            "系统库文件 {} 读不出头，等自动重试",
            unidentified.join("、")
        ));
    }
    if waiting.is_empty() {
        Settle::Now
    } else {
        Settle::Wait(waiting.join("、"))
    }
}

/// 结论与一句原因。`settled` = 启动那一步出过结论；没出之前一律是 `loading`。
fn verdict_of(
    settled: bool,
    sweep_problem: Option<&str>,
    unidentified: &[String],
    rows: &[LibraryRow],
) -> (Verdict, String) {
    if !settled {
        let mut waiting = rows
            .iter()
            .filter(|row| row.state.in_progress())
            .map(name_of)
            .collect::<Vec<_>>();
        // 认不出库号的系统库文件不在逐库的行里，在这里点名：不然等重试的那几十秒里看不出在等什么。
        waiting.extend(
            unidentified
                .iter()
                .map(|name| format!("系统库文件 {name} 读不出头")),
        );
        // 排着却出不了队：说清被什么挡着（一句就够，逐库的行里各有原话）。
        if let Some(blocker) = rows.iter().find_map(|row| row.stalled_by.as_ref()) {
            waiting.push(format!("入库被阻断挡住（{blocker}）"));
        }
        let reason = if waiting.is_empty() {
            "等首轮重扫".to_string()
        } else {
            format!("还在入库：{}", waiting.join("、"))
        };
        return (Verdict::Loading, reason);
    }
    let mut reasons = Vec::new();
    if rows.is_empty() {
        reasons.push(
            sweep_problem
                .unwrap_or("没有扫到任何必备数据库文件（SYST 等）")
                .to_string(),
        );
    }
    for name in unidentified {
        reasons.push(format!("系统库文件读不出头：{name}"));
    }
    // 排着却被阻断挡住出不了队的库归成一句：一条阻断常常挡住十几个库，逐个说一遍反而找不着那句要紧的。
    let stalled = rows
        .iter()
        .filter(|row| row.startup_member && !row.reached && row.stalled_by.is_some())
        .collect::<Vec<_>>();
    if let Some(blocker) = stalled.first().and_then(|row| row.stalled_by.as_ref()) {
        const NAMED: usize = 6;
        let names = stalled
            .iter()
            .take(NAMED)
            .map(|row| format!("{} {}", row.db_type, row.dbnum))
            .collect::<Vec<_>>()
            .join("、");
        let more = if stalled.len() > NAMED { " 等" } else { "" };
        reasons.push(format!(
            "{} 个库排着入不了库（{names}{more}），被阻断挡住：{blocker}",
            stalled.len()
        ));
    }
    for row in rows {
        if row.state.is_problem() {
            reasons.push(format!("{} {}：{}", row.db_type, row.dbnum, row.reason));
        } else if row.startup_member && !row.reached && row.stalled_by.is_none() {
            let state = if row.reason.is_empty() {
                row.state.as_str().to_string()
            } else {
                format!("{}：{}", row.state.as_str(), row.reason)
            };
            reasons.push(if row.target_sesno > 0 {
                format!(
                    "{} {} 还没入到会话 {}（库里 {}，{state}）",
                    row.db_type, row.dbnum, row.target_sesno, row.applied_sesno
                )
            } else {
                // 文件一次都没读出来过：不知道该入到哪个会话。
                format!("{} {} 还没入库（{state}）", row.db_type, row.dbnum)
            });
        }
    }
    if reasons.is_empty() {
        (Verdict::Ready, String::new())
    } else {
        (Verdict::Failed, reasons.join("；"))
    }
}

static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();

fn book() -> MutexGuard<'static, Book> {
    BOOK.get_or_init(|| Mutex::new(Book::default()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 启动主线在 Web 服务应答之前调：`/health` 从第一次应答起就是 `loading`，不会先报一段「不适用」；从这一刻到
/// 出结论，排出来的 Meta 行都算「启动必做」。
pub(crate) fn begin_startup() {
    let mut book = book();
    if book.startup.is_none() {
        book.startup = Some(Startup::default());
        book.off_reason = None;
    }
}

/// 读透形态不入库：这一步不适用，把为什么记下来给 `/health`。
pub(crate) fn mark_not_applicable(reason: &str) {
    let mut book = book();
    book.startup = None;
    book.off_reason = Some(reason.to_string());
}

/// 启动那一步开了账、还没出结论。
pub(crate) fn startup_pending() -> bool {
    book().pending()
}

/// 重扫排出来的这一行算不算「启动必做」：启动那一步还没出结论（`pending` = [`startup_pending`]），而且是 Meta 相的行。
/// 出了结论以后新排的 Meta 行不算，照原来的规矩（首载放行、人工重新初始化放行、增量窗口听开关）；设计库、目录库
/// 的行什么时候都不算。不走启动主线的进程 `pending` 恒为假。
pub(crate) fn is_startup_must(pending: bool, phase: DataPhase) -> bool {
    pending && phase == DataPhase::Meta
}

/// 一轮重扫看到的 Meta 文件。`full` = 整面重扫（子集补扫只更新它看到的那几个库）。
/// `unidentified` = 头读不出、认不出库号的主项目系统库文件。
///
/// `blocked` = 这一轮结束时挡着 Meta 相的整相阻断（原话）：有候选文件连头都读不出、目录清单读不出、同号多文件……挡着的时候
/// 这一相的行一条都出不了队，所以也按 10 秒、30 秒各重扫一次；仍然挡着，启动那一步就出结论，不干等到上限。
/// 返回本轮已耗尽自动重试（或已达标）的读不出必备库号：调用方据此摘除它们的 Meta 阶段阻断，避免拖死后续阶段与部署。
pub(crate) fn record_sweep(
    full: bool,
    observations: Vec<Observation>,
    unidentified: Vec<String>,
    blocked: Vec<String>,
) -> Vec<u32> {
    let now = Instant::now();
    let mut book = book();
    book.note_blocked(full, blocked, now);
    book.record_sweep(full, observations, unidentified, now)
}

/// 一轮重扫没扫成（解不出执行范围、目录枚举失败）。交给它的那次重试就此作罢，读不出的那一拨也不再约：扫不成的
/// 重扫不会把谁重新排上，也读不了谁的文件头。退避还没到期的失败库照旧等各自的那一轮。
pub(crate) fn record_sweep_failure(reason: String) {
    let mut book = book();
    book.sweep_problem = Some(reason);
    book.retry_in_flight = false;
    book.unreadable_due = None;
}

/// 启动时把水位登记表里的必备数据库告诉这本账（文件路径 → 身份）。不是必备数据类型的、没有文件路径的不记。
pub(crate) fn seed_known(known: impl IntoIterator<Item = (String, KnownLibrary)>) {
    book().seed_known(known);
}

/// 这个路径上的文件是不是上一次运行登记过的必备数据库。重扫在文件头读不出时问。
pub(crate) fn known_at(path: &std::path::Path) -> Option<KnownLibrary> {
    book().known_at(&path.to_string_lossy())
}

/// 一个必备数据库的数据批次失败了、失败账本上还没到停跑的次数：约一轮退避到期后的重扫（第 1 次失败后 10 秒、
/// 第 2 次后 30 秒）把它重新排上。调用方（`batch_worker::note_batch_failure`）只在 Meta 相的那一臂里调。
pub(crate) fn note_failed(dbnum: u32, streak: u32) {
    book().note_failed(dbnum, streak, Instant::now());
}

/// worker 主循环问：重试的重扫到期了没有。到期只答一次「是」，调用方要接着做那一轮整面重扫，做完调
/// [`retry_lap_done`]。
pub(crate) fn take_due_retry() -> bool {
    book().take_due_retry(Instant::now())
}

/// worker 做完了到期的那一轮重扫所在的那一圈（重扫成没成都调）。
pub(crate) fn retry_lap_done() {
    book().retry_lap_done();
}

/// 离下一轮重试的重扫还有多久（worker 据此定这一圈最多睡多久）；没有在等的是 `None`。
pub(crate) fn retry_wait() -> Option<Duration> {
    book().retry_wait(Instant::now())
}

/// 一个数据批次收口了：这个库应用到了 `applied_sesno`。不在账上的库（设计库）什么都不做。
pub(crate) fn note_applied(dbnum: u32, applied_sesno: i32) {
    book().note_applied(dbnum, applied_sesno);
}

/// 取账的一份拷贝。队列与失败账本各有自己的锁，算状态时不拿着这把锁去拿它们。
struct BookCopy {
    /// 开了账：本进程走启动主线，而且不是读透形态。
    opened: bool,
    settled: Option<Settled>,
    off_reason: Option<String>,
    seeded: bool,
    sweep_problem: Option<String>,
    unidentified: Vec<String>,
    unidentified_streak: u32,
    libraries: BTreeMap<u32, Library>,
    retry_scheduled: bool,
}

fn copy_book() -> BookCopy {
    let book = book();
    BookCopy {
        opened: book.startup.is_some(),
        settled: book
            .startup
            .as_ref()
            .and_then(|startup| startup.settled.clone()),
        off_reason: book.off_reason.clone(),
        seeded: book.seeded,
        sweep_problem: book.sweep_problem.clone(),
        unidentified: book.unidentified.clone(),
        unidentified_streak: book.unidentified_streak,
        libraries: book.libraries.clone(),
        retry_scheduled: book.retry_scheduled(),
    }
}

impl BookCopy {
    fn rows(&self, sights: &Sights) -> Vec<LibraryRow> {
        rows_of(&self.libraries, sights)
    }
}

/// 此刻的队列、失败账本与增量同步开关。
fn live_sights(libraries: &BTreeMap<u32, Library>) -> Sights {
    let scheduler = crate::data_interface::batch_scheduler::BatchScheduler::global();
    let mut rows: BTreeMap<u32, RowSight> = BTreeMap::new();
    for row in scheduler.snapshot() {
        if !libraries.contains_key(&row.dbnum) {
            continue;
        }
        let sight = match row.state {
            "running" => RowSight::Running,
            "held" => RowSight::Held,
            _ => RowSight::Queued,
        };
        let have = rows.entry(row.dbnum).or_insert(sight);
        if sight == RowSight::Running {
            *have = sight;
        }
    }
    let failures = libraries
        .values()
        .filter_map(|library| {
            crate::data_interface::batch_worker::peek_batch_failure(
                library.dbnum,
                library.file_sesno,
            )
            .map(|peek| {
                (
                    library.dbnum,
                    FailureSight {
                        streak: peek.streak,
                        parked: peek.parked,
                        reason: peek.last_reason,
                    },
                )
            })
        })
        .collect();
    // Meta 相此刻是不是被整相阻断挡着：问协调器——只有清单状态是 blocked、屏障落在 Meta 相时才算（这时这一相的行
    // 一条都出不了队）。只挡某一个库的阻断（批次失败）不算，那归失败账本说。
    let snapshot = crate::data_interface::initialization_phase::InitializationCoordinator::global()
        .snapshot();
    let phase_blocked = if snapshot.status == "blocked"
        && snapshot.current_phase == Some(DataPhase::Meta.as_str())
    {
        snapshot
            .blocked_by
            .iter()
            .filter(|blocker| blocker.phase == DataPhase::Meta && blocker.blocks_whole_phase())
            .map(|blocker| blocker.message.clone())
            .collect()
    } else {
        Vec::new()
    };
    Sights {
        rows,
        failures,
        paused: scheduler.is_paused(),
        phase_blocked,
    }
}

/// 启动主线问一次的回答。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupPoll {
    /// 没开账（读透形态或不走启动主线）。
    NotApplicable,
    /// 还要等：在等什么。
    Waiting(String),
    /// 出结论了（只会是 `ready` 或 `failed`）。
    Settled {
        verdict: Verdict,
        reason: String,
        waited: Duration,
        libraries: usize,
    },
}

/// 启动等待的上限：缺省 [`STARTUP_WAIT_CAP_SECS`]，环境变量 [`STARTUP_WAIT_CAP_ENV`] 可改。
pub(crate) fn startup_wait_cap() -> Duration {
    let secs = std::env::var(STARTUP_WAIT_CAP_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(STARTUP_WAIT_CAP_SECS);
    Duration::from_secs(secs)
}

/// 启动主线轮询：该出结论时就地记下（只记一次），之后排出来的 Meta 行不再算「启动必做」。
pub(crate) fn poll_startup(cap: Duration) -> StartupPoll {
    let Some(began) = book().wait_began(Instant::now()) else {
        return StartupPoll::NotApplicable;
    };
    let copy = copy_book();
    let sights = live_sights(&copy.libraries);
    let rows = copy.rows(&sights);
    let waited = began.elapsed();
    if copy.settled.is_none() {
        match settle_decision(
            copy.seeded,
            copy.sweep_problem.as_deref(),
            &rows,
            copy.retry_scheduled,
            &copy.unidentified,
            waited,
            cap,
        ) {
            Settle::Wait(what) => return StartupPoll::Waiting(what),
            Settle::Now => {
                let mut book = book();
                if let Some(startup) = book.startup.as_mut()
                    && startup.settled.is_none()
                {
                    startup.settled = Some(Settled {
                        at: chrono::Local::now().to_rfc3339(),
                        waited_ms: waited.as_millis().min(u128::from(u64::MAX)) as u64,
                    });
                }
            }
        }
    }
    let (verdict, reason) = verdict_of(
        true,
        copy.sweep_problem.as_deref(),
        &copy.unidentified,
        &rows,
    );
    StartupPoll::Settled {
        verdict,
        reason,
        waited,
        libraries: rows.len(),
    }
}

/// `/health.essential_data`。只读进程内的账，不读文件、不查库。
pub fn health() -> serde_json::Value {
    let copy = copy_book();
    if !copy.opened {
        return serde_json::json!({
            "verdict": Verdict::Off.as_str(),
            "reason": copy
                .off_reason
                .unwrap_or_else(|| "本进程没有走启动主线".to_string()),
        });
    }
    let sights = live_sights(&copy.libraries);
    let rows = copy.rows(&sights);
    let (verdict, reason) = verdict_of(
        copy.settled.is_some(),
        copy.sweep_problem.as_deref(),
        &copy.unidentified,
        &rows,
    );
    health_of(
        verdict,
        &reason,
        copy.settled.as_ref(),
        &rows,
        &copy.unidentified,
        copy.unidentified_streak,
    )
}

/// `unidentified` / `unidentified_attempts`：头读不出、认不出库号的系统库文件和它们试了几次。它们不在逐库的行里（没有
/// 库号），另出一格 `unreadable_files`；没有这样的文件时是空数组。
fn health_of(
    verdict: Verdict,
    reason: &str,
    settled: Option<&Settled>,
    rows: &[LibraryRow],
    unidentified: &[String],
    unidentified_attempts: u32,
) -> serde_json::Value {
    let count = |wanted: fn(&LibraryRow) -> bool| rows.iter().filter(|row| wanted(row)).count();
    let unreadable_files = unidentified
        .iter()
        .map(|file| serde_json::json!({ "file": file, "attempts": unidentified_attempts }))
        .collect::<Vec<_>>();
    serde_json::json!({
        "verdict": verdict.as_str(),
        "reason": reason,
        "settled_at": settled.map(|settled| settled.at.clone()),
        "waited_ms": settled.map(|settled| settled.waited_ms),
        "total": rows.len(),
        "reached": count(|row| row.reached),
        "failed": count(|row| row.state.is_problem()),
        "behind": count(|row| row.state == LibraryState::Behind),
        "libraries": rows,
        "unreadable_files": unreadable_files,
    })
}

/// `/health` 要不要把这一格记进 `blocking_conditions`：已改为永不阻断（`false`）。
/// 失败的必备库仍会完整呈现在 `/health.essential_data`（`verdict: "failed"` 与完整 `reason`）并落盘
/// `logs/batch-failures-*.jsonl`，但只跳过并记录日志，不把 `/health.status` 拉成 `degraded`、不阻断后续部署。
pub fn blocks_health(_health: &serde_json::Value) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(dbnum: u32, db_type: &str, file_sesno: i32, sighting: Sighting) -> Observation {
        Observation {
            dbnum,
            db_type: db_type.to_string(),
            project: "AvevaMarineSample".to_string(),
            file: format!("ams{dbnum}"),
            file_sesno: Some(file_sesno),
            applied_sesno: match sighting {
                Sighting::UpToDate => Some(file_sesno),
                _ => None,
            },
            sighting,
        }
    }

    fn swept(observations: Vec<Observation>) -> Book {
        let mut book = Book::default();
        book.record_sweep(true, observations, Vec::new(), Instant::now());
        book
    }

    fn state_in(book: &Book, sights: &Sights, dbnum: u32) -> (LibraryState, String) {
        let row = book
            .rows(sights)
            .into_iter()
            .find(|row| row.dbnum == dbnum)
            .expect("在册");
        (row.state, row.reason)
    }

    fn sights(rows: &[(u32, RowSight)], failures: &[(u32, u32, bool)], paused: bool) -> Sights {
        Sights {
            rows: rows.iter().copied().collect(),
            failures: failures
                .iter()
                .map(|(dbnum, streak, parked)| {
                    (
                        *dbnum,
                        FailureSight {
                            streak: *streak,
                            parked: *parked,
                            reason: "文件被占用".to_string(),
                        },
                    )
                })
                .collect(),
            paused,
            phase_blocked: Vec::new(),
        }
    }

    /// 真机对照里查出来的：工程目录里有一个候选库文件连头都读不出（被别的程序占着）时，重扫给 Meta 相挂一条挡整相的阻断——
    /// 这一相的行都排着，一条也出不了队。排着不等于在动：按 10 秒、30 秒各重扫一次，这期间等着；次数用完还挡着就出结论
    /// （不干等到 15 分钟的上限），原因归成一句：几个库被哪条阻断挡住。阻断没了，行正常出队，一切照常。
    #[test]
    fn rows_stalled_behind_a_whole_phase_blocker_are_retried_then_settled_not_waited_to_the_cap() {
        let blocker = "候选数据库头不可读: D:\\p\\ams000\\amscom".to_string();
        let found = || {
            vec![
                seen(8191, "SYST", 1512, Sighting::Queued),
                seen(5100, "DICT", 27, Sighting::Queued),
            ]
        };
        let cap = Duration::from_secs(900);
        let soon = Duration::from_secs(5);
        let t0 = Instant::now();
        let mut book = opened();
        book.note_blocked(true, vec![blocker.clone()], t0);
        book.record_sweep(true, found(), Vec::new(), t0);
        assert_eq!(book.retry_wait(t0), Some(Duration::from_secs(10)), "被挡着、又有库没入到：10 秒后重扫");

        // 队列里两行都排着；协调器说 Meta 相被挡着。
        let mut live = sights(&[(8191, RowSight::Queued), (5100, RowSight::Queued)], &[], false);
        live.phase_blocked = vec![blocker.clone()];
        let rows = book.rows(&live);
        assert!(rows.iter().all(|row| row.state == LibraryState::Queued));
        assert!(
            rows.iter().all(|row| row.reason.contains("被阻断挡住出不了队") && row.reason.contains("amscom")),
            "逐库的原因里说清被什么挡着: {rows:?}"
        );
        match settle_decision(true, None, &rows, book.retry_scheduled(), &[], soon, cap) {
            Settle::Wait(what) => assert!(what.contains("SYST 8191"), "{what}"),
            Settle::Now => panic!("重试还在等，不该出结论"),
        }
        let (verdict, why) = verdict_of(false, None, &[], &rows);
        assert_eq!(verdict, Verdict::Loading);
        assert!(why.contains("入库被阻断挡住") && why.contains("amscom"), "{why}");

        // 紧跟着的别的重扫不记数；到期的两轮各记一次，第 3 次以后不再约。
        book.note_blocked(true, vec![blocker.clone()], t0 + Duration::from_secs(2));
        book.record_sweep(true, found(), Vec::new(), t0 + Duration::from_secs(2));
        assert_eq!(book.blocked_streak, 1);
        let t1 = t0 + Duration::from_secs(10);
        assert!(book.take_due_retry(t1));
        book.note_blocked(true, vec![blocker.clone()], t1);
        book.record_sweep(true, found(), Vec::new(), t1);
        assert_eq!(book.retry_wait(t1), Some(Duration::from_secs(30)));
        let t2 = t1 + Duration::from_secs(30);
        assert!(book.take_due_retry(t2));
        book.note_blocked(true, vec![blocker.clone()], t2);
        book.record_sweep(true, found(), Vec::new(), t2);
        assert_eq!(book.blocked_streak, 3);
        assert!(!book.retry_scheduled(), "次数用完：不再约");

        // 没有重试在等了，行还排着、还挡着：出结论，不等到上限。
        let rows = book.rows(&live);
        assert_eq!(
            settle_decision(true, None, &rows, book.retry_scheduled(), &[], soon, cap),
            Settle::Now
        );
        let (verdict, why) = verdict_of(true, None, &[], &rows);
        assert_eq!(verdict, Verdict::Failed);
        assert!(
            why.contains("2 个库排着入不了库（DICT 5100、SYST 8191），被阻断挡住：候选数据库头不可读"),
            "归成一句，点名是哪几个库、被什么挡住: {why}"
        );
        assert!(!why.contains("还没入到会话"), "被挡住的库不再逐个说一遍: {why}");

        // 没被挡着时（协调器说没有整相阻断），排着的行就是在动：照旧等。
        let moving = sights(&[(8191, RowSight::Queued), (5100, RowSight::Queued)], &[], false);
        assert!(matches!(
            settle_decision(true, None, &book.rows(&moving), false, &[], soon, cap),
            Settle::Wait(_)
        ));

        // 阻断没了（文件放开了）：清零。
        book.note_blocked(true, Vec::new(), t2 + Duration::from_secs(1));
        assert_eq!((book.blocked_streak, book.blocked_next_at), (0, None));
        // 子集补扫看不到全貌：不动这一格。
        book.note_blocked(false, vec![blocker.clone()], t2 + Duration::from_secs(2));
        assert!(book.blocked.is_empty());

        // 库都入到了目标的站点（重启）：这条阻断挡的是别的库，不归这本账约重试，也不改结论。
        let mut loaded = opened();
        loaded.note_blocked(true, vec![blocker.clone()], t0);
        loaded.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], Vec::new(), t0);
        assert_eq!(loaded.retry_wait(t0), None);
        let mut blocked_live = Sights::default();
        blocked_live.phase_blocked = vec![blocker.clone()];
        let rows = loaded.rows(&blocked_live);
        assert_eq!(rows[0].state, LibraryState::Current);
        assert_eq!(verdict_of(true, None, &[], &rows).0, Verdict::Ready);

        // 一个库都没扫到（目录清单读不出）但有整相阻断：也约重试，约着的时候不出结论。
        let mut empty = opened();
        empty.note_blocked(true, vec!["目录清单不可读 D:\\p\\ams000: 拒绝访问".to_string()], t0);
        empty.record_sweep(true, Vec::new(), Vec::new(), t0);
        assert!(!empty.seeded && empty.sweep_problem.is_some());
        assert_eq!(empty.retry_wait(t0), Some(Duration::from_secs(10)));
        assert!(matches!(
            settle_decision(false, empty.sweep_problem.as_deref(), &[], empty.retry_scheduled(), &[], soon, cap),
            Settle::Wait(_)
        ));
        assert_eq!(
            settle_decision(false, empty.sweep_problem.as_deref(), &[], false, &[], soon, cap),
            Settle::Now,
            "重试用完还是一个库都扫不到：出结论"
        );
    }

    #[test]
    fn only_meta_types_are_essential_and_other_files_are_not_recorded() {
        for db_type in ["SYST", "dict", "COMM", "MISC", "GLB", "GLOB"] {
            assert!(is_essential_type(db_type), "{db_type}");
        }
        for db_type in ["DESI", "CATA", "ISOD", "PROP"] {
            assert!(!is_essential_type(db_type), "{db_type}");
        }
        let mut recorded = Vec::new();
        sighted(&mut recorded, "DESI", 7997, "p", "ams7997", Some(40), None, Sighting::Queued);
        sighted(&mut recorded, "syst", 8191, "p", "amssys", Some(1512), None, Sighting::Queued);
        assert_eq!(recorded.len(), 1);
        assert_eq!((recorded[0].dbnum, recorded[0].db_type.as_str()), (8191, "SYST"));
    }

    #[test]
    fn a_library_reads_as_one_of_seven_states() {
        let book = swept(vec![
            seen(1, "SYST", 10, Sighting::UpToDate),
            seen(2, "DICT", 10, Sighting::Queued),
            seen(3, "COMM", 10, Sighting::Queued),
            seen(4, "MISC", 10, Sighting::Queued),
            seen(5, "GLB", 10, Sighting::Parked),
            Observation {
                file_sesno: None,
                ..seen(6, "GLOB", 0, Sighting::Unreadable("最新会话号读取失败".to_string()))
            },
            seen(7, "DICT", 10, Sighting::Blocked("同号多文件".to_string())),
        ]);
        let live = sights(
            &[(2, RowSight::Queued), (3, RowSight::Running)],
            &[(4, 1, false), (5, 3, true)],
            false,
        );
        assert_eq!(state_in(&book, &live, 1).0, LibraryState::Current);
        assert_eq!(state_in(&book, &live, 2).0, LibraryState::Queued);
        assert_eq!(state_in(&book, &live, 3).0, LibraryState::Running);
        let (retrying, why) = state_in(&book, &live, 4);
        assert_eq!(retrying, LibraryState::Retrying);
        assert!(why.contains("第 1 次失败") && why.contains("文件被占用"), "{why}");
        let (failed, why) = state_in(&book, &live, 5);
        assert_eq!(failed, LibraryState::Failed);
        assert!(why.contains("失败 3 次") && why.contains("已停止自动重试"), "{why}");
        // 读不出的头两轮整面重扫算「等自动重试」，连着第三轮才是读不出。
        let unreadable = || Observation {
            file_sesno: None,
            ..seen(6, "GLOB", 0, Sighting::Unreadable("最新会话号读取失败".to_string()))
        };
        let (waiting, why) = state_in(&book, &live, 6);
        assert_eq!(waiting, LibraryState::Retrying);
        assert!(why.contains("第 1 次读不出") && why.contains("最新会话号读取失败"), "{why}");
        let mut stuck = swept(vec![unreadable()]);
        let later = Instant::now();
        stuck.record_sweep(true, vec![unreadable()], Vec::new(), later + Duration::from_secs(11));
        stuck.record_sweep(true, vec![unreadable()], Vec::new(), later + Duration::from_secs(42));
        assert_eq!(
            state_in(&stuck, &live, 6),
            (LibraryState::Unreadable, "连着 3 次读不出：最新会话号读取失败".to_string())
        );
        assert_eq!(
            state_in(&book, &live, 7),
            (LibraryState::Failed, "同号多文件".to_string())
        );

        // 第七种：入到过目标，文件又长了，增量同步关着。
        let mut later = swept(vec![seen(1, "SYST", 10, Sighting::UpToDate)]);
        later.record_sweep(false, vec![seen(1, "SYST", 12, Sighting::Queued)], Vec::new(), Instant::now());
        let paused = sights(&[(1, RowSight::Queued)], &[], true);
        let (behind, why) = state_in(&later, &paused, 1);
        assert_eq!(behind, LibraryState::Behind);
        assert!(why.contains("增量同步关着"), "{why}");
        // 同一行在增量同步开着时只是在排。
        let open = sights(&[(1, RowSight::Queued)], &[], false);
        assert_eq!(state_in(&later, &open, 1).0, LibraryState::Queued);
    }

    #[test]
    fn the_target_is_the_file_session_first_seen_and_reaching_it_sticks() {
        let mut book = swept(vec![seen(8191, "SYST", 1512, Sighting::Queued)]);
        let idle = Sights::default();
        assert_eq!(state_in(&book, &idle, 8191).0, LibraryState::Queued, "发现了，等入队");
        book.note_applied(8191, 1512);
        assert_eq!(state_in(&book, &idle, 8191).0, LibraryState::Current);
        // 启动之后文件又长了：目标不动，仍算入到过。
        book.record_sweep(true, vec![seen(8191, "SYST", 1520, Sighting::Queued)], Vec::new(), Instant::now());
        let row = &book.rows(&idle)[0];
        assert_eq!((row.target_sesno, row.file_sesno, row.applied_sesno), (1512, 1520, 1512));
        assert!(row.reached);
        assert_eq!(row.state, LibraryState::Behind);
        // 应用到比目标旧的会话不算入到。
        let mut short = swept(vec![seen(8191, "SYST", 1512, Sighting::Queued)]);
        short.note_applied(8191, 1500);
        assert!(!short.rows(&idle)[0].reached);
        // 不在账上的库（设计库）收口不动这本账。
        short.note_applied(7997, 40);
        assert_eq!(short.libraries.len(), 1);
    }

    #[test]
    fn the_startup_step_settles_when_nothing_is_still_moving_or_the_cap_is_hit() {
        let cap = Duration::from_secs(900);
        let soon = Duration::from_secs(5);
        // 首轮重扫没报账：等。
        assert_eq!(
            settle_decision(false, None, &[], false, &[], soon, cap),
            Settle::Wait("首轮重扫还没报账".to_string())
        );
        // 首轮重扫明确没扫成：不等。
        assert_eq!(settle_decision(false, Some("解不出执行范围"), &[], false, &[], soon, cap), Settle::Now);

        let book = swept(vec![
            seen(1, "SYST", 10, Sighting::Queued),
            seen(2, "DICT", 10, Sighting::UpToDate),
            seen(3, "COMM", 10, Sighting::Parked),
        ]);
        // 有库在排、在跑、在等重试：等，并说出是谁。
        for live in [
            sights(&[(1, RowSight::Queued)], &[(3, 3, true)], false),
            sights(&[(1, RowSight::Running)], &[(3, 3, true)], true),
            sights(&[], &[(1, 1, false), (3, 3, true)], false),
        ] {
            // 第三种（等重试）要真有一轮重试的重扫在等，所以这里一律按「有」算。
            match settle_decision(true, None, &book.rows(&live), true, &[], soon, cap) {
                Settle::Wait(what) => assert!(what.contains("SYST 1"), "{what}"),
                Settle::Now => panic!("还有库在动，不该出结论"),
            }
        }
        // 失败过、账本上还没停，可没有任何重试在等：等下去不会有人再排它，出结论。
        let orphan = sights(&[], &[(1, 1, false), (3, 3, true)], false);
        assert_eq!(
            settle_decision(true, None, &book.rows(&orphan), false, &[], soon, cap),
            Settle::Now
        );
        // 剩下的都不会再动（入完了的、停跑了的）：出结论。
        let mut done = swept(vec![
            seen(1, "SYST", 10, Sighting::Queued),
            seen(3, "COMM", 10, Sighting::Parked),
        ]);
        done.note_applied(1, 10);
        let live = sights(&[], &[(3, 3, true)], false);
        assert_eq!(settle_decision(true, None, &done.rows(&live), false, &[], soon, cap), Settle::Now);
        // 系统库文件读不出头：有重试在等就等，并说出是哪个文件；没有就出结论。
        let unidentified = ["amscom".to_string()];
        match settle_decision(true, None, &done.rows(&live), true, &unidentified, soon, cap) {
            Settle::Wait(what) => assert!(what.contains("amscom") && what.contains("等自动重试"), "{what}"),
            Settle::Now => panic!("重试还在等，不该出结论"),
        }
        assert_eq!(
            settle_decision(true, None, &done.rows(&live), false, &unidentified, soon, cap),
            Settle::Now
        );
        // 到上限：不管还有没有在动的，都出结论。
        let stuck = sights(&[(1, RowSight::Queued)], &[], true);
        assert_eq!(settle_decision(true, None, &book.rows(&stuck), false, &[], cap, cap), Settle::Now);
        assert_eq!(settle_decision(false, None, &[], false, &[], cap, cap), Settle::Now);
    }

    #[test]
    fn the_verdict_is_loading_until_settled_then_ready_or_failed_with_names() {
        let mut book = swept(vec![
            seen(8191, "SYST", 1512, Sighting::Queued),
            seen(8190, "DICT", 30, Sighting::UpToDate),
        ]);
        let running = sights(&[(8191, RowSight::Running)], &[], false);
        let (verdict, why) = verdict_of(false, None, &[], &book.rows(&running));
        assert_eq!(verdict, Verdict::Loading);
        assert!(why.contains("SYST 8191"), "{why}");

        // 到上限还没入完：failed，点名是哪个库、卡在什么状态。
        let stuck = sights(&[(8191, RowSight::Queued)], &[], true);
        let (verdict, why) = verdict_of(true, None, &[], &book.rows(&stuck));
        assert_eq!(verdict, Verdict::Failed);
        assert!(why.contains("SYST 8191") && why.contains("1512") && why.contains("queued"), "{why}");

        book.note_applied(8191, 1512);
        let idle = Sights::default();
        assert_eq!(verdict_of(true, None, &[], &book.rows(&idle)), (Verdict::Ready, String::new()));

        // 启动之后文件又长了、增量同步关着没跟：不改 ready。
        book.record_sweep(false, vec![seen(8191, "SYST", 1520, Sighting::Queued)], Vec::new(), Instant::now());
        let paused = sights(&[(8191, RowSight::Queued)], &[], true);
        assert_eq!(verdict_of(true, None, &[], &book.rows(&paused)).0, Verdict::Ready);

        // 启动之后才进范围的库还在入库：不算启动没做完。
        book.record_sweep(false, vec![seen(8189, "DICT", 5, Sighting::Queued)], Vec::new(), Instant::now());
        let late = sights(&[(8189, RowSight::Queued)], &[], false);
        assert_eq!(verdict_of(true, None, &[], &book.rows(&late)).0, Verdict::Ready);

        // 有库停跑、读不出、或系统库文件连头都读不出：failed。
        let parked = sights(&[], &[(8190, 3, true)], false);
        let (verdict, why) = verdict_of(true, None, &[], &book.rows(&parked));
        assert_eq!(verdict, Verdict::Failed);
        assert!(why.contains("DICT 8190") && why.contains("已停止自动重试"), "{why}");
        let (verdict, why) =
            verdict_of(true, None, &["amssys".to_string()], &book.rows(&idle));
        assert_eq!(verdict, Verdict::Failed);
        assert!(why.contains("amssys"), "{why}");

        // 一个库都没扫到：failed，原因就是重扫那句话。
        let (verdict, why) = verdict_of(true, Some("无法确定本期执行范围"), &[], &[]);
        assert_eq!(verdict, Verdict::Failed);
        assert_eq!(why, "无法确定本期执行范围");
    }

    #[test]
    fn a_sweep_that_sees_no_meta_file_is_a_problem_and_a_good_sweep_clears_it() {
        let mut book = Book::default();
        book.record_sweep(true, Vec::new(), Vec::new(), Instant::now());
        assert!(book.sweep_problem.as_deref().is_some_and(|why| why.contains("project_path")));
        assert!(!book.seeded);
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], Vec::new(), Instant::now());
        assert!(book.seeded && book.sweep_problem.is_none());
        // 子集补扫一个文件都没看到不算问题，也不动已经在册的库。
        book.record_sweep(false, Vec::new(), Vec::new(), Instant::now());
        assert!(book.sweep_problem.is_none());
        assert_eq!(book.libraries.len(), 1);
        // 整面重扫报来的「读不出头的系统库文件」每轮整份替换。
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], vec!["amssys".to_string()], Instant::now());
        assert_eq!(book.unidentified, ["amssys"]);
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], Vec::new(), Instant::now());
        assert!(book.unidentified.is_empty());
    }

    #[test]
    fn health_counts_the_libraries_and_only_a_failed_verdict_blocks() {
        let mut book = swept(vec![
            seen(8191, "SYST", 1512, Sighting::UpToDate),
            seen(8190, "DICT", 30, Sighting::Queued),
        ]);
        let live = sights(&[], &[(8190, 3, true)], false);
        let rows = book.rows(&live);
        let (verdict, reason) = verdict_of(true, None, &[], &rows);
        let settled = Settled {
            at: "2026-11-26T17:20:11+08:00".to_string(),
            waited_ms: 10840,
        };
        let failed = health_of(verdict, &reason, Some(&settled), &rows, &[], 0);
        assert_eq!(failed["unreadable_files"], serde_json::json!([]));
        assert_eq!(failed["verdict"], "failed");
        assert_eq!(
            (&failed["total"], &failed["reached"], &failed["failed"], &failed["behind"]),
            (&serde_json::json!(2), &serde_json::json!(1), &serde_json::json!(1), &serde_json::json!(0))
        );
        assert_eq!(failed["waited_ms"], 10840);
        assert_eq!(failed["libraries"][0]["dbnum"], 8190);
        assert_eq!(failed["libraries"][0]["state"], "failed");
        assert_eq!(failed["libraries"][0]["attempts"], 3);
        assert!(failed["libraries"][0].get("reached").is_none(), "内部的格子不出接口");
        assert!(!blocks_health(&failed));

        book.note_applied(8190, 30);
        let rows = book.rows(&Sights::default());
        let (verdict, reason) = verdict_of(true, None, &[], &rows);
        let ready = health_of(verdict, &reason, Some(&settled), &rows, &[], 0);
        assert_eq!(ready["verdict"], "ready");
        assert!(!blocks_health(&ready));
        let (verdict, reason) = verdict_of(false, None, &[], &rows);
        let loading = health_of(verdict, &reason, None, &rows, &["amscom".to_string()], 2);
        assert_eq!(loading["verdict"], "loading");
        assert_eq!(
            loading["unreadable_files"],
            serde_json::json!([{ "file": "amscom", "attempts": 2 }]),
            "认不出库号的系统库文件另出一格：文件名、试了几次"
        );
        assert!(loading["settled_at"].is_null());
        assert!(!blocks_health(&loading), "还在入库不算降级");
        assert!(!blocks_health(&serde_json::json!({"verdict": "off"})));
    }

    fn opened() -> Book {
        Book {
            startup: Some(Startup::default()),
            ..Book::default()
        }
    }

    /// 读不出的库（文件被占用、共享盘抖了一下）在启动那一步出结论之前自动重试两次：第 1 次读不出后 10 秒、第 2 次后
    /// 30 秒各补一轮重扫；这期间它算「等自动重试」，启动那一步等着。第 3 次还读不出就不再约，状态是读不出，结论
    /// failed 并点名。中途读出来了就清零。
    #[test]
    fn an_unreadable_library_is_retried_twice_before_it_counts_as_unreadable() {
        let unreadable = || Observation {
            file_sesno: None,
            ..seen(8190, "COMM", 0, Sighting::Unreadable("文件头读不出".to_string()))
        };
        let idle = Sights::default();
        let cap = Duration::from_secs(900);
        let soon = Duration::from_secs(5);
        let t0 = Instant::now();
        let mut book = opened();

        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate), unreadable()], Vec::new(), t0);
        assert_eq!(book.retry_wait(t0), Some(Duration::from_secs(10)), "第 1 次读不出：10 秒后再扫");
        let (state, why) = state_in(&book, &idle, 8190);
        assert_eq!(state, LibraryState::Retrying);
        assert!(why.contains("第 1 次读不出") && why.contains("文件头读不出"), "{why}");
        assert!(matches!(
            settle_decision(true, None, &book.rows(&idle), book.retry_scheduled(), &[], soon, cap),
            Settle::Wait(_)
        ));
        // 紧跟着的别的整面重扫（SYST 入库后的范围刷新、换阶段）不算「又试了一遍」：次数不动，约好的那一轮也不往后拖。
        // 每轮都算的话，启动头几秒里的三轮重扫就把两次重试用完了，等不到文件被放开。
        let soon_after = t0 + Duration::from_secs(2);
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate), unreadable()], Vec::new(), soon_after);
        assert_eq!(book.libraries[&8190].unreadable_streak, 1);
        assert_eq!(book.retry_wait(soon_after), Some(Duration::from_secs(8)));
        assert!(!book.take_due_retry(t0 + Duration::from_secs(9)), "没到期不交");
        assert!(book.take_due_retry(t0 + Duration::from_secs(10)), "到期交一次");
        assert!(!book.take_due_retry(t0 + Duration::from_secs(11)), "只交一次");
        assert!(book.retry_scheduled(), "那一轮重扫还没报账：仍算有重试在路上，不出结论");
        assert_eq!(state_in(&book, &idle, 8190).0, LibraryState::Retrying);

        let t1 = t0 + Duration::from_secs(11);
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate), unreadable()], Vec::new(), t1);
        assert_eq!(book.retry_wait(t1), Some(Duration::from_secs(30)), "第 2 次读不出：30 秒后再扫");
        assert!(state_in(&book, &idle, 8190).1.contains("第 2 次读不出"));
        // 这时候要是到了上限被迫出结论：点名它还没入库、正在等第几次重试（文件一次都没读出来过，说不出该入到哪个会话）。
        let (verdict, why) = verdict_of(true, None, &[], &book.rows(&idle));
        assert_eq!(verdict, Verdict::Failed);
        assert!(why.contains("COMM 8190 还没入库（retrying：第 2 次读不出"), "{why}");

        let t2 = t1 + Duration::from_secs(31);
        assert!(book.take_due_retry(t2));
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate), unreadable()], Vec::new(), t2);
        assert_eq!(book.retry_wait(t2), None, "第 3 次还读不出：不再约");
        assert!(!book.retry_scheduled());
        let (state, why) = state_in(&book, &idle, 8190);
        assert_eq!(state, LibraryState::Unreadable);
        assert!(why.contains("连着 3 次读不出"), "{why}");
        let rows = book.rows(&idle);
        assert_eq!(rows.iter().find(|row| row.dbnum == 8190).unwrap().attempts, 3);
        assert_eq!(
            settle_decision(true, None, &rows, book.retry_scheduled(), &[], soon, cap),
            Settle::Now
        );
        let (verdict, why) = verdict_of(true, None, &[], &rows);
        assert_eq!(verdict, Verdict::Failed);
        assert!(why.contains("COMM 8190") && why.contains("读不出"), "{why}");

        // 中途读出来了：计数清零，不再约重试。
        let mut healed = opened();
        healed.record_sweep(true, vec![unreadable()], Vec::new(), t0);
        healed.record_sweep(true, vec![seen(8190, "COMM", 1, Sighting::Queued)], Vec::new(), t1);
        assert_eq!(healed.retry_wait(t1), None);
        assert_eq!(healed.libraries[&8190].unreadable_streak, 0);
        assert_eq!(healed.libraries[&8190].target_sesno, 1, "第一次读出来时补上目标");

        // 系统库文件连头都读不出、认不出库号：同样的节奏，第 3 次还读不出就不再约。
        let mut nameless = opened();
        let good = || vec![seen(8191, "SYST", 1512, Sighting::UpToDate)];
        nameless.record_sweep(true, good(), vec!["amscom".to_string()], t0);
        assert_eq!(nameless.retry_wait(t0), Some(Duration::from_secs(10)));
        nameless.record_sweep(true, good(), vec!["amscom".to_string()], t0 + Duration::from_secs(3));
        assert_eq!(nameless.unidentified_streak, 1, "紧跟着的重扫不记数");
        assert_eq!(nameless.retry_wait(t0 + Duration::from_secs(3)), Some(Duration::from_secs(7)));
        let (verdict, why) = verdict_of(false, None, &nameless.unidentified, &nameless.rows(&idle));
        assert_eq!(verdict, Verdict::Loading);
        assert!(why.contains("系统库文件 amscom 读不出头"), "还没出结论时也点名在等哪个文件: {why}");
        nameless.record_sweep(true, good(), vec!["amscom".to_string()], t1);
        assert_eq!(nameless.retry_wait(t1), Some(Duration::from_secs(30)));
        nameless.record_sweep(true, good(), vec!["amscom".to_string()], t2);
        assert_eq!(nameless.retry_wait(t2), None);
        let (verdict, why) = verdict_of(true, None, &nameless.unidentified, &nameless.rows(&idle));
        assert_eq!(verdict, Verdict::Failed);
        assert!(why.contains("amscom"), "{why}");
        // 文件放开了，下一轮整面重扫认得出它：名单清空，计数清零。
        nameless.record_sweep(true, good(), Vec::new(), t2);
        assert_eq!(nameless.unidentified_streak, 0);
    }

    /// 数据批次失败、失败账本上还没到停跑的次数：约一轮退避到期后的重扫（第 1 次 10 秒、第 2 次 30 秒），第 3 次不约
    /// （账本已经判停）。各库各记各的到期时刻：一轮重扫只排得上退避到了期的库，别的库约好的那一轮不能被它冲掉。
    /// 入库成了、或到了停跑的次数，这个库约过的作罢。
    #[test]
    fn a_failed_batch_schedules_a_retry_sweep_until_the_ledger_parks_it() {
        let t0 = Instant::now();
        let both = || {
            vec![
                seen(8191, "SYST", 1512, Sighting::Queued),
                seen(8190, "DICT", 30, Sighting::Queued),
            ]
        };
        let mut book = opened();
        book.record_sweep(true, both(), Vec::new(), t0);
        assert_eq!(book.retry_wait(t0), None, "没失败过不约");

        book.note_failed(8191, 1, t0);
        assert_eq!(book.retry_wait(t0), Some(Duration::from_secs(10)));
        // 另一个库晚 5 秒失败：各记各的，最早到期的还是 8191。
        let t5 = t0 + Duration::from_secs(5);
        book.note_failed(8190, 1, t5);
        assert_eq!(book.retry_wait(t5), Some(Duration::from_secs(5)));

        let t10 = t0 + Duration::from_secs(10);
        assert!(book.take_due_retry(t10), "8191 的退避到期");
        assert!(book.retry_scheduled());
        book.record_sweep(true, both(), Vec::new(), t10);
        assert_eq!(
            book.retry_wait(t10),
            Some(Duration::from_secs(5)),
            "8190 约的那一轮还在等，没被这一轮重扫冲掉"
        );
        assert!(!book.take_due_retry(t10), "8190 还没到期");
        assert!(book.take_due_retry(t0 + Duration::from_secs(15)));
        assert_eq!(book.retry_wait(t0 + Duration::from_secs(15)), None);
        assert!(book.retry_scheduled(), "那一轮重扫还没报账：仍算有重试在路上");
        // 重扫没报账（panic 被隔离了）：worker 那一圈走完时收口，不让它一直挂着。
        book.retry_lap_done();
        assert!(!book.retry_scheduled());

        // 第 2 次失败约 30 秒；第 3 次（账本已经判停）不约，还把这个库约过的撤掉。
        book.note_failed(8191, 2, t10);
        book.note_failed(8190, 2, t10);
        assert_eq!(book.retry_wait(t10), Some(Duration::from_secs(30)));
        book.note_failed(8190, 3, t10);
        assert_eq!(book.failed_due.keys().copied().collect::<Vec<_>>(), [8191]);
        // 入库成了：这个库约过的作罢。
        book.note_applied(8191, 1512);
        assert_eq!(book.retry_wait(t10), None);
        assert!(!book.retry_scheduled());

        assert_eq!(retry_backoff(1), Some(Duration::from_secs(10)));
        assert_eq!(retry_backoff(2), Some(Duration::from_secs(30)));
        assert_eq!(retry_backoff(3), None);
        assert_eq!(retry_backoff(0), None);
        assert_eq!(PARK_AFTER, 3, "自动重试 2 次，第 3 次失败就停");
    }

    /// 入到过目标的库运行期读不出（E3D 正在存盘、共享盘抖一下）：不约 10 秒、30 秒的重扫，等周期对账那一拍；头两轮算
    /// 「等自动重试」，不改结论——站点起好之后文件被占用一下不该让 /health 报红。连着三轮都读不出才算读不出，
    /// 结论 failed；读出来了就清零。子集补扫报来的读不出不计次数。
    #[test]
    fn a_loaded_library_that_turns_unreadable_later_waits_for_the_periodic_sweep() {
        let t0 = Instant::now();
        let unreadable = || Observation {
            file_sesno: None,
            ..seen(8190, "COMM", 0, Sighting::Unreadable("文件头读不出".to_string()))
        };
        let idle = Sights::default();
        let mut book = opened();
        book.record_sweep(true, vec![seen(8190, "COMM", 30, Sighting::UpToDate)], Vec::new(), t0);
        // 子集补扫（共享盘重挂）报读不出：记下来，但不算「又试了一遍」。
        book.record_sweep(false, vec![unreadable()], Vec::new(), t0);
        assert_eq!(book.libraries[&8190].unreadable_streak, 0);
        let (state, why) = state_in(&book, &idle, 8190);
        assert_eq!(state, LibraryState::Retrying);
        assert!(why.contains("第 1 次读不出"), "{why}");
        // 周期对账每 300 秒一拍：一拍算一次。
        let beat = |round: u32| t0 + Duration::from_secs(300 * u64::from(round));
        for round in 1..=2u32 {
            book.record_sweep(true, vec![unreadable()], Vec::new(), beat(round));
            // 同一拍里紧跟着的另一轮重扫不记数。
            book.record_sweep(true, vec![unreadable()], Vec::new(), beat(round) + Duration::from_secs(1));
            assert_eq!(book.retry_wait(beat(round)), None, "入到过目标的库不约 10 秒、30 秒的重扫");
            let rows = book.rows(&idle);
            assert_eq!(rows[0].state, LibraryState::Retrying, "第 {round} 轮");
            assert_eq!(rows[0].attempts, round);
            assert_eq!(
                verdict_of(true, None, &[], &rows).0,
                Verdict::Ready,
                "读不出一两轮不改结论（第 {round} 轮）"
            );
        }
        book.record_sweep(true, vec![unreadable()], Vec::new(), beat(3));
        let rows = book.rows(&idle);
        assert_eq!(rows[0].state, LibraryState::Unreadable);
        let (verdict, why) = verdict_of(true, None, &[], &rows);
        assert_eq!(verdict, Verdict::Failed);
        assert!(why.contains("COMM 8190") && why.contains("连着 3 次读不出"), "{why}");
        // 读出来了：清零，结论回到 ready。
        book.record_sweep(true, vec![seen(8190, "COMM", 30, Sighting::UpToDate)], Vec::new(), beat(4));
        assert_eq!(book.libraries[&8190].unreadable_streak, 0);
        let rows = book.rows(&idle);
        assert_eq!(rows[0].state, LibraryState::Current);
        assert_eq!(verdict_of(true, None, &[], &rows).0, Verdict::Ready);

        // 不走启动主线的进程（没开账）也是同一套记法：没入到目标的库读不出，照样约重扫。
        let mut plain = Book::default();
        plain.record_sweep(true, vec![unreadable()], Vec::new(), t0);
        assert_eq!(plain.retry_wait(t0), Some(Duration::from_secs(10)));
    }

    /// 文件头读不出时认库的两条路：主项目的系统库文件按文件名（sys / com / mis 结尾）；上一次运行登记过的库按
    /// 路径（不分大小写、斜杠不论正反）。设计库不进这份名单。
    #[test]
    fn libraries_are_recognised_by_name_or_by_their_registered_path_when_the_header_is_unreadable() {
        for name in ["amssys", "AMSCOM", "amsmis"] {
            assert!(is_system_file_name(name), "{name}");
        }
        for name in ["ams5100_0001", "sys", "com", "amssys.bak", ""] {
            assert!(!is_system_file_name(name), "{name}");
        }
        assert_eq!(
            path_key(" D:/AVEVA/Projects/AMS/ams000/AMS5100_0001 "),
            "d:\\aveva\\projects\\ams\\ams000\\ams5100_0001"
        );
        let mut book = Book::default();
        let known = |dbnum: u32, db_type: &str, file: &str| KnownLibrary {
            dbnum,
            db_type: db_type.to_string(),
            file: file.to_string(),
        };
        book.seed_known([
            ("D:\\p\\ams000\\ams5100_0001".to_string(), known(5100, "DICT", "ams5100_0001")),
            ("D:\\p\\ams000\\ams7997_0001".to_string(), known(7997, "DESI", "ams7997_0001")),
            (String::new(), known(8190, "COMM", "amscom")),
        ]);
        assert_eq!(
            book.known_at("d:/P/ams000/AMS5100_0001"),
            Some(known(5100, "DICT", "ams5100_0001")),
            "路径不分大小写、斜杠不论正反"
        );
        assert_eq!(book.known_at("D:\\p\\ams000\\ams7997_0001"), None, "设计库不记");
        assert_eq!(book.known.len(), 1, "没有路径的也不记");
    }

    /// 真机对照里查出来的：主项目的 amscom 起先被占着，重试时才读出来——COMM 这个库是在首轮重扫之后才上账的。启动那一步还没
    /// 出结论，它就算启动要等的库：它还在入库时不出结论。出了结论之后才进范围的库不算；不走启动主线的进程只认首轮重扫。
    #[test]
    fn a_library_first_read_on_a_retry_before_the_verdict_still_counts_for_startup() {
        let t0 = Instant::now();
        let cap = Duration::from_secs(900);
        let soon = Duration::from_secs(5);
        let mut book = opened();
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], vec!["amscom".to_string()], t0);
        assert!(book.seeded);
        // 重试的那一轮读出来了：COMM 8190 第一次上账，排了窗口。
        let t1 = t0 + Duration::from_secs(11);
        book.record_sweep(
            true,
            vec![seen(8191, "SYST", 1512, Sighting::UpToDate), seen(8190, "COMM", 1, Sighting::Queued)],
            Vec::new(),
            t1,
        );
        assert!(book.libraries[&8190].startup_member, "出结论之前认出来的库算启动的账");
        let running = sights(&[(8190, RowSight::Running)], &[], false);
        match settle_decision(true, None, &book.rows(&running), book.retry_scheduled(), &[], soon, cap) {
            Settle::Wait(what) => assert!(what.contains("COMM 8190"), "{what}"),
            Settle::Now => panic!("COMM 还在入库，不该出结论"),
        }
        book.note_applied(8190, 1);
        let idle = Sights::default();
        assert_eq!(
            settle_decision(true, None, &book.rows(&idle), book.retry_scheduled(), &[], soon, cap),
            Settle::Now
        );
        assert_eq!(verdict_of(true, None, &[], &book.rows(&idle)), (Verdict::Ready, String::new()));

        // 出了结论之后才进范围的库不算启动没做完。
        book.startup.as_mut().unwrap().settled = Some(Settled {
            at: "2026-11-26T21:40:00+08:00".to_string(),
            waited_ms: 61000,
        });
        book.record_sweep(true, vec![seen(8189, "MISC", 1, Sighting::Queued)], Vec::new(), t1);
        assert!(!book.libraries[&8189].startup_member);
        // 不走启动主线的进程（没开账）：只认首轮重扫。
        let mut plain = Book::default();
        plain.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], Vec::new(), t0);
        plain.record_sweep(true, vec![seen(8190, "COMM", 1, Sighting::Queued)], Vec::new(), t1);
        assert!(plain.libraries[&8191].startup_member && !plain.libraries[&8190].startup_member);
    }

    /// 上一轮读不出的库，重试的那一轮重扫里连文件都没见到（文件被拿走了、目录不可达）：照样算一次读不出，节奏不变，
    /// 第 3 次以后不再约。要是不算，没人再报这个库，它约的那一轮重试永远「到期」，worker 会一圈接一圈地重扫。
    #[test]
    fn a_retry_that_no_longer_sees_the_file_still_counts_and_stops_after_three() {
        let t0 = Instant::now();
        let good = || vec![seen(8191, "SYST", 1512, Sighting::UpToDate)];
        let mut book = opened();
        let mut first = good();
        first.push(Observation {
            file_sesno: None,
            ..seen(5100, "DICT", 0, Sighting::Unreadable("文件头读不出".to_string()))
        });
        book.record_sweep(true, first, Vec::new(), t0);
        assert_eq!(book.retry_wait(t0), Some(Duration::from_secs(10)));

        // 没到期的重扫里没见到它：不算。
        book.record_sweep(true, good(), Vec::new(), t0 + Duration::from_secs(2));
        assert_eq!(book.libraries[&5100].unreadable_streak, 1);

        let t1 = t0 + Duration::from_secs(10);
        assert!(book.take_due_retry(t1));
        book.record_sweep(true, good(), Vec::new(), t1);
        assert_eq!(book.libraries[&5100].unreadable_streak, 2, "到期的那一轮没见到文件：照样算一次");
        assert_eq!(book.retry_wait(t1), Some(Duration::from_secs(30)), "约的是下一次，不是立刻再扫");
        assert!(!book.take_due_retry(t1 + Duration::from_secs(1)), "不会一圈接一圈地到期");

        let t2 = t1 + Duration::from_secs(30);
        assert!(book.take_due_retry(t2));
        book.record_sweep(true, good(), Vec::new(), t2);
        assert_eq!(book.libraries[&5100].unreadable_streak, 3);
        assert_eq!(book.retry_wait(t2), None, "第 3 次以后不再约");
        assert!(!book.retry_scheduled());
        let idle = Sights::default();
        assert_eq!(state_in(&book, &idle, 5100).0, LibraryState::Unreadable);
        // 之后的重扫（周期对账）还是没见到它：不再记数、不再约。
        book.record_sweep(true, good(), Vec::new(), t2 + Duration::from_secs(300));
        assert_eq!(book.libraries[&5100].unreadable_streak, 3);
        assert_eq!(book.retry_wait(t2 + Duration::from_secs(300)), None);
    }

    /// 文件一次都没读出来过的库（启动时被占着），文件放开以后人工重新初始化——不经重扫，只有批次收口这一报——入库成功：
    /// 读不出的次数清零，目标就是这次入到的会话，算入到，结论回到 ready。不用重启。
    #[test]
    fn a_never_read_library_counts_as_loaded_once_a_manual_reinit_lands() {
        let t0 = Instant::now();
        let sweep = || {
            vec![
                seen(8191, "SYST", 1512, Sighting::UpToDate),
                Observation {
                    file_sesno: None,
                    ..seen(5100, "DICT", 0, Sighting::Unreadable("文件头读不出".to_string()))
                },
            ]
        };
        let mut book = opened();
        for secs in [0, 11, 42] {
            book.record_sweep(true, sweep(), Vec::new(), t0 + Duration::from_secs(secs));
        }
        let idle = Sights::default();
        assert_eq!(state_in(&book, &idle, 5100).0, LibraryState::Unreadable);
        assert_eq!(verdict_of(true, None, &[], &book.rows(&idle)).0, Verdict::Failed);

        book.note_applied(5100, 27);
        let row = book
            .rows(&idle)
            .into_iter()
            .find(|row| row.dbnum == 5100)
            .expect("在册");
        assert_eq!(
            (row.state, row.attempts, row.target_sesno, row.applied_sesno),
            (LibraryState::Current, 0, 27, 27)
        );
        assert_eq!(verdict_of(true, None, &[], &book.rows(&idle)).0, Verdict::Ready);
    }

    #[test]
    fn only_meta_rows_swept_before_the_verdict_are_startup_musts() {
        for phase in [DataPhase::Meta, DataPhase::Catalogue, DataPhase::Design] {
            assert_eq!(
                is_startup_must(true, phase),
                phase == DataPhase::Meta,
                "启动那一步还没出结论：只认 Meta（{phase:?}）"
            );
            assert!(
                !is_startup_must(false, phase),
                "出了结论、或不走启动主线：都不算（{phase:?}）"
            );
        }
    }

    #[test]
    fn the_wait_cap_defaults_to_fifteen_minutes() {
        assert_eq!(STARTUP_WAIT_CAP_SECS, 900);
        assert_eq!(STARTUP_WAIT_CAP_ENV, "AIOS_STARTUP_ESSENTIAL_WAIT_SECS");
    }

    /// 账开在 Web 服务应答之前，启动主线过一阵才走到「必备数据」那一步：上限从走到那一步算，不从开账算。
    #[test]
    fn the_wait_clock_starts_at_the_first_poll_not_when_the_book_opens() {
        let mut book = Book::default();
        let opened = Instant::now();
        assert_eq!(book.wait_began(opened), None, "没开账不计时");
        assert!(!book.pending());
        book.startup = Some(Startup::default());
        assert!(book.pending(), "开了账、没出结论：这期间排出来的 Meta 行算启动必做");
        let first_poll = opened + Duration::from_secs(70);
        assert_eq!(book.wait_began(first_poll), Some(first_poll), "从走到这一步算");
        assert_eq!(
            book.wait_began(first_poll + Duration::from_secs(5)),
            Some(first_poll),
            "之后不再挪"
        );
        book.startup.as_mut().unwrap().settled = Some(Settled {
            at: "2026-11-26T18:30:00+08:00".to_string(),
            waited_ms: 12,
        });
        assert!(!book.pending(), "出了结论就不再算启动必做");
    }

    /// 喂账的三处接线钉在源码上：少接一处，这本账就是空的、不动的，或者 /health 不认它。
    #[test]
    fn the_sweep_the_worker_and_health_are_wired_to_this_book() {
        let sweeps = include_str!("increment_manager.rs")
            .split_once("async fn sweep_dirs(")
            .expect("sweep_dirs")
            .1
            .split_once("fn reinit_batch(")
            .expect("sweep_dirs 之后是 reinit_batch")
            .0;
        // 整面重扫里 Meta 文件的每种裁决都记一笔：文件头读不出（上次登记过的库）、库号与文件头不一致、同号多抽取、
        // 最新会话读不出、同号多文件、文件身份阻断、失败账本判停、回退重建、排了窗口、已是最新、判窗口失败。
        assert_eq!(sweeps.matches("essential_data::sighted(").count(), 11);
        // 文件头读不出时认库的两条路：先按路径问上次登记过的库，再按文件名认主项目的系统库文件。
        let by_path = sweeps
            .find("essential_data::known_at(path)")
            .expect("文件头读不出时按路径认上次登记过的库");
        let by_name = sweeps
            .find("essential_data::is_system_file_name(file_name)")
            .expect("主项目的系统库文件按文件名认");
        assert!(by_path < by_name, "认得出库号的那条路排在前面");
        for sighting in [
            "Sighting::Blocked(",
            "Sighting::Unreadable(",
            "Sighting::Parked",
            "Sighting::Queued",
            "Sighting::UpToDate",
        ] {
            assert!(sweeps.contains(sighting), "重扫里缺 {sighting}");
        }
        // 主项目系统库文件头读不出：按文件名另报。
        assert!(sweeps.contains("essential_unidentified.push(file_name.to_string());"));
        // 这一轮的见闻在入队之前报账，只报一次。
        assert_eq!(sweeps.matches("essential_data::record_sweep(").count(), 1);
        let report = sweeps.find("essential_data::record_sweep(").unwrap();
        let enqueue = sweeps.find("self.enqueue_discovered(").expect("入队");
        assert!(report < enqueue, "先报账再入队");
        // 报账时把这一轮挡住 Meta 相的整相阻断一并报上：挡着的时候排着的行出不了队，这本账据此约重试、不干等。
        let blocked = sweeps
            .find("let essential_blocked = phase_blockers")
            .expect("挡住 Meta 相的整相阻断要报给这本账");
        assert!(blocked < report);
        assert!(
            sweeps[blocked..report].contains("DataPhase::Meta")
                && sweeps[blocked..report].contains("blocker.blocks_whole_phase()"),
            "只报 Meta 相的、挡整相的那几条"
        );
        assert!(sweeps[report..enqueue].contains("essential_blocked,"));
        // 两条没扫成的早退（解不出执行范围、目录枚举失败）都报「没扫成」。
        assert_eq!(sweeps.matches("essential_data::record_sweep_failure(").count(), 2);
        let scope_failure = sweeps.find("无法确定本期执行范围，未入队任何批次").unwrap();
        let first_report = sweeps.find("essential_data::record_sweep_failure(").unwrap();
        assert!(scope_failure < first_report && first_report < report);

        // 启动主线：水位登记表读回来之后、首轮重扫之前，把上次登记过的必备数据库告诉这本账。
        let main_line = include_str!("../lib.rs");
        let hydrate = main_line
            .find("hydrate_watermark_mirror().await?;")
            .expect("水位登记表读回来");
        let seed = main_line
            .find(concat!("essential_data::", "seed_known("))
            .expect("告诉这本账上次登记过哪些库");
        let first_sweep = main_line
            .find("mgr.init_watcher().await?;")
            .expect("首轮重扫");
        assert!(hydrate < seed && seed < first_sweep, "先读登记表、再告诉这本账、然后才首轮重扫");

        // 数据批次收口（连败账清零那一臂）报应用到了哪个会话。
        let worker = concat!(
            include_str!("batch_worker/task_context.rs"),
            "\n",
            include_str!("batch_worker/failure_ledger.rs"),
            "\n",
            include_str!("batch_worker/runner.rs"),
            "\n",
            include_str!("batch_worker.rs"),
        );
        let clear_arm = worker
            .split_once("DataFailureBooking::Clear => {")
            .expect("收口那一臂")
            .1
            .split_once("let result_json")
            .expect("收口之后写任务结果")
            .0;
        assert!(clear_arm.contains("essential_data::note_applied(job.dbnum, observed_end_sesno);"));

        // /health：只有结论是 failed 才记进 blocking_conditions，这一格本身总是出。
        let health = include_str!("../../crates/aios-server/src/handlers/health.rs")
            .split_once("pub async fn health(")
            .expect("health")
            .1
            .split_once("pub async fn trace(")
            .expect("health 之后是 trace")
            .0;
        let read = health.find("essential_data::health();").expect("读账");
        let gate = health
            .find("if aios_database::data_interface::essential_data::blocks_health(&essential_data) {")
            .expect("只在没入库时记阻断");
        let push = health
            .find("blocking_conditions.push(\"essential_data\");")
            .expect("记阻断");
        assert!(read < gate && gate < push);
        assert_eq!(health.matches("blocking_conditions.push(").count(), 1);
        assert!(health.contains("\"essential_data\": essential_data,"));
    }

    #[test]
    fn record_sweep_returns_unblocked_meta_dbnums_after_exhaustion_or_reached() {
        let mut book = opened();
        let start = Instant::now();
        let obs = || Observation {
            file_sesno: None,
            ..seen(5100, "DICT", 0, Sighting::Unreadable("最新会话号读取失败".to_string()))
        };

        // 第 1 次读不出（streak=1, next=start+10s）：仍在自动重试窗口内，不摘阻断
        assert!(book.record_sweep(true, vec![obs()], Vec::new(), start).is_empty());

        // 第 2 次读不出（streak=2, next=t2+30s）：仍不摘阻断；子集补扫（full=false）不推进计数也不提前摘
        let t2 = start + Duration::from_secs(10);
        assert!(book.record_sweep(true, vec![obs()], Vec::new(), t2).is_empty());
        assert!(
            book.record_sweep(false, vec![obs()], Vec::new(), t2 + Duration::from_secs(30))
                .is_empty()
        );

        // 第 3 次整面重扫（streak=3 == PARK_AFTER）：返回 5100 以摘除阻断，且后续重扫不再膨胀 streak
        let t3 = t2 + Duration::from_secs(30);
        assert_eq!(book.record_sweep(true, vec![obs()], Vec::new(), t3), vec![5100]);
        assert_eq!(
            book.record_sweep(true, vec![obs()], Vec::new(), t3 + Duration::from_secs(60)),
            vec![5100]
        );
        assert_eq!(book.libraries[&5100].unreadable_streak, PARK_AFTER);
        assert_eq!(
            book.record_sweep(false, vec![obs()], Vec::new(), t3 + Duration::from_secs(65)),
            vec![5100]
        );

        // 文件恢复可读后清零 streak，不再返回摘阻断
        assert!(
            book.record_sweep(
                true,
                vec![seen(5100, "DICT", 27, Sighting::Queued)],
                Vec::new(),
                t3 + Duration::from_secs(70)
            )
            .is_empty()
        );
        assert_eq!(book.libraries[&5100].unreadable_streak, 0);

        // 已达标（reached=true）的库运行期偶发读不出：不走 10s/30s 补重扫，直接返回摘阻断避免 Design 久等对账
        book.note_applied(5100, 27);
        assert!(book.libraries[&5100].reached);
        assert_eq!(
            book.record_sweep(true, vec![obs()], Vec::new(), t3 + Duration::from_secs(80)),
            vec![5100]
        );
    }
}
