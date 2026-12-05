use super::*;

pub(super) use crate::fast_model::model_memory_store::packed_refno;

pub(super) use std::collections::HashMap;


fn signature_index_fixture() -> (SourceIndex, RefNo) {
    // WORL(1,1) → A(1,10) → B(1,11),C(1,12)；另有根外孤儿 (9,9) 挂在库内。
    let root = RefNo::new(1, 10);
    let worl = RefNo::new(1, 1);
    let owners = BTreeMap::from([
        ((1, 1), worl),
        ((1, 10), worl),
        ((1, 11), RefNo::new(1, 10)),
        ((1, 12), RefNo::new(1, 10)),
        ((9, 9), worl),
    ]);
    let locations = BTreeMap::from([
        ((1, 1), (100, 4)),
        ((1, 10), (200, 8)),
        ((1, 11), (300, 2)),
        ((1, 12), (400, 6)),
        ((9, 9), (500, 1)),
    ]);
    let index = SourceIndex {
        dbnum: 7997,
        db_type: "DESI".to_string(),
        roots: vec![worl],
        owners: Arc::new(owners),
        locations: Arc::new(locations),
        noun_hashes: Arc::new(HashMap::new()),
    };
    (index, root)
}


fn baked_element(refno: RefNo, mesh_id: &str) -> BakedElement {
    BakedElement {
        geometry_id: GeometryId::Element {
            refno: refno.to_string(),
        },
        refno,
        noun: "EQUI".into(),
        is_invalid_tubi: false,
        world: DMat4::IDENTITY,
        primitive_instance: None,
        mesh_id: mesh_id.into(),
        mesh_write: MeshWrite::Reused,
        mesh_triangles: 0,
        world_bounds: [[0.0; 3], [1.0; 3]],
        local_bounds: None,
        room_edges: Vec::new(),
    }
}


fn baked_tube(branch: RefNo, route_ordinal: u32, mesh_id: &str) -> BakedElement {
    BakedElement {
        geometry_id: GeometryId::ImpliedTube {
            container_refno: branch.to_string(),
            route_ordinal,
            from_refno: "24383/10".into(),
            to_refno: "24383/20".into(),
        },
        refno: branch,
        noun: "TUBI".into(),
        is_invalid_tubi: false,
        world: DMat4::IDENTITY,
        primitive_instance: None,
        mesh_id: mesh_id.into(),
        mesh_write: MeshWrite::Reused,
        mesh_triangles: 0,
        world_bounds: [[0.0; 3], [1.0; 3]],
        local_bounds: None,
        room_edges: Vec::new(),
    }
}


fn historical_fixture_element(refno: RefNo, translation: glam::DVec3) -> GeneratedElement {
    let world = DMat4::from_translation(translation);
    let parts = vec![
        e3d_model::csg::Manifold::cube(20.0, 20.0, 20.0, true)
            .transform(&dmat4_to_affine4x3(world)),
    ];
    GeneratedElement {
        geometry_id: GeometryId::Element {
            refno: refno.to_string(),
        },
        refno,
        noun: "VALV".into(),
        is_invalid_tubi: false,
        name: None,
        solid: e3d_model::csg::Manifold::compose(&parts),
        parts: Some(parts),
        part_catalogue_nouns: Vec::new(),
        degenerate_parts: Vec::new(),
        part_record_repeats: Vec::new(),
        world,
        primitive_instance: None,
        analytic_primitive: None,
        negatives_applied: 0,
        own_ngms_cuts: 0,
        negatives_skipped: vec![],
        joint_cuts_explained: vec![],
        notes: vec![],
        backend: e3d_model::ModelingBackend::default(),
    }
}


fn historical_fixture() -> (Vec<GeneratedElement>, BTreeMap<(u32, u32), RefNo>) {
    let root = RefNo::new(24383, 100);
    let first = RefNo::new(24383, 201);
    let second = RefNo::new(24383, 202);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((first.word0, first.word1), root),
        ((second.word0, second.word1), root),
    ]);
    let elements = vec![
        historical_fixture_element(first, glam::DVec3::new(0.0, 0.0, 0.0)),
        historical_fixture_element(second, glam::DVec3::new(100.0, 0.0, 0.0)),
    ];
    (elements, owners)
}


/// 本文件的正文，行尾归一。护栏测试按文本形状判定，`core.autocrlf` 决定的检出行尾
/// 不该让它们时红时绿。
fn service_source() -> String {
    concat!(
        include_str!("../../e3d_model_service/window_plan.rs"),
        "\n",
        include_str!("../../e3d_model_service/input_cache.rs"),
        "\n",
        include_str!("../../e3d_model_service/delta_publish.rs"),
        "\n",
        include_str!("../../e3d_model_service.rs")
    )
    .replace("\r\n", "\n")
}


fn production_half(source: &str) -> &str {
    source.split_once("mod tests {").map(|(h, _)| h).unwrap_or(source)
}


fn unit_publish_mesh_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "unit-publish-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}


