use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::batch_queue::BatchIntent;
use crate::essential;
use crate::phase::{DataPhase, PhaseBlocker};

pub const MAX_ATTEMPTS: u32 = 5;
pub const DATA_BATCH_PARK_AFTER: u32 = 1;
pub const STALE_APPLY_WINDOW_GRACE: Duration = Duration::from_secs(30);

pub fn data_batch_park_after(phase: DataPhase) -> u32 {
    if phase == DataPhase::Meta {
        essential::PARK_AFTER
    } else {
        DATA_BATCH_PARK_AFTER
    }
}

pub fn data_batch_failure_blocker(
    phase: DataPhase,
    dbnum: u32,
    project: &str,
    task_id: &str,
    message: impl Into<String>,
) -> PhaseBlocker {
    PhaseBlocker::new(phase, message)
        .scoped_to(dbnum)
        .with_project(project)
        .with_task(task_id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskOutcomeState {
    Queued,
    Running,
    Succeeded,
    Partial,
    Yielded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataBatchOutcome {
    Applied,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Default)]
pub struct IdlePanicLedger {
    pub total: u64,
    pub streak: u32,
    pub reason: Option<String>,
    pub first_at: Option<String>,
    pub last_at: Option<String>,
}

impl IdlePanicLedger {
    pub const fn new() -> Self {
        Self {
            total: 0,
            streak: 0,
            reason: None,
            first_at: None,
            last_at: None,
        }
    }

    pub fn record(&mut self, reason: &str, now: &str) -> u32 {
        self.total += 1;
        if self.reason.as_deref() == Some(reason) {
            self.streak += 1;
        } else {
            self.streak = 1;
            self.reason = Some(reason.to_string());
            self.first_at = Some(now.to_string());
        }
        self.last_at = Some(now.to_string());
        self.streak
    }

    pub fn clear_streak(&mut self) {
        self.streak = 0;
    }

    pub fn parked(&self) -> bool {
        self.streak >= MAX_ATTEMPTS
    }

    pub fn snapshot(&self) -> Option<serde_json::Value> {
        let reason = self.reason.clone()?;
        Some(serde_json::json!({
            "total": self.total,
            "streak": self.streak,
            "parked": self.parked(),
            "reason": reason,
            "first_at": self.first_at,
            "last_at": self.last_at,
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParkCause {
    DataBatch,
    ModelOnly,
    WholeLibraryRetryLimit,
}

impl ParkCause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DataBatch => "data_batch",
            Self::ModelOnly => "model_only",
            Self::WholeLibraryRetryLimit => "whole_library_retry_limit",
        }
    }

    pub fn unblock(self) -> [&'static str; 3] {
        match self {
            Self::DataBatch => [
                "文件长出新会话（右端 sesno 前进）",
                "POST /api/v1/update/execute（选中该库，排上重试窗口后清账）",
                "重启进程（账本在进程内）",
            ],
            Self::ModelOnly | Self::WholeLibraryRetryLimit => [
                "修好原因后 POST /api/v1/update/execute（选中已追平且无在跑批次或数据失败账的库，清除模型重试限制并尝试补算。整库重算用 POST /api/v1/dbnums/{dbnum}/model/rebuild）",
                "文件长出新会话（右端 sesno 前进；旧账作废，从头再数）",
                "重启进程（账本在进程内；启动核对会再排，从头再数）",
            ],
        }
    }
}

#[derive(Debug, Clone)]
pub struct BatchFailureEntry {
    pub streak: u32,
    pub cause: ParkCause,
    pub end_sesno: i32,
    pub park_after: u32,
    pub last_reason: String,
    pub first_at: String,
    pub last_at: String,
    pub park_announced: bool,
    pub retry_at: Option<Instant>,
}

impl BatchFailureEntry {
    pub fn parked(&self) -> bool {
        self.streak >= self.park_after
    }
}

#[derive(Debug, Clone)]
pub struct WholeLibraryRetryEntry {
    pub failed_runs: u32,
    pub limit: usize,
    pub end_sesno: i32,
    pub last_reason: String,
    pub first_at: String,
    pub last_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WholeLibraryRun {
    pub failed_runs: u32,
    pub limit: usize,
}

impl WholeLibraryRun {
    pub fn capped(&self) -> bool {
        self.limit > 0 && self.failed_runs as usize >= self.limit
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkedVerdict {
    pub streak: u32,
    pub park_after: u32,
    pub cause: ParkCause,
    pub first_notice: bool,
    pub end_sesno: i32,
    pub last_reason: String,
    pub first_at: String,
    pub last_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackoffVerdict {
    pub streak: u32,
    pub park_after: u32,
    pub left: Duration,
    pub last_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchFailurePeek {
    pub parked: bool,
    pub streak: u32,
    pub park_after: u32,
    pub cause: ParkCause,
    pub end_sesno: i32,
    pub last_reason: String,
    pub last_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleasedBatchFailure {
    pub cause: Option<ParkCause>,
    pub streak: u32,
    pub parked: bool,
    pub whole_library_failed_runs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataFailureBooking {
    Record,
    Untouched,
    Clear,
}

#[derive(Default)]
pub struct BatchFailureLedger {
    pub entries: HashMap<u32, BatchFailureEntry>,
    pub whole_library: HashMap<u32, WholeLibraryRetryEntry>,
    pub completed_apply_windows: HashMap<u32, (i32, i32, Instant)>,
}

impl BatchFailureLedger {
    pub fn record_caused(
        &mut self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
        now_rfc3339: &str,
        cause: ParkCause,
        park_after: u32,
    ) -> u32 {
        let entry = self
            .entries
            .entry(dbnum)
            .and_modify(|entry| {
                if end_sesno > entry.end_sesno {
                    entry.streak = 0;
                    entry.first_at = now_rfc3339.to_string();
                    entry.park_announced = false;
                }
            })
            .or_insert_with(|| BatchFailureEntry {
                streak: 0,
                cause,
                end_sesno,
                park_after,
                last_reason: String::new(),
                first_at: now_rfc3339.to_string(),
                last_at: now_rfc3339.to_string(),
                park_announced: false,
                retry_at: None,
            });
        entry.streak += 1;
        entry.cause = cause;
        entry.end_sesno = end_sesno;
        entry.park_after = park_after;
        entry.last_reason = reason.to_string();
        entry.last_at = now_rfc3339.to_string();
        entry.retry_at = None;
        entry.streak
    }

    pub fn hold_until(&mut self, dbnum: u32, retry_at: Instant) {
        if let Some(entry) = self.entries.get_mut(&dbnum) {
            entry.retry_at = Some(retry_at);
        }
    }

    pub fn backoff(&self, dbnum: u32, file_latest_sesno: i32, now: Instant) -> Option<BackoffVerdict> {
        let entry = self.entries.get(&dbnum)?;
        if file_latest_sesno > entry.end_sesno || entry.parked() {
            return None;
        }
        let left = entry
            .retry_at?
            .checked_duration_since(now)
            .filter(|left| !left.is_zero())?;
        Some(BackoffVerdict {
            streak: entry.streak,
            park_after: entry.park_after,
            left,
            last_reason: entry.last_reason.clone(),
        })
    }

    pub fn is_blocked_for_end(&self, dbnum: u32, file_latest_sesno: i32, now: Instant) -> bool {
        let Some(entry) = self.entries.get(&dbnum) else {
            return false;
        };
        if file_latest_sesno > entry.end_sesno {
            return false;
        }
        entry.parked()
            || entry
                .retry_at
                .and_then(|at| at.checked_duration_since(now))
                .is_some_and(|left| !left.is_zero())
    }

    pub fn record_whole_library_failure(
        &mut self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
        now_rfc3339: &str,
        limit: usize,
    ) -> WholeLibraryRun {
        let entry = self
            .whole_library
            .entry(dbnum)
            .and_modify(|entry| {
                if end_sesno > entry.end_sesno {
                    entry.failed_runs = 0;
                    entry.first_at = now_rfc3339.to_string();
                }
            })
            .or_insert_with(|| WholeLibraryRetryEntry {
                failed_runs: 0,
                limit,
                end_sesno,
                last_reason: String::new(),
                first_at: now_rfc3339.to_string(),
                last_at: now_rfc3339.to_string(),
            });
        entry.failed_runs += 1;
        entry.limit = limit;
        entry.end_sesno = end_sesno;
        entry.last_reason = reason.to_string();
        entry.last_at = now_rfc3339.to_string();
        WholeLibraryRun {
            failed_runs: entry.failed_runs,
            limit,
        }
    }

    pub fn clear(&mut self, dbnum: u32) {
        self.entries.remove(&dbnum);
        self.whole_library.remove(&dbnum);
    }

    pub fn release(&mut self, dbnum: u32) -> Option<ReleasedBatchFailure> {
        let entry = self
            .entries
            .get(&dbnum)
            .map(|entry| (entry.cause, entry.streak, entry.parked()));
        let whole_library_failed_runs = self
            .whole_library
            .get(&dbnum)
            .map(|entry| entry.failed_runs);
        if entry.is_none() && whole_library_failed_runs.is_none() {
            return None;
        }
        self.clear(dbnum);
        Some(ReleasedBatchFailure {
            cause: entry.map(|(cause, _, _)| cause),
            streak: entry.map_or(0, |(_, streak, _)| streak),
            parked: entry.is_some_and(|(_, _, parked)| parked),
            whole_library_failed_runs: whole_library_failed_runs.unwrap_or(0),
        })
    }

    pub fn parked_streak(&mut self, dbnum: u32, file_latest_sesno: i32) -> Option<ParkedVerdict> {
        let entry = self.entries.get_mut(&dbnum)?;
        if file_latest_sesno > entry.end_sesno {
            self.clear(dbnum);
            return None;
        }
        if !entry.parked() {
            return None;
        }
        let first_notice = !std::mem::replace(&mut entry.park_announced, true);
        Some(ParkedVerdict {
            streak: entry.streak,
            park_after: entry.park_after,
            cause: entry.cause,
            first_notice,
            end_sesno: entry.end_sesno,
            last_reason: entry.last_reason.clone(),
            first_at: entry.first_at.clone(),
            last_at: entry.last_at.clone(),
        })
    }

    pub fn peek(&self, dbnum: u32, file_latest_sesno: i32) -> Option<BatchFailurePeek> {
        let entry = self.entries.get(&dbnum)?;
        Some(BatchFailurePeek {
            parked: file_latest_sesno <= entry.end_sesno && entry.parked(),
            streak: entry.streak,
            park_after: entry.park_after,
            cause: entry.cause,
            end_sesno: entry.end_sesno,
            last_reason: entry.last_reason.clone(),
            last_at: entry.last_at.clone(),
        })
    }

    pub fn note_completed_apply_window(
        &mut self,
        dbnum: u32,
        applied_before: i32,
        applied_after: i32,
        now: Instant,
    ) {
        if applied_after <= applied_before {
            return;
        }
        self.completed_apply_windows
            .insert(dbnum, (applied_before, applied_after, now));
    }

    pub fn clear_completed_apply_window(&mut self, dbnum: u32) {
        self.completed_apply_windows.remove(&dbnum);
    }

    pub fn apply_window_already_completed(
        &self,
        dbnum: u32,
        applied_before: i32,
        file_latest_sesno: i32,
        now: Instant,
    ) -> Option<i32> {
        let &(recorded_before, recorded_after, at) = self.completed_apply_windows.get(&dbnum)?;
        if now.saturating_duration_since(at) <= STALE_APPLY_WINDOW_GRACE
            && recorded_before == applied_before
            && file_latest_sesno <= recorded_after
        {
            Some(recorded_after)
        } else {
            None
        }
    }

    pub fn failure_snapshot(&self, now: Instant) -> Option<serde_json::Value> {
        if self.entries.is_empty() {
            return None;
        }
        Some(serde_json::Value::Object(
            self.entries
                .iter()
                .map(|(dbnum, entry)| {
                    (
                        dbnum.to_string(),
                        serde_json::json!({
                            "streak": entry.streak,
                            "parked": entry.parked(),
                            "park_after": entry.park_after,
                            "auto_retry_left": entry.park_after.saturating_sub(entry.streak),
                            "retry_in_secs": entry
                                .retry_at
                                .filter(|_| !entry.parked())
                                .map(|at| at.saturating_duration_since(now).as_secs()),
                            "cause": entry.cause.as_str(),
                            "unblock": entry.cause.unblock(),
                            "end_sesno": entry.end_sesno,
                            "reason": entry.last_reason,
                            "first_at": entry.first_at,
                            "last_at": entry.last_at,
                        }),
                    )
                })
                .collect(),
        ))
    }

    pub fn whole_library_snapshot(&self) -> Option<serde_json::Value> {
        if self.whole_library.is_empty() {
            return None;
        }
        Some(serde_json::Value::Object(
            self.whole_library
                .iter()
                .map(|(dbnum, entry)| {
                    let run = WholeLibraryRun {
                        failed_runs: entry.failed_runs,
                        limit: entry.limit,
                    };
                    (
                        dbnum.to_string(),
                        serde_json::json!({
                            "failed_runs": entry.failed_runs,
                            "limit": entry.limit,
                            "capped": run.capped(),
                            "end_sesno": entry.end_sesno,
                            "reason": entry.last_reason,
                            "first_at": entry.first_at,
                            "last_at": entry.last_at,
                        }),
                    )
                })
                .collect(),
        ))
    }
}

pub fn batch_failure_blocks_data_phase(
    state: TaskOutcomeState,
    batch_status: Option<DataBatchOutcome>,
) -> bool {
    match batch_status {
        Some(DataBatchOutcome::Failed) => true,
        Some(DataBatchOutcome::Applied) | Some(DataBatchOutcome::Skipped) => false,
        None => matches!(state, TaskOutcomeState::Failed | TaskOutcomeState::Partial),
    }
}

pub fn data_failure_booking(
    intent: BatchIntent,
    state: TaskOutcomeState,
    batch_status: Option<DataBatchOutcome>,
    retriable_root_failures: usize,
) -> DataFailureBooking {
    // 冻结源换代时由后继任务交付，本轮既不抹掉失败记录，也不计为新的失败。
    if state == TaskOutcomeState::Yielded {
        return DataFailureBooking::Untouched;
    }
    if !matches!(state, TaskOutcomeState::Failed | TaskOutcomeState::Partial) {
        return DataFailureBooking::Clear;
    }
    if intent == BatchIntent::ModelOnly && batch_status.is_none() && retriable_root_failures > 0 {
        return DataFailureBooking::Untouched;
    }
    if batch_failure_blocks_data_phase(state, batch_status) {
        DataFailureBooking::Record
    } else {
        DataFailureBooking::Clear
    }
}

pub fn capped_booking(
    booking: DataFailureBooking,
    intent: BatchIntent,
    run: Option<&WholeLibraryRun>,
) -> (DataFailureBooking, ParkCause) {
    if booking == DataFailureBooking::Untouched && run.is_some_and(WholeLibraryRun::capped) {
        return (DataFailureBooking::Record, ParkCause::WholeLibraryRetryLimit);
    }
    let cause = if intent == BatchIntent::ModelOnly {
        ParkCause::ModelOnly
    } else {
        ParkCause::DataBatch
    };
    (booking, cause)
}

pub fn whole_library_cap_message(dbnum: u32, run: WholeLibraryRun, last_failure: &str) -> String {
    format!(
        "dbnum={dbnum} 整库模型重排已连续失败 {} 次，到上限（{}，配置 model_whole_library_retry_limit），不再自动重排：\
         这个库的模型水位从没盖过，每次重试都要把全库重算一遍。最近一次：{last_failure}。\
         解除：修好原因后 POST /api/v1/update/execute（再试一次，从头再数）或 POST /api/v1/dbnums/{dbnum}/model/rebuild\
         （人工整库重排，成了账就清）；保存新会话或重启服务也会从头再数",
        run.failed_runs, run.limit
    )
}

pub fn format_batch_failure_log_message(
    dbnum: u32,
    end_sesno: i32,
    reason: &str,
    cause: ParkCause,
    streak: u32,
    park_after: u32,
    wait: Option<Duration>,
) -> String {
    match cause {
        ParkCause::DataBatch if streak < park_after => format!(
            "dbnum={dbnum} 数据批次失败已记入失败日志（同右端第 {streak} 次，右端 {end_sesno} 未前进，上限 {park_after}）：\
             必备数据库，{}还会自动重试 {} 次；原因：{reason}；账本见 /health 的 batch_failures 或 logs/batch-failures-*.jsonl",
            wait.map_or(String::new(), |wait| format!("{} 秒后自动重试，", wait.as_secs())),
            park_after - streak
        ),
        ParkCause::DataBatch => format!(
            "dbnum={dbnum} 数据批次失败已记入失败日志（同右端第 {streak} 次，右端 {end_sesno} 未前进，上限 {park_after}），\
             重扫不再自动重跑该库；保存新会话或人工执行即恢复；原因：{reason}；账本见 /health 的 batch_failures 或 logs/batch-failures-*.jsonl"
        ),
        ParkCause::ModelOnly | ParkCause::WholeLibraryRetryLimit => format!(
            "dbnum={dbnum} 模型任务失败已记入失败日志（原因 {}，同右端第 {streak} 次，右端 {end_sesno} 未前进），\
             重扫不再自动重跑该库；原因：{reason}；解除：{}；账本见 /health 的 batch_failures",
            cause.as_str(),
            cause.unblock().join("；")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_parks_resets_on_new_session_and_peeks_readonly() {
        let mut ledger = BatchFailureLedger::default();
        assert_eq!(
            ledger.record_caused(7997, 10, "err1", "t1", ParkCause::DataBatch, DATA_BATCH_PARK_AFTER),
            1
        );
        let peek = ledger.peek(7997, 10).expect("peek");
        assert!(peek.parked);
        assert!(ledger.peek(7997, 11).is_some_and(|p| !p.parked));
        let verdict = ledger.parked_streak(7997, 10).expect("parked");
        assert!(verdict.first_notice);
        assert!(!ledger.parked_streak(7997, 10).expect("second").first_notice);
        assert!(ledger.parked_streak(7997, 11).is_none());
        assert!(ledger.peek(7997, 11).is_none());
    }

    #[test]
    fn meta_backoff_holds_until_expiry_without_parking() {
        let t0 = Instant::now();
        let mut ledger = BatchFailureLedger::default();
        let streak = ledger.record_caused(8191, 100, "locked", "t1", ParkCause::DataBatch, essential::PARK_AFTER);
        assert_eq!(streak, 1);
        let wait = essential::retry_backoff(streak).expect("backoff");
        ledger.hold_until(8191, t0 + wait);
        assert!(ledger.backoff(8191, 100, t0 + Duration::from_secs(2)).is_some());
        assert!(ledger.backoff(8191, 100, t0 + wait).is_none());
        assert!(ledger.parked_streak(8191, 100).is_none());
    }

    #[test]
    fn whole_library_retry_caps_untouched_booking() {
        let booking = data_failure_booking(BatchIntent::ModelOnly, TaskOutcomeState::Partial, None, 2);
        assert_eq!(booking, DataFailureBooking::Untouched);
        let run = WholeLibraryRun {
            failed_runs: 3,
            limit: 3,
        };
        assert_eq!(
            capped_booking(booking, BatchIntent::ModelOnly, Some(&run)),
            (DataFailureBooking::Record, ParkCause::WholeLibraryRetryLimit)
        );
    }

    #[test]
    fn idle_panic_ledger_parks_after_max_attempts_on_same_reason() {
        let mut idle = IdlePanicLedger::new();
        for n in 1..MAX_ATTEMPTS {
            assert_eq!(idle.record("same", "t"), n);
            assert!(!idle.parked());
        }
        assert_eq!(idle.record("same", "t"), MAX_ATTEMPTS);
        assert!(idle.parked());
        idle.clear_streak();
        assert!(!idle.parked());
    }
}

#[test]
fn yielded_source_replacement_preserves_the_existing_failure_ledger() {
    for intent in [BatchIntent::ApplyWindow, BatchIntent::ModelOnly, BatchIntent::Reinitialize] {
        for batch in [None, Some(DataBatchOutcome::Applied), Some(DataBatchOutcome::Failed)] {
            assert_eq!(
                data_failure_booking(intent, TaskOutcomeState::Yielded, batch, 0),
                DataFailureBooking::Untouched,
            );
        }
    }
}
