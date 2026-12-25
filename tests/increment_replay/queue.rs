//! 同库合并的真实服务回归。系统库和设计库分别使用已有的会话夹具。
use super::*;
use serde_json::json;
use std::time::Instant;

fn wait_task(service: &mut Service, id: &str) -> Value {
    let start = Instant::now();
    loop {
        service.assert_alive("merged rebuild");
        let task = service.get(&format!("tasks/{id}")).expect("task");
        if !matches!(task["state"].as_str(), Some("queued" | "running")) {
            assert_eq!(
                task["state"], "succeeded",
                "{id} {:?}",
                task["result"]["warnings"]
            );
            return task;
        }
        assert!(
            start.elapsed() < Duration::from_secs(360),
            "unfinished: {id}"
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

fn rebuilt_roots(task: &Value, expected: usize) -> BTreeSet<String> {
    assert_eq!(task["units_done"], expected);
    assert_eq!(task["total_units"], expected);
    assert_eq!(task["result"]["model_verdict"], "in_sync");
    let units = task["result"]["units"].as_array().expect("unit receipts");
    let roots: BTreeSet<_> = units
        .iter()
        .map(|unit| {
            assert_eq!(unit["status"], "generated");
            assert_eq!(unit["kind"], "regen");
            unit["root_refno"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(roots.len(), expected, "每个生成根都应恰好出现一次");
    roots
}

#[test]
#[ignore = "需要同时隔离 amssys 与 ams8000_0001 的影子工程"]
fn merged_rebuild_waits_for_meta_and_matches_one_standalone_rebuild() {
    // 按 JSON 用例名过滤时，沿用原有回放集合。
    if std::env::var("AIOS_REPLAY_CASE").is_ok_and(|v| !v.is_empty()) {
        return;
    }
    let env = environment().expect("shadow project");
    let design = load_named_case("ams8000-same-dbnum-queue-merge.json");
    let meta = load_named_case("amssys-sys-batch.json");
    let dir = repo().join("output/increment-replay").join(format!(
        "queue-{}-{}",
        std::process::id(),
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    ));
    fs::create_dir_all(&dir).unwrap();
    let _guards =
        [&meta, &design].map(|c| ShadowFileRestoreGuard::guard(&env.project_root, &c.db_file));
    let push = |case: &Case, to: u32| {
        let init = to == case.start;
        let path = if init {
            clear_for_replay_init(&env.project_root, &case.db_file)
        } else {
            env.project_root.join(&case.db_file)
        };
        let mut args = vec![if init { "replay-init" } else { "replay-step" }.to_owned()];
        args.extend(source_args(case, &dir));
        args.extend([
            "--to".to_owned(),
            to.to_string(),
            if init { "--out" } else { "--work" }.to_owned(),
            path.to_string_lossy().into_owned(),
        ]);
        let report = run_fixture_tool(&env.fixture_exe, &args);
        assert_eq!(report["header_sesno_after"], to);
    };
    push(&meta, meta.start);
    push(&design, design.start);
    let (port, store_port) = (free_port(), free_port());
    derive_config(
        &env.base_config,
        &dir.join("DbOption.toml"),
        &env.project_root,
        port,
        store_port,
        &[8000, 8191],
        None,
        &BTreeMap::new(),
    );
    let mut settings = effective_service_env(&design, false, false);
    settings.insert("AIOS_WATCH_RECONCILE_SECS".into(), "0".into());
    settings.insert("AIOS_WATCH_HEADER_PROBE_SECS".into(), "0".into());
    let mut service = Service::start(&env, &dir, port, store_port, &settings);
    service.wait_for_health("queue", "no health");
    for c in [&meta, &design] {
        service.wait_in_sync(c.dbnum, c.start, Duration::from_secs(600), "queue baseline");
    }
    service.wait_startup_settled(Duration::from_secs(180), "queue baseline");
    service.post("queue/pause", json!({}));
    for end in 726..=728 {
        push(&design, end);
    }
    push(&meta, 1456);
    let requests = service.post_burst("update/execute", json!({"dbnums":[8000,8191]}), 32);
    assert!(
        requests
            .iter()
            .all(|r| r["blocked"].as_array().is_some_and(Vec::is_empty))
    );
    let before = service.get("queue").unwrap();
    let row = |q: &Value, dbnum: u32| {
        let rows: Vec<_> = q["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["dbnum"] == dbnum)
            .collect();
        assert_eq!(rows.len(), 1, "{dbnum}: {q}");
        rows[0].clone()
    };
    let first = row(&before, 8000);
    let system = row(&before, 8191);
    assert_eq!(system["end_sesno"], 1456);
    assert_eq!(first["end_sesno"], 728);
    let route = "dbnums/8000/model/rebuild";
    let receipt = service.post(route, json!({}));
    let expected = receipt["expected_roots"].as_u64().unwrap() as usize;
    assert!(expected > 1);
    assert_eq!(receipt["state"], "merged");
    assert_eq!(receipt["task_id"], first["task_id"]);
    let queue = service.get("queue?compact=true").unwrap();
    let mixed = row(&queue, 8000);
    assert_ne!(mixed["epoch_id"], 0);
    assert_eq!(mixed["epoch_id"], queue["epoch_id"]);
    assert_eq!(mixed["blocked_by_phase"], "meta");
    assert_eq!(mixed["wait_reason"], "paused");
    assert_eq!(mixed["model_start_sesno"], 0);
    assert!(
        queue["waiting_on_by_phase"]["design"]
            .as_array()
            .unwrap()
            .contains(&json!(8191))
    );
    service.post("queue/resume", json!({}));
    let system = wait_task(&mut service, system["task_id"].as_str().unwrap());
    let applied = wait_task(&mut service, first["task_id"].as_str().unwrap());
    let time = |t: &Value| chrono::DateTime::parse_from_rfc3339(t.as_str().unwrap()).unwrap();
    assert!(time(&system["finished_at"]) <= time(&applied["started_at"]));
    service.wait_in_sync(8000, 728, Duration::from_secs(120), "merged");
    let merged_roots = rebuilt_roots(&applied, expected);
    let ids = service.task_ids(8000);
    let replies = service.post_burst(route, json!({}), 16);
    assert_eq!(replies.iter().filter(|v| v["state"] == "new").count(), 1);
    assert_eq!(
        replies.iter().filter(|v| v["state"] == "merged").count(),
        15
    );
    let id = replies[0]["task_id"].as_str().unwrap();
    assert!(
        replies
            .iter()
            .all(|r| r["task_id"] == id && r["expected_roots"] == expected)
    );
    let alone = wait_task(&mut service, id);
    assert_eq!(service.task_ids(8000).difference(&ids).count(), 1);
    assert_eq!(merged_roots, rebuilt_roots(&alone, expected));
    eprintln!(
        "Meta 先完成，合并重建与独立重建的 {expected} 个根逐项一致，16 个并发请求共用一个任务"
    );
}
