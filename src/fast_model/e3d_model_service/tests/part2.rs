use super::*;
use super::super::*;

#[test]
fn the_unit_publish_gate_precedes_production_and_the_executor_reads_no_records() {
    let source = service_source();
    let body = source
        .split_once("pub(crate) fn republish_roots_by_unit_delta_on(")
        .expect("unit executor").1.split_once("fn cached_root_commit(").expect("unit executor end").0;
    let complete = body.find("store.root_projection_complete(").expect("completeness precondition");
    let gate = body.find("republish_gate(").expect("gate");
    let production = body.find("produce(unit, root, &old_receipt)").expect("production");
    let tube_gate = body.find("tube_segment_completeness(&delta)").expect("tube segment completeness gate");
    let empty_guard = body.find("receipt_only && !unit.no_model_only").expect("D10 empty-delta guard");
    let publication = body.find("publish(commits)?").expect("publication");
    assert!(
        complete < gate
            && gate < production
            && production < tube_gate
            && tube_gate < empty_guard
            && empty_guard < publication,
        "顺序必须是 完整性前置 → 闸 → 产出 → 管段完整性门 → 空清单守卫（D10）→ 提交"
    );
    for forbidden in [
        "records_of_root(",
        "geometry_ids_of_root(",
        "root_snapshot(",
        "manifest_hash(",
    ] {
        assert!(!body.contains(forbidden), "执行体不读记录、不自己算章：{forbidden}");
    }
    assert!(
        body.contains("RepublishGate::SkipAlreadyAtTarget")
            && body.contains("RepublishGate::FallbackBaselineMismatch"),
        "闸的两种否决都要接住，与刚体路同一个枚举"
    );
    assert!(body.contains("scope: CommitScope::Partial"), "局部提交必须显式声明 Partial（D2）");
    assert!(body.contains("published_via: \"unit\".into()"));
    let service_method = source
        .split_once("pub(crate) async fn republish_roots_by_unit_delta(")
        .expect("service entry")
        .1
        .split_once("\n    }\n")
        .expect("service entry end").0;
    assert!(
        service_method.contains("db_generation_lock(dbnum).lock_owned().await")
            && service_method.contains("ensure_not_older_than_persisted(dbnum, target_sesno)"),
        "与刚体路同一把锁、同一道会话闸（D4：不新增锁）"
    );
}

#[test]
fn an_unchanged_manifest_commits_only_the_receipt() {
    let root = RefNo::new(1, 2);
    let empty_manifest = serde_json::to_vec(&BTreeMap::<String, Value>::new()).unwrap();
    let publication = RootPublication {
        root,
        model_target: None,
        published: Some(RootReceipt {
            source_sesno: 42,
            model_target: None,
            manifest_hash: hex::encode(Sha256::digest(empty_manifest)),
            geometry_count: 0,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        }),
        projection_complete: true,
    };
    let (commit, report) = project_geometry_delta(
        8000,
        42,
        Vec::new(),
        vec![GeometryId::Element { refno: "8000/9".into(), }],
        Some(&publication),
        &BTreeMap::new(),
    )
    .expect("prepare unchanged root");
    assert_eq!((report.upserted, report.removed), (0, 0));
    assert!(commit.removals.is_empty(), "{commit:?}");
    assert!(commit.upserts.is_empty(), "{commit:?}");
    let (receipt_root, receipt) = commit.receipt.expect("receipt still lands");
    assert_eq!(receipt_root, root);
    assert_eq!(receipt.geometry_count, 0);
}

#[test]
fn an_unchanged_manifest_still_repairs_an_incomplete_projection() {
    let root = RefNo::new(24383, 73948);
    let empty_manifest = serde_json::to_vec(&BTreeMap::<String, Value>::new()).unwrap();
    let publication = RootPublication {
        root,
        model_target: None,
        published: Some(RootReceipt {
            source_sesno: 42,
            model_target: None,
            manifest_hash: hex::encode(Sha256::digest(empty_manifest)),
            geometry_count: 0,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        }),
        projection_complete: false,
    };
    let (commit, report) = project_geometry_delta(
        8000,
        42,
        Vec::new(),
        vec![GeometryId::Element { refno: "8000/9".into(), }],
        Some(&publication),
        &BTreeMap::new(),
    )
    .expect("prepare repair projection");
    assert_eq!(report.removed, 1);
    assert_eq!(commit.removals, vec!["8000_9".to_string()]);
}

#[test]
fn an_identical_immutable_target_reprojects_before_any_geometry_build() {
    let target = ModelTarget {
        project: "fixture".into(),
        design: ModelFileTarget {
            dbnum: 8000,
            db_type: "DESI".into(),
            file: "design.db".into(),
            session: 42,
            digest: "design".into(),
        },
        catalogue: Vec::new(),
        template_attlib_digest: "attlib".into(),
        generator_fingerprint: "generator".into(),
        tessellation_profile: "tessellation".into(),
    };
    let publication = RootPublication {
        root: RefNo::new(1, 2),
        model_target: Some(target.clone()),
        published: Some(RootReceipt {
            source_sesno: 42,
            model_target: Some(target),
            manifest_hash: "manifest".into(),
            geometry_count: 3,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        }),
        projection_complete: true,
    };
    assert!(cached_root_target_matches(&publication, 42));
    assert!(!cached_root_target_matches(&publication, 43), "源会话变了就不算命中");
    let commit = cached_root_commit(&publication, 42).expect("cached commit");
    assert!(commit.upserts.is_empty());
    assert!(commit.removals.is_empty());
    assert!(commit.tube_branch_resets.is_empty());
    let (_, receipt) = commit.receipt.expect("receipt");
    assert_eq!(receipt.manifest_hash, "manifest");
    assert_eq!(receipt.geometry_count, 3);
}

#[test]
fn a_missing_or_different_target_never_hits_the_cache() {
    let mut publication = RootPublication {
        root: RefNo::new(1, 2),
        model_target: None,
        published: None,
        projection_complete: false,
    };
    assert!(!cached_root_target_matches(&publication, 42));
    publication.published = Some(RootReceipt {
        source_sesno: 42,
        model_target: None,
        manifest_hash: "manifest".into(),
        geometry_count: 0,
        published_line_count: 0,
        published_via: "regen".into(),
        room: None,
    });
    assert!(!cached_root_target_matches(&publication, 42), "本轮算不出目标就不能声称命中");
}

#[test]
fn read_through_receipt_is_invalidated_by_each_target_identity_change() {
    let file = ModelFileTarget {
        dbnum: 8000,
        db_type: "DESI".into(),
        file: "design.db".into(),
        session: 459,
        digest: "generation-a".into(),
    };
    let target = ModelTarget {
        project: "fixture".into(),
        design: file.clone(),
        catalogue: vec![ModelFileTarget { dbnum: 7000, db_type: "CATA".into(),..file }],
        template_attlib_digest: "schema-a".into(),
        generator_fingerprint: "generator-a".into(),
        tessellation_profile: "profile-a".into(),
    };
    let mut publication = RootPublication {
        root: RefNo::new(24384, 1),
        model_target: Some(target.clone()),
        published: Some(RootReceipt {
            source_sesno: 459,
            model_target: Some(target.clone()),
            manifest_hash: "manifest".into(),
            geometry_count: 9,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        }),
        projection_complete: true,
    };
    assert!(cached_root_target_matches(&publication, 459));
    for change in 0..7 {
        let mut changed = target.clone();
        match change {
            0 => changed.design.session = 461,                  // SAVEWORK
            1 => changed.design.session = 457,                  // rollback
            2 => changed.design.digest = "generation-b".into(), // replacement
            3 => changed.catalogue[0].session += 1,
            4 => changed.catalogue[0].file = "other-project.db".into(),
            5 => changed.template_attlib_digest = "schema-b".into(),
            _ => changed.generator_fingerprint = "generator-b".into(),
        }
        publication.model_target = Some(changed);
        assert!(!cached_root_target_matches(&publication, 459), "change {change}");
    }
}

#[test]
fn model_file_target_digest_pins_file_identity_and_session() {
    let path = std::env::temp_dir().join(format!("e3d-model-target-{}.db", std::process::id()));
    std::fs::write(&path, b"fixture-v1").expect("write fixture");
    let first = model_file_identity_digest(&path, 41).expect("first digest");
    assert_eq!(
        first,
        model_file_identity_digest(&path, 41).expect("repeat digest"),
        "the same immutable target must serialize deterministically"
    );
    assert_ne!(
        first,
        model_file_identity_digest(&path, 42).expect("new session digest"),
        "session is part of target identity"
    );
    std::fs::write(&path, b"fixture-v2-longer").expect("replace fixture");
    assert_ne!(
        first,
        model_file_identity_digest(&path, 41).expect("replacement digest"),
        "same path with replaced content identity is a new target"
    );
    let _ = std::fs::remove_file(path);
}

/// 初始化服务记进 `frozen_file_digests` 的是 **token 摘要**，不是现场文件身份：同一份冻结 token
/// 重开、文件被追加过也得算出同一个数（room-input-cache 的前提，见
/// `initialization_target_tests::initialization_target_survives_append_and_reopen_but_rejects_replacement`）。
/// 2026-09-19 差一点被改成 `model_file_identity_digest`——那会让每次 SAVEWORK 都把面板几何缓存打掉。
#[test]
fn initialization_keeps_the_token_digest_so_appends_do_not_change_the_target() {
    let body = concat!(include_str!("../../e3d_model_service.rs"), "\n", include_str!("../window_plan.rs"), "\n", include_str!("../input_cache.rs"), "\n", include_str!("../delta_publish.rs"))
        .split_once("pub async fn from_initialization_sources(")
        .expect("from_initialization_sources exists")
        .1.split_once("pub fn initialization_target_hash(").expect("from_initialization_sources end").0;
    assert!(body.contains("Sha256::digest(frozen.commit_token_json()"), "{body}");
    assert!(!body.contains("model_file_identity_digest(frozen.path()"), "{body}");
}

#[test]
fn dictionary_entries_carry_no_session_and_stay_out_of_catalogue_stamps() {
    let file = |dbnum: u32, db_type: &str, session: u32| ModelFileTarget {
        dbnum,
        db_type: db_type.into(),
        file: format!("{db_type}-{dbnum}"),
        session,
        digest: format!("{db_type}@{session}"),
    };
    let target = ModelTarget {
        project: "AMS".into(),
        design: file(7997, "DESI", 332),
        catalogue: vec![file(5100, "DICT", 0), file(7000, "CATA", 11), file(7006, "DICT", 0), file(7043, "CATA", 0),],
        template_attlib_digest: "attlib".into(),
        generator_fingerprint: "gen".into(),
        tessellation_profile: "e3d-default-v1".into(),
    };
    assert!(target.design.session_tracked());
    assert_eq!(
        target.catalogue.iter().map(ModelFileTarget::session_tracked).collect::<Vec<_>>(),
        [false, true, false, false],
        "会话位 0 的项——字典库、没钉住也没打开过的目录库——都算没记会话"
    );
    assert_eq!(target.catalogue_sessions().collect::<Vec<_>>(), [(7000, 11)]);
}

#[test]
fn element_and_implied_tubes_have_disjoint_persistence_ids() {
    let source = RefNo::new(17496, 152095);
    let element = GeometryId::Element { refno: source.to_string(), };
    let tube_a = GeometryId::ImpliedTube {
        container_refno: source.to_string(),
        route_ordinal: 0,
        from_refno: "17496/1".into(),
        to_refno: "17496/2".into(),
    };
    let tube_b = GeometryId::ImpliedTube {
        container_refno: source.to_string(),
        route_ordinal: 1,
        from_refno: "17496/2".into(),
        to_refno: "17496/3".into(),
    };
    let element_id = geometry_record_id(&element, source);
    let tube_a_id = geometry_record_id(&tube_a, source);
    let tube_b_id = geometry_record_id(&tube_b, source);
    assert_eq!(element_id, "17496_152095");
    assert_ne!(element_id, tube_a_id);
    assert_ne!(tube_a_id, tube_b_id);
}

