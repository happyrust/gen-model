//! 连通闭壳之间若任意表面三角形都严格分离，绕数在另一表面上为常量。
//! 双向检查可排除构件包住房间以及凹槽导致的包围盒误判。
use super::*;

pub(super) fn connected(edges: &BTreeMap<(usize, usize), [u32; 2]>, vertices: usize) -> bool {
    let mut parent: Vec<_> = (0..vertices).collect();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while i != parent[i] {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    for &(a, b) in edges.keys() {
        let i = root(&mut parent, a);
        let j = root(&mut parent, b);
        parent[i] = j;
    }
    let first = root(&mut parent, 0);
    (1..vertices).all(|i| root(&mut parent, i) == first)
}

fn separated(a: [V; 3], b: [V; 3]) -> bool {
    let origin = a[0];
    let a = a.map(|p| p - origin);
    let b = b.map(|p| p - origin);
    let edges = |t: [V; 3]| [t[1] - t[0], t[2] - t[1], t[0] - t[2]];
    let (u, v) = (edges(a), edges(b));
    let (m, n) = (u[0].cross(u[1]), v[0].cross(v[1]));
    let scale = a
        .iter()
        .chain(&b)
        .map(|p| p.abs().max_element())
        .fold(0., f64::max);
    let gap = |axis: V| {
        let margin = 128. * f64::EPSILON * scale * axis.abs().max_element();
        let project = |t: [V; 3]| {
            let [x, y, z] = t.map(|p| axis.dot(p));
            (x.min(y).min(z), x.max(y).max(z))
        };
        let (lo, hi) = project(a);
        let (l, h) = project(b);
        hi + margin < l || h + margin < lo
    };
    gap(m)
        || gap(n)
        || u.iter()
            .any(|e| gap(m.cross(*e)) || v.iter().any(|f| gap(e.cross(*f))))
        || v.iter().any(|e| gap(n.cross(*e)))
}

fn inside(a: &Solid, b: &Solid, deadline: Instant) -> Option<bool> {
    if !a.bounds.overlaps(b.bounds) {
        return Some(false);
    }
    if !a.connected || !b.connected {
        return None;
    }
    for (face, bb) in &b.triangles {
        if !a.bounds.overlaps(*bb) {
            continue;
        }
        if Instant::now() >= deadline {
            return None;
        }
        for (other, box_) in &a.triangles {
            if bb.overlaps(*box_) && !separated(*face, *other) {
                return None;
            }
        }
    }
    let sample = |s: &Solid, other: &Solid| {
        let p = s.triangles[0].0[0];
        other.cell(Bounds(p, p))
    };
    match (sample(a, b)?, sample(b, a)?) {
        (value, false) => Some(value),
        _ => None,
    }
}

pub(super) fn fraction(parts: &[Solid], room: &[Solid], deadline: Instant) -> Option<f64> {
    let mut previous = None;
    for a in parts {
        let mut result = Some(false);
        for b in room {
            match inside(a, b, deadline) {
                Some(true) => {
                    result = Some(true);
                    break;
                }
                None => result = None,
                _ => {}
            }
        }
        let state = result?;
        if previous.is_some_and(|v| v != state) {
            return None;
        }
        previous = Some(state);
    }
    previous.map(|v| if v { 1. } else { 0. })
}

#[test]
fn overlapping_boxes_do_not_imply_surface_intersection() {
    use crate::room::model::box_mesh_for_test;
    use glam::Vec3;
    let mesh = box_mesh_for_test(Vec3::splat(-1.), Vec3::ONE);
    let room = Solid::build(&mesh, DMat4::from_rotation_z(std::f64::consts::FRAC_PI_4)).unwrap();
    let part = |x, y| {
        Solid::build(
            &mesh,
            DMat4::from_translation(V::new(x, y, 0.)) * DMat4::from_scale(V::splat(0.1)),
        )
        .unwrap()
    };
    let end = Instant::now() + std::time::Duration::from_secs(1);
    let outside = part(1., 1.);
    assert!(outside.bounds.overlaps(room.bounds));
    assert_eq!(inside(&outside, &room, end), Some(false));
    let inner = part(0., 0.);
    assert_eq!(inside(&inner, &room, end), Some(true));
    assert_eq!(inside(&room, &inner, end), None);
    assert_eq!(inside(&part(0.7, 0.7), &room, end), None);
    assert_eq!(inside(&room, &room, end), None);
}
