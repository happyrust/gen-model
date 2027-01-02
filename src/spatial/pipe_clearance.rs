//! `GET /api/v1/spatial/pipe-clearance`（plant3d-web #61）：两条 BRAN 的**直管身**之间的解析外表面净距。
//! **几何**：直管身是圆柱，轴线取 [`crate::mbd::branch_query`] 的隐式管身 `TUBI`（refno `A~B`，到达 → 离开），
//! 半径取这一段**自己的**外径 / 2 + 保温厚（调用方给的；成员序里没有保温，缺省不扣、`insulation_mm: null`）。

use std::str::FromStr;

use aios_core::RefU64;
use glam::DVec3;
use plant_mbd::BranchQueryResult;
use serde::{Deserialize, Serialize};

use crate::spatial::clearance::ModelVersionJson;
use crate::spatial::query::{parse_f32, parse_flag};

pub const UNIT: &str = "mm";
pub const METHOD: &str = "pipe_to_pipe_analytic";
pub const ACCURACY_EXACT_ANALYTIC: &str = "exact-analytic";
pub const ACCURACY_APPROXIMATE_CAPSULE: &str = "approximate-capsule";
/// f64 解析解本身没有离散误差；报出去的是坐标转 JSON 与成员序里 f64 → 设计值的舍入量级。
pub const ANALYTIC_ERROR_BOUND_MM: f64 = 0.01;
/// 保温厚上限（mm）：超过按输入错误处理。
pub const MAX_INSULATION_MM: f32 = 1_000.0;
/// 连线与轴的夹角余弦不超过它就算垂直（见证点在圆柱面上）。
const PERPENDICULAR_COS_TOL: f64 = 1.0e-6;
/// 轴距小于它就当两轴相交（连线方向不可定）。
const AXIS_TOUCH_MM: f64 = 1.0e-6;

// ───────────────────────────── 参数 ─────────────────────────────

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default)]
pub struct RawPipeClearanceQuery {
    pub source_refno: Option<String>,
    pub target_refno: Option<String>,
    /// 只量这一段直管身（`a_b~c_d`），缺省量整条 BRAN 的全部直管身。
    pub source_segment: Option<String>,
    pub target_segment: Option<String>,
    /// 保温厚（mm，≥ 0）；缺省不扣。
    pub source_insulation_mm: Option<String>,
    pub target_insulation_mm: Option<String>,
    pub debug: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PipeClearanceParams {
    pub source: RefU64,
    pub target: RefU64,
    pub source_segment: Option<String>,
    pub target_segment: Option<String>,
    pub source_insulation_mm: Option<f32>,
    pub target_insulation_mm: Option<f32>,
    pub debug: bool,
}

fn parse_branch(name: &str, raw: Option<&str>) -> Result<RefU64, String> {
    let text = raw
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| format!("{name} 必填：一条 BRAN 的 refno（a_b / a/b）"))?;
    RefU64::from_str(text)
        .ok()
        .filter(RefU64::is_valid)
        .ok_or_else(|| format!("{name} 格式非法（应为 a/b 或 a_b）: {text}"))
}

fn parse_insulation(name: &str, raw: Option<&str>) -> Result<Option<f32>, String> {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let value = parse_f32(name, text)?;
    if !(0.0..=MAX_INSULATION_MM).contains(&value) {
        return Err(format!("{name} 必须在 [0, {MAX_INSULATION_MM}] mm 之内（收到 {text}）"));
    }
    Ok(Some(value))
}

fn parse_segment(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| text.replace('/', "_"))
}

impl PipeClearanceParams {
    pub fn parse(raw: &RawPipeClearanceQuery) -> Result<Self, String> {
        let source = parse_branch("source_refno", raw.source_refno.as_deref())?;
        let target = parse_branch("target_refno", raw.target_refno.as_deref())?;
        if source == target {
            return Err(
                "source_refno 与 target_refno 不能是同一条 BRAN（相邻管段首尾相接，必回 0）"
                    .to_string(),
            );
        }
        Ok(Self {
            source,
            target,
            source_segment: parse_segment(raw.source_segment.as_deref()),
            target_segment: parse_segment(raw.target_segment.as_deref()),
            source_insulation_mm: parse_insulation("source_insulation_mm", raw.source_insulation_mm.as_deref())?,
            target_insulation_mm: parse_insulation("target_insulation_mm", raw.target_insulation_mm.as_deref())?,
            debug: parse_flag("debug", raw.debug.as_deref(), false)?,
        })
    }
}

