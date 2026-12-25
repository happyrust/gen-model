//! 一键初始化原生 HTTP 编排器（`init_run.rs`）集成测试：
//! 用真实 `TcpListener` 模拟 `aios-server` HTTP 接口，验证：
//! 1. 混合故障（缺失库 + 入队 blocked + 解析失败 + 模型失败 + 前置系统库阻塞 + 正常库）自动跳过并继续，
//!    初始暂停队列只在整轮全部收尾后恢复暂停，且不受后端 30 条历史失败任务污染。
//! 2. 单库进度停滞上报 `stalled_secs`，调用 `POST /v1/jobs/{id}/skip` 后跳过该库继续后续库。
//! 3. 调用 `POST /v1/jobs/{id}/cancel` 安全取消剩余未入队库并恢复队列暂停。
//! 4. 持久化 `<id>.result.json` 在 `JobTable::load` 重新加载后完整保留 `InitReport`。

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deploy_agent::backend::{AgentBackend, BackendCommand, BackendEvent, EventSink, ServiceState, StackState};
use deploy_agent::config::InitRunnerTuning;
use deploy_agent::jobs::JobTable;
use deploy_agent::proto::{
    self, EXIT_PARTIAL, InitDbState, InitFailureStage, InitOutcome, JobState, ProjectInfo, ReasonCode, SvcName, SvcState, Urls,
};
use deploy_agent::token::{self, Token};
use deploy_agent::{AgentConfig, AgentHandle, start_agent};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "init-orch-test-token-123456";

struct Resp {
    status: u16,
    body: String,
}

impl Resp {
    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("应答解析失败（{e}）：{} {}", self.status, self.body))
    }
}

async fn http_call(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> Resp {
    request_with_pair(addr, method, path, body, None).await
}

async fn request_with_pair(addr: SocketAddr, method: &str, path: &str, body: Option<&str>, approval: Option<&str>) -> Resp {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAuthorization: Bearer {TOKEN}\r\nX-Client: TEST\\op\r\n");
    if let Some(key) = approval {
        head += &format!("X-Plant-Pair: {key}\r\n");
    }
    if let Some(b) = body {
        head += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len());
    }
    head += "\r\n";
    s.write_all(head.as_bytes()).await.unwrap();
    if let Some(b) = body {
        s.write_all(b.as_bytes()).await.unwrap();
    }
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("missing headers");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    Resp { status, body: String::from_utf8_lossy(&raw[split + 4..]).into_owned() }
}

async fn get(addr: SocketAddr, path: &str) -> Resp {
    http_call(addr, "GET", path, None).await
}

async fn post(addr: SocketAddr, path: &str, body: &str) -> Resp {
    http_call(addr, "POST", path, Some(body)).await
}

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-init-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct FakeBackendState {
    protected: bool,
    access_status: u16,
    checked: Vec<u32>,
    writes: Vec<(String, String)>,
    queue_paused: bool,
    pause_calls: usize,
    resume_calls: usize,
    execute_dbnums: Vec<u32>,
    execute_projects: Vec<String>,
    execute_delay_ms: u64,
    initialized: HashMap<u32, bool>,
    db_list: Vec<u32>,
    tasks: HashMap<String, VecDeque<Value>>,
    queue_rows: HashMap<u32, Value>,
    queue_blockers: Vec<Value>,
    error_records: Vec<Value>,
    blocked_enqueue: HashMap<u32, String>,
    batch_failures: HashMap<u32, Value>,
    extra_warnings: Vec<String>,
}

impl FakeBackendState {
    fn new(queue_paused: bool, db_list: Vec<u32>) -> Self {
        let initialized = db_list.iter().map(|&d| (d, false)).collect();
        Self {
            protected: false, access_status: 200, checked: Vec::new(), writes: Vec::new(),
            queue_paused,
            pause_calls: 0,
            resume_calls: 0,
            execute_dbnums: Vec::new(),
            execute_projects: Vec::new(),
            execute_delay_ms: 0,
            initialized,
            db_list,
            tasks: HashMap::new(),
            queue_rows: HashMap::new(),
            queue_blockers: Vec::new(),
            error_records: Vec::new(),
            blocked_enqueue: HashMap::new(),
            batch_failures: HashMap::new(),
            extra_warnings: Vec::new(),
        }
    }
}

