#![allow(unused_imports)]
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use aios_core::options::DbOption;
use chrono::Local;
use futures::FutureExt;
use serde::Serialize;
use surrealdb::{Surreal, engine::any::Any};

use crate::data_interface::batch_scheduler::{BatchScheduler, DispatchOutcome, FrozenBatch};
use crate::data_interface::manual_update::{
    BatchStatus, DataBatchResult, FileCandidate, ManualUpdateEvent, ManualUpdateProgress,
    ManualUpdateStatus, ModelUnitResult, UnitGenStatus, UnitKind, UnitTask,
    aggregate_manual_status, include_model_side_effect_failure, merge_unit_worklist,
};
use crate::data_interface::model_update_plan::{ModelWorkAction, ModelWorkItem};
use crate::data_interface::task_registry::{TaskRegistry, TaskState, TaskStep};
use crate::data_interface::tidb_manager::AiosDBManager;


use super::{DATA_BATCH_PARK_AFTER, MAX_ATTEMPTS, data_batch_failure_blocker, data_batch_park_after, ledger_failure_sentence, mark_generation_failed};

/// 空闲轮 panic 账本：同一句话连撞了几轮、一共几次、最近一次长什么样。
///
/// 为什么需要它：现场 2026-08-08 那份日志里，`range end index 172 out of range for
/// slice of length 168` 逐字相同地刷了 46 次，间隔正好一个 [`IDLE_WAKE`]——一个确定
/// 性 panic 每 30 秒重演一次，把真正该被看见的东西全顶出了屏幕。而这条路上**一个
/// 计数都没有**：panic 被 [`isolate_panic`] 接住就回主循环，没有任何账管它。
/// 重试第 2 轮和第 46 轮是同一件事，只是没人喊停。
///
/// 上限：同一句话连撞 [`MAX_ATTEMPTS`] 轮就不再跑空闲轮。复活条件
/// 也对齐「来了新东西就归零」——真跑过一个批次就重新开始；换了一句 panic 是另一个
/// 故障，计数从头算。
///
/// 停跑是有代价的（房间收敛与范围重扫都在空闲轮里），所以它必须在外面看得见，
/// 而不是只留一行滚走的日志：账本随 `/health` 的 `idle_round_panic` 一起摆出去。
pub(crate) struct IdlePanicLedger {
    pub(crate) total: u64,
    pub(crate) streak: u32,
    pub(crate) reason: Option<String>,
    pub(crate) first_at: Option<String>,
    pub(crate) last_at: Option<String>,
}

impl IdlePanicLedger {
    pub(crate) const fn new() -> Self {
        Self {
            total: 0,
            streak: 0,
            reason: None,
            first_at: None,
            last_at: None,
        }
    }

    /// 记一次 panic，返回这句话连续第几轮。换了一句就从 1 重新数。
    pub(crate) fn record(&mut self, reason: &str, now: &str) -> u32 {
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

    /// 真跑过活就归零连撞计数；累计数与最近一次原样留着，那是给人看的账。
    pub(crate) fn clear_streak(&mut self) {
        self.streak = 0;
    }

    pub(crate) fn parked(&self) -> bool {
        self.streak >= MAX_ATTEMPTS
    }
}

pub(crate) static IDLE_PANIC: std::sync::Mutex<IdlePanicLedger> =
    std::sync::Mutex::new(IdlePanicLedger::new());

pub(crate) fn idle_panic_ledger() -> std::sync::MutexGuard<'static, IdlePanicLedger> {
    IDLE_PANIC
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `/health` 用：从没 panic 过是 `null`，否则是这本账。
pub fn idle_round_panic_snapshot() -> Option<serde_json::Value> {
    let ledger = idle_panic_ledger();
    let reason = ledger.reason.clone()?;
    Some(serde_json::json!({
        "total": ledger.total,
        "streak": ledger.streak,
        "parked": ledger.parked(),
        "reason": reason,
        "first_at": ledger.first_at,
        "last_at": ledger.last_at,
    }))
}

/// 一个库为什么停了自动重跑。**停法只有一套**——记进 [`BatchFailureLedger`]、挂本库的阶段阻断、重扫与稳态补偿
/// 都不再排它——这里只记是哪一种原因把它送进来的，好让人知道该修什么、用哪条路解除。三种原因谁先到谁算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParkCause {
    /// 数据窗口没收口（或带数据窗口的任务没跑到数据步）。
    DataBatch,
    /// `ModelOnly` 失败，而且没有一根还会按退避重试：失败的根都已判死（同错连败
    /// `model_root_ledger::DEAD_ROOT_STREAK` 次），或败在没有逐根的账可托付的地方（冻结重扫、规划、收尾那一笔）。
    /// 见 [`data_failure_booking`]。
    ModelOnly,
    /// 整库重排（起点 0 的 `ModelOnly`）连着失败到了 `options::model_whole_library_retry_limit`（缺省 3）。
    /// 败在还会重试的根上本来不停跑，但这种库每次重试都把全库重算一遍，所以另设这道次数上限
    /// （[`note_whole_library_failure`] / [`capped_booking`]）。
    WholeLibraryRetryLimit,
}

