//! Test-only oracle: the pre-optimization `analyze_mesh`, frozen verbatim, plus profiling
//! counters (compiled out when `PROF = false`), a differential suite and a corpus profiler.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aios_core::shape::pdms_shape::PlantMesh;
use glam::{DVec2, DVec3, Vec3};

use super::{
    COPLANAR_TOL_MM, CoplanarAuditReport, ENCLOSURE_AREA_EPS_RATIO, MAX_CLIP_FRAGMENTS, MICRO_SHELL_MAX_AREA_MM2,
    MICRO_SHELL_MAX_VOL_MM3, MICRO_SHELL_REL_LIMIT, OPPOSITE_NORMAL_COS, POLY_AREA_EPS, SAME_NORMAL_COS,
    TriMeta, UnionFind, analyze_mesh, canonical_f32_bits, expanded_triangle_halfplanes, plane_basis,
    polygon_area_2d, project_tri_ccw,
    triangles_coplanar, vertices_match_within_tol,
};

#[derive(Debug, Default, Clone)]
pub(super) struct RefProfile {
    pub meshes: usize,
    pub tris: usize,
    pub t_meta: Duration,
    pub t_shell: Duration,
    pub t_sweep: Duration,
    pub t_step3: Duration,
    pub t_step4: Duration,
    pub sweep_visits: u64,
    pub aabb_pass: u64,
    pub normal_pass: u64,
    pub coplanar_pass: u64,
}

