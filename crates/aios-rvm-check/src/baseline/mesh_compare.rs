//! Mesh 级对拍：RVM FacetGroup（E3D 三角化）vs gen 侧生产网格，双向表面距离。
//! 为什么不逐顶点：E3D 与本仓是两套独立三角化器，顶点集不对齐、三角划分不同，
//! - gen 侧（需 `manifold`，ADR-030 决策 10 / T043）：有 `booled_id` 时加载布尔后的
//!   `{id}.mesh` 再乘 `world_trans`（与生产 `query_valid_insts` 同口径）；否则从
//!   `inst_geo.param` 就地走生产同款 `tessellate_libgm_param`，再乘
//!   `world_trans × inst.transform`；建不出形状就回退磁盘 `.mesh`。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use parry3d::math::Point;
use parry3d::shape::{TriMesh, TriMeshFlags};

/// rvm-rs 把几何坐标（含 FacetGroup 顶点、geometry.transform 平移）存成米，
const M_TO_MM: f32 = 1000.0;

/// 与 [`crate::data_interface::helper::query_valid_insts`] 同一口径：
/// `inst_relate.booled_id` 在则只渲染布尔后的那份网格（NXTR/NBOX 已切掉，
/// 实例变换已烘进 `{booled_id}.mesh`）。`NONE` / 空串视为没有。
pub fn resolve_booled_mesh_id(booled_id: Option<&str>) -> Option<&str> {
    let id = booled_id.map(str::trim).filter(|s| !s.is_empty())?;
    if id.eq_ignore_ascii_case("none") {
        return None;
    }
    Some(id)
}

/// 世界 mm 三角网格累加器：多几何 / 多实例合成一个网格。
#[derive(Default)]
pub struct MeshAccum {
    verts: Vec<Point<f32>>,
    idx: Vec<[u32; 3]>,
}

impl MeshAccum {
    /// `cols` 是 rvm-rs `Affine3A::to_cols_array()`（列主序 3×3 + 平移）。手算避开
    fn add_local_triangulation(&mut self, tri: &rvm_rs::export::Triangulation, cols: &[f32; 12]) {
        let base = self.verts.len() as u32;
        for i in (0..tri.vertices.len()).step_by(3) {
            let (vx, vy, vz) = (tri.vertices[i], tri.vertices[i + 1], tri.vertices[i + 2]);
            let wx = (cols[0] * vx + cols[3] * vy + cols[6] * vz + cols[9]) * M_TO_MM;
            let wy = (cols[1] * vx + cols[4] * vy + cols[7] * vz + cols[10]) * M_TO_MM;
            let wz = (cols[2] * vx + cols[5] * vy + cols[8] * vz + cols[11]) * M_TO_MM;
            self.verts.push(Point::new(wx, wy, wz));
        }
        for i in (0..tri.indices.len()).step_by(3) {
            self.idx.push([
                base + tri.indices[i],
                base + tri.indices[i + 1],
                base + tri.indices[i + 2],
            ]);
        }
    }

    /// 顶点已在世界坐标（gen 侧 world_trans × inst.transform 后）。
    fn add_world_points(&mut self, verts: &[Point<f32>], indices: &[u32]) {
        let base = self.verts.len() as u32;
        self.verts.extend_from_slice(verts);
        for chunk in indices.chunks_exact(3) {
            self.idx
                .push([base + chunk[0], base + chunk[1], base + chunk[2]]);
        }
    }

    /// 把一个已在世界坐标的 `TriMesh` 并进累加器（多构件合成 union）。
    fn add_trimesh(&mut self, m: &TriMesh) {
        let base = self.verts.len() as u32;
        self.verts.extend_from_slice(m.vertices());
        for t in m.indices() {
            self.idx.push([base + t[0], base + t[1], base + t[2]]);
        }
    }

    pub fn into_trimesh(self) -> Option<TriMesh> {
        if self.idx.len() < 1 || self.verts.len() < 3 {
            return None;
        }
        Some(TriMesh::with_flags(
            self.verts,
            self.idx,
            TriMeshFlags::empty(),
        ))
    }
}

/// 把多个已在世界坐标的 `TriMesh` 合并成一个（union 对拍用；不做布尔，只堆叠三角）。
pub fn merge_trimeshes(meshes: &[TriMesh]) -> Option<TriMesh> {
    let mut acc = MeshAccum::default();
    for m in meshes {
        acc.add_trimesh(m);
    }
    acc.into_trimesh()
}

// ───────────────────────── RVM 侧（rvm-rs） ─────────────────────────

