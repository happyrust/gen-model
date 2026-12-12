use super::*;
use super::super::*;

#[test]
fn panel_signature_covers_exactly_the_subtree_and_moves_with_any_location() {
    let (index, root) = signature_index_fixture();
    let ctx = PanelSignatureIndex::from_index(&index);
    let (subtree, sig) = ctx.subtree_with_signature(root).expect("fixture 子树必须出签名");
    assert_eq!(subtree, BTreeSet::from([(1, 10), (1, 11), (1, 12)]), "子树 = 根 + 两个成员，根外孤儿不进来");
    assert_eq!(ctx.subtree_with_signature(root).unwrap().1, sig, "同一索引同一签名");
    let mut moved = index.locations.as_ref().clone();
    *moved.get_mut(&(1, 11)).unwrap() = (999, 0);
    let ctx2 = PanelSignatureIndex { locations: Arc::new(moved), children: ctx.children.clone(), };
    assert_ne!(ctx2.subtree_with_signature(root).unwrap().1, sig, "子树元素改位置必须让签名变");
    let mut unrelated = index.locations.as_ref().clone();
    *unrelated.get_mut(&(9, 9)).unwrap() = (999, 0);
    let ctx3 = PanelSignatureIndex { locations: Arc::new(unrelated), children: ctx.children, };
    assert_eq!(ctx3.subtree_with_signature(root).unwrap().1, sig, "根外元素改位置不得影响面板签名");
}

#[test]
fn panel_signature_refuses_a_missing_location_and_formats_the_input() {
    let (index, root) = signature_index_fixture();
    let mut locations = index.locations.as_ref().clone();
    locations.remove(&(1, 12));
    let ctx = PanelSignatureIndex {
        locations: Arc::new(locations),
        children: PanelSignatureIndex::from_index(&index).children,
    };
    assert!(ctx.subtree_with_signature(root).is_none(), "子树元素缺位置 = 索引损坏口径，不给签名退回全失效");
    assert_eq!(panel_signature_input("th", "ss"), "panelsig-v1:th:ss", "键的三段组装固定，写读两侧才配得平");
}

#[test]
fn build_set_opens_its_databases_on_the_dedicated_pool() {
    let source = concat!(include_str!("../../service.rs"), "\n", include_str!("../window_plan.rs"), "\n", include_str!("../input_cache.rs"), "\n", include_str!("../delta_publish.rs"));
    let body = source
        .split_once("pub fn build_set(")
        .expect("build_set 未找到")
        .1.split_once("pub(crate) fn build_topology_set(").expect("build_set 之后应当是 build_topology_set").0;
    let par_iter = body.find("into_par_iter()").expect("开库仍是并发的");
    let install = body.find("shadowed_header_pool().install(").expect("开库必须包在专用池的 install 里");
    assert!(install < par_iter, "专用池的 install 要在 into_par_iter 之前: {body}");
    assert_eq!(body.matches("shadowed_header_pool().install(").count(), 1, "一处就够，重复包一层只是多一次上下文切换: {body}");
}

/// GitHub #159：成员问不出会话时不许只交 `None` 了事——现场看见的「这个库没参与反查」
/// 说不出原因。告警走 `warn_design_member_session_once`（`log::warn!` + `eprintln!` 双打，
/// 按 `(dbnum, 文件)` 去重）。
#[test]
fn an_unreadable_design_member_is_named_in_the_console() {
    let source = concat!(include_str!("../../service.rs"), "\n", include_str!("../window_plan.rs"), "\n", include_str!("../input_cache.rs"), "\n", include_str!("../delta_publish.rs"));
    let body = source
        .split_once("fn design_members(")
        .expect("design_members 未找到")
        .1
        .split_once("/// `design_members` 里某个成员问不出会话时的告警")
        .expect("design_members 边界").0;
    assert!(!body.contains("session(pin).ok()"), "读失败不许被 .ok() 直接吞掉: {body}");
    assert!(body.contains("warn_design_member_session_once("), "读失败要点名: {body}");
    assert!(body.contains("resolved.ok()"), "仍然交 None 给调用方（反查按文件最新自己开）: {body}");
    let warn = source
        .split_once("fn warn_design_member_session_once(")
        .expect("告警函数未找到")
        .1
        .split_once("\n}\n")
        .expect("函数以 } 收口").0;
    assert!(warn.contains("log::warn!"), "{warn}");
    assert!(warn.contains("eprintln!"), "只有 log 的话现场控制台看不见: {warn}");
    assert!(warn.contains("path_key("), "去重键要用字面归一的 path_key（Windows 大小写不敏感）: {warn}");
}

/// 超过上限时最久没被生成用到的库整份出，**命中也刷新**；0 = 不限；`forget_dbnum` 不计入逐出数；
#[test]
fn the_generation_input_cache_keeps_at_most_n_dbnums_and_evicts_the_least_recently_used() {
    let key = |dbnum: u32, sesno: u32| (dbnum, sesno, format!("id-{dbnum}"));
    let mut cache: DbnumLru<&'static str> = DbnumLru::new();
    assert!(cache.insert(key(7997, 1), "7997@1", 0).is_empty());
    assert!(cache.insert(key(8000, 1), "8000@1", 0).is_empty());
    assert!(cache.insert(key(1112, 1), "1112@1", 0).is_empty());
    assert_eq!(cache.dbnum_count(), 3);
    assert_eq!(cache.evicted_dbnums, 0);
    assert_eq!(cache.insert(key(7997, 2), "7997@2", 0), vec!["7997@1"]);
    assert_eq!(cache.dbnum_count(), 3);
    assert_eq!(cache.evicted_dbnums, 0);
    assert_eq!(cache.get_touch(&key(7997, 1)), None, "旧 sesno 的键已不在");

    // 命中刷新：8000 最旧 → 摸一下 8000，最旧变成 1112。
    assert_eq!(cache.get_touch(&key(8000, 1)), Some("8000@1"));
    assert_eq!(cache.insert(key(7998, 1), "7998@1", 3), vec!["1112@1"]);
    assert_eq!(cache.dbnum_count(), 3);
    assert_eq!(cache.evicted_dbnums, 1);
    assert_eq!(cache.get_touch(&key(1112, 1)), None);

    // 上限收到 1：留刚进的那一份，其余按序出（7997@2 比 8000@1 更旧——8000 被摸过）。
    let displaced = cache.insert(key(5052, 1), "5052@1", 1);
    assert_eq!(displaced.len(), 3, "{displaced:?}");
    assert!(displaced.contains(&"7997@2") && displaced.contains(&"8000@1") && displaced.contains(&"7998@1"));
    assert_eq!(cache.dbnum_count(), 1);
    assert_eq!(cache.evicted_dbnums, 4);
    assert_eq!(cache.get_touch(&key(5052, 1)), Some("5052@1"));
    assert!(cache.insert(key(6000, 1), "6000@1", 2).is_empty());
    assert_eq!(cache.get_touch(&key(5052, 1)), Some("5052@1"));
    assert_eq!(cache.insert(key(6001, 1), "6001@1", 2), vec!["6000@1"]);
    assert_eq!(cache.evicted_dbnums, 5);
    assert_eq!(cache.forget_dbnum(5052), vec!["5052@1"]);
    assert_eq!(cache.forget_dbnum(5052), Vec::<&str>::new());
    assert_eq!(cache.dbnum_count(), 1);
    assert_eq!(cache.evicted_dbnums, 5);
    let ticks: Vec<(u32, u64)> = cache.iter().map(|(key, _, tick)| (key.0, tick)).collect();
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].0, 6001);
    assert!(cache.insert(key(6002, 1), "6002@1", 0).is_empty());
    let mut released = cache.forget_all();
    released.sort_unstable();
    assert_eq!(released, vec!["6001@1", "6002@1"]);
    assert_eq!(cache.dbnum_count(), 0);
    assert_eq!(cache.evicted_dbnums, 5);
    assert!(cache.forget_all().is_empty());
    assert!(cache.insert(key(6001, 2), "6001@2", 1).is_empty());
    assert_eq!(cache.get_touch(&key(6001, 2)), Some("6001@2"));
}

#[test]
fn a_f32_renders_with_only_the_digits_it_actually_has() {
    assert_eq!(f32_value(0.1).to_string(), "0.1");
    assert_eq!(json!(0.1_f32).to_string(), "0.10000000149011612");
    assert_eq!(f32_value(1.0).to_string(), "1.0");
    assert_eq!(f32_values([0.1_f32, -2.5, 0.0]).to_string(), "[0.1,-2.5,0.0]");
    for value in [0.1_f32, -12345.678, 1.0e-7, f32::MAX, f32::MIN_POSITIVE] {
        let rendered = f32_value(value).to_string();
        assert_eq!(rendered.parse::<f64>().expect("finite") as f32, value, "{rendered} 必须往返回同一个 f32");
    }
    assert_eq!(f32_value(f32::NAN).to_string(), "null");
    assert_eq!(f32_value(f32::INFINITY).to_string(), "null");
}

#[test]
fn persist_report_merge_keeps_failed_root_identity() {
    let root = RefNo::new(23399, 13);
    let mut total = E3dPersistReport::default();
    total.merge_counts(E3dPersistReport {
        failed: 3,
        failed_roots: vec![(root, "three geometry incidents".into())],
        ..Default::default()
    });
    assert_eq!(total.failed, 3);
    assert_eq!(total.failed_roots, vec![(root, "three geometry incidents".into())]);
}

