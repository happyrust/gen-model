//! `.mesh` 写出前的共面/重合面对消、同向去重与离群碎楔清理（GitHub #369）。
//!
//! 根因：Manifold 布尔残片、相切曲面碎楔，以及多子件拼接（`element.parts` 未并集直接拼三角）
//! 会在单份 `.mesh` 内留下共面反向贴面、共面同向重复面或离群微米碎屑壳，导致下游 3D 渲染
//! 出现 z-fighting 频闪。
//!
//! 算法口径对齐 libgm `GM_Facets::doFacetCancellation` / `cancelFacets`（`0011-libgm-geometry-algorithms.md`
//! §6.8.2）与 ISSUE-022：
//! - 绝对共面/重合容差沿用 [`crate::libgm_discretise::RES_TOL_MM`]（`0.051 mm`）；
//! - 反向面对消硬编码法线夹角门槛 **≥ 175°**（`dot <= cos(175°)`），低于 175° 不对消；
//! - 采用精确二维凸多边形差集判断全包围（等效 `enclosureOfLine`），同时要求未外扩的二维交集
//!   非零（或三顶点逐点落在容差内），避免误删平铺共面邻接的合法窄三角形，也避免对仅部分重叠
//!   的反向面强行对消而在宿主大面上破洞；
//! - 离群碎楔按绝对体积/面积及相对占比双重门槛剔除，绝不按包围盒比例焊顶点。

use std::collections::HashMap;

use aios_core::shape::pdms_shape::PlantMesh;
use glam::{DVec2, DVec3};
use parry3d::bounding_volume::Aabb;
use parry3d::math::Point;

/// 共面/重合判定绝对容差（mm），与 libgm `restol_` / `normtol_` 及 ISSUE-022 同源。
pub const COPLANAR_TOL_MM: f64 = crate::libgm_discretise::RES_TOL_MM;

/// libgm `doFacetCancellation` 硬编码反向面法线夹角下限（度）。
pub const OPPOSITE_ANGLE_DEG: f64 = 175.0;

/// `cos(175°)`：反向面对消的法线点积上限（`dot <= OPPOSITE_NORMAL_COS`）。
pub const OPPOSITE_NORMAL_COS: f64 = -0.996_194_698_091_745_5;

/// `cos(5°)`：同向共面重复面判定的法线点积下限（`dot >= SAME_NORMAL_COS`）。
pub const SAME_NORMAL_COS: f64 = 0.996_194_698_091_745_5;

/// 离群微米级碎屑壳的绝对体积上限（mm³）：0.1 mm 立方体量级，布尔碎屑通常在 1e-7 mm³。
pub const MICRO_SHELL_MAX_VOL_MM3: f64 = 1e-3;

/// 离群微米级碎屑壳的绝对表面积上限（mm²）。
pub const MICRO_SHELL_MAX_AREA_MM2: f64 = 0.05;

/// 离群碎屑壳同时必须小于整体体积/面积的该比例，保护真实小型独立部件。
const MICRO_SHELL_REL_LIMIT: f64 = 1e-5;

/// 二维多边形差集判空时的剩余面积比例上限（覆盖三角形已按 `tol` 外扩，全包围时剩余理论为 0）。
const ENCLOSURE_AREA_EPS_RATIO: f64 = 1e-5;

/// 二维裁剪的绝对面积零阈值（mm²）。
const POLY_AREA_EPS: f64 = 1e-10;

/// 病态高重叠平面上的单三角裁剪片段数上限，超出时保守不删。
const MAX_CLIP_FRAGMENTS: usize = 256;

/// 紧急回退开关：设为 `0` / `false` / `off` 时跳过生产写出链上的共面清理。
pub const COPLANAR_CLEAN_ENV: &str = "AIOS_MESH_COPLANAR_CLEAN";

/// 只读检测或清理执行后的统计报告。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct CoplanarAuditReport {
    pub input_triangles: usize,
    pub output_triangles: usize,
    /// 零面积或索引越界的退化三角形剔除数。
    pub degenerate_removed: usize,
    /// 共面同向重复或被同向大面完全覆盖的三角形去重数。
    pub duplicate_same_normal_removed: usize,
    /// 共面反向全包围对消掉的三角形总数（双向全包围每对计 2，单向被遮挡小面计 1）。
    pub opposite_cancelled_triangles: usize,
    /// 双向全包围共面反向对消的成对数（估算对数：双向移除数的一半，向下取整）。
    pub opposite_mutual_pairs: usize,
    /// 小面被反向大面全包围的单向消隐数（大面保留不破洞，隐藏小面剔除）。
    pub opposite_occluded_removed: usize,
    /// 剔除的离群微米级碎屑壳数量与对应三角形数。
    pub micro_shells_removed: usize,
    pub micro_shell_triangles_removed: usize,
    /// 仅部分重叠、因未满足全包围而保守保留的共面反向面对数（只读观测项）。
    pub partial_opposite_overlaps: usize,
}

impl CoplanarAuditReport {
    pub const fn removed_total(&self) -> usize {
        self.input_triangles.saturating_sub(self.output_triangles)
    }

    pub const fn has_findings(&self) -> bool {
        self.removed_total() > 0 || self.partial_opposite_overlaps > 0
    }
}

