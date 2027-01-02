//! 独立体积区间。仅依赖顶点、三角形索引和变换，不调用生产空间索引、射线或布尔内核。
mod clip;
mod column;
mod prism;
mod surface;
mod support;
use aios_core::shape::pdms_shape::PlantMesh;
use anyhow::{Result, ensure};
use glam::{DMat4, DVec3 as V};
use std::{
    collections::{BTreeMap, VecDeque},
    time::Instant,
};

#[derive(Clone, Copy, Debug)]
pub struct Bounds(pub V, pub V);
impl Bounds {
    pub fn union(self, b: Self) -> Self {
        Self(self.0.min(b.0), self.1.max(b.1))
    }
    pub fn overlaps(self, b: Self) -> bool {
        self.0.cmple(b.1).all() && b.0.cmple(self.1).all()
    }
    fn volume(self) -> f64 {
        (self.1 - self.0).element_product()
    }
    fn center(self) -> V {
        self.0 + (self.1 - self.0) * 0.5
    }

    fn separated_from_face(self, [a, b, c]: [V; 3]) -> bool {
        let half = (self.1 - self.0) * 0.5;
        let separated = |axis: V| {
            let r = axis.abs().dot(half);
            let (x, y, z) = (axis.dot(a), axis.dot(b), axis.dot(c));
            x.min(y).min(z) > r || x.max(y).max(z) < -r
        };
        separated((b - a).cross(c - a))
            || [b - a, c - b, a - c]
                .iter()
                .any(|e| [V::X, V::Y, V::Z].iter().any(|d| separated(e.cross(*d))))
    }
}

pub struct Solid {
    pub bounds: Bounds,
    triangles: Vec<([V; 3], Bounds)>,
    connected: bool,
    cuboid: bool,
    pub(super) signed: f64,
    planes: Option<Vec<clip::Plane>>,
}

impl Solid {
    pub fn build(mesh: &PlantMesh, m: DMat4) -> Result<Self> {
        ensure!(
            m.is_finite() && m.determinant().is_finite() && m.determinant() != 0.,
            "非法变换"
        );
        ensure!(
            mesh.indices.len() >= 12 && mesh.indices.len() % 3 == 0,
            "三角形索引不完整"
        );
        let mut edges = BTreeMap::new();
        let mut triangles = vec![];
        let mut bounds = Bounds(V::splat(f64::INFINITY), V::splat(f64::NEG_INFINITY));
        let mut vertices = BTreeMap::new();
        for ids in mesh.indices.chunks_exact(3) {
            let mut face = [V::ZERO; 3];
            let mut keys = [0; 3];
            for i in 0..3 {
                let v = mesh
                    .vertices
                    .get(ids[i] as usize)
                    .ok_or_else(|| anyhow::anyhow!("非法网格索引"))?;
                let p = m.transform_point3(v.as_dvec3());
                ensure!(p.is_finite(), "非有限坐标");
                face[i] = p;
                let n = vertices.len();
                keys[i] = *vertices
                    .entry(p.to_array().map(|v| if v == 0. { 0 } else { v.to_bits() }))
                    .or_insert(n);
            }
            let [a, b, c] = face;
            ensure!((b - a).cross(c - a).length_squared() > 0., "退化三角形");
            let bb = Bounds(a.min(b).min(c), a.max(b).max(c));
            bounds = bounds.union(bb);
            triangles.push((face, bb));
            for i in 0..3 {
                let (a, b) = (keys[i], keys[(i + 1) % 3]);
                let counts = edges.entry((a.min(b), a.max(b))).or_insert([0u32; 2]);
                counts[usize::from(a < b)] += 1;
            }
        }
        ensure!(
            edges.values().all(|v| *v == [1, 1]),
            "网格开口、方向异常或非流形"
        );
        ensure!(
            bounds.volume().is_finite() && bounds.volume() > 0.,
            "无效包围体积"
        );
        let signed = triangles
            .iter()
            .map(|([a, b, c], _)| (*a - bounds.0).dot((*b - bounds.0).cross(*c - bounds.0)) / 6.)
            .sum::<f64>();
        ensure!(signed.is_finite() && signed != 0., "零体积或无效实体");
        let cuboid = vertices.len() == 8
            && triangles.len() == 12
            && triangles.iter().all(|(_, bb)| {
                (0..3).any(|i| {
                    bb.0[i] == bb.1[i] && (bb.0[i] == bounds.0[i] || bb.0[i] == bounds.1[i])
                })
            })
            && (signed.abs() / bounds.volume() - 1.).abs() < 1e-10;
        Ok(Self {
            connected: surface::connected(&edges, vertices.len()),
            signed,
            planes: clip::planes(&triangles, signed.signum()),
            triangles,
            bounds,
            cuboid,
        })
    }