/// 解析 RVM，按 group 名归并成世界 mm 三角网格。名字重复的 group 视为歧义，剔除。
/// `<NOUN> <n> of <OWNER>`），对拍侧据此配对。
pub fn rvm_world_meshes_by_name(rvm_path: &Path) -> Result<HashMap<String, TriMesh>> {
    use rvm_rs::parse_rvm;
    use rvm_rs::store::Store;
    use rvm_rs::store::node::{NodeId, NodeKind};

    let bytes = std::fs::read(rvm_path)
        .with_context(|| format!("读取 RVM 失败: {}", rvm_path.display()))?;
    let mut store = Store::new();
    parse_rvm(&bytes, &mut store)
        .with_context(|| format!("解析 RVM 失败: {}", rvm_path.display()))?;

    let mut accum: HashMap<String, MeshAccum> = HashMap::new();
    let mut seen_group: HashSet<String> = HashSet::new();
    let mut ambiguous: HashSet<String> = HashSet::new();

    fn walk(
        store: &Store,
        node_id: NodeId,
        accum: &mut HashMap<String, MeshAccum>,
        seen_group: &mut HashSet<String>,
        ambiguous: &mut HashSet<String>,
    ) {
        let Some(node) = store.get_node(node_id) else {
            return;
        };
        if let NodeKind::Group(group) = &node.kind {
            let name = store.get_string(group.name).trim().to_string();
            if !name.is_empty() {
                // 同名 group 出现两次即歧义（配对不可信），标记后剔除。
                if !seen_group.insert(name.clone()) {
                    ambiguous.insert(name.clone());
                }
                let entry = accum.entry(name).or_default();
                let mut link = group.first_geometry;
                while let Some(gid) = link {
                    if let Some(geometry) = store.get_geometry(gid) {
                        add_geometry(entry, geometry);
                        link = geometry.next;
                    } else {
                        break;
                    }
                }
            }
        }
        // 递归子节点。
        let mut child = node.first_child;
        while let Some(cid) = child {
            let Some(cnode) = store.get_node(cid) else {
                break;
            };
            walk(store, cid, accum, seen_group, ambiguous);
            child = cnode.next;
        }
    }

    for &root in store.roots() {
        walk(&store, root, &mut accum, &mut seen_group, &mut ambiguous);
    }

    let mut out = HashMap::new();
    for (name, mesh) in accum {
        if ambiguous.contains(&name) {
            continue;
        }
        if let Some(tri) = mesh.into_trimesh() {
            out.insert(name, tri);
        }
    }
    Ok(out)
}

fn add_geometry(accum: &mut MeshAccum, geometry: &rvm_rs::store::geometry::Geometry) {
    use rvm_rs::export::Tessellate;
    use rvm_rs::export::tessellator::get_scale;
    use rvm_rs::store::geometry::GeometryKind;

    // Line 是中心线（渲染成 OBJ `l`），没有表面，跳过。
    let scale = get_scale(&geometry.transform.matrix3.into());
    // RVM 顶点是米；1e-3 m = 1mm 弦容差，原语细分足够密，FacetGroup 忽略该参数。
    let tol = 1.0e-3_f32;
    let cols = geometry.transform.to_cols_array();
    let mut tri = match &geometry.kind {
        GeometryKind::FacetGroup(fg) => fg.tessellate(tol, scale),
        GeometryKind::Cylinder(g) => g.tessellate(tol, scale),
        GeometryKind::Sphere(g) => g.tessellate(tol, scale),
        GeometryKind::Box(g) => g.tessellate(tol, scale),
        GeometryKind::Pyramid(g) => g.tessellate(tol, scale),
        GeometryKind::CircularTorus(g) => g.tessellate(tol, scale),
        GeometryKind::RectangularTorus(g) => g.tessellate(tol, scale),
        GeometryKind::EllipticalDish(g) => g.tessellate(tol, scale),
        GeometryKind::SphericalDish(g) => g.tessellate(tol, scale),
        GeometryKind::Snout(g) => g.tessellate(tol, scale),
        GeometryKind::Line(_) => return,
    };
    let bl = &geometry.bbox_local;
    undo_pyramid_shift(
        &geometry.kind,
        &[bl.min.x, bl.min.y, bl.min.z, bl.max.x, bl.max.y, bl.max.z],
        &mut tri,
    );
    accum.add_local_triangulation(&tri, &cols);
}

