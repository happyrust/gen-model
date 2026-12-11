//! 房间归属的独立复核判定器（只读）。
//!
//! 生产判据 [`crate::room::predicate`] 只看采样点：元素包围盒 8 个角点、再退到元素网格顶点。初始化、增量、重建三条路径
//! 都走它，所以“增量 == 重建”的对拍只能证明三路一致，证明不了判据对。这里用两种与采样无关的方法回答
//! “元素网格与房间实体到底是包含、相交、包住，还是不相交”，供复核工具与先红测试使用：
//!
//! - [`relation_by_surfaces`]：两张三角网的表面相交测试，加一次内部点射线奇偶判断；
//! - [`overlap_by_volume`]：经 `e3d_model::csg` 求交，给出重叠体积，要求两侧都是合格的封闭实体。

use aios_core::shape::pdms_shape::PlantMesh;
use anyhow::anyhow;
use glam::DMat4;
use parry3d::bounding_volume::BoundingVolume;
use parry3d::math::Isometry;
use parry3d::shape::TriMesh;
use std::collections::HashMap;

use crate::room::predicate::point_inside_panel;

/// 元素与一块房间面板的几何关系。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub enum Relation {
    /// 元素网格完全在房间实体内。
    Contained,
    /// 两张网格的表面相交（穿过、部分在内、贴面都算）。
    Intersecting,
    /// 房间完全在元素内。
    Encloses,
    Disjoint,
    /// 判不了：面板不闭合、网格对不受支持等。
    Undecidable(String),
}

impl Relation {
    /// 按“只要有接触就算成员”的口径，这个关系是否算成员；判不了时为 `None`。
    pub fn is_member(&self) -> Option<bool> {
        match self {
            Relation::Contained | Relation::Intersecting | Relation::Encloses => Some(true),
            Relation::Disjoint => Some(false),
            Relation::Undecidable(_) => None,
        }
    }
}

/// 三角网是否闭合：每条无向边恰好被两个三角共用。射线奇偶法只在闭合网格上成立。
pub fn is_closed(mesh: &TriMesh) -> bool {
    let mut uses: HashMap<(u32, u32), u32> = HashMap::new();
    for tri in mesh.indices() {
        for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
            *uses.entry((a.min(b), a.max(b))).or_default() += 1;
        }
    }
    !uses.is_empty() && uses.values().all(|&n| n == 2)
}

/// 方法 A：表面相交 + 内部点判断。两张网都必须已经在世界坐标系里。
pub fn relation_by_surfaces(panel: &TriMesh, element: &TriMesh) -> Relation {
    if !is_closed(panel) {
        return Relation::Undecidable("room panel mesh is not closed".into());
    }
    if !panel.local_aabb().intersects(element.local_aabb()) {
        return Relation::Disjoint;
    }
    let identity = Isometry::identity();
    match parry3d::query::intersection_test(&identity, panel, &identity, element) {
        Ok(true) => return Relation::Intersecting,
        Ok(false) => {}
        Err(_) => return Relation::Undecidable("trimesh pair intersection unsupported".into()),
    }
    // 表面不相交：每个连通分量要么整块在另一张网里面，要么整块在外面，所以**每块**取一个顶点即可定。
    // 只取一个顶点只对单块实体成立：一件由几块互不相连的实体组成、一块在房内一块在房外的元素会被判成分离。
    let seeds = component_seeds(element);
    let inside = seeds.iter().filter(|seed| point_inside_panel(panel, seed)).count();
    if inside == seeds.len() {
        return Relation::Contained;
    }
    if inside > 0 {
        return Relation::Intersecting;
    }
    if is_closed(element)
        && component_seeds(panel)
            .iter()
            .all(|seed| point_inside_panel(element, seed))
    {
        return Relation::Encloses;
    }
    Relation::Disjoint
}