    // 单元开内部与表面分离时，中心点的绕数代表整个单元。
    fn cell(&self, cell: Bounds) -> Option<bool> {
        if !cell.0.cmplt(self.bounds.1).all() || !self.bounds.0.cmplt(cell.1).all() {
            return Some(false);
        }
        if self.cuboid {
            return (self.bounds.0.cmple(cell.0).all() && self.bounds.1.cmpge(cell.1).all())
                .then_some(true);
        }
        let p = cell.center();
        let has_interior = cell.0.cmplt(cell.1).all();
        let mut angle = 0.;
        for (face, bb) in &self.triangles {
            let [a, b, c] = face.map(|v| v - p);
            // 盒壁上的三角形不切分开内部；零尺寸的绕数采样仍需排除落在表面上的点。
            let candidate = if has_interior {
                cell.0.cmplt(bb.1).all() && bb.0.cmplt(cell.1).all()
            } else {
                cell.overlaps(*bb)
            };
            if candidate && !cell.separated_from_face([a, b, c]) {
                return None;
            }
            let (x, y, z) = (a.length(), b.length(), c.length());
            angle += 2.
                * a.dot(b.cross(c))
                    .atan2(x * y * z + a.dot(b) * z + b.dot(c) * x + c.dot(a) * y);
        }
        let turns = angle.abs() / (4. * std::f64::consts::PI);
        if turns < 1e-7 {
            Some(false)
        } else if (turns - 1.).abs() < 1e-7 {
            Some(true)
        } else {
            None
        }
    }
}

fn occupancy(parts: &[Solid], cell: Bounds) -> Option<bool> {
    let mut result = Some(false);
    for part in parts {
        match part.cell(cell) {
            Some(true) => return Some(true),
            None => result = None,
            _ => {}
        }
    }
    result
}

pub fn bounds(parts: &[Solid]) -> Bounds {
    parts
        .iter()
        .map(|s| s.bounds)
        .reduce(Bounds::union)
        .expect("nonempty solid group")
}

pub fn contact(parts: &[Solid], room: &[Solid]) -> Option<&'static str> {
    let mut dims = None;
    for a in parts {
        for b in room {
            if !a.bounds.overlaps(b.bounds) {
                continue;
            }
            let size = a.bounds.1.min(b.bounds.1) - a.bounds.0.max(b.bounds.0);
            let d = if a.cuboid && b.cuboid {
                size.cmpgt(V::ZERO).bitmask().count_ones()
            } else {
                let n = support::dimension(a, b)
                    .or_else(|| clip::dimension(a, b))
                    .or_else(|| clip::dimension(b, a))?;
                if n == 0 {
                    continue;
                }
                n - 1
            };
            dims = Some(d.max(dims.unwrap_or(0)));
        }
    }
    match dims {
        Some(0) => Some("touch_point"),
        Some(1) => Some("touch_edge"),
        Some(2) => Some("touch_face"),
        _ => None,
    }
}

/// 以包围盒或全壳支撑面证明开内部不交。
pub(super) fn interiors_separated(a: &Solid, b: &Solid) -> bool {
    if !a.bounds.0.cmplt(b.bounds.1).all() || !b.bounds.0.cmplt(a.bounds.1).all() {
        return true;
    }
    // 局部平面在整个壳的支撑侧才可采用，凹壳的单个三角形不能代表整个壳。
    fn support(a: &Solid, b: &Solid) -> bool {
        a.triangles.iter().any(|&([o, p, q], _)| {
            let n = (p - o).cross(q - o) * a.signed.signum();
            let side = |v: V| n.dot(v - o);
            a.triangles.iter().flat_map(|t| t.0).all(|v| side(v) <= 0.)
                && b.triangles.iter().flat_map(|t| t.0).all(|v| side(v) >= 0.)
        })
    }
    support(a, b) || support(b, a)
}

