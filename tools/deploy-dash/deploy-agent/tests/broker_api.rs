//! 机器级 mosquitto（规范 046 第 8.3.4 节）。
//! 没把 mosquitto 放进临时安装根时，接口按「没装」拒绝，不写口令。
//! 本机放着那份 2.1.2 时，再在随机端口上真起停一次，用完关掉。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deploy_agent::mock::{MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName};
use deploy_agent::token::{self, Token};
use deploy_agent::{AgentConfig, AgentHandle, start_agent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "fake-token-for-tests-0123456789";
const PASSWORD: &str = "0123456789abcdef";
const MOSQ_SRC: &str = r"D:\work\plant-code\old\plant-collab-monitor\release\2026-11-07\plant-collab-pack\tools\mosquitto";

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
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    Resp { status, body: String::from_utf8_lossy(&raw[split + 4..]).into_owned() }
}

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-broker-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn test_config(root: &Path) -> AgentConfig {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.unauthorized_delay = Duration::from_millis(1);
    token::write(&cfg.token_path(), &Token::from_text(TOKEN), false).unwrap();
    cfg
}

async fn start(root: &Path) -> AgentHandle {
    let backend = MockBackend::new(MockOptions { start: FixtureName::RunningHealthy, ..Default::default() });
    start_agent(test_config(root), Box::new(backend)).await.unwrap()
}

struct StopBroker(PathBuf);

impl Drop for StopBroker {
    fn drop(&mut self) {
        deploy_agent::broker::force_stop(&self.0);
    }
}

fn files_hide_password(root: &Path) {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() { walk(&p, out); } else { out.push(p); }
        }
    }
    let mut files = Vec::new();
    walk(root, &mut files);
    for path in files {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(!text.contains(PASSWORD), "{} 里出现了口令明文", path.display());
    }
}

