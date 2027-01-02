//! ADR-029 / ADR-113：把磁盘 `.mesh` 送进 e3d-model 的 CSG 门面 `e3d_model::csg`（纯 Rust 的 manifold-rust）
//! 做 CSG，再写回 `PlantMesh`。
//! 导入用 f64 顶点 + 同一份 `DMat4` 变换，失败上浮，不吞成空流形。

use aios_core::shape::pdms_shape::PlantMesh;
use anyhow::anyhow;
use e3d_model::csg::Manifold;
use glam::{DMat4, Vec3};
use parry3d::bounding_volume::Aabb;
use parry3d::math::Point;
use std::collections::HashMap;
use std::path::Path;

/// 两个顶点近到这个距离（mm）就当同一个点。与 `sweep_mesh` / `manifold_tessellate`
const WELD_EPS: f32 = 1e-4;

/// 同一位置上夹角小于 10° 的面属于同一光顺组。
const SMOOTH_NORMAL_COS: f64 = 0.984_807_753_012_208; // cos(10°)

/// glam 列主序 4×4 → [`Manifold::transform`] 的 4×3 仿射（列主序，末列平移）。
pub fn dmat4_to_affine4x3(m: DMat4) -> [f64; 12] {
    [
        m.x_axis.x, m.x_axis.y, m.x_axis.z, m.y_axis.x, m.y_axis.y, m.y_axis.z, m.z_axis.x,
        m.z_axis.y, m.z_axis.z, m.w_axis.x, m.w_axis.y, m.w_axis.z,
    ]
}

pub fn plant_mesh_to_manifold(mesh: &PlantMesh, mat: DMat4) -> anyhow::Result<Manifold> {
    if mesh.indices.len() < 3 || mesh.vertices.len() < 3 {
        anyhow::bail!(
            "mesh has no triangles (verts={} idx={})",
            mesh.vertices.len(),
            mesh.indices.len()
        );
    }
    // PlantMesh 为硬边渲染会按面复制顶点；Manifold 的输入拓扑则要求相邻面
    let mut vert_props = Vec::with_capacity(mesh.vertices.len() * 3);
    let mut vertex_ids = Vec::with_capacity(mesh.vertices.len());
    let mut welded = HashMap::<[u64; 3], u64>::new();
    for v in &mesh.vertices {
        let p = mat.transform_point3(glam::DVec3::new(v.x as f64, v.y as f64, v.z as f64));
        let canonical = |value: f64| if value == 0.0 { 0.0 } else { value };
        let key = [canonical(p.x).to_bits(), canonical(p.y).to_bits(), canonical(p.z).to_bits(),];
        let next = welded.len() as u64;
        let id = *welded.entry(key).or_insert_with(|| {
            vert_props.push(p.x);
            vert_props.push(p.y);
            vert_props.push(p.z);
            next
        });
        vertex_ids.push(id);
    }
    let tri: Vec<u64> = mesh
        .indices
        .iter()
        .map(|&index| vertex_ids[index as usize])
        .collect();
    Manifold::from_mesh_f64(&vert_props, 3, &tri)
        .map_err(|error| anyhow!("manifold ingest failed: {error}"))
}

