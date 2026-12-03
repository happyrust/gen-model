//! 表驱动 BRAN 拓扑校验规则（S3 族，基于 [`super::bran::BranchChain`]，GitHub #174）。
//!
//! 已落地四条纯 BRAN 拓扑规则：
//!
//! - `hyd-007`（水工#7，GitHub #320）：相邻弯管（`ELBO` / `BEND`）间直管段最小距离（按外径对照表）；
//! - `hyd-002-3`（水工#2-3，GitHub #314）：两个管道环焊缝（`WELD`）净空距离 ≥ 100 mm；
//! - `layout-018`（布置#18，GitHub #189）：两个管道环焊缝净空距离 ≥ 100 mm（无焊缝时按 ATTA 护板公式回退）；
//! - `hyd-002-4`（水工#2-4，GitHub #315）：环焊缝与焊接在表面的焊缝净距 ＞ min(2×管道壁厚, 40) mm（外置 ATTA 管附件类型表）。
//!
//! 所有规则阈值、外径/壁厚对照表与 ATTA 管附件类型表均落在 [`BranRuleConfig`]（可序列化/反序列化，
//! 支持外置配置覆盖，不写死），新规则只需在 [`BRAN_RULES`] 表增加条目并在分发器补对应判定。
//!
//! 入口：`GET /api/v1/rule-check/bran/rules` 与 `GET /api/v1/rule-check/bran/run?refno=<bran>`。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::bran::{BranchChain, ChainElem, Dir, WeldKind};
use super::{MAX_VIOLATIONS_PER_RULE, UNIT};

/// 弯管类元件 noun（与水工#7 源表口径一致）。
const BEND_NOUNS: &[&str] = &["ELBO", "BEND"];

/// 浮点比较容差（mm），避免 `along_end - along_start` 舍入误差把恰好达标的项判为违规。
const MEASURE_EPS_MM: f64 = 1.0e-6;

/// 水工#7（#320）缺省外径 → 最小直管段对照表（单位 mm）。
/// 按 2025.06.11 规则校验表水工#7 原文逐项登记（含 `42.2 -> 45` 原表口径）。
pub const DEFAULT_BEND_STRAIGHT_RUN_TABLE: &[(f64, f64)] = &[
    (10.3, 35.0),
    (13.7, 35.0),
    (17.1, 35.0),
    (21.3, 40.0),
    (26.7, 45.0),
    (33.4, 55.0),
    (42.2, 45.0),
    (48.3, 110.0),
    (60.3, 100.0),
    (73.0, 140.0),
    (88.9, 155.0),
    (114.3, 220.0),
    (141.3, 220.0),
    (168.3, 300.0),
    (219.1, 400.0),
    (273.0, 1050.0),
    (323.8, 1050.0),
];

/// 水工#2-4（#315）缺省外径 → 管道壁厚对照表（ASME B36.10M STD/Sch40，单位 mm，可由外置配置覆盖）。
pub const DEFAULT_OD_WALL_THICKNESS_TABLE: &[(f64, f64)] = &[
    (10.3, 1.73),
    (13.7, 2.24),
    (17.1, 2.31),
    (21.3, 2.77),
    (26.7, 2.87),
    (33.4, 3.38),
    (42.2, 3.56),
    (48.3, 3.68),
    (60.3, 3.91),
    (73.0, 5.16),
    (88.9, 5.49),
    (114.3, 6.02),
    (141.3, 6.55),
    (168.3, 7.11),
    (219.1, 8.18),
    (273.0, 9.27),
    (323.8, 9.53),
];

/// 水工#2-3（#314）与布置#18（#189）缺省两管道环焊缝净空最小距离（mm）。
pub const DEFAULT_WELD_GAP_MIN_MM: f64 = 100.0;

/// 水工#2-4（#315）与布置#18（#189）表面焊缝/护板公式阈值封顶值（mm，两倍壁厚与 40 取小）。
pub const DEFAULT_SURFACE_WELD_GAP_CAP_MM: f64 = 40.0;

/// 水平/垂直管段判定的倾角分界值（度，#198/#201/#222/#225/#226：>85° 为立管/垂直段，<85° 为水平段）。
pub const DEFAULT_VERTICAL_ANGLE_DEG: f64 = 85.0;
/// 仪控#24（#222）仪表管线最小坡度（%）。
pub const DEFAULT_MIN_SLOPE_PERCENT: f64 = 2.0;
/// 仪控#25（#223）与 #30（#228）弯头侧支架最小距离（mm）。
pub const DEFAULT_BEND_SUPPORT_MIN_MM: f64 = 150.0;
/// 仪控#25（#223）弯头两侧至少一侧支架距弯心上限（mm）。
pub const DEFAULT_BEND_SUPPORT_NEAR_MAX_MM: f64 = 400.0;
/// 仪控#26（#224）首个仪表管支架距锚固点（CB/PF）最小/最大距离（mm）。
pub const DEFAULT_ANCHOR_FIRST_SUPPORT_MIN_MM: f64 = 1000.0;
pub const DEFAULT_ANCHOR_FIRST_SUPPORT_MAX_MM: f64 = 1600.0;
/// 仪控#27（#225）水平直管段最大支撑间距（mm）。
pub const DEFAULT_HORIZ_SUPPORT_MAX_SPAN_MM: f64 = 1200.0;
/// 仪控#28（#226）垂直直管段最大支撑间距（mm）。
pub const DEFAULT_VERT_SUPPORT_MAX_SPAN_MM: f64 = 1500.0;
/// 仪控#30（#228）连续弯曲仪表管 A+B+C 分界总长（mm）。
pub const DEFAULT_DOUBLE_BEND_SPAN_LIMIT_MM: f64 = 1000.0;

/// 外径匹配容差（mm）：缺省表的最小相邻管径间隔为 3.4 mm（10.3 ↔ 13.7），1.0 mm 足以吸收浮点/换算误差且不会串档。
pub const DEFAULT_OD_MATCH_TOL_MM: f64 = 1.0;

/// 缺省焊接表面型 ATTA 关键字（匹配 `SPREF`/`CATE`/`NAME`/`DTXR`，大小写不敏感；避免短双字母误命中常规英文词）。
pub const DEFAULT_WELDED_ATTA_KEYWORDS: &[&str] = &[
    "PAD", "LUG", "LEG", "ATTA/JQ", "/JQ", "TUSER", "WELD", "SHOE", "TRUNNION", "护板", "垫板",
    "支腿", "挡块", "补强",
];

/// 缺省非焊接型 ATTA 关键字（优先排除，避免管夹/抱箍/U 型螺栓误报表面焊缝）。
pub const DEFAULT_NON_WELDED_ATTA_KEYWORDS: &[&str] = &[
    "CLAMP",
    "UBOLT",
    "U-BOLT",
    "BOLT",
    "STRAP",
    "SLIDE",
    "SPRING",
    "管夹",
    "管卡",
    "抱箍",
    "U型螺栓",
];

/// 外径 → 最小直管段表项（可外置到配置文件）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BendStraightRunEntry {
    pub od_mm: f64,
    pub min_straight_mm: f64,
}

/// 仪控#29（#227）：按温度条件查弯头两侧支撑距离上下限（可外置配置覆盖）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TemperatureSupportLimitEntry {
    /// 适用温度上限（℃，升序查首个 `temp_c <= max_temp_c`）。
    pub max_temp_c: f64,
    pub min_mm: f64,
    pub max_mm: f64,
}

fn default_temp_bend_support_table() -> Vec<TemperatureSupportLimitEntry> {
    vec![
        TemperatureSupportLimitEntry {
            max_temp_c: 60.0,
            min_mm: 150.0,
            max_mm: 400.0,
        },
        TemperatureSupportLimitEntry {
            max_temp_c: 150.0,
            min_mm: 200.0,
            max_mm: 500.0,
        },
        TemperatureSupportLimitEntry {
            max_temp_c: 300.0,
            min_mm: 300.0,
            max_mm: 600.0,
        },
        TemperatureSupportLimitEntry {
            max_temp_c: 1000.0,
            min_mm: 400.0,
            max_mm: 800.0,
        },
    ]
}

/// 外径 → 管道壁厚表项（可外置到配置文件，供水工#2-4 计算 `min(2×壁厚, 40)`）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OdWallThicknessEntry {
    pub od_mm: f64,
    pub wall_thickness_mm: f64,
}

/// ATTA 管附件焊接类别（水工#2-4 / 布置#18 管附件类型表分类输出）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttaAttachmentClass {
    /// 焊接在管道表面的附件（护板、垫板、挡块、焊接支腿、补强板等）。
    WeldedSurface,
    /// 非焊接型附件（管夹、抱箍、U 型螺栓等，不产生表面焊缝）。
    NonWelded,
    /// 未命中任何规则项（默认保守跳过，避免无几何/注释类 ATTA 误报）。
    Unknown,
}

/// 可外置的 ATTA 管附件类型表（不写死在执行器中）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttaTypeTable {
    pub welded_keywords: Vec<String>,
    pub non_welded_keywords: Vec<String>,
    /// 若 ATTA 带可见 `SRTO` 护板几何或 `rpro_dthi` 垫板厚且未命中非焊接关键字，按焊接型识别。
    #[serde(default = "default_true")]
    pub treat_srto_pad_as_welded: bool,
    /// 未命中任何表项与几何信号时是否按焊接型处理（默认 `false`，保守不误报）。
    #[serde(default)]
    pub default_unknown_as_welded: bool,
}

fn default_true() -> bool {
    true
}

fn default_surface_weld_gap_cap_mm() -> f64 {
    DEFAULT_SURFACE_WELD_GAP_CAP_MM
}

fn default_vertical_angle_deg() -> f64 {
    DEFAULT_VERTICAL_ANGLE_DEG
}
fn default_min_slope_percent() -> f64 {
    DEFAULT_MIN_SLOPE_PERCENT
}
fn default_bend_support_min_mm() -> f64 {
    DEFAULT_BEND_SUPPORT_MIN_MM
}
fn default_bend_support_near_max_mm() -> f64 {
    DEFAULT_BEND_SUPPORT_NEAR_MAX_MM
}
fn default_anchor_first_support_min_mm() -> f64 {
    DEFAULT_ANCHOR_FIRST_SUPPORT_MIN_MM
}
fn default_anchor_first_support_max_mm() -> f64 {
    DEFAULT_ANCHOR_FIRST_SUPPORT_MAX_MM
}
fn default_horiz_support_max_span_mm() -> f64 {
    DEFAULT_HORIZ_SUPPORT_MAX_SPAN_MM
}
fn default_vert_support_max_span_mm() -> f64 {
    DEFAULT_VERT_SUPPORT_MAX_SPAN_MM
}
fn default_double_bend_span_limit_mm() -> f64 {
    DEFAULT_DOUBLE_BEND_SPAN_LIMIT_MM
}

fn default_od_wall_thickness_table() -> Vec<OdWallThicknessEntry> {
    DEFAULT_OD_WALL_THICKNESS_TABLE
        .iter()
        .map(|&(od_mm, wall_thickness_mm)| OdWallThicknessEntry {
            od_mm,
            wall_thickness_mm,
        })
        .collect()
}

impl Default for AttaTypeTable {
    fn default() -> Self {
        Self {
            welded_keywords: DEFAULT_WELDED_ATTA_KEYWORDS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            non_welded_keywords: DEFAULT_NON_WELDED_ATTA_KEYWORDS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            treat_srto_pad_as_welded: true,
            default_unknown_as_welded: false,
        }
    }
}

impl AttaTypeTable {
    /// 按外置管附件类型表判定一个 `ATTA` 是否为表面焊接附件。
    pub fn classify(&self, elem: &ChainElem) -> AttaAttachmentClass {
        if !elem.is_atta() {
            return AttaAttachmentClass::Unknown;
        }
        let haystack = [
            elem.spref_name.as_deref(),
            elem.cate_name.as_deref(),
            elem.name.as_deref(),
            elem.dtxr.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();

        if self
            .non_welded_keywords
            .iter()
            .filter(|k| !k.trim().is_empty())
            .any(|k| haystack.contains(&k.trim().to_ascii_uppercase()))
        {
            return AttaAttachmentClass::NonWelded;
        }
        if self
            .welded_keywords
            .iter()
            .filter(|k| !k.trim().is_empty())
            .any(|k| haystack.contains(&k.trim().to_ascii_uppercase()))
        {
            return AttaAttachmentClass::WeldedSurface;
        }
        if self.treat_srto_pad_as_welded && (elem.has_srto_pad || elem.rpro_dthi.is_some()) {
            return AttaAttachmentClass::WeldedSurface;
        }
        if self.default_unknown_as_welded {
            AttaAttachmentClass::WeldedSurface
        } else {
            AttaAttachmentClass::Unknown
        }
    }

    pub fn is_welded_surface(&self, elem: &ChainElem) -> bool {
        self.classify(elem) == AttaAttachmentClass::WeldedSurface
    }
}

/// BRAN 拓扑规则的可外置配置（阈值、外径/壁厚对照表与管附件类型表）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranRuleConfig {
    /// 水工#7（#320）：外径 → 相邻弯管间最小直管段对照表（mm）。
    pub bend_straight_run_table: Vec<BendStraightRunEntry>,
    /// 外径查表匹配容差（mm）。
    pub od_match_tol_mm: f64,
    /// 水工#2-3（#314）与布置#18（#189）：两个管道环焊缝最小净空距离（mm）。
    pub weld_gap_min_mm: f64,
    /// 水工#2-4（#315）与布置#18（#189）表面焊缝/护板公式阈值上限（mm，默认 40）。
    #[serde(default = "default_surface_weld_gap_cap_mm")]
    pub surface_weld_gap_cap_mm: f64,
    /// 水工#2-4（#315）：外径 → 管道壁厚对照表（mm）。
    #[serde(default = "default_od_wall_thickness_table")]
    pub od_wall_thickness_table: Vec<OdWallThicknessEntry>,
    /// 水工#2-4（#315）与布置#18（#189）：ATTA 管附件类型判定表。
    #[serde(default)]
    pub atta_type_table: AttaTypeTable,
    /// 立管/垂直段与水平段的倾角分界（度，默认 85°）。
    #[serde(default = "default_vertical_angle_deg")]
    pub vertical_angle_deg: f64,
    /// 仪控#24（#222）：仪表管线最小坡度（%，默认 2%）。
    #[serde(default = "default_min_slope_percent")]
    pub min_slope_percent: f64,
    /// 仪控#25（#223）与 #30（#228）：弯头两侧支架最小距离（mm，默认 150）。
    #[serde(default = "default_bend_support_min_mm")]
    pub bend_support_min_mm: f64,
    /// 仪控#25（#223）：弯头两侧至少一侧支架距弯心上限（mm，默认 400）。
    #[serde(default = "default_bend_support_near_max_mm")]
    pub bend_support_near_max_mm: f64,
    /// 仪控#26（#224）：首个支架距锚固点（CB/PF）距离下限/上限（mm，默认 1000..=1600）。
    #[serde(default = "default_anchor_first_support_min_mm")]
    pub anchor_first_support_min_mm: f64,
    #[serde(default = "default_anchor_first_support_max_mm")]
    pub anchor_first_support_max_mm: f64,
    /// 仪控#27（#225）：水平直管段最大支撑间距（mm，默认 1200）。
    #[serde(default = "default_horiz_support_max_span_mm")]
    pub horiz_support_max_span_mm: f64,
    /// 仪控#28（#226）：垂直直管段最大支撑间距（mm，默认 1500）。
    #[serde(default = "default_vert_support_max_span_mm")]
    pub vert_support_max_span_mm: f64,
    /// 仪控#30（#228）：连续弯曲仪表管 A+B+C 总长分界（mm，默认 1000）。
    #[serde(default = "default_double_bend_span_limit_mm")]
    pub double_bend_span_limit_mm: f64,
    /// 仪控#29（#227）：按温度条件查弯头两侧支撑距离上下限对照表。
    #[serde(default = "default_temp_bend_support_table")]
    pub temp_bend_support_table: Vec<TemperatureSupportLimitEntry>,
    /// 仪控#29（#227）：相连工艺 BRAN 温度（℃）；缺省时从链上成员 `DTXR`/`TEMP` 解析。
    #[serde(default)]
    pub process_temp_c: Option<f64>,
}

impl Default for BranRuleConfig {
    fn default() -> Self {
        Self {
            bend_straight_run_table: DEFAULT_BEND_STRAIGHT_RUN_TABLE
                .iter()
                .map(|&(od_mm, min_straight_mm)| BendStraightRunEntry {
                    od_mm,
                    min_straight_mm,
                })
                .collect(),
            od_match_tol_mm: DEFAULT_OD_MATCH_TOL_MM,
            weld_gap_min_mm: DEFAULT_WELD_GAP_MIN_MM,
            surface_weld_gap_cap_mm: DEFAULT_SURFACE_WELD_GAP_CAP_MM,
            od_wall_thickness_table: default_od_wall_thickness_table(),
            atta_type_table: AttaTypeTable::default(),
            vertical_angle_deg: DEFAULT_VERTICAL_ANGLE_DEG,
            min_slope_percent: DEFAULT_MIN_SLOPE_PERCENT,
            bend_support_min_mm: DEFAULT_BEND_SUPPORT_MIN_MM,
            bend_support_near_max_mm: DEFAULT_BEND_SUPPORT_NEAR_MAX_MM,
            anchor_first_support_min_mm: DEFAULT_ANCHOR_FIRST_SUPPORT_MIN_MM,
            anchor_first_support_max_mm: DEFAULT_ANCHOR_FIRST_SUPPORT_MAX_MM,
            horiz_support_max_span_mm: DEFAULT_HORIZ_SUPPORT_MAX_SPAN_MM,
            vert_support_max_span_mm: DEFAULT_VERT_SUPPORT_MAX_SPAN_MM,
            double_bend_span_limit_mm: DEFAULT_DOUBLE_BEND_SPAN_LIMIT_MM,
            temp_bend_support_table: default_temp_bend_support_table(),
            process_temp_c: None,
        }
    }
}

impl BranRuleConfig {
    /// 按管道外径在对照表中查找最接近的档位（偏差 ≤ `od_match_tol_mm`）；
    /// 表外外径返回 `None`（由调用方记入 warnings，不凭空猜值）。
    pub fn min_bend_straight_run(&self, od_mm: f64) -> Option<f64> {
        if !od_mm.is_finite() || od_mm <= 0.0 {
            return None;
        }
        let tol = self.od_match_tol_mm.max(0.0);
        self.bend_straight_run_table
            .iter()
            .filter(|e| e.od_mm.is_finite() && e.min_straight_mm.is_finite())
            .map(|e| ((e.od_mm - od_mm).abs(), e.min_straight_mm))
            .filter(|(diff, _)| *diff <= tol)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, min_mm)| min_mm)
    }

    /// 按管道外径查壁厚（mm，偏差 ≤ `od_match_tol_mm`）。
    pub fn wall_thickness_mm(&self, od_mm: f64) -> Option<f64> {
        if !od_mm.is_finite() || od_mm <= 0.0 {
            return None;
        }
        let tol = self.od_match_tol_mm.max(0.0);
        self.od_wall_thickness_table
            .iter()
            .filter(|e| {
                e.od_mm.is_finite() && e.wall_thickness_mm.is_finite() && e.wall_thickness_mm > 0.0
            })
            .map(|e| ((e.od_mm - od_mm).abs(), e.wall_thickness_mm))
            .filter(|(diff, _)| *diff <= tol)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, wt)| wt)
    }

    /// 计算表面焊缝净距阈值：`min(2 × 有效壁厚或护板厚度, surface_weld_gap_cap_mm)`。
    pub fn surface_weld_threshold_mm(
        &self,
        od_mm: Option<f64>,
        pad_height_mm: Option<f64>,
    ) -> Option<f64> {
        let cap = self.surface_weld_gap_cap_mm.max(0.0);
        let thickness = od_mm
            .and_then(|od| self.wall_thickness_mm(od))
            .or_else(|| pad_height_mm.filter(|h| h.is_finite() && *h > 0.0))?;
        Some((2.0 * thickness).min(cap))
    }
    /// 按温度条件查找弯头两侧支撑距离上下限（mm）。
    pub fn bend_support_bounds_for_temp(&self, temp_c: f64) -> Option<(f64, f64)> {
        if !temp_c.is_finite() || self.temp_bend_support_table.is_empty() {
            return None;
        }
        let mut sorted = self.temp_bend_support_table.clone();
        sorted.sort_by(|a, b| a.max_temp_c.total_cmp(&b.max_temp_c));
        sorted
            .iter()
            .find(|e| temp_c <= e.max_temp_c)
            .or_else(|| sorted.last())
            .map(|e| (e.min_mm, e.max_mm))
    }
}

