//! 进程引导与运行时启动编排（阶段 1 准备资源与端口前置状态，阶段 2 运行主循环）。
//! 上层二进制（如 `aios-server`）单向顺序调用 `prepare_process_bootstrap`、
//! `prepare_host_runtime` 与 `PreparedRuntime::run`，不再通过反向回调 trait 倒置控制流。

use crate::data_interface::tidb_manager::AiosDBManager;
use crate::fast_model::cal_model::{update_cal_bran_component, update_cal_equip};
use crate::versioned_db::database::retire_dbnum_event;
use aios_core::SUL_DB;
use aios_core::aios_db_mgr::aios_mgr::AiosDBMgr;
use aios_core::material::save_all_material_data;
use aios_core::options::DbOption;
use anyhow::anyhow;
use chrono::{Datelike, Local, Timelike};
use log::LevelFilter;
use simplelog::{ColorChoice, CombinedLogger, Config, TermLogger, TerminalMode, WriteLogger};
use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use crate::options::{DbOptionExt, get_db_option_ext};

/// 进程前置引导状态，携带已解析配置与增量宿主实例。
pub struct ProcessBootstrap {
    pub db_option: DbOption,
    pub increment: Arc<crate::data_interface::increment_host::IncrementHost>,
    pub startup_started: Instant,
}

/// 已经准备到 HTTP 绑定前边界的宿主运行时，分为直读与摄入两条路径。
pub enum PreparedRuntime {
    ReadThrough(PreparedReadThrough),
    Ingest(PreparedIngest),
}

pub struct PreparedReadThrough {
    db_option: DbOption,
    increment: Arc<crate::data_interface::increment_host::IncrementHost>,
    manager: Arc<AiosDBManager>,
    rooms_required: bool,
    startup_started: Instant,
}

pub struct PreparedIngest {
    db_option: Arc<DbOption>,
    increment: Arc<crate::data_interface::increment_host::IncrementHost>,
    mgr: Arc<AiosDBManager>,
    rooms_required: bool,
    startup_started: Instant,
}

impl PreparedRuntime {
    /// 返回已构造完成的 `AiosDBManager` 句柄，供上层 HTTP 服务挂载。
    pub fn manager(&self) -> Arc<AiosDBManager> {
        match self {
            Self::ReadThrough(rt) => Arc::clone(&rt.manager),
            Self::Ingest(rt) => Arc::clone(&rt.mgr),
        }
    }

    /// 执行余下运行期循环并在传入 Web 任务时接管其生命周期。
    pub async fn run(
        self,
        http_banner_line: Option<String>,
        web_task: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
    ) -> anyhow::Result<()> {
        match self {
            Self::ReadThrough(rt) => run_read_through_runtime(rt, web_task).await,
            Self::Ingest(rt) => run_ingest_runtime(rt, http_banner_line, web_task).await,
        }
    }
}

struct ProcessInstanceLock {
    /// Keeping this handle alive keeps the lock alive: a deny-share open on
    /// Windows, the kernel's `flock` on Unix. Both evaporate with the process
    /// — `SIGKILL` included — so a stale lock never needs manual cleanup.
    _file: File,
    path: PathBuf,
    project: String,
}

static PROCESS_INSTANCE_LOCK: OnceLock<Result<ProcessInstanceLock, String>> = OnceLock::new();

#[cfg(windows)]
fn open_process_instance_lock(path: &std::path::Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        // No other process may open the same project lock while this handle
        // lives. Windows releases it even after an ungraceful process exit.
        .share_mode(0)
        .open(path)
}

/// 重启交接窗口内重试拿锁（`/api/v1/setup/restart`，计划 2026-09-09 向导 §5）：
/// 父进程 spawn 完子进程还有零点几秒才退出，deny-share 句柄随退出才释放；子进程
fn open_lock_within_handoff_window(
    path: &std::path::Path,
    deadline: Option<std::time::Instant>,
) -> std::io::Result<File> {
    loop {
        match open_process_instance_lock(path) {
            Ok(file) => return Ok(file),
            Err(error) => {
                if let Some(deadline) = deadline
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    continue;
                }
                return Err(error);
            }
        }
    }
}

/// The Unix branch's whole body, compiled on every platform on purpose: the
/// `File::try_lock` is `flock(LOCK_EX | LOCK_NB)` on Unix and `LockFileEx` on Windows.
#[cfg_attr(windows, allow(dead_code))]
fn open_advisory_process_instance_lock(path: &std::path::Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(path)?;
    file.try_lock().map_err(|error| match error {
        std::fs::TryLockError::WouldBlock => {
            let mut owner = String::new();
            let _ = std::io::Read::read_to_string(&mut (&file), &mut owner);
            std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                format!("锁被占用：{}", owner.trim().replace('\n', "，")),
            )
        }
        std::fs::TryLockError::Error(error) => error,
    })?;
    Ok(file)
}

#[cfg(not(windows))]
fn open_process_instance_lock(path: &std::path::Path) -> std::io::Result<File> {
    open_advisory_process_instance_lock(path)
}

const INSTANCE_LOCK_FILE_NAME: &str = ".gen-model.instance.lock";

fn process_instance_lock_path() -> Option<PathBuf> {
    std::env::current_dir()
        .ok()
        .map(|run_dir| run_dir.join(INSTANCE_LOCK_FILE_NAME))
}

static NO_INSTANCE_LOCK_NOTICE: std::sync::Once = std::sync::Once::new();
static STORE_MODE_NOTICES_PRINTED: std::sync::Once = std::sync::Once::new();

fn print_store_mode_notices_once() {
    STORE_MODE_NOTICES_PRINTED.call_once(|| {
        for notice in crate::options::store_mode_notices() {
            eprintln!("*** {notice} ***");
        }
        let _ = crate::options::model_history_settings();
        if let Some(notice) = crate::options::meshes_dir_notice() {
            eprintln!("*** {notice} ***");
        }
        if let Some(notice) = crate::options::retired_spatial_compute_notice() {
            eprintln!("*** {notice} ***");
        }
    });
}

fn instance_lock_skip_reason(store_mode: crate::options::StoreMode) -> Option<&'static str> {
    matches!(store_mode, crate::options::StoreMode::Mem).then_some(
        "介质 mem（AIOS_STORE_MODE），持久层在进程内，两个实例不共享库（meshes_path 仍是共享的，先让它分家）",
    )
}

/// pub：Python 调试绑定（python/aios-py）的 `full_init` 与 `run_app`/`run_cli`
/// 共用同一把单实例锁——mutating 管线不允许有第二个进程并发驱动。
pub fn acquire_process_instance_lock(db_option: &DbOption) -> anyhow::Result<()> {
    acquire_process_file_lock(db_option, None)?;
    acquire_database_writer_lock(db_option).map_err(|error| anyhow::anyhow!("{error}"))
}

fn acquire_process_file_lock(
    db_option: &DbOption,
    handoff_deadline: Option<std::time::Instant>,
) -> anyhow::Result<()> {
    if let Some(reason) = instance_lock_skip_reason(crate::options::store_mode()) {
        NO_INSTANCE_LOCK_NOTICE.call_once(|| println!("*** 不拿单实例锁：{reason}"));
        return Ok(());
    }
    let project = db_option.project_name.clone();
    let held = PROCESS_INSTANCE_LOCK.get_or_init(|| {
        let path = process_instance_lock_path()
            .ok_or_else(|| "未解析到运行目录（CWD），单实例锁无处可放".to_string())?;
        let mut file = open_lock_within_handoff_window(&path, handoff_deadline).map_err(|error| {
            format!(
                "这个运行目录已有 gen-model 实例，或单实例锁不可访问（{}）: {error}",
                path.display()
            )
        })?;
        file.set_len(0)
            .map_err(|error| format!("清空单实例锁 {} 失败: {error}", path.display()))?;
        let owner = format!(
            "project={project}\npid={}\nstarted_at={}\n",
            std::process::id(),
            Local::now().to_rfc3339()
        );
        std::io::Write::write_all(&mut file, owner.as_bytes())
            .map_err(|error| format!("写单实例锁 {} 失败: {error}", path.display()))?;
        Ok(ProcessInstanceLock {
            _file: file,
            path,
            project: project.clone(),
        })
    });

    match held {
        Ok(lock) if lock.project == project => Ok(()),
        Ok(lock) => anyhow::bail!(
            "本进程已持有项目 {} 的单实例锁 {}，不能再启动项目 {project}",
            lock.project,
            lock.path.display()
        ),
        Err(error) => anyhow::bail!("{error}"),
    }
}

static DATABASE_WRITER_LOCK: OnceLock<
    Result<Option<crate::data_interface::database_writer_lock::DatabaseWriterLock>, String>,
> = OnceLock::new();

fn acquire_database_writer_lock(db_option: &DbOption) -> Result<(), String> {
    acquire_database_writer_lock_with_handoff(db_option, None)
}

fn acquire_database_writer_lock_with_handoff(
    db_option: &DbOption,
    deadline: Option<std::time::Instant>,
) -> Result<(), String> {
    use crate::data_interface::database_writer_lock::{self as writer_lock, WriterLockError};

    let wanted =
        writer_lock::WriterIdentity::from_db_option(db_option, crate::options::store_mode());
    let held = DATABASE_WRITER_LOCK.get_or_init(|| {
        let holder = format!("gen-model project={}", db_option.project_name);
        loop {
            match writer_lock::acquire_for(db_option, crate::options::store_mode(), &holder) {
                Ok(lock) => return Ok(lock),
                Err(error @ WriterLockError::HeldByOther { .. }) => {
                    if let Some(deadline) = deadline
                        && std::time::Instant::now() < deadline
                    {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        continue;
                    }
                    return Err(error.to_string());
                }
                Err(error) => return Err(error.to_string()),
            }
        }
    });
    match (held, wanted) {
        (Ok(None), None) => Ok(()),
        (Ok(Some(lock)), Some(wanted)) if lock.identity() == &wanted => Ok(()),
        (Ok(Some(lock)), wanted) => Err(format!(
            "本进程已持有数据库 {} {}/{} 的写者锁 {}，不能再以另一份配置（{:?}）写库",
            lock.identity().endpoint,
            lock.identity().namespace,
            lock.identity().database,
            lock.path().display(),
            wanted
        )),
        (Ok(None), Some(wanted)) => Err(format!(
            "本进程以介质 mem（AIOS_STORE_MODE）起过、没有写者锁，不能再以 {} {}/{} 写库",
            wanted.endpoint, wanted.namespace, wanted.database
        )),
        (Err(error), _) => Err(error.clone()),
    }
}

