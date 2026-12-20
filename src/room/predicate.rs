//! 元素是否落在房间面板内——正反两个方向共用的唯一判定口径（ADR-010 §3）。
//! 在此之前存在两套不一致的规则：正向 `cal_room_refnos` 用「AABB 八顶点全在内，
//! 否则取实际几何点逐点兜底」，反向 `query_room_panel_by_point` 只测单点、命中即返回。
//! 同一个横跨两室的构件，两边会给出不同答案；而 `fn::room_code` 又是 `limit 1` 无序取，
//! 于是在材料表上表现为房间号偶发跳动，且没有任何日志会提示。
//! 滑进给 2D 留的 `if solid { OnSolid, is_inside = true }` 分支，复合形状的 best-first 访问器再
//! `if solid && is_inside { ExitEarly }`——房间棱柱的盖面是两百多个船体型线点的三角剖分，共线处

use aios_core::shape::pdms_shape::PlantMesh;
use anyhow::anyhow;
use glam::{DMat4, DVec3, Mat4};
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::{Isometry, Point, Real, Vector};
use parry3d::query::Ray;
use parry3d::query::visitors::RayIntersectionsVisitor;
use parry3d::shape::{Cuboid, TriMesh, TriMeshFlags};
use std::collections::HashMap;

/// 只看包围盒能得出的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AabbVerdict {
    /// 八个顶点全部在面板内——直接算成员，不必再取几何点。
    Inside,
    /// 只有部分顶点在内——需要用实际几何点再判一次。
    NeedsPointCheck,
    /// 一个顶点都不在内。
    Outside,
}

/// 包围盒本身是否可用。NaN / Inf 的盒子在库里真实存在，必须先挡掉。
pub fn aabb_is_usable(aabb: &Aabb) -> bool {
    // 平面、线段和点的盒允许等号。反向区间没有几何含义，极端坐标还可能让中心距离溢出。
    (0..3).all(|axis| aabb.mins[axis] <= aabb.maxs[axis])
        && aabb.extents().magnitude().is_finite()
        && aabb.center().coords.magnitude().is_finite()
}

/// 面板顶点焊接的格距（mm）：同一角点经不同算路得到的坐标只差末几位，按这个格距归成一个顶点，
const PANEL_WELD_STEP_MM: f32 = 0.01;

/// 退化三角的判据：两条边夹角的正弦小于它就算共线（零面积碎片）。
const PANEL_DEGENERATE_SIN: f64 = 1e-7;

/// 成员判据的版本。参与常驻房间代号（`ResidentRoomModel::input_version` 与
/// `MemoryRoomCalculator::from_memory_panels`）的摘要：判据（本文件的判定口径、余量、闭合规则）
/// 改了就改这里，代号随之换代，旧代的边与 ACK 全部作废、整库按新判据重算。
pub(crate) const PREDICATE_VERSION: &str = "room-predicate-exact-mesh-v2.2";

/// 面板 `.mesh` → 判定用三角网。**全仓只有这一处定义**（常驻 [`crate::room::resident::build_tri_mesh`]
/// 与库行那条路 `PanelMeshes::from_rows` 都经它），两条路对同一块面板建出的网格逐位相同。
/// 三步：① 顶点按 [`PANEL_WELD_STEP_MM`] 焊接（首见者留原坐标，按三角遍历序编号、未被引用的顶点不进来，
/// 与 `world_points_of` 的去重口径同向）；② 剔掉顶点重合或三点共线（[`PANEL_DEGENERATE_SIN`]）的三角；
/// 也就不再为半边拓扑错误付代价。剔完一个三角都不剩返回 `None`。
/// ④ 焊完必须闭合（[`is_closed`]）：射线奇偶只在闭合网格上成立，不闭合的面板在这里就拒掉，
/// 由调用方记成这块面板的失败（常驻路 `stage=mesh-warm`，降级进保护集），而不是带着不可信的内外判断照算。
pub fn panel_tri_mesh(mesh: &PlantMesh, matrix: Mat4) -> Option<TriMesh> {
    panel_tri_mesh_checked(mesh, matrix).ok()
}

/// 面板网格为什么不能用来判归属。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelMeshRefusal {
    /// 索引数不是 3 的倍数，或索引越界。
    Malformed,
    /// 剔完退化三角一个都不剩。
    NoTriangles,
    /// 有边被奇数个三角共用（网格有洞）。
    NotClosed,
}

impl std::fmt::Display for PanelMeshRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Malformed => "panel mesh has malformed indices or non-finite coordinates",
            Self::NoTriangles => "panel mesh has no non-degenerate triangle",
            Self::NotClosed => "panel mesh is not closed (an edge is shared by an odd number of triangles)",
        })
    }
}

/// [`panel_tri_mesh`] 带拒收原因的那一版。
pub fn panel_tri_mesh_checked(mesh: &PlantMesh, matrix: Mat4) -> Result<TriMesh, PanelMeshRefusal> {
    // 优先保留精确闭壳。固定格距焊接会压掉尚有面积的窄面、合并两条不同的棱。
    if let Ok(exact) = build_tri_mesh(mesh, matrix, true) {
        if is_closed(&exact) {
            return Ok(exact);
        }
    }
    let tri_mesh = weld_tri_mesh(mesh, matrix)?;
    if !is_closed(&tri_mesh) {
        return Err(PanelMeshRefusal::NotClosed);
    }
    Ok(tri_mesh)
}

/// 元素网格 → 世界三角网：与面板同一套焊接与剔退化，但**不要求闭合**（元素网格常常不是合格实体，
/// 表面相交测试照样成立）。
pub fn element_tri_mesh(mesh: &PlantMesh, matrix: Mat4) -> Option<TriMesh> {
    weld_tri_mesh(mesh, matrix).ok()
}