impl ParkCause {
    /// `/health.batch_failures.<dbnum>.cause` 与失败日志 `park_cause` 用的那个词。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DataBatch => "data_batch",
            Self::ModelOnly => "model_only",
            Self::WholeLibraryRetryLimit => "whole_library_retry_limit",
        }
    }

    /// 怎么解除。三种原因清的都是同一本账，「人工」那一条现在也是同一条：`POST /api/v1/update/execute` 是通用的
    /// 「再试一次」（2026-11-12）。数据窗口失败的库还有窗口可跑，它清账并重跑窗口；模型侧停下来的库数据多半已经
    /// 追平——它在「已是最新」早退之前同样清账、清失败根的退避（`manual_update::release_model_retry`），模型补算随
    /// 这次执行重新排队（`startup_reconcile::reconcile_model_catch_up`）。此前那条早退在清账之前，模型侧停下来的库
    /// 人工执行解不开，只能整库重排；整库重排（`model_full_rebuild_enabled` 缺省开着）仍然可用——它从头重算全库，
    /// 排的任务不过 park 那道闸，成了就清账。
    pub fn unblock(self) -> [&'static str; 3] {
        match self {
            Self::DataBatch => [
                "文件长出新会话（右端 sesno 前进）",
                "POST /api/v1/update/execute（显式重试，立即清零）",
                "重启进程（账本在进程内）",
            ],
            Self::ModelOnly | Self::WholeLibraryRetryLimit => [
                "修好原因后 POST /api/v1/update/execute（显式重试：清账、清失败根的退避，模型补算立即重排，从头再数；不成仍会停下。要把全库从头重算一遍用 POST /api/v1/dbnums/{dbnum}/model/rebuild）",
                "文件长出新会话（右端 sesno 前进；旧账作废，从头再数）",
                "重启进程（账本在进程内；启动核对会再排，从头再数）",
            ],
        }
    }

    /// 测试用：往进程全局的失败账里直接记一笔这种原因的失败（生产路径是 `note_batch_failure`，它还要写日志）。
    /// 写成带缩进的关联函数而不是顶格的 `#[cfg(test)]` 自由函数：本文件有源码钉按第一个顶格的
    /// `#[cfg(test)]` 切「生产代码」。
    #[cfg(test)]
    pub(crate) fn record_for_tests(self, dbnum: u32, end_sesno: i32, reason: &str) -> u32 {
        batch_failure_ledger().record_caused(
            dbnum,
            end_sesno,
            reason,
            "2026-11-12T05:30:00+08:00",
            self,
            DATA_BATCH_PARK_AFTER,
        )
    }
}

/// 数据批次连续失败账本里的一个 dbnum。
#[derive(Debug, Clone)]
pub(crate) struct BatchFailureEntry {
    /// 连续失败次数（成功 / 右端前进 / 人工执行清零）。
    pub(crate) streak: u32,
    /// 最近一次失败是哪一种原因记进来的。
    pub(crate) cause: ParkCause,
    /// 连败期间观察到的窗口右端。右端前进 = 有人保存了新会话，旧账作废。
    pub(crate) end_sesno: i32,
    /// 记这一次时生效的停跑上限：连着失败到这个数就停（[`data_batch_park_after`]：Meta 相 3，其余 1）。
    /// 存下来，判停与 `/health` 就不必再去问这个库是哪一相的。
    pub(crate) park_after: u32,
    pub(crate) last_reason: String,
    pub(crate) first_at: String,
    pub(crate) last_at: String,
    /// 本次 park 生效以来，「不再自动重跑」这件事有没有被落盘报过。
    ///
    /// 重扫每个对账周期（默认 300s）都会再问一次 park，而答案在解除之前恒为是：
    /// 不记这一位，一个坏库一天能往 `logs/` 里灌近 300 行同样的话，真正要看的
    /// 那条失败原因会被冲得找不着。
    pub(crate) park_announced: bool,
    /// 还没到停跑次数时，下一次自动重试最早什么时候（ADR-110：必备数据库第 1 次失败后 10 秒、第 2 次后 30 秒，
    /// [`note_batch_failure`] 填）。到期之前发现轮不重排这个库（[`batch_failure_backoff`]）：不记这一格，失败之后紧跟着的
    /// 任何一轮重扫（SYST 入库后的范围刷新、换阶段重扫）都会当场重排它，两次重试几百毫秒就用完了。不退避的是 `None`。
    pub(crate) retry_at: Option<Instant>,
}

impl BatchFailureEntry {
    pub(crate) fn parked(&self) -> bool {
        self.streak >= self.park_after
    }
}

/// 整库重排连败账里的一个 dbnum（[`BatchFailureLedger::whole_library`]）：还没到停跑那一步的计数。
#[derive(Debug, Clone)]
pub(crate) struct WholeLibraryRetryEntry {
    /// 同右端连着失败了几次整库重排（成了 / 右端前进 / 清账归零）。
    pub(crate) failed_runs: u32,
    /// 记这一次时生效的上限（`0` = 不限）。存下来是为了 `/health` 摆得出「第几次 / 上限」而不必再读配置。
    pub(crate) limit: usize,
    pub(crate) end_sesno: i32,
    pub(crate) last_reason: String,
    pub(crate) first_at: String,
    pub(crate) last_at: String,
}