fn acquire_process_instance_lock_with_handoff(
    db_option: &DbOption,
    handoff_deadline: Option<std::time::Instant>,
) -> anyhow::Result<()> {
    acquire_process_file_lock(db_option, handoff_deadline)?;
    acquire_database_writer_lock_with_handoff(db_option, handoff_deadline)
        .map_err(|error| anyhow::anyhow!("{error}"))
}

#[cfg(test)]
mod process_instance_lock_tests {
    use super::{
        INSTANCE_LOCK_FILE_NAME, instance_lock_skip_reason, open_advisory_process_instance_lock,
        open_process_instance_lock, process_instance_lock_path,
    };

    /// 单实例锁与机器级写者锁同一处拿（2026-09-10 数据窗口计划 §2）：凡经 `acquire_process_instance_lock`
    #[test]
    fn the_instance_lock_entry_also_takes_the_database_writer_lock() {
        let source = include_str!("bootstrap.rs");
        let body = source
            .split_once("pub fn acquire_process_instance_lock(")
            .expect("acquire_process_instance_lock")
            .1
            .split_once("\nstatic DATABASE_WRITER_LOCK")
            .expect("写者锁静态紧跟其后")
            .0;
        assert!(
            body.contains("acquire_database_writer_lock(db_option)"),
            "单实例锁入口必须顺手拿机器级写者锁：{body}"
        );
        assert!(!body.contains("println!(\"*** 不拿写者锁"));
    }