/// 每个连通分量（按三角形共用顶点连通）取一个被三角形用到的顶点。
fn component_seeds(mesh: &TriMesh) -> Vec<parry3d::math::Point<parry3d::math::Real>> {
    let mut parent: Vec<u32> = (0..mesh.vertices().len() as u32).collect();
    fn root(parent: &mut [u32], mut v: u32) -> u32 {
        while parent[v as usize] != v {
            parent[v as usize] = parent[parent[v as usize] as usize];
            v = parent[v as usize];
        }
        v
    }
    for tri in mesh.indices() {
        let a = root(&mut parent, tri[0]);
        for &other in &tri[1..] {
            let b = root(&mut parent, other);
            parent[b as usize] = a;
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut seeds = Vec::new();
    for tri in mesh.indices() {
        if seen.insert(root(&mut parent, tri[0])) {
            seeds.push(mesh.vertices()[tri[0] as usize]);
        }
    }
    seeds
}

/// 方法 B 的结果：重叠体积与元素自身体积（mm³）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Overlap {
    pub intersection_mm3: f64,
    pub element_mm3: f64,
}

impl Overlap {
    /// 元素有多大比例落在房间里（0–1）；元素体积为 0 时为 `None`。
    pub fn fraction(&self) -> Option<f64> {
        (self.element_mm3 > 0.0).then(|| (self.intersection_mm3 / self.element_mm3).clamp(0.0, 1.0))
    }
}

/// 方法 B：经 `e3d_model::csg` 求交算体积。任一侧不是合格的封闭实体时返回错误，不猜。
pub fn overlap_by_volume(
    panel: &PlantMesh,
    panel_to_world: DMat4,
    element: &PlantMesh,
    element_to_world: DMat4,
) -> anyhow::Result<Overlap> {
    use aios_mesh_tessellate::manifold_csg::plant_mesh_to_manifold;
    let room = plant_mesh_to_manifold(panel, panel_to_world)?;
    room.status()
        .map_err(|error| anyhow!("room panel is not a valid solid: {error:?}"))?;
    let part = plant_mesh_to_manifold(element, element_to_world)?;
    part.status()
        .map_err(|error| anyhow!("element is not a valid solid: {error:?}"))?;
    let shared = room.intersection(&part);
    Ok(Overlap {
        intersection_mm3: shared.volume(),
        element_mm3: part.volume(),
    })
}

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
    /// 生产按 8/8 角点当完全包含，体积求交却不到 0.999。
    StrengthDistorted,
}

/// 判定器对一片面板网格的结论。
#[derive(Debug, Clone, serde::Serialize)]
pub struct PieceVerdict {
    pub relation: Relation,
    pub closed: bool,
    pub overlap_fraction: Option<f64>,
    pub overlap_error: Option<String>,
}

/// 一件几何对着生产粗筛给出的一片候选面板网格。
#[derive(Debug, Clone, serde::Serialize)]
pub struct AuditRow {
    pub element: String,
    pub label: String,
    pub panel: String,
    pub piece: usize,
    pub room_num: String,
    /// 生产对这块面板写的边的 `inside_count`；不写边是 `None`。
    pub production: Option<u8>,
    pub relation: Relation,
    pub panel_closed: bool,
    pub overlap_fraction: Option<f64>,
    pub overlap_error: Option<String>,
    pub class: AuditClass,
}

/// 一件几何复核不下去（网格读不出、世界盒不可用、面板网格不全）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecordFailure {
    pub label: String,
    pub error: String,
}

#[derive(Debug, Default)]
pub struct AuditReport {
    pub records: usize,
    pub rows: Vec<AuditRow>,
    pub failures: Vec<RecordFailure>,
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
                Some(fraction) => (Some(fraction), None),
                None => (None, Some("element volume is zero".into())),
            },
            Err(error) => (None, Some(format!("{error:#}"))),
        };
    PieceVerdict { relation, closed: is_closed(panel), overlap_fraction, overlap_error }
}

/// 世界坐标的面板三角网折回 `PlantMesh`（配单位变换喂给体积求交）。
fn plant_mesh_of(mesh: &TriMesh) -> PlantMesh {
    let mut plant = PlantMesh {
        indices: mesh.indices().iter().flatten().copied().collect(),
        vertices: mesh.vertices().iter().map(|p| glam::Vec3::new(p.x, p.y, p.z)).collect(),
        normals: Vec::new(),
        wire_vertices: Vec::new(),
        aabb: None,
    };
    plant.aabb = plant.cal_aabb();
    plant
}

/// 整块面板的类：任一片是成员即成员；全部不相交才不相交；其余判不了。
pub fn classify(production: Option<u8>, pieces: &[PieceVerdict]) -> AuditClass {
    let member = if pieces.iter().any(|p| p.relation.is_member() == Some(true)) {
        Some(true)
    } else if pieces.iter().all(|p| p.relation.is_member() == Some(false)) {
        Some(false)
    } else {
        None
    };
    let fraction = pieces
        .iter()
        .map(|p| p.overlap_fraction)
        .sum::<Option<f64>>()
        .map(|sum| sum.min(1.0));
    match (member, production) {
        (None, _) => AuditClass::Undecidable,
        (Some(true), None) => AuditClass::FalseNegative,
        (Some(false), Some(_)) => AuditClass::FalsePositive,
        (Some(true), Some(8)) if fraction.is_some_and(|f| f < 0.999) => AuditClass::StrengthDistorted,
        _ => AuditClass::Agree,
    }
}

