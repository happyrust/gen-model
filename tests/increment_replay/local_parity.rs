use super::*;

const DB: u32 = 8000;
const MOVED: &str = "24384/24776";
const UNCHANGED: &str = "24384/23257";
const START: u32 = 725;
const END: u32 = 728;

fn start(env: &Env, case: &Case, dir: &Path, target: u32) -> Service {
    fs::create_dir(dir).unwrap();
    let port = free_port();
    let mut rpc = free_port();
    while rpc == port {
        rpc = free_port();
    }
    derive_config(
        &env.base_config,
        &dir.join("DbOption.toml"),
        &env.project_root,
        port,
        rpc,
        &[DB],
        case.project.as_ref(),
        &case.config_overrides,
    );
    let mut service = Service::start(
        env,
        dir,
        port,
        rpc,
        &effective_service_env(case, false, false),
    );
    service.wait_for_health("AMS", "服务未就绪");
    service.wait_in_sync(DB, target, Duration::from_secs(600), "AMS");
    service.wait_startup_settled(Duration::from_secs(600), "AMS");
    service
}

fn read_root(service: &Service, root: &str) -> Vec<Value> {
    let (source, rows) = service.records_items(root).expect("根记录读取失败");
    assert!(!rows.is_empty(), "根 {root} 不可为空");
    eprintln!("root={root} rows={} source={source}", rows.len());
    rows
}

struct Snapshot {
    models: BTreeMap<&'static str, Vec<Value>>,
    rooms: RoomTables,
    samples: [Vec<Value>; 2],
}

fn snapshot(service: &mut Service, target: u32) -> Snapshot {
    service.wait_rooms_settled(Duration::from_secs(420), "末次保存");
    let status = service.dbnum_row(DB).unwrap();
    for key in ["file_latest_sesno", "applied_sesno", "model_sesno"] {
        assert_eq!(status[key], target, "{key}");
    }
    // 同一根的生成会话可能早于目标会话。不同库的物理写入时间也各自独立。
    let mut models = BTreeMap::new();
    for (table, fields) in [
        (
            "inst_relate",
            "id, in, out, owner, anc, generic, solid, booled, bad_bool, aabb_d, world_trans_d, booled_id, insts_flat",
        ),
        (
            "tubi_relate",
            "id, in, out, anc, leave, arrive, route_ordinal, bore_size, invalid, aabb_d, world_trans_d",
        ),
        ("pe_ptset", "* OMIT sesno, written_at"),
        ("model_line", "* OMIT sesno, written_at"),
    ] {
        let mut rows = service.store_rows(&format!("SELECT {fields} FROM {table};"));
        assert!(!rows.is_empty(), "{table} 为空");
        if matches!(table, "inst_relate" | "tubi_relate") {
            assert!(
                rows.iter()
                    .any(|r| !r["aabb_d"].is_null() && !r["world_trans_d"].is_null()),
                "{table} 缺包围盒或变换"
            );
        }
        assert!(rows.iter().all(|row| !row["id"].is_null()));
        rows.sort_by_cached_key(|r| r["id"].to_string());
        eprintln!("db={DB} target={target} table={table} rows={}", rows.len());
        models.insert(table, rows);
    }
    let rooms = service.room_tables();
    assert_eq!(rooms.len(), 3);
    assert!(!rooms["room_relate"].is_empty(), "未读到房间归属");
    eprintln!("db={DB} target={target} {}", room_table_sizes(&rooms));
    Snapshot {
        models,
        rooms,
        samples: [read_root(service, MOVED), read_root(service, UNCHANGED)],
    }
}

