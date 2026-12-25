use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::Duration;

use aios_core::options::DbOption;
use chrono::Local;
use surrealdb::{Surreal, engine::any::Any};

use crate::store_ops::task_registry::TaskRegistry;

/// 队列空转时的兜底唤醒间隔：Notify 丢失或外部直接改表时最多晚这一拍。
pub(crate) const IDLE_WAKE: Duration = Duration::from_secs(30);
/// CATA 依赖进度在 `/tasks` 面板上的停滞提示阈值（`stall_deadline`）。只剩展示用途：
/// 提交前的必需依赖门与它的看门狗随 ADR-056 D8-A 一起退役（spec 035 T121），
pub(crate) const DEPENDENCY_STALL_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone)]
pub(crate) struct ActiveDataTaskContext {
    task_id: String,
    dbnum: u32,
    start_sesno: i32,
    end_sesno: Arc<AtomicI64>,
    frozen_source_token: Arc<std::sync::Mutex<Option<String>>>,
    pub(crate) rebuild_request: Arc<std::sync::OnceLock<(String,i32)>>,
}

impl ActiveDataTaskContext {
    pub(crate) fn new(
        task_id: String,
        dbnum: u32,
        start_sesno: i32,
        end_sesno: i32,
        frozen_source_token: Option<String>,
    ) -> Self {
        Self {
            task_id,
            dbnum,
            start_sesno,
            end_sesno: Arc::new(AtomicI64::new(end_sesno as i64)),
            frozen_source_token: Arc::new(std::sync::Mutex::new(frozen_source_token)),
            rebuild_request: Default::default(),
        }
    }
}

pub(crate) fn rebuild_revision(end:&aios_increment::task_end::TaskEnd)->Option<String> {
    ACTIVE_DATA_TASK.try_with(|ctx|{
        let (revision,target)=ctx.rebuild_request.get()?;
        (ctx.dbnum==end.dbnum && end.model_stamps() && end.model_base_sesno==Some(0)
            && end.target_sesno>=*target && end.target_sesno==ctx.end_sesno.load(Ordering::Relaxed) as i32)
            .then(||revision.clone())
    }).ok().flatten()
}

pub(crate) fn update_active_frozen_source_token(token: Option<String>) {
    let _ = ACTIVE_DATA_TASK.try_with(|context| {
        *context
            .frozen_source_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = token;
    });
}

pub(crate) fn update_active_end_sesno(end_sesno: i32) {
    let _ = ACTIVE_DATA_TASK.try_with(|context| {
        context
            .end_sesno
            .store(end_sesno as i64, Ordering::Relaxed);
    });
}

tokio::task_local! {
    pub(crate) static ACTIVE_DATA_TASK: ActiveDataTaskContext;
}

/// The layers below reach the running task through two seams that `e3d_direct::primitives` owns:
/// the dependency code reports its progress, and the store layer asks for the commit token of the
/// source this task reads. A data task context exists only inside the scope `run_one_batch`
/// enters, so both are registered right before that scope.
pub(crate) fn register_task_seams() {
    crate::e3d_direct::primitives::register_dependency_progress_sink(
        crate::e3d_direct::primitives::DependencyProgressSink {
            progress: note_dependency_progress,
            location: note_dependency_location,
        },
    );
    crate::e3d_direct::primitives::register_active_source_token(active_source_token);
}

/// The commit token of the frozen source this task reads, when the task is for this library and
/// ends at this session.
fn active_source_token(dbnum: u32, end_sesno: i32) -> Option<String> {
    active_frozen_source()
        .ok()
        .flatten()
        .filter(|source| {
            source.dbnum() as u32 == dbnum && source.target_sesno() as i32 == end_sesno
        })
        .and_then(|source| source.commit_token_json().ok())
}

