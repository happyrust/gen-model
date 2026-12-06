use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::phase::DataPhase;

pub const STARTUP_WAIT_CAP_SECS: u64 = 900;
pub const STARTUP_WAIT_CAP_ENV: &str = "AIOS_STARTUP_ESSENTIAL_WAIT_SECS";

pub const RETRY_BACKOFF_SECS: [u64; 2] = [10, 30];
pub const PARK_AFTER: u32 = RETRY_BACKOFF_SECS.len() as u32 + 1;

pub fn retry_backoff(streak: u32) -> Option<Duration> {
    let index = usize::try_from(streak.checked_sub(1)?).ok()?;
    RETRY_BACKOFF_SECS
        .get(index)
        .map(|secs| Duration::from_secs(*secs))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownLibrary {
    pub dbnum: u32,
    pub db_type: String,
    pub file: String,
}

fn path_key(path: &str) -> String {
    path.trim().replace('/', "\\").to_ascii_lowercase()
}

pub fn is_system_file_name(file_name: &str) -> bool {
    let name = file_name.to_ascii_lowercase();
    ["sys", "com", "mis"]
        .iter()
        .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
}

pub fn is_essential_type(db_type: &str) -> bool {
    DataPhase::of_db_type(db_type) == DataPhase::Meta
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sighting {
    UpToDate,
    Queued,
    Unreadable(String),
    Blocked(String),
    Parked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub dbnum: u32,
    pub db_type: String,
    pub project: String,
    pub file: String,
    pub file_sesno: Option<i32>,
    pub applied_sesno: Option<i32>,
    pub sighting: Sighting,
}

#[allow(clippy::too_many_arguments)]
pub fn sighted(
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LibraryState {
    Current,
    Queued,
    Running,
    Retrying,
    Failed,
    Unreadable,
    Behind,
}

impl LibraryState {
    pub const fn as_str(self) -> &'static str {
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

    const fn in_progress(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::Retrying)
    }

    const fn is_problem(self) -> bool {
        matches!(self, Self::Failed | Self::Unreadable)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Off,
    Loading,
    Ready,
    Failed,
}

impl Verdict {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowSight {
    Queued,
    Held,
    Running,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureSight {
    pub streak: u32,
    pub parked: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct Sights {
    pub rows: BTreeMap<u32, RowSight>,
    pub failures: BTreeMap<u32, FailureSight>,
    pub paused: bool,
    pub phase_blocked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Problem {
    Unreadable(String),
    Blocked(String),
}

#[derive(Debug, Clone)]
pub struct Library {
    pub dbnum: u32,
    pub db_type: String,
    pub project: String,
    pub file: String,
    pub target_sesno: i32,
    pub file_sesno: i32,
    pub applied_sesno: i32,
    pub reached: bool,
    pub startup_member: bool,
    problem: Option<Problem>,
    unreadable_streak: u32,
    unreadable_next_at: Option<Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LibraryRow {
    pub dbnum: u32,
    pub db_type: String,
    pub project: String,
    pub file: String,
    pub target_sesno: i32,
    pub file_sesno: i32,
    pub applied_sesno: i32,
    pub state: LibraryState,
    pub attempts: u32,
    pub reason: String,
    #[serde(skip)]
    reached: bool,
    #[serde(skip)]
    startup_member: bool,
    #[serde(skip)]
    stalled_by: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Settled {
    pub at: String,
    pub waited_ms: u64,
}

#[derive(Debug, Default)]
pub struct Startup {
    pub wait_began: Option<Instant>,
    pub settled: Option<Settled>,
}

#[derive(Debug, Default)]
pub struct Book {
    pub startup: Option<Startup>,
    pub off_reason: Option<String>,
    pub seeded: bool,
    pub sweep_problem: Option<String>,
    pub unidentified: Vec<String>,
    pub unidentified_streak: u32,
    pub unidentified_next_at: Option<Instant>,
    pub blocked: Vec<String>,
    pub blocked_streak: u32,
    pub blocked_next_at: Option<Instant>,
    pub libraries: BTreeMap<u32, Library>,
    pub known: BTreeMap<String, KnownLibrary>,
    pub failed_due: BTreeMap<u32, Instant>,
    pub unreadable_due: Option<Instant>,
    pub retry_in_flight: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupPoll {
    NotApplicable,
    Waiting(String),
    Settled {
        verdict: Verdict,
        reason: String,
        waited: Duration,
        libraries: usize,
    },
}

pub fn is_startup_must(pending: bool, phase: DataPhase) -> bool {
    pending && phase == DataPhase::Meta
}

pub fn blocks_health(_health: &serde_json::Value) -> bool {
    false
}

impl Book {
    pub fn begin_startup(&mut self) {
        if self.startup.is_none() {
            self.startup = Some(Startup::default());
            self.off_reason = None;
        }
    }

    pub fn mark_not_applicable(&mut self, reason: &str) {
        self.startup = None;
        self.off_reason = Some(reason.to_string());
    }

    pub fn pending(&self) -> bool {
        self.startup
            .as_ref()
            .is_some_and(|startup| startup.settled.is_none())
    }

    pub fn wait_began(&mut self, now: Instant) -> Option<Instant> {
        let startup = self.startup.as_mut()?;
        Some(*startup.wait_began.get_or_insert(now))
    }

    pub fn seed_known(&mut self, known: impl IntoIterator<Item = (String, KnownLibrary)>) {
        for (path, library) in known {
            if path.trim().is_empty() || !is_essential_type(&library.db_type) {
                continue;
            }
            self.known.insert(path_key(&path), library);
        }
    }

    pub fn known_at(&self, path: &str) -> Option<KnownLibrary> {
        self.known.get(&path_key(path)).cloned()
    }

    pub fn retry_at(&self) -> Option<Instant> {
        self.failed_due
            .values()
            .copied()
            .chain(self.unreadable_due)
            .min()
    }

    pub fn retry_scheduled(&self) -> bool {
        self.retry_at().is_some() || self.retry_in_flight
    }

    pub fn note_failed(&mut self, dbnum: u32, streak: u32, now: Instant) {
        match retry_backoff(streak) {
            Some(wait) => {
                self.failed_due.insert(dbnum, now + wait);
            }
            None => {
                self.failed_due.remove(&dbnum);
            }
        }
    }

    pub fn take_due_retry(&mut self, now: Instant) -> bool {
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

    pub fn retry_lap_done(&mut self) {
        self.retry_in_flight = false;
    }

    pub fn retry_wait(&self, now: Instant) -> Option<Duration> {
        self.retry_at()
            .map(|at| at.saturating_duration_since(now))
    }

    pub fn record_sweep_failure(&mut self, reason: String) {
        self.sweep_problem = Some(reason);
        self.retry_in_flight = false;
        self.unreadable_due = None;
    }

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
        let blocked = (!self.blocked.is_empty()
            && (self.libraries.is_empty() || self.libraries.values().any(|library| !library.reached)))
            .then_some(self.blocked_next_at)
            .flatten();
        libraries.chain(unidentified).chain(blocked).min()
    }

    pub fn note_blocked(&mut self, full: bool, blocked: Vec<String>, now: Instant) {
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

    pub fn record_sweep(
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
                "这一轮重扫没有看到任何必备数据库文件（SYST 等），检查 project_path 与监控目录"
                    .to_string(),
            );
        }
        let reported = !observations.is_empty();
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
                library.unreadable_streak = 0;
                library.unreadable_next_at = None;
            }
            library.problem = match seen.sighting {
                Sighting::Unreadable(reason) => {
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

    pub fn note_applied(&mut self, dbnum: u32, applied_sesno: i32) {
        self.failed_due.remove(&dbnum);
        let Some(library) = self.libraries.get_mut(&dbnum) else {
            return;
        };
        library.applied_sesno = applied_sesno;
        library.file_sesno = library.file_sesno.max(applied_sesno);
        library.problem = None;
        library.unreadable_streak = 0;
        library.unreadable_next_at = None;
        if library.target_sesno == 0 {
            library.target_sesno = applied_sesno;
        }
        if applied_sesno >= library.target_sesno {
            library.reached = true;
        }
    }

    pub fn rows(&self, sights: &Sights) -> Vec<LibraryRow> {
        rows_of(&self.libraries, sights)
    }

    pub fn poll_startup(
        &mut self,
        sights: &Sights,
        cap: Duration,
        now: Instant,
        now_rfc3339: &str,
    ) -> StartupPoll {
        let Some(began) = self.wait_began(now) else {
            return StartupPoll::NotApplicable;
        };
        let rows = self.rows(sights);
        let waited = now.saturating_duration_since(began);
        let already_settled = self
            .startup
            .as_ref()
            .is_some_and(|startup| startup.settled.is_some());
        if !already_settled {
            match settle_decision(
                self.seeded,
                self.sweep_problem.as_deref(),
                &rows,
                self.retry_scheduled(),
                &self.unidentified,
                waited,
                cap,
            ) {
                Settle::Wait(what) => return StartupPoll::Waiting(what),
                Settle::Now => {
                    if let Some(startup) = self.startup.as_mut()
                        && startup.settled.is_none()
                    {
                        startup.settled = Some(Settled {
                            at: now_rfc3339.to_string(),
                            waited_ms: waited.as_millis().min(u128::from(u64::MAX)) as u64,
                        });
                    }
                }
            }
        }
        let (verdict, reason) = verdict_of(
            true,
            self.sweep_problem.as_deref(),
            &self.unidentified,
            &rows,
        );
        StartupPoll::Settled {
            verdict,
            reason,
            waited,
            libraries: rows.len(),
        }
    }

    pub fn health(&self, sights: &Sights) -> serde_json::Value {
        let Some(startup) = &self.startup else {
            return serde_json::json!({
                "verdict": Verdict::Off.as_str(),
                "reason": self
                    .off_reason
                    .clone()
                    .unwrap_or_else(|| "本进程没有走启动主线".to_string()),
            });
        };
        let rows = self.rows(sights);
        let (verdict, reason) = verdict_of(
            startup.settled.is_some(),
            self.sweep_problem.as_deref(),
            &self.unidentified,
            &rows,
        );
        health_of(
            verdict,
            &reason,
            startup.settled.as_ref(),
            &rows,
            &self.unidentified,
            self.unidentified_streak,
        )
    }
}

pub fn rows_of(libraries: &BTreeMap<u32, Library>, sights: &Sights) -> Vec<LibraryRow> {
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
            format!("入库失败 {} 次，已停止自动重试：{}", failure.streak, failure.reason),
        );
    }
    if let Some(row) = row {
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
        return (LibraryState::Behind, "文件的新会话还没入库".to_string());
    }
    (LibraryState::Queued, "已发现，等入队".to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settle {
    Wait(String),
    Now,
}

fn name_of(row: &LibraryRow) -> String {
    format!("{} {}（{}）", row.db_type, row.dbnum, row.state.as_str())
}

pub fn settle_decision(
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
            return Settle::Wait("首轮重扫没扫到必备数据库，等自动重试".to_string());
        }
        return if sweep_problem.is_some() {
            Settle::Now
        } else {
            Settle::Wait("首轮重扫还没报账".to_string())
        };
    }
    let mut waiting = rows
        .iter()
        .filter(|row| row.startup_member && !row.reached && row.state.in_progress())
        .filter(|row| retry_scheduled || !(row.state == LibraryState::Retrying || row.stalled_by.is_some()))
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

pub fn verdict_of(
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
        waiting.extend(
            unidentified
                .iter()
                .map(|name| format!("系统库文件 {name} 读不出头")),
        );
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

pub fn health_of(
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

    fn opened() -> Book {
        let mut book = Book::default();
        book.begin_startup();
        book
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

    #[test]
    fn rows_stalled_behind_a_whole_phase_blocker_are_retried_then_settled() {
        let blocker = "候选数据库头不可读: D:\\p\\ams000\\amscom".to_string();
        let found = || vec![seen(8191, "SYST", 1512, Sighting::Queued), seen(5100, "DICT", 27, Sighting::Queued)];
        let cap = Duration::from_secs(900);
        let soon = Duration::from_secs(5);
        let t0 = Instant::now();
        let mut book = opened();
        book.note_blocked(true, vec![blocker.clone()], t0);
        book.record_sweep(true, found(), Vec::new(), t0);
        assert_eq!(book.retry_wait(t0), Some(Duration::from_secs(10)));
        let mut live = sights(&[(8191, RowSight::Queued), (5100, RowSight::Queued)], &[], false);
        live.phase_blocked = vec![blocker];
        let rows = book.rows(&live);
        assert!(rows.iter().all(|row| row.state == LibraryState::Queued));
        assert!(matches!(
            settle_decision(true, None, &rows, book.retry_scheduled(), &[], soon, cap),
            Settle::Wait(_)
        ));
        assert_eq!(verdict_of(false, None, &[], &rows).0, Verdict::Loading);
    }

    #[test]
    fn note_applied_clears_backoff_and_reaches_target() {
        let t0 = Instant::now();
        let mut book = opened();
        book.record_sweep(true, vec![seen(5100, "DICT", 27, Sighting::Queued)], Vec::new(), t0);
        book.note_failed(5100, 1, t0);
        assert!(book.retry_wait(t0).is_some());
        book.note_applied(5100, 27);
        assert!(book.retry_wait(t0).is_none());
        let idle = Sights::default();
        let rows = book.rows(&idle);
        assert_eq!(rows[0].state, LibraryState::Current);
        assert_eq!(verdict_of(true, None, &[], &rows).0, Verdict::Ready);
    }

    #[test]
    fn only_meta_rows_swept_before_verdict_are_startup_musts() {
        for phase in [DataPhase::Meta, DataPhase::Catalogue, DataPhase::Design] {
            assert_eq!(is_startup_must(true, phase), phase == DataPhase::Meta);
            assert!(!is_startup_must(false, phase));
        }
    }

    #[test]
    fn wait_clock_starts_at_first_poll_and_settles_once() {
        let mut book = Book::default();
        let opened = Instant::now();
        assert_eq!(book.wait_began(opened), None);
        assert!(!book.pending());
        book.begin_startup();
        assert!(book.pending());
        let first_poll = opened + Duration::from_secs(70);
        assert_eq!(book.wait_began(first_poll), Some(first_poll));
        assert_eq!(book.wait_began(first_poll + Duration::from_secs(5)), Some(first_poll));
        book.record_sweep(true, vec![seen(8191, "SYST", 1, Sighting::UpToDate)], Vec::new(), first_poll);
        let poll = book.poll_startup(&Sights::default(), Duration::from_secs(900), first_poll + Duration::from_secs(1), "2026-12-06T00:00:00+08:00");
        assert!(matches!(poll, StartupPoll::Settled { verdict: Verdict::Ready, .. }));
        assert!(!book.pending());
    }

    #[test]
    fn known_at_and_system_file_name_matching() {
        let mut book = Book::default();
        book.seed_known([(
            "D:/proj/ams000/amsdict".into(),
            KnownLibrary {
                dbnum: 5100,
                db_type: "DICT".into(),
                file: "amsdict".into(),
            },
        )]);
        assert!(book.known_at(r"d:\proj\ams000\AMSDICT").is_some());
        assert!(is_system_file_name("amssys"));
        assert!(is_system_file_name("amscom"));
        assert!(is_system_file_name("amsmis"));
        assert!(!is_system_file_name("ams7997"));
    }
}
