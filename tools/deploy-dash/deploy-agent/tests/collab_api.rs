//! 异地协同的代理接口（规范 046 第 8.3.2、8.3.3 节）。
//! 转发用本测试里起的假后端（本地 TcpListener 回放固定 JSON），不连真后端。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deploy_agent::backend::{AgentBackend, BackendCommand, BackendEvent, EventSink, ServiceState, StackState};
use deploy_agent::mock::{MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName, ReasonCode, SvcName, SvcState, Urls};
use deploy_agent::token::{self, Token};
use deploy_agent::{AgentConfig, AgentHandle, start_agent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "fake-token-for-tests-0123456789";
const SENTINEL_PW: &str = "SENTINEL-broker-password";
const SENTINEL_SECRET: &str = "SENTINEL-shared-secret-0123456789abcd";

struct Resp {
    status: u16,
    body: String,
}

impl Resp {
    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("应答认不出（{e}）：{} {}", self.status, self.body))
    }
    fn error(&self) -> String {
        self.json::<proto::ErrorBody>().error
    }
}

async fn call(addr: SocketAddr, method: &str, path: &str, body: Option<&str>) -> Resp {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nX-Client: TEST-PC\\tester\r\nAuthorization: Bearer {TOKEN}\r\n");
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
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("应答没有头部结束标记");
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    Resp { status, body: String::from_utf8_lossy(&raw[split + 4..]).into_owned() }
}

async fn get(addr: SocketAddr, path: &str) -> Resp {
    call(addr, "GET", path, None).await
}

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-collab-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn test_config(root: &PathBuf) -> AgentConfig {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.unauthorized_delay = Duration::from_millis(1);
    cfg.long_poll_max = Duration::from_secs(1);
    token::write(&cfg.token_path(), &Token::from_text(TOKEN), false).unwrap();
    cfg
}

async fn start_mock(root: &PathBuf) -> AgentHandle {
    let backend = MockBackend::new(MockOptions { start: FixtureName::RunningHealthy, ..Default::default() });
    let h = start_agent(test_config(root), Box::new(backend)).await.unwrap();
    wait_ready(h.local_addr()).await;
    h
}

async fn wait_ready(addr: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if get(addr, "/v1/status").await.status == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("代理 5 秒内没有第一份快照");
}

#[derive(Clone, Default)]
struct Script {
    sink: Arc<Mutex<Option<EventSink>>>,
}

impl Script {
    fn push(&self, ev: BackendEvent) {
        self.sink.lock().unwrap().as_ref().expect("后端还没 start").send(ev);
    }
}

struct ScriptedBackend(Script);

impl AgentBackend for ScriptedBackend {
    fn start(&mut self, sink: EventSink) {
        *self.0.sink.lock().unwrap() = Some(sink);
    }
    fn send(&self, _cmd: BackendCommand) {}
    fn shutdown(&mut self) {}
    fn label(&self) -> &'static str {
        "协同桩"
    }
}

fn stack_with_backend(port: u16, up: bool) -> StackState {
    let svc = |svc: SvcName, port: u16, up: bool| ServiceState {
        svc,
        enabled: true,
        state: if up { SvcState::Ok } else { SvcState::Stopped },
        reason_code: ReasonCode::None,
        reason: String::new(),
        checked: String::new(),
        next: String::new(),
        port,
        pid: if up { 1000 + port as u32 } else { 0 },
        ours: up,
        started_at: up.then(SystemTime::now),
        version: String::new(),
        log: String::new(),
    };
    StackState {
        generated_at: SystemTime::now(),
        elapsed_ms: 1,
        stack_version: "0.4.0".into(),
        first_run: false,
        name: "plant-stack".into(),
        root: "D:\\<根>".into(),
        project: Some(proto::ProjectInfo { e3d_root: String::new(), name: "SCB".into(), dir: String::new(), code: "SCB".into(), mdb: "ALL".into(), e3d_version: String::new() }),
        urls: Urls { frontend: String::new(), backend: format!("http://127.0.0.1:{port}/"), ops: String::new(), rs_server: String::new() },
        lock: Default::default(),
        backend: Some(proto::BackendHealth { status: if up { "ok" } else { "down" }.into(), ..Default::default() }),
        backend_config_generated: true,
        drift: Vec::new(),
        guard: Default::default(),
        backend_exe_note: String::new(),
        services: vec![svc(SvcName::Database, 8009, up), svc(SvcName::Backend, port, up), svc(SvcName::RsServer, 9098, false), svc(SvcName::Frontend, 3100, false)],
    }
}

