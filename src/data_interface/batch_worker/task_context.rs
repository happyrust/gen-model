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


use super::{WorkerLiveGuard, ensure_batch_worker, execute_frozen_batch, isolate_panic, run_one_batch};

/// 队列空转时的兜底唤醒间隔：Notify 丢失或外部直接改表时最多晚这一拍。
pub(crate) const IDLE_WAKE: Duration = Duration::from_secs(30);

/// 空闲轮 panic 连撞的停跑上限，也是模型刷盘每根的预算。
///
/// 数值沿用退役前 `model_update_pending::MAX_ATTEMPTS` 的 5：那条队列行的重试账随第二条
/// 异步账一起退了（ADR-072 D5），「已放弃」不再是一格状态。空闲轮守的是「同一句 panic
/// 别每 30 秒重演一次」。数据批次不走这份预算，见 [`DATA_BATCH_PARK_AFTER`]。
pub(crate) const MAX_ATTEMPTS: u32 = 5;

/// 数据批次失败后还允许自动重跑的次数。1 = 失败一次就停，不再等对账重扫自己再试。
///
/// 失败原因仍写入 `logs/batch-failures-*.jsonl`，`/health` 的 `batch_failures.parked` 为真。
/// 新会话（文件右端前进）或人工执行（POST /update/execute）清账后才会再跑。
pub(crate) const DATA_BATCH_PARK_AFTER: u32 = 1;

/// 这一相的数据批次连着失败几次才停自动重跑。
///
/// 必备数据库（Meta 相：SYST / DICT / COMM / MISC / GLB / GLOB）是 3 次：前两次失败后各自动重试一次，第 3 次还
/// 失败才停（ADR-110）——它们每次启动都必须入库，文件被占用、共享盘抖一下这类过一会儿就好的失败不该让站点
/// 停在「没起好」。其余照旧 [`DATA_BATCH_PARK_AFTER`] 次，失败一次就停。
pub(crate) fn data_batch_park_after(
    phase: crate::data_interface::initialization_phase::DataPhase,
) -> u32 {
    if phase == crate::data_interface::initialization_phase::DataPhase::Meta {
        crate::data_interface::essential_data::PARK_AFTER
    } else {
        DATA_BATCH_PARK_AFTER
    }
}
/// CATA 依赖进度在 `/tasks` 面板上的停滞提示阈值（`stall_deadline`）。只剩展示用途：
/// 提交前的必需依赖门与它的看门狗随 ADR-056 D8-A 一起退役（spec 035 T121），
/// 没有任何路径再按它超时。
pub(crate) const DEPENDENCY_STALL_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub(crate) struct ActiveDataTaskContext {
    pub(crate) task_id: String,
    pub(crate) dbnum: u32,
    pub(crate) start_sesno: i32,
    pub(crate) end_sesno: Arc<AtomicI64>,
    pub(crate) frozen_source_token: Arc<std::sync::Mutex<Option<String>>>,
}

tokio::task_local! {
    pub(crate) static ACTIVE_DATA_TASK: ActiveDataTaskContext;
}

/// CATA 依赖代码用的窄接口：一次调用代表真正完成了索引/闭包/解析/写入工作，
/// 面板上的 `stall_deadline` 随之重新起算。单纯定时日志不得调用本函数。
/// （提交前依赖门的 watch 看门狗已随 ADR-056 D8-A 退役，这里只剩登记表这一份账。）
pub(crate) fn note_dependency_progress(
    stage: &str,
    dbnum: Option<u32>,
    path: Option<String>,
    total: u64,
    parsed: u64,
    missing: u64,
) {
    let _ = ACTIVE_DATA_TASK.try_with(|context| {
        TaskRegistry::global().set_dependency_progress(
            &context.task_id,
            stage,
            dbnum,
            path,
            total,
            parsed,
            missing,
            DEPENDENCY_STALL_TIMEOUT.as_secs() as i64,
        );
        beat();
    });
}

