//! 属性 / 命名 / 人员通道 / 桥架分层序列 / 火灾分区校验规则（S4 / S5 / S6 / S8 族，GitHub #174）。
//! 落地 **21 条** 表驱动与外置可配置规则：
//! - **人员通道包络（3 条）**：`layout-020`（#191 通道净空障碍）、`layout-027`（#196 PATH 通道宽 ≥600 mm）、
//!   `layout-028`（#197 PATH 通道高 ≥2200 mm）；
//!   `layout-033`（#200 CL6000 支管限用 VM 管座 `CP04E4001-036`）；
//!   `elec-013`（#243 S2 型支吊架方钢端距托臂圆板）、`elec-026`（#269 命名规定可配置表）、
//! 入口：`GET /api/v1/rule-check/attrs/rules` 与 `GET /api/v1/rule-check/attrs/run[?rules=...&refno=...]`。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Instant;

use aios_core::RefU64;
use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use aios_core::room::room::GLOBAL_AABB_TREE;
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::Point;
use serde::{Deserialize, Serialize};

use super::room::{self, Item as RoomItem, RoomSemantics};
use super::{MAX_VIOLATIONS_PER_RULE, UNIT};
use crate::types::{ElementAttributes, aabb_min_distance};

const WORLD_EXTENT: f32 = 1.0e9;
const MEASURE_EPS_MM: f64 = 1.0e-3;

const PIPE_NOUNS: &[&str] = &[
    "TUBE", "TUBI", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "FLAN",
    "FLANGE", "FLBI", "VALV", "GASK", "ATTA", "VTEX", "FIXI", "SEAM", "SCOM",
];
const BEND_NOUNS: &[&str] = &["ELBO", "BEND"];
const BRANCH_FITTING_NOUNS: &[&str] = &["OLET", "TEE", "WELDOLET", "SOCKOLET"];
const CABLE_TRAY_NOUNS: &[&str] = &["CTRAY", "FTUB", "FTUBE", "CABLE", "TRYB", "TRYS"];
const SUPPORT_NOUNS: &[&str] = &["SUPP", "HANG", "HANGER", "ANCI", "REST"];
const WALL_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL", "PANE"];
const EQUI_NOUNS: &[&str] = &["EQUI", "EQUIP"];
const SPEC_VALUE_ELEC: i64 = 2;

// 外置可配置表（不写死在执行器里）

/// 命名规定校验的对象层级（#414）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NamingCheckLevel {
    /// 逐物项查其自身的 `NAME`（缺省，兼容既有外部规定表）。
    #[default]
    Item,
    /// 有 `BRAN` 属主时上移按所属 `BRAN` 的 `NAME` 校验并按 `BRAN` 去重；无 `BRAN` 属主时照查自身。
    OwnerBran,
}

/// 电气命名规定单条配置（#269，可由外部 CNPE 命名规定文件整表覆盖）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamingRuleSpec {
    pub label: String,
    pub nouns: Vec<String>,
    /// 若为 `true`，仅校验所属专业为电气（`spec_value == 2`）的对象。
    #[serde(default)]
    pub require_elec_spec: bool,
    /// 校验层级：缺省按物项自身，`owner_bran` 按所属 `BRAN` 校验并去重（#414）。
    #[serde(default)]
    pub check_at: NamingCheckLevel,
    #[serde(default)]
    pub required_prefix: Option<String>,
    #[serde(default)]
    pub required_separator: Option<String>,
    #[serde(default = "default_min_name_len")]
    pub min_len: usize,
    #[serde(default = "default_max_name_len")]
    pub max_len: usize,
    #[serde(default)]
    pub forbid_whitespace: bool,
}

fn default_min_name_len() -> usize { 4 }
fn default_max_name_len() -> usize { 64 }

/// 桥架安全列/保护组编码映射与互斥表（#277 / #284，不同堆型可自定义）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraySequenceConfig {
    /// 桥架命名标志 → 序列/保护组（如 `CO`/`OR` → `A`，`GR`/`IY` → `B`，`YE`/`BL`/`RE`/`BR` → `I`/`II`/`III`/`IV`）。
    pub code_to_group: Vec<(String, String)>,
    /// 同一支吊架上禁止共架的序列对（无序对）。
    pub mutually_exclusive_pairs: Vec<(String, String)>,
    /// 桥架序列/保护组 → 防火分区末位安全序列字母（#284）。
    pub group_to_firezone_train: Vec<(String, char)>,
}

impl Default for TraySequenceConfig {
    fn default() -> Self {
        Self {
            code_to_group: vec![
                ("PAMS1".into(), "PAMS1".into()),
                ("CO".into(), "A".into()),
                ("OR".into(), "A".into()),
                ("GR".into(), "B".into()),
                ("IY".into(), "B".into()),
                ("YE".into(), "I".into()),
                ("BL".into(), "II".into()),
                ("RE".into(), "III".into()),
                ("BR".into(), "IV".into()),
            ],
            mutually_exclusive_pairs: vec![
                ("A".into(), "B".into()),
                ("I".into(), "II".into()),
                ("I".into(), "IV".into()),
                ("II".into(), "III".into()),
                ("III".into(), "IV".into()),
                ("II".into(), "IV".into()),
                ("A".into(), "II".into()),
                ("A".into(), "IV".into()),
                ("B".into(), "I".into()),
                ("B".into(), "III".into()),
            ],
            group_to_firezone_train: vec![
                ("A".into(), 'A'),
                ("I".into(), 'A'),
                ("III".into(), 'A'),
                ("B".into(), 'B'),
                ("II".into(), 'B'),
                ("IV".into(), 'B'),
            ],
        }
    }
}

impl TraySequenceConfig {
    pub fn resolve_group(&self, name: &str) -> Option<String> {
        let upper = name.to_ascii_uppercase();
        for (code, group) in &self.code_to_group {
            if has_delimited_code(&upper, &code.to_ascii_uppercase()) {
                return Some(group.to_ascii_uppercase());
            }
        }
        None
    }

    pub fn is_mutually_exclusive(&self, a: &str, b: &str) -> bool {
        let ua = a.to_ascii_uppercase();
        let ub = b.to_ascii_uppercase();
        if ua == ub {
            return false;
        }
        self.mutually_exclusive_pairs.iter().any(|(x, y)| {
            let ux = x.to_ascii_uppercase();
            let uy = y.to_ascii_uppercase();
            (ux == ua && uy == ub) || (ux == ub && uy == ua)
        })
    }

    pub fn firezone_train_of(&self, group: &str) -> Option<char> {
        let ug = group.to_ascii_uppercase();
        self.group_to_firezone_train.iter().find_map(|(g, ch)| {
            g.eq_ignore_ascii_case(&ug)
                .then_some(ch.to_ascii_uppercase())
        })
    }
}

/// 扩散性/局部性火灾分区参数表（#282 / #283，全部可自定义）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FireZoneThresholdConfig {
    pub min_tray_width_mm: f64,
    pub adjacent_merge_gap_mm: f64,
    pub horiz_min_len_mm: f64,
    pub horiz_merge_gap_mm: f64,
    pub horiz_min_layers: usize,
    pub horiz_layer_max_dz_mm: f64,
    pub top_layers_exact: Option<usize>,
    pub top_to_ceiling_max_mm: Option<f64>,
    pub vert_min_height_mm: f64,
    pub vert_min_count: usize,
    pub vert_max_spacing_mm: f64,
    pub vert_wall_dist_max_mm: Option<f64>,
}

impl FireZoneThresholdConfig {
    pub fn default_diffusive() -> Self {
        Self {
            min_tray_width_mm: 300.0,
            adjacent_merge_gap_mm: 100.0,
            horiz_min_len_mm: 3000.0,
            horiz_merge_gap_mm: 500.0,
            horiz_min_layers: 4,
            horiz_layer_max_dz_mm: 1500.0,
            top_layers_exact: Some(3),
            top_to_ceiling_max_mm: Some(500.0),
            vert_min_height_mm: 2000.0,
            vert_min_count: 3,
            vert_max_spacing_mm: 200.0,
            vert_wall_dist_max_mm: None,
        }
    }

    pub fn default_localized() -> Self {
        Self {
            min_tray_width_mm: 200.0,
            adjacent_merge_gap_mm: 100.0,
            horiz_min_len_mm: 1000.0,
            horiz_merge_gap_mm: 500.0,
            horiz_min_layers: 3,
            horiz_layer_max_dz_mm: 1500.0,
            top_layers_exact: None,
            top_to_ceiling_max_mm: None,
            vert_min_height_mm: 2000.0,
            vert_min_count: 2,
            vert_max_spacing_mm: 200.0,
            vert_wall_dist_max_mm: Some(100.0),
        }
    }
}

/// 支吊架预埋件类型 → 最小边距表项（电气#38，如 A 形埋件 50 mm、B 类 70 mm，可外置覆盖）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddedPlateMarginEntry {
    pub type_code: String,
    pub min_margin_mm: f64,
}

fn default_embedded_plate_margins() -> Vec<EmbeddedPlateMarginEntry> {
    vec![
        EmbeddedPlateMarginEntry { type_code: "A".into(), min_margin_mm: 50.0, },
        EmbeddedPlateMarginEntry { type_code: "B".into(), min_margin_mm: 70.0, },
    ]
}

