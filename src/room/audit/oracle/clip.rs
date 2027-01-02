//! 用有向四面体分解处理凹构件，凸裁剪体必须通过全部顶点的支撑平面检查。
//! 每个四面体独立裁剪、补盖、计量，最后带符号相加。全过程不依赖布尔内核。
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Plane {
    origin: V,
    normal: V,
}
impl Plane {
    fn distance(self, p: V) -> f64 {
        (p - self.origin).dot(self.normal)
    }
}
pub(super) fn planes(faces: &[([V; 3], Bounds)], sign: f64) -> Option<Vec<Plane>> {
    if faces.len() > 512 {
        return None;
    }
    let mut planes = Vec::new();
    for ([a, b, c], _) in faces {
        let n = (*b - *a).cross(*c - *a).normalize() * sign;
        let plane = Plane {
            origin: *a,
            normal: n,
        };
        if !n.is_finite()
            || faces
                .iter()
                .flat_map(|f| f.0)
                .any(|v| plane.distance(v) > 64. * f64::EPSILON * (v - *a).length())
        {
            return None;
        }
        if !planes
            .iter()
            .any(|p: &Plane| p.normal == n && p.distance(*a) == 0.)
        {
            planes.push(plane);
        }
    }
    Some(planes)
}

fn polygon(face: &[V], plane: Plane, cut: &mut Vec<V>) -> Vec<V> {
    let mut clipped = Vec::new();
    let mut a = *face.last().unwrap();
    for &b in face {
        let (x, y) = (plane.distance(a), plane.distance(b));
        if (x < 0. && y > 0.) || (x > 0. && y < 0.) {
            // 共边两侧以相同端点起算，避免补盖时产生几乎重合的细缝。
            let p = if x < y {
                a + (b - a) * (x / (x - y))
            } else {
                b + (a - b) * (y / (y - x))
            };
            clipped.push(p);
            cut.push(p);
        }
        if y <= 0. {
            clipped.push(b);
        }
        if y == 0. {
            cut.push(b);
        }
        a = b;
    }
    clipped
}

fn center(points: &[V]) -> V {
    let p = points[0];
    p + points.iter().map(|&v| v - p).sum::<V>() / points.len() as f64
}

fn tetra([a, b, c, d]: [V; 4], planes: &[Plane]) -> f64 {
    let mut faces = vec![vec![a, b, c], vec![a, b, d], vec![b, c, d], vec![c, a, d]];
    for &p in planes {
        if faces.iter().flatten().all(|&v| p.distance(v) <= 0.) {
            continue;
        }
        if faces.iter().flatten().all(|&v| p.distance(v) >= 0.) {
            return 0.;
        }
        let mut cut = Vec::new();
        faces = faces
            .iter()
            .map(|f| polygon(f, p, &mut cut))
            .filter(|f| f.len() >= 3)
            .collect();
        cut.sort_by(|a, b| {
            a.x.total_cmp(&b.x)
                .then(a.y.total_cmp(&b.y))
                .then(a.z.total_cmp(&b.z))
        });
        cut.dedup();
        if cut.len() >= 3 {
            let o = center(&cut);
            let u = p.normal.any_orthonormal_vector();
            let v = p.normal.cross(u);
            let angle = |a: V| (a - o).dot(v).atan2((a - o).dot(u));
            cut.sort_by(|a, b| angle(*a).total_cmp(&angle(*b)));
            faces.push(cut);
        }
    }
    let vertices: Vec<_> = faces.iter().flatten().copied().collect();
    if vertices.is_empty() {
        return 0.;
    }
    let o = center(&vertices);
    faces
        .iter()
        .map(|face| {
            face[1..]
                .windows(2)
                .map(|e| (face[0] - o).dot((e[0] - o).cross(e[1] - o)).abs() / 6.)
                .sum::<f64>()
        })
        .sum()
}

// 支撑面使两实体开内部严格分开。裁剪表面三角形能区分共面、共边和共点。
pub(super) fn dimension(a: &Solid, b: &Solid) -> Option<u32> {
    let planes = b.planes.as_ref()?;
    if a.triangles.len() * planes.len() > 200_000 {
        return None;
    }
    if !planes.iter().any(|p| {
        a.triangles
            .iter()
            .flat_map(|f| f.0)
            .all(|v| p.distance(v) >= 0.)
    }) {
        return None;
    }
    let mut dim = 0;
    for (face, bb) in &a.triangles {
        if !bb.overlaps(b.bounds) {
            continue;
        }
        let mut poly = face.to_vec();
        for &plane in planes {
            poly = polygon(&poly, plane, &mut vec![]);
            if poly.is_empty() {
                break;
            }
        }
        if let Some(&o) = poly.first() {
            dim = dim.max(1);
            if let Some(&q) = poly.iter().find(|&&v| v != o) {
                dim = 2;
                if poly
                    .iter()
                    .any(|&v| (v - o).cross(q - o).length_squared() > 0.)
                {
                    return Some(3);
                }
            }
        }
    }
    Some(dim)
}