/// 把 libgm/Core3D 兼容的 Manifold 实体转成 Plant UI 旧版 `.mesh` 格式。
/// 直读生成器和原有参数化生成器必须共用这一个转换口径，否则硬边
pub fn manifold_to_plant_mesh(solid: &Manifold) -> PlantMesh {
    let (props, n_props, tri) = solid.to_mesh_f64();
    if n_props < 3 || tri.len() < 3 || props.len() < n_props {
        return PlantMesh::default();
    }
    let vert_count = props.len() / n_props;
    let mut source_vertices = Vec::with_capacity(vert_count);
    let mut source_f64 = Vec::with_capacity(vert_count);
    let mut aabb = Aabb::new_invalid();
    for i in 0..vert_count {
        let base = i * n_props;
        let q = glam::DVec3::new(props[base], props[base + 1], props[base + 2]);
        let p = Vec3::new(q.x as f32, q.y as f32, q.z as f32);
        aabb.take_point(Point::new(p.x, p.y, p.z));
        source_vertices.push(p);
        source_f64.push(q);
    }

    // Manifold 输出共享拓扑顶点，但没有随顶点输出法线。先收集有效面，再按精确位置
    struct Face {
        vertices: [usize; 3],
        normal: glam::DVec3,
        weight: f64,
    }
    let position_key = |p: glam::DVec3| {
        let canonical = |value: f64| if value == 0.0 { 0.0 } else { value };
        [canonical(p.x).to_bits(), canonical(p.y).to_bits(), canonical(p.z).to_bits(),]
    };
    let mut faces = Vec::with_capacity(tri.len() / 3);
    let mut incident = HashMap::<[u64; 3], Vec<usize>>::new();
    for face in tri.chunks_exact(3) {
        let [i, j, k] = [face[0] as usize, face[1] as usize, face[2] as usize];
        // 法向在 f64 上算。顶点存 f32 是渲染的要求，但在 23400mm 这种量级上
        // NaN，一路写进 .mesh 文件。
        let (fa, fb, fc) = (source_vertices[i], source_vertices[j], source_vertices[k]);
        if fa.distance_squared(fb) <= WELD_EPS * WELD_EPS
            || fb.distance_squared(fc) <= WELD_EPS * WELD_EPS
            || fc.distance_squared(fa) <= WELD_EPS * WELD_EPS
        {
            continue;
        }
        let (a, b, c) = (source_f64[i], source_f64[j], source_f64[k]);
        let cross = (b - a).cross(c - a);
        let len = cross.length();
        if !(len > 0.0) {
            // f64 下都零面积：这个三角形不携带任何面积或朝向，留着只能污染法向。
            continue;
        }
        let face_index = faces.len();
        faces.push(Face { vertices: [i, j, k], normal: cross / len, weight: len, });
        for source_index in [i, j, k] {
            incident.entry(position_key(source_f64[source_index])).or_default().push(face_index);
        }
    }

    let mut vertices = Vec::with_capacity(faces.len() * 3);
    let mut normals = Vec::with_capacity(faces.len() * 3);
    let mut indices = Vec::with_capacity(faces.len() * 3);
    for face in &faces {
        let base = vertices.len() as u32;
        for &source_index in &face.vertices {
            let key = position_key(source_f64[source_index]);
            let mut sum = glam::DVec3::ZERO;
            for &incident_index in &incident[&key] {
                let neighbour = &faces[incident_index];
                if face.normal.dot(neighbour.normal) >= SMOOTH_NORMAL_COS {
                    sum += neighbour.normal * neighbour.weight;
                }
            }
            let smooth = sum.try_normalize().unwrap_or(face.normal);
            vertices.push(source_vertices[source_index]);
            normals.push(Vec3::new(smooth.x as f32, smooth.y as f32, smooth.z as f32));
        }
        indices.extend([base, base + 1, base + 2]);
    }
    PlantMesh { indices, vertices, normals, wire_vertices: vec![], aabb: Some(aabb), }
}

/// Direct world-space AABB from a `Manifold`'s precomputed `f64` bounds projected to `f32`.
/// Matches `manifold_to_plant_mesh(solid).aabb` without exporting mesh buffers or smoothing normals.
pub fn manifold_world_aabb(solid: &Manifold) -> Option<Aabb> {
    let bb = solid.bounding_box()?;
    let (lo, hi) = (bb.min(), bb.max());
    let mut aabb = Aabb::new_invalid();
    aabb.take_point(Point::new(lo[0] as f32, lo[1] as f32, lo[2] as f32));
    aabb.take_point(Point::new(hi[0] as f32, hi[1] as f32, hi[2] as f32));
    Some(aabb)
}

/// Combined world-space AABB across independent display parts without exporting mesh buffers
/// or smoothing normals.
pub fn manifolds_world_aabb(solids: &[Manifold]) -> Option<Aabb> {
    let mut aabb = Aabb::new_invalid();
    let mut any = false;
    for solid in solids {
        let Some(part) = manifold_world_aabb(solid) else {
            continue;
        };
        aabb.take_point(part.mins);
        aabb.take_point(part.maxs);
        any = true;
    }
    any.then_some(aabb)
}