pub(super) fn analyze_mesh_reference<const PROF: bool>(
    mesh: &PlantMesh,
    tol: f64,
    prof: &mut RefProfile,
) -> (Vec<bool>, CoplanarAuditReport) {
    let tri_count = mesh.indices.len() / 3;
    if PROF {
        prof.meshes += 1;
        prof.tris += tri_count;
    }
    let mut report = CoplanarAuditReport {
        input_triangles: tri_count,
        output_triangles: tri_count,
        ..Default::default()
    };
    let mut removed = vec![false; tri_count];
    if tri_count == 0 || mesh.vertices.is_empty() || !(tol > 0.0 && tol.is_finite()) {
        return (removed, report);
    }
    let mut clock = PROF.then(Instant::now);
    let mut lap = |slot: &mut Duration| {
        if let Some(start) = clock.as_mut() {
            let now = Instant::now();
            *slot += now - *start;
            *start = now;
        }
    };

    let mut metas = Vec::<TriMeta>::with_capacity(tri_count);
    let mut global_min = [f64::INFINITY; 3];
    let mut global_max = [f64::NEG_INFINITY; 3];
    for (t_idx, tri) in mesh.indices.chunks_exact(3).enumerate() {
        let [i0, i1, i2] = [tri[0] as usize, tri[1] as usize, tri[2] as usize];
        if i0 >= mesh.vertices.len() || i1 >= mesh.vertices.len() || i2 >= mesh.vertices.len() {
            removed[t_idx] = true;
            report.degenerate_removed += 1;
            continue;
        }
        let v0 = mesh.vertices[i0];
        let v1 = mesh.vertices[i1];
        let v2 = mesh.vertices[i2];
        let p0 = DVec3::new(v0.x as f64, v0.y as f64, v0.z as f64);
        let p1 = DVec3::new(v1.x as f64, v1.y as f64, v1.z as f64);
        let p2 = DVec3::new(v2.x as f64, v2.y as f64, v2.z as f64);
        let cross = (p1 - p0).cross(p2 - p0);
        let len = cross.length();
        if !(len > 1e-12 && len.is_finite()) {
            removed[t_idx] = true;
            report.degenerate_removed += 1;
            continue;
        }
        let normal = cross / len;
        let min = [p0.x.min(p1.x).min(p2.x), p0.y.min(p1.y).min(p2.y), p0.z.min(p1.z).min(p2.z)];
        let max = [p0.x.max(p1.x).max(p2.x), p0.y.max(p1.y).max(p2.y), p0.z.max(p1.z).max(p2.z)];
        for axis in 0..3 {
            global_min[axis] = global_min[axis].min(min[axis]);
            global_max[axis] = global_max[axis].max(max[axis]);
        }
        metas.push(TriMeta {
            orig_idx: t_idx,
            p: [p0, p1, p2],
            normal,
            plane_d: normal.dot(p0),
            area: 0.5 * len,
            min,
            max,
        });
    }
    lap(&mut prof.t_meta);

    if metas.is_empty() {
        report.output_triangles = 0;
        return (removed, report);
    }

    let mut uf = UnionFind::new(metas.len());
    let mut first_tri_at_pos = HashMap::<[u32; 3], usize>::with_capacity(metas.len() * 2);
    for (m_idx, meta) in metas.iter().enumerate() {
        let base = meta.orig_idx * 3;
        for corner in 0..3 {
            let pos_key = canonical_f32_bits(mesh.vertices[mesh.indices[base + corner] as usize]);
            if let Some(&prev) = first_tri_at_pos.get(&pos_key) {
                uf.union(prev, m_idx);
            } else {
                first_tri_at_pos.insert(pos_key, m_idx);
            }
        }
    }
    let mut comp_stats = HashMap::<usize, (Vec<usize>, f64, f64)>::new();
    let mut total_area = 0.0_f64;
    for (m_idx, meta) in metas.iter().enumerate() {
        let root = uf.find(m_idx);
        let entry = comp_stats.entry(root).or_insert_with(|| (Vec::new(), 0.0, 0.0));
        entry.0.push(m_idx);
        entry.1 += meta.area;
        entry.2 += meta.p[0].dot(meta.p[1].cross(meta.p[2]));
        total_area += meta.area;
    }
    if comp_stats.len() >= 2 {
        let total_vol: f64 = comp_stats.values().map(|(_, _, vol6)| vol6.abs() / 6.0).sum();
        let mut comp_roots: Vec<usize> = comp_stats.keys().copied().collect();
        comp_roots.sort_unstable();
        for root in comp_roots {
            let (members, area, vol6) = &comp_stats[&root];
            let vol = vol6.abs() / 6.0;
            let tiny_abs = *area < MICRO_SHELL_MAX_AREA_MM2 && vol < MICRO_SHELL_MAX_VOL_MM3;
            let tiny_rel_area = total_area > 0.0 && *area < total_area * MICRO_SHELL_REL_LIMIT;
            let tiny_rel_vol = total_vol == 0.0 || vol < total_vol * MICRO_SHELL_REL_LIMIT;
            if tiny_abs && tiny_rel_area && tiny_rel_vol {
                report.micro_shells_removed += 1;
                report.micro_shell_triangles_removed += members.len();
                for &m_idx in members {
                    removed[metas[m_idx].orig_idx] = true;
                }
            }
        }
    }

    let active: Vec<TriMeta> = metas.into_iter().filter(|m| !removed[m.orig_idx]).collect();
    lap(&mut prof.t_shell);
    if active.len() < 2 {
        report.output_triangles = active.len();
        return (removed, report);
    }

    let extents = [global_max[0] - global_min[0], global_max[1] - global_min[1], global_max[2] - global_min[2]];
    let sweep_axis = if extents[0] >= extents[1] && extents[0] >= extents[2] {
        0
    } else if extents[1] >= extents[2] {
        1
    } else {
        2
    };
    let other_a = (sweep_axis + 1) % 3;
    let other_b = (sweep_axis + 2) % 3;

    let mut order: Vec<usize> = (0..active.len()).collect();
    order.sort_by(|&a, &b| {
        active[a].min[sweep_axis]
            .total_cmp(&active[b].min[sweep_axis])
            .then_with(|| active[a].max[sweep_axis].total_cmp(&active[b].max[sweep_axis]))
            .then_with(|| active[a].orig_idx.cmp(&active[b].orig_idx))
    });

    let mut same_adj: Vec<Vec<usize>> = vec![Vec::new(); active.len()];
    let mut opp_adj: Vec<Vec<usize>> = vec![Vec::new(); active.len()];

    for pos_u in 0..order.len() {
        let u = order[pos_u];
        let tu = &active[u];
        let limit = tu.max[sweep_axis] + tol;
        for &v in &order[(pos_u + 1)..] {
            let tv = &active[v];
            if tv.min[sweep_axis] > limit {
                break;
            }
            if PROF {
                prof.sweep_visits += 1;
            }
            if tu.max[other_a] + tol < tv.min[other_a]
                || tv.max[other_a] + tol < tu.min[other_a]
                || tu.max[other_b] + tol < tv.min[other_b]
                || tv.max[other_b] + tol < tu.min[other_b]
            {
                continue;
            }
            let dp = tu.normal.dot(tv.normal);
            if PROF {
                prof.aabb_pass += 1;
                if dp >= SAME_NORMAL_COS || dp <= OPPOSITE_NORMAL_COS {
                    prof.normal_pass += 1;
                }
            }
            if dp >= SAME_NORMAL_COS {
                if triangles_coplanar(tu, tv, tol) {
                    if PROF {
                        prof.coplanar_pass += 1;
                    }
                    same_adj[u].push(v);
                    same_adj[v].push(u);
                }
            } else if dp <= OPPOSITE_NORMAL_COS && triangles_coplanar(tu, tv, tol) {
                if PROF {
                    prof.coplanar_pass += 1;
                }
                opp_adj[u].push(v);
                opp_adj[v].push(u);
            }
        }
    }
    lap(&mut prof.t_sweep);

    let mut dropped_active = vec![false; active.len()];
    for u in 0..active.len() {
        if same_adj[u].is_empty() {
            continue;
        }
        let tu = &active[u];
        let covering: Vec<usize> = same_adj[u]
            .iter()
            .copied()
            .filter(|&v| {
                if dropped_active[v] {
                    return false;
                }
                let tv = &active[v];
                if tv.area > tu.area * (1.0 + 1e-4) {
                    true
                } else if (tv.area - tu.area).abs() <= tu.area.max(tv.area) * 1e-4 {
                    tv.orig_idx < tu.orig_idx
                } else {
                    false
                }
            })
            .collect();
        if covering.is_empty() {
            continue;
        }
        if is_fully_covered_reference(tu, &covering, &active, tol) {
            dropped_active[u] = true;
            removed[tu.orig_idx] = true;
            report.duplicate_same_normal_removed += 1;
        }
    }
    lap(&mut prof.t_step3);

    let mut opp_covered = vec![false; active.len()];
    let mut opp_active_neighbors: Vec<Vec<usize>> = vec![Vec::new(); active.len()];
    for u in 0..active.len() {
        if dropped_active[u] || opp_adj[u].is_empty() {
            continue;
        }
        let neighbors: Vec<usize> = opp_adj[u].iter().copied().filter(|&v| !dropped_active[v]).collect();
        if neighbors.is_empty() {
            continue;
        }
        if is_fully_covered_reference(&active[u], &neighbors, &active, tol) {
            opp_covered[u] = true;
        }
        opp_active_neighbors[u] = neighbors;
    }

    let mut mutual_cancelled_tris = 0usize;
    for u in 0..active.len() {
        if !opp_covered[u] {
            continue;
        }
        dropped_active[u] = true;
        removed[active[u].orig_idx] = true;
        report.opposite_cancelled_triangles += 1;
        let has_mutual_partner = opp_active_neighbors[u].iter().any(|&v| opp_covered[v]);
        if has_mutual_partner {
            mutual_cancelled_tris += 1;
        } else {
            report.opposite_occluded_removed += 1;
        }
    }
    report.opposite_mutual_pairs = mutual_cancelled_tris / 2;

    for u in 0..active.len() {
        if dropped_active[u] || opp_active_neighbors[u].is_empty() {
            continue;
        }
        let tu = &active[u];
        let (ax_u, ax_v) = plane_basis(tu.normal);
        let tri_u = project_tri_ccw(tu.p, tu.p[0], ax_u, ax_v);
        for &v in &opp_active_neighbors[u] {
            if v <= u || dropped_active[v] {
                continue;
            }
            let tri_v = project_tri_ccw(active[v].p, tu.p[0], ax_u, ax_v);
            if triangle_intersection_area_2d_ref(tri_u, tri_v) > 1e-4 {
                report.partial_opposite_overlaps += 1;
            }
        }
    }

    report.output_triangles = removed.iter().filter(|&&r| !r).count();
    lap(&mut prof.t_step4);
    (removed, report)
}

