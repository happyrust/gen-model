//! `.mesh` 写出前的共面/重合面对消、同向去重与离群碎楔清理（GitHub #369）。
//! 根因：Manifold 布尔残片、相切曲面碎楔，以及多子件拼接（`element.parts` 未并集直接拼三角）
//! 会在单份 `.mesh` 内留下共面反向贴面、共面同向重复面或离群微米碎屑壳，导致下游 3D 渲染
//! 出现 z-fighting 频闪。
//! - 绝对共面/重合容差沿用 [`crate::libgm_discretise::RES_TOL_MM`]（`0.051 mm`）；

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
pub fn clean_coplanar_mesh_with_tol(mesh: &PlantMesh, tol: f64) -> (PlantMesh, CoplanarAuditReport) {
    let (removed, report) = analyze_mesh(mesh, tol);
    if report.removed_total() == 0 {
        return (mesh.clone(), report);
    }
    let cleaned = rebuild_mesh(mesh, &removed);
    (cleaned, report)
}

/// 生产写出入口：开关开启时执行清理；若网格本就干净则原样零拷贝返回（逐位不变）；
pub fn clean_coplanar_mesh_if_enabled(mesh: PlantMesh) -> PlantMesh {
    if !coplanar_clean_enabled() {
        return mesh;
    }
    match coplanar_clean_mask(&mesh) {
        Some(removed) => apply_coplanar_clean_mask(&mesh, &removed),
        None => mesh,
    }
}

/// 生产口径（`COPLANAR_TOL_MM`）下要删的三角形掩码；`None` 表示原样保留。
/// 只读 `vertices` 与 `indices`，因此同一组顶点/索引得到同一掩码，调用方可按内容记忆。
pub fn coplanar_clean_mask(mesh: &PlantMesh) -> Option<Vec<bool>> {
    if mesh.indices.len() < 3 || mesh.vertices.is_empty() {
        return None;
    }
    let (removed, report) = analyze_mesh(mesh, COPLANAR_TOL_MM);
    if report.removed_total() == 0 {
        return None;
    }
    if report.output_triangles == 0 {
        log::warn!(
            "[mesh-coplanar-clean] 清理会消空全部 {} 个三角形（opp={} dup={} micro={}），保守保留原网格",
            report.input_triangles,
            report.opposite_cancelled_triangles,
            report.duplicate_same_normal_removed,
            report.micro_shell_triangles_removed,
        );
        return None;
    }
    Some(removed)
}