#[test]
fn implied_tube_flattens_canonical_local_transform_into_the_stored_world_transform() {
    let geometry_id = GeometryId::ImpliedTube {
        container_refno: "24383/73948".into(),
        route_ordinal: 0,
        from_refno: "24383/10".into(),
        to_refno: "24383/20".into(),
    };
    let world = DMat4::from_translation(glam::DVec3::new(10.0, 20.0, 30.0));
    let local = DMat4::from_scale(glam::DVec3::new(100.0, 100.0, 3000.0));
    let primitive = e3d_model::primitive_instance::PrimitiveInstance {
        key: e3d_model::primitive_instance::PrimitiveMeshKey::CylinderV3 { segments: 32 },
        local_transform: local,
    };
    assert_eq!(persisted_world_transform(&geometry_id, Some(&primitive), world), world * local);
    let element = GeometryId::Element { refno: "24383/73948".into(), };
    assert_eq!(
        persisted_world_transform(&element, Some(&primitive), world),
        world,
        "ordinary elements keep the separate local-transform branch"
    );
}

#[test]
fn the_rigid_motion_receipt_takes_the_target_at_t_only_when_nothing_outside_the_window_moved() {
    let old = receipt_at(41, Some(fixture_target(41)));
    let at_t = rigid_motion_target_at(&old, fixture_target(42), 42).expect("only the design window moved");
    assert_eq!(at_t.design.session, 42);
    assert_eq!(at_t.design.digest, "design@42");
    assert_ne!(Some(&at_t), old.model_target.as_ref(), "the receipt must not reuse the old stamp");
    let mut catalogue_moved = fixture_target(42);
    catalogue_moved.catalogue[0].session = 8;
    let error = rigid_motion_target_at(&old, catalogue_moved, 42).unwrap_err();
    assert!(error.to_string().contains("outside the design window"));
    let mut generator_changed = fixture_target(42);
    generator_changed.generator_fingerprint = "generator-v2".into();
    assert!(rigid_motion_target_at(&old, generator_changed, 42).is_err());
    let error = rigid_motion_target_at(&old, fixture_target(41), 42).unwrap_err();
    assert!(error.to_string().contains("pins design session 41"));
    let error = rigid_motion_target_at(&receipt_at(41, None), fixture_target(42), 42).unwrap_err();
    assert!(error.to_string().contains("no model target"));
}

#[test]
fn rotating_a_record_rebuilds_its_bounds_from_the_mesh_vertices() {
    let dir = tempfile::tempdir().unwrap();
    box_mesh_file(dir.path(), "fixture_box");
    let world = DMat4::from_translation(glam::DVec3::new(10.0, 20.0, 30.0))
        * DMat4::from_rotation_z(std::f64::consts::FRAC_PI_2);
    let baked = projected("11", "fixture_box", ProjectedShape::Baked, None);
    assert_bounds_close(
        rigid_motion_mesh_bounds(dir.path(), &baked, world).unwrap(),
        [[8.0, 20.0, 30.0], [10.0, 21.0, 33.0]],
    );
    let scaled = ProjectedShape::Canonical {
        key: e3d_model::primitive_instance::PrimitiveMeshKey::CylinderV3 { segments: 32 },
        local_transform: DMat4::from_scale(glam::DVec3::splat(2.0)),
        local_bounds: [[0.0; 3], [1.0, 2.0, 3.0]],
    };
    let canonical = projected("12", "fixture_box", scaled.clone(), None);
    assert_bounds_close(
        rigid_motion_mesh_bounds(dir.path(), &canonical, world).unwrap(),
        [[6.0, 20.0, 30.0], [10.0, 22.0, 36.0]],
    );
    let tube = projected(
        "13",
        "fixture_box",
        scaled,
        Some(ProjectedTube { route_ordinal: 0, from: RefNo::new(24384, 1), to: RefNo::new(24384, 2), invalid: false, }),
    );
    assert_bounds_close(rigid_motion_mesh_bounds(dir.path(), &tube, world).unwrap(), [[8.0, 20.0, 30.0], [10.0, 21.0, 33.0]]);
    let missing = projected("14", "fixture_missing", ProjectedShape::Baked, None);
    let error = rigid_motion_mesh_bounds(dir.path(), &missing, world).unwrap_err();
    assert!(format!("{error:#}").contains("fixture_missing.mesh"), "{error:#}");
}

#[test]
fn the_executor_bounds_callback_rebuilds_rotated_records_through_republish_records() {
    use crate::model_domain::generation_root::refno_from_e3d;
    let dir = tempfile::tempdir().unwrap();
    box_mesh_file(dir.path(), "fixture_box");
    let anchor_refno = refno_from_e3d(RefNo::new(24384, 11));
    let rotate = DMat4::from_translation(glam::DVec3::new(10.0, 20.0, 30.0))
        * DMat4::from_rotation_z(std::f64::consts::FRAC_PI_2);
    let moved = republish_records(
        vec![projected("11", "fixture_box", ProjectedShape::Baked, None)],
        &[TransformAnchor { refno: anchor_refno, delta: rotate, }],
        41,
        42,
        |record, world| rigid_motion_mesh_bounds(dir.path(), record, world),
    )
    .expect("rotated record republished");
    assert_eq!(moved[0].world_transform, rotate);
    assert_eq!(moved[0].source_sesno, 42);
    assert_bounds_close(moved[0].world_bounds, [[8.0, 20.0, 30.0], [10.0, 21.0, 33.0]]);
    let shifted = republish_records(
        vec![projected("11", "fixture_missing", ProjectedShape::Baked, None)],
        &[TransformAnchor { refno: anchor_refno, delta: DMat4::from_translation(glam::DVec3::new(1.0, 2.0, 3.0)), }],
        41,
        42,
        |record, world| rigid_motion_mesh_bounds(dir.path(), record, world),
    )
    .expect("a pure translation never opens the mesh");
    assert_eq!(shifted[0].world_bounds, [[1.0, 2.0, 3.0], [2.0, 4.0, 6.0]]);
}

#[test]
fn the_rigid_motion_executor_rebuilds_rotated_bounds_and_stamps_the_target_at_t() {
    let source = service_source();
    let body = source
        .split_once("pub(crate) async fn republish_roots_by_rigid_motion(")
        .expect("rigid-motion executor")
        .1.split_once("pub(crate) async fn republish_roots_by_unit_delta(").expect("rigid-motion executor end").0;
    assert!(!body.contains("not yet wired"), "rotation must rebuild bounds from the mesh, not bail");
    assert!(body.contains("rigid_motion_mesh_bounds(mesh_dir, record, world)"));
    assert!(body.contains("rigid_motion_target_at(&old_receipt, current, target_sesno)"));
    assert!(!body.contains("old_receipt.model_target.clone()"), "the transform receipt must carry the target at T");
    let target_check = body.find("rigid_motion_target_at(").expect("target check");
    let records = body.find("store.records_of_root(").expect("record read");
    assert!(target_check < records, "the immutable-target check precedes touching any record");
    let republish = body.find("republish_records(").expect("record republish");
    let republish_call = &body[republish..republish + 400];
    assert!(
        republish_call.contains("unit.source_start_sesno,"),
        "republish_records must receive the planned baseline: {republish_call}"
    );
}

#[test]
fn older_session_cannot_overwrite_equal_or_newer_geometry() {
    assert!(session_not_stale(None, 41));
    assert!(session_not_stale(Some(41), 41));
    assert!(session_not_stale(Some(41), 42));
    assert!(!session_not_stale(Some(42), 41));
}

/// ADR-054 constraint 3: a root's database comes from the MDB's DESI files,
/// never from `pe` (a never-parsed project has no `pe` rows), and the current
/// projection must not read its timepoint from `dbnum_watermark`.
#[test]
fn the_current_projection_reads_neither_pe_nor_the_watermark_table() {
    let source = service_source();
    let source = source.as_str();
    let body = source
        .split_once("pub async fn from_current(")
        .expect("from_current")
        .1.split_once("pub async fn generate_roots(").expect("from_current and dbnum_for_roots end before generate_roots").0;
    assert!(body.contains("current_mdb_source_inventory()"));
    assert!(body.contains("model_source::dbnum_of_root("));
    assert!(!body.contains("dbnum_watermark"), "{body}");
    assert!(!body.contains("pins_from_watermark"), "{body}");
}

/// 开工探针不许每任务重扫搜索根（ADR-085 D3 追记）：监控目录计划取最近一次权威
#[test]
fn the_task_probe_reads_the_cached_watch_dir_plan() {
    let source = service_source();
    let body = source
        .split_once(concat!("fn ", "current_mdb_source_inventory("))
        .expect("current_mdb_source_inventory 还在")
        .1
        .split_once(concat!("pub(crate) fn ", "current_mdb_sources("))
        .expect("current_mdb_source_inventory 在 current_mdb_sources 之前结束").0;
    assert!(body.contains("latest_for(option)"), "{body}");
    assert!(!body.contains(concat!("plan_", "watch_dirs(")), "探针路径不得现算搜索根（每任务一次的远程 IO）: {body}");
}

/// current pin is never required to equal it, and a newer projected session
/// settles the window as covered instead of failing it.
#[test]
fn apply_window_opens_the_explicit_target_and_yields_to_newer_publications() {
    let source = service_source();
    let source = source.as_str();
    let body = source
        .split_once("pub async fn apply_window(")
        .expect("apply_window").1.split_once("async fn generate_refs(").expect("apply_window ends before generate_refs").0;
    assert!(!body.contains("pin.sesno == Some(target_sesno)"), "{body}");
    assert!(body.contains("persisted_session_newer_than(dbnum, target_sesno)"));
    assert!(body.contains("build_set(dbnum, Some(target_sesno))"));
    assert!(body.contains("scan_index(&pin.file, Some(target_sesno))"));
}

#[test]
fn memory_generation_reads_only_the_e3d_source_projection() {
    let source = service_source();
    let source = source.as_str();
    let body = memory_producer_body(source);
    for forbidden in [
        "ModelMemoryStore",
        "ensure_not_older_than_persisted",
        "root_projection_complete",
    ] {
        assert!(
            !body.contains(forbidden),
            "memory producer must get model input only from e3d-io/e3d-model, found {forbidden}"
        );
    }
    assert!(body.contains("spawn_generation_worker("));
}

/// `db_generation_lock` 护的是投影侧那条单调链，拿在生产端只会把纯读串起来。
#[test]
fn the_memory_producer_neither_locks_publication_nor_drops_a_page_for_one_root() {
    let source = service_source();
    let source = source.as_str();
    let producer = memory_producer_body(source);
    assert!(
        !producer.contains("db_generation_lock"),
        "the publication lock belongs to the consumer; generation is pure source reading"
    );
    assert!(
        producer.contains("Err(error) if !matches!(failure_policy,")
            && producer.contains("slice.failures.push("),
        "a root that cannot be generated must become a dead letter, not abort the batch"
    );
    let consumer = memory_consumer_body(source);
    for required in [
        "db_generation_lock",
        "ensure_not_older_than_persisted",
        "batch.failures",
    ] {
        assert!(
            consumer.contains(required),
            "the consumer projects under the dbnum lock, re-checks the pinned session and \
             counts producer dead letters; missing {required}"
        );
    }
}

