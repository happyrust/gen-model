//! `state.json`：激活意图（规范 8.1.4）。没有文件 = 从未激活。读不懂也按没有处理。

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::clock::now_rfc3339;
use super::persist;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Active,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntentFile {
    pub version: u32,
    pub intent: Intent,
    pub changed_at: String,
}

/// 读 `state.json`。缺失、读失败、解析失败、`version != 1` 都是 `None`。
pub fn load(path: &Path) -> Option<IntentFile> {
    let bytes = std::fs::read(path).ok()?;
    let parsed: IntentFile = serde_json::from_slice(&bytes).ok()?;
    if parsed.version != 1 {
        log::warn!(
            "[relay-state] {} 的 version={}，按没有意图处理",
            path.display(),
            parsed.version
        );
        return None;
    }
    Some(parsed)
}

pub fn store(path: &Path, intent: Intent) -> std::io::Result<()> {
    let body = IntentFile {
        version: 1,
        intent,
        changed_at: now_rfc3339(),
    };
    let bytes = serde_json::to_vec(&body).map_err(std::io::Error::other)?;
    persist::atomic_write(path, &bytes)
}

/// 自恢复该不该拉起。`Ok(())` = 拉；`Err` 是给人看的原因，不重试。
pub fn resume_decision(intent: Option<Intent>, already_active: bool) -> Result<(), &'static str> {
    if already_active {
        return Err("already_active");
    }
    match intent {
        Some(Intent::Active) => Ok(()),
        Some(Intent::Stopped) => Err("intent_stopped"),
        None => Err("intent_never"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_intents() {
        assert_eq!(resume_decision(Some(Intent::Active), false), Ok(()));
        assert_eq!(
            resume_decision(Some(Intent::Stopped), false),
            Err("intent_stopped")
        );
        assert_eq!(resume_decision(None, false), Err("intent_never"));
        assert_eq!(
            resume_decision(Some(Intent::Active), true),
            Err("already_active")
        );
    }

    #[test]
    fn corrupt_file_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert!(load(&path).is_none());
        std::fs::write(&path, b"not json").unwrap();
        assert!(load(&path).is_none());
        std::fs::write(&path, br#"{"version":2,"intent":"active","changed_at":"t"}"#).unwrap();
        assert!(load(&path).is_none());
        store(&path, Intent::Active).unwrap();
        let loaded = load(&path).expect("写完能读");
        assert_eq!(loaded.intent, Intent::Active);
        assert_eq!(loaded.version, 1);
        assert!(!loaded.changed_at.is_empty());
    }
}