fn default_embedded_plate_default_margin_mm() -> f64 { 150.0 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttrRuleConfig {
    #[serde(default = "default_walkway_min_width_mm")]
    pub walkway_min_width_mm: f64,
    #[serde(default = "default_walkway_min_height_mm")]
    pub walkway_min_height_mm: f64,
    #[serde(default = "default_hydrogen_fluid_keywords")]
    pub hydrogen_fluid_keywords: Vec<String>,
    #[serde(default = "default_short_radius_keywords")]
    pub short_radius_keywords: Vec<String>,
    #[serde(default = "default_cl6000_rtext_keywords")]
    pub cl6000_rtext_keywords: Vec<String>,
    #[serde(default = "default_allowed_cl6000_olet_codes")]
    pub allowed_cl6000_olet_codes: Vec<String>,
    #[serde(default = "default_itub_insulation_thickness_mm")]
    pub itub_insulation_thickness_mm: f64,
    #[serde(default = "default_itub_insulation_tol_mm")]
    pub itub_insulation_tol_mm: f64,
    #[serde(default = "default_naming_rules")]
    pub naming_rules: Vec<NamingRuleSpec>,
    #[serde(default = "default_tray_layer_order")]
    pub tray_layer_order: Vec<String>,
    #[serde(default = "default_tray_stack_max_dz_mm")]
    pub tray_stack_max_dz_mm: f64,
    #[serde(default)]
    pub tray_sequence: TraySequenceConfig,
    #[serde(default = "FireZoneThresholdConfig::default_diffusive")]
    pub diffusive_fire: FireZoneThresholdConfig,
    #[serde(default = "FireZoneThresholdConfig::default_localized")]
    pub localized_fire: FireZoneThresholdConfig,
    /// 通风#6（#292）手动按序点选支吊架最大间距阈值（mm，默认 3000 mm）。
    #[serde(default = "default_hvac_support_max_span_mm")]
    pub hvac_support_max_span_mm: f64,
    /// 电气#38（#278）支吊架预埋件类型 → 最小边距配置表（mm）。
    #[serde(default = "default_embedded_plate_margins")]
    pub embedded_plate_margins: Vec<EmbeddedPlateMarginEntry>,
    #[serde(default = "default_embedded_plate_default_margin_mm")]
    pub embedded_plate_default_margin_mm: f64,
}

fn default_hvac_support_max_span_mm() -> f64 { 3000.0 }

fn default_walkway_min_width_mm() -> f64 { 600.0 }
fn default_walkway_min_height_mm() -> f64 { 2200.0 }
fn default_hydrogen_fluid_keywords() -> Vec<String> { vec!["H2".into(), "氢".into(), "HYDROGEN".into()] }
fn default_short_radius_keywords() -> Vec<String> { vec!["SR".into(), "1D".into(), "SHORT".into(), "短半径".into()] }
fn default_cl6000_rtext_keywords() -> Vec<String> { vec!["CL6000".into()] }
fn default_allowed_cl6000_olet_codes() -> Vec<String> { vec!["CP04E4001-036".into()] }
fn default_itub_insulation_thickness_mm() -> f64 { 40.0 }
fn default_itub_insulation_tol_mm() -> f64 { 0.5 }
fn default_tray_layer_order() -> Vec<String> { vec!["MV".into(), "LV".into(), "C".into(), "M".into()] }
fn default_tray_stack_max_dz_mm() -> f64 { 1500.0 }
fn default_naming_rules() -> Vec<NamingRuleSpec> {
    vec![
        NamingRuleSpec {
            label: "电气设备命名".into(),
            nouns: EQUI_NOUNS.iter().map(|s| (*s).to_string()).collect(),
            require_elec_spec: true,
            check_at: NamingCheckLevel::Item,
            required_prefix: Some("/".into()),
            required_separator: None,
            min_len: 4,
            max_len: 64,
            forbid_whitespace: true,
        },
        NamingRuleSpec {
            label: "电缆桥架命名".into(),
            nouns: CABLE_TRAY_NOUNS.iter().map(|s| (*s).to_string()).collect(),
            require_elec_spec: false,
            check_at: NamingCheckLevel::OwnerBran,
            required_prefix: Some("/".into()),
            required_separator: Some("-".into()),
            min_len: 4,
            max_len: 64,
            forbid_whitespace: true,
        },
        NamingRuleSpec {
            label: "电气支吊架命名".into(),
            nouns: SUPPORT_NOUNS.iter().map(|s| (*s).to_string()).collect(),
            require_elec_spec: true,
            check_at: NamingCheckLevel::Item,
            required_prefix: Some("/".into()),
            required_separator: None,
            min_len: 4,
            max_len: 64,
            forbid_whitespace: true,
        },
    ]
}

impl Default for AttrRuleConfig {
    fn default() -> Self {
        Self {
            walkway_min_width_mm: default_walkway_min_width_mm(),
            walkway_min_height_mm: default_walkway_min_height_mm(),
            hydrogen_fluid_keywords: default_hydrogen_fluid_keywords(),
            short_radius_keywords: default_short_radius_keywords(),
            cl6000_rtext_keywords: default_cl6000_rtext_keywords(),
            allowed_cl6000_olet_codes: default_allowed_cl6000_olet_codes(),
            itub_insulation_thickness_mm: default_itub_insulation_thickness_mm(),
            itub_insulation_tol_mm: default_itub_insulation_tol_mm(),
            naming_rules: default_naming_rules(),
            tray_layer_order: default_tray_layer_order(),
            tray_stack_max_dz_mm: default_tray_stack_max_dz_mm(),
            tray_sequence: TraySequenceConfig::default(),
            diffusive_fire: FireZoneThresholdConfig::default_diffusive(),
            localized_fire: FireZoneThresholdConfig::default_localized(),
            hvac_support_max_span_mm: default_hvac_support_max_span_mm(),
            embedded_plate_margins: default_embedded_plate_margins(),
            embedded_plate_default_margin_mm: default_embedded_plate_default_margin_mm(),
        }
    }
}

// 规则目录（21 条）

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrRuleKind {
    WalkwayClearance,
    WalkwayMinWidth,
    WalkwayMinHeight,
    HydrogenPipeRestrictions,
    Cl6000BranchFittingRestriction,
    ItubInsulationConsistency,
    ItubInsulationThickness40,
    ElectricalNamingConvention,
    CableTrayLayerOrder,
    CableTraySupportSequenceExclusion,
    DiffusiveFireZone,
    LocalizedFireZone,
    CableTrayFirezoneTrainMatch,
    HvacOrderedSupportSpacing,
    InstOperatorMaintenanceSpace,
    VerticalLadderDiscClearance,
    S2SupportBoxBeamEndDistance,
    SupportEmbeddedPlateMargins,
    EmptyVvOpeningHeightAboveFloor,
    EmptyVvOpeningRequiresMesh,
    HvacValveDedicatedSupport,
}

#[derive(Debug, Clone, Copy)]
pub struct AttrRuleSpec {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub kind: AttrRuleKind,
}

impl AttrRuleSpec {
    pub const fn new(id: &'static str, issue: u32, discipline: &'static str, title: &'static str, requirement: &'static str, kind: AttrRuleKind) -> Self { Self { id, issue, discipline, title, requirement, kind } }
}

pub static ATTR_RULES: &[AttrRuleSpec] = &[
    AttrRuleSpec::new("layout-020", 191, "布置", "人员通道的净空校验（交互选集 / PATH SITE）", "通道包络 BOX 内不得有障碍物", AttrRuleKind::WalkwayClearance),
    AttrRuleSpec::new("layout-027", 196, "布置", "人员通道宽度", "≥600 mm（PATH SITE 下 BOX 的 min(X, Y)）", AttrRuleKind::WalkwayMinWidth),
    AttrRuleSpec::new("layout-028", 197, "布置", "人员通道高度", "≥2200 mm（PATH SITE 下 BOX 的 Z）", AttrRuleKind::WalkwayMinHeight),
    AttrRuleSpec::new("layout-030", 199, "布置", "介质为氢气的管道布置要求", "避免短半径弯头；禁止承插焊 SW", AttrRuleKind::HydrogenPipeRestrictions),
    AttrRuleSpec::new("layout-033", 200, "布置", "三个等级管道（CL6000）接支管接头限制", "禁用单头承插，限用 VM 非标管座 CP04E4001-036", AttrRuleKind::Cl6000BranchFittingRestriction),
    AttrRuleSpec::new("inst-031", 229, "仪控", "保温检查：工艺管道不保温则其引出的仪表管不保温", "上下游 BRAN INSU 属性一致", AttrRuleKind::ItubInsulationConsistency),
    AttrRuleSpec::new("inst-032", 230, "仪控", "保温仪表管线保温层厚度", "=40 mm", AttrRuleKind::ItubInsulationThickness40),
    AttrRuleSpec::new("elec-026", 269, "电气", "电气设备、电缆桥架及支吊架的命名规定校验", "符合外置命名规定表", AttrRuleKind::ElectricalNamingConvention),
    AttrRuleSpec::new("elec-035", 276, "电气", "多层电缆桥架分层布置的类型排列顺序", "从上到下：MV、LV、C、M", AttrRuleKind::CableTrayLayerOrder),
    AttrRuleSpec::new("elec-036", 277, "电气", "同一支吊架上电缆桥架的序列互斥", "符合外置序列互斥表（A/B、I/II/IV 等禁同架）", AttrRuleKind::CableTraySupportSequenceExclusion),
    AttrRuleSpec::new("elec-042", 282, "电气", "扩散性火灾分区判定与标注", "满足参数阈值组合即判为扩散性火灾分区（红色高亮）", AttrRuleKind::DiffusiveFireZone),
    AttrRuleSpec::new("elec-043", 283, "电气", "局部性火灾分区判定与标注", "满足参数阈值组合即判为局部性火灾分区（黄色高亮）", AttrRuleKind::LocalizedFireZone),
    AttrRuleSpec::new("elec-044", 284, "电气", "电缆桥架序列与防火分区序列一致性", "桥架序列与房间 :Firezone 末位字母一致", AttrRuleKind::CableTrayFirezoneTrainMatch),
    AttrRuleSpec::new("hvac-006", 292, "通风", "支吊架间距检测（手动按序点选工具）", "按选定顺序逐对测距并标注方向不一致", AttrRuleKind::HvacOrderedSupportSpacing),
    AttrRuleSpec::new("inst-020", 220, "仪控", "仪表或小三箱人员检修最小操作空间（2-3 人）", "≥1.5×1.0 m、高 2.0 m（沿 P80/操作面，不考虑后空间）", AttrRuleKind::InstOperatorMaintenanceSpace),
    AttrRuleSpec::new("elec-012", 242, "电气", "竖梯圆板中心距孔洞或墙体边缘最小距离", "≥200 mm（Riser R1/R2/R3 圆板中心）", AttrRuleKind::VerticalLadderDiscClearance),
    AttrRuleSpec::new("elec-013", 243, "电气", "S2 型支吊架方钢底/顶部与最下/最上托臂圆板距离", "≤100 mm", AttrRuleKind::S2SupportBoxBeamEndDistance),
    AttrRuleSpec::new("elec-038", 278, "电气", "支吊架预埋件距孔洞或墙体边缘最小距离", "按埋件类型配置表（A 类 ≥50 mm、B 类 ≥70 mm、默认 ≥150 mm）", AttrRuleKind::SupportEmbeddedPlateMargins),
    AttrRuleSpec::new("hvac-008", 294, "通风", "编号 VV 且孔洞内无物项的结构孔洞距地面高度", "≥2000 mm", AttrRuleKind::EmptyVvOpeningHeightAboveFloor),
    AttrRuleSpec::new("hvac-022", 305, "通风", "转送风口（VV 编号且无物项孔洞）应设置 MESH 风口", "孔洞 51 mm 范围内须有含 MESH 的 BRAN", AttrRuleKind::EmptyVvOpeningRequiresMesh),
    AttrRuleSpec::new("hvac-028", 306, "通风", "防火阀 VAF、隔离阀 VAI、止回阀 VAN 设置单独支架", "阀门包围盒外扩 10 mm 内须有支架", AttrRuleKind::HvacValveDedicatedSupport),
];

pub type AttrRuleCatalogRow = crate::types::SimpleRuleCatalogRow;

pub fn attr_rules_catalog() -> Vec<AttrRuleCatalogRow> {
    ATTR_RULES
        .iter()
        .map(|r| AttrRuleCatalogRow {
            id: r.id,
            issue: r.issue,
            discipline: r.discipline,
            title: r.title,
            requirement: r.requirement,
            unit: UNIT,
        })
        .collect()
}

pub fn select_attr_rules(ids: Option<&[String]>) -> (Vec<&'static AttrRuleSpec>, Vec<String>) {
    crate::types::select_rules_by_id(ATTR_RULES, ids, |r| r.id)
}

// 响应 JSON

/// Per-trigger facts from the evaluator. The legacy detail stays readable
/// without requiring clients to parse localized prose.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FireZoneEvidence {
    pub condition: String,
    pub refnos: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttrViolationJson {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<FireZoneEvidence>,
    pub source_refno: String,
    pub source_noun: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_refno: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room_num: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measured_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold_mm: Option<f64>,
    /// 火灾分区高亮颜色标注（#282 `"red"`，#283 `"yellow"`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highlight_color: Option<&'static str>,
    pub highlight_refnos: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct AttrRuleResultJson {
    #[serde(flatten)]
    pub assessment: crate::coverage::Assessment,
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub checked_items: usize,
    pub violation_total: usize,
    pub violations: Vec<AttrViolationJson>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct AttrRuleCheckResponse {
    pub tree_state: String,
    pub rules_run: usize,
    pub results: Vec<AttrRuleResultJson>,
    pub elapsed_ms: u128,
    pub warnings: Vec<String>,
}

// 通用辅助函数

fn jgobjbase_of(refno: RefU64, attrs: &dyn ElementAttributes) -> Option<String> {
    attrs
        .attr_string_of(refno, ":JGOBJBASE")
        .or_else(|| attrs.attr_string_of(refno, "JGOBJBASE"))
}

fn is_solid_opening_entry(entry: &RoomItem, attrs: &dyn ElementAttributes) -> bool {
    const DIRECT_OPENING_NOUNS: &[&str] = &["HOLE", "OPEN", "SLH", "NBOX", "NCYL", "NXTR"];
    const SOLID_FITTING_NOUNS: &[&str] = &["PFIT", "FIXING", "FIXI", "FITT", "SBFI"];
    if DIRECT_OPENING_NOUNS.contains(&entry.noun.as_str()) {
        return true;
    }
    if !SOLID_FITTING_NOUNS.contains(&entry.noun.as_str()) {
        return false;
    }
    let text = [
        attrs.name_of(entry.refno),
        jgobjbase_of(entry.refno, attrs),
        attrs.attr_string_of(entry.refno, "DESC"),
        attrs.attr_string_of(entry.refno, "STEXT"),
    ]
    .into_iter().flatten().collect::<Vec<_>>().join(" ");
    let u = text.to_ascii_uppercase();
    text.contains("孔洞")
        || text.contains("门洞")
        || text.contains("套管")
        || u.contains("HOLE")
        || u.contains("OPEN")
        || u.contains("SLEEVE")
}

fn resolve_embedded_plate_type(
    item: &RoomItem,
    jgobjbase: Option<&str>,
    desc: Option<&str>,
    attrs: &dyn ElementAttributes,
) -> Option<String> {
    if let Some(pt) = attrs
        .attr_string_of(item.refno, "PLATE_TYPE")
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
    {
        return Some(pt);
    }
    // CNPE 2016 项目埋件 UDA 格式：`标准埋件（P）|A|矩形|600*600*25` / `非标埋件（N）|Y2|矩形|700*500*25`
    if let Some(jg) = jgobjbase
        && jg.contains("埋件")
        && let Some(code) = jg.split('|').nth(1).map(str::trim)
        && !code.is_empty()
    {
        return Some(code.to_ascii_uppercase());
    }
    if let Some(d) = desc.map(str::trim)
        && !d.is_empty()
        && d.len() <= 4
        && d.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Some(d.to_ascii_uppercase());
    }
    attrs
        .attr_string_of(item.refno, "TYPE")
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty() && s != item.noun.as_str())
}

/// 若预埋件 `plate` 贴附/嵌入于竖向宿主墙 `wall`（非地面水平埋件且与墙表面接触 ≤5 mm），
/// 返回预埋件四边到该宿主墙上下标高边与水平端边的最小面内边距（mm）；不属于该墙宿主面时返回 `None`。
fn host_wall_edge_margin_mm(plate: &Aabb, wall: &RoomItem) -> Option<f64> {
    const HOST_CONTACT_TOL_MM: f32 = 5.0;
    const MAX_FLAT_WALL_THICK_MM: f32 = 1500.0;

    if aabb_min_distance(plate, &wall.aabb) > HOST_CONTACT_TOL_MM {
        return None;
    }
    let p_dx = (plate.maxs.x - plate.mins.x).max(0.0);
    let p_dy = (plate.maxs.y - plate.mins.y).max(0.0);
    let p_dz = (plate.maxs.z - plate.mins.z).max(0.0);
    // 水平楼板埋件（Z 向仅为板厚，如 700×500×25）嵌在楼板内，不属于竖墙面埋件
    if p_dz < p_dx.min(p_dy) * 0.4 {
        return None;
    }

    let w = &wall.aabb;
    let w_dx = (w.maxs.x - w.mins.x).max(0.0);
    let w_dy = (w.maxs.y - w.mins.y).max(0.0);
    let w_dz = (w.maxs.z - w.mins.z).max(0.0);
    if w_dz <= 100.0
        || plate.mins.z < w.mins.z - HOST_CONTACT_TOL_MM
        || plate.maxs.z > w.maxs.z + HOST_CONTACT_TOL_MM
    {
        return None;
    }

    let z_margin = ((plate.mins.z - w.mins.z).max(0.0)).min((w.maxs.z - plate.maxs.z).max(0.0)) as f64;

    let min_xy = w_dx.min(w_dy);
    let max_xy = w_dx.max(w_dy);
    if min_xy <= MAX_FLAT_WALL_THICK_MM && max_xy > min_xy * 1.5 {
        let horiz_margin = if w_dx >= w_dy {
            ((plate.mins.x - w.mins.x).max(0.0)).min((w.maxs.x - plate.maxs.x).max(0.0)) as f64
        } else {
            ((plate.mins.y - w.mins.y).max(0.0)).min((w.maxs.y - plate.maxs.y).max(0.0)) as f64
        };
        Some(z_margin.min(horiz_margin))
    } else if wall.noun == "STWALL" {
        let dx_end = ((plate.mins.x - w.mins.x).max(0.0)).min((w.maxs.x - plate.maxs.x).max(0.0)) as f64;
        let dy_end = ((plate.mins.y - w.mins.y).max(0.0)).min((w.maxs.y - plate.maxs.y).max(0.0)) as f64;
        Some(z_margin.min(dx_end.hypot(dy_end)))
    } else {
        Some(z_margin)
    }
}

fn is_mds_support_container(
    container_ref: RefU64,
    container_name: &str,
    attrs: &dyn ElementAttributes,
    cache: &mut HashMap<RefU64, bool>,
) -> bool {
    if let Some(&cached) = cache.get(&container_ref) {
        return cached;
    }
    let uname = container_name.trim().to_ascii_uppercase();
    let is_supp = uname.contains("SUPP")
        || uname.starts_with("/MDS/")
        || attrs
            .attr_string_of(container_ref, "PURP")
            .is_some_and(|p| p.trim().eq_ignore_ascii_case("SUPP"));
    cache.insert(container_ref, is_supp);
    is_supp
}

fn is_hvac_support_entry(
    entry: &RoomItem,
    attrs: &dyn ElementAttributes,
    container_cache: &mut HashMap<RefU64, bool>,
    item_cache: &mut HashMap<RefU64, bool>,
) -> bool {
    const DIRECT_SUPPORT_NOUNS: &[&str] = &[
        "SUPP", "HANG", "HANGER", "ANCI", "REST", "SUPPO", "SUPC", "SNUB", "PCLA",
    ];
    const MDS_MEMBER_NOUNS: &[&str] = &[
        "SCTN", "GENSEC", "PANE", "BOX", "CYLI", "EXTR", "SUBS", "FIXI", "FIXING", "FITT",
    ];
    if let Some(&cached) = item_cache.get(&entry.refno) {
        return cached;
    }
    let matched = if DIRECT_SUPPORT_NOUNS.contains(&entry.noun.as_str()) {
        true
    } else if entry.noun == "ATTA" {
        attrs
            .name_of(entry.refno)
            .is_some_and(|n| n.to_ascii_uppercase().contains("SUPP"))
    } else if MDS_MEMBER_NOUNS.contains(&entry.noun.as_str()) {
        ["STRU", "ZONE", "SITE"].iter().any(|anc_noun| {
            attrs
                .ancestor_of_noun(entry.refno, anc_noun)
                .is_some_and(|(anc_ref, anc_name)| {
                    is_mds_support_container(anc_ref, &anc_name, attrs, container_cache)
                })
        })
    } else {
        false
    };
    item_cache.insert(entry.refno, matched);
    matched
}

fn has_delimited_code(text_upper: &str, code: &str) -> bool {
    let bytes = text_upper.as_bytes();
    let code_bytes = code.as_bytes();
    if code_bytes.is_empty() || bytes.len() < code_bytes.len() {
        return false;
    }
    for start in 0..=bytes.len() - code_bytes.len() {
        if &bytes[start..start + code_bytes.len()] != code_bytes {
            continue;
        }
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphabetic();
        let end = start + code_bytes.len();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

fn attr_with_bran_fallback(refno: RefU64, keys: &[&str], attrs: &dyn ElementAttributes) -> Option<String> {
    for &key in keys {
        if let Some(v) = attrs.attr_string_of(refno, key)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
    }
    if let Some(bran) = attrs.branch_root_of(refno)
        && bran != refno
    {
        for &key in keys {
            if let Some(v) = attrs.attr_string_of(bran, key)
                && !v.trim().is_empty()
            {
                return Some(v);
            }
        }
    }
    None
}

#[cfg(test)]
fn effective_insulation_mm(refno: RefU64, attrs: &dyn ElementAttributes) -> f32 {
    super::geometry::resolve_effective_insulation_mm(refno, None, attrs)
}

fn is_itub_item(refno: RefU64, attrs: &dyn ElementAttributes, cfg: &super::ScopeNamingConfig) -> bool {
    super::is_instrument_tubing_refno_with_config(refno, attrs.branch_root_of(refno), attrs, cfg)
}

fn is_room_volume_pane(cand: &RoomItem, attrs: &dyn ElementAttributes) -> bool {
    cand.noun == "PANE"
        && attrs
            .ancestor_of_noun(cand.refno, "SBFR")
            .is_some_and(|(_, n)| n.to_ascii_uppercase().contains("VOLU"))
}

fn positive_attr_f64(refno: RefU64, keys: &[&str], attrs: &dyn ElementAttributes) -> Option<f64> {
    keys.iter().find_map(|k| {
        attrs
            .attr_string_of(refno, k)
            .and_then(|raw| raw.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
    })
}

fn walkway_local_width_height_mm(wb: &RoomItem, attrs: &dyn ElementAttributes) -> (f64, f64) {
    let ext = wb.aabb.extents();
    let width = match (
        positive_attr_f64(wb.refno, &["XLEN", "XLENGTH"], attrs),
        positive_attr_f64(wb.refno, &["YLEN", "YLENGTH"], attrs),
    ) {
        (Some(x), Some(y)) => x.min(y),
        _ => (ext.x.min(ext.y)) as f64,
    };
    let height = positive_attr_f64(wb.refno, &["ZLEN", "ZLENGTH"], attrs).unwrap_or(ext.z as f64);
    (width, height)
}

fn has_socket_weld_marker(item_refno: RefU64, attrs: &dyn ElementAttributes) -> bool {
    let conn_text = [
        attrs.attr_string_of(item_refno, "ACONN"),
        attrs.attr_string_of(item_refno, "LCONN"),
        attrs.attr_string_of(item_refno, "P3_CONN"),
        attrs.attr_string_of(item_refno, "CONN"),
        attrs.attr_string_of(item_refno, "SPREF"),
        attrs.attr_string_of(item_refno, "SPSP"),
        attrs.attr_string_of(item_refno, ":MDSComment"),
        attrs.attr_string_of(item_refno, "STEXT"),
        attrs.attr_string_of(item_refno, "DESC"),
    ]
    .into_iter().flatten().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
    has_delimited_code(&conn_text, "SW")
        || conn_text.contains("SWF")
        || conn_text.contains("SWM")
        || conn_text.contains("SOCK")
}

fn is_walkway_box(item: &RoomItem, scope: Option<&HashSet<RefU64>>, attrs: &dyn ElementAttributes) -> bool {
    if item.noun != "BOX" {
        return false;
    }
    if let Some(scope_set) = scope {
        if scope_set.contains(&item.refno) {
            return true;
        }
        if attrs
            .ancestor_of_noun(item.refno, "ZONE")
            .is_some_and(|(r, _)| scope_set.contains(&r))
            || attrs
                .ancestor_of_noun(item.refno, "SITE")
                .is_some_and(|(r, _)| scope_set.contains(&r))
        {
            return true;
        }
        return false;
    }
    attrs
        .ancestor_of_noun(item.refno, "SITE")
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("PATH"))
}

fn tray_owner_bran(refno: RefU64, attrs: &dyn ElementAttributes) -> Option<RefU64> {
    attrs
        .branch_root_of(refno)
        .or_else(|| attrs.ancestor_of_noun(refno, "BRAN").map(|(r, _)| r))
}

fn tray_effective_name(refno: RefU64, attrs: &dyn ElementAttributes) -> String {
    let own = attrs.name_of(refno).unwrap_or_default();
    let bran_name = tray_owner_bran(refno, attrs)
        .and_then(|b| attrs.name_of(b))
        .unwrap_or_default();
    format!("{own} {bran_name}")
}

fn check_naming_spec(name: &str, spec: &NamingRuleSpec) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Some("缺少 NAME".into());
    }
    if trimmed.len() < spec.min_len || trimmed.len() > spec.max_len {
        return Some(format!("长度 {} 超出允许范围 [{}..={}]", trimmed.len(), spec.min_len, spec.max_len));
    }
    if spec.forbid_whitespace && trimmed.chars().any(char::is_whitespace) {
        return Some("包含空白字符".into());
    }
    if let Some(prefix) = &spec.required_prefix
        && !trimmed.starts_with(prefix.as_str())
    {
        return Some(format!("未以规定前缀 `{prefix}` 开头"));
    }
    if let Some(sep) = &spec.required_separator
        && !trimmed.contains(sep.as_str())
    {
        return Some(format!("缺少规定分隔符 `{sep}`"));
    }
    None
}

fn resolve_tray_layer_rank(name: &str, order: &[String]) -> Option<(usize, String)> {
    let upper = name.to_ascii_uppercase();
    // 先按代码长度降序匹配，避免单字符 "M" 抢先误命中 "MV"
    let mut indexed: Vec<(usize, &String)> = order.iter().enumerate().collect();
    indexed.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    for (rank, code) in indexed {
        let cu = code.trim().to_ascii_uppercase();
        if !cu.is_empty() && has_delimited_code(&upper, &cu) {
            return Some((rank, cu));
        }
    }
    None
}

fn xy_overlaps(a: &Aabb, b: &Aabb) -> bool {
    a.mins.x <= b.maxs.x && a.maxs.x >= b.mins.x && a.mins.y <= b.maxs.y && a.maxs.y >= b.mins.y
}

fn xy_gap(a: &Aabb, b: &Aabb) -> f64 {
    let dx = (a.mins.x - b.maxs.x).max(b.mins.x - a.maxs.x).max(0.0) as f64;
    let dy = (a.mins.y - b.maxs.y).max(b.mins.y - a.maxs.y).max(0.0) as f64;
    dx.hypot(dy)
}

fn z_gap(a: &Aabb, b: &Aabb) -> f64 { (a.mins.z - b.maxs.z).max(b.mins.z - a.maxs.z).max(0.0) as f64 }

fn support_tag(refno: RefU64, attrs: &dyn ElementAttributes) -> Option<String> {
    attr_with_bran_fallback(refno, &[":NPHSASR", ":NPHSasr", "NPHSASR", "NPHSasr"], attrs)
    .map(|s| s.trim().to_ascii_uppercase())
}

/// 火灾分区（#282 扩散性 / #283 局部性）单房间判定：返回 `(触发原因列表, 触发托盘 refno 列表)`。
fn evaluate_room_firezone(
    room_aabb: &Aabb,
    trays: &[&RoomItem],
    walls: &[&RoomItem],
    cfg: &FireZoneThresholdConfig,
) -> Option<(Vec<FireZoneEvidence>, Vec<RefU64>)> {
    // 区分水平托盘（长边在 XY）与垂直托盘（Z ≥ vert_min_height_mm 且 Z 为主轴）
    let mut horiz_raw: Vec<&RoomItem> = Vec::new();
    let mut vert_trays: Vec<&RoomItem> = Vec::new();
    for &t in trays {
        let ext = t.aabb.extents();
        let h_max = ext.x.max(ext.y) as f64;
        let h_min = ext.x.min(ext.y) as f64;
        let z_len = ext.z as f64;
        if z_len + MEASURE_EPS_MM >= cfg.vert_min_height_mm && z_len > h_max {
            // 垂直托盘宽度取其水平宽（较长水平边）
            if h_max + MEASURE_EPS_MM >= cfg.min_tray_width_mm {
                vert_trays.push(t);
            }
        } else {
            // 水平托盘宽取 h_min（若相邻 ≤100 mm 后续可合并等效宽）
            if h_min > 0.0 {
                horiz_raw.push(t);
            }
        }
    }

    let mut evidence = Vec::new();
    let mut record = |condition: String, ids: Vec<RefU64>| {
        evidence.push(FireZoneEvidence {
            condition,
            refnos: ids.into_iter().map(|id| id.to_pdms_str()).collect(),
        });
    };
    let mut triggered_refnos: Vec<RefU64> = Vec::new();
    let mut push_ref = |r: RefU64| {
        if !triggered_refnos.contains(&r) {
            triggered_refnos.push(r);
        }
    };

    // 1) 水平桥架：先按同层（|ΔZ| ≤ 50）+ 边缘间距 ≤ adjacent_merge_gap_mm（100）等效合并宽度，
    //    保留有效宽度 ≥ min_tray_width_mm 的有效带；再按同层沿程间隙 ≤ horiz_merge_gap_mm（500）合并连续长。
    #[derive(Clone)]
    struct HorizStrip {
        aabb: Aabb,
        eff_width: f64,
        refnos: Vec<RefU64>,
    }
    let n = horiz_raw.len();
    let mut used = vec![false; n];
    let mut eff_strips: Vec<HorizStrip> = Vec::new();
    for i in 0..n {
        if used[i] {
            continue;
        }
        used[i] = true;
        let mut queue = vec![i];
        let mut members = vec![i];
        while let Some(u) = queue.pop() {
            for v in 0..n {
                if used[v] {
                    continue;
                }
                let dz = (horiz_raw[u].aabb.center().z - horiz_raw[v].aabb.center().z).abs() as f64;
                if dz <= 50.0
                    && xy_gap(&horiz_raw[u].aabb, &horiz_raw[v].aabb)
                        <= cfg.adjacent_merge_gap_mm + MEASURE_EPS_MM
                {
                    used[v] = true;
                    queue.push(v);
                    members.push(v);
                }
            }
        }
        let mut merged = horiz_raw[members[0]].aabb;
        let mut width_sum = 0.0f64;
        let mut refs = Vec::new();
        for &m in &members {
            merged.merge(&horiz_raw[m].aabb);
            let e = horiz_raw[m].aabb.extents();
            width_sum += e.x.min(e.y) as f64;
            refs.push(horiz_raw[m].refno);
        }
        let eff_width = width_sum.max(merged.extents().x.min(merged.extents().y) as f64);
        if eff_width + MEASURE_EPS_MM >= cfg.min_tray_width_mm {
            eff_strips.push(HorizStrip { aabb: merged, eff_width, refnos: refs, });
        }
    }

    // 合并同层沿程间隙 ≤ horiz_merge_gap_mm 的水平段
    let m = eff_strips.len();
    let mut used_s = vec![false; m];
    let mut long_runs: Vec<HorizStrip> = Vec::new();
    for i in 0..m {
        if used_s[i] {
            continue;
        }
        used_s[i] = true;
        let mut queue = vec![i];
        let mut merged = eff_strips[i].aabb;
        let mut refs = eff_strips[i].refnos.clone();
        let mut max_w = eff_strips[i].eff_width;
        while let Some(u) = queue.pop() {
            for v in 0..m {
                if used_s[v] {
                    continue;
                }
                let dz = (eff_strips[u].aabb.center().z - eff_strips[v].aabb.center().z).abs() as f64;
                if dz <= 50.0
                    && xy_gap(&eff_strips[u].aabb, &eff_strips[v].aabb)
                        <= cfg.horiz_merge_gap_mm + MEASURE_EPS_MM
                {
                    used_s[v] = true;
                    queue.push(v);
                    merged.merge(&eff_strips[v].aabb);
                    refs.extend_from_slice(&eff_strips[v].refnos);
                    max_w = max_w.max(eff_strips[v].eff_width);
                }
            }
        }
        let run_len = merged.extents().x.max(merged.extents().y) as f64;
        if run_len + MEASURE_EPS_MM >= cfg.horiz_min_len_mm {
            long_runs.push(HorizStrip { aabb: merged, eff_width: max_w, refnos: refs, });
        }
    }

    // 将 XY 重叠且层间垂距 ≤ horiz_layer_max_dz_mm 的水平长段聚为竖列层数
    let k = long_runs.len();
    let mut used_l = vec![false; k];
    for i in 0..k {
        if used_l[i] {
            continue;
        }
        used_l[i] = true;
        let mut queue = vec![i];
        let mut stack = vec![i];
        while let Some(u) = queue.pop() {
            for v in 0..k {
                if used_l[v] {
                    continue;
                }
                if xy_overlaps(&long_runs[u].aabb, &long_runs[v].aabb)
                    && z_gap(&long_runs[u].aabb, &long_runs[v].aabb)
                        <= cfg.horiz_layer_max_dz_mm + MEASURE_EPS_MM
                {
                    used_l[v] = true;
                    queue.push(v);
                    stack.push(v);
                }
            }
        }
        let layers = stack.len();
        let top_z = stack
            .iter()
            .map(|&idx| long_runs[idx].aabb.maxs.z as f64)
            .fold(f64::NEG_INFINITY, f64::max);
        let ceiling_gap = (room_aabb.maxs.z as f64 - top_z).max(0.0);
        if layers >= cfg.horiz_min_layers {
            record(format!("水平桥架长≥{:.0}mm 且叠放 {layers} 层（≥{} 层）", cfg.horiz_min_len_mm, cfg.horiz_min_layers),
                stack.iter().flat_map(|&i| long_runs[i].refnos.iter().copied()).collect());
            for &idx in &stack {
                for &r in &long_runs[idx].refnos {
                    push_ref(r);
                }
            }
        } else if let (Some(req_exact), Some(max_ceil)) =
            (cfg.top_layers_exact, cfg.top_to_ceiling_max_mm)
            && layers == req_exact
            && ceiling_gap <= max_ceil + MEASURE_EPS_MM
        {
            record(format!("水平桥架 {layers} 层且顶层距屋顶 {:.0} mm ≤ {:.0} mm", ceiling_gap, max_ceil),
                stack.iter().flat_map(|&i| long_runs[i].refnos.iter().copied()).collect());
            for &idx in &stack {
                for &r in &long_runs[idx].refnos {
                    push_ref(r);
                }
            }
        }
    }

    // 2) 垂直托盘聚类（高 ≥ vert_min_height_mm，水平间距 ≤ vert_max_spacing_mm）
    let vn = vert_trays.len();
    let mut used_v = vec![false; vn];
    for i in 0..vn {
        if let Some(wall_max) = cfg.vert_wall_dist_max_mm {
            let wall_dist = walls
                .iter()
                .map(|w| aabb_min_distance(&vert_trays[i].aabb, &w.aabb) as f64)
                .fold(f64::INFINITY, f64::min);
            if wall_dist <= wall_max + MEASURE_EPS_MM {
                record(format!(
                    "垂直托盘 {} 高≥{:.0}mm 且距墙 {:.0} mm ≤ {:.0} mm",
                    vert_trays[i].refno.to_pdms_str(),
                    cfg.vert_min_height_mm,
                    wall_dist,
                    wall_max
                ),
                vec![vert_trays[i].refno]);
                push_ref(vert_trays[i].refno);
            }
        }
        if used_v[i] {
            continue;
        }
        used_v[i] = true;
        let mut queue = vec![i];
        let mut cluster = vec![i];
        while let Some(u) = queue.pop() {
            for v in 0..vn {
                if used_v[v] {
                    continue;
                }
                if xy_gap(&vert_trays[u].aabb, &vert_trays[v].aabb)
                    <= cfg.vert_max_spacing_mm + MEASURE_EPS_MM
                {
                    used_v[v] = true;
                    queue.push(v);
                    cluster.push(v);
                }
            }
        }
        if cluster.len() >= cfg.vert_min_count {
            record(format!(
                "垂直托盘高≥{:.0}mm、间距≤{:.0}mm 聚集 {} 个（≥{} 个）",
                cfg.vert_min_height_mm,
                cfg.vert_max_spacing_mm,
                cluster.len(),
                cfg.vert_min_count
            ),
                cluster.iter().map(|&i| vert_trays[i].refno).collect());
            for &idx in &cluster {
                push_ref(vert_trays[idx].refno);
            }
        }
    }

    (!triggered_refnos.is_empty()).then_some((evidence, triggered_refnos))
}

/// None means an unrestricted check. An empty selected set must never mean all rooms.
#[derive(Default)]
struct FireRoomScope {
    rooms: BTreeSet<String>,
    trays: usize,
    missing: usize,
    unavailable: bool,
}

impl FireRoomScope {
    async fn resolve(
        host: &dyn crate::host::RuleCheckHost,
        entries: &[RoomItem],
        selected: &[RefU64],
        semantics: &RoomSemantics,
        attrs: &dyn ElementAttributes,
    ) -> Self {
        let mut wanted: HashSet<_> = selected.iter().copied().collect();
        let mut trays = BTreeSet::new();
        let mut matched = HashSet::new();
        for e in entries {
            if !CABLE_TRAY_NOUNS.contains(&e.noun.as_str()) {
                continue;
            }
            if wanted.contains(&e.refno) {
                matched.insert(e.refno);
                trays.insert(e.refno);
            }
            if let Some(bran) = tray_owner_bran(e.refno, attrs).filter(|r| wanted.contains(r)) {
                matched.insert(bran);
                trays.insert(e.refno);
            }
        }
        wanted.retain(|r| !matched.contains(r) && attrs.noun_of(*r)
            .is_none_or(|noun| noun == "BRAN" || CABLE_TRAY_NOUNS.contains(&noun.as_str())));
        let mut result = Self { trays: trays.len(), missing: wanted.len(), ..Default::default() };
        if !trays.is_empty() {
            let keys: Vec<_> = trays.into_iter().collect();
            match host.selected_room_ids(&keys, semantics, attrs).await {
                Ok(rooms) => result.rooms = rooms,
                Err(_) => result.unavailable = true,
            }
        }
        result
    }
}

fn fire_zone_rule(kind: AttrRuleKind) -> bool {
    matches!(kind, AttrRuleKind::DiffusiveFireZone | AttrRuleKind::LocalizedFireZone)
}

// 核心评测入口（纯内存，单测与生产共用）

pub fn evaluate_attrs(
    semantics: &RoomSemantics,
    entries: &[RoomItem],
    ids: Option<&[String]>,
    scope_order: Option<&[RefU64]>,
    attrs: &dyn ElementAttributes,
    config: &AttrRuleConfig,
) -> AttrRuleCheckResponse {
    evaluate_attrs_limited(
        semantics,
        entries,
        ids,
        scope_order,
        attrs,
        config,
        MAX_VIOLATIONS_PER_RULE,
        None,
    )
}

fn evaluate_attrs_limited(
    semantics: &RoomSemantics,
    entries: &[RoomItem],
    ids: Option<&[String]>,
    scope_order: Option<&[RefU64]>,
    attrs: &dyn ElementAttributes,
    config: &AttrRuleConfig,
    limit: usize,
    fire_scope: Option<&FireRoomScope>,
) -> AttrRuleCheckResponse {
    let t0 = Instant::now();
    let scope_set: Option<HashSet<RefU64>> = scope_order.map(|s| s.iter().copied().collect());
    let scope = scope_set.as_ref();
    let (rules, unknown) = select_attr_rules(ids);
    let (scope_naming_cfg, scope_naming_warn) = super::load_scope_naming_config_with_warning();
    let mut warnings = semantics.warnings.clone();
    if let Some(warn) = scope_naming_warn {
        warnings.push(warn);
    }
    for id in unknown {
        warnings.push(format!("未知属性规则 id: {id}"));
    }

    let mut merged_entries: Option<Vec<RoomItem>> = None;
    if rules.iter().any(|r| {
        matches!(
            r.kind,
            AttrRuleKind::ElectricalNamingConvention | AttrRuleKind::InstOperatorMaintenanceSpace
        )
    }) {
        let mut buf = entries.to_vec();
        super::room_rules::append_equipment_items(&mut buf, attrs);
        merged_entries = Some(buf);
    }
    let entries: &[RoomItem] = merged_entries.as_deref().unwrap_or(entries);
    // 选集限定被检查的源对象。障碍物、墙、孔洞和同组构件仍从完整模型取。
    let selected = |item: &RoomItem| {
        scope.is_none_or(|ids| {
            ids.contains(&item.refno) || attrs.branch_root_of(item.refno).is_some_and(|id| ids.contains(&id))
        })
    };
    let entries_tree: std::sync::OnceLock<AccelerationTree> = std::sync::OnceLock::new();
    let get_intersecting_in_order = |probe: &Aabb| -> Vec<&RoomItem> {
        let tree = entries_tree.get_or_init(|| {
            AccelerationTree::load(
                entries
                    .iter()
                    .enumerate()
                    .map(|(idx, e)| RStarBoundingBox {
                        aabb: e.aabb,
                        refno: RefU64(idx as u64),
                        noun: String::new(),
                    })
                    .collect(),
            )
        });
        let mut idxs: Vec<usize> = tree
            .locate_intersecting_bounds(probe)
            .map(|b| b.refno.0 as usize)
            .collect();
        idxs.sort_unstable();
        idxs.into_iter().map(|idx| &entries[idx]).collect()
    };
    let solid_openings_cache: std::sync::OnceLock<(Vec<&RoomItem>, HashSet<RefU64>)> = std::sync::OnceLock::new();
    let get_solid_openings = || -> &(Vec<&RoomItem>, HashSet<RefU64>) {
        solid_openings_cache.get_or_init(|| {
            let list: Vec<&RoomItem> = entries
                .iter()
                .filter(|e| is_solid_opening_entry(e, attrs))
                .collect();
            let set: HashSet<RefU64> = list.iter().map(|e| e.refno).collect();
            (list, set)
        })
    };

    let mut results = Vec::with_capacity(rules.len());
    for rule in rules {
        let mut checked_items = 0usize;
        let mut missing_pairs = 0;
        let mut missing_reference = 0;
        let mut missing_input = 0;
        let mut violations: Vec<AttrViolationJson> = Vec::new();
        let mut room_coverage = crate::coverage::Coverage::checked("room", 0);
        match rule.kind {
            AttrRuleKind::WalkwayClearance => {
                let boxes: Vec<&RoomItem> = entries
                    .iter()
                    .filter(|e| is_walkway_box(e, scope, attrs))
                    .collect();
                let box_ids: HashSet<RefU64> = boxes.iter().map(|b| b.refno).collect();
                for wb in &boxes {
                    checked_items += 1;
                    let equi_owner = attrs.ancestor_of_noun(wb.refno, "EQUI").map(|(r, _)| r);
                    for cand in get_intersecting_in_order(&wb.aabb) {
                        if cand.refno == wb.refno
                            || box_ids.contains(&cand.refno)
                            || equi_owner.is_some_and(|e| e == cand.refno)
                            || is_room_volume_pane(cand, attrs)
                            || matches!(
                                cand.noun.as_str(),
                                "NBOX" | "NCYL" | "NXTR" | "HOLE" | "OPEN" | "SLH"
                            )
                        {
                            continue;
                        }
                        let ox = wb.aabb.maxs.x.min(cand.aabb.maxs.x)
                            - wb.aabb.mins.x.max(cand.aabb.mins.x);
                        let oy = wb.aabb.maxs.y.min(cand.aabb.maxs.y)
                            - wb.aabb.mins.y.max(cand.aabb.mins.y);
                        let oz = wb.aabb.maxs.z.min(cand.aabb.maxs.z)
                            - wb.aabb.mins.z.max(cand.aabb.mins.z);
                        if ox > 1.0 && oy > 1.0 && oz > 1.0 {
                            violations.push(AttrViolationJson {
                                evidence: Vec::new(),
                                source_refno: wb.refno.to_pdms_str(),
                                source_noun: wb.noun.clone(),
                                target_refno: Some(cand.refno.to_pdms_str()),
                                room_num: None,
                                measured_mm: Some(0.0),
                                threshold_mm: Some(0.0),
                                highlight_color: None,
                                highlight_refnos: vec![wb.refno.to_pdms_str(), cand.refno.to_pdms_str(),],
                                detail: format!(
                                    "人员通道 {} 净空被 {}（{}）侵入",
                                    wb.refno.to_pdms_str(),
                                    cand.refno.to_pdms_str(),
                                    cand.noun
                                ),
                            });
                        }
                    }
                }
            }
            AttrRuleKind::WalkwayMinWidth => {
                for wb in entries.iter().filter(|e| is_walkway_box(e, scope, attrs)) {
                    checked_items += 1;
                    let (width, _) = walkway_local_width_height_mm(wb, attrs);
                    if width + MEASURE_EPS_MM < config.walkway_min_width_mm {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: wb.refno.to_pdms_str(),
                            source_noun: wb.noun.clone(),
                            target_refno: None,
                            room_num: None,
                            measured_mm: Some(width),
                            threshold_mm: Some(config.walkway_min_width_mm),
                            highlight_color: None,
                            highlight_refnos: vec![wb.refno.to_pdms_str()],
                            detail: format!(
                                "人员通道 {} 宽度 {:.1} mm < 规范最小 {:.0} mm",
                                wb.refno.to_pdms_str(),
                                width,
                                config.walkway_min_width_mm
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::WalkwayMinHeight => {
                for wb in entries.iter().filter(|e| is_walkway_box(e, scope, attrs)) {
                    checked_items += 1;
                    let (_, height) = walkway_local_width_height_mm(wb, attrs);
                    if height + MEASURE_EPS_MM < config.walkway_min_height_mm {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: wb.refno.to_pdms_str(),
                            source_noun: wb.noun.clone(),
                            target_refno: None,
                            room_num: None,
                            measured_mm: Some(height),
                            threshold_mm: Some(config.walkway_min_height_mm),
                            highlight_color: None,
                            highlight_refnos: vec![wb.refno.to_pdms_str()],
                            detail: format!(
                                "人员通道 {} 高度 {:.1} mm < 规范最小 {:.0} mm",
                                wb.refno.to_pdms_str(),
                                height,
                                config.walkway_min_height_mm
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::HydrogenPipeRestrictions => {
                for item in entries
                    .iter().filter(|item| selected(item))
                    .filter(|e| PIPE_NOUNS.contains(&e.noun.as_str()))
                {
                    let bran = attrs.branch_root_of(item.refno);
                    let Some(fluid) = super::resolve_fluid_medium(item.refno, bran, attrs) else {
                        missing_input += 1;
                        continue;
                    };
                    let fu = fluid.to_ascii_uppercase();
                    let is_h2 = config.hydrogen_fluid_keywords.iter().any(|k| {
                        let ku = k.to_ascii_uppercase();
                        if k.is_ascii() && k.chars().all(|c| c.is_ascii_alphanumeric()) {
                            super::has_token_code(&fu, &ku)
                        } else {
                            fluid.contains(k.as_str()) || fu.contains(&ku)
                        }
                    });
                    if !is_h2 {
                        continue;
                    }
                    checked_items += 1;
                    let text = [
                        attrs.name_of(item.refno),
                        attrs.attr_string_of(item.refno, "SPREF"),
                        attrs.attr_string_of(item.refno, "STEXT"),
                        attrs.attr_string_of(item.refno, "DESC"),
                        attrs.attr_string_of(item.refno, "DESPARAM"),
                        attrs.attr_string_of(item.refno, "SPSP"),
                        attrs.attr_string_of(item.refno, ":MDSComment"),
                    ]
                    .into_iter().flatten().collect::<Vec<_>>().join(" ");
                    let tu = text.to_ascii_uppercase();
                    if BEND_NOUNS.contains(&item.noun.as_str()) {
                        let is_short = config.short_radius_keywords.iter().any(|k| {
                            let ku = k.to_ascii_uppercase();
                            text.contains(k.as_str()) || has_delimited_code(&tu, &ku)
                        });
                        if is_short {
                            violations.push(AttrViolationJson {
                                evidence: Vec::new(),
                                source_refno: item.refno.to_pdms_str(),
                                source_noun: item.noun.clone(),
                                target_refno: None,
                                room_num: None,
                                measured_mm: None,
                                threshold_mm: None,
                                highlight_color: None,
                                highlight_refnos: vec![item.refno.to_pdms_str()],
                                detail: format!("氢气管道（{fluid}）弯头 {} 命中短半径特征，应避免小半径弯头", item.refno.to_pdms_str()),
                            });
                        }
                    }
                    if has_socket_weld_marker(item.refno, attrs) {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: item.refno.to_pdms_str(),
                            source_noun: item.noun.clone(),
                            target_refno: None,
                            room_num: None,
                            measured_mm: None,
                            threshold_mm: None,
                            highlight_color: None,
                            highlight_refnos: vec![item.refno.to_pdms_str()],
                            detail: format!(
                                "氢气管道（{fluid}）管件 {}（{}）使用承插焊 SW 连接，规范禁止",
                                item.refno.to_pdms_str(),
                                item.noun
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::Cl6000BranchFittingRestriction => {
                for item in entries
                    .iter().filter(|item| selected(item))
                    .filter(|e| BRANCH_FITTING_NOUNS.contains(&e.noun.as_str()))
                {
                    let bran = attrs.branch_root_of(item.refno);
                    let pipe = bran
                        .and_then(|b| attrs.ancestor_of_noun(b, "PIPE"))
                        .or_else(|| attrs.ancestor_of_noun(item.refno, "PIPE"))
                        .map(|(r, _)| r);
                    let mut class_parts = Vec::new();
                    for refno in std::iter::once(item.refno).chain(bran).chain(pipe) {
                        for key in [
                            "RTEXT",
                            "rtext",
                            "RTEX",
                            "SPREF",
                            "PSPE",
                            "FUNC",
                            "DESC",
                            ":MDSComment",
                            "SPSP",
                        ] {
                            if let Some(v) = attrs.attr_string_of(refno, key) {
                                class_parts.push(v);
                            }
                        }
                    }
                    let ru = class_parts.join(" ").to_ascii_uppercase();
                    let is_cl6000 = config
                        .cl6000_rtext_keywords
                        .iter()
                        .any(|k| ru.contains(&k.to_ascii_uppercase()));
                    if !is_cl6000 {
                        continue;
                    }
                    checked_items += 1;
                    if item.noun == "TEE" && !has_socket_weld_marker(item.refno, attrs) {
                        continue;
                    }
                    let item_text = [
                        attrs.name_of(item.refno),
                        attrs.attr_string_of(item.refno, "SPREF"),
                        attrs.attr_string_of(item.refno, "STEXT"),
                        attrs.attr_string_of(item.refno, "DESC"),
                        attrs.attr_string_of(item.refno, "RTEXT"),
                        attrs.attr_string_of(item.refno, "SPSP"),
                        attrs.attr_string_of(item.refno, ":MDSComment"),
                    ]
                    .into_iter().flatten().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
                    let allowed = config
                        .allowed_cl6000_olet_codes
                        .iter()
                        .any(|code| item_text.contains(&code.to_ascii_uppercase()));
                    if !allowed {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: item.refno.to_pdms_str(),
                            source_noun: item.noun.clone(),
                            target_refno: None,
                            room_num: None,
                            measured_mm: None,
                            threshold_mm: None,
                            highlight_color: None,
                            highlight_refnos: vec![item.refno.to_pdms_str()],
                            detail: format!(
                                "CL6000 等级支管接头 {}（{}）未使用允许的 VM 非标管座（{:?}）",
                                item.refno.to_pdms_str(),
                                item.noun,
                                config.allowed_cl6000_olet_codes
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::ItubInsulationConsistency => {
                let mut seen_brans: HashSet<RefU64> = HashSet::new();
                for item in entries.iter().filter(|e| {
                    selected(e) && PIPE_NOUNS.contains(&e.noun.as_str())
                        && is_itub_item(e.refno, attrs, &scope_naming_cfg)
                }) {
                    let bran = attrs.branch_root_of(item.refno).unwrap_or(item.refno);
                    if !seen_brans.insert(bran) {
                        continue;
                    }
                    let Some(up_raw) = attr_with_bran_fallback(bran, &["HREF", "CREF"], attrs)
                    else {
                        missing_input += 1;
                        continue;
                    };
                    let Ok(up_ref) = RefU64::from_str(up_raw.trim()) else {
                        missing_input += 1;
                        continue;
                    };
                    if up_ref.0 == 0 {
                        missing_input += 1;
                        continue;
                    }
                    let (Some(up_insu),Some(self_insu))=(crate::geometry::resolved_layer(up_ref,None,attrs),crate::geometry::resolved_layer(bran,None,attrs)) else {
                        missing_input+=1;
                        continue;
                    };
                    checked_items += 1;
                    if up_insu <= 0.0 && self_insu > 0.0 {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: bran.to_pdms_str(),
                            source_noun: "BRAN".into(),
                            target_refno: Some(up_ref.to_pdms_str()),
                            room_num: None,
                            measured_mm: Some(self_insu as f64),
                            threshold_mm: Some(0.0),
                            highlight_color: None,
                            highlight_refnos: vec![bran.to_pdms_str(), up_ref.to_pdms_str()],
                            detail: format!(
                                "上游工艺管 {} 不保温，但其引出仪表管 {} 设有 {:.0} mm 保温层（属性不一致）",
                                up_ref.to_pdms_str(),
                                bran.to_pdms_str(),
                                self_insu
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::ItubInsulationThickness40 => {
                let mut seen_brans: HashSet<RefU64> = HashSet::new();
                for item in entries.iter().filter(|e| {
                    selected(e) && PIPE_NOUNS.contains(&e.noun.as_str())
                        && is_itub_item(e.refno, attrs, &scope_naming_cfg)
                }) {
                    let bran = attrs.branch_root_of(item.refno).unwrap_or(item.refno);
                    if !seen_brans.insert(bran) {
                        continue;
                    }
                    let Some(mm) = crate::geometry::resolved_layer(bran,None,attrs) else {
                        missing_input+=1;
                        continue;
                    };
                    let insu=f64::from(mm);
                    if insu <= 0.0 {
                        continue;
                    }
                    checked_items += 1;
                    if (insu - config.itub_insulation_thickness_mm).abs()
                        > config.itub_insulation_tol_mm
                    {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: bran.to_pdms_str(),
                            source_noun: "BRAN".into(),
                            target_refno: None,
                            room_num: None,
                            measured_mm: Some(insu),
                            threshold_mm: Some(config.itub_insulation_thickness_mm),
                            highlight_color: None,
                            highlight_refnos: vec![bran.to_pdms_str()],
                            detail: format!(
                                "保温仪表管 {} 保温层厚度 {:.1} mm ≠ 规范要求 {:.0} mm",
                                bran.to_pdms_str(),
                                insu,
                                config.itub_insulation_thickness_mm
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::ElectricalNamingConvention => {
                // `OwnerBran` 层级按 (spec_idx, bran_refno) 聚合子件后只校验一次 BRAN 名称（#414）。
                let mut bran_groups: std::collections::BTreeMap<(usize, RefU64), Vec<RefU64>> =
                    std::collections::BTreeMap::new();
                for item in entries.iter().filter(|item| selected(item)) {
                    let Some((spec_idx, spec)) =
                        config.naming_rules.iter().enumerate().find(|(_, r)| {
                            r.nouns.iter().any(|n| n.eq_ignore_ascii_case(&item.noun))
                                && (!r.require_elec_spec
                                    || attrs.spec_value_of(item.refno) == SPEC_VALUE_ELEC)
                        })
                    else {
                        continue;
                    };
                    if spec.check_at == NamingCheckLevel::OwnerBran
                        && let Some(bran) = tray_owner_bran(item.refno, attrs)
                    {
                        bran_groups.entry((spec_idx, bran)).or_default().push(item.refno);
                        continue;
                    }
                    checked_items += 1;
                    let name = attrs.name_of(item.refno).unwrap_or_default();
                    let trimmed = name.trim();
                    if let Some(reason) = check_naming_spec(trimmed, spec) {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: item.refno.to_pdms_str(),
                            source_noun: item.noun.clone(),
                            target_refno: None,
                            room_num: None,
                            measured_mm: None,
                            threshold_mm: None,
                            highlight_color: None,
                            highlight_refnos: vec![item.refno.to_pdms_str()],
                            detail: format!(
                                "{}（{} `{}`）违反{}：{}",
                                item.refno.to_pdms_str(),
                                item.noun,
                                trimmed,
                                spec.label,
                                reason
                            ),
                        });
                    }
                }
                for ((spec_idx, bran), members) in bran_groups {
                    let spec = &config.naming_rules[spec_idx];
                    checked_items += 1;
                    let name = attrs.name_of(bran).unwrap_or_default();
                    let trimmed = name.trim();
                    if let Some(reason) = check_naming_spec(trimmed, spec) {
                        let mut highlight_refnos = vec![bran.to_pdms_str()];
                        for m in members.iter().take(8) {
                            let s = m.to_pdms_str();
                            if !highlight_refnos.contains(&s) {
                                highlight_refnos.push(s);
                            }
                        }
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: bran.to_pdms_str(),
                            source_noun: "BRAN".into(),
                            target_refno: None,
                            room_num: None,
                            measured_mm: None,
                            threshold_mm: None,
                            highlight_color: None,
                            highlight_refnos,
                            detail: format!(
                                "{}（BRAN `{}`，含 {} 个子件）违反{}：{}",
                                bran.to_pdms_str(),
                                trimmed,
                                members.len(),
                                spec.label,
                                reason
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::CableTrayLayerOrder => {
                let trays: Vec<(&RoomItem, usize, String)> = entries
                    .iter()
                    .filter(|e| CABLE_TRAY_NOUNS.contains(&e.noun.as_str()))
                    .filter_map(|e| {
                        let name = tray_effective_name(e.refno, attrs);
                        resolve_tray_layer_rank(&name, &config.tray_layer_order)
                            .map(|(rank, code)| (e, rank, code))
                    })
                    .collect();
                let mut seen: HashSet<(RefU64, RefU64)> = HashSet::new();
                for i in 0..trays.len() {
                    for j in (i + 1)..trays.len() {
                        let (a, rank_a, ref code_a) = trays[i];
                        let (b, rank_b, ref code_b) = trays[j];
                        if !selected(a) && !selected(b) { continue; }
                        if !xy_overlaps(&a.aabb, &b.aabb) {
                            continue;
                        }
                        if z_gap(&a.aabb, &b.aabb) > config.tray_stack_max_dz_mm + MEASURE_EPS_MM {
                            continue;
                        }
                        let za = a.aabb.center().z;
                        let zb = b.aabb.center().z;
                        if (za - zb).abs() <= 1.0 {
                            continue;
                        }
                        checked_items += 1;
                        let (upper, u_rank, u_code, lower, l_rank, l_code) = if za > zb {
                            (a, rank_a, code_a, b, rank_b, code_b)
                        } else {
                            (b, rank_b, code_b, a, rank_a, code_a)
                        };
                        if u_rank > l_rank {
                            let pair = if upper.refno < lower.refno {
                                (upper.refno, lower.refno)
                            } else {
                                (lower.refno, upper.refno)
                            };
                            if !seen.insert(pair) {
                                continue;
                            }
                            violations.push(AttrViolationJson {
                                evidence: Vec::new(),
                                source_refno: upper.refno.to_pdms_str(),
                                source_noun: upper.noun.clone(),
                                target_refno: Some(lower.refno.to_pdms_str()),
                                room_num: None,
                                measured_mm: Some((upper.aabb.center().z - lower.aabb.center().z) as f64),
                                threshold_mm: None,
                                highlight_color: None,
                                highlight_refnos: vec![upper.refno.to_pdms_str(), lower.refno.to_pdms_str(),],
                                detail: format!(
                                    "多层桥架顺序错误：上层 {}（{}）位于下层 {}（{}）上方，规范从上到下须为 {:?}",
                                    upper.refno.to_pdms_str(),
                                    u_code,
                                    lower.refno.to_pdms_str(),
                                    l_code,
                                    config.tray_layer_order
                                ),
                            });
                        }
                    }
                }
            }
            AttrRuleKind::CableTraySupportSequenceExclusion => {
                let trays: Vec<(&RoomItem, String, Option<String>)> = entries
                    .iter()
                    .filter(|e| CABLE_TRAY_NOUNS.contains(&e.noun.as_str()))
                    .filter_map(|e| {
                        let name = tray_effective_name(e.refno, attrs);
                        config
                            .tray_sequence
                            .resolve_group(&name)
                            .map(|g| (e, g, support_tag(e.refno, attrs)))
                    })
                    .collect();
                let mut seen: HashSet<(RefU64, RefU64)> = HashSet::new();
                for i in 0..trays.len() {
                    for j in (i + 1)..trays.len() {
                        let (a, ref ga, ref sa) = trays[i];
                        let (b, ref gb, ref sb) = trays[j];
                        if !selected(a) && !selected(b) { continue; }
                        let same_support_tag = sa.is_some() && sa == sb;
                        let same_vertical_rack = sa.is_none()
                            && sb.is_none()
                            && xy_overlaps(&a.aabb, &b.aabb)
                            && z_gap(&a.aabb, &b.aabb)
                                <= config.tray_stack_max_dz_mm + MEASURE_EPS_MM;
                        if !same_support_tag && !same_vertical_rack {
                            continue;
                        }
                        checked_items += 1;
                        if config.tray_sequence.is_mutually_exclusive(ga, gb) {
                            let pair = if a.refno < b.refno {
                                (a.refno, b.refno)
                            } else {
                                (b.refno, a.refno)
                            };
                            if !seen.insert(pair) {
                                continue;
                            }
                            violations.push(AttrViolationJson {
                                evidence: Vec::new(),
                                source_refno: a.refno.to_pdms_str(),
                                source_noun: a.noun.clone(),
                                target_refno: Some(b.refno.to_pdms_str()),
                                room_num: None,
                                measured_mm: None,
                                threshold_mm: None,
                                highlight_color: None,
                                highlight_refnos: vec![a.refno.to_pdms_str(), b.refno.to_pdms_str(),],
                                detail: format!(
                                    "同支吊架桥架序列互斥：{}（{}）与 {}（{}）禁止同架",
                                    a.refno.to_pdms_str(),
                                    ga,
                                    b.refno.to_pdms_str(),
                                    gb
                                ),
                            });
                        }
                    }
                }
            }
            AttrRuleKind::DiffusiveFireZone | AttrRuleKind::LocalizedFireZone => {
                let (cfg, color, label) = if rule.kind == AttrRuleKind::DiffusiveFireZone {
                    (&config.diffusive_fire, "red", "扩散性火灾分区")
                } else {
                    (&config.localized_fire, "yellow", "局部性火灾分区")
                };
                let mut outstanding = fire_scope.map(|s| s.rooms.clone());
                if let Some(s) = fire_scope {
                    room_coverage.selected_items = Some(s.trays);
                    room_coverage.reason("missing_tray_geometry", s.missing);
                    if s.unavailable {
                        room_coverage.reason("room_membership_unavailable", 1);
                    }
                } else if scope_order.is_some() {
                    // The pure entry point lacks an authoritative membership adapter.
                    room_coverage.reason("room_membership_unavailable", 1);
                } else if semantics.blocks.is_empty() {
                    room_coverage.reason("room_semantics_empty", 1);
                }
                for block in &semantics.blocks {
                    if scope_order.is_some() && !outstanding.as_mut()
                        .is_some_and(|ids| ids.remove(&block.room.refno().to_string())) {
                        continue;
                    }
                    let Some(room_aabb) = block.evaluation_bounds() else {
                        block.record_gap(&mut room_coverage);
                        continue;
                    };
                    let room_trays: Vec<&RoomItem> = entries
                        .iter()
                        .filter(|e| {
                            CABLE_TRAY_NOUNS.contains(&e.noun.as_str())
                                && e.aabb.intersects(&room_aabb)
                        })
                        .collect();
                    if room_trays.is_empty() {
                        if fire_scope.is_some() {
                            room_coverage.miss("missing_tray_geometry", 1);
                            room_coverage.unchecked_rooms.push(block.room_num.clone());
                        } else {
                            room_coverage.not_applicable += 1;
                        }
                        continue;
                    }
                    checked_items += 1;
                    let room_walls: Vec<&RoomItem> = entries
                        .iter()
                        .filter(|e| {
                            WALL_NOUNS.contains(&e.noun.as_str()) && e.aabb.intersects(&room_aabb)
                        })
                        .collect();
                    if let Some((evidence, trig_refs)) =
                        evaluate_room_firezone(&room_aabb, &room_trays, &room_walls, cfg)
                    {
                        let reasons = evidence.iter().map(|item| item.condition.as_str()).collect::<Vec<_>>().join("；");
                        violations.push(AttrViolationJson {
                            evidence,
                            source_refno: block.room.refno().to_pdms_str(),
                            source_noun: "ROOM".into(),
                            target_refno: None,
                            room_num: Some(block.room_num.clone()),
                            measured_mm: Some(trig_refs.len() as f64),
                            threshold_mm: None,
                            highlight_color: Some(color),
                            highlight_refnos: trig_refs.iter().map(|r| r.to_pdms_str()).collect(),
                            detail: format!("房间 {} 判定为{}：{}", block.room_num, label, reasons),
                        });
                    }
                }
                if let Some(missing) = outstanding {
                    room_coverage.miss("room_not_found", missing.len());
                    room_coverage.unchecked_rooms.extend(missing);
                }
            }
            AttrRuleKind::CableTrayFirezoneTrainMatch => {
                // 缓存每间房的 :Firezone 安全序列（非字母结尾返回 None，不考虑序列信息）
                let room_trains: HashMap<&str, (String, char)> = semantics
                    .blocks
                    .iter()
                    .filter_map(|b| {
                        let fz_raw = room::firezone_of(attrs, b.room.refno())?;
                        let info = room::parse_firezone(&fz_raw)?;
                        let train = info.safety_train?;
                        Some((b.room_num.as_str(), (info.code, train)))
                    })
                    .collect();
                for block in &semantics.blocks {
                    let Some(room_aabb) = block.evaluation_bounds() else {
                        continue;
                    };
                    for tray in entries.iter().filter(|e| {
                        selected(e) && CABLE_TRAY_NOUNS.contains(&e.noun.as_str()) && e.aabb.intersects(&room_aabb)
                    }) {
                        let Some((fz_code, room_train)) = room_trains.get(block.room_num.as_str())
                        else {
                            missing_input += 1;
                            continue;
                        };
                        let name = tray_effective_name(tray.refno, attrs);
                        let Some(group) = config.tray_sequence.resolve_group(&name) else {
                            missing_input += 1;
                            continue;
                        };
                        let Some(tray_train) = config.tray_sequence.firezone_train_of(&group)
                        else {
                            continue;
                        };
                        checked_items += 1;
                        if tray_train != *room_train {
                            violations.push(AttrViolationJson {
                                evidence: Vec::new(),
                                source_refno: tray.refno.to_pdms_str(),
                                source_noun: tray.noun.clone(),
                                target_refno: Some(block.room.refno().to_pdms_str()),
                                room_num: Some(block.room_num.clone()),
                                measured_mm: None,
                                threshold_mm: None,
                                highlight_color: None,
                                highlight_refnos: vec![tray.refno.to_pdms_str()],
                                detail: format!(
                                    "房间 {}（:Firezone={}，安全列 {}）内桥架 {} 属 {}（安全列 {}），与防火分区序列不一致",
                                    block.room_num,
                                    fz_code,
                                    room_train,
                                    tray.refno.to_pdms_str(),
                                    group,
                                    tray_train
                                ),
                            });
                        }
                    }
                }
            }
            AttrRuleKind::HvacOrderedSupportSpacing => {
                // 通风#6（#292）：手动按序点选支吊架，逐对测距并标注方向不一致
                if let Some(ordered) = scope_order {
                    let by_ref: HashMap<RefU64, &RoomItem> = entries.iter().map(|e| (e.refno, e)).collect();
                    for id in ordered.iter().filter(|id| !by_ref.contains_key(id)) {
                        warnings.push(format!("支吊架 {} 缺少几何，涉及的相邻段未检查", id.to_pdms_str()));
                    }
                    let mut prev_dir: Option<[f64; 3]> = None;
                    for pair in ordered.windows(2) {
                        let (Some(a), Some(b)) = (by_ref.get(&pair[0]), by_ref.get(&pair[1])) else {
                            missing_pairs += 1;
                            prev_dir = None;
                            continue;
                        };
                        let ca = a.aabb.center();
                        let cb = b.aabb.center();
                        let dx = (cb.x - ca.x) as f64;
                        let dy = (cb.y - ca.y) as f64;
                        let dz = (cb.z - ca.z) as f64;
                        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                        let cur_dir = (dist > 1.0e-3).then_some([dx / dist, dy / dist, dz / dist]);
                        let dir_mismatch = match (prev_dir, cur_dir) {
                            (Some(p), Some(c)) => p[0] * c[0] + p[1] * c[1] + p[2] * c[2] < 0.9,
                            _ => false,
                        };
                        if cur_dir.is_some() {
                            prev_dir = cur_dir;
                        }
                        checked_items += 1;
                        let over_span = dist - MEASURE_EPS_MM > config.hvac_support_max_span_mm;
                        if over_span || dir_mismatch {
                            let mut tags = Vec::new();
                            if over_span {
                                tags.push(format!(
                                    "间距 {:.1} mm > 上限 {:.0} mm",
                                    dist, config.hvac_support_max_span_mm
                                ));
                            }
                            if dir_mismatch {
                                tags.push("【方向不一致】".into());
                            }
                            violations.push(AttrViolationJson {
                                evidence: Vec::new(),
                                source_refno: a.refno.to_pdms_str(),
                                source_noun: a.noun.clone(),
                                target_refno: Some(b.refno.to_pdms_str()),
                                room_num: None,
                                measured_mm: Some(dist),
                                threshold_mm: Some(config.hvac_support_max_span_mm),
                                highlight_color: None,
                                highlight_refnos: vec![a.refno.to_pdms_str(), b.refno.to_pdms_str(),],
                                detail: format!(
                                    "支吊架 {} ↔ {} 实测间距 {:.1} mm（{}）",
                                    a.refno.to_pdms_str(),
                                    b.refno.to_pdms_str(),
                                    dist,
                                    tags.join("；")
                                ),
                            });
                        }
                    }
                }
            }
            AttrRuleKind::InstOperatorMaintenanceSpace => {
                // 仪控#20（#220 / #425）：仪表或小三箱前向（P80/操作面）1.5×1.0 m、高 2.0 m 检修操作空间内不得有障碍物
                for item in entries.iter().filter(|item| selected(item)) {
                    if !super::is_inst_or_small_box_item(
                        item.refno,
                        &item.noun,
                        attrs,
                        &scope_naming_cfg,
                    ) {
                        continue;
                    }
                    checked_items += 1;
                    let front_xy = ["P80_DIR", "P80", "FRONT_DIR", "DIR", "ORI"]
                        .iter()
                        .find_map(|k| {
                            attrs
                                .attr_string_of(item.refno, k)
                                .and_then(|s| {
                                    if k.eq_ignore_ascii_case("ORI") {
                                        super::parse_cardinal_or_pdms_z_dir(&s)
                                    } else {
                                        super::parse_dir_vec3(&s)
                                    }
                                })
                                .and_then(|v| {
                                    let h = v[0].hypot(v[1]);
                                    (h > 1.0e-4).then_some([v[0] / h, v[1] / h])
                                })
                        })
                        .unwrap_or([0.0, -1.0]);
                    // 构造前方 1000 mm（进深）× 1500 mm（横宽）× 2000 mm（高度）操作空间包络盒
                    let c = item.aabb.center();
                    let depth = 1000.0f32;
                    let half_w = 750.0f32;
                    let height = 2000.0f32;
                    let perp = [-front_xy[1], front_xy[0]];
                    let face_x = if front_xy[0] > 0.5 {
                        item.aabb.maxs.x
                    } else if front_xy[0] < -0.5 {
                        item.aabb.mins.x
                    } else {
                        c.x
                    };
                    let face_y = if front_xy[1] > 0.5 {
                        item.aabb.maxs.y
                    } else if front_xy[1] < -0.5 {
                        item.aabb.mins.y
                    } else {
                        c.y
                    };
                    let corners = [
                        (face_x + perp[0] * half_w, face_y + perp[1] * half_w),
                        (face_x - perp[0] * half_w, face_y - perp[1] * half_w),
                        (
                            face_x + front_xy[0] * depth + perp[0] * half_w,
                            face_y + front_xy[1] * depth + perp[1] * half_w,
                        ),
                        (
                            face_x + front_xy[0] * depth - perp[0] * half_w,
                            face_y + front_xy[1] * depth - perp[1] * half_w,
                        ),
                    ];
                    let min_x = corners.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
                    let max_x = corners
                        .iter()
                        .map(|p| p.0)
                        .fold(f32::NEG_INFINITY, f32::max);
                    let min_y = corners.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
                    let max_y = corners
                        .iter()
                        .map(|p| p.1)
                        .fold(f32::NEG_INFINITY, f32::max);
                    let base_z = (item.aabb.mins.z - 1200.0).max(0.0);
                    let op_box = Aabb::new(
                        Point::new(min_x, min_y, base_z),
                        Point::new(max_x, max_y, base_z + height),
                    );
                    let src_bran = attrs.branch_root_of(item.refno);
                    for cand in get_intersecting_in_order(&op_box) {
                        if cand.refno == item.refno || !op_box.intersects(&cand.aabb) {
                            continue;
                        }
                        if matches!(cand.noun.as_str(), "NBOX" | "NCYL" | "NXTR" | "HOLE" | "OPEN" | "SLH") {
                            continue;
                        }
                        // 房间正体积 PANE（SBFR 名含 -VOLU 或 ZONE PURP=NI 的房间包络体）不是实体障碍物
                        if is_room_volume_pane(cand, attrs) {
                            continue;
                        }
                        if src_bran.is_some() && attrs.branch_root_of(cand.refno) == src_bran {
                            continue;
                        }
                        if EQUI_NOUNS.contains(&item.noun.as_str())
                            && attrs
                                .ancestor_of_noun(cand.refno, "EQUI")
                                .is_some_and(|(eq, _)| eq == item.refno)
                        {
                            continue;
                        }
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: item.refno.to_pdms_str(),
                            source_noun: item.noun.clone(),
                            target_refno: Some(cand.refno.to_pdms_str()),
                            room_num: None,
                            measured_mm: Some(0.0),
                            threshold_mm: Some(1500.0),
                            highlight_color: None,
                            highlight_refnos: vec![item.refno.to_pdms_str(), cand.refno.to_pdms_str(),],
                            detail: format!(
                                "仪表/小三箱 {} 前方 1.5×1.0×2.0 m 检修操作空间被 {}（{}）侵入",
                                item.refno.to_pdms_str(),
                                cand.refno.to_pdms_str(),
                                cand.noun
                            ),
                        });
                        break;
                    }
                }
            }
            AttrRuleKind::VerticalLadderDiscClearance => {
                // 电气#12（#242）：竖梯（Riser + R1/R2/R3）圆板中心距孔洞或墙体边缘 ≥ 200 mm
                const WALL_OPEN_NOUNS: &[&str] = &[
                    "WALL", "GWALL", "CWALL", "STWALL", "HOLE", "OPEN", "SLH", "NBOX", "NCYL",
                ];
                let targets: Vec<&RoomItem> = entries
                    .iter()
                    .filter(|e| WALL_OPEN_NOUNS.contains(&e.noun.as_str()))
                    .collect();
                let point_to_aabb = |p: [f32; 3], b: &Aabb| -> f64 {
                    let dx = (b.mins.x - p[0]).max(p[0] - b.maxs.x).max(0.0) as f64;
                    let dy = (b.mins.y - p[1]).max(p[1] - b.maxs.y).max(0.0) as f64;
                    let dz = (b.mins.z - p[2]).max(p[2] - b.maxs.z).max(0.0) as f64;
                    (dx * dx + dy * dy + dz * dz).sqrt()
                };
                for item in entries.iter().filter(|item| selected(item)) {
                    if matches!(
                        item.noun.as_str(),
                        "TUBE"
                            | "TUBI"
                            | "WELD"
                            | "GASK"
                            | "BOLT"
                            | "WALL"
                            | "GWALL"
                            | "CWALL"
                            | "STWALL"
                            | "FLOOR"
                            | "CFLOOR"
                            | "NBOX"
                            | "NCYL"
                            | "NXTR"
                            | "HOLE"
                            | "OPEN"
                            | "SLH"
                    ) {
                        continue;
                    }
                    let text = [
                        attrs.name_of(item.refno),
                        attrs.attr_string_of(item.refno, "SPREF"),
                        attrs.attr_string_of(item.refno, "DESC"),
                    ]
                    .into_iter().flatten().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
                    if !text.contains("RISER") {
                        continue;
                    }
                    let is_r2 = has_delimited_code(&text, "R2");
                    let is_r1_r3 = has_delimited_code(&text, "R1") || has_delimited_code(&text, "R3");
                    if !(is_r2 || is_r1_r3) {
                        continue;
                    }
                    checked_items += 1;
                    let mut discs: Vec<[f32; 3]> = Vec::new();
                    if is_r1_r3 {
                        let p11 = attrs
                            .attr_string_of(item.refno, "P11")
                            .and_then(|s| super::parse_point_vec3(&s));
                        let p15 = attrs
                            .attr_string_of(item.refno, "P15")
                            .and_then(|s| super::parse_point_vec3(&s));
                        let p99 = attrs
                            .attr_string_of(item.refno, "P99")
                            .and_then(|s| super::parse_point_vec3(&s));
                        if let (Some(a), Some(b), Some(c)) = (p11, p15, p99) {
                            let d = [c[0] + (b[0] - a[0]), c[1] + (b[1] - a[1]), c[2] + (b[2] - a[2]),];
                            discs.extend([a, b, c, d]);
                        }
                    } else if is_r2
                        && let Some(p5) = attrs
                            .attr_string_of(item.refno, "P5")
                            .and_then(|s| super::parse_point_vec3(&s))
                    {
                        discs.push(p5);
                        if let Some(para_raw) = attrs.attr_string_of(item.refno, "PARA") {
                            let mut z = p5[2];
                            for tok in para_raw
                                .split(|c: char| c == ',' || c.is_whitespace())
                                .filter(|s| !s.is_empty())
                                .take(11)
                            {
                                if let Ok(step) = tok.parse::<f32>()
                                    && step.is_finite()
                                    && step > 0.0
                                {
                                    z += step;
                                    discs.push([p5[0], p5[1], z]);
                                }
                            }
                        }
                    }
                    if discs.is_empty() {
                        let c = item.aabb.center();
                        discs.push([item.aabb.mins.x, c.y, item.aabb.mins.z]);
                        discs.push([item.aabb.maxs.x, c.y, item.aabb.mins.z]);
                        discs.push([item.aabb.mins.x, c.y, item.aabb.maxs.z]);
                        discs.push([item.aabb.maxs.x, c.y, item.aabb.maxs.z]);
                    }
                    let mut worst: Option<(f64, RefU64)> = None;
                    for pt in &discs {
                        for tgt in &targets {
                            if tgt.refno == item.refno {
                                continue;
                            }
                            let d = point_to_aabb(*pt, &tgt.aabb);
                            if worst.is_none_or(|(cur, _)| d < cur) {
                                worst = Some((d, tgt.refno));
                            }
                        }
                    }
                    if worst.is_none() { missing_reference += 1; }
                    if let Some((dist, tgt_ref)) = worst
                        && dist + MEASURE_EPS_MM < 200.0
                    {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: item.refno.to_pdms_str(),
                            source_noun: item.noun.clone(),
                            target_refno: Some(tgt_ref.to_pdms_str()),
                            room_num: None,
                            measured_mm: Some(dist),
                            threshold_mm: Some(200.0),
                            highlight_color: None,
                            highlight_refnos: vec![item.refno.to_pdms_str(), tgt_ref.to_pdms_str()],
                            detail: format!(
                                "竖梯 {} 圆板中心距墙/孔洞 {} 仅 {:.1} mm < 规范最小 200 mm",
                                item.refno.to_pdms_str(),
                                tgt_ref.to_pdms_str(),
                                dist
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::S2SupportBoxBeamEndDistance => {
                // 电气#13（#243 / #427）：S2 型支吊架（STRU.DESC “—”/“-” 前为 S2），
                // 方钢（SCTN & GTYPE/GTYP=BOX）自由端（POSSTART/POSS）与最外侧托臂根部（SCTN & GTYPE/GTYP=BEAM 的 POSSTART/POSS）距离 ≤ 100 mm
                let mut s2_groups: HashMap<RefU64, (Vec<&RoomItem>, Vec<&RoomItem>)> = HashMap::new();
                let mut stru_is_s2: HashMap<RefU64, bool> = HashMap::new();
                for item in entries.iter().filter(|e| e.noun == "SCTN") {
                    let Some((stru_ref, _)) = attrs.ancestor_of_noun(item.refno, "STRU") else {
                        continue;
                    };
                    let is_s2 = *stru_is_s2.entry(stru_ref).or_insert_with(|| {
                        let desc = attrs
                            .attr_string_of(stru_ref, "DESC")
                            .or_else(|| attrs.name_of(stru_ref))
                            .unwrap_or_default();
                        desc.trim()
                            .trim_start_matches('/')
                            .split(['—', '-'])
                            .next()
                            .unwrap_or("")
                            .trim()
                            .eq_ignore_ascii_case("S2")
                    });
                    if !is_s2 {
                        continue;
                    }
                    let gtype = attrs
                        .attr_string_of(item.refno, "GTYPE")
                        .or_else(|| attrs.attr_string_of(item.refno, "GTYP"))
                        .unwrap_or_default()
                        .trim().to_ascii_uppercase();
                    let entry = s2_groups.entry(stru_ref).or_default();
                    if gtype == "BOX" {
                        entry.0.push(item);
                    } else if gtype == "BEAM" {
                        entry.1.push(item);
                    }
                }
                for (stru_ref, (boxes, beams)) in s2_groups {
                    if scope.is_some_and(|ids| !ids.contains(&stru_ref) && !boxes.iter().chain(&beams).any(|e| selected(e))) {
                        continue;
                    }
                    if boxes.is_empty() || beams.is_empty() {
                        missing_input += 1;
                        continue;
                    }
                    checked_items += 1;
                    let read_pt = |r: RefU64, k1: &str, k2: &str| -> Option<[f64; 3]> {
                        attrs
                            .attr_string_of(r, k1)
                            .or_else(|| attrs.attr_string_of(r, k2))
                            .and_then(|s| super::parse_point_vec3(&s))
                            .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
                    };
                    let mut worst_free_end_gap = 0.0f64;
                    let mut worst_box_ref = boxes[0].refno;
                    for b in &boxes {
                        let gap = if let Some(p_start) = read_pt(b.refno, "POSSTART", "POSS") {
                            let axis = read_pt(b.refno, "POSEND", "POSE")
                                .and_then(|p_end| {
                                    let dx = p_end[0] - p_start[0];
                                    let dy = p_end[1] - p_start[1];
                                    let dz = p_end[2] - p_start[2];
                                    let len = (dx * dx + dy * dy + dz * dz).sqrt();
                                    (len > 1e-3).then_some([dx / len, dy / len, dz / len])
                                })
                                .unwrap_or([0.0, 0.0, 1.0]);
                            beams
                                .iter()
                                .map(|bm| {
                                    let bp = read_pt(bm.refno, "POSSTART", "POSS").unwrap_or([
                                        bm.aabb.center().x as f64,
                                        bm.aabb.center().y as f64,
                                        bm.aabb.center().z as f64,
                                    ]);
                                    ((bp[0] - p_start[0]) * axis[0]
                                        + (bp[1] - p_start[1]) * axis[1]
                                        + (bp[2] - p_start[2]) * axis[2])
                                        .abs()
                                })
                                .fold(f64::INFINITY, f64::min)
                        } else {
                            let box_min_z = b.aabb.mins.z as f64;
                            beams
                                .iter()
                                .map(|bm| ((bm.aabb.center().z as f64) - box_min_z).abs())
                                .fold(f64::INFINITY, f64::min)
                        };
                        if gap.is_finite() && gap > worst_free_end_gap {
                            worst_free_end_gap = gap;
                            worst_box_ref = b.refno;
                        }
                    }
                    if worst_free_end_gap - MEASURE_EPS_MM > 100.0 {
                        let mut hl = vec![stru_ref.to_pdms_str()];
                        hl.extend(boxes.iter().map(|b| b.refno.to_pdms_str()));
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: stru_ref.to_pdms_str(),
                            source_noun: "STRU".into(),
                            target_refno: Some(worst_box_ref.to_pdms_str()),
                            room_num: None,
                            measured_mm: Some(worst_free_end_gap),
                            threshold_mm: Some(100.0),
                            highlight_color: None,
                            highlight_refnos: hl,
                            detail: format!(
                                "S2 支吊架 {} 方钢自由端距最外侧托臂根部 {:.1} mm > 规范最大 100 mm",
                                stru_ref.to_pdms_str(),
                                worst_free_end_gap
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::SupportEmbeddedPlateMargins => {
                // 电气#38（#278 / #418）：支吊架预埋件距孔洞或宿主墙体边缘最小距离（按埋件类型配置表）
                const PLATE_NOUNS: &[&str] =
                    &["PANE", "BOX", "FIXI", "FIXING", "FITT", "EQUI", "SCOM", "SUBE"];
                const HOST_WALL_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL"];
                let openings: &[&RoomItem] = &get_solid_openings().0;
                let candidate_walls: Vec<&RoomItem> = entries
                    .iter()
                    .filter(|e| {
                        HOST_WALL_NOUNS.contains(&e.noun.as_str())
                            && e.noun != "CWALL"
                            && !attrs
                                .attr_string_of(e.refno, "FUNC")
                                .is_some_and(|f| f.trim().eq_ignore_ascii_case("RING"))
                    })
                    .collect();
                for item in entries
                    .iter().filter(|item| selected(item))
                    .filter(|e| PLATE_NOUNS.contains(&e.noun.as_str()))
                {
                    let jgobjbase = jgobjbase_of(item.refno, attrs);
                    let desc = attrs.attr_string_of(item.refno, "DESC");
                    let text = [
                        attrs.name_of(item.refno),
                        attrs.attr_string_of(item.refno, "SPREF"),
                        attrs.attr_string_of(item.refno, "STEXT"),
                        desc.clone(),
                        jgobjbase.clone(),
                    ]
                    .into_iter().flatten().collect::<Vec<_>>().join(" ");
                    let u = text.to_ascii_uppercase();
                    let is_plate = text.contains("埋件")
                        || text.contains("预埋")
                        || u.contains("EMBED")
                        || u.contains("YMJ")
                        || u.contains("-EP")
                        || u.contains("/EP");
                    if !is_plate {
                        continue;
                    }
                    checked_items += 1;
                    let plate_type = resolve_embedded_plate_type(item, jgobjbase.as_deref(), desc.as_deref(), attrs);
                    let threshold = config
                        .embedded_plate_margins
                        .iter()
                        .find(|entry| {
                            let cu = entry.type_code.trim().to_ascii_uppercase();
                            plate_type.as_deref() == Some(cu.as_str())
                                || has_delimited_code(&u, &cu)
                        })
                        .map(|e| e.min_margin_mm)
                        .unwrap_or(config.embedded_plate_default_margin_mm);
                    let nearest_opening = openings
                        .iter()
                        .filter(|t| t.refno != item.refno)
                        .map(|t| {
                            (aabb_min_distance(&item.aabb, &t.aabb) as f64, t.refno, "孔洞")
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0));
                    let nearest_wall_edge = candidate_walls
                        .iter()
                        .filter(|w| w.refno != item.refno)
                        .filter_map(|w| {
                            host_wall_edge_margin_mm(&item.aabb, w).map(|d| (d, w.refno, "墙体边缘"))
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0));
                    let nearest = match (nearest_opening, nearest_wall_edge) {
                        (Some(a), Some(b)) => {
                            if a.0 <= b.0 {
                                Some(a)
                            } else {
                                Some(b)
                            }
                        }
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    if nearest.is_none() { missing_reference += 1; }
                    if let Some((dist, tgt_ref, kind_label)) = nearest
                        && dist + MEASURE_EPS_MM < threshold
                    {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: item.refno.to_pdms_str(),
                            source_noun: item.noun.clone(),
                            target_refno: Some(tgt_ref.to_pdms_str()),
                            room_num: None,
                            measured_mm: Some(dist),
                            threshold_mm: Some(threshold),
                            highlight_color: None,
                            highlight_refnos: vec![item.refno.to_pdms_str(), tgt_ref.to_pdms_str()],
                            detail: format!(
                                "支吊架预埋件 {} 距{} {} 仅 {:.1} mm < 类型表最小 {:.0} mm",
                                item.refno.to_pdms_str(),
                                kind_label,
                                tgt_ref.to_pdms_str(),
                                dist,
                                threshold
                            ),
                        });
                    }
                }
            }
            AttrRuleKind::EmptyVvOpeningHeightAboveFloor
            | AttrRuleKind::EmptyVvOpeningRequiresMesh => {
                // 通风#8（#294）与 通风#22（#305）/ #428：编号 VV 且孔洞内无物项的结构孔洞（含墙板负几何 NBOX/NCYL/NXTR 与实体套管 PFIT）
                const STRUCT_IGNORE: &[&str] = &[
                    "WALL", "GWALL", "CWALL", "STWALL", "FLOOR", "CFLOOR", "PANE", "HOLE", "OPEN",
                    "SLH", "NBOX", "NCYL", "NXTR",
                ];
                let floors: Vec<&RoomItem> = entries
                    .iter()
                    .filter(|e| {
                        matches!(e.noun.as_str(), "FLOOR" | "CFLOOR")
                            || (e.noun == "PANE"
                                && (e.aabb.maxs.x - e.aabb.mins.x) >= 1000.0
                                && (e.aabb.maxs.y - e.aabb.mins.y) >= 1000.0
                                && (e.aabb.maxs.z - e.aabb.mins.z) <= 1500.0)
                    })
                    .collect();
                // 预计算含 MESH 元件的 BRAN 集合（#305：51 mm 内有含 MESH 的 BRAN）
                let mesh_brans: HashSet<RefU64> = entries
                    .iter()
                    .filter(|e| e.noun == "MESH")
                    .filter_map(|e| attrs.branch_root_of(e.refno))
                    .collect();
                let (solid_openings, solid_opening_set) = get_solid_openings();
                for &open in solid_openings {
                    if !selected(open) { continue; }
                    let jgobjbase = jgobjbase_of(open.refno, attrs);
                    let text = [
                        attrs.name_of(open.refno),
                        attrs.attr_string_of(open.refno, "SPREF"),
                        attrs.attr_string_of(open.refno, "DESC"),
                        jgobjbase.clone(),
                    ]
                    .into_iter().flatten().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
                    if !has_delimited_code(&text, "VV") && !text.contains("VV") {
                        continue;
                    }
                    // 孔洞内无物项判定（兼认 CNPE 2016 JGOBJBASE「有物项」标记与三维实体相交）
                    if jgobjbase.as_deref().is_some_and(|jg| jg.contains("有物项")) {
                        continue;
                    }
                    let occupied = get_intersecting_in_order(&open.aabb).into_iter().any(|c| {
                        c.refno != open.refno
                            && !STRUCT_IGNORE.contains(&c.noun.as_str())
                            && open.aabb.intersects(&c.aabb)
                            && !solid_opening_set.contains(&c.refno)
                    });
                    if occupied {
                        continue;
                    }
                    checked_items += 1;
                    if rule.kind == AttrRuleKind::EmptyVvOpeningHeightAboveFloor {
                        let floor_gap = floors
                            .iter()
                            .filter(|f| {
                                xy_overlaps(&open.aabb, &f.aabb) && f.aabb.mins.z < open.aabb.mins.z
                            })
                            .map(|f| ((open.aabb.mins.z - f.aabb.maxs.z).max(0.0) as f64, f.refno))
                            .min_by(|a, b| a.0.total_cmp(&b.0));
                        if floor_gap.is_none() { missing_reference += 1; }
                        if let Some((h, floor_ref)) = floor_gap
                            && h + MEASURE_EPS_MM < 2000.0
                        {
                            violations.push(AttrViolationJson {
                                evidence: Vec::new(),
                                source_refno: open.refno.to_pdms_str(),
                                source_noun: open.noun.clone(),
                                target_refno: Some(floor_ref.to_pdms_str()),
                                room_num: None,
                                measured_mm: Some(h),
                                threshold_mm: Some(2000.0),
                                highlight_color: None,
                                highlight_refnos: vec![open.refno.to_pdms_str(), floor_ref.to_pdms_str(),],
                                detail: format!(
                                    "空 VV 结构孔洞 {} 距下方楼板顶 {:.1} mm < 规范最小 2000 mm",
                                    open.refno.to_pdms_str(),
                                    h
                                ),
                            });
                        }
                    } else {
                        let probe = Aabb::new(
                            open.aabb.mins - parry3d::math::Vector::repeat(51.0),
                            open.aabb.maxs + parry3d::math::Vector::repeat(51.0),
                        );
                        let has_mesh = get_intersecting_in_order(&probe).into_iter().any(|c| {
                            c.refno != open.refno
                                && probe.intersects(&c.aabb)
                                && (c.noun == "MESH"
                                    || attrs
                                        .branch_root_of(c.refno)
                                        .is_some_and(|b| mesh_brans.contains(&b)))
                        });
                        if !has_mesh {
                            violations.push(AttrViolationJson {
                                evidence: Vec::new(),
                                source_refno: open.refno.to_pdms_str(),
                                source_noun: open.noun.clone(),
                                target_refno: None,
                                room_num: None,
                                measured_mm: Some(0.0),
                                threshold_mm: Some(51.0),
                                highlight_color: None,
                                highlight_refnos: vec![open.refno.to_pdms_str()],
                                detail: format!(
                                    "空 VV 转送风口孔洞 {} 周边 51 mm 范围内未检出含 MESH 风口的 BRAN",
                                    open.refno.to_pdms_str()
                                ),
                            });
                        }
                    }
                }
            }
            AttrRuleKind::HvacValveDedicatedSupport => {
                // 通风#28（#306 / #418）：防火阀 VAF、隔离阀 VAI、止回阀 VAN 包围盒外扩 10 mm 内须有支架
                let mut supp_container_cache: HashMap<RefU64, bool> = HashMap::new();
                let mut supp_item_cache: HashMap<RefU64, bool> = HashMap::new();
                for valve in entries
                    .iter().filter(|item| selected(item))
                    .filter(|e| matches!(e.noun.as_str(), "DAMP" | "VALV"))
                {
                    let text = [
                        attrs.name_of(valve.refno),
                        attrs.attr_string_of(valve.refno, "SPREF"),
                        attrs.attr_string_of(valve.refno, "STEXT"),
                        attrs.attr_string_of(valve.refno, "DESC"),
                    ]
                    .into_iter().flatten().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
                    if !(text.contains("VAF") || text.contains("VAI") || text.contains("VAN")) {
                        continue;
                    }
                    checked_items += 1;
                    let probe = Aabb::new(
                        valve.aabb.mins - parry3d::math::Vector::repeat(10.0),
                        valve.aabb.maxs + parry3d::math::Vector::repeat(10.0),
                    );
                    let supported = get_intersecting_in_order(&probe).into_iter().any(|cand| {
                        cand.refno != valve.refno
                            && probe.intersects(&cand.aabb)
                            && is_hvac_support_entry(cand, attrs, &mut supp_container_cache, &mut supp_item_cache)
                    });
                    if !supported {
                        violations.push(AttrViolationJson {
                            evidence: Vec::new(),
                            source_refno: valve.refno.to_pdms_str(),
                            source_noun: valve.noun.clone(),
                            target_refno: None,
                            room_num: None,
                            measured_mm: Some(0.0),
                            threshold_mm: Some(10.0),
                            highlight_color: None,
                            highlight_refnos: vec![valve.refno.to_pdms_str()],
                            detail: format!("风阀 {}（VAF/VAI/VAN）包围盒外扩 10 mm 范围内缺少单独支架", valve.refno.to_pdms_str()),
                        });
                    }
                }
            }
        }
        let violation_total = violations.len();
        let truncated = violation_total > limit;
        violations.truncate(limit);
        let manual = rule.id == "hvac-006";
        let unit = match rule.kind {
            AttrRuleKind::HvacOrderedSupportSpacing | AttrRuleKind::CableTrayLayerOrder
                | AttrRuleKind::CableTraySupportSequenceExclusion => "pair",
            AttrRuleKind::DiffusiveFireZone | AttrRuleKind::LocalizedFireZone => "room",
            AttrRuleKind::ItubInsulationConsistency | AttrRuleKind::ItubInsulationThickness40 => "bran",
            _ => "item",
        };
        checked_items = checked_items.saturating_sub(missing_reference);
        let mut coverage = crate::coverage::Coverage::checked(unit, checked_items);
        coverage.miss("missing_reference", missing_reference);
        coverage.miss("missing_rule_input", missing_input);
        if fire_zone_rule(rule.kind) {
            room_coverage.checked = checked_items;
            room_coverage.applicable += checked_items;
            coverage = room_coverage;
        } else if rule.kind == AttrRuleKind::CableTrayFirezoneTrainMatch {
            if semantics.blocks.is_empty() { coverage.reason("room_semantics_empty", 1); }
            for block in semantics.blocks.iter().filter(|b| b.evaluation_bounds().is_none()) {
                block.record_gap(&mut coverage);
            }
        }
        coverage.miss("missing_support_geometry", missing_pairs);
        let mut assessment = crate::coverage::Assessment::new(coverage, rule.requirement, violation_total, violations.len());
        if manual && scope_order.is_none_or(|v| v.len() < 2) {
            assessment.verdict = crate::coverage::Verdict::ManualRequired;
        }
        results.push(AttrRuleResultJson {
            assessment,
            id: rule.id,
            issue: rule.issue,
            discipline: rule.discipline,
            title: rule.title,
            requirement: rule.requirement,
            checked_items,
            violation_total,
            violations,
            truncated,
        });
    }

    AttrRuleCheckResponse {
        tree_state: "Ready".to_string(),
        rules_run: results.len(),
        results,
        elapsed_ms: t0.elapsed().as_millis(),
        warnings,
    }
}

/// 生产入口（`GET /api/v1/rule-check/attrs/run[?rules=...&refno=...]`）。
pub async fn run(
    ids: Option<Vec<String>>,
    scope: Option<Vec<RefU64>>,
    attrs: Arc<dyn ElementAttributes>,
) -> AttrRuleCheckResponse {
    run_with_host(crate::host::host().as_ref(), ids, scope, attrs).await
}

/// 显式注入 [`crate::host::RuleCheckHost`] 执行属性规则。
pub async fn run_with_host(
    host: &dyn crate::host::RuleCheckHost,
    ids: Option<Vec<String>>,
    scope: Option<Vec<RefU64>>,
    attrs: Arc<dyn ElementAttributes>,
) -> AttrRuleCheckResponse {
    run_with_host_limited(host, ids, scope, attrs, MAX_VIOLATIONS_PER_RULE).await
}

pub(crate) async fn run_with_host_limited(
    host: &dyn crate::host::RuleCheckHost,
    ids: Option<Vec<String>>,
    scope: Option<Vec<RefU64>>,
    attrs: Arc<dyn ElementAttributes>,
    limit: usize,
) -> AttrRuleCheckResponse {
    let t0 = Instant::now();
    let attrs: Arc<dyn ElementAttributes> = Arc::new(super::MemoizedElementAttributes::new(attrs));
    let (semantics, mut extra_warnings) = match room::load_with_host(host).await {
        Ok(sem) => (sem, Vec::new()),
        Err(err) => (
            RoomSemantics::default(),
            vec![format!("房间语义加载跳过（火灾分区/序列一致项为空）: {err}")],
        ),
    };
    let missing_semantics = !extra_warnings.is_empty();
    let (mut entries, tree_state, ready) = {
        let tree = GLOBAL_AABB_TREE.read().await;
        let (state_label, ready) = host.spatial_tree_state();
        let entries: Vec<RoomItem> = if ready {
            let probe = Aabb::new(
                Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
                Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
            );
            tree.locate_intersecting_bounds(&probe)
                .map(|e| RoomItem {
                    refno: e.refno,
                    noun: e.noun.clone(),
                    aabb: e.aabb,
                })
                .collect()
        } else {
            Vec::new()
        };
        (entries, state_label, ready)
    };
    let mut opening_gaps = Default::default();
    if !ready {
        extra_warnings.push(format!("空间树未就绪（{tree_state}），属性规则结果为空"));
    } else {
        let (selected_rules, _) = select_attr_rules(ids.as_deref());
        let needs_neg_openings = selected_rules
            .iter()
            .any(|r| rule_needs_negative_openings(r.kind));
        if needs_neg_openings {
            let existing: HashSet<RefU64> = entries.iter().map(|e| e.refno).collect();
            let neg_openings = super::load_negative_openings_with_host(host, Arc::clone(&attrs)).await;
            opening_gaps = neg_openings.gaps;
            for (refno, noun, aabb) in neg_openings.entries.iter() {
                if !existing.contains(refno) {
                    entries.push(RoomItem { refno: *refno, noun: noun.clone(), aabb: *aabb, });
                }
            }
        }
    }
    let fire_scope = match scope.as_deref() {
        Some(selected) if select_attr_rules(ids.as_deref()).0.iter().any(|r| fire_zone_rule(r.kind)) => {
            Some(FireRoomScope::resolve(host, &entries, selected, &semantics, attrs.as_ref()).await)
        }
        _ => None,
    };
    let config = AttrRuleConfig::default();
    let mut response = tokio::task::spawn_blocking(move || {
        evaluate_attrs_limited(&semantics, &entries, ids.as_deref(), scope.as_deref(), attrs.as_ref(), &config, limit, fire_scope.as_ref())
    })
    .await
    .unwrap_or_else(|join| AttrRuleCheckResponse {
        tree_state: tree_state.clone(),
        rules_run: 0,
        results: Vec::new(),
        elapsed_ms: t0.elapsed().as_millis(),
        warnings: vec![format!("属性规则评测任务异常结束: {join}")],
    });
    response.tree_state = tree_state;
    for row in &mut response.results {
        if ATTR_RULES.iter().any(|r| r.id == row.id && rule_needs_negative_openings(r.kind)) {
            row.assessment.mark_opening_gaps(&opening_gaps, row.violation_total);
            row.checked_items = row.assessment.coverage.checked;
        }
        if row.assessment.verdict == crate::coverage::Verdict::ManualRequired {
            continue;
        }
        if !ready {
            row.assessment.unavailable("tree_not_ready", row.violation_total);
        } else if missing_semantics && matches!(row.id, "elec-042" | "elec-043" | "elec-044") {
            row.assessment
                .unavailable("room_semantics_unavailable", row.violation_total);
        }
    }
    response.warnings.extend(extra_warnings);
    response.elapsed_ms = t0.elapsed().as_millis();
    response
}

// 单元测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{StubAttrs, item, single_room};

    fn stub() -> StubAttrs { StubAttrs::default() }

    #[test]
    fn layout_020_027_028_walkway_clearance_width_and_height() {
        let mut st = stub();
        st.ancestors.insert((RefU64(1), "SITE"), (RefU64(900), "/1SITE-PATH-01".into()));
        st.ancestors.insert((RefU64(2), "SITE"), (RefU64(900), "/1SITE-PATH-01".into()));

        // BOX 1: 宽 500 (<600 违规)、高 2000 (<2200 违规)，且被管道 10 侵入（#20 违规）
        // BOX 2: 宽 800 (≥600)、高 2400 (≥2200)，无障碍（全部通过）
        let entries = vec![
            item(1, "BOX", [0.0, 0.0, 0.0], [3000.0, 500.0, 2000.0]),
            item(10, "TUBE", [1000.0, 200.0, 1500.0], [1100.0, 300.0, 1600.0]),
            item(2, "BOX", [5000.0, 0.0, 0.0], [8000.0, 800.0, 2400.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["layout-020".into(), "layout-027".into(), "layout-028".into(),]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].violation_total, 1); // #20 侵入
        assert_eq!(res.results[1].violation_total, 1); // #27 宽 500 < 600
        assert_eq!(res.results[2].violation_total, 1); // #28 高 2000 < 2200
    }

    #[test]
    fn layout_030_hydrogen_and_layout_033_cl6000_branch_restrictions() {
        let mut st = stub();
        st.brans.insert(RefU64(1), RefU64(901));
        st.brans.insert(RefU64(2), RefU64(901));
        st.brans.insert(RefU64(3), RefU64(901));
        st.attrs.insert((RefU64(901), ":ZD_FLUID"), "H2-氢气".into());
        st.attrs.insert((RefU64(1), "SPREF"), "/SPEC/ELBO-SR-90".into());
        st.attrs.insert((RefU64(2), "ACONN"), "SWF".into());
        st.attrs.insert((RefU64(3), "SPREF"), "/SPEC/ELBO-LR-90".into());
        st.attrs.insert((RefU64(3), "ACONN"), "BWD".into());

        // CL6000 分支 902：单头承插 OLET 10（违规）+ VM 非标管座 CP04E4001-036 OLET 11（通过）
        st.brans.insert(RefU64(10), RefU64(902));
        st.brans.insert(RefU64(11), RefU64(902));
        st.attrs.insert((RefU64(902), "RTEXT"), "PIPE-CL6000-STD".into());
        st.attrs.insert((RefU64(10), "SPREF"), "/SPEC/SOCKOLET-SW".into());
        st.attrs.insert((RefU64(11), "SPREF"), "/SPEC/VM-CP04E4001-036".into());
        let entries = vec![
            item(1, "ELBO", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            item(2, "VALV", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
            item(3, "ELBO", [40.0, 0.0, 0.0], [50.0, 10.0, 10.0]),
            item(10, "OLET", [100.0, 0.0, 0.0], [110.0, 10.0, 10.0]),
            item(11, "OLET", [200.0, 0.0, 0.0], [210.0, 10.0, 10.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["layout-030".into(), "layout-033".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].violation_total, 2); // 1(SR) + 2(SW)
        assert_eq!(res.results[1].violation_total, 1); // 10(非 CP04E4001-036)
    }

    #[test]
    fn inst_031_insulation_consistency_and_inst_032_thickness_40mm() {
        let mut st = stub();
        for (id, bran) in [(1u64, 910u64), (2, 911)] {
            st.brans.insert(RefU64(id), RefU64(bran));
            st.ancestors.insert((RefU64(bran), "SITE"), (RefU64(701), "/1RRA-INSTHB".into()));
            st.ancestors.insert((RefU64(bran), "ZONE"), (RefU64(702), "/1RCP-ITUB".into()));
        }
        st.attrs.insert((RefU64(800), "INSU"), "0".into());
        st.attrs.insert((RefU64(910), "HREF"), RefU64(800).to_pdms_str());
        st.attrs.insert((RefU64(910), "INSU"), "50mm".into());
        st.attrs.insert((RefU64(911), "HREF"), RefU64(801).to_pdms_str());
        st.attrs.insert((RefU64(801), "INSU"), "60".into());
        st.attrs.insert((RefU64(911), "INSU"), "40".into());
        let entries = vec![
            item(1, "TUBE", [0.0, 0.0, 0.0], [100.0, 10.0, 10.0]),
            item(2, "TUBE", [200.0, 0.0, 0.0], [300.0, 10.0, 10.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["inst-031".into(), "inst-032".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].violation_total, 1); // 031
        assert_eq!(res.results[1].violation_total, 1); // 032
    }

    #[test]
    fn elec_026_naming_035_layer_order_and_036_sequence_exclusion() {
        let mut st = stub();
        st.names.insert(RefU64(1), "/MVCO001".into());
        st.names.insert(RefU64(2), "/LV-GR-001".into());
        // elec-035 & elec-036: 同一竖列/支架上，上层为 LV(GR=B) z=2000，下层为 MV(CO=A) z=1500
        //    另有一对 A(CO) + I(YE) + PAMS1 在另一支架 z=1000..1500 → 允许同架（0 违规）
        st.names.insert(RefU64(3), "/MV-CO-002".into());
        st.names.insert(RefU64(4), "/LV-YE-002".into());
        st.names.insert(RefU64(5), "/C-PAMS1-002".into());
        st.attrs.insert((RefU64(1), ":NPHSasr"), "S1".into());
        st.attrs.insert((RefU64(2), ":NPHSasr"), "S1".into());
        st.attrs.insert((RefU64(3), ":NPHSasr"), "S2".into());
        st.attrs.insert((RefU64(4), ":NPHSasr"), "S2".into());
        st.attrs.insert((RefU64(5), ":NPHSasr"), "S2".into());
        let entries = vec![
            item(1, "CTRAY", [0.0, 0.0, 1500.0], [1000.0, 300.0, 1600.0]), // 下层 MV(A)
            item(2, "CTRAY", [0.0, 0.0, 2000.0], [1000.0, 300.0, 2100.0]), // 上层 LV(B)
            item(3, "CTRAY", [3000.0, 0.0, 2000.0], [4000.0, 300.0, 2100.0]), // 上层 MV(A)
            item(4, "CTRAY", [3000.0, 0.0, 1500.0], [4000.0, 300.0, 1600.0]), // 中层 LV(I)
            item(5, "CTRAY", [3000.0, 0.0, 1000.0], [4000.0, 300.0, 1100.0]), // 下层 C(PAMS1)
        ];
        st.brans.insert(RefU64(1), RefU64(9901));
        st.names.insert(RefU64(9901), "/MV_CO_BRAN".into());
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["elec-026".into(), "elec-035".into(), "elec-036".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].violation_total, 1); // 026: item 1 缺少 '-'
        assert_eq!(res.results[1].violation_total, 1); // 035: LV(2) 在 MV(1) 上方
        assert_eq!(res.results[2].violation_total, 1); // 036: A(1) 与 B(2) 同架互斥，S2(A+I+PAMS1) 通过
    }

    #[tokio::test]
    async fn local_fire_checks_expand_to_all_members_of_selected_rooms_only() {
        use crate::host::test_support::InMemoryRuleCheckHost;
        use crate::coverage::Verdict;
        let mut sem = RoomSemantics::default();
        let mut entries = Vec::new();
        for i in 0..3 {
            let x = i as f32 * 10000.;
            let mut room = single_room(&format!("R{i}"), 100+i, [x, 0., 0.], [x+6000., 4000., 3500.]);
            sem.blocks.append(&mut room.blocks);
            for j in 0..4 {
                let z = 1000. + 400. * j as f32;
                entries.push(item(1+i*4+j, "CTRAY", [x+500.,500.,z], [x+4000.,850.,z+100.]));
            }
        }
        let mut attrs = stub();
        attrs.brans.insert(RefU64(1), RefU64(99));
        let mut host = InMemoryRuleCheckHost::default();
        host.element_rooms.insert(RefU64(1), BTreeSet::from(["R0".into(), "R1".into()]));
        let ids = ["elec-042".into(), "elec-043".into()];
        let selected = [RefU64(99), RefU64(1), RefU64(1)];
        let scope = FireRoomScope::resolve(&host, &entries, &selected, &sem, &attrs).await;
        let run = |sem: &RoomSemantics, scope: &FireRoomScope| {
            evaluate_attrs_limited(sem, &entries, Some(&ids), Some(&selected), &attrs,
                &AttrRuleConfig::default(), 500, Some(scope))
        };
        let all = evaluate_attrs(&sem, &entries, Some(&ids), None, &attrs, &AttrRuleConfig::default());
        for (local, global) in run(&sem, &scope).results.iter().zip(all.results) {
            assert_eq!(global.violation_total, 3);
            let first = &local.violations[0];
            assert!(!first.evidence.is_empty());
            assert!(first.evidence.iter().all(|fact| first.detail.contains(&fact.condition)
                && !fact.refnos.is_empty() && fact.refnos.iter().all(|id| first.highlight_refnos.contains(id))));
            let rows = crate::store::normalize_attr_results("proof", std::slice::from_ref(local), &mut 0);
            assert_eq!(rows[0].evidence.as_ref(), Some(&first.evidence));
            assert_eq!((local.checked_items, local.violation_total), (2, 2));
            assert_eq!(local.assessment.coverage.selected_items, Some(1));
            assert_eq!(local.violations[0].highlight_refnos, global.violations[0].highlight_refnos);
            assert_eq!(local.violations[1].room_num.as_deref(), Some("R1"));
        }
        sem.blocks[1].missing_panels = 1;
        let mixed = run(&sem, &scope);
        let row = &mixed.results[0];
        assert_eq!((row.checked_items, row.violation_total, row.assessment.coverage.unchecked), (1, 1, 1));
        assert_eq!(row.assessment.coverage.unchecked_rooms, ["R1"]);
        assert_eq!(row.assessment.verdict, Verdict::Violated);
        sem.blocks[1].missing_panels = 0;
        let restored = run(&sem, &scope);
        assert!(restored.results.iter().all(|r| r.violation_total == 2
            && !r.assessment.coverage.incomplete()));
        host.element_rooms.clear();
        let empty = FireRoomScope::resolve(&host, &entries, &selected, &sem, &attrs).await;
        assert_eq!(run(&sem, &empty).results[0].assessment.verdict, Verdict::NotApplicable);
        host.element_rooms.insert(RefU64(1), BTreeSet::from(["unknown".into()]));
        let failed = FireRoomScope::resolve(&host, &entries, &selected, &sem, &attrs).await;
        let missing = run(&sem, &failed);
        assert_eq!(missing.results[0].assessment.verdict, Verdict::Uncheckable);
        assert_eq!(missing.results[0].assessment.coverage.reasons["room_membership_unavailable"], 1);
    }

    #[test]
    fn elec_042_diffusive_043_localized_and_044_firezone_train_match() {
        let sem = single_room("R-FZ1", 10, [0.0, 0.0, 0.0], [6000.0, 4000.0, 3500.0]);
        let mut st = stub();
        st.attrs.insert((RefU64(10), ":Firezone"), "1ZFSN0081A".into());
        st.names.insert(RefU64(1), "/MV-CO-01".into());
        st.names.insert(RefU64(2), "/LV-CO-02".into());
        st.names.insert(RefU64(3), "/C-CO-03".into());
        st.names.insert(RefU64(4), "/M-GR-04".into()); // B 列，与 A 列防火分区冲突
        let entries = vec![
            item(1, "CTRAY", [500.0, 500.0, 1000.0], [4000.0, 850.0, 1100.0]),
            item(2, "CTRAY", [500.0, 500.0, 1400.0], [4000.0, 850.0, 1500.0]),
            item(3, "CTRAY", [500.0, 500.0, 1800.0], [4000.0, 850.0, 1900.0]),
            item(4, "CTRAY", [500.0, 500.0, 2200.0], [4000.0, 850.0, 2300.0]),
        ];
        let res = evaluate_attrs(
            &sem,
            &entries,
            Some(&["elec-042".into(), "elec-043".into(), "elec-044".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].violation_total, 1);
        assert_eq!(res.results[0].violations[0].highlight_color, Some("red"));
        assert_eq!(res.results[1].violation_total, 1);
        assert_eq!(res.results[1].violations[0].highlight_color, Some("yellow"));
        assert_eq!(res.results[2].violation_total, 1);
        assert_eq!(res.results[2].violations[0].source_refno, RefU64(4).to_pdms_str());
    }

    #[test]
    fn attr_rule_catalog_exposes_all_21_rules_and_reports_unknown_ids() {
        assert_eq!(attr_rules_catalog().len(), 21);
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &[],
            Some(&["layout-027".into(), "no-such-attr-rule".into()]),
            None,
            &stub(),
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.rules_run, 1);
        assert!(res.warnings.iter().any(|w| w.contains("no-such-attr-rule")));
    }

    #[test]
    fn hvac_006_ordered_support_spacing_flags_over_span_and_direction_change() {
        // 3 个支吊架按点选顺序：1(0,0) → 2(2500,0)（间距 2500 ≤ 3000 正常）→ 3(2500,3500)（间距 3500>3000 且转 90° 方向不一致）
        let entries = vec![
            item(1, "SUPP", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            item(2, "SUPP", [2500.0, 0.0, 0.0], [2550.0, 50.0, 50.0]),
            item(3, "SUPP", [2500.0, 3500.0, 0.0], [2550.0, 3550.0, 50.0]),
        ];
        let order = [RefU64(1), RefU64(2), RefU64(3)];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["hvac-006".into()]),
            Some(&order),
            &stub(),
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].checked_items, 2);
        assert_eq!(res.results[0].violation_total, 1);
        assert!(res.results[0].violations[0].detail.contains("方向不一致"));
    }

    #[test]
    fn inst_020_instrument_and_small_box_maintenance_space() {
        let mut st = stub();
        // 小三箱 1：ELECHB SITE + YK ZONE 下 EQUI，正面 +Y，前方 500 mm 处有柱子侵入 1.5×1.0×2.0 m 空间 → 违规
        st.ancestors.insert((RefU64(1), "SITE"), (RefU64(901), "/1ELECHB-SITE".into()));
        st.ancestors.insert((RefU64(1), "ZONE"), (RefU64(902), "/1LHA-YK-01".into()));
        st.attrs.insert((RefU64(1), "P80_DIR"), "+Y".into());
        // 仪表 2：INSTHB SITE 下 INST，正面 +Y，前方空旷 → 通过
        st.ancestors.insert((RefU64(2), "SITE"), (RefU64(903), "/1RRA-INSTHB".into()));
        st.attrs.insert((RefU64(2), "P80_DIR"), "+Y".into());
        let entries = vec![
            item(1, "EQUI", [0.0, 0.0, 1200.0], [400.0, 200.0, 1700.0]),
            item(10, "COLU", [100.0, 600.0, 0.0], [300.0, 800.0, 2500.0]),
            item(2, "INST", [5000.0, 0.0, 1200.0], [5100.0, 100.0, 1300.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["inst-020".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].checked_items, 2);
        assert_eq!(res.results[0].violation_total, 1);
        assert_eq!(res.results[0].violations[0].source_refno, RefU64(1).to_pdms_str());
        for (id, hits) in [(1, 1), (2, 0)] {
            let scoped = evaluate_attrs(
                &RoomSemantics::default(),
                &entries,
                Some(&["inst-020".into()]),
                Some(&[RefU64(id)]),
                &st,
                &AttrRuleConfig::default(),
            );
            assert_eq!(scoped.results[0].checked_items, 1);
            assert_eq!(scoped.results[0].violation_total, hits);
        }
    }

    #[test]
    fn elec_012_ladder_013_s2_support_and_038_embedded_plate_table() {
        let mut st = stub();
        // elec-012: R1 竖梯圆板 P11=(0,0,1000) P15=(400,0,1000) P99=(0,0,2000) → 右上 (400,0,2000)
        st.attrs.insert((RefU64(1), "SPREF"), "/ELEC/RISER-R1".into());
        st.attrs.insert((RefU64(1), "P11"), "0,0,1000".into());
        st.attrs.insert((RefU64(1), "P15"), "400,0,1000".into());
        st.attrs.insert((RefU64(1), "P99"), "0,0,2000".into());

        // elec-013: S2 支架 STRU 800（DESC="S2—TYPE1"）下方钢 BOX (z=1000..2000) 与托臂 BEAM (z=1150, 1950)
        // 底端 150 > 100 → 违规
        st.attrs.insert((RefU64(800), "DESC"), "S2—TYPE1".into());
        st.ancestors.insert((RefU64(2), "STRU"), (RefU64(800), "/S2-1".into()));
        st.ancestors.insert((RefU64(3), "STRU"), (RefU64(800), "/S2-1".into()));
        st.ancestors.insert((RefU64(4), "STRU"), (RefU64(800), "/S2-1".into()));
        st.attrs.insert((RefU64(2), "GTYPE"), "BOX".into());
        st.attrs.insert((RefU64(3), "GTYPE"), "BEAM".into());
        st.attrs.insert((RefU64(4), "GTYPE"), "BEAM".into());
        st.attrs.insert((RefU64(2), "POSSTART"), "0,0,1000".into());
        st.attrs.insert((RefU64(2), "POSEND"), "0,0,2000".into());
        st.attrs.insert((RefU64(3), "POSSTART"), "0,0,1150".into());
        st.attrs.insert((RefU64(4), "POSSTART"), "0,0,1950".into());

        // elec-038: A 类埋件（表阈值 50 mm）距孔洞 60 mm 通过；B 类埋件（表阈值 70 mm）距孔洞 60 mm 违规
        st.names.insert(RefU64(5), "/SUPP-EMBED-A".into());
        st.names.insert(RefU64(6), "/SUPP-EMBED-B".into());
        let entries = vec![
            item(1, "EQUI", [0.0, 0.0, 1000.0], [400.0, 100.0, 2000.0]),
            item(10, "WALL", [520.0, -500.0, 0.0], [600.0, 500.0, 3000.0]),
            item(2, "SCTN", [2000.0, 0.0, 1000.0], [2100.0, 100.0, 2000.0]),
            item(3, "SCTN", [2100.0, 0.0, 1130.0], [2400.0, 100.0, 1170.0]),
            item(4, "SCTN", [2100.0, 0.0, 1930.0], [2400.0, 100.0, 1970.0]),
            item(5, "PANE", [4000.0, 0.0, 1000.0], [4100.0, 100.0, 1020.0]),
            item(11, "HOLE", [4160.0, 0.0, 1000.0], [4260.0, 100.0, 1020.0]),
            item(6, "PANE", [5000.0, 0.0, 1000.0], [5100.0, 100.0, 1020.0]),
            item(12, "HOLE", [5160.0, 0.0, 1000.0], [5260.0, 100.0, 1020.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["elec-012".into(), "elec-013".into(), "elec-038".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].violation_total, 1);
        assert_eq!(res.results[1].violation_total, 1);
        assert_eq!(res.results[2].violation_total, 1);
    }

    #[test]
    fn hvac_008_022_empty_vv_openings_and_hvac_028_valve_dedicated_support() {
        let mut st = stub();
        st.names.insert(RefU64(1), "/HOLE-VV-01".into());
        st.names.insert(RefU64(2), "/HOLE-VV-02".into());
        st.names.insert(RefU64(3), "/HOLE-VV-03".into());
        st.names.insert(RefU64(30), "/1DVL-VAF-01".into());
        st.names.insert(RefU64(31), "/1DVL-VAI-02".into());
        let entries = vec![
            item(10, "FLOOR", [-500.0, -500.0, -200.0], [5000.0, 1000.0, 0.0]),
            item(1, "HOLE", [0.0, 0.0, 1500.0], [300.0, 200.0, 1800.0]),
            item(2, "HOLE", [1000.0, 0.0, 2200.0], [1300.0, 200.0, 2500.0]),
            item(20, "MESH", [1000.0, 230.0, 2200.0], [1300.0, 250.0, 2500.0]),
            item(3, "HOLE", [2000.0, 0.0, 1000.0], [2300.0, 200.0, 1300.0]),
            item(21, "STRT", [2050.0, 50.0, 1050.0], [2250.0, 150.0, 1250.0]),
            item(30, "DAMP", [3000.0, 0.0, 1500.0], [3200.0, 200.0, 1700.0]),
            item(31, "VALV", [4000.0, 0.0, 1500.0], [4200.0, 200.0, 1700.0]),
            item(32, "SUPP", [4000.0, 0.0, 1705.0], [4200.0, 200.0, 1755.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["hvac-008".into(), "hvac-022".into(), "hvac-028".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].violation_total, 1);
        assert_eq!(res.results[1].violation_total, 1);
        assert_eq!(res.results[2].violation_total, 1);
    }

    #[test]
    fn elec_026_tray_checks_owner_bran_once_and_falls_back_for_orphan_items() {
        let mut st = stub();
        // BRAN 9001 命名合规（"/MV-CO-001"），下辖 2 个无名 FTUB → 0 违规
        st.names.insert(RefU64(9001), "/MV-CO-001".into());
        st.brans.insert(RefU64(1), RefU64(9001));
        st.brans.insert(RefU64(2), RefU64(9001));
        st.brans.insert(RefU64(3), RefU64(9002));
        st.brans.insert(RefU64(4), RefU64(9002));
        st.brans.insert(RefU64(5), RefU64(9002));
        let entries = vec![
            item(1, "FTUB", [0.0, 0.0, 0.0], [100.0, 100.0, 50.0]),
            item(2, "FTUB", [100.0, 0.0, 0.0], [200.0, 100.0, 50.0]),
            item(3, "FTUB", [300.0, 0.0, 0.0], [400.0, 100.0, 50.0]),
            item(4, "FTUB", [400.0, 0.0, 0.0], [500.0, 100.0, 50.0]),
            item(5, "FTUB", [500.0, 0.0, 0.0], [600.0, 100.0, 50.0]),
            item(6, "CTRAY", [800.0, 0.0, 0.0], [900.0, 100.0, 50.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["elec-026".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        let r = &res.results[0];
        assert_eq!(r.checked_items, 3, "2 根 BRAN + 1 个无属主 CTRAY = 3 个被检对象");
        assert_eq!(r.violation_total, 2);
        let sources: Vec<(&str, &str)> = r
            .violations
            .iter()
            .map(|v| (v.source_noun.as_str(), v.source_refno.as_str()))
            .collect();
        assert!(sources.contains(&("CTRAY", &RefU64(6).to_pdms_str())));
        assert!(sources.contains(&("BRAN", &RefU64(9002).to_pdms_str())));
        let bran_v = r
            .violations
            .iter()
            .find(|v| v.source_noun == "BRAN")
            .unwrap();
        assert!(bran_v.detail.contains("含 3 个子件"));
        let custom: NamingRuleSpec = serde_json::from_value(serde_json::json!({ "label": "自定义桥架", "nouns": ["FTUB"] }))
        .unwrap();
        assert_eq!(custom.check_at, NamingCheckLevel::Item);
    }

    #[test]
    fn attr_rules_merge_equipment_primitives_without_self_obstacle() {
        let mut st = stub();
        // 设备 100（电气设备，名字缺 '/' 违规）与设备 200（小三箱 ELECHB + YK，前方无外部障碍物），
        // 空间树里只有它们名下的 BOX/CYLI 基本体。
        st.specs.insert(RefU64(100), SPEC_VALUE_ELEC);
        st.names.insert(RefU64(100), "BADNAME".into());
        st.ancestors.insert((RefU64(10), "EQUI"), (RefU64(100), "BADNAME".into()));
        st.ancestors.insert((RefU64(11), "EQUI"), (RefU64(100), "BADNAME".into()));
        st.names.insert(RefU64(200), "/1YK-BOX-01".into());
        st.ancestors.insert((RefU64(20), "EQUI"), (RefU64(200), "/1YK-BOX-01".into()));
        st.ancestors.insert((RefU64(200), "SITE"), (RefU64(700), "/1ELECHB".into()));
        st.ancestors.insert((RefU64(200), "ZONE"), (RefU64(701), "/1YK-ZONE".into()));
        st.attrs.insert((RefU64(200), "FRONT_DIR"), "0 -1 0".into());
        let mut entries = vec![
            item(10, "BOX", [0.0, 0.0, 1000.0], [200.0, 200.0, 1500.0]),
            item(11, "CYLI", [200.0, 0.0, 1000.0], [400.0, 200.0, 1500.0]),
            item(20, "BOX", [5000.0, 5000.0, 1200.0], [5400.0, 5400.0, 1800.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["elec-026".into(), "inst-020".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].checked_items, 1);
        assert_eq!(res.results[0].violation_total, 1);
        assert_eq!(res.results[0].violations[0].source_refno, RefU64(100).to_pdms_str());
        assert_eq!(res.results[1].checked_items, 1, "小三箱 EQUI 200 被合并检出");
        assert_eq!(res.results[1].violation_total, 0, "名下 BOX 20 不得被误判为侵入自身前方检修空间的障碍物");
        entries.push(item(30, "WALL", [4800.0, 4500.0, 0.0], [5600.0, 4900.0, 3000.0]));
        let res_blocked = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["inst-020".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res_blocked.results[0].violation_total, 1);
        assert_eq!(res_blocked.results[0].violations[0].target_refno.as_deref(), Some(RefU64(30).to_pdms_str().as_str()));
    }

    #[test]
    fn elec_038_measures_host_wall_edge_margin_and_ignores_ring_wall_aabb_and_parses_jgobjbase() {
        let mut st = stub();
        st.names.insert(RefU64(1), "/1LR05SS0106N".into());
        st.attrs.insert((RefU64(1), "DESC"), "非标埋件（N）".into());
        st.attrs.insert((RefU64(1), "TYPE"), "PANE".into());
        st.names.insert(RefU64(2), "/1LR05SS0199N".into());
        st.attrs.insert((RefU64(2), "DESC"), "非标埋件（N）".into());

        // 3) 地面水平埋件位于环形墙（FUNC=RING）包围盒下方 20 mm → 不得误报 20 mm
        st.names.insert(RefU64(3), "/1RS03JJ0016N".into());
        st.attrs.insert((RefU64(3), "JGOBJBASE"), "非标埋件（N）|Y2|矩形|700*500*25".into());
        st.attrs.insert((RefU64(20), "FUNC"), "RING".into());

        // 4) CNPE 2016 标准埋件（A 类阈值 50 mm）距实体套管 PFIT 40 mm → 报孔洞违规 40 mm
        st.names.insert(RefU64(4), "/1RS03VV0200P-2".into());
        st.attrs.insert((RefU64(4), "JGOBJBASE"), "标准埋件（P）|A|矩形|300*300*25".into());
        st.names.insert(RefU64(30), "/1RS03TT0073T".into());
        st.attrs.insert((RefU64(30), "JGOBJBASE"), "套管（T）|Φ150|圆形|186*186*1780".into());
        st.names.insert(RefU64(31), "/-RX-CCV-S2008-V1/F1".into());
        let entries = vec![
            // 平直墙 10：X 向长 5000，Y 向厚 300，Z 高 3000
            item(10, "STWALL", [0.0, 0.0, 0.0], [5000.0, 300.0, 3000.0]),
            item(1, "PANE", [2000.0, 275.0, 1000.0], [2300.0, 300.0, 1300.0]),
            item(2, "PANE", [30.0, 275.0, 1000.0], [330.0, 300.0, 1300.0]),
            item(20, "WALL", [-28000.0, -28000.0, 0.0], [0.0, 0.0, 3600.0]),
            item(3, "PANE", [-22824.0, -2399.0, -45.0], [-22124.0, -1899.0, -20.0]),
            item(4, "PANE", [8000.0, 0.0, 0.0], [8300.0, 300.0, 25.0]),
            item(30, "PFIT", [8340.0, 0.0, -500.0], [8526.0, 186.0, 500.0]),
            item(31, "FITT", [8000.0, 310.0, 0.0], [8100.0, 410.0, 25.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["elec-038".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        let r = &res.results[0];
        assert_eq!(r.checked_items, 4);
        assert_eq!(r.violation_total, 2, "仅墙边过近埋件 2 与距套管过近埋件 4 违规: {:?}", r.violations);
        let v2 = r
            .violations
            .iter()
            .find(|v| v.source_refno == RefU64(2).to_pdms_str())
            .unwrap();
        assert!((v2.measured_mm.unwrap() - 30.0).abs() < 1e-3);
        assert!(v2.detail.contains("距墙体边缘"));
        let v4 = r
            .violations
            .iter()
            .find(|v| v.source_refno == RefU64(4).to_pdms_str())
            .unwrap();
        assert!((v4.measured_mm.unwrap() - 40.0).abs() < 1e-3);
        assert!((v4.threshold_mm.unwrap() - 50.0).abs() < 1e-3);
        assert!(v4.detail.contains("距孔洞"));
    }

    #[test]
    fn hvac_028_recognizes_mds_structural_supports_without_room_volume_false_pass() {
        let mut st = stub();
        st.names.insert(RefU64(1), "/1CAM067VAF".into());
        st.names.insert(RefU64(2), "/1VES525VAF".into());

        // 支架型钢 11 位于 PURP=SUPP 的暖通支吊架 ZONE 下（距风阀 1 为 5 mm ≤ 10 mm）→ 风阀 1 通过
        st.names.insert(RefU64(11), "/-KX-CAM-S4005-BAR-1".into());
        st.ancestors.insert((RefU64(11), "ZONE"), (RefU64(500), "/-KX-CAM-4-HVAC-SUPP".into()));
        st.attrs.insert((RefU64(500), "PURP"), "SUPP".into());

        // 房间正体积 PANE 12 虽与风阀 2 相交（0 mm），但属房间 ZONE（PURP=NI）→ 不得误认作支架，风阀 2 仍报缺支架
        st.ancestors.insert((RefU64(12), "ZONE"), (RefU64(600), "/1RX-RM".into()));
        st.attrs.insert((RefU64(600), "PURP"), "NI".into());
        let entries = vec![
            item(1, "DAMP", [0.0, 0.0, 1000.0], [300.0, 800.0, 1900.0]),
            item(11, "SCTN", [0.0, -60.0, 1000.0], [300.0, -5.0, 1900.0]),
            item(2, "DAMP", [5000.0, 0.0, 1000.0], [5300.0, 800.0, 1900.0]),
            item(12, "PANE", [4000.0, -1000.0, 0.0], [7000.0, 2000.0, 3000.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["hvac-028".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        let r = &res.results[0];
        assert_eq!(r.checked_items, 2);
        assert_eq!(r.violation_total, 1);
        assert_eq!(r.violations[0].source_refno, RefU64(2).to_pdms_str());
    }

    #[test]
    fn elec_013_supports_dabacon_gtyp_and_poss_pose_free_end_projection() {
        let mut st = stub();
        // STRU 800（真实 AMS 样本 24383/80213 口径）：BOX POSS=[365,0,-140], POSE=[365,0,788]（顶埋件端），
        // 下托臂 POSS=[285,0,-40] 距自由端 100 mm → 通过（不得把顶埋件端 788-160=628 mm 误判违规）
        st.attrs.insert((RefU64(800), "DESC"), "S2-82-550-HSS160X160X20-YMJ750X750X50".into());
        st.ancestors.insert((RefU64(1), "STRU"), (RefU64(800), String::new()));
        st.ancestors.insert((RefU64(2), "STRU"), (RefU64(800), String::new()));
        st.ancestors.insert((RefU64(3), "STRU"), (RefU64(800), String::new()));
        st.attrs.insert((RefU64(1), "GTYP"), "BOX".into());
        st.attrs.insert((RefU64(1), "POSS"), "365,0,-140".into());
        st.attrs.insert((RefU64(1), "POSE"), "365,0,788".into());
        st.attrs.insert((RefU64(2), "GTYP"), "BEAM".into());
        st.attrs.insert((RefU64(2), "POSS"), "285,0,-40".into());
        st.attrs.insert((RefU64(3), "GTYP"), "BEAM".into());
        st.attrs.insert((RefU64(3), "POSS"), "285,0,160".into());

        // STRU 801：最外侧托臂距 BOX 自由端 135 mm > 100 mm → 报违规 135 mm
        st.attrs.insert((RefU64(801), "DESC"), "S2-82-550-HSS160X160X20".into());
        st.ancestors.insert((RefU64(11), "STRU"), (RefU64(801), String::new()));
        st.ancestors.insert((RefU64(12), "STRU"), (RefU64(801), String::new()));
        st.attrs.insert((RefU64(11), "GTYP"), "BOX".into());
        st.attrs.insert((RefU64(11), "POSS"), "365,0,-140".into());
        st.attrs.insert((RefU64(11), "POSE"), "365,0,788".into());
        st.attrs.insert((RefU64(12), "GTYP"), "BEAM".into());
        st.attrs.insert((RefU64(12), "POSS"), "285,0,-5".into());
        let entries = vec![
            item(1, "SCTN", [0.0, 0.0, 0.0], [100.0, 100.0, 900.0]),
            item(2, "SCTN", [0.0, 0.0, 100.0], [600.0, 100.0, 150.0]),
            item(3, "SCTN", [0.0, 0.0, 300.0], [600.0, 100.0, 350.0]),
            item(11, "SCTN", [1000.0, 0.0, 0.0], [1100.0, 100.0, 900.0]),
            item(12, "SCTN", [1000.0, 0.0, 135.0], [1600.0, 100.0, 185.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["elec-013".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        let r = &res.results[0];
        assert_eq!(r.checked_items, 2);
        assert_eq!(r.violation_total, 1);
        assert_eq!(r.violations[0].source_refno, RefU64(801).to_pdms_str());
        assert!((r.violations[0].measured_mm.unwrap() - 135.0).abs() < 1e-3);
    }

    #[test]
    fn hvac_008_022_recognizes_nbox_and_pfit_openings_and_skips_jgobjbase_occupied_and_room_volu() {
        let mut st = stub();
        // NBOX 1：JGOBJBASE 标注「有物项」→ 即使无显式管道相交也跳过（不误判为空孔洞）
        st.names.insert(RefU64(1), "/1RS03VV0045K".into());
        st.attrs.insert((RefU64(1), "JGOBJBASE"), "专业孔洞（有物项）（K）||矩形|600*600*1780".into());

        // NBOX 2：空 VV 结构孔洞，距下方真实 FLOOR 10 仅 1400 mm < 2000 mm（即使存在高 3600 mm 的房间正体积 PANE 11）
        st.names.insert(RefU64(2), "/1RS03VV0001K".into());
        st.attrs.insert((RefU64(2), "JGOBJBASE"), "专业孔洞（无物项）（K）||矩形|600*600*300".into());
        st.names.insert(RefU64(3), "/1RS03VV0004T".into());
        st.attrs.insert((RefU64(3), "JGOBJBASE"), "套管（T）|Φ300|圆形".into());

        // 普通通风预埋件 PANE 4（虽名含 VV，但不是孔洞）→ 不纳入 hvac-008/022
        st.names.insert(RefU64(4), "/1RS03VV0359P".into());
        st.attrs.insert((RefU64(4), "JGOBJBASE"), "标准埋件（P）|X|矩形|300*300*25".into());
        let entries = vec![
            item(10, "FLOOR", [-1000.0, -1000.0, -200.0], [6000.0, 6000.0, 0.0]),
            // 高 3600 mm 的房间正体积 PANE 11 不得当成楼板
            item(11, "PANE", [-1000.0, -1000.0, 0.0], [6000.0, 6000.0, 3600.0]),
            item(1, "NBOX", [0.0, 0.0, 1200.0], [600.0, 300.0, 1800.0]),
            item(2, "NBOX", [1500.0, 0.0, 1400.0], [2100.0, 300.0, 1700.0]),
            item(3, "PFIT", [3000.0, 0.0, 2500.0], [3300.0, 300.0, 2800.0]),
            item(4, "PANE", [4500.0, 0.0, 1000.0], [4800.0, 25.0, 1300.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["hvac-008".into(), "hvac-022".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].checked_items, 2);
        assert_eq!(res.results[0].violation_total, 1);
        assert_eq!(res.results[0].violations[0].source_refno, RefU64(2).to_pdms_str());
        assert_eq!(res.results[1].checked_items, 2);
        assert_eq!(res.results[1].violation_total, 2);
    }

    #[test]
    fn ispe_spec_tree_resolves_radial_insulation_for_spatial_and_attr_rules() {
        let mut st = stub();
        // 构造真实 E3D ISPE 选型树：SPEC(500, QUES=TYPE) -> SELE(501, TANS=INSU, QUES=TEMP)
        // -> SPCO(503, ANSW=10, MAXA=50, CATR=600[PARA=80 => 径向 40mm])
        // -> SPCO(504, ANSW=100, MAXA=300, CATR=601[PARA=100 => 径向 50mm])
        st.attrs.insert((RefU64::from_two_nums(12345, 500), "TYPE"), "SPEC".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 600), "GTYP"), "INSU".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 601), "GTYP"), "INSU".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 500), "QUES"), "TYPE".into());
        st.children.insert(RefU64::from_two_nums(12345, 500), vec![(RefU64::from_two_nums(12345, 501), "SELE".into())]);
        st.attrs.insert((RefU64::from_two_nums(12345, 501), "TANS"), "INSU".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 501), "QUES"), "TEMP".into());
        st.children.insert(RefU64::from_two_nums(12345, 501), vec![(RefU64::from_two_nums(12345, 502), "SELE".into())]);
        st.attrs.insert((RefU64::from_two_nums(12345, 502), "ANSW"), "60".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 502), "MAXA"), "120".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 502), "QUES"), "PBOR".into());
        st.children.insert(RefU64::from_two_nums(12345, 502), vec![(RefU64::from_two_nums(12345, 503), "SPCO".into()), (RefU64::from_two_nums(12345, 504), "SPCO".into())]);
        st.attrs.insert((RefU64::from_two_nums(12345, 503), "ANSW"), "10".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 503), "MAXA"), "50".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 503), "CATR"), RefU64::from_two_nums(12345, 600).to_pdms_str());
        st.attrs.insert((RefU64::from_two_nums(12345, 600), "PARA"), "80".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 504), "ANSW"), "100".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 504), "MAXA"), "300".into());
        st.attrs.insert((RefU64::from_two_nums(12345, 504), "CATR"), RefU64::from_two_nums(12345, 601).to_pdms_str());
        st.attrs.insert((RefU64::from_two_nums(12345, 601), "PARA"), "100".into());
        for (item_id, bran_id, hbor) in [(1u64, 901u64, "20"), (2u64, 902u64, "150")] {
            st.brans.insert(RefU64(item_id), RefU64(bran_id));
            st.attrs.insert((RefU64(bran_id), "ISPE"), RefU64::from_two_nums(12345, 500).to_pdms_str());
            st.attrs.insert((RefU64(bran_id), "TEMP"), "80".into());
            st.attrs.insert((RefU64(bran_id), "HBOR"), hbor.into());
            st.ancestors.insert((RefU64(bran_id), "SITE"), (RefU64(700), "/1INSTHB".into()));
            st.ancestors.insert((RefU64(bran_id), "ZONE"), (RefU64(701), "/1RCP-ITUB".into()));
        }
        assert!((effective_insulation_mm(RefU64(1), &st) - 40.0).abs() < 1e-3);
        assert!((effective_insulation_mm(RefU64(2), &st) - 50.0).abs() < 1e-3);
        assert_eq!(st.resolve_ispe_mm(RefU64::from_two_nums(12345, 500), Some(130.0), Some(20.0)), None);
        assert_eq!(st.resolve_ispe_mm(RefU64::from_two_nums(12345, 500), Some(80.0), Some(75.0)), None);
        st.attrs.remove(&(RefU64::from_two_nums(12345, 600), "GTYP"));
        assert_eq!(st.resolve_ispe_mm(RefU64::from_two_nums(12345, 500), Some(80.0), Some(20.0)), None);
        st.attrs.insert((RefU64::from_two_nums(12345, 600), "GTYP"), "INSU".into());
        let entries = vec![
            item(1, "TUBE", [0.0, 0.0, 0.0], [100.0, 20.0, 20.0]),
            item(2, "TUBE", [200.0, 0.0, 0.0], [300.0, 20.0, 20.0]),
        ];
        let res = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["inst-032".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        assert_eq!(res.results[0].checked_items, 2);
        assert_eq!(res.results[0].violation_total, 1);
        assert_eq!(res.results[0].violations[0].source_refno, RefU64(902).to_pdms_str());
    }

    #[test]
    fn scope_naming_config_supports_cnpe_ams_naming_and_toml_override() {
        let mut st = stub();
        // 1) AMS 真实仪表管命名：/1PTU-INST23 + /Copy-of-1RX1-YK-TUBE 与 /仪控ISO测试 + /6ZBR-ITUB-NH 均命中；
        st.ancestors.insert((RefU64(901), "SITE"), (RefU64(701), "/1PTU-INST23".into()));
        st.ancestors.insert((RefU64(901), "ZONE"), (RefU64(702), "/Copy-of-1RX1-YK-TUBE".into()));
        st.ancestors.insert((RefU64(902), "SITE"), (RefU64(703), "/仪控ISO测试".into()));
        st.ancestors.insert((RefU64(902), "ZONE"), (RefU64(704), "/6ZBR-ITUB-NH".into()));
        st.ancestors.insert((RefU64(903), "SITE"), (RefU64(701), "/1PTU-INST23".into()));
        st.ancestors.insert((RefU64(903), "ZONE"), (RefU64(705), "/1RND-LX-PIPE".into()));
        assert!(super::super::is_instrument_tubing_bran(RefU64(901), &st));
        assert!(super::super::is_instrument_tubing_bran(RefU64(902), &st));
        assert!(!super::super::is_instrument_tubing_bran(RefU64(903), &st));

        // 2) AMS 仪控设备与转接盒：NPIC-EM9-EQUI 与 LBB转接盒 均纳入 inst-020，工艺 ZONE 下 EQUI 不纳入
        let def_cfg = super::super::ScopeNamingConfig::default();
        st.ancestors.insert((RefU64(11), "SITE"), (RefU64(701), "/1PTU-INST23".into()));
        st.ancestors.insert((RefU64(11), "ZONE"), (RefU64(711), "/Copy-(2)-of-NPIC-EM9-EQUI".into()));
        st.ancestors.insert((RefU64(12), "SITE"), (RefU64(701), "/1PTU-INST23".into()));
        st.ancestors.insert((RefU64(12), "ZONE"), (RefU64(712), "/Copy-of-NPIC-EM9-LBB转接盒".into()));
        st.ancestors.insert((RefU64(13), "SITE"), (RefU64(720), "/1RX03-EQUI".into()));
        st.ancestors.insert((RefU64(13), "ZONE"), (RefU64(721), "/Copy-of-1RCS-EQUI-1RX".into()));
        assert!(super::super::is_inst_or_small_box_item(RefU64(11), "EQUI", &st, &def_cfg));
        assert!(super::super::is_inst_or_small_box_item(RefU64(12), "EQUI", &st, &def_cfg));
        assert!(!super::super::is_inst_or_small_box_item(RefU64(13), "EQUI", &st, &def_cfg));

        // 3) rule_check.toml 的 [scope_naming] 自定义覆盖
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("rule_check.toml");
        std::fs::write(
            &cfg_path,
            r#"
[scope_naming]
instrument_site_keywords = ["CUSTOM-IC"]
instrument_tubing_zone_keywords = ["CUSTOM-TUB"]
"#,
        )
        .unwrap();
        let (loaded, warn) = super::super::load_scope_naming_config_from_path(&cfg_path, true);
        assert!(warn.is_none());
        st.ancestors.insert((RefU64(904), "SITE"), (RefU64(730), "/1-CUSTOM-IC".into()));
        st.ancestors.insert((RefU64(904), "ZONE"), (RefU64(731), "/Z-CUSTOM-TUB".into()));
        assert!(super::super::is_instrument_tubing_refno_with_config(RefU64(904), Some(RefU64(904)), &st, &loaded));
    }

    #[test]
    fn walkway_clearance_ignores_flush_floor_wall_and_rotated_width_uses_local_xlen_ylen() {
        let mut st = stub();
        st.ancestors.insert((RefU64(1), "SITE"), (RefU64(900), "/RC-LAYOUT-D-PATH".into()));
        st.attrs.insert((RefU64(1), "XLEN"), "800".into());
        st.attrs.insert((RefU64(1), "YLEN"), "3000".into());
        st.attrs.insert((RefU64(1), "ZLEN"), "2400".into());

        // 45-degree rotated narrow walkway: world AABB is 2475x2475, local XLEN=500 < 600
        st.ancestors.insert((RefU64(2), "SITE"), (RefU64(900), "/RC-LAYOUT-D-PATH".into()));
        st.attrs.insert((RefU64(2), "XLEN"), "500".into());
        st.attrs.insert((RefU64(2), "YLEN"), "3000".into());
        st.attrs.insert((RefU64(2), "ZLEN"), "2400".into());
        let entries = vec![
            item(1, "BOX", [605100.0, 40200.0, 0.0], [605900.0, 43200.0, 2400.0]),
            item(2, "BOX", [623762.0, 43762.0, 10.0], [626237.0, 46237.0, 2410.0]),
            // Flush floor (top Z=0) and flush wall (north face Y=40200) touching BOX 1
            item(10, "FLOOR", [600000.0, 40000.0, -200.0], [614000.0, 50000.0, 0.0]),
            item(11, "STWALL", [600000.0, 40000.0, 0.0], [610000.0, 40200.0, 3500.0]),
        ];
        let resp = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["layout-020".into(), "layout-027".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        let r20 = resp.results.iter().find(|r| r.id == "layout-020").unwrap();
        assert_eq!(r20.violation_total, 0, "flush floor/wall touch must not trigger layout-020: {:?}", r20.violations);
        let r27 = resp.results.iter().find(|r| r.id == "layout-027").unwrap();
        assert_eq!(r27.violation_total, 1, "rotated narrow BOX (XLEN=500) must trigger layout-027");
        assert_eq!(r27.violations[0].source_refno, RefU64(2).to_pdms_str());
    }

    #[test]
    fn h2o_is_ignored_by_hydrogen_rule_and_cl6000_allows_buttweld_tee() {
        let mut st = stub();
        // PIPE 1: H2O water line with SR elbow must NOT trigger layout-030
        st.brans.insert(RefU64(1), RefU64(10));
        st.attrs.insert((RefU64(1), "SPREF"), "/SPEC/ELBO-SR-90-100".into());
        st.attrs.insert((RefU64(10), "FUNC"), "H2O".into());
        st.attrs.insert((RefU64(10), ":MDSComment"), "ZD_FLUID=H2O".into());

        // PIPE 2: CL6000 via PIPE PSPE/FUNC ancestor, with standard butt-weld TEE (pass) & SOCKOLET (fail)
        st.brans.insert(RefU64(2), RefU64(20));
        st.brans.insert(RefU64(3), RefU64(20));
        st.ancestors.insert((RefU64(20), "PIPE"), (RefU64(200), "/RC-D-PIPE-CL6000".into()));
        st.attrs.insert((RefU64(200), "PSPE"), "/RC-CL6000-SPEC".into());
        st.attrs.insert((RefU64(200), "FUNC"), "CL6000".into());
        st.attrs.insert((RefU64(2), "SPREF"), "/RC-CL6000-SPEC/TEE-STD-100".into());
        st.attrs.insert((RefU64(2), "SPSP"), "RTEXT=CL6000;STD-TEE".into());
        st.attrs.insert((RefU64(3), "SPREF"), "/RC-CL6000-SPEC/SOCKOLET-SW-100".into());
        st.attrs.insert((RefU64(3), "SPSP"), "RTEXT=CL6000;SOCKOLET-SW".into());
        let entries = vec![
            item(1, "ELBO", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            item(2, "TEE", [1000.0, 0.0, 0.0], [1100.0, 100.0, 100.0]),
            item(3, "OLET", [2000.0, 0.0, 0.0], [2100.0, 100.0, 100.0]),
        ];
        let resp = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["layout-030".into(), "layout-033".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        let r30 = resp.results.iter().find(|r| r.id == "layout-030").unwrap();
        assert_eq!(r30.violation_total, 0, "H2O line must not trigger layout-030");
        let r33 = resp.results.iter().find(|r| r.id == "layout-033").unwrap();
        assert_eq!(r33.violation_total, 1, "only SOCKOLET fails layout-033, standard TEE passes: {:?}", r33.violations);
        assert_eq!(r33.violations[0].source_refno, RefU64(3).to_pdms_str());
    }

    #[test]
    fn walkway_clearance_ignores_negative_opening_volumes() {
        let mut st = stub();
        st.ancestors.insert((RefU64(1), "SITE"), (RefU64(100), "/PATH-SITE".into()));
        let entries = vec![
            item(1, "BOX", [0.0, 0.0, 0.0], [800.0, 2000.0, 2400.0]),
            item(2, "NBOX", [100.0, 200.0, 0.0], [700.0, 1200.0, 2200.0]),
            item(3, "HOLE", [100.0, 1300.0, 0.0], [700.0, 1800.0, 2200.0]),
        ];
        let resp = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["layout-020".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        let r20 = resp.results.iter().find(|r| r.id == "layout-020").unwrap();
        assert_eq!(
            r20.violation_total, 0,
            "doorway holes / negative openings must not flag walkway obstructions: {:?}",
            r20.violations
        );
    }

    #[test]
    fn elec_012_requires_negative_openings_and_detects_nbox_hole_clearance() {
        assert!(rule_needs_negative_openings(AttrRuleKind::VerticalLadderDiscClearance));
        assert!(!rule_needs_negative_openings(AttrRuleKind::WalkwayClearance));
        let mut st = stub();
        st.names.insert(RefU64(1), "/EL-RISER-R2".into());
        st.attrs.insert((RefU64(1), "P5"), "0,0,100".into());
        let entries = vec![
            item(1, "CTRAY", [-50.0, -50.0, 0.0], [50.0, 50.0, 200.0]),
            item(2, "NBOX", [50.0, -50.0, 0.0], [200.0, 50.0, 200.0]),
        ];
        let resp = evaluate_attrs(
            &RoomSemantics::default(),
            &entries,
            Some(&["elec-012".into()]),
            None,
            &st,
            &AttrRuleConfig::default(),
        );
        let r12 = resp.results.iter().find(|r| r.id == "elec-012").unwrap();
        assert_eq!(r12.violation_total, 1, "elec-012 must flag nearby NBOX hole: {:?}", r12.violations);
        assert!((r12.violations[0].measured_mm.unwrap() - 50.0).abs() < 0.1);
    }
}

fn rule_needs_negative_openings(kind: AttrRuleKind) -> bool {
    matches!(
        kind,
        AttrRuleKind::SupportEmbeddedPlateMargins
            | AttrRuleKind::EmptyVvOpeningHeightAboveFloor
            | AttrRuleKind::EmptyVvOpeningRequiresMesh
            | AttrRuleKind::VerticalLadderDiscClearance
    )
}
