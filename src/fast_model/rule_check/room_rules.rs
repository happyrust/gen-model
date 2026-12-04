//! 表驱动房间语义校验规则（S6 族，基于 [`super::room::RoomSemantics`]，GitHub #174）。
//!
//! 首批覆盖配电室/蓄电池室通道矩阵与出口数全族共 **18 条** 电气专业规则：
//!
//! - **面对面布置（3 条）**：`elec-b22`（#250 柜前 ≥2.3/有柱 2.1 m）、`elec-b23`（#251 柜后需检修 ≥1.2 m）、
//!   `elec-b24`（#252 柜后不需检修 ≥1.0/有柱 0.8 m）；
//! - **单排布置（3 条）**：`elec-b25`（#253 柜前 ≥1.8/有柱 1.6 m）、`elec-b26`（#254 柜后需检修 ≥1.2 m）、
//!   `elec-b27`（#255 柜后不需检修 ≥1.0/有柱 0.8 m）；
//! - **双排背对背布置（3 条）**：`elec-b28`（#256 柜前 ≥1.8/有柱 1.6 m）、`elec-b29`（#257 柜后需检修 ≥2.0 m）、
//!   `elec-b30`（#258 柜后不需检修 ≥1.0/有柱 0.8 m）；
//! - **多排同向布置（3 条）**：`elec-b31`（#259 屏间 ≥2.3/有柱 2.1 m）、`elec-b32`（#260 前排屏前 ≥1.8/有柱 1.6 m）、
//!   `elec-b33`（#261 后排屏后 ≥1.0/有柱 0.8 m）；
//! - **通用机柜通道（2 条）**：`elec-b34`（#262 侧方操作通道 ≥1.0/有柱 0.8 m）、
//!   `elec-028`（#271 中（低）压配电柜屏后检修维护空间 ≥1.0 m）；
//! - **蓄电池通道（2 条）**：`elec-022`（#265 单侧布置长边通道 ≥0.8 m、其余边距墙 ≥0.1 m）、
//!   `elec-023`（#266 双侧布置两排长边净空 ≥1.0 m）；
//! - **配电室出口数与门距（2 条）**：`elec-031`（#272 房长 >7 m 出口 ≥2 且门距 >6 m）、
//!   `elec-032`（#273 房长 >60 m 出口 ≥3 且门距 >6 m）。
//!
//! 入口：`GET /api/v1/rule-check/rooms/rules` 与 `GET /api/v1/rule-check/rooms/run`。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use aios_core::RefU64;
use aios_core::room::room::GLOBAL_AABB_TREE;
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::{Point, Vector};
use serde::{Deserialize, Serialize};

use super::room::{self, Item as RoomItem, RoomBlock, RoomSemantics};
use super::{
    MAX_VIOLATIONS_PER_RULE, UNIT, directed_clearance_along, equipment_unions_from,
    parse_cardinal_or_pdms_z_dir, parse_dir_vec3,
};
use crate::fast_model::spatial_query::ElementAttributes;
use crate::fast_model::spatial_state;

const WORLD_EXTENT: f32 = 1.0e9;
const MEASURE_EPS_MM: f64 = 1.0e-3;

const CABINET_NOUNS: &[&str] = &["EQUI", "EQUIP"];
const CABINET_SUFFIXES: &[&str] = &["RD", "DL", "TB"];
const CABINET_DIR_ATTR_KEYS: &[&str] = &["FRONT_DIR", "DIR", "ORI"];
const REAR_MAINT_ATTR_KEYS: &[&str] = &[
    "MAINT_REAR",
    ":MAINT_REAR",
    "REAR_MAINT",
    ":REAR_MAINT",
    "MAINTENANCE",
    ":MAINTENANCE",
];
const WALL_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL"];
const COLUMN_NOUNS: &[&str] = &["COLU", "SCTN", "GENSEC"];
const DOOR_CANDIDATE_NOUNS: &[&str] = &["DOOR", "FITT", "OPEN", "HOLE"];

pub const DEFAULT_ELECTRICAL_ROOM_KEYWORDS: &[&str] =
    &["电气设备间", "配电室", "配电间", "SWITCHGEAR", "ELEC"];
pub const DEFAULT_CABINET_NAME_SUFFIXES: &[&str] = &["RD", "DL", "TB"];
pub const DEFAULT_BATTERY_NAME_KEYWORDS: &[&str] = &["BT"];
pub const DEFAULT_TRANSFORMER_NAME_SUFFIXES: &[&str] = &["TR"];
/// 可选外部规则配置文件环境变量（缺省查 `DbOption.toml` 同目录的 `rule_check.toml`）。
pub const RULE_CHECK_CONFIG_ENV: &str = "RULE_CHECK_CONFIG";

// ---------------------------------------------------------------------------
// 外置配置
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomRuleConfig {
    /// 同排并柜间距上限（mm，与电气#B35 保持一致：≤200 mm 视为同排）。
    #[serde(default = "default_cabinet_row_gap_max_mm")]
    pub cabinet_row_gap_max_mm: f64,
    /// 同排机柜沿正面进深方向的中心偏差容差（mm）。
    #[serde(default = "default_cabinet_row_depth_tol_mm")]
    pub cabinet_row_depth_tol_mm: f64,
    /// 精确匹配的电气房间号清单（大小写不敏感，如 `["R512", "1N0304"]`）。
    #[serde(default)]
    pub electrical_room_numbers: Vec<String>,
    /// 电气设备间/配电室识别关键字（匹配 `room_num` 或房间元素 `NAME`，大小写不敏感）。
    #[serde(default = "default_electrical_room_keywords")]
    pub electrical_room_keywords: Vec<String>,
    /// 开关柜/机柜设备名称结尾后缀（大小写不敏感，缺省 `RD / DL / TB`）。
    #[serde(default = "default_cabinet_name_suffixes")]
    pub cabinet_name_suffixes: Vec<String>,
    /// 蓄电池设备名称包含关键字（大小写不敏感，缺省 `BT`）。
    #[serde(default = "default_battery_name_keywords")]
    pub battery_name_keywords: Vec<String>,
    /// 变压器设备名称结尾后缀（大小写不敏感，缺省 `TR`）。
    #[serde(default = "default_transformer_name_suffixes")]
    pub transformer_name_suffixes: Vec<String>,
    /// 配电室多出口间最小距离（mm，默认 6000 mm = 6 m）。
    #[serde(default = "default_exit_min_spacing_mm")]
    pub exit_min_spacing_mm: f64,
    /// 需 ≥2 个出口的配电室长度阈值（mm，默认 7000 mm = 7 m）。
    #[serde(default = "default_exit_2_room_len_mm")]
    pub exit_2_room_len_mm: f64,
    /// 需 ≥3 个出口的配电室长度阈值（mm，默认 60000 mm = 60 m）。
    #[serde(default = "default_exit_3_room_len_mm")]
    pub exit_3_room_len_mm: f64,
    /// 搜索房间周界门洞时的房间盒外扩余量（mm，覆盖墙内门洞）。
    #[serde(default = "default_door_search_margin_mm")]
    pub door_search_margin_mm: f32,
}

fn default_cabinet_row_gap_max_mm() -> f64 {
    200.0
}
fn default_cabinet_row_depth_tol_mm() -> f64 {
    400.0
}
fn default_electrical_room_keywords() -> Vec<String> {
    DEFAULT_ELECTRICAL_ROOM_KEYWORDS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}
fn default_cabinet_name_suffixes() -> Vec<String> {
    DEFAULT_CABINET_NAME_SUFFIXES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}
fn default_battery_name_keywords() -> Vec<String> {
    DEFAULT_BATTERY_NAME_KEYWORDS
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}
fn default_transformer_name_suffixes() -> Vec<String> {
    DEFAULT_TRANSFORMER_NAME_SUFFIXES
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}
fn default_exit_min_spacing_mm() -> f64 {
    6000.0
}
fn default_exit_2_room_len_mm() -> f64 {
    7000.0
}
fn default_exit_3_room_len_mm() -> f64 {
    60000.0
}
fn default_door_search_margin_mm() -> f32 {
    500.0
}

