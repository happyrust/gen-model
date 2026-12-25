use super::geometry::{ray_distance, surface};
use super::parts::Support;
use super::*;
use crate::mbd::host::{noun_of, optional_double, optional_element, world_origin};
use crate::mbd::support_geometry::{PrimitiveContext, geometry_set, read_plate};

#[derive(Debug, Serialize)]
pub struct Location {
    #[serde(flatten)]
    pub review: Option<Assessment>,
    pub suppo_type: SupportType,
    pub anchor_refno: String,
    pub anchor_point: DVec3,
    pub anchor_kind: &'static str,
    pub distances: Option<AxisDistances>,
}
#[derive(Debug, Serialize, Default)]
pub struct AxisDistances {
    pub x: Option<AxisHit>,
    pub y: Option<AxisHit>,
    pub z: Option<AxisHit>,
}
#[derive(Debug, Serialize)]
pub struct AxisHit {
    pub refno: String,
    pub noun: String,
    pub direction: DVec3,
    pub distance_mm: f64,
    pub hit_point: DVec3,
    #[serde(flatten)]
    pub review: Option<Assessment>,
}
impl AxisDistances {
    fn measure(&mut self, p: DVec3, mesh: &aios_surface_clearance::LeafMesh, radius: f64, extra: bool) {
        for (axis, slot) in [
            (DVec3::X, &mut self.x),
            (DVec3::Y, &mut self.y),
            (DVec3::Z, &mut self.z),
        ] {
            if !extra && mesh.noun == "FLOOR" && axis != DVec3::Z {
                continue;
            }
            for dir in [axis, -axis] {
                if let Some(t) = ray_distance(&mesh.mesh, p, dir, radius)
                    && slot.as_ref().is_none_or(|previous| t < previous.distance_mm)
                {
                    *slot = Some(AxisHit {
                        refno: mesh.refno.clone(),
                        noun: mesh.noun.clone(),
                        direction: dir,
                        distance_mm: t,
                        hit_point: p + t * dir,
                        review: None,
                    });
                }
            }
        }
    }
}
fn location(id: RefNo, p: DVec3, kind: &'static str, suppo_type: SupportType) -> Location {
    Location {
        suppo_type,
        review: None,
        anchor_refno: wire_refno(id),
        anchor_point: p,
        anchor_kind: kind,
        distances: None,
    }
}
fn circular_center(vertices: &[[f64; 3]], arc_profile: bool) -> Option<DVec3> {
    if !arc_profile {
        return None;
    }
    if vertices.len() < 6 {
        return None;
    }
    let center = vertices.iter().copied().map(DVec3::from_array).sum::<DVec3>() / vertices.len() as f64;
    let radius = center.distance(DVec3::from_array(vertices[0]));
    (radius > 0.
        && vertices
            .iter()
            .all(|v| (DVec3::from_array(*v).distance(center) - radius).abs() < 0.1))
    .then_some(center)
}
// 规则多边形的顶点也共圆。只有带弧形轮廓证据时才能采用板件中心。
fn has_arc_profile(el: &DbElement) -> Result<bool, Error> {
    for lp in el.members()? {
        if !matches!(noun_of(&lp)?.as_str(), "PLOO" | "LOOP") {
            continue;
        }
        let mut arcs = 0;
        for v in lp.members()? {
            if optional_double(&v, "FRAD")?.is_some_and(|r| r.abs() > 1e-5) {
                arcs += 1
            }
        }
        return Ok(arcs >= 3);
    }
    Ok(false)
}
fn is_plate(d: f64, h: f64) -> bool {
    h > 0. && d > h && d.is_finite()
}
// SCOJ 是方钢抱箍总成，其侧板与紧固件不属于托臂定位圆板。
fn discs(el: &DbElement, strict: bool) -> Result<Vec<DVec3>, Error> {
    let mut found = Vec::new();
    match noun_of(el)?.as_str() {
        "CYLI" => {
            if let (Some(d), Some(h), Some(center)) = (
                optional_double(el, "DIAM")?,
                optional_double(el, "HEIG")?,
                world_origin(el)?,
            ) && is_plate(d, h)
            {
                found.push(center)
            }
        }
        "PANE" => {
            if let Some(world) = host::world_matrix_soft(el)?
                && let Some(p) = read_plate(el, world, &mut Vec::new())?.plate
                && let Some(c) = circular_center(&p.vertices, !strict || has_arc_profile(el)?)
            {
                found.push(c)
            }
        }
        "PJOI" | "SJOI" | "FITT" | "FIXING" | "PFIT" | "ANCI" => {
            if let Some(eval) = host::soft(host::CatalogueEval::of(el))?.flatten()
                && let Some(set) = geometry_set(eval.component())?
                && let Some(frame) = host::world_matrix_soft(el)?
            {
                let mut context = PrimitiveContext::new(el, eval.env(), frame);
                let mut candidates = Vec::new();
                for child in set.members()? {
                    let prim = context.primitive(&child)?;
                    if let (Some(d), Some(h), Some(center)) = (prim.diameter, prim.height, prim.center)
                        && is_plate(d, h)
                    {
                        candidates.push((d, DVec3::from_array(center)));
                    }
                }
                // 每个接头只取等径的最大圆板，排除同一个目录件中的螺栓和垫圈。
                let diameter = candidates.iter().map(|v| v.0).fold(0.0, f64::max);
                found.extend(candidates.into_iter().filter(|(d, _)| *d == diameter).map(|(_, p)| p));
            }
        }
        _ => {}
    }
    Ok(found)
}
fn highest(v: Vec<Location>) -> Option<Location> {
    v.into_iter().filter(|a| a.anchor_point.is_finite()).max_by(|a, b| {
        a.anchor_point
            .z
            .total_cmp(&b.anchor_point.z)
            .then_with(|| b.anchor_refno.cmp(&a.anchor_refno))
    })
}
fn s1(ctx: &mut Context<'_>, s: &Support) -> Result<Location, Error> {
    let mut positions = Vec::new();
    for member in &s.members {
        match discs(member, ctx.params.review) {
            Ok(centers) => positions.extend(
                centers
                    .into_iter()
                    .map(|p| location(member.refno(), p, "disc.center", SupportType::S1)),
            ),
            Err(_) => ctx.missing(format!("{} 的圆板数据不完整", member.refno())),
        }
    }
    if let Some(loc) = highest(positions) {
        return Ok(loc);
    }
    let mut arms = Vec::new();
    if noun_of(&s.root)? == "STRU" {
        for arm in s.sections.iter().filter(|sec| sec.kind == "BEAM") {
            let start = optional_element(&arm.element, "JOIS")?.is_some();
            let end = optional_element(&arm.element, "JOIE")?.is_some();
            if start && end {
                continue;
            }
            arms.push(location(
                arm.element.refno(),
                if end { arm.start } else { arm.end },
                "beam.free_end",
                SupportType::S1,
            ));
        }
    }
    let loc = highest(arms).ok_or_else(|| Error::Invalid("S1 缺少圆板中心或可用的 STRU 横臂自由端".into()))?;
    ctx.warn("未找到圆板，采用 STRU 横臂自由端".into());
    Ok(loc)
}
/// S1 返回最高圆板中心，S2 对每根方钢从起端沿三个轴双向量距。
pub fn get_supp_position(set: &Arc<DbSet>, params: &Params) -> ResultSet<Location> {
    let mut ctx = Context::new(set, params)?;
    let support = ctx.support()?;
    if params.support_type == Some(SupportType::S1) {
        let mut result = s1(&mut ctx, &support)?;
        if params.review {
            let mut a = Assessment::new(result.anchor_kind);
            if result.anchor_kind == "beam.free_end" {
                a.flag("arm_fallback")
            }
            if ctx.partial {
                a.flag("geometry_incomplete")
            }
            result.review = Some(a);
        }
        return ctx.finish(vec![result]);
    }
    if params.support_type != Some(SupportType::S2) {
        return Err(Error::Invalid("需要 S1 或 S2 类型".into()));
    }
    let mut positions = Vec::new();
    let mut regions = Vec::new();
    for steel in support.sections.iter().filter(|sec| sec.kind == "BOX") {
        let p = steel.start;
        let mut loc = location(steel.element.refno(), p, "box.start", SupportType::S2);
        loc.distances = Some(AxisDistances::default());
        positions.push(loc);
        for axis in [DVec3::X, DVec3::Y, DVec3::Z] {
            let d = axis * params.radius;
            regions.push(bounds(p - d, p + d, 0.));
        }
    }
    if positions.is_empty() {
        return Err(Error::Invalid("S2 缺少可用的 BOX 方钢起端".into()));
    }
    let extra = |n: &str| params.target_nouns.iter().any(|v| v == n);
    let candidates = ctx.candidates(&regions, |n| {
        matches!(n, "WALL" | "GWALL" | "STWALL" | "CWALL" | "FLOOR") || extra(n)
    })?;
    let mut uncertain = Vec::new();
    for (el, noun) in candidates {
        if support.contains(el.refno()) {
            continue;
        }
        match surface(&mut ctx, &el) {
            Ok(mesh) => {
                for loc in &mut positions {
                    if let Some(d) = &mut loc.distances {
                        d.measure(loc.anchor_point, &mesh, params.radius, extra(&noun))
                    }
                }
            }
            Err(e) => ctx.missing(e),
        }
        if params.review && ctx.incomplete.contains(&el.refno()) {
            let b = host::spamap_index(ctx.set, el.db_no())
                .ok()
                .flatten()
                .and_then(|index| index.get(el.refno()));
            uncertain.push((wire_refno(el.refno()), noun, b));
        }
    }
    if params.review {
        for loc in &mut positions {
            let mut assessment = Assessment::new("box.start");
            if ctx.missing_index {
                assessment.flag("index_incomplete");
            }
            if let Some(d) = &mut loc.distances {
                for (axis, target) in [(DVec3::X, &mut d.x), (DVec3::Y, &mut d.y), (DVec3::Z, &mut d.z)] {
                    let Some(hit) = target else {
                        let region = bounds(
                            loc.anchor_point - axis * params.radius,
                            loc.anchor_point + axis * params.radius,
                            0.,
                        );
                        if uncertain.iter().any(|(_, n, b)| {
                            (axis == DVec3::Z || n != "FLOOR" || extra(n))
                                && b.is_none_or(|bx| bx.intersects(&region))
                        }) {
                            assessment.flag("geometry_incomplete");
                        }
                        continue;
                    };
                    let mut ray = Assessment::new("mesh_ray");
                    let region = bounds(
                        loc.anchor_point - axis * hit.distance_mm,
                        loc.anchor_point + axis * hit.distance_mm,
                        0.,
                    );
                    if ctx.missing_index {
                        ray.flag("index_incomplete")
                    }
                    if uncertain.iter().any(|(id, n, b)| {
                        id == &hit.refno
                            || ((axis == DVec3::Z || n != "FLOOR" || extra(n))
                                && b.is_none_or(|box_| box_.intersects(&region)))
                    }) {
                        ray.flag("geometry_incomplete");
                    }
                    assessment.include(&ray);
                    hit.review = Some(ray);
                }
            }
            loc.review = Some(assessment);
        }
    }
    ctx.finish(positions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_surface_clearance::LeafMesh;
    use parry3d::{
        math::Point,
        shape::{TriMesh, TriMeshFlags},
    };
    fn quad(a: DVec3, u: DVec3, v: DVec3, noun: &str) -> LeafMesh {
        let vs = [a, a + u, a + u + v, a + v]
            .into_iter()
            .map(|p| Point::new(p.x as f32, p.y as f32, p.z as f32))
            .collect();
        let mesh = TriMesh::with_flags(vs, vec![[0, 1, 2], [0, 2, 3]], TriMeshFlags::empty());
        LeafMesh {
            mesh: Arc::new(mesh),
            noun: noun.into(),
            refno: "1_2".into(),
            key: String::new(),
            model_sesno: None,
        }
    }
    #[test]
    fn axes_choose_nearer_signed_hit_and_skip_gaps() {
        let mut h = AxisDistances::default();
        let o = DVec3::ZERO;
        for x in [12., -4., 6.] {
            h.measure(
                o,
                &quad(
                    DVec3::new(x - 1., -1., -1.),
                    DVec3::new(2., 2., 0.),
                    2. * DVec3::Z,
                    "STWALL",
                ),
                20.,
                false,
            );
        }
        h.measure(
            o,
            &quad(DVec3::new(-1., -1., 5.), 2. * DVec3::X, 2. * DVec3::Y, "FLOOR"),
            5.,
            false,
        );
        h.measure(
            o,
            &quad(DVec3::new(3., 1., -1.), 2. * DVec3::X, 2. * DVec3::Z, "WALL"),
            10.,
            false,
        );
        let x = h.x.unwrap();
        assert_eq!(x.direction, DVec3::NEG_X);
        assert!((x.distance_mm - 4.).abs() < 1e-4);
        assert!(h.y.is_none());
        assert_eq!(h.z.unwrap().hit_point, 5. * DVec3::Z);
    }
    #[test]
    fn highest_disc_uses_world_z() {
        let candidates = [-3., 1., -2.]
            .into_iter()
            .map(|z| location(RefNo::new(1, 2), DVec3::Z * z, "disc.center", SupportType::S1))
            .collect();
        assert_eq!(highest(candidates).unwrap().anchor_point, DVec3::Z);
        let vertices: Vec<_> = (0..16)
            .map(|i| {
                let (s, c) = (i as f64 * std::f64::consts::TAU / 16.).sin_cos();
                [s + 4., c, 42.]
            })
            .collect();
        assert!(
            circular_center(&vertices, true)
                .unwrap()
                .distance(DVec3::new(4., 0., 42.))
                < 1e-6
        );
        assert!(circular_center(&vertices[..4], true).is_none());
    }
    #[test]
    fn contact_requires_real_overlap_not_aabb() {
        let a = quad(DVec3::ZERO, DVec3::new(10., 10., 0.), DVec3::Z, "PANE");
        let b = quad(DVec3::X * 4., DVec3::new(10., 10., 0.), DVec3::Z, "SCTN");
        assert!(geometry::contact(&a, &b, 1.).unwrap().is_none());
        assert!(geometry::contact(&a, &b, 3.).unwrap().is_some());
        let c = quad(DVec3::new(0., 1., 0.), DVec3::new(1., -1., 0.), DVec3::Z, "SCTN");
        assert!(geometry::contact(&a, &c, 0.01).unwrap().is_some());
    }

    #[test]
    fn ray_through_opening_reaches_farther_surface() {
        // 同一网格的两块面之间空出一道贯通缝，包围盒覆盖射线。
        let mut verts = Vec::new();
        let mut triangles = Vec::new();
        for y in [-3.0_f32, 1.0] {
            let start = verts.len() as u32;
            for (dy, z) in [(0.0, -3.0), (2.0, -3.0), (2.0, 3.0), (0.0, 3.0)] {
                verts.push(Point::new(4.0, y + dy, z));
            }
            triangles.push([start, start + 1, start + 2]);
            triangles.push([start, start + 2, start + 3]);
        }
        let mut wall = quad(DVec3::X * 4., DVec3::Y, DVec3::Z, "WALL");
        wall.mesh = Arc::new(TriMesh::with_flags(verts, triangles, TriMeshFlags::empty()));
        let mut axes = AxisDistances::default();
        axes.measure(DVec3::ZERO, &wall, 30., false);
        assert!(axes.x.is_none());
        let behind = quad(DVec3::new(12., -1., -1.), 3. * DVec3::Y, 3. * DVec3::Z, "WALL");
        axes.measure(DVec3::ZERO, &behind, 30., false);
        assert!((axes.x.unwrap().distance_mm - 12.).abs() < 1e-4);
    }

    #[test]
    fn regular_hexagon_without_arcs_is_not_a_round_plate() {
        let points: Vec<_> = (0..6)
            .map(|i| {
                let a = i as f64 * std::f64::consts::TAU / 6.;
                [100. * a.cos(), 100. * a.sin(), 0.]
            })
            .collect();
        assert!(circular_center(&points, false).is_none());
        assert!(!is_plate(16., 60.));
    }
}
