//! 落盘窗口登记。`swap_in_place` 用 [`WindowGuard`] 包住最终库文件路径，Drop 时撤掉登记。
//! 文件监视在这窗口里跳过该文件：`increment_manager` 的原生事件和 PollWatcher

use std::collections::HashSet;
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