/// （2720 根的 7997 就是 GB 级）与它是同一个形态。
#[test]
fn the_generation_pipeline_hands_over_bounded_slices() {
    let source = service_source();
    let source = source.as_str();
    let pipeline = source
        .split_once("pub async fn generate_and_persist_roots(")
        .expect("generation pipeline")
        .1.split_once("pub(crate) async fn republish_roots_by_rigid_motion(").expect("generation pipeline end").0;
    assert!(
        pipeline.contains("mpsc::channel::<GeneratedMemoryBatch>(1)"),
        "producer and consumer must meet over a depth-1 bounded channel"
    );
    assert!(
        pipeline.contains("futures::future::join(produce, consume)"),
        "the two halves must overlap; running them in sequence is the (P + C) × N shape"
    );
    let producer = memory_producer_body(source);
    assert!(
        producer.contains("crate::options::model_memory_slice_elements()")
            && producer.contains("crate::options::model_regen_execution_group()"),
        "a slice is sealed on the element budget as well as the cohort width: root count \
         alone is not a memory budget"
    );
    assert!(
        !production_half(source).contains("fn generate_dbnum_in_memory("),
        "producing a whole dbnum into one batch is the unbounded shape ADR-041 §8 rejected"
    );
}

/// `generate_and_persist_roots`。并排那个 `generate_dbnum` 自己取根、逐根串行直落
#[test]
fn a_whole_dbnum_generates_only_through_the_parallel_producer() {
    let source = service_source();
    let source = source.as_str();
    assert!(
        !production_half(source).contains("fn generate_dbnum("),
        "the serial whole-dbnum entry is retired; a whole dbnum enters through \
         generation_roots_of + generate_and_persist_roots"
    );
    let enumerate = source
        .split_once("pub async fn generation_roots_of(")
        .expect("root enumeration")
        .1
        .split_once("\n    }\n")
        .expect("root enumeration end").0;
    assert!(
        !enumerate.contains("generate_refs("),
        "enumerating roots stays a pure file-side read; generating here rebuilds the \
         serial entry that was retired"
    );
}

#[test]
fn generation_workers_claim_dynamically_and_never_share_one_catalogue_cache() {
    let source = service_source();
    let source = source.as_str();
    let worker = source
        .split_once("fn spawn_generation_worker(")
        .expect("generation worker")
        .1
        .split_once("\n}\n")
        .expect("generation worker end").0;
    assert!(
        worker.contains("concurrency::run_gated_cpu(")
            && worker.contains("while let Some((slot, root)) = queue.claim()")
            && worker.contains("queue.store(slot, outcome)"),
        "worker 是「一张许可 + 一个领取循环」，写回按领取序号落槽"
    );
    assert!(
        worker.contains("checkout_cache(&caches)") && worker.contains("return_cache(&caches"),
        "每个 worker 一份缓存，从跨波存活的池里借还"
    );
    let producer = memory_producer_body(source);
    assert!(producer.contains("concurrency::resident_workers(queue.claimable())"), "常驻 worker 数只能是 min(额度, 还能领的件数)");
    for forbidden in ["chunk_size(", "tokio::spawn(", "roots.chunks("] {
        assert!(!producer.contains(forbidden), "静态均分 / 每件一个 task / 按批设栏都是被取代的形态，找到 {forbidden}");
    }
}

#[test]
fn the_generation_window_bounds_how_far_workers_may_run_ahead() {
    let roots = (0..5).map(|index| RefNo::new(7, index)).collect::<Vec<_>>();
    let queue = RootQueue::new(roots.clone(), RunAhead::Roots(2));
    assert_eq!(queue.claimable(), 2);
    assert_eq!(queue.claim(), Some((0, roots[0])));
    assert_eq!(queue.claim(), Some((1, roots[1])));
    assert_eq!(queue.claim(), None, "窗口满了就不许再领");
    assert_eq!(queue.claimable(), 0);
    queue.store(1, Ok(snapshot_with_elements(1)));
    assert!(queue.take_ready().is_none(), "队头没好，后面的不许插队");
    assert_eq!(queue.claim(), None);
    queue.store(0, Ok(snapshot_with_elements(1)));
    assert_eq!(queue.take_ready().map(|(root, _)| root), Some(roots[0]));
    assert_eq!(queue.claimable(), 1, "取走一个，窗口向前滑一格");
    assert_eq!(queue.claim(), Some((2, roots[2])));
}

/// `geometry_workers = 1` 才能逐字节复现改前那条串行路径。
#[test]
fn finished_roots_are_assembled_in_source_order_not_completion_order() {
    let roots = (0..4).map(|index| RefNo::new(9, index)).collect::<Vec<_>>();
    let queue = RootQueue::new(roots.clone(), by_elements(100, 16));
    for _ in 0..4 {
        queue.claim().expect("窗口容得下全部四根");
    }
    assert_eq!(queue.claim(), None, "领完就没有了");
    for slot in [3_usize, 1, 2] {
        queue.store(slot, Ok(snapshot_with_elements(slot)));
    }
    assert!(queue.take_ready().is_none());
    queue.store(0, Ok(snapshot_with_elements(0)));
    let assembled = std::iter::from_fn(|| queue.take_ready())
        .map(|(root, _)| root)
        .collect::<Vec<_>>();
    assert_eq!(assembled, roots, "完成序是 3/1/2/0，交出去的必须是 0/1/2/3");
    assert!(queue.take_ready().is_none());
    assert_eq!(queue.claimable(), 0);
}

#[test]
fn a_slice_seals_on_either_budget_and_never_splits_a_root() {
    let mut slice = MemorySlice::default();
    assert!(!slice.is_full(2, 100), "空片不算满");
    slice.failures.push((RefNo::new(1, 1), "boom".into()));
    assert!(!slice.is_full(2, 100), "死信不占元素预算，也不该单独把片顶满");
    let mut by_roots = MemorySlice::default();
    by_roots.push(RefNo::new(1, 2), snapshot_with_elements(1));
    assert!(!by_roots.is_full(2, 100));
    by_roots.push(RefNo::new(1, 3), snapshot_with_elements(1));
    assert!(by_roots.is_full(2, 100), "到达 cohort 宽度即封片");
    assert_eq!(by_roots.elements, 2);
    let mut by_elements = MemorySlice::default();
    by_elements.push(RefNo::new(1, 4), snapshot_with_elements(150));
    assert!(by_elements.is_full(16, 100), "一根就撑破预算时立刻封片，而不是等够 16 根");
    assert_eq!(by_elements.snapshots.len(), 1, "根是投影的原子单位，超预算也不拆");
}

/// 预算本身。下游直接写库（整库初始化）：一律按根数，环境变量写什么都不看。
#[test]
fn run_ahead_defaults_to_one_slice_for_the_projection_and_stays_by_roots_for_direct_writes() {
    use RunAheadFor::{DirectWrite, Projection};
    assert_eq!(RUN_AHEAD_ELEMENTS_ENV, "AIOS_MODEL_RUN_AHEAD_ELEMENTS");
    for unset in [None, Some(""), Some("  "), Some("many"), Some("-1")] {
        assert_eq!(run_ahead_from(Projection, unset, 8000, 16), by_elements(8000, 16), "{unset:?}");
    }
    assert_eq!(run_ahead_from(Projection, Some("0"), 8000, 16), RunAhead::Roots(16));
    assert_eq!(run_ahead_from(Projection, Some(" 0 "), 8000, 0), RunAhead::Roots(1));
    assert_eq!(run_ahead_from(Projection, Some("500"), 8000, 16), by_elements(500, 16));
    assert_eq!(run_ahead_from(Projection, None, 0, 0), by_elements(1, 1));
    for raw in [None, Some("0"), Some("500"), Some("32000")] {
        assert_eq!(run_ahead_from(DirectWrite, raw, 8000, 16), RunAhead::Roots(16), "{raw:?}");
    }
}

#[test]
fn a_slow_head_stalls_the_others_only_once_the_element_budget_has_piled_up() {
    let by_roots = queue_of(6, RunAhead::Roots(2));
    assert_eq!(by_roots.claimable(), 2);
    assert_eq!(by_roots.claim().map(|(slot, _)| slot), Some(0));
    assert_eq!(by_roots.claim().map(|(slot, _)| slot), Some(1));
    by_roots.store(1, Ok(snapshot_with_elements(1)));
    assert!(by_roots.claim().is_none(), "队头没取走，窗口不动：第二根早算完了也白搭");
    assert_eq!(by_roots.claimable(), 0);
    let queue = queue_of(6, by_elements(10, 1));
    assert_eq!(queue.claimable(), 6, "预算没花：剩下的根都可以领");
    for slot in 0..3 {
        assert_eq!(queue.claim().map(|(slot, _)| slot), Some(slot));
    }
    queue.store(1, Ok(snapshot_with_elements(4)));
    assert_eq!(
        queue.claim().map(|(slot, _)| slot),
        Some(3),
        "攒了 4 件，没到 10"
    );
    queue.store(2, Ok(snapshot_with_elements(6)));
    assert!(queue.claim().is_none(), "攒够 10 件：不再领");
    assert_eq!(queue.claimable(), 0);
    assert!(queue.take_ready().is_none(), "队头没算完，按源顺序一根都取不走");
    queue.store(0, Ok(snapshot_with_elements(1)));
    assert_eq!(
        queue.take_ready().map(|(root, _)| root),
        Some(RefNo::new(7, 0))
    );
    assert!(queue.claim().is_none());
    assert_eq!(
        queue.take_ready().map(|(root, _)| root),
        Some(RefNo::new(7, 1))
    );
    assert_eq!(queue.claimable(), 2);
    assert_eq!(queue.claim().map(|(slot, _)| slot), Some(4));
    assert_eq!(
        queue.take_ready().map(|(root, _)| root),
        Some(RefNo::new(7, 2))
    );
    assert!(queue.take_ready().is_none());
    assert_eq!(queue.parked.load(std::sync::atomic::Ordering::Acquire), 0);
}

#[test]
fn a_spent_element_budget_still_leaves_the_old_window_of_roots() {
    let queue = queue_of(6, by_elements(10, 3));
    assert_eq!(queue.claim().map(|(slot, _)| slot), Some(0));
    assert_eq!(queue.claim().map(|(slot, _)| slot), Some(1));
    queue.store(1, Ok(snapshot_with_elements(500)));
    assert_eq!(queue.claimable(), 1, "保底的窗口是 3 根：0、1 领过了，还能领 2");
    assert_eq!(queue.claim().map(|(slot, _)| slot), Some(2));
    assert!(queue.claim().is_none(), "窗口也满了");
    queue.store(0, Ok(snapshot_with_elements(1)));
    assert!(queue.take_ready().is_some());
    assert_eq!(queue.claim().map(|(slot, _)| slot), Some(3));
    assert!(queue.claim().is_none());
}

#[test]
fn empty_and_failed_roots_still_weigh_one_against_the_budget() {
    let queue = queue_of(5, by_elements(2, 1));
    for slot in 0..2 {
        assert_eq!(queue.claim().map(|(slot, _)| slot), Some(slot));
    }
    queue.store(0, Ok(snapshot_with_elements(0)));
    assert_eq!(queue.claim().map(|(slot, _)| slot), Some(2));
    queue.store(1, Err(anyhow::anyhow!("boom")));
    assert!(queue.claim().is_none(), "一个空根加一个失败的根 = 2 件");
    assert!(queue.take_ready().expect("the empty root").1.is_ok());
    assert!(queue.take_ready().expect("the failed root").1.is_err());
    assert_eq!(queue.parked.load(std::sync::atomic::Ordering::Acquire), 0);
    assert_eq!(queue.claim().map(|(slot, _)| slot), Some(3));
}