async fn spawn_fake_backend(state: Arc<Mutex<FakeBackendState>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let st = state.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let Ok(n) = stream.read(&mut buf).await else { return };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or_default();
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let raw_path = parts.next().unwrap_or("/");
                let path = raw_path.split('?').next().unwrap_or("/");
                let body = req.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");

                let auth = req.lines().find_map(|v| v.strip_prefix("Authorization: Bearer ")).unwrap_or("");
                let deny = {
                    let mut g = st.lock().unwrap();
                    if method == "POST" && g.protected {
                        g.writes.push((path.into(), auth.into()));
                        !auth.starts_with("fixture.header.for-unit-tests-only-")
                    } else { false }
                };
                let (status, resp_json): (u16, Value) = match (method, path) {
                    _ if deny => (401, json!({"message":"bad token"})),
                    ("POST", "/api/v1/site-access/check") => {
                        let v: Value = serde_json::from_str(body).unwrap();
                        let mut g = st.lock().unwrap();
                        g.checked = serde_json::from_value(v["dbnums"].clone()).unwrap();
                        (g.access_status, json!({"allowed":g.access_status==200}))
                    }
                    ("GET", "/api/v1/health") => {
                        let g = st.lock().unwrap();
                        let mut bf = serde_json::Map::new();
                        for (k, v) in &g.batch_failures {
                            bf.insert(k.to_string(), v.clone());
                        }
                        (
                            200,
                            json!({
                                "status": "ok",
                                "mode": "serve",
                                "queue_paused": g.queue_paused,
                                "batch_failures": Value::Object(bf),
                            }),
                        )
                    }
                    ("GET", "/api/v1/dbnums") => {
                        let g = st.lock().unwrap();
                        let rows: Vec<Value> = g
                            .db_list
                            .iter()
                            .map(|&db| {
                                let init = *g.initialized.get(&db).unwrap_or(&false);
                                json!({
                                    "dbnum": db,
                                    "name": format!("/SITE-{db}"),
                                    "initialized": init,
                                    "pieces": if init { json!(128) } else { Value::Null },
                                    "model_verdict": if init { json!("in_sync") } else { Value::Null },
                                })
                            })
                            .collect();
                        (200, json!({ "dbnums": rows }))
                    }
                    ("POST", "/api/v1/queue/resume") => {
                        let mut g = st.lock().unwrap();
                        g.queue_paused = false;
                        g.resume_calls += 1;
                        (200, json!({ "paused": false }))
                    }
                    ("POST", "/api/v1/queue/pause") => {
                        let mut g = st.lock().unwrap();
                        g.queue_paused = true;
                        g.pause_calls += 1;
                        (200, json!({ "paused": true }))
                    }
                    ("POST", "/api/v1/update/execute") => {
                        let req_val: Value = serde_json::from_str(body).unwrap_or(Value::Null);
                        let req_proj = req_val.get("project").and_then(Value::as_str).unwrap_or_default().to_string();
                        let req_dbs: Vec<u32> = req_val
                            .get("dbnums")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(|x| x.as_u64().map(|n| n as u32)).collect())
                            .unwrap_or_default();
                        let delay = st.lock().unwrap().execute_delay_ms;
                        if delay > 0 {
                            tokio::time::sleep(Duration::from_millis(delay)).await;
                        }
                        let mut g = st.lock().unwrap();
                        g.execute_projects.push(req_proj);
                        let mut enqueued = Vec::new();
                        let mut blocked = Vec::new();
                        let warnings = g.extra_warnings.clone();
                        for db in req_dbs {
                            g.execute_dbnums.push(db);
                            if let Some(reason) = g.blocked_enqueue.get(&db) {
                                blocked.push(json!({ "dbnum": db, "reason": reason }));
                            } else if db != 7099 && db != 70 {
                                enqueued.push(json!({ "dbnum": db, "task_id": format!("task-{db}") }));
                            }
                        }
                        (
                            202,
                            json!({
                                "enqueued": enqueued,
                                "merged": [],
                                "already_covered": [],
                                "blocked": blocked,
                                "warnings": warnings,
                            }),
                        )
                    }
                    ("GET", p) if p.starts_with("/api/v1/tasks/") => {
                        let tid = p.trim_start_matches("/api/v1/tasks/");
                        let mut g = st.lock().unwrap();
                        if let Some(q) = g.tasks.get_mut(tid) {
                            let val = if q.len() > 1 { q.pop_front().unwrap() } else { q.front().cloned().unwrap_or_else(|| json!({ "state": "running" })) };
                            if val.get("state").and_then(Value::as_str) == Some("succeeded")
                                && let Some(db) = tid.strip_prefix("task-").and_then(|s| s.parse::<u32>().ok())
                            {
                                g.initialized.insert(db, true);
                            }
                            (200, val)
                        } else {
                            (404, json!({ "error": "not found" }))
                        }
                    }
                    ("GET", "/api/v1/queue") => {
                        let g = st.lock().unwrap();
                        let rows: Vec<Value> = g.queue_rows.values().cloned().collect();
                        (200, json!({ "paused": g.queue_paused, "rows": rows, "blockers": g.queue_blockers }))
                    }
                    ("GET", "/api/v1/error-log") => {
                        let db_filter = raw_path
                            .split("dbnum=")
                            .nth(1)
                            .and_then(|s| s.split('&').next())
                            .and_then(|s| s.parse::<u32>().ok());
                        let g = st.lock().unwrap();
                        let recs: Vec<Value> = g
                            .error_records
                            .iter()
                            .filter(|r| db_filter.is_none_or(|d| r.get("dbnum").and_then(Value::as_u64) == Some(u64::from(d))))
                            .cloned()
                            .collect();
                        (200, json!({ "records": recs }))
                    }
                    _ => (404, json!({ "error": "not found" })),
                };
                let body_s = resp_json.to_string();
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_s}",
                    body_s.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    port
}

struct LocalInitTestBackend {
    backend_port: u16,
    data_port: u16,
    queue_paused: bool,
    project_name: String,
    project_dir: String,
    pending_initial_pause: std::sync::atomic::AtomicBool,
}

