//! 落盘窗口登记。`swap_in_place` 用 [`WindowGuard`] 包住最终库文件路径，Drop 时撤掉登记。
//!
//! 文件监视在这窗口里跳过该文件：`increment_manager` 的原生事件和 PollWatcher
//! 回调在把路径标脏之前查询 [`is_active`]。
//!
//! [`begin`] 与 [`is_active`] 用同一把键：去掉 `\\?\` / `\\?\UNC\` 前缀，转成绝对路径
//! （不要求目标存在，也不访问网络），再统一成反斜杠并按 ASCII 小写比较。
//! 因此大小写、`/` 与 `\`、verbatim 前缀、相对路径和它的绝对形式是同一个文件。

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
    let stripped = strip_verbatim(&path.to_string_lossy().replace('/', "\\"));
    let normalized = std::path::absolute(Path::new(&stripped)).unwrap_or_else(|_| PathBuf::from(&stripped));
    strip_verbatim(&normalized.to_string_lossy().replace('/', "\\")).to_ascii_lowercase()
}

/// `\\?\UNC\server\share` → `\\server\share`，`\\?\C:\...` → `C:\...`。前缀大小写不敏感。
fn strip_verbatim(text: &str) -> String {
    if let Some(rest) = strip_prefix_ignore_ascii_case(text, r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = strip_prefix_ignore_ascii_case(text, r"\\?\") {
        return rest.to_string();
    }
    text.to_string()
}

fn strip_prefix_ignore_ascii_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let prefix_len = prefix.len();
    if text.len() >= prefix_len && text[..prefix_len].eq_ignore_ascii_case(prefix) {
        Some(&text[prefix_len..])
    } else {
        None
    }
}

pub fn begin(path: &Path) {
    let key = key(path);
    with_set(|set| {
        set.insert(key);
    });
}

pub fn end(path: &Path) {
    let key = key(path);
    with_set(|set| {
        set.remove(&key);
    });
}

pub fn is_active(path: &Path) -> bool {
    let key = key(path);
    with_set(|set| set.contains(&key))
}

/// `begin` 到 Drop。键在打开时算好，工作目录中途变化也不会撤错登记。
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
        let key = std::mem::take(&mut self.key);
        if !key.is_empty() {
            with_set(|set| {
                set.remove(&key);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_end_is_case_insensitive() {
        let path = PathBuf::from(r"D:\Proj\ams000\AMS6000_0001");
        begin(&path);
        assert!(is_active(Path::new(r"d:\proj\ams000\ams6000_0001")));
        end(Path::new(r"D:/Proj/ams000/AMS6000_0001"));
        assert!(!is_active(&path));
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

        let rel = PathBuf::from(r"ams000\AMS6543_0002");
        let abs_rel = std::path::absolute(&rel).expect("relative path becomes absolute");
        let guard = WindowGuard::open(Path::new(r"ams000/ams6543_0002"));
        assert!(is_active(&rel));
        assert!(is_active(&abs_rel));
        let verbatim = PathBuf::from(format!(r"\\?\{}", abs_rel.display()));
        assert!(is_active(&verbatim), "verbatim 前缀仍是同一文件: {verbatim:?}");
        drop(guard);
        assert!(!is_active(&rel));
        assert!(!is_active(&abs_rel));
    }
}
