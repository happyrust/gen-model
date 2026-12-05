use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use aios_core::RefU64;
use e3d_io::db_element::DbSet;
use parry3d::bounding_volume::Aabb;

use crate::types::RoomPanelMap;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait RuleCheckHost: Send + Sync + 'static {
    fn spatial_tree_state(&self) -> (String, bool);
    fn read_tube_index(&self) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, Aabb>>>;
    fn load_room_panel_map(&self) -> BoxFuture<'_, anyhow::Result<RoomPanelMap>>;
    fn load_element_rooms(
        &self,
        elements: &[RefU64],
    ) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, BTreeSet<String>>>>;
    fn meshes_dir(&self) -> PathBuf;
    fn build_db_set(&self, dbnum: u32) -> BoxFuture<'_, anyhow::Result<Arc<DbSet>>>;
}

static HOST: OnceLock<Arc<dyn RuleCheckHost>> = OnceLock::new();

pub fn register_host(host: Arc<dyn RuleCheckHost>) {
    let _ = HOST.set(host);
}

pub(crate) fn host() -> &'static Arc<dyn RuleCheckHost> {
    HOST.get()
        .expect("aios_rule_check host is not registered; initialize through gen-model bridge")
}