fn weld_tri_mesh(mesh: &PlantMesh, matrix: Mat4) -> Result<TriMesh, PanelMeshRefusal> {
    build_tri_mesh(mesh, matrix, false)
}

fn build_tri_mesh(
    mesh: &PlantMesh,
    matrix: Mat4,
    exact: bool,
) -> Result<TriMesh, PanelMeshRefusal> {
    if !matrix.is_finite() || mesh.indices.len() < 3 || mesh.indices.len() % 3 != 0 {
        return Err(PanelMeshRefusal::Malformed);
    }
    if mesh
        .indices
        .iter()
        .any(|&i| (i as usize) >= mesh.vertices.len())
    {
        return Err(PanelMeshRefusal::Malformed);
    }
    let key_of = |p: &glam::Vec3| -> [i64; 3] {
        if exact {
            return p.to_array().map(|x| if x==0. {0} else {x.to_bits() as i64});
        }
        [
            (p.x / PANEL_WELD_STEP_MM).round() as i64,
            (p.y / PANEL_WELD_STEP_MM).round() as i64,
            (p.z / PANEL_WELD_STEP_MM).round() as i64,
        ]
    };
    let mut welded: HashMap<[i64; 3], u32> = HashMap::new();
    let mut local: Vec<glam::Vec3> = Vec::new();
    let mut triangles: Vec<[u32; 3]> = Vec::new();
    for tri in mesh.indices.chunks(3) {
        let corners = [
            mesh.vertices[tri[0] as usize],
            mesh.vertices[tri[1] as usize],
            mesh.vertices[tri[2] as usize],
        ];
        if corners.iter().any(|p| !p.is_finite()) {
            return Err(PanelMeshRefusal::Malformed);
        }
        let [a, b, c] = corners.map(|p| DVec3::new(p.x as f64, p.y as f64, p.z as f64));
        let e1 = b - a;
        let e2 = c - a;
        let cross = e1.cross(e2).length();
        let scale = e1.length() * e2.length();
        if !(scale > 0.0) || cross == 0. || (!exact && cross <= PANEL_DEGENERATE_SIN * scale) {
            continue;
        }
        let mut ids = [0u32; 3];
        for (slot, p) in corners.iter().enumerate() {
            let next = local.len() as u32;
            ids[slot] = *welded.entry(key_of(p)).or_insert_with(|| {
                local.push(*p);
                next
            });
        }
        if ids[0] == ids[1] || ids[1] == ids[2] || ids[0] == ids[2] {
            continue;
        }
        triangles.push(ids);
    }
    if triangles.is_empty() {
        return Err(PanelMeshRefusal::NoTriangles);
    }
    let points: Vec<Point<Real>> = local
        .iter()
        .map(|p| matrix.transform_point3(*p).into())
        .collect();
    if points.iter().any(|p| !p.coords.magnitude().is_finite()) {
        return Err(PanelMeshRefusal::Malformed);
    }
    // 世界坐标舍入后可能有重合顶点。剔除折叠面后仍需通过整张网的闭合检查。
    triangles.retain(|face| {
        let [a, b, c] = face.map(|i| {
            let p = points[i as usize];
            DVec3::new(p.x as f64, p.y as f64, p.z as f64)
        });
        (b - a).cross(c - a).length_squared() > 0.
    });
    if triangles.is_empty() {
        return Err(PanelMeshRefusal::NoTriangles);
    }
    Ok(TriMesh::with_flags(points, triangles, TriMeshFlags::MERGE_DUPLICATE_VERTICES))
}

/// 三条互不平行、避开坐标轴与常见 45° 面的方向；一次判定各投一票。
const PARITY_RAY_DIRECTIONS: [[f64; 3]; 3] = [
    [0.7730, 0.3319, 0.5411],
    [-0.2000, 0.9000, 0.3000],
    [0.1000, -0.4000, 0.8500],
];

/// 点是否在面板实体内：三条方向各数一次穿越，奇数为内，三取二。
pub fn point_inside_panel(panel: &TriMesh, point: &Point<Real>) -> bool {
    let votes = PARITY_RAY_DIRECTIONS
        .iter()
        .filter(|direction| crossings_are_odd(panel, point, DVec3::from_array(**direction)))
        .count();
    votes >= 2
}

fn crossings_are_odd(panel: &TriMesh, point: &Point<Real>, direction: DVec3) -> bool {
    let direction = direction.normalize();
    let origin = DVec3::new(point.x as f64, point.y as f64, point.z as f64);
    let ray = Ray::new(*point, Vector::new(direction.x as f32, direction.y as f32, direction.z as f32));
    let mut crossings = 0usize;
    let mut on_candidate = |index: &u32| -> bool {
        let tri = panel.triangle(*index);
        let to_d = |p: Point<Real>| DVec3::new(p.x as f64, p.y as f64, p.z as f64);
        if ray_crosses_triangle(origin, direction, [to_d(tri.a), to_d(tri.b), to_d(tri.c)]) {
            crossings += 1;
        }
        true
    };
    let mut visitor = RayIntersectionsVisitor::new(&ray, Real::MAX, &mut on_candidate);
    panel.qbvh().traverse_depth_first(&mut visitor);
    crossings % 2 == 1
}

