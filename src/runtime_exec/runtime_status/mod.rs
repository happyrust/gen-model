//! 运行态总览与库清单聚合：收拢 `/health` 与 `/dbnums` 的领域装配、采样预算与共享标注逻辑。

pub mod dbnums;
pub mod health;

pub use dbnums::{
    annotate_exclusion, annotate_model_source, annotate_ref0s, annotate_skeleton_status,
    append_cold_read_through_dbnums, append_cold_read_through_dbnums_with_sizes,
    awaiting_manual_initialization_of, collect_bootstrap_dbnums,
    collect_cold_read_through_dbnums, collect_full_dbnums, skeleton_dbnums,
    skeleton_dbnums_with_sizes,
};
pub use health::{
    HEALTH_SECTION_BUDGET, HealthCensusCache, HealthHttpContext, collect_health,
    health_census_observation, health_census_section, health_status, model_cache_health,
    or_degraded, realtime_history_health, room_feature_status, sampled_health_census,
    storage_version_health, within_health_budget,
};
