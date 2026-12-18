use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Once};

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use aios_rule_check::host::{BoxFuture, DbSetProvider, RuleCheckHost, SpatialTreeState as RuleCheckSpatialTreeState};
use aios_rule_check::types::{DbnumWatermarkSnapshot, RoomPanelMap};
use e3d_io::db_element::DbSet;
use parry3d::bounding_volume::Aabb;

pub use aios_rule_check::*;

struct GenModelRuleCheckHost;

fn map_spatial_tree_state(state: crate::spatial::state::SpatialTreeState) -> RuleCheckSpatialTreeState {
    use crate::spatial::state::SpatialTreeState as HostState;
    match state {
        HostState::Uninitialized => RuleCheckSpatialTreeState::Uninitialized,
        HostState::Loading => RuleCheckSpatialTreeState::Loading,
        HostState::Ready => RuleCheckSpatialTreeState::Ready,
        HostState::ReadyEmpty => RuleCheckSpatialTreeState::ReadyEmpty,
        HostState::ReplayRequired => RuleCheckSpatialTreeState::ReplayRequired,
        HostState::Rebuilding => RuleCheckSpatialTreeState::Rebuilding,
        HostState::DegradedReuse => RuleCheckSpatialTreeState::DegradedReuse,
        HostState::DegradedBlocked => RuleCheckSpatialTreeState::DegradedBlocked,
    }
}

impl RuleCheckHost for GenModelRuleCheckHost {
    fn spatial_tree_state(&self) -> (String, bool) {
        let state = crate::spatial::state::current_state();
        (format!("{state:?}"), state.is_ready())
    }

    fn spatial_tree_status(&self) -> RuleCheckSpatialTreeState {
        map_spatial_tree_state(crate::spatial::state::current_state())
    }

    fn read_tube_index(&self) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, Aabb>>> {
        Box::pin(async { crate::spatial::tube_index::read_from(&SUL_DB).await })
    }

    fn load_room_panel_map(&self) -> BoxFuture<'_, anyhow::Result<RoomPanelMap>> {
        Box::pin(async {
            let db_option = aios_core::get_db_option();
            crate::room::model::load_room_panel_map(db_option).await
        })
    }

    fn load_element_rooms(
        &self,
        elements: &[RefU64],
    ) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, BTreeSet<String>>>> {
        let elements = elements.to_vec();
        Box::pin(async move {
            let refnos: Vec<RefnoEnum> = elements.iter().copied().map(RefnoEnum::from).collect();
            let history = crate::room::model::ElementRoomHistory::load(&refnos).await?;
            Ok(elements
                .iter()
                .map(|&e| (e, history.room_nums_of(RefnoEnum::from(e))))
                .collect())
        })
    }

    fn selected_room_ids<'a>(
        &'a self,
        trays: &'a [RefU64],
        _rooms: &'a aios_rule_check::room::RoomSemantics,
        attrs: &'a dyn aios_rule_check::ElementAttributes,
    ) -> BoxFuture<'a, anyhow::Result<BTreeSet<String>>> {
        Box::pin(async move {
            let scope = crate::spatial::rooms::resolve_tree_room_scope(None, trays, attrs)
                .await
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            anyhow::ensure!(
                scope.source != "unavailable" && scope.unresolved == 0
                    && scope.library_alignment_current != Some(false),
                "房间归属不可用、未解析或尚未对齐"
            );
            let mut selected = BTreeSet::new();
            for tray in trays {
                let indices = scope.member_rooms.get(tray)
                    .ok_or_else(|| anyhow::anyhow!("桥架房间归属响应不完整"))?;
                for &index in indices {
                    let r = scope.rooms.get(index).ok_or_else(|| anyhow::anyhow!("归属房间索引无效"))?;
                    if r.refno != "unassigned" {
                        selected.insert(r.refno.clone());
                    }
                }
            }
            Ok(selected)
        })
    }

    fn meshes_dir(&self) -> PathBuf { crate::options::meshes_dir() }

    fn build_db_set(&self, dbnum: u32) -> BoxFuture<'_, anyhow::Result<Arc<DbSet>>> {
        Box::pin(async move {
            let svc =
                crate::model::service::E3dModelService::from_current().await?;
            svc.build_set(dbnum, None)
        })
    }

    fn is_durable_store(&self) -> bool { crate::options::store_mode() != crate::options::StoreMode::Mem }

    fn is_read_through(&self) -> bool {
        crate::options::data_face().is_read_through()
    }

    fn list_dbnum_watermarks(&self) -> BoxFuture<'_, anyhow::Result<Vec<DbnumWatermarkSnapshot>>> {
        Box::pin(async {
            let (states, write_states) = tokio::try_join!(
                crate::store_ops::dbnum_state::list_registered(),
                crate::store_ops::write_state::load_all(),
            )?;
            let write_map: BTreeMap<u32, String> = write_states
                .into_iter()
                .map(|ws| (ws.dbnum, ws.status))
                .collect();
            let mut rows: Vec<DbnumWatermarkSnapshot> = states
                .into_iter()
                .map(|s| DbnumWatermarkSnapshot {
                    dbnum: s.dbnum,
                    owner_project: s.owner_project,
                    db_type: s.db_type,
                    initialized: s.initialized,
                    applied_sesno: s.applied_sesno,
                    model_sesno: s.model_sesno,
                    file_latest_sesno: s.file_latest_sesno,
                    write_status: write_map.get(&s.dbnum).cloned(),
                })
                .collect();
            rows.sort_by_key(|r| r.dbnum);
            Ok(rows)
        })
    }
}

struct ServiceDbSetProvider(Arc<crate::model::service::E3dModelService>);

impl DbSetProvider for ServiceDbSetProvider {
    fn build_set(&self, dbnum: u32) -> anyhow::Result<Arc<DbSet>> { self.0.build_set(dbnum, None) }
}

pub fn ensure_host_registered() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        aios_rule_check::host::register_host(Arc::new(GenModelRuleCheckHost));
    });
}

pub mod orchestrator {
    use std::sync::Arc;

    use aios_rule_check::host::DbSetProvider;
    pub use aios_rule_check::orchestrator::*;

    pub fn db_set_provider(
        service: Arc<crate::model::service::E3dModelService>,
    ) -> Arc<dyn DbSetProvider> {
        Arc::new(super::ServiceDbSetProvider(service))
    }
}

pub mod delta {
    use aios_core::RefU64;
    pub use aios_rule_check::delta::*;
}

pub mod room {
    use aios_core::RefU64;

    pub use aios_rule_check::room::*;

    use crate::model_domain::direct_tree::DirectTreeService;

    pub fn find_sites_by_name(service: &DirectTreeService, needle: &str) -> Vec<(RefU64, String)> {
        let Ok(hits) = service.search_names(needle) else {
            return Vec::new();
        };
        let normalized: Vec<(String, RefU64)> = hits
            .into_iter()
            .map(|(name, refno, _dbnum)| (name, refno.refno()))
            .collect();
        filter_site_hits(normalized, |refno| service.noun_of(refno).ok())
    }
}
