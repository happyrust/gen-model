//! 落盘窗口登记。`swap_in_place` 用 [`WindowGuard`] 包住最终库文件路径，Drop 时撤掉登记。
//! 文件监视在这窗口里跳过该文件：`increment_manager` 的原生事件和 PollWatcher

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Weak};
use tokio::sync::{OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static LANDING: std::sync::LazyLock<Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));

fn with_set<T>(body: impl FnOnce(&mut HashSet<String>) -> T) -> T {
    let mut set = LANDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    body(&mut set)
}

fn key(path: &Path) -> String {
    let stripped = strip_verbatim(&path.to_string_lossy().replace('\\', "/"));
    let normalized = std::path::absolute(Path::new(&stripped)).unwrap_or_else(|_| PathBuf::from(&stripped));
    strip_verbatim(&normalized.to_string_lossy().replace('\\', "/")).to_ascii_lowercase()
}

fn strip_verbatim(text: &str) -> String {
    if let Some(rest) = text.get(..8).filter(|s| s.eq_ignore_ascii_case("//?/UNC/")).map(|_| &text[8..]) {
        return format!("//{rest}");
    }
    if let Some(rest) = text.get(..4).filter(|s| s.eq_ignore_ascii_case("//?/")).map(|_| &text[4..]) {
        return rest.to_string();
    }
    text.to_string()
}

// 只在实际读库和最后的原子换入之间协调。下载、校验、其他库均可并行。
type FileLocks = HashMap<String, Weak<RwLock<()>>>;
static FILE_LOCKS: LazyLock<Mutex<FileLocks>> = LazyLock::new(Default::default);

fn file_lock(path: &Path) -> Arc<RwLock<()>> {
    let key = key(path);
    let mut map = FILE_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(lock) = map.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    map.retain(|_, lock| lock.strong_count() > 0);
    let lock = Arc::new(RwLock::new(()));
    map.insert(key, Arc::downgrade(&lock));
    lock
}

pub async fn read_source(path: &Path) -> OwnedRwLockReadGuard<()> {
    file_lock(path).read_owned().await
}

pub(crate) async fn begin_swap(path: &Path) -> OwnedRwLockWriteGuard<()> {
    file_lock(path).write_owned().await
}

pub fn is_active(path: &Path) -> bool {
    let key = key(path);
    with_set(|set| set.contains(&key))
}

/// 键在打开时算好，工作目录中途变化也不会撤错登记。
pub struct WindowGuard {
    key: String,
}

impl WindowGuard {
    pub fn open(path: &Path) -> Self {
        let key = key(path);
        with_set(|set| {
            set.insert(key.clone());
        });
        Self { key }
    }
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        with_set(|set| {
            set.remove(&self.key);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn swap_waits_for_frozen_reader_and_blocks_next_capture_only_on_same_path() {
        let path = Path::new("sample/AMS6101_0001");
        let reader = read_source(path).await;
        let same = file_lock(Path::new("sample/ams6101_0001"));
        assert!(same.try_write().is_err());
        let other = begin_swap(Path::new("sample/ams6102_0001")).await;
        drop(reader);
        let writer = begin_swap(path).await;
        assert!(same.try_read().is_err());
        drop(writer);
        assert!(same.try_read().is_ok());
        drop(other);
    }

    #[test]
    fn window_guard_matches_case_slash_verbatim_and_relative() {
        let abs = PathBuf::from(r"D:\Proj\ams000\AMS6543_0001");
        let guard = WindowGuard::open(&abs);
        assert!(is_active(Path::new(r"d:/proj/ams000/ams6543_0001")));
        assert!(is_active(Path::new(r"\\?\D:\Proj\ams000\AMS6543_0001")));
        drop(guard);
        assert!(!is_active(&abs));
        assert!(!is_active(Path::new(r"d:/proj/ams000/ams6543_0001")));
        let rel = Path::new("ams000").join("AMS6543_0002");
        let abs_rel = std::path::absolute(&rel).expect("relative path becomes absolute");
        let guard = WindowGuard::open(Path::new(r"ams000/AMS6543_0002"));
        assert!(is_active(&rel));
        assert!(is_active(&abs_rel));
        let verbatim = PathBuf::from(format!(r"\\?\{}", abs_rel.display()));
        assert!(is_active(&verbatim), "verbatim 前缀仍是同一文件: {verbatim:?}");
        drop(guard);
        assert!(!is_active(&rel));
        assert!(!is_active(&abs_rel));
    }
}