/// Möller–Trumbore（f64）。闭区间取边界：公共边上的重复计数交给多数票。
fn ray_crosses_triangle(origin: DVec3, direction: DVec3, [a, b, c]: [DVec3; 3]) -> bool {
    let e1 = b - a;
    let e2 = c - a;
    let h = direction.cross(e2);
    let det = e1.dot(h);
    let scale = e1.length() * e2.length();
    if !(scale > 0.0) || det.abs() <= 1e-12 * scale {
        return false;
    }
    let inv = 1.0 / det;
    let s = origin - a;
    let u = inv * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return false;
    }
    let q = s.cross(e1);
    let v = inv * direction.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return false;
    }
    inv * e2.dot(q) > 0.0
}

/// 八个顶点里有几个落在面板内（0–8）。
/// 它的房间。`room_relate.inside_count` 存的就是它，供 `fn::room_code` 排序取首条
pub fn count_vertices_inside(panel: &TriMesh, aabb: &Aabb) -> u8 {
    aabb.vertices()
        .iter()
        .filter(|v| point_inside_panel(panel, v))
        .count() as u8
}

/// 顶点计数到结论的映射。调用方若已经拿到计数（要用它排序），可以直接用这个，
pub fn verdict_of(inside_count: u8) -> AabbVerdict {
    match inside_count {
        8 => AabbVerdict::Inside,
        0 => AabbVerdict::Outside,
        _ => AabbVerdict::NeedsPointCheck,
    }
}

/// 第一轮：拿元素的世界包围盒对面板做八顶点测试（结论口径同 [`membership_by_aabb`]）。
pub fn classify_by_aabb(panel: &TriMesh, aabb: &Aabb) -> AabbVerdict {
    membership_by_aabb(panel, aabb).map_or(AabbVerdict::Outside, |(verdict, _)| verdict)
}

/// 「面板表面碰没碰到包围盒」这一问把盒子各向外扩的余量（mm）。记录上的世界盒与焊接后的网格差在 f32 末几位，
/// 只贴着面板表面的元素（体积比例 0）会被不扩的盒子判成「没碰到 → 整块在外」，而真实网格是相接的
/// （ams 7997 复核里 5 条漏判）。正反向粗筛和表面测试都从原盒出发，不能叠加余量。
pub(crate) const BOX_SURFACE_MARGIN_MM: f32 = 1.0;

/// 每次查询只扩查询侧，索引、角点计数和中心距离始终使用原盒。
pub(crate) fn candidate_bounds(bounds: &Aabb) -> Aabb {
    bounds.loosened(BOX_SURFACE_MARGIN_MM)
}

/// 面板表面有没有三角碰到元素包围盒（实心盒，外扩 [`BOX_SURFACE_MARGIN_MM`]）。没碰到时盒子整块在面板实体内或整块在外，
/// 八个角点的计数才能当结论用；碰到了就必须看元素真实网格。
fn box_meets_panel_surface(panel: &TriMesh, aabb: &Aabb) -> bool {
    let query = candidate_bounds(aabb);
    let center = query.center();
    let cuboid = Cuboid::new(query.half_extents());
    parry3d::query::intersection_test(
        &Isometry::identity(),
        panel,
        &Isometry::translation(center.x, center.y, center.z),
        &cuboid,
    )
    .unwrap_or(true)
}

/// 归属强度的次键：元素包围盒中心到面板包围盒中心的距离，越小越像「主房间」。
/// 与 `inside_count` 一样，在判定过程中顺手就能算出来，没有额外几何开销。
pub fn center_distance(panel_aabb: &Aabb, element_aabb: &Aabb) -> f32 {
    (panel_aabb.center() - element_aabb.center()).magnitude()
}

/// 第二轮：任一实际几何点落在面板内即算成员。点必须已经变换到世界坐标系。
pub fn any_point_inside(panel: &TriMesh, world_pts: impl IntoIterator<Item = Point<f32>>) -> bool {
    world_pts.into_iter().any(|p| point_inside_panel(panel, &p))
}

/// 第一轮的完整结果：包围盒结论 + 顶点计数，盒子不可用时为 `None`。
/// 计数与结论一起给出，是因为反向路径两样都要——计数同时是 `room_relate.inside_count`
/// 排序键（ADR-010 §5）。分两次问的话，同一块面板的八次点包含测试要跑两遍。
/// 结论只在**面板表面没碰到盒子**时才由计数给（8 = 盒子整块在内、0 = 整块在外，两者都是确定的）；
/// 碰到了一律 `NeedsPointCheck`：凹房间里 8 个角点都在内的盒子照样可能跨过缺口，0 个角点在内的盒子
/// 照样可能被一段管子穿过。
pub fn membership_by_aabb(panel: &TriMesh, aabb: &Aabb) -> Option<(AabbVerdict, u8)> {
    if !aabb_is_usable(aabb) {
        return None;
    }
    let inside = count_vertices_inside(panel, aabb);
    let verdict = if box_meets_panel_surface(panel, aabb) {
        AabbVerdict::NeedsPointCheck
    } else {
        verdict_of(inside)
    };
    Some((verdict, inside))
}

/// 两轮合一的布尔形（测试与只要「是不是成员」的调用方用）：口径就是 [`element_membership`]。
pub fn element_in_panel(panel: &TriMesh, aabb: &Aabb, shape: impl FnOnce() -> ElementShape) -> bool {
    let mut element = LazyElement::new(|| Ok(shape()));
    matches!(element_membership(panel, aabb, &mut element), Ok(Some(_)))
}

// ---- 精确关系：生产判据与复核判定器共用的唯一实现 ----