pub(crate) fn rows_for_panel(
    head: (&str, &str, &str, &str),
    production: Option<u8>,
    pieces: Vec<PieceVerdict>,
) -> Vec<AuditRow> {
    let (element, label, panel, room_num) = head;
    let class = classify(production, &pieces);
    pieces
        .into_iter()
        .enumerate()
        .map(|(piece, verdict)| AuditRow {
            element: element.to_string(),
            label: label.to_string(),
            panel: panel.to_string(),
            piece,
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
/// `{mesh_id}.mesh`，只在有候选面板时读。只读，不写边。
pub fn audit_records(
    calculator: &crate::room::model::MemoryRoomCalculator,
    records: &[crate::model::memory_store::ProjectedGeometry],
) -> AuditReport {
    use crate::room::model::RoomInput;
    use rayon::prelude::*;

    let mesh_dir = calculator.mesh_dir();
    let outcomes: Vec<Result<Vec<AuditRow>, RecordFailure>> = records
        .par_iter()
        .map(|record| {
            calculator
                .audit_record(record, || {
                    let path = mesh_dir.join(format!("{}.mesh", record.mesh_id()));
                    PlantMesh::des_mesh_file(&path).map_err(|error| anyhow!("{}: {error}", path.display()))
                })
                .map_err(|error| RecordFailure { label: record.label(), error: format!("{error:#}") })
        })
        .collect();
    let mut report = AuditReport { records: records.len(), ..Default::default() };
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
    use crate::room::predicate::{element_in_panel, membership_by_aabb, panel_tri_mesh, AabbVerdict};
    use glam::{Mat4, Vec2, Vec3};
    use parry3d::math::{Point, Real};

    const ROOM_MIN: Vec3 = Vec3::ZERO;
    const ROOM_MAX: Vec3 = Vec3::splat(1000.0);

    fn tri_mesh(mesh: &PlantMesh, matrix: Mat4) -> TriMesh {
        panel_tri_mesh(mesh, matrix).expect("mesh -> trimesh")
    }

    /// 现行生产判据对这个元素的结论（取点与生产一致：元素网格的世界顶点）。
    fn production_says(panel: &TriMesh, element: &TriMesh) -> bool {
        let points: Vec<Point<Real>> = element.vertices().to_vec();
        element_in_panel(panel, element.local_aabb(), || points)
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
        let mut mesh = PlantMesh { indices, vertices, normals: Vec::new(), wire_vertices: Vec::new(), aabb: None };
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
            (Vec3::new(900.0, 400.0, 400.0), Vec3::new(1100.0, 600.0, 600.0), Relation::Intersecting, 0.5),
            (Vec3::splat(-100.0), Vec3::splat(1100.0), Relation::Encloses, 1000.0_f64.powi(3) / 1200.0_f64.powi(3)),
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
        let panel = tri_mesh(&open, Mat4::IDENTITY);
        let element = tri_mesh(&box_mesh_for_test(Vec3::splat(400.0), Vec3::splat(600.0)), Mat4::IDENTITY);
        assert!(matches!(relation_by_surfaces(&panel, &element), Relation::Undecidable(_)));
        assert!(overlap_by_volume(&open, DMat4::IDENTITY, &box_mesh_for_test(Vec3::splat(400.0), Vec3::splat(600.0)), DMat4::IDENTITY).is_err());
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
            assert_eq!(relation_by_surfaces(&panel, &element), Relation::Intersecting, "outside_first={outside_first}");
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
        let placement = Mat4::from_translation(Vec3::new(200.0, 200.0, 500.0))
            * Mat4::from_rotation_z(-std::f32::consts::FRAC_PI_4);
        let bar = tri_mesh(&bar_mesh, placement);
        assert_eq!(
            membership_by_aabb(&panel, bar.local_aabb()).map(|(verdict, _)| verdict),
            Some(AabbVerdict::NeedsPointCheck),
            "夹具要落在“部分角点在内”这一支"
        );
        assert!(bar.vertices().iter().all(|v| !point_inside_panel(&panel, v)), "夹具：顶点全在房外");
        assert_eq!(relation_by_surfaces(&panel, &bar), Relation::Intersecting);
        assert!(overlap(&panel_mesh, &bar_mesh, placement).fraction().unwrap() > 0.0);
        assert!(production_says(&panel, &bar), "F2: 顶点都在房外、杆身穿过房间的元素被判为不在房间里");
    }

    /// F3：U 形（凹）房间，盒子 8 个角点都在房内，但盒身跨过缺口。
    #[test]
    fn red_f3_eight_corners_inside_a_concave_room_is_not_full_containment() {
        let u_shape = [
            Vec2::new(0.0, 0.0), Vec2::new(1000.0, 0.0), Vec2::new(1000.0, 1000.0), Vec2::new(600.0, 1000.0),
            Vec2::new(600.0, 400.0), Vec2::new(400.0, 400.0), Vec2::new(400.0, 1000.0), Vec2::new(0.0, 1000.0),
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