async fn start_scripted(root: &PathBuf, port: u16, up: bool) -> (AgentHandle, Script) {
    let script = Script::default();
    let h = start_agent(test_config(root), Box::new(ScriptedBackend(script.clone()))).await.unwrap();
    script.push(BackendEvent::Snapshot(Box::new(stack_with_backend(port, up))));
    wait_ready(h.local_addr()).await;
    (h, script)
}

/// 读一条请求（按 Content-Length），回一份固定 JSON，记下请求行。
async fn once(listener: &TcpListener, status: u16, body: &str) -> String {
    let (mut sock, _) = listener.accept().await.unwrap();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = sock.read(&mut tmp).await.unwrap();
        assert!(n > 0, "假后端还没读完请求就断了");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = i;
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let len = head.lines().find_map(|l| l.split_once(':').and_then(|(k, v)| k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().unwrap()))).unwrap_or(0);
    while buf.len() < header_end + 4 + len {
        let n = sock.read(&mut tmp).await.unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&tmp[..n]);
    }
    let req = String::from_utf8_lossy(&buf[..header_end + 4 + len]).into_owned();
    let resp = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    sock.write_all(resp.as_bytes()).await.unwrap();
    req
}

fn member_body(check_only: bool) -> String {
    format!(
        r#"{{"group_id":"scb-main","project_code":"1516","location":"site-a","location_dbs":[6000],"broker":{{"host":"127.0.0.1","port":1883,"username":"collab-scb-main","password":"{SENTINEL_PW}"}},"shared_secret":"{SENTINEL_SECRET}","advertise_base":"http://127.0.0.1:8022","check_only":{check_only}}}"#
    )
}

fn group_body(rev: u64, expect: Option<u64>) -> String {
    let expect = match expect {
        Some(n) => n.to_string(),
        None => "null".into(),
    };
    format!(
        r#"{{"expect_rev":{expect},"group":{{"schema":1,"group_id":"scb-main","project_code":"SCB","rev":{rev},"updated_at":"2026-11-23T09:00:00Z","updated_by":"TEST-PC\\tester","broker":{{"server":"a","host":"broker.example","port":1883,"username":"collab-scb-main"}},"members":[{{"server":"a","agent_url":"http://a.example:8600","site":"SCB","location":"site-a","location_dbs":[6000],"broker_host":"127.0.0.1","advertise_base":"http://a.example:8022","joined_at":"2026-11-23T09:00:00Z"}},{{"server":"b","agent_url":"http://b.example:8600","site":"SCB","location":"site-b","location_dbs":[7000],"broker_host":"broker.example","advertise_base":"http://b.example:8022","joined_at":"2026-11-23T09:00:00Z"}}]}}}}"#
    )
}

