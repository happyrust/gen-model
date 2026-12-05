use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Once};

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use aios_rule_check::host::{
    BoxFuture, DbSetProvider, RuleCheckHost, SpatialTreeState as RuleCheckSpatialTreeState,
};
use aios_rule_check::types::{DbnumWatermarkSnapshot, RoomPanelMap};
use e3d_io::db_element::DbSet;
use parry3d::bounding_volume::Aabb;

pub use aios_rule_check::*;

struct GenModelRuleCheckHost;

fn map_spatial_tree_state(
    state: crate::fast_model::spatial_state::SpatialTreeState,
) -> RuleCheckSpatialTreeState {
    use crate::fast_model::spatial_state::SpatialTreeState as HostState;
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
        let state = crate::fast_model::spatial_state::current_state();
        (format!("{state:?}"), state.is_ready())
    }

    fn spatial_tree_status(&self) -> RuleCheckSpatialTreeState {
        map_spatial_tree_state(crate::fast_model::spatial_state::current_state())
    }

    fn read_tube_index(&self) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, Aabb>>> {
        Box::pin(async { crate::fast_model::spatial_tube_index::read_from(&SUL_DB).await })
    }

    fn load_room_panel_map(&self) -> BoxFuture<'_, anyhow::Result<RoomPanelMap>> {
        Box::pin(async {
            let db_option = aios_core::get_db_option();
            crate::fast_model::room_model::load_room_panel_map(db_option).await
        })
    }

    fn load_element_rooms(
        &self,
        elements: &[RefU64],
    ) -> BoxFuture<'_, anyhow::Result<HashMap<RefU64, BTreeSet<String>>>> {
        let elements = elements.to_vec();
        Box::pin(async move {
            let refnos: Vec<RefnoEnum> = elements.iter().copied().map(RefnoEnum::from).collect();
            let history = crate::fast_model::room_model::ElementRoomHistory::load(&refnos).await?;
            Ok(elements
                .iter()
                .map(|&e| (e, history.room_nums_of(RefnoEnum::from(e))))
                .collect())
        })
    }

    fn meshes_dir(&self) -> PathBuf {
        crate::options::meshes_dir()
    }

    fn build_db_set(&self, dbnum: u32) -> BoxFuture<'_, anyhow::Result<Arc<DbSet>>> {
        Box::pin(async move {
            let svc =
                crate::fast_model::e3d_model_service::E3dModelService::from_current().await?;
            svc.build_set(dbnum, None)
        })
    }

    fn is_durable_store(&self) -> bool {
        crate::options::store_mode() != crate::options::StoreMode::Mem
    }

    fn is_read_through(&self) -> bool {
        crate::options::data_face().is_read_through()
    }

    fn list_dbnum_watermarks(&self) -> BoxFuture<'_, anyhow::Result<Vec<DbnumWatermarkSnapshot>>> {
        Box::pin(async {
            let (states, write_states) = tokio::try_join!(
                crate::data_interface::dbnum_state::DbnumState::list_registered(),
                crate::data_interface::write_state::load_all(),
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

struct ServiceDbSetProvider(Arc<crate::fast_model::e3d_model_service::E3dModelService>);

impl DbSetProvider for ServiceDbSetProvider {
    fn build_set(&self, dbnum: u32) -> anyhow::Result<Arc<DbSet>> {
        self.0.build_set(dbnum, None)
    }
}

pub fn ensure_host_registered() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        aios_rule_check::host::register_host(Arc::new(GenModelRuleCheckHost));
    });
}

pub async fn run(ids: Option<Vec<String>>, attrs: Arc<dyn ElementAttributes>) -> RuleCheckResponse {
    ensure_host_registered();
    aios_rule_check::run(ids, attrs).await
}

pub async fn run_with(
    ids: Option<Vec<String>>,
    attrs: Arc<dyn ElementAttributes>,
    options: RunOptions,
) -> RuleCheckResponse {
    ensure_host_registered();
    aios_rule_check::run_with(ids, attrs, options).await
}