/// 按 [`coplanar_clean_mask`] 的掩码重建网格（`removed.len()` 须等于三角形数）。
pub fn apply_coplanar_clean_mask(mesh: &PlantMesh, removed: &[bool]) -> PlantMesh {
    rebuild_mesh(mesh, removed)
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
        Self { parent: (0..n).collect(), }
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
        let min = [p0.x.min(p1.x).min(p2.x), p0.y.min(p1.y).min(p2.y), p0.z.min(p1.z).min(p2.z),];
        let max = [p0.x.max(p1.x).max(p2.x), p0.y.max(p1.y).max(p2.y), p0.z.max(p1.z).max(p2.z),];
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
    //    碎屑壳面积须同时低于绝对与相对上限，而分量面积（正数之和）不小于其任一成员面积：
    //    若没有任何三角形低于该上限，则不可能存在碎屑壳，免去连通分析（绝大多数网格）。
    //    共享同一 f32 位置的三角形连通：按位置排序得到位置等价类，代替逐角哈希；
    //    并查集总以较小根为父，连通分量的根恒为其最小下标，与合并顺序无关。
    let total_area: f64 = metas.iter().fold(0.0, |acc, m| acc + m.area);
    let shell_area_limit = MICRO_SHELL_MAX_AREA_MM2.min(total_area * MICRO_SHELL_REL_LIMIT);
    if total_area > 0.0 && metas.iter().any(|m| m.area < shell_area_limit) {
        let mut uf = UnionFind::new(metas.len());
        let mut pos_keys: Vec<([u32; 3], u32)> = mesh
            .vertices
            .iter()
            .enumerate()
            .map(|(v_idx, &v)| (canonical_f32_bits(v), v_idx as u32))
            .collect();
        pos_keys.sort_unstable();
        let mut pos_class = vec![0u32; mesh.vertices.len()];
        let mut class_count = 0u32;
        for k in 0..pos_keys.len() {
            if k > 0 && pos_keys[k].0 != pos_keys[k - 1].0 {
                class_count += 1;
            }
            pos_class[pos_keys[k].1 as usize] = class_count;
        }
        let mut first_tri_at_pos = vec![usize::MAX; class_count as usize + 1];
        for (m_idx, meta) in metas.iter().enumerate() {
            let base = meta.orig_idx * 3;
            for corner in 0..3 {
                let slot = &mut first_tri_at_pos[pos_class[mesh.indices[base + corner] as usize] as usize];
                if *slot == usize::MAX {
                    *slot = m_idx;
                } else {
                    uf.union(*slot, m_idx);
                }
            }
        }
        let mut root_of = Vec::with_capacity(metas.len());
        let mut comp_count = 0usize;
        for m_idx in 0..metas.len() {
            let root = uf.find(m_idx);
            comp_count += usize::from(root == m_idx);
            root_of.push(root);
        }
        if comp_count >= 2 {
            let mut comp_area = vec![0.0_f64; metas.len()];
            let mut comp_vol6 = vec![0.0_f64; metas.len()];
            let mut comp_len = vec![0usize; metas.len()];
            for (m_idx, meta) in metas.iter().enumerate() {
                let root = root_of[m_idx];
                comp_area[root] += meta.area;
                comp_vol6[root] += meta.p[0].dot(meta.p[1].cross(meta.p[2]));
                comp_len[root] += 1;
            }
            let roots = || (0..metas.len()).filter(|&r| root_of[r] == r);
            let total_vol: f64 = roots().map(|r| comp_vol6[r].abs() / 6.0).sum();
            let mut tiny_root = vec![false; metas.len()];
            for root in roots() {
                let area = comp_area[root];
                let vol = comp_vol6[root].abs() / 6.0;
                let tiny_abs = area < MICRO_SHELL_MAX_AREA_MM2 && vol < MICRO_SHELL_MAX_VOL_MM3;
                let tiny_rel_area = total_area > 0.0 && area < total_area * MICRO_SHELL_REL_LIMIT;
                let tiny_rel_vol = total_vol == 0.0 || vol < total_vol * MICRO_SHELL_REL_LIMIT;
                if tiny_abs && tiny_rel_area && tiny_rel_vol {
                    report.micro_shells_removed += 1;
                    report.micro_shell_triangles_removed += comp_len[root];
                    tiny_root[root] = true;
                }
            }
            for (m_idx, meta) in metas.iter().enumerate() {
                if tiny_root[root_of[m_idx]] {
                    removed[meta.orig_idx] = true;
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
    let extents = [global_max[0] - global_min[0], global_max[1] - global_min[1], global_max[2] - global_min[2],];
    let sweep_axis = if extents[0] >= extents[1] && extents[0] >= extents[2] {
        0
    } else if extents[1] >= extents[2] {
        1
    } else {
        2
    };
    let other_a = (sweep_axis + 1) % 3;
    let other_b = (sweep_axis + 2) % 3;

    // 排序键 (min, max, orig_idx)：`total_order_key` 与 `f64::total_cmp` 同序，orig_idx 唯一，故不稳定排序结果唯一。
    let mut keyed: Vec<(i64, i64, usize, usize)> = active
        .iter()
        .enumerate()
        .map(|(a, m)| (total_order_key(m.min[sweep_axis]), total_order_key(m.max[sweep_axis]), m.orig_idx, a))
        .collect();
    keyed.sort_unstable();
    let order: Vec<usize> = keyed.into_iter().map(|(_, _, _, a)| a).collect();

    // 宽相只扫描法线桶邻域：同向判据 dot >= cos5° ⇒ |n_u - n_v| <= sqrt(2 - 2cos5°) ≈ 0.0873
    // < NORMAL_CELL，四舍五入后的桶坐标各分量至多差 1；反向判据同理作用于 n_u 与 -n_v，且 round
    // 关于 0 对称，cell(-n) = -cell(n)。被跳过的对必然不过法线判据。
    // 每个桶维护扫描活动表：`v.max + tol < u.min` 即原扫描的截断条件，且 u.min 单调不减，过期即永久过期。
    // 只为已占用桶坐标的包围盒（各向外扩 1）开稠密格，格内存 `桶号 + 1`、0 为空，越界探测即空桶。
    let keys: Vec<[i32; 3]> = order.iter().map(|&a| normal_cell(active[a].normal)).collect();
    let mut lo = [i32::MAX; 3];
    let mut hi = [i32::MIN; 3];
    for key in &keys {
        for axis in 0..3 {
            lo[axis] = lo[axis].min(key[axis] - 1);
            hi[axis] = hi[axis].max(key[axis] + 1);
        }
    }
    let dims = [hi[0] - lo[0] + 1, hi[1] - lo[1] + 1, hi[2] - lo[2] + 1];
    let grid_index = |k: [i32; 3]| -> Option<usize> {
        if (0..3).any(|axis| k[axis] < lo[axis] || k[axis] > hi[axis]) {
            return None;
        }
        Some((((k[0] - lo[0]) * dims[1] + (k[1] - lo[1])) * dims[2] + (k[2] - lo[2])) as usize)
    };
    let mut grid = vec![0u32; (dims[0] * dims[1] * dims[2]) as usize];
    let mut cell_keys: Vec<[i32; 3]> = Vec::new();
    let cell_id: Vec<usize> = keys
        .iter()
        .map(|&key| {
            let slot = &mut grid[grid_index(key).expect("key inside its own bounding box")];
            if *slot == 0 {
                cell_keys.push(key);
                *slot = cell_keys.len() as u32;
            }
            *slot as usize - 1
        })
        .collect();
    let cell_neighbors: Vec<Vec<usize>> = cell_keys
        .iter()
        .map(|key| {
            let mut found = Vec::new();
            for sign in [1, -1] {
                for dx in -1..=1 {
                    for dy in -1..=1 {
                        for dz in -1..=1 {
                            let probe = [sign * key[0] + dx, sign * key[1] + dy, sign * key[2] + dz];
                            let Some(idx) = grid_index(probe) else { continue };
                            if grid[idx] != 0 && !found.contains(&(grid[idx] as usize - 1)) {
                                found.push(grid[idx] as usize - 1);
                            }
                        }
                    }
                }
            }
            found
        })
        .collect();

    let mut same_adj: Vec<Vec<usize>> = vec![Vec::new(); active.len()];
    let mut opp_adj: Vec<Vec<usize>> = vec![Vec::new(); active.len()];
    // 活动表存紧凑包围盒副本，顺序扫描不触及完整 TriMeta。
    #[derive(Clone, Copy)]
    struct SweepBox {
        min: [f64; 3],
        max: [f64; 3],
        normal: DVec3,
        idx: usize,
    }
    let mut cell_active: Vec<Vec<SweepBox>> = vec![Vec::new(); cell_keys.len()];
    let mut pos_of = vec![0usize; active.len()];
    for pos_u in 0..order.len() {
        let u = order[pos_u];
        pos_of[u] = pos_u;
        let tu = &active[u];
        let bu = SweepBox { min: tu.min, max: tu.max, normal: tu.normal, idx: u };
        let u_min = bu.min[sweep_axis];
        for &cell in &cell_neighbors[cell_id[pos_u]] {
            let list = &mut cell_active[cell];
            let mut i = 0;
            while i < list.len() {
                let bv = list[i];
                if u_min > bv.max[sweep_axis] + tol {
                    list.swap_remove(i);
                    continue;
                }
                i += 1;
                // 与原扫描一致：v 为扫描序中较前者，u 为较后者。
                if bv.max[other_a] + tol < bu.min[other_a]
                    || bu.max[other_a] + tol < bv.min[other_a]
                    || bv.max[other_b] + tol < bu.min[other_b]
                    || bu.max[other_b] + tol < bv.min[other_b]
                {
                    continue;
                }
                let dp = bv.normal.dot(bu.normal);
                let v = bv.idx;
                if dp >= SAME_NORMAL_COS {
                    if triangles_coplanar(&active[v], tu, tol) {
                        same_adj[v].push(u);
                        same_adj[u].push(v);
                    }
                } else if dp <= OPPOSITE_NORMAL_COS && triangles_coplanar(&active[v], tu, tol) {
                    opp_adj[v].push(u);
                    opp_adj[u].push(v);
                }
            }
        }
        cell_active[cell_id[pos_u]].push(bu);
        // 原扫描中邻接表按扫描位置升序；处理 u 时 u 的表只含更早的伙伴，此刻排序即可，
        // 更晚的伙伴之后按位置升序追加。步骤 3/4 依赖该顺序。
        same_adj[u].sort_unstable_by_key(|&v| pos_of[v]);
        opp_adj[u].sort_unstable_by_key(|&v| pos_of[v]);
    }
    drop(cell_active);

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
        let frame = TargetFrame::new(tu);
        for &v in &opp_active_neighbors[u] {
            if v <= u || dropped_active[v] {
                continue;
            }
            // 上界（含舍入余量）已不超过阈值时精确面积必不超过阈值，免去裁剪。
            if frame.overlap_bound(&active[v].p, tol).0 <= 1e-4 {
                continue;
            }
            let tri_v = project_tri_ccw(active[v].p, tu.p[0], frame.ax_u, frame.ax_v);
            if triangle_intersection_area_2d(frame.tri, tri_v) > 1e-4 {
                report.partial_opposite_overlaps += 1;
            }
        }
    }

    report.output_triangles = removed.iter().filter(|&&r| !r).count();
    (removed, report)
}

/// 法线分桶边长：须大于同/反向法线判据允许的最大弦长 `sqrt(2 - 2·SAME_NORMAL_COS)` ≈ 0.0873。
const NORMAL_CELL: f64 = 0.1;

/// 与 `f64::total_cmp` 同序的整数键（标准库同一变换）。
fn total_order_key(x: f64) -> i64 {
    let bits = x.to_bits() as i64;
    bits ^ ((((bits >> 63) as u64) >> 1) as i64)
}

fn normal_cell(n: DVec3) -> [i32; 3] {
    [(n.x / NORMAL_CELL).round() as i32, (n.y / NORMAL_CELL).round() as i32, (n.z / NORMAL_CELL).round() as i32]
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

fn cross_2d(a: DVec2, b: DVec2) -> f64 { a.x * b.y - a.y * b.x }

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

/// 按顺序输出满足 `n · q >= c` 的半平面内的凸多边形顶点（Sutherland-Hodgman）；`poly` 少于 3 点时不输出。
fn clip_polygon_halfplane_each(poly: &[DVec2], n: DVec2, c: f64, mut emit: impl FnMut(DVec2)) {
    if poly.len() < 3 {
        return;
    }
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
                emit(prev.lerp(curr, t));
            }
        }
        if curr_in {
            emit(curr);
        }
        prev = curr;
        prev_dist = curr_dist;
    }
}

/// 半平面裁剪写入复用缓冲 `out`（先清空），免去逐次分配。
fn clip_polygon_halfplane_into(poly: &[DVec2], n: DVec2, c: f64, out: &mut Vec<DVec2>) {
    out.clear();
    clip_polygon_halfplane_each(poly, n, c, |q| out.push(q));
}

/// 计算两个未外扩 CCW 二维三角形的精确交集面积（栈数组，免分配）。
/// 每次裁剪输出 入点数 + 穿越数，穿越数 <= 2·min(入点, 出点)；即使舍入令顶点符号交错，
/// 3 次裁剪的点数上界依次为 4、6、9，故容量取 9。
fn triangle_intersection_area_2d(a: [DVec2; 3], b: [DVec2; 3]) -> f64 {
    let mut poly = [DVec2::ZERO; 9];
    poly[..3].copy_from_slice(&a);
    let mut len_poly = 3;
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
        let mut next = [DVec2::ZERO; 9];
        let mut len_next = 0;
        clip_polygon_halfplane_each(&poly[..len_poly], inward, c, |q| {
            next[len_next] = q;
            len_next += 1;
        });
        poly = next;
        len_poly = len_next;
        if len_poly < 3 {
            return 0.0;
        }
    }
    polygon_area_2d(&poly[..len_poly])
}