/// 生产写出链是否启用共面清理（默认启用；设 `AIOS_MESH_COPLANAR_CLEAN=0/false/off` 可即时关闭）。
pub fn coplanar_clean_enabled() -> bool {
    match std::env::var(COPLANAR_CLEAN_ENV) {
        Ok(val) => !matches!(
            val.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
        Err(_) => true,
    }
}

/// 只读检测一份 `PlantMesh` 里的共面反向面、同向重复面、离群碎屑壳与部分重叠面。
pub fn inspect_coplanar_faces(mesh: &PlantMesh) -> CoplanarAuditReport {
    inspect_coplanar_faces_with_tol(mesh, COPLANAR_TOL_MM)
}

/// 以指定绝对容差（mm）执行只读检测。
pub fn inspect_coplanar_faces_with_tol(mesh: &PlantMesh, tol: f64) -> CoplanarAuditReport {
    analyze_mesh(mesh, tol).1
}

/// 使用默认容差 [`COPLANAR_TOL_MM`] 清理 `PlantMesh` 中的共面重合面与离群碎屑壳。
pub fn clean_coplanar_mesh(mesh: &PlantMesh) -> (PlantMesh, CoplanarAuditReport) {
    clean_coplanar_mesh_with_tol(mesh, COPLANAR_TOL_MM)
}

/// 使用指定绝对容差（mm）清理 `PlantMesh`。
pub fn clean_coplanar_mesh_with_tol(
    mesh: &PlantMesh,
    tol: f64,
) -> (PlantMesh, CoplanarAuditReport) {
    let (removed, report) = analyze_mesh(mesh, tol);
    if report.removed_total() == 0 {
        return (mesh.clone(), report);
    }
    let cleaned = rebuild_mesh(mesh, &removed);
    (cleaned, report)
}

/// 生产写出入口：开关开启时执行清理；若网格本就干净则原样零拷贝返回（逐位不变）；
/// 若清理意外消空非空网格则记录告警并保守回退原网格，避免下游把可见构件判成空网格。
pub fn clean_coplanar_mesh_if_enabled(mesh: PlantMesh) -> PlantMesh {
    if !coplanar_clean_enabled() || mesh.indices.len() < 3 || mesh.vertices.is_empty() {
        return mesh;
    }
    let (removed, report) = analyze_mesh(&mesh, COPLANAR_TOL_MM);
    if report.removed_total() == 0 {
        return mesh;
    }
    if report.output_triangles == 0 {
        log::warn!(
            "[mesh-coplanar-clean] 清理会消空全部 {} 个三角形（opp={} dup={} micro={}），保守保留原网格",
            report.input_triangles,
            report.opposite_cancelled_triangles,
            report.duplicate_same_normal_removed,
            report.micro_shell_triangles_removed,
        );
        return mesh;
    }
    rebuild_mesh(&mesh, &removed)
}

#[derive(Clone, Copy)]
struct TriMeta {
    orig_idx: usize,
    p: [DVec3; 3],
    normal: DVec3,
    plane_d: f64,
    area: f64,
    min: [f64; 3],
    max: [f64; 3],
}

fn canonical_f32_bits(v: glam::Vec3) -> [u32; 3] {
    let norm = |x: f32| {
        if x == 0.0 {
            0.0f32.to_bits()
        } else {
            x.to_bits()
        }
    };
    [norm(v.x), norm(v.y), norm(v.z)]
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let grand = self.parent[self.parent[x]];
            self.parent[x] = grand;
            x = grand;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            if ra < rb {
                self.parent[rb] = ra;
            } else {
                self.parent[ra] = rb;
            }
        }
    }
}

