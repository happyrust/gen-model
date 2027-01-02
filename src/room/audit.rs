//! 只读复核。轻量路径重放生产计算并绕过包围盒快速判定，精确关系和 CSG 与生产共用。
//! 不能据此证明基础几何算法正确。比例缺失或超出范围时不允许判为一致。

mod oracle;
pub(crate) mod primary;
pub(crate) mod shadow;
pub(crate) mod storage;
use aios_core::shape::pdms_shape::PlantMesh;
use glam::DMat4;
use parry3d::shape::TriMesh;

use crate::room::predicate::plant_mesh_of;
pub use crate::room::predicate::{MemberRelation, Overlap, Relation, is_closed, overlap_by_volume, relation_by_surfaces};

/// 生产判据对一对（元素，面板）的结论与判定器对不对得上。按**整块面板**定（一块面板可能有几片网格），
/// 每片网格各一行，同面板的行同一个类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub enum AuditClass {
    Agree,
    /// 判定器说是成员，生产没写边。
    FalseNegative,
    /// 生产写了边，判定器说不相交。
    FalsePositive,
    /// 判定器判不了（面板不闭合、网格对不受支持、元素网格建不成三角网）。
    Undecidable,
    /// 生产存的体积比例与判定器体积求交差出 0.001 以上（两边都有比例时才比）。
    StrengthDistorted,
}

impl AuditClass {
    pub(crate) fn severity(self) -> u8 {
        match self {
            Self::Agree => 0,
            Self::Undecidable => 1,
            Self::StrengthDistorted => 2,
            Self::FalsePositive => 3,
            Self::FalseNegative => 4,
        }
    }

    /// 对外（接口 / 面板）用的键。
    pub fn key(self) -> &'static str {
        match self {
            AuditClass::Agree => "agree",
            AuditClass::FalseNegative => "false_negative",
            AuditClass::FalsePositive => "false_positive",
            AuditClass::Undecidable => "undecidable",
            AuditClass::StrengthDistorted => "strength_distorted",
        }
    }
}

/// 一个构件的**最终类**：它对着各块面板的判定、库里存的边、房间模型的坏面板合起来定一个。
/// 枚举顺序就是先后——一个构件同时够得上几类时取最靠前的（越靠前越要人管）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub enum ElementClass {
    /// 它挂着（或对着）的面板在房间模型里坏了：不闭合、没几何。这块面板上的归属都不可信。
    RoomModelFailed,
    /// 构件自己的模型不能用：网格读不出、世界盒不可用、网格建不成三角网。
    ElementModelMissing,
    /// 判据错：漏判 / 误判 / 比例失真（子类给出是哪一种）。
    Wrong,
    /// 库里 `room_relate` 存的面板集合和当前计算器算出来的不一样：初始化 / 增量没刷到、写库失败。
    StaleEdge,
    /// 判定器判不了（网格对不受支持等），又不属于上面几类。
    Undecidable,
    /// 不在任何有号的房间里（室外、管廊上的构件可能本来就对）。
    NoRoom,
    Correct,
}

impl ElementClass {
    pub const ALL: [ElementClass; 7] = [
        ElementClass::RoomModelFailed,
        ElementClass::ElementModelMissing,
        ElementClass::Wrong,
        ElementClass::StaleEdge,
        ElementClass::Undecidable,
        ElementClass::NoRoom,
        ElementClass::Correct,
    ];

    pub fn key(self) -> &'static str {
        match self {
            ElementClass::RoomModelFailed => "room_model_failed",
            ElementClass::ElementModelMissing => "element_model_missing",
            ElementClass::Wrong => "wrong",
            ElementClass::StaleEdge => "stale_edge",
            ElementClass::Undecidable => "undecidable",
            ElementClass::NoRoom => "no_room",
            ElementClass::Correct => "correct",
        }
    }
}

