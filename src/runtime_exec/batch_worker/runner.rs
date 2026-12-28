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

use crate::memory_accounting::{DISPATCH_PRESSURE, may_dispatch};
use crate::runtime_exec::increment_host::{
    BatchIntent, DataFailureBooking, DataPhase, DispatchOutcome, FrozenBatch, IncrementHost,
    ParkCause, PhaseBlocker, TracePoint, capped_booking, data_batch_failure_blocker,
    data_failure_booking, retriable_root_failures, whole_library_cap_message,
};
use crate::runtime_exec::manual_update::{
    BatchStatus, DataBatchResult, FileCandidate, ManualUpdateEvent, ManualUpdateProgress,
    ManualUpdateStatus, ModelUnitResult, UnitGenStatus, UnitKind, UnitTask,
    aggregate_manual_status, include_model_side_effect_failure, merge_unit_worklist,
};
use crate::model_domain::model_update_plan::{ModelWorkAction, ModelWorkItem};
use crate::store_ops::task_registry::{TaskRegistry, TaskState, TaskStep};
use crate::runtime_exec::db_manager_host::AiosDBManager;

use super::{
    ACTIVE_DATA_TASK, ActiveDataTaskContext, DATA_COMMIT_SERIAL, IDLE_WAKE, MAX_ATTEMPTS,
    SCOPE_DIRTY, TaskEnv, WORKER_BEAT, WORKER_LIVE, WorkerLiveGuard, beat, execute_frozen_batch,
    failure_reason, idle_round, ledger_failure_sentence, progress_sink, refresh_candidate,
    render_batch_finished_line, render_batch_steps_line, render_failure_reason_lines,
    rescan_for_phase_or_scope, schedule_frozen_source_replacement, set_active_task_stage,
    update_active_end_sesno, update_active_frozen_source_token,
    worker_liveness,
};

/// 由执行体记录本次实际走过的模型路径。空工作单也可能是已执行的窗口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelPhase {
    Skipped,
    Executed,
    WholeLibrary,
    ClosedByInitialization,
}

impl ModelPhase {
    pub(super) fn for_window(initialized: bool, deferred: bool) -> Self {
        if initialized {
            Self::ClosedByInitialization
        } else if deferred {
            Self::Skipped
        } else {
            Self::Executed
        }
    }

    pub(super) fn awaits_durable(self, db_type: &str) -> bool {
        matches!(self, Self::Executed | Self::WholeLibrary) && db_type.eq_ignore_ascii_case("DESI")
    }
}

/// 批次自己的执行事实。只有实际生成了工作单，才能区分空窗与未规划。
#[derive(Debug, Default, Clone)]
pub(crate) struct ModelExecution {
    pub(super) planned: Option<crate::runtime_exec::batch_types::FrozenModelRoots>,
    pub(super) stamped: bool,
    pub(super) transfers: crate::model_domain::model_update_plan::RootTransfers,
    pub(super) catalogue: crate::model::types::CatalogueEvidence,
}

/// 一个数据批次任务的终态结果（写进任务注册表的 `result`）。
#[derive(Debug, Clone, Serialize)]
pub struct DataBatchTaskResult {
    #[serde(flatten)]
    pub model_progress: aios_increment::model_completion::ModelProgress,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rvm_verification: Option<crate::increment_verification::Receipt>,
    pub project: String,
    pub status: ManualUpdateStatus,
    pub batch: Option<DataBatchResult>,
    pub units: Vec<ModelUnitResult>,
    pub warnings: Vec<String>,
    /// 该单库任务写终态时的统一双水位判决。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_verdict: Option<String>,
    /// 仅在模型已追平时出现，取自 `dbnum_watermark.model_settled_at`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_caught_up_at: Option<String>,
    /// 本段已提交但尚未追平时，承接剩余窗口的独立任务号。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remainder_task_id: Option<String>,
    #[serde(skip)]
    pub(crate) source_handoff: Option<i32>,
    #[serde(skip)]
    pub(crate) keep_marker: bool,
    /// 执行体传给收尾的模型处理结果，不写入任务回执。
    #[serde(skip)]
    pub(crate) model_phase: ModelPhase,
    #[serde(skip)]
    pub(super) model_execution: ModelExecution,
    /// 本任务要在本批根刷盘之后、收尾之前用现有几何重算房间边（`RoomOnly`，d-819 / ADR-073 D13）：
    /// 为什么（本窗变更集碰到房间定义族 / 开工前对齐换了房间代号 / 库上欠着）与算多大（整库，或反向传播
    #[serde(skip)]
    pub room_recompute: Option<crate::room::recompute::RoomRecomputeRequest>,
    /// 模型半边开工前对齐（ADR-073 D12）**之后**记下的常驻房间代号——整库重排的 ModelOnly 收尾盖
    /// `model_room_generation` 时拿它与此刻比（审核 P2-3）：不等 = 任务中途换过代，各批根的边不是同一代
    /// 算的，那一格 `Untouched`。只有 ModelOnly 执行体填；取不到（开关关 / `Blocked`）是 `None`。不进回执。
    #[serde(skip)]
    pub room_generation_at_start: Option<String>,
    /// 本任务开工冻的那台房间计算器（一任务一台，ADR-073 D12 B/T1）：收尾的**定向**房间重算用它算、盖它的代号
    /// 更新的计算器也诚实）。开关关 / 冻不出 / 模型半边没跑是 `None`——定向那一档随之定不了、退整库。不进回执。
    #[serde(skip)]
    pub room_calculator:
        Option<std::sync::Arc<crate::room::model::MemoryRoomCalculator>>,
    /// 本任务消费了持久化跨库交接表（`cross_db_handoff:{dbnum}`）的这一代；任务落盘并收尾成功后按
    /// `generation = consumed` 条件清空载荷并保留代号，避免并发新交接被误删。不进回执。
    #[serde(skip)]
    pub consumed_handoff_generation: Option<u64>,
}

impl DataBatchTaskResult {
    pub(super) fn matches_plan(&self) -> bool {
        self.model_execution.planned.as_ref().is_some_and(|plan| plan.matches(&self.units))
    }

    pub(super) fn geometry_completed(&self, db_type: &str) -> bool {
        db_type.eq_ignore_ascii_case("DESI") && self.delivery_confirmed()
    }

    fn delivery_confirmed(&self) -> bool {
        self.source_handoff.is_none()
            && self.remainder_task_id.is_none()
            && !self.keep_marker
            && matches!(self.status, ManualUpdateStatus::Success | ManualUpdateStatus::UpToDate)
            && self.model_phase != ModelPhase::Skipped
            && self.model_progress.complete()
            && (self.model_execution.stamped || self.model_progress.explicit_delivery_without_stamp())
            && self.matches_plan()
            && self.units.iter().all(|unit| unit.status == UnitGenStatus::Generated)
    }