fn analyze_mesh(mesh: &PlantMesh, tol: f64) -> (Vec<bool>, CoplanarAuditReport) {
    let tri_count = mesh.indices.len() / 3;
    let mut report = CoplanarAuditReport {
        input_triangles: tri_count,
        output_triangles: tri_count,
        ..Default::default()
    };
    let mut removed = vec![false; tri_count];
    if tri_count == 0 || mesh.vertices.is_empty() || !(tol > 0.0 && tol.is_finite()) {
        return (removed, report);
    }

    // 0. 构造有效三角形元数据，过滤零面积与越界退化面。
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
        let min = [
            p0.x.min(p1.x).min(p2.x),
            p0.y.min(p1.y).min(p2.y),
            p0.z.min(p1.z).min(p2.z),
        ];
        let max = [
            p0.x.max(p1.x).max(p2.x),
            p0.y.max(p1.y).max(p2.y),
            p0.z.max(p1.z).max(p2.z),
        ];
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

    if metas.is_empty() {
        report.output_triangles = 0;
        return (removed, report);
    }

    // 1. 离群微米级碎屑壳（disconnected micro-shells）剔除。
    //    按精确 f32 坐标位模式连通，避免按包围盒比例焊点误伤真实相邻顶点。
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
        let entry = comp_stats
            .entry(root)
            .or_insert_with(|| (Vec::new(), 0.0, 0.0));
        entry.0.push(m_idx);
        entry.1 += meta.area;
        entry.2 += meta.p[0].dot(meta.p[1].cross(meta.p[2]));
        total_area += meta.area;
    }
    if comp_stats.len() >= 2 {
        let total_vol: f64 = comp_stats
            .values()
            .map(|(_, _, vol6)| vol6.abs() / 6.0)
            .sum();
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

    // 收集仍在存活的元数据下标（后续在局部数组 active 上操作）。
    let active: Vec<TriMeta> = metas.into_iter().filter(|m| !removed[m.orig_idx]).collect();
    if active.len() < 2 {
        report.output_triangles = active.len();
        return (removed, report);
    }

    // 2. 沿最宽轴排序扫描（sweep-and-prune），找出 AABB 扩展 tol 后相交且共面的同向/反向候选对。
    let extents = [
        global_max[0] - global_min[0],
        global_max[1] - global_min[1],
        global_max[2] - global_min[2],
    ];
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
            if tu.max[other_a] + tol < tv.min[other_a]
                || tv.max[other_a] + tol < tu.min[other_a]
                || tu.max[other_b] + tol < tv.min[other_b]
                || tv.max[other_b] + tol < tu.min[other_b]
            {
                continue;
            }
            let dp = tu.normal.dot(tv.normal);
            if dp >= SAME_NORMAL_COS {
                if triangles_coplanar(tu, tv, tol) {
                    same_adj[u].push(v);
                    same_adj[v].push(u);
                }
            } else if dp <= OPPOSITE_NORMAL_COS && triangles_coplanar(tu, tv, tol) {
                opp_adj[u].push(v);
                opp_adj[v].push(u);
            }
        }
    }

    // 3. 共面同向重复面 / 被同向大面全覆盖的冗余面去重。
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
                // 严格更大的同向面可覆盖小面；面积等价时保留原下标更小者（确定性去重）。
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
        if is_fully_covered_by_coplanar_set(tu, &covering, &active, tol) {
            dropped_active[u] = true;
            removed[tu.orig_idx] = true;
            report.duplicate_same_normal_removed += 1;
        }
    }

    // 4. 共面反向全包围对消（libgm `doFacetCancellation` / `cancelFacets` 口径）。
    //    先对全部存活三角形同步评估「是否被对向共面集 100% 包围」，再统一标记移除，
    //    保证双向全包围（含对角线翻转的接触面）两侧同时对消，单向贴面只消被遮挡小面而不破大面。
    let mut opp_covered = vec![false; active.len()];
    let mut opp_active_neighbors: Vec<Vec<usize>> = vec![Vec::new(); active.len()];
    for u in 0..active.len() {
        if dropped_active[u] || opp_adj[u].is_empty() {
            continue;
        }
        let neighbors: Vec<usize> = opp_adj[u]
            .iter()
            .copied()
            .filter(|&v| !dropped_active[v])
            .collect();
        if neighbors.is_empty() {
            continue;
        }
        if is_fully_covered_by_coplanar_set(&active[u], &neighbors, &active, tol) {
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

    // 统计保守保留的部分重叠反向面对数（供只读体检观察）。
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
            if triangle_intersection_area_2d(tri_u, tri_v) > 1e-4 {
                report.partial_opposite_overlaps += 1;
            }
        }
    }

    report.output_triangles = removed.iter().filter(|&&r| !r).count();
    (removed, report)
}

fn triangles_coplanar(a: &TriMeta, b: &TriMeta, tol: f64) -> bool {
    a.p.iter()
        .all(|&pt| (b.normal.dot(pt) - b.plane_d).abs() <= tol)
        && b.p
            .iter()
            .all(|&pt| (a.normal.dot(pt) - a.plane_d).abs() <= tol)
}

fn plane_basis(n: DVec3) -> (DVec3, DVec3) {
    let helper = if n.x.abs() < 0.9 { DVec3::X } else { DVec3::Y };
    let u = n.cross(helper).normalize();
    let v = n.cross(u).normalize();
    (u, v)
}

fn cross_2d(a: DVec2, b: DVec2) -> f64 {
    a.x * b.y - a.y * b.x
}

fn project_tri_ccw(pts: [DVec3; 3], origin: DVec3, u: DVec3, v: DVec3) -> [DVec2; 3] {
    let mut tri = [
        DVec2::new((pts[0] - origin).dot(u), (pts[0] - origin).dot(v)),
        DVec2::new((pts[1] - origin).dot(u), (pts[1] - origin).dot(v)),
        DVec2::new((pts[2] - origin).dot(u), (pts[2] - origin).dot(v)),
    ];
    if cross_2d(tri[1] - tri[0], tri[2] - tri[0]) < 0.0 {
        tri.swap(1, 2);
    }
    tri
}

fn polygon_area_2d(poly: &[DVec2]) -> f64 {
    if poly.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    let p0 = poly[0];
    for i in 1..(poly.len() - 1) {
        sum += cross_2d(poly[i] - p0, poly[i + 1] - p0);
    }
    0.5 * sum.abs()
}

/// 保留满足 `n · q >= c` 的半平面内的凸多边形部分（Sutherland-Hodgman）。
fn clip_polygon_halfplane(poly: &[DVec2], n: DVec2, c: f64) -> Vec<DVec2> {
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

/// 计算两个未外扩 CCW 二维三角形的精确交集面积。
fn triangle_intersection_area_2d(a: [DVec2; 3], b: [DVec2; 3]) -> f64 {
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
        poly = clip_polygon_halfplane(&poly, inward, c);
        if poly.len() < 3 {
            return 0.0;
        }
    }
    polygon_area_2d(&poly)
}

/// 构造 CCW 三角形按绝对量 `tol` 外扩后的凸区域半平面集合：
/// 3 条外移 `tol` 的边半平面 + 4 条外扩 `tol` 的 2D 包围盒半平面（防止锐角斜接无限伸长）。
fn expanded_triangle_halfplanes(tri: [DVec2; 3], tol: f64) -> Vec<(DVec2, f64)> {
    let mut planes = Vec::with_capacity(7);
    for k in 0..3 {
        let p0 = tri[k];
        let p1 = tri[(k + 1) % 3];
        let edge = p1 - p0;
        let len = edge.length();
        if len <= 1e-15 {
            return Vec::new();
        }
        let inward = DVec2::new(-edge.y / len, edge.x / len);
        planes.push((inward, inward.dot(p0) - tol));
    }
    let min_x = tri[0].x.min(tri[1].x).min(tri[2].x) - tol;
    let max_x = tri[0].x.max(tri[1].x).max(tri[2].x) + tol;
    let min_y = tri[0].y.min(tri[1].y).min(tri[2].y) - tol;
    let max_y = tri[0].y.max(tri[1].y).max(tri[2].y) + tol;
    planes.push((DVec2::X, min_x));
    planes.push((-DVec2::X, -max_x));
    planes.push((DVec2::Y, min_y));
    planes.push((-DVec2::Y, -max_y));
    planes
}

