//! 两个闭壳恰在轴向支撑平面相遇时，开内部必定分离。
//! 在该平面上找有严格内点的接触单形，不假设整个房间是凸体。
use super::{Solid, V};

pub(super) fn dimension(a: &Solid, b: &Solid) -> Option<u32> {
    let axis =
        (0..3).find(|&i| a.bounds.1[i] == b.bounds.0[i] || b.bounds.1[i] == a.bounds.0[i])?;
    let level = a.bounds.1[axis].min(b.bounds.1[axis]);
    let extent = |s: &Solid| {
        s.triangles
            .iter()
            .map(|(face, _)| face.iter().filter(|v| v[axis] == level).count())
            .max()
            .unwrap_or(0)
    };
    // 整个交集的维数不可能超过任一边在支撑面上的最大维数。
    let rank = extent(a).min(extent(b));
    if rank == 0 || a.triangles.len().saturating_mul(b.triangles.len()) > 200_000 {
        return None;
    }
    let witness = |part: &Solid, panel: &Solid| {
        part.triangles.iter().any(|(face, bounds)| {
            if !bounds.overlaps(panel.bounds)
                || face.iter().filter(|v| v[axis] == level).count() != rank
            {
                return false;
            }
            panel.triangles.iter().any(|(tri, bb)| {
                bb.overlaps(*bounds)
                    && tri.iter().all(|v| v[axis] == level)
                    && face
                        .iter()
                        .any(|&p| p[axis] == level && strictly_inside(*tri, p, axis))
            })
        })
    };
    (witness(a, b) || witness(b, a)).then_some(rank as u32)
}

// 内点才作证。舍入误差带内的点不推断为接触，留给精确裁剪或待核路径。
fn strictly_inside(t: [V; 3], p: V, k: usize) -> bool {
    let i = (k + 1) % 3;
    let j = (k + 2) % 3;
    let side = |a: V, b: V| {
        let u = b - a;
        let v = p - a;
        let x = u[i] * v[j];
        let y = u[j] * v[i];
        let d = x - y;
        let bound = 32. * f64::EPSILON * (x.abs() + y.abs());
        if d > bound {
            1
        } else if d < -bound {
            -1
        } else {
            0
        }
    };
    let sign = side(t[0], t[1]);
    sign != 0 && sign == side(t[1], t[2]) && sign == side(t[2], t[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::model::box_mesh_for_test;
    use glam::{DMat4, Vec3};
    #[test]
    fn nonconvex_support_requires_a_real_witness_and_no_penetration() {
        // 禁用凸体捷径并使顶面在 x 方向倾斜，只有一条棱位于共用支撑面。
        let make = |rise: f64, slope: f64, offset: f64| {
            let mesh = box_mesh_for_test(Vec3::ZERO, Vec3::ONE);
            let mut m = DMat4::from_translation(V::new(offset, 2., rise));
            m.x_axis.z = -slope;
            let mut s = Solid::build(&mesh, m).unwrap();
            s.planes = None;
            s.cuboid = false;
            s
        };
        let mut room = Solid::build(
            &box_mesh_for_test(Vec3::new(0., 0., 1.), Vec3::new(10., 10., 3.)),
            DMat4::IDENTITY,
        )
        .unwrap();
        room.planes = None;
        room.cuboid = false;
        let edge = make(0., 0.5, 1.);
        let face = make(0., 0., 1.);
        assert_eq!(dimension(&edge, &room), Some(2));
        assert_eq!(dimension(&room, &edge), Some(2));
        assert_eq!(dimension(&face, &room), Some(3));
        for d in [1e-8, -1e-8] {
            assert_eq!(dimension(&make(d, 0., 1.), &room), None);
        }
        assert_eq!(dimension(&make(0., 0., 12.), &room), None);
        let mut tipped = DMat4::from_translation(V::new(1., 3., 0.));
        tipped.x_axis.z = -0.125;
        tipped.y_axis.z = -0.125;
        let point = Solid::build(&box_mesh_for_test(Vec3::ZERO, Vec3::ONE), tipped).unwrap();
        assert_eq!(dimension(&point, &room), Some(1));
        // 第二个实例有体积交叠，不能用第一件的贴面覆盖它。
        assert_eq!(
            super::super::contact(&[face, make(0.1, 0., 1.)], &[room]),
            None
        );
    }
}