// 构件盒内若只有一个边界平面，两半开盒各自连通。双侧绕数可排除仅三角形包围盒相交的假切面。
fn local_cut(bounds: Bounds, room: &Solid, deadline: Instant) -> Option<Plane> {
    if Instant::now() >= deadline || !room.connected {
        return None;
    }
    let center = bounds.center();
    let mut faces = room.triangles.iter().filter(|(face, bb)| {
        bounds.overlaps(*bb) && !bounds.separated_from_face(face.map(|v| v - center))
    });
    let ([a, b, c], _) = *faces.next()?;
    let n = (b - a).cross(c - a) * room.signed.signum();
    if !n.is_finite() || n.dot(b - a) != 0. || n.dot(c - a) != 0. {
        return None;
    }
    for ([x, y, z], _) in faces {
        if Instant::now() >= deadline
            || [x, y, z].iter().any(|&&v| n.dot(v - a) != 0.)
            || (*y - *x).cross(*z - *x).dot(n) * room.signed.signum() <= 0.
        {
            return None;
        }
    }
    let positive = n.cmpgt(V::ZERO);
    let inside = V::select(positive, bounds.0, bounds.1);
    let outside = V::select(positive, bounds.1, bounds.0);
    if n.dot(inside - a) >= 0.
        || n.dot(outside - a) <= 0.
        || !room.cell(Bounds(inside, inside))?
        || room.cell(Bounds(outside, outside))?
    {
        return None;
    }
    Some(Plane {
        origin: a,
        normal: n.try_normalize()?,
    })
}

// 局部切面成立时开半盒内无其他表面，内侧半盒整体在实体内；两片同轴反向且内侧区间相接或重叠才覆盖整盒。
fn axis_cut(bounds: Bounds, room: &Solid, deadline: Instant) -> Option<(usize, f64, bool)> {
    let plane = local_cut(bounds, room, deadline)?;
    let axis = (0..3).find(|&i| plane.normal[i] != 0.)?;
    ((0..3).filter(|&i| plane.normal[i] != 0.).count() == 1).then_some((
        axis,
        plane.origin[axis],
        plane.normal[axis] > 0.,
    ))
}

pub(super) fn covers_box(bounds: Bounds, room: &[Solid], deadline: Instant) -> bool {
    let mut hits = Vec::new();
    for solid in room.iter().filter(|s| s.bounds.overlaps(bounds)) {
        if Instant::now() >= deadline {
            return false;
        }
        match solid.cell(bounds) {
            Some(true) => return true,
            Some(false) => {}
            None => hits.push(solid),
        }
    }
    let [a, b] = hits[..] else {
        return false;
    };
    match (axis_cut(bounds, a, deadline), axis_cut(bounds, b, deadline)) {
        (Some((i, x, p)), Some((j, y, q))) if i == j && p != q => {
            let (below, above) = if p { (x, y) } else { (y, x) };
            above <= below
        }
        _ => false,
    }
}

pub(super) fn fraction(a: &Solid, b: &Solid, deadline: Instant) -> Option<f64> {
    let local;
    let (source, planes): (&Solid, &[Plane]) = if let Some(p) = &b.planes {
        (a, p)
    } else if let Some(plane) = local_cut(a.bounds, b, deadline) {
        local = [plane];
        (a, &local)
    } else {
        (b, a.planes.as_ref()?)
    };
    if source.triangles.len() * planes.len() > 300_000 {
        return None;
    }
    // 用两个不同的锥顶复算。大房间裁到小构件时，有向体积相消可能放大舍入误差。
    let center = a.bounds.center();
    let first = measure(source, planes, center, a.signed.abs(), deadline)?;
    let second = measure(
        source,
        planes,
        center + (a.bounds.1 - a.bounds.0) * V::new(0.173, -0.127, 0.219),
        a.signed.abs(),
        deadline,
    )?;
    if (first - second).abs() > 1e-7 || (first == 0.) != (second == 0.) {
        return None;
    }
    Some(first)
}