/// rvm-rs 的 `Pyramid::tessellate` 把 XOFF/YOFF **整个**记到顶面（底面心钉在原点）；
/// E3D 是两端各摊一半——libgm.dll `GM_Pyramid::calcFacets`（0x10094b10）底面四点取
/// 自动不生效，本文件不用跟着改。同款做法见 `e3d-model` 的 `examples/rvm_facets_dump.rs`。
fn undo_pyramid_shift(
    kind: &rvm_rs::store::geometry::GeometryKind,
    record: &[f32; 6],
    tri: &mut rvm_rs::export::Triangulation,
) {
    use rvm_rs::store::geometry::GeometryKind;

    let GeometryKind::Pyramid(pyramid) = kind else {
        return;
    };
    let [ox, oy] = pyramid.offset;
    if ox == 0.0 && oy == 0.0 {
        return;
    }
    let shift = [ox / 2.0, oy / 2.0, 0.0];
    let gap = |shift: &[f32; 3]| {
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for position in tri.vertices.chunks_exact(3) {
            for axis in 0..3 {
                lo[axis] = lo[axis].min(position[axis] - shift[axis]);
                hi[axis] = hi[axis].max(position[axis] - shift[axis]);
            }
        }
        (0..3).fold(0.0_f32, |worst, axis| {
            worst
                .max((lo[axis] - record[axis]).abs())
                .max((hi[axis] - record[axis + 3]).abs())
        })
    };
    if gap(&shift) >= gap(&[0.0; 3]) {
        return;
    }
    for position in tri.vertices.chunks_exact_mut(3) {
        position[0] -= shift[0];
        position[1] -= shift[1];
    }
}

// ─────────────────── gen 侧（版本库 + 生产三角化） ───────────────────

/// 两三角网格的双向表面距离，对每堵墙给出一行判定。
#[derive(Debug, Clone)]
pub struct MeshPairResult {
    pub label: String,
    pub gen_refno: String,
    pub distance: Option<crate::surface_distance::SurfaceDistance>,
    pub rvm_tris: usize,
    pub gen_tris: usize,
    pub note: Option<String>,
}

#[cfg(feature = "manifold")]
mod gen_side {
    use super::*;
    use aios_core::parsed_data::geo_params_data::PdmsGeoParam;
    use aios_core::shape::pdms_shape::PlantMesh;
    use glam::{Mat4, Quat, Vec3};
    use std::path::PathBuf;
    use surrealdb::Surreal;
    use surrealdb::engine::any::Any;

