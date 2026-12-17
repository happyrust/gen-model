use std::sync::{Arc, OnceLock};

use aios_core::RefnoEnum;
use aios_core::pdms_types::{TOTAL_LOOP_NOUN_NAMES, TOTAL_VERT_NOUN_NAMES};
use surrealdb::sql::Thing;

pub(crate) const RANGE_END: &str = "9999999999";

pub(crate) fn range_of(table: &str, ref0: &str) -> String {
    format!("{table}:{ref0}_0..{ref0}_{RANGE_END}")
}

pub(crate) fn pe_thing_to_refno(value: Thing) -> anyhow::Result<RefnoEnum> {
    let raw = value.to_string();
    let refno = RefnoEnum::from(value);
    anyhow::ensure!(refno.is_valid(), "invalid PE record id: {raw}");
    Ok(refno)
}

pub fn is_loop_container_noun(noun: &str) -> bool {
    let n = noun.trim().to_ascii_uppercase();
    matches!(n.as_str(), "JLDATU" | "PLDATU" | "ENDATU")
        || crate::noun_dict::default_noun_capabilities()
            .get(&n)
            .map(|caps| caps.point)
            .unwrap_or_else(|| {
                TOTAL_LOOP_NOUN_NAMES.contains(&n.as_str())
                    || TOTAL_VERT_NOUN_NAMES.contains(&n.as_str())
            })
}

pub trait CataDbLocator {
    fn contains_dbnum(&self, dbnum: u32) -> bool {
        self.file_of(dbnum).is_some()
    }
    fn dbnum_of_ref0(&self, ref0: u32) -> Option<u32>;
    fn resolve_ref0(&self, ref0: u32) -> anyhow::Result<Option<u32>> {
        Ok(self.dbnum_of_ref0(ref0))
    }
    fn db_type_of(&self, dbnum: u32) -> Option<String>;
    fn file_of(&self, dbnum: u32) -> Option<(String, std::path::PathBuf)>;
}

pub(crate) fn wrap_in_transaction(statements: &[String]) -> Option<String> {
    if statements.is_empty() {
        return None;
    }
    Some(format!(
        "BEGIN TRANSACTION;\n{};\nCOMMIT TRANSACTION;",
        statements.join(";\n")
    ))
}

pub(crate) fn remote_io_permits() -> Arc<tokio::sync::Semaphore> {
    static PERMITS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    PERMITS
        .get_or_init(|| {
            let permits = std::env::var("AIOS_REMOTE_IO_PERMITS")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(16)
                .max(1);
            Arc::new(tokio::sync::Semaphore::new(permits))
        })
        .clone()
}

pub(crate) async fn remote_io<T, F>(work: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let result = run_remote_io(remote_io_permits(), work).await;
    match result {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

pub(crate) async fn try_remote_io<T, F>(work: F) -> anyhow::Result<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    run_remote_io(remote_io_permits(), work)
        .await
        .map_err(|error| anyhow::anyhow!("远端 I/O 阻塞线程异常退出: {error}"))
}

async fn run_remote_io<T, F>(
    permits: Arc<tokio::sync::Semaphore>,
    work: F,
) -> Result<T, tokio::task::JoinError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let permit = permits.acquire_owned().await.expect("remote io gate closed");
    // 丢弃等待者不会停止已提交的阻塞任务，许可随实际 I/O 一起结束。
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
}

/// What the dependency code (the CATA closure) reports while it works. The host registers the
/// sink; until then the notes go nowhere, as they do outside a data task.
#[derive(Clone, Copy)]
pub(crate) struct DependencyProgressSink {
    /// Real work was done at `stage`: the stall clock of the running task restarts.
    pub progress: fn(&str, Option<u32>, Option<String>, u64, u64, u64),
    /// Only "who is being processed" changed.
    pub location: fn(&str, Option<u32>, Option<String>, u64),
}

static DEPENDENCY_PROGRESS_SINK: OnceLock<DependencyProgressSink> = OnceLock::new();

pub(crate) fn register_dependency_progress_sink(sink: DependencyProgressSink) {
    let _ = DEPENDENCY_PROGRESS_SINK.set(sink);
}

type ActiveSourceToken = fn(u32, i32) -> Option<String>;
static ACTIVE_SOURCE_TOKEN: OnceLock<ActiveSourceToken> = OnceLock::new();