fn compare(increment: &Snapshot, reference: &Snapshot, step: &str) {
    for (name, rows) in &increment.models {
        let fresh = &reference.models[name];
        assert_eq!(rows.len(), fresh.len(), "{step} {name} 条数");
        for (i, (a, b)) in rows.iter().zip(fresh).enumerate() {
            if a == b {
                continue;
            }
            let mut actual = a.clone();
            let mut wanted = b.clone();
            if matches!(*name, "inst_relate" | "tubi_relate") {
                let rotation = |row: &mut Value| {
                    row.get_mut("world_trans_d")
                        .and_then(Value::as_object_mut)
                        .and_then(|transform| transform.remove("rotation"))
                        .expect("缺少世界旋转")
                };
                let left = rotation(&mut actual);
                let right = rotation(&mut wanted);
                assert!(
                    assertions::same_world_rotation(&left, &right),
                    "{step} {name} row={i} id={} rotation {left} vs {right}",
                    a["id"]
                );
            }
            assert_eq!(actual, wanted, "{step} {name} row={i}");
        }
    }
    let diff = room_tables_differ(&increment.rooms, &reference.rooms, ROOM_TABLE_TOLERANCE);
    assert!(diff.is_empty(), "{step} {diff:?}");
    for (a, b) in increment.samples.iter().zip(&reference.samples) {
        assert_eq!(records_differ(a, b, 1e-6), None, "{step}");
    }
    eprintln!("PASS {step} model tables, bounds, transforms, room tables and sample records");
}

struct Recording<'a> {
    env: &'a Env,
    source: Vec<String>,
    work: PathBuf,
    _guard: ShadowFileRestoreGuard,
}

impl<'a> Recording<'a> {
    fn new(env: &'a Env, case: &Case, scratch: &Path) -> Self {
        assert!(env.project_root.join(".increment-shadow").is_file());
        assert_eq!(case.dbnum, DB);
        assert_eq!(case.db_file, "AvevaMarineSample/ams000/ams8000_0001");
        let source = source_args(case, scratch);
        let guard = ShadowFileRestoreGuard::guard(&env.project_root, &case.db_file);
        Self {
            env,
            source,
            work: clear_for_replay_init(&env.project_root, &case.db_file),
            _guard: guard,
        }
    }

    fn initialize(&self, at: u32) {
        self.apply("replay-init", "--out", at);
    }

    fn advance(&self, at: u32) {
        self.apply("replay-step", "--work", at);
    }

    fn apply(&self, action: &str, target: &str, at: u32) {
        let mut args = vec![action.to_owned()];
        args.extend(self.source.iter().cloned());
        args.extend([
            target.to_owned(),
            self.work.display().to_string(),
            "--to".to_owned(),
            at.to_string(),
        ]);
        let report = run_fixture_tool(&self.env.fixture_exe, &args);
        assert_eq!(report["header_sesno_after"], at);
        eprintln!("{action} → db={DB} target={at}");
    }
}

#[test]
#[ignore = "独立 AMS 副本、会话夹具、服务端和 RocksDB，串行运行"]
fn ams8000_increment_matches_cold_and_fresh_geometry() {
    let env = environment().expect("隔离回放环境");
    let case = load_named_case("ams8000-model-stage-restart.json");
    assert_eq!((case.dbnum, case.start), (DB, START));
    let scratch = tempfile::Builder::new()
        .prefix("ams-full-")
        .tempdir()
        .unwrap();
    let replay = Recording::new(&env, &case, scratch.path());
    replay.initialize(START);
    let mut live = start(&env, &case, &scratch.path().join("increment"), START);
    let original = [read_root(&live, MOVED), read_root(&live, UNCHANGED)];
    for seq in START + 1..=END {
        let prior = live.task_ids(DB);
        replay.advance(seq);
        live.wait_in_sync(DB, seq, Duration::from_secs(420), "增量");
        let task = live
            .wait_terminal_task_for_intent(
                DB,
                seq,
                Some("apply_window"),
                Duration::from_secs(120),
                "增量",
            )
            .expect("没有真实增量回执");
        assert!(!prior.contains(task["task_id"].as_str().unwrap()));
        assert_eq!(task["state"], "succeeded");
        assert_eq!(task["start_sesno"], seq);
        assert_eq!(task["end_sesno"], seq);
        let units = task["result"]["units"].as_array().expect("缺少生成根回执");
        assert_eq!(units.len(), usize::from(seq == 727));
        if seq == 727 {
            assert_eq!(units[0]["root_refno"], MOVED);
        }
        eprintln!(
            "PASS apply_window db={DB} target={seq} units={}",
            units.len()
        );
    }
    let applied = snapshot(&mut live, END);
    assert_eq!(
        records_differ(&original[1], &applied.samples[1], 1e-6),
        None
    );
    assert_eq!(original[0].len(), 1);
    assert_eq!(
        assertions::translated_records_differ(
            &original[0],
            &applied.samples[0],
            [0., 0., 500.],
            1e-6
        ),
        None
    );
    eprintln!("PASS {MOVED} +500mm, {UNCHANGED} unchanged");
    live.shutdown_for_snapshot();
    live.resume_after_snapshot("冷读");
    live.wait_in_sync(DB, END, Duration::from_secs(420), "冷读");
    let cold = snapshot(&mut live, END);
    compare(&applied, &cold, "cold restart");
    drop(live);
    let mut fresh = start(&env, &case, &scratch.path().join("fresh"), END);
    let reference = snapshot(&mut fresh, END);
    compare(&cold, &reference, "independent full initialization");
}