/// Frozen pre-optimization clipping helpers (allocate per clip).
fn clip_polygon_halfplane_ref(poly: &[DVec2], n: DVec2, c: f64) -> Vec<DVec2> {
    if poly.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(poly.len() + 1);
    let mut prev = *poly.last().unwrap();
    let mut prev_dist = n.dot(prev) - c;
    for &curr in poly {
        let curr_dist = n.dot(curr) - c;
        let prev_in = prev_dist >= 0.0;
        let curr_in = curr_dist >= 0.0;
        if prev_in != curr_in {
            let denom = prev_dist - curr_dist;
            if denom.abs() > 1e-18 {
                let t = (prev_dist / denom).clamp(0.0, 1.0);
                out.push(prev.lerp(curr, t));
            }
        }
        if curr_in {
            out.push(curr);
        }
        prev = curr;
        prev_dist = curr_dist;
    }
    out
}

fn triangle_intersection_area_2d_ref(a: [DVec2; 3], b: [DVec2; 3]) -> f64 {
    let mut poly = a.to_vec();
    for k in 0..3 {
        let p0 = b[k];
        let p1 = b[(k + 1) % 3];
        let edge = p1 - p0;
        let len = edge.length();
        if len <= 1e-15 {
            return 0.0;
        }
        let inward = DVec2::new(-edge.y / len, edge.x / len);
        let c = inward.dot(p0);
        poly = clip_polygon_halfplane_ref(&poly, inward, c);
        if poly.len() < 3 {
            return 0.0;
        }
    }
    polygon_area_2d(&poly)
}

