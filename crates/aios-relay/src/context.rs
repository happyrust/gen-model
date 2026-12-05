//! 一次激活的配置快照。订阅任务经 [`SharedContext`] 读当前值，连接参数没变就不重连。

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use super::config::RelayConfig;
use super::db_index::LocalFileIndex;
use super::paths::RelayPaths;
use super::topics;

/// 决定一条 MQTT 连接长什么样。相等比较就是规范 8.1.5 的六个字段。
#[derive(Clone, Eq)]
pub struct MqttIdentity {
    pub host: String,
    pub port: u16,
    pub location: String,
    pub group_id: String,
    pub project_code: String,
    pub username: String,
    pub password: String,
}

impl PartialEq for MqttIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.host == other.host
            && self.port == other.port
            && self.location == other.location
            && self.group_id == other.group_id
            && self.username == other.username
            && self.password == other.password
    }
}

impl MqttIdentity {
    pub fn from_config(config: &RelayConfig) -> Self {
        Self {
            host: config.broker_host.clone(),
            port: config.broker_port,
            location: config.location.clone(),
            group_id: config.group_id.clone(),
            project_code: config.project_code.clone(),
            username: config.broker_username.clone(),
            password: config.broker_password.clone(),
        }
    }

    /// `role` 取 `pub` 或 `sub`。
    pub fn client_id(&self, role: &str) -> String {
        topics::client_id(&self.group_id, &self.location, role)
    }
}

impl fmt::Debug for MqttIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MqttIdentity")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("location", &self.location)
            .field("group_id", &self.group_id)
            .field("project_code", &self.project_code)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl fmt::Display for MqttIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "collab:{}:{}@{}:{} user={}",
            self.group_id, self.location, self.host, self.port, self.username
        )
    }
}

pub struct RelayContext {
    pub config: Arc<RelayConfig>,
    pub paths: RelayPaths,
    /// `(工程名, 工程根)`，由后端解析后传入。
    pub project_roots: Vec<(String, PathBuf)>,
    pub files: Arc<LocalFileIndex>,
}

impl RelayContext {
    pub fn identity(&self) -> MqttIdentity {
        MqttIdentity::from_config(&self.config)
    }
}

#[derive(Clone)]
pub struct SharedContext(Arc<RwLock<Arc<RelayContext>>>);

impl SharedContext {
    pub fn new(context: Arc<RelayContext>) -> Self {
        Self(Arc::new(RwLock::new(context)))
    }

    pub fn current(&self) -> Arc<RelayContext> {
        self.0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn replace(&self, context: Arc<RelayContext>) {
        *self.0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = context;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_id_and_display_hide_the_password() {
        let identity = MqttIdentity::from_config(&RelayConfig::for_test("scb-main", "site-a"));
        assert_eq!(identity.client_id("pub"), "collab:scb-main:site-a:pub");
        assert_eq!(identity.client_id("sub"), "collab:scb-main:site-a:sub");
        let shown = identity.to_string();
        assert!(shown.contains("user=collab-scb-main"), "{shown}");
        assert!(!shown.contains("test-broker-password"), "{shown}");
        assert!(!format!("{identity:?}").contains("test-broker-password"));

        let mut moved = identity.clone();
        assert_eq!(moved, identity);
        moved.port = 1884;
        assert_ne!(moved, identity);
        let mut password = identity.clone();
        password.password = "other".into();
        assert_ne!(password, identity);
    }
}