    pub(super) fn covers_model_plan(&self) -> bool {
        self.matches_plan()
            && self.model_phase != ModelPhase::Skipped
            && self.units.iter().all(|u| u.status == UnitGenStatus::Generated)
    }

    pub(super) fn confirmed_delivery(&self) -> bool {
        self.covers_model_plan()
            && (self.model_execution.stamped || self.model_progress.explicit_delivery_without_stamp())
    }

    pub(super) fn record_verification(
        &mut self,
        mut receipt: crate::increment_verification::Receipt,
        committed: bool,
        durable: bool,
    ) {
        use crate::increment_verification::Delivery;
        if receipt.delivery != Delivery::Unknown {
            let truncated = self.model_progress.model_pending_reason
                == Some(aios_increment::model_completion::ModelPendingReason::WindowRemainder)
                && self.model_progress.model_deferred_roots.unwrap_or_default() == 0
                && self.covers_model_plan() && durable;
            receipt.delivery = if !committed || receipt.end_sesno.is_none() {
                receipt.reason = Some("未获得本批提交确认，不能认定为已交付".into());
                Delivery::Unconfirmed
            } else if self.model_phase == ModelPhase::Skipped {
                receipt.reason = Some("模型未执行，等待实际补算交付".into());
                Delivery::Deferred
            } else if !self.confirmed_delivery() && !truncated {
                Delivery::Partial
            } else if receipt.job_key.is_none() && self.units.is_empty() {
                receipt.reason = Some("本批未生成模型或清理删除对象，无需 RVM 校核".into());
                Delivery::Skipped
            } else {
                Delivery::Expected
            };
        }
        self.rvm_verification = Some(receipt);
    }

    pub(super) fn check_model_plan(&mut self) {
        if self.matches_plan()
            || !matches!(self.status, ManualUpdateStatus::Success | ManualUpdateStatus::UpToDate)
        {
            return;
        }
        self.status = ManualUpdateStatus::Partial;
        self.model_progress.model_execution = Some(aios_increment::model_completion::ModelExecution::Failed);
        self.model_progress.model_pending_reason = Some(aios_increment::model_completion::ModelPendingReason::RootFailure);
        let plan = self.model_execution.planned.as_ref().map_or_else(|| "未知".to_owned(), |p| p.len().to_string());
        self.warnings.push(format!(
            "冻结后计划 {plan} 根，收到 {} 条根回执，数量或身份不符，拒绝盖模型水位", self.units.len()
        ));
    }
}

/// 根回执以刷盘及房间核对后的终态为准，提交确认取自本次收尾事务。
pub(super) fn model_request_receipt(
    result: &mut DataBatchTaskResult,
) -> serde_json::Map<String, serde_json::Value> {
    let successful = result.units.iter().filter(|u| u.status == UnitGenStatus::Generated).count();
    // 回执字段沿用数值类型，未知计划不能借此确认零根完成。
    let planned = result.model_execution.planned.as_ref().map_or(0, |plan| plan.len());
    let mut fields = serde_json::Map::new();
    fields.insert("model_roots_planned".into(), planned.into());
    fields.insert("model_roots_succeeded".into(), successful.into());
    let outcome = if let Some(next) = &result.remainder_task_id {
        fields.insert("model_successor_task_id".into(), next.clone().into());
        "handed_off"
    } else {
        let skipped = result.model_phase == ModelPhase::Skipped
            || result.model_progress.model_execution == Some(aios_increment::model_completion::ModelExecution::Deferred);
        let complete = result.delivery_confirmed();
        let success = matches!(result.status, ManualUpdateStatus::Success | ManualUpdateStatus::UpToDate);
        if success && !complete {
            result.status = ManualUpdateStatus::Partial;
            result.warnings.push(format!(
                "模型请求未确认完成，计划 {planned} 根，成功 {successful} 根，执行阶段 {:?}", result.model_phase,
            ));
        }
        if skipped { "not_executed" } else if success && complete { "covered" } else { "partial" }
    };
    fields.insert("model_request_outcome".into(), outcome.into());
    fields
}

/// 确保本进程有且只有一个队列消费者（幂等；重复调用是无操作）。
pub fn ensure_batch_worker(mgr: Arc<AiosDBManager>) {
    // 锚定进程启动时刻（/health 的 started_at；ADR-011 §4「队列是重建的」）。
    let _ = crate::store_ops::task_registry::process_started_at();
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let mut newly_started = false;
    STARTED.get_or_init(|| {
        WORKER_LIVE.store(true, Ordering::SeqCst);
        beat();
        let stall_host = mgr.increment.clone();
        tokio::spawn(async move {
            let _live = WorkerLiveGuard;
            run_batch_worker(mgr).await;
        });
        tokio::spawn(crate::runtime_exec::increment_host::run_stall_diagnostics(
            stall_host,
        ));
        newly_started = true;
    });
    if !newly_started {
        log::debug!("数据批次 worker 已在运行，跳过重复启动");
    }
}

