use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Once};

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use aios_rule_check::host::{BoxFuture, RuleCheckHost};
use aios_rule_check::types::RoomPanelMap;
use e3d_io::db_element::DbSet;
use parry3d::bounding_volume::Aabb;

pub use aios_rule_check::*;

pub mod delta;
pub mod orchestrator;
pub mod readiness;

struct GenModelRuleCheckHost;

impl RuleCheckHost for GenModelRuleCheckHost {
    fn spatial_tree_state(&self) -> (String, bool) {
        let state = crate::fast_model::spatial_state::current_state();
        (format!("{state:?}"), state.is_ready())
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
