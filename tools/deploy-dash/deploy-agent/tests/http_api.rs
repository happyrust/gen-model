//! 端到端单测：起一个真的代理（127.0.0.1 上由系统挑的空闲端口），用最小的 tokio 客户端对每个端点各打一条，
//! 外加：错令牌 401（并且有延迟）、长轮询时序（seq 一变 100 毫秒内回）、日志环的 after / reset、任务表读回、
//! 审计轮转、危险操作不带 confirm 回 409。令牌一律是明显的假值。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deploy_agent::backend::{AgentBackend, BackendCommand, BackendEvent, EventSink, LogLine, ServiceState, StackState};
use deploy_agent::mock::{MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName, JobState, LogLevel, LogSourceName, NoticeKind, ReasonCode, SvcName, SvcState, Urls};
use deploy_agent::token::{self, Token};
use deploy_agent::{AgentConfig, AgentHandle, start_agent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "fake-token-for-tests-0123456789";

#[path = "http_api/history_archive.rs"]
mod history_archive;

// ───────────────────────── 最小客户端 ─────────────────────────

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("应答认不出（{e}）：{} {}", self.status, self.body))
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    fn error(&self) -> String {
        self.json::<proto::ErrorBody>().error
    }
}

async fn call(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<&str>, host: Option<&str>) -> Resp {
    call_h(addr, method, path, token, body, host, &[]).await
}