#[test]
fn only_a_root_with_nothing_to_lose_publishes_a_partial_manifest() {
    assert_eq!(incomplete_root_policy(false, false), IncompleteRoot::Publish);
    // A receipt, geometry rows, or both — all of them can lose something.
    assert_eq!(incomplete_root_policy(true, false), IncompleteRoot::Discard);
    assert_eq!(incomplete_root_policy(false, true), IncompleteRoot::Discard);
    assert_eq!(incomplete_root_policy(true, true), IncompleteRoot::Discard);
}

/// （`memory_generation_reads_only_the_e3d_source_projection` 钉的正是这条）。
#[test]
fn the_producer_bakes_every_survivor_and_leaves_the_verdict_to_the_consumer() {
    let source = service_source();
    let worker = source
        .split_once("fn spawn_generation_worker(")
        .expect("generation worker")
        .1
        .split_once("\n}\n")
        .expect("generation worker end").0;
    assert!(!worker.contains("IncompleteRoot"), "发布状态在消费端，生产端判不了这根丢不丢");
    assert!(production_half(&source).contains("if incomplete == IncompleteRoot::Discard {"), "丢弃不完整候选只能发生在拿得到发布回执的那一侧");
}

#[test]
fn an_invalid_implied_tube_survives_projection_for_the_ui() {
    let root = RefNo::new(24383, 100);
    let branch = RefNo::new(24383, 73948);
    let owners = BTreeMap::from([((root.word0, root.word1), root), ((branch.word0, branch.word1), root),]);
    let mut tube = baked_tube(branch, 0, "diagnostic_tube");
    tube.is_invalid_tubi = true;
    let (commit, _) = project_geometry_delta(7997, 42, vec![tube], Vec::new(), None, &owners, None).expect("project invalid tube");
    assert!(commit.upserts[0].tube.as_ref().unwrap().invalid);
}

/// 任务 2.3 / R6.15：共用的 bake + project 与它取代的 Legacy 组合
/// `project_geometry_delta(…, bake_elements(…, None), [], None, …)` 产出逐位相同的记录与计数，
#[test]
fn project_historical_records_matches_the_legacy_bake_then_project() {
    let (elements, owners) = historical_fixture();
    let legacy_dir = tempfile::tempdir().unwrap();
    let (legacy, legacy_report) = project_geometry_delta(
        24383,
        7,
        bake_elements(elements, legacy_dir.path(), None).unwrap(),
        Vec::new(),
        None,
        &owners,
        None,
    )
    .unwrap();
    let shared_dir = tempfile::tempdir().unwrap();
    let shared = project_historical_records(24383, 7, historical_fixture().0, &owners, shared_dir.path(), None).unwrap();
    assert_eq!(shared.records(), legacy.upserts.as_slice());
    assert_eq!(shared.commit.tube_branch_resets, legacy.tube_branch_resets);
    assert!(shared.commit.removals.is_empty() && shared.commit.receipt.is_none());
    assert_eq!(shared.report.upserted, legacy_report.upserted);
    assert_eq!(shared.report.mesh_ids, legacy_report.mesh_ids);
    assert_eq!(shared.report.baked_instances, legacy_report.baked_instances);
    let flag = std::sync::atomic::AtomicBool::new(false);
    let with_flag = project_historical_records(24383, 7, historical_fixture().0, &owners, shared_dir.path(), Some(&flag))
    .unwrap();
    assert_eq!(with_flag.into_records(), legacy.upserts);
}

#[test]
fn project_historical_records_stops_before_baking_once_cancelled() {
    let (elements, owners) = historical_fixture();
    let dir = tempfile::tempdir().unwrap();
    let flag = std::sync::atomic::AtomicBool::new(true);
    let error = project_historical_records(24383, 7, elements, &owners, dir.path(), Some(&flag)).unwrap_err();
    assert!(error.downcast_ref::<HistoricalProjectionCancelled>().is_some(), "{error:#}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// B/T2：bake 时房间判定看到的这件几何（`baked_room_input`）与它随后变成的投影记录（`project_geometry_delta`）
/// 与库上 `tubi_relate` 行回读（实例变换单位阵）算出的边也对不上（2026-09-17 修）。
#[test]
fn bake_time_room_input_matches_the_projected_record() {
    use crate::room::model::RoomInput;
    let root = RefNo::new(24383, 100);
    let branch = RefNo::new(24383, 73948);
    let equi = RefNo::new(24383, 200);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((branch.word0, branch.word1), root),
        ((equi.word0, equi.word1), root),
    ]);
    let world = DMat4::from_scale_rotation_translation(
        glam::DVec3::new(1.0, 1.0, 1.0),
        glam::DQuat::from_rotation_z(0.7),
        glam::DVec3::new(10.0, 20.0, 30.0),
    );
    let local = DMat4::from_scale(glam::DVec3::new(100.0, 100.0, 3000.0));
    let primitive = e3d_model::primitive_instance::PrimitiveInstance {
        key: e3d_model::primitive_instance::PrimitiveMeshKey::CylinderV3 { segments: 32 },
        local_transform: local,
    };
    let mut baked = baked_element(equi, "baked-mesh");
    baked.world = world;
    baked.world_bounds = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    let mut canonical = baked_element(equi, "canonical-mesh");
    canonical.world = world;
    canonical.primitive_instance = Some(primitive.clone());
    canonical.local_bounds = Some([[0.0; 3], [1.0; 3]]);
    let mut tube = baked_tube(branch, 3, "tube-mesh");
    tube.world = world;
    tube.primitive_instance = Some(primitive.clone());
    tube.local_bounds = Some([[0.0; 3], [1.0; 3]]);
    for element in [baked, canonical, tube] {
        let shape = format!("{:?}", element.geometry_id);
        let placed_once = if element.primitive_instance.is_some() {
            world * local
        } else {
            world
        };
        let input = baked_room_input(
            &element.geometry_id,
            element.primitive_instance.as_ref(),
            element.world,
            element.world_bounds,
            &element.mesh_id,
        )
        .expect("bake-time room input");
        let (commit, _) =
            project_geometry_delta(24383, 42, vec![element], Vec::new(), None, &owners, None).expect("project");
        let record = &commit.upserts[0];
        assert_eq!(input.element(), record.element(), "{shape}");
        assert_eq!(input.label(), record.label(), "{shape}");
        assert_eq!(input.world_bounds(), record.world_bounds());
        assert_eq!(input.mesh_id(), record.mesh_id());
        assert_eq!(input.mesh_to_world().to_cols_array(), record.mesh_to_world().to_cols_array(), "「网格 → 世界」同一条公式: {shape}");
        for (got, want) in record
            .mesh_to_world()
            .to_cols_array()
            .into_iter()
            .zip(placed_once.to_cols_array())
        {
            assert!((got - want).abs() <= 1e-3 * (1.0 + want.abs()), "本地摆放只乘一次（标准管身的已折进存下的世界变换）: {shape}");
        }
    }
}

