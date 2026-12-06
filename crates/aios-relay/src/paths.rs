//! 中继目录布局（规范 8.1.1）：全部路径从这里来，显式传给中继各模块。

use std::path::{Path, PathBuf};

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
        let base = PathBuf::from("site").join("work").join("backend").join("relay");
        let paths = RelayPaths::under(&base);
        assert_eq!(paths.sqlite, base.join("relay.sqlite"));
        assert_eq!(paths.archives, base.join("archives"));
        assert_eq!(paths.temp, base.join("temp"));
        assert_eq!(paths.state, base.join("state.json"));
        assert_eq!(paths.config, base.join("relay.toml"));
    }
}
