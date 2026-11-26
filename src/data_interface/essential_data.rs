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

/// 算状态时要对照的现场：队列、失败账本、增量同步开关。
#[derive(Debug, Clone, Default)]
pub(crate) struct Sights {
    pub rows: BTreeMap<u32, RowSight>,
    pub failures: BTreeMap<u32, FailureSight>,
    pub paused: bool,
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
    /// 第一次整面重扫就在册：启动那一步算它的账。之后才进范围的库不算启动没做完。
    startup_member: bool,
    problem: Option<Problem>,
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
    /// 头读不出、认不出库号的主项目 SYS 文件（每轮整面重扫整份替换）。
    unidentified: Vec<String>,
    libraries: BTreeMap<u32, Library>,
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

    fn record_sweep(&mut self, full: bool, observations: Vec<Observation>, unidentified: Vec<String>) {
        if full {
            self.unidentified = unidentified;
        } else {
            for name in unidentified {
                if !self.unidentified.contains(&name) {
                    self.unidentified.push(name);
                }
            }
        }
        if observations.is_empty() {
            if full && self.libraries.is_empty() {
                self.sweep_problem = Some(
                    "这一轮重扫没有看到任何必备数据库文件（SYST 等），检查 project_path 与监控目录".to_string(),
                );
            }
            return;
        }
        let first_roster = !self.seeded;
        for seen in observations {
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
            library.problem = match seen.sighting {
                Sighting::Unreadable(reason) => Some(Problem::Unreadable(reason)),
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
        if full {
            self.seeded = true;
            self.sweep_problem = None;
        }
    }

    fn note_applied(&mut self, dbnum: u32, applied_sesno: i32) {
        let Some(library) = self.libraries.get_mut(&dbnum) else {
            return;
        };
        library.applied_sesno = applied_sesno;
        library.file_sesno = library.file_sesno.max(applied_sesno);
        library.problem = None;
        if applied_sesno >= library.target_sesno {
            library.reached = true;
        }
    }

    fn rows(&self, sights: &Sights) -> Vec<LibraryRow> {
        self.libraries
            .values()
            .map(|library| {
                let failure = sights.failures.get(&library.dbnum);
                let (state, reason) = state_of(
                    library,
                    sights.rows.get(&library.dbnum).copied(),
                    failure,
                    sights.paused,
                );
                LibraryRow {
                    dbnum: library.dbnum,
                    db_type: library.db_type.clone(),
                    project: library.project.clone(),
                    file: library.file.clone(),
                    target_sesno: library.target_sesno,
                    file_sesno: library.file_sesno,
                    applied_sesno: library.applied_sesno,
                    state,
                    attempts: failure.map_or(0, |failure| failure.streak),
                    reason,
                    reached: library.reached,
                    startup_member: library.startup_member,
                }
            })
            .collect()
    }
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
        Some(Problem::Unreadable(reason)) => return (LibraryState::Unreadable, reason.clone()),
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

fn settle_decision(
    seeded: bool,
    sweep_problem: Option<&str>,
    rows: &[LibraryRow],
    waited: Duration,
    cap: Duration,
) -> Settle {
    if waited >= cap {
        return Settle::Now;
    }
    if !seeded {
        // 首轮重扫明确没扫成：等下去不会变，直接出结论，原因就是重扫那句话。
        return if sweep_problem.is_some() {
            Settle::Now
        } else {
            Settle::Wait("首轮重扫还没报账".to_string())
        };
    }
    let waiting = rows
        .iter()
        .filter(|row| row.startup_member && !row.reached && row.state.in_progress())
        .map(name_of)
        .collect::<Vec<_>>();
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
        let waiting = rows
            .iter()
            .filter(|row| row.state.in_progress())
            .map(name_of)
            .collect::<Vec<_>>();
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
    for row in rows {
        if row.state.is_problem() {
            reasons.push(format!("{} {}：{}", row.db_type, row.dbnum, row.reason));
        } else if row.startup_member && !row.reached {
            reasons.push(format!(
                "{} {} 还没入到会话 {}（库里 {}，{}）",
                row.db_type,
                row.dbnum,
                row.target_sesno,
                row.applied_sesno,
                row.state.as_str()
            ));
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
/// `unidentified` = 头读不出、认不出库号的主项目 SYS 文件。
pub(crate) fn record_sweep(full: bool, observations: Vec<Observation>, unidentified: Vec<String>) {
    book().record_sweep(full, observations, unidentified);
}

/// 一轮重扫没扫成（解不出执行范围、目录枚举失败）。
pub(crate) fn record_sweep_failure(reason: String) {
    book().sweep_problem = Some(reason);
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
    libraries: BTreeMap<u32, Library>,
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
        libraries: book.libraries.clone(),
    }
}

impl BookCopy {
    fn rows(&self, sights: &Sights) -> Vec<LibraryRow> {
        Book {
            startup: None,
            off_reason: None,
            seeded: self.seeded,
            sweep_problem: None,
            unidentified: Vec::new(),
            libraries: self.libraries.clone(),
        }
        .rows(sights)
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
    Sights {
        rows,
        failures,
        paused: scheduler.is_paused(),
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
pub(crate) fn health() -> serde_json::Value {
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
    health_of(verdict, &reason, copy.settled.as_ref(), &rows)
}

fn health_of(
    verdict: Verdict,
    reason: &str,
    settled: Option<&Settled>,
    rows: &[LibraryRow],
) -> serde_json::Value {
    let count = |wanted: fn(&LibraryRow) -> bool| rows.iter().filter(|row| wanted(row)).count();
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
    })
}

/// `/health` 要不要把这一格记进 `blocking_conditions`：只有 `failed`。`loading` 不算——启动头几十秒
/// 不该让面板报红。
pub(crate) fn blocks_health(health: &serde_json::Value) -> bool {
    health["verdict"] == Verdict::Failed.as_str()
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
        book.record_sweep(true, observations, Vec::new());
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
        }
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
        assert_eq!(
            state_in(&book, &live, 6),
            (LibraryState::Unreadable, "最新会话号读取失败".to_string())
        );
        assert_eq!(
            state_in(&book, &live, 7),
            (LibraryState::Failed, "同号多文件".to_string())
        );

        // 第七种：入到过目标，文件又长了，增量同步关着。
        let mut later = swept(vec![seen(1, "SYST", 10, Sighting::UpToDate)]);
        later.record_sweep(false, vec![seen(1, "SYST", 12, Sighting::Queued)], Vec::new());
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
        book.record_sweep(true, vec![seen(8191, "SYST", 1520, Sighting::Queued)], Vec::new());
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
            settle_decision(false, None, &[], soon, cap),
            Settle::Wait("首轮重扫还没报账".to_string())
        );
        // 首轮重扫明确没扫成：不等。
        assert_eq!(settle_decision(false, Some("解不出执行范围"), &[], soon, cap), Settle::Now);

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
            match settle_decision(true, None, &book.rows(&live), soon, cap) {
                Settle::Wait(what) => assert!(what.contains("SYST 1"), "{what}"),
                Settle::Now => panic!("还有库在动，不该出结论"),
            }
        }
        // 剩下的都不会再动（入完了的、停跑了的）：出结论。
        let mut done = swept(vec![
            seen(1, "SYST", 10, Sighting::Queued),
            seen(3, "COMM", 10, Sighting::Parked),
        ]);
        done.note_applied(1, 10);
        let live = sights(&[], &[(3, 3, true)], false);
        assert_eq!(settle_decision(true, None, &done.rows(&live), soon, cap), Settle::Now);
        // 到上限：不管还有没有在动的，都出结论。
        let stuck = sights(&[(1, RowSight::Queued)], &[], true);
        assert_eq!(settle_decision(true, None, &book.rows(&stuck), cap, cap), Settle::Now);
        assert_eq!(settle_decision(false, None, &[], cap, cap), Settle::Now);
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
        book.record_sweep(false, vec![seen(8191, "SYST", 1520, Sighting::Queued)], Vec::new());
        let paused = sights(&[(8191, RowSight::Queued)], &[], true);
        assert_eq!(verdict_of(true, None, &[], &book.rows(&paused)).0, Verdict::Ready);

        // 启动之后才进范围的库还在入库：不算启动没做完。
        book.record_sweep(false, vec![seen(8189, "DICT", 5, Sighting::Queued)], Vec::new());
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
        book.record_sweep(true, Vec::new(), Vec::new());
        assert!(book.sweep_problem.as_deref().is_some_and(|why| why.contains("project_path")));
        assert!(!book.seeded);
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], Vec::new());
        assert!(book.seeded && book.sweep_problem.is_none());
        // 子集补扫一个文件都没看到不算问题，也不动已经在册的库。
        book.record_sweep(false, Vec::new(), Vec::new());
        assert!(book.sweep_problem.is_none());
        assert_eq!(book.libraries.len(), 1);
        // 整面重扫报来的「读不出头的系统库文件」每轮整份替换。
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], vec!["amssys".to_string()]);
        assert_eq!(book.unidentified, ["amssys"]);
        book.record_sweep(true, vec![seen(8191, "SYST", 1512, Sighting::UpToDate)], Vec::new());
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
        let failed = health_of(verdict, &reason, Some(&settled), &rows);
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
        assert!(blocks_health(&failed));

        book.note_applied(8190, 30);
        let rows = book.rows(&Sights::default());
        let (verdict, reason) = verdict_of(true, None, &[], &rows);
        let ready = health_of(verdict, &reason, Some(&settled), &rows);
        assert_eq!(ready["verdict"], "ready");
        assert!(!blocks_health(&ready));
        let (verdict, reason) = verdict_of(false, None, &[], &rows);
        let loading = health_of(verdict, &reason, None, &rows);
        assert_eq!(loading["verdict"], "loading");
        assert!(loading["settled_at"].is_null());
        assert!(!blocks_health(&loading), "还在入库不算降级");
        assert!(!blocks_health(&serde_json::json!({"verdict": "off"})));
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
        // 整面重扫里 Meta 文件的每种裁决都记一笔：库号与文件头不一致、同号多抽取、最新会话读不出、同号多文件、
        // 文件身份阻断、失败账本判停、回退重建、排了窗口、已是最新、判窗口失败。
        assert_eq!(sweeps.matches("essential_data::sighted(").count(), 10);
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
        // 两条没扫成的早退（解不出执行范围、目录枚举失败）都报「没扫成」。
        assert_eq!(sweeps.matches("essential_data::record_sweep_failure(").count(), 2);
        let scope_failure = sweeps.find("无法确定本期执行范围，未入队任何批次").unwrap();
        let first_report = sweeps.find("essential_data::record_sweep_failure(").unwrap();
        assert!(scope_failure < first_report && first_report < report);

        // 数据批次收口（连败账清零那一臂）报应用到了哪个会话。
        let worker = include_str!("batch_worker.rs");
        let clear_arm = worker
            .split_once("DataFailureBooking::Clear => {")
            .expect("收口那一臂")
            .1
            .split_once("let result_json")
            .expect("收口之后写任务结果")
            .0;
        assert!(clear_arm.contains("essential_data::note_applied(job.dbnum, observed_end_sesno);"));

        // /health：只有结论是 failed 才记进 blocking_conditions，这一格本身总是出。
        let health = include_str!("../web_service/handlers.rs")
            .split_once("pub async fn health(")
            .expect("health")
            .1
            .split_once("pub async fn update_preview(")
            .expect("health 之后是 update_preview")
            .0;
        let read = health.find("essential_data::health();").expect("读账");
        let gate = health
            .find("if crate::data_interface::essential_data::blocks_health(&essential_data) {")
            .expect("只在没入库时记阻断");
        let push = health
            .find("blocking_conditions.push(\"essential_data\");")
            .expect("记阻断");
        assert!(read < gate && gate < push);
        assert_eq!(health.matches("blocking_conditions.push(").count(), 1);
        assert!(health.contains("\"essential_data\": essential_data,"));
    }
}