/// B/T2 + T5 端到端（真几何、不连库）：一块 1000³ 的面板，两件 cube——完全在内的与跨在 x=1000 那一面上的；
/// 变成的投影记录经 flush 路（`edges_for_record` 回读盘上 `.mesh`）算出的边**逐字相同**；`bake_snapshot`
/// 把全部构件与收拢后的边装进 `room`。算不出（面板网格缺）= 这件几何 `Err`、文案带「room membership」
#[test]
fn baking_computes_the_same_room_edges_the_flush_would_and_fails_the_root_when_it_cannot() {
    use crate::room::model::{ RoomInput, RoomPanelMap, RoomPanels, box_mesh_for_test, };
    use crate::room::resident::{ MeshCache, ResidentForm, ResidentManifest, ResidentRoomModel, };
    let dir = tempfile::tempdir().unwrap();
    let mesh_dir = dir.path().to_path_buf();
    box_mesh_for_test(glam::Vec3::ZERO, glam::Vec3::splat(1000.)).ser_to_file(&mesh_dir.join("panel.mesh")).unwrap();
    let panel_refno = RefNo::new(7000, 1);
    let panel: RefnoEnum = crate::model_domain::generation_root::refno_from_e3d(panel_refno);
    let calculator = |panel_mesh: &str| {
        let map = RoomPanelMap {
            rooms: vec![RoomPanels { room: "7000_2".into(), room_num: "R1".into(), panels: vec![panel], }],
            all_panels: std::collections::HashSet::from([panel]),
        };
        let panel_record = ProjectedGeometry {
            record_id: "7000_1".into(),
            geometry_id: GeometryId::Element { refno: "7000/1".into(), },
            source_refno: panel_refno,
            dbnum: 7000,
            source_sesno: 1,
            noun: "PANE".into(),
            mesh_id: panel_mesh.into(),
            world_transform: DMat4::IDENTITY,
            world_bounds: [[0.; 3], [1000.; 3]],
            ancestors: vec![],
            shape: ProjectedShape::Baked,
            tube: None,
        };
        let model = Arc::new(ResidentRoomModel::from_projection(
            ResidentManifest { form: ResidentForm::Latest, key: format!("fixture-{panel_mesh}"), },
            vec![],
            map,
            &[panel_record],
            Arc::<MeshCache>::default(),
        ));
        crate::room::model::MemoryRoomCalculator::new(model, mesh_dir.clone())
            .expect("calculator")
    };
    let element_at = |seq: u32, center: glam::DVec3| {
        let world = DMat4::from_translation(center) * DMat4::from_rotation_z(0.31);
        let local = e3d_model::csg::Manifold::cube(200.0, 200.0, 200.0, true);
        let parts = vec![local.transform(&dmat4_to_affine4x3(world))];
        GeneratedElement {
            geometry_id: GeometryId::Element { refno: format!("8000/{seq}"), },
            refno: RefNo::new(8000, seq),
            noun: "EQUI".into(),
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
    };
    let rooms = calculator("panel");
    let inside = bake_element(element_at(10, glam::DVec3::new(500., 500., 500.)), &mesh_dir, Some(&rooms))
    .expect("bake inside");
    assert_eq!(inside.room_edges.len(), 1, "完全在内：一条边");
    assert_eq!(inside.room_edges[0].member.inside_count, 8);
    let straddling = bake_element(element_at(20, glam::DVec3::new(1000., 500., 500.)), &mesh_dir, Some(&rooms))
    .expect("bake straddling");
    assert_eq!(straddling.room_edges.len(), 1, "跨在面板边上：点检查判进");
    assert!(straddling.room_edges[0].member.inside_count < 8);
    let outside = bake_element(element_at(30, glam::DVec3::new(3000., 500., 500.)), &mesh_dir, Some(&rooms))
    .expect("bake outside");
    assert!(outside.room_edges.is_empty(), "盒都不交：没有边");

    // flush 路：同一件几何折成投影记录、回读盘上 .mesh 取点 → 边逐字相同。
    let root = RefNo::new(8000, 1);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((8000, 10), root),
        ((8000, 20), root),
        ((8000, 30), root),
    ]);
    for baked in [&inside, &straddling, &outside] {
        // 克隆换掉了票据，所以先等原票据：flush 路要从盘上回读这份 .mesh。
        crate::model::mesh_store::await_mesh_tickets(std::iter::once(&baked.mesh_write)).expect("mesh durable");
        let expected = baked.room_edges.clone();
        let clone = BakedElement {
            geometry_id: baked.geometry_id.clone(),
            refno: baked.refno,
            noun: baked.noun.clone(),
            is_invalid_tubi: baked.is_invalid_tubi,
            world: baked.world,
            primitive_instance: baked.primitive_instance.clone(),
            mesh_id: baked.mesh_id.clone(),
            mesh_write: crate::model::mesh_store::MeshTicket::resolved(MeshWrite::Reused),
            mesh_triangles: baked.mesh_triangles,
            world_bounds: baked.world_bounds,
            local_bounds: baked.local_bounds,
            room_edges: Vec::new(),
        };
        let (commit, _) = project_geometry_delta(8000, 1, vec![clone], Vec::new(), None, &owners, None).expect("project");
        let record = &commit.upserts[0];
        let from_flush = rooms.calculate_for_root(std::slice::from_ref(record)).unwrap();
        assert_eq!(
            crate::room::model::merge_root_edges(expected),
            from_flush,
            "bake 时的边 == flush 回读算的边: {}",
            record.label()
        );
    }

    let snapshot = bake_snapshot(
        GeneratedSnapshot {
            elements: vec![
                element_at(10, glam::DVec3::new(500., 500., 500.)),
                element_at(30, glam::DVec3::new(3000., 500., 500.)),
            ],
            owners: Arc::new(owners.clone()),
            report: Report::default(),
            visited: Vec::new(),
            point_sets: Vec::new(),
            marks: Vec::new(),
        },
        &mesh_dir,
        Some(&rooms),
    )
    .expect("bake snapshot");
    let room = snapshot.room.expect("带计算器就有随根的边");
    assert_eq!(room.generation, rooms.resident_generation());
    assert_eq!(room.elements, vec!["8000_10".to_string(), "8000_30".to_string()]);
    assert_eq!(room.edges.len(), 1);
    assert!(
        bake_snapshot(
            GeneratedSnapshot {
                elements: vec![element_at(10, glam::DVec3::new(500., 500., 500.))],
                owners: Arc::new(owners),
                report: Report::default(),
                visited: Vec::new(),
                point_sets: Vec::new(),
                marks: Vec::new(),
            },
            &mesh_dir,
            None,
        )
        .unwrap().room.is_none(),
        "没给计算器 → 不带边，flush 现算"
    );

    // 算不出 = Err（D2）：面板网格缺、构件盒又与它相交 → 这件几何 Err，文案带「room membership」。
    let broken = calculator("missing-panel-mesh");
    let error = bake_element(element_at(40, glam::DVec3::new(500., 500., 500.)), &mesh_dir, Some(&broken))
    .err().expect("面板网格缺就算不出");
    let text = format!("{error:#}");
    assert!(
        text.contains("room membership of 8000_40 could not be computed")
            && text.contains("room panel mesh incomplete"),
        "{text}"
    );
}

/// `slice.failures`、不 `slice.push`、不发布（`BestEffortFallback`）；`Required` 才整批上抛。
#[test]
fn a_root_whose_rooms_cannot_be_computed_is_a_dead_letter_and_never_published() {
    let source = service_source().leak();
    let produce = source.split_once("pub(crate) async fn produce_slices(").expect("produce_slices").1;
    let produce = &produce[..produce.find("pub async fn persist_memory_batch(").expect("consumer follows")];
    let dead_letter = produce
        .find("Err(error) if !matches!(failure_policy, GeometryFailurePolicy::Required) => {").expect("非 Required 的 Err 臂");
    let arm = &produce[dead_letter..];
    let arm = &arm[..arm.find("Err(error) => {").expect("Required 臂紧随")];
    assert!(
        arm.contains("slice.failures.push((root, format!(\"{error:#}\")));")
            && !arm.contains("slice.push("),
        "bake Err = 这一根的死信，不进切片、不发布: {arm}"
    );
    let worker = source.split_once("fn spawn_generation_worker(").expect("worker").1;
    assert!(worker.contains("queue.store(slot, outcome);"), "worker 把 bake 的成败原样交给消费侧");
}

/// 构件与收拢后的边装成 `BakedSnapshot::room`，`persist_memory_batch` 把它挂到 `project_geometry_delta` 折出来的
/// 回执上；刚体前移（`published_via = "transform"`）与单元级局部发布（`"unit"`）的回执 `room: None`——它们没有整根
#[test]
fn carried_room_edges_ride_only_on_the_regen_receipt() {
    let source = service_source().leak();
    fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
        let body = source.split_once(start).expect("函数头").1;
        let end = body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("函数总有结尾");
        &body[..end]
    }
    let bake = function_body(source, "fn bake_snapshot(");
    assert!(
        bake.contains("carry_root_edges(")
            && bake.contains("rooms.resident_generation(),")
            && bake.contains("geometry_source_refno(&element.geometry_id)"),
        "bake_snapshot 用那台计算器的代号、这一根全部构件装随根的边: {bake}"
    );
    let consumer = source.split_once("pub async fn persist_memory_batch(").expect("整根重生成的发布段").1;
    let attach = consumer.find("receipt.room = carried_room;").expect("挂到回执上");
    let project = consumer.find("project_geometry_delta(").expect("折投影记录");
    assert!(project < attach, "先折回执再挂边");
    assert!(consumer[..attach].contains("let carried_room = snapshot.room;"), "边从 BakedSnapshot 上取");
    for (path, marker) in [
        ("刚体前移", "published_via: \"transform\".into(),"),
        ("单元级发布", "published_via: \"unit\".into(),"),
    ] {
        let at = source
            .find(marker)
            .unwrap_or_else(|| panic!("{path} 的回执"));
        let after = &source[at + marker.len()..];
        let next = after.trim_start();
        assert!(
            next.starts_with("room: None,"),
            "{path} 的回执 room 必须是 None（没有整根的边，flush 现算）: {}",
            &after[..after.len().min(80)]
        );
    }
    assert_eq!(source.matches("receipt.room = carried_room;").count(), 1, "只有整根重生成这一处挂边");
}