/// 只更新“正在处理谁”，不发送 watch 事件、不重置停滞时钟。
pub(crate) fn note_dependency_location(
    stage: &str,
    dbnum: Option<u32>,
    path: Option<String>,
    total: u64,
) {
    let _ = ACTIVE_DATA_TASK.try_with(|context| {
        TaskRegistry::global().set_dependency_location(&context.task_id, stage, dbnum, path, total);
    });
}

/// 测试夹具：把一段 future 放进一个合成的数据任务作用域，让 [`active_data_window`] 有值
/// （对账基线快照 `GeometryBaseline` 按它分作用域）。生产路径只有 `run_one_batch` 会开这个作用域；
/// 这里不挂 `cfg(test)`，因为本文件的源码钉按第一个 `#[cfg(test)]` 切生产半边。
#[allow(dead_code)]
pub(crate) async fn with_active_data_window_for_test<T>(
    dbnum: u32,
    end_sesno: i32,
    future: impl std::future::Future<Output = T>,
) -> T {
    ACTIVE_DATA_TASK
        .scope(
            ActiveDataTaskContext {
                task_id: format!("test-{dbnum}-{end_sesno}"),
                dbnum,
                start_sesno: end_sesno,
                end_sesno: Arc::new(AtomicI64::new(end_sesno as i64)),
                frozen_source_token: Arc::new(std::sync::Mutex::new(None)),
            },
            future,
        )
        .await
}

/// 当前任务的 `(dbnum, 冻结右端)`。只剩一个来源——任务自己（publish 阶段那层
/// `MODEL_PUBLICATION_WINDOW` 随 ADR-072 D4 退了）；任务之外（`/model/ensure` 一根一调）是 `None`。
pub(crate) fn active_data_window() -> Option<(u32, i32)> {
    ACTIVE_DATA_TASK
        .try_with(|context| {
            (
                context.dbnum,
                context.end_sesno.load(Ordering::Relaxed) as i32,
            )
        })
        .ok()
}

/// 当前数据任务的任务号；任务之外是 `None`。入库进度的采样器按它把数抄进哪一行（`ingest_progress`）。
pub(crate) fn active_task_id() -> Option<String> {
    ACTIVE_DATA_TASK
        .try_with(|context| context.task_id.clone())
        .ok()
}

/// Exact source generation captured for the active task. Model
/// generation uses this instead of reopening the latest session independently.
pub(crate) fn active_frozen_source()
-> anyhow::Result<Option<crate::data_interface::frozen_source::FrozenSource>> {
    ACTIVE_DATA_TASK
        .try_with(|context| {
            let token = context
                .frozen_source_token
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            token
                .as_deref()
                .map(crate::data_interface::frozen_source::FrozenSource::from_commit_token_json)
                .transpose()
        })
        .unwrap_or(Ok(None))
}

pub(crate) fn set_active_task_stage(stage: &str) {
    let _ = ACTIVE_DATA_TASK.try_with(|context| {
        println!(
            "[增量] 执行中 task={} dbnum={} 会话区间={}..={} 阶段={} 时间={}",
            context.task_id,
            context.dbnum,
            context.start_sesno,
            context.end_sesno.load(Ordering::Relaxed),
            stage_label(stage),
            Local::now().format("%Y-%m-%d %H:%M:%S"),
        );
    });
    set_active_task_stage_quiet(stage);
}

/// 同 [`set_active_task_stage`]，但不印那一行——给自己已经印了一行更贴合本地
/// 上下文的调用方（`manual_update` 的「执行阶段: …」序列就是这样）。
///
/// 登记表那一格必须照样更新：`TaskRegistry::finish` 从不清 `current_stage`，于是
/// 它是 `/tasks` 上唯一说得出「死在哪一步」的字段，面板照着它画。只印不记，异机
/// 排查就只剩一张截图；而在批次上下文之外（预览、CLI）两者都是空转，所以
/// 调用方的 `println!` 不能挪进来——挪进来那些路径的阶段行就一起消失了。
pub(crate) fn set_active_task_stage_quiet(stage: &str) {
    let _ = ACTIVE_DATA_TASK.try_with(|context| {
        TaskRegistry::global().set_stage(&context.task_id, stage);
        beat();
    });
}