fn additive(parts: &[Solid]) -> bool {
    (2..=128).contains(&parts.len())
        && parts.iter().enumerate().all(|(i, a)| {
            parts[..i]
                .iter()
                .all(|b| !a.bounds.0.cmplt(b.bounds.1).all() || !b.bounds.0.cmplt(a.bounds.1).all())
        })
}

fn single_candidate(bounds: Bounds, room: &[Solid]) -> Option<&Solid> {
    let mut hits = room.iter().filter(|s| s.cell(bounds) != Some(false));
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

pub fn interval(parts: &[Solid], room: &[Solid], deadline: Instant) -> Result<(f64, f64)> {
    ensure!(!parts.is_empty() && !room.is_empty(), "缺少实体");
    let start = bounds(parts);
    if !start.overlaps(bounds(room)) {
        return Ok((0., 0.));
    }
    ensure!(Instant::now() < deadline, "budget_time");
    match occupancy(room, start) {
        Some(true) => return Ok((1., 1.)),
        Some(false) => return Ok((0., 0.)),
        None => {}
    }
    if room.len() > 1 && clip::covers_box(start, room, deadline) {
        return Ok((1., 1.));
    }
    if additive(parts) && parts.iter().all(|s| s.connected) {
        let total = parts.iter().map(|s| s.signed.abs()).sum::<f64>();
        ensure!(total.is_finite() && total > 0., "无效并集体积");
        let (mut lo, mut hi) = (0., 0.);
        for part in parts {
            let (a, b) = interval(std::slice::from_ref(part), room, deadline)?;
            let weight = part.signed.abs() / total;
            lo += a * weight;
            hi += b * weight;
        }
        return Ok((lo.min(1.), hi.min(1.)));
    }
    if additive(room) {
        let (mut lo, mut hi) = (0., 0.);
        for part in room {
            let (a, b) = interval(parts, std::slice::from_ref(part), deadline)?;
            lo += a;
            hi += b;
        }
        ensure!(lo <= 1.000000001 && hi.is_finite(), "房间分片求交体积异常");
        return Ok((lo.min(1.), hi.min(1.)));
    }
    if !parts.iter().chain(room).all(|s| s.cuboid) {
        // 所有实例全在或全不在时，无需分解可能相互覆盖的构件实体。
        let states = parts
            .iter()
            .map(|p| occupancy(room, p.bounds))
            .collect::<Vec<_>>();
        if states.iter().all(|x| *x == Some(true)) {
            return Ok((1., 1.));
        }
        if states.iter().all(|x| *x == Some(false)) {
            return Ok((0., 0.));
        }
        if let Some(f) = surface::fraction(parts, room, deadline) {
            return Ok((f, f));
        }
        // 凹面很多时，裁剪整间房的每个四面体比在共同投影内积分昂贵。
        // 先按投影过滤，保留裁剪作为两个投影无法互证时的后备路径。
        if let Some(f) = column::fraction(parts, room, deadline) {
            return Ok((f, f));
        }
        if let [part] = parts {
            if let Some(target) = single_candidate(start, room) {
                if let Some(f) = clip::fraction(part, target, deadline)
                    .or_else(|| prism::integrate(part, target, deadline))
                {
                    return Ok((f, f));
                }
            }
        }
    }
    let mut queue = VecDeque::from([(start, 0u8)]);
    let (mut total, mut shared, mut pending) = (0., 0., start.volume());
    let mut count = 0;
    while let Some((cell, depth)) = queue.pop_front() {
        count += 1;
        ensure!(count <= 2_000_000, "budget_cells");
        ensure!(depth <= 18, "budget_depth");
        ensure!(Instant::now() < deadline, "budget_time");
        let vol = cell.volume();
        let e = occupancy(parts, cell);
        let r = if e == Some(false) {
            Some(false)
        } else {
            occupancy(room, cell)
        };
        if let (Some(inside), Some(member)) = (e, r) {
            pending = (pending - vol).max(0.);
            if inside {
                total += vol;
                if member {
                    shared += vol;
                }
            }
        } else {
            let mut split = cell.center();
            // 盒体在真实切面细分，避免接触面及极薄穿入被采样误差抹去。
            for axis in 0..3 {
                if let Some(v) = parts
                    .iter()
                    .chain(room)
                    .filter(|p| p.cuboid)
                    .flat_map(|p| [p.bounds.0[axis], p.bounds.1[axis]])
                    .filter(|x| *x > cell.0[axis] && *x < cell.1[axis])
                    .min_by(|a, b| (a - split[axis]).abs().total_cmp(&(b - split[axis]).abs()))
                {
                    split[axis] = v;
                }
            }
            ensure!(queue.len() < 250_000, "budget_queue");
            for i in 0..8 {
                let mut child = cell;
                for axis in 0..3 {
                    if i & (1 << axis) == 0 {
                        child.1[axis] = split[axis]
                    } else {
                        child.0[axis] = split[axis]
                    }
                }
                if child.volume() > 0. {
                    queue.push_back((child, depth + 1))
                }
            }
        }
        if total > 0. {
            if queue.is_empty() {
                pending = 0.;
            }
            let lo = shared / (total + pending);
            let hi = ((shared + pending) / total).min(1.);
            if hi - lo <= 0.0005 && (lo > 0. || pending == 0.) {
                return Ok((lo, hi));
            }
        }
    }
    anyhow::bail!("无法确定构件体积")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cuboid(a: f32, b: f32) -> Solid {
        Solid::build(
            &crate::room::model::box_mesh_for_test(
                glam::Vec3::new(a, 0., 0.),
                glam::Vec3::new(b, 1., 1.),
            ),
            DMat4::IDENTITY,
        )
        .unwrap()
    }
    #[test]
    fn flush_wall_is_not_a_cut_but_a_thin_intrusion_is() {
        use crate::room::model::box_mesh_for_test;
        use glam::Vec3;
        let mut mesh = box_mesh_for_test(Vec3::splat(-1.), Vec3::ONE);
        mesh.vertices.push(Vec3::new(0., 0., 0.5));
        mesh.indices
            .splice(6..12, [4, 5, 8, 5, 6, 8, 6, 7, 8, 7, 4, 8]);
        let room = Solid::build(&mesh, DMat4::IDENTITY).unwrap();
        let cell = |lo| Bounds(V::new(lo, -0.25, -0.25), V::splat(0.25));
        assert_eq!(room.cell(cell(-1.)), Some(true));
        assert_eq!(room.cell(cell(-1. - 1e-12)), None);
        assert_eq!(room.cell(Bounds(V::splat(-0.75), V::splat(0.75))), None);
        assert_eq!(room.cell(Bounds(V::ZERO, V::ZERO)), Some(true));
    }

    #[test]
    fn separated_rotated_parts_are_weighted_by_volume() {
        let mesh = crate::room::model::box_mesh_for_test(
            glam::Vec3::splat(-0.25),
            glam::Vec3::splat(0.25),
        );
        let piece = |x, scale| {
            Solid::build(
                &mesh,
                DMat4::from_translation(V::new(x, 0.5, 0.5))
                    * DMat4::from_rotation_x(0.6)
                    * DMat4::from_scale(V::new(scale, 1., 1.)),
            )
            .unwrap()
        };
        let parts = [piece(0.5, 1.), piece(7., 9.)];
        let end = Instant::now() + std::time::Duration::from_secs(1);
        let (a, b) = interval(&parts, &[cuboid(4., 10.)], end).unwrap();
        assert!((a - 0.9).abs() < 1e-10 && (b - a).abs() < 1e-10);
        let (a, b) = interval(&parts, &[cuboid(0., 1.), cuboid(4., 10.)], end).unwrap();
        assert!((a - 1.).abs() < 1e-10 && (b - a).abs() < 1e-10);
    }
    #[test]
    fn union_does_not_double_count_and_boundary_is_separate() {
        let e = [cuboid(0., 6.), cuboid(4., 10.)];
        let room = [cuboid(0., 3.), cuboid(2., 6.)];
        let until = Instant::now() + std::time::Duration::from_secs(1);
        let (lo, hi) = interval(&e, &room, until).unwrap();
        assert!((lo - 0.6).abs() < 1e-10 && (hi - lo).abs() < 1e-10);
        assert_eq!(contact(&e, &[cuboid(10., 20.)]), Some("touch_face"));
        assert_eq!(contact(&e, &[cuboid(9.999, 20.)]), None);
        assert!(interval(&e, &room, Instant::now()).is_err());
    }
}

/// 只使用从网格重建的世界盒，候选搜索独立于生产索引。
pub struct Index {
    bounds: Bounds,
    children: Option<Box<[Index; 2]>>,
    leaves: Vec<(String, Bounds)>,
}
impl Index {
    pub fn build(mut cells: Vec<(String, Bounds)>) -> Option<Self> {
        let bounds = cells.iter().map(|e| e.1).reduce(Bounds::union)?;
        let children = if cells.len() <= 8 {
            None
        } else {
            let extent = bounds.1 - bounds.0;
            let axis = (0..3)
                .max_by(|&a, &b| extent[a].total_cmp(&extent[b]))
                .unwrap();
            cells.sort_by(|a, b| a.1.center()[axis].total_cmp(&b.1.center()[axis]));
            let right = cells.split_off(cells.len() / 2);
            Some(Box::new([
                Self::build(std::mem::take(&mut cells))?,
                Self::build(right)?,
            ]))
        };
        Some(Self {
            bounds,
            children,
            leaves: cells,
        })
    }

    pub fn query<'a>(&'a self, bb: Bounds, rooms: &mut std::collections::BTreeSet<&'a str>) {
        if !self.bounds.overlaps(bb) {
            return;
        }
        if let Some(children) = &self.children {
            for c in children.iter() {
                c.query(bb, rooms);
            }
        } else {
            for (key, bounds) in &self.leaves {
                if bounds.overlaps(bb) {
                    rooms.insert(key.as_str());
                }
            }
        }
    }
}