/// 的点翻面）；输入配方只有 `baked_room_input` 一处，且与 `project_geometry_delta` 折投影记录用的
/// 同三个函数（`geometry_source_refno` / `geometry_record_id` / `persisted_world_transform`）；
#[test]
fn bake_computes_room_edges_from_the_mesh_it_is_about_to_write() {
    // 生产段到内联的 `#[cfg(test)] mod tests {` 为止（1043 行那处 `#[path = …]` 只是外置测试声明，不截）。
    let source = service_source().leak();
    fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
        let body = source.split_once(start).expect("函数头").1;
        let end = body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("函数总有结尾");
        &body[..end]
    }
    let bake = function_body(source, "fn bake_element(");
    let edges = bake.find(".edges_for_record(&input, || {").expect("逐元素判定走 edges_for_record");
    assert!(bake[edges..].contains("world_points_of(&mesh, input.mesh_to_world)"), "取点用手上就要写盘的那份 `mesh`: {bake}");
    assert!(
        !bake.contains("world_mesh.vertices") && !bake.contains("world_points_of(&world_mesh"),
        "不许拿 f64 折出来的 world_mesh 取点: {bake}"
    );
    assert!(
        bake.contains("baked_room_input(") && bake.contains("room_edges,"),
        "输入配方只有 baked_room_input 一处、结果挂到 BakedElement.room_edges: {bake}"
    );
    assert!(
        bake.contains("room membership of {} could not be computed"),
        "失败文案与 flush 时 room_stage 同族、带「room membership」（D2）: {bake}"
    );
    let recipe = function_body(source, "fn baked_room_input(");
    let projection = function_body(source, "fn project_geometry_delta(");
    for shared in [
        "geometry_source_refno(",
        "geometry_record_id(",
        "persisted_world_transform(",
    ] {
        assert!(recipe.contains(shared) && projection.contains(shared), "bake 输入与投影记录共用 {shared}");
    }
    assert!(
        recipe.contains("projected_mesh_to_world(")
            && projection.contains("world_bounds: element.world_bounds,"),
        "「网格 → 世界」经 model::projected_mesh_to_world；世界盒同一份"
    );
    for (function, carries) in [
        ("async fn produce_slices(", "rooms.clone(),"),
        ("fn spawn_generation_worker(", "bake_snapshot(snapshot, &mesh_dir, rooms.as_deref())"),
        ("fn bake_snapshot(", "bake_elements(snapshot.elements, mesh_dir, rooms)"),
        ("fn bake_elements(", "bake_element(element, mesh_dir, rooms)"),
    ] {
        let body = function_body(source, function);
        assert!(body.contains(carries), "{function} 把冻好的计算器往下传: {body}");
        assert!(!body.contains("frozen_room_calculator()"), "{function} 不许自己冻计算器（一任务一台）");
    }
}

#[test]
fn the_generation_service_never_reaches_for_a_database() {
    let source = service_source();
    let production = production_half(&source);
    for forbidden in [
        "SUL_DB",
        "surrealdb",
        "type::thing",
        "UPSERT",
        "INSERT RELATION",
        "BEGIN TRANSACTION",
        "publication_transaction",
        "gen_root",
        "inst_relate",
        "tubi_relate",
    ] {
        assert!(!production.contains(forbidden), "生成入口不许认识数据库，却出现了 {forbidden}");
    }
}

#[test]
fn baked_persistence_keeps_independent_parts_in_local_coordinates() {
    let world = DMat4::from_translation(glam::DVec3::new(100.0, 200.0, 300.0));
    let local_left = e3d_model::csg::Manifold::cube(20.0, 20.0, 20.0, true);
    let local_right = e3d_model::csg::Manifold::cube(20.0, 20.0, 20.0, true).transform(
        &dmat4_to_affine4x3(DMat4::from_translation(glam::DVec3::new(10.0, 0.0, 0.0))),
    );
    let parts = vec![local_left.transform(&dmat4_to_affine4x3(world)), local_right.transform(&dmat4_to_affine4x3(world)),];
    let element = GeneratedElement {
        geometry_id: GeometryId::Element { refno: "1/2".into(), },
        refno: RefNo::new(1, 2),
        noun: "HELE".into(),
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
    };
    let mesh = local_generated_mesh(&element);
    assert_eq!(mesh.indices.len() / 3, 24, "must not boolean-union the parts");
    let bounds = mesh.aabb.expect("local baked mesh must have bounds");
    assert_eq!([bounds.mins.x, bounds.mins.y, bounds.mins.z], [-10.0; 3]);
    assert_eq!([bounds.maxs.x, bounds.maxs.y, bounds.maxs.z], [20.0, 10.0, 10.0]);
}

