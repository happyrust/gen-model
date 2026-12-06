//! ADR-030 Phase 2：按 libgm `gm_CreateBox` / `gm_CreateCylinder` / `gm_CreateExtrusion`
//! 语义用 CSG 内核（e3d-model 的 `e3d_model::csg`，ADR-113）出 `PlantMesh`。
//! 箱与柱走 **单位几何**（与 aios-core `BOX_SHAPE` / `CYLINDER_SHAPE` 同一信封）：
//! 边长 1 的中心立方、半径 0.5 高 1 的圆柱。尺寸进实例变换，不烤进网格。
//! `libgm_discretise::profile_spans`（E3D `mth::mthArcFillet` 的口径），不得静默丢弃。
//! 实体。它必须留在 manifold 这条路上：PANE 的负实体大量是 NREV，回退 OCC 就

use crate::libgm_discretise;
use crate::manifold_csg::manifold_to_plant_mesh;
use crate::mesh_primitives;
use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
use aios_core::prim_geo::{CircularTorusSegments, DishSegments, Revolution};
// `prim_geo` 下 `facet` 与 `polyhedron` 各有一个 `Polygon`，走模块路径点名，别用 glob 重导出。
use aios_core::prim_geo::polyhedron::{Polygon, Polyhedron};
use aios_core::prim_geo::wire::CurveType;
use aios_core::shape::pdms_shape::{PlantMesh, VerifiedShape};
use anyhow::anyhow;
use e3d_model::csg::{CrossSection, FillRule, Manifold};

/// 相邻点近于这个距离就并成一个点（PDMS 单位 mm，与 `sweep_mesh::POS_EPS` 同一口径）。
const POS_EPS: f64 = 1e-4;

/// 回转轴单位向量允许的出平面分量。超过就不是「轮廓平面内的轴」，
const AXIS_IN_PLANE_EPS: f32 = 1e-4;

/// 弦高容差的唯一来源在 `libgm_discretise`（T042）：段数规则与它喂的那个容差得住在
use crate::libgm_discretise::FACET_TOL_MM;

// 单位网格的段数从哪来（T041，ADR-044 决策 2）：
// 只有一份规则。此前那组写死的 `unit_mesh_identity`（32 / 16×36）随 T041 整组删除。

/// 对齐 `Shape::box_centered(1,1,1)`。
pub fn tessellate_unit_box() -> PlantMesh {
    manifold_to_plant_mesh(&Manifold::cube(1.0, 1.0, 1.0, true))
}

/// 对齐 `Shape::cylinder_radius_height(0.5, 1.0)`：底在 z=0，顶在 z=1。
/// 段数与其余生成器同走 `segs()` 的 `u32`；manifold 那边要 `i32`，在这里转。
pub fn tessellate_unit_cylinder(circular_segments: u32) -> PlantMesh {
    let circular_segments = i32::try_from(circular_segments).unwrap_or(i32::MAX);
    manifold_to_plant_mesh(&Manifold::cylinder(1.0, 0.5, 0.5, circular_segments, false))
}

/// `gm_CreateExtrusion(profile, height)`：`verts` 每圈是一条轮廓（xy 坐标，z 是
/// FRADIUS 倒角半径）。倒角按 `libgm_discretise::profile_spans` 展开——E3D
/// PDMS 的轮廓**不保证逆时针**（`=24381/36945` 那块 PANE 的 PLOO 就是顺时针）。
pub fn tessellate_extrusion(
    verts: &[Vec<glam::Vec3>],
    height: f32,
    chord_tol: f64,
) -> anyhow::Result<PlantMesh> {
    if verts.is_empty() || verts[0].len() < 3 {
        anyhow::bail!(
            "empty extrusion (loops={} first_len={})",
            verts.len(),
            verts.first().map(|v| v.len()).unwrap_or(0)
        );
    }
    if height <= f32::EPSILON {
        anyhow::bail!("extrusion height {height} is not positive");
    }
    let mut polygons: Vec<Vec<[f64; 2]>> = Vec::with_capacity(verts.len());
    polygons.push(flatten_profile_loop(&verts[0], chord_tol)?);
    for hole in verts.iter().skip(1) {
        let Ok(ring) = flatten_profile_loop(hole, chord_tol) else {
            continue;
        };
        polygons.push(ring);
    }
    extrude_flat_polygons(polygons, height, "extrusion")
}

/// 已离散好的二维环 → 沿 +Z 挤出。绕向按外环有向面积统一翻正，空截面 / 空网格
fn extrude_flat_polygons(
    mut polygons: Vec<Vec<[f64; 2]>>,
    height: f32,
    what: &str,
) -> anyhow::Result<PlantMesh> {
    if height <= f32::EPSILON {
        anyhow::bail!("{what} height {height} is not positive");
    }
    if signed_area(&polygons[0]) < 0.0 {
        for ring in &mut polygons {
            ring.reverse();
        }
    }
    let section = CrossSection::from_polygons_with_fill_rule(&polygons, FillRule::NonZero);
    if section.is_empty() {
        anyhow::bail!("{what} cross-section is empty after fill");
    }
    let solid = Manifold::extrude(&section, height as f64);
    if solid.is_empty() || solid.num_tri() == 0 {
        anyhow::bail!("{what} manifold is empty");
    }
    Ok(manifold_to_plant_mesh(&solid))
}

/// `CurveType::Spline(thick)`：**弧形墙截面**，不是样条（WP-F T036 / ADR-030 修订二）。
/// 该变体在整个工作区没有生产构造点（2026-08-23 活库盘点 0 / 2007），其 OCC 权威
/// 弧折线化走 `libgm_discretise::span_polyline_by_tol`（libgm 的整圆角度格子），
fn tessellate_arc_wall(
    verts: &[Vec<glam::Vec3>],
    thick: f32,
    height: f32,
    chord_tol: f64,
) -> anyhow::Result<PlantMesh> {
    let Some(spine) = verts.first() else {
        anyhow::bail!("arc-wall (Spline) profile has no loop");
    };
    if spine.len() != 3 {
        anyhow::bail!(
            "arc-wall (Spline) profile needs exactly 3 SPINE points, got {}",
            spine.len()
        );
    }
    if !(thick > 0.0) {
        anyhow::bail!("arc-wall (Spline) thickness {thick} is not positive");
    }
    for p in spine {
        if p.z.abs() > POS_EPS as f32 {
            anyhow::bail!("arc-wall SPINE point leaves the profile plane: {p:?}");
        }
    }
    let (pt0, transit, pt1) = (spine[0], spine[1], spine[2]);
    let chord = glam::DVec2::new((pt1.x - pt0.x) as f64, (pt1.y - pt0.y) as f64);
    let lead = glam::DVec2::new((transit.x - pt0.x) as f64, (transit.y - pt0.y) as f64);
    // 共线（含点重合）解不出三点圆。相对量判据：|sin∠| 低于 1e-9 视为共线。
    if chord.perp_dot(lead).abs() <= 1e-9 * chord.length() * lead.length()
        || chord.length() < POS_EPS
        || lead.length() < POS_EPS
        || (transit - pt1).truncate().length() < POS_EPS as f32
    {
        anyhow::bail!(
            "arc-wall SPINE points are collinear or coincident, no circle through them: \
             {pt0:?} {transit:?} {pt1:?}"
        );
    }

    let origin = aios_core::prim_geo::wire::cal_circus_center(pt0, pt1, transit);
    let centre = glam::DVec2::new(origin.x as f64, origin.y as f64);
    let radius = (glam::DVec2::new(pt0.x as f64, pt0.y as f64) - centre).length();
    let half_thick = (thick as f64) * 0.5;
    if radius - half_thick <= POS_EPS {
        anyhow::bail!(
            "arc-wall thickness {thick} swallows the arc radius {radius:.3} (centre {centre:?})"
        );
    }

    // 三个点的方位角（同一个圆心，内外圈共享角度）。内弧沿「经过过渡点」的方向
    let angle_of = |p: glam::Vec3| {
        let d = glam::DVec2::new(p.x as f64 - centre.x, p.y as f64 - centre.y);
        d.y.atan2(d.x)
    };
    let tau = std::f64::consts::TAU;
    let ccw = |from: f64, to: f64| ((to - from) % tau + tau) % tau;
    let (a0, at, a1) = (angle_of(pt0), angle_of(transit), angle_of(pt1));
    let ccw_sweep = ccw(a0, a1);
    let transit_off = ccw(a0, at);
    let (sweep, orientation) = if transit_off <= ccw_sweep {
        (ccw_sweep, 1.0)
    } else {
        (tau - ccw_sweep, -1.0)
    };
    if sweep <= f64::from(f32::EPSILON) {
        anyhow::bail!("arc-wall sweep collapses to zero: {pt0:?} -> {transit:?} -> {pt1:?}");
    }
    let bulge = orientation * (sweep * 0.25).tan();

    // 与 `gen_occ_spline_wire` 同一套点位：p0/p1 内圈、p2/p3 外圈，直段连两头。
    let radial = |p: glam::Vec3| (glam::DVec2::new(p.x as f64, p.y as f64) - centre).normalize();
    let (v0, v1) = (radial(pt0), radial(pt1));
    let at_radius = |v: glam::DVec2, r: f64| libgm_discretise::ProfileSpan {
        point: [centre.x + v.x * r, centre.y + v.y * r],
        bulge: 0.0,
    };
    let with_bulge = |mut span: libgm_discretise::ProfileSpan, bulge: f64| {
        span.bulge = bulge;
        span
    };
    let ring = vec![
        with_bulge(at_radius(v0, radius - half_thick), bulge),
        at_radius(v1, radius - half_thick),
        with_bulge(at_radius(v1, radius + half_thick), -bulge),
        at_radius(v0, radius + half_thick),
    ];

    // 弧墙的环是解析出来的，不可能自交（`thick` 吃穿半径上面已经硬失败），所以走
    let loops = crate::sweep_mesh::loops_from_spans(vec![ring], chord_tol)?;
    crate::sweep_mesh::extrude_loops(&loops, height)
}

/// 单条轮廓环：倒角 z → 圆弧 → 逐 span 走 libgm 的角度格子，去掉重复点与收尾闭合点。
/// 倒角展开走 `libgm_discretise::profile_spans` 而不是 aios-core 的
/// 折线化走 `libgm_discretise::span_polyline_by_tol` 而不是
fn flatten_profile_loop(
    loop_pts: &Vec<glam::Vec3>,
    chord_tol: f64,
) -> anyhow::Result<Vec<[f64; 2]>> {
    let (spans, tol) = profile_spans_of(loop_pts, chord_tol)?;
    let steps = libgm_discretise::profile_steps_extruded(&spans, tol);
    assemble_ring(&spans, &steps)
}

