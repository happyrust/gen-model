//! 坐标相同的渲染顶点会在回焊时合并。只有原实体中可区分的两对共棱才能重划。
//! 优先换共面对角线，否则沿原棱细分或消除折叠面中的反向重叠区域。
use super::{PlantMesh, closed_surface};
use glam::{DVec3, Vec3};
use std::collections::{BTreeMap, BTreeSet};

type Point = [u32; 3];
fn key(p: Vec3) -> Point {
    p.to_array().map(|v| if v == 0. { 0 } else { v.to_bits() })
}
fn edge(a: Vec3, b: Vec3) -> (Point, Point) {
    let (a, b) = (key(a), key(b));
    (a.min(b), a.max(b))
}

pub(super) fn retriangulate(solid: &e3d_model::csg::Manifold) -> Option<PlantMesh> {
    solid.status().ok()?;
    let (coords, stride, indices) = solid.to_mesh_f64();
    if stride < 3 || coords.len() % stride != 0 || indices.len() % 3 != 0 {
        return None;
    }
    let vertices: Vec<_> = coords
        .chunks_exact(stride)
        .map(|p| DVec3::new(p[0], p[1], p[2]).as_vec3())
        .collect();
    rebuild(&vertices, &indices)
}

// 仅接受原棱上的点，或原位于同一支撑面、反向重合的两个三角形的
// 公共内点。后者只剔除绕序相反的重叠子三角形，不外推边界。
fn split_point(a: Vec3, b: Vec3, c: Vec3, d: Vec3) -> Option<Vec3> {
    let [a, b, c, d] = [a, b, c, d].map(|p| p.as_dvec3());
    let step = b - a;
    let on_face = |p: DVec3, v: DVec3| {
        let n = step.cross(v - a);
        n.dot(p - a) == 0.
            && n.dot(step.cross(p - a)) >= 0.
            && n.dot((v - b).cross(p - b)) > 0.
            && n.dot((a - v).cross(p - v)) > 0.
    };
    for frac in [0.5, 0.25, 0.75, 0.375, 0.625, 0.125, 0.875] {
        let m = (a + step * frac).as_vec3();
        let p = m.as_dvec3();
        if !p.is_finite() || p == a || p == b {
            continue;
        }
        if (p - a).cross(step) == DVec3::ZERO || (on_face(p, c) && on_face(p, d)) {
            return Some(m);
        }
    }
    None
}

/// 源索引必须给出两组不同的、各有两个反向面的边。
fn paired_seam(tris: &[[usize; 3]], incident: &[(usize, usize)]) -> bool {
    let mut pairs = BTreeMap::new();
    for &(i, j) in incident {
        let [a, b] = [tris[i][j], tris[i][(j + 1) % 3]];
        let counts = pairs.entry((a.min(b), a.max(b))).or_insert([0u8; 2]);
        counts[usize::from(a < b)] += 1;
    }
    pairs.len() == 2 && pairs.values().all(|&n| n == [1, 1])
}

