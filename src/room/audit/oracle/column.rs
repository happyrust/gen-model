//! 对两个有向闭壳沿坐标轴积分。每个非竖直三角形在其投影内贡献
//! sign(n.z) * [z < height(x,y)]。两个指示函数的乘积沿柱积分，
//! 得到投影交集上较低的高度。高度差沿直线换号，拆成两片后均为仿射函数。
use super::*;
use glam::DVec2 as P;

#[derive(Clone, Copy)]
struct Face {
    xy: [P; 3],
    low: P,
    high: P,
    z: f64,
    slope: P,
    sign: f64,
}

impl Face {
    fn project(face: [V; 3], axis: usize, origin: V, orientation: f64) -> Option<Self> {
        let [a, b, c] = face.map(|v| {
            let v = v - origin;
            V::new(v[(axis + 1) % 3], v[(axis + 2) % 3], v[axis])
        });
        let normal = (b - a).cross(c - a);
        if normal.z == 0. {
            return None;
        }
        let mut xy = [a.truncate(), b.truncate(), c.truncate()];
        if normal.z < 0. {
            xy.swap(1, 2);
        }
        Some(Self {
            xy,
            low: xy[0].min(xy[1]).min(xy[2]),
            high: xy[0].max(xy[1]).max(xy[2]),
            z: a.z,
            slope: -normal.truncate() / normal.z,
            sign: normal.z.signum() * orientation,
        })
    }
    fn height(&self, p: P) -> f64 {
        self.z + self.slope.dot(p - self.xy[0])
    }
}

fn clip(poly: &[P], distance: impl Fn(P) -> f64, out: &mut Vec<P>) {
    out.clear();
    let Some(&last) = poly.last() else { return };
    let mut a = last;
    let mut x = distance(a);
    for &b in poly {
        let y = distance(b);
        if x < 0. && y > 0. || x > 0. && y < 0. {
            out.push(a + (b - a) * (x / (x - y)));
        }
        if y >= 0. {
            out.push(b);
        }
        a = b;
        x = y;
    }
}

#[derive(Default)]
struct Integral {
    value: f64,
    magnitude: f64,
    area: f64,
}
impl Integral {
    fn add(&mut self, poly: &[P], f: &Face, sign: f64) {
        if poly.len() < 3 {
            return;
        }
        let a = poly[0];
        for edge in poly[1..].windows(2) {
            let (b, c) = (edge[0], edge[1]);
            let area = (b - a).perp_dot(c - a) * 0.5;
            let volume = area * (f.height(a) + f.height(b) + f.height(c)) / 3.;
            self.value += sign * volume;
            self.magnitude += volume.abs();
            self.area += sign * area;
        }
    }
}

// 对相互遮盖的分片用容斥。每加入一个闭壳，裁到共同的投影多边形，
// 再按两块面的高度顺序一分为二，继续对较低的面做有向积分。
fn intersect_faces(
    poly: &[P],
    low: &Face,
    sign: f64,
    sets: &[Vec<Face>],
    sum: &mut Integral,
    deadline: Instant,
) -> Option<()> {
    let Some((faces, tail)) = sets.split_first() else {
        sum.add(poly, low, sign);
        return Some(());
    };
    let mut min = poly[0];
    let mut max = poly[0];
    for &v in poly {
        min = min.min(v);
        max = max.max(v);
    }
    if !min.cmplt(max).all() {
        return Some(());
    }
    let mut cut = Vec::with_capacity(10);
    let mut next = Vec::with_capacity(10);
    for face in faces {
        if !min.cmplt(face.high).all() || !face.low.cmplt(max).all() {
            continue;
        }
        if Instant::now() >= deadline {
            return None;
        }
        cut.clear();
        cut.extend_from_slice(poly);
        for i in 0..3 {
            let p = face.xy[i];
            let d = face.xy[(i + 1) % 3] - p;
            clip(&cut, |v| d.perp_dot(v - p), &mut next);
            std::mem::swap(&mut cut, &mut next);
            if cut.len() < 3 {
                break;
            }
        }
        if cut.len() < 3 {
            continue;
        }
        let sign = sign * face.sign;
        let gap = |p| face.height(p) - low.height(p);
        if cut.iter().all(|&p| gap(p) >= 0.) {
            intersect_faces(&cut, low, sign, tail, sum, deadline)?;
        } else if cut.iter().all(|&p| gap(p) <= 0.) {
            intersect_faces(&cut, face, sign, tail, sum, deadline)?;
        } else {
            clip(&cut, gap, &mut next);
            if next.len() >= 3 {
                intersect_faces(&next, low, sign, tail, sum, deadline)?;
            }
            clip(&cut, |p| -gap(p), &mut next);
            if next.len() >= 3 {
                intersect_faces(&next, face, sign, tail, sum, deadline)?;
            }
        }
    }
    Some(())
}

