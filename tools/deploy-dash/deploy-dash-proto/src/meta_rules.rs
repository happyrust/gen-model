//! 元数据规则库线上类型（`schema = 1`）：与 `rs-server/src/meta_rules/model.rs` 对齐。
//!
//! 仅增量加字段，枚举全部带 `#[serde(other)] Unknown` 兜底，结构体使用 camelCase 与 `rs-server` 保持一致。

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSetStatus {
    #[default]
    Active,
    Archived,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleSourceKind {
    ExcelImport,
    #[default]
    Manual,
    Cloned,
    Bootstrap,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdePreSymPolicy {
    PlusPlus,
    #[default]
    Equals,
    SkipInject,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportIssueKind {
    #[default]
    SkippedIncompleteRow,
    NormalizedClassConflict,
    DuplicateReverseDiameter,
    DuplicateAttribute,
    EmptyMaterialCode,
    ExpressionCountFallback,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportStrategy {
    #[default]
    Replace,
    Merge,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleSetMeta {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub status: RuleSetStatus,
    pub revision: u64,
    #[serde(default)]
    pub checksum_sha256: String,
    pub source_kind: RuleSourceKind,
    #[serde(default)]
    pub source_filename: Option<String>,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub dq_material_seeded: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodebookClassRule {
    pub internal_code: String,
    #[serde(default)]
    pub internal_name: String,
    pub datacenter_code: String,
    #[serde(default)]
    pub datacenter_name: String,
    pub ide_pre_sym: IdePreSymPolicy,
    #[serde(default)]
    pub sort_order: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodebookAttrRule {
    pub internal_class_code: String,
    pub internal_attr_code: String,
    #[serde(default)]
    pub internal_attr_name: String,
    pub datacenter_attr_code: String,
    #[serde(default)]
    pub datacenter_attr_name: String,
    #[serde(default)]
    pub sheet_name: Option<String>,
    #[serde(default)]
    pub sort_order: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NominalDiameterRule {
    pub dn_in: String,
    pub dn_mm: String,
    #[serde(default)]
    pub prefer_reverse: bool,
    #[serde(default)]
    pub sort_order: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DqMaterialRule {
    pub item_id: String,
    pub catr_name: String,
    #[serde(default)]
    pub stander_num: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub desc: Option<String>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub unit_en: Option<String>,
    #[serde(default)]
    pub count: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub sort_order: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleBundle {
    pub meta: RuleSetMeta,
    #[serde(default)]
    pub classes: Vec<CodebookClassRule>,
    #[serde(default)]
    pub attrs: Vec<CodebookAttrRule>,
    #[serde(default)]
    pub nominal_diameters: Vec<NominalDiameterRule>,
    #[serde(default)]
    pub dq_materials: Vec<DqMaterialRule>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRowIssue {
    #[serde(default)]
    pub sheet: Option<String>,
    pub row_number: usize,
    pub kind: ImportIssueKind,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreviewReport {
    pub class_count: usize,
    pub attr_count: usize,
    pub dn_count: usize,
    #[serde(default)]
    pub dq_material_count: usize,
    #[serde(default)]
    pub dq_empty_code_count: usize,
    #[serde(default)]
    pub dq_expr_count_rows: usize,
    #[serde(default)]
    pub skipped_rows: Vec<ImportRowIssue>,
    #[serde(default)]
    pub warnings: Vec<ImportRowIssue>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteRuleBinding {
    pub rule_set_id: String,
    pub bound_revision: u64,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleRevisionSummary {
    pub rule_set_id: String,
    pub revision: u64,
    pub action: String,
    pub summary: String,
    pub operator: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleSetSummary {
    pub meta: RuleSetMeta,
    pub class_count: usize,
    pub attr_count: usize,
    pub dn_count: usize,
    #[serde(default)]
    pub dq_material_count: usize,
    pub is_bound: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaRulesStateReply {
    #[serde(default)]
    pub binding: Option<SiteRuleBinding>,
    #[serde(default)]
    pub active_checksum_sha256: String,
    #[serde(default)]
    pub active_loaded_at: String,
    #[serde(default)]
    pub rule_sets: Vec<RuleSetSummary>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassWithAttrsItem {
    pub class_rule: CodebookClassRule,
    #[serde(default)]
    pub attributes: Vec<CodebookAttrRule>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassListReply {
    pub rule_set_id: String,
    pub revision: u64,
    pub total: usize,
    pub page: usize,
    pub limit: usize,
    #[serde(default)]
    pub items: Vec<ClassWithAttrsItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NominalDiameterListReply {
    pub rule_set_id: String,
    pub revision: u64,
    #[serde(default)]
    pub items: Vec<NominalDiameterRule>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DqMaterialListReply {
    pub rule_set_id: String,
    pub revision: u64,
    pub total: usize,
    pub page: usize,
    pub limit: usize,
    #[serde(default)]
    pub items: Vec<DqMaterialRule>,
}