    #[test]
    fn the_lock_file_sits_in_the_run_directory_not_the_project_tree() {
        let run_dir = std::env::current_dir().expect("运行目录总该拿得到");
        let path = process_instance_lock_path().expect("运行目录能解析出锁路径");

        assert_eq!(
            path.parent(),
            Some(run_dir.as_path()),
            "锁必须就在运行目录下，不能跟着 project_path 走"
        );
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some(INSTANCE_LOCK_FILE_NAME)
        );
    }

    #[test]
    fn only_the_embedded_store_needs_no_single_instance_lock() {
        use crate::options::StoreMode;
        assert!(
            instance_lock_skip_reason(StoreMode::RocksDb).is_none(),
            "持久层在进程外时锁仍有保护对象，不许跳过"
        );
        let reason = instance_lock_skip_reason(StoreMode::Mem).expect("不拿锁必须说出为什么");
        assert!(
            reason.contains("mem"),
            "理由要点名是哪一档放开的，否则日志里只是一句没有出处的「不拿锁」：{reason}"
        );
    }

    #[test]
    fn the_project_lock_rejects_a_second_opener_until_the_handle_drops() {
        let path = std::env::temp_dir().join(format!(
            "gen-model-lock-test-{}-{}.lock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let first = open_process_instance_lock(&path).expect("first lock open");
        assert!(
            open_process_instance_lock(&path).is_err(),
            "第二个打开者必须被拒（Windows deny-share / Unix flock）"
        );
        drop(first);
        let reopened = open_process_instance_lock(&path).expect("lock releases with handle");
        drop(reopened);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn the_advisory_lock_used_on_unix_holds_refuses_and_releases() {
        let path = std::env::temp_dir().join(format!(
            "gen-model-advisory-lock-test-{}-{}.lock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let first = open_advisory_process_instance_lock(&path).expect("first advisory lock");
        let refused = open_advisory_process_instance_lock(&path)
            .expect_err("advisory lock must reject a second opener");
        assert!(
            refused.to_string().contains("锁被占用"),
            "拒绝信息要说明是锁冲突，而不是一个裸 IO 错误：{refused}"
        );
        drop(first);
        let reopened =
            open_advisory_process_instance_lock(&path).expect("advisory lock releases with handle");
        drop(reopened);
        let _ = std::fs::remove_file(path);
    }
}

async fn initialize_resident_rooms_at_startup(
    db_option: &DbOption,
    increment: &crate::data_interface::increment_host::IncrementHost,
) {
    use crate::fast_model::room_resident;
    use crate::fast_model::room_topology::RoomHierarchy;

    let Some(hierarchy) = RoomHierarchy::configured() else {
        println!("[房间初始化] 房间子系统需要 project_hd 或 project_hh 特性：跳过");
        return;
    };
    let name_matcher = crate::fast_model::room_model::RoomNameMatcher::configured();
    println!(
        "正在初始化房间（常驻房间模型 · {}）：MDB 全部设计库...",
        crate::options::data_face().as_str(),
    );
    let room_key_words = crate::options::effective_room_key_words(db_option);
    let mesh_dir = crate::options::meshes_dir_for(db_option);
    let result = room_resident::initialize_at_startup(
        crate::options::data_face(),
        hierarchy,
        &room_key_words,
        |name| name_matcher.is_match(name),
        &mesh_dir,
    )
    .await;
    match &result {
        Ok(outcome) => println!("{}", outcome.summary()),
        Err(error) => eprintln!(
            "[房间初始化] 建不起来（不动归属边；之后的任务开工冻不出房间计算器，逐根按「房间算不出来」记失败）: {error:#}"
        ),
    }
    room_resident::record_startup_init(result.as_ref()).await;
    if let Ok(outcome) = &result {
        crate::fast_model::room_anchor_sync::sync_room_anchors_best_effort(&outcome.model).await;
        crate::data_interface::room_recompute::check_and_init_rooms_at_startup(outcome, increment)
            .await;
    }
}

/// 启动房间常驻模型准备与初始化门收口（Ingest 与 ReadThrough 共用）。
async fn prepare_and_settle_startup_rooms(
    db_option: &DbOption,
    increment: &Arc<crate::data_interface::increment_host::IncrementHost>,
    rooms_required: bool,
) -> bool {
    prepare_room_resident_at_startup(db_option, increment).await;
    if !rooms_required {
        return true;
    }
    match crate::fast_model::room_resident::current_for_calculation() {
        Ok(_) => {
            increment.settle_startup_rooms();
            true
        }
        Err(error) => {
            let reason = crate::fast_model::room_resident::last_failure()
                .map(|failure| failure.reason)
                .unwrap_or_else(|| error.to_string());
            increment.fail_startup_rooms("blocked", reason);
            false
        }
    }
}

/// Shared room-capability preparation for ingest and read-through.
async fn prepare_room_resident_at_startup(
    db_option: &DbOption,
    increment: &Arc<crate::data_interface::increment_host::IncrementHost>,
) {
    use crate::fast_model::room_resident;

    if crate::fast_model::room_topology::RoomHierarchy::configured().is_none() {
        room_resident::mark_unsupported("project_hd/project_hh feature is absent");
        return;
    }

    crate::fast_model::room_reinit::restore_at_startup().await;

    room_resident::mark_loading("spatial-tree");
    println!("正在装载空间树（指纹一致直接复用，失配则重建）...");
    let step_started = Instant::now();
    match crate::fast_model::aabb_tree::load_project_tree_verified().await {
        Ok(_) => println!(
            "空间树装载完成，耗时 {}",
            fmt_elapsed(step_started.elapsed())
        ),
        Err(error) => eprintln!("空间树启动加载失败（{error:#}），房间 resident 保持 blocked"),
    }
    let wake_host = Arc::clone(increment);
    crate::fast_model::spatial_state::spawn_spatial_revalidator(Arc::new(move || wake_host.wake()));

    if !crate::options::room_membership() {
        room_resident::mark_disabled(crate::options::room_membership_off_reason());
        return;
    }

    room_resident::mark_loading("source-snapshot");
    let step_started = Instant::now();
    initialize_resident_rooms_at_startup(db_option, increment).await;
    let rss = crate::data_interface::model_concurrency::process_rss_bytes()
        .map(|bytes| format!("，RSS {:.0} MB", bytes as f64 / (1024.0 * 1024.0)))
        .unwrap_or_default();
    println!(
        "房间初始化结束，耗时 {}{rss}",
        fmt_elapsed(step_started.elapsed())
    );
}

/// 一次性注册子 crate（MBD / 规则校验 / RVM 比对）所需的宿主配置与服务适配器。
pub fn init_host_bridges() {
    crate::mbd::ensure_host_configs();
    crate::fast_model::rule_check::ensure_host_registered();
    crate::rvm_check::ensure_host_registered();
    crate::data_interface::dbnum_state::register_in_flight_probe(|dbnum| {
        crate::data_interface::task_registry::TaskRegistry::global()
            .has_running_data_batch_for(dbnum)
    });
}

static PROCESS_STARTED: OnceLock<Instant> = OnceLock::new();

fn mark_process_start() -> Instant {
    *PROCESS_STARTED.get_or_init(Instant::now)
}

/// 启动步骤打点：记录初始化阶段开始时刻。
pub fn startup_step_begin(stage: &str, what: &str) -> Instant {
    let line = format!("[startup] stage={stage} event=begin {what}");
    println!("{line}");
    log::info!("{line}");
    Instant::now()
}

/// 启动步骤打点：记录初始化阶段结束耗时。
pub fn startup_step_done(stage: &str, started: Instant, detail: &str) {
    let line = format!(
        "[startup] stage={stage} event=done elapsed_ms={}{}",
        started.elapsed().as_millis(),
        if detail.is_empty() {
            String::new()
        } else {
            format!(" {detail}")
        }
    );
    println!("{line}");
    log::info!("{line}");
}

/// 启动步骤打点：记录本次跳过的条件初始化阶段。
pub fn startup_step_skip(stage: &str, reason: &str) {
    let line = format!("[startup] stage={stage} event=skip {reason}");
    println!("{line}");
    log::info!("{line}");
}

fn install_dblog_logger(db_option: &DbOption) {
    if !db_option.enable_log {
        return;
    }
    let now = Local::now();
    let filename = format!(
        "{}-{}-{}-{}-{}-{}_dblog.txt",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );

    let file = File::create(&filename).unwrap();

    if CombinedLogger::init(vec![
        TermLogger::new(
            LevelFilter::Warn,
            Config::default(),
            TerminalMode::Mixed,
            ColorChoice::Auto,
        ),
        WriteLogger::new(LevelFilter::Info, Config::default(), file),
    ])
    .is_ok()
    {
        println!("dblog 日志已开：{filename}");
    }
}

/// 启动步骤耗时的人类可读渲染："0.42s" / "3m07.3s" / "1h23m45s"。
pub(crate) fn fmt_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.2}s")
    } else if secs < 3600.0 {
        format!("{}m{:04.1}s", (secs / 60.0) as u64, secs % 60.0)
    } else {
        format!(
            "{}h{}m{:.0}s",
            (secs / 3600.0) as u64,
            ((secs % 3600.0) / 60.0) as u64,
            secs % 60.0
        )
    }
}

async fn retire_publish_run_tables() {
    if !crate::options::store_mode().is_durable() {
        return;
    }
    const RETIRED: [&str; 17] = [
        "model_publish_run",
        "model_publish_fragment",
        "model_publish_ack",
        "model_publish_database",
        "model_publish_error",
        "model_publish_superseded",
        "model_update_pending",
        "incr_side_effect_pending",
        "published_file_input",
        "increment_update_attempt",
        "room_published_inst",
        "room_published_topology",
        "room_topology_source",
        "gen_root",
        "root_dependency",
        "dbnum_info_table",
        "dbnum_stats_state",
    ];
    const RETIRED_FUNCTIONS: [&str; 12] = [
        "gen_root_mdu_types",
        "gen_root_container_types",
        "gen_root_pointish_types",
        "gen_root_cover",
        "sync_gen_roots",
        "sync_root_covers",
        "gen_root_of",
        "gen_root_done_status",
        "gen_root_terminal_status",
        "gen_roots_todo",
        "gen_root_report",
        "gen_root_progress",
    ];
    let sql = RETIRED
        .iter()
        .map(|table| format!("REMOVE TABLE IF EXISTS {table};"))
        .chain(
            RETIRED_FUNCTIONS
                .iter()
                .map(|function| format!("REMOVE FUNCTION IF EXISTS fn::{function};")),
        )
        .collect::<Vec<_>>()
        .join(" ");
    match SUL_DB
        .query(sql)
        .await
        .and_then(|response| response.check())
    {
        Ok(_) => println!(
            "发布阶段、第二条异步账与逐根凭证的 {} 张退役表（及 {} 个退役函数）已确认不存在（一次性迁移，幂等）",
            RETIRED.len(),
            RETIRED_FUNCTIONS.len()
        ),
        Err(error) => eprintln!("清理发布阶段遗留表失败（下次启动重试）: {error:#}"),
    }
}

fn startup_route_directory(
    db_option: &DbOption,
) -> anyhow::Result<Arc<crate::data_interface::mdb_route_directory::MdbRouteDirectory>> {
    let membership =
        crate::data_interface::mdb_membership::get(&db_option.project_name, &db_option.mdb_name)
            .map(Ok)
            .unwrap_or_else(|| {
                crate::data_interface::mdb_membership::resolve(
                    db_option,
                    &db_option.project_name,
                    &db_option.mdb_name,
                )
                .map(Arc::new)
            })?;
    let schema = crate::data_interface::direct_store::DirectSchema::open_from_env()?;
    let directory = Arc::new(
        crate::data_interface::mdb_route_directory::MdbRouteDirectory::from_membership(
            &membership,
            schema.template_dir(),
        ),
    );
    crate::data_interface::mdb_route_directory::register_active(directory.clone());
    Ok(directory)
}

fn print_route_directory_banner(
    directory: &crate::data_interface::mdb_route_directory::MdbRouteDirectory,
    step_started: Instant,
) {
    let stats = directory.stats();
    println!(
        "MDB {} / {}：dbnum 路由目录 {} 条路由（元素库 {}，声明了没文件 {}，构造期问题 {}），\
         零元素 I/O，本步耗时 {}；e3d-io 读计数：{}",
        directory.mdb(),
        directory.project(),
        stats.routes,
        stats.element_routes,
        stats.declared_without_file,
        stats.problems,
        fmt_elapsed(step_started.elapsed()),
        e3d_io::read_stats::snapshot().summary()
    );
    for problem in directory.problems() {
        eprintln!("*** MDB 路由目录：{problem} ***");
    }
    let missing = directory.declared_without_file_by_project();
    if !missing.is_empty() {
        let total: usize = missing.values().map(Vec::len).sum();
        let groups = missing
            .iter()
            .map(|(code, dbnums)| {
                format!(
                    "{}({}: {})",
                    code.as_deref().unwrap_or("本项目"),
                    dbnums.len(),
                    crate::data_interface::mdb_closure::summarize_dbnums(dbnums)
                )
            })
            .collect::<Vec<_>>()
            .join(" / ");
        eprintln!(
            "*** MDB 路由目录：MDB {} 声明的 {total} 个库没有文件，按项目归并：{groups} ***",
            directory.mdb()
        );
        if let Some(closure) = crate::data_interface::mdb_closure::latest() {
            for unresolved in &closure.unresolved {
                eprintln!(
                    "*** MDB 路由目录：项目 {} 未定位——{}；把装着 {}000 的目录（本地或 \\\\服务器\\共享）加进 project_search_paths ***",
                    unresolved.code,
                    unresolved.reason,
                    unresolved.code.to_ascii_lowercase()
                );
            }
            eprintln!(
                "*** MDB 路由目录：搜索根：{} ***",
                closure
                    .roots
                    .iter()
                    .map(|root| {
                        if root.reachable {
                            root.path.display().to_string()
                        } else {
                            format!("{}（不可达）", root.path.display())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("；")
            );
        }
    }
    for error in directory.verify_all_headers() {
        eprintln!("*** MDB 路由目录：{error} ***");
    }
}

/// 阶段 1 前置引导：注册宿主桥接、解析配置、创建增量宿主并获取进程单实例锁与写者锁。
pub fn prepare_process_bootstrap(
    option: Option<DbOptionExt>,
    overrides: crate::data_interface::increment_host::IncrementCliOverrides,
    handoff_deadline: Option<std::time::Instant>,
) -> anyhow::Result<ProcessBootstrap> {
    init_host_bridges();
    let startup_started = mark_process_start();
    let stage = startup_step_begin("config", "装载 DbOption.toml 与环境变量覆盖、裁决资产根");
    let db_option: DbOption = option
        .map(|o| crate::options::apply_asset_root(o.inner))
        .unwrap_or_else(|| get_db_option_ext().inner);
    startup_step_done(
        "config",
        stage,
        &format!(
            "project={} mdb={} face={}",
            db_option.project_name,
            db_option.mdb_name,
            crate::options::data_face().as_str()
        ),
    );
    let increment = Arc::new(
        crate::data_interface::increment_host::IncrementHost::from_runtime(
            &overrides,
            crate::sul_db_link::LinkHandle::process(),
            crate::data_interface::task_registry::TaskRegistry::global(),
        ),
    );
    print_store_mode_notices_once();
    let stage = startup_step_begin(
        "instance-lock",
        "单实例锁与机器级写者锁（deny-share/flock）",
    );
    acquire_process_instance_lock_with_handoff(&db_option, handoff_deadline)?;
    startup_step_done("instance-lock", stage, "");
    Ok(ProcessBootstrap {
        db_option,
        increment,
        startup_started,
    })
}

/// 阶段 2 运行时准备：依据 `data_face` 连接存储、自愈并构造 `AiosDBManager`，停在 HTTP 绑定前。
pub async fn prepare_host_runtime(base: ProcessBootstrap) -> anyhow::Result<PreparedRuntime> {
    if crate::options::data_face().is_read_through() {
        return Ok(PreparedRuntime::ReadThrough(
            prepare_read_through_runtime(base).await?,
        ));
    }
    let stage = startup_step_begin(
        "store-connect",
        "连接持久层（配置端点的 SurrealDB；本进程只连不拉起）",
    );
    ensure_store_connected(&base.db_option).await?;
    startup_step_done("store-connect", stage, "");

    let stage = startup_step_begin(
        "data-face-claim",
        "数据面签名校验/认领（同一持久库不许多面孔）",
    );
    crate::data_interface::data_face_signature::validate_or_claim(
        &base.db_option.project_name,
        &base.db_option.surreal_ns,
    )
    .await?;
    startup_step_done("data-face-claim", stage, "");

    let stage = startup_step_begin(
        "spatial-tree",
        "装载空间树（指纹一致复用，失配/缺失重建；失败降级空树不拦启动）",
    );
    if let Err(error) = crate::fast_model::aabb_tree::load_project_tree_verified().await {
        eprintln!("空间树启动加载失败（{error:#}），以空树启动，等待后台复检重建");
    }
    let wake_host = Arc::clone(&base.increment);
    crate::fast_model::spatial_state::spawn_spatial_revalidator(Arc::new(move || wake_host.wake()));
    startup_step_done("spatial-tree", stage, "");

    Ok(PreparedRuntime::Ingest(
        prepare_ingest_runtime(base).await?,
    ))
}

async fn prepare_ingest_runtime(base: ProcessBootstrap) -> anyhow::Result<PreparedIngest> {
    let ProcessBootstrap {
        db_option,
        increment,
        ..
    } = base;
    let startup_started = mark_process_start();
    let stage = startup_step_begin("instance-lock", "单实例锁与机器级写者锁（重复点名幂等）");
    acquire_process_instance_lock(&db_option)?;
    startup_step_done("instance-lock", stage, "");
    let stage = startup_step_begin(
        "option-checks",
        "退役键点名、几何并发闸额度、调度延迟采样、监听范围出声",
    );
    if let Some(notice) = crate::options::retired_net_window_notice() {
        eprintln!("{notice}");
    }
    if let Some(notice) = crate::options::retired_unread_attribute_tier_notice() {
        eprintln!("{notice}");
    }
    if let Some(notice) = crate::options::retired_scope_cache_notice() {
        eprintln!("{notice}");
    }
    let geometry_workers =
        crate::fast_model::concurrency::validate_geometry_concurrency_config()
            .map_err(|error| anyhow::anyhow!("几何并发闸配置非法，拒绝启动：{error}"))?;
    println!("几何并发闸额度 = {geometry_workers}（geometry_workers 未配置时取物理核数）");
    crate::runtime_lag::spawn_sampler();
    if let Some(notice) = increment.watch_mode_notice() {
        eprintln!("*** {notice} ***");
    }
    if let Some(notice) = crate::data_interface::model_type_scope::mode_notice() {
        eprintln!("*** {notice} ***");
    }
    startup_step_done(
        "option-checks",
        stage,
        &format!("geometry_workers={geometry_workers}"),
    );

    if db_option.enable_log {
        let stage = startup_step_begin(
            "log-init",
            "初始化 CombinedLogger（终端 Warn + dblog.txt Info）",
        );
        install_dblog_logger(&db_option);
        startup_step_done("log-init", stage, "");
    }

    let preload_started = Instant::now();
    let stage = startup_step_begin(
        "surql-schema",
        "统一初始化 SurrealDB 函数集、架构版本号与变更日志并核验",
    );
    let schema_report =
        aios_core::function::init_surreal_schema(&aios_core::function::SchemaInitOptions::default())
            .await?;
    startup_step_done("surql-schema", stage, &schema_report.summary());
    let stage = startup_step_begin("surql-selfcheck", "surreal 函数自检");
    crate::data_interface::increment_pipeline::selfcheck_surreal_functions().await?;
    startup_step_done("surql-selfcheck", stage, "");
    let stage = startup_step_begin("increment-state", "检查增量状态表（dbnum 水位存储兼容）");
    let protected: Vec<u32> = increment.running_data_dbnums().into_iter().collect();
    let migrated =
        crate::data_interface::dbnum_state::ensure_increment_state_storage(&protected).await?;
    startup_step_done("increment-state", stage, &format!("migrated={migrated}"));
    let stage = startup_step_begin(
        "dbnum-event-retire",
        "退役 dbnum_event 旧结构行（水位由 dbnum 任务自落库）",
    );
    retire_dbnum_event().await?;
    startup_step_done("dbnum-event-retire", stage, "");

    let stage = startup_step_begin("inst-indices", "初始化 inst_relate 索引");
    if let Err(e) = crate::fast_model::pdms_inst::init_inst_relate_indices().await {
        eprintln!("初始化inst_relate索引失败: {}", e);
    }
    startup_step_done("inst-indices", stage, "");
    let stage = startup_step_begin("inst-anc-backfill", "存量行 anc/dbnum 自愈回填（幂等）");
    if let Err(e) = crate::fast_model::pdms_inst::backfill_inst_relate_anc().await {
        eprintln!("inst_relate anc/dbnum 回填失败（下次启动重试）: {}", e);
    }
    startup_step_done("inst-anc-backfill", stage, "");
    let stage = startup_step_begin(
        "watermark-seed",
        "模型/房间水位兼容播种（数据水位兜底两枚水位）",
    );
    let protected: Vec<u32> = increment.running_data_dbnums().into_iter().collect();
    match crate::data_interface::dbnum_state::seed_legacy_model_watermarks(&protected).await {
        Ok(seeds) => {
            for line in
                crate::data_interface::dbnum_state::legacy_model_watermark_seed_lines(&seeds)
            {
                println!("{line}");
            }
        }
        Err(e) => eprintln!("模型 / 房间水位兼容播种失败（下次启动重试）: {e:#}"),
    }
    startup_step_done("watermark-seed", stage, "");
    let stage = startup_step_begin(
        "write-marker-rollback",
        "写入标记回退：崩溃在写库中途的库退回 S 并排重跑",
    );
    let rollbacks =
        crate::data_interface::startup_reconcile::schedule_unfinished_writes_for_reinitialize(
            &increment,
        )
        .await;
    if !rollbacks.is_empty() {
        for line in &rollbacks {
            println!("{line}");
        }
    }
    startup_step_done(
        "write-marker-rollback",
        stage,
        &format!("rollbacks={}", rollbacks.len()),
    );

    let stage = startup_step_begin("watermark-mirror", "水位内存镜像水化");
    crate::data_interface::dbnum_state::enable_watermark_mirror();
    let hydrated_states = crate::data_interface::dbnum_state::hydrate_watermark_mirror().await?;
    increment.seed_essential_known(hydrated_states.iter().map(|state| {
        (
            state.file_path.clone(),
            crate::data_interface::increment_host::KnownLibrary {
                dbnum: state.dbnum,
                db_type: state.db_type.clone(),
                file: state.file_name.clone(),
            },
        )
    }));
    startup_step_done(
        "watermark-mirror",
        stage,
        &format!("dbnums={}", hydrated_states.len()),
    );
    if !crate::options::data_face().is_read_through() {
        crate::data_interface::tree_idx::start(hydrated_states.iter().map(|state| state.dbnum));
    }
    crate::data_interface::storage_upgrade::probe_fresh_database_before_startup_writes().await;
    let stage = startup_step_begin("retired-tables", "确认退役表与函数不存在（一次性幂等迁移）");
    retire_publish_run_tables().await;
    startup_step_done("retired-tables", stage, "");
    let stage = startup_step_begin("inst-flat-sweep", "inst_relate 平表副本清扫（幂等）");
    if let Err(e) = crate::fast_model::pdms_inst::sweep_inst_relate_flat(&increment).await {
        eprintln!("inst_relate 平表副本清扫失败（下次启动重试）: {}", e);
    }
    startup_step_done("inst-flat-sweep", stage, "");
    let stage = startup_step_begin(
        "flat-regression-probe",
        "布尔平表老格式再现探针（迁移标记后仍有不符行才报）",
    );
    if let Err(e) =
        crate::fast_model::pdms_inst::probe_booled_flat_regression_after_migration(&increment).await
    {
        eprintln!("布尔平表老格式再现探针失败（下次启动再探）: {}", e);
    }
    startup_step_done("flat-regression-probe", stage, "");
    println!(
        "启动预加载与自愈维护全部完成，总耗时 {}",
        fmt_elapsed(preload_started.elapsed())
    );

    println!(
        "数据读取模式：direct（e3d-io，唯一形态）；watcher / 模型复核 / 房间同一条启动路，\
         监控目录 watcher 无条件启动"
    );
    if let Some(notice) = crate::options::data_read_mode_notice() {
        eprintln!("*** {notice} ***");
    }
    print_store_mode_notices_once();
    if let Some(notice) = crate::options::data_face_notice() {
        eprintln!("*** {notice} ***");
    }
    let db_option = Arc::new(db_option);

    let stage = startup_step_begin(
        "db-manager",
        "初始化 AiosDBManager 并解析 MDB 成员名单（搜索根发现 + SYS 声明 + 逐库绑定）",
    );
    let mut manager = AiosDBManager::init_form_config_with_increment(increment.clone()).await?;
    if let Err(error) = manager
        .init_mdb(
            &db_option.project_name,
            &db_option.mdb_name,
            &db_option.module,
        )
        .await
    {
        log::warn!(
            "解析 MDB {} / {} 的成员名单失败，按未登记继续：{error:#}",
            db_option.project_name,
            db_option.mdb_name
        );
    }
    startup_step_done("db-manager", stage, &format!("mdb={}", db_option.mdb_name));
    let stage = startup_step_begin(
        "route-directory",
        "构造 dbnum 路由目录并核验每个成员文件头（零元素 I/O）",
    );
    match startup_route_directory(&db_option) {
        Ok(directory) => print_route_directory_banner(&directory, stage),
        Err(error) => {
            log::warn!("MDB dbnum 路由目录构造失败，各服务首次使用时会再试：{error:#}");
            eprintln!("*** MDB dbnum 路由目录构造失败（各服务首次使用时会再试）：{error:#} ***");
        }
    }
    startup_step_done("route-directory", stage, "");
    let mgr = Arc::new(manager);
    let increment = mgr.increment.clone();
    increment.configure_model_bootstrap(false);
    increment.begin_startup_reconcile();
    println!(
        "启动模型策略：gen_model={} gen_mesh={} 仅控制增量模型阶段；按文件会话号与 applied_sesno 比对结果执行，不启动整库全量生成",
        db_option.gen_model, db_option.gen_mesh
    );
    if crate::options::data_face().is_read_through() {
        increment.mark_data_ready_without_manifest();
        increment.mark_essential_not_applicable("读透形态不入库，必备数据直接读库文件");
    } else {
        increment.begin_essential_startup();
    }
    let stage = startup_step_begin(
        "pause-restore",
        "恢复队列暂停标志（重启前暂停则只入队不消费）",
    );
    match increment.restore_persisted_pause().await {
        Ok(true) => println!("队列处于暂停状态（重启前设置），启动重扫只入队不消费"),
        Ok(false) => {}
        Err(error) => println!("启动时恢复队列暂停标志失败（worker 启动前会重试）: {error:#}"),
    }
    startup_step_done("pause-restore", stage, "");
    if !increment.is_auto_work_armed() {
        println!(
            "startup_autorun=false 且未声明 watch_dbnums：本次启动不执行任何增量与\
             全量房间重建；重扫照常发现并入队，但排出来的行挂起，等各自的 dbnum \
             真的来增量再跑（想只跑几个库就写 watch_dbnums，见 ADR-048）"
        );
        println!("启动模型凭证复核仍照常执行；发现的缺口只入队，不越过上弦门消费");
    }

    let stage = startup_step_begin(
        "tag-summary",
        "dabacon noun 字典快照后台装载（分类 flag + 能力矩阵）",
    );
    crate::data_interface::dabacon_tag_summary::start_at_startup(PathBuf::from(
        &db_option.project_path,
    ));
    startup_step_done("tag-summary", stage, "spawned 后台任务自报耗时");

    let rooms_required = crate::options::room_membership();
    if rooms_required {
        increment.begin_startup_rooms();
        crate::fast_model::room_resident::mark_loading("startup-pending");
        if !crate::options::data_face().is_read_through() {
            increment.begin_room_resident_gate();
        }
    }

    crate::fast_model::pbs_rebuild::install_db_option(&db_option);
    crate::fast_model::pbs_rebuild::restore_at_startup().await;

    Ok(PreparedIngest {
        db_option,
        increment,
        mgr,
        rooms_required,
        startup_started,
    })
}

async fn run_ingest_runtime(
    prepared: PreparedIngest,
    http_banner_line: Option<String>,
    web_task: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
) -> anyhow::Result<()> {
    let PreparedIngest {
        db_option,
        increment,
        mgr,
        rooms_required,
        startup_started,
    } = prepared;

    if crate::options::data_face().is_read_through() {
        startup_step_skip(
            "watcher-init",
            "read-through：跳过启动数据重扫与 Meta→Design 摄入清单；data_ready 已就绪，watcher 仅作为后续文件脏信号",
        );
    } else {
        let stage = startup_step_begin(
            "watcher-init",
            "启动监控目录 watcher（首轮重扫入队，含库文件存档压缩，可能较久）",
        );
        mgr.init_watcher().await?;
        startup_step_done("watcher-init", stage, "");
    }

    let startup_data_ready =
        crate::options::data_face().is_read_through() || increment.is_auto_work_armed();
    let stage = startup_step_begin("batch-worker", "起批次 worker（队列唯一消费者）");
    crate::data_interface::batch_worker::ensure_batch_worker(mgr.clone());
    startup_step_done("batch-worker", stage, "");

    if crate::fast_model::mesh_lod1::lod1_enabled() {
        let mesh_dir = crate::options::meshes_dir();
        tokio::task::spawn_blocking(move || {
            for stale in crate::fast_model::mesh_lod1::stale_lod1_dirs(&mesh_dir) {
                log::warn!(
                    "[mesh-lod1] 旧策略目录 {} 不再读写（当前 {}），可手工删除",
                    stale.display(),
                    crate::fast_model::mesh_lod1::LOD1_DIR
                );
            }
            crate::fast_model::mesh_lod1::prepare_canonical_lod1(&mesh_dir);
        });
    }

    let mut watch_task = {
        let mgr = mgr.clone();
        tokio::spawn(async move {
            if let Err(error) = mgr.async_watch().await {
                log::error!("async_watch 退出，增量看门狗已停止: {error:?}");
                eprintln!("async_watch 退出，增量看门狗已停止: {error:?}");
            }
        })
    };

    let stage = startup_step_begin(
        "essential-data",
        "等必备数据库（SYST 等）入到文件的最新会话（先于房间初始化执行；不看增量同步开关与 startup_autorun）",
    );
    let essential_outcome = wait_for_essential_data(&increment).await;
    startup_step_done(
        "essential-data",
        stage,
        &format!("outcome={essential_outcome}"),
    );

    let stage = startup_step_begin(
        "spatial-room",
        "按房间配置装载空间树并预建常驻房间参照模型",
    );
    let _room_bootstrap_ready =
        prepare_and_settle_startup_rooms(&db_option, &increment, rooms_required).await;
    increment.release_room_resident_gate();
    increment.wake();
    startup_step_done("spatial-room", stage, "");

    if !rooms_required {
        startup_step_skip(
            "room-dbnums",
            "本站点未配置启用房间：跳过含房设计库（pe/属性/模型）落库",
        );
    } else if crate::options::data_face().is_read_through()
        || !crate::options::store_mode().is_durable()
    {
        startup_step_skip(
            "room-dbnums",
            "非持久落库形态：跳过含房设计库（pe/属性/模型）落库",
        );
    } else {
        let stage = startup_step_begin(
            "room-dbnums",
            "初始化含房设计库数据（将对应 dbnum 的模型、属性及 pe 数据完整保存到数据库）",
        );
        let summary = initialize_startup_room_dbnums(&mgr).await;
        startup_step_done("room-dbnums", stage, &summary);
    }

    if !crate::options::startup_cal_equip_enabled() {
        startup_step_skip(
            "cal-equip",
            "AIOS_STARTUP_CAL_EQUIP 关闭：跳过设备派生量重算（可用 update_cal_equip 手动回补）",
        );
    } else {
        let stage = startup_step_begin(
            "cal-equip",
            "重算设备派生量（cal_equi world transform / nearest_relate 最近楼板）",
        );
        if let Err(error) = update_cal_equip().await {
            eprintln!("设备派生量计算未完全成功（可由下次启动或手动重算回补）: {error:#}");
        }
        if let Err(error) = update_cal_bran_component().await {
            eprintln!("支管部件派生量计算未完全成功（可由下次启动或手动重算回补）: {error:#}");
        }
        startup_step_done("cal-equip", stage, "");
    }

    let stage = startup_step_begin(
        "model-coverage",
        "模型凭证复核：水位 vs 文件最新会话号，只补缺失工作",
    );
    crate::data_interface::startup_reconcile::reconcile_model_coverage_at_startup(&increment).await;
    startup_step_done("model-coverage", stage, "");

    let mut data_wait_degraded: Option<String> = None;
    if startup_data_ready {
        let stage = startup_step_begin(
            "data-wait",
            "等 Meta → Design 数据清单完成（模型面已并行开工；受阻且无批次在跑 180s 降级）",
        );
        let mut waited_secs = 0u64;
        let mut stalled_secs = 0u64;
        let mut last_wait_fingerprint: Option<String> = None;
        let mut last_wait_emitted_secs = 0u64;
        loop {
            if tokio::time::timeout(std::time::Duration::from_secs(60), async {
                increment.wait_for_data_ready().await;
            })
            .await
            .is_ok()
            {
                break;
            }
            waited_secs += 60;
            let snapshot = increment.initialization_snapshot();
            let batch_in_flight = increment
                .snapshot()
                .iter()
                .any(|row| matches!(row.state, "queued" | "running"));
            if startup_data_wait_is_stalled(&snapshot, batch_in_flight) {
                stalled_secs += 60;
            } else {
                stalled_secs = 0;
            }
            if stalled_secs >= STARTUP_DATA_STALL_DEGRADE_SECS {
                let reason = format!(
                    "数据清单受阻 {stalled_secs}s 且队列里没有批次在跑（status={} blockers=[{}]）",
                    snapshot.status,
                    snapshot.blockers.join(" | ")
                );
                println!(
                    "数据初始化受阻，降级继续：{reason}。阻断不清、data_ready 不置位；\
                     跳过模型收敛等待与启动房间重建，进入增量监听——修好阻断的库后重扫自会接上，\
                     /health.initialization 仍报 blocked"
                );
                increment.mark_startup_data_wait_degraded(reason.clone());
                data_wait_degraded = Some(reason);
                break;
            }
            let phases = snapshot
                .phases
                .iter()
                .map(|(phase, counts)| {
                    format!(
                        "{phase}:total={} pending={} running={} failed={} blocked={}",
                        counts.total, counts.pending, counts.running, counts.failed, counts.blocked
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            let blockers = if snapshot.blockers.is_empty() {
                "无".to_string()
            } else {
                snapshot.blockers.join(" | ")
            };
            let fingerprint = format!(
                "{}|{:?}|{:?}|{:?}",
                snapshot.status, snapshot.current_phase, snapshot.phases, snapshot.blockers
            );
            let blocked = snapshot.status == "blocked" || !snapshot.blockers.is_empty();
            let changed = last_wait_fingerprint.as_deref() != Some(fingerprint.as_str());
            if blocked || changed || waited_secs.saturating_sub(last_wait_emitted_secs) >= 300 {
                println!(
                    "数据初始化仍在等待：status={} current_phase={} phases=[{}] \
                     blockers=[{}] 已等={}s",
                    snapshot.status,
                    snapshot.current_phase.unwrap_or("—"),
                    phases,
                    blockers,
                    waited_secs
                );
                last_wait_fingerprint = Some(fingerprint);
                last_wait_emitted_secs = waited_secs;
            }
        }
        startup_step_done(
            "data-wait",
            stage,
            &format!(
                "outcome={}",
                if data_wait_degraded.is_some() {
                    "degraded"
                } else {
                    "ready"
                }
            ),
        );
        if data_wait_degraded.is_none() {
            println!("数据链已就绪；模型面自清单装好起已在跑，下面等模型积压收敛");
        }
    } else {
        startup_step_skip(
            "data-wait",
            "startup_autorun=false 且非 read-through：清单不装，等待无意义",
        );
    }

    if let Some(reason) = data_wait_degraded.as_deref() {
        increment.wake();
        println!("数据初始化受阻（{reason}）：不等模型收敛，积压由 worker 后台消化");
        startup_step_skip("model-converge", &format!("data_wait_degraded: {reason}"));
    } else if startup_data_ready {
        if !increment.open_model_phase() {
            println!(
                "模型门未能立即打开（重扫刚发现新会话，数据阶段回到未就绪）：\
                 照常等待模型收敛，门由清单就绪后自动打开"
            );
        }
        increment.wake();
        if !crate::options::model_incremental() {
            println!(
                "模型增量阶段已关闭（model_incremental=false）：跳过启动模型收敛等待\
                 （重新开启后由恢复任务按凭证缺口回补；按需生成不受影响）"
            );
            startup_step_skip("model-converge", "model_incremental=false");
        } else {
            let stage =
                startup_step_begin("model-converge", "等模型积压收敛（空闲轮宣告 model_ready）");
            let mut waited_secs = 0u64;
            let mut last_wait_fingerprint: Option<String> = None;
            let mut last_wait_emitted_secs = 0u64;
            loop {
                if tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    increment.wait_for_model_ready(),
                )
                .await
                .is_ok()
                {
                    break;
                }
                waited_secs += 60;
                let running = increment.running_data_dbnums();
                let queued = increment
                    .snapshot()
                    .iter()
                    .filter(|row| row.state == "queued")
                    .count();
                let message = format!(
                    "初始化模型进行中：在飞任务 {} 个（dbnum {:?}）、排队 {queued} 条，已等={waited_secs}s",
                    running.len(),
                    running
                );
                let fingerprint = format!("{running:?}|{queued}");
                let changed = last_wait_fingerprint.as_deref() != Some(fingerprint.as_str());
                if changed || waited_secs.saturating_sub(last_wait_emitted_secs) >= 300 {
                    println!("{message}");
                    last_wait_fingerprint = Some(fingerprint);
                    last_wait_emitted_secs = waited_secs;
                }
            }
            println!("模型阶段已收敛");
            startup_step_done("model-converge", stage, "");
        }
    } else {
        startup_step_skip(
            "model-converge",
            "startup_autorun=false 且非 read-through：没有可收敛的模型工作",
        );
    }

    println!("房间关键字为: {:?}", db_option.get_room_key_word());
    println!("房间计算采用逐 dbnum 实时内存模式；启动项目全算与数据库计算输入已停用");
    increment.wake();

    let aios_mgr = AiosDBMgr {
        db_option: db_option.as_ref().clone(),
    };
    let gen_material = db_option.gen_material.unwrap_or(false);
    if gen_material {
        let stage = startup_step_begin("material", "生成材料表单");
        save_all_material_data().await?;
        startup_step_done("material", stage, "");
    }

    if db_option.rebuild_ssc_tree {
        let stage = startup_step_begin("ssc-tree", "生成 PBS 节点树（全量先清后建）");
        crate::fast_model::pbs_rebuild::run_at_startup(&aios_mgr.db_option).await;
        startup_step_done("ssc-tree", stage, "");
    }

    print_startup_complete_banner(
        &db_option,
        startup_started,
        data_wait_degraded.as_deref(),
        http_banner_line.as_deref(),
        Some(&increment),
    );

    if let Some(mut web_task) = web_task {
        tokio::select! {
            _ = &mut watch_task => {
                println!("Web 服务保持运行（Ctrl+C 退出）...");
                match web_task.await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!("Web 服务异常退出: {error:?}"),
                    Err(error) => eprintln!("Web 服务异常退出: {error:?}"),
                }
            }
            web_res = &mut web_task => {
                match web_res {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!("Web 服务异常退出: {error:?}"),
                    Err(error) => eprintln!("Web 服务异常退出: {error:?}"),
                }
                let _ = watch_task.await;
            }
        }
    } else {
        let _ = watch_task.await;
    }

    Ok(())
}

async fn wait_for_essential_data(
    increment: &crate::data_interface::increment_host::IncrementHost,
) -> &'static str {
    use crate::data_interface::increment_host::{StartupPoll, Verdict};
    let cap = increment.essential_wait_cap();
    let mut last_said: Option<std::time::Instant> = None;
    loop {
        match increment.poll_essential_startup() {
            StartupPoll::NotApplicable => {
                println!("必备数据库：本形态不入库，这一步不适用");
                return Verdict::Off.as_str();
            }
            StartupPoll::Settled {
                verdict,
                reason,
                waited,
                libraries,
            } => {
                if verdict == Verdict::Ready {
                    println!(
                        "必备数据库已全部入库：{libraries} 个库，用时 {} 秒",
                        waited.as_secs()
                    );
                } else {
                    let msg = format!(
                        "必备数据库没有全部入库（等了 {} 秒）：{reason}。已跳过失败项并记录日志，不阻断后续阶段与部署；\
                         完整错误见 /api/v1/batch-failures 与 logs/batch-failures-*.jsonl，修好原因后可在部署面板「项目管理」页点重新初始化",
                        waited.as_secs()
                    );
                    log::error!("{msg}");
                    eprintln!("{msg}");
                }
                return verdict.as_str();
            }
            StartupPoll::Waiting(what) => {
                if last_said.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(60)) {
                    println!(
                        "必备数据库还在入库（上限 {} 秒）：{what}",
                        cap.as_secs()
                    );
                    last_said = Some(std::time::Instant::now());
                }
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
        }
    }
}

const STARTUP_DATA_STALL_DEGRADE_SECS: u64 = 180;

fn startup_data_wait_is_stalled(
    snapshot: &crate::data_interface::increment_host::InitializationSnapshot,
    batch_in_flight: bool,
) -> bool {
    let blocked = snapshot.status == "blocked" || !snapshot.blockers.is_empty();
    blocked && !batch_in_flight
}

async fn wait_for_room_dbnums_settled(
    increment: &crate::data_interface::increment_host::IncrementHost,
    targets: &[crate::data_interface::manual_update::StartupRoomQueued],
    started: std::time::Instant,
    cap: std::time::Duration,
) -> bool {
    use std::collections::BTreeSet;
    if targets.is_empty() {
        return true;
    }
    let target_set: BTreeSet<u32> = targets.iter().map(|item| item.dbnum).collect();
    let mut last_said: Option<std::time::Instant> = None;
    loop {
        let pending: Vec<u32> = increment
            .snapshot()
            .into_iter()
            .filter(|row| target_set.contains(&row.dbnum) && row.state != "held")
            .map(|row| row.dbnum)
            .collect();
        if pending.is_empty() {
            return true;
        }
        if started.elapsed() >= cap {
            let msg = format!(
                "[room-dbnums] 等待含房设计库落库超过上限 {} 秒，以下库仍在执行/排队: {:?}",
                cap.as_secs(),
                pending
            );
            log::warn!("{msg}");
            eprintln!("{msg}");
            return false;
        }
        if last_said.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(60)) {
            println!(
                "[room-dbnums] 正在等待含房设计库落库（pe/属性/模型），剩余 {:?}...",
                pending
            );
            last_said = Some(std::time::Instant::now());
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

async fn initialize_startup_room_dbnums(mgr: &Arc<AiosDBManager>) -> String {
    let model = match crate::fast_model::room_resident::current_for_calculation() {
        Ok(model) => model,
        Err(error) => {
            let msg = format!("[room-dbnums] 常驻房间参照模型不可用，跳过含房设计库落库: {error:#}");
            log::warn!("{msg}");
            eprintln!("{msg}");
            return "outcome=skipped(no_resident_model)".to_string();
        }
    };
    let room_dbnums = model.room_dbnums();
    if room_dbnums.is_empty() {
        return "room_dbnums=0 outcome=up_to_date".to_string();
    }

    let mut in_scope: Vec<u32> = Vec::new();
    let mut unchecked = std::collections::BTreeSet::new();
    for dbnum in room_dbnums {
        if mgr.increment.watch_admits(dbnum) && mgr.increment.debug_admits(dbnum) {
            in_scope.push(dbnum);
        } else {
            unchecked.insert(dbnum);
        }
    }

    let cap_secs: u64 = std::env::var("AIOS_STARTUP_ROOM_DBNUMS_WAIT_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(900);
    let cap = std::time::Duration::from_secs(cap_secs);
    let started = std::time::Instant::now();

    let mut settled = true;
    if !in_scope.is_empty() {
        let pass1 = match mgr.enqueue_startup_room_dbnums(&model, None).await {
            Ok(targets) => targets,
            Err(error) => {
                let msg = format!("[room-dbnums] 含房设计库扫描入队失败: {error:#}");
                log::error!("{msg}");
                eprintln!("{msg}");
                return "outcome=enqueue_failed".to_string();
            }
        };
        settled = wait_for_room_dbnums_settled(&mgr.increment, &pass1, started, cap).await;

        if settled {
            let data_applied: std::collections::BTreeSet<u32> = pass1
                .iter()
                .filter(|item| item.applied_data)
                .map(|item| item.dbnum)
                .collect();
            if !data_applied.is_empty()
                && let Ok(pass2) = mgr
                    .enqueue_startup_room_dbnums(&model, Some(&data_applied))
                    .await
                && !pass2.is_empty()
            {
                settled = wait_for_room_dbnums_settled(&mgr.increment, &pass2, started, cap).await;
            }
        }
    }

    crate::fast_model::room_anchor_sync::sync_room_anchors_best_effort(&model).await;
    let _ = crate::data_interface::room_recompute::refresh_room_update_record_with_model(
        &model,
        &unchecked,
        None,
    )
    .await;

    let mut ok_count = 0usize;
    let mut lag_list = Vec::new();
    for dbnum in &in_scope {
        match crate::data_interface::dbnum_state::read(*dbnum).await {
            Ok(Some(state))
                if state.initialized
                    && (state.file_latest_sesno <= 0
                        || (state.applied_sesno >= state.file_latest_sesno
                            && state.model_sesno >= state.file_latest_sesno)) =>
            {
                ok_count += 1;
            }
            Ok(Some(state)) => {
                lag_list.push(format!(
                    "{dbnum}(applied={}/model={}/file={})",
                    state.applied_sesno, state.model_sesno, state.file_latest_sesno
                ));
            }
            Ok(None) => lag_list.push(format!("{dbnum}(uninitialized)")),
            Err(error) => lag_list.push(format!("{dbnum}(err={error:#})")),
        }
    }
    let summary = format!(
        "total={} skipped_out_of_scope={} settled={} ok={} lag={:?}",
        in_scope.len(),
        unchecked.len(),
        settled,
        ok_count,
        lag_list
    );
    println!("[room-dbnums] 含房设计库落库收口：{summary}");
    summary
}

#[cfg(test)]
mod startup_data_wait_tests {
    use super::*;

    #[test]
    fn startup_step_helpers_return_monotonic_timestamps_and_record_outcome() {
        let started = startup_step_begin("test-stage", "behavior check");
        startup_step_done("test-stage", started, "items=0");
        startup_step_skip("test-stage", "not needed in unit test");
    }

    #[tokio::test]
    async fn wait_for_essential_data_returns_off_when_marked_not_applicable() {
        let host = crate::data_interface::increment_host::IncrementHost::for_tests();
        host.mark_essential_not_applicable("startup test");
        assert_eq!(wait_for_essential_data(&host).await, "off");
    }

    #[test]
    fn store_mode_notices_never_panic_on_current_configuration() {
        print_store_mode_notices_once();
        let _ = crate::options::store_mode_notices();
    }

    fn snapshot(
        status: &'static str,
        blockers: &[&str],
    ) -> crate::data_interface::increment_host::InitializationSnapshot {
        crate::data_interface::increment_host::InitializationSnapshot {
            epoch_id: 1,
            status,
            current_phase: None,
            data_ready: false,
            model_ready: false,
            model_in_flight: false,
            model_phase_open: true,
            startup_reconcile_pending: false,
            startup_rooms_pending: false,
            room_bootstrap: Default::default(),
            startup: None,
            startup_data_wait_degraded: None,
            phases: Default::default(),
            blockers: blockers.iter().map(|text| text.to_string()).collect(),
            blocked_by: Vec::new(),
            shadowed: Vec::new(),
        }
    }

    #[test]
    fn the_data_wait_is_stalled_only_when_blocked_and_nothing_is_running() {
        assert!(startup_data_wait_is_stalled(
            &snapshot("blocked", &["meta: dbnum=8000 文件头读不出"]),
            false
        ));
        assert!(startup_data_wait_is_stalled(
            &snapshot("design_running", &["meta: dbnum=8000 文件头读不出"]),
            false
        ));
        assert!(!startup_data_wait_is_stalled(
            &snapshot("blocked", &["meta: dbnum=8000 文件头读不出"]),
            true
        ));
        assert!(!startup_data_wait_is_stalled(
            &snapshot("design_running", &[]),
            false
        ));
        assert!(!startup_data_wait_is_stalled(
            &snapshot("discovering", &[]),
            true
        ));
        assert!(
            STARTUP_DATA_STALL_DEGRADE_SECS >= 120,
            "至少两个观察拍：一拍可能只是 worker 刚收口、下一批还没入队"
        );
    }
}

fn print_startup_complete_banner(
    db_option: &DbOption,
    started: Instant,
    data_wait_degraded: Option<&str>,
    http_banner_line: Option<&str>,
    increment: Option<&crate::data_interface::increment_host::IncrementHost>,
) {
    const RULE: &str = "==========================================================";
    println!("{RULE}");
    println!(
        "AIOS Database 构建：{}（release {} / git {}{}）",
        crate::build_info::BUILD_ID,
        crate::build_info::VERSION,
        crate::build_info::GIT_COMMIT,
        if crate::build_info::GIT_DIRTY_TEXT == "true" {
            " / dirty"
        } else {
            ""
        }
    );
    match data_wait_degraded {
        Some(_) => println!(
            "初始化完成（**数据受阻，降级进入监听**）：项目 {}，启动总耗时 {}",
            db_option.project_name,
            fmt_elapsed(started.elapsed())
        ),
        None => println!(
            "初始化完成：项目 {}，启动总耗时 {}",
            db_option.project_name,
            fmt_elapsed(started.elapsed())
        ),
    }
    if let Some(reason) = data_wait_degraded {
        println!(
            "  *** 数据初始化受阻：{reason}——模型收敛等待与启动房间重建已跳过；\
             /health.initialization 仍报 blocked，修好阻断的库后重扫自会接上"
        );
    }
    println!(
        "  增量阶段：data={} model={}（数据链与模型链并行，房间归属随生成根同步计算）",
        crate::options::data_incremental(),
        crate::options::model_incremental(),
    );
    {
        use crate::fast_model::room_resident::ResidentLifecycle;
        let short = |key: &str| key.chars().take(12).collect::<String>();
        let state = match crate::fast_model::room_resident::lifecycle() {
            ResidentLifecycle::Disabled { source } => format!("关（{source}）"),
            ResidentLifecycle::Unsupported { reason } => format!("不适用（{reason}）"),
            ResidentLifecycle::Loading { phase, .. } => {
                format!("开，仍在装载（{phase}）——普通房间写入口此刻返回 UPDATING")
            }
            ResidentLifecycle::Ready { generation, .. } => {
                format!("开，ready（代 {}）", short(&generation))
            }
            ResidentLifecycle::Degraded {
                generation,
                problems,
            } => format!(
                "开，degraded（代 {}，{} 条缺口）——房间边照算，缺几何面板的存量边受保护、缺文件的库不在册，\
                 这些不在 model_sesno 的房间承诺内（ADR-073 D11；明细 /health.features.room.problems）：{}",
                short(&generation),
                problems.len(),
                problems
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            ResidentLifecycle::Blocked { problems } => {
                format!(
                    "开，blocked：{}（房间边不写，修复后重启或等换代）",
                    problems.join("; ")
                )
            }
        };
        println!("  常驻房间模型：{state}");
    }
    for notice in crate::options::room_membership_notices() {
        println!("  *** {notice}");
    }
    println!("  数据读取：direct / e3d-io（唯一形态；legacy db 读路由已于 2026-09-08 退役）");
    if let Some(notice) = increment.and_then(|host| host.watch_mode_notice()) {
        println!("  *** {notice}");
    }
    if let Some(notice) = crate::data_interface::model_type_scope::mode_notice() {
        println!("  *** {notice}");
    }
    match crate::options::store_mode() {
        crate::options::StoreMode::Mem => println!(
            "  *** 内存模式（mem，{}）：持久层是进程内嵌 kv-mem，\
             进程一退整库即消失，外部无端口可连",
            crate::options::store_mode_source()
        ),
        crate::options::StoreMode::RocksDb => {
            println!(
                "  存储介质：rocksdb（{}，连配置指的 {}——本进程不拉起它）",
                crate::options::store_mode_source(),
                db_option.get_version_db_conn_str()
            )
        }
    }
    match crate::options::data_face() {
        crate::options::DataFace::ReadThrough => {
            println!("  数据面：文件直读，内存数据库仅保存模型；不摄入或写透 pe / ATT_* 属性数据")
        }
        crate::options::DataFace::Ingest => {
            println!("  数据面：ingest（整库基线 + 稳态增量窗口，推进 applied_sesno）")
        }
    }
    if let Some(line) = http_banner_line {
        println!("{line}");
    }
    println!("已进入增量更新监听：库文件一有变化就入队处理，往下的日志都是运行期输出。");
    println!("{RULE}");
}

async fn connect_in_memory_store(db_option: &DbOption) -> anyhow::Result<()> {
    #[cfg(not(any(test, feature = "kv_mem")))]
    {
        let _ = db_option;
        anyhow::bail!(
            "当前构建未启用 kv_mem 特性，无法使用进程内嵌 mem:// 引擎；请配置外部 SurrealDB（AIOS_STORE_MODE=rocksdb）或以 --features kv_mem 重新编译"
        );
    }
    #[cfg(any(test, feature = "kv_mem"))]
    {
        SUL_DB.connect("mem://").with_capacity(1000).await?;
        SUL_DB
            .use_ns(&db_option.surreal_ns)
            .use_db(&db_option.project_name)
            .await?;
        aios_core::function::define_common_functions().await?;
        println!(
            "*** 内存模式（这一档由 {} 定的）：持久层是进程内嵌 kv-mem，ns={} db={}（未连 {}）",
            crate::options::store_mode_source(),
            db_option.surreal_ns,
            db_option.project_name,
            db_option.get_version_db_conn_str()
        );
        println!(
            "*** 进程一退整库即消失，外部没有端口可连（rvm_verify / /sql 探针 / \
             Capture-*Evidence 与 plant-ui 的「库供数」读面都够不着）。\
             要留证据请在向导第②步选 external（写进 store_mode），或临时以 \
             AIOS_STORE_MODE=rocksdb 启动，并把 v_ip:v_port 指到一台真在跑的库\
             （介质按 环境变量 > 配置文件 > 默认 裁决，ADR-083 修订）。"
        );
        println!(
            "*** 数据面随之是 read-through：**不做基线、不开数据窗口、水位不动**，\
             `pe` / `ATT_<noun>` / `pe_owner` 行只有「模型生成时写透」一个来源\
             （`POST /api/v1/element/ensure` 在这一档直接回 skipped-memory）。\
             所以改了属性之后库里那一行不会跟着变——属性由 /api/v1/element/attributes 从 E3D 文件现读，\
             值是对的。要让属性行真的进库，切到 rocksdb（向导第②步选 external，或 \
             AIOS_STORE_MODE=rocksdb）这一条路。"
        );
        Ok(())
    }
}

async fn connect_configured_store(db_option: &DbOption) -> anyhow::Result<()> {
    aios_core::init_surreal().await.map_err(|error| {
        anyhow!(
            "SurrealDB 连接失败（{}）: {error:#}",
            db_option.get_version_db_conn_str()
        )
    })?;
    println!(
        "数据库已经连接到 {}, 站点: {}",
        db_option.project_name,
        db_option.get_version_db_conn_str()
    );
    Ok(())
}

/// 连上持久层的唯一入口。
pub async fn ensure_store_connected(db_option: &DbOption) -> anyhow::Result<()> {
    match crate::options::store_mode() {
        crate::options::StoreMode::Mem => connect_in_memory_store(db_option).await,
        crate::options::StoreMode::RocksDb => connect_configured_store(db_option).await,
    }
}

/// 旁路入口（探针 / 一次性工具 / python 调试）：读配置、连上去。
pub async fn attach_store_connected() -> anyhow::Result<()> {
    let db_option = get_db_option_ext().inner;
    ensure_store_connected(&db_option).await
}

/// 旁路入口（python 调试 `full_init`）：按 `run_cli` 同序装载空间树并预建常驻房间参照模型。
pub async fn attach_room_resident_prepared(
    increment: &Arc<crate::data_interface::increment_host::IncrementHost>,
) {
    let db_option = get_db_option_ext().inner;
    prepare_room_resident_at_startup(&db_option, increment).await;
}

async fn targeted_model_refresh(
    manager: &Arc<AiosDBManager>,
    change: &crate::data_interface::mdb_route_directory::RouteRefresh,
) {
    use crate::data_interface::db_generation::{TargetedRefresh, record_targeted_refresh};
    use crate::data_interface::generation_root::refno_from_e3d;
    use crate::fast_model::model_memory_store::{ModelMemoryStore, ProjectionScope};

    log::info!(
        "[route-poll] dbnum={} {} {}: sesno {}→{} generation {}→{} ({})",
        change.dbnum,
        change.db_type,
        change.kind,
        change.from.latest_sesno,
        change.to.latest_sesno,
        change.from.generation,
        change.to.generation,
        change.path.display()
    );
    let mut diagnostic = crate::process_diagnostics::Operation::begin(
        "increment.detected",
        format!(
            "dbnum={} kind={:?} from={:?} to={:?} path={}",
            change.dbnum,
            change.kind,
            change.from,
            change.to,
            change.path.display()
        ),
    );
    let delta_change = change.clone();
    let operation = diagnostic.id();
    match tokio::task::spawn_blocking(move || {
        crate::increment_diagnostics::report(&delta_change, operation)
    })
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => diagnostic.stage(
            "increment.delta.failed",
            format!("{error:#}；明细未知，不当成零变化；继续失效/模型处理"),
        ),
        Err(error) => diagnostic.stage(
            "increment.delta.failed",
            format!("任务异常: {error}；继续失效/模型处理"),
        ),
    }
    let mut refresh = TargetedRefresh {
        dbnum: change.dbnum,
        db_type: change.db_type.clone(),
        kind: change.kind,
        from: change.from,
        to: change.to,
        roots_seen: 0,
        roots_regenerated: 0,
        roots_retired: 0,
        receipts_invalidated: 0,
        outcome: "ok".to_string(),
        at_unix_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or_default(),
    };
    diagnostic.stage(
        "increment.invalidate.begin",
        "refresh source view and cached handles",
    );
    let option = aios_core::get_db_option();
    if let Err(error) = crate::data_interface::mdb_read_store::invalidate_cached(
        &option.project_name,
        &option.mdb_name,
        change.dbnum,
    ) {
        refresh.outcome = format!("read_view_refresh_failed: {error:#}");
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }
    if !crate::data_interface::model_source::is_element_db(&change.db_type) {
        refresh.outcome = "catalogue_change_recorded_only".to_string();
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }

    let model_store = ModelMemoryStore::global();
    let roots: Vec<e3d_io::refno::RefNo> = model_store
        .roots(ProjectionScope::Current)
        .into_iter()
        .filter(|root| {
            crate::data_interface::refno_route::refno_dbnum_of(*root) == Some(change.dbnum)
        })
        .collect();
    refresh.roots_seen = roots.len();
    refresh.receipts_invalidated =
        model_store.invalidate_receipts_of_dbnum(ProjectionScope::Current, change.dbnum);
    log::info!(
        "[route-poll] dbnum={} invalidated {} publication receipt(s) of its own; {} published root(s) to re-check",
        change.dbnum,
        refresh.receipts_invalidated,
        refresh.roots_seen
    );
    if roots.is_empty() {
        diagnostic.finish(&refresh.outcome);
        record_targeted_refresh(refresh);
        return;
    }

    let requested: Vec<aios_core::RefU64> = roots
        .iter()
        .map(|root| refno_from_e3d(*root).refno())
        .collect();
    let path = change.path.clone();
    diagnostic.stage(
        "increment.presence.begin",
        format!(
            "roots={} invalidated={}",
            refresh.roots_seen, refresh.receipts_invalidated
        ),
    );
    let presence = match tokio::task::spawn_blocking(move || {
        crate::data_interface::db_file_header::snapshot_presence(&path, &requested)
    })
    .await
    {
        Ok(Ok(presence)) => presence,
        Ok(Err(error)) => {
            log::error!(
                "[route-poll] dbnum={} 在新会话索引里核对已发布根失败，根保留、回执已作废，下一次 ensure 按新会话重比：{error:#}",
                change.dbnum
            );
            refresh.outcome = format!("presence_check_failed: {error:#}");
            diagnostic.finish(&refresh.outcome);
            record_targeted_refresh(refresh);
            return;
        }
        Err(error) => {
            log::error!(
                "[route-poll] dbnum={} 核对任务异常结束：{error}",
                change.dbnum
            );
            refresh.outcome = format!("presence_check_task_failed: {error}");
            diagnostic.finish(&refresh.outcome);
            record_targeted_refresh(refresh);
            return;
        }
    };
    let (live, retired): (Vec<_>, Vec<_>) = roots
        .into_iter()
        .partition(|root| presence.contains(&refno_from_e3d(*root).refno()));

    diagnostic.stage(
        "increment.presence.done",
        format!("live={} retired={}", live.len(), retired.len()),
    );
    for root in retired {
        let requested = refno_from_e3d(root);
        diagnostic.stage("increment.delete.begin", format!("refno={requested}"));
        match manager.delete_model_subtree(requested).await {
            Ok(()) => {
                model_store.forget_retired_root(ProjectionScope::Current, root);
                refresh.roots_retired += 1;
                diagnostic.stage("increment.delete.done", format!("refno={requested}"));
                log::info!(
                    "[route-poll] dbnum={} retired deleted model root {requested} from the current projection",
                    change.dbnum
                );
            }
            Err(error) => {
                log::error!(
                    "[route-poll] dbnum={} failed to retire deleted model root {requested}: {error:#}",
                    change.dbnum
                );
                refresh.outcome = format!("retire_failed: {error:#}");
                diagnostic.stage(
                    "increment.delete.failed",
                    format!("refno={requested} error={error:#}"),
                );
            }
        }
    }
    if !live.is_empty() {
        let root_names = live
            .iter()
            .map(|root| format!("{}/{}", root.word0, root.word1))
            .collect::<Vec<_>>();
        diagnostic.stage("increment.generate.begin", format!("roots={root_names:?}"));
        match crate::data_interface::model_refresh::ModelRefreshPolicy::generate_roots_report(
            manager,
            &root_names,
            None,
        )
        .await
        {
            Ok(report) if report.failures.is_empty() => {
                refresh.roots_regenerated = report.completed.len();
                log::info!(
                    "[route-poll] dbnum={} republished {} model root(s) at sesno {}",
                    change.dbnum,
                    report.completed.len(),
                    change.to.latest_sesno
                );
            }
            Ok(report) => {
                refresh.roots_regenerated = report.completed.len();
                refresh.outcome = format!("{} root(s) pending retry", report.failures.len());
                log::error!(
                    "[route-poll] dbnum={} refresh left {} model root(s) pending retry",
                    change.dbnum,
                    report.failures.len()
                );
            }
            Err(error) => {
                refresh.outcome = format!("regenerate_failed: {error:#}");
                log::error!(
                    "[route-poll] dbnum={} model refresh failed; roots remain unpublished: {error:#}",
                    change.dbnum
                );
            }
        }
    }
    diagnostic.finish(&refresh.outcome);
    record_targeted_refresh(refresh);
}

async fn prepare_read_through_runtime(
    base: ProcessBootstrap,
) -> anyhow::Result<PreparedReadThrough> {
    let startup_started = Instant::now();
    let ProcessBootstrap {
        db_option,
        increment,
        ..
    } = base;
    if db_option.enable_log {
        let stage = startup_step_begin(
            "log-init",
            "初始化 CombinedLogger（终端 Warn + dblog.txt Info）",
        );
        install_dblog_logger(&db_option);
        startup_step_done("log-init", stage, "");
    }
    let stage = startup_step_begin("store-connect", "连接进程内嵌持久层（kv-mem）");
    if !crate::options::store_mode().is_durable() {
        ensure_store_connected(&db_option).await?;
    }
    startup_step_done("store-connect", stage, "");
    let stage = startup_step_begin("surql-embedded", "灌入编译期内置 surql 函数快照");
    if !crate::options::store_mode().is_durable() {
        crate::data_interface::embedded_surql::define_embedded_functions().await?;
    }
    startup_step_done("surql-embedded", stage, "");
    let stage = startup_step_begin("db-manager", "构造 AiosDBManager（读配置，不碰项目目录）");
    let mut manager = AiosDBManager::init_form_config_with_increment(increment.clone()).await?;
    startup_step_done("db-manager", stage, "");
    let stage = startup_step_begin(
        "mdb",
        "解析 MDB 成员名单：搜索根发现项目目录、读 SYS 声明、逐库绑定到文件",
    );
    manager
        .init_mdb(
            &db_option.project_name,
            &db_option.mdb_name,
            &db_option.module,
        )
        .await
        .map_err(|error| {
            anyhow!(
                "resolve MDB {} from source files: {error:#}",
                db_option.mdb_name
            )
        })?;
    let manager = Arc::new(manager);
    startup_step_done("mdb", stage, &format!("mdb={}", db_option.mdb_name));
    let rooms_required = crate::options::room_membership();
    increment.configure_model_bootstrap(false);
    increment.mark_data_ready_without_manifest();
    increment.mark_essential_not_applicable("读透形态不入库，必备数据直接读库文件");
    if rooms_required {
        increment.begin_startup_rooms();
        crate::fast_model::room_resident::mark_loading("startup-pending");
    }
    Ok(PreparedReadThrough {
        db_option,
        increment,
        manager,
        rooms_required,
        startup_started,
    })
}

async fn run_read_through_runtime(
    prepared: PreparedReadThrough,
    web_task: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
) -> anyhow::Result<()> {
    let PreparedReadThrough {
        db_option,
        increment,
        manager,
        rooms_required,
        startup_started,
    } = prepared;

    let stage = startup_step_begin(
        "route-directory",
        "构造 dbnum 路由目录并核验每个成员文件头（零元素 I/O）",
    );
    let directory = tokio::task::spawn_blocking({
        let db_option = db_option.clone();
        move || startup_route_directory(&db_option)
    })
    .await
    .map_err(|error| anyhow!("路由目录构造任务异常结束: {error}"))?
    .map_err(|error| {
        anyhow!(
            "build dbnum route directory for MDB {}: {error:#}",
            db_option.mdb_name
        )
    })?;
    print_route_directory_banner(&directory, stage);
    startup_step_done(
        "route-directory",
        stage,
        &format!("routes={}", directory.stats().routes),
    );

    let stage = startup_step_begin(
        "spatial-room",
        &format!("装载空间树并预建常驻房间参照模型 room_membership={rooms_required}"),
    );
    let room_bootstrap_ready =
        prepare_and_settle_startup_rooms(&db_option, &increment, rooms_required).await;
    startup_step_done("spatial-room", stage, "");
    if room_bootstrap_ready {
        let _ = increment.open_model_phase();
        let _ = increment.mark_model_ready();
    }

    let stage = startup_step_begin(
        "session-baseline",
        "对每条路由 stat 一次文件头，把各库当前会话号记成基线（只记不报）",
    );
    let seeded_directory = directory.clone();
    let seeded = tokio::task::spawn_blocking(move || seeded_directory.poll_generations())
        .await
        .map_err(|error| anyhow!("会话基线轮询任务异常结束: {error}"))?;
    startup_step_done(
        "session-baseline",
        stage,
        &format!("total_ms={}", startup_started.elapsed().as_millis()),
    );
    debug_assert!(seeded.is_empty(), "第一次轮询只记基线，不该报变化");
    let refresh_manager = manager.clone();
    let refresh_directory = directory.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(2));
        crate::process_diagnostics::event(
            0,
            "increment.watch",
            "每 2 秒检测库文件/session；无变化每 30 秒输出心跳；变化立即处理",
        );
        let mut round = 0u64;
        loop {
            interval.tick().await;
            round = round.wrapping_add(1);
            let poll_started = Instant::now();
            let polled = {
                let directory = refresh_directory.clone();
                tokio::task::spawn_blocking(move || directory.poll_generations()).await
            };
            let changes = match polled {
                Ok(changes) => changes,
                Err(error) => {
                    crate::process_diagnostics::event(
                        0,
                        "increment.poll.failed",
                        &format!("round={round} error={error}；下一轮重试"),
                    );
                    log::error!("[route-poll] 轮询任务异常结束，下一拍重试：{error}");
                    continue;
                }
            };
            if round % 15 == 1 || !changes.is_empty() {
                crate::process_diagnostics::event(
                    0,
                    "increment.poll",
                    &format!(
                        "round={round} changed_dbnums={:?} elapsed_ms={}；仅检查文件/session，不遍历元素",
                        changes
                            .iter()
                            .map(|change| change.dbnum)
                            .collect::<Vec<_>>(),
                        poll_started.elapsed().as_millis()
                    ),
                );
            }
            for change in changes {
                targeted_model_refresh(&refresh_manager, &change).await;
            }
        }
    });

    let mirror_option = db_option.clone();
    tokio::spawn(async move {
        if !crate::options::store_mode().is_durable() {
            return;
        }
        loop {
            match ensure_store_connected(&mirror_option).await {
                Ok(()) => {
                    if let Err(error) =
                        crate::data_interface::embedded_surql::define_embedded_functions().await
                    {
                        log::error!("mirror schema installation failed: {error:#}");
                    }
                    match crate::data_interface::mirror_spool::MirrorSpool::for_process(
                        &mirror_option.surreal_ns,
                        &mirror_option.project_name,
                        &mirror_option.mdb_name,
                    ) {
                        Ok(spool) => loop {
                            match spool.replay(&SUL_DB).await {
                                Ok(count) if count > 0 => {
                                    log::info!("mirror ready; replayed {count} durable job(s)")
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    log::error!("mirror spool replay degraded: {error:#}")
                                }
                            }
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        },
                        Err(error) => log::error!("mirror spool open failed: {error:#}"),
                    }
                    break;
                }
                Err(error) => {
                    log::warn!("mirror connecting/degraded; core remains ready: {error:#}");
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                }
            }
        }
    });

    if let Some(web_task) = web_task {
        web_task.await??;
        return Ok(());
    }
    std::future::pending::<()>().await;
    Ok(())
}

/// 运行命令行主入口（自动创建运行期增量宿主并按 `data_face` 驱动）。
pub async fn run_cli(db_option: DbOption) -> anyhow::Result<()> {
    let increment = Arc::new(
        crate::data_interface::increment_host::IncrementHost::from_runtime(
            &Default::default(),
            crate::sul_db_link::LinkHandle::process(),
            crate::data_interface::task_registry::TaskRegistry::global(),
        ),
    );
    let base = ProcessBootstrap {
        db_option,
        increment,
        startup_started: Instant::now(),
    };
    let prepared = prepare_ingest_runtime(base).await?;
    run_ingest_runtime(prepared, None, None).await
}

/// 运行完整应用入口（按前置引导 → 运行时准备 → 主循环顺序启动）。
pub async fn run_app(option: Option<DbOptionExt>) -> anyhow::Result<()> {
    let base = prepare_process_bootstrap(option, Default::default(), None)?;
    let prepared = prepare_host_runtime(base).await?;
    prepared.run(None, None).await
}