fn subtract_convex_region_ref(polys: Vec<Vec<DVec2>>, halfplanes: &[(DVec2, f64)]) -> Option<Vec<Vec<DVec2>>> {
    let mut out = Vec::with_capacity(polys.len() + 4);
    for poly in polys {
        let mut inside = poly;
        for &(n, c) in halfplanes {
            if inside.len() < 3 {
                break;
            }
            let outside = clip_polygon_halfplane_ref(&inside, -n, -c);
            if polygon_area_2d(&outside) > POLY_AREA_EPS {
                out.push(outside);
                if out.len() > MAX_CLIP_FRAGMENTS {
                    return None;
                }
            }
            inside = clip_polygon_halfplane_ref(&inside, n, c);
        }
    }
    Some(out)
}

/// Frozen pre-optimization `is_fully_covered_by_coplanar_set` (no gate shortcut).
fn is_fully_covered_reference(target: &TriMeta, cover_indices: &[usize], all: &[TriMeta], tol: f64) -> bool {
    let (ax_u, ax_v) = plane_basis(target.normal);
    let tri_t = project_tri_ccw(target.p, target.p[0], ax_u, ax_v);
    let target_area = polygon_area_2d(&tri_t);
    if target_area <= POLY_AREA_EPS {
        return false;
    }

    let mut unexpanded_overlap = 0.0_f64;
    let mut exact_vertex_match = false;
    let mut covering_tris = Vec::with_capacity(cover_indices.len());
    for &idx in cover_indices {
        let tri_c = project_tri_ccw(all[idx].p, target.p[0], ax_u, ax_v);
        let inter = triangle_intersection_area_2d_ref(tri_t, tri_c);
        let vmatch = vertices_match_within_tol(tri_t, tri_c, tol);
        if inter > POLY_AREA_EPS || vmatch {
            unexpanded_overlap += inter;
            exact_vertex_match |= vmatch;
            covering_tris.push(tri_c);
        }
    }

    if !exact_vertex_match && unexpanded_overlap < 0.5 * target_area {
        return false;
    }

    let area_eps = (target_area * ENCLOSURE_AREA_EPS_RATIO).max(POLY_AREA_EPS);
    let mut remaining = vec![tri_t.to_vec()];
    for tri_c in covering_tris {
        let planes = expanded_triangle_halfplanes(tri_c, tol);
        if planes.is_empty() {
            continue;
        }
        let Some(next) = subtract_convex_region_ref(remaining, &planes) else {
            return false;
        };
        remaining = next;
        let rem_area: f64 = remaining.iter().map(|p| polygon_area_2d(p)).sum();
        if rem_area <= area_eps {
            return true;
        }
    }
    let rem_area: f64 = remaining.iter().map(|p| polygon_area_2d(p)).sum();
    rem_area <= area_eps
}

// ---------------------------------------------------------------------------
// Differential suite
// ---------------------------------------------------------------------------

fn assert_same_as_reference(mesh: &PlantMesh, tol: f64, label: &str) -> CoplanarAuditReport {
    let expected = analyze_mesh_reference::<false>(mesh, tol, &mut RefProfile::default());
    let actual = analyze_mesh(mesh, tol);
    assert_eq!(actual.1, expected.1, "report differs for {label}");
    assert!(actual.0 == expected.0, "removed vec differs for {label}");
    expected.1
}

/// xorshift64*: deterministic, dependency-free.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    fn vec3(&mut self, mag: f64) -> Vec3 {
        Vec3::new(self.range(-mag, mag) as f32, self.range(-mag, mag) as f32, self.range(-mag, mag) as f32)
    }
}

/// Indexed (vertex-shared) mesh from a triangle list, like Manifold output.
fn indexed_mesh(tris: &[[Vec3; 3]]) -> PlantMesh {
    let mut base = super::tests::mesh_from_triangles(tris);
    let mut map = HashMap::<[u32; 3], u32>::new();
    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let indices = base
        .indices
        .iter()
        .map(|&i| {
            let v = base.vertices[i as usize];
            *map.entry(canonical_f32_bits(v)).or_insert_with(|| {
                vertices.push(v);
                normals.push(base.normals[i as usize]);
                (vertices.len() - 1) as u32
            })
        })
        .collect();
    base.indices = indices;
    base.vertices = vertices;
    base.normals = normals;
    base
}

/// Closed cylinder along `axis_dir` (pipe-like: long side triangles + two fan caps).
fn cylinder_tris(segments: usize, radius: f32, length: f32, rings: usize, origin: Vec3) -> Vec<[Vec3; 3]> {
    let mut tris = Vec::new();
    let ring = |k: usize, z: f32| {
        let a = std::f32::consts::TAU * (k % segments) as f32 / segments as f32;
        origin + Vec3::new(radius * a.cos(), radius * a.sin(), z)
    };
    for r in 0..rings {
        let z0 = length * r as f32 / rings as f32;
        let z1 = length * (r + 1) as f32 / rings as f32;
        for k in 0..segments {
            let (a0, a1, b0, b1) = (ring(k, z0), ring(k + 1, z0), ring(k, z1), ring(k + 1, z1));
            tris.push([a0, a1, b1]);
            tris.push([a0, b1, b0]);
        }
    }
    let c0 = origin;
    let c1 = origin + Vec3::new(0.0, 0.0, length);
    for k in 0..segments {
        tris.push([c0, ring(k + 1, 0.0), ring(k, 0.0)]);
        tris.push([c1, ring(k, length), ring(k + 1, length)]);
    }
    tris
}