// ───────────────────────────── 几何内核 ─────────────────────────────

/// 一段直管身：轴线 + 自己的外径。
#[derive(Debug, Clone, PartialEq)]
pub struct StraightPipe {
    /// `a_b~c_d`
    pub refno: String,
    pub order: u32,
    pub start: DVec3,
    pub end: DVec3,
    pub outside_diameter_mm: f64,
}

/// 从成员序挑直管身：只认隐式管身（refno 含 `~`），且要有有限、正的外径与非零长度。
pub fn straight_pipes(
    result: &BranchQueryResult,
    only: Option<&str>,
    warnings: &mut Vec<String>,
) -> Vec<StraightPipe> {
    let mut pipes = Vec::new();
    let mut fittings = 0usize;
    let mut without_od = 0usize;
    for member in &result.members {
        if !member.refno.contains('~') {
            fittings += 1;
            continue;
        }
        if only.is_some_and(|wanted| wanted != member.refno) {
            continue;
        }
        let start = DVec3::from_array(member.start);
        let end = DVec3::from_array(member.end);
        let od = member
            .outside_diameter
            .filter(|od| od.is_finite() && *od > 0.0);
        let Some(od) = od else {
            without_od += 1;
            continue;
        };
        if !(start.is_finite() && end.is_finite()) || start.distance(end) <= AXIS_TOUCH_MM {
            continue;
        }
        pipes.push(StraightPipe {
            refno: member.refno.clone(),
            order: member.order,
            start,
            end,
            outside_diameter_mm: od,
        });
    }
    if let Some(wanted) = only
        && pipes.is_empty()
    {
        warnings.push(format!(
            "segment_not_found: 没有直管身 {wanted}（或它没有外径）"
        ));
    }
    if fittings > 0 {
        warnings.push(format!(
            "fittings_skipped: {fittings} 个管件 / 弯头的到达→离开是弦不是轴，不参与解析净距"
        ));
    }
    if without_od > 0 {
        warnings.push(format!("od_missing: {without_od} 段直管身没有外径，未参与"));
    }
    pipes.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.refno.cmp(&b.refno)));
    pipes
}

/// 两条线段的最近点参数 `(s, t)`（Ericson, *Real-Time Collision Detection* §5.1.9）。
pub fn segment_closest_params(p0: DVec3, p1: DVec3, q0: DVec3, q1: DVec3) -> (f64, f64) {
    let d1 = p1 - p0;
    let d2 = q1 - q0;
    let r = p0 - q0;
    let a = d1.length_squared();
    let e = d2.length_squared();
    let f = d2.dot(r);
    if a <= f64::EPSILON && e <= f64::EPSILON {
        return (0.0, 0.0);
    }
    if a <= f64::EPSILON {
        return (0.0, (f / e).clamp(0.0, 1.0));
    }
    let c = d1.dot(r);
    if e <= f64::EPSILON {
        return ((-c / a).clamp(0.0, 1.0), 0.0);
    }
    let b = d1.dot(d2);
    let denom = a * e - b * b;
    if denom <= 1.0e-12 * a * e {
        // 平行：q 两端在 p 上的投影参数，取与 [0, 1] 的重叠中点。
        let tq0 = (q0 - p0).dot(d1) / a;
        let tq1 = (q1 - p0).dot(d1) / a;
        let lo = tq0.min(tq1).max(0.0);
        let hi = tq0.max(tq1).min(1.0);
        let s = if lo <= hi {
            (lo + hi) * 0.5
        } else if tq0.max(tq1) < 0.0 {
            0.0
        } else {
            1.0
        };
        let point = p0 + d1 * s;
        let t = ((point - q0).dot(d2) / e).clamp(0.0, 1.0);
        let s = ((q0 + d2 * t - p0).dot(d1) / a).clamp(0.0, 1.0);
        return (s, t);
    }
    let mut s = ((b * f - c * e) / denom).clamp(0.0, 1.0);
    let mut t = (b * s + f) / e;
    if t < 0.0 {
        t = 0.0;
        s = (-c / a).clamp(0.0, 1.0);
    } else if t > 1.0 {
        t = 1.0;
        s = ((b - c) / a).clamp(0.0, 1.0);
    }
    (s, t)
}