#[test]
fn pure_translation_keeps_baked_catalogue_mesh_id() {
    fn element_at(translation: glam::DVec3) -> GeneratedElement {
        let world = DMat4::from_translation(translation) * DMat4::from_rotation_z(30_f64.to_radians());
        let local = e3d_model::csg::Manifold::cube(20.0, 20.0, 20.0, true);
        let parts = vec![local.transform(&dmat4_to_affine4x3(world))];
        GeneratedElement {
            geometry_id: GeometryId::Element { refno: "1/2".into(), },
            refno: RefNo::new(1, 2),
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

    let before = local_generated_mesh(&element_at(glam::DVec3::new(-2685.11, -8478.79, 334.34)));
    let after = local_generated_mesh(&element_at(glam::DVec3::new(-2685.11, -8478.79, 659.34)));
    assert_eq!(baked_mesh_id(&before), baked_mesh_id(&after));
}

#[test]
fn snapped_local_vertices_keep_aabb_in_sync() {
    fn element_at(translation: glam::DVec3, degrees: f64) -> GeneratedElement {
        let world =
            DMat4::from_translation(translation) * DMat4::from_rotation_z(degrees.to_radians());
        let local = e3d_model::csg::Manifold::cube(20.0, 20.0, 20.0, false);
        // 元件部件在世界坐标里求值。transform 是延迟的，会和逆矩阵合成后作用在原始顶点上，
        // 留不下本地化残差；warp 逐点算出 f64 世界坐标，才和生产路径一致。
        let parts = vec![
            local.warp(|x, y, z| world.transform_point3(glam::DVec3::new(x, y, z)).to_array()),
        ];
        GeneratedElement {
            geometry_id: GeometryId::Element {
                refno: "1/2".into(),
            },
            refno: RefNo::new(1, 2),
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

    let mut residues = 0usize;
    for degrees in [17.0, 30.0, 45.0, 60.0, 73.0] {
        for translation in [
            glam::DVec3::new(-2685.11, -8478.79, 334.34),
            glam::DVec3::new(-2685.11, -8478.79, 659.34),
            glam::DVec3::new(12345.67, -23456.78, 3141.59),
            glam::DVec3::new(-777.77, 9876.54, -2222.22),
            glam::DVec3::new(23400.0, 18765.43, 12.5),
        ] {
            let element = element_at(translation, degrees);
            let unsnapped = aios_mesh_tessellate::manifold_csg::manifolds_to_transformed_plant_mesh(
                element.parts.as_deref().expect("parts"),
                element.world.inverse(),
            );
            residues += unsnapped
                .vertices
                .iter()
                .flat_map(|vertex| vertex.to_array())
                .filter(|value| *value != 0.0 && value.abs() < 1e-10)
                .count();

            let mesh = local_generated_mesh(&element);
            let aabb = mesh.aabb.expect("local baked mesh must have bounds");
            let expected = aios_mesh_tessellate::mesh_primitives::compute_aabb(&mesh.vertices)
                .expect("vertices");
            let got = [
                aabb.mins.x,
                aabb.mins.y,
                aabb.mins.z,
                aabb.maxs.x,
                aabb.maxs.y,
                aabb.maxs.z,
            ]
            .map(f32::to_bits);
            let want = [
                expected.mins.x,
                expected.mins.y,
                expected.mins.z,
                expected.maxs.x,
                expected.maxs.y,
                expected.maxs.z,
            ]
            .map(f32::to_bits);
            assert_eq!(
                got, want,
                "aabb must match the stored vertices at {translation:?} rotated {degrees} deg"
            );
        }
    }
    assert!(
        residues > 0,
        "fixture must leave sub-1e-10 localisation residue for the snap to remove"
    );
}

#[test]
fn every_incomplete_increment_bucket_blocks_publication() {
    let incident = e3d_model::pipeline::Incident { refno: "1/2".into(), noun: "TEST".into(), detail: "fixture".into(), };
    let mut report = IncrementReport::default();
    report.regen_failed.push(incident.clone());
    report.derived_failed.push(incident.clone());
    report.unresolved.push(incident.clone());
    report.derived_stale_unreadable.push(incident);
    assert_eq!(increment_failure_count(&report), 4);
}

#[test]
fn a_reprojected_root_resets_its_branch_tubes_and_drops_stale_geometry() {
    let store = ModelMemoryStore::default();
    let root = RefNo::new(24383, 100);
    let branch = RefNo::new(24383, 73948);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((branch.word0, branch.word1), root),
        ((24383, 5), root),
        ((24383, 6), root),
    ]);
    let (first, _) = project_geometry_delta(
        7997,
        42,
        vec![
            baked_element(RefNo::new(24383, 5), "mesh_five"),
            baked_element(RefNo::new(24383, 6), "mesh_six"),
            baked_tube(branch, 0, "mesh_tube_a"),
        ],
        Vec::new(),
        None,
        &owners,
        None,
    )
    .expect("first projection");
    store.commit(ProjectionScope::Current, vec![first]);
    assert_eq!(store.geometry_ids_of_root(ProjectionScope::Current, 7997, root).len(), 3);
    let stale = store
        .geometry_ids_of_root(ProjectionScope::Current, 7997, root)
        .into_iter()
        .filter(|geometry_id| {
            matches!(geometry_id, GeometryId::Element { refno } if refno.contains("/6"))
        })
        .collect::<Vec<_>>();
    let (second, report) = project_geometry_delta(
        7997,
        43,
        vec![baked_element(RefNo::new(24383, 5), "mesh_five"), baked_tube(branch, 1, "mesh_tube_b"),],
        stale,
        None,
        &owners,
        None,
    )
    .expect("second projection");
    assert_eq!((report.upserted, report.removed), (2, 1));
    assert_eq!(second.tube_branch_resets, vec![branch], "碰过的分支要整段重置，而不是逐段增删");
    store.commit(ProjectionScope::Current, vec![second]);
    let records = store.records_of_root(ProjectionScope::Current, root);
    let mut meshes = records
        .iter()
        .map(|record| record.mesh_id.as_str())
        .collect::<Vec<_>>();
    meshes.sort_unstable();
    assert_eq!(meshes, vec!["mesh_five", "mesh_tube_b"]);
    assert!(
        records
            .iter()
            .all(|record| record.ancestors.contains(&packed_refno(root))),
        "每条记录都要带着到根的祖先链，按根查才捞得回来"
    );
    assert_eq!(store.published_sesno(ProjectionScope::Current, 7997), Some(43));
}

#[test]
fn the_unit_gate_sorts_replays_and_baseline_mismatches_before_anything_is_produced() {
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let replayed = RefNo::new(24383, 100); // 回执已在 T = 43
    let drifted = RefNo::new(24383, 200); // 回执在 44：比基线 S = 42 新又不在 T（被别的路径推过了头）
    let incomplete = RefNo::new(24383, 300); // 回执数与记录数对不上
    let failing = RefNo::new(24383, 400); // 停在 S，但生产方报错
    let behind = RefNo::new(24383, 500); // 回执停在 41（S 之前）：未触根，过闸、叫生产方
    seed_complete_root(&store, &mesh_dir, replayed, 43);
    seed_complete_root(&store, &mesh_dir, drifted, 44);
    seed_complete_root(&store, &mesh_dir, incomplete, 42);
    seed_complete_root(&store, &mesh_dir, failing, 42);
    seed_complete_root(&store, &mesh_dir, behind, 41);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            receipt: Some((
                incomplete,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: "counts-do-not-match".into(),
                    geometry_count: 99,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..ProjectionCommit::default()
        }],
    );
    let roots = [replayed, drifted, incomplete, failing, behind];
    let before = roots.map(|root| store.root_snapshot(ProjectionScope::Current, root));
    let mut units = roots
        .iter()
        .map(|root| UnitPublishUnit {
            root_refno: root.to_string(),
            source_start_sesno: 42,
            no_model_only: false,
        })
        .collect::<Vec<_>>();
    units.push(UnitPublishUnit { root_refno: "not-a-refno".into(), source_start_sesno: 42, no_model_only: false, });
    let mut produced = Vec::new();
    let mut published = 0;
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        &units,
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, root, _| {
            produced.push(root);
            anyhow::bail!("execute_plan: regen_failed for {root}")
        },
        |_| {
            published += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.replayed, vec![replayed.to_string()]);
    assert_eq!(report.completed, Vec::<String>::new());
    let reasons = report.fallbacks.into_iter().collect::<BTreeMap<_, _>>();
    let drifted_reason = &reasons[&drifted.to_string()];
    assert!(
        drifted_reason.contains("receipt at sesno 44")
            && drifted_reason.contains("baseline 42")
            && drifted_reason.contains("target 43")
            && drifted_reason.contains("falling back to regen"),
        "{drifted_reason}"
    );
    assert_eq!(reasons[&incomplete.to_string()], "projection incomplete");
    assert!(reasons[&failing.to_string()].contains("regen_failed"));
    assert!(reasons[&behind.to_string()].contains("regen_failed"), "停在基线之前的根过了闸，轮到生产方说话");
    assert!(reasons["not-a-refno"].contains("unparsable root"));
    assert_eq!(produced, vec![failing, behind], "只有过了闸的根才会叫生产方；重放、比基线新、残缺的一件几何都不求");
    assert_eq!(published, 0, "没有一根走到发布");
    for (root, snapshot) in roots.into_iter().zip(before) {
        assert_eq!(store.root_snapshot(ProjectionScope::Current, root), snapshot, "{root}: 没发布的根投影一字不动");
    }
}

#[test]
fn a_unit_root_on_its_baseline_publishes_a_partial_commit_and_replays_idempotently() {
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let root = RefNo::new(24383, 100);
    let owners = seed_complete_root(&store, &mesh_dir, root, 42);
    let unit = UnitPublishUnit { root_refno: root.to_string(), source_start_sesno: 42, no_model_only: false, };
    let stamped = std::cell::RefCell::new(Vec::new());
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, produced_root, old_receipt| {
            assert_eq!(produced_root, root);
            assert_eq!(old_receipt.source_sesno, 42, "生产方拿到的是 S 上的旧回执");
            let (delta, _) = project_geometry_delta(
                7997,
                43,
                vec![baked_element(RefNo::new(24383, 106), "mesh_six_rebuilt")],
                vec![GeometryId::Element { refno: RefNo::new(24383, 107).to_string(), }],
                None,
                &owners,
                None,
            )?;
            Ok(UnitDelta {
                tube_branch_resets: delta.tube_branch_resets,
                removals: delta.removals,
                upserts: delta.upserts,
                ..UnitDelta::default()
            })
        },
        |commits| {
            assert_eq!(commits.len(), 1);
            let commit = &commits[0];
            assert_eq!(commit.scope, CommitScope::Partial, "局部提交必须自报 Partial（D2）");
            let (_, placeholder) = commit.receipt.as_ref().expect("局部提交也盖章");
            assert_eq!(placeholder.source_sesno, 43);
            assert_eq!(placeholder.published_via, "unit");
            assert!(placeholder.manifest_hash.is_empty() && placeholder.geometry_count == 0, "执行体不自己算章，两格留给存储在写锁里盖（D5）");
            stamped.borrow_mut().extend(store.try_commit_current(commits));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.completed, vec![root.to_string()]);
    assert!(report.replayed.is_empty() && report.fallbacks.is_empty());
    let records = store.records_of_root(ProjectionScope::Current, root);
    let mut meshes = records
        .iter()
        .map(|record| record.mesh_id.as_str())
        .collect::<Vec<_>>();
    meshes.sort_unstable();
    assert_eq!(meshes, vec!["mesh_five", "mesh_six_rebuilt"], "106 换了、107 没了、105 还在");
    let untouched = records
        .iter()
        .find(|record| record.mesh_id == "mesh_five")
        .unwrap();
    assert_eq!(untouched.source_sesno, 42, "没点名的那件停在旧会话上——D3 放宽 `<=` 接的就是它");
    let receipt = store.receipt(ProjectionScope::Current, root).expect("receipt");
    assert_eq!((receipt.source_sesno, receipt.published_via.as_str()), (43, "unit"));
    assert_eq!((receipt.manifest_hash.clone(), receipt.geometry_count), manifest_hash(&records).unwrap(), "章是存储按提交之后的整根盖的");
    assert_eq!(stamped.borrow().as_slice(), &[(root, receipt.clone())]);
    assert!(store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir), "局部提交之后这根仍是完整的：数对得上、mesh 都在");
    let before = store.root_snapshot(ProjectionScope::Current, root);
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, _, _| panic!("重放不该再要产出"),
        |_| panic!("重放不该再发布"),
    )
    .unwrap();
    assert_eq!(report.replayed, vec![root.to_string()]);
    assert!(report.completed.is_empty() && report.fallbacks.is_empty());
    assert_eq!(store.root_snapshot(ProjectionScope::Current, root), before, "A4：第二次提交投影一字不动");
}

#[test]
fn a_no_model_only_root_publishes_an_empty_partial_that_only_advances_the_receipt() {
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let root = RefNo::new(24383, 800);
    seed_complete_root(&store, &mesh_dir, root, 42);
    let receipt_at_s = store.receipt(ProjectionScope::Current, root).unwrap();
    let records_at_s = store.records_of_root(ProjectionScope::Current, root);
    assert_eq!(records_at_s.len(), 3);

    // 不带提示：空 delta 不许当「没变」发。
    let unhinted = UnitPublishUnit { root_refno: root.to_string(), source_start_sesno: 42, no_model_only: false, };
    let before = store.root_snapshot(ProjectionScope::Current, root);
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unhinted),
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, _, _| Ok(UnitDelta::default()),
        |_| panic!("空 delta 没有 no_model_only 提示不该发布"),
    )
    .unwrap();
    assert!(report.completed.is_empty() && report.receipt_only.is_empty());
    assert_eq!(report.fallbacks.len(), 1);
    let reason = &report.fallbacks[0].1;
    assert!(reason.contains("not planned as no_model_only") && reason.contains("falling back to regen"), "{reason}");
    assert_eq!(store.root_snapshot(ProjectionScope::Current, root), before);

    // 带提示：空 Partial 发出去，只推回执。
    let hinted = UnitPublishUnit { no_model_only: true,..unhinted.clone() };
    let mut published = Vec::new();
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&hinted),
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |unit, produced_root, old_receipt| {
            assert!(unit.no_model_only);
            assert_eq!(produced_root, root);
            assert_eq!(old_receipt.source_sesno, 42);
            Ok(UnitDelta::default())
        },
        |commits| {
            assert_eq!(commits.len(), 1);
            let commit = &commits[0];
            assert_eq!(commit.scope, CommitScope::Partial);
            assert!(
                commit.upserts.is_empty()
                    && commit.removals.is_empty()
                    && commit.tube_branch_resets.is_empty(),
                "空清单：不插、不删、不重写管段"
            );
            let (_, placeholder) = commit.receipt.as_ref().expect("回执照盖");
            assert_eq!((placeholder.source_sesno, placeholder.published_via.as_str()), (43, "unit"));
            published.extend(store.try_commit_current(commits));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.completed, vec![root.to_string()]);
    assert_eq!(report.receipt_only, vec![root.to_string()], "只推回执的根单列出来，供回执 / 面板观测");
    assert!(report.replayed.is_empty() && report.fallbacks.is_empty());
    let records = store.records_of_root(ProjectionScope::Current, root);
    assert_eq!(records, records_at_s, "一件几何都没动，`source_sesno` 停在 S");
    let receipt = store.receipt(ProjectionScope::Current, root).unwrap();
    assert_eq!((receipt.source_sesno, receipt.published_via.as_str()), (43, "unit"));
    assert_eq!(
        (receipt.manifest_hash.as_str(), receipt.geometry_count),
        (receipt_at_s.manifest_hash.as_str(), receipt_at_s.geometry_count),
        "章按原记录重算，与 S 上的逐字相同"
    );
    assert_eq!(published.as_slice(), &[(root, receipt.clone())]);
    assert!(store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir));
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&hinted),
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, _, _| panic!("重放不该再要产出"),
        |_| panic!("重放不该再发布"),
    )
    .unwrap();
    assert_eq!(report.replayed, vec![root.to_string()]);
}