/// 元素与一块房间面板的几何关系。
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub enum Relation {
    /// 元素网格完全在房间实体内。
    Contained,
    /// 两张网格的表面相交、接触，或两侧实体仅部分重叠。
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

/// 三角网是否闭合（水密）：每条无向边被**偶数**个三角共用。射线奇偶法只在闭合网格上成立；
/// 偶数而非恰好两个：两个实体贴着一条棱焊在一起时（ams 7997 面板 `24381/34950` 有一条边被 4 个三角共用），
/// 曲面仍是水密的，奇偶照样成立。
pub fn is_closed(mesh: &TriMesh) -> bool {
    let mut uses: HashMap<(u32, u32), u32> = HashMap::new();
    for tri in mesh.indices() {
        for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
            *uses.entry((a.min(b), a.max(b))).or_default() += 1;
        }
    }
    !uses.is_empty() && uses.values().all(|&n| n % 2 == 0)
}

/// 单精度三角形相交可能把很长的斜面附近的间隙判成接触。
/// 只在每个候选三角形对都有严格分离证据时否决，并继续检查双向包含。
fn surfaces_may_touch(panel: &TriMesh, element: &TriMesh) -> bool {
    let point = |p: Point<Real>| DVec3::new(p.x as f64, p.y as f64, p.z as f64);
    let vertices = |mesh: &TriMesh, i: u32| {
        let t = mesh.triangle(i);
        [point(t.a), point(t.b), point(t.c)]
    };
    let apart = |[o, p, q]: [DVec3; 3], other: [DVec3; 3]| {
        let n = (p - o).cross(q - o);
        let d = other.map(|v| (v - o).dot(n));
        let tol = 64.
            * f64::EPSILON
            * (p - o).length()
            * (q - o).length()
            * other.iter().map(|v| (*v - o).length()).fold(0., f64::max);
        d.iter().all(|&x| x > tol) || d.iter().all(|&x| x < -tol)
    };
    // 对大网格复用既有空间树，只在盒子相交处进行双精度测试。
    for i in 0..element.indices().len() {
        let a = vertices(element, i as u32);
        let bb = element.triangle(i as u32).local_aabb();
        let mut hit = false;
        let mut visit = |index: &u32| {
            let b = vertices(panel, *index);
            if !apart(a, b) && !apart(b, a) {
                hit = true;
                false
            } else {
                true
            }
        };
        let mut visitor =
            parry3d::query::visitors::BoundingVolumeIntersectionsVisitor::new(&bb, &mut visit);
        panel.qbvh().traverse_depth_first(&mut visitor);
        if hit {
            return true;
        }
    }
    false
}

/// 表面相交 + 内部点判断。两张网都必须已经在世界坐标系里。
pub fn relation_by_surfaces(panel: &TriMesh, element: &TriMesh) -> Relation {
    if !is_closed(panel) {
        return Relation::Undecidable("room panel mesh is not closed".into());
    }
    if !panel.local_aabb().intersects(element.local_aabb()) {
        return Relation::Disjoint;
    }
    let identity = Isometry::identity();
    match parry3d::query::intersection_test(&identity, panel, &identity, element) {
        Ok(true) if surfaces_may_touch(panel,element) => return Relation::Intersecting,
        Ok(true) => {},
        Ok(false) => {}
        Err(_) => return Relation::Undecidable("trimesh pair intersection unsupported".into()),
    }
    // 表面不相交：每个连通分量要么整块在另一张网里面，要么整块在外面，所以**每块**取一个顶点即可定。
    // 只取一个顶点只对单块实体成立：一件由几块互不相连的实体组成、一块在房内一块在房外的元素会被判成分离。
    let seeds = component_seeds(element);
    if seeds.is_empty() {
        return Relation::Undecidable("element mesh has no triangles".into());
    }
    let inside = seeds.iter().filter(|seed| point_inside_panel(panel, seed)).count();
    if inside > 0 && inside < seeds.len() {
        return Relation::Intersecting;
    }
    // 即便构件表面全部在房内，它也可能包着房间的内腔。反过来，构件可能只包住一部分房间闭壳。
    // 开放构件只能按表面判定，不能拿它做反向射线奇偶测试。
    if is_closed(element) {
        let shells = component_seeds(panel);
        let enclosed = shells.iter().filter(|seed| point_inside_panel(element, seed)).count();
        if enclosed > 0 {
            return if enclosed == shells.len() && inside == 0 {
                Relation::Encloses
            } else {
                Relation::Intersecting
            };
        }
    }
    if inside == seeds.len() { Relation::Contained } else { Relation::Disjoint }
}

/// 每个连通分量（按三角形共用顶点连通）取一个被三角形用到的顶点。
fn component_seeds(mesh: &TriMesh) -> Vec<Point<Real>> {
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

/// 体积求交的结果：重叠体积与元素自身体积（mm³）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Overlap {
    pub intersection_mm3: f64,
    pub element_mm3: f64,
}

impl Overlap {
    /// 与复核共用边界，允许全包含时浮点求和的微小正误差。异常体积不能截断成正常比例。
    pub fn fraction(&self) -> Option<f64> {
        if !self.element_mm3.is_finite() || self.element_mm3 <= 0.0 || self.intersection_mm3 < 0.0 {
            return None;
        }
        let fraction = self.intersection_mm3 / self.element_mm3;
        (0.0..=1.0 + 1e-10).contains(&fraction).then(|| fraction.min(1.0))
    }
}