/// 一个构件的复核结论。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ElementVerdict {
    pub element: String,
    pub label: String,
    pub class: ElementClass,
    /// 子类：「计算错误」是 `false_negative` / `false_positive` / `strength_distorted`；「房间号缺失」是 `outside`。
    pub sub: Option<&'static str>,
    /// 生产算出它属于的房间号。
    pub room_nums: Vec<String>,
    /// 一句说明：哪块面板、库里存的和应算的各是什么、报错原文。
    pub detail: String,
}

fn join(set: &std::collections::BTreeSet<String>) -> String {
    if set.is_empty() {
        "无".to_string()
    } else {
        set.iter().cloned().collect::<Vec<_>>().join("、")
    }
}

/// 把一根的判定器报告折成逐构件的最终类。
///
/// - `stored`：构件 → 库里 `room_relate` 存着的面板；`None` 是没读（或读不出），不做「边过期」检查。
/// - `missing_panels`：房间模型里在册却没几何的面板（不闭合、预热失败降级进来的）。它们不进空间索引，几何上
///   找不到挨着它们的构件；但它们上面的存量边是受保护、原样留着的，所以**库里挂着坏面板的构件**就是受影响的。
pub fn classify_elements(
    report: &AuditReport,
    stored: Option<&std::collections::HashMap<String, std::collections::BTreeSet<String>>>,
    missing_panels: &std::collections::BTreeSet<String>,
) -> Vec<ElementVerdict> {
    use std::collections::{BTreeMap, BTreeSet};
    #[derive(Default)]
    struct Acc {
        label: String,
        panel_failed: Option<String>,
        element_bad: Option<String>,
        wrong: Option<(AuditClass, String)>,
        undecidable: Option<String>,
        production: BTreeSet<String>,
        room_nums: BTreeSet<String>,
    }
    let mut acc: BTreeMap<String, Acc> = BTreeMap::new();
    for (element, label) in &report.elements {
        acc.entry(element.clone()).or_default().label = label.clone();
    }
    for failure in &report.failures {
        let a = acc.entry(failure.element.clone()).or_default();
        if a.label.is_empty() {
            a.label = failure.label.clone();
        }
        a.element_bad.get_or_insert_with(|| failure.error.clone());
    }
    for row in &report.rows {
        let a = acc.entry(row.element.clone()).or_default();
        if a.label.is_empty() {
            a.label = row.label.clone();
        }
        if row.production.is_some() {
            a.production.insert(row.panel.clone());
            a.room_nums.insert(row.room_num.clone());
        }
        match row.class {
            AuditClass::FalseNegative | AuditClass::FalsePositive | AuditClass::StrengthDistorted => {
                let detail = format!("面板 {}（房间 {}）", row.panel, row.room_num);
                if a.wrong
                    .as_ref()
                    .is_none_or(|(class, old)| row.class.severity() > class.severity() || (row.class == *class && detail < *old))
                {
                    a.wrong = Some((row.class, detail));
                }
            }
            AuditClass::Undecidable => {
                // 同一块面板几片网格共用一个类，只有真判不了的那片带原因。
                if let Relation::Undecidable(reason) = &row.relation {
                    if !row.panel_closed {
                        a.panel_failed
                            .get_or_insert_with(|| format!("面板 {}（房间 {}）网格不闭合", row.panel, row.room_num));
                    } else if reason.contains("element mesh") {
                        a.element_bad.get_or_insert_with(|| reason.clone());
                    } else {
                        a.undecidable
                            .get_or_insert_with(|| format!("面板 {}（房间 {}）：{reason}", row.panel, row.room_num));
                    }
                } else {
                    a.undecidable.get_or_insert_with(|| {
                        format!(
                            "面板 {}：{}",
                            row.panel,
                            row.overlap_error.as_deref().unwrap_or("归属比例缺失或无效，无法验证")
                        )
                    });
                }
            }
            AuditClass::Agree => {}
        }
    }
    acc.into_iter()
        .map(|(element, a)| {
            let stored_panels = stored.map(|stored| stored.get(&element).cloned().unwrap_or_default());
            let on_failed: BTreeSet<String> = stored_panels
                .iter()
                .flatten()
                .filter(|panel| missing_panels.contains(*panel))
                .cloned()
                .collect();
            let (class, sub, detail) = if let Some(detail) = a.panel_failed {
                (ElementClass::RoomModelFailed, None, detail)
            } else if !on_failed.is_empty() {
                (
                    ElementClass::RoomModelFailed,
                    None,
                    format!("库里挂在坏面板 {} 上（面板没几何，这条边受保护没重算）", join(&on_failed)),
                )
            } else if let Some(detail) = a.element_bad {
                (ElementClass::ElementModelMissing, None, detail)
            } else if let Some((class, detail)) = a.wrong {
                (ElementClass::Wrong, Some(class.key()), detail)
            } else if let Some(problem) = report.unresolved_owners.get(&element) {
                (ElementClass::Undecidable, Some("room_identity"), problem.clone())
            } else if let Some(stored) = stored_panels.filter(|stored| *stored != a.production) {
                (
                    ElementClass::StaleEdge,
                    None,
                    format!("库里存的面板 {}；按当前房间模型应为 {}", join(&stored), join(&a.production)),
                )
            } else if let Some(issues) = report.stored_issues.get(&element) {
                (ElementClass::StaleEdge, Some("stored_fields"), join(issues))
            } else if let Some(detail) = a.undecidable {
                (ElementClass::Undecidable, None, detail)
            } else if a.production.is_empty() {
                (ElementClass::NoRoom, Some("outside"), "不在任何有号房间的面板内".to_string())
            } else {
                (ElementClass::Correct, None, String::new())
            };
            ElementVerdict {
                element,
                label: a.label,
                class,
                sub,
                room_nums: a.room_nums.into_iter().collect(),
                detail,
            }
        })
        .collect()
}