// ---------------------------------------------------------------------------
// 表驱动规则目录
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranRuleKind {
    /// 水工#7（#320）：相邻弯管间直管段最小距离（按外径对照表）。
    AdjacentBendStraightRun,
    /// 水工#2-3（#314）：两个管道环焊缝净空距离。
    AdjacentWeldGap,
    /// 布置#18（#189）：两个管道环焊缝净空距离 ≥100 mm（无焊缝时按 ATTA 护板公式回退）。
    LayoutWeldGapWithAttaFallback,
    /// 水工#2-4（#315）：环焊缝与焊接在表面的焊缝净距 ＞ min(2×壁厚, 40) mm。
    RingToSurfaceWeldGap,
    /// 布置#14（#188）：在线流量仪表（INST，名含 SD/LD/MD）前后直管段前 5D 后 3D。
    InlineFlowMeterStraightRun5D3D,
    /// 布置#29（#198）：在线流量仪表（MD/LD/SD）不可装于自上而下流动的垂直管道。
    InlineFlowMeterNoDownwardVertical,
    /// 布置#36（#201）：检测阀门安装在立管上（标注为提醒级 `severity = "reminder"`）。
    VerticalPipeValveReminder,
    /// 仪控#24（#222）：根阀与传感器间仪表管线最小坡度 ≥2%（忽略“几”字形最后下行段）。
    InstrumentTubeMinSlope,
    /// 仪控#25（#223）：弯头两侧两个 SUPP 支架距弯心均 ≥150 mm 且至少一个 ≤400 mm。
    BendFlankingSupports,
    /// 仪控#26（#224）：首个仪表管 SUPP 支架与工艺管锚固点（CB/PF）距离 1000~1600 mm。
    AnchorToFirstSupportRange,
    /// 仪控#27（#225）：水平直管段（倾角 <85°）最大 SUPP 支撑间距 ≤1200 mm。
    HorizontalSupportMaxSpan,
    /// 仪控#28（#226）：垂直直管段（倾角 >85°）最大 SUPP 支撑间距 ≤1500 mm。
    VerticalSupportMaxSpan,
    /// 仪控#29（#227）：弯头两侧支撑距离要求（按工艺 BRAN 温度条件查表）。
    BendSupportByTemperature,
    /// 仪控#30（#228）：连续弯曲仪表管支架设置原则（A+B+C ≤1000 / >1000 + GL 支架）。
    DoubleBendSupportPrinciple,
    /// 仪控#33（#231）：通风热式质量流量计（编号 MD）前后直管段前 10D 后 5D（半自动标注）。
    ThermalMassFlowMeterStraightRun10D5D,
    /// 通风#17（#301）：风管连接位置前后尺寸与端点中心一致。
    HvacDuctJointConsistency,
    /// 通风#18（#302）：风管尾端无连接关系时应有盲板 CAP 或 MESH 风口。
    HvacDuctTailCapOrMesh,
    /// 通风#20（#303）：风管分支 BRCO 不得为 RSBRCO 且 DESPARAM[7] ≥ 100 mm。
    HvacBrcoChamfer100,
    /// 通风#21（#304）：矩形风管弯头 DESPARAM[9]=100 mm（圆管 DIAM 时 DESPARAM[9]=DESPARAM[3]）。
    HvacBendInnerRadius,
}