/// 经 `e3d_model::csg` 求交算体积。任一侧不是合格的封闭实体时返回错误，不猜。
pub fn overlap_by_volume(
    panel: &PlantMesh,
    panel_to_world: DMat4,
    element: &PlantMesh,
    element_to_world: DMat4,
) -> anyhow::Result<Overlap> {
    use aios_mesh_tessellate::manifold_csg::plant_mesh_to_manifold;
    for (mesh, transform) in [(panel, panel_to_world), (element, element_to_world)] {
        anyhow::ensure!(
            transform.is_finite()
                && mesh.vertices.iter().all(|point| point.is_finite())
                && mesh.indices.len() % 3 == 0
                && mesh.indices.iter().all(|&i| (i as usize) < mesh.vertices.len()),
            "invalid mesh for room intersection"
        );
    }
    let room = plant_mesh_to_manifold(panel, panel_to_world)?;
    room.status()
        .map_err(|error| anyhow!("room panel is not a valid solid: {error:?}"))?;
    let part = plant_mesh_to_manifold(element, element_to_world)?;
    part.status()
        .map_err(|error| anyhow!("element is not a valid solid: {error:?}"))?;
    let (room_mm3, element_mm3) = (room.volume(), part.volume());
    anyhow::ensure!(room_mm3.is_finite() && room_mm3 > 0.0, "invalid room volume: {room_mm3}");
    anyhow::ensure!(element_mm3.is_finite() && element_mm3 > 0.0, "invalid element volume: {element_mm3}");
    let shared = room.intersection(&part);
    shared.status().map_err(|error| anyhow!("room intersection failed: {error:?}"))?;
    let overlap = Overlap { intersection_mm3: shared.volume(), element_mm3 };
    anyhow::ensure!(
        overlap.fraction().is_some() && overlap.intersection_mm3 <= room_mm3 * (1.0 + 1e-10),
        "invalid intersection volume: {} for room {room_mm3} and element {element_mm3}",
        overlap.intersection_mm3
    );
    Ok(overlap)
}

/// 世界坐标的三角网折回 `PlantMesh`（配单位变换喂给体积求交）。
pub(crate) fn plant_mesh_of(mesh: &TriMesh) -> PlantMesh {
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

/// 成员边上存的关系种类（[`Relation`] 里算成员的那三种）。库里存小写串。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemberRelation {
    Contained,
    Intersecting,
    Encloses,
}

impl MemberRelation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Contained => "contained",
            Self::Intersecting => "intersecting",
            Self::Encloses => "encloses",
        }
    }

    /// [`Self::as_str`] 的反向；不认识的串回 `None`。
    pub fn from_wire(value: &str) -> Option<Self> {
        [Self::Contained, Self::Intersecting, Self::Encloses]
            .into_iter()
            .find(|relation| relation.as_str() == value)
    }

    pub fn of(relation: &Relation) -> Option<Self> {
        match relation {
            Relation::Contained => Some(Self::Contained),
            Relation::Intersecting => Some(Self::Intersecting),
            Relation::Encloses => Some(Self::Encloses),
            Relation::Disjoint | Relation::Undecidable(_) => None,
        }
    }
}

/// 一件元素对一片面板网格的归属结论。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Membership {
    pub relation: MemberRelation,
    /// 元素 AABB 八顶点落在面板内的个数（0–8），老读者的排序键，照旧写。
    pub inside_count: u8,
    /// 元素体积落在房间内的比例（0–1）；元素不是合格实体、体积求交做不了时为 `None`。
    pub overlap_fraction: Option<f64>,
}

/// 判定要用的元素几何：世界三角网（表面相交）、原网格与「网格 → 世界」（体积求交）。
/// 网格建不成三角网（全是退化三角）时退回世界顶点逐点判断。
pub struct ElementShape {
    tri: Option<TriMesh>,
    solid: Option<(PlantMesh, DMat4)>,
    points: Vec<Point<Real>>,
}

impl ElementShape {
    pub fn from_mesh(mesh: PlantMesh, mesh_to_world: DMat4) -> anyhow::Result<Self> {
        anyhow::ensure!(
            mesh.indices.len() >= 3
                && mesh.indices.len() % 3 == 0
                && mesh.indices.iter().all(|&i| (i as usize) < mesh.vertices.len()),
            "invalid component mesh"
        );
        let transform = mesh_to_world.as_mat4();
        let tri = match weld_tri_mesh(&mesh, transform) {
            Ok(tri) => Some(tri),
            Err(PanelMeshRefusal::NoTriangles) => None,
            Err(error) => anyhow::bail!("invalid component mesh: {error}"),
        };
        let points = if tri.is_none() {
            mesh.indices
                .iter()
                .map(|&i| transform.transform_point3(mesh.vertices[i as usize]).into())
                .collect()
        } else {
            Vec::new()
        };
        Ok(Self { tri, solid: Some((mesh, mesh_to_world)), points })
    }

    /// 只有世界三角网（测试夹具；没有体积求交，比例为 `None`）。
    pub fn from_tri(tri: TriMesh) -> Self {
        Self { tri: Some(tri), solid: None, points: Vec::new() }
    }

    /// 只有世界点（没有网格可用的调用方）：逐点判断，比例为 `None`。
    pub fn from_points(points: Vec<Point<Real>>) -> Self {
        Self { tri: None, solid: None, points }
    }
}

/// 元素几何按需取一次：只有包围盒判不了的那几片面板才读网格，一件元素对多片面板只读一次。
pub struct LazyElement<F> {
    load: Option<F>,
    shape: Option<ElementShape>,
}

impl<F: FnOnce() -> anyhow::Result<ElementShape>> LazyElement<F> {
    pub fn new(load: F) -> Self {
        Self { load: Some(load), shape: None }
    }

    fn get(&mut self) -> anyhow::Result<&ElementShape> {
        if self.shape.is_none() {
            let load = self
                .load
                .take()
                .ok_or_else(|| anyhow!("element geometry failed to load earlier"))?;
            self.shape = Some(load()?);
        }
        Ok(self.shape.as_ref().expect("just loaded"))
    }
}

