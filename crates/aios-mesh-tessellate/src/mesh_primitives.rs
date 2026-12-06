//! 纯 Rust 三维原语网格生成器。
//! 每个函数直接生成 `PlantMesh`（顶点 + 三角索引），不依赖 CSG 内核或 OCC。
//! CSG 内核（`e3d_model::csg`）只用于布尔运算（见 `manifold_bool.rs`）。

use aios_core::shape::pdms_shape::PlantMesh;
use glam::Vec3;
use parry3d::bounding_volume::Aabb;
use parry3d::math::Point;
use std::f32::consts::{PI, TAU};

/// 叉积长度（= 2×三角面积）低于这个值就当退化三角丢掉。
const TRI_AREA_EPS: f32 = 1e-9;
/// 半边长低于这个值（PDMS 单位是 mm，即亚微米）就当作 0。
const DEGENERATE_EDGE: f32 = 0.001;

/// 整圈方位角的 `(sin, cos)` 表；`j == segments` 一格回用 `j == 0`，
pub fn ring_angle_table(segments: u32) -> Vec<(f32, f32)> {
    (0..segments.max(1))
        .map(|j| (TAU * j as f32 / segments as f32).sin_cos())
        .collect()
}

pub fn compute_aabb(vertices: &[Vec3]) -> Option<Aabb> {
    if vertices.is_empty() {
        return None;
    }
    let mut aabb = Aabb::new_invalid();
    for v in vertices {
        aabb.take_point(Point::new(v.x, v.y, v.z));
    }
    Some(aabb)
}

// ─── Sphere ─────────────────────────────────────────────────────────────────

/// UV 球体，中心在原点，沿 Z 轴分布极点。
pub fn gen_sphere(radius: f32, stacks: u32, slices: u32) -> PlantMesh {
    let stacks = stacks.max(2);
    let slices = slices.max(3);

    let vert_count = (stacks + 1) as usize * (slices + 1) as usize;
    let mut vertices = Vec::with_capacity(vert_count);
    let mut normals = Vec::with_capacity(vert_count);

    let slice_angles = ring_angle_table(slices);
    for i in 0..=stacks {
        // 两极精确落在轴上。`sin(PI_f32) ≈ -8.7e-8`，照算的话南极会摊成一圈半径
        // 约 `radius × 8.7e-8` 的针状面：渲染看不出来，精确焊接后却是 `2 × slices`
        let (sin_phi, cos_phi) = if i == 0 {
            (0.0, 1.0)
        } else if i == stacks {
            (0.0, -1.0)
        } else {
            (PI * i as f32 / stacks as f32).sin_cos()
        };
        for j in 0..=slices {
            let (sin_theta, cos_theta) = slice_angles[(j % slices) as usize];
            let n = Vec3::new(cos_theta * sin_phi, sin_theta * sin_phi, cos_phi);
            normals.push(n);
            vertices.push(n * radius);
        }
    }

    let mut indices = Vec::with_capacity(stacks as usize * slices as usize * 6);
    let stride = slices + 1;
    for i in 0..stacks {
        for j in 0..slices {
            let a = i * stride + j;
            let b = a + stride;
            let c = a + 1;
            let d = b + 1;
            if i != 0 {
                indices.extend_from_slice(&[a, b, c]);
            }
            if i != stacks - 1 {
                indices.extend_from_slice(&[c, b, d]);
            }
        }
    }

    let aabb = compute_aabb(&vertices);
    PlantMesh {
        vertices,
        normals,
        indices,
        wire_vertices: vec![],
        aabb,
    }
}

// ─── Snout (frustum / cone) ─────────────────────────────────────────────────

/// 圆锥台（Snout），底面在 z = -h/2，顶面在 z = h/2。
/// （libgm 3.1 `0x1009EA30`）逐顶点写的就是 `r·cosθ ∓ xShift/2`，
/// `calcRange`（`0x1009E900`）的支撑函数 `(xShift·dx + yShift·dy + height·dz)/2`
pub fn gen_snout(
    r_bottom: f32,
    r_top: f32,
    height: f32,
    x_offset: f32,
    y_offset: f32,
    segments: u32,
) -> PlantMesh {
    let segments = segments.max(3);
    let h2 = height / 2.0;
    let ox = x_offset / 2.0;
    let oy = y_offset / 2.0;

    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    let step = TAU / segments as f32;

    // 底面环 + 顶面环（侧面用）
    let side_base = vertices.len() as u32;
    for i in 0..=segments {
        let theta = i as f32 * step;
        let (sin_t, cos_t) = theta.sin_cos();

        // 底面点（偏移的另一半，反号）
        let pb = Vec3::new(r_bottom * cos_t - ox, r_bottom * sin_t - oy, -h2);
        // 顶面点
        let pt = Vec3::new(r_top * cos_t + ox, r_top * sin_t + oy, h2);

        // 侧面法线近似：沿径向，考虑锥角
        let dr = r_bottom - r_top;
        let lateral_len = (dr * dr + height * height).sqrt();
        let nx = height / lateral_len * cos_t;
        let ny = height / lateral_len * sin_t;
        let nz = dr / lateral_len;
        let n = Vec3::new(nx, ny, nz);

        vertices.push(pb);
        normals.push(n);
        vertices.push(pt);
        normals.push(n);
    }

    // 侧面三角
    for i in 0..segments {
        let base = side_base + i * 2;
        let b0 = base;
        let t0 = base + 1;
        let b1 = base + 2;
        let t1 = base + 3;
        if r_bottom > f32::EPSILON {
            indices.extend_from_slice(&[b0, b1, t0]);
        }
        if r_top > f32::EPSILON {
            indices.extend_from_slice(&[t0, b1, t1]);
        }
    }

    // 底面 cap（r_bottom > 0）
    if r_bottom > f32::EPSILON {
        let center_idx = vertices.len() as u32;
        vertices.push(Vec3::new(-ox, -oy, -h2));
        normals.push(Vec3::NEG_Z);
        for i in 0..segments {
            let theta = i as f32 * step;
            let (sin_t, cos_t) = theta.sin_cos();
            vertices.push(Vec3::new(r_bottom * cos_t - ox, r_bottom * sin_t - oy, -h2));
            normals.push(Vec3::NEG_Z);
        }
        for i in 0..segments {
            let a = center_idx;
            let b = center_idx + 1 + i;
            let c = center_idx + 1 + (i + 1) % segments;
            indices.extend_from_slice(&[a, c, b]);
        }
    }

    // 顶面 cap（r_top > 0）
    if r_top > f32::EPSILON {
        let center_idx = vertices.len() as u32;
        vertices.push(Vec3::new(ox, oy, h2));
        normals.push(Vec3::Z);
        for i in 0..segments {
            let theta = i as f32 * step;
            let (sin_t, cos_t) = theta.sin_cos();
            vertices.push(Vec3::new(r_top * cos_t + ox, r_top * sin_t + oy, h2));
            normals.push(Vec3::Z);
        }
        for i in 0..segments {
            let a = center_idx;
            let b = center_idx + 1 + i;
            let c = center_idx + 1 + (i + 1) % segments;
            indices.extend_from_slice(&[a, b, c]);
        }
    }

    let aabb = compute_aabb(&vertices);
    PlantMesh {
        vertices,
        normals,
        indices,
        wire_vertices: vec![],
        aabb,
    }
}