pub(crate) async fn run_batch_worker(mgr: Arc<AiosDBManager>) {
    crate::increment_verification::Service::of(aios_core::get_db_option()).start();
    let increment = mgr.increment.clone();
    let registry = TaskRegistry::global();
    if let Err(error) = increment.restore_persisted_pause().await {
        println!("恢复队列暂停标志失败（按未暂停继续）: {error:#}");
    }
    if !increment.is_auto_work_armed() {
        println!(
            "startup_autorun=false 且未声明 watch_dbnums：重扫排出的批次一律挂起，\
             本进程积压也先不消化；某个 dbnum 真的来了增量（文件事件 / 人工执行）\
             就放行它那一条并合并执行（想只跑几个库就写 watch_dbnums，见 ADR-048）"
        );
    }
    println!(
        "增量阶段控制：data={} model={}（模型门随清单装好即开、不等数据相清零；\
         房间归属随生成根同步计算）",
        crate::options::data_incremental(),
        crate::options::model_incremental(),
    );
    let slots = crate::options::data_batch_workers();
    println!("数据批次 worker 已启动（data_batch_workers 配置上限 {slots}，直写批次跨库串行，同时最多执行 1 批）");
    loop {
        beat();
        // 空库早期写版本瞬态失败时不受 idle_round_open（暂停 / 未上弦 / panic 停跑）阻断，每轮直接重试补写。
        if crate::store_ops::storage_version_reconcile::is_fresh_database() {
            let _ = crate::store_ops::storage_version_reconcile::write_version_if_fresh_database()
                .await;
        }
        let drained = drain_ready_batches(&mgr).await;
        if drained.ran > 0 {
            increment.clear_idle_panic_streak();
        }
        // 高压拦下的队列没有排空。保留到期重试和阶段重扫，避免零等待空转。
        if drained.retry_before_maintenance(may_dispatch(), DISPATCH_PRESSURE.resumed()).await {
            continue;
        }
        let parked = increment.idle_panic_parked();
        let idle_round_open =
            !increment.is_paused() && increment.is_auto_work_armed() && !parked;
        let retry_due = increment.take_essential_due_retry();
        if retry_due {
            println!("必备数据库的自动重试到期：补一轮整面重扫（入库失败的重新排队，读不出的再读一次）");
            SCOPE_DIRTY.store(true, Ordering::SeqCst);
        }
        let lap = lap_after_drain(
            idle_round_open,
            increment.node_rows_wait_under_pause(),
            retry_due || increment.rescan_requested(),
        );
        if lap == LapAfterDrain::IdleRound {
            if let Err(reason) = isolate_panic(idle_round(&mgr, registry)).await {
                let streak = increment.record_idle_panic(&reason);
                let cap = MAX_ATTEMPTS;
                let msg = if streak >= cap {
                    format!(
                        "空闲轮 panic 连续第 {streak} 轮同因，已停跑空闲轮（房间收敛与范围重扫一并暂停）；\
                         跑过一个真实批次即自动恢复，账本见 /health 的 idle_round_panic: {reason}"
                    )
                } else {
                    format!(
                        "空闲轮 panic，已隔离，worker 继续（同因第 {streak}/{cap} 轮）: {reason}"
                    )
                };
                log::error!("{msg}");
                eprintln!("{msg}");
            }
        } else if lap == LapAfterDrain::PhaseRescan {
            if let Err(reason) = isolate_panic(rescan_for_phase_or_scope(&mgr)).await {
                let msg = format!("空闲轮不跑时为换阶段做重扫 panic，已隔离，worker 继续: {reason}");
                log::error!("{msg}");
                eprintln!("{msg}");
            }
        }
        if retry_due {
            increment.essential_retry_lap_done();
        }
        // 空闲轮也会尝试派发，若此时遇到高压，恢复通知同样能唤醒主循环。
        tokio::select! {
            () = increment.wait_for_work(lap_sleep(increment.essential_retry_wait())) => {}
            () = DISPATCH_PRESSURE.resumed() => {}
        }
    }
}

/// 这一圈最多睡多久：平时是兜底唤醒间隔（[`IDLE_WAKE`]）；有必备数据库的自动重试在等时（ADR-110），不睡过它的到期时刻
pub(crate) fn lap_sleep(retry_wait: Option<Duration>) -> Duration {
    retry_wait.map_or(IDLE_WAKE, |wait| wait.min(IDLE_WAKE))
}

/// 队列排空之后，worker 这一圈做什么（[`lap_after_drain`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LapAfterDrain {
    /// 空闲轮：换阶段 / 范围刷新的重扫是它的第一步，然后消化积压、收房间轮。
    IdleRound,
    /// 只做换阶段的那一轮重扫（只发现、入队）。
    PhaseRescan,
    /// 什么都不做，等下一次唤醒。
    Rest,
}

/// 队列排空之后这一圈做什么。
/// `idle_round_open` = 三道门都开着：队列没暂停、进程已上弦、空闲轮没有因连撞 panic 停跑。开着就跑空闲轮——换阶段的
/// * `rescan_requested`：协调器要重扫——放行的 Meta 行跑完了，初始化停在「等重扫」。放行的来路有三条：暂停中的首载
///   （ADR-107）、人工重新初始化（ADR-108）、启动必做（ADR-110）。最后一条在 `startup_autorun = false`、进程没上弦的
pub(crate) fn lap_after_drain(idle_round_open: bool, node_rows_wait: bool, rescan_requested: bool) -> LapAfterDrain {
    if idle_round_open {
        LapAfterDrain::IdleRound
    } else if node_rows_wait || rescan_requested {
        LapAfterDrain::PhaseRescan
    } else {
        LapAfterDrain::Rest
    }
}

/// 跑一个可能 panic 的阶段，panic 只丢这个阶段，不展开到 worker 主循环。
/// 返回 `Err(那句话)` 表示接住了一个 panic，调用方据此收拾自己那部分状态。
/// **前提是 unwind**：profile 里一旦打开 `panic = "abort"`，这层壳什么都接不住，
pub(crate) async fn isolate_panic<T>(
    work: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        // `&*payload` 而不是 `&payload`：后者会把 `Box<dyn Any>` 自己当成那个
        .map_err(|payload| panic_message(&*payload))
}

/// panic 载荷里那句话。`Box<dyn Any>` 里通常躺着 `&'static str` 或 `String`；
/// 取不出来时也得给一句能写进任务终态的话——只写「panicked」等于让人回头翻 stderr。
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&'static str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic 载荷不是字符串，详见 stderr".to_string())
}

/// 把当前排队中的批次全部消费掉（FIFO，逐批冻结执行），返回执行条数。
/// `data_batch_workers` 只给出派发上限。当前所有直写批次独占执行通道，
/// 跨库也须等前一批结束（见 [`batch_needs_exclusive_lane`]）。
pub async fn drain_queue_until_empty(mgr: &Arc<AiosDBManager>) -> usize {
    drain_ready_batches(mgr).await.ran
}

#[derive(Default)]
pub(super) struct DrainReport {
    pub(super) ran: usize,
    pub(super) pressure_blocked: bool,
}

impl DrainReport {
    /// 两次检查之间已经恢复也要先派发。持续高压时只等恢复或下一次心跳。
    pub(super) async fn retry_before_maintenance(
        &self,
        ready: bool,
        resumed: impl Future<Output = ()>,
    ) -> bool {
        if !ready {
            let _ = tokio::time::timeout(IDLE_WAKE, resumed).await;
            return true;
        }
        self.pressure_blocked
    }
}