#[test]
fn an_abandoned_queue_hands_out_no_more_roots() {
    for run_ahead in [RunAhead::Roots(4), by_elements(100, 4)] {
        let queue = Arc::new(queue_of(8, run_ahead));
        let abandon = AbandonOnDrop(queue.clone());
        assert_eq!(queue.claim().map(|(slot, _)| slot), Some(0));
        drop(abandon);
        assert!(queue.claim().is_none(), "{run_ahead:?}");
        assert_eq!(queue.claimable(), 0, "{run_ahead:?}");
    }
}

#[tokio::test]
async fn every_landing_leaves_a_wake_up_for_the_assembler() {
    let queue = queue_of(2, by_elements(100, 16));
    queue.claim();
    queue.store(0, Ok(snapshot_with_elements(1)));
    tokio::time::timeout(std::time::Duration::from_secs(5), queue.landed.notified()).await.expect("落槽在先、等在后，也等得到");
}

#[test]
fn the_assembler_wakes_on_every_landing_and_closes_the_queue_on_its_way_out() {
    let source = service_source();
    let producer = memory_producer_body(&source);
    let abandon = producer.find("let _abandon = AbandonOnDrop(queue.clone());").expect("队列建好就挂上收尾");
    let done = producer
        .find("if workers.is_empty() {\n                break;")
        .expect("没人在算才收尾");
    let wake = producer.find("() = queue.landed.notified() => {}").expect("每落一根就醒");
    let drain = producer.find("while let Some((root, outcome)) = queue.take_ready() {").expect("醒了就取");
    assert!(abandon < done && done < wake && wake < drain, "{abandon} {done} {wake} {drain}");
    assert!(producer.contains("run_ahead(consumer, element_budget, root_budget)"), "领先预算从下游是谁、切片元素预算与 cohort 宽度派生");
    let persist = source.split_once("pub async fn generate_and_persist_roots(").expect("generate_and_persist_roots").1;
    let persist = &persist[..persist.find("pub(crate) fn project_slice_for_initialization(").expect("next method")];
    assert!(persist.contains("RunAheadFor::Projection,"), "{persist}");
    let frozen = source.split_once("pub async fn generate_frozen_roots(").expect("generate_frozen_roots").1;
    let frozen = &frozen[..frozen.find("pub async fn generate_and_persist_roots(").expect("next method")];
    assert!(frozen.contains("RunAheadFor::DirectWrite,"), "{frozen}");
    let initialize = include_str!("../../../runtime_exec/dbnum_initialize.rs");
    assert!(initialize.contains("crate::fast_model::e3d_model_service::RunAheadFor::DirectWrite,"), "整库初始化的模型半边照旧按根数领先");
}

/// 一页 100 根就是 100 份同一张 owner 表同时在内存里，而拼记录读的一直是批自己
#[test]
fn every_snapshot_in_a_batch_shares_one_owner_index() {
    let source = service_source();
    let source = source.as_str();
    for declaration in [
        "pub(crate) owners: Arc<BTreeMap<(u32, u32), RefNo>>,",
        "pub owners: Arc<BTreeMap<(u32, u32), RefNo>>,",
    ] {
        assert!(source.contains(declaration), "the owner index is shared, not owned per snapshot; missing {declaration}");
    }
    let body = source
        .split_once("fn generate_snapshot_from_set(")
        .expect("snapshot builder").1.split_once("#[cfg(test)]").expect("snapshot builder end").0;
    assert!(
        body.contains("Arc::clone(&index.owners)") && !body.contains("index.owners.clone()"),
        "每个快照复制一份整库 owner 表，一页就是百 MB 级的纯重复"
    );
}

/// 判在后面（或只靠消息文本）就是 2026-09-13 live 用例 3 那种「根不存在却报几何失败、
#[test]
fn snapshot_source_rejects_a_root_missing_from_the_session_index_before_generating() {
    let source = service_source();
    let entries = source
        .split_once("pub async fn generate_snapshot_source(")
        .expect("snapshot source").1.split_once("pub fn source_file(").expect("snapshot source end").0;
    let (legacy, realtime) = entries.split_once("pub fn realtime_compute_source(").expect("realtime compute source");
    for (name, entry) in [("legacy", legacy), ("realtime", realtime)] {
        assert!(
            entry.contains("compute_snapshot_source(&input, dbnum, root, source_sesno"),
            "{name} entry must evaluate through the shared compute_snapshot_source"
        );
        assert!(!entry.contains("generate_snapshot_from_set"), "{name} entry must not evaluate on its own");
    }
    assert!(
        legacy.contains("db_generation_lock(dbnum).lock_owned().await")
            && !realtime.contains("db_generation_lock"),
        "only the legacy entry takes the generation lock"
    );
    let body = source
        .split_once("fn compute_snapshot_source(")
        .expect("shared snapshot evaluation")
        .1
        .split_once("/// One evaluated element")
        .expect("shared snapshot evaluation end").0;
    let index_gate = body.find("input.index.owners.contains_key(&(root.word0, root.word1))").expect("the session index gate");
    let typed_error = body.find("SnapshotSourceError::RootNotInSession").expect("the typed not-in-session error");
    let generation = body.find("generate_snapshot_from_set_with_hooks(").expect("snapshot generation");
    assert!(
        index_gate < generation && typed_error < generation,
        "the index gate and its typed error must come before geometry evaluation"
    );
}

#[test]
fn projection_reads_the_store_once_before_the_root_loop() {
    let source = service_source();
    let source = source.as_str();
    let body = generate_refs_body(source);
    let (prefetch, root_loop) = body
        .split_once("for (root_index, &root) in roots.iter().enumerate()").expect("root preparation loop");
    for read in [
        "store.receipt(",
        "store.root_projection_complete(",
        "store.geometry_ids_of_root(",
        "hydrate_published_dependencies(",
    ] {
        assert!(prefetch.contains(read), "missing batch prefetch for {read}");
        assert!(!root_loop.contains(read), "root loop must consume prefetched state instead of calling {read}");
    }
}

#[test]
fn only_whole_root_removals_derives_a_deletion_from_absence() {
    let source = service_source();
    let body = generate_refs_body(&source);
    assert!(body.contains("whole_root_removals(&prior[root_index], &snapshot.elements)"), "根循环里的删除必须经由 whole_root_removals");
    assert_eq!(body.matches("prior[").count(), 2, "上一版的 id 集合多了一个用处——是不是又有人在别处做差？");
    assert!(body.contains("!prior[root_index].is_empty()"), "另一处应当只是判空");
    // 本条测试自己也写着那个谓词，`include_str!` 会把它一起读进来——只数生产代码那一段。
    let production = production_half(&source);
    let helper = production.split_once("fn whole_root_removals(").expect("whole_root_removals").1;
    assert!(helper.contains("!generated_ids.contains(&key)"), "做差本体应当在 whole_root_removals 里");
    assert_eq!(production.matches("!generated_ids.contains").count(), 1, "生产代码里只许有一处「生成物里没有它 ⇒ 删」");
}

#[test]
fn immutable_target_cache_gate_precedes_snapshot_generation() {
    let source = service_source();
    let body = generate_refs_body(&source);
    let cache_gate = body.find("store.root_projection_complete(").expect("cache gate");
    let generation = body.find("generate_snapshot_from_set(").expect("snapshot generation");
    assert!(cache_gate < generation, "the immutable-target hit must return before geometry evaluation");
}

#[test]
fn catalogue_resolver_prefers_the_target_design_projects_same_dbnum_file() {
    let global = PathBuf::from(r"D:\selected\AMS\ams7000_0001");
    let contextual = PathBuf::from(r"D:\selected\ACP\acp7000_0001");
    let locator = InMemoryCataLocator::from_parts(
        HashMap::from([(23984, 7600)]),
        HashMap::from([
            (7000, ("CATA".into(), "AMS".into(), global)),
            (
                7015,
                (
                    "DESI".into(),
                    "ACP".into(),
                    PathBuf::from(r"D:\selected\ACP\acp7015_0001"),
                ),
            ),
        ]),
    );
    let resolver = E3dDbResolver {
        locator,
        project_files: Arc::new(HashMap::from([(
            project_db_key("ACP", 7000),
            ProjectDbFile { db_type: "CATA".into(), project: "ACP".into(), path: contextual.clone(), },
        )])),
        mdb_dbnums: None,
        target_dbnum: 7015,
        preferred_project: Some("ACP".into()),
        template_dir: PathBuf::from(r"D:\templates"),
        sessions: Arc::new(std::sync::Mutex::new(BTreeMap::from([((7015, 7000), 42)]))),
    };
    let pin = resolver.resolve(7000).expect("contextual CATA pin");
    assert_eq!(pin.file, contextual);
    assert_eq!(pin.sesno, Some(42));
    assert_eq!(pin.db_type.as_deref(), Some("CATA"));
    assert!(pin.template.ends_with("catvir.dat"));
}

/// e3d-model #45 的服务端一半：引用指到的库在不在 MDB 里，由 resolver 按成员清单答给 `DbSet`。
/// - 4350：清单读全了、里面没有它 → 在 MDB 之外，e3d-model 记目录链断；
/// - 清单说不全（`None`）→ 哪个号都不敢说在外面；
/// - 经 `DbSet` 问到的就是这个答案（e3d-model 只问 `DbSet::outside_mdb`），读元素的报错本身不变。
#[test]
fn a_db_outside_the_mdb_member_list_is_outside_and_a_member_without_a_file_is_not() {
    let locator = || {
        InMemoryCataLocator::from_parts(
            HashMap::new(),
            HashMap::from([
                (
                    5107,
                    (
                        "DESI".into(),
                        "SLYK".into(),
                        PathBuf::from(r"D:\selected\SLYK\acw5107_0001"),
                    ),
                ),
                (
                    4360,
                    (
                        "CATA".into(),
                        "SLYK".into(),
                        PathBuf::from(r"D:\selected\SLYK\acw4360_0001"),
                    ),
                ),
            ]),
        )
    };
    let resolver = |mdb_dbnums: MdbMemberDbnums| E3dDbResolver {
        locator: locator(),
        project_files: Arc::new(HashMap::new()),
        mdb_dbnums,
        target_dbnum: 5107,
        preferred_project: Some("SLYK".into()),
        template_dir: PathBuf::from(r"D:\templates"),
        sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
    };
    let members = || Some(Arc::new(BTreeSet::from([4360, 5107, 6009])));
    let known = resolver(members());
    assert!(known.outside_mdb(4350), "成员清单里没有 4350");
    assert!(!known.outside_mdb(6009), "6009 是成员、只是没绑到文件：部署问题，不许算成 MDB 之外");
    assert!(!known.outside_mdb(4360), "成员，文件也在");
    assert!(!known.outside_mdb(5107));
    let unknown = resolver(None);
    for dbnum in [4350, 4360, 5107, 6009] {
        assert!(!unknown.outside_mdb(dbnum), "成员清单说不全时 {dbnum} 不许算成 MDB 之外");
    }

    let stale = resolver(Some(Arc::new(BTreeSet::from([5107]))));
    assert!(!stale.outside_mdb(4360));
    assert!(stale.outside_mdb(4350));

    // e3d-model 问的是 `DbSet`：它把 resolver 的回答原样转述；读 4350 里的元素仍是「库没注册」。
    let set = Arc::new(DbSet::with_resolver(Arc::new(e3d_attlib::AttlibData::default()), Box::new(known)));
    assert!(set.outside_mdb(4350));
    assert!(!set.outside_mdb(6009));
    let error = set.element(RefNo::new(20_734, 11_826)).element_type().expect_err("4350 没有文件");
    assert!(
        matches!(
            error,
            e3d_io::db_element::DbElementError::DbNotRegistered { dbno: 4350 }
        ),
        "{error}"
    );
}

