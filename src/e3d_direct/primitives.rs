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
    let permits = remote_io_permits();
    let permit = permits.acquire_owned().await.expect("remote io gate closed");
    let join = tokio::task::spawn_blocking(work);
    let result = join.await;
    drop(permit);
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
    let permits = remote_io_permits();
    let permit = permits.acquire_owned().await.expect("remote io gate closed");
    let join = tokio::task::spawn_blocking(work);
    let result = join.await;
    drop(permit);
    result.map_err(|error| anyhow::anyhow!("远端 I/O 阻塞线程异常退出: {error}"))
}

type RunningBatchProbe = fn(Option<u32>) -> bool;
static RUNNING_BATCH_PROBE: OnceLock<RunningBatchProbe> = OnceLock::new();

pub(crate) fn register_running_batch_probe(probe: RunningBatchProbe) {
    let _ = RUNNING_BATCH_PROBE.set(probe);
}

pub(crate) fn has_running_data_batch(dbnum: Option<u32>) -> bool {
    RUNNING_BATCH_PROBE
        .get()
        .map(|probe| probe(dbnum))
        .unwrap_or(false)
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

#[cfg(test)]
pub(crate) fn running_batch_probe_registered() -> bool { RUNNING_BATCH_PROBE.get().is_some() }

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