/// 记完一次整库重排失败之后的结果（[`note_whole_library_failure`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WholeLibraryRun {
    /// 同右端连续第几次。
    pub failed_runs: u32,
    /// 上限（`options::model_whole_library_retry_limit`）；`0` = 不限。
    pub limit: usize,
}

impl WholeLibraryRun {
    /// 到没到上限。`limit == 0` 永远不到。
    pub(crate) fn capped(&self) -> bool {
        self.limit > 0 && self.failed_runs as usize >= self.limit
    }
}

/// 重扫问「这个库还自动重跑吗」时的回答。
pub(crate) struct ParkedVerdict {
    pub streak: u32,
    /// 这个库的停跑上限（连着失败到这个数就停）。
    pub park_after: u32,
    /// 为什么停的（[`ParkCause`]）。
    pub cause: ParkCause,
    /// 本轮是不是这次 park 的**第一次**报出。只有它为真时才该落盘，见
    /// [`BatchFailureEntry::park_announced`]。
    pub first_notice: bool,
    pub end_sesno: i32,
    pub last_reason: String,
    pub first_at: String,
    pub last_at: String,
}

/// 数据批次失败账本（进程内，dbnum → 失败详情）。
///
/// 批次失败后 `mark_failed` 只给当前 epoch 挂一条阻断（只挡肇事库，ADR-094 D1），而周期对账重扫
/// （`AIOS_WATCH_RECONCILE_SECS`，默认 300s）会装新 epoch，把水位没动的库重新入队。
/// 数据批次不自动重试：同一 dbnum 在窗口右端没有前进时，第一次失败
/// （[`DATA_BATCH_PARK_AFTER`]）就停，失败原因写入 `logs/batch-failures-*.jsonl`。
/// 重扫侧不再自动入队（park），改记 manifest blocker，让阶段可见地不就绪。
/// 复活：文件长出新会话（右端前进，[`Self::parked_streak`] 顺带清账）或人工执行
/// （POST /update/execute：有窗口可跑的库 → [`reset_batch_failure`]；数据已是最新的库 →
/// [`release_batch_failure`]，2026-11-12 起）。成功一次即清零。重启即清零。
///
/// 账里另有一栏 [`Self::whole_library`]：整库重排（起点 0 的 `ModelOnly`）败在还会重试的根上时**不** park，
/// 只在这一栏记次数；连着记到上限才转成上面那种 park（原因记 [`ParkCause::WholeLibraryRetryLimit`]）。两栏同生共死：
/// 清账（成功、人工执行）与右端前进都一起清——停法、解除都只有一套。
///
/// [`DATA_BATCH_PARK_AFTER`]: DATA_BATCH_PARK_AFTER
#[derive(Default)]
pub(crate) struct BatchFailureLedger {
    pub(crate) entries: std::collections::HashMap<u32, BatchFailureEntry>,
    /// 整库重排连败的次数（没到上限、还没 park 的那一段）。
    pub(crate) whole_library: std::collections::HashMap<u32, WholeLibraryRetryEntry>,
}

impl BatchFailureLedger {
    /// 记一次失败，返回该 dbnum 连续第几次。右端比上次前进的按新一轮从 1 数起。
    #[cfg(test)]
    pub(crate) fn record(&mut self, dbnum: u32, end_sesno: i32, reason: &str, now: &str) -> u32 {
        self.record_caused(
            dbnum,
            end_sesno,
            reason,
            now,
            ParkCause::DataBatch,
            DATA_BATCH_PARK_AFTER,
        )
    }

    /// [`Self::record`] 的本体，带上这次是哪种原因、连着失败几次就停（`park_after`）。
    pub(crate) fn record_caused(
        &mut self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
        now: &str,
        cause: ParkCause,
        park_after: u32,
    ) -> u32 {
        let entry = self
            .entries
            .entry(dbnum)
            .and_modify(|entry| {
                if end_sesno > entry.end_sesno {
                    // 右端前进 = 有人保存了新会话，这是新一轮：连败从 1 数起，
                    // 「不再自动重跑」那句也要允许被重新报一次。
                    entry.streak = 0;
                    entry.first_at = now.to_string();
                    entry.park_announced = false;
                }
            })
            .or_insert_with(|| BatchFailureEntry {
                streak: 0,
                cause,
                end_sesno,
                park_after,
                last_reason: String::new(),
                first_at: now.to_string(),
                last_at: now.to_string(),
                park_announced: false,
                retry_at: None,
            });
        entry.streak += 1;
        entry.cause = cause;
        entry.end_sesno = end_sesno;
        entry.park_after = park_after;
        entry.last_reason = reason.to_string();
        entry.last_at = now.to_string();
        // 退避是跟着「这一次失败」走的：记新的一次先清掉，要退避的由调用方紧接着填（[`Self::hold_until`]）。
        entry.retry_at = None;
        entry.streak
    }