// ─── Slope-Ended Cylinder ───────────────────────────────────────────────────

/// 斜端柱：标准圆柱被底部/顶部斜切平面截断。
pub fn gen_slope_ended_cylinder(
    radius: f32,
    height: f32,
    btm_angles: [f32; 2],
    top_angles: [f32; 2],
    segments: u32,
) -> PlantMesh {
    let segments = segments.max(3);
    let step = TAU / segments as f32;

    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    // 底面 z = f(x,y) = -tan(a0)*x + tan(a1)*y  (切角平面截断)
    let btm_tan = [btm_angles[0].tan(), btm_angles[1].tan()];
    let top_tan = [top_angles[0].tan(), top_angles[1].tan()];

    // 侧面环
    let side_base = vertices.len() as u32;
    for i in 0..=segments {
        let theta = i as f32 * step;
        let (sin_t, cos_t) = theta.sin_cos();
        let x = radius * cos_t;
        let y = radius * sin_t;

        let z_btm = -btm_tan[0] * x + btm_tan[1] * y;
        let z_top = height + top_tan[0] * x - top_tan[1] * y;

        let n = Vec3::new(cos_t, sin_t, 0.0);
        vertices.push(Vec3::new(x, y, z_btm));
        normals.push(n);
        vertices.push(Vec3::new(x, y, z_top));
        normals.push(n);
    }

    for i in 0..segments {
        let base = side_base + i * 2;
        indices.extend_from_slice(&[base, base + 2, base + 1]);
        indices.extend_from_slice(&[base + 1, base + 2, base + 3]);
    }

    // 底面 cap
    {
        let btm_n = Vec3::new(btm_tan[0], -btm_tan[1], -1.0).normalize();
        let center_idx = vertices.len() as u32;
        let z_center = 0.0f32;
        vertices.push(Vec3::new(0.0, 0.0, z_center));
        normals.push(btm_n);
        for i in 0..segments {
            let theta = i as f32 * step;
            let (sin_t, cos_t) = theta.sin_cos();
            let x = radius * cos_t;
            let y = radius * sin_t;
            let z = -btm_tan[0] * x + btm_tan[1] * y;
            vertices.push(Vec3::new(x, y, z));
            normals.push(btm_n);
        }
        for i in 0..segments {
            let a = center_idx;
            let b = center_idx + 1 + i;
            let c = center_idx + 1 + (i + 1) % segments;
            indices.extend_from_slice(&[a, c, b]);
        }
    }

    // 顶面 cap
    {
        let top_n = Vec3::new(-top_tan[0], top_tan[1], 1.0).normalize();
        let center_idx = vertices.len() as u32;
        let z_center = height;
        vertices.push(Vec3::new(0.0, 0.0, z_center));
        normals.push(top_n);
        for i in 0..segments {
            let theta = i as f32 * step;
            let (sin_t, cos_t) = theta.sin_cos();
            let x = radius * cos_t;
            let y = radius * sin_t;
            let z = height + top_tan[0] * x - top_tan[1] * y;
            vertices.push(Vec3::new(x, y, z));
            normals.push(top_n);
        }
        for i in 0..segments {
            let a = center_idx;
            let b = center_idx + 1 + i;
            let c = center_idx + 1 + (i + 1) % segments;
            indices.extend_from_slice(&[a, b, c]);
        }
    }

    let aabb = compute_aabb(&vertices);
    PlantMesh {
        vertices,
        normals,
        indices,
        wire_vertices: vec![],
        aabb,
    }
}

// ─── Spherical Dish ─────────────────────────────────────────────────────────

/// 球碟：用球弧旋转体生成。底面直径 `diameter`，高 `height`。
/// （`libgm_discretise::spherical_dish_facets`）——**别在这里补默认值**：
pub fn gen_spherical_dish(diameter: f32, height: f32, slices: u32, stacks: u32) -> PlantMesh {
    let slices = slices.max(3);
    let stacks = stacks.max(1);
    let r = diameter / 2.0;
    let sphere_r = (r * r + height * height) / (2.0 * height);

    // 球心位于 z = -(sphere_r - height) 处
    let center_z = -(sphere_r - height);

    // 球冠从底面边缘到顶点的弧段
    let sin_val = (r / sphere_r).clamp(-1.0, 1.0);
    let theta_max = sin_val.asin();

    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    // 生成球冠网格（从顶点 theta=0 到底面边缘 theta=theta_max）
    let theta_start = if r < height {
        PI - theta_max.abs()
    } else {
        theta_max.abs()
    };
    // theta 范围：从 0（北极/顶部）到 theta_start（底面边缘）
    let slice_angles = ring_angle_table(slices);
    for i in 0..=stacks {
        let phi = theta_start * i as f32 / stacks as f32;
        let (sin_phi, cos_phi) = phi.sin_cos();
        for j in 0..=slices {
            let (sin_theta, cos_theta) = slice_angles[(j % slices) as usize];

            let x = sphere_r * sin_phi * cos_theta;
            let y = sphere_r * sin_phi * sin_theta;
            let z = sphere_r * cos_phi + center_z;

            let n = Vec3::new(sin_phi * cos_theta, sin_phi * sin_theta, cos_phi);
            vertices.push(Vec3::new(x, y, z));
            normals.push(n);
        }
    }

    let stride = slices + 1;
    for i in 0..stacks {
        for j in 0..slices {
            let a = i * stride + j;
            let b = a + stride;
            let c = a + 1;
            let d = b + 1;
            if i != 0 {
                indices.extend_from_slice(&[a, b, c]);
            }
            indices.extend_from_slice(&[c, b, d]);
        }
    }

    // 底面 cap（z=0 平面，圆盘）
    let center_idx = vertices.len() as u32;
    vertices.push(Vec3::new(0.0, 0.0, 0.0));
    normals.push(Vec3::NEG_Z);
    let step = TAU / slices as f32;
    for i in 0..slices {
        let theta = i as f32 * step;
        let (sin_t, cos_t) = theta.sin_cos();
        vertices.push(Vec3::new(r * cos_t, r * sin_t, 0.0));
        normals.push(Vec3::NEG_Z);
    }
    for i in 0..slices {
        let a = center_idx;
        let b = center_idx + 1 + i;
        let c = center_idx + 1 + (i + 1) % slices;
        indices.extend_from_slice(&[a, c, b]);
    }

    let aabb = compute_aabb(&vertices);
    PlantMesh {
        vertices,
        normals,
        indices,
        wire_vertices: vec![],
        aabb,
    }
}