pub fn strength(box_: Bounds, room: &[Solid]) -> (u8, f64) {
    let mut count = 0;
    for i in 0..8 {
        let p = V::from_array(std::array::from_fn(|j| {
            if i & (1 << j) == 0 {
                box_.0[j]
            } else {
                box_.1[j]
            }
        }));
        let e = V::splat(1e-7);
        if occupancy(room, Bounds(p - e, p + e)) == Some(true) {
            count += 1;
        }
    }
    (count, box_.center().distance(bounds(room).center()))
}

#[test]
fn index_matches_exhaustive_including_exact_contact() {
    let cells = (0..45)
        .map(|i| {
            (
                i.to_string(),
                Bounds(V::splat(i as f64), V::splat(i as f64 + 1.)),
            )
        })
        .collect::<Vec<_>>();
    let tree = Index::build(cells.clone()).unwrap();
    for i in -1..49 {
        let bb = Bounds(V::splat(i as f64), V::splat(i as f64 + 2.));
        let mut result = std::collections::BTreeSet::new();
        tree.query(bb, &mut result);
        assert_eq!(
            result,
            cells
                .iter()
                .filter(|(_, b)| b.overlaps(bb))
                .map(|(r, _)| r.as_str())
                .collect::<std::collections::BTreeSet<_>>()
        );
    }
}