/// The host registers who answers [`active_source_token`]. It does so where the dependency
/// progress sink is registered, right before the scope of a data task.
pub(crate) fn register_active_source_token(provider: ActiveSourceToken) {
    let _ = ACTIVE_SOURCE_TOKEN.set(provider);
}

/// The commit token of the frozen source the running data task reads, when that task is for
/// this library and ends at this session. `None` outside a data task.
pub(crate) fn active_source_token(dbnum: u32, end_sesno: i32) -> Option<String> {
    ACTIVE_SOURCE_TOKEN
        .get()
        .and_then(|provider| provider(dbnum, end_sesno))
}

#[cfg(test)]
pub(crate) fn active_source_token_registered() -> bool { ACTIVE_SOURCE_TOKEN.get().is_some() }

/// 一个会话在 E3D 里被写入的时刻（RFC3339，与 old-pdms-io `SessionPageData::get_dt`
/// ADR-020 第 2 项。读第 0 页 + 一页会话页；读不到（会话号缺失、文件被截断等）→ `None`，
pub(crate) fn session_time_rfc3339(
    _project: &str,
    path: &std::path::Path,
    sesno: i32,
) -> Option<String> {
    if sesno <= 0 {
        return None;
    }
    aios_e3d_record::db_file_header::session_at(path, sesno as u32)
        .ok()
        .and_then(|stamp| stamp.rfc3339())
}

#[cfg(test)]
pub(crate) fn dependency_progress_sink_registered() -> bool { DEPENDENCY_PROGRESS_SINK.get().is_some() }

pub(crate) fn note_dependency_progress(
    stage: &str,
    dbnum: Option<u32>,
    path: Option<String>,
    total: u64,
    parsed: u64,
    missing: u64,
) {
    if let Some(sink) = DEPENDENCY_PROGRESS_SINK.get() {
        (sink.progress)(stage, dbnum, path, total, parsed, missing);
    }
}

pub(crate) fn note_dependency_location(stage: &str, dbnum: Option<u32>, path: Option<String>, total: u64) {
    if let Some(sink) = DEPENDENCY_PROGRESS_SINK.get() {
        (sink.location)(stage, dbnum, path, total);
    }
}

/// 显式布尔环境变量的三态解析（2026-08-08 审核 P2-1 确立的纪律，供所有
/// 「只认明确真值」的开关复用；`AIOS_FORCE_SPATIAL_REBUILD` 亦走这里）：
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

/// 读一个测试钩的环境变量，生产保护统一收在这里（T-O-5）：debug 构建（`cargo test` / `cargo run`
/// 默认 profile）照旧只看变量本身；release 构建还要显式设 `AIOS_ALLOW_TEST_HOOKS=1`，否则一律当没设
pub(crate) fn test_hook_var(name: &str) -> Option<String> {
    let allowed = cfg!(debug_assertions)
        || std::env::var_os("AIOS_ALLOW_TEST_HOOKS").is_some_and(|value| value == "1");
    if !allowed {
        return None;
    }
    std::env::var(name).ok()
}

/// 测试钩：`AIOS_TEST_FAIL_ROOTS=24384/24776,24384/23257`。
/// 名单里的根不进入生成器，回执记成失败。没设变量就是空名单；release 构建还要
/// `AIOS_TEST_DELAY_BEFORE_FROZEN_VERIFY` 一样走环境变量。
pub(crate) fn generation_failure_injected(root: &str) -> bool {
    root_named_in_fail_hook(test_hook_var("AIOS_TEST_FAIL_ROOTS").as_deref(), root)
}

pub(crate) fn root_named_in_fail_hook(spec: Option<&str>, root: &str) -> bool {
    spec.is_some_and(|spec| {
        spec.split(',')
            .map(str::trim)
            .any(|name| !name.is_empty() && name == root)
    })
}

#[tokio::test]
async fn cancelling_a_waiter_does_not_release_running_remote_io() {
    let permits = Arc::new(tokio::sync::Semaphore::new(1));
    let (entered, ready) = tokio::sync::oneshot::channel();
    let (resume, blocked) = std::sync::mpsc::channel();
    let task = tokio::spawn(run_remote_io(permits.clone(), move || {
        entered.send(()).unwrap();
        blocked.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    }));
    ready.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(permits.available_permits(), 0);
    resume.send(()).unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        run_remote_io(permits, || ()),
    )
    .await
    .unwrap()
    .unwrap();
}