#[test]
#[ignore = "独立 AMS 副本、会话夹具、服务端和 RocksDB，串行运行"]
fn room_debt_recovers_without_another_save_and_matches_a_fresh_store() {
    let env = environment().expect("隔离回放环境");
    let case = load_named_case("ams8000-room-pending-restart.json");
    let scratch = tempfile::Builder::new()
        .prefix("ams-debt-")
        .tempdir()
        .unwrap();
    let target = 727;
    let replay = Recording::new(&env, &case, scratch.path());
    replay.initialize(START);
    let mut live = start(&env, &case, &scratch.path().join("increment"), START);
    live.hold_room_reference(DB);
    let prior = live.task_ids(DB);
    replay.advance(target);
    live.wait_in_sync(DB, target, Duration::from_secs(420), "房间参照不可用");
    let task = live
        .wait_terminal_task_for_intent(
            DB,
            target,
            Some("apply_window"),
            Duration::from_secs(120),
            "房间待补算",
        )
        .expect("没有实际的增量窗口");
    assert!(!prior.contains(task["task_id"].as_str().unwrap()));
    assert_eq!(task["state"], "partial");
    assert_eq!(task["result"]["geometry_completed"], true);
    assert_eq!(task["result"]["room_pending"], true);
    let answer = live.get("element/rooms?refno=24384%2F24776").unwrap();
    assert_eq!(answer["settled"], false);
    assert_eq!(answer["settled_reason"], "room_reference_pending");
    assert_eq!(answer["memberships"], serde_json::json!([]));
    eprintln!(
        "PASS db={DB} target={target} geometry_completed=true room_pending=true old memberships hidden"
    );
    live.restart_after_room_debt(DB, target);
    let recovered = snapshot(&mut live, target);
    drop(live);
    let mut fresh = start(&env, &case, &scratch.path().join("fresh"), target);
    compare(
        &recovered,
        &snapshot(&mut fresh, target),
        "room debt recovery",
    );
}

