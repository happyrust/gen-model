use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CAP_DB_LEGACY_EXPORT: &str = "db.legacy_export.v3";

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MirrorCommit {
    #[default]
    NotStarted,
    Unknown,
    RolledBack,
    Committed,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MirrorPhase {
    #[default]
    Checking,
    Staging,
    Committing,
    Verifying,
    Cleanup,
    Finished,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DbLegacyExportState {
    #[default]
    Pending,
    Running,
    Succeeded,
    Cancelled,
    Failed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbLegacyExportPreview {
    pub target: Option<crate::DbMigrationConnect>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DbLegacyExportChoice {
    pub plan: String,
    #[serde(default)]
    pub backup_confirmed: bool,
    #[serde(default)]
    pub writes_paused: bool,
    #[serde(default)]
    pub confirm_trial: bool,
    #[serde(default)]
    pub confirm: bool,
    #[serde(default)]
    pub confirm_cleanup: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DbLegacyExportCancel {
    pub job_id: u64,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct DbLegacyExportTable {
    pub name: String,
    pub group: String,
    pub fields: Vec<String>,
    pub total: Option<u64>,
    pub target_count: u64,
    pub cleared: u64,
    pub staged: u64,
    pub state: DbLegacyExportState,
    pub inserted: u64,
    /// 实际新增的兼容记录（不重复计入源行）。
    pub generated: u64,
    pub verified: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expected_digest: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct DbLegacyExportPlan {
    pub schema: u32,
    pub agent_version: String,
    pub plan: String,
    pub trial: bool,
    pub warnings: Vec<String>,
    pub digest: String,
    pub writable: bool,
    pub source: String,
    pub target: String,
    pub tables: Vec<DbLegacyExportTable>,
    pub excluded: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct DbLegacyExportProgress {
    pub schema: u32,
    pub agent_version: String,
    pub job_id: u64,
    pub trial: bool,
    pub digest: String,
    pub phase: MirrorPhase,
    pub commit: MirrorCommit,
    pub cleanup_pending: bool,
    pub verified: bool,
    pub source: String,
    pub target: String,
    pub state: DbLegacyExportState,
    pub tables: Vec<DbLegacyExportTable>,
    pub message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbLegacyExportRecover {
    pub job_id: u64,
    pub target: crate::DbMigrationConnect,
    #[serde(default)]
    pub confirm: bool,
}

/// 可恢复的脱敏任务记录。目标身份只存摘要，不持久化连接、授权头或预览计划。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct MirrorReceipt {
    pub target_digest: String,
    pub stage: String,
    pub progress: DbLegacyExportProgress,
}