/// 构造 CCW 三角形按绝对量 `tol` 外扩后的凸区域半平面集合：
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
fn subtract_convex_region(polys: Vec<Vec<DVec2>>, halfplanes: &[(DVec2, f64)]) -> Option<Vec<Vec<DVec2>>> {
    let mut out = Vec::with_capacity(polys.len() + 4);
    let mut outside = Vec::new();
    let mut next = Vec::new();
    for mut inside in polys {
        for &(n, c) in halfplanes {
            if inside.len() < 3 {
                break;
            }
            clip_polygon_halfplane_into(&inside, -n, -c, &mut outside);
            if polygon_area_2d(&outside) > POLY_AREA_EPS {
                out.push(outside.clone());
                if out.len() > MAX_CLIP_FRAGMENTS {
                    return None;
                }
            }
            clip_polygon_halfplane_into(&inside, n, c, &mut next);
            std::mem::swap(&mut inside, &mut next);
        }
    }
    Some(out)
}

/// 判断 `a` 的三个顶点是否在 `tol` 内逐一匹配 `b` 的三个顶点（允许任意置换）。
fn vertices_match_within_tol(a: [DVec2; 3], b: [DVec2; 3], tol: f64) -> bool {
    let tol2 = tol * tol;
    const PERMS: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0],];
    PERMS.iter().any(|perm| {
        a[0].distance_squared(b[perm[0]]) <= tol2
            && a[1].distance_squared(b[perm[1]]) <= tol2
            && a[2].distance_squared(b[perm[2]]) <= tol2
    })
}