pub async fn load_spatial_snapshot(
    rules: &[&'static RuleSpec],
    attrs: Arc<dyn ElementAttributes>,
    load_all_nouns: bool,
) -> Arc<SpatialSnapshot> {
    ensure_host_registered();
    aios_rule_check::load_spatial_snapshot(rules, attrs, load_all_nouns).await
}

pub async fn run_with_snapshot(
    rules: Vec<&'static RuleSpec>,
    warnings: Vec<String>,
    snapshot: Arc<SpatialSnapshot>,
    attrs: Arc<dyn ElementAttributes>,
    options: RunOptions,
) -> RuleCheckResponse {
    ensure_host_registered();
    aios_rule_check::run_with_snapshot(rules, warnings, snapshot, attrs, options).await
}

pub mod readiness {
    use std::path::Path;
    use std::sync::Arc;

    use aios_rule_check::ElementAttributes;
    pub use aios_rule_check::readiness::*;

    pub async fn snapshot_dbnum_watermarks()
    -> anyhow::Result<Vec<aios_rule_check::DbnumWatermarkSnapshot>> {
        super::ensure_host_registered();
        aios_rule_check::readiness::snapshot_dbnum_watermarks().await
    }

    pub async fn collect_readiness_audit(
        attrs: Option<Arc<dyn ElementAttributes>>,
        meshes_dir: &Path,
    ) -> ReadinessAuditReport {
        super::ensure_host_registered();
        aios_rule_check::readiness::collect_readiness_audit(attrs, meshes_dir).await
    }

    pub async fn collect_readiness_audit_with_options(
        attrs: Option<Arc<dyn ElementAttributes>>,
        meshes_dir: &Path,
        allow_while_writing: bool,
    ) -> ReadinessAuditReport {
        super::ensure_host_registered();
        aios_rule_check::readiness::collect_readiness_audit_with_options(
            attrs,
            meshes_dir,
            allow_while_writing,
        )
        .await
    }
}

pub mod orchestrator {
    use std::sync::Arc;

    use aios_rule_check::host::DbSetProvider;
    pub use aios_rule_check::orchestrator::*;

    pub fn store_is_durable() -> bool {
        super::ensure_host_registered();
        aios_rule_check::orchestrator::store_is_durable()
    }

    pub fn db_set_provider(
        service: Arc<crate::fast_model::e3d_model_service::E3dModelService>,
    ) -> Arc<dyn DbSetProvider> {
        Arc::new(super::ServiceDbSetProvider(service))
    }
}

pub mod delta {
    use aios_core::RefU64;
    pub use aios_rule_check::delta::*;

    pub fn changed_refnos_from_incr_result(
        incr: &crate::data_interface::increment_pipeline::IncrResult,
    ) -> Vec<RefU64> {
        aios_rule_check::delta::dedup_valid_changed_refnos(incr.all_changed_refnos())
    }
}

pub mod room {
    use std::collections::{BTreeSet, HashMap};

    use aios_core::RefU64;

    pub use aios_rule_check::room::{
        ElementRoomJson, Item, RoomBlock, RoomBlockJson, RoomSemantics, RoomsJson, RoomsResponse,
        element_aabb, element_items, filter_site_hits, firezone_of, parse_firezone,
    };

    use crate::data_interface::direct_tree::DirectTreeService;

    pub async fn load() -> anyhow::Result<RoomSemantics> {
        super::ensure_host_registered();
        aios_rule_check::room::load().await
    }

    pub async fn rooms_of(elements: &[RefU64]) -> anyhow::Result<HashMap<RefU64, BTreeSet<String>>> {
        super::ensure_host_registered();
        aios_rule_check::room::rooms_of(elements).await
    }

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

pub mod room_rules {
    use std::sync::Arc;

    use aios_rule_check::ElementAttributes;

    pub use aios_rule_check::room_rules::{
        RoomRuleCatalogRow, RoomRuleCheckResponse, RoomRuleConfig, evaluate_rooms,
        room_rules_catalog,
    };

    pub async fn run(
        ids: Option<Vec<String>>,
        attrs: Arc<dyn ElementAttributes>,
    ) -> anyhow::Result<RoomRuleCheckResponse> {
        super::ensure_host_registered();
        aios_rule_check::room_rules::run(ids, attrs).await
    }
}

pub mod attr_rules {
    use std::sync::Arc;

    use aios_core::RefU64;
    use aios_rule_check::ElementAttributes;

    pub use aios_rule_check::attr_rules::{
        AttrRuleCatalogRow, AttrRuleCheckResponse, AttrRuleConfig, attr_rules_catalog,
        evaluate_attrs,
    };

    pub async fn run(
        ids: Option<Vec<String>>,
        scope: Option<Vec<RefU64>>,
        attrs: Arc<dyn ElementAttributes>,
    ) -> AttrRuleCheckResponse {
        super::ensure_host_registered();
        aios_rule_check::attr_rules::run(ids, scope, attrs).await
    }
}
