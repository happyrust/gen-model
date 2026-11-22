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
            unit: UNIT,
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
    pub source: BranElemRefJson,
    pub target: BranElemRefJson,
    pub measured_mm: f64,
    pub threshold_mm: f64,
    /// `measured_mm - threshold_mm`：负值为缺口量。
    pub margin_mm: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outside_diameter_mm: Option<f64>,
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
    if !elem.implicit && !out.iter().any(|r| r == &elem.refno) {
        out.push(elem.refno.clone());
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
            source: BranElemRefJson::from_elem(elem_a),
            target: BranElemRefJson::from_elem(elem_b),
            measured_mm: straight_mm,
            threshold_mm,
            margin_mm,
            outside_diameter_mm: Some(od_mm),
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
            source: BranElemRefJson::from_elem(elem_a),
            target: BranElemRefJson::from_elem(elem_b),
            measured_mm: gap.gap_mm,
            threshold_mm,
            margin_mm,
            outside_diameter_mm: None,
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
            } else if atta_idx > 0 {
                anchors.push((0, 0.0, "分支首端"));
            }

            let (_, dn_boundary) = chain.run_boundary(atta_idx, Dir::Downstream);
            if let Some(dn_idx) = dn_boundary {
                anchors.push((dn_idx, chain.elems[dn_idx].along_start_mm, "下游管件端口"));
            } else if atta_idx + 1 < chain.elems.len() {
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
                source: BranElemRefJson::from_elem(anchor_elem),
                target: BranElemRefJson::from_elem(atta),
                measured_mm,
                threshold_mm,
                margin_mm,
                outside_diameter_mm: od_mm,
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

fn finalize_result(
    rule: &'static BranRuleSpec,
    checked_pairs: usize,
    mut violations: Vec<BranViolationJson>,
    warnings: Vec<String>,
) -> BranRuleResultJson {
    violations.sort_by(|a, b| a.margin_mm.total_cmp(&b.margin_mm));
    let violation_total = violations.len();
    let truncated = violation_total > MAX_VIOLATIONS_PER_RULE;
    violations.truncate(MAX_VIOLATIONS_PER_RULE);
    BranRuleResultJson {
        id: rule.id,
        issue: rule.issue,
        discipline: rule.discipline,
        title: rule.title,
        requirement: rule.requirement,
        unit: UNIT,
        checked_pairs,
        violation_total,
        violations,
        truncated,
        warnings,
    }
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

    let results: Vec<BranRuleResultJson> = rules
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
        })
        .collect();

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
}
