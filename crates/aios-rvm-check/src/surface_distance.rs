use parry3d::math::Point;
use parry3d::query::PointQuery;
use parry3d::shape::TriMesh;

/// 两三角网格「同一表面」对拍的度量结果（世界 mm）。
///
/// E3D 与 OCC 是两套独立三角化器，顶点集不对齐，逐顶点 / 逐三角没有共同基准，
/// 只能用与三角化无关的**表面距离**：在 A 表面按面积加权采样，逐点求到 B 表面的
/// 最近距离，再反向采样 B→A 合并。单向会漏掉「A 缺了 B 有的一块」。
#[derive(Debug, Clone, Copy)]
pub struct SurfaceDistance {
    pub mean: f32,
    pub rms: f32,
    pub p95: f32,
    /// 双向最大值（对称 Hausdorff）。对离群三角敏感，与 p95 一起看。
    pub hausdorff: f32,
    pub samples: usize,
}

/// 无依赖确定性低差异序列（van der Corput），保证采样可复跑。
fn halton(mut index: u32, base: u32) -> f32 {
    let mut f = 1.0_f32;
    let mut r = 0.0_f32;
    while index > 0 {
        f /= base as f32;
        r += f * (index % base) as f32;
        index /= base;
    }
    r
}

/// 按面积加权在三角网格表面均匀采样 `count` 个点。
fn sample_surface_points(mesh: &TriMesh, count: usize) -> Vec<Point<f32>> {
    let verts = mesh.vertices();
    let idx = mesh.indices();
    if idx.is_empty() || count == 0 {
        return Vec::new();
    }
    // 面积累积表：按面积加权选三角形，大面才不会被采样不足。
    let mut cum = Vec::with_capacity(idx.len());
    let mut total = 0.0_f32;
    for tri in idx {
        let a = verts[tri[0] as usize];
        let b = verts[tri[1] as usize];
        let c = verts[tri[2] as usize];
        total += (b - a).cross(&(c - a)).norm() * 0.5;
        cum.push(total);
    }
    if total <= f32::EPSILON {
        return Vec::new();
    }
    let mut pts = Vec::with_capacity(count);
    for i in 0..count {
        let seq = i as u32 + 1;
        let pick = halton(seq, 2) * total;
        let tri_idx = cum.partition_point(|&c| c < pick).min(idx.len() - 1);
        let tri = idx[tri_idx];
        let a = verts[tri[0] as usize];
        let b = verts[tri[1] as usize];
        let c = verts[tri[2] as usize];
        // 均匀重心采样：越界就反射回三角形内。
        let mut u = halton(seq, 3);
        let mut v = halton(seq, 5);
        if u + v > 1.0 {
            u = 1.0 - u;
            v = 1.0 - v;
        }
        let w = 1.0 - u - v;
        let coords = a.coords * w + b.coords * u + c.coords * v;
        pts.push(Point::new(coords.x, coords.y, coords.z));
    }
    pts
}

fn directed_distances(from: &[Point<f32>], to: &TriMesh, out: &mut Vec<f32>) {
    for p in from {
        let proj = to.project_local_point(p, false);
        out.push((p.coords - proj.point.coords).norm());
    }
}

fn summarize(mut dists: Vec<f32>) -> Option<SurfaceDistance> {
    if dists.is_empty() {
        return None;
    }
    let n = dists.len();
    let sum: f64 = dists.iter().map(|&d| d as f64).sum();
    let sq: f64 = dists.iter().map(|&d| (d as f64) * (d as f64)).sum();
    let mean = (sum / n as f64) as f32;
    let rms = (sq / n as f64).sqrt() as f32;
    dists.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p95 = dists[((n as f32 * 0.95) as usize).min(n - 1)];
    let hausdorff = *dists.last().unwrap();
    Some(SurfaceDistance {
        mean,
        rms,
        p95,
        hausdorff,
        samples: n,
    })
}

/// 单向表面距离：在 `from` 表面采样，逐点求到 `to` 表面最近距离。
///
/// 诊断用——双向合并会把「哪一侧多了/少了一块面」的方向信息抹掉。
pub fn one_way_surface_distance(
    from: &TriMesh,
    to: &TriMesh,
    samples: usize,
) -> Option<SurfaceDistance> {
    let pts = sample_surface_points(from, samples);
    if pts.is_empty() {
        return None;
    }
    let mut dists = Vec::with_capacity(pts.len());
    directed_distances(&pts, to, &mut dists);
    summarize(dists)
}