// ─── Elliptical Dish（托里球形封头） ─────────────────────────────────────────

/// 托里球形封头的母线形状，由 `libgm_discretise::elliptical_dish_facets` 算出。
/// 用具名结构体而不是五个位置参数：这五个量里有四个都是长度，且
/// `base_radius` / `hub_radius` / `knuckle_radius` 谁都像「半径」——正是
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TorisphericalArc {
    /// 底面半径 `a`（= DIAM/2）。
    pub base_radius: f32,
    /// 封头高 `h`，顶点在 `z = h`。
    pub height: f32,
    /// 球冠半径 `R_c`，球心在轴上 `z = h − R_c`。
    pub hub_radius: f32,
    /// 拐角环的管半径 `r_k`，管心圆半径 `a − r_k`、位于 `z = 0`。
    pub knuckle_radius: f32,
    /// 球冠与拐角的交接角（弧度），从 +Z 极点量起。
    pub transition_angle: f32,
}

/// 「椭圆碟」（PDMS DISH，`RADI > 0`）：**托里球形封头**，不是椭球。
/// 全等重叠，共面抵消一条都不会生效。依据与完整规则见 `libgm_discretise::EllipticalDishFacets`
pub fn gen_elliptical_dish(
    arc: TorisphericalArc,
    slices: u32,
    hub_stacks: u32,
    knuckle_stacks: u32,
) -> PlantMesh {
    let slices = slices.max(3);
    let hub_stacks = hub_stacks.max(1);
    let knuckle_stacks = knuckle_stacks.max(1);
    let TorisphericalArc {
        base_radius: a,
        height,
        hub_radius,
        knuckle_radius,
        transition_angle: theta,
    } = arc;
    let hub_center_z = height - hub_radius;
    let knuckle_center_r = a - knuckle_radius;

    // 母线自顶点向下：(半径, z, 法向的径向分量, 法向的 z 分量)。
    let mut profile: Vec<(f32, f32, f32, f32)> = Vec::new();
    profile.push((0.0, height, 0.0, 1.0));
    for i in 1..=hub_stacks {
        let phi = theta * i as f32 / hub_stacks as f32;
        let (sin_p, cos_p) = phi.sin_cos();
        profile.push((
            hub_radius * sin_p,
            hub_radius * cos_p + hub_center_z,
            sin_p,
            cos_p,
        ));
    }
    for j in 1..=knuckle_stacks {
        let psi = theta + (PI / 2.0 - theta) * j as f32 / knuckle_stacks as f32;
        let (sin_p, cos_p) = psi.sin_cos();
        // 最后一圈取解析值：f32 三角残差会把底沿推离 z=0，那条缝正好是端盖要贴上的地方
        let (r, z) = if j == knuckle_stacks {
            (a, 0.0)
        } else {
            (
                knuckle_center_r + knuckle_radius * sin_p,
                knuckle_radius * cos_p,
            )
        };
        profile.push((r, z, sin_p, cos_p));
    }

    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    let slice_angles = ring_angle_table(slices);
    for &(r, z, nr, nz) in &profile {
        for j in 0..=slices {
            let (sin_a, cos_a) = slice_angles[(j % slices) as usize];
            let n = Vec3::new(nr * cos_a, nr * sin_a, nz);
            let n = if n.length() > f32::EPSILON {
                n.normalize()
            } else {
                Vec3::Z
            };
            vertices.push(Vec3::new(r * cos_a, r * sin_a, z));
            normals.push(n);
        }
    }

    let stride = slices + 1;
    for i in 0..(profile.len() as u32 - 1) {
        for j in 0..slices {
            let p = i * stride + j;
            let q = p + stride;
            let (c, d) = (p + 1, q + 1);
            // 第 0 圈整圈缩在顶点上，[p, q, c] 退化成线
            if i != 0 {
                indices.extend_from_slice(&[p, q, c]);
            }
            indices.extend_from_slice(&[c, q, d]);
        }
    }

    // 底面 cap
    let center_idx = vertices.len() as u32;
    vertices.push(Vec3::new(0.0, 0.0, 0.0));
    normals.push(Vec3::NEG_Z);
    let step = TAU / slices as f32;
    for i in 0..slices {
        let angle = i as f32 * step;
        let (sin_a, cos_a) = angle.sin_cos();
        vertices.push(Vec3::new(a * cos_a, a * sin_a, 0.0));
        normals.push(Vec3::NEG_Z);
    }
    for i in 0..slices {
        let p = center_idx;
        let q = center_idx + 1 + i;
        let c = center_idx + 1 + (i + 1) % slices;
        indices.extend_from_slice(&[p, c, q]);
    }

    let aabb = compute_aabb(&vertices);
    PlantMesh {
        vertices,
        normals,
        indices,
        wire_vertices: vec![],
        aabb,
    }
}

// ─── Circular Torus ─────────────────────────────────────────────────────────

/// 「内缘贴轴」判据：`rins` 掉到外半径的这个比例以下，就当作 0 处理。
const AXIS_PINCH_REL: f32 = 1e-5;

/// 内缘贴轴时把网格收拢到轴上：贴轴顶点精确压到 r = 0（z 在轴上按 `eps` 聚类取代表值），
fn collapse_onto_axis(vertices: &mut [Vec3], indices: &mut Vec<u32>, eps: f32) {
    let mut axis_z: Vec<f32> = Vec::new();
    for v in vertices.iter_mut() {
        if v.x.hypot(v.y) < eps {
            v.x = 0.0;
            v.y = 0.0;
            // 轴上的 z 按 eps 聚类到首个代表值：圆环面的贴轴点在 sin(π_f32) 的
            match axis_z.iter().find(|z| (**z - v.z).abs() < eps) {
                Some(z) => v.z = *z,
                None => axis_z.push(v.z),
            }
        }
    }
    let mut kept = Vec::with_capacity(indices.len());
    for tri in indices.chunks_exact(3) {
        let p0 = vertices[tri[0] as usize];
        let p1 = vertices[tri[1] as usize];
        let p2 = vertices[tri[2] as usize];
        if p0.distance(p1) < eps || p1.distance(p2) < eps || p2.distance(p0) < eps {
            continue;
        }
        kept.extend_from_slice(tri);
    }
    *indices = kept;
}

