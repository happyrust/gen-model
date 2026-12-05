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


use super::{ACTIVE_DATA_TASK, ActiveDataTaskContext, BatchFailureLedger, DATA_BATCH_PARK_AFTER, DATA_COMMIT_SERIAL, DataFailureBooking, IDLE_WAKE, MAX_ATTEMPTS, ParkCause, SCOPE_DIRTY, WORKER_BEAT, WORKER_LIVE, batch_failure_ledger, beat, capped_booking, clear_completed_apply_window, data_failure_booking, execute_frozen_batch, failure_reason, idle_panic_ledger, idle_round, ledger_failure_sentence, note_batch_failure, note_completed_apply_window, note_whole_library_failure, progress_sink, record_failure_barrier, refresh_candidate, render_batch_finished_line, render_batch_steps_line, render_failure_reason_lines, rescan_for_phase_or_scope, retriable_root_failures, schedule_frozen_source_replacement, set_active_task_stage, whole_library_cap_message, whole_library_model_only};

pub(crate) struct WorkerLiveGuard;

impl Drop for WorkerLiveGuard {
    fn drop(&mut self) {
        WORKER_LIVE.store(false, Ordering::SeqCst);
        log::error!("数据批次 worker 已退出，队列不再有消费者（本进程不会自动重启它）");
        eprintln!("数据批次 worker 已退出，队列不再有消费者（本进程不会自动重启它）");
    }
}

/// `/health` 用：worker 是否还活着、距最近一次推进过了多少秒（从未推进则 `None`）。
pub fn worker_liveness() -> (bool, Option<i64>) {
    let millis = WORKER_BEAT.load(Ordering::Relaxed);
    let idle_secs = (millis > 0).then(|| (Local::now().timestamp_millis() - millis) / 1000);
    (WORKER_LIVE.load(Ordering::SeqCst), idle_secs)
}

/// 一个数据批次任务的终态结果（写进任务注册表的 `result`）。
///
/// 形状对齐旧 `ManualUpdateResult`，但一行任务只有**一个**批次——「一次运行」
/// 已随 ADR-011 退役，`batches[]` 的复数形态没有了。
#[derive(Debug, Clone, Serialize)]
pub struct DataBatchTaskResult {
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
    /// 初始化双 lane 编排（ADR-077）已在任务内直写模型、一笔收尾并收了写入标记：
    /// 执行体的收尾段（模型水位、写入标记兜底）跳过。不进回执。
    #[serde(skip)]
    pub initialization_closed_task: bool,
    /// 本任务要在本批根刷盘之后、收尾之前用现有几何重算房间边（`RoomOnly`，d-819 / ADR-073 D13）：
    /// 为什么（本窗变更集碰到房间定义族 / 开工前对齐换了房间代号 / 库上欠着）与算多大（整库，或反向传播
    /// 定向到命中的根）。执行体内部的接力，不进回执（收尾那一段的结果进 `warnings` / `units`）。
    #[serde(skip)]
    pub room_recompute: Option<crate::data_interface::room_recompute::RoomRecomputeRequest>,
    /// 模型半边开工前对齐（ADR-073 D12）**之后**记下的常驻房间代号——整库重排的 ModelOnly 收尾盖
    /// `model_room_generation` 时拿它与此刻比（审核 P2-3）：不等 = 任务中途换过代，各批根的边不是同一代
    /// 算的，那一格 `Untouched`。只有 ModelOnly 执行体填；取不到（开关关 / `Blocked`）是 `None`。不进回执。
    #[serde(skip)]
    pub room_generation_at_start: Option<String>,
    /// 本任务开工冻的那台房间计算器（一任务一台，ADR-073 D12 B/T1）：收尾的**定向**房间重算用它算、盖它的代号
    /// （2026-09-19 H1）——准入链的终点就是它的代号，换一台就不是同一段欠账；整库那一路照旧收尾新冻（每一根都算，
    /// 更新的计算器也诚实）。开关关 / 冻不出 / 模型半边没跑是 `None`——定向那一档随之定不了、退整库。不进回执。
    #[serde(skip)]
    pub room_calculator:
        Option<std::sync::Arc<crate::fast_model::room_model::MemoryRoomCalculator>>,
}

/// 确保本进程有且只有一个队列消费者（幂等；重复调用是无操作）。
///
/// 「一个进程一个 worker」是合并/冻结语义的前提——两个消费者并发 freeze 会把
/// FIFO 串行执行破坏掉。多个入口（`run_cli`、`exec_watcher`、测试）都可能想
/// 拉起 worker，守卫放在这里而不是约定在调用方。
pub fn ensure_batch_worker(mgr: Arc<AiosDBManager>) {
    // 锚定进程启动时刻（/health 的 started_at；ADR-011 §4「队列是重建的」）。
    let _ = crate::data_interface::task_registry::process_started_at();
    static STARTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    let mut newly_started = false;
    STARTED.get_or_init(|| {
        WORKER_LIVE.store(true, Ordering::SeqCst);
        beat();
        tokio::spawn(async move {
            // 守卫在任务结束时放倒存活旗——正常返回与 panic 展开都会跑到。
            let _live = WorkerLiveGuard;
            run_batch_worker(mgr).await;
        });
        // 与唯一 worker 分开运行：worker 卡在数据库 await 或已经退出时，未出队任务
        // 仍必须持续把原因写到控制台与可带走的 JSONL。
        tokio::spawn(crate::data_interface::queue_stall_diagnostics::run());
        newly_started = true;
    });
    if !newly_started {
        log::debug!("数据批次 worker 已在运行，跳过重复启动");
    }
}