/// 从一组互不相交的凸多边形中精确减去一个凸半平面交集 `H = ⋂ { n·q >= c }`。
fn subtract_convex_region(
    polys: Vec<Vec<DVec2>>,
    halfplanes: &[(DVec2, f64)],
) -> Option<Vec<Vec<DVec2>>> {
    let mut out = Vec::with_capacity(polys.len() + 4);
    for poly in polys {
        let mut inside = poly;
        for &(n, c) in halfplanes {
            if inside.len() < 3 {
                break;
            }
            let outside = clip_polygon_halfplane(&inside, -n, -c);
            if polygon_area_2d(&outside) > POLY_AREA_EPS {
                out.push(outside);
                if out.len() > MAX_CLIP_FRAGMENTS {
                    return None;
                }
            }
            inside = clip_polygon_halfplane(&inside, n, c);
        }
    }
    Some(out)
}

/// 判断 `a` 的三个顶点是否在 `tol` 内逐一匹配 `b` 的三个顶点（允许任意置换）。
fn vertices_match_within_tol(a: [DVec2; 3], b: [DVec2; 3], tol: f64) -> bool {
    let tol2 = tol * tol;
    const PERMS: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    PERMS.iter().any(|perm| {
        a[0].distance_squared(b[perm[0]]) <= tol2
            && a[1].distance_squared(b[perm[1]]) <= tol2
            && a[2].distance_squared(b[perm[2]]) <= tol2
    })
}

