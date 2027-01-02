//! 站点间数据迁移。连接信息只接收一次，计划和任务都不包含凭据。

use serde::{Deserialize, Serialize};

pub const CAP_DB_MIGRATION: &str = "db.migration.v2";

pub const CAP_DB_MIGRATION_VERIFY: &str = "db.migration.verify.v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbMigrationVerify {
    pub job_id: u64,
}

/// 任务写入结束和迁移通过验收是两件事。只有实际检查成功才能置 passed。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbMigrationAcceptance {
    pub checked_at: String,
    pub passed: bool,
    pub message: String,
    pub expected: usize,
    pub matched: usize,
    /// 列表只带摘要，明细见 GET /v1/jobs/<id>。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<DbMigrationCount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub apis: Vec<DbMigrationApi>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbMigrationCount {
    pub name: String,
    pub actual: Option<u64>,
    pub passed: bool,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbMigrationApi {
    pub path: String,
    pub status: Option<u16>,
    pub rows: Option<u64>,
    pub passed: bool,
    pub message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbMigrationConnect {
    pub host: String,
    pub port: u16,
    pub ns: String,
    pub db: String,
    pub user: String,
    pub password: String,
}

#[derive(Serialize, Deserialize)]
pub struct DbMigrationSession {
    pub session: String,
}

#[derive(Serialize, Deserialize)]
pub struct DbMigrationConnected {
    pub schema: u32,
    pub agent_version: String,
    pub session: String,
    pub source: String,
    pub target: String,
    pub writable: bool,
    pub idle_seconds: u64,
}

#[derive(Serialize, Deserialize)]
pub struct DbMigrationPlan {
    pub schema: u32,
    pub agent_version: String,
    pub plan: String,
    pub tables: Vec<DbMigrationTable>,
}

/// None 表示这一侧没有此表。表存在但未能统计时 count 为 None。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbMigrationSide {
    pub kind: String,
    pub count: Option<u64>,
    pub schemafull: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbMigrationTable {
    pub name: String,
    pub category: String,
    pub source: Option<DbMigrationSide>,
    pub target: Option<DbMigrationSide>,
    pub eligible: bool,
    pub selected: bool,
    pub reason: String,
    /// 按名称列出有差异的字段、索引，不回传可能含敏感值的定义原文。
    pub fields: Vec<String>,
    pub indexes: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbMigrationStart {
    #[serde(default)]
    pub backup_and_paused: bool,
    #[serde(default)]
    pub preflight: String,
    pub session: String,
    pub plan: String,
    pub tables: Vec<DbMigrationChoice>,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbMigrationChoice {
    pub name: String,
    pub action: DbMigrationAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbMigrationAction {
    CreateImport,
    ClearImport,
    Skip,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DbMigrationCheck {
    pub session: String,
    pub plan: String,
    pub tables: Vec<DbMigrationChoice>,
}

#[derive(Serialize, Deserialize)]
pub struct DbMigrationChecked {
    pub preflight: String,
    pub files: usize,
    pub reuse: usize,
    pub bytes: u64,
    pub blocked: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbMigrationReport {
    /// 迁移时目标地址、命名空间和数据库的摘要，不含凭据。旧报告缺少此字段。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target_digest: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outstanding: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_file: Option<String>,
    pub tables: Vec<DbMigrationProgress>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbMigrationProgress {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<DbMigrationAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batches: Option<u64>,
    /// v1 历史任务
    pub replace: bool,
    pub total: Option<u64>,
    pub inserted: u64,
    pub replaced: u64,
    pub skipped: u64,
    pub created: bool,
    pub state: DbMigrationState,
    pub message: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DbMigrationState {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    #[serde(other)]
    Unknown,
}
