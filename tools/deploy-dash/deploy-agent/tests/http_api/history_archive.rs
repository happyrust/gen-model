use super::*;
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_is_private_on_open_agents_and_rejects_invalid_writes() {
    let root = temp_root("archive-private");
    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    let h = start_mock_with(cfg, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    for path in [
        "/v1/history-archive/status",
        "/v1/history-archive/generations",
        "//v1/history-archive//jobs/test",
        "/v1/sites/example/history-archive/status",
    ] {
        assert_eq!(call(addr, "GET", path, None, None, None).await.status, 401);
    }
    assert_eq!(call(addr, "POST", "/v1/config/apply", None, Some(r#"{"history_archive_enabled":true}"#), None).await.status, 401);
    let jobs = "/v1/history-archive/jobs";
    let submit = r#"{"dbnum":8000,"action":"initialize"}"#;
    assert_eq!(
        call(addr, "POST", jobs, None, Some(submit), None)
            .await
            .status,
        401
    );
    assert_eq!(get(addr, jobs).await.status, 405);
    assert_eq!(post(addr, jobs, submit).await.status, 409);
    assert_eq!(
        post(addr, jobs, r#"{"dbnum":0,"action":"backup"}"#)
            .await
            .status,
        400
    );
    assert_eq!(
        post(addr, jobs, r#"{"dbnum":8000,"action":"clear"}"#)
            .await
            .status,
        400
    );
    assert_eq!(
        post(addr, &format!("{jobs}?target=custom"), submit)
            .await
            .status,
        400
    );
    assert_eq!(
        get(addr, "/v1/history-archive/jobs/%2E%2E").await.status,
        400
    );
    assert_eq!(
        get(addr, "/v1/history-archive/status")
            .await
            .json::<Value>()["enabled"],
        false
    );
    assert_eq!(
        get(addr, "/v1/history-archive/generations")
            .await
            .json::<Value>()["generations"],
        json!([])
    );
    h.shutdown().await;
    let audit = std::fs::read_to_string(root.join("logs/gui/agent-audit.jsonl")).unwrap();
    assert!(!audit.contains(TOKEN));
    assert!(!audit.contains("target=custom"));
    assert!(audit.contains("history.archive"));
    assert!(audit.contains("bad_request"));
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_denies_commands_on_read_only_agent() {
    let root = temp_root("archive-read-only");
    let script = Script::default();
    let h = start_agent(
        test_config(&root),
        Box::new(ReadOnlyBackend(script.clone())),
    )
    .await
    .unwrap();
    script.push(BackendEvent::Snapshot(Box::new(stack_state(true))));
    wait_ready(h.local_addr()).await;
    for (url, body) in [
        ("/v1/config/apply", r#"{"history_archive_enabled":true}"#),
        (
            "/v1/history-archive/jobs",
            r#"{"dbnum":8000,"action":"rebuild"}"#,
        ),
        (
            "/v1/history-archive/jobs/X-01/control",
            r#"{"action":"cancel"}"#,
        ),
    ] {
        assert_eq!(post(h.local_addr(), url, body).await.status, 501);
    }
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_proxies_only_to_site_backend_and_records_operator() {
    use tokio::net::TcpListener;
    let root = temp_root("archive-real");
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let replies = [
        (
            "GET",
            "status",
            200,
            json!({"enabled":true,"offline":false,"dbnums":[],"jobs":[]}),
        ),
        ("GET", "generations", 200, json!({"generations":[]})),
        (
            "POST",
            "jobs",
            202,
            json!({"id":"batch-1","dbnum":8000,"state":"queued"}),
        ),
        (
            "GET",
            "jobs/batch-1",
            200,
            json!({"id":"batch-1","dbnum":8000,"state":"running"}),
        ),
        (
            "POST",
            "jobs/batch-1/control",
            200,
            json!({"id":"batch-1","dbnum":8000,"state":"paused"}),
        ),
        ("POST", "jobs", 409, json!({"message":"已有归档任务"})),
    ];
    let service = tokio::spawn(async move {
        for (method, path, status, data) in replies {
            let (mut conn, peer) = listener.accept().await.unwrap();
            assert!(peer.ip().is_loopback());
            let mut buf = Vec::new();
            let mut bytes = [0_u8; 1024];
            let (header, payload) = loop {
                let size = conn.read(&mut bytes).await.unwrap();
                assert_ne!(size, 0);
                buf.extend_from_slice(&bytes[..size]);
                let Some(pos) = buf.windows(4).position(|slice| slice == b"\r\n\r\n") else {
                    continue;
                };
                let headers = std::str::from_utf8(&buf[..pos]).unwrap();
                let len = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length: "))
                    .unwrap_or("0")
                    .parse::<usize>()
                    .unwrap();
                if buf.len() >= pos + 4 + len {
                    break (headers, &buf[pos + 4..]);
                }
            };
            assert!(
                header.starts_with(&format!("{method} /api/v1/history-archive/{path} HTTP/1.1"))
            );
            assert!(!header.to_lowercase().contains("authorization"));
            assert!(!header.contains(TOKEN));
            if method == "POST" {
                let body: Value = serde_json::from_slice(payload).unwrap();
                if path == "jobs" {
                    assert_eq!(
                        body,
                        json!({"action":"verify","dbnum":8000,"generation":"old-01"})
                    );
                } else {
                    assert_eq!(body, json!({"action":"pause"}));
                }
            }
            let body = data.to_string();
            conn.write_all(format!("HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        }
    });
    let script = Script::default();
    let h = start_agent(
        test_config(&root),
        Box::new(ScriptedBackend(script.clone())),
    )
    .await
    .unwrap();
    let mut state = stack_state(true);
    state
        .services
        .iter_mut()
        .find(|s| s.svc == SvcName::Backend)
        .unwrap()
        .port = port;
    script.push(BackendEvent::Snapshot(Box::new(state)));
    let addr = h.local_addr();
    wait_ready(addr).await;
    let base = "/v1/history-archive";
    let jobs = format!("{base}/jobs");
    let cmd = r#"{"action":"verify","dbnum":8000,"generation":"old-01"}"#;
    let r = get(addr, &format!("{base}/status")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(get(addr, &format!("{base}/generations")).await.status, 200);
    assert_eq!(post(addr, &jobs, cmd).await.status, 202);
    assert_eq!(
        get(addr, &format!("{jobs}/batch-1")).await.json::<Value>()["state"],
        "running"
    );
    assert_eq!(
        post(
            addr,
            &format!("{jobs}/batch-1/control"),
            r#"{"action":"pause"}"#
        )
        .await
        .json::<Value>()["state"],
        "paused"
    );
    let r = post(addr, &jobs, cmd).await;
    assert_eq!(r.status, 409);
    assert!(r.body.contains("已有归档任务"));
    service.await.unwrap();
    h.shutdown().await;
    let audit = std::fs::read_to_string(root.join("logs/gui/agent-audit.jsonl")).unwrap();
    let rows: Vec<Value> = audit
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|r| r["action"] == "history.archive")
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["args"]["dbnum"], 8000);
    assert_eq!(rows[0]["args"]["generation"], "old-01");
    assert_eq!(rows[0]["args"]["job_id"], "batch-1");
    assert_eq!(rows[0]["args"]["operator"], "agent");
    assert_eq!(rows[0]["result"], "accepted");
    assert_eq!(rows[1]["args"]["action"], "pause");
    assert_eq!(rows[1]["args"]["job_id"], "batch-1");
    assert_eq!(rows[2]["result"], "rejected");
    assert!(!audit.contains(TOKEN));
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archive_config_previews_and_applies_for_stopped_site() {
    let root = temp_root("archive-config");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();
    let mut stopped = stack_state(false);
    for svc in &mut stopped.services {
        svc.state = SvcState::Stopped;
        svc.pid = 0;
    }
    script.push(BackendEvent::Snapshot(Box::new(stopped)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let path = root.join("stack.toml");
    let cfg = "[backend]\nport=8022\n[backend.env]\nAIOS_HISTORY_MIN_FREE_MIB='0'\n";
    std::fs::write(&path, cfg).unwrap();
    let route = "/v1/config/apply";
    let enable = r#"{"history_archive_enabled":true,"dry_run":true}"#;
    let get_cfg = || get(addr, "/v1/config");
    assert_eq!(get_cfg().await.json::<Value>()["history_archive_enabled"], false);
    assert_eq!(post(addr, route, enable).await.status, 400);
    let runtime = root.join("bin/duckdb");
    std::fs::create_dir_all(&runtime).unwrap();
    let mut files = Vec::new();
    for name in ["duckdb.dll", "ducklake.duckdb_extension"] {
        let file = runtime.join(name);
        std::fs::write(&file, name).unwrap();
        files.push(json!({"path":format!("bin/duckdb/{name}"),"bytes":name.len(),
            "sha256":deploy_agent::upgrade_store::file_sha256(&file).unwrap()}));
    }
    std::fs::write(root.join("release.json"), json!({"name":"test","version":"1","files":files}).to_string()).unwrap();
    let dry = post(addr, route, enable).await;
    assert_eq!(dry.status, 200, "{}", dry.body);
    assert_eq!(dry.json::<Value>()["plan"]["restart_services"], json!([]));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), cfg);
    assert_eq!(post(addr, route, r#"{"history_archive_enabled":true}"#).await.status, 409);
    let apply = r#"{"history_archive_enabled":true,"confirm":true}"#;
    assert_eq!(post(addr, route, apply).await.status, 200);
    let current = get_cfg().await.json::<Value>();
    assert_eq!(current["history_archive_enabled"], true);
    assert!(!current.to_string().contains("history-archive"));
    let unchanged = std::fs::read_to_string(&path).unwrap();
    assert_eq!(post(addr, route, apply).await.json::<Value>()["mode"], "no_change");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), unchanged);
    assert_eq!(post(addr, route, r#"{"history_archive_enabled":false,"confirm":true}"#).await.status, 200);
    assert_eq!(get_cfg().await.json::<Value>()["history_archive_enabled"], false);
    assert!(!root.join("data/history-archive").exists());
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}