/// 回转 / collar 口径的同一件事：`GM_Profile::polygonForFacet` → `setNSteps`
/// （3.1 libgm `0x1008ED80` / `0x1008F2E0`，见 `libgm_discretise` §7.9.2）。
/// 「自身半径与配对 span 半径取大」算，整条轮廓的实际点数超过 1000 时放大容差重算。
/// 而 PANE 的负实体大量是 NREV——段数与 E3D 差一段，`cancelFacets` 的共面抵消
fn flatten_profile_loop_revolved(
    loop_pts: &Vec<glam::Vec3>,
    chord_tol: f64,
) -> anyhow::Result<Vec<[f64; 2]>> {
    let (spans, tol) = profile_spans_of(loop_pts, chord_tol)?;
    let steps = libgm_discretise::profile_steps(&spans, tol);
    assemble_ring(&spans, &steps)
}

/// 顶点环 → 带 bulge 的 span 环，外加容差兜底。两条口径共用的前半段。
fn profile_spans_of(
    loop_pts: &Vec<glam::Vec3>,
    chord_tol: f64,
) -> anyhow::Result<(Vec<libgm_discretise::ProfileSpan>, f64)> {
    let raw: Vec<[f64; 3]> = loop_pts
        .iter()
        .map(|v| [v.x as f64, v.y as f64, v.z as f64])
        .collect();
    let spans = libgm_discretise::profile_spans(&raw);
    if spans.len() < 3 {
        anyhow::bail!("轮廓展开倒角后只剩 {} 段", spans.len());
    }
    if !libgm_discretise::chord_tol_is_usable(chord_tol) {
        anyhow::bail!("轮廓拿到的弦高容差 {chord_tol} 不可用");
    }
    Ok((spans, chord_tol))
}