/// 一对直管身的解析结果。
#[derive(Debug, Clone, PartialEq)]
pub struct PipeHit {
    pub source_index: usize,
    pub target_index: usize,
    /// 两轴最近点距离（mm）。
    pub axis_distance: f64,
    /// 外表面净距（mm，≥ 0）；相交为 0。
    pub distance: f64,
    pub intersects: bool,
    /// 相交时的穿透深度（两侧有效半径和 − 轴距）。
    pub penetration: Option<f64>,
    pub source_axis_point: DVec3,
    pub target_axis_point: DVec3,
    /// 外表面上的见证点（源侧沿连线外推源半径、目标侧反向外推目标半径）。
    pub source_point: DVec3,
    pub target_point: DVec3,
    pub source_radius: f64,
    pub target_radius: f64,
    /// 两侧见证点都在真圆柱面上：胶囊距离 = 圆柱距离。
    pub exact: bool,
}

/// 两轴最近连线的方向；两轴相交时取两轴叉积，再平行就取与源轴垂直的任一方向。
fn connecting_direction(from: DVec3, to: DVec3, source_axis: DVec3, target_axis: DVec3) -> DVec3 {
    let span = to - from;
    if span.length() > AXIS_TOUCH_MM {
        return span.normalize();
    }
    let cross = source_axis.cross(target_axis);
    if cross.length() > 1.0e-9 {
        return cross.normalize();
    }
    source_axis.any_orthonormal_vector()
}

/// 一对直管身的解析净距。
pub fn pipe_pair(
    source: &StraightPipe,
    source_insulation_mm: f64,
    target: &StraightPipe,
    target_insulation_mm: f64,
) -> PipeHit {
    let (s, t) = segment_closest_params(source.start, source.end, target.start, target.end);
    let source_axis_point = source.start + (source.end - source.start) * s;
    let target_axis_point = target.start + (target.end - target.start) * t;
    let source_axis = (source.end - source.start).normalize_or_zero();
    let target_axis = (target.end - target.start).normalize_or_zero();
    let axis_distance = source_axis_point.distance(target_axis_point);
    let source_radius = source.outside_diameter_mm * 0.5 + source_insulation_mm;
    let target_radius = target.outside_diameter_mm * 0.5 + target_insulation_mm;
    let direction = connecting_direction(source_axis_point, target_axis_point, source_axis, target_axis);
    let clearance = axis_distance - source_radius - target_radius;
    let intersects = clearance < 0.0;
    let exact = direction.dot(source_axis).abs() <= PERPENDICULAR_COS_TOL
        && direction.dot(target_axis).abs() <= PERPENDICULAR_COS_TOL;
    PipeHit {
        source_index: 0,
        target_index: 0,
        axis_distance,
        distance: clearance.max(0.0),
        intersects,
        penetration: intersects.then_some(-clearance),
        source_axis_point,
        target_axis_point,
        source_point: source_axis_point + direction * source_radius,
        target_point: target_axis_point - direction * target_radius,
        source_radius,
        target_radius,
        exact,
    }
}

/// 两组直管身里净距最小的一对（相交时取穿透最深的一对）。任一侧为空 → `None`。
pub fn pipe_pipe_clearance(
    source: &[StraightPipe],
    source_insulation_mm: f64,
    target: &[StraightPipe],
    target_insulation_mm: f64,
) -> Option<PipeHit> {
    weighted_clearance(source, |_| source_insulation_mm, target, |_| target_insulation_mm)
}