fn assert_no_sentinel(root: &PathBuf) {
    let audit = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap_or_default();
    let log = std::fs::read_to_string(root.join("logs").join("gui").join("agent.log")).unwrap_or_default();
    assert!(!audit.contains(SENTINEL_PW) && !audit.contains(SENTINEL_SECRET), "审计里出现了秘密");
    assert!(!log.contains(SENTINEL_PW) && !log.contains(SENTINEL_SECRET), "代理日志里出现了秘密");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn info_reports_collab_and_sites_carry_the_project_code() {
    let root = temp_root("caps");
    let h = start_mock(&root).await;
    let addr = h.local_addr();
    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    assert!(info.caps.iter().any(|c| c == proto::CAP_COLLAB), "{:?}", info.caps);
    assert!(info.caps.iter().any(|c| c == proto::CAP_COLLAB_ACTIVITY), "{:?}", info.caps);
    assert!(info.caps.iter().any(|c| c == proto::CAP_COLLAB_EVENTS), "{:?}", info.caps);
    assert!(info.caps.iter().any(|c| c == proto::CAP_BROKER), "{:?}", info.caps);
    let list: proto::SiteList = get(addr, "/v1/sites").await.json();
    assert_eq!(list.sites[0].code, "1516");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mock_answers_the_collab_routes_and_keeps_secrets_out_of_audit() {
    let root = temp_root("mock");
    let h = start_mock(&root).await;
    let addr = h.local_addr();

    let st = get(addr, "/v1/collab/status").await;
    assert_eq!(st.status, 200, "{}", st.body);
    let env: serde_json::Value = st.json();
    assert_eq!(env["data"]["configured"], false);
    assert!(!st.body.contains(SENTINEL_PW));

    let checked = call(addr, "PUT", "/v1/collab/config", Some(&member_body(true))).await;
    assert_eq!(checked.status, 200, "{}", checked.body);
    assert_eq!(checked.json::<serde_json::Value>()["data"]["saved"], false);
    assert!(!checked.body.contains(SENTINEL_PW) && !checked.body.contains(SENTINEL_SECRET), "{}", checked.body);

    let saved = call(addr, "PUT", "/v1/collab/config", Some(&member_body(false))).await;
    assert_eq!(saved.status, 200, "{}", saved.body);
    assert_eq!(saved.json::<serde_json::Value>()["data"]["saved"], true);
    let cfg = get(addr, "/v1/collab/config").await;
    assert_eq!(cfg.json::<serde_json::Value>()["data"]["config"]["broker"]["password_set"], true);
    assert!(!cfg.body.contains(SENTINEL_PW) && !cfg.body.contains(SENTINEL_SECRET));

    let act = call(addr, "POST", "/v1/collab/activate", Some("{}")).await;
    assert_eq!(act.status, 200, "{}", act.body);
    assert_eq!(get(addr, "/v1/collab/status").await.json::<serde_json::Value>()["data"]["publisher"]["state"], "connected");
    let stopped = call(addr, "POST", "/v1/collab/stop", Some("{}")).await;
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    assert!(get(addr, "/v1/collab/status").await.json::<serde_json::Value>()["data"]["publisher"].is_null());

    let push = call(addr, "POST", "/v1/collab/push", Some("{}")).await;
    assert_eq!((push.status, push.error()), (409, "collab.not_active".into()), "{}", push.body);
    call(addr, "POST", "/v1/collab/activate", Some("{}")).await;
    assert_eq!(call(addr, "POST", "/v1/collab/push", Some("{}")).await.status, 200);
    assert_eq!(call(addr, "POST", "/v1/collab/pull", Some("{}")).await.status, 200);
    let doctor = get(addr, "/v1/collab/doctor?mock=conflict").await;
    assert_eq!(doctor.status, 200, "{}", doctor.body);
    let checks = doctor.json::<serde_json::Value>()["data"]["checks"].as_array().unwrap().clone();
    assert!(checks.iter().any(|c| c["id"] == "peers.conflicts" && c["status"] == "fail"), "{checks:?}");
    assert_eq!(get(addr, "/v1/collab/peers?mock=peer").await.json::<serde_json::Value>()["data"]["total"], 1);

    assert_no_sentinel(&root);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn group_file_rejects_secrets_and_a_stale_rev() {
    let root = temp_root("group");
    let h = start_mock(&root).await;
    let addr = h.local_addr();

    let missing = get(addr, "/v1/collab/group").await;
    assert_eq!(missing.status, 200, "{}", missing.body);
    assert!(missing.json::<serde_json::Value>()["group"].is_null());

    let put = call(addr, "PUT", "/v1/collab/group", Some(&group_body(1, None))).await;
    assert_eq!(put.status, 200, "{}", put.body);
    assert_eq!(put.json::<serde_json::Value>()["group"]["rev"], 1);
    let again = get(addr, "/v1/collab/group").await;
    assert_eq!(again.json::<serde_json::Value>()["group"]["members"].as_array().unwrap().len(), 2);

    let stale = call(addr, "PUT", "/v1/collab/group", Some(&group_body(2, Some(9)))).await;
    assert_eq!((stale.status, stale.error()), (409, "rejected".into()), "{}", stale.body);
    assert!(stale.json::<proto::ErrorBody>().message.contains('1'), "{}", stale.body);
    assert_eq!(get(addr, "/v1/collab/group").await.json::<serde_json::Value>()["group"]["rev"], 1);

    let bumped = call(addr, "PUT", "/v1/collab/group", Some(&group_body(2, Some(1)))).await;
    assert_eq!(bumped.status, 200, "{}", bumped.body);
    assert_eq!(bumped.json::<serde_json::Value>()["group"]["rev"], 2);

    let with_secret = group_body(3, Some(2)).replace("\"host\":\"broker.example\"", "\"host\":\"broker.example\",\"password\":\"x\"");
    let secret = call(addr, "PUT", "/v1/collab/group", Some(&with_secret)).await;
    assert_eq!((secret.status, secret.error()), (400, "bad_request".into()), "{}", secret.body);

    let overlap = group_body(3, Some(2)).replace("[7000]", "[6000]");
    let bad = call(addr, "PUT", "/v1/collab/group", Some(&overlap)).await;
    assert_eq!(bad.status, 400, "{}", bad.body);
    assert!(bad.body.contains("6000"), "{}", bad.body);

    let path = root.join("run").join("gui").join("collab.json");
    std::fs::write(&path, "{not json").unwrap();
    let broken = get(addr, "/v1/collab/group").await;
    assert!(broken.json::<serde_json::Value>()["group"].is_null());
    assert!(broken.json::<serde_json::Value>()["parse_error"].is_string(), "{}", broken.body);

    let del = call(addr, "DELETE", "/v1/collab/group", None).await;
    assert_eq!(del.json::<serde_json::Value>()["removed"], true);
    assert_eq!(call(addr, "DELETE", "/v1/collab/group", None).await.json::<serde_json::Value>()["removed"], false);
    assert!(!path.exists());

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_maps_success_and_backend_errors_and_does_not_log_secrets() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = temp_root("fwd");
    let (h, _script) = start_scripted(&root, port, true).await;
    let addr = h.local_addr();

    let saved_body = member_body(false);
    let routes = [
        ("GET", "/v1/collab/status", None, "GET /api/v1/collab/status "),
        ("GET", "/v1/collab/config", None, "GET /api/v1/collab/config "),
        ("PUT", "/v1/collab/config", Some(saved_body.as_str()), "PUT /api/v1/collab/config "),
        ("DELETE", "/v1/collab/config", None, "DELETE /api/v1/collab/config "),
        ("POST", "/v1/collab/activate", Some("{}"), "POST /api/v1/collab/activate "),
        ("POST", "/v1/collab/stop", Some("{}"), "POST /api/v1/collab/stop "),
        ("GET", "/v1/collab/peers", None, "GET /api/v1/collab/peers "),
        ("GET", "/v1/collab/doctor", None, "GET /api/v1/collab/doctor "),
        ("POST", "/v1/collab/test-broker", Some(r#"{"host":"127.0.0.1"}"#), "POST /api/v1/collab/test-broker "),
        ("GET", "/v1/collab/inbox?state=dead&limit=3", None, "GET /api/v1/collab/inbox?state=dead&limit=3 "),
        ("POST", "/v1/collab/inbox/row-1/retry", Some("{}"), "POST /api/v1/collab/inbox/row-1/retry "),
        ("POST", "/v1/collab/push", Some("{}"), "POST /api/v1/collab/push "),
        ("POST", "/v1/collab/pull", Some("{}"), "POST /api/v1/collab/pull "),
    ];
    for (method, path, body, expect) in routes {
        let server = once(&listener, 200, r#"{"echo":true}"#);
        let client = call(addr, method, path, body);
        let (req, resp) = tokio::join!(server, client);
        assert!(req.starts_with(expect), "期望 {expect}，假后端看到：{req}");
        assert_eq!(resp.status, 200, "{method} {path} {}", resp.body);
        let env: serde_json::Value = resp.json();
        assert_eq!(env["data"]["echo"], true, "{}", resp.body);
        assert_eq!(env["schema"], 1);
    }

    let detail_body = member_body(false);
    let server = once(&listener, 400, r#"{"code":"collab.invalid_config","message":"端口不对","detail":{"field":"broker.port","reason":"要在 1–65535"}}"#);
    let client = call(addr, "PUT", "/v1/collab/config", Some(&detail_body));
    let (_req, resp) = tokio::join!(server, client);
    assert_eq!((resp.status, resp.error().as_str()), (400, "collab.invalid_config"), "{}", resp.body);
    assert!(resp.json::<proto::ErrorBody>().message.contains("（字段 broker.port：要在 1–65535）"), "{}", resp.body);

    let server = once(&listener, 404, r#"{"code":"not_found","message":"no"}"#);
    let client = get(addr, "/v1/collab/status");
    let (_req, resp) = tokio::join!(server, client);
    assert_eq!((resp.status, resp.error().as_str()), (501, proto::error_code::COLLAB_UNSUPPORTED), "{}", resp.body);
    assert!(resp.json::<proto::ErrorBody>().message.contains("后端版本不支持异地协同"));

    let server = once(&listener, 404, r#"{"code":"collab.not_configured","message":"还没有"}"#);
    let client = call(addr, "DELETE", "/v1/collab/config", None);
    let (_req, resp) = tokio::join!(server, client);
    assert_eq!((resp.status, resp.error().as_str()), (404, "collab.not_configured"), "{}", resp.body);

    let server = once(&listener, 500, r#"{"code":"internal","message":"后端炸了"}"#);
    let client = get(addr, "/v1/collab/status");
    let (_req, resp) = tokio::join!(server, client);
    assert_eq!((resp.status, resp.error().as_str()), (502, "internal"), "{}", resp.body);

    assert_no_sentinel(&root);
    h.shutdown().await;
    drop(listener);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_does_not_treat_setup_mode_as_success() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = temp_root("setup-mode");
    let (h, _) = start_scripted(&root, port, true).await;
    let addr = h.local_addr();

    let server = once(&listener, 200, r#"{"mode":"setup","http":{"bind_addr":"0.0.0.0:8022"}}"#);
    let client = get(addr, "/v1/collab/status");
    let (_req, resp) = tokio::join!(server, client);
    assert_ne!(resp.status, 200, "设置模式不能装成协同成功：{}", resp.body);
    assert_eq!((resp.status, resp.error().as_str()), (409, "backend_setup_mode"), "{}", resp.body);
    assert!(resp.body.contains("后端处于设置模式，协同服务未就绪"), "{}", resp.body);

    let server = once(&listener, 200, r#"{"mode":"setup","configured":false,"active":false}"#);
    let client = get(addr, "/v1/collab/status");
    let (_req, resp) = tokio::join!(server, client);
    assert_eq!(resp.status, 200, "带协同字段的应答仍转发：{}", resp.body);
    assert_eq!(resp.json::<serde_json::Value>()["data"]["configured"], false);

    h.shutdown().await;
    drop(listener);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forward_reports_backend_down_busy_and_a_refused_connection() {
    let root = temp_root("down");
    let (h, script) = start_scripted(&root, 9, false).await;
    let addr = h.local_addr();
    let down = get(addr, "/v1/collab/status").await;
    assert_eq!((down.status, down.error().as_str()), (409, proto::error_code::BACKEND_DOWN), "{}", down.body);

    let job = call(addr, "POST", "/v1/jobs", Some(r#"{"kind":"doctor"}"#)).await;
    assert_eq!(job.status, 202, "{}", job.body);
    let busy = call(addr, "PUT", "/v1/collab/config", Some(&member_body(false))).await;
    assert_eq!((busy.status, busy.error().as_str()), (409, "busy"), "{}", busy.body);
    assert!(busy.json::<proto::ErrorBody>().busy_job_id.is_some());
    script.push(BackendEvent::JobFinished { id: 1, kind: deploy_agent::JobKind::Doctor, exit_code: 0, message: "ok".into() });

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);

    let root = temp_root("refused");
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let (h, _) = start_scripted(&root, port, true).await;
    let refused = get(h.local_addr(), "/v1/collab/status").await;
    assert_eq!((refused.status, refused.error().as_str()), (502, "internal"), "{}", refused.body);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_backend_times_out_as_bad_gateway() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = temp_root("timeout");
    let (h, _) = start_scripted(&root, port, true).await;
    let hang = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = sock.read(&mut buf).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    let started = Instant::now();
    let resp = get(h.local_addr(), "/v1/collab/peers").await;
    assert_eq!((resp.status, resp.error().as_str()), (502, "internal"), "{}", resp.body);
    assert!(resp.body.contains("超时"), "{}", resp.body);
    assert!(started.elapsed() < Duration::from_secs(20), "peers 的超时是 10 秒，实际 {:?}", started.elapsed());
    hang.abort();
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn activity_forwards_recent_and_maps_a_missing_route_without_audit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = temp_root("activity");
    let (h, _) = start_scripted(&root, port, true).await;
    let addr = h.local_addr();
    let audit_path = root.join("logs").join("gui").join("agent-audit.jsonl");
    let before = std::fs::read_to_string(&audit_path).unwrap_or_default();

    let body = r#"{"generated_at":"2026-11-24T07:52:08Z","location":"ding-scb","queued":0,"in_flight":null,"published":[],"landed":[]}"#;
    let server = once(&listener, 200, body);
    let client = get(addr, "/v1/collab/activity?recent=10");
    let (req, resp) = tokio::join!(server, client);
    assert!(req.starts_with("GET /api/v1/collab/activity?recent=10 "), "假后端看到：{req}");
    assert_eq!(resp.status, 200, "{}", resp.body);
    let env: proto::CollabForward<serde_json::Value> = resp.json();
    assert_eq!(env.schema, 1);
    assert!(env.data.get("in_flight").is_some() && env.data.get("published").is_some() && env.data.get("landed").is_some(), "{}", resp.body);

    let server = once(&listener, 404, r#"{"code":"not_found","message":"no"}"#);
    let client = get(addr, "/v1/collab/activity");
    let (_req, resp) = tokio::join!(server, client);
    assert_eq!((resp.status, resp.error().as_str()), (501, proto::error_code::COLLAB_UNSUPPORTED), "{}", resp.body);

    let after = std::fs::read_to_string(&audit_path).unwrap_or_default();
    assert_eq!(before, after, "GET /v1/collab/activity 不记审计");
    h.shutdown().await;
    drop(listener);
    let _ = std::fs::remove_dir_all(&root);
}

/// 面板的同步记录（collabHistory.ts）走 `GET /v1/collab/events?…`：查询串原样转给后端、只读不记审计；
/// 老后端没有这个路由（404）→ 501 collab_unsupported。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_forward_the_query_and_map_a_missing_route_without_audit() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let root = temp_root("events");
    let (h, _) = start_scripted(&root, port, true).await;
    let addr = h.local_addr();
    let audit_path = root.join("logs").join("gui").join("agent-audit.jsonl");
    let before = std::fs::read_to_string(&audit_path).unwrap_or_default();

    let body = r#"{"events":[{"id":7,"ts":"2026-12-01T08:00:00Z","kind":"dead","peer":"site-b","dbnum":1112,"file_name":"scb1112_0001","sesno":3,"attempt":12,"message":"x","detail":null}],"oldest_id":1,"limit":100}"#;
    let query = "/v1/collab/events?limit=100&kind=attempt_failed%2Cdead%2Csettle_failed&dbnum=1112&before=9";
    let server = once(&listener, 200, body);
    let client = get(addr, query);
    let (req, resp) = tokio::join!(server, client);
    assert!(
        req.starts_with("GET /api/v1/collab/events?limit=100&kind=attempt_failed%2Cdead%2Csettle_failed&dbnum=1112&before=9 "),
        "假后端看到：{req}"
    );
    assert_eq!(resp.status, 200, "{}", resp.body);
    let env: proto::CollabForward<serde_json::Value> = resp.json();
    assert_eq!(env.data["events"][0]["kind"], "dead", "{}", resp.body);
    assert_eq!(env.data["oldest_id"], 1, "{}", resp.body);

    let server = once(&listener, 404, r#"{"code":"not_found","message":"no"}"#);
    let client = get(addr, "/v1/collab/events?limit=100");
    let (_req, resp) = tokio::join!(server, client);
    assert_eq!((resp.status, resp.error().as_str()), (501, proto::error_code::COLLAB_UNSUPPORTED), "{}", resp.body);

    let after = std::fs::read_to_string(&audit_path).unwrap_or_default();
    assert_eq!(before, after, "GET /v1/collab/events 不记审计");
    h.shutdown().await;
    drop(listener);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mock_activity_returns_in_flight_published_and_landed() {
    let root = temp_root("activity-mock");
    let h = start_mock(&root).await;
    let resp = get(h.local_addr(), "/v1/collab/activity").await;
    assert_eq!(resp.status, 200, "{}", resp.body);
    let env: proto::CollabForward<serde_json::Value> = resp.json();
    for key in ["in_flight", "published", "landed"] {
        assert!(env.data.get(key).is_some(), "{key} 缺失：{}", resp.body);
    }
    assert!(env.data["in_flight"].is_object(), "{}", resp.body);
    let stage = env.data["in_flight"]["stage"].as_str().unwrap_or("");
    assert!(matches!(stage, "judge" | "download" | "verify" | "swap"), "{stage}");
    assert!(env.data["published"].as_array().is_some_and(|rows| rows.len() >= 2 && rows.iter().all(|p| p.get("diff").is_some())), "{}", resp.body);
    assert!(env.data["landed"].as_array().is_some_and(|rows| !rows.is_empty()), "{}", resp.body);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