/// Convert and concatenate independent display parts without a boolean union.
pub fn manifolds_to_plant_mesh(solids: &[Manifold]) -> PlantMesh {
    manifolds_to_transformed_plant_mesh(solids, DMat4::IDENTITY)
}

/// Apply one placement to every independent part, then concatenate their
pub fn manifolds_to_transformed_plant_mesh(solids: &[Manifold], transform: DMat4) -> PlantMesh {
    let mut out = PlantMesh::default();
    let mut aabb = Aabb::new_invalid();
    for solid in solids {
        let transformed = solid.transform(&dmat4_to_affine4x3(transform));
        let part = manifold_to_plant_mesh(&transformed);
        let base = out.vertices.len() as u32;
        for vertex in &part.vertices {
            aabb.take_point(Point::new(vertex.x, vertex.y, vertex.z));
        }
        out.vertices.extend(part.vertices);
        out.normals.extend(part.normals);
        out.indices
            .extend(part.indices.into_iter().map(|index| index + base));
    }
    if !out.vertices.is_empty() {
        out.aabb = Some(aabb);
    }
    out
}

pub fn load_manifold(dir: &Path, id: &str, mat: DMat4, _more_precision: bool) -> anyhow::Result<Manifold> {
    let mesh = PlantMesh::des_mesh_file(&dir.join(format!("{id}.mesh")))?;
    plant_mesh_to_manifold(&mesh, mat)
}

/// 负实体在做差之前沿每根轴各向外让出的量（mm，绝对量）：
/// [`libgm_discretise::RES_TOL_MM`]，也就是 libgm 的 `GM_User::restol_`。
/// - `=24381/36945` 那颗穹顶的 NREV 跟 PANE 是同一个圆柱，只在内部多挖一个半球。
///   薄片——实测 **亏格 −131，132 个互不相连的壳**：一个半球加 131 片碎屑。碎屑体积
///   只有 1e-7，体积对拍根本发现不了，但会进 `.mesh`、会 z-fighting、会让后续布尔
/// - `pe:17496_105828`（GWALL）那个穿透洞更直接：NXTR 的出口面与墙外表面共面到 f32
/// 沿墙厚只有 750mm，1e-6 给出 0.000375mm，比实测的 0.01mm 缝还小一个量级。而 libgm
const NEGATIVE_INFLATE_MM: f64 = crate::libgm_discretise::RES_TOL_MM;