/// 目标三角形在自身平面二维投影下的判定框架（与精确路径同一投影：`plane_basis` + 原点 `p[0]`），
/// 另把三条边的内侧单位法线提升为三维「边墙」向量，三维点到边墙的距离在数学上等于其投影点
/// 到投影边线的有符号距离，从而无需逐对投影即可求交集面积上界。
struct TargetFrame {
    ax_u: DVec3,
    ax_v: DVec3,
    origin: DVec3,
    tri: [DVec2; 3],
    area: f64,
    diam: f64,
    /// (三维边墙向量, 偏移, 对顶点到该边的高)
    walls: [(DVec3, f64, f64); 3],
}

impl TargetFrame {
    fn new(target: &TriMeta) -> Self {
        let (ax_u, ax_v) = plane_basis(target.normal);
        let tri = project_tri_ccw(target.p, target.p[0], ax_u, ax_v);
        let diam = (0..3).map(|k| tri[k].distance(tri[(k + 1) % 3])).fold(0.0_f64, f64::max);
        let walls = std::array::from_fn(|k| {
            let edge = tri[(k + 1) % 3] - tri[k];
            let len = edge.length();
            let inward = DVec2::new(-edge.y / len, edge.x / len);
            let c = inward.dot(tri[k]);
            (ax_u * inward.x + ax_v * inward.y, c, inward.dot(tri[(k + 2) % 3]) - c)
        });
        Self { ax_u, ax_v, origin: target.p[0], tri, area: polygon_area_2d(&tri), diam, walls }
    }

