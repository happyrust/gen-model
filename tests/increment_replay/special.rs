//! Compare a real series of file replacements with a cold read and an independent import.
use super::*;
use serde_json::json;

pub(super) fn snapshot(
    service: &mut Service,
    dir: &Path,
    sesno: u32,
    label: &str,
) -> (BTreeMap<String, Vec<Value>>, RoomTables) {
    service.wait_in_sync(8000, sesno, Duration::from_secs(900), label);
    service.wait_startup_settled(Duration::from_secs(600), label);
    service.wait_rooms_settled(Duration::from_secs(600), label);
    let row = service.dbnum_row(8000).expect("missing 8000");
    fs::write(
        dir.join(format!("{label}-status.json")),
        serde_json::to_vec(&row).unwrap(),
    )
    .unwrap();
    assert_eq!(row["model_verdict"], "in_sync", "{row}");
    for key in ["model_chasing_roots", "model_dead_roots"] {
        assert_eq!(row[key], 0, "{label} {key}");
    }
    let page = service.get("dbnums/8000/model/roots").unwrap();
    assert_eq!(page["source_sesno"], sesno);
    let roots = page["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 953, "{label} root coverage");
    assert_eq!(page["durable_ready_total"], roots.len());
    let mut records = BTreeMap::new();
    for root in roots {
        let name = root["generation_root"].as_str().expect("generation_root");
        assert_eq!(root["durable_ready"], true, "{label} {name}");
        let (_, items) = service.records_items(name).expect("missing record source");
        assert!(
            records.insert(name.to_owned(), items).is_none(),
            "duplicate {name}"
        );
    }
    fs::write(
        dir.join(format!("{label}.json")),
        serde_json::to_vec(&records).unwrap(),
    )
    .unwrap();
    let mut meshes = BTreeSet::new();
    for items in records.values() {
        for item in items {
            let instances = item["insts"].as_array().expect("geometry instance list");
            for inst in instances {
                if let Some(key) = inst["geo_hash"].as_str().filter(|k| !k.is_empty()) {
                    meshes.insert(key.to_owned());
                }
            }
        }
    }
    assert!(
        meshes.iter().any(|key| key.starts_with("e3d_baked_v2_")),
        "no baked geometry checked"
    );
    for key in &meshes {
        assert!(!key.contains(['/', '\\']) && key != "..");
        let path = dir.join("assets/meshes").join(format!("{key}.mesh"));
        assert!(
            path.is_file() && path.metadata().unwrap().len() > 0,
            "missing {key} in {label}"
        );
        aios_database::model::mesh_store::verify_content_addressed_mesh(&path, key).unwrap();
    }
    eprintln!(
        "{} roots={} records={} verified_mesh_keys={}",
        label,
        records.len(),
        records.values().map(Vec::len).sum::<usize>(),
        meshes.len()
    );
    let tables = service.room_tables();
    (records, tables)
}

pub(super) fn compare(
    a: &(BTreeMap<String, Vec<Value>>, RoomTables),
    b: &(BTreeMap<String, Vec<Value>>, RoomTables),
    label: &str,
) {
    assert!(a.0.keys().eq(b.0.keys()), "{label} generation roots");
    let mut differences = Vec::new();
    for (root, items) in &a.0 {
        if let Some(diff) = records_differ(items, &b.0[root], 0.05) {
            differences.push(format!("{root}: {diff}"));
        }
    }
    let rooms = room_tables_differ(&a.1, &b.1, ROOM_TABLE_TOLERANCE);
    assert!(
        differences.is_empty() && rooms.is_empty(),
        "{label} {} root differences {:?}, rooms {:?}",
        differences.len(),
        &differences[..differences.len().min(5)],
        rooms
    );
    eprintln!("{label} all roots, geometry and room rows agree");
}

#[test]
#[ignore = "Requires an isolated writable AMS project, a dedicated RocksDB and the DB fixture tool"]
fn consecutive_replacements_200() {
    let env = environment().expect("shadow environment");
    assert!(env.project_root.join(".increment-shadow").is_file());
    let case = load_named_case("ams8000-rebuild-advance.json");
    let dir = repo().join("output/increment-replay").join(format!(
        "swap200-{}-{}",
        std::process::id(),
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    fs::create_dir_all(&dir).unwrap();
    let _guard = ShadowFileRestoreGuard::guard(&env.project_root, &case.db_file);
    let path = clear_for_replay_init(&env.project_root, &case.db_file);
    let full = dir.join("final_db");
    let mut args = vec!["replay-init".to_owned()];
    args.extend(source_args(&case, &dir));
    args.extend([
        "--to".into(),
        "731".into(),
        "--out".into(),
        full.display().to_string(),
    ]);
    let report = run_fixture_tool(&env.fixture_exe, &args);
    assert_eq!(report["header_sesno_after"], 731);
    let source = aios_e3d_record::frozen_source::FrozenSource::capture(&full).unwrap();
    let mut sessions: Vec<_> = source
        .session_chain()
        .unwrap()
        .into_iter()
        .map(|s| s.sesno)
        .filter(|s| *s > 0)
        .collect();
    sessions.sort_unstable();
    sessions.dedup();
    eprintln!("source retained {} sessions", sessions.len());
    assert!(sessions.len() >= 201);
    let sessions = &sessions[sessions.len() - 201..];
    let put = |end: u32| {
        let tmp = tempfile::tempdir_in(path.parent().unwrap()).unwrap();
        let next = tmp.path().join("next");
        let result = run_fixture_tool(
            &env.fixture_exe,
            &[
                "replay-init".into(),
                "--source".into(),
                full.display().to_string(),
                "--to".into(),
                end.to_string(),
                "--out".into(),
                next.display().to_string(),
            ],
        );
        assert_eq!(result["header_sesno_after"], end);
        fs::rename(&next, &path).unwrap();
    };
    let open = |run: &Path| {
        fs::create_dir_all(run).unwrap();
        let (port, store) = (free_port(), free_port());
        derive_config(
            &env.base_config,
            &run.join("DbOption.toml"),
            &env.project_root,
            port,
            store,
            &[8000],
            None,
            &BTreeMap::new(),
        );
        let settings = BTreeMap::from([
            ("AIOS_WATCH_POLL_SECS".into(), "1".into()),
            ("AIOS_WATCH_MIN_SWEEP_GAP_SECS".into(), "1".into()),
            ("AIOS_WATCH_RECONCILE_SECS".into(), "2".into()),
        ]);
        let mut service = Service::start(&env, run, port, store, &settings);
        service.wait_for_health("swap200", "no health");
        service
    };
    put(sessions[0]);
    let mut service = open(&dir);
    service.wait_in_sync(8000, sessions[0], Duration::from_secs(900), "initial");
    service.wait_startup_settled(Duration::from_secs(600), "initial");
    let mut events = Vec::new();
    for &sesno in &sessions[1..] {
        put(sesno);
        let result = service.post(
            "update/execute",
            json!({"dbnums":[8000],"allow_degraded_rooms":true}),
        );
        events.push(json!({"sesno":sesno,"receipt":result}));
        if events.len() % 10 == 0 {
            eprintln!("replacements={} end={sesno}", events.len());
            fs::write(
                dir.join("events.json"),
                serde_json::to_vec(&events).unwrap(),
            )
            .unwrap();
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    assert_eq!(events.len(), 200);
    let inc = snapshot(&mut service, &dir, 731, "increment");
    service.restart("cold read");
    let cold = snapshot(&mut service, &dir, 731, "cold");
    drop(service);
    let fresh_dir = dir.join("fresh");
    let mut fresh = open(&fresh_dir);
    let clean = snapshot(&mut fresh, &fresh_dir, 731, "init");
    drop(fresh);
    compare(&inc, &cold, "restart");
    compare(&inc, &clean, "fresh");
}