impl AgentBackend for LocalInitTestBackend {
    fn start(&mut self, sink: EventSink) {
        let port = self.backend_port;
        let paused = self.queue_paused;
        let svcs = [
            (SvcName::Database, 5391),
            (SvcName::Backend, port),
            (SvcName::RsServer, self.data_port),
            (SvcName::Frontend, 5394),
        ]
        .into_iter()
        .map(|(svc, p)| ServiceState {
            svc,
            enabled: true,
            state: SvcState::Ok,
            reason_code: ReasonCode::None,
            reason: String::new(),
            checked: String::new(),
            next: String::new(),
            port: p,
            pid: 1000 + p as u32,
            ours: true,
            started_at: Some(SystemTime::now()),
            version: "0.1.65".into(),
            log: String::new(),
        })
        .collect();
        let stack = StackState {
            generated_at: SystemTime::now(),
            elapsed_ms: 10,
            stack_version: "0.4.0".into(),
            first_run: false,
            name: "TEST".into(),
            root: "D:\\test".into(),
            project: Some(ProjectInfo {
                name: self.project_name.clone(),
                dir: self.project_dir.clone(),
                code: "TST".into(),
                mdb: "ALL".into(),
                ..Default::default()
            }),
            urls: Urls::default(),
            lock: Default::default(),
            backend: Some(proto::BackendHealth {
                status: "ok".into(),
                worker_alive: true,
                queue_paused: paused,
                room_status: "ready".into(),
                ..Default::default()
            }),
            backend_config_generated: true,
            backend_exe_note: String::new(),
            drift: Vec::new(),
            guard: Default::default(),
            services: svcs,
        };
        sink.send(BackendEvent::Snapshot(Box::new(stack)));
    }

    fn send(&self, _cmd: BackendCommand) {}
    fn shutdown(&mut self) {}
    fn label(&self) -> &'static str {
        "真实服务（测试）"
    }
    fn supports_local_init(&self) -> bool {
        true
    }
    fn take_pending_initial_pause(&self) -> bool {
        self.pending_initial_pause.swap(false, std::sync::atomic::Ordering::SeqCst)
    }
}

async fn start_test_agent_with(
    root: &PathBuf,
    backend_port: u16,
    queue_paused: bool,
    project_name: &str,
    project_dir: &str,
    pending_initial_pause: bool,
    tuning: InitRunnerTuning,
) -> AgentHandle {
    start_with_data(root, backend_port, 5393, queue_paused, project_name, project_dir, pending_initial_pause, tuning).await
}

