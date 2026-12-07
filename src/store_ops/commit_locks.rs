use std::sync::Arc;

pub(crate) static DATA_COMMIT_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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

pub(crate) fn try_lock_dbnum_task(
    dbnum: u32,
) -> Result<tokio::sync::OwnedMutexGuard<()>, tokio::sync::TryLockError> {
    dbnum_task_lock(dbnum).try_lock_owned()
}
