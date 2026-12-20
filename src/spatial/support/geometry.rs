use super::*;
use aios_surface_clearance::{LeafMesh, SurfaceClearanceOptions, surface_clearance};
use e3d_model::elmodl::{Modeled, model_element};
use parry3d::{
    math::{Point, Vector},
    query::{PointQuery, Ray, RayCast},
    shape::TriMesh,
};

/// 直接从所钉设计库构造世界系实体，保留布尔扣孔。不能把当前发布的网格套到历史会话。
pub(super) fn surface(ctx: &mut Context<'_>, el: &DbElement) -> Result<Arc<LeafMesh>, String> {
    if let Some(cached) = ctx.meshes.get(&el.refno()) {
        return cached.clone();
    }
    let result = build_surface(ctx, el).map(Arc::new);
    if result.is_err() {
        ctx.incomplete.insert(el.refno());
    }
    ctx.meshes.insert(el.refno(), result.clone());
    result
}

fn build_surface(ctx: &mut Context<'_>, el: &DbElement) -> Result<LeafMesh, String> {
    let id = el.refno();
    let noun = host::noun_of(el).map_err(|_| format!("无法读取 {id} 类型"))?;
    let category = e3d_model::category::element_category(el, e3d_model::classify(&noun))
        .map_err(|_| format!("无法解析 {id} 分类"))?;
    let mesh = match model_element(el, category) {
        Ok(Modeled::Solid(s)) => {
            // 无几何的连接节点、受显示级别过滤的负体也会记入跳过清单。
            // 仍可使用同版最终实体，涉及开孔的结果同时报告覆盖范围。
            let skipped = s
                .negatives_skipped
                .iter()
                .filter(|v| !matches!(v.noun.as_str(), "PJOI" | "SUBJ" | "SJOI"))
                .count();
            if skipped != 0 {
                ctx.incomplete.insert(id);
                ctx.missing(format!(
                    "{noun} {id} 有 {skipped} 个负体未参与切削，按当前表现级实体计算"
                ));
            }
            s.mesh()
        }
        _ => return Err(format!("{noun} {id} 无法构造实体网格")),
    };
    let verts: Vec<_> = mesh
        .vertices
        .into_iter()
        .map(|[x, y, z]| Point::new(x as f32, y as f32, z as f32))
        .collect();
    let idx: Vec<_> = mesh.indices.as_chunks::<3>().0.to_vec();
    if idx.is_empty() || !verts.iter().all(|v| v.coords.iter().all(|x| x.is_finite())) {
        return Err(format!("{noun} {id} 网格无效"));
    }
    let mesh = TriMesh::with_flags(verts, idx, parry3d::shape::TriMeshFlags::empty());
    Ok(LeafMesh {
        refno: wire_refno(id),
        key: wire_refno(id),
        noun,
        mesh: Arc::new(mesh),
        model_sesno: el.db_set().pinned_sesno(el.db_no()).map(i64::from),
    })
}

pub(super) fn contact(a: &LeafMesh, b: &LeafMesh, tolerance: f64) -> Result<Option<(f64, bool)>, Error> {
    let outcome = surface_clearance(
        std::slice::from_ref(a),
        std::slice::from_ref(b),
        SurfaceClearanceOptions {
            perpendicular: false,
            max_distance: tolerance as f32,
        },
    );
    if !outcome.warnings.is_empty() {
        return Err(Error::Invalid(format!("{} 与 {} 接触计算失败", a.refno, b.refno)));
    }
    Ok(outcome.hit.map(|hit| (hit.distance.into(), hit.intersects)))
}
fn point(p: DVec3) -> Point<f32> {
    Point::new(p.x as f32, p.y as f32, p.z as f32)
}
pub(super) fn point_distance(mesh: &LeafMesh, p: DVec3) -> f32 {
    mesh.mesh.distance_to_local_point(&point(p), false)
}
pub(super) fn ray_distance(mesh: &TriMesh, p: DVec3, dir: DVec3, radius: f64) -> Option<f64> {
    let ray = Ray::new(point(p), Vector::new(dir.x as f32, dir.y as f32, dir.z as f32));
    mesh.cast_local_ray(&ray, radius as f32, false)
        .map(f64::from)
        .filter(|t| *t >= 0. && *t <= radius)
}
pub(super) fn projection(p: DVec3, start: DVec3, end: DVec3) -> Option<(f64, DVec3)> {
    let ab = end - start;
    let t = (p - start).dot(ab) / ab.length_squared();
    t.is_finite().then(|| (t, start + ab * t))
}

/// 穿板时沿型钢轴找实际板面交点。偏心/部分覆盖时用几何最近点，不能把相交盒中心当接触点。
pub(super) fn section_witness(
    panel: &LeafMesh,
    steel: &LeafMesh,
    start: DVec3,
    end: DVec3,
    gap: f64,
    intersects: bool,
) -> Option<DVec3> {
    let dir = (end - start).try_normalize()?;
    if intersects && let Some(t) = ray_distance(&panel.mesh, start, dir, start.distance(end) + 0.001) {
        return Some(start + t * dir);
    }
    let mut best = None;
    for v in steel.mesh.vertices() {
        let foot = panel.mesh.project_local_point(v, false).point;
        let dist = (foot - v).norm() as f64;
        if dist <= gap + 0.002 && best.as_ref().is_none_or(|(prev, _)| dist < *prev) {
            best = Some((dist, DVec3::new(foot.x as f64, foot.y as f64, foot.z as f64)));
        }
    }
    best.map(|(_, p)| p)
}
