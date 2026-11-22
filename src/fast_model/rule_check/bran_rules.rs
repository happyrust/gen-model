//! 表驱动 BRAN 拓扑校验规则（S3 族，基于 [`super::bran::BranchChain`]，GitHub #174）。
//!
//! 首批落地两条纯 BRAN 拓扑规则：
//!
//! - `hyd-007`（水工#7，GitHub #320）：相邻弯管（`ELBO` / `BEND`）间直管段最小距离（按外径对照表）；
//! - `hyd-002-3`（水工#2-3，GitHub #314）：两个管道环焊缝（`WELD`）净空距离 ≥ 100 mm。
//!
//! 所有规则阈值与外径对照表均落在 [`BranRuleConfig`]（可序列化/反序列化，支持外置配置覆盖，不写死），
//! 新规则只需在 [`BRAN_RULES`] 表增加条目并在分发器补对应判定。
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

/// 水工#2-3（#314）缺省两管道环焊缝净空最小距离（mm）。
pub const DEFAULT_WELD_GAP_MIN_MM: f64 = 100.0;

/// 外径匹配容差（mm）：缺省表的最小相邻管径间隔为 3.4 mm（10.3 ↔ 13.7），1.0 mm 足以吸收浮点/换算误差且不会串档。
pub const DEFAULT_OD_MATCH_TOL_MM: f64 = 1.0;

/// 外径 → 最小直管段表项（可外置到配置文件）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BendStraightRunEntry {
    pub od_mm: f64,
    pub min_straight_mm: f64,
}

/// BRAN 拓扑规则的可外置配置（阈值与外径对照表）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BranRuleConfig {
    /// 水工#7（#320）：外径 → 相邻弯管间最小直管段对照表（mm）。
    pub bend_straight_run_table: Vec<BendStraightRunEntry>,
    /// 外径查表匹配容差（mm）。
    pub od_match_tol_mm: f64,
    /// 水工#2-3（#314）：两个管道环焊缝最小净空距离（mm）。
    pub weld_gap_min_mm: f64,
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
}