/// CATA 依赖代码用的窄接口：一次调用代表真正完成了索引/闭包/解析/写入工作，
/// 面板上的 `stall_deadline` 随之重新起算。单纯定时日志不得调用本函数。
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
-> anyhow::Result<Option<aios_e3d_record::frozen_source::FrozenSource>> {
    ACTIVE_DATA_TASK
        .try_with(|context| {
            let token = context
                .frozen_source_token
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            token
                .as_deref()
                .map(aios_e3d_record::frozen_source::FrozenSource::from_commit_token_json)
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
/// 调用方的 `println!` 不能挪进来——挪进来那些路径的阶段行就一起消失了。
pub(crate) fn set_active_task_stage_quiet(stage: &str) {
    let _ = ACTIVE_DATA_TASK.try_with(|context| {
        TaskRegistry::global().set_stage(&context.task_id, stage);
        beat();
    });
}

/// 持久层完成一个真实写回块后刷新任务进展。提交等待心跳不能调用这里；只有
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
/// 稳态 DESI 直写并发（D10-B），`apply_one` 的 `finalize_attempt` 与提交后空间
pub(crate) use crate::store_ops::commit_locks::{DATA_COMMIT_SERIAL, DBNUM_TASK_LOCKS, dbnum_task_lock, lock_dbnum_task, try_lock_dbnum_task};

/// 配置的会话预算（`AIOS_INCREMENT_WINDOW_MAX_SESSIONS`，缺省 / 0 = 整段一次应用）。
/// 旧名 `AIOS_STAGING_WINDOW_MAX_SESSIONS` 随 kv-mem 暂存退役（ADR-056）改名；部署里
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
/// 「这个 dbnum 的相位做完了」还没看清楚（拆窗方案 Q2）。在那之前不让定窗碰相位链路。
pub(crate) fn effective_window_session_budget(_dbnum: u32, epoch_id: u64) -> Option<usize> {
    if epoch_id > 0 {
        return None;
    }
    configured_window_session_budget()
}

/// worker 还在不在。
/// panic 终结，本进程就再也不会有第二个消费者，所有批次永远停在 queued。而 tokio
pub(crate) static WORKER_LIVE: AtomicBool = AtomicBool::new(false);
/// 最近一次推进的时刻（epoch 毫秒，0 = 从未推进过）。
pub(crate) static WORKER_BEAT: AtomicI64 = AtomicI64::new(0);

/// 刚落库过 SYS meta → 本期执行范围可能已经变宽，空闲轮要重扫一次监控目录。
/// 范围由 MDB 定，而 MDB 与 CURD 就存在 SYS meta 库里。全新项目的第一轮只解析得出
pub(crate) static SCOPE_DIRTY: AtomicBool = AtomicBool::new(false);

pub(crate) fn beat() {
    WORKER_BEAT.store(Local::now().timestamp_millis(), Ordering::Relaxed);
}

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

/// 一次数据任务读写库所用的环境：库句柄、存储形态与数据面形态、模型落库目标、配置。
/// 任务从入口起只读这一份，不再自己去取全局 `SUL_DB`、`options::store_mode()` / `data_face()` 与全局
/// `DbOption`。生产走 [`TaskEnv::process`]。
#[derive(Clone, Copy)]
pub(crate) struct TaskEnv<'a> {
    pub(crate) db: &'a Surreal<Any>,
    /// Only populated for admitted DESI tasks. The planner records its unabridged
    /// work list here before execution can drop failed, deleted or deferred units.
    pub(crate) verification_scope: Option<&'a std::sync::Mutex<crate::increment_verification::Scope>>,
    pub(crate) store_mode: crate::options::StoreMode,
    pub(crate) data_face: crate::options::DataFace,
    pub(crate) persist: crate::model::db_adapter::PersistTarget<'a>,
    pub(crate) db_option: &'static DbOption,
}

impl TaskEnv<'static> {
    /// 本进程配置的那一份：全局 `SUL_DB`、本进程的存储形态与数据面、全局 `DbOption`。
    pub(crate) fn process() -> Self {
        Self {
            db: &aios_core::SUL_DB,
            verification_scope: None,
            store_mode: crate::options::store_mode(),
            data_face: crate::options::data_face(),
            persist: crate::model::db_adapter::PersistTarget::process(),
            db_option: aios_core::get_db_option(),
        }
    }
}

/// ADR-076 增量路计划 D2：任务等本批根刷盘的预算。
pub(crate) const DURABLE_FLUSH_BUDGET: crate::model::write_behind::FlushBudget =
    crate::model::write_behind::FlushBudget {
        max_attempts_per_root: aios_increment::failure::MAX_ATTEMPTS,
        deadline: Duration::from_secs(10 * 60),
    };