/// Hollow pipe: outer wall, inner wall (inward normals) and annular end faces.
fn pipe_tris(segments: usize, r_out: f32, r_in: f32, length: f32, origin: Vec3) -> Vec<[Vec3; 3]> {
    let mut tris = Vec::new();
    let pt = |r: f32, k: usize, z: f32| {
        let a = std::f32::consts::TAU * (k % segments) as f32 / segments as f32;
        origin + Vec3::new(r * a.cos(), r * a.sin(), z)
    };
    for k in 0..segments {
        let (o0, o1, o0l, o1l) = (pt(r_out, k, 0.0), pt(r_out, k + 1, 0.0), pt(r_out, k, length), pt(r_out, k + 1, length));
        let (i0, i1, i0l, i1l) = (pt(r_in, k, 0.0), pt(r_in, k + 1, 0.0), pt(r_in, k, length), pt(r_in, k + 1, length));
        tris.push([o0, o1, o1l]);
        tris.push([o0, o1l, o0l]);
        tris.push([i0, i1l, i1]);
        tris.push([i0, i0l, i1l]);
        tris.push([o0, i1, o1]);
        tris.push([o0, i0, i1]);
        tris.push([o0l, o1l, i1l]);
        tris.push([o0l, i1l, i0l]);
    }
    tris
}

fn box_tris(min: Vec3, max: Vec3) -> Vec<[Vec3; 3]> {
    let c = |x: bool, y: bool, z: bool| {
        Vec3::new(if x { max.x } else { min.x }, if y { max.y } else { min.y }, if z { max.z } else { min.z })
    };
    let quads = [
        [c(false, false, false), c(false, true, false), c(true, true, false), c(true, false, false)],
        [c(false, false, true), c(true, false, true), c(true, true, true), c(false, true, true)],
        [c(false, false, false), c(true, false, false), c(true, false, true), c(false, false, true)],
        [c(false, true, false), c(false, true, true), c(true, true, true), c(true, true, false)],
        [c(false, false, false), c(false, false, true), c(false, true, true), c(false, true, false)],
        [c(true, false, false), c(true, true, false), c(true, true, true), c(true, false, true)],
    ];
    quads.iter().flat_map(|q| [[q[0], q[1], q[2]], [q[0], q[2], q[3]]]).collect()
}

/// Add near-coplanar duplicates / flipped copies / sub-triangles with offsets around `tol`,
/// so steps 3 and 4 get real work and tolerance boundaries are exercised.
fn perturb(rng: &mut Rng, base: &[[Vec3; 3]], tol: f64) -> Vec<[Vec3; 3]> {
    let mut tris = base.to_vec();
    let extra = 1 + rng.below(base.len().max(1));
    let scales = [0.0, 0.3, 0.9, 0.999, 1.001, 1.1, 3.0];
    for _ in 0..extra {
        let src = base[rng.below(base.len())];
        let n = (src[1] - src[0]).cross(src[2] - src[0]).normalize_or_zero();
        let off = n * (tol * scales[rng.below(scales.len())] * if rng.unit() < 0.5 { 1.0 } else { -1.0 }) as f32;
        let jitter = (tol * scales[rng.below(scales.len())]) as f32;
        let mut copy = src.map(|p| p + off + rng.vec3(jitter as f64));
        match rng.below(4) {
            0 => {}
            1 => copy.swap(1, 2),
            2 => {
                // shrunken sub-triangle, optionally flipped
                let centroid = (copy[0] + copy[1] + copy[2]) / 3.0;
                let s = rng.range(0.2, 0.95) as f32;
                copy = copy.map(|p| centroid + (p - centroid) * s);
                if rng.unit() < 0.5 {
                    copy.swap(1, 2);
                }
            }
            _ => {
                // slight tilt around the edge 0-1 (crosses the 5 degree gate both ways)
                let deg = rng.range(3.0, 7.0) as f32;
                let axis = (copy[1] - copy[0]).normalize_or_zero();
                let rot = glam::Quat::from_axis_angle(axis, deg.to_radians());
                copy[2] = copy[0] + rot * (copy[2] - copy[0]);
                if rng.unit() < 0.5 {
                    copy.swap(1, 2);
                }
            }
        }
        tris.push(copy);
    }
    // shuffle so orig_idx order is unrelated to geometry
    for i in (1..tris.len()).rev() {
        let j = rng.below(i + 1);
        tris.swap(i, j);
    }
    tris
}