pub(super) async fn drain_ready_batches(mgr: &Arc<AiosDBManager>) -> DrainReport {
    let mut report = DrainReport::default();
    if !may_dispatch() {
        report.pressure_blocked = true;
        return report;
    }
    let increment = &mgr.increment;
    let active_epoch = increment.initialization_snapshot().epoch_id;
    for row in increment.snapshot() {
        if row.state != "queued" || row.epoch_id == 0 || row.epoch_id == active_epoch {
            continue;
        }
        match crate::store_ops::dbnum_state::read(row.dbnum).await {
            Ok(Some(applied)) => {
                let watermark = crate::runtime_exec::increment_host::AppliedWatermark {
                    dbnum: applied.dbnum,
                    initialized: applied.initialized,
                    owner_project: applied.owner_project,
                    db_type: applied.db_type,
                    file_path: applied.file_path,
                    applied_sesno: applied.applied_sesno,
                };
                if increment.retire_covered_window(&row.task_id, &watermark) {
                    println!(
                        "数据窗口已应用，收口迟到队列 task={} dbnum={} applied={}",
                        row.task_id, row.dbnum, watermark.applied_sesno
                    );
                }
            }
            Ok(None) => {}
            Err(error) => log::warn!(
                "保留旧 epoch 队列：读取应用凭证失败 dbnum={}: {error:#}",
                row.dbnum
            ),
        }
    }
    {
        let _activation = increment.epoch_activation_guard();
        let epoch_id = increment.initialization_snapshot().epoch_id;
        increment.adopt_stale_rows_into("worker", epoch_id);
    }
    if !crate::options::data_incremental() {
        static ANNOUNCED: std::sync::Once = std::sync::Once::new();
        ANNOUNCED.call_once(|| {
            println!(
                "数据增量阶段已关闭（DbOption.toml 的 data_incremental / 环境变量 {}）：扫描与入队继续，批次保留待重新开启",
                crate::options::DATA_INCREMENTAL_ENV
            );
        });
        return report;
    }
    let registry = TaskRegistry::global();
    let slots = crate::options::data_batch_workers();
    let mut in_flight: tokio::task::JoinSet<bool> = tokio::task::JoinSet::new();
    let mut exclusive_in_flight = false;
    loop {
        while !exclusive_in_flight && in_flight.len() < slots {
            if !may_dispatch() {
                // 已经冻结的批次必须正常 join；只在确实停派时交回受阻原因。
                if in_flight.is_empty() {
                    report.pressure_blocked = true;
                    return report;
                }
                break;
            }
            if !crate::memory_accounting::database::admits(in_flight.len(), slots) {
                // 队列非空时等到下次采样重试，避免误入空闲轮并多睡 30 秒。
                if in_flight.is_empty() && increment.snapshot().iter().any(|r| r.state == "queued") {
                    beat();
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                break;
            }
            match increment.next_dispatch(in_flight.is_empty(), |batch| {
                batch_needs_exclusive_lane(&batch.db_type, batch.start_sesno)
            }) {
                DispatchOutcome::Frozen { job, exclusive } => {
                    crate::memory_accounting::database::dispatched();
                    exclusive_in_flight = exclusive;
                    let mgr = mgr.clone();
                    in_flight.spawn(async move {
                        run_one_batch_isolated(&mgr, registry, job).await;
                        exclusive
                    });
                }
                DispatchOutcome::HeadNeedsExclusive | DispatchOutcome::Idle => break,
            }
        }
        if in_flight.is_empty() {
            break;
        }
        if let Some(completed) = in_flight.join_next().await {
            report.ran += 1;
            match completed {
                Ok(true) => exclusive_in_flight = false,
                Ok(false) => {}
                Err(error) => {
                    // `run_one_batch_isolated` 已隔离执行体 panic；这里只会是任务层取消/
                    log::error!("数据批次派发任务异常结束: {error}");
                }
            }
            beat();
        }
    }
    report
}

/// ADR-056 / spec 035 D10-A。ADR-011 只对旧的稳态 DESI 暂存窗口论证过并发。
/// 当前分块事务直接写入共享库。放开并发前须验证跨库尾事务、索引及空间收敛的
/// 隔离性和实际吞吐（T210）。只读候选探测可以在冻结之前并行。
pub(crate) fn batch_needs_exclusive_lane(_db_type: &str, _start_sesno: i32) -> bool {
    true
}

/// [`run_one_batch`] 的隔离壳：一个批次 panic 只丢这一个批次。
/// 没有这层壳，panic 会一路展开出 worker 任务：[`WorkerLiveGuard`] 放倒存活旗，
/// 一次 panic 就把整条队列永久停在 queued，只能靠人重启进程。
/// 展开路径上也必须把队列行与任务行收干净。漏掉的话那个 dbnum 会永远挂着一行
/// running：`batch_queue::enqueue` 此后一直按 `running_end + 1` 给它排队，
/// 而 `freeze_next` 只取 queued，那行 running 再也没人摘。
pub(crate) async fn run_one_batch_isolated(
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    job: FrozenBatch,
) {
    let dbnum = job.dbnum;
    let task_id = job.task_id.clone();
    let project = job.project.clone();
    let phase = job.phase;
    let epoch_id = job.epoch_id;
    let end_sesno = job.end_sesno;
    let intent = job.intent;
    let Err(reason) = isolate_panic(run_one_batch(mgr, registry, job)).await else {
        return;
    };

    let message = format!(
        "数据批次 dbnum={dbnum} 执行时 panic，已隔离，队列继续（task {task_id}）: {reason}"
    );
    log::error!("{message}");
    eprintln!("{message}");
    let (epoch_id, end_sesno) = mgr
        .increment
        .snapshot()
        .into_iter()
        .find(|row| row.dbnum == dbnum && row.state == "running")
        .map_or((epoch_id, end_sesno), |row| (row.epoch_id, row.end_sesno));
    let blocker = data_batch_failure_blocker(phase, dbnum, &project, &task_id, message.clone());
    let (_, park_cause) = capped_booking(DataFailureBooking::Record, intent, None);
    let streak = mgr
        .increment
        .record_batch_failure(dbnum, end_sesno, &message, park_cause, phase);
    mgr.increment
        .record_failure_barrier(epoch_id, park_cause, streak, blocker);
    crate::runtime_exec::increment_host::rebuild::task_ended(dbnum, &task_id, None);
    mgr.increment.finish(dbnum);
    registry.finish(
        &task_id,
        TaskState::Failed,
        serde_json::json!({ "error": message }),
    );
    beat();
}

/// 测试钩：`AIOS_TEST_FAIL_DATA_ENDS=8000:726,7997:3`。
/// 命中的 `(dbnum, 右端)` 在解析前就记成数据批次失败，不读文件、不推水位。给 INC-H02 用：
/// 第一次失败即停自动重跑（[`DATA_BATCH_PARK_AFTER`]），失败原因进 `logs/batch-failures-*.jsonl`。
/// 没设这个变量时是空操作；release 构建还要 `AIOS_ALLOW_TEST_HOOKS=1` 才生效（生产保护统一在
/// `AIOS_TEST_FAIL_ROOTS` 一样走环境变量。生成失败不进数据失败账，带不动这条。
pub(crate) fn injected_data_batch_failure(dbnum: u32, end_sesno: i32) -> Option<String> {
    let Some(spec) =
        crate::runtime_exec::model_refresh::test_hook_var("AIOS_TEST_FAIL_DATA_ENDS")
    else {
        return None;
    };
    if !data_end_is_injected(&spec, dbnum, end_sesno) {
        return None;
    }
    println!(
        "[测试钩] 数据批次 dbnum={dbnum} 右端 {end_sesno} 按 AIOS_TEST_FAIL_DATA_ENDS 记成失败，不解析"
    );
    Some("AIOS_TEST_FAIL_DATA_ENDS".to_string())
}

pub(crate) fn data_end_is_injected(spec: &str, dbnum: u32, end_sesno: i32) -> bool {
    let needle = format!("{dbnum}:{end_sesno}");
    spec.split(',').map(str::trim).any(|token| token == needle)
}

/// 测试钩：`AIOS_TEST_DELAY_BEFORE_REGISTRY_FINISH="<dbnum>:<ms>"` / `"<dbnum>/<end_sesno>:<ms>"` / `"*:<ms>"`——数据
/// 批次收尾那一笔已落库（两枚水位已盖）、`registry.finish` 还没写终态之前，睡 `<ms>` 毫秒。只拉长时间、不改任何
/// 判据：这段时间里库上已是 S 时刻的完整快照、`/dbnums` 三水位已齐，而 `has_running_data_batch_for` 仍为真——夹具用它
/// 三种规格：`<dbnum>:<ms>` 该库每个批次都生效；`<dbnum>/<end_sesno>:<ms>` 只在批次**入队右端**（`job.end_sesno`）等于
/// （727 那一步实测如此）。限到 init 那一批（右端 725）就只放大要复现的那个窗口。
/// 是关的，所以走环境变量。毫秒或右端解析失败、毫秒为 0 都直接返回。
pub(crate) async fn delay_before_registry_finish(dbnum: u32, end_sesno: i32) {
    let Some(spec) = crate::runtime_exec::model_refresh::test_hook_var(
        "AIOS_TEST_DELAY_BEFORE_REGISTRY_FINISH",
    ) else {
        return;
    };
    let Some((target, millis)) = spec.rsplit_once(':') else {
        return;
    };
    let Ok(millis) = millis.trim().parse::<u64>() else {
        return;
    };
    let (which, wanted_end) = match target.trim().split_once('/') {
        Some((which, end)) => {
            let Ok(end) = end.trim().parse::<i32>() else {
                return;
            };
            (which.trim(), Some(end))
        }
        None => (target.trim(), None),
    };
    let dbnum_applies = which == "*" || which.parse::<u32>().ok() == Some(dbnum);
    let end_applies = wanted_end.is_none_or(|wanted| wanted == end_sesno);
    if dbnum_applies && end_applies && millis > 0 {
        println!(
            "[测试钩] dbnum {dbnum} 右端 {end_sesno} 收尾后按 AIOS_TEST_DELAY_BEFORE_REGISTRY_FINISH 等 {millis} ms 再落注册表终态"
        );
        tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
    }
}

/// 执行一个冻结批次：数据应用 → SYST 派生入账 → 副作用补偿 → 本批交付单元生成。
pub(crate) async fn run_one_batch(
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    mut job: FrozenBatch,
) {
    let _memory = crate::memory_accounting::DbnumResourceScope::start(job.dbnum);
    let task_id = job.task_id.clone();
    let started = std::time::Instant::now();
    println!(
        "开始执行数据批次 dbnum={} sesno {}..={}（task {task_id}）",
        job.dbnum, job.start_sesno, job.end_sesno
    );
    crate::events::publish(
        crate::events::Topic::Tasks,
        "task_started",
        Some(task_id.clone()),
        serde_json::json!({
            "task_id": task_id,
            "kind": crate::store_ops::task_registry::TASK_KIND_DATA_BATCH,
            "project": job.project,
            "dbnum": job.dbnum,
        }),
    );

    let progress = progress_sink(registry, &task_id);
    let mut warnings = Vec::new();
    let active_context = ActiveDataTaskContext::new(
        task_id.clone(),
        job.dbnum,
        job.start_sesno,
        job.end_sesno,
        job.frozen_source_token.clone(),
    );

    // 冻结点重扫：排队行上那个右端只是入队时观察到的预期上界，真正要应用的窗口
    #[cfg(feature = "collab_relay")]
    let source_guard = crate::relay::landing::read_source(&job.path).await;
    let rebuild_fence=active_context.rebuild_request.clone();
    let mut rebuild_request=None;
    let enqueued_end_sesno = job.end_sesno;
    let mut observed_end_sesno = enqueued_end_sesno;
    let mut replacement_task = None;
    let result = if let Some(reason) = injected_data_batch_failure(job.dbnum, observed_end_sesno) {
        // 解析前失败：`batch` 留空，后面按「没跑到数据步」记进连败账，水位不推。
        DataBatchTaskResult {
            project: job.project.clone(),
            status: ManualUpdateStatus::Failed,
            batch: None,
            units: Vec::new(),
            warnings: vec![reason],
            model_progress: Default::default(),
            model_verdict: None,
            model_caught_up_at: None,
            remainder_task_id: None,
            source_handoff: None,
            keep_marker: false,
            model_phase: ModelPhase::Skipped,
            rvm_verification: None,
            model_execution: ModelExecution::default(),
            room_recompute: None,
            room_generation_at_start: None,
            room_calculator: None,
            consumed_handoff_generation: None,
        }
    } else {
        super::register_task_seams();
        ACTIVE_DATA_TASK
        .scope(active_context, async {
            match refresh_candidate(&job).await {
                Ok(cand) => {
                    if let Some(frozen) = cand.frozen.as_ref() {
                        match frozen.commit_token_json() {
                            Ok(token) => {
                                mgr.increment.record_frozen_source(job.dbnum, true, token.clone());
                                job.frozen_source_token = Some(token.clone());
                                update_active_frozen_source_token(Some(token));
                            }
                            Err(error) => {
                                return DataBatchTaskResult {
                                    project: job.project.clone(),
                                    status: ManualUpdateStatus::Failed,
                                    batch: None,
                                    units: Vec::new(),
                                    warnings: vec![format!(
                                        "序列化文件轮次冻结源失败: {error:#}"
                                    )],
                                    model_progress: Default::default(),
                                    model_verdict: None,
                                    model_caught_up_at: None,
                                    remainder_task_id: None,
                                    source_handoff: None,
                                    keep_marker: false,
                                    model_phase: ModelPhase::Skipped,
                                    rvm_verification: None,
                                    model_execution: ModelExecution::default(),
                                    room_recompute: None,
                                    room_generation_at_start: None,
                                    room_calculator: None,
                                    consumed_handoff_generation: None,
                                };
                            }
                        }
                    }
                    observed_end_sesno = cand.file_latest_sesno;
                    update_active_end_sesno(cand.file_latest_sesno);
                    // 序号与时刻一起回写：冻结改了右端，入队时那个时刻立刻就是错的
                    // （plant-ui ADR-0019）。读一页会话页，读不到就让那一格空着。
                    let end_sesno_time = crate::runtime_exec::manual_update::session_time_rfc3339(
                        &job.project,
                        &cand.path,
                        cand.file_latest_sesno,
                    );
                    println!(
                        "[增量] 检测到保存 task={task_id} dbnum={} 保存时间={} 会话区间={}..={} 文件={}",
                        job.dbnum,
                        end_sesno_time.as_deref().unwrap_or("未解析"),
                        job.start_sesno,
                        cand.file_latest_sesno,
                        cand.path.display(),
                    );
                    let absorbed = mgr.increment.record_frozen_end(
                        job.dbnum,
                        cand.file_latest_sesno,
                        end_sesno_time,
                    );
                    job.apply_frozen_end(cand.file_latest_sesno, &absorbed);
                    if job.requests_full_model() && let Some(source)=cand.frozen.clone() {
                        match crate::runtime_exec::model_rebuild::claim(job.dbnum,&job.task_id,source).await {
                            Ok(Some(req))=>{
                                let _=rebuild_fence.set((req.revision.clone(),req.target_sesno));
                                rebuild_request=Some(req);
                            }
                            Ok(None)=>{}
                            Err(e)=>return super::failed_window_result(&job,&mut warnings,&format!("重建请求复核未通过: {e:#}")),
                        }
                    }
                    if job.db_type.eq_ignore_ascii_case("DESI") {
                        crate::runtime_exec::task_effects::open(
                            job.dbnum,
                            cand.file_latest_sesno,
                        );
                    }
                    mgr.increment.debug_trace(
                        TracePoint::Freeze,
                        job.dbnum,
                        || {
                            serde_json::json!({
                                "stage": "rescan",
                                "task_id": task_id,
                                "start_sesno": job.start_sesno,
                                "enqueued_end_sesno": enqueued_end_sesno,
                                "frozen_end_sesno": cand.file_latest_sesno,
                                "previous_observed_sesno": job.previous_observed_sesno,
                                "widened": cand.file_latest_sesno != enqueued_end_sesno,
                            })
                        },
                    );
                    beat();
                    set_active_task_stage(if job.intent == BatchIntent::ModelOnly {
                        "model_plan"
                    } else {
                        "data_parse"
                    });
                    let pinned = cand.frozen.clone();
                    let mut result = execute_frozen_batch(
                        TaskEnv::process(),
                        mgr,
                        registry,
                        &job,
                        cand,
                        &progress,
                        &mut warnings,
                    )
                    .await;
                    // 外部程序也能替换自有库。仅在本轮未成功且冻结文件确已换代时排接替任务。
                    if matches!(result.status, ManualUpdateStatus::Failed | ManualUpdateStatus::Partial)
                        && !result.keep_marker && result.source_handoff.is_none()
                        && let Some(source) = pinned
                        && let Err(error) = source.verify_path_identity()
                    {
                        match schedule_frozen_source_replacement(&mgr.increment, &job, &error).await {
                            Ok(Some((task, message))) => {
                                replacement_task = Some(task);
                                result.warnings.push(message);
                            }
                            Ok(None) => {}
                            Err(e) => result.warnings.push(format!("冻结源接替失败，保留原失败记录：{e:#}")),
                        }
                    }
                    result
                }
                Err(error) => {
                    let prior = job.frozen_source_token.as_deref()
                        .and_then(|t| aios_e3d_record::frozen_source::FrozenSource::from_commit_token_json(t).ok());
                    if let Some(result) = super::handoff_before_write(
                        TaskEnv::process(), &mgr.increment, &job, &error, prior, &mut warnings,
                    ).await {
                        return result;
                    }
                    let replacement = schedule_frozen_source_replacement(
                        &mgr.increment,
                        &job,
                        &error,
                    )
                    .await;
                    mgr.increment.debug_trace(
                        TracePoint::Freeze,
                        job.dbnum,
                        || {
                            serde_json::json!({
                                "stage": "rescan",
                                "task_id": task_id,
                                "start_sesno": job.start_sesno,
                                "enqueued_end_sesno": job.end_sesno,
                                "frozen_end_sesno": serde_json::Value::Null,
                                "error": format!("{error:#}"),
                            })
                        },
                    );
                    warnings.push(format!("冻结批次重扫失败: {error:#}"));
                    match replacement {
                        Ok(Some((task, message))) => {
                            replacement_task = Some(task);
                            warnings.push(message);
                        }
                        Ok(None) => {}
                        Err(replace_error) => warnings.push(format!(
                            "冻结源替代轮次建立失败，保留原轮次等待重试: {replace_error:#}"
                        )),
                    }
                    DataBatchTaskResult {
                        project: job.project.clone(),
                        status: ManualUpdateStatus::Failed,
                        batch: None,
                        units: Vec::new(),
                        warnings: std::mem::take(&mut warnings),
                        model_progress: Default::default(),
                        model_verdict: None,
                        model_caught_up_at: None,
                        remainder_task_id: None,
                        source_handoff: None,
                        keep_marker: false,
                        model_phase: ModelPhase::Skipped,
                        rvm_verification: None,
                        model_execution: ModelExecution::default(),
                        room_recompute: None,
                        room_generation_at_start: None,
                        room_calculator: None,
                        consumed_handoff_generation: None,
                    }
                }
            }
        })
        .await
    };

    #[cfg(feature = "collab_relay")]
    drop(source_guard);
    let mut result = result;
    if let Some(next) = &replacement_task {
        result.remainder_task_id = Some(next.clone());
    }
    let coverage = job.has_model_request().then(|| model_request_receipt(&mut result));
    let state = match result.status {
        _ if replacement_task.is_some() || result.source_handoff.is_some() => TaskState::Yielded,
        ManualUpdateStatus::Success | ManualUpdateStatus::UpToDate => TaskState::Succeeded,
        ManualUpdateStatus::Partial => TaskState::Partial,
        ManualUpdateStatus::Failed => TaskState::Failed,
    };
    let batch_status = result.batch.as_ref().map(|batch| batch.status.clone());
    let applied_batch = result.batch.as_ref().filter(|batch| batch.status == BatchStatus::Applied);
    let mut failure_streak = None;
    let retriable = retriable_root_failures(&result.units);
    let waiting = job.intent == BatchIntent::ModelOnly && result.model_progress.waiting_for_input();
    if result.model_progress.model_pending_reason
        == Some(aios_increment::model_completion::ModelPendingReason::TypeRestricted)
    {
        crate::model_domain::model_type_scope::remember_deferred(job.dbnum, observed_end_sesno);
    }
    let booking = if state == TaskState::Yielded || waiting {
        DataFailureBooking::Untouched
    } else {
        data_failure_booking(job.intent, state, batch_status, retriable)
    };
    // 失败账上记的那句「这一次败在哪」：只跑模型的任务先看本任务的单元清单（GitHub #154——哪个根、什么错
    // 只在那里），没有失败的根才取告警的最后一条；带数据窗口的任务照旧只取告警的最后一条。
    let last_failure =
        ledger_failure_sentence(job.dbnum, job.intent, &result.units, &result.warnings);
    // 整库重排的次数上限（[`capped_booking`]）：败在还会重试的根上本来不停跑，但从没盖过模型水位的库每次重试都是
    let whole_library_run = (!waiting && state != TaskState::Yielded && booking == DataFailureBooking::Untouched
        && job.intent == BatchIntent::ModelOnly && job.requests_full_model())
    .then(|| {
        mgr.increment
            .note_whole_library_failure(job.dbnum, observed_end_sesno, &last_failure)
    });
    let (booking, park_cause) = capped_booking(booking, job.intent, whole_library_run.as_ref());
    match booking {
        DataFailureBooking::Record => {
            let message = match whole_library_run {
                Some(run) if park_cause == ParkCause::WholeLibraryRetryLimit => {
                    whole_library_cap_message(job.dbnum, run, &last_failure)
                }
                _ => last_failure,
            };
            let blocker = data_batch_failure_blocker(
                job.phase,
                job.dbnum,
                &job.project,
                &task_id,
                message.clone(),
            )
            .with_failure_record(task_id.clone());
            let streak = mgr.increment.record_batch_failure(
                job.dbnum,
                observed_end_sesno,
                &message,
                park_cause,
                job.phase,
            );
            mgr.increment
                .record_failure_barrier(job.epoch_id, park_cause, streak, blocker);
            failure_streak = Some(streak);
        }
        DataFailureBooking::Untouched if waiting || state == TaskState::Yielded => {}
        DataFailureBooking::Untouched => {
            // `ModelOnly` 败在还会重试的根上（GitHub #72 / ADR-090 D1）：数据批次连败账原样不动，退避到期由
            let unfinished = result
                .units
                .iter()
                .filter(|unit| unit.status != UnitGenStatus::Generated)
                .count();
            println!(
                "[增量] dbnum={} ModelOnly 有 {unfinished} 根没生成成，其中 {retriable} 根还在按退避重试：\
                 不记数据批次连败账、不停跑（ADR-090 D1）；退避 30 s 起逐次翻倍、10 min 封顶，到期由稳态补偿重排，\
                 同一错误连败 {} 次判死",
                job.dbnum,
                crate::model_domain::model_root_ledger::DEAD_ROOT_STREAK
            );
            if let Some(run) = whole_library_run {
                println!(
                    "[增量] dbnum={} 这是整库重排（模型水位从没盖过，每次重试都重算全库）：连续第 {} 次失败，{}",
                    job.dbnum,
                    run.failed_runs,
                    if run.limit == 0 {
                        "次数上限关着（model_whole_library_retry_limit = 0）".to_string()
                    } else {
                        format!(
                            "到 {} 次就停下等人（model_whole_library_retry_limit）",
                            run.limit
                        )
                    }
                );
            }
        }
        DataFailureBooking::Clear => {
            mgr.increment.reset_batch_failure(job.dbnum);
            // 截窗后文件右端可能还没提交。必备库进度与窗口去重使用同一份数据回执。
            if let Some(batch) = applied_batch {
                mgr.increment.note_essential_applied(job.dbnum, batch.end_sesno);
            } else if result.status == ManualUpdateStatus::UpToDate && result.batch.is_none() {
                mgr.increment.note_essential_applied(job.dbnum, observed_end_sesno);
            }
        }
    }
    if job.intent == BatchIntent::ApplyWindow
        && let Some(batch) = applied_batch
        && job.start_sesno > 0
        && batch.end_sesno >= job.start_sesno
    {
        mgr.increment.note_completed_apply_window(
            job.dbnum,
            job.start_sesno.saturating_sub(1),
            batch.end_sesno,
        );
    } else if job.intent == BatchIntent::Reinitialize {
        mgr.increment.clear_completed_apply_window(job.dbnum);
    }
    // Record geometry success before downgrading the user-visible receipt.
    // Room debt is retried by the room sweeper, never by the model failure ledger.
    let geometry_completed = state == TaskState::Succeeded && result.geometry_completed(&job.db_type);
    let pending = job.db_type.eq_ignore_ascii_case("DESI")
        .then(||crate::room::pending::reason(job.dbnum)).flatten();
    let state = if geometry_completed && pending.is_some() {
        result.status = ManualUpdateStatus::Partial;
        TaskState::Partial
    } else {state};
    let mut result_json = serde_json::to_value(&result).unwrap_or_default();
    result_json["geometry_completed"] = geometry_completed.into();
    result_json["room_pending"] = pending.is_some().into();
    if let Some(reason) = pending {
        result_json["room_pending_reason"] = reason.into();
    }
    if let (Some(end), Some(next)) = (result.source_handoff, &result.remainder_task_id) {
        result_json["status"] = "yielded".into();
        result_json["yield_reason"] = "source_advanced".into();
        result_json["frozen_sesno"] = job.end_sesno.into();
        result_json["successor_sesno"] = end.into();
        result_json["superseded_by"] = next.clone().into();
        registry.link_handoff(&task_id, next);
        println!("[增量] source_advanced dbnum={} task={task_id} frozen={} successor={next} end={end}", job.dbnum, job.end_sesno);
    }
    if let Some(receipt) = coverage {
        if let Some(fields) = result_json.as_object_mut() {
            fields.extend(receipt);
        }
    }
    if let Some(next) = &replacement_task {
        println!("[增量] 冻结源已替换 dbnum={} task={task_id} 后继任务={next}", job.dbnum);
        result_json["status"] = "yielded".into();
        result_json["yield_reason"] = "source_replaced".into();
        result_json["replacement_task_id"] = next.clone().into();
        result_json["superseded_by"] = next.clone().into();
        registry.link_handoff(&task_id, next);
    }
    if let Some(req)=rebuild_request.as_ref() {
        if let (Some(fields),Ok(serde_json::Value::Object(receipt))) =
            (result_json.as_object_mut(),serde_json::to_value(req)) {
            fields.extend(receipt);
        }
        if result.remainder_task_id.is_none() && !geometry_completed && !result.keep_marker && !waiting {
            crate::runtime_exec::model_rebuild::retry_after_failure(job.dbnum,req).await;
        }
    }
    delay_before_registry_finish(job.dbnum, enqueued_end_sesno).await;
    crate::runtime_exec::increment_host::rebuild::task_ended(job.dbnum, &task_id, None);
    mgr.increment.finish(job.dbnum);
    if let Some(batch) = applied_batch {
        if let Some((sync_start, sync_start_time, sync_end, sync_end_time)) =
            applied_window_sync_bounds(batch)
        {
            registry.sync_applied_window(
                &task_id,
                sync_start,
                sync_start_time,
                sync_end,
                sync_end_time,
            );
        }
        registry.link_supersession(&task_id);
    }
    registry.finish(&task_id, state, result_json.clone());
    beat();
    crate::events::publish(
        crate::events::Topic::Tasks,
        "task_finished",
        Some(task_id.clone()),
        serde_json::json!({ "task_id": task_id, "state": state.as_str(), "result": result_json }),
    );
    // 完成行报**实际应用**的窗口：冻结重扫与会话合并之后它可能比入队时宽；
    let applied_batch = result.batch.as_ref().filter(|batch| batch.end_sesno > 0);
    let applied_window = applied_batch.map_or((job.start_sesno, job.end_sesno), |batch| {
        (batch.start_sesno, batch.end_sesno)
    });
    let save_time = applied_batch.and_then(|batch| batch.end_sesno_time.as_deref());
    let change_counts = applied_batch.map_or((0, 0, 0), |batch| {
        (
            batch.added_elements,
            batch.modified_elements,
            batch.deleted_elements,
        )
    });
    println!(
        "{}",
        render_batch_finished_line(
            job.dbnum,
            &task_id,
            state.as_str(),
            applied_window,
            save_time,
            change_counts,
            started.elapsed().as_millis(),
            Local::now(),
        )
    );
    // 完成行之后紧跟一行分步账（GitHub #69）：总耗时只是一个数，而 8191 那条 ~11 s 的 SYST 批次在
    if let Some(entry) = registry.get(&task_id) {
        println!(
            "{}",
            render_batch_steps_line(job.dbnum, &task_id, &entry.steps, entry.steps_dropped)
        );
    }
    // 紧跟完成行：人在控制台上找的锚点是「执行完毕 … 状态=failed」，原因就该
    if geometry_completed && state==TaskState::Partial {
        println!("[增量] dbnum={} task={task_id} 几何完成，等待房间补算",job.dbnum);
        crate::room::recompute::trigger_immediate_debt_sweep();
    } else if matches!(state, TaskState::Failed | TaskState::Partial) {
        let batch = result.batch.as_ref();
        for line in render_failure_reason_lines(
            job.dbnum,
            &task_id,
            batch,
            &result.units,
            &result.warnings,
        ) {
            println!("{line}");
        }
        // 控制台那份会被下一轮冷启动的阶段日志冲掉，回执活不过重启。同一句话
        let (reason, reason_from) = failure_reason(batch, &result.units, &result.warnings);
        let entry = registry.get(&task_id);
        let died_at = entry.as_ref().and_then(|entry| entry.current_stage.clone());
        let (steps, steps_dropped) = entry
            .map(|entry| (entry.steps, entry.steps_dropped))
            .unwrap_or_default();
        crate::runtime_exec::batch_failure_log::record(
            &crate::runtime_exec::batch_failure_log::BatchFailure {
                task_id: &task_id,
                project: &job.project,
                dbnum: job.dbnum,
                db_type: &job.db_type,
                phase: job.phase.as_str(),
                epoch_id: job.epoch_id,
                state: state.as_str(),
                window: applied_window,
                save_time,
                file_path: result
                    .batch
                    .as_ref()
                    .map(|batch| batch.file_path.as_str())
                    .or_else(|| job.path.to_str()),
                died_at: died_at.as_deref(),
                reason: &reason,
                reason_from,
                warnings: &result.warnings,
                streak: failure_streak,
                park_cause: failure_streak.map(|_| park_cause.as_str()),
                whole_library_run: whole_library_run.map(|run| (run.failed_runs, run.limit)),
                elapsed_ms: started.elapsed().as_millis(),
                // 暂存窗口退役（ADR-056 P1）以后没有窗口可挂，这一格恒为空。字段留着，记录的 JSON 形状不变。
                staging: &[],
                steps: &steps,
                steps_dropped,
            },
        );
    }
}

pub(crate) use crate::e3d_direct::primitives::{ExplicitFlag, parse_explicit_flag};

/// 本次任务写在写入标记上的 `(intent, S)`（ADR-072 §4.1）。
/// - `ApplyWindow`：入队时的水位，即闭区间左端 − 1（[`DataBatch::start_sesno`](crate::runtime_exec::increment_host::DataBatch::start_sesno)
/// - `Reinitialize`：0——整库重建没有「S 版本」可退，回退就是整库清空。
pub(crate) fn write_marker_window(
    job: &FrozenBatch,
) -> (aios_increment::write_state::WriteIntent, i32) {
    use crate::runtime_exec::increment_host::BatchIntent;
    use aios_increment::write_state::WriteIntent;
    match job.intent {
        BatchIntent::Reinitialize => (WriteIntent::Reinitialize, 0),
        BatchIntent::ModelOnly => (
            WriteIntent::ModelOnly,
            job.model_start_sesno.unwrap_or(0).max(0),
        ),
        BatchIntent::ApplyWindow => (
            WriteIntent::ApplyWindow,
            job.start_sesno.saturating_sub(1).max(0),
        ),
    }
}

pub(crate) fn applied_window_sync_bounds(
    batch: &crate::runtime_exec::manual_update::DataBatchResult,
) -> Option<(i32, Option<String>, i32, Option<String>)> {
    if batch.start_sesno <= 0 && batch.end_sesno <= 0 {
        return None;
    }
    if batch.start_sesno == 0 && batch.end_sesno > 0 {
        return Some((1, None, batch.end_sesno, batch.end_sesno_time.clone()));
    }
    Some((
        batch.start_sesno,
        batch.start_sesno_time.clone(),
        batch.end_sesno,
        batch.end_sesno_time.clone(),
    ))
}