fn rebuild(v: &[Vec3], indices: &[u64]) -> Option<PlantMesh> {
    if indices.len() < 12 || !indices.len().is_multiple_of(3) || v.iter().any(|p| !p.is_finite()) {
        return None;
    }
    let mut tris = Vec::new();
    let mut edges = BTreeMap::<_, Vec<(usize, usize)>>::new();
    for ids in indices.chunks_exact(3) {
        let tri = [ids[0] as usize, ids[1] as usize, ids[2] as usize];
        if tri.iter().any(|&i| i >= v.len()) {
            return None;
        }
        let [a, b, c] = tri.map(|i| v[i].as_dvec3());
        if (b - a).cross(c - a) == DVec3::ZERO {
            continue;
        }
        for j in 0..3 {
            edges
                .entry(edge(v[tri[j]], v[tri[(j + 1) % 3]]))
                .or_default()
                .push((tris.len(), j));
        }
        tris.push(tri);
    }
    let mut used = BTreeSet::new();
    let mut vertices = v.to_vec();
    let mut positions = v.iter().copied().map(key).collect::<BTreeSet<_>>();
    let mut splits = Vec::new();
    let mut diagonals = BTreeSet::new();
    for incident in edges.values() {
        if incident.len() == 2 {
            continue;
        }
        if incident.len() != 4
            || incident.iter().any(|(i, _)| used.contains(i))
            || !paired_seam(&tris, incident)
        {
            return None;
        }
        let rotated = |(i, j): (usize, usize)| {
            let mut t: [usize; 3] = tris[i];
            t.rotate_left(j);
            t
        };
        let mut found = None;
        for (pos, &(i, j)) in incident.iter().enumerate() {
            let [a, b, c] = rotated((i, j));
            for &(other, k) in &incident[pos + 1..] {
                let [u, w, d] = rotated((other, k));
                if a != w || b != u {
                    continue;
                }
                let [o, p, q, r] = [a, b, c, d].map(|i| v[i].as_dvec3());
                let n = (p - o).cross(q - o);
                let diagonal = edge(v[c], v[d]);
                // 严格共面且两条对角线都在凸四边形内部。只重新连接已有顶点。
                if n.dot(r - o) != 0.
                    || n.dot((p - o).cross(r - o)) >= 0.
                    || (r - q).cross(o - q).dot((r - q).cross(p - q)) >= 0.
                    || edges.contains_key(&diagonal)
                    || diagonals.contains(&diagonal)
                {
                    continue;
                }
                found = Some((i, other, [c, d, b], [d, c, a], diagonal));
                break;
            }
            if found.is_some() {
                break;
            }
        }
        let Some((i, j, first, second, diagonal)) = found else {
            // 非凸或折叠的两面不能换对角线。只细分同一源拓扑的正反两面，
            // 不移动原顶点，不跨越两个不相关的壳配对。
            let mut pair = None;
            for (pos, &(i, j)) in incident.iter().enumerate() {
                let [a, b, c] = rotated((i, j));
                for &(other, k) in &incident[pos + 1..] {
                    let [u, w, d] = rotated((other, k));
                    if a != w || b != u {
                        continue;
                    }
                    if let Some(point) = split_point(v[a], v[b], v[c], v[d]) {
                        if !positions.insert(key(point)) {
                            continue;
                        }
                        pair = Some((i, other, a, b, c, d, point));
                        break;
                    }
                }
                if pair.is_some() {
                    break;
                }
            }
            let (i, j, a, b, c, d, point) = pair?;
            let m = vertices.len();
            vertices.push(point);
            tris[i] = [a, m, c];
            tris[j] = [b, m, d];
            splits.extend([[m, b, c], [m, a, d]]);
            used.extend([i, j]);
            continue;
        };
        used.extend([i, j]);
        diagonals.insert(diagonal);
        tris[i] = first;
        tris[j] = second;
    }
    if used.is_empty() {
        return None;
    }
    let mut result = PlantMesh::default();
    let v = &vertices;
    for tri in tris.into_iter().chain(splits) {
        let [a, b, c] = tri.map(|i| v[i]);
        let n = (b.as_dvec3() - a.as_dvec3())
            .cross(c.as_dvec3() - a.as_dvec3())
            .try_normalize()?
            .as_vec3();
        let start = u32::try_from(result.vertices.len()).ok()?;
        start.checked_add(2)?;
        result.vertices.extend([a, b, c]);
        result.normals.extend([n; 3]);
        result.indices.extend([start, start + 1, start + 2]);
    }
    result.aabb = aios_mesh_tessellate::mesh_primitives::compute_aabb(&result.vertices);
    if !closed_surface(&result) {
        return None;
    }
    let solid =
        aios_mesh_tessellate::manifold_csg::plant_mesh_to_manifold(&result, glam::DMat4::IDENTITY)
            .ok()?;
    solid.status().ok()?;
    if !solid.volume().is_finite() || solid.volume() <= 0. {
        return None;
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_guess_across_open_duplicate_or_reversed_source_edges() {
        let uses = [(0, 0), (1, 0), (2, 0), (3, 0)];
        let mut t = [[0, 1, 2], [1, 0, 3], [4, 5, 6], [5, 4, 7]];
        assert!(paired_seam(&t, &uses));
        t[3] = [4, 5, 7];
        assert!(!paired_seam(&t, &uses));
        t[2] = [0, 1, 6];
        t[3] = [1, 0, 7];
        assert!(!paired_seam(&t, &uses));
        assert!(rebuild(&[Vec3::ZERO, Vec3::X, Vec3::Y], &[0, 1, 2]).is_none());
        assert!(
            rebuild(
                &[Vec3::ZERO, Vec3::X, Vec3::Y, Vec3::Z],
                &[0, 1, 2, 0, 3, 1, 0, 2, 3, 1, 3, 4]
            )
            .is_none()
        );
    }

    #[test]
    fn two_tetrahedra_sharing_an_edge_preserve_both_volumes() {
        let v = [
            Vec3::ZERO,
            Vec3::Z,
            Vec3::X,
            Vec3::Y,
            Vec3::ZERO,
            Vec3::Z,
            -Vec3::X,
            -Vec3::Y,
        ];
        let mut indices = Vec::new();
        for off in [0u64, 4] {
            indices.extend([0, 2, 1, 0, 1, 3, 0, 3, 2, 1, 2, 3].map(|n| n + off));
        }
        let mesh = rebuild(&v, &indices).expect("closed paired seam");
        assert!(closed_surface(&mesh));
        let solid = aios_mesh_tessellate::manifold_csg::plant_mesh_to_manifold(
            &mesh,
            glam::DMat4::IDENTITY,
        )
        .unwrap();
        assert!((solid.volume() - 1. / 3.).abs() < 1e-10);
        indices.truncate(indices.len() - 3);
        assert!(rebuild(&v, &indices).is_none());
    }

    #[test]
    fn an_unrepresentable_split_must_remain_in_both_faces() {
        let a = Vec3::new(43.647682, -25.2, 528.5);
        let b = Vec3::new(48.682663, -13.04448, 528.5);
        let c = Vec3::new(5.7402515, -13.858193, 528.5);
        let d = Vec3::new(15., 0., 528.5);
        let m = split_point(a, b, c, d).unwrap();
        assert_eq!(m.z, 528.5);
        assert!(split_point(a, b, c, d + Vec3::Z).is_none());
    }
}