fn existing_test_shapes() -> Vec<(String, PlantMesh)> {
    use super::tests::mesh_from_triangles as m;
    let v = Vec3::new;
    let mut out = Vec::new();
    let (a, b, c) = (v(0.0, 0.0, 0.0), v(100.0, 0.0, 0.0), v(0.0, 100.0, 0.0));
    out.push(("opposite_pair".into(), m(&[[a, b, c], [a, c, b]])));
    out.push(("same_pair".into(), m(&[[a, b, c], [a, b, c]])));
    for deg in [4.0_f32, 6.0] {
        let (a, b) = (v(0.0, 0.0, 0.0), v(0.4, 0.0, 0.0));
        let t = deg.to_radians();
        let c2 = v(0.0, 0.4 * t.cos(), 0.4 * t.sin());
        out.push((format!("tilt_{deg}"), m(&[[a, b, v(0.0, 0.4, 0.0)], [a, c2, b]])));
    }
    let (p0, p1, p2, p3) = (v(0.0, 0.0, 0.0), v(0.0, 50.0, 0.0), v(0.0, 50.0, 50.0), v(0.0, 0.0, 50.0));
    out.push(("flipped_diagonals".into(), m(&[[p0, p1, p2], [p0, p2, p3], [p1, p0, p3], [p1, p3, p2]])));
    let (p0, p1, p2, p3) = (v(0.0, 0.0, 0.0), v(100.0, 0.0, 0.0), v(100.0, 100.0, 0.0), v(0.0, 100.0, 0.0));
    let (q0, q1, q2, q3) = (v(40.0, 40.0, -0.005), v(60.0, 40.0, -0.005), v(60.0, 60.0, -0.005), v(40.0, 60.0, -0.005));
    out.push(("occluded".into(), m(&[[p0, p1, p2], [p0, p2, p3], [q0, q2, q1], [q0, q3, q2]])));
    out.push((
        "partial_opposite".into(),
        m(&[
            [v(0.0, 0.0, -2.5), v(100.0, 0.0, -2.5), v(100.0, 0.0, -5.0)],
            [v(0.0, 0.0, -3.0), v(100.0, 0.0, -17.0), v(100.0, 0.0, -3.0)],
        ]),
    ));
    out.push((
        "adjacent_thin".into(),
        m(&[[a, b, c], [v(0.0, 0.0, 0.0), v(50.0, -0.02, 0.0), v(100.0, 0.0, 0.0)]]),
    ));
    let dz = v(0.0, 0.0, 0.2);
    out.push(("thin_plate".into(), m(&[[a, b, c], [a + dz, c + dz, b + dz]])));

    use crate::manifold_csg::{dmat4_to_affine4x3, manifold_to_plant_mesh, manifolds_to_plant_mesh, subtract_negatives};
    use e3d_model::csg::Manifold;
    use glam::DMat4;
    let at = |x: f64, y: f64, z: f64| dmat4_to_affine4x3(DMat4::from_translation(DVec3::new(x, y, z)));
    let cube = |s: f64| Manifold::cube(s, s, s, true);
    out.push(("touching_cubes".into(), manifolds_to_plant_mesh(&[cube(20.0), cube(20.0).transform(&at(20.0, 0.0, 0.0))])));
    out.push(("overlap_cubes".into(), manifolds_to_plant_mesh(&[cube(20.0), cube(20.0).transform(&at(10.0, 0.0, 0.0))])));
    out.push((
        "micro_shells".into(),
        manifolds_to_plant_mesh(&[
            cube(100.0),
            cube(0.02).transform(&at(60.0, 0.0, 0.0)),
            cube(0.01).transform(&at(-60.0, 0.0, 0.0)),
        ]),
    ));
    let radius = 23400.0_f64;
    let lower = Manifold::cube(radius * 3.0, radius * 3.0, radius * 2.0, true).transform(&at(0.0, 0.0, -radius));
    let hemi = subtract_negatives(Manifold::sphere(radius, 96), &[lower]);
    let sliver = Manifold::cube(0.02, 0.02, 0.005, true).transform(&at(radius + 1.0, 0.0, 0.0));
    out.push(("dome_sliver".into(), manifolds_to_plant_mesh(&[hemi, sliver])));
    let block = Manifold::cube(200.0, 100.0, 200.0, true);
    let neg = Manifold::cube(80.0, 109.99, 80.0, true).transform(&at(0.0, -5.005, 0.0));
    out.push(("cut_block".into(), manifold_to_plant_mesh(&subtract_negatives(block, &[neg]))));
    out
}