/// 一根**完整**的投影：三件（根号 +5 / +6 / +7，几根并存时记录 id 才不撞）、回执停在 `receipt_sesno`、
/// 章是真算的、mesh 文件都在盘上。
fn seed_complete_root(
    store: &ModelMemoryStore,
    mesh_dir: &Path,
    root: RefNo,
    receipt_sesno: u32,
) -> BTreeMap<(u32, u32), RefNo> {
    let member = |offset: u32| RefNo::new(root.word0, root.word1 + offset);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((member(5).word0, member(5).word1), root),
        ((member(6).word0, member(6).word1), root),
        ((member(7).word0, member(7).word1), root),
    ]);
    let (mut commit, _) = project_geometry_delta(
        7997,
        receipt_sesno,
        vec![
            baked_element(member(5), "mesh_five"),
            baked_element(member(6), "mesh_six"),
            baked_element(member(7), "mesh_seven"),
        ],
        Vec::new(),
        None,
        &owners,
    )
    .expect("seed projection");
    for mesh in ["mesh_five", "mesh_six", "mesh_seven", "mesh_six_rebuilt"] {
        std::fs::write(mesh_dir.join(format!("{mesh}.mesh")), b"fixture").unwrap();
    }
    let (manifest, geometry_count) = manifest_hash(&commit.upserts).unwrap();
    commit.receipt = Some((
        root,
        RootReceipt {
            source_sesno: receipt_sesno,
            model_target: None,
            manifest_hash: manifest,
            geometry_count,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        },
    ));
    store.commit(ProjectionScope::Current, vec![commit]);
    owners
}


/// `x` 这个量级上 f32 相邻两个数的间距（`world_bounds` 存 f32，盒差小于这一格就是舍入、不是几何）。
fn f32_ulp(x: f32) -> f32 {
    let x = x.abs();
    if !x.is_finite() {
        return f32::INFINITY;
    }
    if x == 0.0 {
        return f32::MIN_POSITIVE;
    }
    f32::from_bits(x.to_bits() + 1) - x
}


fn fixture_target(design_session: u32) -> ModelTarget {
    ModelTarget {
        project: "fixture".into(),
        design: ModelFileTarget {
            dbnum: 8000,
            db_type: "DESI".into(),
            file: "design.db".into(),
            session: design_session,
            digest: format!("design@{design_session}"),
        },
        catalogue: vec![ModelFileTarget {
            dbnum: 7000,
            db_type: "CATA".into(),
            file: "cata.db".into(),
            session: 7,
            digest: "cata@7".into(),
        }],
        template_attlib_digest: "attlib".into(),
        generator_fingerprint: "generator".into(),
        tessellation_profile: "tessellation".into(),
    }
}


fn receipt_at(source_sesno: u32, model_target: Option<ModelTarget>) -> RootReceipt {
    RootReceipt {
        source_sesno,
        model_target,
        manifest_hash: "manifest".into(),
        geometry_count: 3,
        published_line_count: 0,
        published_via: "regen".into(),
        room: None,
    }
}


/// 盒 [0,1]×[0,2]×[0,3] 的八个角点，写成 `dir/<mesh_id>.mesh`。
fn box_mesh_file(dir: &Path, mesh_id: &str) {
    let corners = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 2.0, 0.0],
        [1.0, 2.0, 0.0],
        [0.0, 0.0, 3.0],
        [1.0, 0.0, 3.0],
        [0.0, 2.0, 3.0],
        [1.0, 2.0, 3.0],
    ];
    let mesh = PlantMesh {
        indices: vec![0, 1, 2],
        vertices: corners
            .iter()
            .map(|[x, y, z]| glam::Vec3::new(*x, *y, *z))
            .collect(),
        normals: vec![glam::Vec3::Z; corners.len()],
        wire_vertices: Vec::new(),
        aabb: None,
    };
    ensure_mesh_file(&dir.join(format!("{mesh_id}.mesh")), &mesh).expect("fixture mesh");
}


fn projected(
    record_id: &str,
    mesh_id: &str,
    shape: ProjectedShape,
    tube: Option<ProjectedTube>,
) -> ProjectedGeometry {
    let source = RefNo::new(24384, 11);
    ProjectedGeometry {
        record_id: record_id.into(),
        geometry_id: GeometryId::Element {
            refno: source.to_string(),
        },
        source_refno: source,
        dbnum: 7997,
        source_sesno: 41,
        noun: "BOX".into(),
        mesh_id: mesh_id.into(),
        world_transform: DMat4::IDENTITY,
        world_bounds: [[0.0; 3], [1.0, 2.0, 3.0]],
        ancestors: vec![packed_refno(source)],
        shape,
        tube,
    }
}


fn assert_bounds_close(actual: [[f32; 3]; 2], expected: [[f32; 3]; 2]) {
    for (a, e) in actual.iter().flatten().zip(expected.iter().flatten()) {
        assert!((a - e).abs() < 1e-4, "bounds {actual:?} != {expected:?}");
    }
}


fn memory_producer_body(source: &str) -> &str {
    source
        .split_once("async fn produce_slices(")
        .expect("memory producer")
        .1
        .split_once("pub async fn persist_memory_batch(")
        .expect("memory producer end")
        .0
}


fn memory_consumer_body(source: &str) -> &str {
    source
        .split_once("pub async fn persist_memory_batch(")
        .expect("memory consumer")
        .1
        .split_once("pub async fn generate_and_persist_roots(")
        .expect("memory consumer end")
        .0
}


fn snapshot_with_elements(count: usize) -> BakedSnapshot {
    BakedSnapshot {
        elements: (0..count)
            .map(|index| baked_element(RefNo::new(9, index as u32), &format!("mesh_{index}")))
            .collect(),
        report: Report::default(),
        visited: Vec::new(),
        room: None,
        point_sets: Vec::new(),
        lines: Vec::new(),
        lod1: Default::default(),
    }
}


fn by_elements(budget: usize, roots: usize) -> RunAhead {
    RunAhead::Elements { budget, roots }
}


fn queue_of(roots: u32, run_ahead: RunAhead) -> RootQueue {
    RootQueue::new(
        (0..roots).map(|index| RefNo::new(7, index)).collect(),
        run_ahead,
    )
}


fn generate_refs_body(source: &str) -> &str {
    source
        .split_once("async fn generate_refs(")
        .expect("generate_refs")
        .1
        .split_once("fn pin(&self")
        .expect("generate_refs end")
        .0
}

mod part1;
mod part2;