    /// 返回 (`triangle_intersection_area_2d(self.tri, 投影(c))` 的上界（含舍入余量），
    /// 是否可证 `vertices_match_within_tol(self.tri, 投影(c), tol)` 为假)。
    /// 依据：`c` 全部落在目标某条边内侧距离 `<= depth` 处时，交集落在目标内沿该边宽 `depth` 的条带内，
    /// 面积 `<= depth * diam`；顶点逐点匹配要求某个 `c` 顶点距对顶点不超过 `tol`，即 `depth >= h - tol`。
    /// 非有限值（退化边）使比较失败，自动退回精确路径。
    fn overlap_bound(&self, c: &[DVec3; 3], tol: f64) -> (f64, bool) {
        let d = c.map(|p| p - self.origin);
        let reach = d.iter().map(|v| v.x.abs() + v.y.abs() + v.z.abs()).fold(self.diam, f64::max);
        // 舍入余量：远大于投影/裁剪/鞋带公式的累计误差（量级 ε·reach 与 ε·diam·reach）。
        let margin = 1e-9 * (reach + self.diam);
        let mut depth_bound = f64::INFINITY;
        let mut no_vertex_match = false;
        for &(wall, offset, height) in &self.walls {
            let depth = d.iter().map(|v| wall.dot(*v) - offset).fold(f64::NEG_INFINITY, f64::max) + margin;
            no_vertex_match |= depth + margin < height - tol;
            depth_bound = depth_bound.min(depth.max(0.0));
        }
        (depth_bound * self.diam + margin * self.diam, no_vertex_match)
    }
}

