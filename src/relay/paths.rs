//! 中继目录布局（规范 8.1.1）：全部路径从这里来，不看进程当前目录。

use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayPaths {
    pub root: PathBuf,
    pub config: PathBuf,
    pub sqlite: PathBuf,
    pub archives: PathBuf,
    pub temp: PathBuf,
    pub state: PathBuf,
}

impl RelayPaths {
    pub fn under(relay_dir: impl Into<PathBuf>) -> Self {
        let root = relay_dir.into();
        Self {
            config: root.join("relay.toml"),
            sqlite: root.join("relay.sqlite"),
            archives: root.join("archives"),
            temp: root.join("temp"),
            state: root.join("state.json"),
            root,
        }
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        std::fs::create_dir_all(&self.archives)?;
        std::fs::create_dir_all(&self.temp)?;
        Ok(())
    }
}

static ACTIVE: RwLock<Option<RelayPaths>> = RwLock::new(None);

pub fn set_active(paths: RelayPaths) {
    *ACTIVE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(paths);
}

pub fn clear_active() {
    *ACTIVE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
}

pub fn active() -> Option<RelayPaths> {
    ACTIVE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 台账 / 文件索引共用的 sqlite。没人 `set_active` 时给一个相对名，调用方应在激活时先设好。
pub fn sqlite_path() -> String {
    active()
        .map(|paths| paths.sqlite.to_string_lossy().into_owned())
        .unwrap_or_else(|| "relay.sqlite".to_string())
}

/// 测试共用这一把锁：`set_active` 是进程全局，并行的 `cargo test` 会互相改掉路径。
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 测试里临时换路径，结束时还原。
pub fn with_active<T>(paths: RelayPaths, body: impl FnOnce() -> T) -> T {
    #[cfg(test)]
    let _guard = test_lock();
    let previous = active();
    set_active(paths);
    let result = body();
    match previous {
        Some(paths) => set_active(paths),
        None => clear_active(),
    }
    result
}

/// `<DbOption.toml 所在目录>/relay`。
pub fn relay_dir_beside(db_option_toml: &Path) -> PathBuf {
    db_option_toml
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("relay")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_lays_out_the_four_files() {
        let paths = RelayPaths::under(r"D:\site\work\backend\relay");
        assert_eq!(paths.sqlite, PathBuf::from(r"D:\site\work\backend\relay\relay.sqlite"));
        assert_eq!(paths.archives, PathBuf::from(r"D:\site\work\backend\relay\archives"));
        assert_eq!(paths.temp, PathBuf::from(r"D:\site\work\backend\relay\temp"));
        assert_eq!(paths.state, PathBuf::from(r"D:\site\work\backend\relay\state.json"));
        assert_eq!(paths.config, PathBuf::from(r"D:\site\work\backend\relay\relay.toml"));
    }
}