/// 成员清单从 MDB 声明来：声明了没绑到文件的库照样是成员，`extra_element_dbnums` 里写的每一个号也是
/// （写了却没收下是配置问题）；声明里有条目没解出来，清单就说不全——交 `None`，不拿残缺的清单去判。
#[test]
fn the_member_list_keeps_unbound_declarations_and_refuses_an_incomplete_declaration() {
    use crate::e3d_direct::mdb_membership::{ CATA_STYP, DESI_STYP, MdbDatabase, MdbMembership, };
    let db = |dbnum: u32, styp: i64, on_disk: bool| MdbDatabase {
        dbnum,
        styp,
        proj: 0,
        declared_project_code: None,
        name: format!("*SLYK/{dbnum}"),
        path: on_disk.then(|| PathBuf::from(format!(r"D:\selected\SLYK\acw{dbnum}_0001"))),
        project: on_disk.then(|| "SLYK".to_string()),
        shadowed: Vec::new(),
    };
    let membership = MdbMembership::test_with_databases(
        "SLYK",
        "/SLYK",
        vec![db(5107, DESI_STYP, true), db(4360, CATA_STYP, true), db(6009, CATA_STYP, false),],
    );
    let members = mdb_member_dbnums(&membership, &[251_049]).expect("声明读全了");
    assert_eq!(
        members.iter().copied().collect::<Vec<_>>(),
        vec![4360, 5107, 6009, 251_049],
        "声明了没文件的 6009、配置里写的 251049 都是成员"
    );
    assert!(!members.contains(&4350));
    assert_eq!(mdb_member_dbnums(&membership.test_with_undecoded(1), &[]), None, "声明里有一条没解出来：清单不全，不给");
}

#[test]
fn catalogue_file_choice_answers_like_the_resolver_per_design_library() {
    let declared = PathBuf::from(r"D:\selected\AMS\ams7000_0001");
    let copy = PathBuf::from(r"D:\selected\ACP\acp7000_0001");
    let locator = InMemoryCataLocator::from_parts(
        HashMap::new(),
        HashMap::from([
            (7000, ("CATA".into(), "AMS".into(), declared.clone())),
            (
                7015,
                (
                    "DESI".into(),
                    "ACP".into(),
                    PathBuf::from(r"D:\selected\ACP\acp7015_0001"),
                ),
            ),
            (
                8000,
                (
                    "DESI".into(),
                    "AMS".into(),
                    PathBuf::from(r"D:\selected\AMS\ams8000_0001"),
                ),
            ),
        ]),
    );
    let project_files: ProjectDbFiles = Arc::new(HashMap::from([(
        project_db_key("ACP", 7000),
        ProjectDbFile { db_type: "CATA".into(), project: "ACP".into(), path: copy.clone(), },
    )]));
    let resolver_file = select_dependency_file(&locator, &project_files, Some("ACP"), 7000).expect("resolver answers").path;
    let choice = CatalogueFileChoice::from_parts(locator, project_files);
    assert_eq!(choice.for_library(7015, 7000), Some(copy.clone()));
    assert_eq!(choice.for_library(7015, 7000), Some(resolver_file));
    assert_eq!(choice.for_library(8000, 7000), Some(declared.clone()));
    assert_eq!(choice.declared(7000), Some(declared));
    assert_eq!(choice.for_library(7015, 7016), None, "MDB 没声明的目录库");
    assert_eq!(choice.declared(7016), None);
}

/// 被占）不能让这一窗的规划报错——交 `None`，反查按文件最新自己开；开不了记进 `unreadable_dbs`、
#[test]
fn an_unreadable_design_member_degrades_the_reference_cascade_instead_of_failing_the_window() {
    use crate::model_domain::reverse_reference::{ DesignReferenceCascade, SourceDb, read_design_referrer_edges, };
    let pin = |dbnum: i32, db_type: &str, sesno: Option<u32>| DbPin {
        dbnum,
        db_type: db_type.into(),
        file: PathBuf::from(format!(r"Z:\gm32\{dbnum}_0001")),
        sesno,
    };
    let pins = vec![pin(8000, "DESI", None), pin(8001, "DESI", Some(7)), pin(7351, "CATA", None), pin(8002, "DESI", None),];
    let asked = std::sync::Mutex::new(Vec::new());
    let failures = std::sync::Mutex::new(Vec::new());
    let members = design_members(&pins, |pin| {
        asked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(pin.dbnum);
        match (pin.sesno, pin.dbnum) {
            (Some(sesno), _) => Ok(sesno),
            (None, 8000) => Ok(42),
            (None, dbnum) => {
                failures
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(dbnum);
                anyhow::bail!("dbnum {dbnum} 的库文件被占用")
            }
        }
    });
    // GitHub #159：失败要被点名，不能只交一个 `None` 了事——现场看见的「这个库没参与反查」
    // 说不出原因。真正的告警在 `warn_design_member_session_once` 里（这里只钉它被调到）。
    assert_eq!(
        failures
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        vec![8002],
        "只有问不出的那一个成员记失败"
    );
    let mut asked = asked
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    asked.sort_unstable();
    assert_eq!(asked, vec![8000, 8001, 8002], "只问设计成员");
    assert_eq!(
        members,
        vec![
            (8000, pins[0].file.clone(), Some(42)),
            (8001, pins[1].file.clone(), Some(7)),
            (8002, pins[3].file.clone(), None),
        ]
    );

    // 交出去的 `None` 走反查自己的开库：开不了 → 记账 → 判不了（不是「没有引用者」）。
    let design_dbs: Vec<SourceDb> = members
        .into_iter()
        .filter(|(dbnum, ..)| *dbnum == 8002)
        .map(|(dbnum, file, sesno)| SourceDb {
            dbnum,
            db_type: "DESI".into(),
            file,
            sesno,
        })
        .collect();
    let edges = read_design_referrer_edges(&[e3d_io::RefNo::new(1, 1)], &design_dbs, usize::MAX);
    assert!(edges.unreadable_dbs.contains_key(&8002), "{:?}", edges.unreadable_dbs);
    let cascade = DesignReferenceCascade::from_edges(&edges, 8000, |_| Vec::new());
    let reason = cascade.degraded.expect("打不开就是判不了");
    assert!(reason.contains("8002"), "{reason}");
}

/// （合成夹具 dbnum=8000）同时写入，先清空再断言全局表必然互相踩——红的不是淘汰逻辑。
#[test]
fn window_plan_cache_replaces_same_file_window_and_bounds_total_entries() {
    let sets = |dbnum: u32, file: &str, base: u32, target: u32| {
        Arc::new(WindowPlanSets {
            key: WindowPlanKey::new(dbnum, Path::new(file), base, target),
            regenerate: BTreeSet::new(),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            full_rebuild: None,
            unreadable: 0,
            dispositions: Vec::new(),
            inputs: None,
        })
    };
    let file_a = "project-a/ams8000_0001";
    let file_b = "project-b/ams8000_0001";
    let key = |file: &str, base: u32, target: u32| {
        WindowPlanKey::new(8000, Path::new(file), base, target)
    };
    let mut cache = WindowPlanCache::new();
    assert!(cache.insert(sets(8000, file_a, 10, 11)).is_empty());
    let replaced = cache.insert(sets(8000, file_a, 11, 12));
    assert_eq!(replaced.len(), 1, "同库同文件的新窗必须替换旧窗，且旧载荷交还给调用方在锁外释放");
    assert!(cache.get(&key(file_a, 10, 11)).is_none(), "旧窗不许留在缓存里，防止旧 DbSet/SourceIndex 句柄滞留");
    assert!(cache.get(&key(file_a, 11, 12)).is_some());

    // 同号跨项目副本的同一窗必须并存：文件身份进键，谁也不能把对方顶掉。
    assert!(cache.insert(sets(8000, file_b, 11, 12)).is_empty());
    assert!(cache.get(&key(file_a, 11, 12)).is_some());
    assert!(cache.get(&key(file_b, 11, 12)).is_some());
    for idx in 0..(WindowPlanCache::CAPACITY + 4) {
        let dbnum = 9000 + idx as u32;
        cache.insert(sets(dbnum, &format!("project-{dbnum}/ams{dbnum}_0001"), idx as u32, (idx + 1) as u32));
    }
    assert!(
        cache.len() <= WindowPlanCache::CAPACITY,
        "窗口计划缓存总条目数必须受 WindowPlanCache::CAPACITY={} 约束，实际 {}",
        WindowPlanCache::CAPACITY,
        cache.len()
    );
    cache.insert(sets(8100, file_a, 50, 51));
    let len_before = cache.len();
    assert_eq!(cache.insert(sets(8100, file_a, 50, 51)).len(), 1, "同键重插要替换旧载荷");
    assert_eq!(cache.len(), len_before);
}

#[test]
fn window_plan_cache_evicts_the_least_recently_used_window_not_the_smallest_session() {
    let key = |dbnum: u32, base: u32, target: u32| {
        WindowPlanKey::new(dbnum, Path::new(&format!("project/ams{dbnum}_0001")), base, target)
    };
    let sets = |dbnum: u32, base: u32, target: u32| {
        Arc::new(WindowPlanSets {
            key: key(dbnum, base, target),
            regenerate: BTreeSet::new(),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            full_rebuild: None,
            unreadable: 0,
            dispositions: Vec::new(),
            inputs: None,
        })
    };
    let mut cache = WindowPlanCache::new();
    assert!(cache.insert(sets(7009, 3, 4)).is_empty());
    for dbnum in 8000..8000 + WindowPlanCache::CAPACITY as u32 - 1 {
        assert!(cache.insert(sets(dbnum, 600, 601)).is_empty());
    }
    assert_eq!(cache.len(), WindowPlanCache::CAPACITY);
    assert!(cache.get(&key(7009, 3, 4)).is_some());
    assert_eq!(cache.insert(sets(9000, 700, 701)).len(), 1);
    assert!(
        cache.get(&key(7009, 3, 4)).is_some(),
        "a just-used window stays even though its session numbers are the smallest"
    );
    assert!(cache.get(&key(8000, 600, 601)).is_none(), "the least recently used window goes first");
    assert_eq!(cache.len(), WindowPlanCache::CAPACITY);
}