/// 圆管环面：管截面为圆，绕 Z 轴旋转 `sweep_deg` 度。
/// `r_inside` = 内圆半径，`r_outside` = 外圆半径。
/// 管半径 = (r_outside - r_inside) / 2，中心半径 = (r_outside + r_inside) / 2。
pub fn gen_circular_torus(
    r_inside: f32,
    r_outside: f32,
    sweep_deg: f32,
    ring_segments: u32,
    tube_segments: u32,
) -> PlantMesh {
    let ring_segments = ring_segments.max(3);
    let tube_segments = tube_segments.max(3);

    let tube_r = (r_outside - r_inside) / 2.0;
    let center_r = (r_outside + r_inside) / 2.0;
    let sweep_rad = sweep_deg.to_radians();
    let is_full = (sweep_deg.abs() - 360.0).abs() < 0.01;
    // 负角度沿 -phi 扫掠，环向切向反号，三角绕向要跟着翻，否则整体内外翻转
    let ccw = sweep_rad >= 0.0;

    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    let ring_count = if is_full {
        ring_segments
    } else {
        ring_segments + 1
    };
    let ring_phi = |i: u32| sweep_rad * i as f32 / ring_segments as f32;

    // 环向角度表：管壁最后一圈（j == tube_segments）与端盖（按 `% tube_segments`
    // 闭环）必须落在**逐位相同**的坐标上，否则精确焊接后管壁是开片、端盖缝在
    let tube_angles = ring_angle_table(tube_segments);
    for i in 0..ring_count {
        let (sin_phi, cos_phi) = ring_phi(i).sin_cos();

        for j in 0..=tube_segments {
            let (sin_theta, cos_theta) = tube_angles[(j % tube_segments) as usize];

            let r = center_r + tube_r * cos_theta;
            let x = r * cos_phi;
            let y = r * sin_phi;
            let z = tube_r * sin_theta;

            let nx = cos_theta * cos_phi;
            let ny = cos_theta * sin_phi;
            let nz = sin_theta;

            vertices.push(Vec3::new(x, y, z));
            normals.push(Vec3::new(nx, ny, nz));
        }
    }

    let stride = tube_segments + 1;
    for i in 0..ring_segments {
        let next = if is_full {
            (i + 1) % ring_segments
        } else {
            i + 1
        };
        for j in 0..tube_segments {
            let a = i * stride + j;
            let b = next * stride + j;
            let c = a + 1;
            let d = b + 1;
            if ccw {
                indices.extend_from_slice(&[a, b, c, c, b, d]);
            } else {
                indices.extend_from_slice(&[a, c, b, c, d, b]);
            }
        }
    }

    // 非全环：加端面 cap
    if !is_full {
        let add_cap = |verts: &mut Vec<Vec3>,
                       norms: &mut Vec<Vec3>,
                       idxs: &mut Vec<u32>,
                       phi: f32,
                       normal: Vec3,
                       flip: bool| {
            let (sin_phi, cos_phi) = phi.sin_cos();
            let center_idx = verts.len() as u32;
            verts.push(Vec3::new(center_r * cos_phi, center_r * sin_phi, 0.0));
            norms.push(normal);

            for j in 0..tube_segments {
                let (sin_theta, cos_theta) = tube_angles[j as usize];
                let r = center_r + tube_r * cos_theta;
                verts.push(Vec3::new(r * cos_phi, r * sin_phi, tube_r * sin_theta));
                norms.push(normal);
            }

            for j in 0..tube_segments {
                let a = center_idx;
                let b = center_idx + 1 + j;
                let c = center_idx + 1 + (j + 1) % tube_segments;
                if flip {
                    idxs.extend_from_slice(&[a, c, b]);
                } else {
                    idxs.extend_from_slice(&[a, b, c]);
                }
            }
        };

        // 起始端面朝 -phi 方向，末端端面朝 +phi 方向
        let phi_end = ring_phi(ring_count - 1);
        let (sin_end, cos_end) = phi_end.sin_cos();
        let (n_start, n_end) = if ccw {
            (Vec3::new(0.0, -1.0, 0.0), Vec3::new(-sin_end, cos_end, 0.0))
        } else {
            (Vec3::new(0.0, 1.0, 0.0), Vec3::new(sin_end, -cos_end, 0.0))
        };
        add_cap(
            &mut vertices,
            &mut normals,
            &mut indices,
            0.0,
            n_start,
            !ccw,
        );
        add_cap(
            &mut vertices,
            &mut normals,
            &mut indices,
            phi_end,
            n_end,
            ccw,
        );
    }

    // 喇叭环面（rins ≈ 0）：管内缘缩成轴上一点，θ=π 一列的顶点收拢成共享尖点。
    if r_inside.abs() < r_outside * AXIS_PINCH_REL {
        collapse_onto_axis(&mut vertices, &mut indices, r_outside * AXIS_PINCH_REL);
    }

    let aabb = compute_aabb(&vertices);
    PlantMesh {
        vertices,
        normals,
        indices,
        wire_vertices: vec![],
        aabb,
    }
}

// ─── Rectangular Torus ──────────────────────────────────────────────────────