/// 判定器对一片面板网格的结论。
#[derive(Debug, Clone, serde::Serialize)]
pub struct PieceVerdict {
    pub relation: Relation,
    pub closed: bool,
    pub overlap_fraction: Option<f64>,
    pub overlap_error: Option<String>,
}

/// 生产对一块面板写的那条边（与同构件其它实例合并之前）。
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct ProductionEdge {
    pub center_dist: f32,
    pub inside_count: u8,
    pub relation: Option<MemberRelation>,
    pub overlap_fraction: Option<f64>,
}

/// 一件几何对着生产粗筛给出的一片候选面板网格。
#[derive(Debug, Clone, serde::Serialize)]
pub struct AuditRow {
    pub element: String,
    pub label: String,
    pub panel: String,
    pub piece: usize,
    /// 面板所属房间的 refno（前端跳到 plant-ui 房间树用）。
    pub room: String,
    pub room_num: String,
    /// 生产对这块面板写的边；不写边是 `None`。
    pub production: Option<ProductionEdge>,
    pub relation: Relation,
    pub panel_closed: bool,
    pub overlap_fraction: Option<f64>,
    pub overlap_error: Option<String>,
    pub class: AuditClass,
}

/// 一件几何复核不下去（网格读不出、世界盒不可用、面板网格不全）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecordFailure {
    /// 这件几何挂在哪个构件上。
    pub element: String,
    pub label: String,
    pub error: String,
}

#[derive(Debug, Default)]
pub struct AuditReport {
    /// 面板登记不全时不能确定实际主房间，也不能据此触发整库修复。
    pub unresolved_owners: std::collections::BTreeMap<String, String>,
    pub stored_issues: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    pub records: usize,
    pub rows: Vec<AuditRow>,
    pub failures: Vec<RecordFailure>,
    /// 复核过的全部构件（房间面板自己除外）→ 一个标签。没有候选面板的构件不出行，靠这一格才数得到。
    pub elements: std::collections::BTreeMap<String, String>,
}

impl AuditReport {
    pub fn class_counts(&self) -> std::collections::BTreeMap<AuditClass, usize> {
        let mut counts = std::collections::BTreeMap::new();
        for row in &self.rows {
            *counts.entry(row.class).or_default() += 1;
        }
        counts
    }

    /// 出现过的不闭合面板网格：`(面板, 片号)`。
    pub fn open_panels(&self) -> std::collections::BTreeSet<(String, usize)> {
        self.rows
            .iter()
            .filter(|row| !row.panel_closed)
            .map(|row| (row.panel.clone(), row.piece))
            .collect()
    }
}