fn intersection(solids: &[&Solid], axis: usize, reference: f64, deadline: Instant) -> Option<f64> {
    let first = solids[0];
    let mut bounds = first.bounds;
    for s in &solids[1..] {
        bounds.0 = bounds.0.max(s.bounds.0);
        bounds.1 = bounds.1.min(s.bounds.1);
    }
    if !bounds.0.cmplt(bounds.1).all() {
        return Some(0.);
    }
    if solids.len() == 1 {
        return Some(first.signed.abs());
    }
    let origin = bounds.center();
    let sets: Vec<Vec<Face>> = solids
        .iter()
        .map(|s| {
            s.triangles
                .iter()
                .filter(|(_, bb)| {
                    (0..3).all(|j| j == axis || bb.0[j] < bounds.1[j] && bb.1[j] > bounds.0[j])
                })
                .filter_map(|&(f, _)| Face::project(f, axis, origin, s.signed.signum()))
                .collect()
        })
        .collect();
    let mut sum = Integral::default();
    for face in &sets[0] {
        intersect_faces(&face.xy, face, face.sign, &sets[1..], &mut sum, deadline)?;
    }
    if !sum.value.is_finite()
        || !sum.magnitude.is_finite()
        || sum.magnitude > reference * 1e8
        || sum.area.abs() * (bounds.1 - bounds.0).max_element() > reference * 1e-7
        || sum.value < -reference * 1e-8
    {
        return None;
    }
    Some(sum.value.max(0.))
}

fn union_ratio(parts: &[Solid], rooms: &[Solid], axis: usize, deadline: Instant) -> Option<f64> {
    let reference = parts.iter().map(|s| s.signed.abs()).sum::<f64>();
    let mut total = 0.;
    let mut shared = 0.;
    for mask in 1usize..(1 << parts.len()) {
        if Instant::now() >= deadline {
            return None;
        }
        let mut solids: Vec<&Solid> = parts
            .iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, s)| s)
            .collect();
        let n = solids.len();
        let sign = if n % 2 == 1 { 1. } else { -1. };
        let volume = intersection(&solids, axis, reference, deadline)?;
        total += sign * volume;
        if volume == 0. {
            continue;
        }
        for group in 1usize..(1 << rooms.len()) {
            solids.truncate(n);
            solids.extend(
                rooms
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| group & (1 << i) != 0)
                    .map(|(_, s)| s),
            );
            let v = intersection(&solids, axis, reference, deadline)?;
            shared += if group.count_ones() % 2 == 1 {
                sign * v
            } else {
                -sign * v
            };
        }
    }
    let f = shared / total;
    (total > 0. && f.is_finite() && (-1e-8..=1.00000001).contains(&f)).then(|| f.clamp(0., 1.))
}

pub(super) fn fraction(parts: &[Solid], rooms: &[Solid], deadline: Instant) -> Option<f64> {
    if Instant::now() >= deadline {
        return None;
    }
    // 容斥展开的项数按两侧分片总数指数增长，超出上限交回保守细分。
    if parts.is_empty() || rooms.is_empty() || parts.len() + rooms.len() > 9 {
        return None;
    }
    let mut values: Vec<f64> = Vec::new();
    for axis in [2, 0, 1] {
        if let Some(f) = union_ratio(parts, rooms, axis, deadline) {
            if Instant::now() >= deadline {
                return None;
            }
            for &old in &values {
                if (f - old).abs() <= 1e-7 && f.min(old) > 1e-9 {
                    return Some((f + old) * 0.5);
                }
            }
            values.push(f);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::model::box_mesh_for_test;
    use glam::Vec3;
    fn part(lo: f32, hi: f32, m: DMat4) -> Solid {
        Solid::build(
            &box_mesh_for_test(Vec3::new(lo, 0., 0.), Vec3::new(hi, 1., 1.)),
            m,
        )
        .unwrap()
    }

    #[test]
    fn union_counts_overlapping_tubes_and_panels_once() {
        for m in [
            DMat4::IDENTITY,
            DMat4::from_translation(V::splat(20000.))
                * DMat4::from_rotation_z(0.33)
                * DMat4::from_rotation_x(-0.7),
        ] {
            let mut pieces = [part(0., 6., m), part(4., 10., m)];
            let mut rooms = [part(1., 4., m), part(3., 8., m)];
            for _ in 0..2 {
                let end = Instant::now() + std::time::Duration::from_secs(1);
                let f = fraction(&pieces, &rooms, end).unwrap();
                assert!((f - 0.7).abs() < 1e-7, "{f}");
                pieces.reverse();
                rooms.reverse();
            }
            assert!(fraction(&pieces, &rooms, Instant::now()).is_none());
        }
    }

    #[test]
    fn sloped_cut_survives_translation_and_mirroring() {
        let m = DMat4::from_translation(V::new(47000., -8300., 900.))
            * DMat4::from_rotation_y(-0.8)
            * DMat4::from_scale(V::new(-1., 1., 1.));
        let a = part(0., 4., m);
        let b = part(1., 5., m);
        let end = Instant::now() + std::time::Duration::from_secs(1);
        assert!((fraction(&[a], &[b], end).unwrap() - 0.75).abs() < 1e-8);
    }
}
