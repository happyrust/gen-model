use super::*;

struct Fixture {
    db: Surreal<Any>,
    dir: PathBuf,
    params: SurfaceClearanceParams,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.join("placement_triangle.mesh"));
        let _ = std::fs::remove_dir(&self.dir);
    }
}

impl Fixture {
    async fn new() -> Self {
        let params = SurfaceClearanceParams {
            source: "24381/146830".parse().unwrap(),
            target: "24381/146810".parse().unwrap(),
            target_kind: TargetKind::Any,
            perpendicular: false,
            max_distance_mm: 5000.0,
            vertical: false,
            debug: false,
        };
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("surface_placement").await.unwrap();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "surface-placement-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let fixture = Self { db, dir, params };
        let mesh = PlantMesh {
            indices: vec![0, 1, 2],
            vertices: vec![Vec3::ZERO, 100.0 * Vec3::X, 100.0 * Vec3::Y],
            normals: vec![Vec3::Z; 3],
            ..PlantMesh::default()
        };
        mesh.ser_to_file(&fixture.dir.join("placement_triangle.mesh"))
            .unwrap();
        fixture
            .db
            .query(format!(
                r#"
            CREATE tubi_relate:source SET in=pe:⟨24381_146830⟩, anc=[{}],
                out=inst_geo:placement_triangle, model_sesno=74;
            CREATE tubi_relate:target SET in=pe:⟨24381_146810⟩, anc=[{}],
                out=inst_geo:placement_triangle, model_sesno=74,
                world_trans_d={{translation:[0,0,0],rotation:[0,0,0,1],scale:[1,1,1]}};
            CREATE inst_relate:fitting SET in=pe:⟨24381_146831⟩, anc=[{}],
                generic='BEND', booled_id='placement_triangle', model_sesno=74,
                world_trans_d={{translation:[0,0,500],rotation:[0,0,0,1],scale:[1,1,1]}};
        "#,
                fixture.params.source.0, fixture.params.target.0, fixture.params.source.0
            ))
            .await
            .unwrap()
            .check()
            .unwrap();
        fixture
    }

    async fn update(&self, statement: &str) {
        self.db.query(statement).await.unwrap().check().unwrap();
    }

    async fn position_tube(&self, z: i32) {
        self.update(&format!(
            "UPDATE tubi_relate:source SET world_trans_d={{translation:[0,0,{z}],rotation:[0,0,0,1],scale:[1,1,1]}};"
        )).await;
    }

    async fn measure(&self) -> Result<SurfaceClearanceResponse, SurfaceClearanceError> {
        run(
            &self.db,
            self.dir.clone(),
            &self.params,
            ("BRAN".into(), "BRAN".into()),
        )
        .await
    }
}

fn assert_unavailable<T: std::fmt::Debug>(
    result: Result<T, SurfaceClearanceError>,
    field: &str,
    key: &str,
) {
    let Err(SurfaceClearanceError::NoModelMesh { refno, detail }) = result else {
        panic!("expected incomplete geometry, got {result:?}");
    };
    assert_eq!(refno, "24381/146830");
    assert!(detail.contains(field) && detail.contains(key), "{detail}");
}

#[tokio::test]
async fn incomplete_branch_is_not_an_exact_measurement() {
    let f = Fixture::new().await;
    assert_unavailable(f.measure().await, "world_trans_d", "tubi_relate:source");
    f.position_tube(184).await;
    let recovered = f.measure().await.unwrap();
    assert_eq!(recovered.source.leaf_count, 2);
    let result = recovered.result.unwrap();
    assert!(!result.intersects);
    assert_eq!(result.source_leaf_refno, "24381/146830");
    assert_eq!(result.distance_mm, 184.0);
}

#[tokio::test]
async fn point_query_does_not_measure_a_partly_loaded_branch() {
    let f = Fixture::new().await;
    let point = PointToSurfaceParams {
        target: f.params.source,
        point: [0.0, 0.0, 1.0],
        max_distance_mm: 5000.0,
        debug: false,
    };
    let result = run_point_to_surface(&f.db, f.dir.clone(), &point, "BRAN".into()).await;
    assert_unavailable(result, "world_trans_d", "tubi_relate:source");
    f.position_tube(184).await;
    let recovered = run_point_to_surface(&f.db, f.dir.clone(), &point, "BRAN".into())
        .await
        .unwrap();
    assert_eq!(recovered.result.unwrap().distance_mm, 183.0);
}