/// ADR-080 D10 的典型形状——**零记录的根**（HANG / SUPPO 那类没有 builder 的根，Q6 语料里 9172 个多算根有
#[test]
fn an_empty_partial_on_a_zero_record_root_is_not_an_emptied_root() {
    assert!(!partial_delta_may_empty_the_root(&UnitDelta::default(), 0));
    assert!(!partial_delta_may_empty_the_root(&UnitDelta::default(), 3));
    assert!(partial_delta_may_empty_the_root(
        &UnitDelta { removals: vec!["x".into()],..UnitDelta::default() },
        1
    ));
    assert!(partial_delta_may_empty_the_root(
        &UnitDelta { tube_branch_resets: vec![RefNo::new(24383, 1)],..UnitDelta::default() },
        0
    ));
    assert!(!partial_delta_may_empty_the_root(
        &UnitDelta { removals: vec!["x".into()],..UnitDelta::default() },
        2
    ));
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let root = RefNo::new(24383, 900);
    let (empty_hash, zero) = manifest_hash(&[]).unwrap();
    assert_eq!(zero, 0);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: empty_hash.clone(),
                    geometry_count: 0,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..ProjectionCommit::default()
        }],
    );
    assert!(store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir), "零记录 + 回执数 0 = 完整");
    let unit = UnitPublishUnit { root_refno: root.to_string(), source_start_sesno: 42, no_model_only: true, };
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, _, _| Ok(UnitDelta::default()),
        |commits| {
            store.try_commit_current(commits);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.completed, vec![root.to_string()], "{:?}", report.fallbacks);
    assert_eq!(report.receipt_only, vec![root.to_string()]);
    let receipt = store.receipt(ProjectionScope::Current, root).unwrap();
    assert_eq!(receipt.source_sesno, 43);
    assert_eq!((receipt.manifest_hash, receipt.geometry_count), (empty_hash, 0), "零记录的章就是空清单的章");
    let records = store.records_of_root(ProjectionScope::Current, root);
    assert!(records.is_empty(), "零记录的根照旧零记录");
}

/// 层级（T 端）：ZONE 1 ─┬─ EQUI 10（根）─── BOX 11 / SUBE 12
///                     └─ EQUI 20（根）─── BOX 21
/// S 端另有 BOX 13 在 EQUI 10 下（T 端删了）。
#[test]
fn the_producer_guard_attributes_ledger_candidates_to_the_root_by_owner_chain() {
    let e = |n: u32| RefNo::new(24383, n);
    let key = |n: u32| (24383u32, n);
    let owners_t = BTreeMap::from([
        (key(1), e(1)),
        (key(10), e(1)),
        (key(11), e(10)),
        (key(12), e(10)),
        (key(20), e(1)),
        (key(21), e(20)),
    ]);
    let mut owners_s = owners_t.clone();
    owners_s.insert(key(13), e(10));
    let guard = |dispositions: &[((u32, u32), Disposition)]| {
        root_touched_only_by_no_model_candidates(dispositions, e(10), &owners_s, &owners_t)
    };
    guard(&[(key(11), Disposition::NoModel)]).unwrap();
    guard(&[(key(10), Disposition::NoModel)]).unwrap();
    // 别的根名下的候选不算进来；根之上（ZONE 1）的 RolledUp 候选也不算——两个都不拦。
    guard(&[(key(11), Disposition::NoModel), (key(21), Disposition::RolledUp), (key(1), Disposition::RolledUp),]).unwrap();
    // 名下有一个 RolledUp / Unresolved：不成立，点名它。
    let err = guard(&[(key(11), Disposition::NoModel), (key(12), Disposition::RolledUp),]).unwrap_err().to_string();
    assert!(err.contains("24383/12") && err.contains("RolledUp"), "{err}");
    let err = guard(&[(key(12), Disposition::Unresolved)]).unwrap_err().to_string();
    assert!(err.contains("Unresolved"), "{err}");
    // T 端删掉的 BOX 13 只在 S 端链上：照样归到这根名下。
    let err = guard(&[(key(11), Disposition::NoModel), (key(13), Disposition::RolledUp),]).unwrap_err().to_string();
    assert!(err.contains("24383/13"), "{err}");
    let err = guard(&[(key(21), Disposition::NoModel)]).unwrap_err().to_string();
    assert!(err.contains("no ledger candidate is attributed"), "{err}");
    assert!(guard(&[]).is_err());
}

#[test]
fn the_tube_segment_gate_rejects_unreset_unaccounted_and_short_branches() {
    let root = RefNo::new(24383, 600);
    let branch = RefNo::new(24383, 621);
    let branch_key = (branch.word0, branch.word1);
    let owners = BTreeMap::from([((root.word0, root.word1), root), ((branch.word0, branch.word1), root),]);
    let segments = |ordinals: &[u32]| {
        project_geometry_delta(
            7997,
            43,
            ordinals
                .iter()
                .map(|ordinal| baked_tube(branch, *ordinal, &format!("mesh_t{ordinal}")))
                .collect(),
            Vec::new(),
            None,
            &owners,
            None,
        )
        .expect("tube projection")
        .0
        .upserts
    };
    let unreset = UnitDelta {
        upserts: segments(&[0, 1]),
        tube_segments: BTreeMap::from([(branch_key, 2)]),
        ..UnitDelta::default()
    };
    let reason = tube_segment_completeness(&unreset).unwrap_err();
    assert!(reason.contains("without resetting the branch"), "{reason}");
    let unaccounted = UnitDelta { tube_branch_resets: vec![branch], upserts: segments(&[0, 1]),..UnitDelta::default() };
    let reason = tube_segment_completeness(&unaccounted).unwrap_err();
    assert!(reason.contains("no segment count declared"), "{reason}");
    let short = UnitDelta {
        tube_branch_resets: vec![branch],
        upserts: segments(&[0]),
        tube_segments: BTreeMap::from([(branch_key, 2)]),
        ..UnitDelta::default()
    };
    let reason = tube_segment_completeness(&short).unwrap_err();
    assert!(reason.contains("carries 1 tube segment(s), plan expects 2"), "{reason}");
    let reset_only = UnitDelta {
        tube_branch_resets: vec![branch],
        tube_segments: BTreeMap::from([(branch_key, 2)]),
        ..UnitDelta::default()
    };
    assert!(tube_segment_completeness(&reset_only).unwrap_err().contains("carries 0 tube segment(s), plan expects 2"));
    let complete = UnitDelta {
        tube_branch_resets: vec![branch],
        upserts: segments(&[0, 2]),
        tube_segments: BTreeMap::from([(branch_key, 2)]),
        ..UnitDelta::default()
    };
    assert_eq!(tube_segment_completeness(&complete), Ok(()));
    assert_eq!(tube_segment_completeness(&UnitDelta::default()), Ok(()));
    let retired = UnitDelta {
        tube_branch_resets: vec![branch],
        tube_segments: BTreeMap::from([(branch_key, 0)]),
        ..UnitDelta::default()
    };
    assert_eq!(tube_segment_completeness(&retired), Ok(()));
}