/// 同 `call`，另外带几个请求头（比如 `Origin`）。
async fn call_h(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<&str>, host: Option<&str>, extra: &[(&str, &str)]) -> Resp {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let host = host.map(str::to_string).unwrap_or_else(|| addr.to_string());
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nX-Client: TEST-PC\\tester\r\n");
    if let Some(t) = token {
        head += &format!("Authorization: Bearer {t}\r\n");
    }
    for (k, v) in extra {
        head += &format!("{k}: {v}\r\n");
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
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("应答没有头部结束标记");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.lines();
    let status = lines.next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let headers = lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
    Resp { status, headers, body: String::from_utf8_lossy(&raw[split + 4..]).into_owned() }
}

async fn get(addr: SocketAddr, path: &str) -> Resp {
    call(addr, "GET", path, Some(TOKEN), None, None).await
}

async fn post(addr: SocketAddr, path: &str, body: &str) -> Resp {
    call(addr, "POST", path, Some(TOKEN), Some(body), None).await
}

// ───────────────────────── 起代理 ─────────────────────────

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// 根目录名里带 `-nolog-` 的测试关掉 agent.log 文件（验 `write_agent_log = false`）。
fn tag_writes_log(root: &PathBuf) -> bool {
    !root.to_string_lossy().contains("-nolog-")
}

fn test_config(root: &PathBuf) -> AgentConfig {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.unauthorized_delay = Duration::from_millis(80);
    cfg.long_poll_max = Duration::from_secs(2);
    cfg.write_agent_log = tag_writes_log(root);
    token::write(&cfg.token_path(), &Token::from_text(TOKEN), false).unwrap();
    cfg
}

async fn start_mock(root: &PathBuf, fixture: FixtureName) -> AgentHandle {
    start_mock_with(test_config(root), fixture).await
}

async fn start_mock_with(cfg: AgentConfig, fixture: FixtureName) -> AgentHandle {
    let backend = MockBackend::new(MockOptions { start: fixture, ..Default::default() });
    let h = start_agent(cfg, Box::new(backend)).await.unwrap();
    wait_ready(h.local_addr()).await;
    h
}

async fn wait_ready(addr: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if get(addr, "/v1/status").await.status == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("代理 5 秒内没有第一份快照");
}

/// 反复取一个任务，直到它不再是 queued / running。
async fn wait_job(addr: SocketAddr, id: u64, secs: u64) -> proto::JobDetail {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let r = get(addr, &format!("/v1/jobs/{id}")).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let d: proto::JobDetail = r.json();
        if !d.job.state.is_active() || Instant::now() > deadline {
            return d;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ───────────────────────── 由单测直接喂事件的后端 ─────────────────────────

#[derive(Clone, Default)]
struct Script {
    sink: Arc<Mutex<Option<EventSink>>>,
    sent: Arc<Mutex<Vec<BackendCommand>>>,
}

impl Script {
    fn push(&self, ev: BackendEvent) {
        self.sink.lock().unwrap().as_ref().expect("后端还没 start").send(ev);
    }
    fn sent(&self) -> Vec<BackendCommand> {
        self.sent.lock().unwrap().clone()
    }
}

struct ScriptedBackend(Script);

impl AgentBackend for ScriptedBackend {
    fn start(&mut self, sink: EventSink) {
        *self.0.sink.lock().unwrap() = Some(sink);
    }
    fn send(&self, cmd: BackendCommand) {
        self.0.sent.lock().unwrap().push(cmd);
    }
    fn shutdown(&mut self) {}
    fn label(&self) -> &'static str {
        "单测脚本"
    }
}

fn stack_state(backend_ok: bool) -> StackState {
    let svc = |svc: SvcName, port: u16, up: bool| ServiceState {
        svc,
        enabled: true,
        state: if up { SvcState::Ok } else { SvcState::Stopped },
        reason_code: ReasonCode::None,
        reason: String::new(),
        checked: String::new(),
        next: String::new(),
        port,
        pid: if up { 4000 + port as u32 } else { 0 },
        ours: up,
        started_at: up.then(SystemTime::now),
        version: String::new(),
        log: String::new(),
    };
    StackState {
        generated_at: SystemTime::now(),
        elapsed_ms: 12,
        stack_version: "0.4.0".into(),
        first_run: false,
        name: "plant-stack".into(),
        root: "D:\\<根>".into(),
        project: None,
        urls: Urls { frontend: "http://127.0.0.1:3100/".into(), backend: "http://127.0.0.1:8022/".into(), ops: "http://127.0.0.1:8022/ops.html".into(), rs_server: String::new() },
        lock: Default::default(),
        backend: backend_ok.then(|| proto::BackendHealth { status: "ok".into(), ..Default::default() }),
        backend_config_generated: true,
        drift: Vec::new(),
        guard: Default::default(),
        backend_exe_note: String::new(),
        services: vec![svc(SvcName::Database, 8009, true), svc(SvcName::Backend, 8022, backend_ok), svc(SvcName::RsServer, 9098, false), svc(SvcName::Frontend, 3100, false)],
    }
}

async fn start_scripted(root: &PathBuf) -> (AgentHandle, Script) {
    start_scripted_with(test_config(root)).await
}

async fn start_scripted_with(cfg: AgentConfig) -> (AgentHandle, Script) {
    let script = Script::default();
    let h = start_agent(cfg, Box::new(ScriptedBackend(script.clone()))).await.unwrap();
    script.push(BackendEvent::Snapshot(Box::new(stack_state(true))));
    wait_ready(h.local_addr()).await;
    (h, script)
}

fn lines(source: LogSourceName, texts: impl IntoIterator<Item = String>) -> BackendEvent {
    BackendEvent::LogLines(texts.into_iter().map(|text| LogLine { time: String::new(), source, level: LogLevel::guess(&text), text }).collect())
}

// ───────────────────────── 测试 ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ping_needs_no_token_but_everything_else_does_and_401_is_delayed() {
    let root = temp_root("auth");
    let h = start_mock(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();

    let r = call(addr, "GET", "/v1/ping", None, None, None).await;
    assert_eq!(r.status, 200);
    let p: proto::Ping = r.json();
    assert_eq!((p.agent.as_str(), p.schema), (proto::AGENT_NAME, proto::SCHEMA));
    assert!(!r.body.contains("plant-stack") && !r.body.contains("root"), "ping 不带套名、路径：{}", r.body);

    for token in [None, Some("fake-wrong-token")] {
        let t0 = Instant::now();
        let r = call(addr, "GET", "/v1/status", token, None, None).await;
        assert_eq!(r.status, 401);
        assert_eq!(r.error(), "unauthorized");
        assert!(r.header("WWW-Authenticate").is_some());
        assert!(t0.elapsed() >= Duration::from_millis(80), "401 要延迟：{:?}", t0.elapsed());
    }
    // 没鉴权的连不存在的路径也是 401（不泄露哪些路径存在）
    assert_eq!(call(addr, "GET", "/v1/nope", None, None, None).await.status, 401);
    // 对的令牌：200；头里大小写不敏感
    assert_eq!(call(addr, "GET", "/v1/info", Some(TOKEN), None, None).await.status, 200);

    // 换令牌之后旧的立刻失效
    let new = token::rotate(&root.join("run").join("gui").join("agent.token"), false).unwrap();
    assert_eq!(get(addr, "/v1/info").await.status, 401);
    assert_eq!(call(addr, "GET", "/v1/info", Some(new.expose()), None, None).await.status, 200);

    let audit = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    assert!(audit.contains("\"auth.401\""), "401 进审计");
    assert!(!audit.contains("fake-wrong-token") && !audit.contains(TOKEN), "令牌不进审计");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn info_status_summary_and_urls_follow_the_host_header() {
    let root = temp_root("status");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();

    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    assert!(info.mock);
    assert_eq!(info.backend, "模拟数据");
    assert!(info.caps.iter().any(|c| c == "debug.fault"));
    assert_eq!(info.listen, addr.to_string());

    let r = get(addr, "/v1/status").await;
    assert_eq!(r.header("Content-Type"), Some("application/json; charset=utf-8"));
    let s: proto::StatusSnapshot = r.json();
    assert_eq!(s.schema, proto::SCHEMA);
    assert_eq!(s.services.iter().map(|x| x.name).collect::<Vec<_>>(), SvcName::ALL.to_vec());
    assert!(s.services.iter().all(|x| x.state == SvcState::Ok));
    assert!(s.backend.is_some() && s.jobs_summary.is_some());
    assert_eq!(s.project.as_ref().unwrap().name, "AvevaMarineSample");
    assert!(s.urls.frontend.starts_with("http://127.0.0.1:5394"));
    assert_eq!(s.log_heads.len(), 7);

    let sum: proto::StatusSummary = get(addr, "/v1/status?summary=1").await.json();
    assert_eq!(sum.services.len(), 4);
    assert!(sum.host.is_some());

    let remote: proto::StatusSnapshot = call(addr, "GET", "/v1/status", Some(TOKEN), None, Some("192.168.1.20:8600")).await.json();
    assert_eq!(remote.urls.frontend, "http://192.168.1.20:5394/");
    assert_eq!(remote.urls.ops, "http://192.168.1.20:5392/ops.html");
    assert_eq!(remote.urls.rs_server, "http://192.168.1.20:5393/");
    h.shutdown().await;

    // public_url 优先于 Host
    let mut cfg = test_config(&root);
    cfg.public_url = "http://dash.example:8080".into();
    let h = start_mock_with(cfg, FixtureName::RunningHealthy).await;
    let s: proto::StatusSnapshot = call(h.local_addr(), "GET", "/v1/status", Some(TOKEN), None, Some("192.168.1.20:8600")).await.json();
    assert_eq!(s.urls.frontend, "http://dash.example:5394/");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 摘要带 `stack.first_run`、`stack.lock_command`；`mock_ping_schema` 只让模拟数据的 `/v1/ping` 冒充别的协议版本，真实后端不理。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn summary_first_run_lock_command_and_mock_ping_schema() {
    let root = temp_root("summary2");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();
    let sum: proto::StatusSummary = get(addr, "/v1/status?summary=1").await.json();
    assert_eq!((sum.stack.first_run, sum.stack.lock_command.as_str()), (false, ""));
    let mut st = stack_state(true);
    st.first_run = true;
    st.lock = proto::LockInfo { held: true, command: "up".into(), pid: 4321, since: String::new() };
    script.push(BackendEvent::Snapshot(Box::new(st)));
    let deadline = Instant::now() + Duration::from_secs(3);
    let sum = loop {
        let s: proto::StatusSummary = get(addr, "/v1/status?summary=1").await.json();
        if s.stack.first_run || Instant::now() > deadline {
            break s;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert_eq!((sum.stack.first_run, sum.stack.lock_command.as_str()), (true, "up"));
    let p: proto::Ping = call(addr, "GET", "/v1/ping", None, None, None).await.json();
    assert_eq!(p.schema, proto::SCHEMA);
    h.shutdown().await;

    // 真实后端：配了也不理
    let mut cfg = test_config(&root);
    cfg.mock_ping_schema = Some(0);
    let (h, _script) = start_scripted_with(cfg).await;
    let p: proto::Ping = call(h.local_addr(), "GET", "/v1/ping", None, None, None).await.json();
    assert_eq!(p.schema, proto::SCHEMA, "真实后端的 ping 一律报真的");
    h.shutdown().await;

    // 模拟数据：只有 /v1/ping 报 0，别的端点照旧
    let mut cfg = test_config(&root);
    cfg.mock_ping_schema = Some(0);
    let h = start_mock_with(cfg, FixtureName::Stopped).await;
    let addr = h.local_addr();
    let p: proto::Ping = call(addr, "GET", "/v1/ping", None, None, None).await.json();
    assert_eq!((p.agent.as_str(), p.schema), (proto::AGENT_NAME, 0));
    assert_eq!(get(addr, "/v1/info").await.json::<proto::AgentInfo>().schema, proto::SCHEMA);
    assert_eq!(get(addr, "/v1/status?summary=1").await.json::<proto::StatusSummary>().schema, proto::SCHEMA);
    h.shutdown().await;
    let log = std::fs::read_to_string(root.join("logs").join("gui").join("agent.log")).unwrap();
    assert!(log.contains("真实后端，不理它") && log.contains("/v1/ping 报协议 0"), "{log}");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_long_poll_returns_within_100ms_of_a_change_and_304_after_timeout() {
    let root = temp_root("longpoll");
    let mut cfg = test_config(&root);
    cfg.long_poll_max = Duration::from_millis(1500);
    let (h, script) = start_scripted_with(cfg).await;
    let addr = h.local_addr();
    let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();

    // 没变化：挂满 1.5 秒回 304，没有体
    let t0 = Instant::now();
    let r = get(addr, &format!("/v1/status?since={}", s.seq)).await;
    assert_eq!(r.status, 304);
    assert!(r.body.is_empty());
    assert!(t0.elapsed() >= Duration::from_millis(1400), "{:?}", t0.elapsed());

    // since 和当前不一样（比如代理重启过）：马上回
    let t0 = Instant::now();
    assert_eq!(get(addr, &format!("/v1/status?since={}", s.seq + 100)).await.status, 200);
    assert!(t0.elapsed() < Duration::from_millis(300));

    // 挂着的时候来一份新快照：seq 一变，100 毫秒内回
    for _ in 0..3 {
        let cur: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
        let waiter = tokio::spawn(async move {
            let r = get(addr, &format!("/v1/status?since={}", cur.seq)).await;
            (Instant::now(), r)
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let pushed = Instant::now();
        script.push(BackendEvent::Snapshot(Box::new(stack_state(true))));
        let (returned, r) = waiter.await.unwrap();
        assert_eq!(r.status, 200);
        let next: proto::StatusSnapshot = r.json();
        assert_eq!(next.seq, cur.seq + 1);
        let lag = returned.duration_since(pushed);
        assert!(lag < Duration::from_millis(100), "事件到了 {lag:?} 才回（含 30 毫秒的攒批）");
    }
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logs_after_next_reset_wait_and_redaction() {
    let root = temp_root("logs");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();

    script.push(lines(LogSourceName::Backend, (1..=10).map(|i| format!("第 {i} 行"))));
    tokio::time::sleep(Duration::from_millis(150)).await;
    let r: proto::LogsResponse = get(addr, "/v1/logs?source=backend&after=0").await.json();
    assert_eq!((r.from, r.next, r.reset, r.lines.len()), (1, 10, false, 10));
    assert_eq!(r.lines[9].text, "第 10 行");
    let r: proto::LogsResponse = get(addr, "/v1/logs/backend?after=10").await.json();
    assert_eq!((r.next, r.reset, r.lines.len()), (10, false, 0), "追平了：空，next 原样");
    let r: proto::LogsResponse = get(addr, "/v1/logs?source=backend&after=3&max=2").await.json();
    assert_eq!((r.from, r.next, r.more), (4, 5, true));

    // 长轮询：after = 最新时挂着，来新行就回
    let waiter = tokio::spawn(async move { get(addr, "/v1/logs?source=backend&after=10&wait=5").await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let pushed = Instant::now();
    script.push(lines(LogSourceName::Backend, ["WARN 第 11 行".to_string()]));
    let r: proto::LogsResponse = waiter.await.unwrap().json();
    assert!(pushed.elapsed() < Duration::from_millis(500));
    assert_eq!((r.from, r.next), (11, 11));
    assert_eq!(r.lines[0].level, LogLevel::Warn);

    // 隐去：含口令字样的整行换掉，原文不过网；但「密码本」日志不能被误伤
    script.push(lines(
        LogSourceName::RsServer,
        [
            "[2026-11-27 16:00:00] WARN [startup] 加载布置密码本映射表失败".to_string(),
            "连接参数 v_password = fake-secret-value".to_string(),
        ],
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;
    let r = get(addr, "/v1/logs?source=rs_server&after=0").await;
    assert!(!r.body.contains("fake-secret-value"));
    let rs_lines = r.json::<proto::LogsResponse>().lines;
    assert!(rs_lines[0].text.contains("密码本"), "密码本日志不应被误隐去: {:?}", rs_lines[0].text);
    assert!(rs_lines[1].text.contains("已隐去"));

    script.push(lines(LogSourceName::Backend, ["连接参数 v_password = fake-secret-value".to_string()]));
    tokio::time::sleep(Duration::from_millis(150)).await;
    let r = get(addr, "/v1/logs?source=backend&after=11").await;
    assert!(!r.body.contains("fake-secret-value"));
    assert!(r.json::<proto::LogsResponse>().lines[0].text.contains("已隐去"));

    // 「密码本」不能被当成「密码」误脱敏；但同一行含真实口令关键字仍必须整行隐去
    script.push(lines(
        LogSourceName::RsServer,
        [
            "已加载电缆密码本 (2 条)".to_string(),
            "已加载密码本，连接参数 v_password = fake-secret".to_string(),
        ],
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;
    let rs_logs = get(addr, "/v1/logs?source=rs_server&after=2").await;
    let rs_parsed: proto::LogsResponse = rs_logs.json();
    assert_eq!(rs_parsed.lines.len(), 2);
    assert_eq!(rs_parsed.lines[0].text, "已加载电缆密码本 (2 条)");
    assert!(!rs_logs.body.contains("fake-secret"));
    assert!(rs_parsed.lines[1].text.contains("已隐去"));

    // 环满 5,000 行：老游标 → reset，从最老的给起，报告丢了几行
    script.push(lines(LogSourceName::Database, (1..=5010).map(|i| format!("db {i}"))));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r: proto::LogsResponse = get(addr, "/v1/logs?source=database&after=5").await.json();
    assert!(r.reset);
    assert_eq!((r.oldest, r.newest, r.from, r.dropped), (11, 5010, 11, 5));
    assert_eq!(r.lines.len(), 800);
    // 不给 after：给最后 800 行
    let r: proto::LogsResponse = get(addr, "/v1/logs?source=database").await.json();
    assert_eq!((r.from, r.next, r.reset), (4211, 5010, true));
    // 游标比最新的还新（代理重启过）：reset
    let r: proto::LogsResponse = get(addr, "/v1/logs?source=agent&after=999999").await.json();
    assert!(r.reset);

    assert_eq!(get(addr, "/v1/logs?source=nope").await.status, 400);
    assert_eq!(get(addr, "/v1/logs?source=backend&after=x").await.status, 400);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jobs_up_busy_confirm_down_output_and_audit() {
    let root = temp_root("jobs");
    let h = start_mock(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();

    let r = post(addr, "/v1/jobs", r#"{"kind":"up","args":{"no_init":true}}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let acc: proto::JobAccepted = r.json();
    let id = acc.job_id;
    assert_eq!(acc.job.label, "一键启动");

    // 同一时刻只跑一个
    let r = post(addr, "/v1/jobs", r#"{"kind":"doctor"}"#).await;
    assert_eq!(r.status, 409);
    let e: proto::ErrorBody = r.json();
    assert_eq!((e.error.as_str(), e.busy_job_id), ("busy", Some(id)));

    // 快照里看得到在跑的任务和进度
    tokio::time::sleep(Duration::from_millis(500)).await;
    let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    let j = s.job.expect("快照里有在跑的任务");
    assert_eq!(j.id, id);
    assert_eq!(j.progress.as_ref().map(|p| p.total), Some(4));

    let d = wait_job(addr, id, 20).await;
    assert_eq!((d.job.state, d.job.exit_code), (JobState::Done, Some(0)), "{:?}", d.job);
    assert!(d.job.output_lines >= 8);
    let out: proto::JobOutput = get(addr, &format!("/v1/jobs/{id}/output?after=0")).await.json();
    assert!(out.lines.iter().any(|l| l.text.starts_with("up：起 数据库")), "{:?}", out.lines);
    assert!(root.join("run").join("gui").join("jobs").join(format!("{id}.log")).is_file());
    assert!(root.join("run").join("gui").join("jobs").join(format!("{id}.result.json")).is_file());
    let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert!(s.job.is_none());
    assert_eq!(s.last_job.map(|j| j.id), Some(id));

    // 危险操作不带 confirm：409
    for body in [r#"{"kind":"down"}"#, r#"{"kind":"stop","args":{"service":"rs_server"}}"#, r#"{"kind":"init","args":{"dbnums":[7997]}}"#, r#"{"kind":"restart","args":{"service":"backend"}}"#] {
        let r = post(addr, "/v1/jobs", body).await;
        assert_eq!((r.status, r.error()), (409, "confirm_required".to_string()), "{body}");
    }
    // 参数不对：400
    assert_eq!(post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[]},"confirm":true}"#).await.status, 400);
    assert_eq!(post(addr, "/v1/jobs", r#"{"kind":"start"}"#).await.status, 400);
    assert_eq!(post(addr, "/v1/jobs", r#"{"kind":"rm -rf"}"#).await.status, 400);
    assert_eq!(post(addr, "/v1/jobs", "not json").await.status, 400);

    let r = post(addr, "/v1/jobs", r#"{"kind":"down","args":{"force":false},"confirm":true,"note":"单测"}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let down = r.json::<proto::JobAccepted>().job_id;
    let d = wait_job(addr, down, 15).await;
    assert_eq!((d.job.state, d.job.exit_code, d.job.confirm), (JobState::Done, Some(0), true));
    assert_eq!(d.job.by, "TEST-PC\\tester");

    let list: proto::JobList = get(addr, "/v1/jobs?limit=5").await.json();
    assert_eq!(list.jobs.iter().map(|j| j.id).collect::<Vec<_>>(), vec![down, id]);
    assert_eq!(get(addr, "/v1/jobs/999").await.status, 404);
    assert_eq!(post(addr, &format!("/v1/jobs/{id}/cancel"), "{}").await.status, 501);

    let audit = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = audit.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let d = rows.iter().find(|v| v["action"] == "job.down" && v["result"] == "accepted").expect("down 进审计");
    assert_eq!(d["from_ip"], "127.0.0.1");
    assert_eq!(d["client"], "TEST-PC\\tester");
    assert_eq!(d["confirm"], true);
    assert_eq!(d["job_id"], down);
    assert!(rows.iter().any(|v| v["action"] == "job.down" && v["result"] == "confirm_required"), "没带 confirm 的也记");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn job_table_is_read_back_after_restart() {
    let root = temp_root("readback");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let r = post(addr, "/v1/jobs", r#"{"kind":"doctor"}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    let d = wait_job(addr, id, 10).await;
    assert_eq!(d.job.exit_code, Some(0));
    assert!(d.job.result.as_ref().unwrap().doctor.as_ref().unwrap().can_start);
    // 模拟后端只有起停类任务往「任务」日志写行：再跑一个重启 rs-server，重起后看它的输出还在不在
    let r = post(addr, "/v1/jobs", r#"{"kind":"restart","args":{"service":"rs_server"},"confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let rid = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(wait_job(addr, rid, 20).await.job.exit_code, Some(0));
    let before: proto::JobOutput = get(addr, &format!("/v1/jobs/{rid}/output")).await.json();
    let want: Vec<(String, String)> = before.lines.iter().map(|l| (l.t.clone(), l.text.clone())).collect();
    assert!(want.len() >= 3, "重启有「停」「起」「起好了」几行：{want:?}");
    h.shutdown().await;

    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    // 重起前那个任务的输出放回了「任务」日志：同样的时刻、同样的文字，行号从 1 编起
    let logs: proto::LogsResponse = get(addr, "/v1/logs?source=job").await.json();
    let got: Vec<(String, String)> = logs.lines.iter().take(want.len()).map(|l| (l.t.clone(), l.text.clone())).collect();
    assert_eq!(got, want);
    assert_eq!(logs.lines[0].n, 1);
    let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert!(s.log_heads["job"] >= want.len() as u64, "快照的 log_heads 也算上了：{:?}", s.log_heads);
    let list: proto::JobList = get(addr, "/v1/jobs").await.json();
    let back = list.jobs.iter().find(|j| j.id == id).expect("重启后读回");
    assert_eq!((back.state, back.exit_code), (JobState::Done, Some(0)));
    assert!(back.result.as_ref().unwrap().doctor.is_some());
    let out: proto::JobOutput = get(addr, &format!("/v1/jobs/{id}/output")).await.json();
    assert_eq!(out.state, JobState::Done);
    let r = post(addr, "/v1/jobs", r#"{"kind":"doctor"}"#).await;
    assert_eq!(r.json::<proto::JobAccepted>().job_id, rid + 1, "编号接着编");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_job_notices_and_refresh() {
    let root = temp_root("nolog");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();
    let r = post(addr, "/v1/jobs", r#"{"kind":"stop","args":{"service":"rs_server"},"confirm":true}"#).await;
    assert_eq!(r.status, 202);
    let id = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(script.sent(), vec![BackendCommand::StopService { svc: SvcName::RsServer, force: false }]);
    script.push(BackendEvent::Notice { kind: NoticeKind::Warning, title: "不能单独停止".into(), message: "stack 现在不能单独停rs-server".into() });
    let d = wait_job(addr, id, 5).await;
    assert_eq!(d.job.state, JobState::Rejected);
    assert!(d.job.message.starts_with("不能单独停止"));

    let n: proto::NoticesResponse = get(addr, "/v1/notices?after=0").await.json();
    assert_eq!(n.notices.len(), 1);
    assert_eq!((n.notices[0].kind, n.next), (NoticeKind::Warning, 1));
    // 快照比任务表晚一个攒批（30 毫秒）才重新发布
    tokio::time::sleep(Duration::from_millis(150)).await;
    let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert_eq!(s.notice_seq, 1);

    assert_eq!(post(addr, "/v1/refresh", "").await.status, 202);
    assert_eq!(script.sent().last(), Some(&BackendCommand::RefreshNow));
    // 不是 mock：没有 /v1/debug
    assert_eq!(post(addr, "/v1/debug/fault", r#"{"fault":"rs_server_exit"}"#).await.status, 404);
    // 方法不对 405，路径不对 404
    let r = call(addr, "DELETE", "/v1/jobs", Some(TOKEN), None, None).await;
    assert_eq!((r.status, r.header("Allow")), (405, Some("GET, POST")));
    assert_eq!(get(addr, "/v1/nope").await.status, 404);
    // write_agent_log = false：不写 agent.log，代理自己的话照样进 agent 来源
    assert!(!root.join("logs").join("gui").join("agent.log").exists());
    let a: proto::LogsResponse = get(addr, "/v1/logs?source=agent&after=0").await.json();
    assert!(a.lines.iter().any(|l| l.text.contains("后端没接")), "{:?}", a.lines);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 包真实驱动的适配器：不能单独停一个服务。
struct NoStopBackend(Script);

/// `--watch` 只看驱动：不起停、不改配置、不开关队列。
struct ReadOnlyBackend(Script);

impl AgentBackend for ReadOnlyBackend {
    fn start(&mut self, sink: EventSink) {
        *self.0.sink.lock().unwrap() = Some(sink);
    }
    fn send(&self, cmd: BackendCommand) {
        self.0.sent.lock().unwrap().push(cmd);
    }
    fn shutdown(&mut self) {}
    fn label(&self) -> &'static str {
        "单测脚本（只看）"
    }
    fn is_read_only(&self) -> bool {
        true
    }
}

impl AgentBackend for NoStopBackend {
    fn start(&mut self, sink: EventSink) {
        *self.0.sink.lock().unwrap() = Some(sink);
    }
    fn send(&self, cmd: BackendCommand) {
        self.0.sent.lock().unwrap().push(cmd);
    }
    fn shutdown(&mut self) {}
    fn label(&self) -> &'static str {
        "单测脚本（真实）"
    }
    fn can_stop_single_service(&self) -> bool {
        false
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_backend_prechecks_501_for_single_stop_and_409_for_init_without_backend() {
    let root = temp_root("prechecks");
    let script = Script::default();
    let h = start_agent(test_config(&root), Box::new(NoStopBackend(script.clone()))).await.unwrap();
    script.push(BackendEvent::Snapshot(Box::new(stack_state(false))));
    wait_ready(h.local_addr()).await;
    let addr = h.local_addr();
    let r = post(addr, "/v1/jobs", r#"{"kind":"stop","args":{"service":"rs_server"},"confirm":true}"#).await;
    assert_eq!((r.status, r.error()), (501, "not_supported".to_string()));
    // 数据库在跑：重启它要先停 → 501；rs-server 没在跑：重启 = 起，可以
    let r = post(addr, "/v1/jobs", r#"{"kind":"restart","args":{"service":"database"},"confirm":true}"#).await;
    assert_eq!(r.status, 501);
    let r = post(addr, "/v1/jobs", r#"{"kind":"restart","args":{"service":"rs_server"}}"#).await;
    assert_eq!(r.status, 202, "没在跑的服务重启不用 confirm：{}", r.body);
    assert_eq!(script.sent(), vec![BackendCommand::RestartService(SvcName::RsServer)], "被预判挡下的没交给后端");
    script.push(BackendEvent::JobStarted { id: 1, kind: deploy_agent::JobKind::Restart(SvcName::RsServer) });
    script.push(BackendEvent::JobFinished { id: 1, kind: deploy_agent::JobKind::Restart(SvcName::RsServer), exit_code: 0, message: "重启rs-server，用时 3 秒".into() });
    let id = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(wait_job(addr, id, 5).await.job.exit_code, Some(0));
    // 后端没在跑：生成模型 409
    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[7997]},"confirm":true}"#).await;
    assert_eq!((r.status, r.error()), (409, "backend_down".to_string()));
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queue_dbnums_debug_fixture_and_fault() {
    let root = temp_root("queue");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let r = post(addr, "/v1/queue/pause", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json::<proto::QueueSwitch>().paused, Some(true));
    let r: proto::QueueSwitch = post(addr, "/v1/queue/resume", "").await.json();
    assert_eq!((r.paused, r.pending), (Some(false), false));

    let d: proto::DbnumList = get(addr, "/v1/dbnums").await.json();
    assert_eq!(d.dbnums.len(), 5);
    assert!(d.at.is_some() && d.seq >= 1);
    assert_eq!(d.dbnums.iter().find(|r| r.dbnum == 8000).unwrap().pieces, None);

    let r: proto::DebugResponse = post(addr, "/v1/debug/fixture", r#"{"fixture":"running_healthy"}"#).await.json();
    let seed = r.history_seed.expect("切场景带历史");
    assert_eq!((seed.step_secs, seed.disk.len(), seed.states.len()), (5, 180, 4));
    let r: proto::DebugResponse = post(addr, "/v1/debug/fault", r#"{"fault":"field_incident"}"#).await.json();
    assert_eq!(r.history_seed.unwrap().disk.first(), Some(&15.0));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    let rs = s.service(SvcName::RsServer).unwrap();
    assert_eq!((rs.state, rs.reason_code, rs.cpu_pct), (SvcState::Bad, ReasonCode::NotRunning, None));
    assert_eq!(s.jobs_summary.unwrap().failures_24h.len(), 2);
    assert_eq!(post(addr, "/v1/debug/fault", r#"{"fault":"meteor"}"#).await.status, 400);

    // 后端没在跑：增量同步开关回 409
    let r: proto::DebugResponse = post(addr, "/v1/debug/fixture", r#"{"fixture":"stopped"}"#).await.json();
    assert!(r.ok);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let r = post(addr, "/v1/queue/pause", "").await;
    assert_eq!((r.status, r.error()), (409, "backend_down".to_string()));
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_configure_and_fs_probe() {
    let root = temp_root("config");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let c: proto::ConfigSummary = get(addr, "/v1/config").await.json();
    assert_eq!(c.project.unwrap().code, "1516");
    assert_eq!(c.services.len(), 4);

    let body = r#"{"e3d_root":"D:/AVEVA/Projects/E3D3.1","name":"AvevaPlantSample","dir":"","code":"9001","mdb":"ALL","e3d_version":"e3d31"}"#;
    let r = call(addr, "PUT", "/v1/config/project", Some(TOKEN), Some(body), None).await;
    assert_eq!((r.status, r.error()), (409, "confirm_required".to_string()));
    let with_confirm = body.replace("\"e3d31\"}", "\"e3d31\",\"confirm\":true}");
    let r = call(addr, "PUT", "/v1/config/project", Some(TOKEN), Some(&with_confirm), None).await;
    assert_eq!((r.status, r.error()), (409, "services_running".to_string()), "服务在跑不许改配置");
    let bad = with_confirm.replace("\"dir\":\"\"", "\"dir\":\"a\\\\b\"");
    assert_eq!(call(addr, "PUT", "/v1/config/project", Some(TOKEN), Some(&bad), None).await.status, 400);
    h.shutdown().await;

    let h = start_mock(&root, FixtureName::Unconfigured).await;
    let addr = h.local_addr();
    let r = call(addr, "PUT", "/v1/config/project", Some(TOKEN), Some(&with_confirm), None).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    let d = wait_job(addr, id, 10).await;
    assert_eq!((d.job.state, d.job.exit_code), (JobState::Done, Some(0)), "{:?}", d.job);
    assert!(d.job.message.starts_with("配置已保存"));
    assert!(d.job.result.unwrap().doctor.unwrap().can_start, "写完配置自动跑了 doctor");
    let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert_eq!(s.project.unwrap().name, "AvevaPlantSample");

    let probe = |p: String| async move { get(addr, &format!("/v1/fs/probe?path={}", deploy_agent::http::percent_encode(&p))).await };
    let f: proto::FsProbe = probe(root.display().to_string()).await.json();
    assert!(f.exists && f.is_dir && f.readable);
    let f: proto::FsProbe = probe(root.join("没有这个目录").display().to_string()).await.json();
    assert!(!f.exists);
    assert_eq!(probe("relative\\dir".into()).await.status, 400);
    assert_eq!(probe("\\\\server".into()).await.status, 400);
    assert_eq!(probe("\\\\?\\C:\\x".into()).await.status, 400);
    assert_eq!(probe("\\\\.\\COM1".into()).await.status, 400);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_file_rotates_at_the_limit() {
    let root = temp_root("rotate");
    let mut cfg = test_config(&root);
    cfg.audit_rotate_bytes = 2048;
    cfg.unauthorized_delay = Duration::from_millis(1);
    let (h, _script) = start_scripted_with(cfg).await;
    let addr = h.local_addr();
    for _ in 0..20 {
        assert_eq!(call(addr, "GET", "/v1/info", Some("fake-wrong-token"), None, None).await.status, 401);
    }
    let dir = root.join("logs").join("gui");
    let cur = std::fs::metadata(dir.join("agent-audit.jsonl")).unwrap().len();
    let old = std::fs::metadata(dir.join("agent-audit.jsonl.1")).unwrap().len();
    assert!(old >= 2048, "满了改名 .1：{old}");
    assert!(cur < 2048 + 512, "当前文件从头写：{cur}");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn not_ready_before_first_snapshot_and_bad_requests() {
    let root = temp_root("notready");
    let script = Script::default();
    let h = start_agent(test_config(&root), Box::new(ScriptedBackend(script.clone()))).await.unwrap();
    let addr = h.local_addr();
    let r = get(addr, "/v1/status").await;
    assert_eq!((r.status, r.error()), (503, "not_ready".to_string()));
    // 头太大：431
    let mut s = TcpStream::connect(addr).await.unwrap();
    let big = format!("GET /v1/ping HTTP/1.1\r\nHost: x\r\nX-Pad: {}\r\n\r\n", "a".repeat(20_000));
    s.write_all(big.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw).await;
    assert!(String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 431"));
    // 体太大：413
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"POST /v1/jobs HTTP/1.1\r\nHost: x\r\nContent-Length: 99999999\r\n\r\n").await.unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw).await;
    assert!(String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 413"));
    // 缺省上限是 1 MiB：2 MiB 的任务请求也是 413（只有传内容的路由放宽）
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(b"POST /v1/jobs HTTP/1.1\r\nHost: x\r\nContent-Length: 2097152\r\n\r\n").await.unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw).await;
    assert!(String::from_utf8_lossy(&raw).starts_with("HTTP/1.1 413"));
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 免令牌模式（受控内网用）：只放行只读接口；写接口照旧要令牌；不给跨源应答头，预检也不给。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_auth_opens_only_reads_and_sends_no_cors_headers() {
    let root = temp_root("noauth");
    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    let h = start_mock_with(cfg, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let origin = [("Origin", "http://other-site.example")];

    let r = call_h(addr, "GET", "/v1/status?summary=1", None, None, None, &origin).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.header("Access-Control-Allow-Origin").is_none(), "免令牌模式不给跨源");
    assert_eq!(call(addr, "GET", "/v1/info", None, None, None).await.status, 200);
    assert_eq!(call(addr, "GET", "/v1/watchdog", None, None, None).await.status, 200, "守护的样子也是只读查看");

    for (m, path, body) in [
        ("POST", "/v1/jobs", r#"{"kind":"doctor"}"#),
        ("POST", "/v1/refresh", "{}"),
        ("PUT", "/v1/config/services", "{}"),
        ("PUT", "/v1/watchdog", r#"{"enabled":false}"#),
        ("POST", "/v1/watchdog/resume", r#"{"service":"backend"}"#),
        ("POST", "/v1/services/upgrade", "{}"),
        ("POST", "/v1/upgrade/sessions", "{}"),
    ] {
        let r = call(addr, m, path, None, Some(body), None).await;
        assert_eq!((r.status, r.error()), (401, "unauthorized".to_string()), "{m} {path}");
        assert!(r.json::<proto::ErrorBody>().message.contains("免令牌模式只开放查看"), "{}", r.body);
    }
    let r = call_h(addr, "OPTIONS", "/v1/jobs", None, None, None, &origin).await;
    assert_eq!(r.status, 204);
    assert!(r.header("Access-Control-Allow-Origin").is_none(), "预检也不放行");

    // 带了对的令牌，写接口照样能用
    let r = post(addr, "/v1/jobs", r#"{"kind":"doctor"}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 令牌模式下才给跨源应答头：没配名单放行任何来源（请求照样要令牌）；配了只认名单里的，回显来源并带 Vary。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cors_headers_only_in_token_mode_and_follow_cors_origins() {
    let root = temp_root("cors");
    let h = start_mock(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();
    let any = [("Origin", "http://any-site.example")];
    let r = call_h(addr, "GET", "/v1/info", Some(TOKEN), None, None, &any).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some("*"));
    assert!(r.header("Vary").is_none());
    let allow = r.header("Access-Control-Allow-Headers").unwrap_or_default();
    for name in ["Authorization", proto::HEADER_CLIENT, proto::header::KEY_ID, proto::header::NONCE, proto::header::SIGNATURE] {
        assert!(allow.contains(name), "要放行 {name}：{allow}");
    }
    let r = call_h(addr, "OPTIONS", "/v1/jobs", None, None, None, &any).await;
    assert_eq!((r.status, r.header("Access-Control-Allow-Origin")), (204, Some("*")), "预检不要令牌");
    let r = call_h(addr, "GET", "/v1/info", None, None, None, &any).await;
    assert_eq!((r.status, r.header("Access-Control-Allow-Origin")), (401, Some("*")), "跨源也照样要令牌，401 网页读得到");
    assert!(get(addr, "/v1/info").await.header("Access-Control-Allow-Origin").is_none(), "没带 Origin 就不给");
    h.shutdown().await;

    let mut cfg = test_config(&root);
    cfg.cors_origins = vec!["http://panel.example:8600".into()];
    let h = start_mock_with(cfg, FixtureName::Stopped).await;
    let addr = h.local_addr();
    let r = call_h(addr, "GET", "/v1/info", Some(TOKEN), None, None, &[("Origin", "http://panel.example:8600")]).await;
    assert_eq!(r.header("Access-Control-Allow-Origin"), Some("http://panel.example:8600"));
    assert_eq!(r.header("Vary"), Some("Origin"));
    let r = call_h(addr, "GET", "/v1/info", Some(TOKEN), None, None, &any).await;
    assert_eq!(r.status, 200);
    assert!(r.header("Access-Control-Allow-Origin").is_none(), "名单外的来源不给");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 推包接口挂在「升级密钥（要求时）+ `svc_push` HMAC-SHA256 验签」后面：
/// `require_key = true` 且无密钥时 403 upgrade_disabled；有密钥无签名 403 upgrade_signature；带合法 svc_push 签名才放行。
/// 免密钥（缺省）时这些路由不再被签名挡住。compare-path 拦截越界与盘符根目录。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_service_push_routes_need_upgrade_enabled() {
    use deploy_agent::upgrade_key::{self, UpgradeKey};

    let root = temp_root("svcpush");
    let outside = temp_root("svcpush-out");
    // 要求密钥、又没有 upgrade.key：五条写接口一律 403 upgrade_disabled
    let mut cfg = test_config(&root);
    cfg.upgrade.require_key = true;
    let h = start_mock_with(cfg, FixtureName::Stopped).await;
    let addr = h.local_addr();
    for (m, path) in [
        ("PUT", "/v1/services/upload?service=backend&rel_path=a.exe&offset=0&total=1"),
        ("POST", "/v1/services/compare-path"),
        ("POST", "/v1/services/stage-clear"),
        ("POST", "/v1/services/upgrade"),
        ("POST", "/v1/services/rollback"),
    ] {
        let r = call(addr, m, path, Some(TOKEN), Some("{}"), None).await;
        assert_eq!((r.status, r.error()), (403, "upgrade_disabled".to_string()), "{m} {path}：{}", r.body);
    }
    let audit = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    assert!(audit.contains("\"services.push\""), "挡下的也进审计");
    h.shutdown().await;

    // 免密钥（缺省）：同样的请求不再因为「没有密钥」被挡
    let h = start_mock(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();
    let r = call(addr, "POST", "/v1/services/stage-clear", Some(TOKEN), Some("{}"), None).await;
    assert_ne!(r.error(), "upgrade_disabled", "免密钥时不该回 upgrade_disabled：{}", r.body);

    // 开了升级（有升级密钥）但没带签名头：必须 403 upgrade_signature
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    for (m, path) in [
        ("PUT", "/v1/services/upload?service=backend&rel_path=a.exe&offset=0&total=1"),
        ("POST", "/v1/services/compare-path"),
        ("POST", "/v1/services/stage-clear"),
        ("POST", "/v1/services/upgrade"),
        ("POST", "/v1/services/rollback"),
    ] {
        let r = call(addr, m, path, Some(TOKEN), Some("{}"), None).await;
        assert_eq!((r.status, r.error()), (403, proto::upgrade_error_code::UPGRADE_SIGNATURE.to_string()), "无签名必须被拦：{m} {path}：{}", r.body);
    }

    // 签错用途（用 "job" 而不是 "svc_push"）也必须拒
    let sign_call = |method: &str, path: &str, use_: &str, body: &str| {
        let key = key.clone();
        let method = method.to_string();
        let path = path.to_string();
        let use_ = use_.to_string();
        let body = body.to_string();
        async move {
            let nr = post(addr, "/v1/upgrade/nonce", "").await;
            let nonce: proto::UpgradeNonce = nr.json();
            let hash = upgrade_key::body_sha256(body.as_bytes());
            let sig = key.sign(&use_, &nonce.nonce, &hash);
            let extra_owned = [
                (proto::header::KEY_ID, key.key_id()),
                (proto::header::NONCE, nonce.nonce),
                (proto::header::SIGNATURE, sig),
            ];
            let refs: Vec<(&str, &str)> = extra_owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
            call_h(addr, &method, &path, Some(TOKEN), Some(&body), None, &refs).await
        }
    };

    // 推包签名的用途：方法 + 路径 + 排序后的查询串（测试里的参数值都不需要转义）。
    let pu = |m: &str, p: &str| -> String {
        let (path, q) = p.split_once('?').unwrap_or((p, ""));
        let pairs: Vec<(String, String)> = q
            .split('&')
            .filter(|s| !s.is_empty())
            .map(|kv| {
                let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
                (k.to_string(), v.to_string())
            })
            .collect();
        proto::svc_push_use(m, path, &pairs)
    };

    let bad_use = sign_call("POST", "/v1/services/stage-clear", proto::SIGN_USE_JOB, r#"{"service":"backend"}"#).await;
    assert_eq!((bad_use.status, bad_use.error()), (403, proto::upgrade_error_code::UPGRADE_SIGNATURE.to_string()));

    // 签名绑着方法、路径、查询串：同一份签名换个参数、换条路由都不认。
    let payload0 = "MZ-x";
    let signed_for = format!("/v1/services/upload?service=backend&rel_path=aios-database.exe&offset=0&total={}&reset=1&finalize=1", payload0.len());
    for tampered in [
        signed_for.replace("service=backend", "service=database"),
        signed_for.replace("rel_path=aios-database.exe", "rel_path=other.exe"),
        signed_for.replace("finalize=1", "finalize=0"),
        signed_for.replace("&reset=1", ""),
        format!("{signed_for}&filename=x.exe"),
    ] {
        let r = sign_call("PUT", &tampered, &pu("PUT", &signed_for), payload0).await;
        assert_eq!((r.status, r.error()), (403, proto::upgrade_error_code::UPGRADE_SIGNATURE.to_string()), "改了查询串必须被拦：{tampered}：{}", r.body);
    }
    let cross = sign_call("POST", "/v1/services/rollback", &pu("POST", "/v1/services/upgrade"), r#"{"service":"backend"}"#).await;
    assert_eq!((cross.status, cross.error()), (403, proto::upgrade_error_code::UPGRADE_SIGNATURE.to_string()), "upgrade 的签名不能拿去 rollback：{}", cross.body);
    let no_backup = sign_call("POST", "/v1/services/rollback", &pu("POST", "/v1/services/rollback"), r#"{"service":"backend"}"#).await;
    assert_eq!((no_backup.status, no_backup.error()), (409, proto::upgrade_error_code::NOTHING_TO_ROLLBACK.to_string()), "没有备份可换回是 409：{}", no_backup.body);
    let bare = sign_call("POST", "/v1/services/stage-clear", proto::SIGN_USE_SVC_PUSH, r#"{"service":"backend"}"#).await;
    assert_eq!((bare.status, bare.error()), (403, proto::upgrade_error_code::UPGRADE_SIGNATURE.to_string()), "不带方法和路径的旧用途不认：{}", bare.body);
    let dup = format!("{signed_for}&service=database");
    let dup_r = sign_call("PUT", &dup, &pu("PUT", &dup), payload0).await;
    assert_eq!(dup_r.status, 400, "同名参数重复直接拒：{}", dup_r.body);
    let order = "/v1/services/upload?finalize=1&reset=1&total=4&offset=0&rel_path=aios-database.exe&service=backend";
    let order_r = sign_call("PUT", order, &pu("PUT", &signed_for), payload0).await;
    assert_eq!(order_r.status, 200, "参数换个顺序签名照认：{}", order_r.body);

    // 合法 svc_push 签名：PUT upload 与 POST stage-clear 均成功
    let payload = "MZ-aios-database 0.1.45 (built 2026-11-13 +08:00)";
    let up_path = format!("/v1/services/upload?service=backend&rel_path=aios-database.exe&offset=0&total={}&reset=1&finalize=1", payload.len());
    let up_r = sign_call("PUT", &up_path, &pu("PUT", &up_path), payload).await;
    assert_eq!(up_r.status, 200, "{}", up_r.body);

    let clr_r = sign_call("POST", "/v1/services/stage-clear", &pu("POST", "/v1/services/stage-clear"), r#"{"service":"backend"}"#).await;
    assert_eq!(clr_r.status, 200, "{}", clr_r.body);

    // compare-path：根内合法目录返回 candidate（不写进 staged），根外与盘符根目录被拒 400
    std::fs::create_dir_all(root.join("pkg/bin")).unwrap();
    std::fs::write(root.join("pkg/bin/aios-database.exe"), payload).unwrap();
    std::fs::write(outside.join("aios-database.exe"), payload).unwrap();

    let cmp_ok_body = serde_json::json!({ "service": "backend", "path": root.join("pkg").display().to_string(), "stage": false }).to_string();
    let cmp_ok = sign_call("POST", "/v1/services/compare-path", &pu("POST", "/v1/services/compare-path"), &cmp_ok_body).await;
    assert_eq!(cmp_ok.status, 200, "{}", cmp_ok.body);
    let v: serde_json::Value = serde_json::from_str(&cmp_ok.body).unwrap();
    assert!(v["services"][0]["staged"].is_null(), "stage=false 不得污染 staged");
    assert_eq!(v["services"][0]["candidate"]["version"], "0.1.45");

    let cmp_out_body = serde_json::json!({ "service": "backend", "path": outside.display().to_string(), "stage": false }).to_string();
    let cmp_out = sign_call("POST", "/v1/services/compare-path", &pu("POST", "/v1/services/compare-path"), &cmp_out_body).await;
    assert_eq!(cmp_out.status, 400, "越界路径必须拒绝：{}", cmp_out.body);

    #[cfg(windows)]
    {
        let cmp_drive = sign_call("POST", "/v1/services/compare-path", &pu("POST", "/v1/services/compare-path"), r#"{"path":"C:\\","stage":false}"#).await;
        assert_eq!(cmp_drive.status, 400, "盘符根目录必须拒绝：{}", cmp_drive.body);
    }

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_services_checks_unready_busy_toml_injection_and_agent_port() {
    let root = temp_root("cfgsvc");
    let script = Script::default();
    let mut cfg = test_config(&root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    let h = start_agent(cfg, Box::new(ScriptedBackend(script.clone()))).await.unwrap();
    let addr = h.local_addr();

    // 还没收到第一份快照时，PUT /v1/config/services 与 PUT /v1/config/project 都保守回 409
    let port_body = format!(r#"{{"database":18009,"backend":18022,"rs_server":19098,"frontend":13100,"loopback_only":true,"stack_name":"ok"}}"#);
    let r = call(addr, "PUT", "/v1/config/services", Some(TOKEN), Some(&port_body), None).await;
    assert_eq!((r.status, r.error()), (409, "services_running".to_string()), "无快照保守拒绝：{}", r.body);

    let proj_body = r#"{"e3d_root":"D:/AVEVA","name":"P","dir":"","code":"1516","mdb":"ALL","e3d_version":"e3d31","confirm":true}"#;
    let r = call(addr, "PUT", "/v1/config/project", Some(TOKEN), Some(proj_body), None).await;
    assert_eq!((r.status, r.error()), (409, "services_running".to_string()), "无快照禁止 Configure：{}", r.body);

    // 喂入全停快照
    let mut st = stack_state(false);
    for sv in &mut st.services {
        sv.pid = 0;
        sv.state = SvcState::Stopped;
    }
    script.push(BackendEvent::Snapshot(Box::new(st)));
    wait_ready(addr).await;

    std::fs::write(root.join("stack.default.toml"), "[guard]\nprotect_ports = [29999]\n").unwrap();

    // stack_name 含反斜杠注入 -> 400
    let inj = r#"{"database":18009,"backend":18022,"rs_server":19098,"frontend":13100,"stack_name":"evil\\"}"#;
    assert_eq!(call(addr, "PUT", "/v1/config/services", Some(TOKEN), Some(inj), None).await.status, 400);

    // 与代理监听端口冲突 -> 400
    let conflict_agent = format!(r#"{{"database":18009,"backend":18022,"rs_server":19098,"frontend":{}}}"#, addr.port());
    assert_eq!(call(addr, "PUT", "/v1/config/services", Some(TOKEN), Some(&conflict_agent), None).await.status, 400);

    // 与 stack.default.toml 的 protect_ports 冲突 -> 400
    let prot_hit = r#"{"database":29999,"backend":18022,"rs_server":19098,"frontend":13100}"#;
    assert_eq!(call(addr, "PUT", "/v1/config/services", Some(TOKEN), Some(prot_hit), None).await.status, 400);

    // 有活跃任务时 -> 409 busy
    let job_r = post(addr, "/v1/jobs", r#"{"kind":"doctor"}"#).await;
    assert_eq!(job_r.status, 202);
    let busy_r = call(addr, "PUT", "/v1/config/services", Some(TOKEN), Some(&port_body), None).await;
    assert_eq!((busy_r.status, busy_r.error()), (409, "busy".to_string()), "{}", busy_r.body);

    // 结束任务后修改成功
    let jid = job_r.json::<proto::JobAccepted>().job_id;
    script.push(BackendEvent::JobStarted { id: 1, kind: deploy_agent::JobKind::Doctor });
    script.push(BackendEvent::JobFinished { id: 1, kind: deploy_agent::JobKind::Doctor, exit_code: 0, message: "ok".into() });
    let _ = wait_job(addr, jid, 5).await;

    let ok_r = call(addr, "PUT", "/v1/config/services", Some(TOKEN), Some(&port_body), None).await;
    assert_eq!(ok_r.status, 200, "{}", ok_r.body);
    assert!(std::fs::read_to_string(root.join("stack.toml")).unwrap().contains("18022"));
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_mode_single_service_stop_checks_dependents_and_caps_match() {
    let root = temp_root("deps-stop");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();

    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    for cap in ["config.services", "services.versions", "services.push", "jobs.cancel", "jobs.stop_single", proto::CAP_UPGRADE] {
        assert!(info.caps.iter().any(|c| c == cap), "缺少能力 {cap}：{:?}", info.caps);
    }

    // 真实模式下 database 与 backend 都在跑：不带 force 停 database 必须被 dependents 检查拦下 (409)
    let r = post(addr, "/v1/jobs", r#"{"kind":"stop","args":{"service":"database","force":false},"confirm":true}"#).await;
    assert_eq!((r.status, r.error()), (409, "services_running".to_string()), "{}", r.body);

    // 带 force: true 放行
    let r = post(addr, "/v1/jobs", r#"{"kind":"stop","args":{"service":"database","force":true},"confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    script.push(BackendEvent::JobStarted { id: 1, kind: deploy_agent::JobKind::Stop(SvcName::Database) });
    script.push(BackendEvent::JobFinished { id: 1, kind: deploy_agent::JobKind::Stop(SvcName::Database), exit_code: 0, message: "ok".into() });
    let _ = wait_job(addr, id, 5).await;
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthorized_flood_does_not_stall_and_queue_ignores_info_warning() {
    let root = temp_root("flood-queue");
    let mut cfg = test_config(&root);
    cfg.unauthorized_burst = 3;
    cfg.unauthorized_delay = Duration::from_millis(20);
    cfg.unauthorized_slow_delay = Duration::from_secs(2);
    let (h, script) = start_scripted_with(cfg).await;
    let addr = h.local_addr();

    // 连续 10 次错令牌（远超 burst=3），总耗时必须远小于 2s（绝不触发 2s 睡眠阻塞槽位）
    let t0 = Instant::now();
    for _ in 0..10 {
        let r = call(addr, "GET", "/v1/info", Some("wrong-token"), None, None).await;
        assert_eq!(r.status, 401);
    }
    assert!(t0.elapsed() < Duration::from_millis(1200), "超限流阈值后不应睡眠 2s：{:?}", t0.elapsed());

    // queue/pause 期间来普通 Info 和普通 Warning 不得误杀成 409 rejected
    let waiter = tokio::spawn(async move { post(addr, "/v1/queue/pause", "").await });
    tokio::time::sleep(Duration::from_millis(120)).await;
    script.push(BackendEvent::Notice { kind: NoticeKind::Info, title: "提示".into(), message: "普通信息".into() });
    script.push(BackendEvent::Notice { kind: NoticeKind::Warning, title: "磁盘偏低".into(), message: "注意空间".into() });
    tokio::time::sleep(Duration::from_millis(120)).await;
    let mut paused_st = stack_state(true);
    paused_st.backend.as_mut().unwrap().queue_paused = true;
    script.push(BackendEvent::Snapshot(Box::new(paused_st)));
    let qr = waiter.await.unwrap();
    assert_eq!(qr.status, 200, "普通 Info/Warning 不应误杀 queue/pause：{}", qr.body);
    assert_eq!(qr.json::<proto::QueueSwitch>().paused, Some(true));

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

fn with_room(status: &str, edge: bool, problems: &[&str]) -> StackState {
    let mut st = stack_state(true);
    st.backend = Some(proto::BackendHealth {
        status: "ok".into(),
        room_status: status.into(),
        room_phase: if edge { "edge-recompute".into() } else if status == "loading" { "source-snapshot".into() } else { String::new() },
        room_rooms: 12,
        room_panels_ready: 40,
        room_panels_total: 40,
        room_edge_recompute_in_flight: edge,
        room_owed_dbnums: if status == "degraded" { 2 } else { 0 },
        room_problems: problems.iter().map(|s| (*s).to_string()).collect(),
        room_error: problems.first().copied().unwrap_or("").into(),
        ..Default::default()
    });
    st
}

async fn wait_room(addr: SocketAddr, status: &str) -> proto::BackendHealth {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
        if let Some(b) = s.backend.clone()
            && (b.room_status == status || Instant::now() > deadline)
        {
            assert_eq!(b.room_status, status, "房间状态没跟上：{}", b.room_status);
            return b;
        }
        if Instant::now() > deadline {
            panic!("3 秒内没有房间状态 {status}");
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

fn finish_script(script: &Script, kind: deploy_agent::JobKind) {
    script.push(BackendEvent::JobStarted { id: 1, kind });
    script.push(BackendEvent::JobFinished { id: 1, kind, exit_code: 0, message: "完成".into() });
}

/// 房间门禁挡生成模型；`rebuild_rooms` 要确认；健康摘要带上房间字段。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn room_gate_blocks_init_and_rebuild_rooms_is_a_job() {
    let root = temp_root("room-gate");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();

    let fresh: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert_eq!(fresh.backend.unwrap().room_status, "", "老快照没有房间字段时是空串");

    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[1112]}}"#).await;
    assert_eq!((r.status, r.error()), (409, "confirm_required".to_string()));
    assert!(script.sent().is_empty(), "没确认就不交给后端");

    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[1112]},"confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(script.sent(), vec![BackendCommand::Init { dbnums: vec![1112], allow_degraded_rooms: false }]);
    finish_script(&script, deploy_agent::JobKind::Init);
    assert_eq!(wait_job(addr, id, 5).await.job.exit_code, Some(0));

    script.push(BackendEvent::Snapshot(Box::new(with_room("blocked", false, &["缺房间树"]))));
    let b = wait_room(addr, "blocked").await;
    assert_eq!((b.room_rooms, b.room_panels_ready, b.room_panels_total, b.room_error.as_str()), (12, 40, 40, "缺房间树"));
    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[1112]},"confirm":true}"#).await;
    assert_eq!((r.status, r.error()), (409, "room_gate".to_string()), "{}", r.body);
    assert!(r.json::<proto::ErrorBody>().message.contains("未通过"));
    assert_eq!(script.sent().len(), 1, "未通过时不交给后端");

    script.push(BackendEvent::Snapshot(Box::new(with_room("loading", false, &[]))));
    wait_room(addr, "loading").await;
    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[1112]},"confirm":true}"#).await;
    assert_eq!(r.error(), "room_gate");
    assert!(r.json::<proto::ErrorBody>().message.contains("正在初始化"));

    script.push(BackendEvent::Snapshot(Box::new(with_room("ready", true, &[]))));
    wait_room(addr, "ready").await;
    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[1112]},"confirm":true}"#).await;
    assert_eq!(r.error(), "room_gate", "边还在重算时也不能生成：{}", r.body);

    script.push(BackendEvent::Snapshot(Box::new(with_room("degraded", false, &["缺 2 个库的房间"]))));
    let b = wait_room(addr, "degraded").await;
    assert_eq!(b.room_owed_dbnums, 2);
    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[1112]},"confirm":true}"#).await;
    assert_eq!(r.error(), "room_gate");
    assert!(r.json::<proto::ErrorBody>().message.contains("缺口"));
    let r = post(addr, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[1112],"allow_degraded_rooms":true},"confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(script.sent().last().cloned(), Some(BackendCommand::Init { dbnums: vec![1112], allow_degraded_rooms: true }));
    finish_script(&script, deploy_agent::JobKind::Init);
    assert_eq!(wait_job(addr, id, 5).await.job.exit_code, Some(0));

    let r = post(addr, "/v1/jobs", r#"{"kind":"rebuild_rooms"}"#).await;
    assert_eq!((r.status, r.error()), (409, "confirm_required".to_string()));
    let r = post(addr, "/v1/jobs", r#"{"kind":"rebuild_rooms","confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(script.sent().last().cloned(), Some(BackendCommand::RebuildRooms));
    finish_script(&script, deploy_agent::JobKind::RebuildRooms);
    assert_eq!(wait_job(addr, id, 5).await.job.exit_code, Some(0));

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 模拟后端自己把房间重算走完，日志里能看到三个阶段。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mock_rebuild_rooms_reports_stages_and_ready_counts() {
    let root = temp_root("room-mock");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let b = wait_room(addr, "ready").await;
    assert_eq!((b.room_rooms, b.room_panels_ready, b.room_panels_total), (12, 40, 40));

    let r = post(addr, "/v1/jobs", r#"{"kind":"rebuild_rooms","confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    let d = wait_job(addr, id, 20).await;
    assert_eq!((d.job.state, d.job.exit_code), (JobState::Done, Some(0)), "{:?}", d.job);
    let out: proto::JobOutput = get(addr, &format!("/v1/jobs/{id}/output?after=0")).await.json();
    let text = out.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n");
    assert!(text.contains("source-snapshot"), "{text}");
    assert!(text.contains("mesh-warm"), "{text}");
    assert!(text.contains("edge-recompute"), "{text}");
    let b = wait_room(addr, "ready").await;
    assert_eq!(b.room_rooms, 12);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ADR-108：`reinit_meta` 要确认、`dbnums` 可不给；`GET /v1/project` 与元素页在模拟站点上走得通；
/// 免令牌模式下状态表能看、元素明细要令牌。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reinit_meta_is_a_confirmed_job_and_project_elements_need_a_token() {
    let root = temp_root("project-meta");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();

    let r = post(addr, "/v1/jobs", r#"{"kind":"reinit_meta"}"#).await;
    assert_eq!((r.status, r.error()), (409, "confirm_required".to_string()));
    assert!(script.sent().is_empty(), "没确认就不交给后端");
    let r = post(addr, "/v1/jobs", r#"{"kind":"reinit_meta","args":{"dbnums":[]},"confirm":true}"#).await;
    assert_eq!((r.status, r.error()), (400, "bad_request".to_string()), "{}", r.body);

    let r = post(addr, "/v1/jobs", r#"{"kind":"reinit_meta","confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(script.sent(), vec![BackendCommand::ReinitMeta { dbnums: None }], "不给 dbnums = 全部");
    finish_script(&script, deploy_agent::JobKind::ReinitMeta);
    assert_eq!(wait_job(addr, id, 5).await.job.exit_code, Some(0));

    let r = post(addr, "/v1/jobs", r#"{"kind":"reinit_meta","args":{"dbnums":[8191]},"confirm":true}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(script.sent().last().cloned(), Some(BackendCommand::ReinitMeta { dbnums: Some(vec![8191]) }));
    finish_script(&script, deploy_agent::JobKind::ReinitMeta);
    assert_eq!(wait_job(addr, id, 5).await.job.exit_code, Some(0));
    h.shutdown().await;

    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    let h = start_mock_with(cfg, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let meta = call(addr, "GET", "/v1/project", None, None, None).await;
    assert_eq!(meta.status, 200, "免令牌模式下状态表能看：{}", meta.body);
    let meta: proto::ProjectMeta = meta.json();
    assert_eq!(meta.state, proto::project_state::OK);
    assert!(meta.libraries.iter().any(|l| l.db_type == "SYST"));
    assert_eq!(call(addr, "GET", "/v1/project/elements?dbnum=8191&noun=USER", None, None, None).await.status, 401, "元素明细免令牌也要令牌");
    let page: proto::MetaElementPage = get(addr, "/v1/project/elements?dbnum=8191&noun=USER&limit=2").await.json();
    assert_eq!((page.state.as_str(), page.total, page.items.len()), ("ok", 4, 2));
    assert_eq!(page.redacted, ["PASEXT", "PASS"]);
    assert_eq!(get(addr, "/v1/project/elements").await.status, 400, "要给 dbnum");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 模拟站点经同一条 GET 路由验证换号合并，再切换为最小交付单元。仅用固定样例。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn increment_view_is_read_only_and_the_two_modes_are_independent() {
    let root = temp_root("increment-view");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    assert!(info.caps.iter().any(|cap| cap == "increment_view"));

    for (by_name, by_unit, noun) in [
        (false, false, "BOX"),
        (true, false, "BOX"),
        (true, true, "EQUI"),
        (false, true, "EQUI"),
    ] {
        let path = format!(
            "/v1/increment-view?dbnum=8000&site=%2FSITE-A&by_name={by_name}&by_unit={by_unit}"
        );
        let response = get(addr, &path).await;
        assert_eq!(response.status, 200);
        let view: proto::NameDiffView = response.json();
        assert_eq!(view.state, proto::project_state::OK);
        let report = view.report.unwrap();
        assert_eq!(report["by_name"], by_name);
        assert_eq!(report["by_unit"], by_unit);
        assert_eq!(report["total"], if by_name { 1 } else { 3 });
        assert_eq!(report["hidden_renumbered"], usize::from(by_name));
        assert_eq!(report["items"][0]["noun"], noun);
        assert_eq!(report["items"][0]["category"], "modified");
        assert!(report.get("hidden_coordinate_roundoff").is_none());
        if by_name {
            let filtered: proto::NameDiffView =
                get(addr, &format!("{path}&ignore_coordinate_roundoff=true")).await.json();
            let verified = filtered.report.unwrap();
            assert_eq!(verified["hidden_coordinate_roundoff"], 0);
            assert_eq!(verified["items"], report["items"]);
        }
    }
    let outside: proto::NameDiffView = get(addr, "/v1/increment-view?dbnum=8000&site=%2FOTHER")
        .await
        .json();
    assert_eq!(outside.report.unwrap()["total"], 0);
    for path in ["/v1/increment-view", "/v1/increment-view?dbnum=0"] {
        assert_eq!(get(addr, path).await.status, 400);
    }
    assert_eq!(post(addr, "/v1/increment-view?dbnum=8000", "{}").await.status, 405);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 名称口径（`GET /v1/name-diff`，gen-model ADR-098）：`caps` 里有 `name_diff`；模拟站点给协议样例；
/// 参数不对回 400（不去问后端）；只认 GET。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn name_diff_is_a_read_only_forward_that_validates_its_query() {
    let root = temp_root("name-diff");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();

    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    assert!(info.caps.iter().any(|c| c == "name_diff"), "{:?}", info.caps);

    for path in ["/v1/name-diff?dbnum=8000&from=788&b=788", "/v1/name-diff?dbnum=8000&a=787&b=788&category=modified", "/v1/name-diff?dbnum=8000"] {
        let r = get(addr, path).await;
        assert_eq!(r.status, 200, "{path}：{}", r.body);
        let view: proto::NameDiffView = r.json();
        assert_eq!(view.state, proto::project_state::OK, "{path}");
        let report = view.report.expect("模拟站点带样例");
        assert_eq!(report["dbnum"], 8000);
        assert!(report["rows"].as_array().is_some_and(|rows| !rows.is_empty()), "{path}");
    }
    for bad in ["/v1/name-diff", "/v1/name-diff?dbnum=0", "/v1/name-diff?dbnum=8000&a=1", "/v1/name-diff?dbnum=8000&from=1", "/v1/name-diff?dbnum=8000&a=1&from=2&b=3"] {
        let r = get(addr, bad).await;
        assert_eq!((r.status, r.error()), (400, "bad_request".to_string()), "{bad}：{}", r.body);
    }
    assert_eq!(post(addr, "/v1/name-diff?dbnum=8000", "{}").await.status, 405, "只认 GET");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 1. 未授权的大请求体在读完请求头后立刻回 401（不等对方发完 8 MiB 体）；
/// 2. 免令牌模式下 `/v1/fs/probe` 仍要求令牌，且配置了 `browse_roots` 时越界路径回 403；
/// 3. 单服务热升级/回滚纳入全局 `JobTable` 互斥，另一个任务在跑时回 409 `busy`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_before_body_probe_roots_and_svc_upgrade_job_mutex() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let root = temp_root("p1-guards");
    let allowed_dir = root.join("allowed-e3d");
    std::fs::create_dir_all(&allowed_dir).unwrap();

    // (a) 免令牌 + browse_roots：/v1/fs/probe 无令牌回 401，带令牌但越界回 403，范围内回 200
    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    cfg.browse_roots = vec![allowed_dir.display().to_string()];
    let h = start_mock_with(cfg, FixtureName::Stopped).await;
    let addr = h.local_addr();

    let enc_allowed = deploy_agent::http::percent_encode(&allowed_dir.display().to_string());
    assert_eq!(call(addr, "GET", &format!("/v1/fs/probe?path={enc_allowed}"), None, None, None).await.status, 401);
    assert_eq!(get(addr, &format!("/v1/fs/probe?path={enc_allowed}")).await.status, 200);
    // 多写斜杠的写法路由照样认（空段不算），所以也得照样要令牌
    for p in ["//v1/fs/probe", "/v1//fs/probe", "/v1/fs//probe", "/v1/fs/probe/"] {
        assert_eq!(call(addr, "GET", &format!("{p}?path={enc_allowed}"), None, None, None).await.status, 401, "{p}");
        assert_eq!(get(addr, &format!("{p}?path={enc_allowed}")).await.status, 200, "{p}：带了令牌照常能用");
    }
    let outside = std::env::temp_dir().display().to_string();
    let enc_outside = deploy_agent::http::percent_encode(&outside);
    assert_eq!(get(addr, &format!("/v1/fs/probe?path={enc_outside}")).await.status, 403);

    // (b) 未授权 PUT 声明 8 MiB Content-Length 但不发请求体：服务端读完头即回 401，不卡死等体
    let mut raw_cli = tokio::net::TcpStream::connect(addr).await.unwrap();
    let sha = "a".repeat(64);
    let head = format!("PUT /v1/upgrade/sessions/u1/blobs/{sha} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 8388608\r\n\r\n");
    raw_cli.write_all(head.as_bytes()).await.unwrap();
    let mut resp_buf = vec![0u8; 1024];
    let n = tokio::time::timeout(Duration::from_secs(3), raw_cli.read(&mut resp_buf))
        .await
        .expect("应在读体前迅速返回 401")
        .unwrap();
    let resp_head = String::from_utf8_lossy(&resp_buf[..n]);
    assert!(resp_head.starts_with("HTTP/1.1 401 "), "{resp_head}");
    drop(raw_cli);
    h.shutdown().await;

    // (c) 有活跃任务时，单服务 upgrade / rollback 回 409 busy
    let (h2, script) = start_scripted(&root).await;
    let addr2 = h2.local_addr();
    let r = post(addr2, "/v1/jobs", r#"{"kind":"init","args":{"dbnums":[1112]},"confirm":true}"#).await;
    assert_eq!(r.status, 202);
    let active_id = r.json::<proto::JobAccepted>().job_id;
    script.push(BackendEvent::JobStarted { id: 1, kind: deploy_agent::JobKind::Init });

    let up_r = post(addr2, "/v1/services/upgrade", r#"{"service":"backend"}"#).await;
    assert_eq!((up_r.status, up_r.error()), (409, "busy".to_string()));
    assert_eq!(up_r.json::<proto::ErrorBody>().busy_job_id, Some(active_id));

    let rb_r = post(addr2, "/v1/services/rollback", r#"{"service":"backend"}"#).await;
    assert_eq!((rb_r.status, rb_r.error()), (409, "busy".to_string()));

    script.push(BackendEvent::JobFinished { id: 1, kind: deploy_agent::JobKind::Init, exit_code: 0, message: "完成".into() });
    assert_eq!(wait_job(addr2, active_id, 5).await.job.exit_code, Some(0));
    h2.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// `GET /v1/e3d/projects`、`GET /v1/e3d/mdbs`：只回认得出的工程；免令牌模式照旧要令牌，`browse_roots` 外回 403；
/// 工程名不是一段文件夹名、工程里没有系统库都回 400；只认 GET，别的方法 405 且 `Allow: GET`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e3d_projects_and_mdbs_need_the_token_and_stay_inside_browse_roots() {
    let root = temp_root("e3d-list");
    let e3d = root.join("E3D");
    for d in ["Plant/APS000", "Empty", "NoSys/abc000"] {
        std::fs::create_dir_all(e3d.join(d)).unwrap();
    }
    std::fs::write(e3d.join("Plant/APS000/apssys"), b"").unwrap();
    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    cfg.browse_roots = vec![e3d.display().to_string()];
    let h = start_mock_with(cfg, FixtureName::Stopped).await;
    let addr = h.local_addr();
    let enc = deploy_agent::http::percent_encode(&e3d.display().to_string());

    let list = format!("/v1/e3d/projects?root={enc}");
    assert_eq!(call(addr, "GET", &list, None, None, None).await.status, 401);
    for p in ["//v1/e3d/projects", "/v1//e3d/projects", "/v1/e3d//projects"] {
        assert_eq!(call(addr, "GET", &format!("{p}?root={enc}"), None, None, None).await.status, 401, "{p}：多写斜杠也要令牌");
    }
    let r = get(addr, &list).await;
    assert_eq!(r.status, 200);
    let ps = r.json::<proto::E3dProjectList>();
    assert_eq!(ps.projects, vec![proto::E3dProject { name: "Plant".into(), code: "APS".into() }]);
    assert_eq!(ps.root, e3d.display().to_string());
    let outside = deploy_agent::http::percent_encode(&std::env::temp_dir().display().to_string());
    assert_eq!(get(addr, &format!("/v1/e3d/projects?root={outside}")).await.status, 403);
    assert_eq!(get(addr, "/v1/e3d/projects?root=relative").await.status, 400);

    let mdbs = |project: &str| format!("/v1/e3d/mdbs?root={enc}&project={}", deploy_agent::http::percent_encode(project));
    assert_eq!(call(addr, "GET", &mdbs("Plant"), None, None, None).await.status, 401);
    for bad in ["", "..", "a\\b", "a/b", "C:x"] {
        assert_eq!(get(addr, &mdbs(bad)).await.status, 400, "{bad:?}");
    }
    let r = get(addr, &mdbs("NoSys")).await;
    assert_eq!(r.status, 400);
    assert!(r.json::<proto::ErrorBody>().message.contains("没找到 E3D 系统库"));

    for p in [list.clone(), mdbs("Plant")] {
        let r = post(addr, &p, "").await;
        assert_eq!((r.status, r.error()), (405, proto::error_code::METHOD_NOT_ALLOWED.to_string()), "{p}：{}", r.body);
        assert_eq!(r.header("Allow"), Some("GET"), "{p}");
    }
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ───────────────────────── 房间清单（GET /v1/rooms） ─────────────────────────
//
// 脚本后端不会自己答 `ListRooms`：请求挂着，单测看到命令以后再喂 `BackendEvent::Rooms`。

/// 起一个脚本后端的代理；`wait` = 读房间清单最多等多久（只有「到点」那一条会等满）。
async fn start_rooms(tag: &str, wait: Duration) -> (PathBuf, AgentHandle, Script) {
    let root = temp_root(tag);
    let mut cfg = test_config(&root);
    cfg.rooms_wait_max = wait;
    let (h, script) = start_scripted_with(cfg).await;
    (root, h, script)
}

fn rooms_ok(generation: &str, n: usize) -> proto::RoomsRead {
    proto::RoomsRead {
        state: proto::rooms_state::OK.into(),
        generation: generation.into(),
        counts: proto::rooms_counts::READY.into(),
        owed_dbnums: Some(Vec::new()),
        rooms: (0..n)
            .map(|i| proto::RoomRow {
                refno: format!("24381_{}", 100 + i),
                // 故意不按房间号排：代理不重排
                room_num: format!("R{}", 900 - i),
                name: if i % 2 == 0 { format!("/1RX-RM01-R{}", 900 - i) } else { String::new() },
                dbnum: if i % 3 == 2 { None } else { Some(7997) },
                panel_count: i as u32,
                panel_refnos: match i {
                    0 => Some(vec![]),
                    1 => Some(vec!["24381_300".into()]),
                    _ => None,
                },
                missing_panel_refnos: (i == 1).then(|| vec!["24381_300".into()]),
                member_count: if i % 4 == 3 { None } else { Some(10 * i as u64) },
                member_counts_by_dbnum: match i {
                    0 => Some(Default::default()),
                    i if i % 4 == 3 => None,
                    _ => Some([("8000".to_string(), 10 * i as u64)].into()),
                },
            })
            .collect(),
        ..Default::default()
    }
}

fn rooms_unavailable(state: &str, reason: &str) -> proto::RoomsRead {
    proto::RoomsRead::unavailable(state, reason)
}

fn list_rooms_sent(script: &Script) -> usize {
    script.sent().iter().filter(|c| matches!(c, BackendCommand::ListRooms)).count()
}

/// 等脚本后端收到第 `n` 个 `ListRooms`（请求在另一个任务里挂着）。
async fn wait_list_rooms(script: &Script, n: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while list_rooms_sent(script) < n {
        assert!(Instant::now() < deadline, "3 秒内没有等到第 {n} 个 ListRooms");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// 发一个读清单的请求（挂着），等后端收到命令再喂这份结果，返回答复。
async fn read_rooms(addr: SocketAddr, script: &Script, path: &'static str, read: proto::RoomsRead) -> proto::RoomList {
    let before = list_rooms_sent(script);
    let req = tokio::spawn(async move { get(addr, path).await });
    wait_list_rooms(script, before + 1).await;
    script.push(BackendEvent::Rooms(Box::new(read)));
    let r = req.await.unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()
}

fn stack_with_generation(generation: &str) -> StackState {
    let mut st = stack_state(true);
    st.backend = Some(proto::BackendHealth { status: "ok".into(), room_status: "ready".into(), room_generation: generation.into(), ..Default::default() });
    st
}

async fn wait_status(addr: SocketAddr, what: &str, ok: impl Fn(&proto::StatusSnapshot) -> bool) -> proto::StatusSnapshot {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
        if ok(&s) {
            return s;
        }
        assert!(Instant::now() < deadline, "3 秒内状态没有变成：{what}");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn wait_generation(addr: SocketAddr, generation: &str) {
    wait_status(addr, generation, |s| s.backend.as_ref().is_some_and(|b| b.room_generation == generation)).await;
}

/// ① 第一次读：发出恰好一个 `ListRooms`，结果没到之前请求挂着，喂了事件就拿到清单。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_01_first_read_sends_exactly_one_command_and_waits_for_the_result() {
    let (root, h, script) = start_rooms("rooms-01", Duration::from_secs(5)).await;
    let addr = h.local_addr();
    assert_eq!(list_rooms_sent(&script), 0, "没有人读清单就不发命令");

    let req = tokio::spawn(async move { get(addr, "/v1/rooms").await });
    wait_list_rooms(&script, 1).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!req.is_finished(), "结果没到之前请求挂着");
    assert_eq!(list_rooms_sent(&script), 1);

    let read = rooms_ok("g1", 5);
    script.push(BackendEvent::Rooms(Box::new(read.clone())));
    let r = req.await.unwrap();
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.contains("\"state\":\"ok\"") && !r.body.contains("\"read\""), "读取结果摊在顶层：{}", r.body);
    let body: serde_json::Value = r.json();
    assert_eq!(body["rooms"][0]["panel_refnos"], serde_json::json!([]));
    assert_eq!(body["rooms"][1]["panel_refnos"], serde_json::json!(["24381_300"]));
    assert!(body["rooms"][2].get("panel_refnos").is_none());
    assert_eq!(body["rooms"][1]["missing_panel_refnos"], serde_json::json!(["24381_300"]));
    assert!(body["rooms"][2].get("missing_panel_refnos").is_none());
    let list: proto::RoomList = r.json();
    assert_eq!((list.schema, list.agent_version.as_str(), list.seq), (proto::SCHEMA, deploy_agent::AGENT_VERSION, 1));
    assert!(list.at.is_some(), "带收到时刻");
    assert_eq!(list.read, read, "读取结果原样到达，行的次序不动");
    assert_eq!(list_rooms_sent(&script), 1, "恰好一个 ListRooms");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ② 一分钟内再读：直接给留着的那一份，不再发命令。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_02_second_read_within_a_minute_sends_nothing() {
    let (root, h, script) = start_rooms("rooms-02", Duration::from_secs(5)).await;
    let addr = h.local_addr();
    let first = read_rooms(addr, &script, "/v1/rooms", rooms_ok("", 3)).await;

    let t0 = Instant::now();
    let again: proto::RoomList = get(addr, "/v1/rooms").await.json();
    assert!(t0.elapsed() < Duration::from_secs(2), "直接给，不等：{:?}", t0.elapsed());
    assert_eq!(again, first, "同一份：收到时刻和序号都不变");
    assert_eq!(list_rooms_sent(&script), 1, "不再发命令");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ③ `fresh=1`：不用留着的那一份，再发一次。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_03_fresh_reads_again() {
    let (root, h, script) = start_rooms("rooms-03", Duration::from_secs(5)).await;
    let addr = h.local_addr();
    let first = read_rooms(addr, &script, "/v1/rooms", rooms_ok("", 2)).await;
    let second = read_rooms(addr, &script, "/v1/rooms?fresh=1", rooms_ok("", 5)).await;
    assert_eq!(list_rooms_sent(&script), 2, "fresh=1 再发一次");
    assert_eq!((second.seq, second.read.rooms.len()), (first.seq + 1, 5));

    // fresh=0 不算：照常直接给
    let third: proto::RoomList = get(addr, "/v1/rooms?fresh=0").await.json();
    assert_eq!(third, second);
    assert_eq!(list_rooms_sent(&script), 2);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ④ 两个并发请求：只发一个命令，两个都拿到同一份结果。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_04_concurrent_requests_share_one_command() {
    let (root, h, script) = start_rooms("rooms-04", Duration::from_secs(5)).await;
    let addr = h.local_addr();

    let a = tokio::spawn(async move { get(addr, "/v1/rooms").await });
    wait_list_rooms(&script, 1).await;
    let b = tokio::spawn(async move { get(addr, "/v1/rooms?fresh=1").await });
    // 给第二个请求时间到达
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!a.is_finished() && !b.is_finished());
    assert_eq!(list_rooms_sent(&script), 1, "已有一次在飞：第二个请求（即便带 fresh）只等，不再发");

    script.push(BackendEvent::Rooms(Box::new(rooms_ok("", 4))));
    let (ra, rb) = (a.await.unwrap(), b.await.unwrap());
    assert_eq!((ra.status, rb.status), (200, 200));
    let (la, lb): (proto::RoomList, proto::RoomList) = (ra.json(), rb.json());
    assert_eq!(la, lb, "两个请求拿到同一份");
    assert_eq!((la.seq, la.read.rooms.len()), (1, 4));
    assert_eq!(list_rooms_sent(&script), 1);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ⑤ 最近一次不是 `ok`：下一次读（不带 `fresh`）也会再发。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_05_a_result_that_is_not_ok_is_not_reused() {
    let (root, h, script) = start_rooms("rooms-05", Duration::from_secs(5)).await;
    let addr = h.local_addr();
    let first = read_rooms(addr, &script, "/v1/rooms", rooms_unavailable(proto::rooms_state::INITIALIZING, "房间模型正在初始化")).await;
    assert_eq!((first.read.state.as_str(), first.read.reason.as_str(), first.seq), ("initializing", "房间模型正在初始化", 1));

    let second = read_rooms(addr, &script, "/v1/rooms", rooms_ok("", 2)).await;
    assert_eq!(list_rooms_sent(&script), 2, "没读成的结果不直接给：再发一次");
    assert_eq!((second.read.state.as_str(), second.seq, second.read.rooms.len()), ("ok", 2, 2));

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ⑥ 状态里的房间模型代号变了（或状态说后端停了）：留着的那一份不再直接给。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_06_generation_change_in_the_status_stops_reuse() {
    let (root, h, script) = start_rooms("rooms-06", Duration::from_secs(5)).await;
    let addr = h.local_addr();
    script.push(BackendEvent::Snapshot(Box::new(stack_with_generation("g1"))));
    wait_generation(addr, "g1").await;

    let first = read_rooms(addr, &script, "/v1/rooms", rooms_ok("g1", 2)).await;
    let again: proto::RoomList = get(addr, "/v1/rooms").await.json();
    assert_eq!(again, first);
    assert_eq!(list_rooms_sent(&script), 1, "代号一致：直接给");

    // 房间模型换了一代
    script.push(BackendEvent::Snapshot(Box::new(stack_with_generation("g2"))));
    wait_generation(addr, "g2").await;
    let third = read_rooms(addr, &script, "/v1/rooms", rooms_ok("g2", 3)).await;
    assert_eq!(list_rooms_sent(&script), 2, "状态里的代号变了：重读");
    assert_eq!((third.seq, third.read.generation.as_str(), third.read.rooms.len()), (2, "g2", 3));
    let fourth: proto::RoomList = get(addr, "/v1/rooms").await.json();
    assert_eq!(fourth, third);
    assert_eq!(list_rooms_sent(&script), 2, "新一代的清单又可以直接给");

    // 后端停了：一分钟内的清单也不给，去问数据来源
    script.push(BackendEvent::Snapshot(Box::new(stack_state(false))));
    wait_status(addr, "后端停了", |s| s.backend.is_none()).await;
    let down = read_rooms(addr, &script, "/v1/rooms", rooms_unavailable(proto::rooms_state::BACKEND_DOWN, "后端没有运行")).await;
    assert_eq!(list_rooms_sent(&script), 3, "状态说后端没在跑：不给旧清单");
    assert_eq!((down.read.state.as_str(), down.read.rooms.len()), ("backend_down", 0));

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ⑦ 没有事件：到点回 `state = error` 加原因，HTTP 仍是 200；那一次还算在飞，迟到的结果照收。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_07_no_result_by_the_deadline_answers_error() {
    let (root, h, script) = start_rooms("rooms-07", Duration::from_millis(400)).await;
    let addr = h.local_addr();

    let t0 = Instant::now();
    let r = get(addr, "/v1/rooms").await;
    let took = t0.elapsed();
    assert_eq!(r.status, 200, "读不出也是 200：{}", r.body);
    let list: proto::RoomList = r.json();
    assert_eq!((list.read.state.as_str(), list.read.reason.as_str()), ("error", "0.4 秒内没有读到结果"));
    assert_eq!((list.at.clone(), list.seq, list.read.rooms.len(), list.read.owed_dbnums.clone()), (None, 0, 0, None));
    assert_eq!(list.read.counts, proto::rooms_counts::UNKNOWN);
    assert!(took >= Duration::from_millis(400) && took < Duration::from_secs(3), "等满上限就回：{took:?}");
    assert_eq!(list_rooms_sent(&script), 1);

    // 那一次还算在飞（不到 30 秒）：再读只等，不重复发
    let again: proto::RoomList = get(addr, "/v1/rooms").await.json();
    assert_eq!(again.read.state, "error");
    assert_eq!(list_rooms_sent(&script), 1);

    // 迟到的结果照收，之后直接给
    script.push(BackendEvent::Rooms(Box::new(rooms_ok("", 2))));
    let late: proto::RoomList = get(addr, "/v1/rooms").await.json();
    assert_eq!((late.read.state.as_str(), late.seq, late.read.rooms.len()), ("ok", 1, 2));
    assert!(late.at.is_some());
    assert_eq!(list_rooms_sent(&script), 1);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ⑧ 读房间清单不动状态：喂 `Rooms` 事件前后 `/v1/status` 的 `seq` 不变，挂着的状态长轮询不被叫醒。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_08_reading_rooms_does_not_touch_the_status_seq() {
    let (root, h, script) = start_rooms("rooms-08", Duration::from_secs(5)).await;
    let addr = h.local_addr();
    let before: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    let since = before.seq;
    let poll = tokio::spawn(async move { get(addr, &format!("/v1/status?since={since}")).await });

    let list = read_rooms(addr, &script, "/v1/rooms", rooms_ok("", 3)).await;
    let again = read_rooms(addr, &script, "/v1/rooms?fresh=1", rooms_unavailable(proto::rooms_state::BLOCKED, "房间模型未通过")).await;
    assert_eq!((list.seq, again.seq), (1, 2), "清单有自己的序号");

    // 事件泵攒 30 毫秒才发布：等够了再看
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!poll.is_finished(), "读房间清单不叫醒状态长轮询");
    let after: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert_eq!(after.seq, before.seq, "状态序号不变");
    let r = poll.await.unwrap();
    assert_eq!(r.status, 304, "长轮询一直挂到上限：{}", r.body);

    // 反过来：状态变了不动清单的序号
    script.push(BackendEvent::Snapshot(Box::new(stack_state(true))));
    wait_status(addr, "序号加一", |s| s.seq > since).await;
    let third = read_rooms(addr, &script, "/v1/rooms", rooms_ok("", 1)).await;
    assert_eq!(third.seq, 3);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ⑨ 访问控制和 `/v1/dbnums` 同一条路：不带令牌 401；只认 GET，`POST` 回 405 且 `Allow: GET`。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_09_needs_the_token_and_only_accepts_get() {
    let (root, h, script) = start_rooms("rooms-09", Duration::from_secs(5)).await;
    let addr = h.local_addr();

    let r = call(addr, "GET", "/v1/rooms", None, None, None).await;
    assert_eq!((r.status, r.error()), (401, "unauthorized".to_string()));
    let r = call(addr, "GET", "/v1/rooms?fresh=1", None, None, None).await;
    assert_eq!(r.status, 401);

    let r = post(addr, "/v1/rooms", "").await;
    assert_eq!((r.status, r.error()), (405, proto::error_code::METHOD_NOT_ALLOWED.to_string()), "{}", r.body);
    assert_eq!(r.header("Allow"), Some("GET"));
    assert_eq!(get(addr, "/v1/rooms/24381_100").await.status, 404, "没有单间房的端点");
    assert_eq!(list_rooms_sent(&script), 0, "没过鉴权、方法不对的请求都不触发读取");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ⑩ `/v1/info` 的 `caps` 含 `rooms`（紧跟 `dbnums`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_10_info_caps_include_rooms() {
    let (root, h, script) = start_rooms("rooms-10", Duration::from_secs(5)).await;
    let info: proto::AgentInfo = get(h.local_addr(), "/v1/info").await.json();
    let at = info.caps.iter().position(|c| c == "dbnums").expect("caps 里有 dbnums");
    assert_eq!(info.caps.get(at + 1).map(String::as_str), Some("rooms"), "{:?}", info.caps);
    assert_eq!(list_rooms_sent(&script), 0, "问能力不触发读取");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// ⑪ 后端停止、初始化中、未通过、读成了但 0 间房：四种结果原样到达，各是各的说法（SC-005）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rooms_11_every_kind_of_result_arrives_unchanged() {
    use proto::rooms_state as st;
    let (root, h, script) = start_rooms("rooms-11", Duration::from_secs(5)).await;
    let addr = h.local_addr();
    let cases = [
        rooms_unavailable(st::BACKEND_DOWN, "后端没有运行"),
        rooms_unavailable(st::INITIALIZING, "房间模型正在初始化"),
        rooms_unavailable(st::BLOCKED, "房间模型未通过：缺房间树"),
        rooms_ok("g1", 0),
    ];
    let mut seen = Vec::new();
    for (i, read) in cases.iter().enumerate() {
        let got = read_rooms(addr, &script, "/v1/rooms?fresh=1", read.clone()).await;
        assert_eq!(&got.read, read, "第 {} 种结果要原样到达", i + 1);
        assert_eq!(got.seq, i as u64 + 1);
        assert!(got.at.is_some());
        seen.push((got.read.state.clone(), got.read.reason.clone(), got.read.rooms.len()));
    }
    assert_eq!(seen.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), vec!["backend_down", "initializing", "blocked", "ok"]);
    assert!(seen.iter().all(|s| s.2 == 0), "四种都没有行，靠 state 和原因区分，不是靠空表");

    // 读成了但 0 间房：是一份正常结果，空数组照实给；读不出时欠着的库号是 null（不知道），不是空数组
    let raw = get(addr, "/v1/rooms").await;
    assert!(raw.body.contains("\"state\":\"ok\"") && raw.body.contains("\"rooms\":[]") && raw.body.contains("\"owed_dbnums\":[]"), "{}", raw.body);
    assert_eq!(list_rooms_sent(&script), 4, "读成了的 0 间房可以直接给");
    let down = read_rooms(addr, &script, "/v1/rooms?fresh=1", cases[0].clone()).await;
    assert_eq!(down.read.owed_dbnums, None);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 账号密码登录（默认 admin / admin）、会话令牌、退出注销与修改密码。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_login_logout_and_password_change_work() {
    let root = temp_root("auth-login");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();

    // 1. 错密码登录 -> 401
    let bad = call(addr, "POST", "/v1/auth/login", None, Some(r#"{"username":"admin","password":"wrong"}"#), None).await;
    assert_eq!(bad.status, 401);

    // 2. 默认 admin / admin 登录 -> 200 并拿到会话令牌
    let ok = call(addr, "POST", "/v1/auth/login", None, Some(r#"{"username":"admin","password":"admin"}"#), None).await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    let login_res: proto::LoginResponse = ok.json();
    assert_eq!(login_res.username, "admin");
    assert!(login_res.token.starts_with("sess1."));

    // 3. 用拿到的会话令牌访问 /v1/auth/me 和 /v1/info
    let me = call(addr, "GET", "/v1/auth/me", Some(&login_res.token), None, None).await;
    assert_eq!(me.status, 200, "{}", me.body);
    assert_eq!(me.json::<proto::AuthMeResponse>().username, "admin");
    let info = call(addr, "GET", "/v1/info", Some(&login_res.token), None, None).await;
    assert_eq!(info.status, 200, "{}", info.body);

    // 4. 修改密码 -> 旧密码失效，新密码可登录
    let chg = call(addr, "PUT", "/v1/auth/password", Some(&login_res.token), Some(r#"{"current_password":"admin","new_password":"newpass123"}"#), None).await;
    assert_eq!(chg.status, 200, "{}", chg.body);
    let old_try = call(addr, "POST", "/v1/auth/login", None, Some(r#"{"username":"admin","password":"admin"}"#), None).await;
    assert_eq!(old_try.status, 401);
    let new_try = call(addr, "POST", "/v1/auth/login", None, Some(r#"{"username":"admin","password":"newpass123"}"#), None).await;
    assert_eq!(new_try.status, 200, "{}", new_try.body);

    // 5. 退出登录后该会话令牌立即失效
    let out = call(addr, "POST", "/v1/auth/logout", Some(&login_res.token), Some("{}"), None).await;
    assert_eq!(out.status, 200);
    let after_logout = call(addr, "GET", "/v1/info", Some(&login_res.token), None, None).await;
    assert_eq!(after_logout.status, 401);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 真实模式不收按库预览 / 单次增量：立刻 501，不占任务槽，随后的 doctor 不会 409。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_backend_rejects_preview_and_incremental_without_occupying_the_slot() {
    let root = temp_root("no-preview");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();
    for kind in ["preview_update", "incremental_update"] {
        let t0 = Instant::now();
        let body = format!(r#"{{"kind":"{kind}","args":{{"dbnums":[7997]}}}}"#);
        let r = post(addr, "/v1/jobs", &body).await;
        assert!(t0.elapsed() < Duration::from_secs(3), "{kind} 不应干等：{:?}", t0.elapsed());
        assert_eq!(r.status, 501, "{kind}: {}", r.body);
        let e: proto::ErrorBody = r.json();
        assert_eq!(e.error, "not_supported");
        assert!(e.message.contains("真实模式下不支持"), "{}", e.message);
    }
    assert!(script.sent().is_empty(), "拒单不能交给后端：{:?}", script.sent());
    let r = post(addr, "/v1/jobs", r#"{"kind":"doctor"}"#).await;
    assert_eq!(r.status, 202, "预览任务不应占住唯一槽位：{}", r.body);
    assert_eq!(script.sent(), vec![BackendCommand::Doctor]);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 只看驱动：提交任务和开关增量同步都立刻 501，不挂 20 秒或 120 秒，也不建任务。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_only_backend_rejects_jobs_and_queue_switch_immediately() {
    let root = temp_root("readonly");
    let script = Script::default();
    let h = start_agent(test_config(&root), Box::new(ReadOnlyBackend(script.clone()))).await.unwrap();
    script.push(BackendEvent::Snapshot(Box::new(stack_state(true))));
    wait_ready(h.local_addr()).await;
    let addr = h.local_addr();

    let t0 = Instant::now();
    let r = post(addr, "/v1/jobs", r#"{"kind":"up","confirm":true}"#).await;
    assert!(t0.elapsed() < Duration::from_secs(3), "只看拒单不应干等 120 秒：{:?}", t0.elapsed());
    assert_eq!(r.status, 501, "{}", r.body);
    let e: proto::ErrorBody = r.json();
    assert_eq!(e.error, "not_supported");
    assert!(e.message.contains("只看"), "{}", e.message);

    let t0 = Instant::now();
    let r = post(addr, "/v1/queue/pause", "").await;
    assert!(t0.elapsed() < Duration::from_secs(3), "只看开关队列不应干等 20 秒：{:?}", t0.elapsed());
    assert_eq!(r.status, 501, "{}", r.body);
    let e: proto::ErrorBody = r.json();
    assert_eq!(e.error, "not_supported");
    assert!(e.message.contains("不支持开关增量同步"), "{}", e.message);
    assert!(script.sent().is_empty(), "只看模式不应把命令交给驱动：{:?}", script.sent());

    tokio::time::sleep(Duration::from_millis(80)).await;
    let s: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert!(s.job.is_none(), "只看拒单不应建任务");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

// ───────────────────────── 数据管理（ADR-109） ─────────────────────────

fn db_count(body: &str) -> u64 {
    serde_json::from_str::<proto::DbCount>(body).unwrap().count.unwrap()
}

#[path = "http_api/db_migration.rs"]
mod db_migration;
#[path = "http_api/db_legacy_export.rs"]
mod db_legacy_export;

/// 模拟站点的样例库：表清单、过滤排序分页、单条、只读查询（写语句不生效）、语法错误的位置、写要 confirm、写真改、都进审计。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_endpoints_browse_query_and_write_on_a_mock_site() {
    let root = temp_root("db-mock");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();

    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    assert_eq!(info.lan_ips, ["192.0.2.10"], "模拟站点 /v1/info 报固定文档地址 (#404)");
    assert!(info.caps.iter().any(|c| c == proto::CAP_DB) && info.caps.iter().any(|c| c == proto::CAP_DB_WRITE), "{:?}", info.caps);
    let db: proto::DbInfo = get(addr, "/v1/db/info").await.json();
    assert_eq!((db.state.as_str(), db.tables, db.viewer_ready, db.write_allowed), (proto::db_state::OK, 5, true, true));

    let tables: proto::DbTables = get(addr, "/v1/db/tables").await.json();
    let names: Vec<&str> = tables.tables.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["pe", "pe_owner", "pe_stats", "TEAM", "USER"]);
    let table: proto::DbTableInfo = get(addr, "/v1/db/table?name=pe").await.json();
    assert_eq!((table.fields.len(), table.indexes.len()), (2, 1));

    let page: proto::DbRecordsPage = get(addr, "/v1/db/records?table=pe&limit=10&order=dbnum&dir=desc&filter=noun%20%3D%20%22SITE%22").await.json();
    assert_eq!((page.rows.len(), page.has_more, page.sorted), (8, false, true));
    assert!(page.rows.iter().all(|r| r["noun"] == "SITE"));
    assert_eq!(page.rows[0]["dbnum"], 8000, "按 dbnum 降序");
    let first: proto::DbRecordsPage = get(addr, "/v1/db/records?table=pe&limit=2").await.json();
    assert!(first.has_more);
    assert_eq!(first.rows[0]["id"]["q"], "pe:13292_0");
    assert_eq!(db_count(&get(addr, "/v1/db/count?table=pe").await.body), 37);

    let rec: proto::DbRecord = get(addr, "/v1/db/record?id=pe:13292_1").await.json();
    assert_eq!(rec.record.unwrap()["owner"]["q"], "pe:13292_0");
    let missing: proto::DbRecord = get(addr, "/v1/db/record?id=pe:nothing").await.json();
    assert_eq!((missing.state.as_str(), missing.record), (proto::db_state::OK, None));
    let bad: proto::DbRecord = get(addr, "/v1/db/record?id=nope").await.json();
    assert_eq!(bad.state, proto::db_state::ERROR);

    let parse: proto::DbQueryResult = post(addr, "/v1/db/query", r#"{"sql":"RETURN 1;\nSELEC nope;"}"#).await.json();
    assert_eq!((parse.state.as_str(), parse.error_line, parse.error_column), (proto::db_state::PARSE_ERROR, Some(2), Some(1)));
    let read: proto::DbQueryResult = post(addr, "/v1/db/query", r#"{"sql":"DELETE pe:13292_0; DEFINE TABLE sneaky; INFO FOR DB"}"#).await.json();
    assert_eq!((read.state.as_str(), read.mode.as_str(), read.statements.len()), (proto::db_state::OK, proto::db_mode::READ, 3));
    assert_eq!((read.statements[0].status.as_str(), read.statements[0].rows), ("OK", Some(0)));
    assert_eq!(read.statements[1].status, "ERR", "只读账号下定义类报权限错");
    assert_eq!(db_count(&get(addr, "/v1/db/count?table=pe").await.body), 37, "只读下写语句不生效");

    let r = post(addr, "/v1/db/write", r#"{"sql":"DELETE pe:13292_0;"}"#).await;
    assert_eq!((r.status, r.error()), (409, "confirm_required".to_string()));
    let w: proto::DbQueryResult = post(addr, "/v1/db/write", r#"{"sql":"DELETE pe:13292_0;","confirm":true}"#).await.json();
    assert_eq!((w.state.as_str(), w.mode.as_str()), (proto::db_state::OK, proto::db_mode::WRITE));
    assert_eq!(db_count(&get(addr, "/v1/db/count?table=pe").await.body), 36, "写模式真改了");

    let audit = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = audit.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let actions: Vec<(&str, &str)> = rows.iter().filter(|r| r["action"].as_str().is_some_and(|a| a.starts_with("db."))).map(|r| (r["action"].as_str().unwrap(), r["result"].as_str().unwrap())).collect();
    assert_eq!(actions, [("db.query", "parse_error"), ("db.query", "ok"), ("db.write", "confirm_required"), ("db.write", "ok")]);
    let last = rows.iter().rev().find(|r| r["action"] == "db.write").unwrap();
    assert_eq!((last["args"]["sql"].as_str(), last["confirm"].as_bool()), (Some("DELETE pe:13292_0;"), Some(true)));

    // E3D 口令属性（PASS / PASEXT / LCKPSW）写模式审计必须整行隐去（#403）
    for sql in [
        "UPDATE USER:1 SET PASS = 'raw-pass-secret-1';",
        "UPDATE USER:1 SET PASEXT = 'raw-pasext-secret-2';",
        "UPDATE USWL:1 SET LCKPSW = 'raw-lckpsw-secret-3';",
    ] {
        let _ = post(addr, "/v1/db/write", &serde_json::json!({ "sql": sql, "confirm": true }).to_string()).await;
    }
    let audit_after = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    for secret in ["raw-pass-secret-1", "raw-pasext-secret-2", "raw-lckpsw-secret-3"] {
        assert!(!audit_after.contains(secret), "审计不应泄露口令原文 {secret}：{audit_after}");
    }
    let rows_after: Vec<serde_json::Value> = audit_after.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let tail_writes: Vec<&str> = rows_after
        .iter()
        .rev()
        .filter(|r| r["action"] == "db.write")
        .take(3)
        .filter_map(|r| r["args"]["sql"].as_str())
        .collect();
    assert_eq!(tail_writes.len(), 3);
    assert!(tail_writes.iter().all(|s| *s == "（这一行可能含账号信息，已隐去）"), "{tail_writes:?}");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 免令牌模式下 `/v1/db/*` 照旧要令牌；`db_write = false` 时不报写的能力、写接口 403；参数与方法不对的回 4xx。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_endpoints_need_a_token_even_when_open_and_write_can_be_turned_off() {
    let root = temp_root("db-noauth");
    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    cfg.db_write = false;
    let h = start_mock_with(cfg, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();

    for path in ["/v1/db/info", "/v1/db/tables", "/v1/db/records?table=pe", "//v1//db//count?table=pe"] {
        assert_eq!(call(addr, "GET", path, None, None, None).await.status, 401, "{path} 不带令牌");
    }
    let info: proto::AgentInfo = call(addr, "GET", "/v1/info", None, None, None).await.json();
    assert!(info.caps.iter().any(|c| c == proto::CAP_DB) && !info.caps.iter().any(|c| c == proto::CAP_DB_WRITE), "{:?}", info.caps);
    let db: proto::DbInfo = get(addr, "/v1/db/info").await.json();
    assert!(!db.write_allowed);

    let r = post(addr, "/v1/db/write", r#"{"sql":"DELETE pe:13292_0;","confirm":true}"#).await;
    assert_eq!((r.status, r.error()), (403, "db_write_disabled".to_string()));
    assert_eq!(db_count(&get(addr, "/v1/db/count?table=pe").await.body), 37);

    assert_eq!(get(addr, "/v1/db/records").await.status, 400, "没给表名");
    assert_eq!(get(addr, "/v1/db/records?table=pe&dir=sideways").await.status, 400);
    assert_eq!(post(addr, "/v1/db/query", r#"{"sql":"   "}"#).await.status, 400, "空语句");
    let r = call(addr, "PUT", "/v1/db/query", Some(TOKEN), Some("{}"), None).await;
    assert_eq!((r.status, r.header("Allow")), (405, Some("POST")));
    assert_eq!(get(addr, "/v1/db/nothing").await.status, 404);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 真站点：没配置好、库没在跑都以 HTTP 200 + state 说清，不当成代理的错误。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn db_endpoints_on_a_real_site_say_not_configured_and_db_down() {
    let root = temp_root("db-real");
    let (h, _script) = start_scripted(&root).await;
    let addr = h.local_addr();
    let db: proto::DbInfo = get(addr, "/v1/db/info").await.json();
    assert_eq!(db.state, proto::db_state::NOT_CONFIGURED, "{}", db.reason);

    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    std::fs::write(root.join("stack.toml"), format!("[database]\nport = {free}\n")).unwrap();
    std::fs::create_dir_all(root.join("work").join("backend")).unwrap();
    std::fs::write(root.join("work").join("backend").join("DbOption.toml"), "surreal_ns = 1516\nproject_name = \"AMS\"\nv_user = \"root\"\nv_password = \"pw-in-test\"\n").unwrap();
    let r = get(addr, "/v1/db/info").await;
    let db: proto::DbInfo = r.json();
    assert_eq!((db.state.as_str(), db.ns.as_str(), db.db.as_str()), (proto::db_state::DB_DOWN, "1516", "AMS"), "{}", db.reason);
    assert!(!r.body.contains("pw-in-test"), "口令不进答复");
    let q: proto::DbQueryResult = post(addr, "/v1/db/query", r#"{"sql":"INFO FOR DB;"}"#).await.json();
    assert_eq!(q.state, proto::db_state::DB_DOWN);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rule_check_overview_serves_mock_get_and_rejects_bad_methods_or_paths() {
    let root = temp_root("rule-check-http");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();

    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    assert!(info.caps.iter().any(|c| c == proto::CAP_RULE_CHECK), "{:?}", info.caps);

    let r = get(addr, proto::paths::RULE_CHECK_OVERVIEW).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let reply: proto::RuleCheckOverviewReply = r.json();
    assert_eq!((reply.ready_engines, reply.total_engines, reply.total_rules), (4, 4, 8));
    assert!(!reply.rules.is_empty());
    assert_eq!(reply.config.state, proto::RuleCheckConfigState::Loaded);

    let r_site = get(addr, "/v1/sites/AvevaMarineSample/rule-check/overview").await;
    assert_eq!(r_site.status, 200, "{}", r_site.body);

    let r405 = post(addr, proto::paths::RULE_CHECK_OVERVIEW, "{}").await;
    assert_eq!((r405.status, r405.header("Allow")), (405, Some("GET")));

    let r404 = get(addr, "/v1/rule-check/unknown").await;
    assert_eq!(r404.status, 404);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rule_check_overview_real_site_respects_first_run_offline_and_live_backend() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::net::TcpListener;

    let root = temp_root("rule-check-real");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();

    // 1) 未配置（first_run=true，即使带默认 8022 端口行）：Disabled，不盲探端口
    let mut snap = stack_state(false);
    snap.first_run = true;
    script.push(BackendEvent::Snapshot(Box::new(snap)));
    tokio::time::sleep(Duration::from_millis(80)).await;
    let r1: proto::RuleCheckOverviewReply = get(addr, proto::paths::RULE_CHECK_OVERVIEW).await.json();
    assert!(!r1.backend_enabled);
    assert!(!r1.backend_reachable);
    assert!(r1.engines.iter().all(|e| e.state == proto::RuleCheckEngineState::Disabled));
    assert_eq!(r1.config.backend_supports_config, None);

    // 2) 已配置但后端 Stopped（端口被外来监听器占着时也绝不探测）
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let be_port = listener.local_addr().unwrap().port();
    let touched = Arc::new(AtomicBool::new(false));
    let mode_closure = Arc::new(AtomicBool::new(false));
    let touched_srv = touched.clone();
    let mode_srv = mode_closure.clone();
    let srv_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            touched_srv.store(true, Ordering::SeqCst);
            let closure = mode_srv.load(Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                let body = match (closure, path) {
                    (false, "/api/v1/rule-check/rules") => r#"[{"id":"layout-001","issue":178,"discipline":"布置","title":"净距","requirement":">=100","threshold_mm":100.0,"unit":"mm"}]"#,
                    (true, "/api/v1/rule-check/rules") => r#"[{"id":"layout-001","issue":178,"discipline":"布置","title":"净距","requirement":">=100","threshold_mm":100.0,"unit":"mm","precise_refinable":true}]"#,
                    _ => "[]",
                };
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });

    std::fs::write(root.join("stack.toml"), format!("[backend]\nport = {be_port}\n")).unwrap();
    std::fs::create_dir_all(root.join("work").join("backend")).unwrap();
    std::fs::write(root.join("work").join("backend").join("rule_check.toml"), "[rooms]\ndoor_search_margin_mm = 550\n").unwrap();
    let mut down_snap = stack_state(false);
    down_snap.services[1].port = be_port;
    script.push(BackendEvent::Snapshot(Box::new(down_snap)));
    tokio::time::sleep(Duration::from_millis(80)).await;
    let r2: proto::RuleCheckOverviewReply = get(addr, proto::paths::RULE_CHECK_OVERVIEW).await.json();
    assert!(r2.backend_enabled);
    assert!(!r2.backend_reachable);
    assert!(!touched.load(Ordering::SeqCst), "后端未 Ok 时不得打开测试监听端口");
    assert!(r2.engines.iter().all(|e| e.state == proto::RuleCheckEngineState::Offline));
    assert_eq!(r2.config.state, proto::RuleCheckConfigState::Loaded);
    assert_eq!(r2.config.backend_supports_config, None);
    assert_eq!(r2.config.rooms_summary.as_ref().and_then(|r| r.door_search_margin_mm), Some(550.0));

    // 3) 后端 Ok：先模拟旧版目录（无 precise_refinable/relation）→ false，再切到 closure 版 → true
    let mut ok_snap = stack_state(true);
    ok_snap.services[1].port = be_port;
    script.push(BackendEvent::Snapshot(Box::new(ok_snap)));
    tokio::time::sleep(Duration::from_millis(80)).await;
    let r3: proto::RuleCheckOverviewReply = get(addr, proto::paths::RULE_CHECK_OVERVIEW).await.json();
    assert!(r3.backend_reachable);
    assert_eq!(r3.ready_engines, 4);
    assert_eq!(r3.config.backend_supports_config, Some(false));

    mode_closure.store(true, Ordering::SeqCst);
    let r4: proto::RuleCheckOverviewReply = get(addr, proto::paths::RULE_CHECK_OVERVIEW).await.json();
    assert_eq!(r4.config.backend_supports_config, Some(true));

    srv_handle.abort();
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_apply_dry_run_selective_restart_hot_rooms_and_no_change() {
    let no_snap_root = temp_root("cfgapply-nosnap");
    let no_snap_h = start_agent(test_config(&no_snap_root), Box::new(ScriptedBackend(Script::default()))).await.unwrap();
    let no_snap_addr = no_snap_h.local_addr();
    let no_snap_dry = post(no_snap_addr, proto::paths::CONFIG_APPLY, r#"{"rs_server":19098,"dry_run":true}"#).await;
    assert_eq!((no_snap_dry.status, no_snap_dry.error()), (409, "services_running".to_string()), "{}", no_snap_dry.body);
    let no_snap_apply = post(no_snap_addr, proto::paths::CONFIG_APPLY, r#"{"rs_server":19098,"confirm":true}"#).await;
    assert_eq!((no_snap_apply.status, no_snap_apply.error()), (409, "services_running".to_string()), "{}", no_snap_apply.body);
    no_snap_h.shutdown().await;
    let _ = std::fs::remove_dir_all(&no_snap_root);

    let root = temp_root("cfgapply-scripted");
    let (h, script) = start_scripted(&root).await;
    let addr = h.local_addr();

    let info: proto::AgentInfo = get(addr, proto::paths::INFO).await.json();
    assert!(info.caps.iter().any(|c| c == proto::CAP_CONFIG_APPLY), "{:?}", info.caps);

    let method_not_allowed = get(addr, proto::paths::CONFIG_APPLY).await;
    assert_eq!(method_not_allowed.status, 405, "{}", method_not_allowed.body);

    std::fs::create_dir_all(root.join("work/backend")).unwrap();
    std::fs::create_dir_all(root.join("work/rs-server")).unwrap();
    std::fs::write(
        root.join("stack.toml"),
        "[project]\ne3d_root = \"D:/AVEVA\"\nname = \"PLANT-A\"\ncode = 9001\ne3d_version = \"e3d31\"\nmdb = \"ALL\"\n[database]\nport = 8009\n[backend]\nport = 8022\n[rs_server]\nport = 9098\n[frontend]\nport = 3100\n",
    )
    .unwrap();
    std::fs::write(root.join("work/backend/DbOption.toml"), "v_port = 8009\nroom_enabled = true\nroom_key_word = [\"-RM\"]\n").unwrap();
    std::fs::write(root.join("work/rs-server/DbOption.toml"), "server_release_ip = \"0.0.0.0:9098\"\n").unwrap();

    let stopped = stack_state(false);
    script.push(BackendEvent::Snapshot(Box::new(stopped)));
    tokio::time::sleep(Duration::from_millis(80)).await;
    let proj_no_confirm = post(addr, proto::paths::CONFIG_APPLY, r#"{"project":{"mdb":"PIPING"},"confirm":false}"#).await;
    assert_eq!((proj_no_confirm.status, proj_no_confirm.error()), (409, "confirm_required".to_string()), "{}", proj_no_confirm.body);

    let mut all_up = stack_state(true);
    for (i, port) in [8009u16, 8022, 9098, 3100].into_iter().enumerate() {
        all_up.services[i].state = SvcState::Ok;
        all_up.services[i].pid = 4000 + port as u32;
        all_up.services[i].ours = true;
    }
    script.push(BackendEvent::Snapshot(Box::new(all_up)));
    tokio::time::sleep(Duration::from_millis(80)).await;

    let rs_patch = r#"{"rs_server":19098,"rs_plat_url":"http://10.0.0.10:8080","dry_run":true}"#;
    let dry_r = post(addr, proto::paths::CONFIG_APPLY, rs_patch).await;
    assert_eq!(dry_r.status, 200, "{}", dry_r.body);
    let dry: proto::ConfigApplyResponse = dry_r.json();
    assert!(dry.dry_run);
    assert_eq!(dry.mode, proto::ConfigApplyMode::SelectiveRestart);
    assert_eq!(dry.plan.restart_services, vec![SvcName::RsServer]);
    assert_eq!(dry.plan.unaffected_running, vec![SvcName::Database, SvcName::Backend, SvcName::Frontend]);
    assert!(dry.job_id.is_none());
    let jobs_before: proto::JobList = get(addr, "/v1/jobs?limit=20").await.json();
    assert!(jobs_before.jobs.is_empty());

    let no_chg = post(addr, proto::paths::CONFIG_APPLY, r#"{"rs_server":9098,"dry_run":false}"#).await;
    assert_eq!(no_chg.status, 200, "{}", no_chg.body);
    assert_eq!(no_chg.json::<proto::ConfigApplyResponse>().mode, proto::ConfigApplyMode::NoChange);

    let no_conf = post(addr, proto::paths::CONFIG_APPLY, r#"{"rs_server":19098,"confirm":false}"#).await;
    assert_eq!((no_conf.status, no_conf.error()), (409, "confirm_required".to_string()), "{}", no_conf.body);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let be_port = listener.local_addr().unwrap().port();
    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = r#"{"ok":true}"#;
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    std::fs::write(
        root.join("stack.toml"),
        format!("[project]\ne3d_root = \"D:/AVEVA\"\nname = \"PLANT-A\"\ncode = 9001\ne3d_version = \"e3d31\"\nmdb = \"ALL\"\n[database]\nport = 8009\n[backend]\nport = {be_port}\n[rs_server]\nport = 9098\n[frontend]\nport = 3100\n"),
    )
    .unwrap();
    let mut snap = stack_state(true);
    snap.services[1].port = be_port;
    script.push(BackendEvent::Snapshot(Box::new(snap)));
    tokio::time::sleep(Duration::from_millis(80)).await;

    let rooms_r = post(addr, proto::paths::CONFIG_APPLY, r#"{"rooms":{"key_words":["-R-"]},"confirm":true}"#).await;
    assert_eq!(rooms_r.status, 200, "{}", rooms_r.body);
    let rooms_resp: proto::ConfigApplyResponse = rooms_r.json();
    assert_eq!(rooms_resp.mode, proto::ConfigApplyMode::Hot);
    assert!(rooms_resp.rooms_applied_live);
    assert!(rooms_resp.job_id.is_none());
    assert!(std::fs::read_to_string(root.join("work/backend/DbOption.toml")).unwrap().contains("-R-"));
    srv.abort();
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);

    let mock_root = temp_root("cfgapply-mock");
    let mh = start_mock(&mock_root, FixtureName::RunningHealthy).await;
    let maddr = mh.local_addr();
    let apply_r = post(maddr, proto::paths::CONFIG_APPLY, r#"{"rs_server":19098,"confirm":true}"#).await;
    assert_eq!(apply_r.status, 202, "{}", apply_r.body);
    let applied: proto::ConfigApplyResponse = apply_r.json();
    assert_eq!(applied.mode, proto::ConfigApplyMode::SelectiveRestart);
    assert_eq!(applied.plan.restart_services, vec![SvcName::RsServer]);
    assert_eq!(applied.plan.unaffected_running, vec![SvcName::Database, SvcName::Backend, SvcName::Frontend]);
    let jid = applied.job_id.expect("应返回重启任务 ID");
    let done = wait_job(maddr, jid, 8).await;
    assert_eq!(done.job.exit_code, Some(0));
    assert!(done.job.label.contains("rs-server") && !done.job.label.contains("数据库") && !done.job.label.contains("后端"));
    mh.shutdown().await;
    let _ = std::fs::remove_dir_all(&mock_root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn increment_verification_roundtrip_tracks_the_selected_scope_and_retains_history() {
    let dir = temp_root("rvm-scope");
    let handle = start_mock(&dir, FixtureName::RunningHealthy).await;
    let addr = handle.local_addr();
    let path = "/v1/increment-verifications/settings";
    let original: serde_json::Value = get(addr, path).await.json();
    assert_eq!(original["supported"], true);
    assert_eq!(original["can_write"], true);
    let mut policy = original["rvm_increment_verify"].clone();
    assert_eq!(policy["enabled"], false);
    assert_eq!(policy["scope_mode"], "monitored");
    policy["enabled"] = true.into();
    let put = |data: serde_json::Value| async move {
        call(addr, "PUT", path, Some(TOKEN), Some(&data.to_string()), None).await
    };
    let mut invalid = policy.clone();
    invalid["scope_mode"] = "selected".into();
    assert_eq!(put(invalid).await.status, 400);
    let result = put(policy.clone()).await;
    assert_eq!(result.status, 200);
    assert_eq!(put(policy.clone()).await.status, 409);
    policy = result.json::<serde_json::Value>()["rvm_increment_verify"].clone();
    policy["scope_mode"] = "selected".into();
    policy["dbnums"] = serde_json::json!([8000]);
    let selected = put(policy).await;
    assert_eq!(selected.status, 200);
    let mut saved = selected.json::<serde_json::Value>()["rvm_increment_verify"].clone();
    saved["enabled"] = false.into();
    assert_eq!(put(saved).await.status, 200);
    let settings:serde_json::Value = get(addr,path).await.json();
    assert_eq!(settings["rvm_increment_verify"]["scope_mode"], "selected");
    assert_eq!(settings["rvm_increment_verify"]["revision"], 3);
    let rows:serde_json::Value = get(addr,"/v1/increment-verifications?task_id=mock-8000-725-727").await.json();
    assert_eq!(rows["total"],1);
    assert_eq!(rows["items"][0]["summary"]["geometry_verdict"],"different");
    assert_eq!(rows["items"][0]["summary"]["expected_roots"],1);
    handle.shutdown().await;
    let _ = std::fs::remove_dir_all(dir);
}