    /// 给刚记的这一次失败定下「最早什么时候自动重试」。账上没有这个库（刚被清掉）就算了。
    pub(crate) fn hold_until(&mut self, dbnum: u32, retry_at: Instant) {
        if let Some(entry) = self.entries.get_mut(&dbnum) {
            entry.retry_at = Some(retry_at);
        }
    }

    /// 该 dbnum 在这个观察右端下是不是还在等退避到期：失败过、没到停跑次数、还会自动重试，但不是现在。只读。
    ///
    /// 右端前进的旧账不算（有人存了新会话，该当场跑；账由 [`Self::parked_streak`] 清），已经停跑的不算（那是 park）。
    pub(crate) fn backoff(&self, dbnum: u32, file_latest_sesno: i32, now: Instant) -> Option<BackoffVerdict> {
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

    /// 记一次整库重排失败（败在还会重试的根上、没 park 的那种），返回同右端连续第几次。
    /// 右端比上次前进的按新一轮从 1 数起——与 [`Self::record_caused`] 同一条规矩。
    pub(crate) fn record_whole_library_failure(
        &mut self,
        dbnum: u32,
        end_sesno: i32,
        reason: &str,
        now: &str,
        limit: usize,
    ) -> WholeLibraryRun {
        let entry = self
            .whole_library
            .entry(dbnum)
            .and_modify(|entry| {
                if end_sesno > entry.end_sesno {
                    entry.failed_runs = 0;
                    entry.first_at = now.to_string();
                }
            })
            .or_insert_with(|| WholeLibraryRetryEntry {
                failed_runs: 0,
                limit,
                end_sesno,
                last_reason: String::new(),
                first_at: now.to_string(),
                last_at: now.to_string(),
            });
        entry.failed_runs += 1;
        entry.limit = limit;
        entry.end_sesno = end_sesno;
        entry.last_reason = reason.to_string();
        entry.last_at = now.to_string();
        WholeLibraryRun {
            failed_runs: entry.failed_runs,
            limit,
        }
    }

    pub(crate) fn clear(&mut self, dbnum: u32) {
        self.entries.remove(&dbnum);
        self.whole_library.remove(&dbnum);
    }

    /// 该 dbnum 在这个观察右端下是否已停跑自动重试。
    ///
    /// 右端前进说明有人在动这个库——旧账当场作废并放行，这正是「新触发到来时
    /// 清零重试」的兑现：watch 事件与对账重扫都汇入同一次整面扫描，能把 park
    /// 解开的不是事件本身，而是文件里真的多了会话。
    pub(crate) fn parked_streak(&mut self, dbnum: u32, file_latest_sesno: i32) -> Option<ParkedVerdict> {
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

    /// [`Self::parked_streak`] 的只读形态：同一条规矩（文件右端前进了的旧账不算停），但不清账、
    /// 不动「首次告知」。账上有这个库就回这一页。
    pub(crate) fn peek(&self, dbnum: u32, file_latest_sesno: i32) -> Option<BatchFailurePeek> {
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
}

pub(crate) static BATCH_FAILURES: std::sync::LazyLock<std::sync::Mutex<BatchFailureLedger>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(BatchFailureLedger::default()));

pub(crate) fn batch_failure_ledger() -> std::sync::MutexGuard<'static, BatchFailureLedger> {
    BATCH_FAILURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 重扫侧的 park 查询（见 [`BatchFailureLedger`]）：返回 `Some(..)` 表示该 dbnum
/// 已经失败过且文件右端没有前进，本轮不要再自动入队。
///
/// **这个查询有副作用**：它顺手把「已经报过 park 了」记下来，所以调用方拿到的
/// `first_notice` 每次 park 只会为真一次。查询与记账合一是有意的——分成两步就会
/// 出现「问了但没记」的路径，那时落盘要么每 300s 一条、要么一条都没有。
pub(crate) fn batch_failure_parked(dbnum: u32, file_latest_sesno: i32) -> Option<ParkedVerdict> {
    batch_failure_ledger().parked_streak(dbnum, file_latest_sesno)
}

/// 发现轮问「这个库现在能不能重排」时的另一种回答：还会自动重试，但退避没到期（[`batch_failure_backoff`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackoffVerdict {
    pub streak: u32,
    pub park_after: u32,
    /// 离自动重试还有多久。
    pub left: Duration,
    pub last_reason: String,
}

/// 入队前的退避查询（ADR-110）：返回 `Some(..)` 表示该 dbnum 刚失败过、还会自动重试、但退避没到期，本轮不要排它。
/// 只读，不动账。到期的那一轮重扫由 worker 主循环补（`essential_data::take_due_retry`）。
pub(crate) fn batch_failure_backoff(dbnum: u32, file_latest_sesno: i32) -> Option<BackoffVerdict> {
    batch_failure_ledger().backoff(dbnum, file_latest_sesno, Instant::now())
}

pub(crate) const STALE_APPLY_WINDOW_GRACE: Duration = Duration::from_secs(30);

pub(crate) fn completed_apply_windows()
-> &'static std::sync::Mutex<std::collections::HashMap<u32, (i32, i32, Instant)>> {
    static MAP: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<u32, (i32, i32, Instant)>>,
    > = std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 记录刚收口的一笔 `ApplyWindow` 水位跃迁（`applied_before -> applied_after`），供
/// `enqueue_discovered` 过滤掉在本次执行期间按旧水位扫出来的过期 `ApplyWindow`，避免
/// 紧接着再排一笔 0 变更空任务覆盖真实 `partial` 回执。
pub(crate) fn note_completed_apply_window(dbnum: u32, applied_before: i32, applied_after: i32) {
    if applied_after <= applied_before {
        return;
    }
    let mut guard = completed_apply_windows()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert(dbnum, (applied_before, applied_after, Instant::now()));
}

pub(crate) fn clear_completed_apply_window(dbnum: u32) {
    let mut guard = completed_apply_windows()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.remove(&dbnum);
}

pub(crate) fn apply_window_already_completed(
    dbnum: u32,
    applied_before: i32,
    file_latest_sesno: i32,
) -> Option<i32> {
    let guard = completed_apply_windows()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let &(recorded_before, recorded_after, at) = guard.get(&dbnum)?;
    if at.elapsed() <= STALE_APPLY_WINDOW_GRACE
        && recorded_before == applied_before
        && file_latest_sesno <= recorded_after
    {
        Some(recorded_after)
    } else {
        None
    }
}

/// 失败账上一个库的那一页，只读地看（[`peek_batch_failure`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchFailurePeek {
    /// 按巡检的规矩算，此刻是不是已停自动重跑（失败之后文件又有新会话的不算）。
    pub parked: bool,
    pub streak: u32,
    /// 这个库的停跑上限（连着失败到这个数就停）。
    pub park_after: u32,
    pub cause: ParkCause,
    pub end_sesno: i32,
    pub last_reason: String,
    pub last_at: String,
}