#[test]
#[ignore = "独立 AMS 副本、会话夹具、服务端和 RocksDB，串行运行"]
fn deleting_child_then_parent_removes_persistent_geometry_and_room_edges() {
    let env = environment().expect("隔离回放环境");
    let case = load_named_case("db8000-two-delete.json");
    let scratch = tempfile::Builder::new()
        .prefix("ams-delete-")
        .tempdir()
        .unwrap();
    let root = "24384/24778";
    let replay = Recording::new(&env, &case, scratch.path());
    replay.initialize(24);
    let mut live = start(&env, &case, &scratch.path().join("increment"), 24);
    let _ = read_root(&live, root);
    assert!(live.store_rows_under(root) > 0);
    live.remember_deletion_members(&[root.to_owned()]);
    for seq in [25, 26] {
        let prior = live.task_ids(DB);
        replay.advance(seq);
        live.wait_in_sync(DB, seq, Duration::from_secs(420), "删除");
        let task = live
            .wait_terminal_task_for_intent(
                DB,
                seq,
                Some("apply_window"),
                Duration::from_secs(120),
                "删除",
            )
            .expect("没有实际的删除窗口");
        assert!(!prior.contains(task["task_id"].as_str().unwrap()));
        assert_eq!(task["state"], "succeeded");
        assert_eq!(task["start_sesno"], seq);
        assert_eq!(task["end_sesno"], seq);
        if seq == 25 {
            assert!(
                task["result"]["units"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|u| u["root_refno"] == root && u["kind"] == "regen")
            );
        }
        let count = live.records_count(root);
        if seq == 25 {
            assert_eq!(count, Some(0), "父件仍在，子件几何必须清空");
        } else {
            assert!(count.is_none_or(|n| n == 0), "父件已删除");
        }
        assert!(live.previous_member_residue(root).is_empty());
        assert_eq!(live.store_rows_under(root), 0);
        assert!(live.store_room_edges_under(root).is_empty());
        eprintln!("PASS apply_window target={seq} root={root}, no stored geometry or room edges");
    }
    live.shutdown_for_snapshot();
    live.resume_after_snapshot("删除后冷读");
    live.wait_in_sync(DB, 26, Duration::from_secs(420), "删除后冷读");
    assert!(live.records_count(root).is_none_or(|n| n == 0));
    assert_eq!(live.store_rows_under(root), 0);
    assert!(live.previous_member_residue(root).is_empty());
    live.wait_rooms_settled(Duration::from_secs(420), "删除后房间");
    let rooms = live.room_tables();
    drop(live);
    let mut fresh = start(&env, &case, &scratch.path().join("fresh"), 26);
    fresh.wait_rooms_settled(Duration::from_secs(420), "删除全量基准");
    assert!(fresh.records_count(root).is_none_or(|n| n == 0));
    assert_eq!(fresh.store_rows_under(root), 0);
    assert!(fresh.store_room_edges_under(root).is_empty());
    let differences = room_tables_differ(&rooms, &fresh.room_tables(), ROOM_TABLE_TOLERANCE);
    assert!(differences.is_empty(), "{differences:?}");
    eprintln!(
        "PASS deleted members absent after database restart, three room tables match full initialization"
    );
}

#[test]
#[ignore = "独立 AMS 副本、会话夹具、服务端和 RocksDB，串行运行"]
fn ams8000_motion_across_rooms_and_rotation_match_fresh_geometry() {
    let env = environment().expect("隔离回放环境");
    let scratch = tempfile::Builder::new()
        .prefix("ams-motion-")
        .tempdir()
        .unwrap();
    for (fixture, end) in [
        ("ams8000-equi-room-cross.json", 735),
        ("ams8000-equi-rotate-chain.json", 737),
    ] {
        let case = load_named_case(fixture);
        let replay = Recording::new(&env, &case, scratch.path());
        replay.initialize(case.start);
        let mut live = start(
            &env,
            &case,
            &scratch.path().join(format!("increment-{end}")),
            case.start,
        );
        let baseline = read_root(&live, MOVED);
        let neighbor = read_root(&live, UNCHANGED);
        for seq in case.start + 1..=end {
            let prior = live.task_ids(DB);
            replay.advance(seq);
            live.wait_in_sync(DB, seq, Duration::from_secs(420), "移动或旋转");
            let task = live
                .wait_terminal_task_for_intent(
                    DB,
                    seq,
                    Some("apply_window"),
                    Duration::from_secs(120),
                    "移动或旋转",
                )
                .expect("没有实际的增量窗口");
            assert!(!prior.contains(task["task_id"].as_str().unwrap()));
            assert_eq!(task["state"], "succeeded");
            assert_eq!(task["start_sesno"], seq);
            assert_eq!(task["end_sesno"], seq);
            let units = task["result"]["units"].as_array().unwrap();
            assert_eq!(units.len(), usize::from(seq % 2 == 0));
            if !units.is_empty() {
                assert_eq!(units[0]["root_refno"], MOVED);
            }
            let rows = read_root(&live, MOVED);
            assert_eq!(
                records_differ(&neighbor, &read_root(&live, UNCHANGED), 1e-6),
                None
            );
            if seq <= 735 {
                let up = seq == 732 || seq == 733;
                let dz = if up { 2000. } else { 0. };
                assert_eq!(
                    assertions::translated_records_differ(&baseline, &rows, [0., 0., dz], 1e-6),
                    None
                );
                let want: BTreeSet<String> = if up {
                    ["R124", "R144", "R411", "R413"]
                        .into_iter()
                        .map(str::to_owned)
                        .collect()
                } else {
                    BTreeSet::from(["R224".to_owned()])
                };
                let actual = live.store_rooms_of(MOVED);
                assert_eq!(actual, want);
                eprintln!("PASS target={seq} dz={dz} memberships={actual:?}");
            } else {
                assert_eq!(baseline.len(), 1);
                assert_eq!(rows.len(), 1);
                let rotation = |row: &Value| row.pointer("/world_trans/rotation").unwrap().clone();
                assert!(!assertions::same_world_rotation(
                    &rotation(&baseline[0]),
                    &rotation(&rows[0])
                ));
                eprintln!("PASS target={seq} rotation changed, neighbor unchanged");
            }
        }
        let applied = snapshot(&mut live, end);
        drop(live);
        let mut fresh = start(
            &env,
            &case,
            &scratch.path().join(format!("fresh-{end}")),
            end,
        );
        compare(&applied, &snapshot(&mut fresh, end), fixture);
    }
}

