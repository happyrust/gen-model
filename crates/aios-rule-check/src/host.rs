use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use aios_core::RefU64;
use e3d_io::db_element::DbSet;
use parry3d::bounding_volume::Aabb;

use crate::types::{DbnumWatermarkSnapshot, RoomPanelMap};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `dbnum_write_state` 表示正在写入的约定状态名（供就绪审计与单测共用）。
pub const STATUS_WRITING: &str = "writing";

/// 空间树进程态镜像（供规则校验就绪检查脱离宿主 crate 直接判定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpatialTreeState {
    #[default]
    Uninitialized,
    Loading,
    Ready,
    ReadyEmpty,
    ReplayRequired,
    Rebuilding,
    DegradedReuse,
    DegradedBlocked,
}

impl SpatialTreeState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Uninitialized => "uninitialized",
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::ReadyEmpty => "ready_empty",
            Self::ReplayRequired => "replay_required",
            Self::Rebuilding => "rebuilding",
            Self::DegradedReuse => "degraded_reuse",
            Self::DegradedBlocked => "degraded_blocked",
        }
    }

    pub fn is_ready(self) -> bool { matches!(self, Self::Ready | Self::ReadyEmpty) }
}

/// 按库号按需构造只读 [`DbSet`] 的轻量抽象（由宿主注入，避免依赖 `E3dModelService`）。
pub trait DbSetProvider: Send + Sync {
    fn build_set(&self, dbnum: u32) -> anyhow::Result<Arc<DbSet>>;
}

pub trait RuleCheckHost: Send + Sync + 'static {
    fn spatial_tree_state(&self) -> (String, bool);
    fn spatial_tree_status(&self) -> SpatialTreeState;
    fn read_tube_index(&self) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, Aabb>>>;
    fn load_room_panel_map(&self) -> BoxFuture<'_, anyhow::Result<RoomPanelMap>>;
    fn load_element_rooms(
        &self,
        elements: &[RefU64],
    ) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, BTreeSet<String>>>>;
    /// Resolve a selection into room identities. Name-only adapters must not
    /// silently expand one ambiguous room number into several rooms.
    fn selected_room_ids<'a>(
        &'a self,
        trays: &'a [RefU64],
        rooms: &'a crate::room::RoomSemantics,
        _attrs: &'a dyn crate::ElementAttributes,
    ) -> BoxFuture<'a, anyhow::Result<BTreeSet<String>>> {
        Box::pin(async move {
            let mapping = self.load_element_rooms(trays).await?;
            let mut result = BTreeSet::new();
            for tray in trays {
                let names = mapping.get(tray).ok_or_else(|| anyhow::anyhow!("房间归属响应不完整"))?;
                for name in names {
                    let mut matched = rooms.blocks.iter().filter(|r| &r.room_num == name);
                    let block = matched.next().ok_or_else(|| anyhow::anyhow!("找不到房间 {name}"))?;
                    anyhow::ensure!(matched.next().is_none(), "房间编号不唯一");
                    result.insert(block.room.refno().to_string());
                }
            }
            Ok(result)
        })
    }
    fn meshes_dir(&self) -> PathBuf;
    fn build_db_set(&self, dbnum: u32) -> BoxFuture<'_, anyhow::Result<Arc<DbSet>>>;
    fn is_durable_store(&self) -> bool;
    fn is_read_through(&self) -> bool;
    fn list_dbnum_watermarks(&self) -> BoxFuture<'_, anyhow::Result<Vec<DbnumWatermarkSnapshot>>>;
}

static HOST: OnceLock<Arc<dyn RuleCheckHost>> = OnceLock::new();

pub fn register_host(host: Arc<dyn RuleCheckHost>) {
    let _ = HOST.set(host);
}

pub(crate) fn host() -> &'static Arc<dyn RuleCheckHost> {
    HOST.get()
        .expect("aios_rule_check host is not registered; initialize through gen-model bridge")
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    #[derive(Default)]
    pub(crate) struct InMemoryRuleCheckHost {
        pub tree_status: SpatialTreeState,
        pub read_through: bool,
        pub durable_store: bool,
        pub tube_index: HashMap<RefU64, Aabb>,
        pub room_panel_map: RoomPanelMap,
        pub element_rooms: HashMap<RefU64, BTreeSet<String>>,
        pub meshes_dir: PathBuf,
        pub watermarks: Vec<DbnumWatermarkSnapshot>,
    }

    impl RuleCheckHost for InMemoryRuleCheckHost {
        fn spatial_tree_state(&self) -> (String, bool) {
            (
                self.tree_status.as_str().to_string(),
                self.tree_status.is_ready(),
            )
        }

        fn spatial_tree_status(&self) -> SpatialTreeState {
            self.tree_status
        }

        fn read_tube_index(&self) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, Aabb>>> {
            let map = self.tube_index.clone();
            Box::pin(async move { Ok(map) })
        }

        fn load_room_panel_map(&self) -> BoxFuture<'_, anyhow::Result<RoomPanelMap>> {
            let map = self.room_panel_map.clone();
            Box::pin(async move { Ok(map) })
        }

        fn load_element_rooms(
            &self,
            elements: &[RefU64],
        ) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, BTreeSet<String>>>> {
            let result = elements
                .iter()
                .map(|&e| (e, self.element_rooms.get(&e).cloned().unwrap_or_default()))
                .collect();
            Box::pin(async move { Ok(result) })
        }

        fn meshes_dir(&self) -> PathBuf {
            self.meshes_dir.clone()
        }

        fn build_db_set(&self, dbnum: u32) -> BoxFuture<'_, anyhow::Result<Arc<DbSet>>> {
            Box::pin(async move {
                anyhow::bail!("in-memory test host has no Dabacon file for dbnum={dbnum}")
            })
        }

        fn is_durable_store(&self) -> bool {
            self.durable_store
        }

        fn is_read_through(&self) -> bool {
            self.read_through
        }

        fn list_dbnum_watermarks(&self) -> BoxFuture<'_, anyhow::Result<Vec<DbnumWatermarkSnapshot>>> {
            let rows = self.watermarks.clone();
            Box::pin(async move { Ok(rows) })
        }
    }
}
