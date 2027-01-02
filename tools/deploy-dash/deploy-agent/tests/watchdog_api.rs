//! 服务守护的接口测试（规范 045 T209、T211）：起一个真的代理（模拟后端），从外面注入故障、交任务，看守护交的任务、通知、审计和存盘，
//! 还有开关和恢复的接口。
//! 照 `http_api.rs` 的搭法；守护调快：连续 2 份快照不在就动手，退避 0、0.2、0.2 秒，2 分钟里最多 3 次。
//! 模拟后端平时每 2 秒一份快照（起停时每秒一份），等待都按这个留余量。令牌一律是明显的假值。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deploy_agent::mock::{MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName, JobKindName, JobState, NoticeKind, ReasonCode, SvcName, SvcState, WatchdogResult, WatchdogState};
use deploy_agent::token::{self, Token};
use deploy_agent::watchdog::{BY, WatchdogConfig};
use deploy_agent::{AgentConfig, AgentHandle, start_agent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "fake-token-for-watchdog-tests-0123";

// ───────────────────────── 最小客户端 ─────────────────────────

struct Resp {
    status: u16,
    body: String,
}

impl Resp {
    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("应答认不出（{e}）：{} {}", self.status, self.body))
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
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    Resp { status, body: String::from_utf8_lossy(&raw[split + 4..]).into_owned() }
}

async fn get(addr: SocketAddr, path: &str) -> Resp {
    call(addr, "GET", path, None).await
}

async fn post(addr: SocketAddr, path: &str, body: &str) -> Resp {
    call(addr, "POST", path, Some(body)).await
}

async fn put(addr: SocketAddr, path: &str, body: &str) -> Resp {
    call(addr, "PUT", path, Some(body)).await
}

// ───────────────────────── 起代理 ─────────────────────────

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-wd-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn quick() -> WatchdogConfig {
    WatchdogConfig {
        confirm_samples: 2,
        window: Duration::from_secs(120),
        max_restarts: 3,
        backoff: vec![Duration::ZERO, Duration::from_millis(200), Duration::from_millis(200)],
        ..WatchdogConfig::default()
    }
}

struct Agent {
    h: AgentHandle,
    addr: SocketAddr,
    audit: PathBuf,
    saved: PathBuf,
}