    /// Resolve the same mesh root used by the deployed Plant UI/backend.
    /// back to `assets/meshes` preserves the local developer workflow, but an
    /// a stale copy from a different deployment.
    fn mesh_root() -> PathBuf {
        std::env::var_os("PLANT_MESH_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("assets/meshes"))
    }

    fn vec3_at(v: &serde_json::Value) -> Vec3 {
        Vec3::new(f_at(v, 0), f_at(v, 1), f_at(v, 2))
    }

    fn f_at(v: &serde_json::Value, idx: usize) -> f32 {
        v.get(idx).and_then(|x| x.as_f64()).unwrap_or(0.0) as f32
    }

    fn mat_from_trans(t: &serde_json::Value) -> Mat4 {
        let tr = t.get("translation").cloned().unwrap_or_default();
        let ro = t.get("rotation").cloned().unwrap_or_default();
        let sc = t.get("scale").cloned().unwrap_or_default();
        let translation = vec3_at(&tr);
        let rotation = Quat::from_xyzw(f_at(&ro, 0), f_at(&ro, 1), f_at(&ro, 2), f_at(&ro, 3));
        let scale = if sc.is_array() {
            vec3_at(&sc)
        } else {
            Vec3::ONE
        };
        Mat4::from_scale_rotation_translation(scale, rotation, translation)
    }

    /// 就地重建一个元素的 gen 世界三角网格。
    /// 有 `booled_id` 时与生产 `query_valid_insts` 一样，只加载布尔后的
    /// `{booled_id}.mesh` 再乘 `world_trans`（切洞结果已烘进网格）。没有则
    /// geo_hash → param → 生产同款 `tessellate_libgm_param` → 网格，再乘
    pub async fn gen_world_mesh(db: &Surreal<Any>, pe_key: &str) -> Result<Option<TriMesh>> {
        // e3d-model 的 Element relation ID 就是 refno；按 ID 精确读与 Plant UI 的
        // flat projection 同口径。旧数据未遵守此身份时再兼容出边，不做 `WHERE in`
        // 整表扫。
        let relation_key = pe_key.replacen("pe:", "inst_relate:", 1);
        let columns = "world_trans.d AS wt, insts_flat, booled_id, model_sesno";
        let mut resp = db
            .query(format!("SELECT {columns} FROM {relation_key};"))
            .await
            .context("按 GeometryId 查询 inst_relate 失败")?;
        let mut rows: Vec<serde_json::Value> = resp.take(0).context("解析 inst_relate 结果失败")?;
        if rows.is_empty() {
            let mut resp = db
                .query(format!("SELECT {columns} FROM {pe_key}->inst_relate;"))
                .await
                .context("按旧出边查询 inst_relate 失败")?;
            rows = resp.take(0).context("解析旧 inst_relate 结果失败")?;
        }
        let Some(row) = rows.into_iter().next() else {
            return Ok(None);
        };
        // 模型面写下的行才带 `model_sesno`；属性面独有的行没有它。
        anyhow::ensure!(
            row.get("model_sesno").is_some_and(|value| !value.is_null()),
            "{pe_key} is not a model-face row, RVM acceptance only admits e3d-model output"
        );
        let wt = mat_from_trans(row.get("wt").unwrap_or(&serde_json::Value::Null));
        let booled_id = row.get("booled_id").and_then(|v| v.as_str());
        if let Some(booled_id) = super::resolve_booled_mesh_id(booled_id) {
            let mesh_path = mesh_root().join(format!("{booled_id}.mesh"));
            let unit = PlantMesh::des_mesh_file(&mesh_path).with_context(|| {
                format!(
                    "{pe_key} 有 booled_id={booled_id} 但缺少 {}（布尔网格未落盘，不能回退到未开洞正挤出）",
                    mesh_path.display()
                )
            })?;
            let mut accum = MeshAccum::default();
            let mut verts = Vec::with_capacity(unit.vertices.len());
            for v in &unit.vertices {
                let w = wt.transform_point3(*v);
                verts.push(Point::new(w.x, w.y, w.z));
            }
            accum.add_world_points(&verts, &unit.indices);
            return Ok(accum.into_trimesh());
        }
        let insts = row
            .get("insts_flat")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        // 每个 geo_hash 的 unit param 只取一次。
        let mut unit_cache: HashMap<String, Option<PlantMesh>> = HashMap::new();
        let mut accum = MeshAccum::default();

        for inst in &insts {
            let Some(hash) = inst.get("geo_hash").and_then(|v| v.as_str()) else {
                continue;
            };
            if !unit_cache.contains_key(hash) {
                let unit = build_unit_mesh(db, hash).await?;
                unit_cache.insert(hash.to_string(), unit);
            }
            let Some(unit) = unit_cache.get(hash).and_then(|m| m.as_ref()) else {
                continue;
            };
            let inst_mat =
                mat_from_trans(inst.get("transform").unwrap_or(&serde_json::Value::Null));
            let world = wt * inst_mat;
            let mut verts = Vec::with_capacity(unit.vertices.len());
            for v in &unit.vertices {
                let w = world.transform_point3(*v);
                verts.push(Point::new(w.x, w.y, w.z));
            }
            accum.add_world_points(&verts, &unit.indices);
        }
        Ok(accum.into_trimesh())
    }

    async fn build_unit_mesh(db: &Surreal<Any>, geo_hash: &str) -> Result<Option<PlantMesh>> {
        let sql =
            format!("SELECT param FROM inst_geo WHERE record::id(id) = '{geo_hash}' LIMIT 1;");
        let mut resp = db.query(sql).await.context("查询 inst_geo.param 失败")?;
        let rows: Vec<serde_json::Value> = resp.take(0).context("解析 inst_geo.param 失败")?;
        let param_json = rows
            .into_iter()
            .next()
            .and_then(|r| r.get("param").cloned())
            .filter(|v| v.is_object());
        if let Some(param_json) = param_json {
            let param: PdmsGeoParam = serde_json::from_value(param_json)
                .with_context(|| format!("反序列化 PdmsGeoParam 失败 (geo_hash={geo_hash})"))?;
            // 与生产 `gen_inst_meshes` 同一条路：形状由 `tessellate_libgm_param` 裁决。
            // 写成别的路径，这道 RVM 门量的就是一条生产上不走的路——后端换了它还是
            match crate::host::host().tessellate_libgm_param(&param) {
                Ok(Some(mesh)) => return Ok(Some(mesh)),
                Ok(None) => {}
                Err(error) => {
                    eprintln!("geo_hash={geo_hash} libgm 三角化失败，回退磁盘 .mesh: {error}");
                }
            }
        }
        // param 为空或建不出形状 → 磁盘 .mesh（布尔/复合结果，如 BEND；CWD=仓库根，
        // meshes_path 默认 assets/meshes）。
        let mesh_path = mesh_root().join(format!("{geo_hash}.mesh"));
        match PlantMesh::des_mesh_file(&mesh_path) {
            Ok(mesh) => Ok(Some(mesh)),
            Err(_) => Ok(None),
        }
    }
}

#[cfg(feature = "manifold")]
pub use gen_side::gen_world_mesh;

#[cfg(all(test, feature = "manifold"))]
mod mesh_wall_live {
    use super::*;
    use surrealdb::engine::any::connect;
    use surrealdb::opt::auth::Root;

