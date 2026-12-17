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
        let dir = std::env::temp_dir().join(format!(
            "surface-placement-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let fixture = Self { db, dir, params };
        let mesh = PlantMesh {
            indices: vec![0, 1, 2],
            vertices: vec![Vec3::ZERO, Vec3::X, Vec3::Y],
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

#[tokio::test]
async fn incomplete_branch_is_not_an_exact_measurement() {
    let f = Fixture::new().await;
    let result = f.measure().await;
    assert!(
        matches!(result, Err(SurfaceClearanceError::NoModelMesh { .. })),
        "{result:?}"
    );
    f.db.query("UPDATE tubi_relate:source SET world_trans_d={translation:[0,0,184],rotation:[0,0,0,1],scale:[1,1,1]};")
        .await.unwrap().check().unwrap();
    let recovered = f.measure().await.unwrap();
    assert_eq!(recovered.result.unwrap().distance_mm, 184.0);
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
    assert!(
        matches!(result, Err(SurfaceClearanceError::NoModelMesh { .. })),
        "{result:?}"
    );
}