impl Default for RoomRuleConfig {
    fn default() -> Self {
        Self {
            cabinet_row_gap_max_mm: default_cabinet_row_gap_max_mm(),
            cabinet_row_depth_tol_mm: default_cabinet_row_depth_tol_mm(),
            electrical_room_numbers: Vec::new(),
            electrical_room_keywords: default_electrical_room_keywords(),
            cabinet_name_suffixes: default_cabinet_name_suffixes(),
            battery_name_keywords: default_battery_name_keywords(),
            transformer_name_suffixes: default_transformer_name_suffixes(),
            exit_min_spacing_mm: default_exit_min_spacing_mm(),
            exit_2_room_len_mm: default_exit_2_room_len_mm(),
            exit_3_room_len_mm: default_exit_3_room_len_mm(),
            door_search_margin_mm: default_door_search_margin_mm(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct RuleCheckConfigFile {
    #[serde(default)]
    rooms: Option<RoomRuleConfig>,
}

/// 从给定 TOML 路径读取 `RoomRuleConfig`：
/// - `require_exists = false` 且文件不存在 → 静默返回缺省值；
/// - 文件存在但解析失败（或显式指定路径却不存在）→ 返回缺省值与一条告警，不中断请求。
pub fn load_room_rule_config_from_path(
    path: &std::path::Path,
    require_exists: bool,
) -> (RoomRuleConfig, Option<String>) {
    if !path.is_file() {
        if require_exists {
            return (
                RoomRuleConfig::default(),
                Some(format!(
                    "规则配置文件 {} 不存在，已退回缺省房间识别配置",
                    path.display()
                )),
            );
        }
        return (RoomRuleConfig::default(), None);
    }
    let built = config::Config::builder()
        .add_source(config::File::from(path).format(config::FileFormat::Toml))
        .build()
        .and_then(|c| c.try_deserialize::<RuleCheckConfigFile>());
    match built {
        Ok(file) => (file.rooms.unwrap_or_default(), None),
        Err(err) => (
            RoomRuleConfig::default(),
            Some(format!(
                "规则配置文件 {} 解析失败，已退回缺省房间识别配置: {err}",
                path.display()
            )),
        ),
    }
}

fn load_effective_room_rule_config() -> (RoomRuleConfig, Option<String>) {
    let (path, explicit) = super::resolve_rule_check_config_path();
    load_room_rule_config_from_path(&path, explicit)
}

// ---------------------------------------------------------------------------
// 表驱动规则目录（18 条）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomRuleKind {
    FaceToFaceFrontAisle,
    FaceToFaceRearMaintAisle,
    FaceToFaceRearNoMaintAisle,
    SingleRowFrontAisle,
    SingleRowRearMaintAisle,
    SingleRowRearNoMaintAisle,
    BackToBackFrontAisle,
    BackToBackRearMaintAisle,
    BackToBackRearNoMaintAisle,
    MultiRowBetweenAisle,
    MultiRowFrontAisle,
    MultiRowRearAisle,
    CabinetSideAisle,
    SwitchgearRearMaintSpace,
    BatterySingleSideAisle,
    BatteryDoubleSideAisle,
    ElectricalRoomExitsOver7m,
    ElectricalRoomExitsOver60m,
    RoomEquipmentSequenceSeparation,
    SwitchgearRoomNoIrrelevantPipes,
    BatteryRoomNoIrrelevantItems,
}

#[derive(Debug, Clone, Copy)]
pub struct RoomRuleSpec {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub kind: RoomRuleKind,
}

pub static ROOM_RULES: &[RoomRuleSpec] = &[
    RoomRuleSpec {
        id: "elec-b22",
        issue: 250,
        discipline: "电气",
        title: "同房间机柜面对面布置：柜前操作通道",
        requirement: "≥2300 mm（有柱 ≥2100 mm）",
        kind: RoomRuleKind::FaceToFaceFrontAisle,
    },
    RoomRuleSpec {
        id: "elec-b23",
        issue: 251,
        discipline: "电气",
        title: "面对面布置：柜后需检修时柜后操作通道",
        requirement: "≥1200 mm",
        kind: RoomRuleKind::FaceToFaceRearMaintAisle,
    },
    RoomRuleSpec {
        id: "elec-b24",
        issue: 252,
        discipline: "电气",
        title: "面对面布置：柜后不需检修时柜后通道",
        requirement: "≥1000 mm（有柱 ≥800 mm）",
        kind: RoomRuleKind::FaceToFaceRearNoMaintAisle,
    },
    RoomRuleSpec {
        id: "elec-b25",
        issue: 253,
        discipline: "电气",
        title: "单排布置：柜前操作通道",
        requirement: "≥1800 mm（有柱 ≥1600 mm）",
        kind: RoomRuleKind::SingleRowFrontAisle,
    },
    RoomRuleSpec {
        id: "elec-b26",
        issue: 254,
        discipline: "电气",
        title: "单排布置：柜后需检修通道",
        requirement: "≥1200 mm",
        kind: RoomRuleKind::SingleRowRearMaintAisle,
    },
    RoomRuleSpec {
        id: "elec-b27",
        issue: 255,
        discipline: "电气",
        title: "单排布置：柜后不需检修通道",
        requirement: "≥1000 mm（有柱 ≥800 mm）",
        kind: RoomRuleKind::SingleRowRearNoMaintAisle,
    },
    RoomRuleSpec {
        id: "elec-b28",
        issue: 256,
        discipline: "电气",
        title: "双排背对背布置：柜前操作通道",
        requirement: "≥1800 mm（有柱 ≥1600 mm）",
        kind: RoomRuleKind::BackToBackFrontAisle,
    },
    RoomRuleSpec {
        id: "elec-b29",
        issue: 257,
        discipline: "电气",
        title: "双排背对背布置：柜后需检修通道",
        requirement: "≥2000 mm",
        kind: RoomRuleKind::BackToBackRearMaintAisle,
    },
    RoomRuleSpec {
        id: "elec-b30",
        issue: 258,
        discipline: "电气",
        title: "双排背对背布置：柜后不需检修通道",
        requirement: "≥1000 mm（有柱 ≥800 mm）",
        kind: RoomRuleKind::BackToBackRearNoMaintAisle,
    },
    RoomRuleSpec {
        id: "elec-b31",
        issue: 259,
        discipline: "电气",
        title: "多排同向布置：屏间操作通道",
        requirement: "≥2300 mm（有柱 ≥2100 mm）",
        kind: RoomRuleKind::MultiRowBetweenAisle,
    },
    RoomRuleSpec {
        id: "elec-b32",
        issue: 260,
        discipline: "电气",
        title: "多排同向布置：前排屏前操作通道",
        requirement: "≥1800 mm（有柱 ≥1600 mm）",
        kind: RoomRuleKind::MultiRowFrontAisle,
    },
    RoomRuleSpec {
        id: "elec-b33",
        issue: 261,
        discipline: "电气",
        title: "多排同向布置：后排屏后通道",
        requirement: "≥1000 mm（有柱 ≥800 mm）",
        kind: RoomRuleKind::MultiRowRearAisle,
    },
    RoomRuleSpec {
        id: "elec-b34",
        issue: 262,
        discipline: "电气",
        title: "机柜侧方操作通道（距墙）",
        requirement: "≥1000 mm（有柱 ≥800 mm）",
        kind: RoomRuleKind::CabinetSideAisle,
    },
    RoomRuleSpec {
        id: "elec-028",
        issue: 271,
        discipline: "电气",
        title: "中（低）压配电柜屏后检修、维护空间",
        requirement: "≥1000 mm（全部屏后校验）",
        kind: RoomRuleKind::SwitchgearRearMaintSpace,
    },
    RoomRuleSpec {
        id: "elec-022",
        issue: 265,
        discipline: "电气",
        title: "防酸式铅酸蓄电池单侧布置时通道宽度",
        requirement: "长边侧通道 ≥800 mm，其余边距墙 ≥100 mm",
        kind: RoomRuleKind::BatterySingleSideAisle,
    },
    RoomRuleSpec {
        id: "elec-023",
        issue: 266,
        discipline: "电气",
        title: "两侧均装设蓄电池时通道宽度",
        requirement: "两排蓄电池长边净空间 ≥1000 mm",
        kind: RoomRuleKind::BatteryDoubleSideAisle,
    },
    RoomRuleSpec {
        id: "elec-031",
        issue: 272,
        discipline: "电气",
        title: "配电室长度 >7 m 时出口数量与门距",
        requirement: "≥2 个出口且门洞间距 >6000 mm",
        kind: RoomRuleKind::ElectricalRoomExitsOver7m,
    },
    RoomRuleSpec {
        id: "elec-032",
        issue: 273,
        discipline: "电气",
        title: "配电室长度 >60 m 时出口数量与门距",
        requirement: "≥3 个出口且门洞各自间距 >6000 mm",
        kind: RoomRuleKind::ElectricalRoomExitsOver60m,
    },
    RoomRuleSpec {
        id: "elec-027",
        issue: 270,
        discipline: "电气",
        title: "不同序列的中/低压电气设备不应布置在同一房间",
        requirement: "同房间内电气设备不得存在互斥安全序列",
        kind: RoomRuleKind::RoomEquipmentSequenceSeparation,
    },
    RoomRuleSpec {
        id: "elec-033",
        issue: 274,
        discipline: "电气",
        title: "配电室内不应有与其无关的管道和线路通过",
        requirement: "零通过（非电非通风全报；HAVC 无 TR*/VES-HAVC 无 VAF 判无关）",
        kind: RoomRuleKind::SwitchgearRoomNoIrrelevantPipes,
    },
    RoomRuleSpec {
        id: "elec-034",
        issue: 275,
        discipline: "电气",
        title: "蓄电池室内不应有与蓄电池无关的设备和管道",
        requirement: "零通过（蓄电池室内无关设备与管道判定同 #33）",
        kind: RoomRuleKind::BatteryRoomNoIrrelevantItems,
    },
];

#[derive(Debug, Serialize)]
pub struct RoomRuleCatalogRow {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub unit: &'static str,
}

pub fn room_rules_catalog() -> Vec<RoomRuleCatalogRow> {
    ROOM_RULES
        .iter()
        .map(|r| RoomRuleCatalogRow {
            id: r.id,
            issue: r.issue,
            discipline: r.discipline,
            title: r.title,
            requirement: r.requirement,
            unit: UNIT,
        })
        .collect()
}

pub fn select_room_rules(ids: Option<&[String]>) -> (Vec<&'static RoomRuleSpec>, Vec<String>) {
    let Some(ids) = ids.filter(|ids| !ids.is_empty()) else {
        return (ROOM_RULES.iter().collect(), Vec::new());
    };
    let mut rules = Vec::new();
    let mut unknown = Vec::new();
    for id in ids {
        match ROOM_RULES.iter().find(|r| r.id == id) {
            Some(rule) => rules.push(rule),
            None => unknown.push(id.clone()),
        }
    }
    (rules, unknown)
}

// ---------------------------------------------------------------------------
// 响应 JSON
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct RoomViolationJson {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
    pub room_num: String,
    pub source_refnos: Vec<String>,
    pub target_refnos: Vec<String>,
    pub measured_mm: f64,
    pub threshold_mm: f64,
    pub margin_mm: f64,
    pub has_column: bool,
    pub highlight_refnos: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct RoomRuleResultJson {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub unit: &'static str,
    pub rooms_checked: usize,
    pub violation_total: usize,
    pub violations: Vec<RoomViolationJson>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EquipmentSuffixCountJson {
    pub suffix: String,
    pub count: usize,
}

/// 房间语义识别统计诊断（#413）：定位 0 检查究竟卡在房间包围盒、设备入房、柜子/蓄电池后缀还是房间关键字。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomDiagnosticsJson {
    pub rooms_total: usize,
    pub rooms_with_bounds: usize,
    pub rooms_with_items: usize,
    pub equipments_in_rooms: usize,
    pub multi_room_equipments: usize,
    pub cabinets_matched: usize,
    pub batteries_matched: usize,
    pub transformers_matched: usize,
    pub electrical_rooms_matched: usize,
    pub top_equipment_suffixes: Vec<EquipmentSuffixCountJson>,
}

#[derive(Debug, Serialize)]
pub struct RoomRuleCheckResponse {
    pub tree_state: String,
    pub room_count: usize,
    pub diagnostics: RoomDiagnosticsJson,
    pub rules_run: usize,
    pub results: Vec<RoomRuleResultJson>,
    pub elapsed_ms: u128,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// 机柜/蓄电池排布聚类与通道度量
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CabinetInfo {
    refno: RefU64,
    aabb: Aabb,
    front_xy: [f32; 2],
    needs_rear_maint: Option<bool>,
}

#[derive(Debug, Clone)]
struct CabinetRow {
    refnos: Vec<RefU64>,
    aabb: Aabb,
    front_xy: [f32; 2],
    needs_rear_maint: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoomCabinetLayout {
    SingleRow,
    FaceToFace,
    BackToBack,
    MultiRowSameDir,
}

#[derive(Debug, Clone)]
struct CorridorClearance {
    measured_mm: f64,
    has_column: bool,
    target_refno: Option<RefU64>,
}

fn is_cabinet_item(
    item: &RoomItem,
    attrs: &dyn ElementAttributes,
    config: &RoomRuleConfig,
) -> bool {
    if !CABINET_NOUNS.contains(&item.noun.as_str()) {
        return false;
    }
    attrs.name_of(item.refno).is_some_and(|n| {
        let upper = n.trim().to_ascii_uppercase();
        config
            .cabinet_name_suffixes
            .iter()
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .any(|s| upper.ends_with(&s))
    })
}

/// 对空间树条目按 `(refno, noun)` 确定性排序，消除 `GLOBAL_AABB_TREE` R* 树遍历与合并顺序漂移。
pub(super) fn sort_room_items(items: &mut [RoomItem]) {
    items.sort_by(|a, b| a.refno.0.cmp(&b.refno.0).then_with(|| a.noun.cmp(&b.noun)));
}

pub(super) fn is_sorted_room_items(items: &[RoomItem]) -> bool {
    items
        .windows(2)
        .all(|w| (w[0].refno.0, w[0].noun.as_str()) <= (w[1].refno.0, w[1].noun.as_str()))
}

/// 柜子、蓄电池等设备在空间树上没有自己的条目，几何挂在名下基本体上：按最近的 EQUI 祖先合并成设备
/// 条目补进来，[`is_cabinet_item`] / [`is_battery_item`] 才认得出（与表驱动规则的设备盒同口径）。
pub(super) fn append_equipment_items(entries: &mut Vec<RoomItem>, attrs: &dyn ElementAttributes) {
    let unions = equipment_unions_from(
        entries.iter().map(|e| (e.refno, e.noun.as_str(), e.aabb)),
        attrs,
    );
    let present: HashSet<RefU64> = entries
        .iter()
        .filter(|e| CABINET_NOUNS.contains(&e.noun.as_str()))
        .map(|e| e.refno)
        .collect();
    let mut merged: Vec<RoomItem> = unions
        .into_iter()
        .filter(|(refno, _)| !present.contains(refno))
        .map(|(refno, aabb)| RoomItem {
            refno,
            noun: "EQUI".to_string(),
            aabb,
        })
        .collect();
    merged.sort_by_key(|item| item.refno.0);
    entries.extend(merged);
}

fn is_battery_item(
    item: &RoomItem,
    attrs: &dyn ElementAttributes,
    config: &RoomRuleConfig,
) -> bool {
    if !CABINET_NOUNS.contains(&item.noun.as_str()) {
        return false;
    }
    attrs.name_of(item.refno).is_some_and(|n| {
        let upper = n.to_ascii_uppercase();
        config
            .battery_name_keywords
            .iter()
            .map(|k| k.trim().to_ascii_uppercase())
            .filter(|k| !k.is_empty())
            .any(|k| upper.contains(&k))
    })
}

fn is_transformer_item(
    item: &RoomItem,
    attrs: &dyn ElementAttributes,
    config: &RoomRuleConfig,
) -> bool {
    if !CABINET_NOUNS.contains(&item.noun.as_str()) {
        return false;
    }
    attrs.name_of(item.refno).is_some_and(|n| {
        let upper = n.trim().to_ascii_uppercase();
        config
            .transformer_name_suffixes
            .iter()
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty())
            .any(|s| upper.ends_with(&s))
    })
}

fn extract_equipment_suffix(name: &str) -> Option<String> {
    let trimmed = name.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let tail = trimmed
        .rsplit(['-', '_', '/'])
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(|c: char| c.is_ascii_digit());
    let alpha: String = tail
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (!alpha.is_empty()).then(|| alpha.to_ascii_uppercase())
}

fn is_door_item(item: &RoomItem, attrs: &dyn ElementAttributes) -> bool {
    if item.noun == "DOOR" {
        return true;
    }
    if !DOOR_CANDIDATE_NOUNS.contains(&item.noun.as_str()) {
        return false;
    }
    let matches_door = |raw: &str| {
        let upper = raw.to_ascii_uppercase();
        upper.contains("DOOR") || raw.contains('门')
    };
    if attrs.name_of(item.refno).is_some_and(|n| matches_door(&n)) {
        return true;
    }
    for key in ["SPREF", "STEXT", "DESC"] {
        if attrs
            .attr_string_of(item.refno, key)
            .is_some_and(|v| matches_door(&v))
        {
            return true;
        }
    }
    false
}

fn resolve_front_xy(aabb: &Aabb, refno: RefU64, attrs: &dyn ElementAttributes) -> [f32; 2] {
    for &key in CABINET_DIR_ATTR_KEYS {
        if let Some(raw) = attrs.attr_string_of(refno, key)
            && let Some(v) = if key.eq_ignore_ascii_case("ORI") {
                parse_cardinal_or_pdms_z_dir(&raw)
            } else {
                parse_dir_vec3(&raw)
            }
        {
            let h = v[0].hypot(v[1]);
            if h > 1.0e-4 {
                return [v[0] / h, v[1] / h];
            }
        }
    }
    let ext = aabb.extents();
    if ext.x >= ext.y {
        [0.0, -1.0]
    } else {
        [-1.0, 0.0]
    }
}

fn parse_rear_maint(refno: RefU64, attrs: &dyn ElementAttributes) -> Option<bool> {
    for &key in REAR_MAINT_ATTR_KEYS {
        if let Some(raw) = attrs.attr_string_of(refno, key) {
            let trimmed = raw.trim();
            let upper = trimmed.to_ascii_uppercase();
            if matches!(
                upper.as_str(),
                "TRUE" | "1" | "Y" | "YES" | "REAR" | "NEED" | "REQUIRED"
            ) || trimmed.contains("需检修")
            {
                return Some(true);
            }
            if matches!(upper.as_str(), "FALSE" | "0" | "N" | "NO" | "NONE")
                || trimmed.contains("不需")
                || trimmed.contains("无需")
            {
                return Some(false);
            }
        }
    }
    None
}

fn xy_gap(a: &Aabb, b: &Aabb) -> f64 {
    let dx = (a.mins.x - b.maxs.x).max(b.mins.x - a.maxs.x).max(0.0) as f64;
    let dy = (a.mins.y - b.maxs.y).max(b.mins.y - a.maxs.y).max(0.0) as f64;
    dx.hypot(dy)
}

fn dot2(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}

fn center_xy(aabb: &Aabb) -> [f32; 2] {
    let c = aabb.center();
    [c.x, c.y]
}

fn expand_aabb(aabb: &Aabb, margin: f32) -> Aabb {
    Aabb::new(
        aabb.mins - Vector::repeat(margin),
        aabb.maxs + Vector::repeat(margin),
    )
}

/// 将房间内机柜/蓄电池按朝向一致 + 进深对齐 + 间距 `≤ cabinet_row_gap_max_mm` 聚合成排。
fn cluster_into_rows(items: &[CabinetInfo], config: &RoomRuleConfig) -> Vec<CabinetRow> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    let mut visited = vec![false; n];
    let mut rows = Vec::new();
    for start in 0..n {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        let mut queue = vec![start];
        let mut members = vec![start];
        while let Some(u) = queue.pop() {
            for v in 0..n {
                if visited[v] {
                    continue;
                }
                if dot2(items[u].front_xy, items[v].front_xy) <= 0.9 {
                    continue;
                }
                let cu = center_xy(&items[u].aabb);
                let cv = center_xy(&items[v].aabb);
                let depth_diff = ((cv[0] - cu[0]) * items[u].front_xy[0]
                    + (cv[1] - cu[1]) * items[u].front_xy[1])
                    .abs() as f64;
                if depth_diff <= config.cabinet_row_depth_tol_mm
                    && xy_gap(&items[u].aabb, &items[v].aabb) <= config.cabinet_row_gap_max_mm
                {
                    visited[v] = true;
                    queue.push(v);
                    members.push(v);
                }
            }
        }
        let mut merged = items[members[0]].aabb;
        let mut refnos = Vec::with_capacity(members.len());
        let mut maint: Option<bool> = None;
        for &m in &members {
            merged.merge(&items[m].aabb);
            refnos.push(items[m].refno);
            match (maint, items[m].needs_rear_maint) {
                (_, Some(true)) => maint = Some(true),
                (None, Some(false)) => maint = Some(false),
                _ => {}
            }
        }
        refnos.sort();
        rows.push(CabinetRow {
            refnos,
            aabb: merged,
            front_xy: items[members[0]].front_xy,
            needs_rear_maint: maint,
        });
    }
    rows
}

/// 将互相平行的排归为一组（支持房间内存在同一主轴的 1/2/多排），并按法向坐标升序排列。
fn group_parallel_rows(rows: &[CabinetRow]) -> Vec<Vec<CabinetRow>> {
    let n = rows.len();
    let mut used = vec![false; n];
    let mut groups = Vec::new();
    for i in 0..n {
        if used[i] {
            continue;
        }
        used[i] = true;
        let axis = rows[i].front_xy;
        let mut group = vec![rows[i].clone()];
        for j in (i + 1)..n {
            if !used[j] && dot2(axis, rows[j].front_xy).abs() > 0.9 {
                used[j] = true;
                group.push(rows[j].clone());
            }
        }
        group.sort_by(|a, b| {
            let pa = dot2(center_xy(&a.aabb), axis);
            let pb = dot2(center_xy(&b.aabb), axis);
            pa.total_cmp(&pb)
        });
        groups.push(group);
    }
    groups
}

/// 识别平行排组的布置拓扑：单排 / 面对面 / 双排背对背 / 多排同向。
fn classify_row_group(group: &[CabinetRow]) -> Option<RoomCabinetLayout> {
    match group.len() {
        0 => None,
        1 => Some(RoomCabinetLayout::SingleRow),
        2 => {
            let axis = group[0].front_xy;
            let same_dir = dot2(group[0].front_xy, group[1].front_xy) > 0.9;
            if same_dir {
                Some(RoomCabinetLayout::MultiRowSameDir)
            } else {
                // group 已按沿 axis 升序排列：group[0] 的 front 即 +axis，故 group[0] 面向 group[1] → 面对面；
                // 若 group[0] 朝 -axis、group[1] 朝 +axis → 背对背。
                // 注意 axis = group[0].front_xy，所以按 +axis 排序后：
                // center(group[1]) - center(group[0]) 与 group[0].front_xy 同向 → group[0] 面向 group[1]！
                let c0 = center_xy(&group[0].aabb);
                let c1 = center_xy(&group[1].aabb);
                let toward_1 = (c1[0] - c0[0]) * axis[0] + (c1[1] - c0[1]) * axis[1];
                if toward_1 > 0.0 {
                    Some(RoomCabinetLayout::FaceToFace)
                } else {
                    Some(RoomCabinetLayout::BackToBack)
                }
            }
        }
        _ => {
            let first = group[0].front_xy;
            if group.iter().all(|r| dot2(first, r.front_xy) > 0.9) {
                Some(RoomCabinetLayout::MultiRowSameDir)
            } else {
                // 混合多排时按同向主干处理相邻同向对，不漏检
                Some(RoomCabinetLayout::MultiRowSameDir)
            }
        }
    }
}

/// 沿方向 `dir_xy` 求 `source` 前表面到 `room_aabb` 内边界的净距（房间无独立墙盒时的兜底边界）。
fn room_boundary_clearance(source: &Aabb, room_aabb: &Aabb, dir_xy: [f32; 2]) -> f64 {
    let support = |b: &Aabb, d: [f32; 2]| -> f32 {
        let sx = if d[0] >= 0.0 { b.maxs.x } else { b.mins.x };
        let sy = if d[1] >= 0.0 { b.maxs.y } else { b.mins.y };
        sx * d[0] + sy * d[1]
    };
    let s_fwd = support(source, dir_xy);
    let r_fwd = support(room_aabb, dir_xy);
    ((r_fwd - s_fwd) as f64).max(0.0)
}

/// 沿指定水平方向 `dir_xy` 计算一排机柜到墙体/房间边界的通道净距，并检测走廊内是否存在柱子缩窄通道。
fn corridor_clearance_to_boundary(
    row: &Aabb,
    dir_xy: [f32; 2],
    room_aabb: &Aabb,
    walls: &[&RoomItem],
    columns: &[&RoomItem],
) -> CorridorClearance {
    let dir3 = [dir_xy[0], dir_xy[1], 0.0];
    let mut best_wall: Option<(f64, RefU64)> = None;
    for wall in walls {
        if let Some(d) = directed_clearance_along(row, &wall.aabb, dir3) {
            let d = d as f64;
            if best_wall.is_none_or(|(cur, cur_ref)| {
                d.total_cmp(&cur)
                    .then_with(|| wall.refno.0.cmp(&cur_ref.0))
                    .is_lt()
            }) {
                best_wall = Some((d, wall.refno));
            }
        }
    }
    let (wall_dist, wall_ref) = match best_wall {
        Some((d, r)) => (d, Some(r)),
        None => (room_boundary_clearance(row, room_aabb, dir_xy), None),
    };

    let mut best_col: Option<(f64, RefU64)> = None;
    for col in columns {
        if let Some(d) = directed_clearance_along(row, &col.aabb, dir3) {
            let d = d as f64;
            if d + MEASURE_EPS_MM < wall_dist
                && best_col.is_none_or(|(cur, cur_ref)| {
                    d.total_cmp(&cur)
                        .then_with(|| col.refno.0.cmp(&cur_ref.0))
                        .is_lt()
                })
            {
                best_col = Some((d, col.refno));
            }
        }
    }
    match best_col {
        Some((d, r)) => CorridorClearance {
            measured_mm: d,
            has_column: true,
            target_refno: Some(r),
        },
        None => CorridorClearance {
            measured_mm: wall_dist,
            has_column: false,
            target_refno: wall_ref,
        },
    }
}

/// 计算两排机柜之间的通道净距（考虑夹在两排之间的柱子：取绕柱后剩余最大通行宽 `max(d_a, d_b)`）。
fn corridor_clearance_between_rows(
    row_a: &Aabb,
    row_b: &Aabb,
    dir_a_to_b: [f32; 2],
    columns: &[&RoomItem],
) -> CorridorClearance {
    let dir3 = [dir_a_to_b[0], dir_a_to_b[1], 0.0];
    let rev3 = [-dir_a_to_b[0], -dir_a_to_b[1], 0.0];
    let raw_gap = directed_clearance_along(row_a, row_b, dir3)
        .map(f64::from)
        .unwrap_or_else(|| xy_gap(row_a, row_b));

    let mut narrowed: Option<(f64, RefU64)> = None;
    for col in columns {
        let Some(da) = directed_clearance_along(row_a, &col.aabb, dir3) else {
            continue;
        };
        let Some(db) = directed_clearance_along(row_b, &col.aabb, rev3) else {
            continue;
        };
        let da = da as f64;
        let db = db as f64;
        if da + MEASURE_EPS_MM < raw_gap && db + MEASURE_EPS_MM < raw_gap {
            let clear_past_col = da.max(db);
            if clear_past_col + MEASURE_EPS_MM < raw_gap
                && narrowed.is_none_or(|(cur, cur_ref)| {
                    clear_past_col
                        .total_cmp(&cur)
                        .then_with(|| col.refno.0.cmp(&cur_ref.0))
                        .is_lt()
                })
            {
                narrowed = Some((clear_past_col, col.refno));
            }
        }
    }
    match narrowed {
        Some((d, r)) => CorridorClearance {
            measured_mm: d,
            has_column: true,
            target_refno: Some(r),
        },
        None => CorridorClearance {
            measured_mm: raw_gap,
            has_column: false,
            target_refno: None,
        },
    }
}

fn refnos_to_strings(refnos: &[RefU64]) -> Vec<String> {
    refnos.iter().map(|r| r.to_pdms_str()).collect()
}

fn push_violation_if_below(
    out: &mut Vec<RoomViolationJson>,
    room_num: &str,
    source_refnos: &[RefU64],
    extra_target_refnos: &[RefU64],
    clearance: &CorridorClearance,
    std_threshold_mm: f64,
    col_threshold_mm: f64,
    label: &str,
) {
    let threshold = if clearance.has_column {
        col_threshold_mm
    } else {
        std_threshold_mm
    };
    if clearance.measured_mm + MEASURE_EPS_MM >= threshold {
        return;
    }
    let src = refnos_to_strings(source_refnos);
    let mut tgt = refnos_to_strings(extra_target_refnos);
    if let Some(tr) = clearance.target_refno {
        let s = tr.to_pdms_str();
        if !tgt.contains(&s) {
            tgt.push(s);
        }
    }
    let mut highlight = src.clone();
    for t in &tgt {
        if !highlight.contains(t) {
            highlight.push(t.clone());
        }
    }
    let col_note = if clearance.has_column {
        "（含柱口径）"
    } else {
        ""
    };
    out.push(RoomViolationJson {
        fingerprint: String::new(),
        room_num: room_num.to_string(),
        source_refnos: src,
        target_refnos: tgt,
        measured_mm: clearance.measured_mm,
        threshold_mm: threshold,
        margin_mm: clearance.measured_mm - threshold,
        has_column: clearance.has_column,
        highlight_refnos: highlight,
        detail: format!(
            "房间 {} {}实测 {:.1} mm < 规范 {:.0} mm{}（差 {:.1} mm）",
            room_num,
            label,
            clearance.measured_mm,
            threshold,
            col_note,
            threshold - clearance.measured_mm
        ),
    });
}

fn is_electrical_room(
    block: &RoomBlock,
    attrs: &dyn ElementAttributes,
    config: &RoomRuleConfig,
) -> bool {
    let room_name = attrs.name_of(block.room.refno()).unwrap_or_default();
    let num_trimmed = block.room_num.trim().trim_start_matches('/');
    let name_trimmed = room_name.trim().trim_start_matches('/');
    if config.electrical_room_numbers.iter().any(|target| {
        let t = target.trim().trim_start_matches('/');
        !t.is_empty()
            && (num_trimmed.eq_ignore_ascii_case(t) || name_trimmed.eq_ignore_ascii_case(t))
    }) {
        return true;
    }
    let combined_upper = format!("{} {}", block.room_num, room_name).to_ascii_uppercase();
    let combined_raw = format!("{} {}", block.room_num, room_name);
    config
        .electrical_room_keywords
        .iter()
        .filter(|k| !k.trim().is_empty())
        .any(|k| {
            let kt = k.trim();
            combined_raw.contains(kt) || combined_upper.contains(&kt.to_ascii_uppercase())
        })
}

/// 检查 `doors` 中是否存在至少 `required` 个门洞，彼此两两距离均严格大于 `min_spacing_mm`。
fn has_well_spaced_exits(doors: &[&RoomItem], required: usize, min_spacing_mm: f64) -> (bool, f64) {
    if doors.len() < required {
        return (false, 0.0);
    }
    let centers: Vec<[f64; 2]> = doors
        .iter()
        .map(|d| {
            let c = d.aabb.center();
            [c.x as f64, c.y as f64]
        })
        .collect();
    let dist = |i: usize, j: usize| -> f64 {
        (centers[i][0] - centers[j][0]).hypot(centers[i][1] - centers[j][1])
    };
    match required {
        2 => {
            let mut best = 0.0f64;
            for i in 0..centers.len() {
                for j in (i + 1)..centers.len() {
                    best = best.max(dist(i, j));
                }
            }
            (best > min_spacing_mm + MEASURE_EPS_MM, best)
        }
        3 => {
            let mut best_min_edge = 0.0f64;
            for i in 0..centers.len() {
                for j in (i + 1)..centers.len() {
                    for k in (j + 1)..centers.len() {
                        let min_e = dist(i, j).min(dist(i, k)).min(dist(j, k));
                        best_min_edge = best_min_edge.max(min_e);
                    }
                }
            }
            (
                best_min_edge > min_spacing_mm + MEASURE_EPS_MM,
                best_min_edge,
            )
        }
        _ => (true, min_spacing_mm),
    }
}

/// 针对房间语义快照执行指定（或全部 18 条）房间规则（纯内存，单测与生产共用）。
pub fn evaluate_rooms(
    semantics: &RoomSemantics,
    entries: &[RoomItem],
    ids: Option<&[String]>,
    attrs: &dyn ElementAttributes,
    config: &RoomRuleConfig,
) -> RoomRuleCheckResponse {
    let t0 = Instant::now();
    let sorted_buf: Option<Vec<RoomItem>> = if is_sorted_room_items(entries) {
        None
    } else {
        let mut sorted = entries.to_vec();
        sort_room_items(&mut sorted);
        Some(sorted)
    };
    let entries: &[RoomItem] = sorted_buf.as_deref().unwrap_or(entries);
    let (rules, unknown) = select_room_rules(ids);
    let mut warnings = semantics.warnings.clone();
    for id in unknown {
        warnings.push(format!("未知房间规则 id: {id}"));
    }

    // 预构建每间房的分类快照，避免 18 条规则重复扫树。
    struct RoomScene<'a> {
        block: &'a RoomBlock,
        room_aabb: Aabb,
        walls: Vec<&'a RoomItem>,
        columns: Vec<&'a RoomItem>,
        doors: Vec<&'a RoomItem>,
        room_items: Vec<&'a RoomItem>,
        cabinet_groups: Vec<(RoomCabinetLayout, Vec<CabinetRow>)>,
        all_cabinet_rows: Vec<CabinetRow>,
        battery_rows: Vec<CabinetRow>,
    }

    let mut scenes: Vec<RoomScene<'_>> = Vec::new();
    let mut equi_room_counts: std::collections::HashMap<RefU64, usize> =
        std::collections::HashMap::new();
    let mut equi_items: std::collections::HashMap<RefU64, &RoomItem> =
        std::collections::HashMap::new();
    for block in &semantics.blocks {
        let Some(room_aabb) = block.aabb else {
            continue;
        };
        let door_probe = expand_aabb(&room_aabb, config.door_search_margin_mm);
        let mut walls = Vec::new();
        let mut columns = Vec::new();
        let mut doors = Vec::new();
        let mut room_items = Vec::new();
        let mut seen_doors: HashSet<RefU64> = HashSet::new();
        let mut cabinets = Vec::new();
        let mut batteries = Vec::new();

        for item in entries {
            if item.aabb.intersects(&door_probe)
                && is_door_item(item, attrs)
                && seen_doors.insert(item.refno)
            {
                doors.push(item);
            }
            if !item.aabb.intersects(&room_aabb) {
                continue;
            }
            room_items.push(item);
            if CABINET_NOUNS.contains(&item.noun.as_str()) {
                *equi_room_counts.entry(item.refno).or_default() += 1;
                equi_items.entry(item.refno).or_insert(item);
            }
            if WALL_NOUNS.contains(&item.noun.as_str()) {
                walls.push(item);
            } else if COLUMN_NOUNS.contains(&item.noun.as_str()) {
                columns.push(item);
            }
            if is_cabinet_item(item, attrs, config) {
                cabinets.push(CabinetInfo {
                    refno: item.refno,
                    aabb: item.aabb,
                    front_xy: resolve_front_xy(&item.aabb, item.refno, attrs),
                    needs_rear_maint: parse_rear_maint(item.refno, attrs),
                });
            }
            if is_battery_item(item, attrs, config) {
                let ext = item.aabb.extents();
                let front_xy = if ext.x >= ext.y {
                    [0.0, 1.0]
                } else {
                    [1.0, 0.0]
                };
                batteries.push(CabinetInfo {
                    refno: item.refno,
                    aabb: item.aabb,
                    front_xy,
                    needs_rear_maint: None,
                });
            }
        }

        let all_cabinet_rows = cluster_into_rows(&cabinets, config);
        let cabinet_groups = group_parallel_rows(&all_cabinet_rows)
            .into_iter()
            .filter_map(|g| classify_row_group(&g).map(|layout| (layout, g)))
            .collect();
        let battery_rows = cluster_into_rows(&batteries, config);

        scenes.push(RoomScene {
            block,
            room_aabb,
            walls,
            columns,
            doors,
            room_items,
            cabinet_groups,
            all_cabinet_rows,
            battery_rows,
        });
    }

    let mut suffix_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut cabinets_matched = 0usize;
    let mut batteries_matched = 0usize;
    let mut transformers_matched = 0usize;
    for (&refno, &item) in &equi_items {
        if is_cabinet_item(item, attrs, config) {
            cabinets_matched += 1;
        }
        if is_battery_item(item, attrs, config) {
            batteries_matched += 1;
        }
        if is_transformer_item(item, attrs, config) {
            transformers_matched += 1;
        }
        if let Some(name) = attrs.name_of(refno)
            && let Some(suffix) = extract_equipment_suffix(&name)
        {
            *suffix_counts.entry(suffix).or_default() += 1;
        }
    }
    let mut top_suffixes: Vec<EquipmentSuffixCountJson> = suffix_counts
        .into_iter()
        .map(|(suffix, count)| EquipmentSuffixCountJson { suffix, count })
        .collect();
    top_suffixes.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.suffix.cmp(&b.suffix)));
    top_suffixes.truncate(10);

    let electrical_rooms_matched = scenes
        .iter()
        .filter(|s| is_electrical_room(s.block, attrs, config))
        .count();
    let diagnostics = RoomDiagnosticsJson {
        rooms_total: semantics.blocks.len(),
        rooms_with_bounds: scenes.len(),
        rooms_with_items: scenes.iter().filter(|s| !s.room_items.is_empty()).count(),
        equipments_in_rooms: equi_room_counts.len(),
        multi_room_equipments: equi_room_counts.values().filter(|&&c| c > 1).count(),
        cabinets_matched,
        batteries_matched,
        transformers_matched,
        electrical_rooms_matched,
        top_equipment_suffixes: top_suffixes,
    };
    if diagnostics.rooms_total > 0 {
        if diagnostics.rooms_with_bounds == 0 {
            warnings.push(format!(
                "房间识别诊断：共 {} 个房间均无包围盒，无法执行房间规则",
                diagnostics.rooms_total
            ));
        } else {
            if diagnostics.cabinets_matched == 0 {
                let sample: Vec<String> = diagnostics
                    .top_equipment_suffixes
                    .iter()
                    .take(5)
                    .map(|s| format!("{}({})", s.suffix, s.count))
                    .collect();
                warnings.push(format!(
                    "房间识别诊断：房内共 {} 台设备，按柜子后缀 {:?} 命中 0 台{}",
                    diagnostics.equipments_in_rooms,
                    config.cabinet_name_suffixes,
                    if sample.is_empty() {
                        String::new()
                    } else {
                        format!("；常见后缀：{}", sample.join("、"))
                    }
                ));
            }
            if diagnostics.electrical_rooms_matched == 0 {
                warnings.push(format!(
                    "房间识别诊断：有包围盒房间 {} 间，按电气房间号/关键字命中 0 间（可在 rule_check.toml 的 [rooms] 配置）",
                    diagnostics.rooms_with_bounds
                ));
            }
        }
    }

    let mut results = Vec::with_capacity(rules.len());
    for rule in rules {
        let mut rooms_checked = 0usize;
        let mut violations = Vec::new();

        for scene in &scenes {
            let room_num = scene.block.room_num.as_str();
            match rule.kind {
                RoomRuleKind::FaceToFaceFrontAisle => {
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::FaceToFace || group.len() < 2 {
                            continue;
                        }
                        checked_here = true;
                        let dir = group[0].front_xy;
                        let clr = corridor_clearance_between_rows(
                            &group[0].aabb,
                            &group[1].aabb,
                            dir,
                            &scene.columns,
                        );
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &group[0].refnos,
                            &group[1].refnos,
                            &clr,
                            2300.0,
                            2100.0,
                            "面对面柜前操作通道",
                        );
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::FaceToFaceRearMaintAisle
                | RoomRuleKind::FaceToFaceRearNoMaintAisle => {
                    let want_maint = rule.kind == RoomRuleKind::FaceToFaceRearMaintAisle;
                    let (std_t, col_t, label) = if want_maint {
                        (1200.0, 1200.0, "面对面柜后需检修通道")
                    } else {
                        (1000.0, 800.0, "面对面柜后不需检修通道")
                    };
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::FaceToFace {
                            continue;
                        }
                        for row in group {
                            let is_maint = row.needs_rear_maint == Some(true);
                            if is_maint != want_maint {
                                continue;
                            }
                            checked_here = true;
                            let back = [-row.front_xy[0], -row.front_xy[1]];
                            let clr = corridor_clearance_to_boundary(
                                &row.aabb,
                                back,
                                &scene.room_aabb,
                                &scene.walls,
                                &scene.columns,
                            );
                            push_violation_if_below(
                                &mut violations,
                                room_num,
                                &row.refnos,
                                &[],
                                &clr,
                                std_t,
                                col_t,
                                label,
                            );
                        }
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::SingleRowFrontAisle => {
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::SingleRow {
                            continue;
                        }
                        let row = &group[0];
                        checked_here = true;
                        let clr = corridor_clearance_to_boundary(
                            &row.aabb,
                            row.front_xy,
                            &scene.room_aabb,
                            &scene.walls,
                            &scene.columns,
                        );
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &row.refnos,
                            &[],
                            &clr,
                            1800.0,
                            1600.0,
                            "单排柜前操作通道",
                        );
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::SingleRowRearMaintAisle | RoomRuleKind::SingleRowRearNoMaintAisle => {
                    let want_maint = rule.kind == RoomRuleKind::SingleRowRearMaintAisle;
                    let (std_t, col_t, label) = if want_maint {
                        (1200.0, 1200.0, "单排柜后需检修通道")
                    } else {
                        (1000.0, 800.0, "单排柜后不需检修通道")
                    };
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::SingleRow {
                            continue;
                        }
                        let row = &group[0];
                        let is_maint = row.needs_rear_maint == Some(true);
                        if is_maint != want_maint {
                            continue;
                        }
                        checked_here = true;
                        let back = [-row.front_xy[0], -row.front_xy[1]];
                        let clr = corridor_clearance_to_boundary(
                            &row.aabb,
                            back,
                            &scene.room_aabb,
                            &scene.walls,
                            &scene.columns,
                        );
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &row.refnos,
                            &[],
                            &clr,
                            std_t,
                            col_t,
                            label,
                        );
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::BackToBackFrontAisle => {
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::BackToBack {
                            continue;
                        }
                        checked_here = true;
                        for row in group {
                            let clr = corridor_clearance_to_boundary(
                                &row.aabb,
                                row.front_xy,
                                &scene.room_aabb,
                                &scene.walls,
                                &scene.columns,
                            );
                            push_violation_if_below(
                                &mut violations,
                                room_num,
                                &row.refnos,
                                &[],
                                &clr,
                                1800.0,
                                1600.0,
                                "双排背对背柜前操作通道",
                            );
                        }
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::BackToBackRearMaintAisle
                | RoomRuleKind::BackToBackRearNoMaintAisle => {
                    let want_maint = rule.kind == RoomRuleKind::BackToBackRearMaintAisle;
                    let (std_t, col_t, label) = if want_maint {
                        (2000.0, 2000.0, "双排背对背柜后需检修通道")
                    } else {
                        (1000.0, 800.0, "双排背对背柜后不需检修通道")
                    };
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::BackToBack || group.len() < 2 {
                            continue;
                        }
                        let is_maint = group[0].needs_rear_maint == Some(true)
                            || group[1].needs_rear_maint == Some(true);
                        if is_maint != want_maint {
                            continue;
                        }
                        checked_here = true;
                        // group[0] 背朝向 group[1]，即 -group[0].front_xy
                        let dir = [-group[0].front_xy[0], -group[0].front_xy[1]];
                        let clr = corridor_clearance_between_rows(
                            &group[0].aabb,
                            &group[1].aabb,
                            dir,
                            &scene.columns,
                        );
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &group[0].refnos,
                            &group[1].refnos,
                            &clr,
                            std_t,
                            col_t,
                            label,
                        );
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::MultiRowBetweenAisle => {
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::MultiRowSameDir || group.len() < 2 {
                            continue;
                        }
                        checked_here = true;
                        for pair in group.windows(2) {
                            let dir = pair[0].front_xy;
                            let clr = corridor_clearance_between_rows(
                                &pair[0].aabb,
                                &pair[1].aabb,
                                dir,
                                &scene.columns,
                            );
                            push_violation_if_below(
                                &mut violations,
                                room_num,
                                &pair[0].refnos,
                                &pair[1].refnos,
                                &clr,
                                2300.0,
                                2100.0,
                                "多排同向屏间操作通道",
                            );
                        }
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::MultiRowFrontAisle => {
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::MultiRowSameDir || group.len() < 2 {
                            continue;
                        }
                        checked_here = true;
                        let front_row = group.last().unwrap();
                        let clr = corridor_clearance_to_boundary(
                            &front_row.aabb,
                            front_row.front_xy,
                            &scene.room_aabb,
                            &scene.walls,
                            &scene.columns,
                        );
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &front_row.refnos,
                            &[],
                            &clr,
                            1800.0,
                            1600.0,
                            "多排同向前排屏前操作通道",
                        );
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::MultiRowRearAisle => {
                    let mut checked_here = false;
                    for (layout, group) in &scene.cabinet_groups {
                        if *layout != RoomCabinetLayout::MultiRowSameDir || group.len() < 2 {
                            continue;
                        }
                        checked_here = true;
                        let rear_row = &group[0];
                        let back = [-rear_row.front_xy[0], -rear_row.front_xy[1]];
                        let clr = corridor_clearance_to_boundary(
                            &rear_row.aabb,
                            back,
                            &scene.room_aabb,
                            &scene.walls,
                            &scene.columns,
                        );
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &rear_row.refnos,
                            &[],
                            &clr,
                            1000.0,
                            800.0,
                            "多排同向后排屏后通道",
                        );
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::CabinetSideAisle => {
                    if scene.all_cabinet_rows.is_empty() {
                        continue;
                    }
                    rooms_checked += 1;
                    for row in &scene.all_cabinet_rows {
                        let left_dir = [-row.front_xy[1], row.front_xy[0]];
                        let right_dir = [row.front_xy[1], -row.front_xy[0]];
                        let left = corridor_clearance_to_boundary(
                            &row.aabb,
                            left_dir,
                            &scene.room_aabb,
                            &scene.walls,
                            &scene.columns,
                        );
                        let right = corridor_clearance_to_boundary(
                            &row.aabb,
                            right_dir,
                            &scene.room_aabb,
                            &scene.walls,
                            &scene.columns,
                        );
                        // 机柜至少一侧需留操作通道，按较宽的侧方操作通道核对（两侧均不足则报违规）
                        let side_aisle = if left.measured_mm >= right.measured_mm {
                            left
                        } else {
                            right
                        };
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &row.refnos,
                            &[],
                            &side_aisle,
                            1000.0,
                            800.0,
                            "机柜侧方操作通道",
                        );
                    }
                }
                RoomRuleKind::SwitchgearRearMaintSpace => {
                    if scene.all_cabinet_rows.is_empty() {
                        continue;
                    }
                    rooms_checked += 1;
                    for row in &scene.all_cabinet_rows {
                        let back = [-row.front_xy[0], -row.front_xy[1]];
                        let clr = corridor_clearance_to_boundary(
                            &row.aabb,
                            back,
                            &scene.room_aabb,
                            &scene.walls,
                            &scene.columns,
                        );
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &row.refnos,
                            &[],
                            &clr,
                            1000.0,
                            1000.0,
                            "配电柜屏后检修维护空间",
                        );
                    }
                }
                RoomRuleKind::BatterySingleSideAisle => {
                    if scene.battery_rows.len() != 1 {
                        continue;
                    }
                    rooms_checked += 1;
                    let row = &scene.battery_rows[0];
                    let pos_long = row.front_xy;
                    let neg_long = [-row.front_xy[0], -row.front_xy[1]];
                    let end_a = [-row.front_xy[1], row.front_xy[0]];
                    let end_b = [row.front_xy[1], -row.front_xy[0]];

                    let c_pos = corridor_clearance_to_boundary(
                        &row.aabb,
                        pos_long,
                        &scene.room_aabb,
                        &scene.walls,
                        &scene.columns,
                    );
                    let c_neg = corridor_clearance_to_boundary(
                        &row.aabb,
                        neg_long,
                        &scene.room_aabb,
                        &scene.walls,
                        &scene.columns,
                    );
                    let (aisle_side, back_side) = if c_pos.measured_mm >= c_neg.measured_mm {
                        (c_pos, c_neg)
                    } else {
                        (c_neg, c_pos)
                    };
                    push_violation_if_below(
                        &mut violations,
                        room_num,
                        &row.refnos,
                        &[],
                        &aisle_side,
                        800.0,
                        800.0,
                        "蓄电池单侧布置长边通道",
                    );
                    push_violation_if_below(
                        &mut violations,
                        room_num,
                        &row.refnos,
                        &[],
                        &back_side,
                        100.0,
                        100.0,
                        "蓄电池背边距墙净距",
                    );
                    for (end_dir, label) in
                        [(end_a, "蓄电池端边距墙净距"), (end_b, "蓄电池端边距墙净距")]
                    {
                        let c_end = corridor_clearance_to_boundary(
                            &row.aabb,
                            end_dir,
                            &scene.room_aabb,
                            &scene.walls,
                            &scene.columns,
                        );
                        push_violation_if_below(
                            &mut violations,
                            room_num,
                            &row.refnos,
                            &[],
                            &c_end,
                            100.0,
                            100.0,
                            label,
                        );
                    }
                }
                RoomRuleKind::BatteryDoubleSideAisle => {
                    if scene.battery_rows.len() < 2 {
                        continue;
                    }
                    let groups = group_parallel_rows(&scene.battery_rows);
                    let mut checked_here = false;
                    for group in &groups {
                        if group.len() < 2 {
                            continue;
                        }
                        checked_here = true;
                        for pair in group.windows(2) {
                            let dir = pair[0].front_xy;
                            let clr = corridor_clearance_between_rows(
                                &pair[0].aabb,
                                &pair[1].aabb,
                                dir,
                                &scene.columns,
                            );
                            push_violation_if_below(
                                &mut violations,
                                room_num,
                                &pair[0].refnos,
                                &pair[1].refnos,
                                &clr,
                                1000.0,
                                1000.0,
                                "双侧蓄电池长边通道",
                            );
                        }
                    }
                    if checked_here {
                        rooms_checked += 1;
                    }
                }
                RoomRuleKind::ElectricalRoomExitsOver7m
                | RoomRuleKind::ElectricalRoomExitsOver60m => {
                    if !is_electrical_room(scene.block, attrs, config) {
                        continue;
                    }
                    let ext = scene.room_aabb.extents();
                    let room_len = ext.x.max(ext.y) as f64;
                    let (len_limit, req_exits) =
                        if rule.kind == RoomRuleKind::ElectricalRoomExitsOver7m {
                            (config.exit_2_room_len_mm, 2usize)
                        } else {
                            (config.exit_3_room_len_mm, 3usize)
                        };
                    if room_len <= len_limit + MEASURE_EPS_MM {
                        continue;
                    }
                    rooms_checked += 1;
                    let (ok, best_spacing) =
                        has_well_spaced_exits(&scene.doors, req_exits, config.exit_min_spacing_mm);
                    if ok {
                        continue;
                    }
                    let room_ref = scene.block.room.refno().to_pdms_str();
                    let door_refs: Vec<String> =
                        scene.doors.iter().map(|d| d.refno.to_pdms_str()).collect();
                    let mut highlight = vec![room_ref.clone()];
                    highlight.extend(door_refs.iter().cloned());
                    if scene.doors.len() < req_exits {
                        violations.push(RoomViolationJson {
                            fingerprint: String::new(),
                            room_num: room_num.to_string(),
                            source_refnos: vec![room_ref],
                            target_refnos: door_refs,
                            measured_mm: scene.doors.len() as f64,
                            threshold_mm: req_exits as f64,
                            margin_mm: scene.doors.len() as f64 - req_exits as f64,
                            has_column: false,
                            highlight_refnos: highlight,
                            detail: format!(
                                "配电室 {} 长度 {:.0} mm > {:.0} mm，要求出口 ≥{} 个，实测仅 {} 个",
                                room_num,
                                room_len,
                                len_limit,
                                req_exits,
                                scene.doors.len()
                            ),
                        });
                    } else {
                        violations.push(RoomViolationJson {
                            fingerprint: String::new(),
                            room_num: room_num.to_string(),
                            source_refnos: vec![room_ref],
                            target_refnos: door_refs,
                            measured_mm: best_spacing,
                            threshold_mm: config.exit_min_spacing_mm,
                            margin_mm: best_spacing - config.exit_min_spacing_mm,
                            has_column: false,
                            highlight_refnos: highlight,
                            detail: format!(
                                "配电室 {}（长 {:.0} mm）{} 个出口间距 {:.0} mm ≤ 规范最小 >{:.0} mm",
                                room_num,
                                room_len,
                                req_exits,
                                best_spacing,
                                config.exit_min_spacing_mm
                            ),
                        });
                    }
                }
                RoomRuleKind::RoomEquipmentSequenceSeparation => {
                    // 电气#27（#270）：不同序列的中/低压电气设备不应布置在同一房间
                    let seq_cfg = super::attr_rules::TraySequenceConfig::default();
                    let elec_equis: Vec<(&RoomItem, String)> = scene
                        .room_items
                        .iter()
                        .copied()
                        .filter(|e| {
                            CABINET_NOUNS.contains(&e.noun.as_str())
                                && (attrs.spec_value_of(e.refno) == 2
                                    || is_cabinet_item(e, attrs, config)
                                    || is_transformer_item(e, attrs, config))
                        })
                        .filter_map(|e| {
                            let name = attrs.name_of(e.refno)?;
                            seq_cfg.resolve_group(&name).map(|g| (e, g))
                        })
                        .collect();
                    if elec_equis.len() < 2 {
                        continue;
                    }
                    rooms_checked += 1;
                    let mut reported_pairs: HashSet<(RefU64, RefU64)> = HashSet::new();
                    for i in 0..elec_equis.len() {
                        for j in (i + 1)..elec_equis.len() {
                            let (a, ref ga) = elec_equis[i];
                            let (b, ref gb) = elec_equis[j];
                            if !seq_cfg.is_mutually_exclusive(ga, gb) {
                                continue;
                            }
                            let ((lo, glo), (hi, ghi)) = if a.refno <= b.refno {
                                ((a, ga), (b, gb))
                            } else {
                                ((b, gb), (a, ga))
                            };
                            let pair = (lo.refno, hi.refno);
                            if !reported_pairs.insert(pair) {
                                continue;
                            }
                            violations.push(RoomViolationJson {
                                fingerprint: String::new(),
                                room_num: room_num.to_string(),
                                source_refnos: vec![lo.refno.to_pdms_str()],
                                target_refnos: vec![hi.refno.to_pdms_str()],
                                measured_mm: 0.0,
                                threshold_mm: 0.0,
                                margin_mm: -1.0,
                                has_column: false,
                                highlight_refnos: vec![
                                    lo.refno.to_pdms_str(),
                                    hi.refno.to_pdms_str(),
                                ],
                                detail: format!(
                                    "房间 {} 混放互斥安全序列电气设备：{}（{}）与 {}（{}）",
                                    room_num,
                                    lo.refno.to_pdms_str(),
                                    glo,
                                    hi.refno.to_pdms_str(),
                                    ghi
                                ),
                            });
                        }
                    }
                }
                RoomRuleKind::SwitchgearRoomNoIrrelevantPipes
                | RoomRuleKind::BatteryRoomNoIrrelevantItems => {
                    let is_battery_room = rule.kind == RoomRuleKind::BatteryRoomNoIrrelevantItems;
                    let qualifies = if is_battery_room {
                        !scene.battery_rows.is_empty()
                    } else {
                        !scene.all_cabinet_rows.is_empty()
                    };
                    if !qualifies {
                        continue;
                    }
                    rooms_checked += 1;
                    let room_label = if is_battery_room {
                        "蓄电池室"
                    } else {
                        "配电室"
                    };
                    const PIPE_OR_DUCT_NOUNS: &[&str] = &[
                        "TUBE", "TUBI", "ELBO", "BEND", "TEE", "REDU", "OLET", "VALV", "FLAN",
                        "STRT", "TAPE", "TRNS", "BRCO", "OFST", "THRE", "DAMP", "GRIL", "MESH",
                    ];
                    // 汇总房内各 BRAN 的组合文本（判断 HAVC 管下是否含 TR/TRS/TRSAG/TRAG、VES-HAVC 管下是否含 VAF）
                    let mut bran_text: std::collections::HashMap<RefU64, String> =
                        std::collections::HashMap::new();
                    for item in &scene.room_items {
                        if let Some(bran) = attrs.branch_root_of(item.refno) {
                            let entry = bran_text.entry(bran).or_default();
                            if let Some(n) = attrs.name_of(item.refno) {
                                entry.push(' ');
                                entry.push_str(&n.to_ascii_uppercase());
                            }
                            if let Some(sp) = attrs.attr_string_of(item.refno, "SPREF") {
                                entry.push(' ');
                                entry.push_str(&sp.to_ascii_uppercase());
                            }
                        }
                    }
                    for (&bran, txt) in &mut bran_text {
                        if let Some(bn) = attrs.name_of(bran) {
                            txt.push(' ');
                            txt.push_str(&bn.to_ascii_uppercase());
                        }
                    }

                    for item in &scene.room_items {
                        let is_pipe_or_duct = PIPE_OR_DUCT_NOUNS.contains(&item.noun.as_str());
                        let is_foreign_equi = is_battery_room
                            && CABINET_NOUNS.contains(&item.noun.as_str())
                            && !is_battery_item(item, attrs, config)
                            && attrs.spec_value_of(item.refno) != 2;
                        if !is_pipe_or_duct && !is_foreign_equi {
                            continue;
                        }
                        if is_foreign_equi {
                            violations.push(RoomViolationJson {
                                fingerprint: String::new(),
                                room_num: room_num.to_string(),
                                source_refnos: vec![item.refno.to_pdms_str()],
                                target_refnos: vec![scene.block.room.refno().to_pdms_str()],
                                measured_mm: 0.0,
                                threshold_mm: 0.0,
                                margin_mm: -1.0,
                                has_column: false,
                                highlight_refnos: vec![item.refno.to_pdms_str()],
                                detail: format!(
                                    "{room_label} {} 内存在无关设备 {}（{}）",
                                    room_num,
                                    item.refno.to_pdms_str(),
                                    item.noun
                                ),
                            });
                            continue;
                        }
                        let spec = attrs.spec_value_of(item.refno);
                        let bran = attrs.branch_root_of(item.refno);
                        let site_upper = attrs
                            .ancestor_of_noun(item.refno, "SITE")
                            .or_else(|| bran.and_then(|b| attrs.ancestor_of_noun(b, "SITE")))
                            .map(|(_, n)| n.to_ascii_uppercase())
                            .unwrap_or_default();
                        let is_elec = spec == 2 || site_upper.contains("ELEC");
                        if is_elec {
                            continue;
                        }
                        let is_ves_hvac =
                            site_upper.contains("VES-HAVC") || site_upper.contains("VES-HVAC");
                        let is_hvac =
                            spec == 4 || site_upper.contains("HVAC") || site_upper.contains("HAVC");
                        let combined = bran
                            .and_then(|b| bran_text.get(&b))
                            .cloned()
                            .unwrap_or_else(|| {
                                attrs
                                    .name_of(item.refno)
                                    .unwrap_or_default()
                                    .to_ascii_uppercase()
                            });
                        let irrelevant_reason: Option<&str> = if is_ves_hvac {
                            (!combined.contains("VAF"))
                                .then_some("排烟管道（VES-HAVC）所属 BRAN 缺少 VAF，判为无关")
                        } else if is_hvac {
                            let has_tr = ["TRSAG", "TRAG", "TRS", "TR"]
                                .iter()
                                .any(|kw| combined.contains(kw));
                            (!has_tr).then_some(
                                "通风管道（HAVC）所属 BRAN 缺少 TR/TRS/TRSAG/TRAG，判为无关",
                            )
                        } else {
                            Some("非电气非通风工艺管道通过")
                        };
                        if let Some(reason) = irrelevant_reason {
                            violations.push(RoomViolationJson {
                                fingerprint: String::new(),
                                room_num: room_num.to_string(),
                                source_refnos: vec![item.refno.to_pdms_str()],
                                target_refnos: vec![scene.block.room.refno().to_pdms_str()],
                                measured_mm: 0.0,
                                threshold_mm: 0.0,
                                margin_mm: -1.0,
                                has_column: false,
                                highlight_refnos: vec![item.refno.to_pdms_str()],
                                detail: format!(
                                    "{room_label} {} 内管道 {}（{}）：{reason}",
                                    room_num,
                                    item.refno.to_pdms_str(),
                                    item.noun
                                ),
                            });
                        }
                    }
                }
            }
        }

        // 先按静态字段预排序并打标，再按最差裕量重排并截断，保证同键碰撞序号对测量漂移不变。
        violations.sort_by(|a, b| {
            a.room_num
                .cmp(&b.room_num)
                .then_with(|| a.source_refnos.cmp(&b.source_refnos))
                .then_with(|| a.target_refnos.cmp(&b.target_refnos))
                .then_with(|| a.has_column.cmp(&b.has_column))
                .then_with(|| a.threshold_mm.to_bits().cmp(&b.threshold_mm.to_bits()))
        });
        super::fingerprint::stamp_room_violations(rule.id, &mut violations);
        violations.sort_by(|a, b| {
            a.margin_mm
                .total_cmp(&b.margin_mm)
                .then_with(|| a.room_num.cmp(&b.room_num))
                .then_with(|| a.source_refnos.cmp(&b.source_refnos))
                .then_with(|| a.target_refnos.cmp(&b.target_refnos))
        });
        let violation_total = violations.len();
        let truncated = violation_total > MAX_VIOLATIONS_PER_RULE;
        violations.truncate(MAX_VIOLATIONS_PER_RULE);
        results.push(RoomRuleResultJson {
            id: rule.id,
            issue: rule.issue,
            discipline: rule.discipline,
            title: rule.title,
            requirement: rule.requirement,
            unit: UNIT,
            rooms_checked,
            violation_total,
            violations,
            truncated,
        });
    }

    RoomRuleCheckResponse {
        tree_state: "Ready".to_string(),
        room_count: semantics.blocks.len(),
        diagnostics,
        rules_run: results.len(),
        results,
        elapsed_ms: t0.elapsed().as_millis(),
        warnings,
    }
}

/// 生产入口（`GET /api/v1/rule-check/rooms/run`）：加载房间语义与全局空间树快照并执行房间规则。
pub async fn run(
    ids: Option<Vec<String>>,
    attrs: Arc<dyn ElementAttributes>,
) -> anyhow::Result<RoomRuleCheckResponse> {
    let t0 = Instant::now();
    let semantics = room::load().await?;
    let (entries, tree_state, ready) = {
        let tree = GLOBAL_AABB_TREE.read().await;
        let state = spatial_state::current_state();
        let entries = if state.is_ready() {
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
        (entries, format!("{state:?}"), state.is_ready())
    };
    let attrs: Arc<dyn ElementAttributes> =
        Arc::new(super::MemoizedElementAttributes::new(attrs));
    let (config, config_warning) = load_effective_room_rule_config();
    let mut response = tokio::task::spawn_blocking(move || {
        let mut entries = entries;
        append_equipment_items(&mut entries, attrs.as_ref());
        sort_room_items(&mut entries);
        evaluate_rooms(
            &semantics,
            &entries,
            ids.as_deref(),
            attrs.as_ref(),
            &config,
        )
    })
    .await
    .map_err(|join| anyhow::anyhow!("房间规则评测任务异常结束: {join}"))?;
    if let Some(warning) = config_warning {
        response.warnings.insert(0, warning);
    }
    response.tree_state = tree_state.clone();
    if !ready {
        response
            .warnings
            .push(format!("空间树未就绪（{tree_state}），房间规则结果为空"));
    }
    response.elapsed_ms = t0.elapsed().as_millis();
    Ok(response)
}

// ---------------------------------------------------------------------------
// 单元测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::room_model::{RoomPanelMap, RoomPanels};
    use aios_core::RefnoEnum;
    use std::collections::HashMap;

    struct StubAttrs {
        names: HashMap<RefU64, String>,
        attrs: HashMap<(RefU64, &'static str), String>,
        specs: HashMap<RefU64, i64>,
        brans: HashMap<RefU64, RefU64>,
        ancestors: HashMap<(RefU64, &'static str), (RefU64, String)>,
    }

    impl ElementAttributes for StubAttrs {
        fn dbnum_of(&self, _refno: RefU64) -> Option<u32> {
            Some(1)
        }
        fn name_of(&self, refno: RefU64) -> Option<String> {
            self.names.get(&refno).cloned()
        }
        fn spec_value_of(&self, refno: RefU64) -> i64 {
            self.specs.get(&refno).copied().unwrap_or(0)
        }
        fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> {
            self.brans.get(&refno).copied()
        }
        fn attr_string_of(&self, refno: RefU64, key: &str) -> Option<String> {
            self.attrs
                .iter()
                .find_map(|((r, k), v)| (*r == refno && *k == key).then(|| v.clone()))
        }
        fn ancestor_of_noun(&self, refno: RefU64, noun: &str) -> Option<(RefU64, String)> {
            self.ancestors.iter().find_map(|((r, n), v)| {
                (*r == refno && n.eq_ignore_ascii_case(noun)).then(|| v.clone())
            })
        }
    }

    fn stub() -> StubAttrs {
        StubAttrs {
            names: HashMap::new(),
            attrs: HashMap::new(),
            specs: HashMap::new(),
            brans: HashMap::new(),
            ancestors: HashMap::new(),
        }
    }

    fn item(refno: u64, noun: &str, min: [f32; 3], max: [f32; 3]) -> RoomItem {
        RoomItem {
            refno: RefU64(refno),
            noun: noun.to_string(),
            aabb: Aabb::new(min.into(), max.into()),
        }
    }

    fn single_room(room_num: &str, room_id: u64, min: [f32; 3], max: [f32; 3]) -> RoomSemantics {
        let mut map = RoomPanelMap::default();
        let panel_ref = RefnoEnum::from(RefU64(room_id * 100 + 1));
        map.rooms.push(RoomPanels {
            room: RefnoEnum::from(RefU64(room_id)),
            room_num: room_num.to_string(),
            panels: vec![panel_ref],
        });
        map.all_panels.insert(panel_ref);
        let mut boxes = HashMap::new();
        boxes.insert(panel_ref.refno(), Aabb::new(min.into(), max.into()));
        RoomSemantics::build(&map, &boxes)
    }

    #[test]
    fn elec_b25_b26_b27_b34_028_single_row_front_rear_side_with_and_without_column() {
        // 房间 6000 × 4000（x: 0..6000, y: 0..4000）
        // 单排 2 个并列开关柜（间距 50 mm ≤200 聚成一排，y: 1100..1700，front = +Y）：
        // - 柜前到北墙 = 4000 - 1700 = 2300 mm；但前方 y=3350..3650 有一柱 → 净距 1650 mm（有柱 ≥1600 通过，无柱需 1800）
        // - 柜后到南墙 = 1100 mm（不需检修 ≥1000 通过，elec-028 ≥1000 通过；若标为需检修则 <1200 → elec-b26 违规）
        // - 左侧距墙 850 mm、右侧距墙 2500 mm → 侧方操作通道 2500 ≥ 1000 通过
        let sem = single_room("R-ELEC-1", 1, [0.0, 0.0, 0.0], [6000.0, 4000.0, 3500.0]);
        let mut st = stub();
        st.names.insert(RefU64(10), "/1LHA001RD".into());
        st.names.insert(RefU64(11), "/1LHA002DL".into());
        st.attrs.insert((RefU64(10), "FRONT_DIR"), "+Y".into());
        st.attrs.insert((RefU64(11), "FRONT_DIR"), "+Y".into());
        st.attrs.insert((RefU64(10), "MAINT_REAR"), "Y".into());

        let entries = vec![
            item(10, "EQUI", [850.0, 1100.0, 10.0], [1850.0, 1700.0, 2210.0]),
            item(11, "EQUI", [1900.0, 1100.0, 10.0], [3500.0, 1700.0, 2210.0]),
            item(20, "COLU", [1500.0, 3350.0, 0.0], [1800.0, 3650.0, 3500.0]), // 距柜前 1650 mm
        ];
        let res = evaluate_rooms(
            &sem,
            &entries,
            Some(&[
                "elec-b25".into(),
                "elec-b26".into(),
                "elec-b27".into(),
                "elec-b34".into(),
                "elec-028".into(),
            ]),
            &st,
            &RoomRuleConfig::default(),
        );
        // b25: 有柱 1650 ≥ 1600 → 通过
        assert_eq!(res.results[0].violation_total, 0);
        // b26: 需检修 1100 < 1200 → 违规
        assert_eq!(res.results[1].violation_total, 1);
        assert!((res.results[1].violations[0].measured_mm - 1100.0).abs() < 1e-3);
        // b27: 本排标为需检修，b27 跳过
        assert_eq!(res.results[2].violation_total, 0);
        // b34: 侧方 2500 ≥ 1000 → 通过
        assert_eq!(res.results[3].violation_total, 0);
        // 028: 屏后 1100 ≥ 1000 → 通过
        assert_eq!(res.results[4].violation_total, 0);

        // 柱子移近至 y=3200（距柜前 1500 mm < 有柱限 1600）→ b25 违规且 has_column = true
        let entries_col_bad = vec![
            item(10, "EQUI", [850.0, 1100.0, 10.0], [1850.0, 1700.0, 2210.0]),
            item(11, "EQUI", [1900.0, 1100.0, 10.0], [3500.0, 1700.0, 2210.0]),
            item(20, "COLU", [1500.0, 3200.0, 0.0], [1800.0, 3500.0, 3500.0]),
        ];
        let r25_bad = evaluate_rooms(
            &sem,
            &entries_col_bad,
            Some(&["elec-b25".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(r25_bad.results[0].violation_total, 1);
        assert!(r25_bad.results[0].violations[0].has_column);
        assert!((r25_bad.results[0].violations[0].threshold_mm - 1600.0).abs() < 1e-3);
    }

    #[test]
    fn elec_b22_b23_b24_face_to_face_and_b28_b29_b30_back_to_back() {
        // 1) 面对面布置：排 1 (y=900..1500, front=+Y, 不需检修 → 柜后 900 < 1000 违规 b24)
        //              排 2 (y=3700..4300, front=-Y, 需检修 → 柜后 5500-4300=1200 通过 b23)
        //              两排柜前净距 = 3700 - 1500 = 2200 mm < 2300 → b22 违规
        let sem_f2f = single_room("R-F2F", 2, [0.0, 0.0, 0.0], [6000.0, 5500.0, 3500.0]);
        let mut st = stub();
        st.names.insert(RefU64(1), "/1A-RD".into());
        st.names.insert(RefU64(2), "/1B-TB".into());
        st.attrs.insert((RefU64(1), "FRONT_DIR"), "+Y".into());
        st.attrs.insert((RefU64(1), "MAINT_REAR"), "N".into());
        st.attrs.insert((RefU64(2), "FRONT_DIR"), "-Y".into());
        st.attrs.insert((RefU64(2), "MAINT_REAR"), "Y".into());
        let e_f2f = vec![
            item(1, "EQUI", [1000.0, 900.0, 10.0], [4000.0, 1500.0, 2210.0]),
            item(2, "EQUI", [1000.0, 3700.0, 10.0], [4000.0, 4300.0, 2210.0]),
        ];
        let res_f2f = evaluate_rooms(
            &sem_f2f,
            &e_f2f,
            Some(&["elec-b22".into(), "elec-b23".into(), "elec-b24".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(res_f2f.results[0].violation_total, 1); // b22: 2200 < 2300
        assert_eq!(res_f2f.results[1].violation_total, 0); // b23: 1200 ≥ 1200
        assert_eq!(res_f2f.results[2].violation_total, 1); // b24: 900 < 1000

        // 2) 双排背对背布置：排 3 (y=1700..2300, front=-Y → 柜前 1700 < 1800 违规 b28)
        //                  排 4 (y=4100..4700, front=+Y → 柜前 7000-4700=2300 通过)
        //                  两排背对背间距 = 4100 - 2300 = 1800 mm，需检修要求 ≥2000 → b29 违规
        let sem_b2b = single_room("R-B2B", 3, [0.0, 0.0, 0.0], [6000.0, 7000.0, 3500.0]);
        st.names.insert(RefU64(3), "/1C-DL".into());
        st.names.insert(RefU64(4), "/1D-RD".into());
        st.attrs.insert((RefU64(3), "FRONT_DIR"), "-Y".into());
        st.attrs.insert((RefU64(4), "FRONT_DIR"), "+Y".into());
        st.attrs.insert((RefU64(3), "MAINT_REAR"), "Y".into());
        let e_b2b = vec![
            item(3, "EQUI", [1000.0, 1700.0, 10.0], [4000.0, 2300.0, 2210.0]),
            item(4, "EQUI", [1000.0, 4100.0, 10.0], [4000.0, 4700.0, 2210.0]),
        ];
        let res_b2b = evaluate_rooms(
            &sem_b2b,
            &e_b2b,
            Some(&["elec-b28".into(), "elec-b29".into(), "elec-b30".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(res_b2b.results[0].violation_total, 1); // b28: 1700 < 1800
        assert_eq!(res_b2b.results[1].violation_total, 1); // b29: 1800 < 2000
        assert_eq!(res_b2b.results[2].violation_total, 0); // b30: 需检修组跳过
    }

    #[test]
    fn elec_b31_b32_b33_multi_row_same_direction() {
        // 房间 6000 × 6500：两排同向（均 front=+Y）
        // 后排 (y=800..1400)：屏后 800 < 1000 → b33 违规
        // 屏间净距 = 3500 - 1400 = 2100 mm < 2300 → b31 违规
        // 前排 (y=3500..4100)：屏前 6500 - 4100 = 2400 ≥ 1800 → b32 通过
        let sem = single_room("R-MULTI", 4, [0.0, 0.0, 0.0], [6000.0, 6500.0, 3500.0]);
        let mut st = stub();
        st.names.insert(RefU64(1), "/1M1-RD".into());
        st.names.insert(RefU64(2), "/1M2-RD".into());
        st.attrs.insert((RefU64(1), "FRONT_DIR"), "+Y".into());
        st.attrs.insert((RefU64(2), "FRONT_DIR"), "+Y".into());
        let entries = vec![
            item(1, "EQUI", [1000.0, 800.0, 10.0], [4000.0, 1400.0, 2210.0]),
            item(2, "EQUI", [1000.0, 3500.0, 10.0], [4000.0, 4100.0, 2210.0]),
        ];
        let res = evaluate_rooms(
            &sem,
            &entries,
            Some(&["elec-b31".into(), "elec-b32".into(), "elec-b33".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(res.results[0].violation_total, 1); // b31
        assert_eq!(res.results[1].violation_total, 0); // b32
        assert_eq!(res.results[2].violation_total, 1); // b33
    }

    #[test]
    fn elec_022_and_elec_023_battery_single_and_double_side_aisles() {
        let mut st = stub();
        st.names.insert(RefU64(1), "/1LBA-BT01".into());
        st.names.insert(RefU64(2), "/1LBA-BT02".into());

        // 单侧蓄电池：长边通道 700 (<800 违规)、背边距墙 50 (<100 违规)、两端 ≥200 通过
        let sem1 = single_room("R-BT1", 5, [0.0, 0.0, 0.0], [3000.0, 1150.0, 3000.0]);
        let e1 = vec![item(1, "EQUI", [200.0, 50.0, 0.0], [2800.0, 450.0, 1200.0])];
        let r22 = evaluate_rooms(
            &sem1,
            &e1,
            Some(&["elec-022".into(), "elec-023".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(r22.results[0].violation_total, 2); // 长边 700 < 800 与背边 50 < 100
        assert_eq!(r22.results[1].violation_total, 0); // 单排不触发 elec-023

        // 双侧蓄电池：两排长边净距 850 < 1000 → elec-023 违规
        let sem2 = single_room("R-BT2", 6, [0.0, 0.0, 0.0], [3000.0, 2000.0, 3000.0]);
        let e2 = vec![
            item(1, "EQUI", [200.0, 150.0, 0.0], [2800.0, 550.0, 1200.0]),
            item(2, "EQUI", [200.0, 1400.0, 0.0], [2800.0, 1800.0, 1200.0]),
        ];
        let r23 = evaluate_rooms(
            &sem2,
            &e2,
            Some(&["elec-022".into(), "elec-023".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(r23.results[0].violation_total, 0); // 双排不触发 elec-022
        assert_eq!(r23.results[1].violation_total, 1); // 850 < 1000
        assert!((r23.results[1].violations[0].measured_mm - 850.0).abs() < 1e-3);
    }

    #[test]
    fn elec_031_and_elec_032_electrical_room_exits_and_6m_spacing() {
        let mut st = stub();
        // 1) 12 m 电气设备间（>7 m 须 ≥2 门且门距 >6 m）：两门相距 4000 mm ≤ 6000 → elec-031 违规
        let sem12 = single_room(
            "电气设备间-101",
            7,
            [0.0, 0.0, 0.0],
            [12000.0, 5000.0, 3500.0],
        );
        let close_doors = vec![
            item(100, "DOOR", [1000.0, -50.0, 0.0], [2000.0, 50.0, 2200.0]),
            item(101, "DOOR", [5000.0, -50.0, 0.0], [6000.0, 50.0, 2200.0]), // 中心距 4000 mm
        ];
        let r31_bad = evaluate_rooms(
            &sem12,
            &close_doors,
            Some(&["elec-031".into(), "elec-032".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(r31_bad.results[0].violation_total, 1);
        assert_eq!(r31_bad.results[1].rooms_checked, 0); // 12 m ≤ 60 m 不触发 elec-032

        // 拉开到 8000 mm > 6000 → elec-031 通过
        let far_doors = vec![
            item(100, "DOOR", [1000.0, -50.0, 0.0], [2000.0, 50.0, 2200.0]),
            item(101, "DOOR", [9000.0, -50.0, 0.0], [10000.0, 50.0, 2200.0]),
        ];
        assert_eq!(
            evaluate_rooms(
                &sem12,
                &far_doors,
                Some(&["elec-031".into()]),
                &st,
                &RoomRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            0
        );

        // 2) 65 m 配电室（>60 m 须 ≥3 门且各自间距 >6 m）：仅 2 门 → elec-032 违规；加第 3 门且三门两两 >6 m → 通过
        let sem65 = single_room("配电室-201", 8, [0.0, 0.0, 0.0], [65000.0, 8000.0, 4000.0]);
        st.names.insert(RefU64(102), "/FITT-DOOR-03".into());
        let two_doors = vec![
            item(100, "DOOR", [2000.0, -50.0, 0.0], [3000.0, 50.0, 2200.0]),
            item(101, "DOOR", [30000.0, -50.0, 0.0], [31000.0, 50.0, 2200.0]),
        ];
        assert_eq!(
            evaluate_rooms(
                &sem65,
                &two_doors,
                Some(&["elec-032".into()]),
                &st,
                &RoomRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            1
        );
        let three_doors = vec![
            item(100, "DOOR", [2000.0, -50.0, 0.0], [3000.0, 50.0, 2200.0]),
            item(101, "DOOR", [30000.0, -50.0, 0.0], [31000.0, 50.0, 2200.0]),
            item(102, "FITT", [60000.0, -50.0, 0.0], [61000.0, 50.0, 2200.0]),
        ];
        assert_eq!(
            evaluate_rooms(
                &sem65,
                &three_doors,
                Some(&["elec-032".into()]),
                &st,
                &RoomRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            0
        );
    }

    #[test]
    fn room_rule_catalog_exposes_all_21_rules_and_reports_unknown_ids() {
        assert_eq!(room_rules_catalog().len(), 21);
        let sem = single_room("R-EMPTY", 9, [0.0, 0.0, 0.0], [5000.0, 5000.0, 3000.0]);
        let res = evaluate_rooms(
            &sem,
            &[],
            Some(&["elec-b22".into(), "no-such-room-rule".into()]),
            &stub(),
            &RoomRuleConfig::default(),
        );
        assert_eq!(res.rules_run, 1);
        assert!(res.warnings.iter().any(|w| w.contains("no-such-room-rule")));
    }

    #[test]
    fn elec_027_033_034_room_sequence_separation_and_irrelevant_pipes_and_equipment() {
        let mut st = stub();
        // 配电室 R-SWG：A 列机柜 1(/1CO-RD) + B 列机柜 2(/1GR-DL) → elec-027 违规；
        //   工艺管 10(spec=1) → 033 违规；
        //   HAVC 管 11(BRAN 含 TRS) → 放行；HAVC 管 12(BRAN 无 TR*) → 033 违规；
        //   VES-HAVC 管 13(BRAN 无 VAF) → 033 违规；VES-HAVC 管 14(BRAN 含 VAF) → 放行
        let sem_swg = single_room("R-SWG", 10, [0.0, 0.0, 0.0], [6000.0, 5000.0, 3500.0]);
        st.names.insert(RefU64(1), "/1LHA-CO-RD".into());
        st.names.insert(RefU64(2), "/1LHA-GR-DL".into());
        st.specs.insert(RefU64(10), 1);
        st.brans.insert(RefU64(11), RefU64(911));
        st.ancestors
            .insert((RefU64(911), "SITE"), (RefU64(711), "/1HVAC-SITE".into()));
        st.names.insert(RefU64(911), "/1HVAC-TRS-01".into());
        st.brans.insert(RefU64(12), RefU64(912));
        st.ancestors
            .insert((RefU64(912), "SITE"), (RefU64(712), "/1HAVC-SITE".into()));
        st.names.insert(RefU64(912), "/1HAVC-DUCT-02".into());
        st.brans.insert(RefU64(13), RefU64(913));
        st.ancestors
            .insert((RefU64(913), "SITE"), (RefU64(713), "/1VES-HAVC".into()));
        st.names.insert(RefU64(913), "/1VES-DUCT-03".into());
        st.brans.insert(RefU64(14), RefU64(914));
        st.ancestors
            .insert((RefU64(914), "SITE"), (RefU64(714), "/1VES-HAVC".into()));
        st.names.insert(RefU64(914), "/1VES-VAF-04".into());

        let e_swg = vec![
            item(1, "EQUI", [1000.0, 1000.0, 10.0], [1800.0, 1600.0, 2210.0]),
            item(2, "EQUI", [3000.0, 1000.0, 10.0], [3800.0, 1600.0, 2210.0]),
            item(10, "TUBE", [500.0, 500.0, 2500.0], [5500.0, 550.0, 2550.0]),
            item(
                11,
                "STRT",
                [500.0, 1000.0, 2600.0],
                [2000.0, 1200.0, 2800.0],
            ),
            item(
                12,
                "STRT",
                [500.0, 2000.0, 2600.0],
                [2000.0, 2200.0, 2800.0],
            ),
            item(
                13,
                "STRT",
                [500.0, 3000.0, 2600.0],
                [2000.0, 3200.0, 2800.0],
            ),
            item(
                14,
                "STRT",
                [500.0, 4000.0, 2600.0],
                [2000.0, 4200.0, 2800.0],
            ),
        ];
        let res_swg = evaluate_rooms(
            &sem_swg,
            &e_swg,
            Some(&["elec-027".into(), "elec-033".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(res_swg.results[0].violation_total, 1); // 027: A vs B
        assert_eq!(res_swg.results[1].violation_total, 3); // 033: 10(工艺) + 12(HAVC无TR) + 13(VES无VAF)

        // 蓄电池室 R-BAT：蓄电池 20 + 无关工艺设备 21(spec=1) + 无关工艺管 10(spec=1) → elec-034 报 2 条
        let sem_bat = single_room("R-BAT", 11, [0.0, 0.0, 0.0], [4000.0, 3000.0, 3000.0]);
        st.names.insert(RefU64(20), "/1LBA-BT01".into());
        st.specs.insert(RefU64(20), 2);
        st.names.insert(RefU64(21), "/1RCP-PUMP01".into());
        st.specs.insert(RefU64(21), 1);
        let e_bat = vec![
            item(20, "EQUI", [500.0, 200.0, 0.0], [2500.0, 600.0, 1200.0]),
            item(21, "EQUI", [2800.0, 200.0, 0.0], [3400.0, 800.0, 1200.0]),
            item(
                10,
                "TUBE",
                [500.0, 1500.0, 2000.0],
                [3500.0, 1550.0, 2050.0],
            ),
        ];
        let res_bat = evaluate_rooms(
            &sem_bat,
            &e_bat,
            Some(&["elec-034".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(res_bat.results[0].violation_total, 2);
    }

    #[test]
    fn equipment_items_are_merged_from_member_primitives() {
        // 开关柜 /SW1-RD 在空间树上只有名下的 BOX 1001 / 1002；合并后按名称认得出是柜子。
        let mut attrs = stub();
        attrs.names.insert(RefU64(1000), "/SW1-RD".to_string());
        for member in [1001, 1002] {
            attrs
                .ancestors
                .insert((RefU64(member), "EQUI"), (RefU64(1000), "/SW1-RD".to_string()));
        }
        let mut entries = vec![
            item(1001, "BOX", [0.0, 0.0, 0.0], [600.0, 800.0, 2200.0]),
            item(1002, "BOX", [600.0, 0.0, 0.0], [1200.0, 800.0, 2200.0]),
            item(2000, "WALL", [-500.0, 0.0, 0.0], [-300.0, 800.0, 2200.0]),
        ];
        append_equipment_items(&mut entries, &attrs);
        assert_eq!(entries.len(), 4);
        let cabinet = entries
            .iter()
            .find(|e| e.refno == RefU64(1000))
            .expect("merged equipment");
        assert_eq!(cabinet.noun, "EQUI");
        assert_eq!((cabinet.aabb.mins.x, cabinet.aabb.maxs.x), (0.0, 1200.0));
        assert!(is_cabinet_item(cabinet, &attrs, &RoomRuleConfig::default()));
    }

    #[test]
    fn room_diagnostics_and_toml_config_support_custom_room_numbers_and_suffixes() {
        let mut st = stub();
        // 房间 R512（不含默认关键字）内有一台后缀为 -SWG 的机柜（不在默认 RD/DL/TB 中）和两扇近距门洞
        let sem = single_room("R512", 10, [0.0, 0.0, 0.0], [12_000.0, 6_000.0, 3_500.0]);
        st.names.insert(RefU64(1), "/1LHA-01-SWG".into());
        st.attrs.insert((RefU64(1), "FRONT_DIR"), "0 1 0".into());
        let entries = vec![
            item(1, "EQUI", [1000.0, 1000.0, 0.0], [1800.0, 1600.0, 2200.0]),
            item(2, "WALL", [0.0, 2500.0, 0.0], [12_000.0, 2700.0, 3500.0]), // 盘前仅 900 < 1500
            item(3, "DOOR", [1000.0, 0.0, 0.0], [1900.0, 200.0, 2100.0]),
            item(4, "DOOR", [3000.0, 0.0, 0.0], [3900.0, 200.0, 2100.0]), // 门距 2000 < 6000
        ];

        // 1) 缺省配置：柜子 0、电气房间 0，诊断给出常见后缀 SWG(1) 并点名原因
        let def_res = evaluate_rooms(
            &sem,
            &entries,
            Some(&["elec-b25".into(), "elec-031".into()]),
            &st,
            &RoomRuleConfig::default(),
        );
        assert_eq!(def_res.diagnostics.rooms_total, 1);
        assert_eq!(def_res.diagnostics.equipments_in_rooms, 1);
        assert_eq!(def_res.diagnostics.cabinets_matched, 0);
        assert_eq!(def_res.diagnostics.electrical_rooms_matched, 0);
        assert_eq!(def_res.diagnostics.top_equipment_suffixes[0].suffix, "SWG");
        assert!(def_res.warnings.iter().any(|w| w.contains("SWG(1)")));

        // 2) rule_check.toml 配置精确房间号 R512 与柜子后缀 SWG：两条规则均命中并检出违规
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("rule_check.toml");
        std::fs::write(
            &cfg_path,
            r#"
[rooms]
electrical_room_numbers = ["R512"]
cabinet_name_suffixes = ["SWG"]
"#,
        )
        .unwrap();
        let (cfg, warn) = load_room_rule_config_from_path(&cfg_path, false);
        assert!(warn.is_none());
        let custom_res = evaluate_rooms(
            &sem,
            &entries,
            Some(&["elec-b25".into(), "elec-031".into()]),
            &st,
            &cfg,
        );
        assert_eq!(custom_res.diagnostics.cabinets_matched, 1);
        assert_eq!(custom_res.diagnostics.electrical_rooms_matched, 1);
        assert_eq!(custom_res.results[0].rooms_checked, 1);
        assert_eq!(custom_res.results[0].violation_total, 1);
        assert_eq!(custom_res.results[1].rooms_checked, 1);
        assert_eq!(custom_res.results[1].violation_total, 1);

        // 3) 文件缺失 = 静默缺省；文件损坏 = 退回缺省并产生告警
        let (_, missing_warn) =
            load_room_rule_config_from_path(&tmp.path().join("nope.toml"), false);
        assert!(missing_warn.is_none());
        let bad_path = tmp.path().join("broken.toml");
        std::fs::write(&bad_path, "[rooms\ncabinet_name_suffixes = 123").unwrap();
        let (fallback_cfg, bad_warn) = load_room_rule_config_from_path(&bad_path, false);
        assert!(bad_warn.is_some());
        assert_eq!(fallback_cfg.cabinet_name_suffixes, vec!["RD", "DL", "TB"]);
    }

    #[test]
    fn equal_distance_wall_ties_and_entry_order_are_deterministic() {
        let sem = single_room("R512", 100, [0.0, 0.0, 0.0], [12_000.0, 8_000.0, 3_500.0]);
        let mut st = stub();
        st.names.insert(RefU64(1), "/1LHA-01-SWG".into());
        st.attrs.insert((RefU64(1), "FRONT_DIR"), "0 1 0".into());
        let entries_a = vec![
            item(1, "EQUI", [1000.0, 1000.0, 0.0], [1800.0, 1600.0, 2200.0]),
            item(20, "WALL", [0.0, 2500.0, 0.0], [12_000.0, 2700.0, 3500.0]),
            item(10, "WALL", [0.0, 2500.0, 0.0], [12_000.0, 2700.0, 3500.0]),
        ];
        let mut entries_b = entries_a.clone();
        entries_b.reverse();

        let cfg = RoomRuleConfig {
            electrical_room_numbers: vec!["R512".into()],
            cabinet_name_suffixes: vec!["SWG".into()],
            ..RoomRuleConfig::default()
        };
        let res_a = evaluate_rooms(&sem, &entries_a, Some(&["elec-b25".into()]), &st, &cfg);
        let res_b = evaluate_rooms(&sem, &entries_b, Some(&["elec-b25".into()]), &st, &cfg);
        let v_a = &res_a.results[0].violations[0];
        let v_b = &res_b.results[0].violations[0];
        assert_eq!(v_a.target_refnos, vec![RefU64(10).to_pdms_str()]);
        assert_eq!(v_a.target_refnos, v_b.target_refnos);
        assert_eq!(v_a.fingerprint, v_b.fingerprint);
    }
}