/// 防误杀门的保守快判：为每个覆盖三角形给出其与目标未外扩交集面积（含浮点误差）的上界，
/// 若可证无任何顶点匹配且上界之和仍低于 `0.5 * target_area`，则精确路径的门必然不通过（结果必为 false）。
/// 共面扇形端盖、环形端面等仅共边/共点相邻的三角形在此以 9 次点积判掉，免去逐对精确裁剪。
fn overlap_gate_provably_fails(frame: &TargetFrame, cover_indices: &[usize], all: &[TriMeta], tol: f64) -> bool {
    let budget = 0.5 * frame.area;
    let mut bound_sum = 0.0_f64;
    for &idx in cover_indices {
        let (bound, no_vertex_match) = frame.overlap_bound(&all[idx].p, tol);
        bound_sum += if no_vertex_match {
            bound
        } else {
            let tri_c = project_tri_ccw(all[idx].p, frame.origin, frame.ax_u, frame.ax_v);
            if vertices_match_within_tol(frame.tri, tri_c, tol) {
                return false;
            }
            let reach = tri_c.iter().map(|q| q.x.abs().max(q.y.abs())).fold(frame.diam, f64::max);
            overlap_area_upper_bound(frame.tri, tri_c, frame.area, frame.diam)
                + 1e-9 * frame.diam * (frame.diam + reach)
        };
        if bound_sum >= budget {
            return false;
        }
    }
    true
}

/// `triangle_intersection_area_2d(tri_t, tri_c)` 的数学上界（不含舍入）：不超过两者面积；
/// 若一方全部落在另一方某条边内侧距离 `<= depth` 处，交集落在宽 `depth`、长不超过 `diam` 的条带内。
fn overlap_area_upper_bound(tri_t: [DVec2; 3], tri_c: [DVec2; 3], target_area: f64, diam: f64) -> f64 {
    let mut bound = f64::INFINITY;
    for k in 0..3 {
        let p0 = tri_c[k];
        let edge = tri_c[(k + 1) % 3] - p0;
        let len = edge.length();
        if len <= 1e-15 {
            return 0.0; // 精确路径对退化边直接返回 0.0
        }
        let inward = DVec2::new(-edge.y / len, edge.x / len);
        let c = inward.dot(p0);
        let depth = tri_t.iter().map(|&q| inward.dot(q) - c).fold(f64::NEG_INFINITY, f64::max);
        bound = bound.min(depth.max(0.0) * diam);
    }
    for k in 0..3 {
        let p0 = tri_t[k];
        let edge = tri_t[(k + 1) % 3] - p0;
        let len = edge.length();
        let inward = DVec2::new(-edge.y / len, edge.x / len);
        let c = inward.dot(p0);
        let depth = tri_c.iter().map(|&q| inward.dot(q) - c).fold(f64::NEG_INFINITY, f64::max);
        bound = bound.min(depth.max(0.0) * diam);
    }
    bound.min(target_area).min(polygon_area_2d(&tri_c))
}

