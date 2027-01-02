//! Windows 资源设置。请求中没带的键保留原值，0 仅在硬上限和读取连接数有独立含义。
use serde::{Deserialize, Serialize};

pub const CAP_RESOURCES: &str = "config.resources.v1";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_memory_limit_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_memory_budget_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_enforce: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_root_inflight_max: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry_workers: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_batch_workers: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_read_connections: Option<u32>,
}

/// 容量单位 MiB。未知采样和可用空间为零分开表示。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceAdvice {
    pub registered_sites: u32,
    pub simultaneous_sites: u32,
    pub cores: Option<u32>,
    pub total_mb: Option<u64>,
    pub commit_free_mb: Option<u64>,
    pub share_mb: Option<u64>,
    pub available_mb: Option<u64>,
    pub core_share: u32,
    pub managed_database: bool,
    pub cache_overrides: bool,
    pub legacy_model: bool,
    pub reduced: bool,
    pub recommended: ResourceSettings,
}

/// 只转发健康接口白名单里的数值。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeResources {
    pub budget_bytes: Option<u64>,
    pub enforce: Option<bool>,
    pub level: Option<u64>,
    pub database_budget_bytes: Option<u64>,
    pub database_level: Option<u64>,
    pub model_active_limit: Option<u64>,
    pub model_max: Option<u64>,
    pub geometry_active: Option<u64>,
    pub geometry_max: Option<u64>,
}