#[test]
fn a_partial_delta_missing_one_tube_segment_falls_back_before_publishing() {
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let root = RefNo::new(24383, 700);
    let branch = RefNo::new(24383, 721);
    let branch_key = (branch.word0, branch.word1);
    let element = RefNo::new(24383, 705);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((branch.word0, branch.word1), root),
        ((element.word0, element.word1), root),
    ]);
    for mesh in ["mesh_e", "mesh_t0", "mesh_t1", "mesh_t0_new", "mesh_t1_new"] {
        std::fs::write(mesh_dir.join(format!("{mesh}.mesh")), b"fixture").unwrap();
    }
    let (mut seed, _) = project_geometry_delta(
        7997,
        42,
        vec![baked_element(element, "mesh_e"), baked_tube(branch, 0, "mesh_t0"), baked_tube(branch, 1, "mesh_t1"),],
        Vec::new(),
        None,
        &owners,
        None,
    )
    .expect("seed");
    let (manifest, geometry_count) = manifest_hash(&seed.upserts).unwrap();
    seed.receipt = Some((
        root,
        RootReceipt {
            source_sesno: 42,
            model_target: None,
            manifest_hash: manifest,
            geometry_count,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        },
    ));
    store.commit(ProjectionScope::Current, vec![seed]);
    let unit = UnitPublishUnit { root_refno: root.to_string(), source_start_sesno: 42, no_model_only: false, };
    let rebuilt_segments = |ordinals: &[u32]| -> anyhow::Result<UnitDelta> {
        let (delta, _) = project_geometry_delta(
            7997,
            43,
            ordinals
                .iter()
                .map(|ordinal| baked_tube(branch, *ordinal, &format!("mesh_t{ordinal}_new")))
                .collect(),
            Vec::new(),
            None,
            &owners,
            None,
        )?;
        Ok(UnitDelta {
            tube_branch_resets: delta.tube_branch_resets,
            removals: delta.removals,
            upserts: delta.upserts,
            tube_segments: BTreeMap::from([(branch_key, 2)]),
            ..UnitDelta::default()
        })
    };
    let before = store.root_snapshot(ProjectionScope::Current, root);
    let mut published = 0;
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, _, _| rebuilt_segments(&[0]),
        |_| {
            published += 1;
            Ok(())
        },
    )
    .unwrap();
    assert!(report.completed.is_empty() && report.replayed.is_empty());
    assert_eq!(report.fallbacks.len(), 1);
    let (fallen, reason) = &report.fallbacks[0];
    assert_eq!(fallen, &root.to_string());
    assert!(
        reason.contains("tube segment completeness")
            && reason.contains(&format!("BRAN {branch}"))
            && reason.contains("carries 1 tube segment(s), plan expects 2")
            && reason.contains("falling back to regen"),
        "{reason}"
    );
    assert_eq!(published, 0, "缺段的局部清单一个字都不许发");
    assert_eq!(store.root_snapshot(ProjectionScope::Current, root), before, "两段旧管身原地不动，回执还停在 S");
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        &mut crate::model::durable_root_hydrate::HydratedBatch::unarmed(),
        |_, _, _| rebuilt_segments(&[0, 1]),
        |commits| {
            store.try_commit_current(commits);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.completed, vec![root.to_string()]);
    let mut meshes = store
        .records_of_root(ProjectionScope::Current, root)
        .into_iter()
        .map(|record| record.mesh_id)
        .collect::<Vec<_>>();
    meshes.sort_unstable();
    assert_eq!(meshes, vec!["mesh_e", "mesh_t0_new", "mesh_t1_new"]);
    let receipt = store.receipt(ProjectionScope::Current, root).unwrap();
    assert_eq!((receipt.source_sesno, receipt.geometry_count), (43, 3));
}

#[test]
fn a_removal_that_does_not_trace_back_to_the_plan_is_refused() {
    let branch = RefNo::new(24383, 21);
    let stale = GeometryId::ImpliedTube {
        container_refno: branch.to_string(),
        route_ordinal: 0,
        from_refno: "24383/10".into(),
        to_refno: "24383/20".into(),
    };
    let sets = RootPlanSets {
        regenerate: BTreeSet::from([(24383, 5)]),
        remove: BTreeSet::from([(24383, 6)]),
        derived_stale: BTreeSet::from([stale.clone()]),
        retired_containers: BTreeSet::new(),
    };
    let element = |n: u32| GeometryId::Element {
        refno: RefNo::new(24383, n).to_string(),
    };
    removals_trace_back_to_the_plan(&sets, &[element(6), element(5), stale.clone()]).unwrap();
    removals_trace_back_to_the_plan(&sets, &[]).unwrap();
    let err = removals_trace_back_to_the_plan(&sets, &[element(6), element(7)]).unwrap_err();
    assert!(err.to_string().contains("24383/7"), "{err:#}");
    let other = GeometryId::ImpliedTube {
        container_refno: RefNo::new(24383, 22).to_string(),
        route_ordinal: 0,
        from_refno: "24383/10".into(),
        to_refno: "24383/20".into(),
    };
    let err = removals_trace_back_to_the_plan(&sets, &[other]).unwrap_err();
    assert!(err.to_string().contains("24383/22"), "{err:#}");
}

#[test]
fn a_degraded_or_unreadable_window_plan_admits_no_partial_publish() {
    let clean = WindowPlanSets {
        key: WindowPlanKey::new(8000, Path::new("ams8000_0001"), 10, 11),
        regenerate: BTreeSet::from([(24383, 5)]),
        remove: BTreeSet::new(),
        regenerate_derived: BTreeSet::new(),
        derived_stale: BTreeSet::new(),
        regenerate_marks: BTreeSet::new(),
        remove_marks: BTreeSet::new(),
        full_rebuild: None,
        unreadable: 0,
        dispositions: Vec::new(),
        inputs: None,
    };
    clean.admits_partial_publish().unwrap();
    let degraded = WindowPlanSets {
        key: WindowPlanKey::new(8000, Path::new("ams8000_0001"), 10, 11),
        regenerate: BTreeSet::new(),
        remove: BTreeSet::new(),
        regenerate_derived: BTreeSet::new(),
        derived_stale: BTreeSet::new(),
        regenerate_marks: BTreeSet::new(),
        remove_marks: BTreeSet::new(),
        full_rebuild: Some("candidates 30000 > max_candidates 20000".into()),
        unreadable: 0,
        dispositions: Vec::new(),
        inputs: None,
    };
    let err = degraded.admits_partial_publish().unwrap_err().to_string();
    assert!(err.contains("full rebuild") && err.contains("max_candidates"), "{err}");
    let unreadable = WindowPlanSets { unreadable: 2,..clean };
    let err = unreadable.admits_partial_publish().unwrap_err().to_string();
    assert!(err.contains("2 unreadable"), "{err}");
}

/// 目录会话、模板、生成器指纹、细分档任何一格变了都不是一窗 DESI 差分能覆盖的。
#[test]
fn a_target_change_outside_the_design_window_disqualifies_a_partial_delta() {
    let file = |dbnum: u32, db_type: &str, session: u32, digest: &str| ModelFileTarget {
        dbnum,
        db_type: db_type.into(),
        file: format!("{db_type}-{dbnum}"),
        session,
        digest: digest.into(),
    };
    let published = ModelTarget {
        project: "AMS".into(),
        design: file(8000, "DESI", 42, "design@42"),
        catalogue: vec![file(7000, "CATA", 9, "cata@9")],
        template_attlib_digest: "attlib".into(),
        generator_fingerprint: "gen-v1".into(),
        tessellation_profile: "e3d-default-v1".into(),
    };
    let mut advanced = published.clone();
    advanced.design = file(8000, "DESI", 43, "design@43");
    assert!(same_target_outside_the_design_window(&published, &advanced), "设计文件的会话与摘要前移正是设计窗该带来的变化");
    let mut catalogue_moved = advanced.clone();
    catalogue_moved.catalogue = vec![file(7000, "CATA", 10, "cata@10")];
    assert!(!same_target_outside_the_design_window(&published, &catalogue_moved));
    let mut catalogue_added = advanced.clone();
    catalogue_added.catalogue.push(file(7010, "CATA", 3, "cata7010@3"));
    assert!(!same_target_outside_the_design_window(&published, &catalogue_added));
    let mut generator_changed = advanced.clone();
    generator_changed.generator_fingerprint = "gen-v2".into();
    assert!(!same_target_outside_the_design_window(&published, &generator_changed));
    let mut template_changed = advanced.clone();
    template_changed.template_attlib_digest = "attlib-2".into();
    assert!(!same_target_outside_the_design_window(&published, &template_changed));
    let mut tessellation_changed = advanced;
    tessellation_changed.tessellation_profile = "fine".into();
    assert!(!same_target_outside_the_design_window(&published, &tessellation_changed));
}

/// `D:\…`——8023 2026-10-24 `db-20261024-200916-000003` 就是这一格把刚体前移拒成 regen（GitHub #64）。摘要、会话、
#[test]
fn the_windows_verbatim_prefix_is_not_a_target_difference() {
    let file =
        |dbnum: u32, db_type: &str, path: &str, session: u32, digest: &str| ModelFileTarget {
            dbnum,
            db_type: db_type.into(),
            file: path.into(),
            session,
            digest: digest.into(),
        };
    let published = ModelTarget {
        project: "AMS".into(),
        design: file(
            8000,
            "DESI",
            r"\\?\D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001",
            692,
            "design@692",
        ),
        catalogue: vec![file(
            7000,
            "CATA",
            r"\\?\D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7000_0001",
            9,
            "cata@9",
        )],
        template_attlib_digest: "attlib".into(),
        generator_fingerprint: "gen-v1".into(),
        tessellation_profile: "e3d-default-v1".into(),
    };
    let mut current = published.clone();
    current.design = file(
        8000,
        "DESI",
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001",
        694,
        "design@694",
    );
    current.catalogue[0].file =
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7000_0001".into();
    assert!(
        same_target_outside_the_design_window(&published, &current),
        "{}",
        describe_target_difference(&published, &current)
    );
    assert_eq!(describe_target_difference(&published, &current), "no difference");
    let receipt = receipt_at(692, Some(published.clone()));
    rigid_motion_target_at(&receipt, current.clone(), 694).expect("the verbatim prefix alone must not refuse rigid motion");
    let mut catalogue_moved = current.clone();
    catalogue_moved.catalogue[0].session = 10;
    catalogue_moved.catalogue[0].digest = "cata@10".into();
    let error = rigid_motion_target_at(&receipt, catalogue_moved, 694).unwrap_err();
    let text = format!("{error:#}");
    assert!(text.contains("immutable target changed"), "{text}");
    assert!(text.contains("catalogue CATA 7000: session 9 -> 10, digest cata@9 -> cata@10"), "{text}");
    let mut other_file = current;
    other_file.design.file = r"D:\elsewhere\ams8000_0001".into();
    assert!(
        describe_target_difference(&published, &other_file).starts_with("design file DESI 8000"),
        "{}",
        describe_target_difference(&published, &other_file)
    );
}