/// 判断三角形 `target` 是否被同平面上的覆盖集 `cover_indices` 100% 包围（容差 `tol`）：
/// 1. 先核验未外扩二维交集总面积（或三顶点逐点在 `tol` 内匹配），防止仅共边邻接的窄三角形被外扩误吞；
fn is_fully_covered_by_coplanar_set(target: &TriMeta, cover_indices: &[usize], all: &[TriMeta], tol: f64) -> bool {
    let frame = TargetFrame::new(target);
    let (ax_u, ax_v, tri_t, target_area) = (frame.ax_u, frame.ax_v, frame.tri, frame.area);
    if target_area <= POLY_AREA_EPS {
        return false;
    }
    if overlap_gate_provably_fails(&frame, cover_indices, all, tol) {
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

    PlantMesh { indices, vertices, normals, wire_vertices: mesh.wire_vertices.clone(), aabb: Some(aabb), }
}


#[cfg(test)]
mod reference;

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    pub(super) fn mesh_from_triangles(tris: &[[Vec3; 3]]) -> PlantMesh {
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
        PlantMesh { indices, vertices, normals, wire_vertices: Vec::new(), aabb, }
    }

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

    #[test]
    fn opposite_angle_threshold_is_strictly_175_degrees() {
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(0.4, 0.0, 0.0);
        let c = Vec3::new(0.0, 0.4, 0.0);
        let tilt_174 = 6.0_f32.to_radians();
        let c_174 = Vec3::new(0.0, 0.4 * tilt_174.cos(), 0.4 * tilt_174.sin());
        let mesh_174 = mesh_from_triangles(&[[a, b, c], [a, c_174, b]]);
        let (cleaned_174, report_174) = clean_coplanar_mesh(&mesh_174);
        assert_eq!(cleaned_174.indices.len() / 3, 2, "174° 低于 175° 门槛，不得对消: {report_174:?}");
        let tilt_176 = 4.0_f32.to_radians();
        let c_176 = Vec3::new(0.0, 0.4 * tilt_176.cos(), 0.4 * tilt_176.sin());
        let mesh_176 = mesh_from_triangles(&[[a, b, c], [a, c_176, b]]);
        let (cleaned_176, report_176) = clean_coplanar_mesh(&mesh_176);
        assert_eq!(cleaned_176.indices.len() / 3, 0, "176° 且在 0.051mm 内应双向对消: {report_176:?}");
    }

    #[test]
    fn touching_quads_with_flipped_diagonals_cancel_cleanly() {
        let p0 = Vec3::new(0.0, 0.0, 0.0);
        let p1 = Vec3::new(0.0, 50.0, 0.0);
        let p2 = Vec3::new(0.0, 50.0, 50.0);
        let p3 = Vec3::new(0.0, 0.0, 50.0);
        let mesh = mesh_from_triangles(&[[p0, p1, p2], [p0, p2, p3], [p1, p0, p3], [p1, p3, p2]]);
        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(report.opposite_cancelled_triangles, 4);
        assert_eq!(cleaned.indices.len(), 0);
    }

    #[test]
    fn small_occluded_opposite_face_removed_without_punching_host_plate() {
        // 大端板（z = 0，法线 +Z，100×100）
        let p0 = Vec3::new(0.0, 0.0, 0.0);
        let p1 = Vec3::new(100.0, 0.0, 0.0);
        let p2 = Vec3::new(100.0, 100.0, 0.0);
        let p3 = Vec3::new(0.0, 100.0, 0.0);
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

    #[test]
    fn partially_overlapping_opposite_faces_are_preserved_and_counted() {
        let a = [Vec3::new(0.0, 0.0, -2.5), Vec3::new(100.0, 0.0, -2.5), Vec3::new(100.0, 0.0, -5.0),];
        let b = [Vec3::new(0.0, 0.0, -3.0), Vec3::new(100.0, 0.0, -17.0), Vec3::new(100.0, 0.0, -3.0),];
        let mesh = mesh_from_triangles(&[a, b]);
        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(cleaned.indices.len() / 3, 2);
        assert_eq!(report.opposite_cancelled_triangles, 0);
        assert_eq!(report.partial_opposite_overlaps, 1);
    }

    #[test]
    fn adjacent_thin_coplanar_triangle_sharing_edge_is_not_falsely_deduplicated() {
        let big = [Vec3::new(0.0, 0.0, 0.0), Vec3::new(100.0, 0.0, 0.0), Vec3::new(0.0, 100.0, 0.0),];
        // 与 big 共享底边 (0,0)-(100,0)，但在 y < 0 一侧（高 0.02 mm），同向 +Z。
        let adjacent_thin = [Vec3::new(0.0, 0.0, 0.0), Vec3::new(50.0, -0.02, 0.0), Vec3::new(100.0, 0.0, 0.0),];
        let mesh = mesh_from_triangles(&[big, adjacent_thin]);
        let (cleaned, report) = clean_coplanar_mesh(&mesh);
        assert_eq!(report.duplicate_same_normal_removed, 0);
        assert_eq!(cleaned.indices.len() / 3, 2);
    }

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

    #[test]
    fn production_hook_refuses_to_empty_a_non_empty_mesh() {
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(10.0, 0.0, 0.0);
        let c = Vec3::new(0.0, 10.0, 0.0);
        let mesh = mesh_from_triangles(&[[a, b, c], [a, c, b]]);
        let kept = clean_coplanar_mesh_if_enabled(mesh);
        assert_eq!(kept.indices.len() / 3, 2);
    }

    #[test]
    fn touching_manifold_cubes_cancel_internal_interface_faces() {
        use crate::manifold_csg::{dmat4_to_affine4x3, manifolds_to_plant_mesh};
        use e3d_model::csg::Manifold;
        use glam::DMat4;
        let left = Manifold::cube(20.0, 20.0, 20.0, true);
        let right = Manifold::cube(20.0, 20.0, 20.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(20.0, 0.0, 0.0)),
        ));
        let raw = manifolds_to_plant_mesh(&[left, right]);
        assert_eq!(raw.indices.len() / 3, 24);
        let (cleaned, report) = clean_coplanar_mesh(&raw);
        assert_eq!(report.opposite_cancelled_triangles, 4);
        assert_eq!(cleaned.indices.len() / 3, 20);
        assert_eq!(crate::mesh_assert::mesh_volume(&cleaned).round(), 16_000.0);
    }

    #[test]
    fn partially_overlapping_cubes_stay_24_triangles() {
        use crate::manifold_csg::{dmat4_to_affine4x3, manifolds_to_plant_mesh};
        use e3d_model::csg::Manifold;
        use glam::DMat4;
        let left = Manifold::cube(20.0, 20.0, 20.0, true);
        let right = Manifold::cube(20.0, 20.0, 20.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(10.0, 0.0, 0.0)),
        ));
        let raw = manifolds_to_plant_mesh(&[left, right]);
        let (cleaned, report) = clean_coplanar_mesh(&raw);
        assert_eq!(report.removed_total(), 0);
        assert_eq!(cleaned.indices.len() / 3, 24);
    }

    #[test]
    fn detached_micro_shells_are_removed_without_affecting_main_body() {
        use crate::manifold_csg::{ dmat4_to_affine4x3, manifolds_to_plant_mesh, plant_mesh_to_manifold, };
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

    #[test]
    fn rm13_dome_tangent_sliver_cleanup_preserves_genus_and_volume() {
        use crate::manifold_csg::{
            dmat4_to_affine4x3, manifold_to_plant_mesh, manifolds_to_plant_mesh,
            plant_mesh_to_manifold, subtract_negatives,
        };
        use e3d_model::csg::Manifold;
        use glam::DMat4;
        let radius = 23400.0_f64;
        let sphere = Manifold::sphere(radius, 96);
        let lower_half = Manifold::cube(radius * 3.0, radius * 3.0, radius * 2.0, true).transform(
            &dmat4_to_affine4x3(DMat4::from_translation(DVec3::new(0.0, 0.0, -radius))),
        );
        let hemisphere = subtract_negatives(sphere, &[lower_half]);
        let sliver = Manifold::cube(0.02, 0.02, 0.005, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(radius + 1.0, 0.0, 0.0)),
        ));
        let raw = manifolds_to_plant_mesh(&[hemisphere.clone(), sliver]);
        let (cleaned, report) = clean_coplanar_mesh(&raw);
        assert_eq!(report.micro_shells_removed, 1);
        let roundtrip = plant_mesh_to_manifold(&cleaned, DMat4::IDENTITY).expect("dome stays manifold");
        assert_eq!(roundtrip.genus(), 0);
        let expected_vol = hemisphere.volume();
        assert!(
            (roundtrip.volume() - expected_vol).abs() <= expected_vol * 1e-3,
            "体积偏差超 0.1%: got={}, expected={}",
            roundtrip.volume(),
            expected_vol
        );
        let block = Manifold::cube(200.0, 100.0, 200.0, true);
        let neg = Manifold::cube(80.0, 109.99, 80.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(0.0, -5.005, 0.0)),
        ));
        let cut = subtract_negatives(block, &[neg]);
        let cut_mesh = manifold_to_plant_mesh(&cut);
        let (cleaned_cut, _) = clean_coplanar_mesh(&cut_mesh);
        let cut_roundtrip = plant_mesh_to_manifold(&cleaned_cut, DMat4::IDENTITY).expect("cut stays manifold");
        assert_eq!(cut_roundtrip.genus(), 1);
    }

}