fn weighted_clearance(
    source: &[StraightPipe],
    source_thickness: impl Fn(usize) -> f64,
    target: &[StraightPipe],
    target_thickness: impl Fn(usize) -> f64,
) -> Option<PipeHit> {
    let mut best: Option<(f64, PipeHit)> = None;
    for (i, s) in source.iter().enumerate() {
        for (j, t) in target.iter().enumerate() {
            let mut hit = pipe_pair(s, source_thickness(i), t, target_thickness(j));
            hit.source_index = i;
            hit.target_index = j;
            let signed = hit.axis_distance - hit.source_radius - hit.target_radius;
            if best
                .as_ref()
                .is_none_or(|(best_signed, _)| signed < *best_signed)
            {
                best = Some((signed, hit));
            }
        }
    }
    best.map(|(_, hit)| hit)
}

// ───────────────────────────── 响应 ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PointJson {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl From<DVec3> for PointJson {
    fn from(v: DVec3) -> Self {
        Self { x: v.x, y: v.y, z: v.z, }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DeltaJson {
    pub dx: f64,
    pub dy: f64,
    pub dz: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PipeEndpointJson {
    /// `a_b`
    pub refno: String,
    pub straight_segment_count: usize,
    pub insulation_mm: Option<f32>,
    pub model_version: ModelVersionJson,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PipeSegmentJson {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insulation: Option<super::insulation::Insulation>,
    pub refno: String,
    pub order: u32,
    pub start: PointJson,
    pub end: PointJson,
    pub outside_diameter_mm: f64,
    /// 外径 / 2 + 保温厚。
    pub effective_radius_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PipeResultJson {
    pub distance_mm: f64,
    pub intersects: bool,
    pub penetration_mm: Option<f64>,
    pub axis_distance_mm: f64,
    pub source_point: PointJson,
    pub target_point: PointJson,
    /// `target_point − source_point`。
    pub vector: DeltaJson,
    pub source_axis_point: PointJson,
    pub target_axis_point: PointJson,
    pub source_segment: PipeSegmentJson,
    pub target_segment: PipeSegmentJson,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PipeClearanceResponse {
    pub success: bool,
    pub unit: &'static str,
    pub method: &'static str,
    /// `exact-analytic` / `approximate-capsule`；没有结果时按 `exact-analytic` 报（没有近似可言）。
    pub accuracy_class: &'static str,
    pub error_bound_mm: f64,
    pub source: PipeEndpointJson,
    pub target: PipeEndpointJson,
    /// 任一侧没有可量的直管身为 `null`（warnings 里有原因）。
    pub result: Option<PipeResultJson>,
    pub pairs_evaluated: usize,
    pub warnings: Vec<String>,
}

/// 一侧的输入：成员序挑出的直管身 + 版本 + 保温。
pub struct PipeSide<'a> {
    pub refno: RefU64,
    pub pipes: &'a [StraightPipe],
    pub insulation_mm: Option<f32>,
    pub model_version: ModelVersionJson,
}

fn segment_json(pipe: &StraightPipe, radius: f64) -> PipeSegmentJson {
    PipeSegmentJson {
        insulation: None,
        refno: pipe.refno.clone(),
        order: pipe.order,
        start: pipe.start.into(),
        end: pipe.end.into(),
        outside_diameter_mm: pipe.outside_diameter_mm,
        effective_radius_mm: radius,
    }
}

/// 两侧直管身 → 响应（纯函数）。
pub fn assemble(
    source: PipeSide<'_>,
    target: PipeSide<'_>,
    warnings: Vec<String>,
) -> PipeClearanceResponse {
    let hit = pipe_pipe_clearance(
        source.pipes,
        source.insulation_mm.unwrap_or_default().into(),
        target.pipes,
        target.insulation_mm.unwrap_or_default().into(),
    );
    render(source, target, warnings, hit)
}

pub fn assemble_insulated(
    mut source: PipeSide<'_>,
    source_layers: &[super::insulation::Insulation],
    mut target: PipeSide<'_>,
    target_layers: &[super::insulation::Insulation],
    warnings: Vec<String>,
) -> Result<PipeClearanceResponse, String> {
    for (side, layers) in [(&source, source_layers), (&target, target_layers)] {
        if side.pipes.len() != layers.len()
            || layers.iter().any(|l| {
                !l.thickness_mm
                    .is_some_and(|t| t.is_finite() && (0.0..=MAX_INSULATION_MM).contains(&t))
            })
        {
            return Err("保温厚度证据不完整，不能将未知管段按裸管计算".into());
        }
    }
    let hit = weighted_clearance(
        source.pipes,
        |i| f64::from(source_layers[i].thickness_mm.unwrap()),
        target.pipes,
        |i| f64::from(target_layers[i].thickness_mm.unwrap()),
    );
    let indices = hit.as_ref().map(|h| (h.source_index, h.target_index));
    if let Some((i, j)) = indices {
        source.insulation_mm = source_layers[i].thickness_mm;
        target.insulation_mm = target_layers[j].thickness_mm;
    }
    let mut out = render(source, target, warnings, hit);
    if let (Some(r), Some((i, j))) = (&mut out.result, indices) {
        r.source_segment.insulation = Some(source_layers[i].clone());
        r.target_segment.insulation = Some(target_layers[j].clone());
    }
    Ok(out)
}

fn render(
    source: PipeSide<'_>,
    target: PipeSide<'_>,
    mut warnings: Vec<String>,
    hit: Option<PipeHit>,
) -> PipeClearanceResponse {
    for (side, pipes) in [("source", source.pipes), ("target", target.pipes)] {
        if pipes.is_empty() {
            warnings.push(format!(
                "no_straight_pipe: {side} 侧没有可量的直管身，无解析结果"
            ));
        }
    }
    let exact = hit.as_ref().is_none_or(|hit| hit.exact);
    if !exact {
        warnings.push(
            "capsule_end_approximation: 最近点在管端，按半球帽近似，真实净距只会更大".to_string(),
        );
    }
    let result = hit.map(|hit| {
        let vector = hit.target_point - hit.source_point;
        PipeResultJson {
            distance_mm: hit.distance,
            intersects: hit.intersects,
            penetration_mm: hit.penetration,
            axis_distance_mm: hit.axis_distance,
            source_point: hit.source_point.into(),
            target_point: hit.target_point.into(),
            vector: DeltaJson {
                dx: vector.x,
                dy: vector.y,
                dz: vector.z,
            },
            source_axis_point: hit.source_axis_point.into(),
            target_axis_point: hit.target_axis_point.into(),
            source_segment: segment_json(&source.pipes[hit.source_index], hit.source_radius),
            target_segment: segment_json(&target.pipes[hit.target_index], hit.target_radius),
        }
    });
    let endpoint = |side: &PipeSide<'_>| PipeEndpointJson {
        refno: side.refno.to_string(),
        straight_segment_count: side.pipes.len(),
        insulation_mm: side.insulation_mm,
        model_version: side.model_version,
    };
    PipeClearanceResponse {
        success: true,
        unit: UNIT,
        method: METHOD,
        accuracy_class: if exact {
            ACCURACY_EXACT_ANALYTIC
        } else {
            ACCURACY_APPROXIMATE_CAPSULE
        },
        error_bound_mm: ANALYTIC_ERROR_BOUND_MM,
        source: endpoint(&source),
        target: endpoint(&target),
        result,
        pairs_evaluated: source.pipes.len() * target.pipes.len(),
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plant_mbd::BranchMember;

    fn pipe(refno: &str, start: [f64; 3], end: [f64; 3], od: f64) -> StraightPipe {
        StraightPipe {
            refno: refno.to_string(),
            order: 0,
            start: DVec3::from_array(start),
            end: DVec3::from_array(end),
            outside_diameter_mm: od,
        }
    }

    #[test]
    fn insulation_changes_the_minimum_and_unknown_is_not_bare() {
        let a = [pipe("a", [0., 0., 0.], [100., 0., 0.], 114.)];
        let b = [
            pipe("b", [0., 500., 0.], [100., 500., 0.], 168.),
            pipe("c", [0., 510., 0.], [100., 510., 0.], 168.),
        ];
        let layer = |t| super::super::insulation::Insulation {
            kind: "attribute",
            thickness_mm: t,
            source: "test".into(),
        };
        let side = |pipes| PipeSide {
            refno: RefU64(1),
            pipes,
            insulation_mm: None,
            model_version: ModelVersionJson { dbnum: 1, sesno: 1 },
        };
        assert_eq!(
            assemble(side(&a), side(&b), vec![])
                .result
                .unwrap()
                .distance_mm,
            359.
        );
        let check = |last| {
            assemble_insulated(
                side(&a),
                &[layer(Some(30.))],
                side(&b),
                &[layer(Some(40.)), layer(last)],
                vec![],
            )
        };
        assert_eq!(check(Some(40.)).unwrap().result.unwrap().distance_mm, 289.);
        let closest = check(Some(80.)).unwrap().result.unwrap();
        assert_eq!(closest.target_segment.refno, "c");
        assert_eq!(closest.distance_mm, 259.);
        assert!(check(None).is_err());
    }

    fn member(refno: &str, order: u32, start: [f64; 3], end: [f64; 3], od: Option<f64>) -> BranchMember {
        let mut value = serde_json::json!({
            "refno": refno,
            "owner_refno": "1_100",
            "start": start,
            "end": end,
            "order": order,
        });
        if let Some(od) = od {
            value["outside_diameter"] = serde_json::json!(od);
        }
        serde_json::from_value(value).expect("BranchMember 的测试夹具字段名必须与 vendor 契约一致")
    }

    fn version() -> ModelVersionJson {
        ModelVersionJson { dbnum: 24381, sesno: 9, }
    }

    fn side<'a>(seq: u32, pipes: &'a [StraightPipe], insulation_mm: Option<f32>) -> PipeSide<'a> {
        PipeSide { refno: RefU64::from_two_nums(4_000_000_061, seq), pipes, insulation_mm, model_version: version(), }
    }

    fn close(a: f64, b: f64) -> bool { (a - b).abs() <= 1.0e-9 }

    #[test]
    fn crossing_pipes_measure_axis_distance_minus_both_radii() {
        // 源沿 X、z=0；目标沿 Y、z=500。轴距 500，外径 100 / 60 → 半径 50 / 30 → 净距 420。
        let source = [pipe("1_1~1_2", [0.0, 0.0, 0.0], [1000.0, 0.0, 0.0], 100.0)];
        let target = [pipe("2_1~2_2", [400.0, -500.0, 500.0], [400.0, 500.0, 500.0], 60.0)];
        let response = assemble(side(1, &source, None), side(2, &target, None), Vec::new());
        assert_eq!(response.method, METHOD);
        assert_eq!(response.accuracy_class, ACCURACY_EXACT_ANALYTIC);
        let result = response.result.expect("result");
        assert!(close(result.axis_distance_mm, 500.0));
        assert!(close(result.distance_mm, 420.0));
        assert!(!result.intersects);
        assert_eq!(result.penetration_mm, None);
        assert_eq!(
            result.source_point,
            PointJson { x: 400.0, y: 0.0, z: 50.0 }
        );
        assert_eq!(
            result.target_point,
            PointJson { x: 400.0, y: 0.0, z: 470.0 }
        );
        assert!(close(result.vector.dz, 420.0));
        assert!(close(result.source_segment.effective_radius_mm, 50.0));
        assert!(response.warnings.is_empty(), "{:?}", response.warnings);
    }

    #[test]
    fn insulation_is_added_to_the_effective_radius() {
        let source = [pipe("1_1~1_2", [0.0, 0.0, 0.0], [1000.0, 0.0, 0.0], 100.0)];
        let target = [pipe("2_1~2_2", [400.0, -500.0, 500.0], [400.0, 500.0, 500.0], 60.0)];
        let response = assemble(side(1, &source, Some(40.0)), side(2, &target, Some(10.0)), Vec::new());
        let result = response.result.expect("result");
        assert!(close(result.distance_mm, 370.0), "420 − 40 − 10");
        assert!(close(result.source_segment.effective_radius_mm, 90.0));
        assert_eq!(response.source.insulation_mm, Some(40.0));
    }

    #[test]
    fn overlapping_pipes_report_intersection_and_penetration_never_negative_distance() {
        let source = [pipe("1_1~1_2", [0.0, 0.0, 0.0], [1000.0, 0.0, 0.0], 100.0)];
        let target = [pipe("2_1~2_2", [400.0, -500.0, 60.0], [400.0, 500.0, 60.0], 60.0)];
        let result = assemble(side(1, &source, None), side(2, &target, None), Vec::new()).result.expect("result");
        assert!(result.intersects);
        assert_eq!(result.distance_mm, 0.0);
        assert!(close(result.penetration_mm.expect("penetration"), 20.0));
        let cross = [pipe("2_1~2_2", [400.0, -500.0, 0.0], [400.0, 500.0, 0.0], 60.0)];
        let crossed = assemble(side(1, &source, None), side(2, &cross, None), Vec::new());
        assert_eq!(crossed.accuracy_class, ACCURACY_EXACT_ANALYTIC);
        let result = crossed.result.expect("result");
        assert!(close(result.penetration_mm.expect("penetration"), 80.0));
        assert!(result.source_point.z.abs() > 49.0, "见证点仍在管面上而不是轴上");
    }

    #[test]
    fn parallel_pipes_measure_the_overlapping_stretch() {
        // 两管平行 300 间距，投影重叠 [500, 1000]：见证点在重叠中点、是圆柱距离。
        let source = [pipe("1_1~1_2", [0.0, 0.0, 0.0], [1000.0, 0.0, 0.0], 100.0)];
        let target = [pipe("2_1~2_2", [500.0, 300.0, 0.0], [1500.0, 300.0, 0.0], 100.0)];
        let response = assemble(side(1, &source, None), side(2, &target, None), Vec::new());
        assert_eq!(response.accuracy_class, ACCURACY_EXACT_ANALYTIC);
        let result = response.result.expect("result");
        assert!(close(result.distance_mm, 200.0));
        assert!(close(result.source_axis_point.x, 750.0));
    }

    #[test]
    fn end_to_end_nearest_points_are_labelled_capsule_approximations() {
        let source = [pipe("1_1~1_2", [0.0, 0.0, 0.0], [1000.0, 0.0, 0.0], 100.0)];
        let target = [pipe("2_1~2_2", [1300.0, 0.0, 0.0], [2000.0, 0.0, 0.0], 100.0)];
        let response = assemble(side(1, &source, None), side(2, &target, None), Vec::new());
        assert_eq!(response.accuracy_class, ACCURACY_APPROXIMATE_CAPSULE);
        assert!(close(response.result.as_ref().unwrap().distance_mm, 200.0));
        assert!(
            response
                .warnings
                .iter()
                .any(|warning| warning.starts_with("capsule_end_approximation: ")),
            "{:?}",
            response.warnings
        );
    }

    #[test]
    fn the_nearest_pair_wins_across_all_segments() {
        let source = [
            pipe("1_1~1_2", [0.0, 0.0, 0.0], [1000.0, 0.0, 0.0], 100.0),
            pipe("1_3~1_4", [0.0, 0.0, 900.0], [1000.0, 0.0, 900.0], 100.0),
        ];
        let target = [pipe("2_1~2_2", [400.0, -500.0, 700.0], [400.0, 500.0, 700.0], 60.0)];
        let response = assemble(side(1, &source, None), side(2, &target, None), Vec::new());
        assert_eq!(response.pairs_evaluated, 2);
        let result = response.result.expect("result");
        assert_eq!(result.source_segment.refno, "1_3~1_4");
        assert!(close(result.distance_mm, 120.0), "200 − 50 − 30");
    }

    #[test]
    fn straight_pipes_take_only_implicit_tubes_with_their_own_diameter() {
        let result = BranchQueryResult {
            members: vec![
                member("1_10~1_11", 0, [0.0, 0.0, 0.0], [500.0, 0.0, 0.0], Some(114.3)),
                member("1_11", 1, [500.0, 0.0, 0.0], [600.0, 100.0, 0.0], Some(114.3)),
                member("1_11~1_12", 2, [600.0, 100.0, 0.0], [600.0, 900.0, 0.0], Some(60.3)),
                member("1_12~1_13", 3, [600.0, 900.0, 0.0], [600.0, 1500.0, 0.0], None),
            ],
            ..BranchQueryResult::default()
        };
        let mut warnings = Vec::new();
        let pipes = straight_pipes(&result, None, &mut warnings);
        assert_eq!(
            pipes
                .iter()
                .map(|p| (p.refno.as_str(), p.outside_diameter_mm))
                .collect::<Vec<_>>(),
            vec![("1_10~1_11", 114.3), ("1_11~1_12", 60.3)],
            "变径段各用各的外径；弯头与缺外径的段不参与"
        );
        assert!(
            warnings
                .iter()
                .any(|w| w.starts_with("fittings_skipped: 1 ")),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().any(|w| w.starts_with("od_missing: 1 ")),
            "{warnings:?}"
        );
        let mut warnings = Vec::new();
        let only = straight_pipes(&result, Some("1_11~1_12"), &mut warnings);
        assert_eq!(only.len(), 1);
        let mut warnings = Vec::new();
        assert!(straight_pipes(&result, Some("9_9~9_9"), &mut warnings).is_empty());
        assert!(
            warnings
                .iter()
                .any(|w| w.starts_with("segment_not_found: "))
        );
    }

    #[test]
    fn a_side_without_straight_pipes_yields_no_result_and_says_why() {
        let source = [pipe("1_1~1_2", [0.0, 0.0, 0.0], [1000.0, 0.0, 0.0], 100.0)];
        let response = assemble(side(1, &source, None), side(2, &[], None), Vec::new());
        assert!(response.result.is_none());
        assert_eq!(response.pairs_evaluated, 0);
        assert!(
            response
                .warnings
                .iter()
                .any(|w| w.starts_with("no_straight_pipe: target"))
        );
    }

    #[test]
    fn params_validate_refnos_insulation_and_segments() {
        let raw = |pairs: &[(&str, &str)]| {
            let mut raw = RawPipeClearanceQuery {
                source_refno: Some("24381/1".into()),
                target_refno: Some("24381/2".into()),
                ..RawPipeClearanceQuery::default()
            };
            for (key, value) in pairs {
                let slot = match *key {
                    "source_refno" => &mut raw.source_refno,
                    "target_refno" => &mut raw.target_refno,
                    "source_segment" => &mut raw.source_segment,
                    "source_insulation_mm" => &mut raw.source_insulation_mm,
                    other => panic!("unknown key {other}"),
                };
                *slot = Some((*value).to_string());
            }
            raw
        };
        let parsed = PipeClearanceParams::parse(&raw(&[
            ("source_segment", "24381/10~24381/11"),
            ("source_insulation_mm", "50"),
        ]))
        .expect("parse");
        assert_eq!(parsed.source_segment.as_deref(), Some("24381_10~24381_11"));
        assert_eq!(parsed.source_insulation_mm, Some(50.0));
        assert_eq!(parsed.target_insulation_mm, None);
        let bad = |pairs: &[(&str, &str)]| PipeClearanceParams::parse(&raw(pairs)).unwrap_err();
        assert!(bad(&[("target_refno", "24381/1")]).contains("同一条"));
        assert!(bad(&[("source_insulation_mm", "-1")]).contains("source_insulation_mm"));
        assert!(bad(&[("source_insulation_mm", "NaN")]).contains("source_insulation_mm"));
        assert!(bad(&[("source_refno", "")]).contains("source_refno 必填"));
    }

    #[test]
    fn segment_params_handle_degenerate_and_parallel_inputs() {
        let o = DVec3::ZERO;
        let x = DVec3::new(10.0, 0.0, 0.0);
        assert_eq!(segment_closest_params(o, o, o, o), (0.0, 0.0));
        let (s, t) = segment_closest_params(o, x, DVec3::new(20.0, 5.0, 0.0), DVec3::new(30.0, 5.0, 0.0));
        assert_eq!((s, t), (1.0, 0.0), "平行不重叠取最近的两端");
    }
}