pub(crate) fn judge_piece(
    panel: &TriMesh,
    element: Option<&TriMesh>,
    element_mesh: &PlantMesh,
    element_to_world: DMat4,
) -> PieceVerdict {
    let relation = match element {
        Some(element) => relation_by_surfaces(panel, element),
        None => Relation::Undecidable("element mesh does not build a trimesh".into()),
    };
    let (overlap_fraction, overlap_error) =
        match overlap_by_volume(&plant_mesh_of(panel), DMat4::IDENTITY, element_mesh, element_to_world) {
            Ok(overlap) => match overlap.fraction() {
                Some(fraction) if relation == Relation::Disjoint && fraction > 0.0 => (
                    Some(fraction),
                    Some("表面判定分离，但布尔求交体积为正".into()),
                ),
                Some(fraction) => (Some(fraction), None),
                None => (None, Some("invalid intersection volume".into())),
            },
            Err(error) => (None, Some(format!("{error:#}"))),
        };
    PieceVerdict {
        relation,
        closed: is_closed(panel),
        overlap_fraction,
        overlap_error,
    }
}

/// 整块面板的类：任一片是成员即成员；全部不相交才不相交；其余判不了。
pub fn classify(production: Option<ProductionEdge>, pieces: &[PieceVerdict]) -> AuditClass {
    // 分离必须由零交体积支持。任一片自相矛盾时，不能被其它片的最强比例掩盖。
    if pieces.is_empty() || pieces.iter().any(|piece| {
        piece.relation == Relation::Disjoint
            && (!piece.closed || piece.overlap_error.is_some() || piece.overlap_fraction != Some(0.0))
    }) {
        return AuditClass::Undecidable;
    }
    let member = if pieces.iter().any(|p| p.relation.is_member() == Some(true)) {
        Some(true)
    } else if pieces.iter().all(|p| p.relation.is_member() == Some(false)) {
        Some(false)
    } else {
        None
    };
    match (member, production) {
        (None, _) => AuditClass::Undecidable,
        (Some(true), None) => AuditClass::FalseNegative,
        (Some(false), Some(_)) => AuditClass::FalsePositive,
        (Some(false), None) => AuditClass::Agree,
        (Some(true), Some(edge)) => {
            // V2 对同一面板取最强片。房间并集是另一个指标，不能把各片比例相加。
            let valid = |x: &f64| (0.0..=1.0).contains(x);
            let Some(actual) = edge.overlap_fraction.filter(valid) else {
                return AuditClass::Undecidable;
            };
            let mut strongest = 0.0_f64;
            for piece in pieces {
                if !piece.closed || piece.overlap_error.is_some() || piece.relation.is_member().is_none() {
                    return AuditClass::Undecidable;
                }
                if piece.relation.is_member() == Some(true) {
                    let Some(fraction) = piece.overlap_fraction.filter(valid) else {
                        return AuditClass::Undecidable;
                    };
                    strongest = strongest.max(fraction);
                }
            }
            if (actual - strongest).abs() > 1e-3 {
                AuditClass::StrengthDistorted
            } else {
                AuditClass::Agree
            }
        }
    }
}

pub(crate) fn rows_for_panel(
    head: (&str, &str, &str, &str, &str),
    production: Option<ProductionEdge>,
    pieces: Vec<PieceVerdict>,
) -> Vec<AuditRow> {
    let (element, label, panel, room, room_num) = head;
    let class = classify(production, &pieces);
    pieces
        .into_iter()
        .enumerate()
        .map(|(piece, verdict)| AuditRow {
            element: element.to_string(),
            label: label.to_string(),
            panel: panel.to_string(),
            piece,
            room: room.to_string(),
            room_num: room_num.to_string(),
            production,
            relation: verdict.relation,
            panel_closed: verdict.closed,
            overlap_fraction: verdict.overlap_fraction,
            overlap_error: verdict.overlap_error,
            class,
        })
        .collect()
}