#[test]
fn shadowed_header_cache_hits_invalidates_and_preserves_deterministic_order() {
    use crate::e3d_direct::mdb_membership::{ CATA_STYP, DESI_STYP, MdbDatabase, MdbMembership, };
    use std::io::Write;
    use std::time::{Duration, SystemTime};

    fn write_synth_db(path: &Path, dbnum: u32, db_type: &str, sesno: u32, extra_pages: usize, mtime: SystemTime) {
        const WORDS_PER_PAGE: usize = 64;
        const PAGE_BYTES: usize = WORDS_PER_PAGE * 4;
        let mut pages = vec![vec![0u8; PAGE_BYTES]; 4 + extra_pages];
        let put = |page: &mut [u8], off: usize, v: u32| {
            page[off..off + 4].copy_from_slice(&v.to_be_bytes());
        };
        put(&mut pages[0], 0x04, 2);
        put(&mut pages[0], 0x08, dbnum);
        put(&mut pages[0], 0x20, e3d_attlib::db1_hash(db_type));
        put(&mut pages[0], 0x28, 1);
        put(&mut pages[0], 0x2C, 1);
        put(&mut pages[0], 0x30, 1);
        put(&mut pages[0], 0x34, WORDS_PER_PAGE as u32);
        put(&mut pages[0], 0x38, 1);
        put(&mut pages[1], 0x00, 3);
        put(&mut pages[1], 0x04, u32::MAX);
        put(&mut pages[1], 0x0C, sesno);
        put(&mut pages[1], 0x1C, 2);
        put(&mut pages[1], 0x20, 1);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut file = std::fs::File::create(path).unwrap();
        for page in &pages {
            file.write_all(page).unwrap();
        }
        file.flush().unwrap();
        file.set_modified(mtime).unwrap();
    }

    let tmp = tempfile::tempdir().unwrap();
    let mut clock = SystemTime::now();
    let primary_7000 = tmp.path().join("AMS").join("ams7000_0001");
    let shadow_acp_first = tmp.path().join("ACP").join("acp7000_0001");
    let shadow_acp_second = tmp.path().join("ACP").join("acp7000_0002");
    let shadow_wrong_dbnum = tmp.path().join("ACP").join("acp7999_0001");
    let shadow_wrong_type = tmp.path().join("SCB").join("scb7000_0001");
    let shadow_bad = tmp.path().join("ACP").join("bad_shadow");
    let primary_7001 = tmp.path().join("AMS").join("ams7001_0001");
    let shadow_7001_scb = tmp.path().join("SCB").join("scb7001_0001");
    write_synth_db(&primary_7000, 7000, "CATA", 10, 0, clock);
    write_synth_db(&shadow_acp_first, 7000, "CATA", 12, 0, clock);
    write_synth_db(&shadow_acp_second, 7000, "CATA", 11, 0, clock);
    write_synth_db(&shadow_wrong_dbnum, 7999, "CATA", 5, 0, clock);
    write_synth_db(&shadow_wrong_type, 7000, "DESI", 5, 0, clock);
    std::fs::write(&shadow_bad, b"not-a-db").unwrap();
    write_synth_db(&primary_7001, 7001, "DESI", 20, 0, clock);
    write_synth_db(&shadow_7001_scb, 7001, "DESI", 21, 0, clock);
    let (hdr1, hit1) = read_shadowed_header_cached_with_hit(&shadow_acp_first);
    assert!(!hit1);
    let hdr1 = hdr1.expect("valid header");
    assert_eq!(hdr1.dbnum, 7000);
    assert_eq!(hdr1.db_type, "CATA");
    assert_eq!(hdr1.latest_sesno(), 12);
    let (hdr2, hit2) = read_shadowed_header_cached_with_hit(&shadow_acp_first);
    assert!(hit2, "unchanged shadowed file must hit cache");
    let hdr2 = hdr2.unwrap();
    assert_eq!((hdr2.dbnum, hdr2.db_type.as_str(), hdr2.latest_sesno()), (7000, "CATA", 12));
    let (bad1, bad_hit1) = read_shadowed_header_cached_with_hit(&shadow_bad);
    assert!(!bad_hit1);
    assert!(bad1.is_none());
    let (bad2, bad_hit2) = read_shadowed_header_cached_with_hit(&shadow_bad);
    assert!(bad_hit2, "unchanged invalid shadowed file caches None");
    assert!(bad2.is_none());
    let unique_paths = vec![
        shadow_acp_first.clone(),
        shadow_acp_second.clone(),
        shadow_wrong_dbnum.clone(),
        shadow_wrong_type.clone(),
        shadow_bad.clone(),
        shadow_7001_scb.clone(),
    ];
    let headers = read_shadowed_headers_parallel(&unique_paths);
    assert_eq!(headers.len(), unique_paths.len());
    let membership = MdbMembership::test_with_databases(
        "AMS",
        "/ALL",
        vec![
            MdbDatabase {
                dbnum: 7000,
                styp: CATA_STYP,
                proj: 0,
                declared_project_code: None,
                name: "*AMS/7000".into(),
                path: Some(primary_7000.clone()),
                project: Some("AMS".into()),
                shadowed: vec![
                    shadow_wrong_dbnum.clone(),
                    shadow_wrong_type.clone(),
                    shadow_bad.clone(),
                    shadow_acp_first.clone(),
                    shadow_acp_second.clone(),
                    shadow_acp_first.clone(),
                ],
            },
            MdbDatabase {
                dbnum: 7001,
                styp: DESI_STYP,
                proj: 0,
                declared_project_code: None,
                name: "*AMS/7001".into(),
                path: Some(primary_7001.clone()),
                project: Some("AMS".into()),
                shadowed: vec![shadow_7001_scb.clone()],
            },
        ],
    );
    let mut project_files = HashMap::from([
        (
            project_db_key("AMS", 7000),
            ProjectDbFile { db_type: "CATA".into(), project: "AMS".into(), path: primary_7000.clone(), },
        ),
        (
            project_db_key("AMS", 7001),
            ProjectDbFile { db_type: "DESI".into(), project: "AMS".into(), path: primary_7001.clone(), },
        ),
    ]);
    merge_shadowed_project_files(&mut project_files, &membership, &headers, |p| {
        let s = p.to_string_lossy();
        if s.contains("ACP") {
            Some("ACP".into())
        } else if s.contains("SCB") {
            Some("SCB".into())
        } else if s.contains("AMS") {
            Some("AMS".into())
        } else {
            None
        }
    });
    assert_eq!(
        project_files.get(&project_db_key("ACP", 7000)),
        Some(&ProjectDbFile { db_type: "CATA".into(), project: "ACP".into(), path: shadow_acp_first.clone(), }),
        "first matching shadowed file in item.shadowed order must win"
    );
    assert!(
        project_files.get(&project_db_key("SCB", 7000)).is_none(),
        "shadowed file with mismatched db_type must be ignored"
    );
    assert_eq!(
        project_files.get(&project_db_key("SCB", 7001)),
        Some(&ProjectDbFile { db_type: "DESI".into(), project: "SCB".into(), path: shadow_7001_scb.clone(), })
    );
    clock += Duration::from_secs(2);
    write_synth_db(&shadow_acp_first, 7000, "CATA", 13, 1, clock);
    let (hdr3, hit3) = read_shadowed_header_cached_with_hit(&shadow_acp_first);
    assert!(!hit3, "len change must invalidate shadowed header cache");
    assert_eq!(hdr3.unwrap().latest_sesno(), 13);
    assert!(read_shadowed_header_cached_with_hit(&shadow_acp_first).1);
    clock += Duration::from_secs(2);
    write_synth_db(&shadow_acp_first, 7000, "DESI", 14, 1, clock);
    let (hdr4, hit4) = read_shadowed_header_cached_with_hit(&shadow_acp_first);
    assert!(!hit4, "mtime change must invalidate shadowed header cache");
    let hdr4 = hdr4.unwrap();
    assert_eq!(hdr4.db_type, "DESI");
    assert_eq!(hdr4.latest_sesno(), 14);
    assert!(read_shadowed_header_cached_with_hit(&shadow_acp_first).1);

    // Deleting file removes stale cache entry.
    std::fs::remove_file(&shadow_acp_first).unwrap();
    let (hdr5, hit5) = read_shadowed_header_cached_with_hit(&shadow_acp_first);
    assert!(!hit5);
    assert!(hdr5.is_none());
    assert!(SHADOWED_HEADER_CACHE.get(&shadow_acp_first).is_none());
    for path in unique_paths {
        SHADOWED_HEADER_CACHE.remove(&path);
    }
}

#[test]
fn initialization_target_planner_matches_service_hash_and_invalidates_on_dependency_change() {
    use aios_e3d_record::frozen_source::FrozenSource;
    let pack =
        e3d_io::schema::SchemaPack::open_version(&e3d_io::bundled_schema_root(), "e3d31").expect("bundled e3d31 schema");
    let template_dir = pack.attlib().expect("bundled attlib").parent().expect("template dir").to_path_buf();
    let schema = Arc::new(DirectSchema::open(&template_dir).expect("open bundled template dir"));
    let desi_source = FrozenSource::synthetic(r"C:\fixture\ams7997_0001", 7997, "DESI", 74);
    let desi_token = desi_source.commit_token_json().unwrap();
    let cata_source = FrozenSource::synthetic(r"C:\fixture\ams7000_0001", 7000, "CATA", 12);
    let cata_token = cata_source.commit_token_json().unwrap();
    let dict_source = FrozenSource::synthetic(r"C:\fixture\ams5100_0001", 5100, "DICT", 0);
    let dict_token = dict_source.commit_token_json().unwrap();
    let files = HashMap::from([
        (7997, ("DESI".to_string(), "AMS".to_string(), desi_source.path().to_path_buf())),
        (7000, ("CATA".to_string(), "AMS".to_string(), cata_source.path().to_path_buf())),
        (5100, ("DICT".to_string(), "AMS".to_string(), dict_source.path().to_path_buf())),
    ]);
    let base_pins = vec![
        DbPin { dbnum: 7997, db_type: "DESI".into(), file: desi_source.path().to_path_buf(), sesno: None, },
        DbPin { dbnum: 5100, db_type: "DICT".into(), file: dict_source.path().to_path_buf(), sesno: None, },
    ];
    let dependencies = vec![cata_token.clone(), dict_token.clone()];
    let mut verified_map = HashMap::new();
    for (token, frozen) in [
        (&desi_token, &desi_source),
        (&cata_token, &cata_source),
        (&dict_token, &dict_source),
    ] {
        let digest = hex::encode(Sha256::digest(frozen.commit_token_json().unwrap().as_bytes()));
        verified_map.insert(token.clone(), (frozen.clone(), digest));
    }
    let mut service = E3dModelService {
        schema,
        pins: base_pins.clone(),
        locator: InMemoryCataLocator::from_parts(HashMap::new(), files.clone()),
        project_files: Arc::new(HashMap::new()),
        mdb_dbnums: None,
        dependency_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
        peer_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
        mesh_dir: std::env::temp_dir(),
        generation_identity: None,
        frozen_file_digests: BTreeMap::new(),
        uda: None,
    };
    E3dModelService::apply_frozen_source_pin(&mut service, &desi_source).unwrap();
    let service = E3dModelService::apply_initialization_dependencies(
        service,
        &desi_source,
        &desi_token,
        &dependencies,
        &verified_map,
    )
    .unwrap();
    let service_hash = service.initialization_target_hash(7997, 74).unwrap();
    let planner = InitializationTargetPlanner::from_parts(
        base_pins.clone(),
        InMemoryCataLocator::from_parts(HashMap::new(), files.clone()),
        &template_dir,
        &dependencies,
        &HashMap::new(),
    )
    .unwrap();
    let planner_hash = planner.target_hash(&desi_source, &desi_token).unwrap();
    assert_eq!(
        planner_hash, service_hash,
        "lightweight planner must match E3dModelService::initialization_target_hash bit-for-bit"
    );
    let cata_v2 = FrozenSource::synthetic(r"C:\fixture\ams7000_0001", 7000, "CATA", 13);
    let cata_v2_token = cata_v2.commit_token_json().unwrap();
    let planner_cata_v2 = InitializationTargetPlanner::from_parts(
        base_pins.clone(),
        InMemoryCataLocator::from_parts(HashMap::new(), files.clone()),
        &template_dir,
        &[cata_v2_token, dict_token],
        &HashMap::new(),
    )
    .unwrap();
    assert_ne!(
        planner_cata_v2.target_hash(&desi_source, &desi_token).unwrap(),
        service_hash,
        "CATA dependency change must invalidate initialization_target_hash"
    );
    let planner_dict_v2 = InitializationTargetPlanner::from_parts(
        base_pins,
        InMemoryCataLocator::from_parts(HashMap::new(), files),
        &template_dir,
        &[cata_token],
        &HashMap::from([(5100, "dict-identity-v2".to_string())]),
    )
    .unwrap();
    assert_ne!(
        planner_dict_v2.target_hash(&desi_source, &desi_token).unwrap(),
        service_hash,
        "DICT identity change must invalidate initialization_target_hash"
    );
}