/// 以自身包围盒中心为原点放大，位置不动，每根轴向外各让 `grow` 毫米。
fn inflate_about_center(solid: &Manifold, grow: f64) -> Manifold {
    let Some(bb) = solid.bounding_box() else {
        return solid.clone();
    };
    let (lo, hi) = (bb.min(), bb.max());
    let center = glam::DVec3::new((lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5);
    let axis_scale = |min: f64, max: f64| {
        let extent = max - min;
        if extent > f64::EPSILON {
            (extent + 2.0 * grow) / extent
        } else {
            1.0
        }
    };
    let scale = glam::DVec3::new(axis_scale(lo[0], hi[0]), axis_scale(lo[1], hi[1]), axis_scale(lo[2], hi[2]));
    let m = DMat4::from_translation(center)
        * DMat4::from_scale(scale)
        * DMat4::from_translation(-center);
    solid.transform(&dmat4_to_affine4x3(m))
}

pub fn subtract_negatives(pos: Manifold, negs: &[Manifold]) -> Manifold {
    if negs.is_empty() {
        return pos;
    }
    let mut group = Vec::with_capacity(1 + negs.len());
    group.push(pos);
    group.extend(
        negs.iter()
            .map(|neg| inflate_about_center(neg, NEGATIVE_INFLATE_MM)),
    );
    Manifold::batch_difference(&group)
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec3;

    #[test]
    fn affine4x3_keeps_translation_in_last_column() {
        let m = DMat4::from_translation(DVec3::new(10.0, 20.0, 30.0));
        let a = dmat4_to_affine4x3(m);
        assert_eq!(a[9], 10.0);
        assert_eq!(a[10], 20.0);
        assert_eq!(a[11], 30.0);
        assert_eq!(a[0], 1.0);
        assert_eq!(a[4], 1.0);
        assert_eq!(a[8], 1.0);
    }

    #[test]
    fn cube_minus_inner_cube_stays_non_empty() {
        let outer = Manifold::cube(20.0, 20.0, 20.0, true);
        let inner = Manifold::cube(8.0, 8.0, 8.0, true);
        let cut = subtract_negatives(outer, &[inner]);
        assert!(cut.num_tri() > 0 && !cut.is_empty(), "差集不能 silently 变成空流形");
        let mesh = manifold_to_plant_mesh(&cut);
        assert!(mesh.indices.len() >= 3, "写出的 PlantMesh 必须有三角");
    }

    #[test]
    fn independent_parts_are_concatenated_without_boolean_union() {
        let left = Manifold::cube(20.0, 20.0, 20.0, true);
        let right = Manifold::cube(20.0, 20.0, 20.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(10.0, 0.0, 0.0)),
        ));
        let mesh = manifolds_to_plant_mesh(&[left, right]);
        assert_eq!(mesh.indices.len() / 3, 24);
        assert_eq!(mesh.vertices.len(), mesh.normals.len());
        let bounds = mesh.aabb.expect("concatenated mesh must have bounds");
        assert_eq!([bounds.mins.x, bounds.mins.y, bounds.mins.z], [-10.0; 3]);
        assert_eq!([bounds.maxs.x, bounds.maxs.y, bounds.maxs.z], [20.0, 10.0, 10.0]);
    }

    #[test]
    fn independent_parts_are_localised_before_content_addressing() {
        let world = DMat4::from_translation(DVec3::new(100.0, 200.0, 300.0));
        let parts = [
            Manifold::cube(20.0, 20.0, 20.0, true).transform(&dmat4_to_affine4x3(world)),
            Manifold::cube(10.0, 10.0, 10.0, true).transform(&dmat4_to_affine4x3(
                world * DMat4::from_translation(DVec3::new(20.0, 0.0, 0.0)),
            )),
        ];
        let mesh = manifolds_to_transformed_plant_mesh(&parts, world.inverse());
        assert_eq!(mesh.indices.len() / 3, 24);
        let bounds = mesh.aabb.expect("localised mesh must have bounds");
        assert_eq!([bounds.mins.x, bounds.mins.y, bounds.mins.z], [-10.0; 3]);
        assert_eq!([bounds.maxs.x, bounds.maxs.y, bounds.maxs.z], [25.0, 10.0, 10.0]);
    }

    /// 现场是 `pe:17496_105828`（GWALL，`1RS-WF03-W-C-RR001`）：NXTR 的门垛与过梁都
    /// 这个负体只让出 0.000055mm，这条即红。
    #[test]
    fn a_negative_stopping_a_hair_short_still_opens_the_exit_face() {
        // 200(x) × 100(y) × 200(z)，y ∈ [-50, 50]。
        let block = Manifold::cube(200.0, 100.0, 200.0, true);
        let neg = Manifold::cube(80.0, 109.99, 80.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(0.0, -5.005, 0.0)),
        ));
        let cut = subtract_negatives(block, &[neg]);
        assert!(!cut.is_empty(), "差集不能变成空流形");
        assert_eq!(
            cut.genus(),
            1,
            "负体出口面与母体外表面近共面时必须挖穿（亏格 1）；亏格 0 说明外表面还留着一层皮，\
             体积 {}",
            cut.volume()
        );
    }

    #[test]
    fn ingest_rejects_empty_mesh() {
        let err = plant_mesh_to_manifold(&PlantMesh::default(), DMat4::IDENTITY).unwrap_err();
        assert!(err.to_string().contains("no triangles"), "{err}");
    }

    #[test]
    fn manifold_output_has_flat_normals_and_round_trips() {
        let solid = Manifold::extrude(
            &e3d_model::csg::CrossSection::from_polygons(&[vec![
                [-100.0, 0.0],
                [-100.0, -350.0],
                [-3.59, -350.0],
                [-62.0, -175.0],
                [-3.59, 0.0],
            ]]),
            10.0,
        );
        let mesh = manifold_to_plant_mesh(&solid);
        assert_eq!(mesh.vertices.len(), mesh.indices.len());
        assert_eq!(mesh.normals.len(), mesh.vertices.len());
        for (face_index, face) in mesh.indices.chunks_exact(3).enumerate() {
            let a = mesh.vertices[face[0] as usize];
            let b = mesh.vertices[face[1] as usize];
            let c = mesh.vertices[face[2] as usize];
            let geometric = (b - a).cross(c - a).normalize();
            for &index in face {
                assert!(
                    mesh.normals[index as usize].abs_diff_eq(geometric, 1e-6),
                    "face {face_index} normal must match its winding"
                );
            }
        }
        plant_mesh_to_manifold(&mesh, DMat4::IDENTITY)
            .expect("flat-shaded triangle expansion must remain valid manifold input");
    }

    #[test]
    fn curved_surface_normals_are_smooth_across_triangle_facets() {
        let solid = Manifold::sphere(10.0, 64);
        let mesh = manifold_to_plant_mesh(&solid);
        let mut by_position = HashMap::<[u32; 3], Vec<Vec3>>::new();
        for (vertex, normal) in mesh.vertices.iter().zip(&mesh.normals) {
            by_position.entry([vertex.x.to_bits(), vertex.y.to_bits(), vertex.z.to_bits()]).or_default().push(*normal);
        }
        let mut checked = 0;
        for normals in by_position.values().filter(|normals| normals.len() >= 4) {
            let first = normals[0];
            assert!(
                normals.iter().all(|normal| normal.abs_diff_eq(first, 1e-5)),
                "同一球面位置的相邻三角片必须共享光顺法线: {normals:?}"
            );
            checked += 1;
        }
        assert!(checked > 20, "必须覆盖足够多的共享球面顶点，实际 {checked}");
    }

    #[test]
    fn cube_edges_keep_separate_normal_groups() {
        let mesh = manifold_to_plant_mesh(&Manifold::cube(20.0, 20.0, 20.0, true));
        let corner = mesh
            .vertices
            .iter()
            .enumerate()
            .filter(|(_, vertex)| vertex.x < 0.0 && vertex.y < 0.0 && vertex.z < 0.0)
            .map(|(index, _)| mesh.normals[index])
            .collect::<Vec<_>>();
        let mut groups = Vec::<Vec3>::new();
        for normal in corner {
            if groups.iter().all(|known| known.dot(normal) < 0.99) {
                groups.push(normal);
            }
        }
        assert_eq!(groups.len(), 3, "箱体角点必须保留三组互相垂直的硬边法线");
    }

    /// CSG 内核只经 e3d-model 的门面 `e3d_model::csg` 用（ADR-113）：门面按 C++ Manifold 对齐了惰性合批求值、
    #[test]
    fn the_csg_kernel_is_reached_only_through_e3d_model() {
        fn rust_sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    rust_sources(&path, out);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    out.push(path);
                }
            }
        }
        let old_kernel = concat!("manifold", "_csg::");
        let kernel = concat!("manifold", "_rust");
        let manifest_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let root = manifest_root.as_path();
        let mut sources = Vec::new();
        for dir in ["src", "crates", "tests", "benches", "examples"] {
            rust_sources(&root.join(dir), &mut sources);
        }
        let mut offenders = Vec::new();
        for path in &sources {
            let text = std::fs::read_to_string(path).unwrap();
            for (number, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or_default();
                let names_old_kernel = code
                    .match_indices(old_kernel)
                    .any(|(at, _)| !code[..at].ends_with("::"));
                if names_old_kernel || code.contains(kernel) {
                    let shown = path.strip_prefix(root).unwrap_or(path).display();
                    offenders.push(format!("{shown}:{}", number + 1));
                }
            }
        }
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        for (number, line) in manifest.lines().enumerate() {
            let key = line.split('=').next().unwrap_or_default().trim();
            if [concat!("manifold", "-csg"), concat!("manifold", "-rust")].contains(&key) {
                offenders.push(format!("Cargo.toml:{}", number + 1));
            }
        }
        assert!(offenders.is_empty(), "绕过 e3d_model::csg 直接用 CSG 内核：{offenders:?}");
    }

    fn assert_aabb_bits_eq(actual: Option<Aabb>, expected: Option<Aabb>, label: &str) {
        match (actual, expected) {
            (None, None) => {}
            (Some(a), Some(e)) => {
                assert_eq!(
                    [a.mins.x.to_bits(), a.mins.y.to_bits(), a.mins.z.to_bits()],
                    [e.mins.x.to_bits(), e.mins.y.to_bits(), e.mins.z.to_bits()],
                    "{label}: mins mismatch ({:?} vs {:?})",
                    a.mins,
                    e.mins
                );
                assert_eq!(
                    [a.maxs.x.to_bits(), a.maxs.y.to_bits(), a.maxs.z.to_bits()],
                    [e.maxs.x.to_bits(), e.maxs.y.to_bits(), e.maxs.z.to_bits()],
                    "{label}: maxs mismatch ({:?} vs {:?})",
                    a.maxs,
                    e.maxs
                );
            }
            (a, e) => panic!("{label}: option mismatch ({a:?} vs {e:?})"),
        }
    }

    #[test]
    fn manifold_world_aabb_matches_plant_mesh_aabb_bit_for_bit() {
        let rotated_scaled = Manifold::cube(17.3, 42.7, 9.1, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(-123_456.789, 54_321.125, -8_888.5))
                * DMat4::from_rotation_x(0.41)
                * DMat4::from_rotation_y(-1.13)
                * DMat4::from_rotation_z(2.27)
                * DMat4::from_scale(DVec3::new(1.5, 0.75, 2.25)),
        ));
        let boolean_cut = subtract_negatives(
            Manifold::cube(200.0, 100.0, 200.0, true),
            &[Manifold::cube(80.0, 109.99, 80.0, true).transform(&dmat4_to_affine4x3(
                DMat4::from_translation(DVec3::new(12.5, -5.005, -25.0)),
            ))],
        );
        let extruded = Manifold::extrude(
            &e3d_model::csg::CrossSection::from_polygons(&[vec![
                [-100.0, 0.0],
                [-100.0, -350.0],
                [-3.59, -350.0],
                [-62.0, -175.0],
                [-3.59, 0.0],
            ]]),
            15.25,
        );
        let cases = [
            ("empty", Manifold::empty()),
            ("cube", Manifold::cube(20.0, 30.0, 40.0, true)),
            ("sphere", Manifold::sphere(12.345, 32)),
            ("rotated_scaled", rotated_scaled),
            ("boolean_cut", boolean_cut),
            ("extruded", extruded),
        ];
        for (label, solid) in cases {
            assert_aabb_bits_eq(
                manifold_world_aabb(&solid),
                manifold_to_plant_mesh(&solid).aabb,
                label,
            );
        }
    }

    #[test]
    fn manifolds_world_aabb_matches_plant_mesh_aabb_bit_for_bit() {
        let part_a = Manifold::cube(20.0, 15.0, 10.0, true).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(-50.25, 10.5, 300.75))
                * DMat4::from_rotation_z(0.6),
        ));
        let part_b = Manifold::sphere(18.0, 24).transform(&dmat4_to_affine4x3(
            DMat4::from_translation(DVec3::new(120.0, -80.125, -45.0)),
        ));

        assert_aabb_bits_eq(
            manifolds_world_aabb(&[]),
            manifolds_to_plant_mesh(&[]).aabb,
            "empty_slice",
        );
        assert_aabb_bits_eq(
            manifolds_world_aabb(&[Manifold::empty(), Manifold::empty()]),
            manifolds_to_plant_mesh(&[Manifold::empty(), Manifold::empty()]).aabb,
            "all_empty_parts",
        );
        let mixed = [Manifold::empty(), part_a, Manifold::empty(), part_b];
        assert_aabb_bits_eq(
            manifolds_world_aabb(&mixed),
            manifolds_to_plant_mesh(&mixed).aabb,
            "mixed_parts_with_empty",
        );
    }
}