/// 复核一批投影记录：逐件按生产粗筛取候选面板，生产判据与判定器并排出行。元素网格从计算器的网格目录读
/// `{mesh_id}.mesh`，以便独立重算世界盒。只读，不写边。
pub fn audit_records(
    calculator: &crate::room::model::MemoryRoomCalculator,
    records: &[crate::model::memory_store::ProjectedGeometry],
) -> AuditReport {
    audit_inputs(calculator, records)
}

/// [`audit_records`] 对任意房间输入：投影记录，或从库上读回的几何（`durable_room_inputs`）。
pub(crate) fn audit_inputs<G: crate::room::model::RoomInput + Sync>(
    calculator: &crate::room::model::MemoryRoomCalculator,
    records: &[G],
) -> AuditReport {
    use rayon::prelude::*;

    let mesh_dir = calculator.mesh_dir();
    let room_panels = calculator.room_panels();
    let elements = records
        .iter()
        .filter(|record| !room_panels.contains(&record.element()))
        .map(|record| (record.element().to_string(), record.label()))
        .collect();
    let outcomes: Vec<Result<Vec<AuditRow>, RecordFailure>> = records
        .par_iter()
        .map(|record| {
            calculator
                .audit_record(record, || {
                    let path = mesh_dir.join(format!("{}.mesh", record.mesh_id()));
                    crate::model::mesh_store::read_mesh_file(&path)
                })
                .map_err(|error| RecordFailure {
                    element: record.element().to_string(),
                    label: record.label(),
                    error: format!("{error:#}"),
                })
        })
        .collect();
    let mut report = AuditReport {
        records: records.len(),
        elements,
        ..Default::default()
    };
    for outcome in outcomes {
        match outcome {
            Ok(rows) => report.rows.extend(rows),
            Err(failure) => report.failures.push(failure),
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::model::box_mesh_for_test;
    use crate::room::predicate::{
        AabbVerdict, ElementShape, element_in_panel, element_tri_mesh, membership_by_aabb, panel_tri_mesh, point_inside_panel,
    };
    use glam::{Mat4, Vec2, Vec3};
    use parry3d::math::{Point, Real};

    const ROOM_MIN: Vec3 = Vec3::ZERO;
    const ROOM_MAX: Vec3 = Vec3::splat(1000.0);

    fn tri_mesh(mesh: &PlantMesh, matrix: Mat4) -> TriMesh {
        panel_tri_mesh(mesh, matrix).expect("mesh -> trimesh")
    }

    /// 现行生产判据对这个元素的结论（生产入口 [`element_in_panel`]，元素给它世界三角网）。
    fn production_says(panel: &TriMesh, element: &TriMesh) -> bool {
        element_in_panel(panel, element.local_aabb(), || ElementShape::from_tri(element.clone()))
    }

    fn overlap(panel: &PlantMesh, element: &PlantMesh, element_matrix: Mat4) -> Overlap {
        overlap_by_volume(panel, DMat4::IDENTITY, element, element_matrix.as_dmat4()).expect("volume overlap")
    }

    /// 简单多边形（逆时针）的耳切三角化，测试夹具用。
    fn triangulate(poly: &[Vec2]) -> Vec<[u32; 3]> {
        let inside = |p: Vec2, a: Vec2, b: Vec2, c: Vec2| {
            (b - a).perp_dot(p - a) >= 0.0 && (c - b).perp_dot(p - b) >= 0.0 && (a - c).perp_dot(p - c) >= 0.0
        };
        let mut ring: Vec<usize> = (0..poly.len()).collect();
        let mut out = Vec::new();
        while ring.len() > 3 {
            let n = ring.len();
            let ear = (0..n)
                .find(|&k| {
                    let (a, b, c) = (poly[ring[(k + n - 1) % n]], poly[ring[k]], poly[ring[(k + 1) % n]]);
                    (b - a).perp_dot(c - b) > 0.0
                        && ring.iter().all(|&j| {
                            let p = poly[j];
                            p == a || p == b || p == c || !inside(p, a, b, c)
                        })
                })
                .expect("simple polygon has an ear");
            out.push([ring[(ear + n - 1) % n] as u32, ring[ear] as u32, ring[(ear + 1) % n] as u32]);
            ring.remove(ear);
        }
        out.push([ring[0] as u32, ring[1] as u32, ring[2] as u32]);
        out
    }

    /// 逆时针多边形沿 z 拉伸成闭合、朝外的棱柱（房间面板的真实形状就是这样）。
    fn prism(poly: &[Vec2], z0: f32, z1: f32) -> PlantMesh {
        let n = poly.len() as u32;
        let mut vertices: Vec<Vec3> = poly.iter().map(|p| Vec3::new(p.x, p.y, z0)).collect();
        vertices.extend(poly.iter().map(|p| Vec3::new(p.x, p.y, z1)));
        let mut indices = Vec::new();
        for [a, b, c] in triangulate(poly) {
            indices.extend([a, c, b]);
            indices.extend([n + a, n + b, n + c]);
        }
        for i in 0..n {
            let j = (i + 1) % n;
            indices.extend([i, j, n + j, i, n + j, n + i]);
        }
        let mut mesh = PlantMesh {
            indices,
            vertices,
            normals: Vec::new(),
            wire_vertices: Vec::new(),
            aabb: None,
        };
        mesh.aabb = mesh.cal_aabb();
        mesh
    }

    fn room() -> PlantMesh {
        box_mesh_for_test(ROOM_MIN, ROOM_MAX)
    }

    // ---- 判定器本身：两种方法在简单形状上必须给出已知答案 ----

    #[test]
    fn oracle_agrees_on_plain_boxes() {
        let panel_mesh = room();
        let panel = tri_mesh(&panel_mesh, Mat4::IDENTITY);
        let cases = [
            (Vec3::splat(400.0), Vec3::splat(600.0), Relation::Contained, 1.0),
            (Vec3::splat(2000.0), Vec3::splat(2100.0), Relation::Disjoint, 0.0),
            (
                Vec3::new(900.0, 400.0, 400.0),
                Vec3::new(1100.0, 600.0, 600.0),
                Relation::Intersecting,
                0.5,
            ),
            (
                Vec3::splat(-100.0),
                Vec3::splat(1100.0),
                Relation::Encloses,
                1000.0_f64.powi(3) / 1200.0_f64.powi(3),
            ),
        ];
        for (min, max, relation, fraction) in cases {
            let element_mesh = box_mesh_for_test(min, max);
            let element = tri_mesh(&element_mesh, Mat4::IDENTITY);
            assert_eq!(relation_by_surfaces(&panel, &element), relation, "{min:?}..{max:?}");
            let got = overlap(&panel_mesh, &element_mesh, Mat4::IDENTITY).fraction().unwrap();
            assert!((got - fraction).abs() < 1e-6, "{min:?}..{max:?}: fraction {got} != {fraction}");
        }
    }

    #[test]
    fn oracle_refuses_an_open_panel() {
        let mut open = room();
        open.indices.drain(6..12); // 拿掉 +z 盖面
        let panel = element_tri_mesh(&open, Mat4::IDENTITY).expect("open box still welds");
        let element = tri_mesh(&box_mesh_for_test(Vec3::splat(400.0), Vec3::splat(600.0)), Mat4::IDENTITY);
        assert!(matches!(relation_by_surfaces(&panel, &element), Relation::Undecidable(_)));
        assert!(
            overlap_by_volume(
                &open,
                DMat4::IDENTITY,
                &box_mesh_for_test(Vec3::splat(400.0), Vec3::splat(600.0)),
                DMat4::IDENTITY
            )
            .is_err()
        );
    }

    /// 7997 上 `24381_110080`：元素由几块互不相连的实体组成，一块整块在房内、一块在房外，表面都不碰墙。
    /// 只拿第一个顶点判内外会把它判成分离，体积求交却是 0.5。
    #[test]
    fn oracle_sees_a_multi_part_element_with_one_part_inside() {
        let panel_mesh = room();
        let panel = tri_mesh(&panel_mesh, Mat4::IDENTITY);
        for outside_first in [true, false] {
            let outside = box_mesh_for_test(Vec3::splat(2000.0), Vec3::splat(2200.0));
            let inside = box_mesh_for_test(Vec3::splat(400.0), Vec3::splat(600.0));
            let (mut parts, second) = if outside_first { (outside, inside) } else { (inside, outside) };
            let offset = parts.vertices.len() as u32;
            parts.vertices.extend(second.vertices.iter().copied());
            parts.indices.extend(second.indices.iter().map(|i| i + offset));
            parts.aabb = parts.cal_aabb();
            let element = tri_mesh(&parts, Mat4::IDENTITY);
            assert_eq!(
                relation_by_surfaces(&panel, &element),
                Relation::Intersecting,
                "outside_first={outside_first}"
            );
            let got = overlap(&panel_mesh, &parts, Mat4::IDENTITY).fraction().unwrap();
            assert!((got - 0.5).abs() < 1e-6, "outside_first={outside_first}: fraction {got}");
        }
    }

    // ---- 先红：现行采样判据 vs 判定器。修判据（T3 / T4）之前这几条应当失败 ----

    /// F1：一段直管从房间一侧穿到另一侧，包围盒 8 个角点全在房外。
    #[test]
    fn red_f1_a_pipe_running_through_the_room_is_a_member() {
        let panel = tri_mesh(&room(), Mat4::IDENTITY);
        let pipe_mesh = box_mesh_for_test(Vec3::new(-500.0, 450.0, 450.0), Vec3::new(1500.0, 550.0, 550.0));
        let pipe = tri_mesh(&pipe_mesh, Mat4::IDENTITY);
        assert_eq!(relation_by_surfaces(&panel, &pipe), Relation::Intersecting);
        assert!((overlap(&room(), &pipe_mesh, Mat4::IDENTITY).fraction().unwrap() - 0.5).abs() < 1e-6);
        assert!(production_says(&panel, &pipe), "F1: 穿房直管被判为不在房间里");
    }

    /// F1b：元素把房间整个包住（贯穿立管、大设备外壳）。
    #[test]
    fn red_f1b_an_element_enclosing_the_room_is_a_member() {
        let panel = tri_mesh(&room(), Mat4::IDENTITY);
        let shell = tri_mesh(&box_mesh_for_test(Vec3::splat(-100.0), Vec3::splat(1100.0)), Mat4::IDENTITY);
        assert_eq!(relation_by_surfaces(&panel, &shell), Relation::Encloses);
        assert!(production_says(&panel, &shell), "F1b: 包住房间的元素被判为不在房间里");
    }

    /// F2：斜向细杆穿过房间一角，包围盒部分角点在内，但网格顶点全在房外。
    #[test]
    fn red_f2_a_diagonal_bar_whose_vertices_are_all_outside_is_a_member() {
        let panel_mesh = room();
        let panel = tri_mesh(&panel_mesh, Mat4::IDENTITY);
        let bar_mesh = box_mesh_for_test(Vec3::new(-700.0, -50.0, -100.0), Vec3::new(700.0, 50.0, 100.0));
        let placement = Mat4::from_translation(Vec3::new(200.0, 200.0, 500.0)) * Mat4::from_rotation_z(-std::f32::consts::FRAC_PI_4);
        let bar = tri_mesh(&bar_mesh, placement);
        assert_eq!(
            membership_by_aabb(&panel, bar.local_aabb()).map(|(verdict, _)| verdict),
            Some(AabbVerdict::NeedsPointCheck),
            "夹具要落在“部分角点在内”这一支"
        );
        assert!(bar.vertices().iter().all(|v| !point_inside_panel(&panel, v)), "夹具：顶点全在房外");
        assert_eq!(relation_by_surfaces(&panel, &bar), Relation::Intersecting);
        assert!(overlap(&panel_mesh, &bar_mesh, placement).fraction().unwrap() > 0.0);
        assert!(
            production_says(&panel, &bar),
            "F2: 顶点都在房外、杆身穿过房间的元素被判为不在房间里"
        );
    }

    /// F3：U 形（凹）房间，盒子 8 个角点都在房内，但盒身跨过缺口。
    #[test]
    fn red_f3_eight_corners_inside_a_concave_room_is_not_full_containment() {
        let u_shape = [
            Vec2::new(0.0, 0.0),
            Vec2::new(1000.0, 0.0),
            Vec2::new(1000.0, 1000.0),
            Vec2::new(600.0, 1000.0),
            Vec2::new(600.0, 400.0),
            Vec2::new(400.0, 400.0),
            Vec2::new(400.0, 1000.0),
            Vec2::new(0.0, 1000.0),
        ];
        let panel_mesh = prism(&u_shape, 0.0, 1000.0);
        let panel = tri_mesh(&panel_mesh, Mat4::IDENTITY);
        let element_mesh = box_mesh_for_test(Vec3::splat(100.0), Vec3::splat(900.0));
        let element = tri_mesh(&element_mesh, Mat4::IDENTITY);
        assert_eq!(relation_by_surfaces(&panel, &element), Relation::Intersecting);
        let fraction = overlap(&panel_mesh, &element_mesh, Mat4::IDENTITY).fraction().unwrap();
        assert!((fraction - (1.0 - 200.0 * 500.0 / (800.0 * 800.0))).abs() < 1e-6, "{fraction}");
        let (verdict, count) = membership_by_aabb(&panel, element.local_aabb()).unwrap();
        assert!(
            !(verdict == AabbVerdict::Inside && count == 8 && fraction < 1.0),
            "F3: 8/8 角点在内被当成完全包含（inside_count = {count}），实际只有 {fraction:.3} 在房内"
        );
    }

    /// F4：面板缺一个盖面（不闭合），生产建网照常给出三角网，内外判断不可信却不报错。
    #[test]
    fn red_f4_an_open_panel_is_refused_at_mesh_build() {
        let mut open = room();
        open.indices.drain(6..12);
        assert!(
            panel_tri_mesh(&open, Mat4::IDENTITY).is_none(),
            "F4: 不闭合的面板仍被建成判定网格，射线奇偶结论不可信"
        );
    }
}

#[test]
fn a_disjoint_surface_with_positive_or_missing_volume_is_not_a_confirmed_negative() {
    let disjoint = |fraction| PieceVerdict {
        relation: Relation::Disjoint,
        closed: true,
        overlap_fraction: fraction,
        overlap_error: None,
    };
    assert_eq!(classify(None, &[disjoint(Some(0.))]), AuditClass::Agree);
    for fraction in [Some(0.125), Some(1e-12), None, Some(f64::NAN), Some(-0.1)] {
        assert_eq!(classify(None, &[disjoint(fraction)]), AuditClass::Undecidable);
    }
    let member = PieceVerdict { relation: Relation::Intersecting, ..disjoint(Some(0.5)) };
    let edge = ProductionEdge {
        center_dist: 1.,
        inside_count: 4,
        relation: Some(MemberRelation::Intersecting),
        overlap_fraction: Some(0.5),
    };
    assert_eq!(classify(Some(edge), &[member, disjoint(Some(0.125))]), AuditClass::Undecidable);
}

#[test]
fn unavailable_or_invalid_fraction_never_agrees_and_v2_takes_strongest_piece() {
    let piece = |fraction| PieceVerdict {
        relation: Relation::Intersecting,
        closed: true,
        overlap_fraction: fraction,
        overlap_error: None,
    };
    let edge = |fraction| {
        Some(ProductionEdge {
            center_dist: 1.,
            inside_count: 0,
            relation: Some(MemberRelation::Intersecting),
            overlap_fraction: fraction,
        })
    };
    for missing in [None, Some(f64::NAN), Some(-0.1), Some(1.1)] {
        assert_eq!(classify(edge(missing), &[piece(Some(0.4))]), AuditClass::Undecidable);
        assert_eq!(classify(edge(Some(0.4)), &[piece(missing)]), AuditClass::Undecidable);
    }
    assert_eq!(classify(edge(Some(0.4)), &[piece(Some(0.3)), piece(Some(0.4))]), AuditClass::Agree);
}