#[test]
fn edge_point_gap_containment_invalid_mesh_and_large_coordinates() {
    use crate::room::model::box_mesh_for_test;
    use glam::Vec3;
    let mut mesh = box_mesh_for_test(Vec3::ZERO, Vec3::ONE);
    let offset = V::splat(1e8);
    let translated = |v: V| Solid::build(&mesh, DMat4::from_translation(offset + v)).unwrap();
    let base = [translated(V::ZERO)];
    assert_eq!(contact(&base, &[translated(V::ONE)]), Some("touch_point"));
    assert_eq!(
        contact(&base, &[translated(V::X + V::Y)]),
        Some("touch_edge")
    );
    assert_eq!(contact(&base, &[translated(V::X * 1.01)]), None);
    let deadline = Instant::now() + std::time::Duration::from_secs(1);
    let (lo, hi) = interval(&base, &[translated(V::X * 0.5)], deadline).unwrap();
    assert_eq!((lo, hi), (0.5, 0.5));
    assert_eq!(interval(&base, &base, deadline).unwrap(), (1., 1.));
    assert!(Solid::build(&mesh, DMat4::ZERO).is_err());
    mesh.indices.truncate(33);
    assert!(Solid::build(&mesh, DMat4::IDENTITY).is_err());
    mesh.indices[0] = u32::MAX;
    assert!(Solid::build(&mesh, DMat4::IDENTITY).is_err());
}

#[test]
fn exhausted_time_is_distinct_from_subdivision_limits() {
    let mesh = crate::room::model::box_mesh_for_test(glam::Vec3::ZERO, glam::Vec3::ONE);
    let parts = [Solid::build(&mesh, DMat4::IDENTITY).unwrap()];
    assert_eq!(
        interval(&parts, &parts, Instant::now())
            .unwrap_err()
            .to_string(),
        "budget_time"
    );
}
