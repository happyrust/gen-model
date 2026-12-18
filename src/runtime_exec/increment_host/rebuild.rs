//! 人工重建和生成器核对共用的整库准入。任务交接只依赖队列宿主和源身份。
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, Weak};

use serde::Serialize;
use tokio::sync::Mutex as AsyncMutex;

use super::{DiscoveredBatch, Enqueued, IncrementHost};
use crate::model::generator_identity::generator_fingerprint;
use crate::model::source::SourceVersion;

#[derive(Clone, Debug, Serialize)]
pub struct RequestReceipt {
    pub rebuild_request_id: String,
    pub persistent: bool,
    pub target_sesno: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovered_from_task_id: Option<String>,
    #[serde(skip)]
    pub(crate) revision: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelRebuildReceipt {
    /// 承接整库重建的模型任务或数据窗口（`/tasks/{task_id}`）。
    pub task_id: String,
    pub dbnum: u32,
    pub expected_roots: usize,
    /// `new` 表示独立排队，`merged` 表示已有任务或后继承接。
    pub state: &'static str,
    #[serde(flatten,skip_serializing_if="Option::is_none")]
    pub request: Option<RequestReceipt>,
}

struct ActiveRebuild {
    version: SourceVersion,
    target: i32,
    generator: &'static str,
    task_id: String,
    // 生成器核对只需要任务号，第一次人工请求再枚举预计根数。
    expected_roots: Option<usize>,
    request: Option<RequestReceipt>,
}

impl ActiveRebuild {
    fn matches(&self, version: &SourceVersion, target: i32, generator: &str) -> bool {
        self.version == *version && self.target == target && self.generator == generator
    }

    fn covers_startup(&self, file: &std::path::Path, target: i32, generator: &str) -> bool {
        self.generator == generator && self.target >= target && self.version.file == file
    }

    fn receipt(&self) -> Option<ModelRebuildReceipt> {
        Some(ModelRebuildReceipt {
            task_id: self.task_id.clone(),
            dbnum: self.version.dbnum,
            expected_roots: self.expected_roots?,
            state: "merged",
            request: self.request.clone(),
        })
    }
}

static ACTIVE: LazyLock<Mutex<HashMap<u32, ActiveRebuild>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn active() -> std::sync::MutexGuard<'static, HashMap<u32, ActiveRebuild>> {
    ACTIVE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// 只串行同库的登记，不与 worker 持有的写锁互等。取消或枚举失败时自动释放。
pub(crate) fn admission_lock(dbnum: u32) -> Arc<AsyncMutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<u32, Weak<AsyncMutex<()>>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut locks = LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(lock) = locks.get(&dbnum).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(AsyncMutex::new(()));
    locks.insert(dbnum, Arc::downgrade(&lock));
    lock
}

pub fn active_for_dbnum(dbnum: u32) -> Option<ModelRebuildReceipt> {
    active().get(&dbnum)?.receipt()
}

pub(crate) fn bind_request(dbnum:u32,request:RequestReceipt)->Option<String> {
    let mut map=active();
    let row=map.get_mut(&dbnum)?;
    row.request=Some(request);
    Some(row.task_id.clone())
}

/// Startup can discover a model gap after a recovered full rebuild has
/// already started. Reuse it only for the same library, source and generator.
pub(crate) fn covers_startup(increment: &IncrementHost, found: &DiscoveredBatch) -> bool {
    let task = active().get(&found.dbnum)
        .filter(|entry| entry.covers_startup(&found.path, found.file_latest_sesno, generator_fingerprint()))
        .map(|entry| entry.task_id.clone());
    task.is_some_and(|id| increment.snapshot().iter().any(|row| {
        row.dbnum == found.dbnum && row.task_id == id && row.state == "running"
            && row.model_start_sesno == Some(0) && row.end_sesno >= found.file_latest_sesno
    }))
}

pub(crate) fn any_active() -> bool {
    !active().is_empty()
}

pub(crate) fn is_active(dbnum: u32) -> bool {
    active().contains_key(&dbnum)
}

pub(crate) fn matching_receipt(
    version: &SourceVersion,
    target: i32,
) -> Option<ModelRebuildReceipt> {
    active()
        .get(&version.dbnum)
        .filter(|entry| entry.matches(version, target, generator_fingerprint()))?
        .receipt()
}

/// 同步交接，不能依赖已经结束的行还留在容量受限的注册表中。
/// 新目标可能已占用本库的位置，旧任务只能修改它自己的登记。
pub(crate) fn task_ended(dbnum: u32, task_id: &str, successor: Option<&str>) {
    let mut entries = active();
    let Some(entry) = entries
        .get_mut(&dbnum)
        .filter(|entry| entry.task_id == task_id)
    else {
        return;
    };
    if let Some(next) = successor.filter(|next| !next.is_empty() && *next != task_id) {
        entry.task_id = next.to_owned();
    } else {
        entries.remove(&dbnum);
    }
}

/// 调用者持同库准入锁。登记期间禁止派发或吸收，根枚举和读文件都在活动闸外。
pub(crate) fn enqueue_full(
    increment: &IncrementHost,
    found: &DiscoveredBatch,
    version: SourceVersion,
    expected_roots: Option<usize>,
) -> anyhow::Result<(Enqueued, String)> {
    let _activation = increment.epoch_activation_guard();
    let dbnum = found.dbnum;
    let target = found.file_latest_sesno;
    let generator = generator_fingerprint();
    if let Some(entry) = active().get_mut(&dbnum)
        && entry.matches(&version, target, generator)
    {
        entry.expected_roots = entry.expected_roots.or(expected_roots);
        return Ok((Enqueued::AlreadyCovered, entry.task_id.clone()));
    }
    let outcome = increment.enqueue(found, false);
    let task_id = outcome.info.task_id;
    anyhow::ensure!(
        !task_id.is_empty(),
        "dbnum={dbnum} 没有可承接整库重建的任务"
    );
    active().insert(
        dbnum,
        ActiveRebuild {
            version,
            target,
            generator,
            task_id: task_id.clone(),
            expected_roots,
            request: None,
        },
    );
    Ok((outcome.outcome, task_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_different_generator_target_or_source_needs_its_own_admission() {
        let mut version = SourceVersion {
            dbnum: 8000,
            db_type: "DESI".to_string(),
            file: "design".into(),
            sesno: 90,
            session_time: None,
        };
        let entry = ActiveRebuild {
            version: version.clone(),
            target: 90,
            generator: "gen-1",
            task_id: "active".to_string(),
            expected_roots: Some(10),
            request: None,
        };
        assert!(entry.covers_startup(&version.file, 90, "gen-1"));
        assert!(!entry.covers_startup(&version.file, 91, "gen-1"));
        assert!(!entry.covers_startup(&version.file, 90, "gen-2"));
        assert!(!entry.covers_startup(std::path::Path::new("another"), 90, "gen-1"));
        assert!(entry.matches(&version, 90, "gen-1"));
        assert!(!entry.matches(&version, 91, "gen-1"));
        assert!(!entry.matches(&version, 90, "gen-2"));
        version.file = "replacement".into();
        assert!(!entry.matches(&version, 90, "gen-1"));
    }
}