/// 持久层完成一个真实写回块后刷新任务进展。提交等待心跳不能调用这里；只有
/// SurrealDB 已返回成功的块才算进展，方便现场区分“慢但在走”和“卡在同一块”。
pub(crate) fn note_commit_progress(
    window: &str,
    kind: &str,
    completed: usize,
    total: usize,
    sql_bytes: usize,
    estimated_rows: u64,
) {
    let _ = ACTIVE_DATA_TASK.try_with(|context| {
        TaskRegistry::global().set_stage(&context.task_id, "commit");
        TaskRegistry::global().bump_events(&context.task_id);
        println!(
            "[增量] 写回进展 task={} dbnum={} 窗口={} 类型={} 完成={}/{} 字节={} 预计行={} 时间={}",
            context.task_id,
            context.dbnum,
            window,
            kind,
            completed,
            total,
            sql_bytes,
            estimated_rows,
            Local::now().format("%Y-%m-%d %H:%M:%S"),
        );
        beat();
    });
}

pub(crate) fn stage_label(stage: &str) -> &str {
    match stage {
        "data_parse" => "数据解析",
        "identity_check" => "复核文件身份",
        "wipe_reinit" => "整库清空重建",
        "initial_load" => "首次全量基线",
        "resolve_window" => "解析会话窗口",
        "collect_window" => "收集增量",
        "stage_apply" => "暂存应用",
        "dependency_index" => "依赖索引",
        "dependency_closure" => "依赖闭包",
        "dependency_write" => "依赖写入",
        "model_generate" => "模型生成",
        "finalize" => "提交准备",
        "commit" => "持久化提交",
        _ => stage,
    }
}

/// 数据提交与提交后收敛的全局串行段（ADR-011 2026-08-09 修订；ADR-056 改名，
/// 前身 `STAGED_COMMIT_SERIAL`）。
///
/// 派发门的空间收敛持这把锁，保证收敛检查不与任何正在收口的批次并发动树。
/// D10-A（spec 035）下数据批次一律独占车道，尾事务本身不必再拿它；若日后放开
/// 稳态 DESI 直写并发（D10-B），`apply_one` 的 `finalize_attempt` 与提交后空间
/// 收敛必须改在这把锁下一次一个。
pub(crate) static DATA_COMMIT_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 按库的「任务在飞」锁：`execute_frozen_batch` 从写入标记到收尾一直攥着它。
///
/// 生成锁只在单次发布调用里持有，任务两次发布之间（等 durable、算房间、收尾那一笔）是空的；整库模型
/// 清理（`fast_delete::wipe_dbnum_model_face`）再试这一把，拿不到就回 busy，不切进任务中间。按需删除
/// 不碰它，仍只按单次发布调用排队；升级清库只在任务自己的重建阶段里跑（锁在调用方手里），也不碰它。
pub(crate) static DBNUM_TASK_LOCKS: std::sync::OnceLock<dashmap::DashMap<u32, Arc<tokio::sync::Mutex<()>>>> =
    std::sync::OnceLock::new();

pub(crate) fn dbnum_task_lock(dbnum: u32) -> Arc<tokio::sync::Mutex<()>> {
    DBNUM_TASK_LOCKS
        .get_or_init(dashmap::DashMap::new)
        .entry(dbnum)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

pub(crate) async fn lock_dbnum_task(dbnum: u32) -> tokio::sync::OwnedMutexGuard<()> {
    dbnum_task_lock(dbnum).lock_owned().await
}

/// 拿不到就立刻返回，不等。整库模型清理用它：有任务在飞就 409，一行不删。
pub(crate) fn try_lock_dbnum_task(
    dbnum: u32,
) -> Result<tokio::sync::OwnedMutexGuard<()>, tokio::sync::TryLockError> {
    dbnum_task_lock(dbnum).try_lock_owned()
}

/// 配置的会话预算（`AIOS_INCREMENT_WINDOW_MAX_SESSIONS`，缺省 / 0 = 整段一次应用）。
///
/// 旧名 `AIOS_STAGING_WINDOW_MAX_SESSIONS` 随 kv-mem 暂存退役（ADR-056）改名；部署里
/// 还设着旧名时**沿用其值并响亮告警一次**——静默忽略一条已生效的配置就是把预算
/// 悄悄放回无限（原则 III）。别名在 P5 删除。
pub(crate) fn configured_window_session_budget() -> Option<usize> {
    let (budget, legacy_used) = window_session_budget_from(
        std::env::var("AIOS_INCREMENT_WINDOW_MAX_SESSIONS")
            .ok()
            .as_deref(),
        std::env::var("AIOS_STAGING_WINDOW_MAX_SESSIONS")
            .ok()
            .as_deref(),
    );
    if legacy_used {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            let message = "AIOS_STAGING_WINDOW_MAX_SESSIONS 已改名 AIOS_INCREMENT_WINDOW_MAX_SESSIONS（ADR-056）；本次沿用旧名的值，请更新部署配置";
            log::warn!("{message}");
            eprintln!("{message}");
        });
    }
    budget
}