#[test]
#[ignore = "独立 AMS 副本、会话夹具、服务端和 RocksDB，串行运行"]
fn failed_windows_do_not_advance_unfinished_watermarks() {
    let env = environment().expect("隔离回放环境");
    let scratch = tempfile::Builder::new()
        .prefix("ams-failure-")
        .tempdir()
        .unwrap();
    for (fixture, data_failure) in [
        ("ams8000-equi-data-fail-park.json", true),
        ("ams8000-equi-fail-inject.json", false),
    ] {
        let case = load_named_case(fixture);
        let recording = Recording::new(&env, &case, scratch.path());
        recording.initialize(START);
        let mut service = start(&env, &case, &scratch.path().join(fixture), START);
        let before = read_root(&service, MOVED);
        let neighbor = read_root(&service, UNCHANGED);
        recording.advance(726);
        let final_session = if data_failure {
            service.wait_batch_parked(DB, 726, Duration::from_secs(240), "数据失败");
            let state = service.dbnum_row(DB).unwrap();
            assert_eq!(state["applied_sesno"], 725);
            assert_eq!(state["model_sesno"], 725);
            eprintln!("PASS target=726 parked, applied=725 model=725");
            recording.advance(727);
            727
        } else {
            service.wait_in_sync(DB, 726, Duration::from_secs(300), "元数据保存");
            service.restart_with_fail_roots(Some(MOVED.to_owned()), "注入生成失败");
            service.wait_startup_settled(Duration::from_secs(600), "失败注入前");
            recording.advance(727);
            let task = service
                .wait_terminal_task_for_intent(
                    DB,
                    727,
                    Some("apply_window"),
                    Duration::from_secs(240),
                    "模型失败",
                )
                .expect("生成失败回执");
            assert_eq!(task["state"], "partial");
            assert!(
                task["result"]["units"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|u| u["root_refno"] == MOVED && u["status"] == "failed")
            );
            let state = service.dbnum_row(DB).unwrap();
            assert_eq!(state["applied_sesno"], 727);
            assert_eq!(state["model_sesno"], 726);
            eprintln!("PASS target=727 failed root={MOVED} applied=727 model=726");
            service.stop("清除生成故障");
            service.set_fail_roots(None);
            recording.advance(728);
            service.start_again("恢复模型");
            728
        };
        service.wait_in_sync(DB, final_session, Duration::from_secs(420), "后继窗口");
        assert!(service.batch_failure(DB).is_none());
        let actual = snapshot(&mut service, final_session);
        assert_eq!(
            assertions::translated_records_differ(
                &before,
                &actual.samples[0],
                [0., 0., 500.],
                1e-6
            ),
            None
        );
        assert_eq!(records_differ(&neighbor, &actual.samples[1], 1e-6), None);
        drop(service);
        let mut fresh = start(
            &env,
            &case,
            &scratch.path().join(format!("fresh-{final_session}")),
            final_session,
        );
        compare(&actual, &snapshot(&mut fresh, final_session), fixture);
    }
}