/// [`batch_failure_parked`] 的只读窥视（Spec 041 的生成预检与节点入库接口用）：判法相同，账与「首次告知」
/// 都不动——预检每点一次节点就问一次，不能替巡检把账清了、把那句「不再自动重跑」先报掉。
pub(crate) fn peek_batch_failure(dbnum: u32, file_latest_sesno: i32) -> Option<BatchFailurePeek> {
    batch_failure_ledger().peek(dbnum, file_latest_sesno)
}

/// 人工执行是显式的重试指令：清掉该库的连败账，park 立即解除。
pub(crate) fn reset_batch_failure(dbnum: u32) {
    batch_failure_ledger().clear(dbnum);
}

/// [`release_batch_failure`] 清掉的那一页：清之前账上记着什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReleasedBatchFailure {
    /// 失败账上有这个库时，它是哪种原因记进来的；只有整库重排的次数在数时为 `None`。
    pub cause: Option<ParkCause>,
    /// 同右端连续失败几次（失败账上没有它为 0）。
    pub streak: u32,
    /// 清之前是不是已经停了自动重跑。
    pub parked: bool,
    /// 整库重排连败几次（没有在数为 0）。
    pub whole_library_failed_runs: u32,
}

/// [`reset_batch_failure`] 的带回执形态：清掉该库的连败账与整库重排的次数，并说清之前账上有什么；
/// 两栏都没有它时什么都不做、回 `None`。
///
/// 给「数据已是最新」的库用（`manual_update::release_model_retry`，2026-11-12）：模型侧停下来的库数据多半已经
/// 追平，人工执行此前在「已是最新」那里早退、清不到账——现在人工执行是通用的「再试一次」，早退之前先过这里。
/// 有数据窗口可跑的库照旧走 [`reset_batch_failure`]（不需要回执：它的批次自己会出现在入队回执里）。
pub(crate) fn release_batch_failure(dbnum: u32) -> Option<ReleasedBatchFailure> {
    let mut ledger = batch_failure_ledger();
    let entry = ledger
        .entries
        .get(&dbnum)
        .map(|entry| (entry.cause, entry.streak, entry.parked()));
    let whole_library_failed_runs = ledger
        .whole_library
        .get(&dbnum)
        .map(|entry| entry.failed_runs);
    if entry.is_none() && whole_library_failed_runs.is_none() {
        return None;
    }
    ledger.clear(dbnum);
    Some(ReleasedBatchFailure {
        cause: entry.map(|(cause, _, _)| cause),
        streak: entry.map_or(0, |(_, streak, _)| streak),
        parked: entry.is_some_and(|(_, _, parked)| parked),
        whole_library_failed_runs: whole_library_failed_runs.unwrap_or(0),
    })
}

/// `/health` 用：从没失败过是 `null`，否则逐 dbnum 一本账。
pub fn batch_failure_snapshot() -> Option<serde_json::Value> {
    batch_failure_ledger().failure_snapshot()
}

/// `/health.whole_library_retries` 用：整库重排连败的次数，逐 dbnum 一项；没有就是 `null`。
///
/// 与 [`batch_failure_snapshot`] 分两格：那一格里的每一项都是「已经停了」的库（面板按它列失败），
/// 这一格是「还在自动重试、第几次了」——`capped` 为真的那些同时也在那一格里。
pub fn whole_library_retry_snapshot() -> Option<serde_json::Value> {
    batch_failure_ledger().whole_library_snapshot()
}