#[allow(clippy::too_many_arguments)]
async fn start_with_data(
    root: &PathBuf, backend_port: u16, data_port: u16, queue_paused: bool,
    project_name: &str, project_dir: &str, pending_initial_pause: bool, tuning: InitRunnerTuning,
) -> AgentHandle {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.write_agent_log = false;
    cfg.init_tuning = tuning;
    token::write(&cfg.token_path(), &Token::from_text(TOKEN), false).unwrap();
    let backend = LocalInitTestBackend {
        backend_port,
        data_port,
        queue_paused,
        project_name: project_name.into(),
        project_dir: project_dir.to_string(),
        pending_initial_pause: std::sync::atomic::AtomicBool::new(pending_initial_pause),
    };
    let h = start_agent(cfg, Box::new(backend)).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if get(h.local_addr(), "/v1/status").await.status == 200 {
            return h;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("agent not ready");
}

async fn start_test_agent(root: &PathBuf, backend_port: u16, queue_paused: bool, tuning: InitRunnerTuning) -> AgentHandle {
    start_test_agent_with(root, backend_port, queue_paused, "TestProj", "", false, tuning).await
}

async fn wait_job_done(addr: SocketAddr, id: u64) -> proto::JobDetail {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let d: proto::JobDetail = get(addr, &format!("/v1/jobs/{id}")).await.json();
        if !d.job.state.is_active() {
            return d;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("job {id} timed out");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_fault_batch_skips_errors_preserves_queue_pause_and_ignores_history() {
    let root = temp_root("mixed");
    let st = Arc::new(Mutex::new(FakeBackendState::new(true, vec![7001, 7002, 7003, 7004, 7005, 7006])));
    {
        let mut g = st.lock().unwrap();
        for i in 1..=30 {
            g.error_records.push(json!({
                "id": format!("hist-bf-{i}"),
                "task_id": format!("hist-task-{i}"),
                "dbnum": 7001,
                "reason": "历史失败（不应干扰本轮）",
            }));
        }
        g.blocked_enqueue.insert(7002, "身份歧义：文件与登记表不一致".into());

        g.tasks.insert(
            "task-7001".into(),
            VecDeque::from([
                json!({ "state": "running", "current_stage": "data_ingest", "data_progress": { "done": 1, "total": 2 } }),
                json!({ "state": "succeeded" }),
            ]),
        );
        g.tasks.insert(
            "task-7003".into(),
            VecDeque::from([
                json!({ "state": "running", "current_stage": "data_ingest" }),
                json!({ "state": "failed", "current_stage": "data_ingest", "result": { "batch": { "message": "库文件页头损坏" } } }),
            ]),
        );
        g.error_records.push(json!({ "id": "bf-7003-cur", "task_id": "task-7003", "dbnum": 7003, "reason": "库文件页头损坏" }));

        g.tasks.insert(
            "task-7004".into(),
            VecDeque::from([
                json!({ "state": "running", "current_stage": "model_gen", "units_done": 3, "total_units": 10 }),
                json!({ "state": "failed", "current_stage": "model_gen", "result": { "error": "模型网格导出异常" } }),
            ]),
        );
        g.error_records.push(json!({ "id": "bf-7004-cur", "task_id": "task-7004", "dbnum": 7004, "reason": "模型网格导出异常" }));

        g.tasks.insert(
            "task-7005".into(),
            VecDeque::from([json!({ "state": "queued" })]),
        );
        g.queue_rows.insert(
            7005,
            json!({ "dbnum": 7005, "task_id": "task-7005", "state": "queued", "phase": "design", "stage": "queued", "blocked_by_phase": "meta", "waiting_on": [5100] }),
        );
        g.queue_blockers.push(json!({ "phase": "meta", "dbnum": 5100, "task_id": "task-5100", "message": "SYST 解析失败" }));

        g.tasks.insert(
            "task-7006".into(),
            VecDeque::from([
                json!({ "state": "running", "current_stage": "model_gen", "units_done": 10, "total_units": 10 }),
                json!({ "state": "succeeded" }),
            ]),
        );
    }

    let backend_port = spawn_fake_backend(st.clone()).await;
    let tuning = InitRunnerTuning {
        poll_interval: Duration::from_millis(15),
        stall_threshold: Duration::from_secs(10),
        disconnect_abort: Duration::from_secs(5),
    };
    let h = start_test_agent(&root, backend_port, true, tuning).await;
    let addr = h.local_addr();

    let r = post(
        addr,
        "/v1/jobs",
        r#"{"kind":"init","args":{"dbnums":[7001,9999,7002,7003,7004,7005,7006]},"confirm":true}"#,
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let job_id = r.json::<proto::JobAccepted>().job_id;

    let detail = wait_job_done(addr, job_id).await;
    assert_eq!(detail.job.state, JobState::Done);
    assert_eq!(detail.job.exit_code, Some(EXIT_PARTIAL), "部分完成返回退出码 7");

    let report = detail.job.init.as_ref().expect("必须存在 InitReport");
    assert_eq!(report.outcome, InitOutcome::Partial);
    assert!(report.queue_temporarily_resumed);
    assert_eq!((report.total, report.succeeded, report.failed, report.blocked), (7, 2, 2, 3));

    let by_db: HashMap<u32, _> = report.entries.iter().map(|e| (e.dbnum, e)).collect();
    assert_eq!(by_db[&7001].state, InitDbState::Succeeded);
    assert_eq!(by_db[&7006].state, InitDbState::Succeeded);
    assert_eq!((by_db[&9999].state, by_db[&9999].stage), (InitDbState::Blocked, Some(InitFailureStage::Preflight)));
    assert_eq!((by_db[&7002].state, by_db[&7002].stage), (InitDbState::Blocked, Some(InitFailureStage::Enqueue)));
    assert_eq!(
        (by_db[&7003].state, by_db[&7003].stage, by_db[&7003].failure_id.as_deref(), by_db[&7003].error.as_deref()),
        (InitDbState::Failed, Some(InitFailureStage::DataIngest), Some("bf-7003-cur"), Some("库文件页头损坏"))
    );
    assert_eq!(
        (by_db[&7004].state, by_db[&7004].stage, by_db[&7004].failure_id.as_deref()),
        (InitDbState::Failed, Some(InitFailureStage::ModelGen), Some("bf-7004-cur"))
    );
    assert_eq!(
        (by_db[&7005].state, by_db[&7005].stage),
        (InitDbState::Blocked, Some(InitFailureStage::Prerequisite))
    );
    assert!(by_db[&7005].error.as_deref().unwrap_or_default().contains("SYST 解析失败"));

    {
        let g = st.lock().unwrap();
        assert_eq!((g.resume_calls, g.pause_calls, g.queue_paused), (1, 1, true));
        assert_eq!(g.execute_dbnums, vec![7001, 7002, 7003, 7004, 7005, 7006]);
        assert_eq!(g.initialized.get(&7001), Some(&true));
        assert_eq!(g.initialized.get(&7006), Some(&true));
    }

    let list: proto::JobList = get(addr, "/v1/jobs?limit=10").await.json();
    let listed = list.jobs.iter().find(|j| j.id == job_id).unwrap();
    assert!(listed.init.as_ref().unwrap().entries.is_empty());
    assert_eq!(listed.init.as_ref().unwrap().succeeded, 2);

    h.shutdown().await;

    let (reloaded, _) = JobTable::load(root.join("run").join("gui").join("jobs"));
    let back = reloaded.get(job_id).unwrap();
    assert_eq!(back.init.as_ref().unwrap().entries.len(), 7);
    assert_eq!(back.result.as_ref().unwrap().init.as_ref().unwrap().entries.len(), 7);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_dbnum_raises_warning_and_manual_skip_advances_to_next() {
    let root = temp_root("skip");
    let st = Arc::new(Mutex::new(FakeBackendState::new(false, vec![8001, 8002])));
    {
        let mut g = st.lock().unwrap();
        g.tasks.insert(
            "task-8001".into(),
            VecDeque::from([json!({ "state": "running", "current_stage": "model_gen", "units_done": 1, "total_units": 100 })]),
        );
        g.tasks.insert(
            "task-8002".into(),
            VecDeque::from([json!({ "state": "succeeded" })]),
        );
    }

    let backend_port = spawn_fake_backend(st.clone()).await;
    let tuning = InitRunnerTuning {
        poll_interval: Duration::from_millis(15),
        stall_threshold: Duration::from_millis(60),
        disconnect_abort: Duration::from_secs(5),
    };
    let h = start_test_agent(&root, backend_port, false, tuning).await;
    let addr = h.local_addr();

    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[8001,8002]},"confirm":true}"#).await;
    assert_eq!(r.status, 202);
    let job_id = r.json::<proto::JobAccepted>().job_id;

    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let d: proto::JobDetail = get(addr, &format!("/v1/jobs/{job_id}")).await.json();
        if d.job.init.as_ref().and_then(|i| i.stalled_secs).is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "未检测到停滞告警");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let skip_resp = post(addr, &format!("/v1/jobs/{job_id}/skip"), r#"{"dbnum":8001}"#).await;
    assert_eq!(skip_resp.status, 202, "{}", skip_resp.body);

    let detail = wait_job_done(addr, job_id).await;
    assert_eq!(detail.job.exit_code, Some(EXIT_PARTIAL));
    let report = detail.job.init.unwrap();
    assert_eq!(report.outcome, InitOutcome::Partial);
    assert_eq!(report.skipped_by_user, 1);
    assert_eq!(report.succeeded, 1);
    assert_eq!((report.entries[0].state, report.entries[0].stage), (InitDbState::SkippedByUser, Some(InitFailureStage::UserSkipped)));
    assert_eq!(report.entries[1].state, InitDbState::Succeeded);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stops_remaining_without_enqueuing_and_restores_pause() {
    let root = temp_root("cancel");
    let st = Arc::new(Mutex::new(FakeBackendState::new(true, vec![9001, 9002, 9003])));
    {
        let mut g = st.lock().unwrap();
        g.tasks.insert(
            "task-9001".into(),
            VecDeque::from([json!({ "state": "running", "current_stage": "data_ingest" })]),
        );
        g.tasks.insert("task-9002".into(), VecDeque::from([json!({ "state": "succeeded" })]));
        g.tasks.insert("task-9003".into(), VecDeque::from([json!({ "state": "succeeded" })]));
    }

    let backend_port = spawn_fake_backend(st.clone()).await;
    let tuning = InitRunnerTuning {
        poll_interval: Duration::from_millis(15),
        stall_threshold: Duration::from_secs(10),
        disconnect_abort: Duration::from_secs(5),
    };
    let h = start_test_agent(&root, backend_port, true, tuning).await;
    let addr = h.local_addr();

    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[9001,9002,9003]},"confirm":true}"#).await;
    assert_eq!(r.status, 202);
    let job_id = r.json::<proto::JobAccepted>().job_id;

    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        let d: proto::JobDetail = get(addr, &format!("/v1/jobs/{job_id}")).await.json();
        if d.job.init.as_ref().is_some_and(|i| i.current_dbnum == Some(9001) && i.running == 1) {
            break;
        }
        assert!(Instant::now() < deadline, "9001 未进入 running");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let cancel_resp = post(addr, &format!("/v1/jobs/{job_id}/cancel"), "{}").await;
    assert_eq!(cancel_resp.status, 202, "{}", cancel_resp.body);

    let detail = wait_job_done(addr, job_id).await;
    assert_eq!(detail.job.state, JobState::Cancelled);
    let report = detail.job.init.unwrap();
    assert_eq!(report.outcome, InitOutcome::Cancelled);
    assert_eq!(report.cancelled, 3);

    {
        let g = st.lock().unwrap();
        assert_eq!(g.execute_dbnums, vec![9001], "取消后不得再向后端提交 9002、9003");
        assert_eq!((g.resume_calls, g.pause_calls, g.queue_paused), (1, 1, true));
    }

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_regressions_project_name_initial_pause_yielded_404_skip_and_empty_blockers() {
    let root = temp_root("review-reg");
    let st = Arc::new(Mutex::new(FakeBackendState::new(false, vec![70, 7009, 7010, 7011, 7012, 7013, 7099])));
    {
        let mut g = st.lock().unwrap();
        g.execute_delay_ms = 120;
        g.extra_warnings = vec!["目录版本核对已随本次执行另起任务".into(), "dbnum=7001: 外部参考库未入队".into()];
        g.error_records.push(json!({
            "id": "old-bf-7011",
            "task_id": "old-task-7011",
            "dbnum": 7011,
            "event": "batch_failure",
            "at": "2020-01-01T00:00:00Z",
            "reason": "历史旧失败不应污染",
        }));
        g.error_records.push(json!({
            "id": "spatial_reconcile_7013",
            "task_id": "other-7013",
            "dbnum": 7013,
            "event": "side_effect_dead_letter",
            "last_at": "2099-01-01T00:00:00+08:00",
            "reason": "空间对齐死信不应误作批失败",
        }));
        g.batch_failures.insert(
            7013,
            json!({
                "streak": 1,
                "parked": false,
                "cause": "ingest",
                "reason": "health batch_failures 最新 last_at 错因",
                "first_at": "2020-01-01T00:00:00Z",
                "last_at": "2099-01-01T00:00:00+08:00",
            }),
        );

        g.queue_blockers.push(json!({ "phase": "design", "dbnum": 7003, "message": "同相旧设计库错误" }));
        g.tasks.insert(
            "task-7009".into(),
            VecDeque::from([
                json!({ "state": "queued" }),
                json!({ "state": "running", "current_stage": "model_gen", "units_done": 1, "total_units": 2 }),
                json!({ "state": "succeeded" }),
            ]),
        );
        g.queue_rows.insert(
            7009,
            json!({ "dbnum": 7009, "task_id": "task-7009", "state": "queued", "phase": "design", "stage": "meta_wait", "blocked_by_phase": "design", "waiting_on": [7003] }),
        );

        g.tasks.insert(
            "task-7010".into(),
            VecDeque::from([
                json!({ "state": "running", "current_stage": "data_ingest" }),
                json!({ "state": "succeeded" }),
            ]),
        );

        g.tasks.insert("task-7011".into(), VecDeque::from([json!({ "state": "yielded" })]));
        g.tasks.insert("task-7013".into(), VecDeque::from([json!({ "state": "failed" })]));
    }

    let backend_port = spawn_fake_backend(st.clone()).await;
    let tuning = InitRunnerTuning {
        poll_interval: Duration::from_millis(15),
        stall_threshold: Duration::from_secs(10),
        disconnect_abort: Duration::from_secs(5),
    };
    let h = start_test_agent_with(&root, backend_port, false, "TestProj", "REAL_PROJECT_DIR", true, tuning).await;
    let addr = h.local_addr();

    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[70,7009,7010,7011,7012,7013,7099]},"confirm":true}"#).await;
    assert_eq!(r.status, 202);
    let job_id = r.json::<proto::JobAccepted>().job_id;

    assert_eq!(post(addr, &format!("/v1/jobs/{job_id}/skip"), r#"{"dbnum":0}"#).await.status, 400);
    assert_eq!(post(addr, &format!("/v1/jobs/{job_id}/skip"), r#"{"dbnum":4294967295}"#).await.status, 400);

    tokio::time::sleep(Duration::from_millis(20)).await;
    let skip_ok = post(addr, &format!("/v1/jobs/{job_id}/skip"), r#"{"dbnum":7010}"#).await;
    assert_eq!(skip_ok.status, 202);

    let detail = wait_job_done(addr, job_id).await;
    assert_eq!(detail.job.state, JobState::Done);
    let report = detail.job.init.unwrap();
    let by_db: HashMap<u32, _> = report.entries.iter().map(|e| (e.dbnum, e)).collect();

    assert_eq!(by_db[&7009].state, InitDbState::Succeeded, "同相 design 7003 blocker 不得误阻塞 7009");
    assert_eq!(by_db[&7010].state, InitDbState::SkippedByUser, "入队期间点击跳过不得被清零吞掉");
    assert_eq!(by_db[&7011].state, InitDbState::Failed);
    assert!(by_db[&7011].failure_id.is_none(), "历史旧 failure_id 不得污染 yielded 任务");
    assert!(by_db[&7011].error.as_deref().unwrap_or_default().contains("yielded"));
    assert_eq!(by_db[&7012].state, InitDbState::Failed, "连续 404 应有界退出");
    assert!(by_db[&7012].error.as_deref().unwrap_or_default().contains("连续缺失"));
    assert_eq!(by_db[&7013].state, InitDbState::Failed);
    assert_eq!(by_db[&7013].error.as_deref(), Some("health batch_failures 最新 last_at 错因"));
    assert!(by_db[&7013].failure_id.is_none(), "side_effect_dead_letter 不得被误用");
    assert_eq!(by_db[&7099].state, InitDbState::Blocked);
    assert!(!by_db[&7099].error.as_deref().unwrap_or_default().contains("目录版本核对"), "无关全局 warning 不得误归因");
    assert_eq!(by_db[&70].state, InitDbState::Blocked);
    assert!(!by_db[&70].error.as_deref().unwrap_or_default().contains("7001"), "dbnum=7001 不得前缀撞号匹配到 70");

    {
        let g = st.lock().unwrap();
        assert!(!g.execute_projects.is_empty());
        assert!(g.execute_projects.iter().all(|p| p == "TestProj"), "初始化请求应使用 project.name，实际为 {:?}", g.execute_projects);
        assert_eq!(g.pause_calls, 1, "H2: 接管 pending_initial_pause 后整轮结束须暂停队列 1 次");
    }

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn init_uses_project_dir_when_project_name_is_blank() {
    let root = temp_root("project-dir-fallback");
    let st = Arc::new(Mutex::new(FakeBackendState::new(false, vec![7100])));
    st.lock().unwrap().tasks.insert("task-7100".into(), VecDeque::from([json!({ "state": "succeeded" })]));
    let backend_port = spawn_fake_backend(st.clone()).await;
    let tuning = InitRunnerTuning {
        poll_interval: Duration::from_millis(15),
        stall_threshold: Duration::from_secs(10),
        disconnect_abort: Duration::from_secs(5),
    };
    let h = start_test_agent_with(&root, backend_port, false, "  ", "  AMS_DIR  ", false, tuning).await;
    let addr = h.local_addr();
    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[7100]},"confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let detail = wait_job_done(addr, r.json::<proto::JobAccepted>().job_id).await;
    assert_eq!(detail.job.state, JobState::Done);
    assert_eq!(detail.job.init.unwrap().entries[0].state, InitDbState::Succeeded);
    assert_eq!(st.lock().unwrap().execute_projects, ["AMS_DIR"]);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m1_m3_prerequisite_and_wildcard_skip_regressions() {
    let root = temp_root("m1-m3");
    let st = Arc::new(Mutex::new(FakeBackendState::new(false, vec![7101, 7102, 7103, 7104])));
    {
        let mut g = st.lock().unwrap();
        g.execute_delay_ms = 120;
        g.blocked_enqueue.insert(7101, "入队预检冲突".into());
        g.tasks.insert("task-7102".into(), VecDeque::from([json!({ "state": "succeeded" })]));
        g.tasks.insert("task-7103".into(), VecDeque::from([json!({ "state": "queued" })]));
        g.tasks.insert("task-7104".into(), VecDeque::from([json!({ "state": "queued" })]));
        g.queue_blockers = vec![
            json!({ "phase": "design", "dbnum": 7103, "message": "同相当前库旧错" }),
            json!({ "phase": "meta", "dbnum": 5100, "message": "SYST 元数据阻塞" }),
        ];
        g.queue_rows.insert(
            7103,
            json!({ "dbnum": 7103, "task_id": "task-7103", "state": "queued", "phase": "design", "blocked_by_phase": "design", "waiting_on": [7103] }),
        );
        g.queue_rows.insert(
            7104,
            json!({ "dbnum": 7104, "task_id": "task-7104", "state": "queued", "phase": "design", "blocked_by_phase": "meta", "waiting_on": [5100] }),
        );
        g.queue_rows.insert(
            5101,
            json!({ "dbnum": 5101, "task_id": "t-5101", "state": "queued", "phase": "meta", "blocked_by_phase": "meta" }),
        );
    }

    let backend_port = spawn_fake_backend(st.clone()).await;
    let tuning = InitRunnerTuning {
        poll_interval: Duration::from_millis(15),
        stall_threshold: Duration::from_secs(10),
        disconnect_abort: Duration::from_secs(5),
    };
    let h = start_test_agent(&root, backend_port, false, tuning).await;
    let addr = h.local_addr();

    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[7101,7102,7103,7104]},"confirm":true}"#).await;
    assert_eq!(r.status, 202);
    let job_id = r.json::<proto::JobAccepted>().job_id;

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let d: proto::JobDetail = get(addr, &format!("/v1/jobs/{job_id}")).await.json();
        if d.job.init.as_ref().is_some_and(|i| i.current_dbnum == Some(7101)) {
            break;
        }
        assert!(Instant::now() < deadline, "7101 未进入入队阶段");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let skip_wild = post(addr, &format!("/v1/jobs/{job_id}/skip"), "{}").await;
    assert_eq!(skip_wild.status, 202, "{}", skip_wild.body);

    let detail = wait_job_done(addr, job_id).await;
    assert_eq!(detail.job.state, JobState::Done);
    let report = detail.job.init.unwrap();
    let by_db: HashMap<u32, _> = report.entries.iter().map(|e| (e.dbnum, e)).collect();
    assert_eq!((by_db[&7101].state, by_db[&7101].stage), (InitDbState::Blocked, Some(InitFailureStage::Enqueue)));
    assert_eq!(by_db[&7102].state, InitDbState::Succeeded, "M3: 入队 blocked 提前跳过后残余通配符 skip 不得误跳过下一库 7102");
    assert_eq!((by_db[&7103].state, by_db[&7103].stage), (InitDbState::Blocked, Some(InitFailureStage::Prerequisite)));
    assert!(by_db[&7103].error.as_deref().unwrap_or_default().contains("同相当前库旧错"));
    assert_eq!((by_db[&7104].state, by_db[&7104].stage), (InitDbState::Blocked, Some(InitFailureStage::Prerequisite)));
    assert!(by_db[&7104].error.as_deref().unwrap_or_default().contains("SYST 元数据阻塞"));

    // 负向对照：前置 meta 存在无 blocked_by_phase 的真实重试行时，不得误判 7105 阻塞
    let root2 = temp_root("m1-neg");
    let st2 = Arc::new(Mutex::new(FakeBackendState::new(false, vec![7105])));
    {
        let mut g = st2.lock().unwrap();
        g.queue_blockers = vec![json!({ "phase": "meta", "dbnum": 5100, "message": "临时失败重试中" })];
        g.queue_rows.insert(
            5100,
            json!({ "dbnum": 5100, "task_id": "t-5100", "state": "queued", "phase": "meta" }),
        );
        g.queue_rows.insert(
            7105,
            json!({ "dbnum": 7105, "task_id": "task-7105", "state": "queued", "phase": "design", "blocked_by_phase": "meta", "waiting_on": [5100] }),
        );
        g.tasks.insert(
            "task-7105".into(),
            VecDeque::from([
                json!({ "state": "queued" }),
                json!({ "state": "running" }),
                json!({ "state": "succeeded" }),
            ]),
        );
    }
    let bp2 = spawn_fake_backend(st2).await;
    let h2 = start_test_agent(&root2, bp2, false, tuning).await;
    let r2 = post(h2.local_addr(), "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[7105]},"confirm":true}"#).await;
    assert_eq!(r2.status, 202);
    let d2 = wait_job_done(h2.local_addr(), r2.json::<proto::JobAccepted>().job_id).await;
    assert_eq!(d2.job.init.unwrap().entries[0].state, InitDbState::Succeeded);

    h2.shutdown().await;
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root2);
    let _ = std::fs::remove_dir_all(&root);
}

const PAIRED_ACCESS: &str = "fixture-data-service-access-ephemeral-0001";
const PAIR_SECRET: &str = "fixture-pair-claim-ephemeral-secret-0001";

async fn fake_issuer(expire_on: usize) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let calls = observed.clone();
    tokio::spawn(async move {
        let mut count = 0;
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut bytes=vec![0;16384];
            let n=stream.read(&mut bytes).await.unwrap();
            let req=String::from_utf8_lossy(&bytes[..n]);
            let path=req.lines().next().unwrap().split_whitespace().nth(1).unwrap();
            let auth=req.lines().find_map(|l|l.strip_prefix("Authorization: Bearer "));
            let data: Value=serde_json::from_str(req.split_once("\r\n\r\n").unwrap().1).unwrap();
            calls.lock().unwrap().push(path.to_owned());
            let (status,reply)=match path {
                "/auth/pair/begin" if auth.is_none() => (200,json!({"code":"TESTabcdefgh","secret":PAIR_SECRET,"mdb":"/ALL","project":"TestProj","namespace":"test-ns"})),
                "/auth/pair/claim" if auth.is_none() && data["secret"]==PAIR_SECRET && data["code"]=="TESTabcdefgh" => (200,json!({"access_token":PAIRED_ACCESS})),
                "/auth/model-ticket" if auth==Some(PAIRED_ACCESS) => {
                    count+=1;
                    if count>=expire_on {(401,json!({"message":PAIRED_ACCESS}))}
                    else {(200,json!({"ticket":format!("fixture.header.for-unit-tests-only-{count}")}))}
                },
                "/auth/logout" if auth==Some(PAIRED_ACCESS) => (200,json!({"signed_out":true})),
                _ => (403,json!({})),
            };
            let msg=reply.to_string();
            let out=format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{msg}",msg.len());
            let _=stream.write_all(out.as_bytes()).await;
        }
    });
    (port,observed)
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn paired_batches_are_single_use_preflighted_and_do_not_persist_credentials() {
    for (tag, status, expire) in [("allow",200,20),("deny",403,20),("conflict",409,20),("offline",503,20),("expired",200,3),("pause_fail",200,4)] {
        let root=temp_root(tag);
        let st=Arc::new(Mutex::new(FakeBackendState::new(true,vec![7997,8000])));
        {
            let mut g=st.lock().unwrap();
            g.initialized.insert(7997,true);
            g.tasks.insert("task-8000".into(),VecDeque::from([json!({"state":"succeeded"})]));
            g.protected=true;
            g.access_status=status;
        }
        let (data_port,calls)=fake_issuer(expire).await;
        let port=spawn_fake_backend(st.clone()).await;
        let tuning=InitRunnerTuning {poll_interval:Duration::from_millis(15),stall_threshold:Duration::from_secs(10),disconnect_abort:Duration::from_secs(3)};
        let h=start_with_data(&root,port,data_port,true,"TestProj","",false,tuning).await;
        let addr=h.local_addr();
        let request=json!({"kind":"init","args":{"dbnums":[7997,8000]},"confirm":true}).to_string();
        let pair=post(addr,"/v1/rs-server/model-pair",&request).await;
        assert_eq!(pair.status,200,"{tag} {}",pair.body);
        assert!(!pair.body.contains(PAIR_SECRET));
        let response:Value=pair.json();
        let approval=response["approval"].as_str().unwrap();
        let changed=request.replace("8000","8001");
        assert_eq!(request_with_pair(addr,"POST","/v1/jobs",Some(&changed),Some(approval)).await.status,409);
        let accepted=request_with_pair(addr,"POST","/v1/jobs",Some(&request),Some(approval)).await;
        assert_eq!(accepted.status,202,"{tag} {}",accepted.body);
        let id=accepted.json::<Value>()["job_id"].as_u64().unwrap();
        let detail=wait_job_done(addr,id).await;
        let report=detail.job.init.as_ref().unwrap();
        assert_eq!(report.entries[0].state,InitDbState::AlreadyInitialized);
        assert_eq!(request_with_pair(addr,"POST","/v1/jobs",Some(&request),Some(approval)).await.status,409);
        for _ in 0..50 {
            if calls.lock().unwrap().iter().any(|s|s=="/auth/logout"){break;}
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(calls.lock().unwrap().iter().filter(|s|s.as_str()=="/auth/logout").count(),1);
        {
            let g=st.lock().unwrap();
            assert_eq!(g.checked,vec![8000]);
            if tag=="pause_fail" {
                assert_eq!(g.execute_dbnums,vec![8000]);
                assert_eq!((g.resume_calls,g.pause_calls),(1,0));
                assert_eq!(report.outcome,InitOutcome::Failed);
                assert!(report.global_abort_reason.as_deref().unwrap().contains("恢复队列暂停"));
            } else if tag=="allow" {
                assert_eq!(g.execute_dbnums,vec![8000]);
                assert_eq!((g.resume_calls,g.pause_calls),(1,1));
                assert!(g.queue_paused);
                assert_eq!(g.writes.len(),4);
                assert_eq!(report.entries[1].state,InitDbState::Succeeded);
            } else {
                assert!(g.execute_dbnums.is_empty());
                if tag!="expired"{assert_eq!((g.resume_calls,g.pause_calls),(0,0));}
                assert!(report.global_abort_reason.as_deref().is_some_and(|s|s.contains(&format!("HTTP {}",if tag=="expired"{401}else{status}))));
            }
            for (i,(_,token)) in g.writes.iter().enumerate() {
                assert_eq!(token,&format!("fixture.header.for-unit-tests-only-{}",i+1));
            }
        }
        let saved=get(addr,&format!("/v1/jobs/{id}")).await.body;
        for value in [approval,PAIR_SECRET,PAIRED_ACCESS,"fixture.header.for-unit-tests-only"] {
            assert!(!saved.contains(value));
            assert!(!accepted.body.contains(value));
        }
        h.shutdown().await;
        fn check_dir(dir:&std::path::Path,handle:&str) {
            for item in std::fs::read_dir(dir).unwrap() {
                let p=item.unwrap().path();
                if p.is_dir(){check_dir(&p,handle);continue;}
                let raw=std::fs::read(p).unwrap();
                let text=String::from_utf8_lossy(&raw);
                for value in [handle,PAIR_SECRET,PAIRED_ACCESS,"fixture.header.for-unit-tests-only"] {assert!(!text.contains(value));}
            }
        }
        check_dir(&root,approval);
        std::fs::remove_dir_all(root).unwrap();
    }
}