fn synthetic_bases(rng: &mut Rng) -> Vec<(String, Vec<[Vec3; 3]>)> {
    let far = Vec3::new(123_456.0, -54_321.0, 7_890.0);
    let mut out = vec![
        ("cyl16".to_string(), cylinder_tris(16, 50.0, 3000.0, 1, Vec3::ZERO)),
        ("cyl64_far".to_string(), cylinder_tris(64, 80.0, 6000.0, 1, far)),
        ("cyl32_rings".to_string(), cylinder_tris(32, 25.0, 1000.0, 8, Vec3::ZERO)),
        ("pipe24".to_string(), pipe_tris(24, 60.0, 55.0, 4000.0, Vec3::ZERO)),
        ("pipe48_far".to_string(), pipe_tris(48, 300.0, 290.0, 12000.0, far)),
        ("box".to_string(), box_tris(Vec3::ZERO, Vec3::new(500.0, 20.0, 20.0))),
    ];
    // two pipes sharing an end plane (coplanar opposite annuli), and a touching box pair
    let mut joined = pipe_tris(24, 60.0, 55.0, 1000.0, Vec3::ZERO);
    joined.extend(pipe_tris(24, 60.0, 55.0, 1000.0, Vec3::new(0.0, 0.0, 1000.0)).iter().map(|t| [t[0], t[2], t[1]]));
    out.push(("joined_pipes_flipped".to_string(), joined));
    let mut boxes = box_tris(Vec3::ZERO, Vec3::splat(30.0));
    boxes.extend(box_tris(Vec3::new(30.0, 0.0, 0.0), Vec3::new(60.0, 30.0, 30.0)));
    out.push(("touching_boxes".to_string(), boxes));
    // random soup on a handful of planes
    let mut soup = Vec::new();
    for _ in 0..200 {
        let z = [0.0f32, 0.03, 10.0][rng.below(3)];
        let c = Vec3::new(rng.range(0.0, 200.0) as f32, rng.range(0.0, 200.0) as f32, z);
        let (d1, d2) = (rng.vec3(30.0), rng.vec3(30.0));
        let mut t = [c, c + Vec3::new(d1.x, d1.y, 0.0), c + Vec3::new(d2.x, d2.y, 0.0)];
        if rng.unit() < 0.5 {
            t.swap(1, 2);
        }
        soup.push(t);
    }
    out.push(("plane_soup".to_string(), soup));
    out
}

#[test]
fn normal_cell_covers_the_normal_gates() {
    // |n_u - n_v| for dot >= SAME_NORMAL_COS (and |n_u + n_v| for the opposite gate) must stay
    // below one cell, so rounded cell coordinates differ by at most 1.
    let max_chord = (2.0 - 2.0 * SAME_NORMAL_COS).sqrt();
    assert!(max_chord * 1.001 < super::NORMAL_CELL, "chord {max_chord} vs cell {}", super::NORMAL_CELL);
    assert_eq!(SAME_NORMAL_COS, -OPPOSITE_NORMAL_COS);
}

#[test]
fn differential_matches_reference_on_test_shapes_and_perturbations() {
    let tol = COPLANAR_TOL_MM;
    let mut checked = 0usize;
    let mut with_removals = 0usize;
    for (label, mesh) in existing_test_shapes() {
        let r = assert_same_as_reference(&mesh, tol, &label);
        with_removals += usize::from(r.removed_total() > 0);
        checked += 1;
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for (label, base) in synthetic_bases(&mut rng) {
        for (tag, mesh) in [("soup", super::tests::mesh_from_triangles(&base)), ("indexed", indexed_mesh(&base))] {
            let r = assert_same_as_reference(&mesh, tol, &format!("{label}/{tag}"));
            with_removals += usize::from(r.removed_total() > 0);
            checked += 1;
        }
        for round in 0..40 {
            let tris = perturb(&mut rng, &base, tol);
            let mesh = if round % 2 == 0 { super::tests::mesh_from_triangles(&tris) } else { indexed_mesh(&tris) };
            let r = assert_same_as_reference(&mesh, tol, &format!("{label}/perturb{round}"));
            with_removals += usize::from(r.removed_total() > 0 || r.partial_opposite_overlaps > 0);
            checked += 1;
        }
    }
    eprintln!("[coplanar-diff] synthetic meshes checked={checked} with_findings={with_removals}");
    assert!(with_removals * 4 > checked, "perturbations should exercise steps 3/4 often");
}

// ---------------------------------------------------------------------------
// Corpus profiler + differential (opt-in: AIOS_COPLANAR_CORPUS_DIR=<dir of .mesh files>)
// ---------------------------------------------------------------------------

fn collect_mesh_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_mesh_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "mesh") {
            out.push(path);
        }
    }
}