#[test]
fn dependency_sessions_match_current_detects_moved_or_unreadable_catalogue() {
    let sessions: DependencySessions = Arc::new(std::sync::Mutex::new(BTreeMap::from([
        ((8000, 5052), 192),
        ((8000, 7000), 274),
    ])));
    assert!(dependency_sessions_match_current(
        &sessions,
        |target, dep| match (target, dep) {
            (8000, 5052) => Some(192),
            (8000, 7000) => Some(274),
            _ => None,
        }
    ));
    assert!(
        !dependency_sessions_match_current(&sessions, |target, dep| match (target, dep) {
            (8000, 5052) => Some(193),
            (8000, 7000) => Some(274),
            _ => None,
        }),
        "CATA 5052 前移 192->193 必须把缓存 DbSet 判过期"
    );
    assert!(
        !dependency_sessions_match_current(&sessions, |target, dep| match (target, dep) {
            (8000, 5052) => None,
            (8000, 7000) => Some(274),
            _ => None,
        }),
        "依赖目录库不可读时不能继续复用旧缓存"
    );
    let empty: DependencySessions = Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    assert!(dependency_sessions_match_current(&empty, |_, _| None));
}

#[test]
fn dbnum_lru_remove_key_and_forget_where_evict_stale_catalogue_entries_only() {
    let mut lru: DbnumLru<DependencySessions> = DbnumLru::new();
    let deps_8000: DependencySessions = Arc::new(std::sync::Mutex::new(BTreeMap::from([((8000, 5052), 192)])));
    let deps_7998: DependencySessions = Arc::new(std::sync::Mutex::new(BTreeMap::from([((7998, 7000), 274)])));
    let key_8000 = (8000, 1174, "ams8000_0001".to_string());
    let key_7998 = (7998, 661, "ams7998_0001".to_string());
    lru.insert(key_8000.clone(), deps_8000, 0);
    lru.insert(key_7998.clone(), deps_7998, 0);
    let stale = BTreeSet::from([5052]);
    let evicted = lru.forget_where(|deps| dependency_sessions_reference_any(deps, &stale));
    assert_eq!(evicted.len(), 1);
    assert!(lru.get_touch(&key_8000).is_none(), "引用 5052 的 8000 缓存应被逐出");
    assert!(lru.get_touch(&key_7998).is_some(), "未引用 5052 的 7998 缓存应保留");
    assert!(lru.remove_key(&key_7998).is_some());
    assert!(lru.remove_key(&key_7998).is_none());
    assert_eq!(lru.dbnum_count(), 0);
}

#[test]
fn peer_sessions_match_current_detects_moved_or_unreadable_peer_desi() {
    let peers = BTreeMap::from([(250132, 41), (250110, 36)]);
    assert!(peer_sessions_match_current(&peers, |peer| match peer {
        250132 => Some(41),
        250110 => Some(36),
        _ => None,
    }));
    assert!(
        !peer_sessions_match_current(&peers, |peer| match peer {
            250132 => Some(42),
            250110 => Some(36),
            _ => None,
        }),
        "对等管道库 250132 前移 41->42 必须把支撑库 250104 缓存 DbSet 判过期"
    );
    assert!(
        !peer_sessions_match_current(&peers, |peer| match peer {
            250132 => None,
            250110 => Some(36),
            _ => None,
        }),
        "对等设计库不可读时不能继续复用旧缓存"
    );
    assert!(peer_sessions_match_current(&BTreeMap::new(), |_| None));
}

#[test]
fn dbnum_lru_forget_where_evicts_entries_referencing_moved_peer_desi() {
    let mut lru: DbnumLru<PeerSessions> = DbnumLru::new();
    let peers_250104: PeerSessions = Arc::new(BTreeMap::from([(250132, 41)]));
    let peers_250102: PeerSessions = Arc::new(BTreeMap::from([(250110, 36)]));
    let key_250104 = (250104, 15, "aps250104_0001".to_string());
    let key_250102 = (250102, 16, "aps250102_0001".to_string());
    lru.insert(key_250104.clone(), peers_250104, 0);
    lru.insert(key_250102.clone(), peers_250102, 0);
    let evicted = lru.forget_where(|peers| peers.contains_key(&250132));
    assert_eq!(evicted.len(), 1);
    assert!(lru.get_touch(&key_250104).is_none(), "预开过 250132 的 250104 缓存应被逐出");
    assert!(lru.get_touch(&key_250102).is_some(), "未预开 250132 的 250102 缓存应保留");
}

#[test]
fn lookup_current_cached_evicts_stale_entry_without_holding_lock_or_self_deadlocking() {
    let cache = std::sync::Mutex::new(DbnumLru::<String>::new());
    let key = (7997, 517, "ams7997_0001".to_string());
    cache.lock().unwrap().insert(key.clone(), "cached-input".to_string(), 0);
    let kept = lookup_current_cached(&cache, &key, |value| {
        assert_eq!(value, "cached-input");
        assert!(cache.try_lock().is_ok(), "freshness check must run without holding GENERATION_INPUT_CACHE mutex");
        true
    });
    assert_eq!(kept.as_deref(), Some("cached-input"));
    assert_eq!(cache.lock().unwrap().dbnum_count(), 1);
    let evicted = lookup_current_cached(&cache, &key, |_| {
        assert!(cache.try_lock().is_ok(), "stale freshness check must not hold cache mutex before eviction");
        false
    });
    assert!(evicted.is_none());
    assert_eq!(cache.lock().unwrap().dbnum_count(), 0, "stale entry must be evicted without self-deadlocking");
}

#[test]
fn generate_refs_never_discards_fresh_memory_snapshots_as_cached() {
    let source = service_source();
    let body = generate_refs_body(&source);
    assert!(
        body.contains("publication.projection_complete = memory_snapshots.is_none()"),
        "persist_memory_batch 交付的现算 memory_snapshots 不得因同会话 ModelTarget 相等而被 cached 分支静默丢弃"
    );
}