/// 诊断：`from` 表面上离 `to` 最远的 `k` 个采样点及其距离（定位差异区域）。
pub fn farthest_from_surface(
    from: &TriMesh,
    to: &TriMesh,
    samples: usize,
    k: usize,
) -> Vec<([f32; 3], f32)> {
    farthest_surface_pairs(from, to, samples, k)
        .into_iter()
        .map(|(point, _, distance)| (point, distance))
        .collect()
}

/// 与 [`farthest_from_surface`] 相同，但同时返回目标表面的最近点。
pub fn farthest_surface_pairs(
    from: &TriMesh,
    to: &TriMesh,
    samples: usize,
    k: usize,
) -> Vec<([f32; 3], [f32; 3], f32)> {
    let pts = sample_surface_points(from, samples);
    let mut scored: Vec<([f32; 3], [f32; 3], f32)> = pts
        .iter()
        .map(|p| {
            let proj = to.project_local_point(p, false);
            (
                [p.x, p.y, p.z],
                [proj.point.x, proj.point.y, proj.point.z],
                (p.coords - proj.point.coords).norm(),
            )
        })
        .collect();
    scored.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(k);
    scored
}

/// 双向采样表面距离。`per_side` 是每侧采样点数（总样本 2×per_side）。
///
/// 两网格必须已在同一世界坐标系（本仓统一 mm）；alignment 已知，不做配准。
/// 任一网格无三角时返回 None。
pub fn two_sided_surface_distance(
    a: &TriMesh,
    b: &TriMesh,
    per_side: usize,
) -> Option<SurfaceDistance> {
    let a_pts = sample_surface_points(a, per_side);
    let b_pts = sample_surface_points(b, per_side);
    if a_pts.is_empty() || b_pts.is_empty() {
        return None;
    }
    let mut dists = Vec::with_capacity(a_pts.len() + b_pts.len());
    directed_distances(&a_pts, b, &mut dists);
    directed_distances(&b_pts, a, &mut dists);
    summarize(dists)
}


#[cfg(test)]
mod tests {
    use super::*;
    use parry3d::shape::{TriMesh, TriMeshFlags};

    /// XY 平面上一块 `[-s,s]^2` 的方片，抬到高度 z，两片三角。
    fn quad(z: f32, s: f32) -> TriMesh {
        let pts = vec![
            Point::new(-s, -s, z),
            Point::new(s, -s, z),
            Point::new(s, s, z),
            Point::new(-s, s, z),
        ];
        TriMesh::with_flags(pts, vec![[0, 1, 2], [0, 2, 3]], TriMeshFlags::empty())
    }

    #[test]
    fn identical_meshes_have_near_zero_surface_distance() {
        let a = quad(0.0, 1000.0);
        let b = quad(0.0, 1000.0);
        let d = two_sided_surface_distance(&a, &b, 500).expect("both meshed");
        assert!(d.mean < 1e-3, "identical surfaces: mean={}", d.mean);
        assert!(
            d.hausdorff < 1e-3,
            "identical surfaces: max={}",
            d.hausdorff
        );
    }

    #[test]
    fn parallel_offset_planes_report_the_offset() {
        let offset = 37.0_f32;
        let a = quad(0.0, 1000.0);
        let b = quad(offset, 1000.0);
        let d = two_sided_surface_distance(&a, &b, 500).expect("both meshed");
        assert!(
            (d.mean - offset).abs() < 0.5,
            "mean={} want~{offset}",
            d.mean
        );
        assert!(
            (d.hausdorff - offset).abs() < 1.0,
            "hausdorff={} want~{offset}",
            d.hausdorff
        );
    }

    /// 缺一块面时 Hausdorff 必须远大于均值——这是 AABB 抓不到、mesh 级才抓得到的错。
    #[test]
    fn missing_region_shows_up_as_large_hausdorff() {
        let full = quad(0.0, 1000.0);
        let half = {
            // 只覆盖 x∈[-1000,0] 的一半，另一半在 gen 里「缺了」。
            let pts = vec![
                Point::new(-1000.0, -1000.0, 0.0),
                Point::new(0.0, -1000.0, 0.0),
                Point::new(0.0, 1000.0, 0.0),
                Point::new(-1000.0, 1000.0, 0.0),
            ];
            TriMesh::with_flags(pts, vec![[0, 1, 2], [0, 2, 3]], TriMeshFlags::empty())
        };
        let d = two_sided_surface_distance(&full, &half, 800).expect("both meshed");
        assert!(
            d.hausdorff > 800.0,
            "缺半块的 Hausdorff 应接近 1000mm，got {}",
            d.hausdorff
        );
        assert!(
            d.hausdorff > d.mean * 3.0,
            "Hausdorff 必须远大于均值（{} vs {}）",
            d.hausdorff,
            d.mean
        );
    }


}