#[test]
#[ignore = "profiling: set AIOS_COPLANAR_CORPUS_DIR, run with --release --ignored --nocapture"]
fn corpus_profile_and_differential() {
    let tol = COPLANAR_TOL_MM;
    let meshes: Vec<(String, PlantMesh)> = match std::env::var("AIOS_COPLANAR_CORPUS_DIR") {
        Ok(dir) => {
            let mut files = Vec::new();
            collect_mesh_files(Path::new(&dir), &mut files);
            files.sort();
            let mut failed = 0usize;
            let loaded: Vec<_> = files
                .iter()
                .filter_map(|f| match PlantMesh::des_mesh_file(f) {
                    Ok(m) => Some((f.display().to_string(), m)),
                    Err(_) => {
                        failed += 1;
                        None
                    }
                })
                .collect();
            eprintln!("[coplanar-corpus] dir={dir} files={} loaded={} failed={failed}", files.len(), loaded.len());
            loaded
        }
        Err(_) => {
            eprintln!("[coplanar-corpus] AIOS_COPLANAR_CORPUS_DIR unset: synthetic pipes/cylinders");
            let mut rng = Rng(42);
            (0..400)
                .map(|i| {
                    let seg = [8, 12, 16, 24, 32, 48, 64][rng.below(7)];
                    let len = rng.range(200.0, 8000.0) as f32;
                    let tris = if i % 2 == 0 {
                        cylinder_tris(seg, 50.0, len, 1, Vec3::new(1.0e5, 2.0e4, 3.0e3))
                    } else {
                        pipe_tris(seg, 60.0, 54.0, len, Vec3::new(1.0e5, 2.0e4, 3.0e3))
                    };
                    (format!("synthetic{i}_seg{seg}"), indexed_mesh(&tris))
                })
                .collect()
        }
    };
    assert!(!meshes.is_empty(), "empty corpus");

    // Pass 1: instrumented reference (per-step times, broadphase counters, per-mesh visits).
    let mut prof = RefProfile::default();
    let mut per_mesh: Vec<(u64, usize, Duration, usize)> = Vec::with_capacity(meshes.len());
    let mut expected = Vec::with_capacity(meshes.len());
    for (idx, (_, mesh)) in meshes.iter().enumerate() {
        let before = prof.sweep_visits;
        let t = Instant::now();
        expected.push(analyze_mesh_reference::<true>(mesh, tol, &mut prof));
        per_mesh.push((prof.sweep_visits - before, mesh.indices.len() / 3, t.elapsed(), idx));
    }
    eprintln!("[coplanar-corpus] reference profile: {prof:#?}");

    // Pass 2/3: uninstrumented reference vs new, best of 3 each.
    let time_all = |f: &dyn Fn(&PlantMesh) -> (Vec<bool>, CoplanarAuditReport)| {
        (0..3)
            .map(|_| {
                let t = Instant::now();
                for (_, mesh) in &meshes {
                    std::hint::black_box(f(mesh));
                }
                t.elapsed()
            })
            .min()
            .unwrap()
    };
    let t_old = time_all(&|m| analyze_mesh_reference::<false>(m, tol, &mut RefProfile::default()));
    let t_new = time_all(&|m| analyze_mesh(m, tol));

    let mut mismatches = 0usize;
    let mut findings = 0usize;
    for ((label, mesh), exp) in meshes.iter().zip(&expected) {
        let got = analyze_mesh(mesh, tol);
        findings += usize::from(exp.1.has_findings());
        if got != *exp {
            mismatches += 1;
            if mismatches <= 10 {
                eprintln!("[coplanar-corpus] MISMATCH {label}: old={:?} new={:?}", exp.1, got.1);
            }
        }
    }

    // Size histogram and heaviest meshes.
    let buckets = [16usize, 64, 256, 1024, 4096, 16384, usize::MAX];
    let mut hist = vec![(0usize, Duration::ZERO, 0u64); buckets.len()];
    for &(visits, tris, dt, _) in &per_mesh {
        let b = buckets.iter().position(|&lim| tris <= lim).unwrap();
        hist[b].0 += 1;
        hist[b].1 += dt;
        hist[b].2 += visits;
    }
    for (lim, (count, dt, visits)) in buckets.iter().zip(&hist) {
        eprintln!("[coplanar-corpus] tris<={lim:>6}: meshes={count:>6} time={dt:>10.3?} sweep_visits={visits}");
    }
    per_mesh.sort_by(|a, b| b.2.cmp(&a.2));
    for &(visits, tris, dt, idx) in per_mesh.iter().take(10) {
        eprintln!("[coplanar-corpus] heavy {dt:>9.3?} tris={tris:>6} visits={visits:>10} {}", meshes[idx].0);
    }
    eprintln!(
        "[coplanar-corpus] meshes={} with_findings={findings} mismatches={mismatches} old={t_old:.3?} new={t_new:.3?} speedup={:.1}x",
        meshes.len(),
        t_old.as_secs_f64() / t_new.as_secs_f64().max(1e-12),
    );
    assert_eq!(mismatches, 0);
}
