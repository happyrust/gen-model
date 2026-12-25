//! 房间为 Z 向直柱体且构件位于顶底之间时，构件与柱体之交的体积等于构件表面在顶盖投影内对 (z - o) n_z 的面积分。
//! 侧面 n_z = 0 不贡献；构件闭合使原点 o 的取值相消，因此用顶、底两个原点交叉校验。
use super::*;
use glam::DVec2 as P;

type Cap = ([P; 3], P, P);

fn ccw(t: [P; 3]) -> Option<([P; 3], f64)> {
    let s = (t[1] - t[0]).perp_dot(t[2] - t[0]);
    if s > 0. {
        Some((t, 1.))
    } else if s < 0. {
        Some(([t[0], t[2], t[1]], -1.))
    } else {
        None
    }
}

fn clip(mut poly: Vec<P>, cap: &[P; 3]) -> Vec<P> {
    for i in 0..3 {
        let (s, e) = (cap[i], cap[(i + 1) % 3]);
        let d = |p: P| (e - s).perp_dot(p - s);
        let Some(&last) = poly.last() else {
            break;
        };
        let mut out = Vec::new();
        let mut a = last;
        for &b in &poly {
            let (x, y) = (d(a), d(b));
            if (x < 0. && y > 0.) || (x > 0. && y < 0.) {
                out.push(a + (b - a) * (x / (x - y)));
            }
            if y >= 0. {
                out.push(b);
            }
            a = b;
        }
        poly = out;
    }
    poly
}

fn separated(a: &[P; 3], b: &[P; 3]) -> bool {
    (0..3).any(|i| {
        let edge = a[(i + 1) % 3] - a[i];
        b.iter().all(|&v| edge.perp_dot(v - a[i]) <= 0.)
    })
}

// 闭合有向网格的侧面全为竖直面时，柱内任一点的绕数等于覆盖其投影的顶盖三角形个数；顶盖两两内部不交才保证绕数为 0 或 1。
fn caps(b: &Solid, deadline: Instant) -> Option<Vec<Cap>> {
    let (lo, hi) = (b.bounds.0.z, b.bounds.1.z);
    let mut top: Vec<Cap> = Vec::new();
    for ([x, y, z], _) in &b.triangles {
        let zs = [x.z, y.z, z.z];
        if !zs.iter().all(|&v| v == lo || v == hi) {
            return None;
        }
        let nz = (*y - *x).cross(*z - *x).z * b.signed.signum();
        if nz == 0. {
            continue;
        }
        if zs.iter().any(|&v| v != zs[0]) || (zs[0] == hi) != (nz > 0.) {
            return None;
        }
        if zs[0] == hi {
            let t = ccw([x.truncate(), y.truncate(), z.truncate()])?.0;
            top.push((t, t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2])));
        }
    }
    for (i, (t, l, h)) in top.iter().enumerate() {
        if Instant::now() >= deadline {
            return None;
        }
        for (u, m, k) in &top[..i] {
            if l.cmplt(*k).all() && m.cmplt(*h).all() && !separated(t, u) && !separated(u, t) {
                return None;
            }
        }
    }
    (!top.is_empty()).then_some(top)
}