/// 矩形截面环面：矩形截面绕 Z 轴旋转 `sweep_deg` 度。
/// 截面宽 `width = r_outside - r_inside`，高 `height`，居中于 Z=0。
pub fn gen_rectangular_torus(
    r_inside: f32,
    r_outside: f32,
    height: f32,
    sweep_deg: f32,
    segments: u32,
) -> PlantMesh {
    let segments = segments.max(3);
    let sweep_rad = sweep_deg.to_radians();
    let is_full = (sweep_deg.abs() - 360.0).abs() < 0.01;
    // 负角度沿 -phi 扫掠，环向切向反号，三角绕向要跟着翻
    let ccw = sweep_rad >= 0.0;
    let h2 = height / 2.0;

    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    // 矩形截面 4 个角（径向-Z 平面内，逆时针）：
    // 0: (r_inside, -h2)  1: (r_outside, -h2)  2: (r_outside, h2)  3: (r_inside, h2)
    let corners = [
        (r_inside, -h2),
        (r_outside, -h2),
        (r_outside, h2),
        (r_inside, h2),
    ];
    // 4 个侧面：底(0→1)、外(1→2)、顶(2→3)、内(3→0)；法线写在 (径向, z) 分量上
    let faces = [
        (0usize, 1usize, (0.0f32, -1.0f32)),
        (1, 2, (1.0, 0.0)),
        (2, 3, (0.0, 1.0)),
        (3, 0, (-1.0, 0.0)),
    ];

    let ring_count = if is_full { segments } else { segments + 1 };
    let ring_phi = |i: u32| sweep_rad * i as f32 / segments as f32;

    // 每个侧面独立顶点：棱边两侧法线不同，共享顶点会把硬边抹平
    for &(e0, e1, (nr, nz)) in &faces {
        let base = vertices.len() as u32;
        for i in 0..ring_count {
            let (sin_phi, cos_phi) = ring_phi(i).sin_cos();
            let n = Vec3::new(nr * cos_phi, nr * sin_phi, nz);
            for &k in &[e0, e1] {
                let (cr, cz) = corners[k];
                vertices.push(Vec3::new(cr * cos_phi, cr * sin_phi, cz));
                normals.push(n);
            }
        }
        for i in 0..segments {
            let next = if is_full { (i + 1) % segments } else { i + 1 };
            let a = base + i * 2;
            let b = a + 1;
            let c = base + next * 2;
            let d = c + 1;
            if ccw {
                indices.extend_from_slice(&[a, c, b, b, c, d]);
            } else {
                indices.extend_from_slice(&[a, b, c, b, d, c]);
            }
        }
    }

    // 非全环：加矩形端面
    if !is_full {
        let add_rect_cap = |verts: &mut Vec<Vec3>,
                            norms: &mut Vec<Vec3>,
                            idxs: &mut Vec<u32>,
                            phi: f32,
                            normal: Vec3,
                            flip: bool| {
            let (sin_phi, cos_phi) = phi.sin_cos();
            let base = verts.len() as u32;
            for &(cr, cz) in &corners {
                verts.push(Vec3::new(cr * cos_phi, cr * sin_phi, cz));
                norms.push(normal);
            }
            if flip {
                idxs.extend_from_slice(&[base, base + 2, base + 1]);
                idxs.extend_from_slice(&[base, base + 3, base + 2]);
            } else {
                idxs.extend_from_slice(&[base, base + 1, base + 2]);
                idxs.extend_from_slice(&[base, base + 2, base + 3]);
            }
        };

        let phi_end = ring_phi(ring_count - 1);
        let (sin_end, cos_end) = phi_end.sin_cos();
        let (n_start, n_end) = if ccw {
            (Vec3::new(0.0, -1.0, 0.0), Vec3::new(-sin_end, cos_end, 0.0))
        } else {
            (Vec3::new(0.0, 1.0, 0.0), Vec3::new(sin_end, -cos_end, 0.0))
        };
        add_rect_cap(
            &mut vertices,
            &mut normals,
            &mut indices,
            0.0,
            n_start,
            !ccw,
        );
        add_rect_cap(
            &mut vertices,
            &mut normals,
            &mut indices,
            phi_end,
            n_end,
            ccw,
        );
    }

    // 内缘贴轴（rins ≈ 0）：内壁整面缩到轴线段上收没，顶/底面收成对轴心的扇，
    if r_inside.abs() < r_outside * AXIS_PINCH_REL {
        collapse_onto_axis(&mut vertices, &mut indices, r_outside * AXIS_PINCH_REL);
    }

    let aabb = compute_aabb(&vertices);
    PlantMesh {
        vertices,
        normals,
        indices,
        wire_vertices: vec![],
        aabb,
    }
}

// ─── Pyramid ────────────────────────────────────────────────────────────────

/// 棱锥/棱台：底面矩形 (xbot×ybot) 在 z=-h/2，顶面矩形 (xtop×ytop) 在 z=h/2。
pub fn gen_pyramid(
    xbot: f32,
    ybot: f32,
    xtop: f32,
    ytop: f32,
    height: f32,
    xoff: f32,
    yoff: f32,
) -> PlantMesh {
    let h2 = height / 2.0;
    // 亚微米级的边长按 0 处理：顶/底该退化成点或线时就干净地退化，别留下狭长三角
    let snap = |v: f32| if v < DEGENERATE_EDGE { 0.0 } else { v };
    let hx_b = snap(xbot / 2.0);
    let hy_b = snap(ybot / 2.0);
    let hx_t = snap(xtop / 2.0);
    let hy_t = snap(ytop / 2.0);
    // 偏移在上下面各摊一半，与 aios-core `LSnout::end_centers` 同一约定
    let ox = xoff / 2.0;
    let oy = yoff / 2.0;

    // 底面 4 角（逆时针从上方看）
    let b = [
        Vec3::new(-hx_b - ox, -hy_b - oy, -h2),
        Vec3::new(hx_b - ox, -hy_b - oy, -h2),
        Vec3::new(hx_b - ox, hy_b - oy, -h2),
        Vec3::new(-hx_b - ox, hy_b - oy, -h2),
    ];
    // 顶面 4 角
    let t = [
        Vec3::new(-hx_t + ox, -hy_t + oy, h2),
        Vec3::new(hx_t + ox, -hy_t + oy, h2),
        Vec3::new(hx_t + ox, hy_t + oy, h2),
        Vec3::new(-hx_t + ox, hy_t + oy, h2),
    ];

    let mut vertices = Vec::new();
    let mut normals = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    // 顶/底可能退化成点（棱锥）或线（楔形）：按四边形统一出三角，逐个丢掉零面积的
    let mut push_face = |quad: &[Vec3]| {
        let mut tris: Vec<[usize; 3]> = Vec::with_capacity(2);
        for k in 1..quad.len() - 1 {
            tris.push([0, k, k + 1]);
        }
        let normal = tris
            .iter()
            .map(|&[i0, i1, i2]| (quad[i1] - quad[i0]).cross(quad[i2] - quad[i0]))
            .find(|n| n.length() > TRI_AREA_EPS)
            .map(|n| n.normalize());
        let Some(normal) = normal else {
            return;
        };
        for [i0, i1, i2] in tris {
            let (p0, p1, p2) = (quad[i0], quad[i1], quad[i2]);
            if (p1 - p0).cross(p2 - p0).length() <= TRI_AREA_EPS {
                continue;
            }
            let base = vertices.len() as u32;
            vertices.extend_from_slice(&[p0, p1, p2]);
            normals.extend_from_slice(&[normal, normal, normal]);
            indices.extend_from_slice(&[base, base + 1, base + 2]);
        }
    };

    for i in 0..4 {
        let j = (i + 1) % 4;
        push_face(&[b[i], b[j], t[j], t[i]]);
    }
    push_face(&[b[0], b[3], b[2], b[1]]);
    push_face(&[t[0], t[1], t[2], t[3]]);

    let aabb = compute_aabb(&vertices);
    PlantMesh {
        vertices,
        normals,
        indices,
        wire_vertices: vec![],
        aabb,
    }
}

// ─── Unit meshes (used by tessellate_libgm_param) ───────────────────────────

/// 半径 0.5 的球，段数由调用方给。
pub fn unit_sphere(stacks: u32, slices: u32) -> PlantMesh {
    gen_sphere(0.5, stacks, slices)
}