#[test]
fn scan_index_cached_reuses_pinned_session_after_append_and_invalidates_on_replace() {
    use e3d_attlib::db1_hash;
    use e3d_io::record::descriptor::DescriptorValue;
    use e3d_io::record::template::TemplateProvider;
    use e3d_io::record::text::TextFormat;
    use e3d_io::write::record::pack_offset;
    use e3d_io::write::{ElementWrite, RecordDraft, SessionRequest, write_element_session};

    const SOURCE_DB: u32 = 8000;
    const PAGE_WORDS: usize = 1024;
    const PAGE_BYTES: usize = PAGE_WORDS * 4;
    let rref = |n: u32| RefNo::new(SOURCE_DB | (1 << 13), n);
    let put = |page: &mut [u8], offset: usize, value: u32| {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let binaries = e3d_io::bundled_schema_root().join("e3d31/binaries");
    let mut provider =
        TemplateProvider::open(binaries.join("desvir.dat"), Some(db1_hash("DESI"))).expect("DESI template");
    let seed_draft = |provider: &mut TemplateProvider, n: u32, pos_x: f64| {
        let template = provider.template_for(db1_hash("EQUI")).unwrap().unwrap();
        let mut draft = RecordDraft::from_template(rref(n), RefNo::new(0, 0), template).unwrap();
        draft
            .set_attribute(template, db1_hash("POS"), &DescriptorValue::RealArray(vec![pos_x, 0.0, 0.0]), TextFormat::Detect)
            .unwrap();
        draft
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let db_file = dir.path().join("ams8000_0001");
    let draft = seed_draft(&mut provider, 10, 100.0);
    let mut pages = vec![vec![0u8; PAGE_BYTES]; 4];
    for (offset, value) in [
        (0x08, SOURCE_DB),
        (0x20, db1_hash("DESI")),
        (0x28, 1),
        (0x2c, 1),
        (0x30, 1),
        (0x34, PAGE_WORDS as u32),
        (0x38, rref(10).word0),
        (0x3c, rref(10).word1),
        (0x154, 1),
    ] {
        put(&mut pages[0], offset, value);
    }
    for (offset, value) in [
        (0, 3),
        (4, u32::MAX),
        (0x0c, 1),
        (0x10, u32::MAX),
        (0x14, 3),
        (0x18, 1),
        (0x1c, 2),
        (0x20, 1),
    ] {
        put(&mut pages[1], offset, value);
    }
    let free = PAGE_WORDS - 7 - 4;
    for (i, value) in [5, 13_387_743, 0, 2, 2, 0, free as u32]
        .into_iter()
        .enumerate()
    {
        put(&mut pages[2], i * 4, value);
    }
    put(&mut pages[3], 0, 7);
    let placed = draft.encode(3, 10, 1);
    pages[3][40..40 + placed.bytes.len()].copy_from_slice(&placed.bytes);
    for (j, value) in [placed.refno.word0, placed.refno.word1, 3, pack_offset(10, 1)]
        .into_iter()
        .enumerate()
    {
        put(&mut pages[2], (7 + j) * 4, value);
    }
    let session1_bytes = pages.concat();
    std::fs::write(&db_file, &session1_bytes).expect("write session 1");
    let idx1_initial = scan_index_cached(&db_file, Some(1)).expect("scan sesno 1");
    assert!(idx1_initial.owners.contains_key(&(rref(10).word0, rref(10).word1)));
    let draft2 = seed_draft(&mut provider, 11, 200.0);
    write_element_session(
        &db_file,
        &SessionRequest { user: "TEST", comment: "append-s2", clock: None, },
        &[ElementWrite::Insert(draft2)],
        &[],
    )
    .expect("write session 2");
    let idx1_after_append = scan_index_cached(&db_file, Some(1)).expect("cached sesno 1");
    assert!(Arc::ptr_eq(&idx1_after_append.owners, &idx1_initial.owners), "追加会话 2 后查询固定历史会话 1 应直接复用缓存的 SourceIndex Arc");
    assert_eq!(idx1_after_append.owners, idx1_initial.owners);
    let replacement = dir.path().join("ams8000_0001.tmp");
    std::fs::write(&replacement, &session1_bytes).expect("write replacement");
    std::fs::rename(&replacement, &db_file).expect("replace file");
    let idx1_after_replace = scan_index_cached(&db_file, Some(1)).expect("rescan after replace");
    assert!(!Arc::ptr_eq(&idx1_after_replace.owners, &idx1_initial.owners), "文件被截断或替换后查询固定会话必须失效重扫");
    assert_eq!(idx1_after_replace.owners, idx1_initial.owners);
}

#[test]
fn rigid_motion_falls_back_to_regen_when_root_carries_3d_lines() {
    use crate::model_domain::generation_root::refno_from_e3d;
    use crate::model_domain::rigid_motion::TransformAnchor;
    use crate::fast_model::e3d_mesh_store::LineKind;
    use crate::fast_model::e3d_model_service::RigidMotionUnit;
    use crate::fast_model::model_memory_store::ProjectedLine;

    let pack = e3d_io::schema::SchemaPack::open_version(&e3d_io::bundled_schema_root(), "e3d31")
        .expect("bundled e3d31 schema");
    let template_dir = pack
        .attlib()
        .expect("bundled attlib")
        .parent()
        .expect("template dir")
        .to_path_buf();
    let schema = Arc::new(DirectSchema::open(&template_dir).expect("open bundled template dir"));
    let mesh_dir = unit_publish_mesh_dir();
    let db_path = mesh_dir.join("fixture_7997.db");
    let service = E3dModelService {
        schema,
        pins: vec![DbPin {
            dbnum: 7997,
            db_type: "DESI".into(),
            file: db_path.clone(),
            sesno: Some(42),
        }],
        locator: InMemoryCataLocator::from_parts(HashMap::new(), HashMap::new()),
        project_files: Arc::new(HashMap::new()),
        mdb_dbnums: None,
        dependency_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
        peer_sessions: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
        mesh_dir: mesh_dir.clone(),
        generation_identity: None,
        frozen_file_digests: BTreeMap::from([
            ((7997, 41), "design@41".into()),
            ((7997, 42), "design@42".into()),
        ]),
        uda: None,
    };
    let mut deps_41 = DependencySessions::default();
    let target_41 = service.model_target(7997, 41, &deps_41).unwrap();
    let _ = &mut deps_41;

    let store = ModelMemoryStore::default();
    let line_root = RefNo::new(24384, 100);
    let solid_root = RefNo::new(24384, 200);
    std::fs::write(mesh_dir.join("fixture_box.mesh"), b"fixture").unwrap();

    let solid_only_geom = ProjectedGeometry {
        record_id: "box_200".into(),
        geometry_id: GeometryId::Element {
            refno: solid_root.to_string(),
        },
        source_refno: solid_root,
        dbnum: 7997,
        source_sesno: 41,
        noun: "EQUI".into(),
        mesh_id: "fixture_box".into(),
        world_transform: DMat4::IDENTITY,
        world_bounds: [[0.0, 0.0, 0.0], [1.0, 2.0, 3.0]],
        ancestors: vec![packed_refno(solid_root)],
        shape: ProjectedShape::Baked,
        tube: None,
    };
    let (solid_hash, solid_count) = manifest_hash(std::slice::from_ref(&solid_only_geom)).unwrap();

    let mut line_geom = solid_only_geom.clone();
    line_geom.record_id = "box_100".into();
    line_geom.geometry_id = GeometryId::Element {
        refno: line_root.to_string(),
    };
    line_geom.source_refno = line_root;
    line_geom.ancestors = vec![packed_refno(line_root)];
    let (line_geom_hash, line_geom_count) =
        manifest_hash(std::slice::from_ref(&line_geom)).unwrap();

    let baked_line = ProjectedLine {
        record_id: format!("mark_{}_{}", line_root.word0, line_root.word1),
        root: line_root,
        source_refno: line_root,
        dbnum: 7997,
        source_sesno: 41,
        noun: "AIDLIN".into(),
        name: None,
        kind: LineKind::DraftingAid,
        line_id: "line_fixture".into(),
        segment_offset: 0,
        segment_count: 1,
        world_bounds: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0]],
        ancestors: vec![packed_refno(line_root)],
    };

    store.commit(
        ProjectionScope::Current,
        vec![
            ProjectionCommit {
                upserts: vec![line_geom],
                lines: Some(vec![baked_line]),
                receipt: Some((
                    line_root,
                    RootReceipt {
                        source_sesno: 41,
                        model_target: Some(target_41.clone()),
                        manifest_hash: line_geom_hash,
                        geometry_count: line_geom_count,
                        published_line_count: 1,
                        published_via: "regen".into(),
                        room: None,
                    },
                )),
                ..ProjectionCommit::default()
            },
            ProjectionCommit {
                upserts: vec![solid_only_geom.clone()],
                receipt: Some((
                    solid_root,
                    RootReceipt {
                        source_sesno: 41,
                        model_target: Some(target_41),
                        manifest_hash: solid_hash,
                        geometry_count: solid_count,
                        published_line_count: 0,
                        published_via: "regen".into(),
                        room: None,
                    },
                )),
                ..ProjectionCommit::default()
            },
        ],
    );

    let shift = DMat4::from_translation(glam::DVec3::new(100.0, 0.0, 0.0));
    let units = vec![
        RigidMotionUnit {
            root_refno: line_root.to_string(),
            source_start_sesno: 41,
            anchors: vec![TransformAnchor {
                refno: refno_from_e3d(line_root),
                delta: shift,
            }],
        },
        RigidMotionUnit {
            root_refno: solid_root.to_string(),
            source_start_sesno: 41,
            anchors: vec![TransformAnchor {
                refno: refno_from_e3d(solid_root),
                delta: shift,
            }],
        },
    ];

    let report = service
        .republish_roots_by_rigid_motion_on(
            &store,
            7997,
            42,
            &units,
            &mut crate::fast_model::durable_root_hydrate::HydratedBatch::unarmed(),
            |commits| {
                store.commit(ProjectionScope::Current, commits);
                Ok(())
            },
        )
        .expect("republish_roots_by_rigid_motion_on");

    assert_eq!(report.completed, vec![solid_root.to_string()]);
    assert_eq!(report.fallbacks.len(), 1);
    assert_eq!(report.fallbacks[0].0, line_root.to_string());
    assert!(
        report.fallbacks[0].1.contains("3D lines"),
        "unexpected fallback reason: {}",
        report.fallbacks[0].1
    );
    let receipt = store.receipt(ProjectionScope::Current, line_root).unwrap();
    assert_eq!(receipt.published_line_count, 1);
    assert_eq!(receipt.source_sesno, 41);

    let hydrated_root = RefNo::new(24384, 300);
    let mut hydrated_geom = solid_only_geom.clone();
    hydrated_geom.record_id = "box_300".into();
    hydrated_geom.geometry_id = GeometryId::Element {
        refno: hydrated_root.to_string(),
    };
    hydrated_geom.source_refno = hydrated_root;
    hydrated_geom.ancestors = vec![packed_refno(hydrated_root)];
    let (hydrated_hash, hydrated_count) =
        manifest_hash(std::slice::from_ref(&hydrated_geom)).unwrap();
    let stale_line = ProjectedLine {
        record_id: format!("stale_mark_{}_{}", hydrated_root.word0, hydrated_root.word1),
        root: hydrated_root,
        source_refno: hydrated_root,
        dbnum: 7997,
        source_sesno: 41,
        noun: "AIDLIN".into(),
        name: None,
        kind: LineKind::DraftingAid,
        line_id: "line_stale_fixture".into(),
        segment_offset: 0,
        segment_count: 1,
        world_bounds: [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
        ancestors: vec![packed_refno(hydrated_root)],
    };
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![hydrated_geom.clone()],
            lines: Some(vec![stale_line]),
            receipt: Some((
                hydrated_root,
                RootReceipt {
                    source_sesno: 41,
                    model_target: None,
                    manifest_hash: hydrated_hash.clone(),
                    geometry_count: hydrated_count,
                    published_line_count: 1,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..ProjectionCommit::default()
        }],
    );
    store.invalidate_receipts_of_dbnum(ProjectionScope::Current, 7997);
    store.restore_root(
        hydrated_root,
        vec![hydrated_geom.clone()],
        RootReceipt {
            source_sesno: 41,
            model_target: None,
            manifest_hash: hydrated_hash,
            geometry_count: hydrated_count,
            published_line_count: 2,
            published_via: crate::fast_model::durable_root_hydrate::HYDRATED_VIA.into(),
            room: None,
        },
        store.commit_epoch(hydrated_root.dbno()),
    );
    assert!(
        store
            .lines_of_exact_root_opt(ProjectionScope::Current, hydrated_root)
            .is_none(),
        "restore_root must clear stale line_roots_committed from invalidated session"
    );
    assert!(
        store
            .lines_of_root(ProjectionScope::Current, hydrated_root)
            .is_empty(),
        "restore_root must clear stale lines_by_root from invalidated session"
    );
    let partial_line = ProjectedLine {
        record_id: format!("partial_mark_{}_{}", hydrated_root.word0, hydrated_root.word1),
        root: hydrated_root,
        source_refno: hydrated_root,
        dbnum: 7997,
        source_sesno: 41,
        noun: "AIDLIN".into(),
        name: None,
        kind: LineKind::DraftingAid,
        line_id: "line_partial_fixture".into(),
        segment_offset: 0,
        segment_count: 1,
        world_bounds: [[0.0, 0.0, 0.0], [5.0, 0.0, 0.0]],
        ancestors: vec![packed_refno(hydrated_root)],
    };
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![hydrated_geom],
            line_removals: vec!["cl_box_300".into()],
            line_upserts: vec![partial_line],
            receipt: Some((
                hydrated_root,
                RootReceipt {
                    source_sesno: 41,
                    model_target: None,
                    manifest_hash: String::new(),
                    geometry_count: 0,
                    published_line_count: 0,
                    published_via: "unit".into(),
                    room: None,
                },
            )),
            scope: CommitScope::Partial,
            ..ProjectionCommit::default()
        }],
    );
    assert!(
        store
            .lines_of_exact_root_opt(ProjectionScope::Current, hydrated_root)
            .is_none(),
        "partial commit must not promote unhydrated root into line_roots_committed"
    );
    assert!(
        store
            .lines_of_root(ProjectionScope::Current, hydrated_root)
            .is_empty(),
        "partial commit must not insert partial lines for unhydrated line-bearing root"
    );
    assert_eq!(
        store
            .receipt(ProjectionScope::Current, hydrated_root)
            .unwrap()
            .published_line_count,
        2
    );
    let hydrated_unit = RigidMotionUnit {
        root_refno: hydrated_root.to_string(),
        source_start_sesno: 41,
        anchors: vec![TransformAnchor {
            refno: refno_from_e3d(hydrated_root),
            delta: shift,
        }],
    };
    let hydrated_report = service
        .republish_roots_by_rigid_motion_on(
            &store,
            7997,
            42,
            &[hydrated_unit],
            &mut crate::fast_model::durable_root_hydrate::HydratedBatch::unarmed(),
            |commits| {
                store.commit(ProjectionScope::Current, commits);
                Ok(())
            },
        )
        .expect("hydrated partial rigid motion check");

    assert!(hydrated_report.completed.is_empty());
    assert_eq!(hydrated_report.fallbacks.len(), 1);
    assert_eq!(hydrated_report.fallbacks[0].0, hydrated_root.to_string());
    assert!(hydrated_report.fallbacks[0].1.contains("3D lines"));

    let unit_report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        42,
        &[UnitPublishUnit {
            root_refno: hydrated_root.to_string(),
            source_start_sesno: 41,
            no_model_only: false,
        }],
        &mut crate::fast_model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, _, _| {
            Ok(UnitDelta {
                line_removals: vec!["cl_box_300".into()],
                ..UnitDelta::default()
            })
        },
        |commits| {
            store.commit(ProjectionScope::Current, commits);
            Ok(())
        },
    )
    .expect("unhydrated line-touching unit delta fallback");
    assert!(unit_report.completed.is_empty());
    assert_eq!(unit_report.fallbacks.len(), 1);
    assert!(
        unit_report.fallbacks[0].1.contains("unhydrated durable 3D line"),
        "{:?}",
        unit_report.fallbacks
    );

    let no_model_report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        42,
        &[UnitPublishUnit {
            root_refno: hydrated_root.to_string(),
            source_start_sesno: 41,
            no_model_only: true,
        }],
        &mut crate::fast_model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, _, _| Ok(UnitDelta::default()),
        |commits| {
            store.commit(ProjectionScope::Current, commits);
            Ok(())
        },
    )
    .expect("no_model_only on unhydrated line root succeeds");
    assert_eq!(no_model_report.completed, vec![hydrated_root.to_string()]);
    assert_eq!(
        store
            .receipt(ProjectionScope::Current, hydrated_root)
            .unwrap()
            .published_line_count,
        2
    );
    let _ = std::fs::remove_dir_all(&mesh_dir);
}