pub(super) fn integrate(part: &Solid, b: &Solid, deadline: Instant) -> Option<f64> {
    let (lo, hi) = (b.bounds.0.z, b.bounds.1.z);
    if part.bounds.0.z < lo || part.bounds.1.z > hi || Instant::now() >= deadline {
        return None;
    }
    let top = caps(b, deadline)?;
    if top.len() * part.triangles.len() > 300_000 {
        return None;
    }
    let (mut sums, mut magnitude) = ([0.; 2], 0.);
    for ([a, p, q], bb) in &part.triangles {
        if Instant::now() >= deadline {
            return None;
        }
        let Some((t, sign)) = ccw([a.truncate(), p.truncate(), q.truncate()]) else {
            continue;
        };
        let n = (*p - *a).cross(*q - *a);
        let height = |v: P| a.z - (n.x * (v.x - a.x) + n.y * (v.y - a.y)) / n.z;
        for (cap, l, h) in &top {
            if !(l.cmple(bb.1.truncate()).all() && bb.0.truncate().cmple(*h).all()) {
                continue;
            }
            let poly = clip(t.to_vec(), cap);
            for w in poly.windows(2).skip(1) {
                let s = (w[0] - poly[0]).perp_dot(w[1] - poly[0]) / 2.;
                let mean = (height(poly[0]) + height(w[0]) + height(w[1])) / 3.;
                sums[0] += sign * s * (mean - lo);
                sums[1] += sign * s * (mean - hi);
                magnitude += s.abs() * (hi - lo);
            }
        }
    }
    let [f, g] = sums.map(|v| v * part.signed.signum() / part.signed.abs());
    let total = sums[0].abs().max(sums[1].abs());
    if !f.is_finite()
        || !g.is_finite()
        || (f - g).abs() > 1e-9
        || f <= 1e-9
        || f > 1. + 1e-9
        || total < 1e-10 * magnitude
    {
        return None;
    }
    Some(f.min(1.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::model::box_mesh_for_test;
    use glam::Vec3;

    const L: [[f32; 2]; 6] = [[0., 0.], [2., 0.], [2., 1.], [1., 1.], [1., 2.], [0., 2.]];
    const L_CAPS: [[u32; 3]; 4] = [[3, 4, 5], [3, 5, 0], [3, 0, 1], [3, 1, 2]];

    fn prism(m: DMat4) -> Solid {
        let mut mesh = box_mesh_for_test(Vec3::ZERO, Vec3::ONE);
        let n = L.len() as u32;
        mesh.vertices = [0., 1.]
            .iter()
            .flat_map(|&z| L.iter().map(move |p| Vec3::new(p[0], p[1], z)))
            .collect();
        mesh.indices.clear();
        for c in L_CAPS {
            mesh.indices.extend([c[0], c[2], c[1]]);
            mesh.indices.extend(c.map(|i| i + n));
        }
        for i in 0..n {
            let j = (i + 1) % n;
            mesh.indices.extend([i, j, n + j, i, n + j, n + i]);
        }
        Solid::build(&mesh, m).unwrap()
    }

    fn part(lo: f32, hi: f32, m: DMat4) -> Solid {
        let mesh = box_mesh_for_test(Vec3::new(lo, lo, 0.25), Vec3::new(hi, hi, 0.75));
        Solid::build(&mesh, m).unwrap()
    }

    fn end() -> Instant {
        Instant::now() + std::time::Duration::from_millis(50)
    }

    fn fraction(part: &Solid, room: &[Solid], deadline: Instant) -> Option<f64> {
        integrate(part, single_candidate(part.bounds, room)?, deadline)
    }

    #[test]
    fn concave_prism_partial_flipped_and_sloped() {
        let room = [prism(DMat4::IDENTITY)];
        let mirror = DMat4::from_translation(V::X)
            * DMat4::from_scale(V::new(-1., 1., 1.))
            * DMat4::from_translation(-V::X);
        let mut shear = DMat4::IDENTITY;
        shear.x_axis.z = 0.2;
        shear.w_axis.z = -0.2;
        for m in [DMat4::IDENTITY, mirror, shear] {
            let f = fraction(&part(0.5, 1.5, m), &room, end()).unwrap();
            assert!((f - 0.75).abs() < 1e-12, "{f}");
        }
        let f = fraction(&part(0.1, 0.9, DMat4::IDENTITY), &room, end()).unwrap();
        assert!((f - 1.).abs() < 1e-12);
        let far = prism(DMat4::from_translation(V::X * 10.));
        let f = fraction(
            &part(0.5, 1.5, DMat4::IDENTITY),
            &[far, prism(DMat4::IDENTITY)],
            end(),
        );
        assert!((f.unwrap() - 0.75).abs() < 1e-12);
    }

    #[test]
    fn rejects_unprovable_cases() {
        let p = part(0.5, 1.5, DMat4::IDENTITY);
        let room = prism(DMat4::IDENTITY);
        let twice = [prism(DMat4::IDENTITY), prism(DMat4::IDENTITY)];
        assert!(fraction(&p, &twice, end()).is_none());
        let mut slope = DMat4::IDENTITY;
        slope.x_axis.z = 0.1;
        assert!(fraction(&p, &[prism(slope)], end()).is_none());
        assert!(fraction(&p, &[prism(DMat4::from_rotation_x(0.3))], end()).is_none());
        let raised = part(0.5, 1.5, DMat4::from_translation(V::Z * 0.5));
        assert!(fraction(&raised, std::slice::from_ref(&room), end()).is_none());
        let outside = part(1.2, 1.8, DMat4::IDENTITY);
        assert!(fraction(&outside, std::slice::from_ref(&room), end()).is_none());
        assert!(fraction(&p, &[room], Instant::now()).is_none());
    }
}