fn measure(
    source: &Solid,
    planes: &[Plane],
    o: V,
    denominator: f64,
    deadline: Instant,
) -> Option<f64> {
    let mut total = 0.;
    let mut magnitude = 0.;
    for ([x, y, z], _) in &source.triangles {
        if Instant::now() >= deadline {
            return None;
        }
        let det = (*x - o).dot((*y - o).cross(*z - o));
        if det == 0. {
            continue;
        }
        let vol = tetra([o, *x, *y, *z], planes);
        total += det.signum() * vol;
        magnitude += vol;
    }
    let f = total * source.signed.signum() / denominator;
    if !f.is_finite() || !(0.0..=1.000000001).contains(&f) || total.abs() < 1e-10 * magnitude {
        return None;
    }
    Some(f.min(1.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::model::box_mesh_for_test;
    use glam::Vec3;

    #[test]
    fn rotated_mirrored_and_concave_cut() {
        let mesh = box_mesh_for_test(Vec3::splat(-1.), Vec3::ONE);
        let room = Solid::build(
            &box_mesh_for_test(Vec3::new(0., -4., -4.), Vec3::splat(4.)),
            DMat4::IDENTITY,
        )
        .unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(1);
        for x in [1., -1.] {
            let rot = DMat4::from_rotation_z(0.37) * DMat4::from_scale(V::new(x, 1., 1.));
            let part = Solid::build(&mesh, rot).unwrap();
            let f = fraction(&part, &room, deadline).unwrap();
            assert!((f - 0.5).abs() < 1e-10, "{f}");
        }
        // 将上表面中心向下压成凹坑，关于 x=0 对称。
        let mut dent = mesh;
        dent.vertices.push(Vec3::new(0., 0., -0.5));
        dent.indices
            .splice(6..12, [4, 5, 8, 5, 6, 8, 6, 7, 8, 7, 4, 8]);
        let part = Solid::build(&dent, DMat4::IDENTITY).unwrap();
        assert!(part.planes.is_none());
        assert!((fraction(&part, &room, deadline).unwrap() - 0.5).abs() < 1e-10);
    }

    #[test]
    fn local_cut_rejects_multiple_planes_and_bounding_box_only_hits() {
        let mesh = box_mesh_for_test(Vec3::splat(-1.), Vec3::ONE);
        let room = Solid::build(&mesh, DMat4::IDENTITY).unwrap();
        let end = Instant::now() + std::time::Duration::from_secs(1);
        assert!(local_cut(Bounds(V::splat(0.5), V::splat(1.5)), &room, end).is_none());
        assert!(local_cut(Bounds(V::ZERO, V::splat(0.5)), &room, end).is_none());
        let bounds = Bounds(V::splat(-0.5), V::new(2., 0.5, 0.5));
        assert!(local_cut(bounds, &room, end).is_some());
        assert!(local_cut(bounds, &room, Instant::now()).is_none());
    }

    #[test]
    fn two_concave_solids_with_one_local_cut() {
        let mut mesh = box_mesh_for_test(Vec3::splat(-1.), Vec3::ONE);
        mesh.vertices.push(Vec3::new(0., 0., -0.5));
        mesh.indices
            .splice(6..12, [4, 5, 8, 5, 6, 8, 6, 7, 8, 7, 4, 8]);
        let part = Solid::build(&mesh, DMat4::IDENTITY).unwrap();
        let room = Solid::build(
            &mesh,
            DMat4::from_translation(V::new(10., 0., 0.)) * DMat4::from_scale(V::splat(10.)),
        )
        .unwrap();
        assert!(part.planes.is_none() && room.planes.is_none());
        let end = Instant::now() + std::time::Duration::from_millis(50);
        let (lo, hi) = interval(&[part], &[room], end).unwrap();
        assert!((lo - 0.5).abs() < 1e-10 && (hi - 0.5).abs() < 1e-10);
    }

    #[test]
    fn sheared_contact_and_thin_penetration() {
        let mesh = box_mesh_for_test(Vec3::ZERO, Vec3::ONE);
        let mut shear = DMat4::IDENTITY;
        shear.y_axis.x = 0.5;
        let solid = |v| Solid::build(&mesh, shear * DMat4::from_translation(v)).unwrap();
        let part = [solid(V::ZERO)];
        for (offset, expected) in [
            (V::Z, "touch_face"),
            (V::Z + V::Y, "touch_edge"),
            (V::ONE, "touch_point"),
        ] {
            assert_eq!(contact(&part, &[solid(offset)]), Some(expected));
        }
        assert!(contact(&part, &[solid(V::Z * 1.01)]).is_none());
        let other = [solid(V::Z * 0.99999)];
        assert!(contact(&part, &other).is_none());
        let (f, _) = interval(
            &part,
            &other,
            Instant::now() + std::time::Duration::from_secs(1),
        )
        .unwrap();
        assert!((f - 0.00001).abs() < 1e-10, "{f}");
    }

    #[test]
    fn two_pieces_cover_box_only_when_complementary() {
        let piece =
            |lo: Vec3, hi: Vec3| Solid::build(&box_mesh_for_test(lo, hi), DMat4::IDENTITY).unwrap();
        let x = |a: f32, b: f32| piece(Vec3::new(a, -1., -1.), Vec3::new(b, 1., 1.));
        let bounds = Bounds(V::splat(-0.5), V::splat(0.5));
        let end = Instant::now() + std::time::Duration::from_secs(1);
        assert!(covers_box(bounds, &[x(-2., 0.), x(0., 2.)], end));
        assert!(covers_box(bounds, &[x(0., 2.), x(-2., 0.)], end));
        assert!(covers_box(bounds, &[x(-2., 0.), x(-0.2, 2.)], end));
        assert!(!covers_box(bounds, &[x(-2., 0.), x(0.001, 2.)], end));
        assert!(!covers_box(bounds, &[x(-2., 0.), x(-2., 0.)], end));
        let y = piece(Vec3::new(-2., 0., -1.), Vec3::new(2., 1., 1.));
        assert!(!covers_box(bounds, &[x(-2., 0.), y], end));
        assert!(!covers_box(
            bounds,
            &[x(-2., 0.), x(0., 2.)],
            Instant::now()
        ));
        assert!(!covers_box(
            bounds,
            &[x(-2., 0.), x(0., 2.), x(-0.1, 2.)],
            end
        ));
    }
}