#[test]
fn plain_file_path_strips_only_the_verbatim_prefix() {
    assert_eq!(
        plain_file_path(Path::new(r"\\?\D:\proj\ams000\ams8000_0001")),
        r"D:\proj\ams000\ams8000_0001"
    );
    assert_eq!(
        plain_file_path(Path::new(r"\\?\UNC\server\share\ams000\ams8000_0001")),
        r"\\server\share\ams000\ams8000_0001"
    );
    assert_eq!(
        plain_file_path(Path::new(r"D:\proj\ams000\ams8000_0001")),
        r"D:\proj\ams000\ams8000_0001"
    );
    assert_eq!(plain_file_path(Path::new("/srv/ams000/ams8000_0001")), "/srv/ams000/ams8000_0001");
}

#[test]
fn unit_delta_falls_back_when_subplan_touches_ptset_bearing_elements() {
    use e3d_attlib::db1_hash;
    use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
    use e3d_io::record::template::TemplateProvider;
    use e3d_io::write::RecordDraft;
    use e3d_io::write::record::pack_offset;

    for yes in ["ELBO", "VALV", "TEE", "FLAN", "NOZZ", "ELCONN", "BRAN", "HANG"] {
        assert!(noun_affects_point_sets(yes), "{yes} must affect pe_ptset");
    }
    for no in ["BOX", "CYLI", "PANE", "SCTN", "GENSEC", "EQUI"] {
        assert!(!noun_affects_point_sets(no), "{no} must not affect pe_ptset");
    }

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

    let build_db = |path: &Path, items: Vec<(u32, &str, RefNo, Vec<u32>)>, provider: &mut TemplateProvider| {
        let count = items.len();
        let mut pages = vec![vec![0u8; PAGE_BYTES]; 3 + count];
        for (offset, value) in [
            (0x08, SOURCE_DB),
            (0x20, db1_hash("DESI")),
            (0x28, 1),
            (0x2c, 1),
            (0x30, 1),
            (0x34, PAGE_WORDS as u32),
            (0x38, rref(1).word0),
            (0x3c, rref(1).word1),
            (0x154, 1),
        ] {
            put(&mut pages[0], offset, value);
        }
        for (offset, value) in [
            (0, 3),
            (4, u32::MAX),
            (0x0c, 1),
            (0x10, u32::MAX),
            (0x14, (pages.len() - 1) as u32),
            (0x18, 1),
            (0x1c, 2),
            (0x20, 1),
        ] {
            put(&mut pages[1], offset, value);
        }
        let free = PAGE_WORDS - 7 - count * 4;
        for (i, value) in [5, 13_387_743, 0, 2, 2, 0, free as u32]
            .into_iter()
            .enumerate()
        {
            put(&mut pages[2], i * 4, value);
        }
        for (i, (n, noun, owner, members)) in items.into_iter().enumerate() {
            let tpl = provider.template_for(db1_hash(noun)).unwrap().unwrap();
            let mut draft = RecordDraft::from_template(rref(n), owner, tpl).unwrap();
            for m in members {
                draft.push_member(rref(m));
            }
            let page = 3 + i;
            put(&mut pages[page], 0, 7);
            let placed = draft.encode(page as u32, 10, 1);
            pages[page][40..40 + placed.bytes.len()].copy_from_slice(&placed.bytes);
            for (j, value) in [
                placed.refno.word0,
                placed.refno.word1,
                page as u32,
                pack_offset(10, 1),
            ]
            .into_iter()
            .enumerate()
            {
                put(&mut pages[2], (7 + i * 4 + j) * 4, value);
            }
        }
        std::fs::write(path, pages.concat()).unwrap();
    };

    let dir = tempfile::tempdir().unwrap();
    let base_file = dir.path().join("base.db");
    let target_file = dir.path().join("target.db");

    build_db(
        &base_file,
        vec![
            (1, "WORL", RefNo::new(0, 0), vec![10, 20]),
            (2, "DBMETA", RefNo::new(0, 0), vec![3]),
            (3, "DBMDAT", rref(2), vec![]),
            (4, "MNUM", RefNo::new(0, 0), vec![]),
            (10, "EQUI", rref(1), vec![11, 12, 13]),
            (11, "BOX", rref(10), vec![]),
            (12, "NOZZ", rref(10), vec![]),
            (13, "ELBO", rref(10), vec![]),
            (20, "BRAN", rref(1), vec![21]),
            (21, "ELBO", rref(20), vec![]),
        ],
        &mut provider,
    );
    build_db(
        &target_file,
        vec![
            (1, "WORL", RefNo::new(0, 0), vec![10, 20]),
            (2, "DBMETA", RefNo::new(0, 0), vec![3]),
            (3, "DBMDAT", rref(2), vec![]),
            (4, "MNUM", RefNo::new(0, 0), vec![]),
            (10, "EQUI", rref(1), vec![11, 12, 13]),
            (11, "BOX", rref(10), vec![]),
            (12, "NOZZ", rref(10), vec![]),
            (13, "BOX", rref(10), vec![]), // TypeChanged ELBO -> BOX
            (20, "BRAN", rref(1), vec![21]),
            (21, "ELBO", rref(20), vec![]),
        ],
        &mut provider,
    );

    let template = template_file_for(&binaries, "DESI").unwrap();
    let attlib = binaries.join("attlib.dat");
    let open_set = |file: &Path| {
        let set = Arc::new(DbSet::with_attlib_file(&attlib).unwrap());
        set.add_db(DbFilePin {
            file: file.to_path_buf(),
            template: template.clone(),
            db_type: Some("DESI".into()),
            sesno: Some(1),
        })
        .unwrap();
        set
    };
    let base_set = open_set(&base_file);
    let target_set = open_set(&target_file);

    let key = |n: u32| (rref(n).word0, rref(n).word1);

    let box_only = RootSubplan {
        regenerate: BTreeSet::from([key(11)]),
        ..RootSubplan::default()
    };
    assert_eq!(subplan_touches_point_sets(&box_only, &base_set, &target_set).unwrap(), None);

    let nozz_regen = RootSubplan {
        regenerate: BTreeSet::from([key(12)]),
        ..RootSubplan::default()
    };
    assert_eq!(
        subplan_touches_point_sets(&nozz_regen, &base_set, &target_set).unwrap(),
        Some((rref(12), "NOZZ".into()))
    );

    let elbo_type_changed_to_box = RootSubplan {
        regenerate: BTreeSet::from([key(13)]),
        ..RootSubplan::default()
    };
    assert_eq!(
        subplan_touches_point_sets(&elbo_type_changed_to_box, &base_set, &target_set).unwrap(),
        Some((rref(13), "ELBO".into()))
    );

    let elbo_removed = RootSubplan {
        remove: BTreeSet::from([key(21)]),
        ..RootSubplan::default()
    };
    assert_eq!(
        subplan_touches_point_sets(&elbo_removed, &base_set, &target_set).unwrap(),
        Some((rref(21), "ELBO".into()))
    );

    let derived = RootSubplan {
        regenerate_derived: BTreeSet::from([key(20)]),
        ..RootSubplan::default()
    };
    assert_eq!(
        subplan_touches_point_sets(&derived, &base_set, &target_set).unwrap(),
        Some((rref(20), "ROUTE_CONTAINER".into()))
    );
}

#[tokio::test]
async fn journaled_file_failure_blocks_direct_projection_or_its_own_terminal_fence() {
    for deferred in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mesh = Arc::new(crate::room::model::box_mesh_for_test(glam::Vec3::ZERO, glam::Vec3::ONE));
        let id = baked_mesh_id(&mesh);
        let path = dir.path().join(format!("{id}.mesh"));
        let journal = crate::model::mesh_journal::journal_for(dir.path());
        assert!(!journal.was_listed(path.file_name().unwrap().to_str().unwrap()));
        std::fs::create_dir(&path).unwrap();
        let root = RefNo::new(24383, 10);
        let mut element = baked_element(root, &id);
        element.mesh_write = crate::model::mesh_store::enqueue_mesh_file(path.clone(), mesh);
        let owners = BTreeMap::from([((root.word0, root.word1), root)]);
        let mut task = MeshWriteDrain::default();
        let projected = project_geometry_delta(
            7999, 42, vec![element], vec![], None, &owners, deferred.then_some(&mut task),
        );
        let error = if deferred {
            assert!(projected.is_ok(), "日志已持久，应允许随切片移交");
            task.finish().await.unwrap_err()
        } else {
            projected.err().expect("直写必须在发布前报告错误")
        };
        assert!(error.to_string().contains(&path.display().to_string()));
    }
}