    async fn live_8009() -> surrealdb::Surreal<surrealdb::engine::any::Any> {
        let db = connect("ws://127.0.0.1:8009").await.expect("connect 8009");
        db.signin(Root { username: "root", password: "root", })
        .await
        .expect("signin");
        db.use_ns("1516")
            .use_db("AvevaMarineSample")
            .await
            .expect("use ns/db");
        db
    }

    fn rvm_by_prefix<'a>(
        meshes: &'a HashMap<String, TriMesh>,
        prefix: &str,
    ) -> Option<&'a TriMesh> {
        let needle = format!("{prefix} ");
        meshes
            .iter()
            .find(|(name, _)| name.as_str() == prefix || name.starts_with(&needle))
            .map(|(_, m)| m)
    }

    async fn ensure_booled_mesh_files(
        db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
        pe_keys: &[&str],
    ) {
        let mut missing_pe = Vec::new();
        for pe_key in pe_keys {
            let sql = format!("SELECT booled_id FROM {pe_key}->inst_relate;");
            let mut resp = db.query(sql).await.expect("booled_id");
            let rows: Vec<serde_json::Value> = resp.take(0).expect("booled rows");
            let raw = rows
                .first()
                .and_then(|r| r.get("booled_id"))
                .and_then(|v| v.as_str());
            match crate::baseline::mesh_compare::resolve_booled_mesh_id(raw) {
                Some(id) => {
                    let path = std::path::Path::new("assets/meshes").join(format!("{id}.mesh"));
                    let usable = path
                        .metadata()
                        .ok()
                        .is_some_and(|m| m.is_file() && m.len() > 256);
                    if usable {
                    } else {
                        println!(
                            "{pe_key} missing or empty assets/meshes/{id}.mesh — regen boolean"
                        );
                        missing_pe.push(*pe_key);
                    }
                }
                None => {}
            }
        }
        if missing_pe.is_empty() {
            return;
        }
        panic!(
            "RVM verification requires pre-generated e3d-model meshes; missing: {}",
            missing_pe.join(", ")
        );
    }

}

#[cfg(test)]
mod mesh_source_tests {
    use super::resolve_booled_mesh_id;

    #[test]
    fn booled_id_matches_query_valid_insts() {
        assert_eq!(resolve_booled_mesh_id(Some("17496_105828_716")), Some("17496_105828_716"));
        assert_eq!(resolve_booled_mesh_id(Some("  17496_105828_716  ")), Some("17496_105828_716"));
        assert_eq!(resolve_booled_mesh_id(None), None);
        assert_eq!(resolve_booled_mesh_id(Some("")), None);
        assert_eq!(resolve_booled_mesh_id(Some("NONE")), None);
        assert_eq!(resolve_booled_mesh_id(Some("none")), None);
    }

    /// `gen_occ_shape` / `gen_occ_mesh`（哪怕挂在 `#[cfg(feature = "occ")]` 下）
    #[test]
    fn gen_side_has_no_second_shape_engine() {
        let source = include_str!("mesh_compare.rs");
        let body = source
            .split_once("mod gen_side {")
            .expect("gen_side exists")
            .1
            .split_once("\n#[cfg(all(test, feature = \"manifold\"))]")
            .expect("gen_side boundary").0;
        assert!(
            !body.contains("gen_occ_shape") && !body.contains("gen_occ_mesh"),
            "对拍 gen 侧不得回退 OCC：{body}"
        );
        assert!(
            !body.contains("feature = \"occ\""),
            "对拍 gen 侧不得按 occ 分叉：{body}"
        );
        assert!(
            body.contains("tessellate_libgm_param"),
            "gen 侧形状必须由生产同款 tessellate_libgm_param 裁决：{body}"
        );
    }
}