fn distance2(a: &[f64; 2], b: &[f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// 相邻轮廓点并成一个点的门槛（ADR-049）。
fn merge_eps(a: &[f64; 2], b: &[f64; 2]) -> f64 {
    const F32_ULP_GUARD: f64 = 1e-6;
    let scale = a[0].abs().max(a[1].abs()).max(b[0].abs()).max(b[1].abs());
    POS_EPS.max(scale * F32_ULP_GUARD)
}

/// 逐 span 走 `getApproxPolyLineInSteps(n)` 铺点、去重、掐掉收尾重复点。
fn assemble_ring(
    spans: &[libgm_discretise::ProfileSpan],
    steps: &[i32],
) -> anyhow::Result<Vec<[f64; 2]>> {
    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(spans.len());
    for (i, span) in spans.iter().enumerate() {
        let next = spans[(i + 1) % spans.len()];
        let seg =
            libgm_discretise::span_polyline_in_steps(span.point, next.point, span.bulge, steps[i]);
        for p in seg {
            if pts
                .last()
                .is_some_and(|last: &[f64; 2]| distance2(last, &p) < merge_eps(last, &p))
            {
                continue;
            }
            pts.push(p);
        }
    }
    while pts.len() >= 2 {
        let (first, last) = (pts[0], pts[pts.len() - 1]);
        if distance2(&first, &last) < merge_eps(&first, &last) {
            pts.pop();
        } else {
            break;
        }
    }
    if pts.len() < 3 {
        anyhow::bail!("轮廓离散后只剩 {} 个点", pts.len());
    }
    Ok(pts)
}

/// Newell 面积加权法向 —— 与 libgm `GM_SuperFacet::setPlane` 同一口径。
fn newell_normal(ring: &[glam::Vec3]) -> Option<glam::Vec3> {
    let mut n = glam::Vec3::ZERO;
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
        n.x += (a.y - b.y) * (a.z + b.z);
        n.y += (a.z - b.z) * (a.x + b.x);
        n.z += (a.x - b.x) * (a.y + b.y);
    }
    (n.length_squared() > f32::EPSILON).then(|| n.normalize())
}

/// 去掉相邻重复点与收尾重复点——PDMS 的环常把首点在末尾再写一遍。
fn dedup_ring(ring: &[glam::Vec3]) -> Vec<glam::Vec3> {
    let eps = (POS_EPS as f32) * (POS_EPS as f32);
    let mut out: Vec<glam::Vec3> = Vec::with_capacity(ring.len());
    for &p in ring {
        if out
            .last()
            .is_some_and(|last| last.distance_squared(p) < eps)
        {
            continue;
        }
        out.push(p);
    }
    while out.len() >= 2 && out[0].distance_squared(out[out.len() - 1]) < eps {
        out.pop();
    }
    out
}

/// 一张平面多边形 → 三角形，追加进 `(vertices, normals, indices)`。
/// 面返回 `false` 由调用方决定容忍还是报错——与 `Polyhedron::gen_occ_shape`
/// 逐面 `continue` 的容错口径一致。
fn append_planar_face(
    polygon: &Polygon,
    vertices: &mut Vec<glam::Vec3>,
    normals: &mut Vec<glam::Vec3>,
    indices: &mut Vec<u32>,
) -> bool {
    let Some(outer) = polygon.loops.first().map(|r| dedup_ring(r)) else {
        return false;
    };
    let Some(normal) = newell_normal(&outer) else {
        return false;
    };
    // 面内二维基：拿一根与法向最不平行的坐标轴叉出来，避免退化。
    let helper = if normal.x.abs() < 0.9 {
        glam::Vec3::X
    } else {
        glam::Vec3::Y
    };
    let u = helper.cross(normal).normalize();
    let v = normal.cross(u);
    let origin = outer[0];

    let mut flat: Vec<f64> = Vec::new();
    let mut hole_starts: Vec<usize> = Vec::new();
    let mut pts: Vec<glam::Vec3> = Vec::new();
    for (i, ring) in polygon.loops.iter().enumerate() {
        let ring = if i == 0 {
            outer.clone()
        } else {
            dedup_ring(ring)
        };
        if ring.len() < 3 {
            if i == 0 {
                return false;
            }
            continue;
        }
        if i > 0 {
            hole_starts.push(flat.len() / 2);
        }
        for p in ring {
            let d = p - origin;
            flat.push(d.dot(u) as f64);
            flat.push(d.dot(v) as f64);
            pts.push(p);
        }
    }

    let Ok(tris) = earcutr::earcut(&flat, &hole_starts, 2) else {
        return false;
    };
    if tris.len() < 3 {
        return false;
    }

    let base = vertices.len() as u32;
    for t in tris.chunks_exact(3) {
        let (a, b, c) = (pts[t[0]], pts[t[1]], pts[t[2]]);
        // earcut 的出边绕向跟着输入环走，逐个对齐到 Newell 法向才靠得住。
        let wound = if (b - a).cross(c - a).dot(normal) >= 0.0 {
            [t[0], t[1], t[2]]
        } else {
            [t[0], t[2], t[1]]
        };
        indices.extend(wound.iter().map(|&i| base + i as u32));
    }
    vertices.extend_from_slice(&pts);
    normals.extend(std::iter::repeat_n(normal, pts.len()));
    true
}

/// `PrimPolyhedron`：PDMS 直接给面片数据（每个 `Polygon` 一张平面多边形，
pub fn tessellate_polyhedron(poly: &Polyhedron) -> anyhow::Result<Option<PlantMesh>> {
    if let Some(mesh) = poly
        .mesh
        .as_ref()
        .filter(|m| m.indices.len() >= 3 && !m.vertices.is_empty())
    {
        return covered(mesh.clone(), "PrimPolyhedron(已带网格)");
    }
    if poly.polygons.is_empty() {
        anyhow::bail!("polyhedron has no polygons");
    }

    let mut vertices: Vec<glam::Vec3> = Vec::new();
    let mut normals: Vec<glam::Vec3> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for polygon in &poly.polygons {
        append_planar_face(polygon, &mut vertices, &mut normals, &mut indices);
    }
    if indices.len() < 3 {
        anyhow::bail!(
            "polyhedron 的 {} 张面一张都没剖出三角形",
            poly.polygons.len()
        );
    }
    crate::sweep_mesh::orient_outward(&vertices, &mut indices, &mut normals);

    let aabb = mesh_primitives::compute_aabb(&vertices);
    covered(
        PlantMesh {
            indices,
            vertices,
            normals,
            wire_vertices: vec![],
            aabb,
        },
        "PrimPolyhedron",
    )
}

/// 闭合环的有向面积（鞋带公式），正值 = 逆时针。
fn signed_area(ring: &[[f64; 2]]) -> f64 {
    let mut sum = 0.0;
    for i in 0..ring.len() {
        let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
        sum += a[0] * b[1] - b[0] * a[1];
    }
    sum * 0.5
}

/// `gm_CreateRevolution(profile, axis, angle)`：`verts` 与挤出同一约定（xy 为坐标，
/// z 是 FRADIUS 倒角半径），绕 `rot_pt` / `rot_dir` 定义的轴回转 `angle` 度。
/// 语义对齐 OCC 权威实现 `Revolution::gen_occ_shape`：轮廓离散走
/// `rot_dir`。轴必须落在轮廓平面内——这不是本实现的局限，是 libgm 的输入契约：
/// `GM_Revolution` 构造（libgm 3.1 `0x10033830`）的轴参数是 `D2_Point` + 平面内
/// 的唯一构造点也走 `Default`（`rot_dir` 恒为 `Vec3::X`）。带出平面分量的轴因此
pub fn tessellate_revolution(rev: &Revolution) -> anyhow::Result<Option<PlantMesh>> {
    if rev.verts.is_empty() || rev.verts[0].len() < 3 {
        anyhow::bail!(
            "empty revolution (loops={} first_len={})",
            rev.verts.len(),
            rev.verts.first().map(|v| v.len()).unwrap_or(0)
        );
    }
    let axis_len = rev.rot_dir.length();
    if axis_len <= f32::EPSILON {
        anyhow::bail!("revolution axis is zero-length");
    }
    if (rev.rot_dir.z / axis_len).abs() > AXIS_IN_PLANE_EPS || rev.rot_pt.z.abs() > POS_EPS as f32 {
        anyhow::bail!(
            "revolution axis leaves the profile plane (rot_dir={:?}, rot_pt={:?}); \
             libgm 的回转轴是轮廓平面内的 D2 轴（GM_Revolution 0x10033830），\
             出平面轴不是可表达的输入",
            rev.rot_dir,
            rev.rot_pt
        );
    }

    let axis = glam::DVec2::new(rev.rot_dir.x as f64, rev.rot_dir.y as f64).normalize();
    let origin = glam::DVec2::new(rev.rot_pt.x as f64, rev.rot_pt.y as f64);

    // manifold 的 revolve 只取 x ≥ 0 的半平面。PDMS 轮廓整条都在轴的一侧，先用原始
    let mut radial = glam::DVec2::new(-axis.y, axis.x);
    let mut out_of_plane = 1.0_f64;
    let farthest = rev
        .verts
        .iter()
        .flatten()
        .map(|v| (glam::DVec2::new(v.x as f64, v.y as f64) - origin).dot(radial))
        .fold(0.0_f64, |far, r| if r.abs() > far.abs() { r } else { far });
    if farthest < 0.0 {
        radial = -radial;
        out_of_plane = -1.0;
    }

    let chord_tol = FACET_TOL_MM;
    let mut polygons: Vec<Vec<[f64; 2]>> = Vec::with_capacity(rev.verts.len());
    let mut max_radius = 0.0_f64;
    for (i, ring) in rev.verts.iter().enumerate() {
        // 首环是外轮廓，建不出即失败；后续环是孔，建不出的跳过（与 `gen_occ_wires`
        let flat = match flatten_profile_loop_revolved(ring, chord_tol) {
            Ok(flat) => flat,
            Err(err) if i == 0 => return Err(err),
            Err(_) => continue,
        };
        let mut section = Vec::with_capacity(flat.len());
        for p in flat {
            let d = glam::DVec2::new(p[0], p[1]) - origin;
            let mut radius = d.dot(radial);
            // `movePointsOntoYAxis`（libgm 3.1 `0x100978A0`）：贴轴顶点的半径
            // 精确置 0，否则回转后轴心留一圈纳米级针状面（WP-F T035）。
            if radius.abs() < libgm_discretise::NORM_TOL {
                radius = 0.0;
            }
            max_radius = max_radius.max(radius);
            section.push([radius, d.dot(axis)]);
        }
        polygons.push(section);
    }
    if max_radius <= POS_EPS {
        anyhow::bail!("revolution profile collapses onto its axis");
    }

    // 换算到「(半径, 轴向)」这一步的行列式是 −1，会把轮廓绕向翻过来；PDMS 那边的
    if signed_area(&polygons[0]) < 0.0 {
        for ring in &mut polygons {
            ring.reverse();
        }
    }

    // Core3D 把 ANGL 原样当「终止角」交给 GM_Revolution，起始角恒 0（`CSG_BasicREV::
    let (degrees, _) = libgm_discretise::part_rev_sweep_deg(rev.angle as f64);

    let section = CrossSection::from_polygons_with_fill_rule(&polygons, FillRule::NonZero);
    if section.is_empty() {
        anyhow::bail!("revolution cross-section is empty after fill");
    }
    // 段数走 libgm 的权威规则（§7.9）：整圈按弦高算并取到 4 的倍数，部分回转按比例缩。
    let segments =
        libgm_discretise::part_rev_segments(max_radius, chord_tol, 0.0, degrees).segments;
    let solid = Manifold::revolve(&section, segments, degrees);
    if solid.is_empty() || solid.num_tri() == 0 {
        anyhow::bail!("revolution manifold is empty");
    }

    // manifold 交回来的是「轴在 +Z、半径铺在 XY」。摆回本地系（4x3 仿射，列主序
    let placed = solid.transform(&[
        radial.x,
        radial.y,
        0.0,
        0.0,
        0.0,
        out_of_plane,
        axis.x,
        axis.y,
        0.0,
        origin.x,
        origin.y,
        0.0,
    ]);
    covered(manifold_to_plant_mesh(&placed), "PrimRevolution")
}

/// `check_valid()` 放行但仍然出空网格的参数，必须在这里断掉。
fn covered(mesh: PlantMesh, what: &str) -> anyhow::Result<Option<PlantMesh>> {
    if mesh.indices.len() < 3 || mesh.vertices.is_empty() {
        return Err(anyhow!(
            "{what} tessellated to an empty mesh (vertices={} indices={})",
            mesh.vertices.len(),
            mesh.indices.len()
        ));
    }
    Ok(Some(mesh))
}

/// `libgm_discretise` 的段数（libgm 的 `int`）交给 `mesh_primitives` 的 `u32`。
/// 权威规则那边已经保证结果落在 `[1, MAX_SEGMENTS]`，这里只做类型转换；
fn segs(n: i32) -> u32 {
    n.max(1) as u32
}

/// 16 个 `PdmsGeoParam` 变体全部在此裁决：14 个形状变体建出网格或 `bail!`；
/// `None` 只剩一个含义——`Unknown` / `CompoundShape` 这样的**非形状**，调用方
/// 直接标 `bad`。「回退 OCC」语义已随 WP-F 收口（ADR-030 修订二）。
pub fn tessellate_libgm_param(param: &PdmsGeoParam) -> anyhow::Result<Option<PlantMesh>> {
    match param {
        PdmsGeoParam::PrimBox(b) => {
            if !b.check_valid() {
                return Err(anyhow!("PrimBox size is degenerate"));
            }
            covered(tessellate_unit_box(), "PrimBox")
        }
        PdmsGeoParam::PrimLCylinder(c) => {
            if !c.check_valid() {
                return Err(anyhow!("PrimLCylinder is degenerate"));
            }
            // 单位行读携带的段数；原件按 `libgm_discretise::cylinder_segments` 现算。
            let cylinder_segments = c.segment_count();
            covered(
                tessellate_unit_cylinder(segs(cylinder_segments)),
                "PrimLCylinder",
            )
        }
        PdmsGeoParam::PrimSCylinder(c) => {
            // aios-core f9f1bf0f 已成为 T054 的折叠权威。先保留折叠后的实际值，
            let (btm_deg, top_deg) = c.folded_shear_angles();
            if btm_deg
                .iter()
                .chain(top_deg.iter())
                .any(|a| !(a.abs() < 90.0))
            {
                return Err(anyhow!(
                    "PrimSCylinder(SSCL) 剪切角折叠后仍出界: btm {btm_deg:?} top {top_deg:?}（Core3D 只折一次：>90°−180 / <−90°+180，折完须严格落在 (−90°, 90°)）"
                ));
            }
            if !c.check_valid() {
                return Err(anyhow!("PrimSCylinder size is degenerate"));
            }
            // 切角柱带真实尺寸落库，段数按自己的半径算（`GM_SlopeEndCyl` 与 `GM_Cylinder`
            // 同一条规则）；非切角柱的单位行按 `PrimLCylinder` 落库（vendor
            // `SCylinder::gen_unit_shape` 返回 LCylinder 的单位行），这里读到的
            // `PrimSCylinder` 非切角只剩旧行与直接喂真实尺寸的调用，同一个访问器现算。
            let cylinder_segments = c.segment_count();
            if c.is_sscl() {
                let r = c.pdia / 2.0;
                let h = c.phei.abs();
                let btm = [btm_deg[0].to_radians(), btm_deg[1].to_radians()];
                let top = [top_deg[0].to_radians(), top_deg[1].to_radians()];
                return covered(
                    mesh_primitives::gen_slope_ended_cylinder(
                        r,
                        h,
                        btm,
                        top,
                        segs(cylinder_segments),
                    ),
                    "PrimSCylinder(SSCL)",
                );
            }
            covered(
                tessellate_unit_cylinder(segs(cylinder_segments)),
                "PrimSCylinder",
            )
        }
        PdmsGeoParam::PrimExtrusion(e) => {
            if let CurveType::Spline(thick) = e.cur_type {
                return Ok(Some(tessellate_arc_wall(
                    &e.verts,
                    thick,
                    e.height,
                    FACET_TOL_MM,
                )?));
            }
            Ok(Some(tessellate_extrusion(
                &e.verts,
                e.height,
                FACET_TOL_MM,
            )?))
        }
        PdmsGeoParam::PrimRevolution(r) => tessellate_revolution(r),
        PdmsGeoParam::PrimPolyhedron(p) => {
            if !p.check_valid() {
                return Err(anyhow!("PrimPolyhedron has no polygons"));
            }
            tessellate_polyhedron(p)
        }
        PdmsGeoParam::PrimSphere(s) => {
            if !s.check_valid() {
                return Err(anyhow!("PrimSphere is degenerate"));
            }
            // 键里只有 `n` 一个数（B5）；经向带数恒为 `n/2`，由规则模块给，不在这里除。
            let sphere_segments = s.segment_count();
            covered(
                mesh_primitives::unit_sphere(
                    segs(libgm_discretise::sphere_stacks(sphere_segments)),
                    segs(sphere_segments),
                ),
                "PrimSphere",
            )
        }
        PdmsGeoParam::PrimLSnout(s) => {
            if !s.check_valid() {
                return Err(anyhow!("PrimLSnout is degenerate"));
            }
            let height = (s.ptdi - s.pbdi).abs();
            let r_top = s.ptdm / 2.0;
            let r_bottom = s.pbdm / 2.0;
            // 同心单位行读携带值；偏心 Snout 带真实尺寸，按两端半径的大者现算
            // （`libgm_discretise::snout_segments`）。
            let snout_segments = s.segment_count();
            covered(
                mesh_primitives::gen_snout(
                    r_bottom,
                    r_top,
                    height,
                    s.poff,
                    0.0,
                    segs(snout_segments),
                ),
                "PrimLSnout",
            )
        }
        PdmsGeoParam::PrimDish(d) => {
            if !d.check_valid() {
                return Err(anyhow!("PrimDish is degenerate"));
            }
            // 段数元组：单位行携带（分支由枚举自带），原件按规则现算。母线形状参数
            // （`hub_radius` / `knuckle_radius` / `transition_angle`）是尺度无关比值，
            let segments = d
                .segment_counts()
                .ok_or_else(|| anyhow!("PrimDish 尺寸退化，算不出离散参数"))?;
            match segments {
                DishSegments::Elliptical {
                    around,
                    hub,
                    knuckle,
                } => {
                    // 「椭圆碟」是托里球形封头（球冠 + 相切的环面拐角）；`prad` 只是
                    let facets = libgm_discretise::elliptical_dish_facets(
                        (d.pdia / 2.0) as f64,
                        d.pheig as f64,
                        FACET_TOL_MM,
                    )
                    .ok_or_else(|| {
                        anyhow!("PrimDish(elliptical) 尺寸退化，算不出母线与离散参数")
                    })?;
                    let arc = mesh_primitives::TorisphericalArc {
                        base_radius: d.pdia / 2.0,
                        height: d.pheig,
                        hub_radius: facets.hub_radius as f32,
                        knuckle_radius: facets.knuckle_radius as f32,
                        transition_angle: facets.transition_angle as f32,
                    };
                    covered(
                        mesh_primitives::gen_elliptical_dish(
                            arc,
                            segs(around),
                            segs(hub),
                            segs(knuckle),
                        ),
                        "PrimDish(elliptical)",
                    )
                }
                DishSegments::Spherical { around, meridional } => covered(
                    mesh_primitives::gen_spherical_dish(
                        d.pdia,
                        d.pheig,
                        segs(around),
                        segs(meridional),
                    ),
                    "PrimDish(spherical)",
                ),
            }
        }
        PdmsGeoParam::PrimCTorus(t) => {
            if !t.check_valid() {
                return Err(anyhow!("PrimCTorus is degenerate"));
            }
            // 二元组（环向 / 管截面）：单位行携带，原件按 `libgm_discretise::torus_ring_segments`
            // 与 `circular_torus_tube_segments` 现算。
            let CircularTorusSegments {
                ring: ring_segments,
                tube: tube_segments,
            } = t.segment_counts();
            // ANGL 的扫角口径与 REVO 同一条（`CSG_BasicCTO::getPrimGeom` `0x10726BE0`
            // 起始角恒 0）：负角是逆时针补弧、近零是整圈。段数侧 `torus_ring_segments`
            let (sweep_deg, _) = libgm_discretise::part_rev_sweep_deg(t.angle as f64);
            covered(
                mesh_primitives::gen_circular_torus(
                    t.rins,
                    t.rout,
                    sweep_deg as f32,
                    segs(ring_segments),
                    segs(tube_segments),
                ),
                "PrimCTorus",
            )
        }
        PdmsGeoParam::PrimRTorus(t) => {
            if !t.check_valid() {
                return Err(anyhow!("PrimRTorus is degenerate"));
            }
            // 只有环向一元（B4）：单位行携带，原件按 `libgm_discretise::torus_ring_segments` 现算。
            let ring_segments = t.ring_segment_count();
            covered(
                mesh_primitives::gen_rectangular_torus(
                    t.rins,
                    t.rout,
                    t.height,
                    t.angle,
                    segs(ring_segments),
                ),
                "PrimRTorus",
            )
        }
        PdmsGeoParam::PrimPyramid(p) => {
            if !p.check_valid() {
                return Err(anyhow!("PrimPyramid is degenerate"));
            }
            let height = (p.ptdi - p.pbdi).abs();
            covered(
                mesh_primitives::gen_pyramid(
                    p.pbbt, p.pcbt, p.pbtp, p.pctp, height, p.pbof, p.pcof,
                ),
                "PrimPyramid",
            )
        }
        PdmsGeoParam::PrimLPyramid(p) => {
            if !p.check_valid() {
                return Err(anyhow!("PrimLPyramid is degenerate"));
            }
            let height = (p.ptdi - p.pbdi).abs();
            covered(
                mesh_primitives::gen_pyramid(
                    p.pbbt, p.pcbt, p.pbtp, p.pctp, height, p.pbof, p.pcof,
                ),
                "PrimLPyramid",
            )
        }
        PdmsGeoParam::PrimLoft(s) => {
            if !s.check_valid() {
                return Err(anyhow!("PrimLoft extrude direction is degenerate"));
            }
            // 三支分派由 `do_solid_segments()`（Core3D `DB_Gensec` 的权威判定）决定，
            // 与 `SweepSolid::gen_occ_shape` 同一份输入、同一个局部坐标系。
            covered(
                crate::sweep_mesh::sweep_solid_mesh(s)?,
                "PrimLoft",
            )
        }
        // 14 个 Prim 变体现在全在上面，这两个不是形状：`Unknown` 是没解析出参数，
        // 这是全文件唯一一处 `None`，语义是「非形状」——调用方直接标 `bad`，
        // 不经任何第二台引擎（WP-F T037）。回转与弧形墙的失败一律走 `bail!`。
        PdmsGeoParam::Unknown | PdmsGeoParam::CompoundShape => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::prim_geo::SBox;
    use glam::Vec3;

    fn assert_solid_mesh(mesh: &PlantMesh) {
        assert!(mesh.indices.len() >= 3, "mesh must have triangles");
        assert!(mesh.vertices.len() >= 3, "mesh must have vertices");
    }

    #[test]
    fn unit_box_is_non_empty() {
        assert_solid_mesh(&tessellate_unit_box());
    }

    #[test]
    fn unit_cylinder_is_non_empty() {
        assert_solid_mesh(&tessellate_unit_cylinder(24));
    }

    #[test]
    fn square_extrusion_is_non_empty() {
        let verts = vec![vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(10.0, 10.0, 0.0),
            Vec3::new(0.0, 10.0, 0.0),
        ]];
        let mesh = tessellate_extrusion(&verts, 5.0, 1.0).expect("square extrusion");
        assert_solid_mesh(&mesh);
        crate::mesh_assert::assert_volume(&mesh, 10.0 * 10.0 * 5.0, 1e-4, "square");
    }

    #[test]
    fn db8000_chevron_extrusion_has_renderable_flat_normals() {
        let verts = vec![vec![
            Vec3::new(-100.0, -200.0, 0.0),
            Vec3::new(-3.59, -200.0, 0.0),
            Vec3::new(-62.0, -25.0, 0.0),
            Vec3::new(-3.59, 150.0, 0.0),
            Vec3::new(-100.0, 150.0, 0.0),
        ]];
        let mesh = tessellate_extrusion(&verts, 100.0, 0.35).expect("db8000 chevron extrusion");

        crate::mesh_assert::assert_solid_mesh(&mesh, "db8000 chevron");
        for face in mesh.indices.chunks_exact(3) {
            let normal = mesh.normals[face[0] as usize];
            assert!(
                face.iter()
                    .all(|&index| mesh.normals[index as usize].abs_diff_eq(normal, 1e-6))
            );
        }
    }

    fn diagnose_weld(mesh: &PlantMesh) -> String {
        use std::collections::{BTreeMap, HashMap};
        let canonical = |value: f32| {
            let value = value as f64;
            if value == 0.0 { 0.0 } else { value }
        };
        let mut welded = HashMap::<[u64; 3], u32>::new();
        let mut ids = Vec::with_capacity(mesh.vertices.len());
        let mut positions: Vec<glam::DVec3> = Vec::new();
        for v in &mesh.vertices {
            let p = glam::DVec3::new(canonical(v.x), canonical(v.y), canonical(v.z));
            let key = [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()];
            let next = welded.len() as u32;
            let id = *welded.entry(key).or_insert_with(|| {
                positions.push(p);
                next
            });
            ids.push(id);
        }
        let mut degenerate = 0usize;
        let mut triangles = 0usize;
        let mut undirected = HashMap::<(u32, u32), usize>::new();
        let mut directed = HashMap::<(u32, u32), usize>::new();
        for face in mesh.indices.chunks_exact(3) {
            let [a, b, c] = [ids[face[0] as usize], ids[face[1] as usize], ids[face[2] as usize],];
            triangles += 1;
            if a == b || b == c || c == a {
                degenerate += 1;
                continue;
            }
            for (from, to) in [(a, b), (b, c), (c, a)] {
                *directed.entry((from, to)).or_default() += 1;
                *undirected.entry((from.min(to), from.max(to))).or_default() += 1;
            }
        }
        let mut share = BTreeMap::<usize, usize>::new();
        for count in undirected.values() {
            *share.entry(*count).or_default() += 1;
        }
        let reversed_missing = directed
            .keys()
            .filter(|(from, to)| !directed.contains_key(&(*to, *from)))
            .count();
        let same_direction_twice = directed.values().filter(|count| **count > 1).count();
        let shortest = undirected
            .keys()
            .map(|(from, to)| positions[*from as usize].distance(positions[*to as usize]))
            .fold(f64::INFINITY, f64::min);
        format!(
            "焊接后 {} 顶点 / {} 三角（退化 {}）；无向边共享度 {share:?}；\
             有向边缺反向 {reversed_missing}、同向重复 {same_direction_twice}；最短边 {shortest:.6}mm",
            welded.len(),
            triangles,
            degenerate,
        )
    }

    /// `manifold-csg ingest failed: manifold3d status: NotManifold`，FLOOR 少挖了刀、
    /// RVM 因此不过。三件参数是从活库 `inst_geo` 原样取下来的
    #[test]
    fn field_floor_negatives_can_be_read_back_by_the_boolean() {
        #[derive(serde::Deserialize)]
        struct FieldGeom {
            geom: String,
            target: String,
            param: PdmsGeoParam,
        }
        let cases: Vec<FieldGeom> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/floor_wf03_bool_neg_not_manifold.json"
        ))
        .expect("fixture parses");
        for (what, mesh) in [
            ("unit box", tessellate_unit_box()),
            ("unit cylinder", tessellate_unit_cylinder(32)),
            (
                "square extrusion",
                tessellate_extrusion(
                    &[vec![
                        Vec3::new(0.0, 0.0, 0.0),
                        Vec3::new(10.0, 0.0, 0.0),
                        Vec3::new(10.0, 10.0, 0.0),
                        Vec3::new(0.0, 10.0, 0.0),
                    ]],
                    5.0,
                    FACET_TOL_MM,
                )
                .expect("control square extrusion"),
            ),
        ] {
            crate::manifold_csg::plant_mesh_to_manifold(&mesh, glam::DMat4::IDENTITY)
                .unwrap_or_else(|error| panic!("对照组 {what} 应当能读回，往返本身坏了: {error}"));
        }

        let mut failures = Vec::new();
        for case in &cases {
            let mesh = match tessellate_libgm_param(&case.param) {
                Ok(Some(mesh)) => mesh,
                Ok(None) => {
                    failures.push(format!("{} ({}): 三角化判为非形状", case.geom, case.target));
                    continue;
                }
                Err(error) => {
                    failures.push(format!(
                        "{} ({}): 三角化失败: {error}",
                        case.geom, case.target
                    ));
                    continue;
                }
            };
            if let Err(error) = crate::manifold_csg::plant_mesh_to_manifold(
                &mesh,
                glam::DMat4::IDENTITY,
            ) {
                failures.push(format!(
                    "{} ({}): 三角化出 {} 顶点 / {} 索引，布尔读回失败: {error}\n    {}",
                    case.geom,
                    case.target,
                    mesh.vertices.len(),
                    mesh.indices.len(),
                    diagnose_weld(&mesh),
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "负体必须能被布尔读回:\n{}",
            failures.join("\n")
        );
    }

    /// 90° CTORUS 负体）。回退成 `theta = TAU * j as f32 / tube_segments as f32`
    /// θ=0 与 θ=TAU 焊不到一起——管壁成了带缝的开片，端盖（`% tube_segments`）却缝在
    #[test]
    fn a_revolved_seam_closes_bit_exactly_so_the_boolean_can_read_it_back() {
        #[derive(serde::Deserialize)]
        struct FieldGeom {
            geom: String,
            target: String,
            param: PdmsGeoParam,
        }
        let cases: Vec<FieldGeom> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/floor_wf03_bool_neg_not_manifold.json"
        ))
        .expect("fixture parses");
        let torus = cases
            .iter()
            .find(|case| matches!(case.param, PdmsGeoParam::PrimCTorus(_)))
            .expect("夹具里必须还有那件 CTORUS 负体");
        let mesh = tessellate_libgm_param(&torus.param)
            .expect("CTORUS 三角化不该失败").expect("CTORUS 是形状");
        if let Err(error) =
            crate::manifold_csg::plant_mesh_to_manifold(&mesh, glam::DMat4::IDENTITY)
        {
            panic!(
                "{} ({}) 的 CTORUS 接缝没焊上: {error}\n    {}",
                torus.geom,
                torus.target,
                diagnose_weld(&mesh)
            );
        }
        for (what, mesh) in [
            ("sphere", mesh_primitives::gen_sphere(250.0, 12, 16)),
            ("spherical dish", mesh_primitives::gen_spherical_dish(500.0, 120.0, 16, 6)),
        ] {
            let welded = diagnose_weld(&mesh);
            assert!(
                !welded.contains("1: "),
                "{what} 的环向接缝留了边界边（ADR-049 同一类病）: {welded}"
            );
        }
    }

    /// `=24381/36931`（`1RX-RM12-R976-VOLU` 的 PANE）真实参数回归。
    /// `AIOS_RM12_MESH` 还可指向落盘 `.mesh`，让同一断言成为部署前后的红/绿灯。
    #[test]
    fn rm12_arc_pane_matches_libgm_density_and_smooth_surface() {
        use std::collections::HashMap;
        use std::path::Path;
        let verts = vec![vec![
            Vec3::new(-0.01, 249.99, 0.0),
            Vec3::new(0.0, 18160.9004, 31601.2305),
            Vec3::new(31382.7793, 36447.3398, 31601.2305),
            Vec3::new(47182.6406, 27492.8594, 0.0),
            Vec3::new(45532.6992, 24634.9492, 0.0),
            Vec3::new(31454.9805, 32595.6797, 28302.4199),
            Vec3::new(3443.6101, 16422.1094, 28302.4199),
            Vec3::new(3299.99, 250.07, 0.0),
        ]];
        let generated;
        let mesh = if let Ok(path) = std::env::var("AIOS_RM12_MESH") {
            generated = PlantMesh::des_mesh_file(&Path::new(&path))
                .unwrap_or_else(|error| panic!("读取 RM12 落盘网格 {path} 失败: {error}"));
            &generated
        } else {
            generated =
                tessellate_extrusion(&verts, 100.0, FACET_TOL_MM).expect("RM12 PANE 轮廓必须生成");
            &generated
        };
        assert_solid_mesh(mesh);
        assert_eq!(mesh.normals.len(), mesh.vertices.len());

        let key = |p: Vec3| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()];
        let mut side_normals = HashMap::<[u32; 3], Vec<Vec3>>::new();
        let mut cap_normals = HashMap::<[u32; 3], usize>::new();
        for (&p, &n) in mesh.vertices.iter().zip(&mesh.normals) {
            assert!(
                p.is_finite() && n.is_finite(),
                "网格含 NaN/Inf: p={p:?} n={n:?}"
            );
            if n.z.abs() < 0.5 {
                side_normals.entry(key(p)).or_default().push(n);
            } else if n.z.abs() > 0.9 {
                *cap_normals.entry(key(p)).or_default() += 1;
            }
        }
        let multi_side = side_normals
            .values()
            .filter(|normals| normals.len() >= 2)
            .count();
        let smooth_side = side_normals
            .values()
            .filter(|normals| {
                normals.len() >= 2
                    && normals[1..]
                        .iter()
                        .all(|normal| normal.abs_diff_eq(normals[0], 1e-4))
            })
            .count();
        let sharp_cap_side = side_normals
            .keys()
            .filter(|position| cap_normals.contains_key(*position))
            .count();
        println!(
            "RM12_MESH|verts={}|triangles={}|multi_side={multi_side}|smooth_side={smooth_side}|sharp_cap_side={sharp_cap_side}",
            mesh.vertices.len(),
            mesh.indices.len() / 3
        );
        assert!(multi_side >= 150, "弧面离散过粗：只有 {multi_side} 个相邻侧壁位置；旧固定分段网格会落在这里");
        assert!(
            smooth_side * 100 >= multi_side * 90,
            "弧面仍是逐片法线：{smooth_side}/{multi_side} 个相邻侧壁位置连续"
        );
        assert!(sharp_cap_side >= 150, "光顺不得抹掉端盖/侧壁硬边：只找到 {sharp_cap_side} 个共享边位置");
    }

    #[test]
    fn empty_extrusion_is_hard_fail() {
        let err = tessellate_extrusion(&[], 10.0, 1.0).unwrap_err();
        assert!(err.to_string().contains("empty extrusion"), "{err}");
    }

    /// 100×100 方截面四角倒 r=20：面积 = 10000 − (4−π)·400。
    #[test]
    fn filleted_extrusion_matches_analytic_volume() {
        let r = 20.0f32;
        let verts = vec![vec![
            Vec3::new(0.0, 0.0, r),
            Vec3::new(100.0, 0.0, r),
            Vec3::new(100.0, 100.0, r),
            Vec3::new(0.0, 100.0, r),
        ]];
        let mesh = tessellate_extrusion(&verts, 10.0, 0.05).expect("filleted extrusion");
        assert_solid_mesh(&mesh);
        let exact = (100.0 * 100.0 - (4.0 - std::f32::consts::PI) * r * r) * 10.0;
        crate::mesh_assert::assert_volume(&mesh, exact, 0.01, "filleted extrusion");
    }

    #[test]
    fn extrusion_hole_loop_still_subtracts() {
        let outer = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(100.0, 0.0, 0.0),
            Vec3::new(100.0, 100.0, 0.0),
            Vec3::new(0.0, 100.0, 0.0),
        ];
        let hole = vec![
            Vec3::new(30.0, 30.0, 0.0),
            Vec3::new(30.0, 70.0, 0.0),
            Vec3::new(70.0, 70.0, 0.0),
            Vec3::new(70.0, 30.0, 0.0),
        ];
        let mesh = tessellate_extrusion(&[outer, hole], 10.0, 1.0).expect("holed extrusion");
        assert_solid_mesh(&mesh);
        let exact = (100.0 * 100.0 - 40.0 * 40.0) * 10.0;
        crate::mesh_assert::assert_volume(&mesh, exact, 1e-4, "holed extrusion");
    }

    /// =24381/36945（1RX-RM13 穹顶）那颗 NREV 的形状：四分之一圆弧绕轴整圈回转，
    #[test]
    fn dome_negative_revolution_is_cylinder_minus_hemisphere() {
        let (r, x0) = (100.0f32, 50.0f32);
        let param = PdmsGeoParam::PrimRevolution(aios_core::prim_geo::Revolution {
            verts: vec![vec![
                Vec3::new(x0 + r, r, 0.0),
                Vec3::new(x0, r, 0.0),
                Vec3::new(x0 + r, r, r), // z = FRADIUS，倒角吃光两条腿 → 整段圆弧
                Vec3::new(x0 + r, 0.0, 0.0),
            ]],
            angle: 360.0,
            rot_dir: Vec3::X,
            rot_pt: Vec3::ZERO,
        });

        let mesh = tessellate_libgm_param(&param)
            .expect("回转轮廓合法").expect("PrimRevolution 必须走 manifold，不得回退 OCC");
        assert_solid_mesh(&mesh);
        let exact = std::f32::consts::PI * r * r * r / 3.0;
        crate::mesh_assert::assert_volume(&mesh, exact, 0.02, "dome negative");
        crate::mesh_assert::assert_bounds_tol(
            &mesh,
            Vec3::new(x0, -r, -r),
            Vec3::new(x0 + r, r, r),
            r * 0.02,
            "dome negative",
        );
    }

    #[test]
    fn revolution_on_the_negative_side_of_the_axis_stays_outward() {
        let mirrored = PdmsGeoParam::PrimRevolution(aios_core::prim_geo::Revolution {
            verts: vec![vec![
                Vec3::new(0.0, -10.0, 0.0),
                Vec3::new(20.0, -10.0, 0.0),
                Vec3::new(20.0, -30.0, 0.0),
                Vec3::new(0.0, -30.0, 0.0),
            ]],
            angle: 360.0,
            rot_dir: Vec3::X,
            rot_pt: Vec3::ZERO,
        });
        let mesh = tessellate_libgm_param(&mirrored)
            .expect("轴负侧的轮廓一样要能建").expect("不得回退 OCC");
        assert_solid_mesh(&mesh);
        let exact = std::f32::consts::PI * (30.0 * 30.0 - 10.0 * 10.0) * 20.0;
        crate::mesh_assert::assert_volume(&mesh, exact, 0.02, "mirrored revolution");
    }

    /// `0x10033830`），E3D 在 API 层就表达不出出平面轴。把这里改回 `Ok(None)` 本测试红。
    #[test]
    fn an_out_of_plane_revolution_axis_is_a_hard_error() {
        let param = PdmsGeoParam::PrimRevolution(aios_core::prim_geo::Revolution {
            verts: vec![vec![Vec3::new(10.0, 10.0, 0.0), Vec3::new(20.0, 10.0, 0.0), Vec3::new(20.0, 20.0, 0.0),]],
            angle: 360.0,
            rot_dir: Vec3::new(0.0, 0.0, 1.0),
            rot_pt: Vec3::ZERO,
        });
        let err = tessellate_libgm_param(&param).expect_err("出平面回转轴必须硬失败");
        let message = err.to_string();
        assert!(
            message.contains("rot_dir") && message.contains("profile plane"),
            "错误必须带出实际轴向，供现场定位坏数据: {message}"
        );
    }

    /// WP-F 收口后 `None` 只剩「非形状」一个含义：全文件的生产半区恰好一处
    /// `Ok(None)`，且落在 `Unknown` / `CompoundShape` 那一臂。回转或弧形墙
    #[test]
    fn none_is_only_the_not_a_shape_verdict() {
        let source = include_str!("manifold_tessellate.rs");
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        let occurrences = production.matches(concat!("Ok(", "None)")).count();
        assert_eq!(occurrences, 1, "生产半区只允许 Unknown/CompoundShape 一处非形状判定");
        let unknown_arm = production
            .split_once("PdmsGeoParam::Unknown | PdmsGeoParam::CompoundShape =>")
            .expect("非形状臂必须存在").1;
        assert!(
            unknown_arm
                .trim_start()
                .starts_with(concat!("Ok(", "None)")),
            "唯一的一处必须就是非形状臂"
        );
    }

    /// 修订二），它们不得成为 `tessellate_libgm_param` 的成功分支。
    #[test]
    fn the_curve_primitives_are_not_shape_arms() {
        let source = include_str!("manifold_tessellate.rs");
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        for curve_entry in [
            "gm_CreateNull",
            "gm_CreateMark",
            "gm_CreateStraight",
            "gm_CreateArc",
            "gm_CreateBezier",
        ] {
            assert!(!production.contains(curve_entry), "曲线图元 {curve_entry} 不得出现在生产半区");
        }
        let dispatch = production
            .split_once("pub fn tessellate_libgm_param(")
            .expect("dispatch exists").1;
        let mut arms: Vec<&str> = dispatch
            .split("PdmsGeoParam::")
            .skip(1)
            .map(|arm| {
                arm.split(|c: char| !c.is_alphanumeric())
                    .next()
                    .expect("variant name")
            })
            .collect();
        arms.sort_unstable();
        arms.dedup();
        assert_eq!(
            arms,
            [
                "CompoundShape",
                "PrimBox",
                "PrimCTorus",
                "PrimDish",
                "PrimExtrusion",
                "PrimLCylinder",
                "PrimLPyramid",
                "PrimLSnout",
                "PrimLoft",
                "PrimPolyhedron",
                "PrimPyramid",
                "PrimRTorus",
                "PrimRevolution",
                "PrimSCylinder",
                "PrimSphere",
                "Unknown",
            ],
            "分发臂集合变了：新变体先在这里报到，说清它是实体还是曲线"
        );
    }

    /// `CurveType::Spline` 实为弧形墙截面（三点圆 + thick 内外偏移的环形扇区）。
    /// 帕普斯：半圆环 R=100、厚 20、高 10 → 体积 = π·R·厚·高。
    #[test]
    fn arc_wall_spline_extrusion_matches_pappus_volume() {
        let (r, thick, height) = (100.0f32, 20.0f32, 10.0f32);
        let param = PdmsGeoParam::PrimExtrusion(aios_core::prim_geo::extrusion::Extrusion {
            verts: vec![vec![Vec3::new(r, 0.0, 0.0), Vec3::new(0.0, r, 0.0), Vec3::new(-r, 0.0, 0.0),]],
            height,
            cur_type: CurveType::Spline(thick),
        });
        let mesh = tessellate_libgm_param(&param)
            .expect("弧形墙截面必须能生成").expect("弧形墙是形状，不是非形状判定");
        assert_solid_mesh(&mesh);
        let exact = std::f32::consts::PI * r * thick * height;
        crate::mesh_assert::assert_volume(&mesh, exact, 0.01, "arc wall");
        let outer = r + thick / 2.0;
        crate::mesh_assert::assert_bounds_tol(
            &mesh,
            Vec3::new(-outer, 0.0, 0.0),
            Vec3::new(outer, outer, height),
            1.0,
            "arc wall",
        );
    }

    #[test]
    fn the_arc_wall_is_smooth_along_the_arcs_and_creased_at_the_four_corners() {
        use std::collections::HashMap;

        let (r, thick, height) = (100.0f32, 20.0f32, 10.0f32);
        let param = PdmsGeoParam::PrimExtrusion(aios_core::prim_geo::extrusion::Extrusion {
            verts: vec![vec![Vec3::new(r, 0.0, 0.0), Vec3::new(0.0, r, 0.0), Vec3::new(-r, 0.0, 0.0),]],
            height,
            cur_type: CurveType::Spline(thick),
        });
        let mesh = tessellate_libgm_param(&param)
            .expect("弧形墙截面必须能生成").expect("弧形墙是形状，不是非形状判定");

        let key = |p: Vec3| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()];
        let mut side = HashMap::<[u32; 3], Vec<Vec3>>::new();
        for (&p, &n) in mesh.vertices.iter().zip(&mesh.normals) {
            if n.z.abs() < 0.5 {
                side.entry(key(p)).or_default().push(n);
            }
        }
        let shared: Vec<&Vec<Vec3>> = side.values().filter(|ns| ns.len() >= 2).collect();
        let creased = shared
            .iter()
            .filter(|ns| ns[1..].iter().any(|n| !n.abs_diff_eq(ns[0], 1e-4)))
            .count();
        assert!(shared.len() > 40, "只有 {} 个相邻侧壁位置，样本太稀，说明弧根本没铺开", shared.len());
        assert_eq!(creased, 8, "折痕位置应当正好是四个轮廓角 × 两个 z 层，实测 {creased} / {}", shared.len());
    }

    #[test]
    fn arc_wall_needs_exactly_three_spine_points() {
        let param = PdmsGeoParam::PrimExtrusion(aios_core::prim_geo::extrusion::Extrusion {
            verts: vec![vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(10.0, 0.0, 0.0),
                Vec3::new(10.0, 10.0, 0.0),
                Vec3::new(0.0, 10.0, 0.0),
            ]],
            height: 5.0,
            cur_type: CurveType::Spline(1.0),
        });
        let err = tessellate_libgm_param(&param).expect_err("四个点解不出三点圆");
        assert!(err.to_string().contains("exactly 3"), "{err}");
    }

    #[test]
    fn a_profile_hugging_the_axis_is_snapped_onto_it() {
        let eps = 5e-7f32; // 低于 normtol_，是噪声不是特征
        let (r, len) = (100.0f32, 50.0f32);
        let param = PdmsGeoParam::PrimRevolution(aios_core::prim_geo::Revolution {
            verts: vec![vec![
                Vec3::new(0.0, eps, 0.0),
                Vec3::new(len, eps, 0.0),
                Vec3::new(len, r, 0.0),
                Vec3::new(0.0, r, 0.0),
            ]],
            angle: 360.0,
            rot_dir: Vec3::X,
            rot_pt: Vec3::ZERO,
        });
        let mesh = tessellate_libgm_param(&param)
            .expect("贴轴轮廓必须能回转").expect("PrimRevolution 是形状");
        assert_solid_mesh(&mesh);
        let exact = std::f32::consts::PI * r * r * len;
        crate::mesh_assert::assert_volume(&mesh, exact, 0.02, "snapped cylinder");
        let mut on_axis = 0usize;
        for v in &mesh.vertices {
            let radial = (v.y * v.y + v.z * v.z).sqrt();
            assert!(
                radial == 0.0 || radial > 1e-4,
                "轴心残留针状面顶点：radial={radial:e} at {v:?}"
            );
            on_axis += usize::from(radial == 0.0);
        }
        assert!(on_axis > 0, "吸附后轴上必须真的有顶点（端盖中心/接缝）");
    }

    #[test]
    fn arc_wall_with_collinear_spine_points_is_a_hard_error() {
        let param = PdmsGeoParam::PrimExtrusion(aios_core::prim_geo::extrusion::Extrusion {
            verts: vec![vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(50.0, 0.0, 0.0),
                Vec3::new(100.0, 0.0, 0.0),
            ]],
            height: 5.0,
            cur_type: CurveType::Spline(2.0),
        });
        let err = tessellate_libgm_param(&param).expect_err("共线三点必须硬失败");
        assert!(err.to_string().contains("collinear"), "{err}");
    }

    /// `0x1008ED80` 只被 `GM_Revolution` / `GM_Collar` 调用，`GM_Extrusion::calcFacets`
    /// `0x10056F10` 不在其中）。把回转退回挤出那支、或把两支合并成一个「通用轮廓
    #[test]
    fn the_revolution_path_uses_the_paired_caliber() {
        let source = include_str!("manifold_tessellate.rs");
        let body = source
            .split_once("fn tessellate_revolution(")
            .expect("tessellate_revolution exists")
            .1
            .split_once("\nfn covered(")
            .expect("revolution boundary").0;
        assert!(
            body.contains("flatten_profile_loop_revolved("),
            "回转必须用 setNSteps 口径：{body}"
        );
        assert!(
            !body.contains("flatten_profile_loop("),
            "回转不得退回挤出口径：{body}"
        );
    }

    #[test]
    fn every_segment_count_is_named_or_computed() {
        let source = include_str!("manifold_tessellate.rs");
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        let dispatch = production
            .split_once("pub fn tessellate_libgm_param(")
            .expect("dispatch exists").1;
        assert!(!production.contains(concat!("unit_mesh_", "identity::")), "写死段数的欠账常量不许回来——段数要么携带、要么按规则算");

        // 单位柱与单位球的段数必须经 `segs(...)` 喂进去（携带值或规则），三处一个都不少。
        let mut checked = 0;
        for call in ["tessellate_unit_cylinder(", "unit_sphere("] {
            for (at, _) in dispatch.match_indices(call) {
                let tail = &dispatch[at + call.len()..];
                let args = tail.split_once(')').map(|(head, _)| head).unwrap_or(tail);
                assert!(
                    args.contains("segs("),
                    "{call} 的段数必须经 segs() 从携带值或规则来，不许退回裸数字: {args}"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 3, "两处单位柱加一处单位球，少一处说明有人绕开了");

        // `segs(...)` 是所有曲面原语段数的唯一入口，实参不许是常数；用到它的那一臂必须
        for (at, _) in dispatch.match_indices("segs(") {
            let tail = &dispatch[at + "segs(".len()..];
            let args = tail.split_once(')').map(|(head, _)| head).unwrap_or(tail);
            assert!(
                args.trim().parse::<i64>().is_err(),
                "段数不许写成常数: segs({args})"
            );
        }
        let carried_accessors = [
            ".segment_count()",
            ".segment_counts()",
            ".ring_segment_count()",
        ];
        for arm in dispatch.split("PdmsGeoParam::").skip(1) {
            if !arm.contains("segs(") {
                continue;
            }
            assert!(
                arm.contains("libgm_discretise::")
                    || carried_accessors
                        .iter()
                        .any(|accessor| arm.contains(accessor)),
                "用了 segs() 的臂必须自己从 libgm_discretise 取规则或读单位行携带的段数: {arm}"
            );
        }

        // 上面按 `segs(` 反查，只看得见已经走了规则的那些。这一段反过来按**生成器**
        // `(around / 2).max(4)` 混在 `d.pdia, d.pheig` 中间，既没进 `segs(`，也没有
        // 它们前面挨着字母。段数要么是 `segs(规则)`、要么点名到 `unit_mesh_identity`、
        fn split_args(after_open_paren: &str) -> Vec<&str> {
            let (mut depth, mut start, mut out) = (0i32, 0usize, Vec::new());
            for (i, ch) in after_open_paren.char_indices() {
                match ch {
                    '(' | '[' => depth += 1,
                    ')' | ']' if depth == 0 => {
                        out.push(&after_open_paren[start..i]);
                        return out;
                    }
                    ')' | ']' => depth -= 1,
                    ',' if depth == 0 => {
                        out.push(&after_open_paren[start..i]);
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            out
        }
        fn has_bare_number(expr: &str) -> bool {
            let b = expr.as_bytes();
            (0..b.len()).any(|i| {
                b[i].is_ascii_digit()
                    && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'))
            })
        }
        let mut generators_seen = 0;
        for (call, positions) in [
            ("tessellate_unit_cylinder(", &[0usize] as &[usize]),
            ("unit_sphere(", &[0, 1]),
            ("gen_slope_ended_cylinder(", &[4]),
            ("gen_snout(", &[5]),
            ("gen_spherical_dish(", &[2, 3]),
            ("gen_elliptical_dish(", &[1, 2, 3]),
            ("gen_circular_torus(", &[3, 4]),
            ("gen_rectangular_torus(", &[4]),
        ] {
            for (at, _) in dispatch.match_indices(call) {
                let args = split_args(&dispatch[at + call.len()..]);
                generators_seen += 1;
                for &pos in positions {
                    let arg = args
                        .get(pos)
                        .unwrap_or_else(|| panic!("{call} 的第 {pos} 个实参没解析出来: {args:?}"))
                        .trim();
                    assert!(!has_bare_number(arg), "{call} 的段数实参写了裸数字，段数只许来自规则或点名的欠账: {arg}");
                }
            }
        }
        assert_eq!(generators_seen, 9, "吃段数的生成器调用点数变了；新增一个就把它连同段数实参下标加进表里");

        for line in dispatch.lines() {
            let code = line.split("//").next().unwrap_or("").trim();
            let Some(rest) = code.strip_prefix("let ") else {
                continue;
            };
            let Some((name, value)) = rest.split_once('=') else {
                continue;
            };
            let name = name.trim();
            if !["around", "meridional", "slices", "stacks"]
                .iter()
                .any(|n| name == *n || name.ends_with("_segments"))
            {
                continue;
            }
            assert!(!has_bare_number(value), "段数局部名 `{name}` 不许绑成裸数字: {code}");
        }
    }

    /// `if chord_tol > 0.0 { chord_tol } else { 1.0 }`。源码扫只能拦住写法回流，
    #[test]
    fn a_non_usable_chord_tolerance_is_rejected_not_defaulted() {
        let ring = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(100.0, 0.0, 0.0),
            Vec3::new(100.0, 60.0, 0.0),
            Vec3::new(0.0, 60.0, 0.0),
        ];
        let spine = vec![vec![
            Vec3::new(-100.0, 0.0, 0.0),
            Vec3::new(0.0, 100.0, 0.0),
            Vec3::new(100.0, 0.0, 0.0),
        ]];
        for bad in [0.0, -0.5, f64::NAN] {
            assert!(
                flatten_profile_loop(&ring, bad).is_err(),
                "挤出口径吃下了不可用容差 {bad}"
            );
            assert!(
                flatten_profile_loop_revolved(&ring, bad).is_err(),
                "回转口径吃下了不可用容差 {bad}"
            );
            assert!(tessellate_arc_wall(&spine, 10.0, 50.0, bad).is_err(), "弧墙吃下了不可用容差 {bad}");
        }
        assert!(flatten_profile_loop(&ring, FACET_TOL_MM).is_ok());
        assert!(flatten_profile_loop_revolved(&ring, FACET_TOL_MM).is_ok());
        assert!(tessellate_arc_wall(&spine, 10.0, 50.0, FACET_TOL_MM).is_ok());
    }

    #[test]
    fn prim_box_param_uses_unit_mesh() {
        let param = PdmsGeoParam::PrimBox(SBox {
            center: Vec3::ZERO,
            size: Vec3::new(100.0, 20.0, 8.0),
        });
        let mesh = tessellate_libgm_param(&param)
            .expect("box").expect("covered");
        assert_solid_mesh(&mesh);
    }

    #[test]
    fn unsheared_scylinder_uses_unit_mesh() {
        let param = PdmsGeoParam::PrimSCylinder(aios_core::prim_geo::SCylinder {
            pdia: 200.0,
            phei: 80.0,
            ..Default::default()
        });
        let mesh = tessellate_libgm_param(&param)
            .expect("cyl").expect("unsheared cylinder is gm_CreateCylinder");
        assert_solid_mesh(&mesh);
    }

    #[test]
    fn empty_mesh_is_hard_fail_not_a_silent_skip() {
        let empty = PlantMesh {
            vertices: vec![],
            normals: vec![],
            indices: vec![],
            wire_vertices: vec![],
            aabb: None,
        };
        let err = covered(empty, "PrimProbe").unwrap_err();
        assert!(err.to_string().contains("empty mesh"), "{err}");
    }

    #[test]
    fn polyhedron_cube_from_polygons_is_a_closed_outward_solid() {
        let param = PdmsGeoParam::PrimPolyhedron(Polyhedron {
            polygons: cube_polygons(10.0),
            mesh: None,
            is_polyhe: true,
        });
        let mesh = tessellate_libgm_param(&param)
            .expect("面片壳合法").expect("PrimPolyhedron 必须走 manifold，不得回退 OCC");
        crate::mesh_assert::assert_solid_mesh(&mesh, "polyhedron cube");
        crate::mesh_assert::assert_volume(&mesh, 1000.0, 1e-4, "polyhedron cube");
        crate::mesh_assert::assert_bounds(&mesh, Vec3::ZERO, Vec3::splat(10.0), "polyhedron cube");
    }

    #[test]
    fn polyhedron_with_inward_loops_is_flipped_outward() {
        let polygons = cube_polygons(10.0)
            .into_iter()
            .map(|p| Polygon {
                loops: p
                    .loops
                    .into_iter()
                    .map(|mut ring| {
                        ring.reverse();
                        ring
                    })
                    .collect(),
            })
            .collect();
        let mesh = tessellate_polyhedron(&Polyhedron {
            polygons,
            mesh: None,
            is_polyhe: true,
        })
        .expect("反绕向的面片壳一样要能建").expect("covered");
        crate::mesh_assert::assert_solid_mesh(&mesh, "inward polyhedron");
        crate::mesh_assert::assert_volume(&mesh, 1000.0, 1e-4, "inward polyhedron");
    }

    #[test]
    fn polyhedron_face_hole_is_cut_out() {
        let polygon = Polygon {
            loops: vec![
                vec![
                    Vec3::new(0.0, 0.0, 0.0),
                    Vec3::new(100.0, 0.0, 0.0),
                    Vec3::new(100.0, 100.0, 0.0),
                    Vec3::new(0.0, 100.0, 0.0),
                ],
                vec![
                    Vec3::new(30.0, 30.0, 0.0),
                    Vec3::new(30.0, 70.0, 0.0),
                    Vec3::new(70.0, 70.0, 0.0),
                    Vec3::new(70.0, 30.0, 0.0),
                ],
            ],
        };
        let (mut vertices, mut normals, mut indices) = (vec![], vec![], vec![]);
        assert!(append_planar_face(
            &polygon,
            &mut vertices,
            &mut normals,
            &mut indices
        ));
        let area: f32 = indices
            .chunks_exact(3)
            .map(|t| {
                let (a, b, c) = (vertices[t[0] as usize], vertices[t[1] as usize], vertices[t[2] as usize]);
                (b - a).cross(c - a).length() * 0.5
            })
            .sum();
        assert!(
            (area - (100.0 * 100.0 - 40.0 * 40.0)).abs() < 1e-2,
            "带孔面剖出来的面积是 {area}，孔没挖掉"
        );
    }

    #[test]
    fn polyhedron_prefers_the_mesh_it_already_carries() {
        let carried = tessellate_unit_box();
        let mesh = tessellate_polyhedron(&Polyhedron { polygons: vec![], mesh: Some(carried.clone()), is_polyhe: true, })
        .expect("自带网格").expect("covered");
        assert_eq!(mesh.vertices.len(), carried.vertices.len());
        assert_eq!(mesh.indices, carried.indices);
    }

    /// 不许回 `None` 悄悄溜去 OCC。
    #[test]
    fn polyhedron_without_any_face_is_hard_fail() {
        let err = tessellate_libgm_param(&PdmsGeoParam::PrimPolyhedron(Polyhedron {
            polygons: vec![],
            mesh: None,
            is_polyhe: true,
        }))
        .unwrap_err();
        assert!(
            err.to_string().contains("PrimPolyhedron has no polygons"),
            "{err}"
        );
        let err = tessellate_polyhedron(&Polyhedron {
            polygons: vec![Polygon { loops: vec![vec![Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0), Vec3::new(20.0, 0.0, 0.0),]], }],
            mesh: None,
            is_polyhe: true,
        })
        .unwrap_err();
        assert!(err.to_string().contains("一张都没剖出三角形"), "{err}");
    }

    /// `PrimLoft` 三支（挤出 / 放样 / 回转）都不许再回 `None`——回 `None` 就是回退 OCC，
    #[test]
    fn prim_loft_no_longer_falls_back_to_occ() {
        use aios_core::prim_geo::spine::{Arc3D, Line3D, SweepPath3D};
        use aios_core::prim_geo::sweep_solid::{SolidSegmentKind, SweepSolid};
        let profile =
            aios_core::parsed_data::CateProfileParam::SREC(aios_core::parsed_data::SRectData {
                size: glam::Vec2::new(100.0, 50.0),
                ..Default::default()
            });
        let straight = SweepSolid {
            profile: profile.clone(),
            path: SweepPath3D::Line(Line3D {
                start: Vec3::ZERO,
                end: Vec3::Z * 200.0,
                is_spine: false,
            }),
            ..Default::default()
        };
        let mut mitred = straight.clone();
        mitred.drns = Some(glam::DVec3::new(0.3, 0.0, -0.953939).normalize());
        let mut arc = straight.clone();
        arc.path = SweepPath3D::SpineArc(Arc3D {
            center: Vec3::ZERO,
            radius: 500.0,
            angle: std::f32::consts::FRAC_PI_2,
            start_pt: Vec3::X * 500.0,
            clock_wise: false,
            axis: Vec3::Z,
            pref_axis: Vec3::Z,
        });
        for (sweep, kind, label) in [
            (&straight, SolidSegmentKind::Extrusion, "直脊"),
            (&mitred, SolidSegmentKind::RuledSolid, "斜切"),
            (&arc, SolidSegmentKind::Revolution, "弧脊"),
        ] {
            assert_eq!(sweep.do_solid_segments(), kind, "{label} 走错分支");
            let mesh = tessellate_libgm_param(&PdmsGeoParam::PrimLoft(sweep.clone()))
                .unwrap_or_else(|e| panic!("{label} 扫掠体建不出来：{e}"))
                .unwrap_or_else(|| panic!("{label} 扫掠体回退了 OCC"));
            crate::mesh_assert::assert_solid_mesh(&mesh, label);
        }

        let mesh = tessellate_libgm_param(&PdmsGeoParam::PrimLoft(straight))
            .expect("straight loft").expect("covered");
        crate::mesh_assert::assert_volume(
            &mesh,
            100.0 * 50.0 * 200.0,
            0.001,
            "straight loft",
        );
    }

    /// 截面类型未知时 OCC 那边也是 `Err`，这里同样响亮失败，不许回 `None`
    /// ——回 `None` 会让一个建不出来的截面装成「本支尚未支持」溜过去。
    #[test]
    fn prim_loft_with_an_unknown_profile_is_hard_fail() {
        use aios_core::prim_geo::spine::{Line3D, SweepPath3D};
        use aios_core::prim_geo::sweep_solid::SweepSolid;

        let err = tessellate_libgm_param(&PdmsGeoParam::PrimLoft(SweepSolid {
            profile: aios_core::parsed_data::CateProfileParam::UNKOWN,
            path: SweepPath3D::Line(Line3D {
                start: Vec3::ZERO,
                end: Vec3::Z * 200.0,
                is_spine: false,
            }),
            ..Default::default()
        }))
        .unwrap_err();
        assert!(err.to_string().contains("未知"), "{err}");
    }

    /// `=24384/26250`（`Copy-of-1RX-RM12-R972-VOLU` 的 PANE）在 PLOO 删掉原点那个 PAVE
    /// 之后的七点环：两个 R=31602 的倒角在共用边上重叠约 4000，profile 自交。
    #[test]
    fn rm12_r972_pane_survives_overlapping_fillets() {
        let ring = vec![
            Vec3::new(0.0, 18077.98, 31602.01),
            Vec3::new(31166.98, 36404.82, 31602.01),
            Vec3::new(46964.988, 27616.4, 0.0),
            Vec3::new(45337.82, 24745.46, 0.0),
            Vec3::new(31197.38, 32594.44, 28302.26),
            Vec3::new(3315.05, 16199.05, 28302.26),
            Vec3::new(3299.89, 26.29, 0.0),
        ];

        let flat = flatten_profile_loop(&ring, 0.5).expect("七点环能离散");
        let (mut plo, mut phi) = ([f64::MAX; 2], [f64::MIN; 2]);
        for p in &flat {
            plo = [plo[0].min(p[0]), plo[1].min(p[1])];
            phi = [phi[0].max(p[0]), phi[1].max(p[1])];
        }
        println!(
            "RM12_R972 profile bbox = {plo:?} .. {phi:?}（{} 点）",
            flat.len()
        );
        assert!(
            plo[1] < -3000.0,
            "环首倒角的起切点应当下探到 y≈−3650，实得 {}",
            plo[1]
        );

        let mesh = tessellate_libgm_param(&PdmsGeoParam::PrimExtrusion(
            aios_core::prim_geo::extrusion::Extrusion {
                verts: vec![ring],
                height: 100.0,
                cur_type: CurveType::Fill,
            },
        ))
        .expect("七点环合法").expect("挤出必须走 manifold");

        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in &mesh.vertices {
            lo = [lo[0].min(p.x), lo[1].min(p.y)];
            hi = [hi[0].max(p.x), hi[1].max(p.y)];
        }
        let (dx, dy) = (hi[0] - lo[0], hi[1] - lo[1]);
        println!("RM12_R972 solid bbox = {lo:?} .. {hi:?}  span {dx} x {dy}");
        assert!(
            dx > 40000.0 && dy > 34000.0,
            "月牙被裁没了：跨度只有 {dx} x {dy}（塌掉那一版是 2463 x 6743）"
        );
        for (axis, s, p) in [(0usize, lo[0], plo[0]), (1, lo[1], plo[1])] {
            assert!((f64::from(s) - p).abs() < 1.0, "第 {axis} 轴下界：实体 {s} 与轮廓 {p} 对不上，尾巴被填充规则吃了");
        }
    }

    /// `=24381/36945`（AMS `1RX-RM13-DOME-INVO` 的 PANE）端到端：两个原语按活库里
    ///   倒角把四条直边整条吃光 → 退化成 Ø46800 的正圆。高度 100 由实例变换缩 234 倍。
    #[test]
    fn rm13_dome_pane_minus_nrev_is_a_hemisphere() {
        use crate::manifold_csg::{plant_mesh_to_manifold, subtract_negatives};

        const R: f32 = 23400.0;
        // PLOO：四角 FRAD = 半边长，直边被吃光 → 正圆。高度 100，实例 Z 缩 234 倍。
        let pane = tessellate_libgm_param(&PdmsGeoParam::PrimExtrusion(
            aios_core::prim_geo::extrusion::Extrusion {
                verts: vec![vec![Vec3::new(-R, -R, R), Vec3::new(-R, R, R), Vec3::new(R, R, R), Vec3::new(R, -R, R),]],
                height: 100.0,
                cur_type: CurveType::Fill,
            },
        ))
        .expect("PLOO 轮廓合法").expect("挤出必须走 manifold");

        let nrev = tessellate_libgm_param(&PdmsGeoParam::PrimRevolution(
            aios_core::prim_geo::Revolution {
                verts: vec![vec![
                    Vec3::new(38864.0, R, 0.0),
                    Vec3::new(15464.0, R, 0.0),
                    Vec3::new(38864.0, R, R),
                    Vec3::new(38864.0, 0.0, 0.0),
                ]],
                angle: 360.0,
                rot_dir: Vec3::X,
                rot_pt: Vec3::ZERO,
            },
        ))
        .expect("NREV 轮廓合法").expect("回转必须走 manifold");

        // 摆到 PANE 局部系：正体只有 Z 向 234 倍；负体 ORI(0,−90,0) 把局部 +X 拧成
        // PANE 的 +Z，再沿 Z 平移 −15464 —— 弧心正好落在板底面中心。
        let pos = plant_mesh_to_manifold(&pane, glam::DMat4::from_scale(glam::DVec3::new(1.0, 1.0, 234.0)))
        .expect("正体进 manifold");
        let neg = plant_mesh_to_manifold(
            &nrev,
            glam::DMat4::from_translation(glam::DVec3::new(0.0, 0.0, -15464.0))
                * glam::DMat4::from_quat(glam::DQuat::from_rotation_y(-std::f64::consts::FRAC_PI_2)),
        )
        .expect("负体进 manifold");

        let solid = subtract_negatives(pos, &[neg]);
        solid.status().expect("差集必须是合法流形");
        assert_eq!(
            solid.genus(),
            0,
            "半球是个实心球拓扑（亏格 0）。留一层内壁或者一圈夹层，亏格立刻不是 0 \
             —— 这条比任何体积对拍都先发现「共面没抵消干净」"
        );
        let exact_f64 = 2.0 / 3.0 * std::f64::consts::PI * (R as f64).powi(3);
        let got = solid.volume();
        assert!((got - exact_f64).abs() <= exact_f64 * 1e-3, "差集体积 {got:.6e} 与半球解析值 {exact_f64:.6e} 差超过 0.1%");

        // 体积、包围盒和亏格都不能排除“同体积异形”。半球的每个表面顶点必须二选一：
        let (props, stride, _) = solid.to_mesh_f64();
        let mut max_sphere_error = 0.0_f64;
        let mut worst = glam::DVec3::ZERO;
        for p in props.chunks_exact(stride) {
            let p = glam::DVec3::new(p[0], p[1], p[2]);
            if p.z.abs() <= 1.0 {
                continue;
            }
            let error = (p.length() - R as f64).abs();
            if error > max_sphere_error {
                max_sphere_error = error;
                worst = p;
            }
        }
        assert!(max_sphere_error <= 1.0, "同体积异形：球面最大径向误差 {max_sphere_error:.3}mm，最差点 {worst:?}");
        let dome = crate::manifold_csg::manifold_to_plant_mesh(&solid);
        // 两侧侧壁必须落在同一个 484 边形上（`circle_segments(23400, 0.5)`），
        assert_eq!(pane.indices.len() / 3, 4 * 484 - 4, "正体不是 484 边形棱柱");

        assert!(crate::mesh_assert::mesh_volume(&dome) > 0.0, "半球必须外向");
        for (i, n) in dome.normals.iter().enumerate() {
            assert!(
                n.is_finite() && (n.length() - 1.0).abs() < 1e-3,
                "第 {i} 个法向 {n} 不是单位向量（f32 相减在 23400mm 处只剩三四位有效数字，\
                 法向必须在 f64 上算）"
            );
        }
        crate::mesh_assert::assert_bounds_tol(&dome, Vec3::new(-R, -R, 0.0), Vec3::new(R, R, R), 1.0, "RM13 dome");
    }

    fn cube_polygons(a: f32) -> Vec<Polygon> {
        let ring = |pts: [[f32; 3]; 4]| Polygon {
            loops: vec![pts.iter().map(|p| Vec3::from_array(*p)).collect()],
        };
        vec![
            ring([[0.0, 0.0, 0.0], [0.0, a, 0.0], [a, a, 0.0], [a, 0.0, 0.0]]),
            ring([[0.0, 0.0, a], [a, 0.0, a], [a, a, a], [0.0, a, a]]),
            ring([[0.0, 0.0, 0.0], [a, 0.0, 0.0], [a, 0.0, a], [0.0, 0.0, a]]),
            ring([[0.0, a, 0.0], [0.0, a, a], [a, a, a], [a, a, 0.0]]),
            ring([[0.0, 0.0, 0.0], [0.0, 0.0, a], [0.0, a, a], [0.0, a, 0.0]]),
            ring([[a, 0.0, 0.0], [a, a, 0.0], [a, a, a], [a, 0.0, a]]),
        ]
    }

    #[test]
    fn sheared_scylinder_uses_mesh_primitives() {
        let param = PdmsGeoParam::PrimSCylinder(aios_core::prim_geo::SCylinder {
            pdia: 200.0,
            phei: 80.0,
            btm_shear_angles: [15.0, 0.0],
            ..Default::default()
        });
        let mesh = tessellate_libgm_param(&param)
            .expect("sheared cylinder is valid").expect("slope-ended cylinder is now covered by mesh_primitives");
        assert_solid_mesh(&mesh);
    }

    #[test]
    fn the_shear_fold_matches_core3d() {
        for (raw, folded) in [
            (135.0_f32, -45.0_f32),
            (-135.0, 45.0),
            (91.0, -89.0),
            (-91.0, 89.0),
            (45.0, 45.0),
            (180.0, 0.0),
            (-180.0, 0.0),
            (90.0, 90.0),
            (271.0, 91.0),
        ] {
            assert_eq!(aios_core::prim_geo::SCylinder::fold_shear_angle_deg(raw), folded, "fold({raw})");
        }
    }

    #[test]
    fn a_foldable_shear_pair_meshes_identically() {
        let sscl = |btm0: f32| {
            PdmsGeoParam::PrimSCylinder(aios_core::prim_geo::SCylinder {
                pdia: 200.0,
                phei: 80.0,
                btm_shear_angles: [btm0, 0.0],
                top_shear_angles: [0.0, 30.0],
                ..Default::default()
            })
        };
        let raw = tessellate_libgm_param(&sscl(135.0))
            .expect("135° folds to −45°, must build")
            .expect("SSCL is a shape");
        let folded = tessellate_libgm_param(&sscl(-45.0))
            .expect("−45° is in range")
            .expect("SSCL is a shape");
        assert_eq!(raw.vertices, folded.vertices, "折叠对必须逐顶点一致");
        assert_eq!(raw.indices, folded.indices);
        assert_solid_mesh(&raw);
    }

    #[test]
    fn an_unfoldable_shear_angle_is_rejected_not_bent() {
        for bad in [90.0_f32, 271.0, f32::NAN] {
            let param = PdmsGeoParam::PrimSCylinder(aios_core::prim_geo::SCylinder {
                pdia: 200.0,
                phei: 80.0,
                btm_shear_angles: [bad, 15.0],
                ..Default::default()
            });
            let err = tessellate_libgm_param(&param)
                .expect_err("折完仍出界的角必须是硬错误，不是一张歪网格");
            assert!(
                err.to_string().contains("折叠后仍出界"),
                "错误要说清是折叠后出界: {err}"
            );
        }
    }
}