/// 判断三角形 `target` 是否被同平面上的覆盖集 `cover_indices` 100% 包围（容差 `tol`）：
/// 1. 先核验未外扩二维交集总面积（或三顶点逐点在 `tol` 内匹配），防止仅共边邻接的窄三角形被外扩误吞；
/// 2. 再用外扩 `tol` 的覆盖三角形依次做精确二维凸差集，要求未覆盖残余面积 ≤ `ENCLOSURE_AREA_EPS_RATIO * area(target)`。
fn is_fully_covered_by_coplanar_set(
    target: &TriMeta,
    cover_indices: &[usize],
    all: &[TriMeta],
    tol: f64,
) -> bool {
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
        let inter = triangle_intersection_area_2d(tri_t, tri_c);
        let vmatch = vertices_match_within_tol(tri_t, tri_c, tol);
        if inter > POLY_AREA_EPS || vmatch {
            unexpanded_overlap += inter;
            exact_vertex_match |= vmatch;
            covering_tris.push(tri_c);
        }
    }

    // 关键防误杀门：未外扩状态下必须有实质内部重叠（至少 50% 面积）或三顶点在 tol 内逐点重合。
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
        let Some(next) = subtract_convex_region(remaining, &planes) else {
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

fn rebuild_mesh(mesh: &PlantMesh, removed: &[bool]) -> PlantMesh {
    let surviving_tris = removed.iter().filter(|&&r| !r).count();
    if surviving_tris == 0 {
        return PlantMesh {
            indices: Vec::new(),
            vertices: Vec::new(),
            normals: Vec::new(),
            wire_vertices: mesh.wire_vertices.clone(),
            aabb: None,
        };
    }

    let has_normals = mesh.normals.len() == mesh.vertices.len();
    let mut remap: Vec<u32> = vec![u32::MAX; mesh.vertices.len()];
    let mut vertices = Vec::with_capacity(surviving_tris * 3);
    let mut normals = if has_normals {
        Vec::with_capacity(surviving_tris * 3)
    } else {
        Vec::new()
    };
    let mut indices = Vec::with_capacity(surviving_tris * 3);
    let mut aabb = Aabb::new_invalid();

    for (t_idx, tri) in mesh.indices.chunks_exact(3).enumerate() {
        if removed[t_idx] {
            continue;
        }
        for &old_idx in tri {
            let old = old_idx as usize;
            let new_idx = if remap[old] != u32::MAX {
                remap[old]
            } else {
                let assigned = vertices.len() as u32;
                let v = mesh.vertices[old];
                vertices.push(v);
                if has_normals {
                    normals.push(mesh.normals[old]);
                }
                aabb.take_point(Point::new(v.x, v.y, v.z));
                remap[old] = assigned;
                assigned
            };
            indices.push(new_idx);
        }
    }

    PlantMesh {
        indices,
        vertices,
        normals,
        wire_vertices: mesh.wire_vertices.clone(),
        aabb: Some(aabb),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    fn read_mesh_file(path: &std::path::Path) -> anyhow::Result<PlantMesh> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            PlantMesh::des_mesh_file(&path)
        }))
        .map_err(|_| anyhow::anyhow!("{} mesh 文件损坏", path.display()))?
        .map_err(|e| anyhow::anyhow!("read mesh {}: {e}", path.display()))
    }

    fn mesh_from_triangles(tris: &[[Vec3; 3]]) -> PlantMesh {
        let mut vertices = Vec::with_capacity(tris.len() * 3);
        let mut normals = Vec::with_capacity(tris.len() * 3);
        let mut indices = Vec::with_capacity(tris.len() * 3);
        let mut aabb = Aabb::new_invalid();
        for &[a, b, c] in tris {
            let base = vertices.len() as u32;
            let n = (b - a).cross(c - a).try_normalize().unwrap_or(Vec3::Z);
            for p in [a, b, c] {
                vertices.push(p);
                normals.push(n);
                aabb.take_point(Point::new(p.x, p.y, p.z));
            }
            indices.extend([base, base + 1, base + 2]);
        }
        let aabb = (!vertices.is_empty()).then_some(aabb);
        PlantMesh {
            indices,
            vertices,
            normals,
            wire_vertices: Vec::new(),
            aabb,
        }
    }

    /// 验收 1：两个共面反向三角（同位置、法线相反）→ 对消后三角数为 0。
    #[test]
    fn coplanar_opposite_triangles_cancel_to_zero() {
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(100.0, 0.0, 0.0);
        let c = Vec3::new(0.0, 100.0, 0.0);
        let mesh = mesh_from_triangles(&[[a, b, c], [a, c, b]]);

        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(report.input_triangles, 2);
        assert_eq!(report.output_triangles, 0);
        assert_eq!(report.opposite_cancelled_triangles, 2);
        assert_eq!(report.opposite_mutual_pairs, 1);
        assert!(cleaned.indices.is_empty());
        assert!(cleaned.vertices.is_empty());
    }

    /// 验收 2：两个共面同向重复三角 → 去重后为 1。
    #[test]
    fn coplanar_same_normal_duplicates_deduplicate_to_one() {
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(100.0, 0.0, 0.0);
        let c = Vec3::new(0.0, 100.0, 0.0);
        let mesh = mesh_from_triangles(&[[a, b, c], [a, b, c]]);

        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(report.input_triangles, 2);
        assert_eq!(report.output_triangles, 1);
        assert_eq!(report.duplicate_same_normal_removed, 1);
        assert_eq!(cleaned.indices.len(), 3);
    }

    /// 验收 3：法线夹角 174° 的近共面反向三角 → 不对消（门槛 175°）；176° 且距离在容差内 → 对消。
    #[test]
    fn opposite_angle_threshold_is_strictly_175_degrees() {
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(0.4, 0.0, 0.0);
        let c = Vec3::new(0.0, 0.4, 0.0);

        // 绕 X 轴旋转 6° → 两面夹角 174°（小于 175° 门槛），在 0.4 mm 宽上 z 偏移 ≈ 0.0418 mm < 0.051 mm。
        let tilt_174 = 6.0_f32.to_radians();
        let c_174 = Vec3::new(0.0, 0.4 * tilt_174.cos(), 0.4 * tilt_174.sin());
        let mesh_174 = mesh_from_triangles(&[[a, b, c], [a, c_174, b]]);
        let (cleaned_174, report_174) = clean_coplanar_mesh(&mesh_174);
        assert_eq!(
            cleaned_174.indices.len() / 3,
            2,
            "174° 低于 175° 门槛，不得对消: {report_174:?}"
        );

        // 绕 X 轴旋转 4° → 两面夹角 176°（满足 ≥ 175°），z 偏移 ≈ 0.0279 mm < 0.051 mm。
        let tilt_176 = 4.0_f32.to_radians();
        let c_176 = Vec3::new(0.0, 0.4 * tilt_176.cos(), 0.4 * tilt_176.sin());
        let mesh_176 = mesh_from_triangles(&[[a, b, c], [a, c_176, b]]);
        let (cleaned_176, report_176) = clean_coplanar_mesh(&mesh_176);
        assert_eq!(
            cleaned_176.indices.len() / 3,
            0,
            "176° 且在 0.051mm 内应双向对消: {report_176:?}"
        );
    }

    /// 对角线翻转的拼接面：两块贴合正方体在 x=0 面上分别按两条相反对角线剖分，
    /// 4 个接触面三角必须全部成对对消（24 → 20）。
    #[test]
    fn touching_quads_with_flipped_diagonals_cancel_cleanly() {
        let p0 = Vec3::new(0.0, 0.0, 0.0);
        let p1 = Vec3::new(0.0, 50.0, 0.0);
        let p2 = Vec3::new(0.0, 50.0, 50.0);
        let p3 = Vec3::new(0.0, 0.0, 50.0);
        // +X 朝向按 p0-p2 剖分；-X 朝向按 p1-p3 剖分。
        let mesh = mesh_from_triangles(&[[p0, p1, p2], [p0, p2, p3], [p1, p0, p3], [p1, p3, p2]]);
        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(report.opposite_cancelled_triangles, 4);
        assert_eq!(cleaned.indices.len(), 0);
    }

    /// 模拟真实 SJOI 端板与 0.005 mm 外贴面螺栓垫圈背贴面：
    /// 仅剔除被完全遮挡的小面，大端板保持完整不破洞。
    #[test]
    fn small_occluded_opposite_face_removed_without_punching_host_plate() {
        // 大端板（z = 0，法线 +Z，100×100）
        let p0 = Vec3::new(0.0, 0.0, 0.0);
        let p1 = Vec3::new(100.0, 0.0, 0.0);
        let p2 = Vec3::new(100.0, 100.0, 0.0);
        let p3 = Vec3::new(0.0, 100.0, 0.0);
        // 贴面小垫圈背面（z = -0.005，法线 -Z，20×20 落在板内）
        let q0 = Vec3::new(40.0, 40.0, -0.005);
        let q1 = Vec3::new(60.0, 40.0, -0.005);
        let q2 = Vec3::new(60.0, 60.0, -0.005);
        let q3 = Vec3::new(40.0, 60.0, -0.005);

        let mesh = mesh_from_triangles(&[[p0, p1, p2], [p0, p2, p3], [q0, q2, q1], [q0, q3, q2]]);
        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(report.opposite_occluded_removed, 2);
        assert_eq!(report.opposite_cancelled_triangles, 2);
        assert_eq!(cleaned.indices.len() / 3, 2, "大端板两张三角必须完整保留");
    }

    /// 模拟部分重叠的反向共面（如 SCTN 局部台阶 z∈[-5,-2.5] vs z∈[-17,-3]）：
    /// 未满足全包围时保守保留不破洞，并在只读报告中计入 `partial_opposite_overlaps`。
    #[test]
    fn partially_overlapping_opposite_faces_are_preserved_and_counted() {
        let a = [
            Vec3::new(0.0, 0.0, -2.5),
            Vec3::new(100.0, 0.0, -2.5),
            Vec3::new(100.0, 0.0, -5.0),
        ];
        let b = [
            Vec3::new(0.0, 0.0, -3.0),
            Vec3::new(100.0, 0.0, -17.0),
            Vec3::new(100.0, 0.0, -3.0),
        ];
        let mesh = mesh_from_triangles(&[a, b]);
        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(cleaned.indices.len() / 3, 2);
        assert_eq!(report.opposite_cancelled_triangles, 0);
        assert_eq!(report.partial_opposite_overlaps, 1);
    }

    /// 防误杀：平面上共享边的合法窄三角形（高 0.02 mm < 0.051 mm）不得被相邻大三角误吞。
    #[test]
    fn adjacent_thin_coplanar_triangle_sharing_edge_is_not_falsely_deduplicated() {
        let big = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(100.0, 0.0, 0.0),
            Vec3::new(0.0, 100.0, 0.0),
        ];
        // 与 big 共享底边 (0,0)-(100,0)，但在 y < 0 一侧（高 0.02 mm），同向 +Z。
        let adjacent_thin = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(50.0, -0.02, 0.0),
            Vec3::new(100.0, 0.0, 0.0),
        ];
        let mesh = mesh_from_triangles(&[big, adjacent_thin]);
        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(report.duplicate_same_normal_removed, 0);
        assert_eq!(cleaned.indices.len() / 3, 2);
    }

    /// 防误杀：厚度 0.2 mm（> 0.051 mm）的合法薄板不得被对消。
    #[test]
    fn thin_plate_above_tolerance_is_preserved() {
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(100.0, 0.0, 0.0);
        let c = Vec3::new(0.0, 100.0, 0.0);
        let dz = Vec3::new(0.0, 0.0, 0.2);
        let mesh = mesh_from_triangles(&[[a, b, c], [a + dz, c + dz, b + dz]]);
        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(report.removed_total(), 0);
        assert_eq!(cleaned.indices.len() / 3, 2);
    }

    /// 生产兜底：若整份网格恰好全由互消面对组成，`clean_coplanar_mesh_if_enabled` 保留原网格不产出空网格。
    #[test]
    fn production_hook_refuses_to_empty_a_non_empty_mesh() {
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(10.0, 0.0, 0.0);
        let c = Vec3::new(0.0, 10.0, 0.0);
        let mesh = mesh_from_triangles(&[[a, b, c], [a, c, b]]);
        let kept = clean_coplanar_mesh_if_enabled(mesh);
        assert_eq!(kept.indices.len() / 3, 2);
    }

    #[cfg(feature = "manifold")]
    #[test]
    fn touching_manifold_cubes_cancel_internal_interface_faces() {
        use crate::manifold_csg::{dmat4_to_affine4x3, manifolds_to_plant_mesh};
        use e3d_model::csg::Manifold;
        use glam::DMat4;

        // 两个 20×20×20 立方体在 x=10 处端面紧贴（反向共面完全重合）。
        let left = Manifold::cube(20.0, 20.0, 20.0, true);
        let right = Manifold::cube(20.0, 20.0, 20.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(20.0, 0.0, 0.0)),
        ));
        let raw = manifolds_to_plant_mesh(&[left, right]);
        assert_eq!(raw.indices.len() / 3, 24);

        let (cleaned, report) = clean_coplanar_mesh(&raw);
        assert_eq!(report.opposite_cancelled_triangles, 4);
        assert_eq!(cleaned.indices.len() / 3, 20);
        assert_eq!(
            crate::mesh_assert::mesh_volume(&cleaned).round(),
            16_000.0
        );
    }

    #[cfg(feature = "manifold")]
    #[test]
    fn partially_overlapping_cubes_stay_24_triangles() {
        use crate::manifold_csg::{dmat4_to_affine4x3, manifolds_to_plant_mesh};
        use e3d_model::csg::Manifold;
        use glam::DMat4;

        // 与 `independent_parts_are_concatenated_without_boolean_union` 完全同形。
        let left = Manifold::cube(20.0, 20.0, 20.0, true);
        let right = Manifold::cube(20.0, 20.0, 20.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(10.0, 0.0, 0.0)),
        ));
        let raw = manifolds_to_plant_mesh(&[left, right]);
        let (cleaned, report) = clean_coplanar_mesh(&raw);
        assert_eq!(report.removed_total(), 0);
        assert_eq!(cleaned.indices.len() / 3, 24);
    }

    #[cfg(feature = "manifold")]
    #[test]
    fn detached_micro_shells_are_removed_without_affecting_main_body() {
        use crate::manifold_csg::{
            dmat4_to_affine4x3, manifolds_to_plant_mesh, plant_mesh_to_manifold,
        };
        use e3d_model::csg::Manifold;
        use glam::DMat4;

        let body = Manifold::cube(100.0, 100.0, 100.0, true);
        let debris_a = Manifold::cube(0.02, 0.02, 0.02, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(60.0, 0.0, 0.0)),
        ));
        let debris_b = Manifold::cube(0.01, 0.01, 0.01, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(-60.0, 0.0, 0.0)),
        ));
        let raw = manifolds_to_plant_mesh(&[body, debris_a, debris_b]);
        assert_eq!(raw.indices.len() / 3, 36);

        let (cleaned, report) = clean_coplanar_mesh(&raw);
        assert_eq!(report.micro_shells_removed, 2);
        assert_eq!(report.micro_shell_triangles_removed, 24);
        assert_eq!(cleaned.indices.len() / 3, 12);
        let roundtrip = plant_mesh_to_manifold(&cleaned, DMat4::IDENTITY).expect("valid manifold");
        assert_eq!(roundtrip.genus(), 0);
        assert!((roundtrip.volume() - 1_000_000.0).abs() < 1e-3);
    }

    /// 验收 4 & 回归钉：相切球面穹顶（与 `rm13_dome_pane_minus_nrev_is_a_hemisphere` 同源）
    /// 经共面与碎楔清理后亏格仍为 0、体积偏差不超 0.1%。
    #[cfg(feature = "manifold")]
    #[test]
    fn rm13_dome_tangent_sliver_cleanup_preserves_genus_and_volume() {
        use crate::manifold_csg::{
            dmat4_to_affine4x3, manifold_to_plant_mesh, manifolds_to_plant_mesh,
            plant_mesh_to_manifold, subtract_negatives,
        };
        use e3d_model::csg::Manifold;
        use glam::DMat4;

        let radius = 23400.0_f64;
        // 与 RM13 穹顶同源：球体减下半盒并贴壁圆柱差集（赤道相切）。
        let sphere = Manifold::sphere(radius, 96);
        let lower_half = Manifold::cube(radius * 3.0, radius * 3.0, radius * 2.0, true).transform(
            &dmat4_to_affine4x3(DMat4::from_translation(DVec3::new(0.0, 0.0, -radius))),
        );
        let hemisphere = subtract_negatives(sphere, &[lower_half]);
        // 额外拼入模拟共壁相切残片（离群微米碎楔）测试清理。
        let sliver = Manifold::cube(0.02, 0.02, 0.005, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(radius + 1.0, 0.0, 0.0)),
        ));
        let raw = manifolds_to_plant_mesh(&[hemisphere.clone(), sliver]);
        let (cleaned, report) = clean_coplanar_mesh(&raw);
        assert_eq!(report.micro_shells_removed, 1);
        let roundtrip =
            plant_mesh_to_manifold(&cleaned, DMat4::IDENTITY).expect("dome stays manifold");
        assert_eq!(roundtrip.genus(), 0);
        let expected_vol = hemisphere.volume();
        assert!(
            (roundtrip.volume() - expected_vol).abs() <= expected_vol * 1e-3,
            "体积偏差超 0.1%: got={}, expected={}",
            roundtrip.volume(),
            expected_vol
        );

        // ISSUE-022 回归钉：出口面差 0.01 mm 的穿透洞经清理后仍保持亏格 1。
        let block = Manifold::cube(200.0, 100.0, 200.0, true);
        let neg = Manifold::cube(80.0, 109.99, 80.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(0.0, -5.005, 0.0)),
        ));
        let cut = subtract_negatives(block, &[neg]);
        let cut_mesh = manifold_to_plant_mesh(&cut);
        let (cleaned_cut, _) = clean_coplanar_mesh(&cut_mesh);
        let cut_roundtrip =
            plant_mesh_to_manifold(&cleaned_cut, DMat4::IDENTITY).expect("cut stays manifold");
        assert_eq!(cut_roundtrip.genus(), 1);
    }

    /// 现场真实 `.mesh` 资产只读抽检与不变量核对（手工运行：
    /// `AIOS_AUDIT_MESH_DIR=... [AIOS_AUDIT_MESH_PREFIX=e3d_baked_v2_] cargo test --lib live_audit_assets_meshes_coplanar -- --ignored --nocapture`）。
    #[test]
    #[ignore]
    fn live_audit_assets_meshes_coplanar() {
        let dir_buf = std::env::var_os("AIOS_AUDIT_MESH_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("assets/meshes"));
        let prefix = std::env::var("AIOS_AUDIT_MESH_PREFIX").unwrap_or_default();
        let limit: usize = std::env::var("AIOS_AUDIT_MESH_LIMIT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(3000);
        let dir = dir_buf.as_path();
        if !dir.is_dir() {
            return;
        }
        if let Ok(fname) = std::env::var("AIOS_AUDIT_INSPECT_FILE") {
            let path = dir.join(&fname);
            let mesh =
                read_mesh_file(&path).expect("read inspect");
            let (cleaned, report) = clean_coplanar_mesh(&mesh);
            let v_before = crate::mesh_assert::mesh_volume(&mesh);
            let v_after = crate::mesh_assert::mesh_volume(&cleaned);
            println!(
                "[inspect {fname}] tris={}->{} vol={v_before:.4}->{v_after:.4} aabb_before={:?} aabb_after={:?} report={report:?}",
                mesh.indices.len() / 3,
                cleaned.indices.len() / 3,
                mesh.aabb,
                cleaned.aabb
            );
            for (i, tri) in mesh.indices.chunks_exact(3).take(12).enumerate() {
                println!(
                    "  tri[{i}]: {:?} {:?} {:?}",
                    mesh.vertices[tri[0] as usize],
                    mesh.vertices[tri[1] as usize],
                    mesh.vertices[tri[2] as usize],
                );
            }
            return;
        }

        let mut scanned = 0usize;
        let mut affected = 0usize;
        let mut cleaned_files = 0usize;
        let mut total_in_tris = 0usize;
        let mut total_out_tris = 0usize;
        let mut total_opp = 0usize;
        let mut total_mutual_pairs = 0usize;
        let mut total_occluded = 0usize;
        let mut total_dup = 0usize;
        let mut total_micro_shells = 0usize;
        let mut total_micro_tris = 0usize;
        let mut total_partial = 0usize;
        let mut aabb_drift_over_tol = 0usize;
        let mut vol_drift_over_1pct = 0usize;
        let mut emptied = 0usize;
        let mut samples = Vec::<String>::new();
        let mut anomalies = Vec::<String>::new();
        for entry in std::fs::read_dir(dir)
            .expect("read assets/meshes")
            .flatten()
        {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("mesh") {
                continue;
            }
            let fname = path.file_name().unwrap_or_default().to_string_lossy();
            if !prefix.is_empty() && !fname.starts_with(&prefix) {
                continue;
            }
            if scanned >= limit {
                break;
            }
            let Ok(mesh) = read_mesh_file(&path) else {
                continue;
            };
            scanned += 1;
            let (cleaned, report) = clean_coplanar_mesh(&mesh);
            total_in_tris += report.input_triangles;
            total_out_tris += report.output_triangles;
            if report.has_findings() {
                affected += 1;
                total_opp += report.opposite_cancelled_triangles;
                total_mutual_pairs += report.opposite_mutual_pairs;
                total_occluded += report.opposite_occluded_removed;
                total_dup += report.duplicate_same_normal_removed;
                total_micro_shells += report.micro_shells_removed;
                total_micro_tris += report.micro_shell_triangles_removed;
                total_partial += report.partial_opposite_overlaps;
                if report.removed_total() > 0 {
                    cleaned_files += 1;
                    let v_before = crate::mesh_assert::mesh_volume(&mesh).abs();
                    let v_after = crate::mesh_assert::mesh_volume(&cleaned).abs();
                    let aabb_diff = match (mesh.aabb, cleaned.aabb) {
                        (Some(a), Some(b)) => (a.mins.x - b.mins.x)
                            .abs()
                            .max((a.mins.y - b.mins.y).abs())
                            .max((a.mins.z - b.mins.z).abs())
                            .max((a.maxs.x - b.maxs.x).abs())
                            .max((a.maxs.y - b.maxs.y).abs())
                            .max((a.maxs.z - b.maxs.z).abs()),
                        (Some(_), None) => f32::INFINITY,
                        _ => 0.0,
                    };
                    let vol_rel = if v_before > 1.0 {
                        (v_after - v_before).abs() / v_before
                    } else {
                        0.0
                    };
                    if report.output_triangles == 0 {
                        emptied += 1;
                    }
                    if aabb_diff > 0.1 {
                        aabb_drift_over_tol += 1;
                    }
                    if vol_rel > 0.01 {
                        vol_drift_over_1pct += 1;
                    }
                    if (aabb_diff > 0.1 || vol_rel > 0.01 || report.output_triangles == 0)
                        && anomalies.len() < 15
                    {
                        anomalies.push(format!(
                            "{fname}: {}->{} tris aabb_diff={aabb_diff:.4} vol={v_before:.2}->{v_after:.2} ({:.2}%) opp={} dup={} micro={}",
                            report.input_triangles,
                            report.output_triangles,
                            vol_rel * 100.0,
                            report.opposite_cancelled_triangles,
                            report.duplicate_same_normal_removed,
                            report.micro_shell_triangles_removed,
                        ));
                    }
                    if samples.len() < 12 {
                        samples.push(format!(
                            "{fname}: {}->{} tris aabb_diff={aabb_diff:.4} vol_rel={:.4}% (opp={} mutual_pairs={} occ={} dup={} micro={} partial={})",
                            report.input_triangles,
                            report.output_triangles,
                            vol_rel * 100.0,
                            report.opposite_cancelled_triangles,
                            report.opposite_mutual_pairs,
                            report.opposite_occluded_removed,
                            report.duplicate_same_normal_removed,
                            report.micro_shell_triangles_removed,
                            report.partial_opposite_overlaps,
                        ));
                    }
                }
            }
        }
        println!(
            "[audit {} prefix='{}'] scanned={scanned} affected={affected} cleaned_files={cleaned_files} tris={total_in_tris}->{total_out_tris} opp_tris={total_opp} (mutual_pairs={total_mutual_pairs} occ={total_occluded}) dup_tris={total_dup} micro_shells={total_micro_shells}({total_micro_tris} tris) partial_pairs={total_partial} | anomalies: emptied={emptied} aabb_gt_0.1mm={aabb_drift_over_tol} vol_gt_1pct={vol_drift_over_1pct}",
            dir.display(),
            prefix,
        );
        for s in samples {
            println!("  sample: {s}");
        }
        for a in anomalies {
            println!("  ANOMALY: {a}");
        }
    }
}