// ─── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh_assert::*;

    /// 摆在模块顶上的 `DEFAULT_*_SEGMENTS` 会被下一个人当成「合理取值」接着用，
    #[test]
    fn the_generators_carry_no_default_segment_count() {
        let source = include_str!("mesh_primitives.rs");
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        for line in production.lines() {
            let line = line.trim();
            assert!(
                !(line.starts_with("const ") && line.contains("SEGMENTS")),
                "默认段数常量又回来了: {line}"
            );
        }
        assert!(
            production.contains("pub fn unit_sphere(stacks: u32, slices: u32)"),
            "单位球的段数必须由调用方给"
        );
    }

    #[test]
    fn sphere_matches_analytic_volume() {
        let mesh = gen_sphere(1.0, 16, 32);
        assert_solid_mesh(&mesh, "sphere");
        assert_bounds(&mesh, Vec3::splat(-1.0), Vec3::splat(1.0), "sphere");
        assert_volume(&mesh, 4.0 / 3.0 * PI, 0.04, "sphere");
    }

    #[test]
    fn unit_sphere_is_radius_half() {
        let mesh = unit_sphere(16, 36);
        assert_solid_mesh(&mesh, "unit_sphere");
        assert_bounds(&mesh, Vec3::splat(-0.5), Vec3::splat(0.5), "unit_sphere");
        assert_volume(&mesh, 4.0 / 3.0 * PI * 0.125, 0.04, "unit_sphere");
    }

    #[test]
    fn snout_frustum_matches_analytic_volume() {
        let (rb, rt, h) = (2.0f32, 1.0f32, 3.0f32);
        let mesh = gen_snout(rb, rt, h, 0.0, 0.0, 32);
        assert_solid_mesh(&mesh, "snout frustum");
        assert_bounds(&mesh, Vec3::new(-2.0, -2.0, -1.5), Vec3::new(2.0, 2.0, 1.5), "snout frustum");
        let exact = PI * h * (rb * rb + rb * rt + rt * rt) / 3.0;
        assert_volume(&mesh, exact, 0.02, "snout frustum");
    }

    #[test]
    fn snout_cone_matches_analytic_volume() {
        let mesh = gen_snout(2.0, 0.0, 3.0, 0.0, 0.0, 32);
        assert_solid_mesh(&mesh, "snout cone");
        assert_bounds(&mesh, Vec3::new(-2.0, -2.0, -1.5), Vec3::new(2.0, 2.0, 1.5), "snout cone");
        assert_volume(&mesh, PI * 4.0 * 3.0 / 3.0, 0.02, "snout cone");
    }

    #[test]
    fn eccentric_snout_keeps_volume_and_shifts_top() {
        let (rb, rt, h) = (2.0f32, 1.0f32, 3.0f32);
        let (ox, oy) = (0.5f32, 0.3f32);
        let mesh = gen_snout(rb, rt, h, ox, oy, 32);
        assert_solid_mesh(&mesh, "snout eccentric");
        assert_bounds(
            &mesh,
            Vec3::new(-rb - ox / 2.0, -rb - oy / 2.0, -h / 2.0),
            Vec3::new(rb - ox / 2.0, rb - oy / 2.0, h / 2.0),
            "snout eccentric",
        );
        let exact = PI * h * (rb * rb + rb * rt + rt * rt) / 3.0;
        assert_volume(&mesh, exact, 0.02, "snout eccentric");
    }

    /// 依据 `GM_Snout::calcFacetsWithoutSurfaces`（libgm 3.1 `0x1009EA30`）。
    #[test]
    fn the_eccentric_offset_is_split_between_the_two_ends() {
        let (rb, rt, h) = (66.33f32 / 2.0, 84.42f32 / 2.0, 115.2f32);
        let (ox, oy) = (12.06f32, 4.0f32); // x 取活库里那件真实偏心异径管的 POFF
        let mesh = gen_snout(rb, rt, h, ox, oy, 48);
        assert_solid_mesh(&mesh, "snout offset split");
        let ring_center = |want_z: f32| -> Vec3 {
            let pts: Vec<Vec3> = mesh
                .vertices
                .iter()
                .copied()
                .filter(|v| (v.z - want_z).abs() < 1e-3)
                .collect();
            assert!(!pts.is_empty(), "z = {want_z} 这一端一个顶点都没有");
            let lo = pts.iter().copied().fold(Vec3::splat(f32::MAX), Vec3::min);
            let hi = pts.iter().copied().fold(Vec3::splat(f32::MIN), Vec3::max);
            (lo + hi) / 2.0
        };
        let bottom = ring_center(-h / 2.0);
        let top = ring_center(h / 2.0);
        let tol = 1e-2;

        assert!(
            bottom.abs_diff_eq(Vec3::new(-ox / 2.0, -oy / 2.0, -h / 2.0), tol),
            "底圈中心 {bottom} 不在 (-XOFF/2, -YOFF/2, -h/2)——偏移八成又整个压在顶面了"
        );
        assert!(top.abs_diff_eq(Vec3::new(ox / 2.0, oy / 2.0, h / 2.0), tol), "顶圈中心 {top} 不在 (+XOFF/2, +YOFF/2, +h/2)");
        assert!(
            (top - bottom).truncate().abs_diff_eq(glam::Vec2::new(ox, oy), tol),
            "两端相对位移 {} 不等于整个 (XOFF, YOFF)",
            (top - bottom).truncate()
        );
        let exact = PI * h * (rb * rb + rb * rt + rt * rt) / 3.0;
        assert_volume(&mesh, exact, 0.01, "snout offset split");
    }

    #[test]
    fn unsheared_slope_cylinder_is_a_plain_cylinder() {
        let mesh = gen_slope_ended_cylinder(1.0, 2.0, [0.0, 0.0], [0.0, 0.0], 32);
        assert_solid_mesh(&mesh, "slope cyl straight");
        assert_bounds(&mesh, Vec3::new(-1.0, -1.0, 0.0), Vec3::new(1.0, 1.0, 2.0), "slope cyl straight");
        assert_volume(&mesh, PI * 2.0, 0.02, "slope cyl straight");
    }

    #[test]
    fn single_sheared_slope_cylinder_tilts_bottom_only() {
        let angle = 15.0f32.to_radians();
        let mesh = gen_slope_ended_cylinder(1.0, 2.0, [angle, 0.0], [0.0, 0.0], 32);
        assert_solid_mesh(&mesh, "slope cyl single shear");
        assert_bounds(&mesh, Vec3::new(-1.0, -1.0, -angle.tan()), Vec3::new(1.0, 1.0, 2.0), "slope cyl single shear");
        assert_volume(&mesh, PI * 2.0, 0.02, "slope cyl single shear");
    }

    #[test]
    fn double_sheared_slope_cylinder_keeps_volume() {
        let btm = [10.0f32.to_radians(), 5.0f32.to_radians()];
        let top = [8.0f32.to_radians(), 3.0f32.to_radians()];
        let mesh = gen_slope_ended_cylinder(1.0, 2.0, btm, top, 32);
        assert_solid_mesh(&mesh, "slope cyl double shear");
        assert_volume(&mesh, PI * 2.0, 0.02, "slope cyl double shear");
    }

    #[test]
    fn spherical_dish_matches_cap_volume() {
        let (dia, h) = (4.0f32, 1.0f32);
        let mesh = gen_spherical_dish(dia, h, 24, 12);
        assert_solid_mesh(&mesh, "spherical dish");
        assert_bounds(&mesh, Vec3::new(-2.0, -2.0, 0.0), Vec3::new(2.0, 2.0, h), "spherical dish");
        let r = dia / 2.0;
        let sphere_r = (r * r + h * h) / (2.0 * h);
        let exact = PI * h * h * (3.0 * sphere_r - h) / 3.0;
        assert_volume(&mesh, exact, 0.04, "spherical dish");
    }

    #[test]
    fn hemispherical_dish_matches_half_sphere() {
        let mesh = gen_spherical_dish(4.0, 2.0, 24, 12);
        assert_solid_mesh(&mesh, "hemisphere dish");
        assert_bounds(&mesh, Vec3::new(-2.0, -2.0, 0.0), Vec3::new(2.0, 2.0, 2.0), "hemisphere dish");
        assert_volume(&mesh, 2.0 / 3.0 * PI * 8.0, 0.04, "hemisphere dish");
    }

    #[test]
    fn deep_spherical_dish_passes_the_equator() {
        let (dia, h) = (4.0f32, 3.0f32);
        let mesh = gen_spherical_dish(dia, h, 24, 12);
        assert_solid_mesh(&mesh, "deep spherical dish");
        let r = dia / 2.0;
        let sphere_r = (r * r + h * h) / (2.0 * h);
        assert_bounds_tol(
            &mesh,
            Vec3::new(-sphere_r, -sphere_r, 0.0),
            Vec3::new(sphere_r, sphere_r, h),
            sphere_r * 0.01,
            "deep spherical dish",
        );
        let exact = PI * h * h * (3.0 * sphere_r - h) / 3.0;
        assert_volume(&mesh, exact, 0.04, "deep spherical dish");
    }

    /// 刻意在测试里独立写一遍，而不是调 `libgm_discretise::elliptical_dish_facets`：
    fn torispherical_arc(a: f64, h: f64) -> (f64, f64, f64) {
        let s = (a * a + h * h).sqrt();
        let r_k = h / (1.0 + (a - h) / s);
        let r_c = (a * a + h * h - 2.0 * a * r_k) / (2.0 * (h - r_k));
        (r_k, r_c, ((r_c - h) / (r_c - r_k)).acos())
    }

    fn torispherical(a: f64, h: f64) -> TorisphericalArc {
        let (r_k, r_c, theta) = torispherical_arc(a, h);
        TorisphericalArc {
            base_radius: a as f32,
            height: h as f32,
            hub_radius: r_c as f32,
            knuckle_radius: r_k as f32,
            transition_angle: theta as f32,
        }
    }

    fn torispherical_volume(a: f64, h: f64) -> f64 {
        let (r_k, r_c, t) = torispherical_arc(a, h);
        let rho = a - r_k;
        let (c, s2) = (t.cos(), (2.0 * t).sin());
        let hub = r_c * r_c * r_c * (2.0 / 3.0 - c + c * c * c / 3.0);
        let knuckle = r_k
            * (rho * rho * c
                + 2.0 * rho * r_k * (std::f64::consts::FRAC_PI_4 - t / 2.0 + s2 / 4.0)
                + r_k * r_k * (c - c * c * c / 3.0));
        std::f64::consts::PI * (hub + knuckle)
    }

    #[test]
    fn elliptical_dish_is_a_torispherical_head_not_an_ellipsoid() {
        let (a, h) = (10.0f64, 1.0f64);
        let arc = torispherical(a, h);
        let mesh = gen_elliptical_dish(arc, 48, 8, 24);
        assert_solid_mesh(&mesh, "torispherical dish");
        assert_bounds(
            &mesh,
            Vec3::new(-a as f32, -a as f32, 0.0),
            Vec3::new(a as f32, a as f32, h as f32),
            "torispherical dish",
        );
        let exact = torispherical_volume(a, h);
        assert_volume(&mesh, exact as f32, 0.02, "torispherical dish");
        let ellipsoid = 2.0 / 3.0 * std::f64::consts::PI * a * a * h;
        assert!(
            (exact - ellipsoid).abs() > exact * 0.05,
            "这组尺寸下托里球形封头 {exact} 与旋转椭球 {ellipsoid} 分不开，\
             换一组尺寸——否则这条测试证明不了换没换对曲面"
        );
    }

    #[test]
    fn the_two_arcs_meet_smoothly_at_the_transition_angle() {
        let (a, h) = (2.0f32, 1.0f32);
        let arc = torispherical(a as f64, h as f64);
        let t = arc.transition_angle;
        assert!((t.to_degrees() - 26.565).abs() < 0.01, "交接角 {}° 不是 atan2(h, a)", t.to_degrees());

        let (sin_t, cos_t) = t.sin_cos();
        let hub_end = (
            arc.hub_radius * sin_t,
            arc.hub_radius * cos_t + h - arc.hub_radius,
        );
        let knuckle_start = (
            (a - arc.knuckle_radius) + arc.knuckle_radius * sin_t,
            arc.knuckle_radius * cos_t,
        );
        assert!(
            (hub_end.0 - knuckle_start.0).abs() < 1e-4
                && (hub_end.1 - knuckle_start.1).abs() < 1e-4,
            "球冠段末点 {hub_end:?} 与拐角段首点 {knuckle_start:?} 对不上"
        );
        let mesh = gen_elliptical_dish(arc, 32, 6, 6);
        assert_solid_mesh(&mesh, "torispherical smooth");
    }

    #[test]
    fn a_hemispherical_torispherical_head_matches_the_spherical_dish() {
        let r = 3.0f32;
        let arc = TorisphericalArc {
            base_radius: r,
            height: r,
            hub_radius: r,
            knuckle_radius: r,
            transition_angle: PI / 4.0, // isSpherical 走的固定 45°
        };
        let mesh = gen_elliptical_dish(arc, 32, 8, 8);
        assert_solid_mesh(&mesh, "hemispherical torispherical");
        assert_volume(&mesh, 2.0 / 3.0 * PI * r * r * r, 0.02, "hemispherical torispherical");
    }

    #[test]
    fn circular_torus_full_ring_matches_analytic_volume() {
        let (rins, rout) = (2.0f32, 4.0f32);
        let mesh = gen_circular_torus(rins, rout, 360.0, 32, 24);
        assert_solid_mesh(&mesh, "ctorus full");
        assert_bounds(&mesh, Vec3::new(-4.0, -4.0, -1.0), Vec3::new(4.0, 4.0, 1.0), "ctorus full");
        let tube_r = (rout - rins) / 2.0;
        let center_r = (rout + rins) / 2.0;
        let exact = 2.0 * PI * PI * center_r * tube_r * tube_r;
        assert_volume(&mesh, exact, 0.04, "ctorus full");
    }

    #[test]
    fn circular_torus_quarter_is_a_quarter_of_the_ring() {
        let (rins, rout) = (2.0f32, 4.0f32);
        let mesh = gen_circular_torus(rins, rout, 90.0, 32, 24);
        assert_solid_mesh(&mesh, "ctorus quarter");
        assert_bounds(&mesh, Vec3::new(0.0, 0.0, -1.0), Vec3::new(4.0, 4.0, 1.0), "ctorus quarter");
        let tube_r = (rout - rins) / 2.0;
        let center_r = (rout + rins) / 2.0;
        let exact = 2.0 * PI * PI * center_r * tube_r * tube_r / 4.0;
        assert_volume(&mesh, exact, 0.04, "ctorus quarter");
    }

    #[test]
    fn negative_sweep_torus_stays_outward_oriented() {
        let mesh = gen_circular_torus(2.0, 4.0, -90.0, 32, 24);
        assert_solid_mesh(&mesh, "ctorus negative sweep");
        assert_bounds(&mesh, Vec3::new(0.0, -4.0, -1.0), Vec3::new(4.0, 0.0, 1.0), "ctorus negative sweep");
        let exact = 2.0 * PI * PI * 3.0 / 4.0;
        assert_volume(&mesh, exact, 0.04, "ctorus negative sweep");
    }

    #[test]
    fn rectangular_torus_full_ring_matches_annulus_volume() {
        let (rins, rout, h) = (2.0f32, 4.0f32, 1.5f32);
        let mesh = gen_rectangular_torus(rins, rout, h, 360.0, 32);
        assert_solid_mesh(&mesh, "rtorus full");
        assert_bounds(&mesh, Vec3::new(-4.0, -4.0, -0.75), Vec3::new(4.0, 4.0, 0.75), "rtorus full");
        let exact = PI * (rout * rout - rins * rins) * h;
        assert_volume(&mesh, exact, 0.02, "rtorus full");
    }

    #[test]
    fn rectangular_torus_quarter_is_a_quarter_of_the_ring() {
        let (rins, rout, h) = (2.0f32, 4.0f32, 1.5f32);
        let mesh = gen_rectangular_torus(rins, rout, h, 90.0, 32);
        assert_solid_mesh(&mesh, "rtorus quarter");
        assert_bounds(&mesh, Vec3::new(0.0, 0.0, -0.75), Vec3::new(4.0, 4.0, 0.75), "rtorus quarter");
        let exact = PI * (rout * rout - rins * rins) * h / 4.0;
        assert_volume(&mesh, exact, 0.02, "rtorus quarter");
    }

    #[test]
    fn negative_sweep_rectangular_torus_stays_outward_oriented() {
        let mesh = gen_rectangular_torus(2.0, 4.0, 1.5, -90.0, 32);
        assert_solid_mesh(&mesh, "rtorus negative sweep");
        assert_bounds(&mesh, Vec3::new(0.0, -4.0, -0.75), Vec3::new(4.0, 0.0, 0.75), "rtorus negative sweep");
        assert_volume(&mesh, PI * 12.0 * 1.5 / 4.0, 0.02, "rtorus negative sweep");
    }

    #[test]
    fn a_zero_inner_radius_circular_torus_is_a_closed_horn_solid() {
        let rout = 8.0f32;
        let mesh = gen_circular_torus(0.0, rout, 360.0, 32, 24);
        assert_solid_mesh(&mesh, "horn torus full");
        let r = rout / 2.0;
        assert_volume(&mesh, 2.0 * PI * PI * r * r * r, 0.04, "horn torus full");
        let quarter = gen_circular_torus(0.0, rout, 90.0, 32, 24);
        assert_solid_mesh(&quarter, "horn torus quarter");
        assert_volume(&quarter, 2.0 * PI * PI * r * r * r / 4.0, 0.04, "horn torus quarter");
    }

    #[test]
    fn a_zero_inner_radius_rectangular_torus_is_a_solid_cylinder_sector() {
        let (rout, h) = (8.0f32, 4.0f32);
        let full = gen_rectangular_torus(0.0, rout, h, 360.0, 32);
        assert_solid_mesh(&full, "rtorus pinched full");
        assert_volume(&full, PI * rout * rout * h, 0.02, "rtorus pinched full");
        let quarter = gen_rectangular_torus(0.0, rout, h, 90.0, 32);
        assert_solid_mesh(&quarter, "rtorus pinched quarter");
        assert_volume(&quarter, PI * rout * rout * h / 4.0, 0.02, "rtorus pinched quarter");
    }

    #[test]
    fn pyramid_frustum_matches_prismatoid_volume() {
        let mesh = gen_pyramid(4.0, 3.0, 2.0, 1.5, 5.0, 0.0, 0.0);
        assert_solid_mesh(&mesh, "pyramid frustum");
        assert_bounds(&mesh, Vec3::new(-2.0, -1.5, -2.5), Vec3::new(2.0, 1.5, 2.5), "pyramid frustum");
        assert_volume(&mesh, 5.0 / 6.0 * (12.0 + 4.0 * 6.75 + 3.0), 0.001, "pyramid frustum");
    }

    #[test]
    fn pyramid_apex_matches_cone_volume() {
        let mesh = gen_pyramid(4.0, 3.0, 0.0, 0.0, 5.0, 0.0, 0.0);
        assert_solid_mesh(&mesh, "pyramid apex");
        assert_bounds(&mesh, Vec3::new(-2.0, -1.5, -2.5), Vec3::new(2.0, 1.5, 2.5), "pyramid apex");
        assert_volume(&mesh, 12.0 * 5.0 / 3.0, 0.001, "pyramid apex");
    }

    #[test]
    fn pyramid_ridge_top_degenerates_to_a_line() {
        let mesh = gen_pyramid(4.0, 3.0, 0.0, 1.5, 5.0, 0.0, 0.0);
        assert_solid_mesh(&mesh, "pyramid ridge");
        assert_bounds(&mesh, Vec3::new(-2.0, -1.5, -2.5), Vec3::new(2.0, 1.5, 2.5), "pyramid ridge");
        assert_volume(&mesh, 5.0 / 6.0 * (12.0 + 4.0 * 4.5 + 0.0), 0.001, "pyramid ridge");
    }

    #[test]
    fn eccentric_pyramid_splits_the_offset_between_faces() {
        let mesh = gen_pyramid(4.0, 3.0, 2.0, 1.5, 5.0, 1.0, 0.5);
        assert_solid_mesh(&mesh, "pyramid offset");
        assert_bounds(&mesh, Vec3::new(-2.5, -1.75, -2.5), Vec3::new(1.5, 1.25, 2.5), "pyramid offset");
        assert_volume(&mesh, 5.0 / 6.0 * (12.0 + 4.0 * 6.75 + 3.0), 0.001, "pyramid offset");
    }
}