async fn start(root: &Path, fixture: FixtureName, watchdog: WatchdogConfig) -> Agent {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.long_poll_max = Duration::from_secs(2);
    cfg.watchdog = watchdog;
    token::write(&cfg.token_path(), &Token::from_text(TOKEN), false).unwrap();
    let audit = cfg.audit_path();
    let backend = MockBackend::new(MockOptions { start: fixture, ..Default::default() });
    let h = start_agent(cfg, Box::new(backend)).await.unwrap();
    let addr = h.local_addr();
    let deadline = Instant::now() + Duration::from_secs(5);
    while get(addr, "/v1/status").await.status != 200 {
        assert!(Instant::now() < deadline, "代理 5 秒内没有第一份快照");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Agent { h, addr, audit, saved: root.join("run").join("gui").join("watchdog.json") }
}

// ───────────────────────── 看代理 ─────────────────────────

async fn status(addr: SocketAddr) -> proto::StatusSnapshot {
    get(addr, "/v1/status").await.json()
}

async fn watchdog_view(addr: SocketAddr) -> proto::WatchdogResponse {
    let r = get(addr, proto::paths::WATCHDOG).await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.json()
}

fn state_of(s: &proto::StatusSnapshot, svc: SvcName) -> SvcState {
    s.service(svc).map(|x| x.state).unwrap()
}

async fn inject(addr: SocketAddr, fault: &str) {
    let r = post(addr, "/v1/debug/fault", &format!(r#"{{"fault":"{fault}"}}"#)).await;
    assert_eq!(r.status, 200, "{}", r.body);
}

/// 交一个任务，要收下，回任务号。
async fn submit(addr: SocketAddr, body: &str) -> u64 {
    let r = post(addr, "/v1/jobs", body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    r.json::<proto::JobAccepted>().job_id
}

async fn jobs(addr: SocketAddr) -> Vec<proto::JobInfo> {
    get(addr, "/v1/jobs?limit=50").await.json::<proto::JobList>().jobs
}

/// 守护交的、编号大于 `after` 的任务，按编号。
async fn watchdog_jobs(addr: SocketAddr, after: u64) -> Vec<proto::JobInfo> {
    let mut list: Vec<proto::JobInfo> = jobs(addr).await.into_iter().filter(|j| j.by == BY && j.id > after).collect();
    list.sort_by_key(|j| j.id);
    list
}

/// 等到有守护交的、编号大于 `after` 的任务，回最早那个。
async fn wait_watchdog_job(addr: SocketAddr, after: u64, secs: u64) -> proto::JobInfo {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(j) = watchdog_jobs(addr, after).await.into_iter().next() {
            return j;
        }
        assert!(Instant::now() < deadline, "{secs} 秒内没有守护交的任务：{:?}", jobs(addr).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// 反复取一个任务，直到它不再是 queued / running。
async fn wait_job(addr: SocketAddr, id: u64, secs: u64) -> proto::JobInfo {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let d: proto::JobDetail = get(addr, &format!("/v1/jobs/{id}")).await.json();
        if !d.job.state.is_active() {
            return d.job;
        }
        assert!(Instant::now() < deadline, "任务 {id} {secs} 秒内没结束：{:?}", d.job);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn wait_status(addr: SocketAddr, secs: u64, what: &str, ok: impl Fn(&proto::StatusSnapshot) -> bool) -> proto::StatusSnapshot {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let s = status(addr).await;
        if ok(&s) {
            return s;
        }
        assert!(Instant::now() < deadline, "{secs} 秒内没等到：{what}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn notices(addr: SocketAddr) -> Vec<proto::Notice> {
    get(addr, "/v1/notices?after=0").await.json::<proto::NoticesResponse>().notices
}

/// 守护发的通知：标题里都有「自动重启」。
async fn watchdog_notices(addr: SocketAddr) -> Vec<proto::Notice> {
    notices(addr).await.into_iter().filter(|n| n.title.contains("自动重启")).collect()
}

async fn wait_notice(addr: SocketAddr, title: &str, secs: u64) -> proto::Notice {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(n) = notices(addr).await.into_iter().find(|n| n.title == title) {
            return n;
        }
        assert!(Instant::now() < deadline, "{secs} 秒内没有通知「{title}」：{:?}", notices(addr).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// 审计里守护记的行：（动作, 结果, 任务号）。
fn watchdog_audit(path: &Path) -> Vec<(String, String, Option<u64>)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["client"] == BY && v["from_ip"] == "local")
        .map(|v| (v["action"].as_str().unwrap_or_default().to_string(), v["result"].as_str().unwrap_or_default().to_string(), v["job_id"].as_u64()))
        .collect()
}

/// 审计里人发来的某个动作的行：（参数, 结果）。
fn request_audit(path: &Path, action: &str) -> Vec<(serde_json::Value, String)> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["action"] == action && v["client"] != BY)
        .map(|v| (v["args"].clone(), v["result"].as_str().unwrap_or_default().to_string()))
        .collect()
}

async fn wait_audit(path: &Path, n: usize, secs: u64) -> Vec<(String, String, Option<u64>)> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let lines = watchdog_audit(path);
        if lines.len() >= n {
            return lines;
        }
        assert!(Instant::now() < deadline, "{secs} 秒内审计里守护的行不到 {n} 条：{lines:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// 等 `watchdog.json` 里有想要的东西。
async fn wait_saved(path: &Path, secs: u64, what: &str, ok: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) {
            if ok(&v) {
                return v;
            }
        }
        assert!(Instant::now() < deadline, "{secs} 秒内 {} 里没有{what}", path.display());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `watchdog.json` 现在的内容。
fn saved_now(path: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn act(a: &(String, String, Option<u64>)) -> (&str, &str, Option<u64>) {
    (a.0.as_str(), a.1.as_str(), a.2)
}

// ───────────────────────── 用例 ─────────────────────────

/// SC-1、SC-11、SC-12：rs-server 退出，守护交一个启动任务把它起回来；通知一条、审计两条，结果存盘、进快照。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exited_rs_server_is_started_again_with_one_notice_and_two_audit_lines() {
    let root = temp_root("restart");
    let a = start(&root, FixtureName::RunningHealthy, quick()).await;
    let first = status(a.addr).await;
    let old_pid = first.service(SvcName::RsServer).unwrap().pid;
    let wd = first.watchdog.as_ref().expect("快照里有守护那一节");
    assert!(wd.enabled && wd.services.iter().all(|s| s.state == WatchdogState::Idle && s.last.is_none()), "{wd:?}");
    inject(a.addr, "rs_server_exit").await;
    let job = wait_watchdog_job(a.addr, 0, 20).await;
    assert_eq!((job.kind, job.args.service, job.from.as_str()), (JobKindName::Start, Some(SvcName::RsServer), "local"));
    assert_eq!(job.note, format!("进程 {old_pid} 不在了"));
    let done = wait_job(a.addr, job.id, 20).await;
    assert_eq!((done.state, done.exit_code), (JobState::Done, Some(0)), "{done:?}");
    wait_status(a.addr, 10, "rs-server 正常", |s| state_of(s, SvcName::RsServer) == SvcState::Ok).await;
    let s = wait_status(a.addr, 10, "快照里守护记下这次起好了", |s| {
        s.watchdog.as_ref().and_then(|w| w.service(SvcName::RsServer)).and_then(|r| r.last.as_ref()).is_some_and(|l| l.result == WatchdogResult::Ok)
    })
    .await;
    let rs = s.watchdog.as_ref().unwrap().service(SvcName::RsServer).unwrap();
    assert_eq!((rs.state, rs.restarts_in_window, rs.last.as_ref().map(|l| (l.job_id, l.pid))), (WatchdogState::Idle, 1, Some((job.id, Some(old_pid)))));

    let audit = wait_audit(&a.audit, 2, 10).await;
    assert_eq!(audit.iter().map(act).collect::<Vec<_>>(), vec![("watchdog.restart", "accepted", Some(job.id)), ("watchdog.restart", "ok", Some(job.id))]);
    let saved = wait_saved(&a.saved, 10, "这次的结果", |v| v["recent"][0]["result"] == "ok").await;
    assert_eq!((saved["recent"][0]["job_id"].as_u64(), saved["recent"][0]["pid"].as_u64()), (Some(job.id), Some(old_pid as u64)));
    let n = watchdog_notices(a.addr).await;
    assert_eq!(n.iter().map(|n| (n.kind, n.title.as_str())).collect::<Vec<_>>(), vec![(NoticeKind::Info, "自动重启rs-server")]);
    assert_eq!(watchdog_jobs(a.addr, 0).await.len(), 1);
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-2：停掉的服务不起。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_service_is_left_alone() {
    let root = temp_root("stopped");
    let a = start(&root, FixtureName::RunningHealthy, quick()).await;
    let stop = submit(a.addr, r#"{"kind":"stop","args":{"service":"rs_server"},"confirm":true}"#).await;
    assert_eq!(wait_job(a.addr, stop, 15).await.exit_code, Some(0));
    assert_eq!(state_of(&status(a.addr).await, SvcName::RsServer), SvcState::Stopped);
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(watchdog_jobs(a.addr, 0).await.is_empty(), "人停的不起");
    assert_eq!(state_of(&status(a.addr).await, SvcName::RsServer), SvcState::Stopped);
    assert!(watchdog_notices(a.addr).await.is_empty());
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-3：有任务在跑时不交，那个任务结束后才交。重启数据库时它停过一下：那不是人停的，不发「没有自动重启」。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_job_holds_the_restart_until_it_ends() {
    let root = temp_root("busy");
    let a = start(&root, FixtureName::RunningHealthy, quick()).await;
    let human = submit(a.addr, r#"{"kind":"restart","args":{"service":"database"},"confirm":true}"#).await;
    inject(a.addr, "rs_server_exit").await;
    let job = wait_watchdog_job(a.addr, 0, 25).await;
    let before = wait_job(a.addr, human, 1).await;
    assert_eq!(before.exit_code, Some(0), "守护的任务交的时候，人交的那个已经结束了");
    assert!(job.id > human && before.finished_at.as_deref().is_some_and(|t| t <= job.queued_at.as_str()), "{before:?} {job:?}");
    assert_eq!(wait_job(a.addr, job.id, 20).await.exit_code, Some(0));
    let n = watchdog_notices(a.addr).await;
    assert_eq!(n.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(), vec!["自动重启rs-server"], "数据库只是在重启，不提醒");
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-3：有 stack 命令占着 `stack.lock` 时不交，放开以后交。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_stack_lock_holds_the_restart_until_it_is_released() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = temp_root("stacklock");
    let a = start(&root, FixtureName::RunningHealthy, quick()).await;
    let lock_path = root.join("run").join("stack.lock");
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let held = std::fs::OpenOptions::new().read(true).write(true).create(true).share_mode(0).open(&lock_path).unwrap();
    inject(a.addr, "rs_server_exit").await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert!(watchdog_jobs(a.addr, 0).await.is_empty(), "stack.lock 占着：不交");
    drop(held);
    let job = wait_watchdog_job(a.addr, 0, 15).await;
    assert_eq!(wait_job(a.addr, job.id, 20).await.exit_code, Some(0));
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-5：数据库和后端都退出：先起数据库，再起后端。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_database_is_started_before_the_backend() {
    let root = temp_root("order");
    let a = start(&root, FixtureName::RunningHealthy, quick()).await;
    inject(a.addr, "database_exit").await;
    inject(a.addr, "backend_exit").await;
    let first = wait_watchdog_job(a.addr, 0, 20).await;
    assert_eq!(first.args.service, Some(SvcName::Database));
    assert_eq!(wait_job(a.addr, first.id, 20).await.exit_code, Some(0));
    let second = wait_watchdog_job(a.addr, first.id, 20).await;
    assert_eq!(second.args.service, Some(SvcName::Backend));
    assert_eq!(wait_job(a.addr, second.id, 20).await.exit_code, Some(0));
    wait_status(a.addr, 10, "四个服务都正常", |s| s.services.iter().all(|x| x.state == SvcState::Ok)).await;
    assert_eq!(watchdog_jobs(a.addr, 0).await.len(), 2);
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-5：数据库是人停的：后端不起，提醒只有一条。
/// 先让后端退出、马上停数据库（后端没有进程，停的时候不动它）；这里确认 4 次，留出交停止任务的工夫。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_database_keeps_the_backend_down_with_one_reminder() {
    let root = temp_root("blocked");
    let a = start(&root, FixtureName::RunningHealthy, WatchdogConfig { confirm_samples: 4, ..quick() }).await;
    inject(a.addr, "backend_exit").await;
    let stop = submit(a.addr, r#"{"kind":"stop","args":{"service":"database"},"confirm":true}"#).await;
    assert_eq!(wait_job(a.addr, stop, 20).await.exit_code, Some(0));
    let s = status(a.addr).await;
    let backend = s.service(SvcName::Backend).unwrap();
    assert_eq!((state_of(&s, SvcName::Database), backend.state, backend.reason_code), (SvcState::Stopped, SvcState::Bad, ReasonCode::NotRunning));
    wait_notice(a.addr, "后端没有自动重启", 15).await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(watchdog_jobs(a.addr, 0).await.is_empty(), "数据库是人停的：不起后端");
    let n = watchdog_notices(a.addr).await;
    assert_eq!(
        n.iter().map(|n| (n.kind, n.title.as_str(), n.message.as_str())).collect::<Vec<_>>(),
        vec![(NoticeKind::Warning, "后端没有自动重启", "数据库停着，不自动重启后端")]
    );
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-4：rs-server 起不来：守护的任务不超过 3 个，之后暂停，警告通知一条。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_that_will_not_start_is_tried_three_times_then_paused() {
    let root = temp_root("pause");
    let a = start(&root, FixtureName::RunningHealthy, quick()).await;
    inject(a.addr, "rs_server_start_fail").await;
    let paused = wait_notice(a.addr, "rs-server暂停自动重启", 60).await;
    assert_eq!(paused.kind, NoticeKind::Warning);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let ours = watchdog_jobs(a.addr, 0).await;
    assert_eq!(ours.len(), 3, "{ours:?}");
    assert!(ours.iter().all(|j| j.state == JobState::Done && j.exit_code == Some(1)), "{ours:?}");
    let n = watchdog_notices(a.addr).await;
    assert_eq!(n.iter().filter(|n| n.title == "自动重启rs-server").count(), 3);
    assert_eq!(n.iter().filter(|n| n.title == "rs-server暂停自动重启").count(), 1);
    let audit = wait_audit(&a.audit, 7, 10).await;
    let count = |action: &str, result: &str| audit.iter().filter(|x| x.0 == action && x.1 == result).count();
    assert_eq!((count("watchdog.restart", "accepted"), count("watchdog.restart", "failed"), count("watchdog.pause", "paused")), (3, 3, 1), "{audit:?}");
    wait_saved(&a.saved, 10, "rs-server 的暂停", |v| v["paused"][0]["service"] == "rs_server").await;
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// R19：守护的提交和人的提交同时到，只有一个任务。确认 1 次：注入时推的那份快照守护就动手，和马上跟着到的人的请求撞在一起。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_watchdog_and_a_human_submitting_together_make_one_job() {
    let root = temp_root("race");
    let a = start(&root, FixtureName::RunningHealthy, WatchdogConfig { confirm_samples: 1, ..quick() }).await;
    inject(a.addr, "rs_server_exit").await;
    let r = post(a.addr, "/v1/jobs", r#"{"kind":"start","args":{"service":"rs_server"}}"#).await;
    assert!(r.status == 202 || r.status == 409, "{} {}", r.status, r.body);
    wait_status(a.addr, 20, "rs-server 正常、没有任务在跑", |s| state_of(s, SvcName::RsServer) == SvcState::Ok && s.job.is_none()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let starts: Vec<proto::JobInfo> = jobs(a.addr).await.into_iter().filter(|j| j.kind == JobKindName::Start && j.args.service == Some(SvcName::RsServer)).collect();
    assert_eq!(starts.len(), 1, "人和守护同时交：只有一个任务 {starts:?}");
    assert_eq!(starts[0].exit_code, Some(0));
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 代理重启以后暂停还在（规范 Q7）。第二个代理从「全停」起来，一键启动时 rs-server 起不来：
/// 暂停读回来了就不起它（没读回来的话，它一不在守护就会起）。开头就是正常的话暂停会被清掉，所以不用健康场景。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_is_still_there_after_the_agent_restarts() {
    let root = temp_root("persist");
    let once = WatchdogConfig { max_restarts: 1, ..quick() };
    let a = start(&root, FixtureName::RunningHealthy, once.clone()).await;
    inject(a.addr, "rs_server_start_fail").await;
    wait_notice(a.addr, "rs-server暂停自动重启", 30).await;
    wait_saved(&a.saved, 10, "rs-server 的暂停", |v| v["paused"][0]["service"] == "rs_server").await;
    a.h.shutdown().await;

    let b = start(&root, FixtureName::Stopped, once).await;
    let last = jobs(b.addr).await.iter().map(|j| j.id).max().unwrap_or(0);
    inject(b.addr, "rs_server_start_fail").await;
    let up = submit(b.addr, r#"{"kind":"up","args":{"no_init":true}}"#).await;
    assert_eq!(wait_job(b.addr, up, 20).await.exit_code, Some(1), "rs-server 起不来：一键启动失败");
    let rs = status(b.addr).await.service(SvcName::RsServer).cloned().unwrap();
    assert_eq!((rs.state, rs.reason_code), (SvcState::Bad, ReasonCode::NotRunning));
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(watchdog_jobs(b.addr, last).await.is_empty(), "暂停读回来了：不起");
    assert!(watchdog_notices(b.addr).await.is_empty());
    b.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-6：开关关掉以后注入故障，没有守护的任务，rs-server 一直是「进程不在」。开关记审计，回的、快照里的、盘上的都马上跟着变。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switched_off_an_exited_service_stays_down() {
    let root = temp_root("off");
    let a = start(&root, FixtureName::RunningHealthy, quick()).await;
    let caps = get(a.addr, "/v1/info").await.json::<proto::AgentInfo>().caps;
    assert!(caps.iter().any(|c| c == proto::CAP_WATCHDOG), "{caps:?}");
    let r = put(a.addr, proto::paths::WATCHDOG, r#"{"enabled":false}"#).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let v: proto::WatchdogResponse = r.json();
    assert!(!v.view.enabled && v.view.services.len() == 4 && v.recent.is_empty(), "{v:?}");
    assert_eq!(watchdog_view(a.addr).await, v, "PUT 回的和 GET 一样");
    assert!(!status(a.addr).await.watchdog.unwrap().enabled, "快照马上跟着变");
    assert_eq!(saved_now(&a.saved)["enabled"], false, "回之前已经存盘");
    assert_eq!(request_audit(&a.audit, "watchdog.set"), vec![(serde_json::json!({ "enabled": false }), "ok".to_string())]);

    inject(a.addr, "rs_server_exit").await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(watchdog_jobs(a.addr, 0).await.is_empty(), "关着：不起");
    let s = status(a.addr).await;
    let rs = s.service(SvcName::RsServer).unwrap();
    assert_eq!((rs.state, rs.reason_code), (SvcState::Bad, ReasonCode::NotRunning));
    assert!(s.watchdog.as_ref().unwrap().services.iter().all(|x| x.state == WatchdogState::Idle), "关着都是 idle");
    assert!(watchdog_notices(a.addr).await.is_empty());
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-6：开关在代理重启以后照旧；再打开，守护接着管。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_switch_is_kept_when_the_agent_restarts() {
    let root = temp_root("switch");
    let a = start(&root, FixtureName::RunningHealthy, quick()).await;
    assert_eq!(put(a.addr, proto::paths::WATCHDOG, r#"{"enabled":false}"#).await.status, 200);
    a.h.shutdown().await;

    let b = start(&root, FixtureName::RunningHealthy, quick()).await;
    assert!(!watchdog_view(b.addr).await.view.enabled, "代理重启以后还是关着");
    inject(b.addr, "rs_server_exit").await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(watchdog_jobs(b.addr, 0).await.is_empty(), "关着：不起");
    let r = put(b.addr, proto::paths::WATCHDOG, r#"{"enabled":true}"#).await;
    assert!(r.json::<proto::WatchdogResponse>().view.enabled, "{}", r.body);
    let job = wait_watchdog_job(b.addr, 0, 20).await;
    assert_eq!(job.args.service, Some(SvcName::RsServer));
    assert_eq!(wait_job(b.addr, job.id, 20).await.exit_code, Some(0), "打开以后守护接着管");
    b.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// SC-4、Q5：暂停以后点恢复：暂停清掉、次数从头数，守护接着管；带站点的写法一样能用。
/// 没暂停的点恢复回 200、什么都不改；服务名不认识、请求体不对回 400，不记审计；方法不对回 405。最近的记录新的在前。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_service_is_resumed_from_the_panel() {
    let root = temp_root("resume");
    let a = start(&root, FixtureName::RunningHealthy, WatchdogConfig { max_restarts: 1, ..quick() }).await;
    inject(a.addr, "rs_server_start_fail").await;
    wait_notice(a.addr, "rs-server暂停自动重启", 30).await;
    let first = watchdog_jobs(a.addr, 0).await;
    assert_eq!(first.len(), 1, "{first:?}");
    let v = watchdog_view(a.addr).await;
    let rs = v.view.service(SvcName::RsServer).unwrap();
    assert_eq!((rs.state, rs.paused, rs.restarts_in_window), (WatchdogState::Paused, true, 1), "{v:?}");

    let r = post(a.addr, proto::paths::WATCHDOG_RESUME, r#"{"service":"backend"}"#).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.json::<proto::WatchdogResponse>(), v, "没暂停的：什么都不改");
    for bad in [r#"{"service":"nginx"}"#, "{}", "不是 JSON"] {
        assert_eq!(post(a.addr, proto::paths::WATCHDOG_RESUME, bad).await.status, 400, "{bad}");
    }
    assert_eq!(call(a.addr, "POST", proto::paths::WATCHDOG, Some("{}")).await.status, 405);
    assert_eq!(get(a.addr, proto::paths::WATCHDOG_RESUME).await.status, 405);

    let r = post(a.addr, "/v1/sites/AvevaMarineSample/watchdog/resume", r#"{"service":"rs_server"}"#).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let rs = r.json::<proto::WatchdogResponse>().view.service(SvcName::RsServer).cloned().unwrap();
    // 恢复和回话之间要存盘，这个空里可能正好来一份样本：rs-server 还是起不来，守护从头数到第 1 次。
    assert!(matches!(rs.state, WatchdogState::Idle | WatchdogState::Suspect), "{rs:?}");
    assert_eq!((rs.paused, rs.paused_reason.as_str(), rs.restarts_in_window), (false, "", 0));
    assert_eq!(saved_now(&a.saved)["paused"], serde_json::json!([]), "回之前已经存盘");
    assert_eq!(
        request_audit(&a.audit, "watchdog.resume"),
        vec![(serde_json::json!({ "service": "backend" }), "not_paused".to_string()), (serde_json::json!({ "service": "rs_server" }), "ok".to_string())]
    );

    // 还是起不来：守护再起一次，又暂停
    let again = wait_watchdog_job(a.addr, first[0].id, 20).await;
    assert_eq!(again.args.service, Some(SvcName::RsServer));
    assert_eq!(wait_job(a.addr, again.id, 20).await.exit_code, Some(1));
    let deadline = Instant::now() + Duration::from_secs(10);
    let v = loop {
        let v = watchdog_view(a.addr).await;
        if v.view.service(SvcName::RsServer).is_some_and(|s| s.paused) {
            break v;
        }
        assert!(Instant::now() < deadline, "10 秒内没再暂停：{v:?}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    assert_eq!(v.recent.iter().map(|r| (r.job_id, r.result)).collect::<Vec<_>>(), vec![(again.id, WatchdogResult::Failed), (first[0].id, WatchdogResult::Failed)], "新的在前");
    a.h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}


#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_watchdog_write_does_not_publish_or_audit_success() {
    let root=temp_root("write-fault");
    let a=start(&root,FixtureName::RunningHealthy,quick()).await;
    assert_eq!(put(a.addr,proto::paths::WATCHDOG,r#"{"enabled":false}"#).await.status,200);
    let obstacle=a.saved.with_extension("json.tmp");
    std::fs::create_dir(&obstacle).unwrap();
    let reply=put(a.addr,proto::paths::WATCHDOG,r#"{"enabled":true}"#).await;
    assert_eq!(reply.status,500);
    assert!(!watchdog_view(a.addr).await.view.enabled);
    assert_eq!(saved_now(&a.saved)["enabled"],false);
    assert_eq!(request_audit(&a.audit,"watchdog.set").last().unwrap().1,"failed");
    a.h.shutdown().await;
    std::fs::remove_dir(&obstacle).unwrap();
    let b=start(&root,FixtureName::RunningHealthy,quick()).await;
    assert!(!watchdog_view(b.addr).await.view.enabled);
    assert_eq!(put(b.addr,proto::paths::WATCHDOG,r#"{"enabled":true}"#).await.status,200);
    assert_eq!(saved_now(&b.saved)["enabled"],true);
    b.h.shutdown().await;
}
