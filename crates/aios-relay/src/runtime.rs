//! 中继运行时共享上下文：将实例所属的持久层、冲突簿、进图追踪与配置快照串起来。

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use super::activity::ActivityTracker;
use super::clock::Clock;
use super::config::{MqttIdentity, RelayConfig, RelayPaths};
use super::conflicts::ConflictRegistry;
use super::db_index::LocalFileIndex;
use super::outbound::ManifestCoordinator;
use super::store::RelayStore;
use super::transport::ArchiveTransfer;

#[derive(Clone)]
pub(crate) struct RelayContext {
    pub activation: String,
    pub config: Arc<RelayConfig>,
    pub paths: RelayPaths,
    pub project_roots: Vec<(String, PathBuf)>,
    pub files: Arc<LocalFileIndex>,
    pub store: RelayStore,
    pub conflicts: ConflictRegistry,
    pub activity: ActivityTracker,
    pub manifest: ManifestCoordinator,
    pub clock: Arc<dyn Clock>,
    pub transfer: Arc<dyn ArchiveTransfer>,
}

impl RelayContext {
    pub fn identity(&self) -> MqttIdentity {
        MqttIdentity::from_config(&self.config)
    }

    #[cfg(test)]
    pub fn for_test(config: Arc<RelayConfig>, paths: RelayPaths, project_roots: Vec<(String, PathBuf)>) -> Self {
        let clock: Arc<dyn Clock> = Arc::new(super::clock::SystemClock);
        let store = RelayStore::new(&paths.sqlite);
        Self {
            activation: String::new(),
            config,
            paths,
            project_roots,
            files: Arc::new(LocalFileIndex::default()),
            store,
            conflicts: ConflictRegistry::new(Arc::clone(&clock)),
            activity: ActivityTracker::new(Arc::clone(&clock)),
            manifest: ManifestCoordinator::default(),
            clock,
            transfer: Arc::new(super::transport::HttpCbaTransfer),
        }
    }
}

#[derive(Clone)]
pub(crate) struct SharedContext {
    inner: Arc<RwLock<Arc<RelayContext>>>,
}

impl SharedContext {
    pub fn new(context: Arc<RelayContext>) -> Self {
        Self { inner: Arc::new(RwLock::new(context)) }
    }

    pub fn current(&self) -> Arc<RelayContext> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn replace(&self, next: Arc<RelayContext>) {
        *self
            .inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
    }
}