pub(crate) async fn run_batch_worker(mgr: Arc<AiosDBManager>) {
    let scheduler = BatchScheduler::global();
    let registry = TaskRegistry::global();
    // 暂停是持久化的操作意图（ADR-011 §9）：重启后必须原样恢复，
    // 否则「别再动数据」的用意会被重启抹掉且毫无提示。
    // `run_cli` 在拉起 worker 之前已恢复并播报过一次；这里是给不经 run_cli 的
    // 独立入口（测试、exec_watcher）兜底，成功恢复不再重复出声，失败必须喊。
    if let Err(error) = scheduler.restore_persisted_pause().await {
        println!("恢复队列暂停标志失败（按未暂停继续）: {error:#}");
    }
    if !scheduler.is_auto_work_armed() {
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
    if slots > 1 {
        println!(
            "数据批次 worker 已启动（并发在飞上限 {slots}，仅稳态 DESI 窗口共享、同 dbnum 串行；队列空时消化积压并收房间轮）"
        );
    } else {
        println!("数据批次 worker 已启动（单消费者，队列空时消化积压并收房间轮）");
    }
    loop {
        beat();
        let ran = drain_queue_until_empty(&mgr).await;
        // 真跑过活 = 系统在往前走，那句连撞的 panic 未必还成立：归零重来。
        if ran > 0 {
            idle_panic_ledger().clear_streak();
        }
        // spatial 收敛已在 drain 的出队门前执行；暂停只挡新批次与普通积压。
        // 上弦门（`startup_autorun=false` 且本进程还没见过真实增量）挡的是同一
        // 侧：本进程积压不按 dbnum 分，没法像队列行那样逐条挂起，只能整体等信号。
        let parked = idle_panic_ledger().parked();
        let idle_round_open = !scheduler.is_paused() && scheduler.is_auto_work_armed() && !parked;
        // 必备数据库失败（或读不出）之后的自动重试（ADR-110）：退避到期就补一轮整面重扫——借「范围刷新重扫」那一位，
        // 空闲轮在跑时是它的第一步，不跑时走下面「只做重扫」那一臂。重扫只发现、入队。
        let retry_due = crate::data_interface::essential_data::take_due_retry();
        if retry_due {
            println!("必备数据库的自动重试到期：补一轮整面重扫（入库失败的重新排队，读不出的再读一次）");
            SCOPE_DIRTY.store(true, Ordering::SeqCst);
        }
        let lap = lap_after_drain(
            idle_round_open,
            scheduler.node_rows_wait_under_pause(),
            retry_due
                || crate::data_interface::initialization_phase::InitializationCoordinator::global()
                    .rescan_requested(),
        );
        if lap == LapAfterDrain::IdleRound {
            // 空闲轮同样要隔离：房间收敛与范围刷新重扫都跑在这里，它们 panic
            // 一样会把唯一的消费者带走。
            if let Err(reason) = isolate_panic(idle_round(&mgr, registry)).await {
                let streak = idle_panic_ledger().record(&reason, &Local::now().to_rfc3339());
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
            // 空闲轮这一圈不跑（暂停着、没上弦、或连撞 panic 停跑），换阶段的那一轮重扫照做：重扫只发现、入队，
            // 出不出队仍听各自的闸；空闲轮其余的活（消化积压、收房间轮）照旧不做。不做的话放行的行跑完以后
            // 初始化停在「等重扫」，启动卡在「等 Meta → Design 数据清单」。什么时候要做见 [`lap_after_drain`]。
            if let Err(reason) = isolate_panic(rescan_for_phase_or_scope(&mgr)).await {
                let msg = format!("空闲轮不跑时为换阶段做重扫 panic，已隔离，worker 继续: {reason}");
                log::error!("{msg}");
                eprintln!("{msg}");
            }
        }
        if retry_due {
            // 到期的那一轮重扫正常报了账的话这一句是空操作；它没报（panic 被隔离了）也不让「正在重试」一直挂着。
            crate::data_interface::essential_data::retry_lap_done();
        }
        scheduler
            .wait_for_work(lap_sleep(
                crate::data_interface::essential_data::retry_wait(),
            ))
            .await;
    }
}

/// 这一圈最多睡多久：平时是兜底唤醒间隔（[`IDLE_WAKE`]）；有必备数据库的自动重试在等时（ADR-110），不睡过它的到期时刻
/// ——重试的节奏是 10 秒、30 秒，按 30 秒一拍唤醒会把它拖成 30 秒、60 秒。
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
///
/// `idle_round_open` = 三道门都开着：队列没暂停、进程已上弦、空闲轮没有因连撞 panic 停跑。开着就跑空闲轮——换阶段的
/// 重扫是它的第一步，不另做一遍。
///
/// 关着的时候，换阶段的重扫不能跟着一起停。两种情形要做，并成这一个条件：
///
/// * `node_rows_wait`：暂停中有节点带出的行在等（Spec 041），它的前置库跑完要换阶段；
/// * `rescan_requested`：协调器要重扫——放行的 Meta 行跑完了，初始化停在「等重扫」。放行的来路有三条：暂停中的首载
///   （ADR-107）、人工重新初始化（ADR-108）、启动必做（ADR-110）。最后一条在 `startup_autorun = false`、进程没上弦的
///   站点上也会出现，所以这一条不再只认「暂停」。
///
/// 重扫只发现、入队；出不出队仍听各自的闸（暂停、挂起）。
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
///
/// 返回 `Err(那句话)` 表示接住了一个 panic，调用方据此收拾自己那部分状态。
///
/// **前提是 unwind**：profile 里一旦打开 `panic = "abort"`，这层壳什么都接不住，
/// 队列就退回「一次 panic 永久停摆」。
pub(crate) async fn isolate_panic<T>(
    work: impl std::future::Future<Output = T>,
) -> Result<T, String> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        // `&*payload` 而不是 `&payload`：后者会把 `Box<dyn Any>` 自己当成那个
        // 具体类型去 unsize，于是每一次 downcast 都落空、每一条 panic 都退化成
        // 「载荷不是字符串」。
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
///
/// worker 主循环的内圈；探针与 live 测试也用它做「入队后等队空」的有界消费
/// （rollout 第九节第 6 条），不必拉起无限循环的 worker。暂停时不再派发新批次，
/// 在飞批次跑完为止。
///
/// ADR-011 2026-08-09 修订：`DbOption.toml` 的 `data_batch_workers > 1` 时最多
/// 同时在飞 N 个批次——仅限稳态 DESI 暂存窗口（见 [`batch_needs_exclusive_lane`]）；
/// 同 dbnum 恒串行；独占批次保住 FIFO 位置（轮到它时先排空在飞、再单独跑）。
/// 默认 1 与旧的单消费者行为一致。
pub async fn drain_queue_until_empty(mgr: &Arc<AiosDBManager>) -> usize {
    // A prior-epoch row cannot be dispatched, but a delayed watcher may have
    // queued a window that already committed. Do not let it starve model work.
    let active_epoch =
        crate::data_interface::initialization_phase::InitializationCoordinator::global()
            .snapshot()
            .epoch_id;
    for row in BatchScheduler::global().snapshot() {
        if row.state != "queued" || row.epoch_id == 0 || row.epoch_id == active_epoch {
            continue;
        }
        match crate::data_interface::dbnum_state::DbnumState::read(row.dbnum).await {
            Ok(Some(applied)) => {
                if BatchScheduler::global().retire_covered_window(
                    TaskRegistry::global(),
                    &row.task_id,
                    &applied,
                ) {
                    println!(
                        "数据窗口已应用，收口迟到队列 task={} dbnum={} applied={}",
                        row.task_id, row.dbnum, applied.applied_sesno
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
    // 水位没覆盖、却盖着过期 epoch 的排队行：当场收养进当前 epoch，不等 300 s 的周期重扫
    // 再来盖章。两条发现路装完清单都会收养一次，这里是兜底——发现轮与入队之间仍可能有
    // 别的入队口（回退检出、余量回排）盖着上一轮的章。活动闸内做：发现轮此刻不在装清单。
    {
        let _activation = crate::data_interface::batch_scheduler::epoch_activation_guard();
        let epoch_id =
            crate::data_interface::initialization_phase::InitializationCoordinator::global()
                .snapshot()
                .epoch_id;
        crate::data_interface::batch_scheduler::adopt_stale_rows_into("worker", epoch_id);
    }
    // 三阶段的第一道门必须放在共享 drain 内：watcher、手动执行、初始化重扫和测试
    // 探针都从这里领取，放在任一调用方都会制造绕过路径。关闭只是不领取，队列行
    // 原样保留，发现/入队仍继续。
    if !crate::options::data_incremental() {
        static ANNOUNCED: std::sync::Once = std::sync::Once::new();
        ANNOUNCED.call_once(|| {
            println!(
                "数据增量阶段已关闭（DbOption.toml 的 data_incremental / 环境变量 {}）：扫描与入队继续，批次保留待重新开启",
                crate::options::DATA_INCREMENTAL_ENV
            );
        });
        return 0;
    }
    let scheduler = BatchScheduler::global();
    let registry = TaskRegistry::global();
    let slots = crate::options::data_batch_workers();
    // 每个 future 把自己的车道类别带回。独占任务按规则只会在池空时启动，因而
    // 理论上任何完成事件都足以放平旗子；仍按完成任务自己的类别收口，避免以后
    // 调整派发循环时悄悄重新引入单 worker 假设。
    let mut in_flight: tokio::task::JoinSet<bool> = tokio::task::JoinSet::new();
    let mut exclusive_in_flight = false;
    let mut ran = 0usize;
    loop {
        // 出队前不再有「提交后空间收敛」那道门（ADR-017 §9 的留存条款随 ADR-072 D4 退）：
        // 空间树在 `persist_roots_batched` 落完那一刻就地收敛，库里没有 pending 的空间意图行可等。
        while !exclusive_in_flight && in_flight.len() < slots {
            match scheduler.next_dispatch(registry, in_flight.is_empty(), |batch| {
                batch_needs_exclusive_lane(&batch.db_type, batch.start_sesno)
            }) {
                DispatchOutcome::Frozen { job, exclusive } => {
                    exclusive_in_flight = exclusive;
                    let mgr = mgr.clone();
                    in_flight.spawn(async move {
                        run_one_batch_isolated(&mgr, registry, scheduler, job).await;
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
            ran += 1;
            match completed {
                Ok(true) => exclusive_in_flight = false,
                Ok(false) => {}
                Err(error) => {
                    // `run_one_batch_isolated` 已隔离执行体 panic；这里只会是任务层取消/
                    // panic。池为空时外层会结束；池非空时保留独占旗，宁可停止派发也不
                    // 让一个身份未知的完成事件破坏独占边界。
                    log::error!("数据批次派发任务异常结束: {error}");
                }
            }
            beat();
        }
    }
    ran
}

/// 独占批次判定（ADR-011 2026-08-09 修订；ADR-056 / spec 035 D10-A）：数据批次
/// **一律独占**。
///
/// ADR-011 的并发只论证过「稳态 DESI 暂存窗口」——并行的是解析 + 暂存 + 生成那段
/// 重活，写回与尾事务仍串行。暂存退役后稳态增量直写持久层，与今天的应急直写同形，
/// 而直写批次从来是串行的（分块事务直接落 `SUL_DB`，两个 dbnum 的尾事务与提交后
/// 空间收敛交错未论证）。放开并发是 D10-B：先把 `finalize_attempt` 与空间收敛改在
/// [`DATA_COMMIT_SERIAL`] 下、在 live 上量过吞吐再改这里（spec 035 T210）。
/// 参数保留，让派发器的判定入口形状不变（ADR-011：一处谓词、两条路径共用）。
pub(crate) fn batch_needs_exclusive_lane(_db_type: &str, _start_sesno: i32) -> bool {
    true
}

/// 数据批次失败挂到协调器上的阶段阻断（ADR-094 D1）：肇事者明确，只挡它自己那个库——同一轮清单里
/// 同相的兄弟库照常出队，`data_ready` 照样为假直到它解决。失败收口（[`run_one_batch`]）与 panic 隔离壳
/// （[`run_one_batch_isolated`]）共用这一条，别在两处各拼一份：拼成 `.with_dbnum(..)` 就是挡整相，
/// 一个库的批次失败会把协调器拉成 `Blocked`，别的库的数据行要等下一次发现轮（文件事件或周期重扫）
/// 重装清单才出得了队。
pub(crate) fn data_batch_failure_blocker(
    phase: crate::data_interface::initialization_phase::DataPhase,
    dbnum: u32,
    project: &str,
    task_id: &str,
    message: impl Into<String>,
) -> crate::data_interface::initialization_phase::PhaseBlocker {
    crate::data_interface::initialization_phase::PhaseBlocker::new(phase, message)
        .scoped_to(dbnum)
        .with_project(project)
        .with_task(task_id)
}

/// [`run_one_batch`] 的隔离壳：一个批次 panic 只丢这一个批次。
///
/// 没有这层壳，panic 会一路展开出 worker 任务：[`WorkerLiveGuard`] 放倒存活旗，
/// 而 [`ensure_batch_worker`] 的 `OnceLock` 保证本进程不会再有第二个消费者——
/// 一次 panic 就把整条队列永久停在 queued，只能靠人重启进程。
///
/// 展开路径上也必须把队列行与任务行收干净。漏掉的话那个 dbnum 会永远挂着一行
/// running：`batch_queue::enqueue` 此后一直按 `running_end + 1` 给它排队，
/// 而 `freeze_next` 只取 queued，那行 running 再也没人摘。
pub(crate) async fn run_one_batch_isolated(
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    scheduler: &'static BatchScheduler,
    job: FrozenBatch,
) {
    let dbnum = job.dbnum;
    let task_id = job.task_id.clone();
    let project = job.project.clone();
    let phase = job.phase;
    let epoch_id = job.epoch_id;
    let end_sesno = job.end_sesno;
    let intent = job.intent;
    let Err(reason) = isolate_panic(run_one_batch(mgr, registry, scheduler, job)).await else {
        // 正常返回的那条路 `run_one_batch` 自己已经收过口了，别再 finish 一次
        // ——那会把它写好的终态结果覆盖掉。
        return;
    };

    let message = format!(
        "数据批次 dbnum={dbnum} 执行时 panic，已隔离，队列继续（task {task_id}）: {reason}"
    );
    log::error!("{message}");
    eprintln!("{message}");
    // `reason_ref` 留空：`batch_failure_log::record` 在 `run_one_batch` 的尾巴上，
    // panic 展开时它没跑到，`logs/batch-failures-*.jsonl` 里没有这个 task。指向
    // 一条不存在的记录，比不给更费人时间——原因就在 message 里。
    let blocker = data_batch_failure_blocker(phase, dbnum, &project, &task_id, message.clone());
    // panic = 数据窗口没收口，与普通 Failed 记同一本连败账（park 判定见
    // `BatchFailureLedger`）。右端用入队快照——冻结重扫后的真值这里已经拿不到，
    // 偏小只会让「新会话解 park」更容易成立，方向保守。原因按任务种类记（`ModelOnly` 的解除路与数据批次不同）。
    let (_, park_cause) = capped_booking(DataFailureBooking::Record, intent, None);
    let streak = note_batch_failure(dbnum, end_sesno, &message, park_cause, phase).await;
    record_failure_barrier(epoch_id, park_cause, streak, blocker);
    scheduler.finish(dbnum);
    registry.finish(
        &task_id,
        TaskState::Failed,
        serde_json::json!({ "error": message }),
    );
    beat();
}

/// 测试钩：`AIOS_TEST_FAIL_DATA_ENDS=8000:726,7997:3`。
///
/// 命中的 `(dbnum, 右端)` 在解析前就记成数据批次失败，不读文件、不推水位。给 INC-H02 用：
/// 第一次失败即停自动重跑（[`DATA_BATCH_PARK_AFTER`]），失败原因进 `logs/batch-failures-*.jsonl`。
/// 没设这个变量时是空操作；release 构建还要 `AIOS_ALLOW_TEST_HOOKS=1` 才生效（生产保护统一在
/// `model_refresh::test_hook_var`）。L2 拉起的服务进程里 `cfg(test)` 是关的，所以和
/// `AIOS_TEST_FAIL_ROOTS` 一样走环境变量。生成失败不进数据失败账，带不动这条。
pub(crate) fn injected_data_batch_failure(dbnum: u32, end_sesno: i32) -> Option<String> {
    let Some(spec) =
        crate::data_interface::model_refresh::test_hook_var("AIOS_TEST_FAIL_DATA_ENDS")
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
/// 把「库已收尾、注册表仍 Running」的窗口放大成确定性复现（`/model/records` 对初始化直写、没有投影回执的根曾在
/// 这里回 0 行，ADR-077 D5）。
///
/// 三种规格：`<dbnum>:<ms>` 该库每个批次都生效；`<dbnum>/<end_sesno>:<ms>` 只在批次**入队右端**（`job.end_sesno`）等于
/// `<end_sesno>` 时生效；`*:<ms>` 全库通配。拆法：先按最后一个 `:` 拆出毫秒（库号 / 右端里没有 `:`），再把左半
/// 按 `/` 拆库号与可选右端。为什么要右端过滤：不过滤时「水位已落、任务未落终态」的窗口会落在该库**每个**步上，
/// 而夹具的 `latest_terminal_task` 挑的是已落终态的那条——某一步只有唯一一条任务、它还睡在延迟里时就会读空
/// （727 那一步实测如此）。限到 init 那一批（右端 725）就只放大要复现的那个窗口。
///
/// 生产保护与 `AIOS_TEST_FAIL_DATA_ENDS` 同一道闸（`model_refresh::test_hook_var`）；L2 拉起的服务进程里 `cfg(test)`
/// 是关的，所以走环境变量。毫秒或右端解析失败、毫秒为 0 都直接返回。
pub(crate) async fn delay_before_registry_finish(dbnum: u32, end_sesno: i32) {
    let Some(spec) = crate::data_interface::model_refresh::test_hook_var(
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
///
/// 所有**预期内**的失败都折进任务终态，单个批次的失败不影响队列里的下一条（与
/// `model_update_pending::run_one` 同一条纪律）。预期外的 panic 由
/// [`run_one_batch_isolated`] 接住——这里够不着的第三方代码（几何、解析）不归它保证。
pub(crate) async fn run_one_batch(
    mgr: &Arc<AiosDBManager>,
    registry: &'static TaskRegistry,
    scheduler: &'static BatchScheduler,
    job: FrozenBatch,
) {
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
            "kind": crate::data_interface::task_registry::TASK_KIND_DATA_BATCH,
            "project": job.project,
            "dbnum": job.dbnum,
        }),
    );

    let progress = progress_sink(registry, &task_id);
    let mut warnings = Vec::new();
    let active_context = ActiveDataTaskContext {
        task_id: task_id.clone(),
        dbnum: job.dbnum,
        start_sesno: job.start_sesno,
        end_sesno: Arc::new(AtomicI64::new(job.end_sesno as i64)),
        frozen_source_token: Arc::new(std::sync::Mutex::new(job.frozen_source_token.clone())),
    };

    // 冻结点重扫：排队行上那个右端只是入队时观察到的预期上界，真正要应用的窗口
    // 由执行时的水位与文件现状决定（merged_sesnos 兑现的正是这次重扫，ADR-011 §5）。
    // 算出来立刻回写，否则面板显示的区间比实际应用的窄，紧接着排在后面那条的
    // 左端（running_end + 1）也建在一个过时的数上。
    let mut observed_end_sesno = job.end_sesno;
    let result = if let Some(reason) = injected_data_batch_failure(job.dbnum, observed_end_sesno) {
        // 解析前失败：`batch` 留空，后面按「没跑到数据步」记进连败账，水位不推。
        DataBatchTaskResult {
            project: job.project.clone(),
            status: ManualUpdateStatus::Failed,
            batch: None,
            units: Vec::new(),
            warnings: vec![reason],
            model_verdict: None,
            model_caught_up_at: None,
            initialization_closed_task: false,
            room_recompute: None,
            room_generation_at_start: None,
            room_calculator: None,
        }
    } else {
        ACTIVE_DATA_TASK
        .scope(active_context, async {
            match refresh_candidate(&job).await {
                Ok(mut cand) => {
                    // A recovery Task is pinned to the applied/model gap observed when it
                    // was queued. A later SAVEWORK becomes (or merges into) an ApplyWindow;
                    // it must not silently widen the already-running recovery target.
                    if job.intent == crate::data_interface::batch_queue::BatchIntent::ModelOnly {
                        cand.file_latest_sesno = job.end_sesno;
                    }
                    if let Some(frozen) = cand.frozen.as_ref() {
                        match frozen.commit_token_json() {
                            Ok(token) => {
                                scheduler.record_frozen_source(job.dbnum, true, token.clone());
                                let _ = ACTIVE_DATA_TASK.try_with(|context| {
                                    *context
                                        .frozen_source_token
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                                        Some(token);
                                });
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
                                    model_verdict: None,
                                    model_caught_up_at: None,
                                    initialization_closed_task: false,
                                    room_recompute: None,
                                    room_generation_at_start: None,
                                    room_calculator: None,
                                };
                            }
                        }
                    }
                    observed_end_sesno = cand.file_latest_sesno;
                    let _ = ACTIVE_DATA_TASK.try_with(|context| {
                        context
                            .end_sesno
                            .store(cand.file_latest_sesno as i64, Ordering::Relaxed);
                    });
                    // 序号与时刻一起回写：冻结改了右端，入队时那个时刻立刻就是错的
                    // （plant-ui ADR-0019）。读一页会话页，读不到就让那一格空着。
                    let end_sesno_time = crate::data_interface::manual_update::session_time_rfc3339(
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
                    scheduler.record_frozen_end(
                        registry,
                        job.dbnum,
                        cand.file_latest_sesno,
                        end_sesno_time,
                    );
                    // 模型 / 房间产物只有**设计库**才有（`E3dModelService::from_frozen_sources`
                    // 的 pin 只有 MDB 里的 DESI/CATA 文件）。这一版攒下的副作用（房间清边）记在
                    // 任务内存的那本账里（`task_effects`），房间段收尾时取——库里不再有文件
                    // 轮次那一行（ADR-072 D4）。
                    if job.db_type.eq_ignore_ascii_case("DESI") {
                        crate::data_interface::task_effects::open(
                            job.dbnum,
                            cand.file_latest_sesno,
                        );
                    }
                    crate::data_interface::debug_scope::trace(
                        crate::data_interface::debug_scope::TracePoint::Freeze,
                        job.dbnum,
                        || {
                            serde_json::json!({
                                "stage": "rescan",
                                "task_id": task_id,
                                "start_sesno": job.start_sesno,
                                "enqueued_end_sesno": job.end_sesno,
                                "frozen_end_sesno": cand.file_latest_sesno,
                                "previous_observed_sesno": job.previous_observed_sesno,
                                "widened": cand.file_latest_sesno != job.end_sesno,
                            })
                        },
                    );
                    beat();
                    set_active_task_stage(if job.intent
                        == crate::data_interface::batch_queue::BatchIntent::ModelOnly
                    {
                        "model_plan"
                    } else {
                        "data_parse"
                    });
                    execute_frozen_batch(
                        TaskEnv::process(),
                        mgr,
                        registry,
                        &job,
                        cand,
                        &progress,
                        &mut warnings,
                    )
                    .await
                }
                Err(error) => {
                    let replacement = schedule_frozen_source_replacement(
                        registry,
                        scheduler,
                        &job,
                        &error,
                    )
                    .await;
                    crate::data_interface::debug_scope::trace(
                        crate::data_interface::debug_scope::TracePoint::Freeze,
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
                        Ok(Some(message)) => warnings.push(message),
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
                        model_verdict: None,
                        model_caught_up_at: None,
                        initialization_closed_task: false,
                        room_recompute: None,
                        room_generation_at_start: None,
                        room_calculator: None,
                    }
                }
            }
        })
        .await
    };

    let state = match result.status {
        ManualUpdateStatus::Success | ManualUpdateStatus::UpToDate => TaskState::Succeeded,
        ManualUpdateStatus::Partial => TaskState::Partial,
        ManualUpdateStatus::Failed => TaskState::Failed,
    };
    let batch_status = result.batch.as_ref().map(|batch| batch.status.clone());
    let mut failure_streak = None;
    let retriable = retriable_root_failures(&result.units);
    let booking = data_failure_booking(job.intent, state, batch_status, retriable);
    // 失败账上记的那句「这一次败在哪」：只跑模型的任务先看本任务的单元清单（GitHub #154——哪个根、什么错
    // 只在那里），没有失败的根才取告警的最后一条；带数据窗口的任务照旧只取告警的最后一条。
    let last_failure =
        ledger_failure_sentence(job.dbnum, job.intent, &result.units, &result.warnings);
    // 整库重排的次数上限（[`capped_booking`]）：败在还会重试的根上本来不停跑，但从没盖过模型水位的库每次重试都是
    // 整库重算——连着败到上限就改走下面 `Record` 那一臂停下等人。停法只有一套，这里只多记一栏次数。
    let whole_library_run = (booking == DataFailureBooking::Untouched
        && whole_library_model_only(&job))
    .then(|| note_whole_library_failure(job.dbnum, observed_end_sesno, &last_failure));
    let (booking, park_cause) = capped_booking(booking, job.intent, whole_library_run.as_ref());
    match booking {
        DataFailureBooking::Record => {
            let message = match whole_library_run {
                Some(run) if park_cause == ParkCause::WholeLibraryRetryLimit => {
                    whole_library_cap_message(job.dbnum, run, &last_failure)
                }
                _ => last_failure,
            };
            // `reason_ref` 指向本函数尾巴上那条 `batch_failure` 记录——两者同一个
            // task_id，且这个分支的条件是 `record` 那个分支的子集，不会指空。
            let blocker = data_batch_failure_blocker(
                job.phase,
                job.dbnum,
                &job.project,
                &task_id,
                message.clone(),
            )
            .with_failure_record(task_id.clone());
            let streak = note_batch_failure(
                job.dbnum,
                observed_end_sesno,
                &message,
                park_cause,
                job.phase,
            )
            .await;
            record_failure_barrier(job.epoch_id, park_cause, streak, blocker);
            failure_streak = Some(streak);
        }
        DataFailureBooking::Untouched => {
            // `ModelOnly` 败在还会重试的根上（GitHub #72 / ADR-090 D1）：数据批次连败账原样不动，退避到期由
            // 稳态补偿重排。这里只把去向说出来——不说的话，日志里看到的只有一条 partial。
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
                crate::data_interface::model_root_ledger::DEAD_ROOT_STREAK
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
            // 数据窗口收口了（Applied / UpToDate / 模型侧才有失败的 Partial）：
            // 连败账清零。模型失败另有进程内的生成根账本：按根退避重试、同错连败判死（ADR-090 D1 / ISSUE-029）。
            batch_failure_ledger().clear(job.dbnum);
            // 必备数据的账（ADR-110）：这个库应用到了哪个会话。不在账上的库（设计库）是空操作。
            crate::data_interface::essential_data::note_applied(job.dbnum, observed_end_sesno);
        }
    }
    if job.intent == crate::data_interface::batch_queue::BatchIntent::ApplyWindow
        && result
            .batch
            .as_ref()
            .is_some_and(|batch| batch.status == BatchStatus::Applied)
        && job.start_sesno > 0
        && observed_end_sesno >= job.start_sesno
    {
        note_completed_apply_window(
            job.dbnum,
            job.start_sesno.saturating_sub(1),
            observed_end_sesno,
        );
    } else if job.intent == crate::data_interface::batch_queue::BatchIntent::Reinitialize {
        clear_completed_apply_window(job.dbnum);
    }
    let result_json = serde_json::to_value(&result).unwrap_or_default();
    // 测试钩（只在设了 `AIOS_TEST_DELAY_BEFORE_REGISTRY_FINISH` 时生效）：收尾那一笔已落、注册表仍 Running 的窗口
    // 在这里放大；右端用入队时的 `job.end_sesno` 过滤；没设变量就是空操作。
    delay_before_registry_finish(job.dbnum, job.end_sesno).await;
    scheduler.finish(job.dbnum);
    registry.finish(&task_id, state, result_json.clone());
    beat();
    crate::events::publish(
        crate::events::Topic::Tasks,
        "task_finished",
        Some(task_id.clone()),
        serde_json::json!({ "task_id": task_id, "state": state.as_str(), "result": result_json }),
    );
    // 完成行报**实际应用**的窗口：冻结重扫与会话合并之后它可能比入队时宽；
    // 跳过/失败批次的 batch 窗口是 0（或整个缺席），退回冻结任务自己的区间。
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
    // `IncrementPipeline 阶段耗时` 里只占 0.2 s——剩下的得按步归属才查得下去。步名与 `/tasks/{id}.steps`
    // 同一本字典，顺序即执行顺序；成功批次也打，慢在哪一步不该等失败了才看得见。
    if let Some(entry) = registry.get(&task_id) {
        println!(
            "{}",
            render_batch_steps_line(job.dbnum, &task_id, &entry.steps, entry.steps_dropped)
        );
    }
    // 紧跟完成行：人在控制台上找的锚点是「执行完毕 … 状态=failed」，原因就该
    // 挨着它，而不是要人再去别处取一趟。
    if matches!(state, TaskState::Failed | TaskState::Partial) {
        let batch_message = result
            .batch
            .as_ref()
            .and_then(|batch| batch.message.as_deref());
        for line in render_failure_reason_lines(
            job.dbnum,
            &task_id,
            batch_message,
            &result.units,
            &result.warnings,
        ) {
            println!("{line}");
        }
        // 控制台那份会被下一轮冷启动的阶段日志冲掉，回执活不过重启。同一句话
        // 再往 `logs/` 落一条，面板与异机复核都读它（见 `batch_failure_log`）。
        // `current_stage` 与分步账从注册表同一次取：`finish` 不清前者（终态那一格
        // 就是死在哪一步），且刚把最后一步结算进了后者——这一刻的账本就是这次
        // 执行的全部脚印（ISSUE-025 §一）。
        let (reason, reason_from) = failure_reason(batch_message, &result.units, &result.warnings);
        let entry = registry.get(&task_id);
        let died_at = entry.as_ref().and_then(|entry| entry.current_stage.clone());
        let (steps, steps_dropped) = entry
            .map(|entry| (entry.steps, entry.steps_dropped))
            .unwrap_or_default();
        crate::data_interface::batch_failure_log::record(
            &crate::data_interface::batch_failure_log::BatchFailure {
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

/// 显式布尔环境变量的三态解析（2026-08-08 审核 P2-1 确立的纪律，供所有
/// 「只认明确真值」的开关复用；`AIOS_FORCE_SPATIAL_REBUILD` 亦走这里）：
/// unset / 空串 / 0 / false / no / off → `Off`；1 / true / yes / on
/// （忽略大小写与首尾空白）→ `On`；其余 → `Unrecognized`，由调用方决定
/// 告警文案，语义上一律按关闭处理。
pub(crate) enum ExplicitFlag {
    On,
    Off,
    Unrecognized(String),
}

pub(crate) fn parse_explicit_flag(value: Option<&std::ffi::OsStr>) -> ExplicitFlag {
    let Some(value) = value else {
        return ExplicitFlag::Off;
    };
    let Some(text) = value.to_str() else {
        return ExplicitFlag::Unrecognized(value.to_string_lossy().into_owned());
    };
    match text.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => ExplicitFlag::On,
        "" | "0" | "false" | "no" | "off" => ExplicitFlag::Off,
        _ => ExplicitFlag::Unrecognized(text.to_string()),
    }
}

/// 一次数据任务读写库所用的环境：库句柄、存储形态与数据面形态、模型落库目标、配置。
///
/// 任务从入口起只读这一份，不再自己去取全局 `SUL_DB`、`options::store_mode()` / `data_face()` 与全局
/// `DbOption`。生产走 [`TaskEnv::process`]。落库目标单独带着：生产那一份必须是
/// [`PersistTarget::process`]，换成 `PersistTarget::new` 会连带关掉落库后的空间树收敛与生成根账本。
///
/// [`PersistTarget::process`]: crate::fast_model::model_db_adapter::PersistTarget::process
#[derive(Clone, Copy)]
pub(crate) struct TaskEnv<'a> {
    pub(crate) db: &'a Surreal<Any>,
    pub(crate) store_mode: crate::options::StoreMode,
    pub(crate) data_face: crate::options::DataFace,
    pub(crate) persist: crate::fast_model::model_db_adapter::PersistTarget<'a>,
    pub(crate) db_option: &'static DbOption,
}

impl TaskEnv<'static> {
    /// 本进程配置的那一份：全局 `SUL_DB`、本进程的存储形态与数据面、全局 `DbOption`。
    pub(crate) fn process() -> Self {
        Self {
            db: &aios_core::SUL_DB,
            store_mode: crate::options::store_mode(),
            data_face: crate::options::data_face(),
            persist: crate::fast_model::model_db_adapter::PersistTarget::process(),
            db_option: aios_core::get_db_option(),
        }
    }
}

/// 本次任务写在写入标记上的 `(intent, S)`（ADR-072 §4.1）。
///
/// S 是**本任务的起点**，也就是崩溃后要退回去的那一版：
///
/// - `ApplyWindow`：入队时的水位，即闭区间左端 − 1（[`DataBatch::start_sesno`](crate::data_interface::batch_queue::DataBatch::start_sesno)
///   的定义就是「水位 + 1」）；
/// - `ModelOnly`：起点模型水位（`model_start_sesno`）；
/// - `Reinitialize`：0——整库重建没有「S 版本」可退，回退就是整库清空。
///
/// 排队期间文件还在长，冻结点重解出来的左端只会**不小于**这里算的 S。这个方向是安全的：
/// S 偏小让回退多删一点痕迹、重放照样补齐；S 偏大才会留下够不着的残留。
pub(crate) fn write_marker_window(
    job: &FrozenBatch,
) -> (crate::data_interface::write_state::WriteIntent, i32) {
    use crate::data_interface::batch_queue::BatchIntent;
    use crate::data_interface::write_state::WriteIntent;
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