impl BranRuleKind {
    pub const fn unit(self) -> &'static str {
        match self {
            Self::InstrumentTubeMinSlope => "%",
            Self::InlineFlowMeterNoDownwardVertical
            | Self::VerticalPipeValveReminder
            | Self::HvacDuctTailCapOrMesh => "项",
            _ => UNIT,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct BranRuleSpec {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub kind: BranRuleKind,
}

/// 内置 BRAN 拓扑规则表：新增同类规则在此追加一行。
pub static BRAN_RULES: &[BranRuleSpec] = &[
    BranRuleSpec {
        id: "hyd-007",
        issue: 320,
        discipline: "水工",
        title: "相邻弯管间直管段最小距离（按管道外径）",
        requirement: "按外径对照表 mm",
        kind: BranRuleKind::AdjacentBendStraightRun,
    },
    BranRuleSpec {
        id: "hyd-002-3",
        issue: 314,
        discipline: "水工",
        title: "两个管道环焊缝净空距离",
        requirement: "≥100 mm",
        kind: BranRuleKind::AdjacentWeldGap,
    },
    BranRuleSpec {
        id: "layout-018",
        issue: 189,
        discipline: "布置",
        title: "两个管道环焊缝净空距离",
        requirement: "≥100 mm（无焊缝按 ATTA 护板公式与 40 取小）",
        kind: BranRuleKind::LayoutWeldGapWithAttaFallback,
    },
    BranRuleSpec {
        id: "hyd-002-4",
        issue: 315,
        discipline: "水工",
        title: "环焊缝与焊接在表面的焊缝净距",
        requirement: "＞两倍管道壁厚或 40，取较小值 mm",
        kind: BranRuleKind::RingToSurfaceWeldGap,
    },
    BranRuleSpec {
        id: "layout-014",
        issue: 188,
        discipline: "布置",
        title: "在线流量仪表前后直管段最小长度",
        requirement: "前5D后3D（D=公称外径） mm",
        kind: BranRuleKind::InlineFlowMeterStraightRun5D3D,
    },
    BranRuleSpec {
        id: "layout-029",
        issue: 198,
        discipline: "布置",
        title: "在线流量仪表（MD/LD/SD）介质流向要求",
        requirement: "不可装于自上而下流动的垂直管道",
        kind: BranRuleKind::InlineFlowMeterNoDownwardVertical,
    },
    BranRuleSpec {
        id: "layout-036",
        issue: 201,
        discipline: "布置",
        title: "检测阀门安装在立管上",
        requirement: "检测到标注为提醒",
        kind: BranRuleKind::VerticalPipeValveReminder,
    },
    BranRuleSpec {
        id: "inst-024",
        issue: 222,
        discipline: "仪控",
        title: "根阀与传感器间仪表管线最小坡度",
        requirement: "≥2%（忽略“几”字形最后下行段）",
        kind: BranRuleKind::InstrumentTubeMinSlope,
    },
    BranRuleSpec {
        id: "inst-025",
        issue: 223,
        discipline: "仪控",
        title: "弯头两侧两个支架距弯头中心的距离",
        requirement: "均≥150mm，且至少一个≤400mm",
        kind: BranRuleKind::BendFlankingSupports,
    },
    BranRuleSpec {
        id: "inst-026",
        issue: 224,
        discipline: "仪控",
        title: "首个仪表管支架与工艺管锚固点（CB/PF）的距离范围",
        requirement: "1000~1600 mm",
        kind: BranRuleKind::AnchorToFirstSupportRange,
    },
    BranRuleSpec {
        id: "inst-027",
        issue: 225,
        discipline: "仪控",
        title: "水平直管段最大支撑距离（坡度<85° 算水平）",
        requirement: "≤1200 mm",
        kind: BranRuleKind::HorizontalSupportMaxSpan,
    },
    BranRuleSpec {
        id: "inst-028",
        issue: 226,
        discipline: "仪控",
        title: "垂直（>85°）直管段最大支撑距离",
        requirement: "≤1500 mm",
        kind: BranRuleKind::VerticalSupportMaxSpan,
    },
    BranRuleSpec {
        id: "inst-029",
        issue: 227,
        discipline: "仪控",
        title: "弯头两侧的支撑距离要求（按温度条件）",
        requirement: "按相连工艺管温度查支撑距离阶梯表 mm",
        kind: BranRuleKind::BendSupportByTemperature,
    },
    BranRuleSpec {
        id: "inst-030",
        issue: 228,
        discipline: "仪控",
        title: "连续弯曲仪表管支架设置原则",
        requirement: "A+B+C≤1000 则 C 段不设且 A、B 均>150；>1000 则 C 段设一 GL 支架",
        kind: BranRuleKind::DoubleBendSupportPrinciple,
    },
    BranRuleSpec {
        id: "inst-033",
        issue: 231,
        discipline: "仪控",
        title: "通风热式质量流量计（编号 MD）前后直管段最小长度",
        requirement: "前10D后5D（半自动复核标注）",
        kind: BranRuleKind::ThermalMassFlowMeterStraightRun10D5D,
    },
    BranRuleSpec {
        id: "hvac-017",
        issue: 301,
        discipline: "通风",
        title: "风管连接位置前后尺寸、中心点一致",
        requirement: "两风管长宽一致、连接端点同位置",
        kind: BranRuleKind::HvacDuctJointConsistency,
    },
    BranRuleSpec {
        id: "hvac-018",
        issue: 302,
        discipline: "通风",
        title: "风管尾端应有盲板或 MESH 风口",
        requirement: "尾端无连接关系时末端须为 CAP 或 MESH",
        kind: BranRuleKind::HvacDuctTailCapOrMesh,
    },
    BranRuleSpec {
        id: "hvac-020",
        issue: 303,
        discipline: "通风",
        title: "风管分支处顺气流方向 100mm 导角",
        requirement: "BRCO 不得为 RSBRCO，且 DESPARAM[7] ≥ 100 mm",
        kind: BranRuleKind::HvacBrcoChamfer100,
    },
    BranRuleSpec {
        id: "hvac-021",
        issue: 304,
        discipline: "通风",
        title: "矩形风管弯头内径",
        requirement: "矩形风管 DESPARAM[9]=100 mm（圆管 DIAM 时 =DESPARAM[3]）",
        kind: BranRuleKind::HvacBendInnerRadius,
    },
];

/// `GET /api/v1/rule-check/bran/rules` 的目录行。
#[derive(Debug, Serialize)]
pub struct BranRuleCatalogRow {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub unit: &'static str,
}

pub fn bran_rules_catalog() -> Vec<BranRuleCatalogRow> {
    BRAN_RULES
        .iter()
        .map(|r| BranRuleCatalogRow {
            id: r.id,
            issue: r.issue,
            discipline: r.discipline,
            title: r.title,
            requirement: r.requirement,
            unit: r.kind.unit(),
        })
        .collect()
}

/// 按 id 选规则；`None` 或空切片 = 全部内置 BRAN 规则。未知 id 单独返回进 warnings。
pub fn select_bran_rules(ids: Option<&[String]>) -> (Vec<&'static BranRuleSpec>, Vec<String>) {
    let Some(ids) = ids.filter(|ids| !ids.is_empty()) else {
        return (BRAN_RULES.iter().collect(), Vec::new());
    };
    let mut rules = Vec::new();
    let mut unknown = Vec::new();
    for id in ids {
        match BRAN_RULES.iter().find(|r| r.id == id) {
            Some(rule) => rules.push(rule),
            None => unknown.push(id.clone()),
        }
    }
    (rules, unknown)
}

// ---------------------------------------------------------------------------
// 响应 JSON（含模型高亮定位 refno 列表）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct BranElemRefJson {
    pub refno: String,
    pub noun: String,
    pub order: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weld_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weld_kind: Option<WeldKind>,
}

impl BranElemRefJson {
    fn from_elem(elem: &ChainElem) -> Self {
        Self {
            refno: elem.refno.clone(),
            noun: elem.noun.clone(),
            order: elem.order,
            weld_number: elem.weld_number.clone(),
            weld_kind: elem.weld_kind(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BranViolationJson {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
    pub source: BranElemRefJson,
    pub target: BranElemRefJson,
    pub measured_mm: f64,
    pub threshold_mm: f64,
    /// `measured_mm - threshold_mm`：负值为缺口量。
    pub margin_mm: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside_diameter_mm: Option<f64>,
    /// 附加级别标注（缺省 `None` 为违规；提醒类规则如 #201 为 `"reminder"`，半自动复核如 #231 为 `"semi_auto"`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub severity: Option<&'static str>,
    /// 供前端模型高亮定位的真实构件 refno 列表（排除 `~` 隐式管身）。
    pub highlight_refnos: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct BranRuleResultJson {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub unit: &'static str,
    /// 本规则实际核对的相邻对数。
    pub checked_pairs: usize,
    pub violation_total: usize,
    pub violations: Vec<BranViolationJson>,
    pub truncated: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct BranRuleCheckResponse {
    pub branch_refno: String,
    pub flow_direction: Option<String>,
    pub elem_count: usize,
    pub rules_run: usize,
    pub results: Vec<BranRuleResultJson>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// 规则执行器
// ---------------------------------------------------------------------------

fn is_bend(elem: &ChainElem) -> bool {
    !elem.implicit && BEND_NOUNS.contains(&elem.noun.as_str())
}

fn push_real_refno(out: &mut Vec<String>, elem: &ChainElem) {
    if !elem.implicit {
        if !out.iter().any(|r| r == &elem.refno) {
            out.push(elem.refno.clone());
        }
        return;
    }
    // 隐含直管（TUBI）的合成键为 `<上游实件>~<下游实件>`（两端可能含 HEAD/TAIL 占位）：
    // 拆出真实的构件 refno 供三维视口定位高亮。
    for part in elem.refno.split('~').map(str::trim).filter(|s| !s.is_empty()) {
        if (part.contains('_') || part.contains('/')) && !out.iter().any(|r| r == part) {
            out.push(part.to_string());
        }
    }
}

/// 在一对相邻弯管 `(idx_a, idx_b)` 间取有效管道外径：优先取中间直管段，其次取两弯管自身。
fn resolve_pair_od_mm(chain: &BranchChain, idx_a: usize, idx_b: usize) -> Option<f64> {
    for elem in &chain.elems[idx_a + 1..idx_b] {
        if elem.is_straight()
            && let Some(od) = elem.outside_diameter_mm
        {
            return Some(od);
        }
    }
    chain.elems[idx_a]
        .outside_diameter_mm
        .or(chain.elems[idx_b].outside_diameter_mm)
}

fn evaluate_adjacent_bend_straight_run(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();
    let mut warnings = Vec::new();

    for (idx_a, elem_a) in chain.elems.iter().enumerate() {
        if !is_bend(elem_a) {
            continue;
        }
        let (straight_mm, next_idx) = chain.run_boundary(idx_a, Dir::Downstream);
        let Some(idx_b) = next_idx else {
            continue;
        };
        let elem_b = &chain.elems[idx_b];
        if !is_bend(elem_b) {
            continue;
        }
        let Some(od_mm) = resolve_pair_od_mm(chain, idx_a, idx_b) else {
            warnings.push(format!(
                "相邻弯管 {} ↔ {} 缺少管道外径，跳过外径表判定",
                elem_a.refno, elem_b.refno
            ));
            continue;
        };
        let Some(threshold_mm) = config.min_bend_straight_run(od_mm) else {
            warnings.push(format!(
                "相邻弯管 {} ↔ {} 外径 {:.1} mm 不在对照表范围（容差 ±{:.1} mm）内，跳过判定",
                elem_a.refno, elem_b.refno, od_mm, config.od_match_tol_mm
            ));
            continue;
        };
        checked_pairs += 1;
        if straight_mm + MEASURE_EPS_MM >= threshold_mm {
            continue;
        }
        let mut highlight_refnos = Vec::new();
        push_real_refno(&mut highlight_refnos, elem_a);
        for mid in &chain.elems[idx_a + 1..idx_b] {
            if mid.is_straight() {
                push_real_refno(&mut highlight_refnos, mid);
            }
        }
        push_real_refno(&mut highlight_refnos, elem_b);
        let margin_mm = straight_mm - threshold_mm;
        violations.push(BranViolationJson {
            fingerprint: String::new(),
            source: BranElemRefJson::from_elem(elem_a),
            target: BranElemRefJson::from_elem(elem_b),
            measured_mm: straight_mm,
            threshold_mm,
            margin_mm,
            outside_diameter_mm: Some(od_mm),
            severity: None,
            highlight_refnos,
            detail: format!(
                "相邻弯管 {} ↔ {}（OD {:.1} mm）间直管段 {:.1} mm < 规范最小 {:.1} mm（差 {:.1} mm）",
                elem_a.refno, elem_b.refno, od_mm, straight_mm, threshold_mm, -margin_mm
            ),
        });
    }

    finalize_result(rule, checked_pairs, violations, warnings)
}

fn weld_kind_label(kind: WeldKind) -> &'static str {
    match kind {
        WeldKind::Field => "现场焊",
        WeldKind::Shop => "车间焊",
        WeldKind::Adjust => "调整焊",
    }
}

fn evaluate_adjacent_weld_gap(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let welds = chain.welds();
    let gaps = chain.weld_gaps();
    let threshold_mm = config.weld_gap_min_mm;
    let mut violations = Vec::new();

    for (pair_idx, gap) in gaps.iter().enumerate() {
        let weld_a = &welds[pair_idx];
        let weld_b = &welds[pair_idx + 1];
        if gap.gap_mm + MEASURE_EPS_MM >= threshold_mm {
            continue;
        }
        let elem_a = &chain.elems[gap.index_a];
        let elem_b = &chain.elems[gap.index_b];
        let mut highlight_refnos = Vec::new();
        push_real_refno(&mut highlight_refnos, elem_a);
        push_real_refno(&mut highlight_refnos, elem_b);
        let margin_mm = gap.gap_mm - threshold_mm;
        let label_a = weld_a
            .weld_number
            .as_deref()
            .unwrap_or(weld_a.refno.as_str());
        let label_b = weld_b
            .weld_number
            .as_deref()
            .unwrap_or(weld_b.refno.as_str());
        violations.push(BranViolationJson {
            fingerprint: String::new(),
            source: BranElemRefJson::from_elem(elem_a),
            target: BranElemRefJson::from_elem(elem_b),
            measured_mm: gap.gap_mm,
            threshold_mm,
            margin_mm,
            outside_diameter_mm: None,
            severity: None,
            highlight_refnos,
            detail: format!(
                "相邻环焊缝 {}（{}）↔ {}（{}）净空 {:.1} mm < 规范最小 {:.1} mm（差 {:.1} mm）",
                label_a,
                weld_kind_label(weld_a.kind),
                label_b,
                weld_kind_label(weld_b.kind),
                gap.gap_mm,
                threshold_mm,
                -margin_mm
            ),
        });
    }

    finalize_result(rule, gaps.len(), violations, Vec::new())
}

/// 在链上解析某成员邻近的有效管道外径（优先自身，其次最近上游/下游成员）。
fn resolve_local_od_mm(chain: &BranchChain, idx: usize) -> Option<f64> {
    if let Some(od) = chain.elems[idx].outside_diameter_mm {
        return Some(od);
    }
    let len = chain.elems.len();
    for step in 1..len {
        if let Some(up) = idx.checked_sub(step)
            && let Some(od) = chain.elems[up].outside_diameter_mm
        {
            return Some(od);
        }
        if idx + step < len
            && let Some(od) = chain.elems[idx + step].outside_diameter_mm
        {
            return Some(od);
        }
    }
    None
}

/// ATTA 护板表面焊缝边缘相对 `POS` 的沿轴外扩量：`护板宽 / 2 + 护板高`。
fn atta_pad_offset_mm(elem: &ChainElem) -> f64 {
    elem.pad_width_mm.unwrap_or(0.0) / 2.0 + elem.pad_height_mm.unwrap_or(0.0)
}

/// 环焊缝与表面焊缝（焊接型 ATTA 护板边缘）净距判定：
/// - 链上存在显式 `WELD` 时，逐个焊接型 ATTA 核对其最近上游/下游 `WELD`；
/// - 链上无显式 `WELD` 时，回退核对最近上游/下游管件端口（或分支首/末端），套用 `POS - 护板宽/2 - 护板高`。
fn evaluate_atta_surface_weld_pairs(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
    strict_gt: bool,
) -> BranRuleResultJson {
    let welds = chain.welds();
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();
    let mut warnings = Vec::new();

    for (atta_idx, atta) in chain.elems.iter().enumerate() {
        if !atta.is_atta() || !config.atta_type_table.is_welded_surface(atta) {
            continue;
        }
        let od_mm = resolve_local_od_mm(chain, atta_idx);
        let threshold_mm = match config.surface_weld_threshold_mm(od_mm, atta.pad_height_mm) {
            Some(t) => t,
            None if !strict_gt => config.surface_weld_gap_cap_mm.max(0.0),
            None => {
                warnings.push(format!(
                    "焊接型 ATTA {} 缺少可查表的管道外径与护板厚度，跳过表面焊缝净距判定",
                    atta.refno
                ));
                continue;
            }
        };
        let pad_offset = atta_pad_offset_mm(atta);
        let mut anchors: Vec<(usize, f64, &'static str)> = Vec::new();

        if !welds.is_empty() {
            if let Some(up_w) = welds.iter().rev().find(|w| w.index < atta_idx) {
                anchors.push((up_w.index, up_w.along_mm, "上游环焊缝"));
            }
            if let Some(dn_w) = welds.iter().find(|w| w.index > atta_idx) {
                anchors.push((dn_w.index, dn_w.along_mm, "下游环焊缝"));
            }
        } else {
            let (_, up_boundary) = chain.run_boundary(atta_idx, Dir::Upstream);
            if let Some(up_idx) = up_boundary {
                anchors.push((up_idx, chain.elems[up_idx].along_end_mm, "上游管件端口"));
            } else if atta.along_start_mm > 1.0e-3 {
                anchors.push((0, 0.0, "分支首端"));
            }

            let (_, dn_boundary) = chain.run_boundary(atta_idx, Dir::Downstream);
            if let Some(dn_idx) = dn_boundary {
                anchors.push((dn_idx, chain.elems[dn_idx].along_start_mm, "下游管件端口"));
            } else if (chain.total_length_mm - atta.along_start_mm) > 1.0e-3 {
                let last_idx = chain.elems.len() - 1;
                anchors.push((last_idx, chain.total_length_mm, "分支末端"));
            }
        }

        for (anchor_idx, anchor_along, anchor_desc) in anchors {
            let raw_dist = (atta.along_start_mm - anchor_along).abs();
            let measured_mm = (raw_dist - pad_offset).max(0.0);
            checked_pairs += 1;
            let pass = if strict_gt {
                measured_mm > threshold_mm + MEASURE_EPS_MM
            } else {
                measured_mm + MEASURE_EPS_MM >= threshold_mm
            };
            if pass {
                continue;
            }
            let anchor_elem = &chain.elems[anchor_idx];
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, anchor_elem);
            push_real_refno(&mut highlight_refnos, atta);
            let margin_mm = measured_mm - threshold_mm;
            let op_text = if strict_gt { "≤" } else { "<" };
            let cmp_req = if strict_gt { "＞" } else { "≥" };
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(anchor_elem),
                target: BranElemRefJson::from_elem(atta),
                measured_mm,
                threshold_mm,
                margin_mm,
                outside_diameter_mm: od_mm,
                severity: None,
                highlight_refnos,
                detail: format!(
                    "{} {} ↔ 焊接附件 {} 表面焊缝净距 {:.1} mm {} 规范{cmp_req}{:.1} mm（沿轴 {:.1} mm，护板扣减 {:.1} mm）",
                    anchor_desc,
                    anchor_elem.refno,
                    atta.refno,
                    measured_mm,
                    op_text,
                    threshold_mm,
                    raw_dist,
                    pad_offset
                ),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, warnings)
}

/// 布置#18（#189）：存在 ≥2 处环焊缝时按相邻环焊缝 ≥100 mm 校验；无焊缝（<2 处）时按 ATTA 护板公式回退。
fn evaluate_layout_weld_gap_with_atta_fallback(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    if chain.welds().len() >= 2 {
        evaluate_adjacent_weld_gap(rule, chain, config)
    } else {
        evaluate_atta_surface_weld_pairs(rule, chain, config, false)
    }
}

fn elem_text_upper(elem: &ChainElem) -> String {
    [
        elem.name.as_deref(),
        elem.spref_name.as_deref(),
        elem.cate_name.as_deref(),
        elem.dtxr.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
    .to_ascii_uppercase()
}

/// 检查大写文本中是否含非字母边界的编码（如 `GL01`/`-GL`/`/CB`/`PF-2` 命中，而 `ANGLE`/`GLOBAL` 不误命中）。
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

fn is_supp_atta(elem: &ChainElem) -> bool {
    elem.is_atta() && elem_text_upper(elem).contains("SUPP")
}

fn is_gl_supp_atta(elem: &ChainElem) -> bool {
    is_supp_atta(elem) && has_delimited_code(&elem_text_upper(elem), "GL")
}

fn is_anchor_cb_pf_atta(elem: &ChainElem) -> bool {
    if !elem.is_atta() {
        return false;
    }
    let text = elem_text_upper(elem);
    has_delimited_code(&text, "CB") || has_delimited_code(&text, "PF")
}

fn is_inline_flow_meter(elem: &ChainElem, nouns: &[&str], keywords: &[&str]) -> bool {
    if elem.implicit || !nouns.contains(&elem.noun.as_str()) {
        return false;
    }
    let name = elem.name.as_deref().unwrap_or("").to_ascii_uppercase();
    let spref = elem
        .spref_name
        .as_deref()
        .unwrap_or("")
        .to_ascii_uppercase();
    keywords.iter().any(|kw| {
        let ku = kw.to_ascii_uppercase();
        has_delimited_code(&name, &ku) || has_delimited_code(&spref, &ku)
    })
}

fn is_backward_flow(chain: &BranchChain) -> bool {
    chain.flow_direction.as_deref().is_some_and(|f| {
        matches!(
            f.trim().to_ascii_uppercase().as_str(),
            "BACK" | "BACKWARD" | "BWD"
        )
    })
}

/// 沿链从 `idx` 附近解析局部管段向量 `(dx, dy, dz)`（mm）：优先元件自身非零向量，缺省取紧邻直管段。
fn local_pipe_vector(chain: &BranchChain, idx: usize) -> Option<(f64, f64, f64)> {
    let elem = &chain.elems[idx];
    if elem.length_mm > 1.0e-3 {
        let d = elem.end - elem.start;
        return Some((d.x as f64, d.y as f64, d.z as f64));
    }
    for step in 1..chain.elems.len() {
        if let Some(up) = idx.checked_sub(step) {
            let e = &chain.elems[up];
            if e.is_straight() && e.length_mm > 1.0e-3 {
                let d = e.end - e.start;
                return Some((d.x as f64, d.y as f64, d.z as f64));
            }
            if !e.is_pass_through() {
                break;
            }
        }
    }
    for dn in (idx + 1)..chain.elems.len() {
        let e = &chain.elems[dn];
        if e.is_straight() && e.length_mm > 1.0e-3 {
            let d = e.end - e.start;
            return Some((d.x as f64, d.y as f64, d.z as f64));
        }
        if !e.is_pass_through() {
            break;
        }
    }
    None
}

/// 向量相对水平面的倾角（度，落在 `[0, 90]`）。
fn angle_from_horizontal_deg(dx: f64, dy: f64, dz: f64) -> f64 {
    let horiz = dx.hypot(dy);
    dz.abs().atan2(horiz).to_degrees()
}

/// 在线流量仪表前后直管段校验（#188 前 5D 后 3D / #231 热式质量流量计前 10D 后 5D）。
fn evaluate_flow_meter_straight_run(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    nouns: &[&str],
    keywords: &[&str],
    up_mult: f64,
    down_mult: f64,
    severity: Option<&'static str>,
) -> BranRuleResultJson {
    let backward = is_backward_flow(chain);
    let up_dir = if backward {
        Dir::Downstream
    } else {
        Dir::Upstream
    };
    let dn_dir = if backward {
        Dir::Upstream
    } else {
        Dir::Downstream
    };

    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();
    let mut warnings = Vec::new();

    for (idx, elem) in chain.elems.iter().enumerate() {
        if !is_inline_flow_meter(elem, nouns, keywords) {
            continue;
        }
        let Some(od_mm) = resolve_local_od_mm(chain, idx) else {
            warnings.push(format!(
                "流量仪表 {} 缺少公称外径 D，跳过直管段倍数校验",
                elem.refno
            ));
            continue;
        };
        let (up_len, up_bound) = chain.run_boundary(idx, up_dir);
        let (dn_len, dn_bound) = chain.run_boundary(idx, dn_dir);
        let up_req = up_mult * od_mm;
        let dn_req = down_mult * od_mm;

        checked_pairs += 1;
        if up_len + MEASURE_EPS_MM < up_req {
            let target_elem = up_bound.map(|i| &chain.elems[i]).unwrap_or(elem);
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, elem);
            push_real_refno(&mut highlight_refnos, target_elem);
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(elem),
                target: BranElemRefJson::from_elem(target_elem),
                measured_mm: up_len,
                threshold_mm: up_req,
                margin_mm: up_len - up_req,
                outside_diameter_mm: Some(od_mm),
                severity,
                highlight_refnos,
                detail: format!(
                    "流量仪表 {} 前直管段 {:.1} mm < 规范前{:.0}D（{:.1} mm，D={:.1} mm）",
                    elem.refno, up_len, up_mult, up_req, od_mm
                ),
            });
        }

        checked_pairs += 1;
        if dn_len + MEASURE_EPS_MM < dn_req {
            let target_elem = dn_bound.map(|i| &chain.elems[i]).unwrap_or(elem);
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, elem);
            push_real_refno(&mut highlight_refnos, target_elem);
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(elem),
                target: BranElemRefJson::from_elem(target_elem),
                measured_mm: dn_len,
                threshold_mm: dn_req,
                margin_mm: dn_len - dn_req,
                outside_diameter_mm: Some(od_mm),
                severity,
                highlight_refnos,
                detail: format!(
                    "流量仪表 {} 后直管段 {:.1} mm < 规范后{:.0}D（{:.1} mm，D={:.1} mm）",
                    elem.refno, dn_len, down_mult, dn_req, od_mm
                ),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, warnings)
}

/// 布置#29（#198）：在线流量仪表（MD/LD/SD）不可装于自上而下流动的垂直管道。
fn evaluate_flow_meter_no_downward_vertical(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let backward = is_backward_flow(chain);
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for (idx, elem) in chain.elems.iter().enumerate() {
        if !is_inline_flow_meter(elem, &["INST"], &["SD", "LD", "MD"]) {
            continue;
        }
        let Some((dx, dy, dz_raw)) = local_pipe_vector(chain, idx) else {
            continue;
        };
        let dz = if backward { -dz_raw } else { dz_raw };
        let angle = angle_from_horizontal_deg(dx, dy, dz);
        checked_pairs += 1;
        if angle > config.vertical_angle_deg && dz < -MEASURE_EPS_MM {
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, elem);
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(elem),
                target: BranElemRefJson::from_elem(elem),
                measured_mm: angle,
                threshold_mm: config.vertical_angle_deg,
                margin_mm: config.vertical_angle_deg - angle,
                outside_diameter_mm: resolve_local_od_mm(chain, idx),
                severity: None,
                highlight_refnos,
                detail: format!(
                    "在线流量仪表 {} 装于自上而下流动的垂直管段（倾角 {:.1}° > {:.1}°，沿流向 ΔZ={:.1} mm）",
                    elem.refno, angle, config.vertical_angle_deg, dz
                ),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

/// 布置#36（#201）：检测阀门安装在立管上（标注为提醒级 `severity = Some("reminder")`）。
fn evaluate_vertical_pipe_valve_reminder(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for (idx, elem) in chain.elems.iter().enumerate() {
        if elem.implicit || elem.noun != "VALV" {
            continue;
        }
        let Some((dx, dy, dz)) = local_pipe_vector(chain, idx) else {
            continue;
        };
        let angle = angle_from_horizontal_deg(dx, dy, dz);
        checked_pairs += 1;
        if angle > config.vertical_angle_deg {
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, elem);
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(elem),
                target: BranElemRefJson::from_elem(elem),
                measured_mm: angle,
                threshold_mm: config.vertical_angle_deg,
                margin_mm: config.vertical_angle_deg - angle,
                outside_diameter_mm: resolve_local_od_mm(chain, idx),
                severity: Some("reminder"),
                highlight_refnos,
                detail: format!(
                    "【提醒】阀门 {} 安装在立管上（管段倾角 {:.1}° > {:.1}°）",
                    elem.refno, angle, config.vertical_angle_deg
                ),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

struct StraightRunSpan {
    first_elem_idx: usize,
    last_elem_idx: usize,
    dz_mm: f64,
    horiz_mm: f64,
    angle_deg: f64,
    supp_indices: Vec<usize>,
}

/// 把链按非直段管件切分为连续直管段（跨零长穿过件），并收集每段内的 `SUPP` ATTA。
fn collect_straight_runs(chain: &BranchChain) -> Vec<StraightRunSpan> {
    let mut runs = Vec::new();
    let mut cur_first_straight: Option<usize> = None;
    let mut cur_last_straight: Option<usize> = None;
    let mut cur_supps: Vec<usize> = Vec::new();

    let flush = |first: &mut Option<usize>,
                 last: &mut Option<usize>,
                 supps: &mut Vec<usize>,
                 out: &mut Vec<StraightRunSpan>| {
        if let (Some(f), Some(l)) = (*first, *last) {
            let p0 = chain.elems[f].start;
            let p1 = chain.elems[l].end;
            let dx = (p1.x - p0.x) as f64;
            let dy = (p1.y - p0.y) as f64;
            let dz = (p1.z - p0.z) as f64;
            let horiz = dx.hypot(dy);
            if horiz.hypot(dz) > 1.0e-3 {
                out.push(StraightRunSpan {
                    first_elem_idx: f,
                    last_elem_idx: l,
                    dz_mm: dz,
                    horiz_mm: horiz,
                    angle_deg: angle_from_horizontal_deg(dx, dy, dz),
                    supp_indices: std::mem::take(supps),
                });
            }
        }
        *first = None;
        *last = None;
        supps.clear();
    };

    for (idx, elem) in chain.elems.iter().enumerate() {
        if elem.is_pass_through() {
            if is_supp_atta(elem) {
                cur_supps.push(idx);
            }
            continue;
        }
        if elem.is_straight() {
            if cur_first_straight.is_none() {
                cur_first_straight = Some(idx);
            }
            cur_last_straight = Some(idx);
        } else {
            flush(
                &mut cur_first_straight,
                &mut cur_last_straight,
                &mut cur_supps,
                &mut runs,
            );
        }
    }
    flush(
        &mut cur_first_straight,
        &mut cur_last_straight,
        &mut cur_supps,
        &mut runs,
    );
    runs
}

/// 仪控#24（#222）：根阀与传感器间仪表管线最小坡度 ≥2%（忽略“几”字形最后下行段）。
fn evaluate_instrument_tube_min_slope(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let runs = collect_straight_runs(chain);
    // “几”字形判定：存在先升后降形态时，最后一段下行段（dz < -1 mm 且其后不再上升）豁免。
    let first_rise = runs.iter().position(|r| r.dz_mm > 1.0);
    let last_rise = runs.iter().rposition(|r| r.dz_mm > 1.0);
    let last_descent = runs.iter().rposition(|r| r.dz_mm < -1.0);
    let ignored_final_downleg = match (first_rise, last_rise, last_descent) {
        (Some(_), Some(lr), Some(ld)) if ld > lr => Some(ld),
        _ => None,
    };

    let min_slope = config.min_slope_percent;
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for (run_idx, run) in runs.iter().enumerate() {
        if Some(run_idx) == ignored_final_downleg {
            continue;
        }
        if run.angle_deg > config.vertical_angle_deg || run.horiz_mm <= 1.0e-3 {
            continue;
        }
        let slope_pct = (run.dz_mm.abs() / run.horiz_mm) * 100.0;
        checked_pairs += 1;
        if slope_pct + MEASURE_EPS_MM >= min_slope {
            continue;
        }
        let src_elem = &chain.elems[run.first_elem_idx];
        let tgt_elem = &chain.elems[run.last_elem_idx];
        let mut highlight_refnos = Vec::new();
        push_real_refno(&mut highlight_refnos, src_elem);
        push_real_refno(&mut highlight_refnos, tgt_elem);
        if highlight_refnos.is_empty() {
            highlight_refnos.push(chain.branch_refno.to_string());
        }
        violations.push(BranViolationJson {
            fingerprint: String::new(),
            source: BranElemRefJson::from_elem(src_elem),
            target: BranElemRefJson::from_elem(tgt_elem),
            measured_mm: slope_pct,
            threshold_mm: min_slope,
            margin_mm: slope_pct - min_slope,
            outside_diameter_mm: resolve_local_od_mm(chain, run.first_elem_idx),
            severity: None,
            highlight_refnos,
            detail: format!(
                "仪表管直段 {}..{} 坡度 {:.2}% < 规范最小 {:.1}%（ΔZ={:.1} mm，水平投影 {:.1} mm）",
                src_elem.refno, tgt_elem.refno, slope_pct, min_slope, run.dz_mm, run.horiz_mm
            ),
        });
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

/// 沿指定方向在紧邻直管段内找最近的 `SUPP` ATTA（不跨过其它非直段管件），返回 `(supp_idx, 距指定参考沿轴坐标的距离)`。
fn nearest_supp_along_straight(
    chain: &BranchChain,
    from_idx: usize,
    dir: Dir,
    ref_along_mm: f64,
) -> Option<(usize, f64)> {
    let step: i64 = match dir {
        Dir::Upstream => -1,
        Dir::Downstream => 1,
    };
    let mut i = from_idx as i64 + step;
    while i >= 0 && (i as usize) < chain.elems.len() {
        let idx = i as usize;
        let elem = &chain.elems[idx];
        if is_supp_atta(elem) {
            return Some((idx, (elem.along_start_mm - ref_along_mm).abs()));
        }
        if elem.is_pass_through() || elem.is_straight() {
            i += step;
            continue;
        }
        break;
    }
    None
}

/// 仪控#25（#223）：弯头两侧两个 `SUPP` 支架距弯心均 ≥150 mm 且至少一个 ≤400 mm（两侧均须设支架）。
fn evaluate_bend_flanking_supports(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let min_mm = config.bend_support_min_mm;
    let near_max_mm = config.bend_support_near_max_mm;
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for (idx, bend) in chain.elems.iter().enumerate() {
        if !is_bend(bend) {
            continue;
        }
        let center_along = 0.5 * (bend.along_start_mm + bend.along_end_mm);
        let up = nearest_supp_along_straight(chain, idx, Dir::Upstream, center_along);
        let dn = nearest_supp_along_straight(chain, idx, Dir::Downstream, center_along);
        checked_pairs += 1;

        match (up, dn) {
            (Some((up_idx, d_up)), Some((dn_idx, d_dn))) => {
                if d_up + MEASURE_EPS_MM < min_mm || d_dn + MEASURE_EPS_MM < min_mm {
                    let (bad_idx, bad_d) = if d_up <= d_dn {
                        (up_idx, d_up)
                    } else {
                        (dn_idx, d_dn)
                    };
                    let supp = &chain.elems[bad_idx];
                    let mut highlight_refnos = Vec::new();
                    push_real_refno(&mut highlight_refnos, bend);
                    push_real_refno(&mut highlight_refnos, supp);
                    violations.push(BranViolationJson {
                        fingerprint: String::new(),
                        source: BranElemRefJson::from_elem(bend),
                        target: BranElemRefJson::from_elem(supp),
                        measured_mm: bad_d,
                        threshold_mm: min_mm,
                        margin_mm: bad_d - min_mm,
                        outside_diameter_mm: resolve_local_od_mm(chain, idx),
                        severity: None,
                        highlight_refnos,
                        detail: format!(
                            "弯头 {} 侧支架 {} 距弯心 {:.1} mm < 规范最小 {:.1} mm（上游 {:.1} / 下游 {:.1} mm）",
                            bend.refno, supp.refno, bad_d, min_mm, d_up, d_dn
                        ),
                    });
                } else if d_up - MEASURE_EPS_MM > near_max_mm && d_dn - MEASURE_EPS_MM > near_max_mm
                {
                    let (near_idx, near_d) = if d_up <= d_dn {
                        (up_idx, d_up)
                    } else {
                        (dn_idx, d_dn)
                    };
                    let supp = &chain.elems[near_idx];
                    let mut highlight_refnos = Vec::new();
                    push_real_refno(&mut highlight_refnos, bend);
                    push_real_refno(&mut highlight_refnos, supp);
                    violations.push(BranViolationJson {
                        fingerprint: String::new(),
                        source: BranElemRefJson::from_elem(bend),
                        target: BranElemRefJson::from_elem(supp),
                        measured_mm: near_d,
                        threshold_mm: near_max_mm,
                        margin_mm: near_max_mm - near_d,
                        outside_diameter_mm: resolve_local_od_mm(chain, idx),
                        severity: None,
                        highlight_refnos,
                        detail: format!(
                            "弯头 {} 两侧支架均超 {:.1} mm（上游 {:.1} / 下游 {:.1} mm，要求至少一侧 ≤{:.1} mm）",
                            bend.refno, near_max_mm, d_up, d_dn, near_max_mm
                        ),
                    });
                }
            }
            _ => {
                let missing = match (up.is_some(), dn.is_some()) {
                    (false, false) => "上下游两侧均缺",
                    (false, true) => "上游侧缺",
                    (true, false) => "下游侧缺",
                    (true, true) => unreachable!(),
                };
                let mut highlight_refnos = Vec::new();
                push_real_refno(&mut highlight_refnos, bend);
                violations.push(BranViolationJson {
                    fingerprint: String::new(),
                    source: BranElemRefJson::from_elem(bend),
                    target: BranElemRefJson::from_elem(bend),
                    measured_mm: 0.0,
                    threshold_mm: min_mm,
                    margin_mm: -min_mm,
                    outside_diameter_mm: resolve_local_od_mm(chain, idx),
                    severity: None,
                    highlight_refnos,
                    detail: format!(
                        "弯头 {} {missing} SUPP 支架（规范要求两侧各设支架）",
                        bend.refno
                    ),
                });
            }
        }
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

/// 仪控#26（#224）：首个仪表管 `SUPP` 支架与工艺管锚固点（`CB`/`PF`）的距离范围 1000~1600 mm。
fn evaluate_anchor_to_first_support_range(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let min_mm = config.anchor_first_support_min_mm;
    let max_mm = config.anchor_first_support_max_mm;
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for (idx, anchor) in chain.elems.iter().enumerate() {
        if !is_anchor_cb_pf_atta(anchor) {
            continue;
        }
        // 优先取下游首个 SUPP ATTA；若锚固点位于链尾，则回退上游首个 SUPP ATTA。
        let first_supp = chain.elems[(idx + 1)..]
            .iter()
            .enumerate()
            .find_map(|(off, e)| is_supp_atta(e).then_some(idx + 1 + off))
            .or_else(|| {
                chain.elems[..idx]
                    .iter()
                    .enumerate()
                    .rev()
                    .find_map(|(i, e)| is_supp_atta(e).then_some(i))
            });
        let Some(supp_idx) = first_supp else {
            continue;
        };
        let supp = &chain.elems[supp_idx];
        let dist = (supp.along_start_mm - anchor.along_start_mm).abs();
        checked_pairs += 1;
        if dist + MEASURE_EPS_MM >= min_mm && dist - MEASURE_EPS_MM <= max_mm {
            continue;
        }
        let (threshold_mm, margin_mm) = if dist < min_mm {
            (min_mm, dist - min_mm)
        } else {
            (max_mm, max_mm - dist)
        };
        let mut highlight_refnos = Vec::new();
        push_real_refno(&mut highlight_refnos, anchor);
        push_real_refno(&mut highlight_refnos, supp);
        violations.push(BranViolationJson {
            fingerprint: String::new(),
            source: BranElemRefJson::from_elem(anchor),
            target: BranElemRefJson::from_elem(supp),
            measured_mm: dist,
            threshold_mm,
            margin_mm,
            outside_diameter_mm: resolve_local_od_mm(chain, idx),
            severity: None,
            highlight_refnos,
            detail: format!(
                "锚固点 {} ↔ 首个支架 {} 距离 {:.1} mm 超出规范区间 [{:.0}, {:.0}] mm",
                anchor.refno, supp.refno, dist, min_mm, max_mm
            ),
        });
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

/// 仪控#27（#225 水平 <85° ≤1200 mm）与 仪控#28（#226 垂直 >85° ≤1500 mm）直管段最大支撑间距。
fn evaluate_straight_run_support_max_span(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
    vertical: bool,
) -> BranRuleResultJson {
    let max_span = if vertical {
        config.vert_support_max_span_mm
    } else {
        config.horiz_support_max_span_mm
    };
    let kind_label = if vertical { "垂直" } else { "水平" };
    let runs = collect_straight_runs(chain);
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for run in &runs {
        let matches_orientation = if vertical {
            run.angle_deg > config.vertical_angle_deg
        } else {
            run.angle_deg < config.vertical_angle_deg
        };
        if !matches_orientation || run.supp_indices.len() < 2 {
            continue;
        }
        let mut supps = run.supp_indices.clone();
        supps.sort_by(|&a, &b| {
            chain.elems[a]
                .along_start_mm
                .total_cmp(&chain.elems[b].along_start_mm)
        });
        for pair in supps.windows(2) {
            let sa = &chain.elems[pair[0]];
            let sb = &chain.elems[pair[1]];
            let gap = (sb.along_start_mm - sa.along_start_mm).abs();
            checked_pairs += 1;
            if gap - MEASURE_EPS_MM <= max_span {
                continue;
            }
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, sa);
            push_real_refno(&mut highlight_refnos, sb);
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(sa),
                target: BranElemRefJson::from_elem(sb),
                measured_mm: gap,
                threshold_mm: max_span,
                margin_mm: max_span - gap,
                outside_diameter_mm: resolve_local_od_mm(chain, pair[0]),
                severity: None,
                highlight_refnos,
                detail: format!(
                    "{kind_label}直管段相邻支架 {} ↔ {} 间距 {:.1} mm > 规范上限 {:.1} mm（超 {:.1} mm）",
                    sa.refno, sb.refno, gap, max_span, gap - max_span
                ),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

/// 仪控#30（#228）：连续弯曲仪表管支架设置原则：
/// `A + B + C ≤ 1000 mm` 则 C 段不设支架且 A、B 均 `> 150 mm`；
/// `A + B + C > 1000 mm` 则 C 段设 1 个 `GL` 支架。
fn evaluate_double_bend_support_principle(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let limit = config.double_bend_span_limit_mm;
    let min_ab = config.bend_support_min_mm;
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();
    let mut warnings = Vec::new();

    for (idx_a, bend_a) in chain.elems.iter().enumerate() {
        if !is_bend(bend_a) {
            continue;
        }
        let (c_len, next_idx) = chain.run_boundary(idx_a, Dir::Downstream);
        let Some(idx_b) = next_idx else {
            continue;
        };
        let bend_b = &chain.elems[idx_b];
        if !is_bend(bend_b) {
            continue;
        }
        let up = nearest_supp_along_straight(chain, idx_a, Dir::Upstream, bend_a.along_start_mm);
        let dn = nearest_supp_along_straight(chain, idx_b, Dir::Downstream, bend_b.along_end_mm);
        let (Some((_, a_len)), Some((_, b_len))) = (up, dn) else {
            warnings.push(format!(
                "连续弯头 {} ↔ {} 缺少外侧 SUPP 支架，跳过 A+B+C 连续弯曲原则判定",
                bend_a.refno, bend_b.refno
            ));
            continue;
        };
        let total = a_len + b_len + c_len;
        let c_supps: Vec<usize> = ((idx_a + 1)..idx_b)
            .filter(|&i| is_supp_atta(&chain.elems[i]))
            .collect();
        let c_gl_count = c_supps
            .iter()
            .filter(|&&i| is_gl_supp_atta(&chain.elems[i]))
            .count();

        checked_pairs += 1;
        let mut highlight_refnos = Vec::new();
        push_real_refno(&mut highlight_refnos, bend_a);
        push_real_refno(&mut highlight_refnos, bend_b);

        if total - MEASURE_EPS_MM <= limit {
            if !c_supps.is_empty() {
                let extra = &chain.elems[c_supps[0]];
                push_real_refno(&mut highlight_refnos, extra);
                violations.push(BranViolationJson {
                    fingerprint: String::new(),
                    source: BranElemRefJson::from_elem(bend_a),
                    target: BranElemRefJson::from_elem(extra),
                    measured_mm: total,
                    threshold_mm: limit,
                    margin_mm: -(c_supps.len() as f64),
                    outside_diameter_mm: resolve_local_od_mm(chain, idx_a),
                    severity: None,
                    highlight_refnos,
                    detail: format!(
                        "连续弯头 {} ↔ {}（A+B+C={:.1} mm ≤ {:.0} mm）C 段不应设支架，实测存在 {} 个（如 {}）",
                        bend_a.refno, bend_b.refno, total, limit, c_supps.len(), extra.refno
                    ),
                });
            } else if a_len <= min_ab + MEASURE_EPS_MM || b_len <= min_ab + MEASURE_EPS_MM {
                let bad = a_len.min(b_len);
                violations.push(BranViolationJson {
                    fingerprint: String::new(),
                    source: BranElemRefJson::from_elem(bend_a),
                    target: BranElemRefJson::from_elem(bend_b),
                    measured_mm: bad,
                    threshold_mm: min_ab,
                    margin_mm: bad - min_ab,
                    outside_diameter_mm: resolve_local_od_mm(chain, idx_a),
                    severity: None,
                    highlight_refnos,
                    detail: format!(
                        "连续弯头 {} ↔ {}（A+B+C={:.1} mm ≤ {:.0} mm）要求 A/B 均 >{:.0} mm，实测 A={:.1}、B={:.1} mm",
                        bend_a.refno, bend_b.refno, total, limit, min_ab, a_len, b_len
                    ),
                });
            }
        } else if c_gl_count != 1 {
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(bend_a),
                target: BranElemRefJson::from_elem(bend_b),
                measured_mm: total,
                threshold_mm: limit,
                margin_mm: limit - total,
                outside_diameter_mm: resolve_local_od_mm(chain, idx_a),
                severity: None,
                highlight_refnos,
                detail: format!(
                    "连续弯头 {} ↔ {}（A+B+C={:.1} mm > {:.0} mm）要求 C 段设 1 个 GL 支架，实测 {} 个",
                    bend_a.refno, bend_b.refno, total, limit, c_gl_count
                ),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, warnings)
}

const HVAC_DUCT_MARKER_NOUNS: &[&str] = &[
    "STRT", "TAPE", "TRNS", "BRCO", "OFST", "THRE", "MESH", "GRIL", "DAMP",
];
const HVAC_TRANSITION_NOUNS: &[&str] = &["TAPE", "TRNS", "REDU"];
const DUCT_JOINT_POS_TOL_MM: f64 = 5.0;
const DUCT_DIM_TOL_MM: f64 = 1.0;

fn is_hvac_branch(chain: &BranchChain) -> bool {
    chain
        .elems
        .iter()
        .any(|e| HVAC_DUCT_MARKER_NOUNS.contains(&e.noun.as_str()))
}

/// 通风#17（#301）：风管连接位置前后尺寸、中心点一致。
fn evaluate_hvac_duct_joint_consistency(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
) -> BranRuleResultJson {
    if !is_hvac_branch(chain) {
        return finalize_result(rule, 0, Vec::new(), Vec::new());
    }
    let active: Vec<usize> = chain
        .elems
        .iter()
        .enumerate()
        .filter(|(_, e)| !e.is_pass_through())
        .map(|(i, _)| i)
        .collect();
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for pair in active.windows(2) {
        let a = &chain.elems[pair[0]];
        let b = &chain.elems[pair[1]];
        checked_pairs += 1;

        let pos_gap = a.end.distance(b.start) as f64;
        if pos_gap > DUCT_JOINT_POS_TOL_MM + MEASURE_EPS_MM {
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, a);
            push_real_refno(&mut highlight_refnos, b);
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(a),
                target: BranElemRefJson::from_elem(b),
                measured_mm: pos_gap,
                threshold_mm: DUCT_JOINT_POS_TOL_MM,
                margin_mm: DUCT_JOINT_POS_TOL_MM - pos_gap,
                outside_diameter_mm: a.outside_diameter_mm,
                severity: None,
                highlight_refnos,
                detail: format!(
                    "风管连接处 {} ↔ {} 端点中心错位 {:.1} mm > 允许容差 {:.1} mm",
                    a.refno, b.refno, pos_gap, DUCT_JOINT_POS_TOL_MM
                ),
            });
            continue;
        }

        if HVAC_TRANSITION_NOUNS.contains(&a.noun.as_str())
            || HVAC_TRANSITION_NOUNS.contains(&b.noun.as_str())
        {
            continue;
        }
        let dim_mismatch = if a.desp.len() >= 2
            && b.desp.len() >= 2
            && a.desp[0] > 0.0
            && a.desp[1] > 0.0
            && b.desp[0] > 0.0
            && b.desp[1] > 0.0
        {
            let dw = (a.desp[0] - b.desp[0]).abs();
            let dh = (a.desp[1] - b.desp[1]).abs();
            let max_d = dw.max(dh);
            (max_d > DUCT_DIM_TOL_MM).then(|| {
                (
                    max_d,
                    format!(
                        "截面尺寸不一致（{:.0}×{:.0} vs {:.0}×{:.0} mm）",
                        a.desp[0], a.desp[1], b.desp[0], b.desp[1]
                    ),
                )
            })
        } else if a.desp.len() == 1
            && b.desp.len() == 1
            && a.desp[0] > 0.0
            && b.desp[0] > 0.0
        {
            let d = (a.desp[0] - b.desp[0]).abs();
            (d > DUCT_DIM_TOL_MM).then(|| {
                (
                    d,
                    format!("圆形风管截面直径不一致（{:.1} vs {:.1} mm）", a.desp[0], b.desp[0]),
                )
            })
        } else {
            None
        };
        if let Some((diff, reason)) = dim_mismatch {
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, a);
            push_real_refno(&mut highlight_refnos, b);
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(a),
                target: BranElemRefJson::from_elem(b),
                measured_mm: diff,
                threshold_mm: DUCT_DIM_TOL_MM,
                margin_mm: DUCT_DIM_TOL_MM - diff,
                outside_diameter_mm: a.outside_diameter_mm,
                severity: None,
                highlight_refnos,
                detail: format!("风管连接处 {} ↔ {} {}", a.refno, b.refno, reason),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

/// 通风#18（#302）：风管尾端无连接关系时应有盲板 `CAP` 或 `MESH` 风口。
fn evaluate_hvac_duct_tail_cap_or_mesh(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
) -> BranRuleResultJson {
    if !is_hvac_branch(chain) || chain.has_tail_connection {
        return finalize_result(rule, 0, Vec::new(), Vec::new());
    }
    let Some(last) = chain
        .elems
        .iter()
        .rev()
        .find(|e| !e.implicit)
        .or_else(|| chain.elems.last())
    else {
        return finalize_result(rule, 0, Vec::new(), Vec::new());
    };
    let mut violations = Vec::new();
    if !matches!(last.noun.as_str(), "CAP" | "MESH") {
        let mut highlight_refnos = Vec::new();
        push_real_refno(&mut highlight_refnos, last);
        violations.push(BranViolationJson {
            fingerprint: String::new(),
            source: BranElemRefJson::from_elem(last),
            target: BranElemRefJson::from_elem(last),
            measured_mm: 0.0,
            threshold_mm: 1.0,
            margin_mm: -1.0,
            outside_diameter_mm: last.outside_diameter_mm,
            severity: None,
            highlight_refnos,
            detail: format!(
                "无尾端连接的风管分支末端件为 {}（{}），缺少盲板 CAP 或 MESH 风口",
                last.refno, last.noun
            ),
        });
    }
    finalize_result(rule, 1, violations, Vec::new())
}

/// 通风#20（#303）：风管分支 `BRCO` 不得为 `RSBRCO`，且 `DESPARAM[7] ≥ 100 mm`。
fn evaluate_hvac_brco_chamfer_100(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
) -> BranRuleResultJson {
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for elem in &chain.elems {
        if elem.implicit || elem.noun != "BRCO" {
            continue;
        }
        checked_pairs += 1;
        let text = elem_text_upper(elem);
        let mut highlight_refnos = Vec::new();
        push_real_refno(&mut highlight_refnos, elem);
        if text.contains("RSBRCO") {
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(elem),
                target: BranElemRefJson::from_elem(elem),
                measured_mm: 0.0,
                threshold_mm: 100.0,
                margin_mm: -100.0,
                outside_diameter_mm: elem.outside_diameter_mm,
                severity: None,
                highlight_refnos,
                detail: format!("风管分支件 {} 为 RSBRCO 类型，规范禁止使用", elem.refno),
            });
            continue;
        }
        let chamfer = elem.desp.get(6).copied().unwrap_or(0.0);
        if chamfer + MEASURE_EPS_MM < 100.0 {
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(elem),
                target: BranElemRefJson::from_elem(elem),
                measured_mm: chamfer,
                threshold_mm: 100.0,
                margin_mm: chamfer - 100.0,
                outside_diameter_mm: elem.outside_diameter_mm,
                severity: None,
                highlight_refnos,
                detail: format!(
                    "风管分支件 {} 顺气流导角 DESPARAM[7]={:.1} mm < 规范最小 100 mm",
                    elem.refno, chamfer
                ),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

/// 通风#21（#304）：矩形风管弯头 `DESPARAM[9] = 100 mm`；圆风管（含 `DIAM`）`DESPARAM[9] = DESPARAM[3]`。
fn evaluate_hvac_bend_inner_radius(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
) -> BranRuleResultJson {
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();

    for elem in &chain.elems {
        if !is_bend(elem) || elem.desp.len() < 9 {
            continue;
        }
        let d3 = elem.desp[2];
        let d9 = elem.desp[8];
        if !d3.is_finite() || !d9.is_finite() || d3 <= 0.0 {
            continue;
        }
        checked_pairs += 1;
        let text = elem_text_upper(elem);
        let is_round = text.contains("DIAM") || text.contains("ROUND");
        let expected = if is_round { d3 } else { 100.0 };
        if (d9 - expected).abs() > DUCT_DIM_TOL_MM {
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, elem);
            let kind = if is_round {
                "圆形风管弯头"
            } else {
                "矩形风管弯头"
            };
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(elem),
                target: BranElemRefJson::from_elem(elem),
                measured_mm: d9,
                threshold_mm: expected,
                margin_mm: -(d9 - expected).abs(),
                outside_diameter_mm: elem.outside_diameter_mm,
                severity: None,
                highlight_refnos,
                detail: format!(
                    "{kind} {} 内径 DESPARAM[9]={:.1} mm ≠ 规范要求 {:.1} mm（DESPARAM[3]={:.1}）",
                    elem.refno, d9, expected, d3
                ),
            });
        }
    }

    finalize_result(rule, checked_pairs, violations, Vec::new())
}

fn extract_branch_temp_c(chain: &BranchChain) -> Option<f64> {
    for elem in &chain.elems {
        for raw in [elem.dtxr.as_deref(), elem.name.as_deref()]
            .into_iter()
            .flatten()
        {
            let u = raw.to_ascii_uppercase();
            if let Some(pos) = u.find("TEMP=") {
                let tail = &u[pos + 5..];
                let token: String = tail
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                    .collect();
                if let Ok(v) = token.parse::<f64>()
                    && v.is_finite()
                {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// 仪控#29（#227）：弯头两侧的支撑距离要求（按相连工艺 BRAN 温度条件查外置阶梯表）。
fn evaluate_temp_bend_supports(
    rule: &'static BranRuleSpec,
    chain: &BranchChain,
    config: &BranRuleConfig,
) -> BranRuleResultJson {
    let Some(temp_c) = config
        .process_temp_c
        .or_else(|| extract_branch_temp_c(chain))
    else {
        let mut warnings = Vec::new();
        if chain.elems.iter().any(is_bend) {
            warnings.push(
                "缺少相连工艺 BRAN 温度（process_temp_c / TEMP=），跳过按温度弯头支撑距离判定"
                    .into(),
            );
        }
        return finalize_result(rule, 0, Vec::new(), warnings);
    };
    let Some((min_mm, max_mm)) = config.bend_support_bounds_for_temp(temp_c) else {
        return finalize_result(
            rule,
            0,
            Vec::new(),
            vec!["温度支撑距离阶梯表为空，跳过判定".into()],
        );
    };
    let mut checked_pairs = 0usize;
    let mut violations = Vec::new();
    for (idx, bend) in chain.elems.iter().enumerate() {
        if !is_bend(bend) {
            continue;
        }
        let center_along = 0.5 * (bend.along_start_mm + bend.along_end_mm);
        for (dir, side_label) in [(Dir::Upstream, "上游"), (Dir::Downstream, "下游")] {
            let Some((supp_idx, dist)) = nearest_supp_along_straight(chain, idx, dir, center_along)
            else {
                continue;
            };
            checked_pairs += 1;
            if dist + MEASURE_EPS_MM >= min_mm && dist - MEASURE_EPS_MM <= max_mm {
                continue;
            }
            let supp = &chain.elems[supp_idx];
            let (threshold_mm, margin_mm) = if dist < min_mm {
                (min_mm, dist - min_mm)
            } else {
                (max_mm, max_mm - dist)
            };
            let mut highlight_refnos = Vec::new();
            push_real_refno(&mut highlight_refnos, bend);
            push_real_refno(&mut highlight_refnos, supp);
            violations.push(BranViolationJson {
                fingerprint: String::new(),
                source: BranElemRefJson::from_elem(bend),
                target: BranElemRefJson::from_elem(supp),
                measured_mm: dist,
                threshold_mm,
                margin_mm,
                outside_diameter_mm: resolve_local_od_mm(chain, idx),
                severity: None,
                highlight_refnos,
                detail: format!(
                    "弯头 {} {}侧支架 {} 距弯心 {:.1} mm 超出温度 {:.0}℃ 允许区间 [{:.0}, {:.0}] mm",
                    bend.refno, side_label, supp.refno, dist, temp_c, min_mm, max_mm
                ),
            });
        }
    }
    finalize_result(rule, checked_pairs, violations, Vec::new())
}

fn finalize_result(
    rule: &'static BranRuleSpec,
    checked_pairs: usize,
    mut violations: Vec<BranViolationJson>,
    warnings: Vec<String>,
) -> BranRuleResultJson {
    // 先仅按静态标识确定性排序，留给 `evaluate_chain` 打标后再按实测裕量重排与截断。
    violations.sort_by(|a, b| {
        a.source
            .refno
            .cmp(&b.source.refno)
            .then_with(|| a.source.order.cmp(&b.source.order))
            .then_with(|| a.target.refno.cmp(&b.target.refno))
            .then_with(|| a.target.order.cmp(&b.target.order))
    });
    let violation_total = violations.len();
    let truncated = violation_total > MAX_VIOLATIONS_PER_RULE;
    BranRuleResultJson {
        id: rule.id,
        issue: rule.issue,
        discipline: rule.discipline,
        title: rule.title,
        requirement: rule.requirement,
        unit: rule.kind.unit(),
        checked_pairs,
        violation_total,
        violations,
        truncated,
        warnings,
    }
}

/// 全项目汇总里的一条违规：带上所在 BRAN。
#[derive(Debug, Serialize)]
pub struct BranRunAllViolationJson {
    pub branch_refno: String,
    #[serde(flatten)]
    pub violation: BranViolationJson,
}

/// 全项目汇总里的一条规则。
#[derive(Debug, Serialize)]
pub struct BranRunAllRuleJson {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub unit: &'static str,
    /// 跑过这条规则的 BRAN 数（按适用范围跳过的不算）。
    pub brans_checked: usize,
    pub checked_pairs: usize,
    pub violation_total: usize,
    pub violations: Vec<BranRunAllViolationJson>,
    pub truncated: bool,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

/// `GET /api/v1/rule-check/bran/run-all` 的应答。
#[derive(Debug, Serialize)]
pub struct BranRunAllResponse {
    /// 隐式管身索引里的 BRAN 数（带范围时为范围内的 BRAN 数）。
    pub brans_total: usize,
    /// 建链成功、跑了规则的 BRAN 数。
    pub brans_checked: usize,
    /// 非路由容器或空支管等不适用跳过的 BRAN 数（#416）。
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub brans_skipped: usize,
    /// 依赖库不在当前 MDB（`DbNotRegistered`）而跳过的 BRAN 数（#416）。
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub brans_missing_db: usize,
    /// 真实建链失败、或所在库打不开的 BRAN 数；明细只列前 20 条在 `warnings`。
    pub brans_failed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_applied: Option<Vec<String>>,
    pub rules_run: usize,
    pub results: Vec<BranRunAllRuleJson>,
    pub elapsed_ms: u128,
    pub warnings: Vec<String>,
}

/// 按规则汇总逐根 BRAN 的结果：全量统计 `violation_total`，每条规则先按严重度与实测裕量升序排序再截断前
/// [`MAX_VIOLATIONS_PER_RULE`] 条；逐根的 warnings 按原文去重计数，`failures` 只列前 20 条。
pub fn aggregate_run_all(
    per_branch: Vec<BranRuleCheckResponse>,
    ids: Option<&[String]>,
    brans_total: usize,
    failures: Vec<String>,
    elapsed_ms: u128,
) -> BranRunAllResponse {
    let (rules, unknown) = select_bran_rules(ids);
    let mut results: Vec<BranRunAllRuleJson> = rules
        .iter()
        .map(|rule| BranRunAllRuleJson {
            id: rule.id,
            issue: rule.issue,
            discipline: rule.discipline,
            title: rule.title,
            requirement: rule.requirement,
            unit: UNIT,
            brans_checked: 0,
            checked_pairs: 0,
            violation_total: 0,
            violations: Vec::new(),
            truncated: false,
        })
        .collect();
    let brans_checked = per_branch.len();
    let mut warning_counts: BTreeMap<String, usize> = BTreeMap::new();
    for response in per_branch {
        for warning in response.warnings {
            *warning_counts.entry(warning).or_default() += 1;
        }
        for result in response.results {
            let Some(slot) = results.iter_mut().find(|slot| slot.id == result.id) else {
                continue;
            };
            slot.unit = result.unit;
            slot.brans_checked += 1;
            slot.checked_pairs += result.checked_pairs;
            slot.violation_total += result.violation_total;
            slot.truncated |= result.truncated;
            slot.violations.extend(
                result
                    .violations
                    .into_iter()
                    .map(|violation| BranRunAllViolationJson {
                        branch_refno: response.branch_refno.clone(),
                        violation,
                    }),
            );
        }
    }
    let severity_rank = |sev: Option<&str>| match sev {
        Some("reminder") => 2u8,
        Some("semi_auto") => 1u8,
        _ => 0u8,
    };
    for slot in &mut results {
        slot.violations.sort_by(|a, b| {
            a.branch_refno
                .cmp(&b.branch_refno)
                .then_with(|| a.violation.source.refno.cmp(&b.violation.source.refno))
                .then_with(|| a.violation.source.order.cmp(&b.violation.source.order))
                .then_with(|| a.violation.target.refno.cmp(&b.violation.target.refno))
                .then_with(|| a.violation.target.order.cmp(&b.violation.target.order))
        });
    }
    super::fingerprint::stamp_bran_run_all_results(&mut results);
    for slot in &mut results {
        slot.violations.sort_by(|a, b| {
            severity_rank(a.violation.severity)
                .cmp(&severity_rank(b.violation.severity))
                .then_with(|| a.violation.margin_mm.total_cmp(&b.violation.margin_mm))
                .then_with(|| a.violation.measured_mm.total_cmp(&b.violation.measured_mm))
                .then_with(|| a.branch_refno.cmp(&b.branch_refno))
                .then_with(|| a.violation.source.refno.cmp(&b.violation.source.refno))
                .then_with(|| a.violation.source.order.cmp(&b.violation.source.order))
                .then_with(|| a.violation.target.refno.cmp(&b.violation.target.refno))
                .then_with(|| a.violation.target.order.cmp(&b.violation.target.order))
        });
        if slot.violations.len() > MAX_VIOLATIONS_PER_RULE {
            slot.truncated = true;
            slot.violations.truncate(MAX_VIOLATIONS_PER_RULE);
        }
    }
    let brans_failed = failures.len();
    let mut warnings: Vec<String> = unknown
        .into_iter()
        .map(|id| format!("未知 BRAN 规则 id: {id}"))
        .collect();
    warnings.extend(
        warning_counts
            .into_iter()
            .filter(|(text, _)| !text.starts_with("未知 BRAN 规则 id: "))
            .map(|(text, count)| format!("{text}（{count} 根）")),
    );
    warnings.extend(
        failures
            .into_iter()
            .take(20)
            .map(|failure| format!("BRAN 未能评测: {failure}")),
    );
    BranRunAllResponse {
        brans_total,
        brans_checked,
        brans_skipped: 0,
        brans_missing_db: 0,
        brans_failed,
        scope_applied: None,
        rules_run: results.len(),
        results,
        elapsed_ms,
        warnings,
    }
}

/// 只适用于仪表管线的规则（仪控#24–#30：仪表管坡度与支架）。通风流量计的 `inst-033` 不在其内。
fn requires_instrument_tubing(rule: &BranRuleSpec) -> bool {
    matches!(
        rule.kind,
        BranRuleKind::InstrumentTubeMinSlope
            | BranRuleKind::BendFlankingSupports
            | BranRuleKind::AnchorToFirstSupportRange
            | BranRuleKind::HorizontalSupportMaxSpan
            | BranRuleKind::VerticalSupportMaxSpan
            | BranRuleKind::BendSupportByTemperature
            | BranRuleKind::DoubleBendSupportPrinciple
    )
}

/// 一条 BRAN 的适用范围。
#[derive(Debug, Clone, Copy, Default)]
pub struct BranScope {
    /// BRAN 在仪表管线区里（见 [`super::is_instrument_tubing_bran`]）。
    pub instrument_tubing: bool,
    /// 为 `true` 时，即使显式传入 `ids`（如面板按专业/关键字筛选目录），仍按适用范围跳过不适用的规则。
    pub respect_scope: bool,
}

/// 同 [`evaluate_chain`]；不点名规则或开启 `scope.respect_scope` 时按 `scope` 跳过不适用的规则
/// （仪表管专用规则只在仪表管线上跑），并在 `warnings` 里点名。默认显式点名的规则照常跑。
pub fn evaluate_chain_in_scope(
    chain: &BranchChain,
    ids: Option<&[String]>,
    config: &BranRuleConfig,
    scope: BranScope,
) -> BranRuleCheckResponse {
    if ids.is_some_and(|ids| !ids.is_empty()) && !scope.respect_scope {
        return evaluate_chain(chain, ids, config);
    }
    let (selected, unknown) = select_bran_rules(ids);
    let (applicable, skipped): (Vec<&BranRuleSpec>, Vec<&BranRuleSpec>) = selected
        .into_iter()
        .partition(|rule| scope.instrument_tubing || !requires_instrument_tubing(rule));
    let mut response = if applicable.is_empty() {
        let mut warnings = chain.warnings.clone();
        for id in unknown {
            warnings.push(format!("未知 BRAN 规则 id: {id}"));
        }
        BranRuleCheckResponse {
            branch_refno: chain.branch_refno.to_pdms_str(),
            flow_direction: chain.flow_direction.clone(),
            elem_count: chain.elems.len(),
            rules_run: 0,
            results: Vec::new(),
            warnings,
        }
    } else {
        let applicable_ids: Vec<String> =
            applicable.iter().map(|rule| rule.id.to_string()).collect();
        let mut res = evaluate_chain(chain, Some(&applicable_ids), config);
        for id in unknown {
            res.warnings.push(format!("未知 BRAN 规则 id: {id}"));
        }
        res
    };
    if !skipped.is_empty() {
        let skipped: Vec<&str> = skipped.iter().map(|rule| rule.id).collect();
        response.warnings.push(format!(
            "不在仪表管线区（INSTHB / ITUB）内，仪表管专用规则未运行: {}",
            skipped.join(", ")
        ));
    }
    response
}

/// 在一条已建好的 [`BranchChain`] 上运行指定（或全部内置）BRAN 拓扑规则。
pub fn evaluate_chain(
    chain: &BranchChain,
    ids: Option<&[String]>,
    config: &BranRuleConfig,
) -> BranRuleCheckResponse {
    let (rules, unknown) = select_bran_rules(ids);
    let mut warnings = chain.warnings.clone();
    for id in unknown {
        warnings.push(format!("未知 BRAN 规则 id: {id}"));
    }

    let mut results: Vec<BranRuleResultJson> = rules
        .iter()
        .map(|rule| match rule.kind {
            BranRuleKind::AdjacentBendStraightRun => {
                evaluate_adjacent_bend_straight_run(rule, chain, config)
            }
            BranRuleKind::AdjacentWeldGap => evaluate_adjacent_weld_gap(rule, chain, config),
            BranRuleKind::LayoutWeldGapWithAttaFallback => {
                evaluate_layout_weld_gap_with_atta_fallback(rule, chain, config)
            }
            BranRuleKind::RingToSurfaceWeldGap => {
                evaluate_atta_surface_weld_pairs(rule, chain, config, true)
            }
            BranRuleKind::InlineFlowMeterStraightRun5D3D => evaluate_flow_meter_straight_run(
                rule,
                chain,
                &["INST"],
                &["SD", "LD", "MD"],
                5.0,
                3.0,
                None,
            ),
            BranRuleKind::InlineFlowMeterNoDownwardVertical => {
                evaluate_flow_meter_no_downward_vertical(rule, chain, config)
            }
            BranRuleKind::VerticalPipeValveReminder => {
                evaluate_vertical_pipe_valve_reminder(rule, chain, config)
            }
            BranRuleKind::InstrumentTubeMinSlope => {
                evaluate_instrument_tube_min_slope(rule, chain, config)
            }
            BranRuleKind::BendFlankingSupports => {
                evaluate_bend_flanking_supports(rule, chain, config)
            }
            BranRuleKind::AnchorToFirstSupportRange => {
                evaluate_anchor_to_first_support_range(rule, chain, config)
            }
            BranRuleKind::HorizontalSupportMaxSpan => {
                evaluate_straight_run_support_max_span(rule, chain, config, false)
            }
            BranRuleKind::VerticalSupportMaxSpan => {
                evaluate_straight_run_support_max_span(rule, chain, config, true)
            }
            BranRuleKind::BendSupportByTemperature => {
                evaluate_temp_bend_supports(rule, chain, config)
            }
            BranRuleKind::DoubleBendSupportPrinciple => {
                evaluate_double_bend_support_principle(rule, chain, config)
            }
            BranRuleKind::ThermalMassFlowMeterStraightRun10D5D => evaluate_flow_meter_straight_run(
                rule,
                chain,
                &["EQUI", "EQUIP", "INST"],
                &["MD"],
                10.0,
                5.0,
                Some("semi_auto"),
            ),
            BranRuleKind::HvacDuctJointConsistency => {
                evaluate_hvac_duct_joint_consistency(rule, chain)
            }
            BranRuleKind::HvacDuctTailCapOrMesh => evaluate_hvac_duct_tail_cap_or_mesh(rule, chain),
            BranRuleKind::HvacBrcoChamfer100 => evaluate_hvac_brco_chamfer_100(rule, chain),
            BranRuleKind::HvacBendInnerRadius => evaluate_hvac_bend_inner_radius(rule, chain),
        })
        .collect();

    super::fingerprint::stamp_bran_results(&chain.branch_refno.to_pdms_str(), &mut results);
    for result in &mut results {
        result.violations.sort_by(|a, b| {
            a.margin_mm
                .total_cmp(&b.margin_mm)
                .then_with(|| a.measured_mm.total_cmp(&b.measured_mm))
                .then_with(|| a.source.refno.cmp(&b.source.refno))
                .then_with(|| a.source.order.cmp(&b.source.order))
                .then_with(|| a.target.refno.cmp(&b.target.refno))
                .then_with(|| a.target.order.cmp(&b.target.order))
        });
        if result.violations.len() > MAX_VIOLATIONS_PER_RULE {
            result.truncated = true;
            result.violations.truncate(MAX_VIOLATIONS_PER_RULE);
        }
    }

    BranRuleCheckResponse {
        branch_refno: chain.branch_refno.to_pdms_str(),
        flow_direction: chain.flow_direction.clone(),
        elem_count: chain.elems.len(),
        rules_run: results.len(),
        results,
        warnings,
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::RefU64;
    use plant_mbd::{BranchMember, BranchQueryResult};

    fn member(
        refno: &str,
        order: u32,
        noun: &str,
        start: [f64; 3],
        end: [f64; 3],
        od: Option<f64>,
    ) -> BranchMember {
        serde_json::from_value(serde_json::json!({
            "refno": refno,
            "owner_refno": "1_100",
            "start": start,
            "end": end,
            "order": order,
            "noun": noun,
            "outside_diameter": od,
        }))
        .expect("BranchMember 夹具字段名须与 vendor 契约一致")
    }

    fn weld(
        refno: &str,
        order: u32,
        pos: [f64; 3],
        dtxr: Option<&str>,
        weld_number: Option<&str>,
    ) -> BranchMember {
        serde_json::from_value(serde_json::json!({
            "refno": refno,
            "owner_refno": "1_100",
            "start": pos,
            "end": pos,
            "pos": pos,
            "order": order,
            "noun": "WELD",
            "dtxr": dtxr,
            "weld_number": weld_number,
        }))
        .expect("WELD 夹具")
    }

    fn build_chain(members: Vec<BranchMember>) -> BranchChain {
        let query = BranchQueryResult {
            branch_refno: "1_100".to_string(),
            flow_direction: Some("FORWARD".to_string()),
            members,
            ..Default::default()
        };
        BranchChain::from_query(RefU64(100), &query).expect("建链应成功")
    }

    #[test]
    fn hyd_007_bend_straight_run_passes_when_above_od_table_min() {
        // OD 114.3 mm 规范要求 ≥ 220 mm；实测直管段 250 mm → 通过
        let chain = build_chain(vec![
            member(
                "1_1",
                0,
                "ELBO",
                [0.0, 0.0, 0.0],
                [100.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_1~1_2",
                1,
                "TUBI",
                [100.0, 0.0, 0.0],
                [350.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_2",
                2,
                "ELBO",
                [350.0, 0.0, 0.0],
                [350.0, 100.0, 0.0],
                Some(114.3),
            ),
        ]);
        let res = evaluate_chain(
            &chain,
            Some(&["hyd-007".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(res.results.len(), 1);
        assert_eq!(res.results[0].checked_pairs, 1);
        assert_eq!(res.results[0].violation_total, 0);
    }

    #[test]
    fn hyd_007_bend_straight_run_flags_violation_with_highlight_refnos() {
        // OD 114.3 mm 规范要求 ≥ 220 mm；实测直管段 180 mm → 违规（差 40 mm）
        let chain = build_chain(vec![
            member(
                "1_1",
                0,
                "ELBO",
                [0.0, 0.0, 0.0],
                [100.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_1~1_2",
                1,
                "TUBI",
                [100.0, 0.0, 0.0],
                [280.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_2",
                2,
                "BEND",
                [280.0, 0.0, 0.0],
                [280.0, 100.0, 0.0],
                Some(114.3),
            ),
        ]);
        let res = evaluate_chain(
            &chain,
            Some(&["hyd-007".to_string()]),
            &BranRuleConfig::default(),
        );
        let r = &res.results[0];
        assert_eq!(r.checked_pairs, 1);
        assert_eq!(r.violation_total, 1);
        let v = &r.violations[0];
        assert_eq!(v.source.refno, "1_1");
        assert_eq!(v.target.refno, "1_2");
        assert!((v.measured_mm - 180.0).abs() < 1e-6);
        assert!((v.threshold_mm - 220.0).abs() < 1e-6);
        assert!((v.margin_mm - (-40.0)).abs() < 1e-6);
        assert_eq!(v.outside_diameter_mm, Some(114.3));
        assert_eq!(v.highlight_refnos, vec!["1_1", "1_2"]);
    }

    #[test]
    fn hyd_007_weld_pass_through_does_not_split_straight_run_between_bends() {
        // 两弯管间夹着零长 WELD，两侧直管段 100 + 130 = 230 mm ≥ 220 mm → 通过
        let chain = build_chain(vec![
            member(
                "1_1",
                0,
                "ELBO",
                [0.0, 0.0, 0.0],
                [100.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_1~1_w",
                1,
                "TUBI",
                [100.0, 0.0, 0.0],
                [200.0, 0.0, 0.0],
                Some(114.3),
            ),
            weld("1_w", 2, [200.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w~1_2",
                3,
                "TUBI",
                [200.0, 0.0, 0.0],
                [330.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_2",
                4,
                "ELBO",
                [330.0, 0.0, 0.0],
                [330.0, 100.0, 0.0],
                Some(114.3),
            ),
        ]);
        let res = evaluate_chain(
            &chain,
            Some(&["hyd-007".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(res.results[0].checked_pairs, 1);
        assert_eq!(res.results[0].violation_total, 0);
    }

    #[test]
    fn hyd_007_non_bend_fitting_breaks_bend_adjacency() {
        // 两弯管间夹着 VALV：不再是相邻弯管，checked_pairs = 0
        let chain = build_chain(vec![
            member(
                "1_1",
                0,
                "ELBO",
                [0.0, 0.0, 0.0],
                [100.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_1~1_v",
                1,
                "TUBI",
                [100.0, 0.0, 0.0],
                [150.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_v",
                2,
                "VALV",
                [150.0, 0.0, 0.0],
                [210.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_v~1_2",
                3,
                "TUBI",
                [210.0, 0.0, 0.0],
                [250.0, 0.0, 0.0],
                Some(114.3),
            ),
            member(
                "1_2",
                4,
                "ELBO",
                [250.0, 0.0, 0.0],
                [250.0, 100.0, 0.0],
                Some(114.3),
            ),
        ]);
        let res = evaluate_chain(
            &chain,
            Some(&["hyd-007".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(res.results[0].checked_pairs, 0);
        assert_eq!(res.results[0].violation_total, 0);
    }

    #[test]
    fn hyd_007_od_table_preserves_all_17_spec_entries_and_supports_custom_config() {
        let cfg = BranRuleConfig::default();
        assert_eq!(cfg.bend_straight_run_table.len(), 17);
        assert_eq!(cfg.min_bend_straight_run(10.3), Some(35.0));
        assert_eq!(cfg.min_bend_straight_run(33.4), Some(55.0));
        assert_eq!(cfg.min_bend_straight_run(42.2), Some(45.0));
        assert_eq!(cfg.min_bend_straight_run(48.3), Some(110.0));
        assert_eq!(cfg.min_bend_straight_run(219.08), Some(400.0));
        assert_eq!(cfg.min_bend_straight_run(323.8), Some(1050.0));
        assert_eq!(cfg.min_bend_straight_run(999.0), None);

        // 外置配置覆盖：不改执行器代码即可换表
        let custom = BranRuleConfig {
            bend_straight_run_table: vec![BendStraightRunEntry {
                od_mm: 500.0,
                min_straight_mm: 1200.0,
            }],
            od_match_tol_mm: 1.0,
            weld_gap_min_mm: 150.0,
            ..BranRuleConfig::default()
        };
        assert_eq!(custom.min_bend_straight_run(500.0), Some(1200.0));
    }

    #[test]
    fn hyd_007_warns_without_false_positive_when_od_missing_or_out_of_table() {
        let chain = build_chain(vec![
            member("1_1", 0, "ELBO", [0.0, 0.0, 0.0], [100.0, 0.0, 0.0], None),
            member(
                "1_1~1_2",
                1,
                "TUBI",
                [100.0, 0.0, 0.0],
                [120.0, 0.0, 0.0],
                None,
            ),
            member(
                "1_2",
                2,
                "ELBO",
                [120.0, 0.0, 0.0],
                [120.0, 100.0, 0.0],
                None,
            ),
            member(
                "1_2~1_3",
                3,
                "TUBI",
                [120.0, 100.0, 0.0],
                [140.0, 100.0, 0.0],
                Some(999.0),
            ),
            member(
                "1_3",
                4,
                "ELBO",
                [140.0, 100.0, 0.0],
                [200.0, 100.0, 0.0],
                Some(999.0),
            ),
        ]);
        let res = evaluate_chain(
            &chain,
            Some(&["hyd-007".to_string()]),
            &BranRuleConfig::default(),
        );
        let r = &res.results[0];
        assert_eq!(r.checked_pairs, 0);
        assert_eq!(r.violation_total, 0);
        assert_eq!(r.warnings.len(), 2);
    }

    #[test]
    fn hyd_002_3_weld_gap_passes_at_100mm_and_flags_below_100mm() {
        // 第一对焊缝净空 120 mm（通过），第二对净空 65 mm（违规），第三对恰好 100 mm（通过）
        let chain = build_chain(vec![
            weld("1_w1", 0, [0.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w1~1_w2",
                1,
                "TUBI",
                [0.0, 0.0, 0.0],
                [120.0, 0.0, 0.0],
                Some(114.3),
            ),
            weld("1_w2", 2, [120.0, 0.0, 0.0], Some("SHOP"), Some("W-02")),
            member(
                "1_w2~1_w3",
                3,
                "TUBI",
                [120.0, 0.0, 0.0],
                [185.0, 0.0, 0.0],
                Some(114.3),
            ),
            weld("1_w3", 4, [185.0, 0.0, 0.0], Some("ADJUST"), Some("W-03")),
            member(
                "1_w3~1_w4",
                5,
                "TUBI",
                [185.0, 0.0, 0.0],
                [285.0, 0.0, 0.0],
                Some(114.3),
            ),
            weld("1_w4", 6, [285.0, 0.0, 0.0], None, Some("W-04")),
        ]);
        let res = evaluate_chain(
            &chain,
            Some(&["hyd-002-3".to_string()]),
            &BranRuleConfig::default(),
        );
        let r = &res.results[0];
        assert_eq!(r.checked_pairs, 3);
        assert_eq!(r.violation_total, 1);
        let v = &r.violations[0];
        assert_eq!(v.source.refno, "1_w2");
        assert_eq!(v.source.weld_kind, Some(WeldKind::Shop));
        assert_eq!(v.target.refno, "1_w3");
        assert_eq!(v.target.weld_kind, Some(WeldKind::Adjust));
        assert!((v.measured_mm - 65.0).abs() < 1e-6);
        assert!((v.threshold_mm - 100.0).abs() < 1e-6);
        assert!((v.margin_mm - (-35.0)).abs() < 1e-6);
        assert_eq!(v.highlight_refnos, vec!["1_w2", "1_w3"]);
        assert!(v.detail.contains("W-02") && v.detail.contains("W-03"));
    }

    #[test]
    fn bran_rule_selection_runs_all_by_default_and_reports_unknown_ids() {
        let chain = build_chain(vec![
            member(
                "1_1",
                0,
                "ELBO",
                [0.0, 0.0, 0.0],
                [100.0, 0.0, 0.0],
                Some(60.3),
            ),
            member(
                "1_1~1_2",
                1,
                "TUBI",
                [100.0, 0.0, 0.0],
                [250.0, 0.0, 0.0],
                Some(60.3),
            ),
            member(
                "1_2",
                2,
                "ELBO",
                [250.0, 0.0, 0.0],
                [250.0, 100.0, 0.0],
                Some(60.3),
            ),
        ]);
        let all = evaluate_chain(&chain, None, &BranRuleConfig::default());
        assert_eq!(all.rules_run, BRAN_RULES.len());
        assert!(all.warnings.is_empty());

        let unknown = evaluate_chain(
            &chain,
            Some(&["hyd-007".to_string(), "no-such-rule".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(unknown.rules_run, 1);
        assert!(unknown.warnings.iter().any(|w| w.contains("no-such-rule")));
    }

    fn atta(
        refno: &str,
        order: u32,
        pos: [f64; 3],
        spref_name: Option<&str>,
        pad_width: Option<f64>,
        pad_height: Option<f64>,
        with_srto: bool,
    ) -> BranchMember {
        let mut prims = Vec::new();
        if with_srto {
            prims.push(serde_json::json!({
                "kind": "SRTO",
                "phei": pad_width,
                "pdia": pad_height,
            }));
        }
        let desp = match (with_srto, pad_width, pad_height) {
            (false, Some(w), Some(h)) => vec![w, h],
            (false, Some(w), None) => vec![w],
            _ => Vec::new(),
        };
        serde_json::from_value(serde_json::json!({
            "refno": refno,
            "owner_refno": "1_100",
            "start": pos,
            "end": pos,
            "pos": pos,
            "order": order,
            "noun": "ATTA",
            "spref_name": spref_name,
            "desp": desp,
            "rpro_dthi": if with_srto { None } else { pad_height },
            "catalogue_primitives": prims,
        }))
        .expect("ATTA 夹具")
    }

    #[test]
    fn hyd_002_4_ring_to_surface_weld_uses_min_of_2x_wall_and_40_strict_gt() {
        // 1) 薄壁管 OD 114.3 mm → 缺省壁厚 6.02 mm → 阈值 = min(2×6.02, 40) = 12.04 mm
        //    WELD 在 0，焊接护板 ATTA（宽 100，高 8，扣减 58）：
        //    - 位于 65 mm → 净距 65 - 58 = 7 mm ≤ 12.04 → 违规
        //    - 位于 80 mm → 净距 80 - 58 = 22 mm > 12.04 → 通过
        let bad_thin = build_chain(vec![
            weld("1_w1", 0, [0.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w1~1_a1",
                1,
                "TUBI",
                [0.0, 0.0, 0.0],
                [65.0, 0.0, 0.0],
                Some(114.3),
            ),
            atta(
                "1_a1",
                2,
                [65.0, 0.0, 0.0],
                Some("/NPHS/ATTA/PAD-01"),
                Some(100.0),
                Some(8.0),
                false,
            ),
        ]);
        let r_bad = &evaluate_chain(
            &bad_thin,
            Some(&["hyd-002-4".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r_bad.checked_pairs, 1);
        assert_eq!(r_bad.violation_total, 1);
        assert!((r_bad.violations[0].measured_mm - 7.0).abs() < 1e-6);
        assert!((r_bad.violations[0].threshold_mm - 12.04).abs() < 1e-6);
        assert_eq!(r_bad.violations[0].highlight_refnos, vec!["1_w1", "1_a1"]);

        let ok_thin = build_chain(vec![
            weld("1_w1", 0, [0.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w1~1_a1",
                1,
                "TUBI",
                [0.0, 0.0, 0.0],
                [80.0, 0.0, 0.0],
                Some(114.3),
            ),
            atta(
                "1_a1",
                2,
                [80.0, 0.0, 0.0],
                Some("/NPHS/ATTA/PAD-01"),
                Some(100.0),
                Some(8.0),
                false,
            ),
        ]);
        let r_ok = &evaluate_chain(
            &ok_thin,
            Some(&["hyd-002-4".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r_ok.checked_pairs, 1);
        assert_eq!(r_ok.violation_total, 0);

        // 2) 厚壁管：外置壁厚 25 mm → 2×25 = 50 > 40 → 阈值封顶 40 mm，且严格 ＞40 mm
        let mut thick_cfg = BranRuleConfig::default();
        thick_cfg.od_wall_thickness_table = vec![OdWallThicknessEntry {
            od_mm: 323.8,
            wall_thickness_mm: 25.0,
        }];
        // ATTA 位于 100，宽 100 高 10 → 净距恰好 40.0 mm → 严格 ＞40 判违规
        let eq_40 = build_chain(vec![
            weld("1_w1", 0, [0.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w1~1_a1",
                1,
                "TUBI",
                [0.0, 0.0, 0.0],
                [100.0, 0.0, 0.0],
                Some(323.8),
            ),
            atta(
                "1_a1",
                2,
                [100.0, 0.0, 0.0],
                Some("/NPHS/ATTA/PAD-01"),
                Some(100.0),
                Some(10.0),
                false,
            ),
        ]);
        let r_eq = &evaluate_chain(&eq_40, Some(&["hyd-002-4".to_string()]), &thick_cfg).results[0];
        assert_eq!(r_eq.violation_total, 1);
        assert!((r_eq.violations[0].measured_mm - 40.0).abs() < 1e-6);
        assert!((r_eq.violations[0].threshold_mm - 40.0).abs() < 1e-6);

        // ATTA 位于 101 → 净距 41.0 mm > 40 → 通过
        let gt_40 = build_chain(vec![
            weld("1_w1", 0, [0.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w1~1_a1",
                1,
                "TUBI",
                [0.0, 0.0, 0.0],
                [101.0, 0.0, 0.0],
                Some(323.8),
            ),
            atta(
                "1_a1",
                2,
                [101.0, 0.0, 0.0],
                Some("/NPHS/ATTA/PAD-01"),
                Some(100.0),
                Some(10.0),
                false,
            ),
        ]);
        assert_eq!(
            evaluate_chain(&gt_40, Some(&["hyd-002-4".to_string()]), &thick_cfg).results[0]
                .violation_total,
            0
        );
    }

    #[test]
    fn hyd_002_4_atta_type_table_filters_clamps_recognizes_srto_and_supports_custom_override() {
        // 管夹（CLAMP）紧贴环焊缝仅 15 mm，应按非焊接型排除，不误报；
        // 无关键字但带 SRTO 圆环原语（宽 80、高 6）的 ATTA 应按焊接护板识别并检出违规。
        let chain = build_chain(vec![
            weld("1_w1", 0, [0.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w1~1_c1",
                1,
                "TUBI",
                [0.0, 0.0, 0.0],
                [15.0, 0.0, 0.0],
                Some(114.3),
            ),
            atta(
                "1_c1",
                2,
                [15.0, 0.0, 0.0],
                Some("/NPHS/ATTA/CLAMP-01"),
                None,
                None,
                false,
            ),
            member(
                "1_c1~1_s1",
                3,
                "TUBI",
                [15.0, 0.0, 0.0],
                [50.0, 0.0, 0.0],
                Some(114.3),
            ),
            atta(
                "1_s1",
                4,
                [50.0, 0.0, 0.0],
                Some("/NPHS/ATTA/GENERIC"),
                Some(80.0),
                Some(6.0),
                true,
            ),
        ]);
        let r = &evaluate_chain(
            &chain,
            Some(&["hyd-002-4".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r.checked_pairs, 1);
        assert_eq!(r.violation_total, 1);
        assert_eq!(r.violations[0].target.refno, "1_s1");
        // 50 - 80/2 - 6 = 4.0 mm ≤ 12.04 mm
        assert!((r.violations[0].measured_mm - 4.0).abs() < 1e-6);

        // 外置管附件类型表覆盖：普通注释/钢件名与未登记自定义型号默认 0 误报，加入表项后立即接管识别
        let custom_chain = build_chain(vec![
            weld("1_w1", 0, [0.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w1~1_n1",
                1,
                "TUBI",
                [0.0, 0.0, 0.0],
                [8.0, 0.0, 0.0],
                Some(114.3),
            ),
            atta(
                "1_n1",
                2,
                [8.0, 0.0, 0.0],
                Some("/NPHS/STEEL-NOTE-01"),
                None,
                None,
                false,
            ),
            member(
                "1_n1~1_x1",
                3,
                "TUBI",
                [8.0, 0.0, 0.0],
                [10.0, 0.0, 0.0],
                Some(114.3),
            ),
            atta(
                "1_x1",
                4,
                [10.0, 0.0, 0.0],
                Some("/PROJ/CUSTOM_SADDLE_01"),
                None,
                None,
                false,
            ),
        ]);
        // 默认表不含该自定义关键字且不误命中 STEEL/NOTE → 0 误报
        assert_eq!(
            evaluate_chain(
                &custom_chain,
                Some(&["hyd-002-4".to_string()]),
                &BranRuleConfig::default(),
            )
            .results[0]
                .checked_pairs,
            0
        );
        let mut custom_cfg = BranRuleConfig::default();
        custom_cfg
            .atta_type_table
            .welded_keywords
            .push("CUSTOM_SADDLE".to_string());
        assert_eq!(
            evaluate_chain(&custom_chain, Some(&["hyd-002-4".to_string()]), &custom_cfg).results[0]
                .violation_total,
            1
        );
    }

    #[test]
    fn hyd_002_4_no_weld_branch_falls_back_to_pad_formula_and_pad_thickness() {
        // 无显式 WELD 的分支：ELBO(0..100) → TUBI(100..165) → 焊接护板 ATTA(165，宽 100 高 10) → TUBI(165..500)
        // 无 OD 时回退用护板厚 10 → 阈值 min(2×10, 40) = 20 mm；
        // 上游 ELBO 端口距离 = (165 - 100) - 50 - 10 = 5 mm ≤ 20 → 违规；下游末端 = (500 - 165) - 60 = 275 > 20 → 通过
        let chain = build_chain(vec![
            member("1_e1", 0, "ELBO", [0.0, 0.0, 0.0], [100.0, 0.0, 0.0], None),
            member(
                "1_e1~1_a1",
                1,
                "TUBI",
                [100.0, 0.0, 0.0],
                [165.0, 0.0, 0.0],
                None,
            ),
            atta(
                "1_a1",
                2,
                [165.0, 0.0, 0.0],
                Some("/NPHS/ATTA/PAD-02"),
                Some(100.0),
                Some(10.0),
                false,
            ),
            member(
                "1_a1~tail",
                3,
                "TUBI",
                [165.0, 0.0, 0.0],
                [500.0, 0.0, 0.0],
                None,
            ),
        ]);
        let r = &evaluate_chain(
            &chain,
            Some(&["hyd-002-4".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r.checked_pairs, 2);
        assert_eq!(r.violation_total, 1);
        assert_eq!(r.violations[0].source.refno, "1_e1");
        assert_eq!(r.violations[0].target.refno, "1_a1");
        assert!((r.violations[0].measured_mm - 5.0).abs() < 1e-6);
        assert!((r.violations[0].threshold_mm - 20.0).abs() < 1e-6);
    }

    #[test]
    fn layout_018_ring_weld_gap_and_no_weld_atta_fallback() {
        // 1) 有 ≥2 处环焊缝：75 mm < 100 违规，100 mm ≥ 100 通过
        let with_welds = build_chain(vec![
            weld("1_w1", 0, [0.0, 0.0, 0.0], None, Some("W-01")),
            member(
                "1_w1~1_w2",
                1,
                "TUBI",
                [0.0, 0.0, 0.0],
                [75.0, 0.0, 0.0],
                Some(114.3),
            ),
            weld("1_w2", 2, [75.0, 0.0, 0.0], None, Some("W-02")),
            member(
                "1_w2~1_w3",
                3,
                "TUBI",
                [75.0, 0.0, 0.0],
                [175.0, 0.0, 0.0],
                Some(114.3),
            ),
            weld("1_w3", 4, [175.0, 0.0, 0.0], None, Some("W-03")),
        ]);
        let r1 = &evaluate_chain(
            &with_welds,
            Some(&["layout-018".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r1.checked_pairs, 2);
        assert_eq!(r1.violation_total, 1);
        assert!((r1.violations[0].measured_mm - 75.0).abs() < 1e-6);
        assert!((r1.violations[0].threshold_mm - 100.0).abs() < 1e-6);

        // 2) 无焊缝分支：按 ATTA POS - 护板宽/2 - 护板高 与 min(2×厚, 40) 比较
        //    POS = 75, 宽 = 100, 高 = 10 → 75 - 50 - 10 = 15 < 20 → 违规
        let no_weld_bad = build_chain(vec![
            member(
                "head~1_a1",
                0,
                "TUBI",
                [0.0, 0.0, 0.0],
                [75.0, 0.0, 0.0],
                None,
            ),
            atta(
                "1_a1",
                1,
                [75.0, 0.0, 0.0],
                Some("/NPHS/ATTA/PAD-03"),
                Some(100.0),
                Some(10.0),
                false,
            ),
            member(
                "1_a1~tail",
                2,
                "TUBI",
                [75.0, 0.0, 0.0],
                [400.0, 0.0, 0.0],
                None,
            ),
        ]);
        let r2 = &evaluate_chain(
            &no_weld_bad,
            Some(&["layout-018".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r2.violation_total, 1);
        assert!((r2.violations[0].measured_mm - 15.0).abs() < 1e-6);
        assert!((r2.violations[0].threshold_mm - 20.0).abs() < 1e-6);

        //    POS = 80 → 80 - 50 - 10 = 20 ≥ 20 → 通过
        let no_weld_ok = build_chain(vec![
            member(
                "head~1_a1",
                0,
                "TUBI",
                [0.0, 0.0, 0.0],
                [80.0, 0.0, 0.0],
                None,
            ),
            atta(
                "1_a1",
                1,
                [80.0, 0.0, 0.0],
                Some("/NPHS/ATTA/PAD-03"),
                Some(100.0),
                Some(10.0),
                false,
            ),
            member(
                "1_a1~tail",
                2,
                "TUBI",
                [80.0, 0.0, 0.0],
                [400.0, 0.0, 0.0],
                None,
            ),
        ]);
        assert_eq!(
            evaluate_chain(
                &no_weld_ok,
                Some(&["layout-018".to_string()]),
                &BranRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            0
        );
    }

    fn named_member(
        refno: &str,
        order: u32,
        noun: &str,
        name: &str,
        start: [f64; 3],
        end: [f64; 3],
        od: Option<f64>,
    ) -> BranchMember {
        serde_json::from_value(serde_json::json!({
            "refno": refno,
            "owner_refno": "1_100",
            "start": start,
            "end": end,
            "pos": start,
            "order": order,
            "noun": noun,
            "name": name,
            "outside_diameter": od,
        }))
        .expect("named BranchMember 夹具")
    }

    fn build_chain_with_flow(members: Vec<BranchMember>, flow: Option<&str>) -> BranchChain {
        let query = BranchQueryResult {
            branch_refno: "1_100".to_string(),
            flow_direction: flow.map(str::to_string),
            members,
            ..Default::default()
        };
        BranchChain::from_query(RefU64(100), &query).expect("建链应成功")
    }

    #[test]
    fn layout_014_and_inst_033_flow_meter_straight_runs_and_backward_flow() {
        // OD=100 mm → layout-014 要求前 500 mm 后 300 mm；inst-033(MD) 要求前 1000 mm 后 500 mm（semi_auto）
        let mk = |up_len: f64, dn_len: f64, flow: &str| {
            build_chain_with_flow(
                vec![
                    member(
                        "1_e1",
                        0,
                        "ELBO",
                        [-100.0, 0.0, 0.0],
                        [0.0, 0.0, 0.0],
                        Some(100.0),
                    ),
                    member(
                        "1_e1~1_m",
                        1,
                        "TUBI",
                        [0.0, 0.0, 0.0],
                        [up_len, 0.0, 0.0],
                        Some(100.0),
                    ),
                    named_member(
                        "1_m",
                        2,
                        "INST",
                        "/1RCP-MD01",
                        [up_len, 0.0, 0.0],
                        [up_len + 50.0, 0.0, 0.0],
                        Some(100.0),
                    ),
                    member(
                        "1_m~1_e2",
                        3,
                        "TUBI",
                        [up_len + 50.0, 0.0, 0.0],
                        [up_len + 50.0 + dn_len, 0.0, 0.0],
                        Some(100.0),
                    ),
                    member(
                        "1_e2",
                        4,
                        "ELBO",
                        [up_len + 50.0 + dn_len, 0.0, 0.0],
                        [up_len + 50.0 + dn_len, 100.0, 0.0],
                        Some(100.0),
                    ),
                ],
                Some(flow),
            )
        };

        // 正向：前 400 (<500 违规)、后 350 (≥300 通过)
        let fwd_bad = mk(400.0, 350.0, "FORWARD");
        let r14 = &evaluate_chain(
            &fwd_bad,
            Some(&["layout-014".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r14.violation_total, 1);
        assert!((r14.violations[0].measured_mm - 400.0).abs() < 1e-6);
        assert!((r14.violations[0].threshold_mm - 500.0).abs() < 1e-6);

        // 反向（BACKWARD）：此时 350 为前直段 (<500 违规)、400 为后直段 (≥300 通过)
        let bwd_bad = mk(400.0, 350.0, "BACKWARD");
        let r14_b = &evaluate_chain(
            &bwd_bad,
            Some(&["layout-014".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r14_b.violation_total, 1);
        assert!((r14_b.violations[0].measured_mm - 350.0).abs() < 1e-6);

        // 正向达标：前 550 / 后 350 → layout-014 通过
        let fwd_ok = mk(550.0, 350.0, "FORWARD");
        assert_eq!(
            evaluate_chain(
                &fwd_ok,
                Some(&["layout-014".to_string()]),
                &BranRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            0
        );

        // inst-033 (前 10D=1000 / 后 5D=500)：前 800 后 600 → 1 条 semi_auto 违规
        let md_chain = mk(800.0, 600.0, "FORWARD");
        let r33 = &evaluate_chain(
            &md_chain,
            Some(&["inst-033".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r33.violation_total, 1);
        assert_eq!(r33.violations[0].severity, Some("semi_auto"));
        assert!((r33.violations[0].threshold_mm - 1000.0).abs() < 1e-6);
    }

    #[test]
    fn layout_029_and_layout_036_downward_flow_meter_and_vertical_valve_reminder() {
        // 1) 自上而下垂直管（z: 1000 → 0）上的 MD 流量仪表 → layout-029 违规
        let down = build_chain_with_flow(
            vec![
                member("t1", 0, "TUBI", [0.0, 0.0, 1000.0], [0.0, 0.0, 500.0], None),
                named_member(
                    "1_md",
                    1,
                    "INST",
                    "/1RCP-MD01",
                    [0.0, 0.0, 500.0],
                    [0.0, 0.0, 450.0],
                    None,
                ),
                member("t2", 2, "TUBI", [0.0, 0.0, 450.0], [0.0, 0.0, 0.0], None),
            ],
            Some("FORWARD"),
        );
        assert_eq!(
            evaluate_chain(
                &down,
                Some(&["layout-029".to_string()]),
                &BranRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            1
        );

        // 2) 自下而上垂直管（z: 0 → 1000）：FORWARD 通过；BACKWARD 变为自上而下 → 违规
        let up_members = vec![
            member("t1", 0, "TUBI", [0.0, 0.0, 0.0], [0.0, 0.0, 500.0], None),
            named_member(
                "1_ld",
                1,
                "INST",
                "/1RCP-LD01",
                [0.0, 0.0, 500.0],
                [0.0, 0.0, 550.0],
                None,
            ),
            member("t2", 2, "TUBI", [0.0, 0.0, 550.0], [0.0, 0.0, 1000.0], None),
        ];
        let up_fwd = build_chain_with_flow(up_members.clone(), Some("FORWARD"));
        assert_eq!(
            evaluate_chain(
                &up_fwd,
                Some(&["layout-029".to_string()]),
                &BranRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            0
        );
        let up_bwd = build_chain_with_flow(up_members, Some("BACKWARD"));
        assert_eq!(
            evaluate_chain(
                &up_bwd,
                Some(&["layout-029".to_string()]),
                &BranRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            1
        );

        // 3) layout-036：立管上阀门报 reminder；水平管上阀门 0 条
        let vert_valv = build_chain(vec![
            member("t1", 0, "TUBI", [0.0, 0.0, 0.0], [0.0, 0.0, 500.0], None),
            member(
                "1_v1",
                1,
                "VALV",
                [0.0, 0.0, 500.0],
                [0.0, 0.0, 600.0],
                None,
            ),
            member(
                "t2",
                2,
                "TUBI",
                [0.0, 0.0, 600.0],
                [1000.0, 0.0, 600.0],
                None,
            ),
            member(
                "1_v2",
                3,
                "VALV",
                [1000.0, 0.0, 600.0],
                [1100.0, 0.0, 600.0],
                None,
            ),
        ]);
        let r36 = &evaluate_chain(
            &vert_valv,
            Some(&["layout-036".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r36.violation_total, 1);
        assert_eq!(r36.violations[0].source.refno, "1_v1");
        assert_eq!(r36.violations[0].severity, Some("reminder"));
    }

    #[test]
    fn inst_024_min_slope_2_percent_and_ji_shape_final_downleg_exempt() {
        // 1) 单段坡度 1%（ΔZ=10 / 水平 1000）< 2% → 违规
        let bad = build_chain(vec![member(
            "t1",
            0,
            "TUBI",
            [0.0, 0.0, 0.0],
            [1000.0, 0.0, 10.0],
            None,
        )]);
        let r_bad = &evaluate_chain(
            &bad,
            Some(&["inst-024".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r_bad.violation_total, 1);
        assert!((r_bad.violations[0].measured_mm - 1.0).abs() < 1e-3);
        assert!(
            !r_bad.violations[0].highlight_refnos.is_empty(),
            "无实件端点时应回退到 BRAN 自身 refno 以便三维定位"
        );

        // 1b) 实测形如 `24381_145033~24381_145035` 的隐含 TUBI 段应拆出两端实件 refno 供高亮
        let tubi_span = build_chain(vec![member(
            "24381_145033~24381_145035",
            0,
            "TUBI",
            [0.0, 0.0, 0.0],
            [1000.0, 0.0, 0.0],
            None,
        )]);
        let r_span = &evaluate_chain(
            &tubi_span,
            Some(&["inst-024".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r_span.violation_total, 1);
        assert_eq!(r_span.unit, "%");
        assert_eq!(
            r_span.violations[0].highlight_refnos,
            vec!["24381_145033", "24381_145035"]
        );

        // 2) “几”字形管线：竖直上升(ΔZ=+500) → 顶部 3% 达标段(ΔZ=+30/1000) → 末段下行(ΔZ=-10/1000，1% 豁免) → 0 违规
        let ji = build_chain(vec![
            member("t_up", 0, "TUBI", [0.0, 0.0, 0.0], [0.0, 0.0, 500.0], None),
            member("e1", 1, "ELBO", [0.0, 0.0, 500.0], [50.0, 0.0, 550.0], None),
            member(
                "t_top",
                2,
                "TUBI",
                [50.0, 0.0, 550.0],
                [1050.0, 0.0, 580.0],
                None,
            ),
            member(
                "e2",
                3,
                "ELBO",
                [1050.0, 0.0, 580.0],
                [1100.0, 0.0, 550.0],
                None,
            ),
            member(
                "t_down",
                4,
                "TUBI",
                [1100.0, 0.0, 550.0],
                [2100.0, 0.0, 540.0],
                None,
            ),
        ]);
        assert_eq!(
            evaluate_chain(
                &ji,
                Some(&["inst-024".to_string()]),
                &BranRuleConfig::default(),
            )
            .results[0]
                .violation_total,
            0
        );
    }

    #[test]
    fn inst_025_bend_flanking_supports_min_150_and_near_400_and_both_sides() {
        // 弯头 e1：[500,0,0]→[500,20,0]（along 500..520，弯心 510）；上游支架在 510-u，下游支架在 510+d
        let mk = |up: Option<f64>, dn: Option<f64>| {
            let mut m = Vec::new();
            let mut ord = 0u32;
            if let Some(u) = up {
                let pos = 510.0 - u;
                m.push(member(
                    "t0",
                    ord,
                    "TUBI",
                    [0.0, 0.0, 0.0],
                    [pos, 0.0, 0.0],
                    None,
                ));
                ord += 1;
                m.push(named_member(
                    "s_up",
                    ord,
                    "ATTA",
                    "/1SUPP-01",
                    [pos, 0.0, 0.0],
                    [pos, 0.0, 0.0],
                    None,
                ));
                ord += 1;
                m.push(member(
                    "t1",
                    ord,
                    "TUBI",
                    [pos, 0.0, 0.0],
                    [500.0, 0.0, 0.0],
                    None,
                ));
                ord += 1;
            } else {
                m.push(member(
                    "t0",
                    ord,
                    "TUBI",
                    [0.0, 0.0, 0.0],
                    [500.0, 0.0, 0.0],
                    None,
                ));
                ord += 1;
            }
            m.push(member(
                "e1",
                ord,
                "ELBO",
                [500.0, 0.0, 0.0],
                [500.0, 20.0, 0.0],
                None,
            ));
            ord += 1;
            if let Some(d) = dn {
                let y_end = 20.0 + (d - 10.0);
                m.push(member(
                    "t2",
                    ord,
                    "TUBI",
                    [500.0, 20.0, 0.0],
                    [500.0, y_end, 0.0],
                    None,
                ));
                ord += 1;
                m.push(named_member(
                    "s_dn",
                    ord,
                    "ATTA",
                    "/1SUPP-02",
                    [500.0, y_end, 0.0],
                    [500.0, y_end, 0.0],
                    None,
                ));
                ord += 1;
                m.push(member(
                    "t3",
                    ord,
                    "TUBI",
                    [500.0, y_end, 0.0],
                    [500.0, y_end + 200.0, 0.0],
                    None,
                ));
            } else {
                m.push(member(
                    "t2",
                    ord,
                    "TUBI",
                    [500.0, 20.0, 0.0],
                    [500.0, 520.0, 0.0],
                    None,
                ));
            }
            build_chain(m)
        };

        // 200 & 350 → 通过
        assert_eq!(
            evaluate_chain(
                &mk(Some(200.0), Some(350.0)),
                Some(&["inst-025".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            0
        );
        // 100 (<150) & 300 → 违规
        assert_eq!(
            evaluate_chain(
                &mk(Some(100.0), Some(300.0)),
                Some(&["inst-025".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            1
        );
        // 450 & 500（均 >400）→ 违规
        assert_eq!(
            evaluate_chain(
                &mk(Some(450.0), Some(500.0)),
                Some(&["inst-025".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            1
        );
        // 缺下游支架 → 违规
        assert_eq!(
            evaluate_chain(
                &mk(Some(200.0), None),
                Some(&["inst-025".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            1
        );
    }

    #[test]
    fn inst_026_027_028_anchor_first_support_and_horiz_vert_max_spans() {
        // inst-026: 锚固点 CB 距首个 SUPP 1200 mm 通过；800 mm 违规；PF 距 1800 mm 违规
        let anchor_ok = build_chain(vec![
            named_member(
                "a_cb",
                0,
                "ATTA",
                "/1ATTA-CB-01",
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                None,
            ),
            member("t1", 1, "TUBI", [0.0, 0.0, 0.0], [1200.0, 0.0, 0.0], None),
            named_member(
                "s1",
                2,
                "ATTA",
                "/1SUPP-01",
                [1200.0, 0.0, 0.0],
                [1200.0, 0.0, 0.0],
                None,
            ),
        ]);
        assert_eq!(
            evaluate_chain(
                &anchor_ok,
                Some(&["inst-026".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            0
        );
        let anchor_bad = build_chain(vec![
            named_member(
                "a_pf",
                0,
                "ATTA",
                "/1ATTA-PF-01",
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                None,
            ),
            member("t1", 1, "TUBI", [0.0, 0.0, 0.0], [1800.0, 0.0, 0.0], None),
            named_member(
                "s1",
                2,
                "ATTA",
                "/1SUPP-01",
                [1800.0, 0.0, 0.0],
                [1800.0, 0.0, 0.0],
                None,
            ),
        ]);
        assert_eq!(
            evaluate_chain(
                &anchor_bad,
                Some(&["inst-026".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            1
        );

        // inst-027（水平 ≤1200）与 inst-028（垂直 ≤1500）：
        // 水平段两跨：1100（过）+ 1350（27 违规，28 忽略）；
        // 垂直段两跨：1400（过）+ 1650（28 违规，27 忽略）
        let spans = build_chain(vec![
            named_member(
                "sh1",
                0,
                "ATTA",
                "/1SUPP-H1",
                [0.0, 0.0, 0.0],
                [0.0, 0.0, 0.0],
                None,
            ),
            member("th1", 1, "TUBI", [0.0, 0.0, 0.0], [1100.0, 0.0, 0.0], None),
            named_member(
                "sh2",
                2,
                "ATTA",
                "/1SUPP-H2",
                [1100.0, 0.0, 0.0],
                [1100.0, 0.0, 0.0],
                None,
            ),
            member(
                "th2",
                3,
                "TUBI",
                [1100.0, 0.0, 0.0],
                [2450.0, 0.0, 0.0],
                None,
            ),
            named_member(
                "sh3",
                4,
                "ATTA",
                "/1SUPP-H3",
                [2450.0, 0.0, 0.0],
                [2450.0, 0.0, 0.0],
                None,
            ),
            member(
                "e1",
                5,
                "ELBO",
                [2450.0, 0.0, 0.0],
                [2500.0, 0.0, 50.0],
                None,
            ),
            named_member(
                "sv1",
                6,
                "ATTA",
                "/1SUPP-V1",
                [2500.0, 0.0, 50.0],
                [2500.0, 0.0, 50.0],
                None,
            ),
            member(
                "tv1",
                7,
                "TUBI",
                [2500.0, 0.0, 50.0],
                [2500.0, 0.0, 1450.0],
                None,
            ),
            named_member(
                "sv2",
                8,
                "ATTA",
                "/1SUPP-V2",
                [2500.0, 0.0, 1450.0],
                [2500.0, 0.0, 1450.0],
                None,
            ),
            member(
                "tv2",
                9,
                "TUBI",
                [2500.0, 0.0, 1450.0],
                [2500.0, 0.0, 3100.0],
                None,
            ),
            named_member(
                "sv3",
                10,
                "ATTA",
                "/1SUPP-V3",
                [2500.0, 0.0, 3100.0],
                [2500.0, 0.0, 3100.0],
                None,
            ),
        ]);
        let r27 = &evaluate_chain(
            &spans,
            Some(&["inst-027".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r27.checked_pairs, 2);
        assert_eq!(r27.violation_total, 1);
        assert!((r27.violations[0].measured_mm - 1350.0).abs() < 1e-6);

        let r28 = &evaluate_chain(
            &spans,
            Some(&["inst-028".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r28.checked_pairs, 2);
        assert_eq!(r28.violation_total, 1);
        assert!((r28.violations[0].measured_mm - 1650.0).abs() < 1e-6);
    }

    #[test]
    fn inst_030_double_bend_support_principle_under_and_over_1000mm() {
        let mk = |a: f64, c: f64, b: f64, c_supp_name: Option<&str>| {
            let mut m = vec![
                named_member(
                    "sa",
                    0,
                    "ATTA",
                    "/1SUPP-A",
                    [0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0],
                    None,
                ),
                member("ta", 1, "TUBI", [0.0, 0.0, 0.0], [a, 0.0, 0.0], None),
                member("e1", 2, "ELBO", [a, 0.0, 0.0], [a, 20.0, 0.0], None),
            ];
            let mut ord = 3u32;
            if let Some(cname) = c_supp_name {
                m.push(member(
                    "tc1",
                    ord,
                    "TUBI",
                    [a, 20.0, 0.0],
                    [a, 20.0 + c / 2.0, 0.0],
                    None,
                ));
                ord += 1;
                m.push(named_member(
                    "sc",
                    ord,
                    "ATTA",
                    cname,
                    [a, 20.0 + c / 2.0, 0.0],
                    [a, 20.0 + c / 2.0, 0.0],
                    None,
                ));
                ord += 1;
                m.push(member(
                    "tc2",
                    ord,
                    "TUBI",
                    [a, 20.0 + c / 2.0, 0.0],
                    [a, 20.0 + c, 0.0],
                    None,
                ));
                ord += 1;
            } else {
                m.push(member(
                    "tc",
                    ord,
                    "TUBI",
                    [a, 20.0, 0.0],
                    [a, 20.0 + c, 0.0],
                    None,
                ));
                ord += 1;
            }
            m.push(member(
                "e2",
                ord,
                "ELBO",
                [a, 20.0 + c, 0.0],
                [a + 20.0, 20.0 + c, 0.0],
                None,
            ));
            ord += 1;
            m.push(member(
                "tb",
                ord,
                "TUBI",
                [a + 20.0, 20.0 + c, 0.0],
                [a + 20.0 + b, 20.0 + c, 0.0],
                None,
            ));
            ord += 1;
            m.push(named_member(
                "sb",
                ord,
                "ATTA",
                "/1SUPP-B",
                [a + 20.0 + b, 20.0 + c, 0.0],
                [a + 20.0 + b, 20.0 + c, 0.0],
                None,
            ));
            build_chain(m)
        };

        // A+B+C = 700 ≤ 1000, C 无支架, A=200>150, B=200>150 → 通过
        assert_eq!(
            evaluate_chain(
                &mk(200.0, 300.0, 200.0, None),
                Some(&["inst-030".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            0
        );
        // A+B+C = 700 ≤ 1000 但 C 段设了支架 → 违规
        assert_eq!(
            evaluate_chain(
                &mk(200.0, 300.0, 200.0, Some("/1SUPP-C")),
                Some(&["inst-030".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            1
        );
        // A+B+C = 620 ≤ 1000 但 A=120 ≤ 150 → 违规
        assert_eq!(
            evaluate_chain(
                &mk(120.0, 300.0, 200.0, None),
                Some(&["inst-030".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            1
        );
        // A+B+C = 1300 > 1000 且 C 段无 GL 支架 → 违规
        assert_eq!(
            evaluate_chain(
                &mk(400.0, 500.0, 400.0, None),
                Some(&["inst-030".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            1
        );
        // A+B+C = 1300 > 1000 且 C 段设 1 个 GL 支架 → 通过
        assert_eq!(
            evaluate_chain(
                &mk(400.0, 500.0, 400.0, Some("/1SUPP-GL01")),
                Some(&["inst-030".to_string()]),
                &BranRuleConfig::default()
            )
            .results[0]
                .violation_total,
            0
        );
    }

    fn hvac_member(
        refno: &str,
        order: u32,
        noun: &str,
        start: [f64; 3],
        end: [f64; 3],
        spref: Option<&str>,
        desp: Vec<f64>,
    ) -> BranchMember {
        serde_json::from_value(serde_json::json!({
            "refno": refno,
            "owner_refno": "1_200",
            "start": start,
            "end": end,
            "pos": start,
            "order": order,
            "noun": noun,
            "spref_name": spref,
            "desp": desp,
        }))
        .expect("HVAC BranchMember 夹具")
    }

    #[test]
    fn hvac_017_and_hvac_018_duct_joint_consistency_and_tail_cap_or_mesh() {
        // 1) hvac-017: 尺寸不一致（400x300 vs 500x300）+ 端点错位 20 mm → 2 条违规；末端是 STRT 且无尾连接 → hvac-018 违规
        let bad = build_chain(vec![
            hvac_member(
                "d1",
                0,
                "STRT",
                [0.0, 0.0, 0.0],
                [1000.0, 0.0, 0.0],
                None,
                vec![400.0, 300.0],
            ),
            hvac_member(
                "d2",
                1,
                "STRT",
                [1000.0, 0.0, 0.0],
                [2000.0, 0.0, 0.0],
                None,
                vec![500.0, 300.0],
            ),
            hvac_member(
                "d3",
                2,
                "STRT",
                [2020.0, 0.0, 0.0],
                [3000.0, 0.0, 0.0],
                None,
                vec![500.0, 300.0],
            ),
        ]);
        let r = evaluate_chain(
            &bad,
            Some(&["hvac-017".to_string(), "hvac-018".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(r.results[0].violation_total, 2);
        assert_eq!(r.results[1].violation_total, 1);

        // 2) 对齐且同尺寸 + 末端 MESH → 0 违规
        let ok = build_chain(vec![
            hvac_member(
                "d1",
                0,
                "STRT",
                [0.0, 0.0, 0.0],
                [1000.0, 0.0, 0.0],
                None,
                vec![400.0, 300.0],
            ),
            hvac_member(
                "d2",
                1,
                "MESH",
                [1000.0, 0.0, 0.0],
                [1050.0, 0.0, 0.0],
                None,
                vec![400.0, 300.0],
            ),
        ]);
        let r_ok = evaluate_chain(
            &ok,
            Some(&["hvac-017".to_string(), "hvac-018".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(r_ok.results[0].violation_total, 0);
        assert_eq!(r_ok.results[1].violation_total, 0);
    }

    #[test]
    fn hvac_020_brco_chamfer_and_hvac_021_bend_inner_radius() {
        // hvac-020: RSBRCO 违规、DESPARAM[7]=80 (<100) 违规、DESPARAM[7]=100 通过
        // hvac-021: 矩形弯头 DESPARAM[9]=80 (≠100) 违规、DESPARAM[9]=100 通过；
        //           圆管弯头(DIAM) DESPARAM[3]=250、DESPARAM[9]=200 (≠250) 违规、DESPARAM[9]=250 通过
        let mut d_brco_bad = vec![0.0; 7];
        d_brco_bad[6] = 80.0;
        let mut d_brco_ok = vec![0.0; 7];
        d_brco_ok[6] = 100.0;
        let mut rect_bad = vec![0.0; 9];
        rect_bad[2] = 400.0;
        rect_bad[8] = 80.0;
        let mut rect_ok = vec![0.0; 9];
        rect_ok[2] = 400.0;
        rect_ok[8] = 100.0;
        let mut round_bad = vec![0.0; 9];
        round_bad[2] = 250.0;
        round_bad[8] = 200.0;
        let mut round_ok = vec![0.0; 9];
        round_ok[2] = 250.0;
        round_ok[8] = 250.0;

        let chain = build_chain(vec![
            hvac_member(
                "brco1",
                0,
                "BRCO",
                [0.0, 0.0, 0.0],
                [100.0, 0.0, 0.0],
                Some("/HVAC/RSBRCO-01"),
                d_brco_ok.clone(),
            ),
            hvac_member(
                "brco2",
                1,
                "BRCO",
                [100.0, 0.0, 0.0],
                [200.0, 0.0, 0.0],
                Some("/HVAC/BRCO-02"),
                d_brco_bad,
            ),
            hvac_member(
                "brco3",
                2,
                "BRCO",
                [200.0, 0.0, 0.0],
                [300.0, 0.0, 0.0],
                Some("/HVAC/BRCO-03"),
                d_brco_ok,
            ),
            hvac_member(
                "b1",
                3,
                "BEND",
                [300.0, 0.0, 0.0],
                [400.0, 100.0, 0.0],
                Some("/HVAC/RECT-BEND"),
                rect_bad,
            ),
            hvac_member(
                "b2",
                4,
                "BEND",
                [400.0, 100.0, 0.0],
                [500.0, 200.0, 0.0],
                Some("/HVAC/RECT-BEND"),
                rect_ok,
            ),
            hvac_member(
                "b3",
                5,
                "BEND",
                [500.0, 200.0, 0.0],
                [600.0, 300.0, 0.0],
                Some("/HVAC/DIAM-BEND"),
                round_bad,
            ),
            hvac_member(
                "b4",
                6,
                "BEND",
                [600.0, 300.0, 0.0],
                [700.0, 400.0, 0.0],
                Some("/HVAC/DIAM-BEND"),
                round_ok,
            ),
        ]);
        let r = evaluate_chain(
            &chain,
            Some(&["hvac-020".to_string(), "hvac-021".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(r.results[0].checked_pairs, 3);
        assert_eq!(r.results[0].violation_total, 2); // brco1(RSBRCO) + brco2(80<100)
        assert_eq!(r.results[1].checked_pairs, 4);
        assert_eq!(r.results[1].violation_total, 2); // b1(rect 80≠100) + b3(round 200≠250)
    }

    #[test]
    fn inst_029_bend_supports_vary_by_process_temperature_table() {
        // 弯头 e1 (along 500..520, 中心 510)，上游支架距 250 mm，下游支架距 450 mm：
        // - 50℃（≤60℃ 区间 [150, 400]）：下游 450 > 400 → 1 条违规
        // - 200℃（≤300℃ 区间 [300, 600]）：上游 250 < 300 → 1 条违规
        // - 120℃（≤150℃ 区间 [200, 500]）：250 与 450 均落入区间 → 0 违规
        let chain = build_chain(vec![
            member("t0", 0, "TUBI", [0.0, 0.0, 0.0], [260.0, 0.0, 0.0], None),
            named_member(
                "su",
                1,
                "ATTA",
                "/1SUPP-U",
                [260.0, 0.0, 0.0],
                [260.0, 0.0, 0.0],
                None,
            ),
            member("t1", 2, "TUBI", [260.0, 0.0, 0.0], [500.0, 0.0, 0.0], None),
            member("e1", 3, "ELBO", [500.0, 0.0, 0.0], [500.0, 20.0, 0.0], None),
            member(
                "t2",
                4,
                "TUBI",
                [500.0, 20.0, 0.0],
                [500.0, 460.0, 0.0],
                None,
            ),
            named_member(
                "sd",
                5,
                "ATTA",
                "/1SUPP-D",
                [500.0, 460.0, 0.0],
                [500.0, 460.0, 0.0],
                None,
            ),
        ]);
        let mut cfg50 = BranRuleConfig::default();
        cfg50.process_temp_c = Some(50.0);
        assert_eq!(
            evaluate_chain(&chain, Some(&["inst-029".into()]), &cfg50).results[0].violation_total,
            1
        );
        let mut cfg120 = BranRuleConfig::default();
        cfg120.process_temp_c = Some(120.0);
        assert_eq!(
            evaluate_chain(&chain, Some(&["inst-029".into()]), &cfg120).results[0].violation_total,
            0
        );
        let mut cfg200 = BranRuleConfig::default();
        cfg200.process_temp_c = Some(200.0);
        assert_eq!(
            evaluate_chain(&chain, Some(&["inst-029".into()]), &cfg200).results[0].violation_total,
            1
        );
    }

    #[test]
    fn instrument_tubing_rules_only_run_on_instrument_tubing_by_default() {
        let chain = build_chain(vec![
            member("1_1", 0, "ELBO", [0.0, 0.0, 0.0], [100.0, 0.0, 0.0], Some(114.3)),
            member("1_1~1_2", 1, "TUBI", [100.0, 0.0, 0.0], [350.0, 0.0, 0.0], Some(114.3)),
            member("1_2", 2, "ELBO", [350.0, 0.0, 0.0], [350.0, 100.0, 0.0], Some(114.3)),
        ]);
        let cfg = BranRuleConfig::default();
        let ids = |res: &BranRuleCheckResponse| res.results.iter().map(|r| r.id).collect::<Vec<_>>();
        let tubing_only = [
            "inst-024", "inst-025", "inst-026", "inst-027", "inst-028", "inst-029", "inst-030",
        ];

        let process = evaluate_chain_in_scope(&chain, None, &cfg, BranScope::default());
        assert!(ids(&process).iter().all(|id| !tubing_only.contains(id)));
        assert!(ids(&process).contains(&"inst-033"), "通风流量计规则不属于仪表管专用");
        assert_eq!(process.rules_run, BRAN_RULES.len() - tubing_only.len());
        assert!(process.warnings.iter().any(|w| w.contains("inst-025")));

        let tubing = BranScope {
            instrument_tubing: true,
            respect_scope: false,
        };
        assert_eq!(
            evaluate_chain_in_scope(&chain, None, &cfg, tubing).rules_run,
            BRAN_RULES.len()
        );

        let explicit = evaluate_chain_in_scope(
            &chain,
            Some(&["inst-025".to_string()]),
            &cfg,
            BranScope::default(),
        );
        assert_eq!(ids(&explicit), vec!["inst-025"], "显式点名的规则照常跑");

        let filtered = evaluate_chain_in_scope(
            &chain,
            Some(&["inst-025".to_string(), "inst-033".to_string()]),
            &cfg,
            BranScope {
                instrument_tubing: false,
                respect_scope: true,
            },
        );
        assert_eq!(
            ids(&filtered),
            vec!["inst-033"],
            "开启 respect_scope 时，按专业筛选传入的仪表管规则仍按范围跳过"
        );
        assert!(filtered.warnings.iter().any(|w| w.contains("inst-025")));

        let all_skipped = evaluate_chain_in_scope(
            &chain,
            Some(&["inst-025".to_string()]),
            &cfg,
            BranScope {
                instrument_tubing: false,
                respect_scope: true,
            },
        );
        assert_eq!(all_skipped.rules_run, 0, "全部点名规则被跳过时不得退回跑全量规则");
        assert!(all_skipped.warnings.iter().any(|w| w.contains("inst-025")));
    }

    #[test]
    fn run_all_sorts_violations_by_worst_margin_before_truncating() {
        let chain_at = |branch_id: u64, run_mm: f64| {
            let mut c = build_chain(vec![
                member("1_1", 0, "ELBO", [0.0, 0.0, 0.0], [100.0, 0.0, 0.0], Some(114.3)),
                member(
                    "1_1~1_2",
                    1,
                    "TUBI",
                    [100.0, 0.0, 0.0],
                    [100.0 + run_mm, 0.0, 0.0],
                    Some(114.3),
                ),
                member(
                    "1_2",
                    2,
                    "ELBO",
                    [100.0 + run_mm, 0.0, 0.0],
                    [100.0 + run_mm, 100.0, 0.0],
                    Some(114.3),
                ),
            ]);
            c.branch_refno = RefU64(branch_id);
            c
        };
        let cfg = BranRuleConfig::default();
        let ids = vec!["hyd-007".to_string()];
        let mut per_branch = Vec::new();
        for i in 1..=505u64 {
            // 前 504 根轻微违规（直段 160 mm），最后一根最严重（直段 10 mm）
            let run_mm = if i == 505 { 10.0 } else { 160.0 };
            per_branch.push(evaluate_chain(&chain_at(i, run_mm), Some(&ids), &cfg));
        }
        let worst_branch = RefU64(505).to_pdms_str();
        let all = aggregate_run_all(per_branch, Some(&ids), 505, Vec::new(), 12);
        let hyd = &all.results[0];
        assert_eq!(hyd.violation_total, 505);
        assert!(hyd.truncated);
        assert_eq!(hyd.violations.len(), MAX_VIOLATIONS_PER_RULE);
        assert_eq!(
            hyd.violations[0].branch_refno, worst_branch,
            "靠后 BRAN 上的最严重违规必须排在截断列表首位，不能被前面的轻微违规挤掉"
        );
    }

    #[test]
    fn run_all_aggregates_per_branch_results_by_rule() {
        let chain_with_run = |run_mm: f64| {
            build_chain(vec![
                member("1_1", 0, "ELBO", [0.0, 0.0, 0.0], [100.0, 0.0, 0.0], Some(114.3)),
                member(
                    "1_1~1_2",
                    1,
                    "TUBI",
                    [100.0, 0.0, 0.0],
                    [100.0 + run_mm, 0.0, 0.0],
                    Some(114.3),
                ),
                member(
                    "1_2",
                    2,
                    "ELBO",
                    [100.0 + run_mm, 0.0, 0.0],
                    [100.0 + run_mm, 100.0, 0.0],
                    Some(114.3),
                ),
            ])
        };
        let cfg = BranRuleConfig::default();
        let ids = vec!["hyd-007".to_string()];
        let short = evaluate_chain(&chain_with_run(100.0), Some(&ids), &cfg);
        let long = evaluate_chain(&chain_with_run(250.0), Some(&ids), &cfg);
        assert_eq!(short.results[0].violation_total, 1);
        assert_eq!(long.results[0].violation_total, 0);
        let short_refno = short.branch_refno.clone();

        let all = aggregate_run_all(
            vec![short, long],
            Some(&ids),
            3,
            vec!["1/999: 成员表为空".to_string()],
            7,
        );
        assert_eq!(
            (all.brans_total, all.brans_checked, all.brans_failed, all.rules_run),
            (3, 2, 1, 1)
        );
        let hyd = &all.results[0];
        assert_eq!(
            (hyd.id, hyd.brans_checked, hyd.checked_pairs, hyd.violation_total),
            ("hyd-007", 2, 2, 1)
        );
        assert_eq!(hyd.violations[0].branch_refno, short_refno);
        assert!(all.warnings.iter().any(|w| w.contains("1/999")));
    }

    #[test]
    fn layout_014_and_029_ignore_field_and_weld_substring_false_positives() {
        // Non-flow transmitter named FIELD-PT01 on a downward vertical pipe with < 5D run:
        // "LD" is a substring of "FIELD" and must NOT match flow-meter codes MD/LD/SD.
        let field_chain = build_chain(vec![
            member(
                "1_e1",
                0,
                "ELBO",
                [0.0, 0.0, 1200.0],
                [0.0, 0.0, 1000.0],
                Some(100.0),
            ),
            member(
                "1_e1~1_f",
                1,
                "TUBI",
                [0.0, 0.0, 1000.0],
                [0.0, 0.0, 800.0],
                Some(100.0),
            ),
            named_member(
                "1_f",
                2,
                "INST",
                "/RC-C-INST-FIELD-PT01",
                [0.0, 0.0, 800.0],
                [0.0, 0.0, 790.0],
                Some(100.0),
            ),
            member(
                "1_f~1_e2",
                3,
                "TUBI",
                [0.0, 0.0, 790.0],
                [0.0, 0.0, 690.0],
                Some(100.0),
            ),
        ]);
        let field_res = evaluate_chain(
            &field_chain,
            Some(&["layout-014".to_string(), "layout-029".to_string()]),
            &BranRuleConfig::default(),
        );
        for r in &field_res.results {
            assert_eq!(
                r.checked_pairs, 0,
                "FIELD-PT01 must not trigger flow-meter rule {}: {:?}",
                r.id, r.violations
            );
        }

        // Valid delimited flow-meter codes MD / LD / SD MUST still match
        for code in ["/RC-C-INST-MD-UP-FAIL", "1RCP001MD", "/RC-C-INST-LD-DN-FAIL", "/RC-C-INST-SD-BWD-FAIL"] {
            let meter_chain = build_chain(vec![
                member(
                    "1_e1",
                    0,
                    "ELBO",
                    [0.0, 0.0, 1200.0],
                    [0.0, 0.0, 1000.0],
                    Some(100.0),
                ),
                member(
                    "1_e1~1_m",
                    1,
                    "TUBI",
                    [0.0, 0.0, 1000.0],
                    [0.0, 0.0, 800.0],
                    Some(100.0),
                ),
                named_member(
                    "1_m",
                    2,
                    "INST",
                    code,
                    [0.0, 0.0, 800.0],
                    [0.0, 0.0, 790.0],
                    Some(100.0),
                ),
                member(
                    "1_m~1_e2",
                    3,
                    "TUBI",
                    [0.0, 0.0, 790.0],
                    [0.0, 0.0, 690.0],
                    Some(100.0),
                ),
            ]);
            let res = evaluate_chain(
                &meter_chain,
                Some(&["layout-014".to_string(), "layout-029".to_string()]),
                &BranRuleConfig::default(),
            );
            assert_eq!(res.results[0].violation_total, 2, "flow meter {code} must fail 5D & 3D");
            assert_eq!(res.results[1].violation_total, 1, "flow meter {code} must fail downward vertical");
        }
    }

    #[test]
    fn flow_back_dabacon_token_reverses_layout_014_and_029() {
        let mut chain_014 = build_chain(vec![
            member(
                "1_e1",
                0,
                "ELBO",
                [0.0, 0.0, 0.0],
                [150.0, 0.0, 0.0],
                Some(100.0),
            ),
            member(
                "1_e1~1_m",
                1,
                "TUBI",
                [150.0, 0.0, 0.0],
                [856.0, 0.0, 0.0],
                Some(100.0),
            ),
            named_member(
                "1_m",
                2,
                "INST",
                "/RC-C-INST-SD-BWD-FAIL",
                [856.0, 0.0, 0.0],
                [860.0, 0.0, 0.0],
                Some(100.0),
            ),
            member(
                "1_m~1_e2",
                3,
                "TUBI",
                [860.0, 0.0, 0.0],
                [1266.0, 0.0, 0.0],
                Some(100.0),
            ),
            member(
                "1_e2",
                4,
                "ELBO",
                [1266.0, 0.0, 0.0],
                [1266.0, 150.0, 0.0],
                Some(100.0),
            ),
        ]);
        chain_014.flow_direction = Some("BACK".to_string());
        let res_014 = evaluate_chain(
            &chain_014,
            Some(&["layout-014".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(
            res_014.results[0].violation_total, 1,
            "FLOW BACK makes tail-side 406 mm straight run the 5D upstream run and must fail"
        );

        let mut chain_029 = build_chain(vec![
            member(
                "2_h~2_m",
                0,
                "TUBI",
                [0.0, 0.0, 800.0],
                [0.0, 0.0, 1795.0],
                Some(100.0),
            ),
            named_member(
                "2_m",
                1,
                "INST",
                "/RC-C-INST-029-SD-BWD-TRAP",
                [0.0, 0.0, 1795.0],
                [0.0, 0.0, 1805.0],
                Some(100.0),
            ),
            member(
                "2_m~2_t",
                2,
                "TUBI",
                [0.0, 0.0, 1805.0],
                [0.0, 0.0, 2800.0],
                Some(100.0),
            ),
        ]);
        chain_029.flow_direction = Some("BACK".to_string());
        let res_029 = evaluate_chain(
            &chain_029,
            Some(&["layout-029".to_string()]),
            &BranRuleConfig::default(),
        );
        assert_eq!(
            res_029.results[0].violation_total, 1,
            "upward +Z pipe with FLOW BACK has downward net flow and must fail layout-029"
        );
    }

    #[test]
    fn passthrough_atta_preceding_unsplit_host_tubi_projects_true_along_mm() {
        // Matches mbd::branch_query member order for !SPKBRK ATTA inside an unsplit TUBI:
        // [Head~ELBO, ELBO, ATTA, ELBO~Tail].
        let pass_chain = build_chain(vec![
            member(
                "1_b~1_e1",
                0,
                "TUBI",
                [0.0, 0.0, 0.0],
                [0.0, 347.6, 0.0],
                Some(114.3),
            ),
            member(
                "1_e1",
                1,
                "ELBO",
                [0.0, 347.6, 0.0],
                [152.4, 500.0, 0.0],
                Some(114.3),
            ),
            atta(
                "1_a1",
                2,
                [500.0, 500.0, 0.0],
                Some("/RC-LAYOUT-SPEC/NPHS-ATTA-PAD-03"),
                Some(100.0),
                Some(10.0),
                true,
            ),
            member(
                "1_e1~Tail",
                3,
                "TUBI",
                [152.4, 500.0, 0.0],
                [1500.0, 500.0, 0.0],
                Some(114.3),
            ),
        ]);
        let r_pass = &evaluate_chain(
            &pass_chain,
            Some(&["layout-018".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(
            r_pass.violation_total, 0,
            "347.6 mm downstream - 60 mm pad = 287.6 mm must pass layout-018: {:?}",
            r_pass.violations
        );

        let fail_chain = build_chain(vec![
            member(
                "2_b~2_e1",
                0,
                "TUBI",
                [0.0, 0.0, 0.0],
                [0.0, 347.6, 0.0],
                Some(114.3),
            ),
            member(
                "2_e1",
                1,
                "ELBO",
                [0.0, 347.6, 0.0],
                [152.4, 500.0, 0.0],
                Some(114.3),
            ),
            atta(
                "2_a1",
                2,
                [217.0, 500.0, 0.0],
                Some("/RC-LAYOUT-SPEC/NPHS-ATTA-PAD-03"),
                Some(100.0),
                Some(10.0),
                true,
            ),
            member(
                "2_e1~Tail",
                3,
                "TUBI",
                [152.4, 500.0, 0.0],
                [1500.0, 500.0, 0.0],
                Some(114.3),
            ),
        ]);
        let r_fail = &evaluate_chain(
            &fail_chain,
            Some(&["layout-018".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r_fail.violation_total, 1, "64.6 mm - 60 mm = 4.6 mm must fail");
        assert!((r_fail.violations[0].measured_mm - 4.6).abs() < 0.2);

        // 1 WELD + ATTA in [WELD, ATTA, WELD~Tail] order
        let one_weld = build_chain(vec![
            weld("3_w1", 0, [500.0, 0.0, 0.0], None, Some("W-1")),
            atta(
                "3_a1",
                1,
                [565.0, 0.0, 0.0],
                Some("/RC-LAYOUT-SPEC/NPHS-ATTA-PAD-03"),
                Some(100.0),
                Some(10.0),
                true,
            ),
            member(
                "3_w1~Tail",
                2,
                "TUBI",
                [500.0, 0.0, 0.0],
                [2000.0, 0.0, 0.0],
                Some(114.3),
            ),
        ]);
        let r_1w = &evaluate_chain(
            &one_weld,
            Some(&["layout-018".to_string()]),
            &BranRuleConfig::default(),
        )
        .results[0];
        assert_eq!(r_1w.violation_total, 1, "65 mm - 60 mm = 5 mm from 1st WELD must fail");
        assert!((r_1w.violations[0].measured_mm - 5.0).abs() < 0.2);
    }
}