fn copy_mosquitto(root: &Path) -> bool {
    let src = Path::new(MOSQ_SRC);
    if !src.join("mosquitto.exe").is_file() || !src.join("mosquitto_passwd.exe").is_file() {
        return false;
    }
    let dst = root.join("bin").join("mosquitto");
    std::fs::create_dir_all(&dst).unwrap();
    for ent in std::fs::read_dir(src).unwrap().flatten() {
        if !ent.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let name = ent.file_name();
        let n = name.to_string_lossy();
        if n.ends_with(".exe") || n.ends_with(".dll") {
            std::fs::copy(ent.path(), dst.join(&name)).unwrap();
        }
    }
    true
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_mosquitto_start_and_accounts_are_refused_and_site_paths_are_absent() {
    let root = temp_root("missing");
    let h = start(&root).await;
    let addr = h.local_addr();

    let info: proto::AgentInfo = call(addr, "GET", "/v1/info", None).await.json();
    assert!(info.caps.iter().any(|c| c == proto::CAP_BROKER));

    let st = call(addr, "GET", "/v1/broker/status", None).await;
    assert_eq!(st.status, 200, "{}", st.body);
    let st: proto::BrokerStatus = st.json();
    assert!(!st.installed && !st.running && st.desired == "stopped");
    assert_eq!(st.firewall.rule_name, "AiosCollabBroker-1883");
    assert!(st.firewall.command.contains("netsh advfirewall firewall add rule"));

    let start = call(addr, "POST", "/v1/broker/start", Some("{}")).await;
    assert_eq!((start.status, start.error().as_str()), (409, proto::error_code::BROKER_NOT_INSTALLED), "{}", start.body);

    let put = call(addr, "PUT", "/v1/broker/accounts", Some(&format!(r#"{{"group_id":"scb-main","password":"{PASSWORD}"}}"#))).await;
    assert_eq!(put.status, 428);
    let short = call(addr, "PUT", "/v1/broker/accounts", Some(r#"{"group_id":"scb-main","password":"short"}"#)).await;
    assert_eq!(short.status, 428, "{}", short.body);

    let named = call(addr, "GET", "/v1/sites/AvevaMarineSample/broker/status", None).await;
    assert_eq!((named.status, named.error().as_str()), (404, "not_found"), "{}", named.body);

    files_hide_password(&root);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_query_port_probes_the_requested_port_and_rejects_garbage() {
    let root = temp_root("port-query");
    let h = start(&root).await;
    let addr = h.local_addr();

    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = held.local_addr().unwrap().port();
    let busy = call(addr, "GET", &format!("/v1/broker/status?port={taken}"), None).await;
    assert_eq!(busy.status, 200, "{}", busy.body);
    let busy: proto::BrokerStatus = busy.json();
    let owner = busy.port_owner.as_ref().unwrap_or_else(|| panic!("目标端口被占着应报 port_owner：{busy:?}"));
    assert_eq!(owner.pid, std::process::id(), "应是占着目标端口的本进程，不是已保存端口上的别人：{owner:?}");
    assert_eq!(busy.port, 1883, "查询参数不改已保存的端口");
    drop(held);

    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let idle = call(addr, "GET", &format!("/v1/broker/status?port={port}"), None).await;
    assert_eq!(idle.status, 200, "{}", idle.body);
    let idle: proto::BrokerStatus = idle.json();
    assert!(idle.port_owner.is_none(), "空闲端口不应报占用：{idle:?}");

    let bad = call(addr, "GET", "/v1/broker/status?port=abc", None).await;
    assert_eq!((bad.status, bad.error().as_str()), (400, "invalid_input"), "{}", bad.body);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_mosquitto_starts_and_stops_on_a_random_port() {
    let root = temp_root("live");
    if !copy_mosquitto(&root) {
        eprintln!("跳过：{MOSQ_SRC} 里没有 mosquitto.exe");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    let _stop = StopBroker(root.clone());
    let h = start(&root).await;
    let addr = h.local_addr();

    let guard = call(addr,"GET","/v1/broker/status",None).await.json::<serde_json::Value>()["write_guard"].clone();
    let plan = serde_json::json!({"phase":"apply","expected":guard,"kind":"create","group_id":"scb-main","project_code":"SCB","password":PASSWORD,"port":1883,"operation_id":"0123456789abcdef0123456789abcdef"});
    let put = call(addr, "POST", "/v1/broker/management", Some(&plan.to_string())).await;
    assert_eq!(put.status, 200, "{}", put.body);
    let put: serde_json::Value = put.json();
    assert_eq!(put["username"], "collab-scb-main");
    assert_eq!(put["created"], true);
    assert_eq!(put["reloaded"], false);
    let acl = std::fs::read_to_string(root.join("run").join("broker").join("acl")).unwrap();
    assert_eq!(acl, "user collab-scb-main\ntopic readwrite Sync/E3d/scb-main\ntopic readwrite Sync/E3d/scb-main/#\n");
    files_hide_password(&root);

    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = held.local_addr().unwrap().port();
    let blocked = call(addr, "POST", "/v1/broker/start", Some(&format!(r#"{{"port":{taken},"bind":"127.0.0.1"}}"#))).await;
    assert_eq!((blocked.status, blocked.error().as_str()), (409, proto::error_code::BROKER_PORT_TAKEN), "{}", blocked.body);
    assert!(blocked.body.contains("pid"), "{}", blocked.body);
    drop(held);

    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    drop(free);
    let started = call(addr, "POST", "/v1/broker/start", Some(&format!(r#"{{"port":{port},"bind":"127.0.0.1"}}"#))).await;
    assert_eq!(started.status, 200, "{}", started.body);
    let st: proto::BrokerStatus = started.json();
    assert!(st.installed && st.running, "{}", started.body);
    assert_eq!((st.bind.as_str(), st.port, st.desired.as_str()), ("127.0.0.1", port, "running"));
    assert!(st.pid.is_some() && st.port_owner.is_none(), "{:?}", st);
    assert!(st.version.starts_with("2."), "{}", st.version);

    let again = call(addr, "POST", "/v1/broker/start", Some(&format!(r#"{{"port":{port},"bind":"127.0.0.1"}}"#))).await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert_eq!(again.json::<proto::BrokerStatus>().pid, st.pid, "同样的端口和绑定不再起第二个进程");

    let stopped = call(addr, "POST", "/v1/broker/stop", None).await;
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    let stopped: proto::BrokerStatus = stopped.json();
    assert!(!stopped.running && stopped.desired == "stopped" && stopped.pid.is_none(), "{stopped:?}");
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && std::net::TcpListener::bind(("127.0.0.1", port)).is_err() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("停了以后端口应该空出来");

    files_hide_password(&root);
    h.shutdown().await;
    drop(_stop);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quiesced_broker_rejects_mutations_with_409_busy_while_reads_succeed() {
    let root = temp_root("quiesced-http");
    let h = start(&root).await;
    let addr = h.local_addr();

    assert!(!deploy_agent::broker::quiesce(&root));

    let st = call(addr, "GET", "/v1/broker/status", None).await;
    assert_eq!(st.status, 200, "{}", st.body);
    let accts = call(addr, "GET", "/v1/broker/accounts", None).await;
    assert_eq!(accts.status, 200, "{}", accts.body);

    for (method, path, body) in [
        ("POST", "/v1/broker/start", Some("{}")),
        ("POST", "/v1/broker/stop", None),
        ("PUT", "/v1/broker/accounts", Some(r#"{"group_id":"scb-main","password":"0123456789abcdef"}"#)),
        ("DELETE", "/v1/broker/accounts", Some(r#"{"group_id":"scb-main"}"#)),
    ] {
        let resp = call(addr, method, path, body).await;
        assert_eq!(
            (resp.status, resp.error().as_str()),
            (409, proto::error_code::BUSY),
            "{method} {path} -> {}",
            resp.body
        );
    }

    assert_eq!(deploy_agent::broker::resume(&root), Ok(false));
    let after = call(addr, "POST", "/v1/broker/start", Some("{}")).await;
    assert_eq!(
        (after.status, after.error().as_str()),
        (409, proto::error_code::BROKER_NOT_INSTALLED),
        "{}",
        after.body
    );

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
