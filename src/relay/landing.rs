//! 落盘窗口登记。`swap_in_place` 前后包住最终库文件路径。
//!
//! 文件监视是否在这窗口里跳过该文件，由 `increment_manager` 查询 [`is_active`]。
//! 比较按路径字符串、不区分大小写（Windows）。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;

static LANDING: std::sync::LazyLock<Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));

fn key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_ascii_lowercase()
}

pub fn begin(path: &Path) {
    LANDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key(path));
}

pub fn end(path: &Path) {
    LANDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(&key(path));
}

pub fn is_active(path: &Path) -> bool {
    LANDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains(&key(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn begin_end_is_case_insensitive() {
        let path = PathBuf::from(r"D:\Proj\ams000\AMS6000_0001");
        begin(&path);
        assert!(is_active(Path::new(r"d:\proj\ams000\ams6000_0001")));
        end(Path::new(r"D:/Proj/ams000/AMS6000_0001"));
        assert!(!is_active(&path));
    }
}