/// **生产判据**：一件元素对一片（闭合的）面板网格是不是成员，是的话关系种类、八角点计数与体积比例。
/// 包围盒能确定的（面板表面不碰盒子）直接定：整块在内 = `Contained`、比例 1；整块在外 = 不是成员。
/// 其余一律按真实网格判 [`relation_by_surfaces`]（与复核判定器同一个函数），任何接触都算成员；
/// 相交 / 包住的再经 [`overlap_by_volume`] 求比例，求不了（元素不是合格实体）比例为 `None`，关系照样定归属。
pub fn element_membership<F: FnOnce() -> anyhow::Result<ElementShape>>(
    panel: &TriMesh,
    aabb: &Aabb,
    element: &mut LazyElement<F>,
) -> anyhow::Result<Option<Membership>> {
    let (verdict, inside_count) = membership_by_aabb(panel, aabb)
        .ok_or_else(|| anyhow!("invalid room input bounds"))?;
    let shape = match verdict {
        AabbVerdict::Inside => {
            return Ok(Some(Membership {
                relation: MemberRelation::Contained,
                inside_count,
                overlap_fraction: Some(1.0),
            }));
        }
        AabbVerdict::Outside => return Ok(None),
        AabbVerdict::NeedsPointCheck => element.get()?,
    };
    let relation = match &shape.tri {
        Some(tri) => relation_by_surfaces(panel, tri),
        None => {
            anyhow::ensure!(
                !shape.points.is_empty() && shape.points.iter().all(|p| p.coords.magnitude().is_finite()),
                "invalid room input points"
            );
            let inside = shape.points.iter().filter(|p| point_inside_panel(panel, p)).count();
            match inside {
                0 => Relation::Disjoint,
                n if n == shape.points.len() => Relation::Contained,
                _ => Relation::Intersecting,
            }
        }
    };
    if let Relation::Undecidable(reason) = &relation {
        anyhow::bail!("room relation undecidable: {reason}");
    }
    let Some(kind) = MemberRelation::of(&relation) else {
        return Ok(None);
    };
    let overlap_fraction = match kind {
        MemberRelation::Contained => Some(1.0),
        MemberRelation::Intersecting | MemberRelation::Encloses => shape
            .solid
            .as_ref()
            .and_then(|(mesh, to_world)| {
                overlap_by_volume(&plant_mesh_of(panel), DMat4::IDENTITY, mesh, *to_world).ok()
            })
            .and_then(|overlap| overlap.fraction()),
    };
    Ok(Some(Membership { relation: kind, inside_count, overlap_fraction }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::model::box_mesh_for_test;
    use glam::{Mat4, Quat, Vec3};
    use parry3d::query::PointQuery;

    fn panel(min: Vec3, max: Vec3) -> TriMesh {
        panel_tri_mesh(&box_mesh_for_test(min, max), Mat4::IDENTITY).expect("box -> trimesh")
    }

    fn aabb(min: Vec3, max: Vec3) -> Aabb { Aabb::new(min.into(), max.into()) }

    #[test]
    fn fully_contained_box_short_circuits_on_aabb() {
        let room = panel(Vec3::ZERO, Vec3::splat(1000.0));
        let verdict = classify_by_aabb(&room, &aabb(Vec3::splat(400.0), Vec3::splat(600.0)));
        assert_eq!(verdict, AabbVerdict::Inside);
    }

    #[test]
    fn disjoint_box_is_outside() {
        let room = panel(Vec3::ZERO, Vec3::splat(1000.0));
        let verdict = classify_by_aabb(&room, &aabb(Vec3::splat(2000.0), Vec3::splat(2100.0)));
        assert_eq!(verdict, AabbVerdict::Outside);
    }

    #[test]
    fn straddling_box_defers_to_point_check() {
        let room = panel(Vec3::ZERO, Vec3::splat(1000.0));
        let straddle = aabb(Vec3::new(900.0, 400.0, 400.0), Vec3::new(1100.0, 600.0, 600.0));
        assert_eq!(classify_by_aabb(&room, &straddle), AabbVerdict::NeedsPointCheck);
        assert!(element_in_panel(&room, &straddle, || {
            ElementShape::from_points(vec![Point::new(950.0, 500.0, 500.0)])
        }));
        assert!(!element_in_panel(&room, &straddle, || {
            ElementShape::from_points(vec![Point::new(1050.0, 500.0, 500.0)])
        }));
    }

    #[test]
    fn unusable_aabb_is_rejected_before_any_geometry_work() {
        let room = panel(Vec3::ZERO, Vec3::splat(1000.0));
        let broken = aabb(Vec3::splat(f32::NAN), Vec3::splat(f32::NAN));
        assert!(!aabb_is_usable(&broken));
        assert!(!element_in_panel(&room, &broken, || {
            ElementShape::from_points(vec![Point::new(500.0, 500.0, 500.0)])
        }));
        assert_eq!(membership_by_aabb(&room, &broken), None);
    }

    #[test]
    fn invalid_bounds_and_nonfinite_geometry_fail_instead_of_clearing_edges() {
        let room = panel(Vec3::ZERO, Vec3::splat(1000.0));
        for bounds in [
            aabb(Vec3::new(10., 0., 0.), Vec3::ONE),
            aabb(Vec3::ZERO, Vec3::splat(f32::INFINITY)),
            aabb(Vec3::splat(f32::MAX), Vec3::splat(f32::MAX)),
        ] {
            let mut element = LazyElement::new(|| panic!("invalid input must not load a mesh"));
            assert!(element_membership(&room, &bounds, &mut element).is_err());
        }
        let mut broken = box_mesh_for_test(Vec3::ZERO, Vec3::ONE);
        broken.vertices[0].x = f32::NAN;
        assert!(panel_tri_mesh(&broken, Mat4::IDENTITY).is_none());
        assert!(ElementShape::from_mesh(broken, DMat4::IDENTITY).is_err());
    }

    #[test]
    fn invalid_volumes_cannot_be_clamped_to_a_plausible_strength() {
        for (element_mm3, intersection_mm3) in [
            (0., 0.), (-1., 0.), (f64::NAN, 0.), (f64::INFINITY, 1.),
            (1., -0.1), (1., 1.1), (1., f64::INFINITY), (1., f64::NAN),
        ] {
            assert_eq!(Overlap { element_mm3, intersection_mm3 }.fraction(), None);
        }
        assert_eq!(Overlap { element_mm3: 1., intersection_mm3: 1. + f64::EPSILON }.fraction(), Some(1.));
        let room = box_mesh_for_test(Vec3::ZERO, Vec3::splat(10.));
        let mut bad = box_mesh_for_test(Vec3::ONE, Vec3::splat(2.));
        for face in bad.indices.chunks_exact_mut(3) {
            face.swap(1, 2);
        }
        assert!(overlap_by_volume(&room, DMat4::IDENTITY, &bad, DMat4::IDENTITY).is_err());
        bad.indices[0] = u32::MAX;
        assert!(overlap_by_volume(&room, DMat4::IDENTITY, &bad, DMat4::IDENTITY).is_err());
    }

    #[test]
    fn the_two_phase_form_agrees_with_the_single_shot_predicate() {
        let room = panel(Vec3::ZERO, Vec3::splat(1000.0));
        let inside_pt = || vec![Point::new(950.0, 500.0, 500.0)];
        let cases = [
            (aabb(Vec3::splat(400.0), Vec3::splat(600.0)), AabbVerdict::Inside, 8),
            (aabb(Vec3::splat(2000.0), Vec3::splat(2100.0)), AabbVerdict::Outside, 0),
            (aabb(Vec3::new(900.0, 400.0, 400.0), Vec3::new(1100.0, 600.0, 600.0)), AabbVerdict::NeedsPointCheck, 4),
        ];
        for (box_of, expected, inside_count) in cases {
            let (verdict, count) = membership_by_aabb(&room, &box_of).expect("盒子可用时必须有结论");
            assert_eq!(verdict, expected);
            assert_eq!(count, inside_count);
            let two_phase = match verdict {
                AabbVerdict::Inside => true,
                AabbVerdict::Outside => false,
                AabbVerdict::NeedsPointCheck => any_point_inside(&room, inside_pt()),
            };
            assert_eq!(two_phase, element_in_panel(&room, &box_of, || ElementShape::from_points(inside_pt())));
        }
    }

    #[test]
    fn a_degenerate_cap_triangle_cannot_turn_an_outside_point_into_a_member() {
        let mut mesh = box_mesh_for_test(Vec3::ZERO, Vec3::splat(1000.0));
        // 顶盖上一片共线三角：(0,0,1000)-(500,0,1000)-(1000,0,1000)
        let base = mesh.vertices.len() as u32;
        mesh.vertices.push(Vec3::new(0.0, 0.0, 1000.0));
        mesh.vertices.push(Vec3::new(500.0, 0.0, 1000.0));
        mesh.vertices.push(Vec3::new(1000.0, 0.0, 1000.0));
        mesh.indices.extend([base, base + 1, base + 2]);
        let near = mesh.vertices.len() as u32;
        mesh.vertices.push(Vec3::new(1000.0001, 1000.0, 1000.0));
        for i in mesh.indices[30..36].iter_mut() {
            if *i == 6 {
                *i = near;
            }
        }
        let far_outside = Point::new(500.0, -3000.0, 900.0);
        let room = panel_tri_mesh(&mesh, Mat4::IDENTITY).expect("box + sliver -> trimesh");
        assert_eq!(room.indices().len(), 12, "退化三角在建网时就剔掉");
        assert_eq!(room.vertices().len(), 8, "近重复角点焊成一个");
        assert!(!point_inside_panel(&room, &far_outside));
        assert!(point_inside_panel(&room, &Point::new(500.0, 500.0, 500.0)));
        assert_eq!(count_vertices_inside(&room, &aabb(Vec3::splat(400.0), Vec3::splat(600.0))), 8);
    }

    /// 只贴着面板表面的元素，记录上的世界盒比网格短 0.01 mm（f32 末位差）：仍要去看真实网格、判成相交成员，
    /// 不能被包围盒判成「整块在外」（ams 7997 复核里的 5 条漏判就是这样）。
    #[test]
    fn an_element_touching_the_panel_surface_is_a_member_even_when_its_box_falls_short() {
        let room = panel(Vec3::ZERO, Vec3::splat(1000.0));
        let mesh = box_mesh_for_test(Vec3::new(1000.0, 400.0, 400.0), Vec3::new(1100.0, 600.0, 600.0));
        let short_box = aabb(Vec3::new(1000.01, 400.0, 400.0), Vec3::new(1100.0, 600.0, 600.0));
        let mut element = LazyElement::new(|| ElementShape::from_mesh(mesh, DMat4::IDENTITY));
        let membership = element_membership(&room, &short_box, &mut element)
            .unwrap()
            .expect("touching the surface is contact");
        assert_eq!(membership.relation, MemberRelation::Intersecting);
        assert_eq!(membership.inside_count, 0, "inside_count still counts the stored box");
    }

    #[test]
    fn thin_closed_faces_survive_and_diagonal_gaps_are_not_contacts() {
        let thin = panel(Vec3::ZERO, Vec3::new(0.003, 1., 1.));
        assert_eq!(thin.indices().len(), 12);
        assert!(is_closed(&thin));
        let wall = box_mesh_for_test(Vec3::new(-20000., 0., 0.), Vec3::new(20000., 10., 3900.));
        let place =
            Mat4::from_translation(Vec3::new(6358.5, 21228.85, 0.)) * Mat4::from_rotation_z(-0.32);
        let wall = panel_tri_mesh(&wall, place).unwrap();
        let element = box_mesh_for_test(Vec3::new(0., -500., 1900.), Vec3::new(500., -0.4, 2100.));
        let part = element_tri_mesh(&element, place).unwrap();
        assert!(wall.local_aabb().intersects(part.local_aabb()));
        assert!(!surfaces_may_touch(&wall, &part));
        assert_eq!(relation_by_surfaces(&wall, &part), Relation::Disjoint);
    }

    #[test]
    fn welding_keeps_first_seen_coordinates_and_drops_nothing_from_a_clean_box() {
        let room = panel(Vec3::ZERO, Vec3::splat(1000.0));
        assert_eq!(room.vertices().len(), 8);
        assert_eq!(room.indices().len(), 12);
        let mut coords: Vec<[f32; 3]> = room.vertices().iter().map(|p| [p.x, p.y, p.z]).collect();
        coords.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(coords[0], [0.0, 0.0, 0.0]);
        assert_eq!(coords[7], [1000.0, 1000.0, 1000.0]);
    }

    /// 真网格用例（ams 7997 房间面板 `24381/34950`，R320；`.mesh` 内容寻址 `e3d_baked_v2_cc395607…`，
    /// 世界变换取库上 `inst_relate.world_trans_d`）：**盒外点不得为成员**。
    /// 2026-09-18 live 复核（`D:\adr078-verify\live-run-1112-8000\evidence\probe-output.txt`）里，
    /// 当天两版都被 `contains_point` 判成 8/8 在 R320 内；`17496/122987`（PANE，面板本地系 y ≈ −1365，
    #[test]
    fn a_real_room_prism_never_admits_points_outside_its_own_box() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/room_panel_24381_34950_R320.mesh");
        let mesh = PlantMesh::des_mesh_file(&path).expect("fixture .mesh");
        assert_eq!(mesh.indices.len() / 3, 818, "夹具就是那块面板");
        let world = Mat4::from_scale_rotation_translation(
            Vec3::ONE,
            Quat::from_xyzw(0.0, 0.0, 0.96588945, -0.25895476),
            Vec3::new(20263.43, 11699.11, 80.0),
        );
        let room = panel_tri_mesh(&mesh, world).expect("panel trimesh");
        assert!(
            room.vertices().len() <= 411 && room.indices().len() <= 818,
            "焊接后顶点 {} / 三角 {}",
            room.vertices().len(),
            room.indices().len()
        );
        let panel_box = *room.local_aabb();
        assert!(panel_box.mins.x > -1.0 && panel_box.mins.x < 1.0, "{:?}", panel_box);
        let floor_72903 = aabb(Vec3::new(-1182.973, 3922.7922, 3500.0), Vec3::new(499.2624, 4246.7715, 3550.0));
        let pane_122987 = aabb(Vec3::new(5311.6123, 4637.985, 150.0), Vec3::new(5536.2534, 4872.806, 450.0));
        assert!(floor_72903.mins.x < panel_box.mins.x, "这个盒角本来就在面板盒外");
        assert_eq!(membership_by_aabb(&room, &floor_72903), Some((AabbVerdict::Outside, 0)));
        assert_eq!(membership_by_aabb(&room, &pane_122987), Some((AabbVerdict::Outside, 0)));
        let legacy = mesh
            .get_tri_mesh_with_flag(
                world,
                TriMeshFlags::ORIENTED | TriMeshFlags::MERGE_DUPLICATE_VERTICES,
            )
            .expect("legacy trimesh");
        assert!(
            legacy.contains_point(&parry3d::math::Isometry::identity(), &floor_72903.vertices()[0]),
            "前提：parry contains_point 在这块面板上仍有假阳性（盒外这个角被它判成在内），本测试正是要证明我们的判定不受它影响"
        );
        let c = panel_box.center();
        for probe in [
            Point::new(panel_box.mins.x - 1000.0, c.y, c.z),
            Point::new(panel_box.maxs.x + 1000.0, c.y, c.z),
            Point::new(c.x, panel_box.mins.y - 1000.0, c.z),
            Point::new(c.x, panel_box.maxs.y + 1000.0, c.z),
            Point::new(c.x, c.y, panel_box.mins.z - 1000.0),
            Point::new(c.x, c.y, panel_box.maxs.z + 1000.0),
        ] {
            assert!(!point_inside_panel(&room, &probe), "{probe:?}");
        }
        let (zmin, zmax) = mesh
            .vertices
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), v| {
                (lo.min(v.z), hi.max(v.z))
            });
        let mut best: Option<(f32, Vec3)> = None;
        for tri in mesh.indices.chunks(3) {
            let [a, b, c] = [mesh.vertices[tri[0] as usize], mesh.vertices[tri[1] as usize], mesh.vertices[tri[2] as usize],];
            let n = (b - a).cross(c - a);
            if n.length() > 0.0 && n.z.abs() / n.length() > 0.999 {
                let area = n.length();
                if best.is_none_or(|(kept, _)| area > kept) {
                    best = Some((area, (a + b + c) / 3.0));
                }
            }
        }
        let (_, centroid) = best.expect("棱柱总有盖面");
        let interior = world.transform_point3(Vec3::new(centroid.x, centroid.y, (zmin + zmax) / 2.0));
        assert!(point_inside_panel(&room, &interior.into()), "{interior:?}");
    }
}