impl BatchFailureLedger {
    pub(crate) fn failure_snapshot(&self) -> Option<serde_json::Value> {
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
                            // 连着失败到几次就停、还会自动重试几次：必备数据库前两次失败时 parked = false。
                            "park_after": entry.park_after,
                            "auto_retry_left": entry.park_after.saturating_sub(entry.streak),
                            // 离下一次自动重试还有几秒（到期是 0）；停了的、不退避的是 null。
                            "retry_in_secs": entry
                                .retry_at
                                .filter(|_| !entry.parked())
                                .map(|at| at.saturating_duration_since(Instant::now()).as_secs()),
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

    pub(crate) fn whole_library_snapshot(&self) -> Option<serde_json::Value> {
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

/// 这次批次终态要不要给当前 epoch 的数据阶段挂失败阻断（`mark_failed`，阻断只挡本库：
/// [`data_batch_failure_blocker`]）并记一次数据批次连败。
///
/// 判据是**数据窗口本身**，不是任务终态标签：`Partial` 的定义是「有成功也有失败」，
/// 数据批次 Failed + 某个交付单元成功同样折成 Partial——那种 Partial 数据没收口，
/// 必须照旧阻断。反过来，数据 Applied 而模型/副作用失败的 Partial，失败都已落在
/// 进程内的生成根账本里（按根退避重试、同错连败判死，`model_sesno` 不盖），
/// 再给它挂数据阶段阻断只会让这个库按数据失败停跑、`data_ready` 一直为假，数据侧却
/// 没有任何要重放的东西。
///
/// - `Some(Failed)`：水位没推进，阻断。
/// - `Some(Applied | Skipped)`：数据侧已收口 / 有意跳过（异常由入队与冻结点
///   自己记账，下轮重扫会重新裁决），不阻断。
/// - `None`：没跑到数据步（冻结重扫失败、收口预检失败），Failed/Partial 都阻断。
pub(crate) fn batch_failure_blocks_data_phase(state: TaskState, batch_status: Option<BatchStatus>) -> bool {
    match batch_status {
        Some(BatchStatus::Failed) => true,
        Some(BatchStatus::Applied) | Some(BatchStatus::Skipped) => false,
        None => matches!(state, TaskState::Failed | TaskState::Partial),
    }
}

/// 一个任务落终态之后，数据批次连败账（park 的判据，[`BatchFailureLedger`]）怎么动。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DataFailureBooking {
    /// 数据窗口没收口：挂数据阶段阻断、记一次连败（[`DATA_BATCH_PARK_AFTER`] 次即 park）。
    Record,
    /// `ModelOnly` 败在还会重试的根上：不挂阻断、不记连败，也不清账——它没碰数据窗口，这个库若还挂着
    /// 更早的数据批次失败，那笔账并没有因此解决。
    Untouched,
    /// 数据窗口收口了（或任务整个成了）：连败账清零。
    Clear,
}

/// [`DataFailureBooking`] 的判据（GitHub #72 / ADR-090 D1：模型根失败按根退避重试，**不** park）。
///
/// `ModelOnly` 没有数据窗口，回执恒 `batch: None`。只按 [`batch_failure_blocks_data_phase`] 判的话，
/// 它那格「没跑到数据步，保守阻断」会把「模型半边跑了、有根没生成成」也接走：一根失败，整库记进数据批次
/// 连败账、第一次就 park，稳态补偿（`startup_reconcile::reconcile_model_catch_up`）从此被 park 那道闸挡住
/// ——失败根的退避到了期也没人重排，同错连败判死（ISSUE-029）永远数不到，模型水位停在原地直到有新会话
/// 或人工执行。2026-11-07 的 `model/rebuild` 注入一根失败就是这样停住的。
///
/// 所以 `ModelOnly` 另看 `retriable_root_failures`（[`retriable_root_failures`]）：本任务没生成成、
/// 且生成根账本上**还在赶**的根数。只要有一根，重试节奏就有人管——它的退避没到期，稳态补偿不排；到期了
/// 排一条，再败退避翻倍，同错连败到线判死——数据账原样不动。
///
/// 一根都没有时照旧走保守那一格，两种情形：
/// - 没有逐根的账可托付的失败：冻结重扫、规划、前置动作、收尾那一笔（单元清单为空或全成）；
/// - 失败的根都已判死。判死的根不在「还在赶」里、也不退避，而它只要还落在这一窗里，下一条 `ModelOnly`
///   照样重算它、照样失败——不停跑的话稳态补偿每个对账周期空转一遍。判死就是「重试多少次都一样」的
///   终态：停下来，等新会话或人工执行。
pub(crate) fn data_failure_booking(
    intent: crate::data_interface::batch_queue::BatchIntent,
    state: TaskState,
    batch_status: Option<BatchStatus>,
    retriable_root_failures: usize,
) -> DataFailureBooking {
    if !matches!(state, TaskState::Failed | TaskState::Partial) {
        return DataFailureBooking::Clear;
    }
    if intent == crate::data_interface::batch_queue::BatchIntent::ModelOnly
        && batch_status.is_none()
        && retriable_root_failures > 0
    {
        return DataFailureBooking::Untouched;
    }
    if batch_failure_blocks_data_phase(state, batch_status) {
        DataFailureBooking::Record
    } else {
        DataFailureBooking::Clear
    }
}

/// 单元清单里没生成成、且生成根账本上还在赶的根数（[`data_failure_booking`] 的输入）。
///
/// 「还在赶」= 账本上是 `Failed`：生成报错、刷盘放弃都在任务里记过一次，退避中没重算的原样留着，
/// 它们都带着 `retry_at`，到期由稳态补偿重排。判死的（`Refused`）、账本上没有的（根号解析不出来，
/// `mark_generation_failed` 只记日志）不算——没有人会按退避再试它们。
pub(crate) fn retriable_root_failures(units: &[ModelUnitResult]) -> usize {
    use crate::data_interface::model_root_ledger as ledger;
    units
        .iter()
        .filter(|unit| unit.status != UnitGenStatus::Generated)
        .filter(|unit| {
            ledger::parse_root(&unit.root_refno)
                .and_then(|root| ledger::entry(unit.dbnum, root))
                .is_some_and(|entry| entry.is_chasing())
        })
        .count()
}

/// 整库重排的次数上限，接在 [`data_failure_booking`] 后面（2026-11-11，用户定「连续几次失败后停下等人」）。
///
/// 模型水位从没盖过的库，稳态补偿每次重排都是整库（起点 0）。这种任务败在还会重试的根上时判 `Untouched`
/// ——不停跑、按根退避重试——于是每等完一段退避就把整个库再算一遍（7997 一遍约 8 分钟）。`run` 是这次失败记账
/// 之后的结果（[`note_whole_library_failure`]，只在「整库重排 + `Untouched`」时才有）：到了上限就改判 `Record`，
/// 原因记 [`ParkCause::WholeLibraryRetryLimit`]，走的还是数据批次失败那一套停法；没到上限、不是整库重排的，原样不动。
///
/// 与「失败的根全部判死后停」（[`ParkCause::ModelOnly`]）是同一套停法的两种原因，谁先到谁算：缺省上限 3 比判死线
/// （同错连败 5 次）小，所以从没盖过水位的库上先到的是这一条；盖过水位的库重试只重算欠账的根，不是整库重排，
/// 不数这一条，仍由判死线管。
///
/// 第二格是 `Record` 时该记的原因；别的去向用不到它。
pub(crate) fn capped_booking(
    booking: DataFailureBooking,
    intent: crate::data_interface::batch_queue::BatchIntent,
    run: Option<&WholeLibraryRun>,
) -> (DataFailureBooking, ParkCause) {
    if booking == DataFailureBooking::Untouched && run.is_some_and(WholeLibraryRun::capped) {
        return (
            DataFailureBooking::Record,
            ParkCause::WholeLibraryRetryLimit,
        );
    }
    let cause = if intent == crate::data_interface::batch_queue::BatchIntent::ModelOnly {
        ParkCause::ModelOnly
    } else {
        ParkCause::DataBatch
    };
    (booking, cause)
}

/// 整库重排到上限时记进失败账的那句话：是什么、为什么停、最近一次败在哪、怎么解除。
/// 这句话会出现在 `/health.batch_failures.<dbnum>.reason`、阶段阻断与 `logs/batch-failures-*.jsonl` 里。
/// 「最近一次败在哪」由 [`ledger_failure_sentence`] 给：哪几个根、各自的错误原话（GitHub #154）。
pub(crate) fn whole_library_cap_message(dbnum: u32, run: WholeLibraryRun, last_failure: &str) -> String {
    format!(
        "dbnum={dbnum} 整库模型重排已连续失败 {} 次，到上限（{}，配置 model_whole_library_retry_limit），不再自动重排：\
         这个库的模型水位从没盖过，每次重试都要把全库重算一遍。最近一次：{last_failure}。\
         解除：修好原因后 POST /api/v1/update/execute（再试一次，从头再数）或 POST /api/v1/dbnums/{dbnum}/model/rebuild\
         （人工整库重排，成了账就清）；保存新会话或重启服务也会从头再数",
        run.failed_runs, run.limit
    )
}

/// 记一次整库重排失败（败在还会重试的根上的那种），回这是同右端连续第几次、上限是多少。
/// 上限读 `options::model_whole_library_retry_limit`（缺省 3，0 = 不限）。
pub(crate) fn note_whole_library_failure(dbnum: u32, end_sesno: i32, reason: &str) -> WholeLibraryRun {
    note_whole_library_failure_with_limit(
        dbnum,
        end_sesno,
        reason,
        crate::options::model_whole_library_retry_limit(),
    )
}

/// [`note_whole_library_failure`] 的本体；上限明给，单测不必碰配置。
pub(crate) fn note_whole_library_failure_with_limit(
    dbnum: u32,
    end_sesno: i32,
    reason: &str,
    limit: usize,
) -> WholeLibraryRun {
    batch_failure_ledger().record_whole_library_failure(
        dbnum,
        end_sesno,
        reason,
        &Local::now().to_rfc3339(),
        limit,
    )
}

/// 记一次数据侧失败，并写到控制台。设计库第一次就停自动重跑；必备数据库（`phase` 是 Meta）前两次不停
/// （[`data_batch_park_after`]，ADR-110）：第 1 次失败后 10 秒、第 2 次后 30 秒各自动重试一次——账本上记下退避
/// 到期的时刻（到期之前发现轮不重排它，[`batch_failure_backoff`]），并约一轮到期后的整面重扫把它重新排上
/// （`essential_data::note_failed`，由 worker 主循环按时去扫）。
///
/// 停跑是有代价的（该库的水位差在下一个新会话或人工执行之前不再有人追），
/// 所以必须在控制台与 `/health` 都看得见。持久那份是 `logs/batch-failures-*.jsonl`
/// （`batch_failure_log`），它带着这里返回的次数；`parked` 与 `auto_retry_left` 按同一条上限的规矩填
/// （`batch_failure_log::park_after_of`）。永久的 `window_block` 终态行随 `staging/attempts.rs` 一起退了
/// （ADR-072 D5）。`cause` 是这次为什么停（[`ParkCause`]），决定控制台上那句「怎么解除」。
pub(crate) async fn note_batch_failure(
    dbnum: u32,
    end_sesno: i32,
    reason: &str,
    cause: ParkCause,
    phase: crate::data_interface::initialization_phase::DataPhase,
) -> u32 {
    // 只有数据窗口的失败按相取上限；模型侧停下来的两种原因各有自己的次数账，记到这里时就是要停。
    let park_after = match cause {
        ParkCause::DataBatch => data_batch_park_after(phase),
        ParkCause::ModelOnly | ParkCause::WholeLibraryRetryLimit => DATA_BATCH_PARK_AFTER,
    };
    // 记账与退避在同一把锁里做完：必备数据库没到停跑次数的失败要退避（ADR-110，第 1 次 10 秒、第 2 次 30 秒）。
    // 分两次拿锁的话，中间那一瞬间别的发现轮来问，看到的是「没停、也没退避」，会当场把它重排上。
    let (streak, wait) = {
        let mut ledger = batch_failure_ledger();
        let streak = ledger.record_caused(
            dbnum,
            end_sesno,
            reason,
            &Local::now().to_rfc3339(),
            cause,
            park_after,
        );
        let wait = (cause == ParkCause::DataBatch && streak < park_after)
            .then(|| crate::data_interface::essential_data::retry_backoff(streak))
            .flatten();
        if let Some(wait) = wait {
            ledger.hold_until(dbnum, Instant::now() + wait);
        }
        (streak, wait)
    };
    let message = match cause {
        ParkCause::DataBatch if streak < park_after => {
            // 账本上的退避已经记下（到期之前发现轮不重排它）；这里约一轮到期后的整面重扫把它重新排上。先记账本、
            // 后约重扫：约的那一轮扫到它时，账本上的退避一定已经到期。
            crate::data_interface::essential_data::note_failed(dbnum, streak);
            format!(
                "dbnum={dbnum} 数据批次失败已记入失败日志（同右端第 {streak} 次，右端 {end_sesno} 未前进，上限 {park_after}）：\
                 必备数据库，{}还会自动重试 {} 次；原因：{reason}；账本见 /health 的 batch_failures 或 logs/batch-failures-*.jsonl",
                wait.map_or(String::new(), |wait| format!("{} 秒后自动重试，", wait.as_secs())),
                park_after - streak
            )
        }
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
    };
    log::error!("{message}");
    eprintln!("{message}");
    streak
}

/// 必备数据（Meta 相）达到停跑上限后只跳过并记录日志，不挂阶段阻断（不卡住后续 Design、库版本记录与部署）；
/// 仍在自动重试期内的 Meta 库或非 Meta 库照常挂 `mark_failed`。
pub(crate) fn record_failure_barrier(
    epoch_id: u64,
    park_cause: ParkCause,
    streak: u32,
    blocker: crate::data_interface::initialization_phase::PhaseBlocker,
) {
    let coordinator = crate::data_interface::initialization_phase::InitializationCoordinator::global();
    if blocker.phase == crate::data_interface::initialization_phase::DataPhase::Meta
        && park_cause == ParkCause::DataBatch
        && streak >= data_batch_park_after(crate::data_interface::initialization_phase::DataPhase::Meta)
    {
        if let Some(dbnum) = blocker.dbnum {
            coordinator.lift_scoped_blockers(epoch_id, dbnum);
        }
        let skip_msg = format!(
            "dbnum={} 必备数据批次已连续失败 {streak} 次，已跳过并记录日志（不阻断后续阶段与部署）；\
             原因：{}（完整记录见 logs/batch-failures-*.jsonl 与 /api/v1/batch-failures）",
            blocker.dbnum.unwrap_or(0),
            blocker.message
        );
        log::error!("{skip_msg}");
        eprintln!("{skip_msg}");
    } else {
        coordinator.mark_failed(epoch_id, blocker);
    }
}