/// 会话预算的纯函数半边：新名优先；只设了旧名时沿用旧名并报告 `legacy_used`。
/// 非正整数一律当作未设置（与改名前的口径相同）。
pub(crate) fn window_session_budget_from(
    current: Option<&str>,
    legacy: Option<&str>,
) -> (Option<usize>, bool) {
    fn parse(value: Option<&str>) -> Option<usize> {
        value
            .and_then(|value| value.trim().parse::<usize>().ok())
            .filter(|value| *value > 0)
    }
    if let Some(budget) = parse(current) {
        return (Some(budget), false);
    }
    let legacy = parse(legacy);
    (legacy, legacy.is_some())
}

/// 本批实际生效的会话预算（预算式定窗，`SesnoRangeResolver::budget_end`）。
///
/// 相位纪元的批次（`epoch_id > 0`）一律不截短：它们让位模型相位（窗口里只有
/// 解析数据、没有生成产物）；而 ADR-025 的 phase totals 按批次记账，截断批次算不算
/// 「这个 dbnum 的相位做完了」还没看清楚（拆窗方案 Q2）。在那之前不让定窗碰相位链路。
/// 触顶收窄那一档（`NARROWED_WINDOW_BUDGET`）随暂存资源状态机一起退役。
pub(crate) fn effective_window_session_budget(_dbnum: u32, epoch_id: u64) -> Option<usize> {
    if epoch_id > 0 {
        return None;
    }
    configured_window_session_budget()
}

/// worker 还在不在。
///
/// `ensure_batch_worker` 用 `OnceLock` 保证只启动一次——反过来说 worker 一旦因
/// panic 终结，本进程就再也不会有第二个消费者，所有批次永远停在 queued。而 tokio
/// 只把 panic 交给那个被丢弃的 JoinHandle，没有人 join 它；`/health` 又只读进程
/// 状态与 `AtomicBool` 暂停旗，于是子系统整个死掉、外面一路报 ok。
///
/// 旗子由 [`WorkerLiveGuard`] 在任务结束时放倒——`Drop` 在 panic 展开时同样会跑，
/// 所以正常返回与 panic 两条路都盖得住。
pub(crate) static WORKER_LIVE: AtomicBool = AtomicBool::new(false);
/// 最近一次推进的时刻（epoch 毫秒，0 = 从未推进过）。
///
/// 旗子还立着但心跳很旧，说明它卡在某个长批次上（大库一轮以分钟计，正常）；
/// 旗子倒了才是真死了。两个信号分开报，才分得清「慢」和「死」。
pub(crate) static WORKER_BEAT: AtomicI64 = AtomicI64::new(0);

/// 刚落库过 SYS meta → 本期执行范围可能已经变宽，空闲轮要重扫一次监控目录。
///
/// 范围由 MDB 定，而 MDB 与 CURD 就存在 SYS meta 库里。全新项目的第一轮只解析得出
/// SYS meta，有人往 MDB 里加一个库也是同样的形状——那些刚进范围的设计库自己没有
/// 文件变更事件，不重扫就得等下次重启才会被发现。
pub(crate) static SCOPE_DIRTY: AtomicBool = AtomicBool::new(false);

pub(crate) fn beat() {
    WORKER_BEAT.store(Local::now().timestamp_millis(), Ordering::Relaxed);
}