#[tokio::test]
async fn cached_placement_cannot_mask_a_broken_target_in_the_same_session() {
    let mut f = Fixture::new().await;
    std::mem::swap(&mut f.params.source, &mut f.params.target);
    f.position_tube(0).await;
    let hit = f.measure().await.unwrap().result.unwrap();
    assert!(hit.intersects);
    assert_eq!(hit.distance_mm, 0.0);

    f.update("UPDATE tubi_relate:source UNSET world_trans_d;")
        .await;
    f.params.vertical = true;
    assert_unavailable(f.measure().await, "world_trans_d", "tubi_relate:source");
    f.params.vertical = false;
    f.position_tube(250).await;
    let moved = f.measure().await.unwrap();
    assert_eq!(moved.model.target_sesno, Some(74));
    assert_eq!(moved.result.unwrap().distance_mm, 250.0);
}

#[tokio::test]
async fn invalid_tube_placement_rejects_the_branch_instead_of_using_the_fitting() {
    let f = Fixture::new().await;
    for value in [
        "{translation:[0,0,1],rotation:[0,0,0,1]}",
        "{translation:[0,0,1],rotation:[0,0,0,0],scale:[1,1,1]}",
        "{translation:[0,0,1],rotation:[0,0,0,1],scale:[1,1,0]}",
        "{translation:[0,0],rotation:[0,0,0,1],scale:[1,1,1]}",
        "{translation:[0,0,1,2],rotation:[0,0,0,1],scale:[1,1,1]}",
        "{translation:[0,0,'1'],rotation:[0,0,0,1],scale:[1,1,1]}",
        "{translation:[0,0,1e100f],rotation:[0,0,0,1],scale:[1,1,1]}",
    ] {
        f.update(&format!(
            "UPDATE tubi_relate:source SET world_trans_d={value};"
        ))
        .await;
        assert_unavailable(f.measure().await, "world_trans_d", "tubi_relate:source");
    }
}

#[tokio::test]
async fn flat_instances_distinguish_omitted_and_invalid_local_transforms() {
    let f = Fixture::new().await;
    f.position_tube(800).await;
    f.update("UPDATE inst_relate:fitting SET booled_id=NONE, insts_flat=[{geo_hash:'placement_triangle'}];").await;
    assert_eq!(
        f.measure().await.unwrap().result.unwrap().distance_mm,
        500.0
    );
    f.update("UPDATE inst_relate:fitting SET insts_flat=[{geo_hash:'placement_triangle',transform:'invalid'}];").await;
    assert_unavailable(f.measure().await, "insts_flat.transform", "fitting");
    f.update("UPDATE inst_relate:fitting SET insts_flat=[{geo_hash:'placement_triangle',transform:{translation:[0,0,10],rotation:[0,0,0,1]}}];").await;
    assert_eq!(
        f.measure().await.unwrap().result.unwrap().distance_mm,
        510.0
    );
    f.update("UPDATE inst_relate:fitting UNSET world_trans_d;")
        .await;
    assert_unavailable(f.measure().await, "world_trans_d", "fitting");
}

#[tokio::test]
async fn tube_without_a_session_cannot_disappear_from_a_measured_branch() {
    let f = Fixture::new().await;
    f.update("UPDATE tubi_relate:source UNSET model_sesno;")
        .await;
    assert_unavailable(f.measure().await, "world_trans_d", "tubi_relate:source");
}

#[tokio::test]
async fn owner_lookup_recovers_tubes_missing_ancestry_without_duplicating_them() {
    let f = Fixture::new().await;
    f.position_tube(184).await;
    f.update("UPDATE tubi_relate:source UNSET anc;").await;
    let result = f.measure().await.unwrap();
    assert_eq!(result.source.leaf_count, 2);
    assert_eq!(result.target.leaf_count, 1);
    assert_eq!(result.result.unwrap().distance_mm, 184.0);
    f.update("UPDATE tubi_relate:source UNSET world_trans_d;")
        .await;
    assert_unavailable(f.measure().await, "world_trans_d", "tubi_relate:source");
}
