use serde::{Deserialize, Serialize};

/// `/v1/info` 的 `caps[]` 标识：代理支持 `GET /v1/rule-check/overview`。
pub const CAP_RULE_CHECK: &str = "rule_check";

/// 规范校验引擎标识（对应 gen-model 4 条目录接口）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleCheckEngineKind {
    Spatial,
    Bran,
    Rooms,
    Attrs,
    #[default]
    #[serde(other)]
    Unknown,
}

impl RuleCheckEngineKind {
    pub const ALL: [Self; 4] = [Self::Spatial, Self::Bran, Self::Rooms, Self::Attrs];

    pub fn label(self) -> &'static str {
        match self {
            Self::Spatial => "空间净距",
            Self::Bran => "BRAN 拓扑",
            Self::Rooms => "房间语义",
            Self::Attrs => "属性与火灾分区",
            Self::Unknown => "未知引擎",
        }
    }

    pub fn endpoint(self) -> &'static str {
        match self {
            Self::Spatial => "/api/v1/rule-check/rules",
            Self::Bran => "/api/v1/rule-check/bran/rules",
            Self::Rooms => "/api/v1/rule-check/rooms/rules",
            Self::Attrs => "/api/v1/rule-check/attrs/rules",
            Self::Unknown => "",
        }
    }
}

/// 单个规范校验引擎目录拉取状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleCheckEngineState {
    Ok,
    Unsupported,
    Offline,
    Disabled,
    Error,
    #[default]
    #[serde(other)]
    Unknown,
}

/// `rule_check.toml` 外置规则配置文件加载状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleCheckConfigState {
    Loaded,
    DefaultOnly,
    MissingExplicit,
    ParseError,
    #[default]
    #[serde(other)]
    Unknown,
}

/// 空间规则等价或跨专业对应说明（gen-model `RuleRelationJson`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckRelation {
    pub kind: String,
    pub peer_id: String,
    pub is_secondary: bool,
    pub note: String,
}

/// 规范校验目录行（汇总 4 条引擎目录接口，只读）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckCatalogRow {
    pub engine: RuleCheckEngineKind,
    pub id: String,
    pub issue: u32,
    pub discipline: String,
    pub title: String,
    pub requirement: String,
    pub unit: String,
    pub threshold_mm: Option<f64>,
    pub precise_refinable: Option<bool>,
    pub relation: Option<RuleCheckRelation>,
}

/// 单个规范校验引擎状态摘要。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckEngineStatus {
    pub engine: RuleCheckEngineKind,
    pub label: String,
    pub endpoint: String,
    pub state: RuleCheckEngineState,
    pub rule_count: usize,
    pub http_status: Option<u16>,
    pub error: Option<String>,
}

/// `rule_check.toml` 查找路径候选项（按 gen-model 查找优先级排序）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckCandidatePath {
    pub source: String,
    pub path: String,
    pub exists: bool,
    pub active: bool,
}

/// `[rooms]` 白名单只读配置摘要。列表字段保持 `Option` 以区分「未配置（沿用内置默认）」与「显式置空 `[]`」。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckRoomsConfigSummary {
    pub electrical_room_numbers: Option<Vec<String>>,
    pub electrical_room_keywords: Option<Vec<String>>,
    pub cabinet_name_suffixes: Option<Vec<String>>,
    pub battery_name_keywords: Option<Vec<String>>,
    pub transformer_name_suffixes: Option<Vec<String>>,
    pub cabinet_row_gap_max_mm: Option<f64>,
    pub cabinet_row_depth_tol_mm: Option<f64>,
    pub exit_min_spacing_mm: Option<f64>,
    pub exit_2_room_len_mm: Option<f64>,
    pub exit_3_room_len_mm: Option<f64>,
    pub door_search_margin_mm: Option<f64>,
}

/// `[scope_naming]` 白名单只读配置摘要。列表字段保持 `Option` 以区分「未配置」与「显式置空 `[]`」。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckScopeNamingSummary {
    pub instrument_site_keywords: Option<Vec<String>>,
    pub instrument_tubing_zone_keywords: Option<Vec<String>>,
    pub instrument_device_zone_keywords: Option<Vec<String>>,
    pub electrical_site_keywords: Option<Vec<String>>,
    pub small_box_zone_keywords: Option<Vec<String>>,
}

/// `rule_check.toml` 发现与解析状态摘要（不含环境变量秘密）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckConfigSummary {
    pub state: RuleCheckConfigState,
    pub explicit: bool,
    pub active_path: Option<String>,
    pub backend_supports_config: Option<bool>,
    pub candidates: Vec<RuleCheckCandidatePath>,
    pub sections: Vec<String>,
    pub warning: Option<String>,
    pub rooms_configured: bool,
    pub rooms_summary: Option<RuleCheckRoomsConfigSummary>,
    pub scope_naming_configured: bool,
    pub scope_naming_summary: Option<RuleCheckScopeNamingSummary>,
}

/// `GET /v1/rule-check/overview` 的完整应答。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckOverviewReply {
    pub schema: u32,
    pub agent_version: String,
    pub at: String,
    pub backend_enabled: bool,
    pub backend_port: Option<u16>,
    pub backend_reachable: bool,
    pub total_rules: usize,
    pub ready_engines: usize,
    pub total_engines: usize,
    pub engines: Vec<RuleCheckEngineStatus>,
    pub rules: Vec<RuleCheckCatalogRow>,
    pub config: RuleCheckConfigSummary,
}

/// 项目级规则严重度覆盖（与 gen-model `governance::RuleSeverity` 对齐）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleCheckSeverity {
    Error,
    Warning,
    Reminder,
    SemiAuto,
    #[default]
    #[serde(other)]
    Unknown,
}

/// 单条规则的项目级覆盖项（#513 M2-3）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckOverride {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<RuleCheckSeverity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// 项目级版本化规则包快照。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckPackRecord {
    pub project: String,
    pub revision: u64,
    pub checksum: String,
    pub active: bool,
    pub overrides: std::collections::BTreeMap<String, RuleCheckOverride>,
    pub actor: String,
    pub comment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback_from_revision: Option<u64>,
    pub created_at: String,
}

/// `GET /v1/rule-check/rule-pack` / `PUT /v1/rule-check/rule-pack` / `POST /v1/rule-check/rule-pack/rollback` 应答。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckPackReply {
    pub schema: u32,
    pub agent_version: String,
    pub at: String,
    pub pack: RuleCheckPackRecord,
}

/// `GET /v1/rule-check/rule-pack/revisions` 应答。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleCheckPackRevisionsReply {
    pub schema: u32,
    pub agent_version: String,
    pub at: String,
    pub project: String,
    pub total: usize,
    pub limit: usize,
    pub offset: usize,
    pub items: Vec<RuleCheckPackRecord>,
}

/// `PUT /v1/rule-check/rule-pack` 请求体（`expected_revision` 必填，禁止缺失回落为 0）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SaveRuleCheckPackRequest {
    pub expected_revision: u64,
    #[serde(default)]
    pub overrides: std::collections::BTreeMap<String, RuleCheckOverride>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub comment: String,
}

/// `POST /v1/rule-check/rule-pack/rollback` 请求体（`expected_revision` 与 `target_revision` 均必填，防止缺字段误回滚至 0）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RollbackRuleCheckPackRequest {
    pub expected_revision: u64,
    pub target_revision: u64,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub comment: String,
}
