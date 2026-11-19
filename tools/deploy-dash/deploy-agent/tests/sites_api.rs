//! 多站点的路由和站点清单（规范 042，协议 6.12）：起一个真的代理，用最小的 tokio 客户端打。
//!
//! - 带站点的路径 `/v1/sites/<名字>/…` 和不带站点的写法结果相同；名字先切分再解码，加号不当空格。
//! - 一律先过鉴权再认站点；不是这台机器上的站点回 404 `site_not_found`。
//! - `GET /v1/sites` 列出默认站点一条。这一版只有默认站点，能力清单还不报多站点。
//! - 带后端工厂起的代理和不带的一样起得来；没有别的站点时工厂不被调。
//!
//! 令牌一律是明显的假值。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deploy_agent::backend::{AgentBackend, BackendCommand, BackendEvent, BackendFactory, EventSink, ServiceState, SiteSeed, StackState};
use deploy_agent::http::percent_encode;
use deploy_agent::mock::{MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName, ReasonCode, SiteState, SvcName, SvcState, Urls};
use deploy_agent::token::{self, Token};
use deploy_agent::upgrade_key::{self, UpgradeKey};
use deploy_agent::{AgentConfig, AgentHandle, start_agent, start_agent_with_factory};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "fake-token-for-tests-0123456789";
/// 模拟后端配置好之后的工程名，也就是默认站点的名字。
const MOCK_SITE: &str = "AvevaMarineSample";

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
    /// 状态码和错误码。
    fn outcome(&self) -> (u16, String) {
        (self.status, self.json::<proto::ErrorBody>().error)
    }
}

fn want(status: u16, code: &str) -> (u16, String) {
    (status, code.to_string())
}

async fn call(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<&str>) -> Resp {
    call_h(addr, method, path, token, body, &[]).await
}

/// 同 `call`，另外带几个请求头。路径原样写进请求行，不做任何改写。
async fn call_h(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<&str>, extra: &[(&str, &str)]) -> Resp {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nX-Client: TEST-PC\\tester\r\n");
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
    call(addr, "GET", path, Some(TOKEN), None).await
}

async fn post(addr: SocketAddr, path: &str, body: &str) -> Resp {
    call(addr, "POST", path, Some(TOKEN), Some(body)).await
}

/// 不带令牌的 GET。
async fn get_anon(addr: SocketAddr, path: &str) -> Resp {
    call(addr, "GET", path, None, None).await
}

/// 带升级密钥签名的 POST：先要一个随机数，再按给定的用途签。
async fn signed_post(addr: SocketAddr, key: &UpgradeKey, path: &str, use_: &str, body: &str) -> Resp {
    let nonce: proto::UpgradeNonce = post(addr, "/v1/upgrade/nonce", "").await.json();
    let sig = key.sign(use_, &nonce.nonce, &upgrade_key::body_sha256(body.as_bytes()));
    let key_id = key.key_id();
    let extra = [(proto::header::KEY_ID, key_id.as_str()), (proto::header::NONCE, nonce.nonce.as_str()), (proto::header::SIGNATURE, sig.as_str())];
    call_h(addr, "POST", path, Some(TOKEN), Some(body), &extra).await
}

// ───────────────────────── 起代理 ─────────────────────────

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-sites-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn test_config(root: &PathBuf) -> AgentConfig {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.unauthorized_delay = Duration::from_millis(80);
    cfg.long_poll_max = Duration::from_secs(2);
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

/// 反复取站点清单（这一版只有默认站点一条），直到那一条满足条件，最多等 5 秒。
async fn wait_site(addr: SocketAddr, what: &str, ready: impl Fn(&proto::SiteSummary) -> bool) -> proto::SiteSummary {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let r = get(addr, proto::paths::SITES).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let mut list: proto::SiteList = r.json();
        assert_eq!(list.sites.len(), 1, "这一版只有默认站点一条：{}", r.body);
        let site = list.sites.remove(0);
        if ready(&site) {
            return site;
        }
        assert!(Instant::now() < deadline, "5 秒内没等到：{what}；最后一次是 {site:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ───────────────────────── 由单测直接喂状态的后端 ─────────────────────────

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
        "单测脚本"
    }
}

/// 一份状态：四个服务都启用，数据库和后端正常，另外两个停着。`project` 是工程名，`None` = 状态里没带工程。
fn stack_state(project: Option<&str>) -> StackState {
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
        project: project.map(|name| proto::ProjectInfo { e3d_root: String::new(), name: name.into(), dir: String::new(), code: "1516".into(), mdb: "ALL".into(), e3d_version: String::new() }),
        urls: Urls { frontend: "http://127.0.0.1:3100/".into(), backend: "http://127.0.0.1:8022/".into(), ops: "http://127.0.0.1:8022/ops.html".into(), rs_server: String::new() },
        lock: Default::default(),
        backend: Some(proto::BackendHealth { status: "ok".into(), ..Default::default() }),
        backend_config_generated: true,
        drift: Vec::new(),
        guard: Default::default(),
        backend_exe_note: String::new(),
        services: vec![svc(SvcName::Database, 8009, true), svc(SvcName::Backend, 8022, true), svc(SvcName::RsServer, 9098, false), svc(SvcName::Frontend, 3100, false)],
    }
}

async fn start_scripted(root: &PathBuf, project: Option<&str>) -> (AgentHandle, Script) {
    let script = Script::default();
    let h = start_agent(test_config(root), Box::new(ScriptedBackend(script.clone()))).await.unwrap();
    script.push(BackendEvent::Snapshot(Box::new(stack_state(project))));
    wait_ready(h.local_addr()).await;
    (h, script)
}

// ───────────────────────── 测试 ─────────────────────────

/// 带站点的路径和不带站点的写法结果相同：读、写、方法不对、没有这个端点，都照去掉站点之后的路径来。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn site_prefixed_paths_reach_the_default_site() {
    let root = temp_root("prefix");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();

    // 读：同一个接口两种写法，答的是同一个代理、同一个站点
    let plain: proto::AgentInfo = get(addr, "/v1/info").await.json();
    let r = get(addr, &format!("/v1/sites/{MOCK_SITE}/info")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let via_site: proto::AgentInfo = r.json();
    assert_eq!((&via_site.instance, &via_site.caps, via_site.mock), (&plain.instance, &plain.caps, true));
    let plain: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert_eq!(plain.project.as_ref().map(|p| p.name.as_str()), Some(MOCK_SITE), "默认站点的名字就是它的工程名");
    // 名字不分大小写、不管首尾空白；编码不编码都行
    for name in [MOCK_SITE, "avevamarinesample", "AVEVAMARINESAMPLE", "%41vevaMarineSample", "%20AvevaMarineSample%20"] {
        let r = get(addr, &format!("/v1/sites/{name}/status")).await;
        assert_eq!(r.status, 200, "{name}：{}", r.body);
        let s: proto::StatusSnapshot = r.json();
        assert_eq!((s.project.as_ref().map(|p| p.name.as_str()), s.services.len()), (Some(MOCK_SITE), 4), "{name}");
    }
    // 查询串照常用；结尾多一个斜杠、中间多写斜杠，和不带站点时一样认
    let sum: proto::StatusSummary = get(addr, &format!("/v1/sites/{MOCK_SITE}/status?summary=1")).await.json();
    assert_eq!(sum.schema, proto::SCHEMA);
    assert_eq!(get(addr, &format!("/v1/sites/{MOCK_SITE}/jobs/")).await.status, 200);
    assert_eq!(get(addr, &format!("//v1//sites//{MOCK_SITE}//jobs")).await.status, 200);

    // 写：带站点提交的任务，不带站点也查得到（同一张任务表）
    let r = post(addr, &format!("/v1/sites/{MOCK_SITE}/jobs"), r#"{"kind":"doctor"}"#).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::JobAccepted>().job_id;
    assert_eq!(get(addr, &format!("/v1/jobs/{id}")).await.json::<proto::JobDetail>().job.id, id);
    assert_eq!(get(addr, &format!("/v1/sites/{MOCK_SITE}/jobs/{id}")).await.json::<proto::JobDetail>().job.id, id);
    assert_eq!(post(addr, &format!("/v1/sites/{MOCK_SITE}/refresh"), "{}").await.status, 202);

    // 方法不对、没有这个端点：和不带站点时一样
    let r = post(addr, &format!("/v1/sites/{MOCK_SITE}/status"), "{}").await;
    assert_eq!((r.outcome(), r.header("Allow")), (want(405, proto::error_code::METHOD_NOT_ALLOWED), Some("GET")));
    let r = get(addr, &format!("/v1/sites/{MOCK_SITE}/nothing-here")).await;
    assert_eq!(r.outcome(), want(404, proto::error_code::NOT_FOUND));
    // 名字后面没东西：不是带站点的写法，也没有这个端点
    for path in [format!("/v1/sites/{MOCK_SITE}"), format!("/v1/sites/{MOCK_SITE}/")] {
        assert_eq!(get(addr, &path).await.outcome(), want(404, proto::error_code::NOT_FOUND), "{path}");
    }
    // `/v1/ping`、`/v1/sites` 答的是代理自己，没有带站点的写法：站点对不对都是「没有这个端点」
    for path in [format!("/v1/sites/{MOCK_SITE}/ping"), format!("/v1/sites/{MOCK_SITE}/sites"), format!("/v1/sites/{MOCK_SITE}/sites/{MOCK_SITE}/status"), "/v1/sites/NoSuch/ping".to_string()] {
        assert_eq!(get(addr, &path).await.outcome(), want(404, proto::error_code::NOT_FOUND), "{path}");
    }

    // 不是这台机器上的站点：404 site_not_found，和「没有这个端点」分得开；编码过的斜杠算名字的一部分，不当分隔
    for name in ["NoSuch", "AvevaMarineSampleX", "Aveva", "AvevaMarineSample%2Fstatus", "%E7%A4%BA%E4%BE%8B%20%E4%BA%8C%E6%9C%9F"] {
        let r = get(addr, &format!("/v1/sites/{name}/status")).await;
        assert_eq!(r.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND), "{name}");
    }
    let r = get(addr, "/v1/sites/%E7%A4%BA%E4%BE%8B%20%E4%BA%8C%E6%9C%9F/status").await;
    assert!(r.json::<proto::ErrorBody>().message.contains("示例 二期"), "提示里是解码之后的名字：{}", r.body);
    // 先认站点，再认端点
    assert_eq!(get(addr, "/v1/sites/NoSuch/nothing-here").await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));
    assert_eq!(post(addr, "/v1/sites/NoSuch/jobs", r#"{"kind":"doctor"}"#).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));

    // 名字的百分号编码不对：400，不去猜
    for bad in ["%ZZ", "%4", "%FF", "A%"] {
        assert_eq!(get(addr, &format!("/v1/sites/{bad}/status")).await.outcome(), want(400, proto::error_code::BAD_REQUEST), "{bad}");
    }

    // 一律先过鉴权再认站点：不带令牌时站点在不在、写得对不对都是 401，试不出站点叫什么；ping 带了站点也不再免令牌
    for path in [format!("/v1/sites/{MOCK_SITE}/status"), "/v1/sites/NoSuch/status".to_string(), "/v1/sites/%ZZ/status".to_string(), format!("/v1/sites/{MOCK_SITE}/ping")] {
        assert_eq!(get_anon(addr, &path).await.outcome(), want(401, proto::error_code::UNAUTHORIZED), "{path}");
    }
    assert_eq!(get_anon(addr, "/v1/ping").await.status, 200, "不带站点的 ping 照旧不要令牌");
    let audit = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    assert!(audit.contains("/v1/sites/NoSuch/status"), "审计里记的是实际发来的路径");
    // 预检不带令牌，带站点的路径也照样放行
    for path in [format!("/v1/sites/{MOCK_SITE}/jobs"), "/v1/sites/NoSuch/jobs".to_string()] {
        assert_eq!(call(addr, "OPTIONS", &path, None, None).await.status, 204, "{path}");
    }

    // 能力清单这一版还不报多站点：还不能新建
    assert!(!plain_caps(addr).await.iter().any(|c| c == proto::CAP_SITES));
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

async fn plain_caps(addr: SocketAddr) -> Vec<String> {
    get(addr, "/v1/info").await.json::<proto::AgentInfo>().caps
}

/// `GET /v1/sites`：这一版只列默认站点一条。名字、端口、服务数和状态接口里的一致；版本是站点自己那份 `release.json` 里的；
/// 还没配置时名字是空的、状态是「未配置」。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_site_list_has_the_default_site_only() {
    let root = temp_root("list");
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();

    let status: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    let r = get(addr, proto::paths::SITES).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let list: proto::SiteList = r.json();
    assert_eq!((list.schema, list.agent_version.is_empty(), list.sites.len()), (proto::SCHEMA, false, 1));
    let site = &list.sites[0];
    assert_eq!((site.name.as_str(), site.is_default, site.state, site.dir.as_str()), (MOCK_SITE, true, SiteState::Configured, ""));
    let port = |svc: SvcName| status.service(svc).map(|s| s.port).unwrap_or_default();
    let ports = proto::SitePorts { database: port(SvcName::Database), backend: port(SvcName::Backend), rs_server: port(SvcName::RsServer), frontend: port(SvcName::Frontend) };
    assert!(ports.database != 0 && ports.backend != 0 && ports.rs_server != 0 && ports.frontend != 0, "{ports:?}");
    assert_eq!(site.ports, Some(ports), "端口和状态接口里的一致");
    assert_eq!(site.services, Some(proto::SiteServiceCount { enabled: 4, ok: 4 }));
    assert_eq!(site.version, "", "模拟根不是发布包装出来的，没有 release.json");

    // 版本读的是站点根下那份 release.json；结尾多一个斜杠一样认
    std::fs::write(root.join("release.json"), r#"{"name":"plant-stack","version":"0.1.49","files":[]}"#).unwrap();
    let list: proto::SiteList = get(addr, "/v1/sites/").await.json();
    assert_eq!(list.sites[0].version, "0.1.49");

    // 只读：别的方法 405；照样要令牌
    let r = post(addr, proto::paths::SITES, "{}").await;
    assert_eq!((r.outcome(), r.header("Allow")), (want(405, proto::error_code::METHOD_NOT_ALLOWED), Some("GET")));
    assert_eq!(get_anon(addr, proto::paths::SITES).await.outcome(), want(401, proto::error_code::UNAUTHORIZED));

    // 服务都停了：名字、端口照旧，「正常」的个数是 0
    assert_eq!(post(addr, "/v1/debug/fixture", r#"{"fixture":"stopped"}"#).await.status, 200);
    let site = wait_site(addr, "服务都停了", |s| s.services == Some(proto::SiteServiceCount { enabled: 4, ok: 0 })).await;
    assert_eq!((site.name.as_str(), site.state, site.ports), (MOCK_SITE, SiteState::Configured, Some(ports)));

    // 还没配置：名字是空的，状态是「未配置」，端口照样给；这时带什么名字都找不到站点，不带站点的路径照常
    assert_eq!(post(addr, "/v1/debug/fixture", r#"{"fixture":"unconfigured"}"#).await.status, 200);
    let site = wait_site(addr, "还没配置", |s| s.state == SiteState::Unconfigured).await;
    assert_eq!((site.name.as_str(), site.is_default, site.dir.as_str(), site.ports), ("", true, "", Some(ports)));
    for name in [MOCK_SITE, "%20", "plant-stack"] {
        assert_eq!(get(addr, &format!("/v1/sites/{name}/status")).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND), "{name}");
    }
    assert!(get(addr, "/v1/status").await.json::<proto::StatusSnapshot>().stack.first_run);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 名字里有中文、空格、加号：先切分再解码，加号不当空格。名字以最近一次状态为准，状态里没带工程名就读站点自己的配置。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn site_names_are_split_first_and_decoded_after() {
    let root = temp_root("names");
    let name = "示例 A+B 二期";
    let (h, script) = start_scripted(&root, Some(name)).await;
    let addr = h.local_addr();
    let status_of = |site: String| async move { get(addr, &format!("/v1/sites/{site}/status")).await };

    // 整段按 UTF-8 做百分号编码（空格 %20、加号 %2B）
    let enc = percent_encode(name);
    assert!(enc.contains("%20") && enc.contains("%2B") && !enc.contains(' '), "{enc}");
    assert_eq!(status_of(enc.clone()).await.status, 200);
    // 路径里的加号就是加号，不编码也认；拿加号顶替空格则找不到
    assert_eq!(status_of(enc.replace("%2B", "+")).await.status, 200);
    assert_eq!(status_of(enc.replace("%20", "+")).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));
    // 不分大小写、不管首尾空白
    assert_eq!(status_of(percent_encode("  示例 a+b 二期 ")).await.status, 200);
    // 只差一个字也不认
    assert_eq!(status_of(percent_encode("示例 A+B 三期")).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));

    // 清单里的名字原样给；端口、服务数来自状态
    let site = wait_site(addr, "配置好的默认站点", |s| s.state == SiteState::Configured).await;
    assert_eq!((site.name.as_str(), site.is_default), (name, true));
    assert_eq!(site.ports, Some(proto::SitePorts { database: 8009, backend: 8022, rs_server: 9098, frontend: 3100 }));
    assert_eq!(site.services, Some(proto::SiteServiceCount { enabled: 4, ok: 2 }));

    // 读清单、带着站点去读，都不动状态序号
    let seq = get(addr, "/v1/status").await.json::<proto::StatusSnapshot>().seq;
    for _ in 0..3 {
        assert_eq!(get(addr, proto::paths::SITES).await.status, 200);
        assert_eq!(get(addr, &format!("/v1/sites/{enc}/jobs")).await.status, 200);
        assert_eq!(status_of("NoSuch".to_string()).await.status, 404);
    }
    assert_eq!(get(addr, "/v1/status").await.json::<proto::StatusSnapshot>().seq, seq);

    // 状态说还没配置（哪怕里面还留着工程名）：没有名字可认
    let mut st = stack_state(Some(name));
    st.first_run = true;
    script.push(BackendEvent::Snapshot(Box::new(st)));
    let site = wait_site(addr, "状态说还没配置", |s| s.state == SiteState::Unconfigured).await;
    assert_eq!(site.name, "");
    assert_eq!(status_of(enc.clone()).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));

    // 状态里没带工程名：名字读站点自己的 stack.toml；端口仍以状态里的为准
    let on_disk = "盘上的名字";
    std::fs::write(root.join("stack.toml"), format!("[project]\nname = \"{on_disk}\"\ncode = 1516\n[backend]\nport = 18022\n")).unwrap();
    script.push(BackendEvent::Snapshot(Box::new(stack_state(None))));
    let site = wait_site(addr, "名字取自 stack.toml", |s| s.name == on_disk).await;
    assert_eq!((site.state, site.ports.map(|p| p.backend)), (SiteState::Configured, Some(8022)));
    assert_eq!(status_of(percent_encode(on_disk)).await.status, 200);
    assert_eq!(status_of(enc).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND), "原来的名字不再认");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 免令牌模式：带站点的路径和不带站点的一样——只读查看放行，读盘的接口和写接口照旧要令牌。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_auth_mode_treats_site_paths_like_plain_ones() {
    let root = temp_root("noauth");
    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    let h = start_mock_with(cfg, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    let dir = percent_encode(&root.display().to_string());

    // 只读查看：不带令牌放行；站点不存在照样说不存在
    assert_eq!(get_anon(addr, &format!("/v1/sites/{MOCK_SITE}/status?summary=1")).await.status, 200);
    assert_eq!(get_anon(addr, proto::paths::SITES).await.status, 200);
    assert_eq!(get_anon(addr, "/v1/sites/NoSuch/status").await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));

    // 读盘的接口：带了站点、多写了斜杠、站点不存在，都照旧要令牌
    for path in [
        format!("/v1/sites/{MOCK_SITE}/fs/probe?path={dir}"),
        format!("//v1/sites//{MOCK_SITE}//fs//probe?path={dir}"),
        format!("/v1/sites/{MOCK_SITE}/e3d/projects?root={dir}"),
        format!("/v1/sites/NoSuch/fs/probe?path={dir}"),
    ] {
        assert_eq!(get_anon(addr, &path).await.outcome(), want(401, proto::error_code::UNAUTHORIZED), "{path}");
    }
    assert_eq!(get(addr, &format!("/v1/sites/{MOCK_SITE}/fs/probe?path={dir}")).await.status, 200, "带了令牌照常能用");

    // 写接口照旧要令牌
    for (m, path, body) in [("POST", "jobs", r#"{"kind":"doctor"}"#), ("POST", "refresh", "{}"), ("PUT", "config/services", "{}")] {
        let r = call(addr, m, &format!("/v1/sites/{MOCK_SITE}/{path}"), None, Some(body)).await;
        assert_eq!(r.outcome(), want(401, proto::error_code::UNAUTHORIZED), "{m} {path}");
    }
    assert_eq!(post(addr, &format!("/v1/sites/{MOCK_SITE}/refresh"), "{}").await.status, 202);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 带后端工厂起的代理：和不带的一样起得来、一样答，安装根那个站点用的是直接交进去的后端。没有别的站点时工厂一次都不调。
/// 能不能有多个站点看起的时候给没给工厂；能力清单这一版还不报多站点（新建的接口还没有）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_with_a_factory_starts_like_one_without() {
    let root = temp_root("factory");
    let made = Arc::new(Mutex::new(Vec::<SiteSeed>::new()));
    let seen = made.clone();
    let factory: BackendFactory = Arc::new(move |seed: &SiteSeed| -> Box<dyn AgentBackend> {
        seen.lock().unwrap().push(seed.clone());
        Box::new(MockBackend::new(MockOptions::for_site(seed)))
    });
    let backend = MockBackend::new(MockOptions { start: FixtureName::RunningHealthy, ..Default::default() });
    let h = start_agent_with_factory(test_config(&root), Box::new(backend), factory).await.unwrap();
    let addr = h.local_addr();
    wait_ready(addr).await;
    assert!(h.multi_site(), "给了工厂");

    let status: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert_eq!(status.project.as_ref().map(|p| p.name.as_str()), Some(MOCK_SITE));
    assert!(status.services.iter().all(|s| s.state == SvcState::Ok), "安装根那个站点用的是直接交进去的后端（稳定运行的场景）");
    let site = wait_site(addr, "默认站点", |s| s.is_default).await;
    assert_eq!((site.name.as_str(), site.state), (MOCK_SITE, SiteState::Configured));
    assert_eq!(get(addr, &format!("/v1/sites/{MOCK_SITE}/status")).await.status, 200);
    assert!(made.lock().unwrap().is_empty(), "没有别的站点，工厂不该被调：{:?}", made.lock().unwrap());
    assert!(!plain_caps(addr).await.iter().any(|c| c == proto::CAP_SITES));
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);

    // 不带工厂起的：只有安装根这一个站点
    let root = temp_root("no-factory");
    let h = start_mock(&root, FixtureName::Stopped).await;
    assert!(!h.multi_site());
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 推包签名签的是实际发来的路径：给不带站点的写法签的名，换成带站点的写法不认，反过来也一样；
/// 同一个站点换一种写法（大小写）也要按新写法重新签。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn push_signatures_cover_the_path_as_sent() {
    let root = temp_root("sign");
    let h = start_mock(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let body = r#"{"service":"backend"}"#;
    let plain = "/v1/services/rollback".to_string();
    let via_site = format!("/v1/sites/{MOCK_SITE}/services/rollback");
    let via_site_lower = format!("/v1/sites/{}/services/rollback", MOCK_SITE.to_lowercase());
    let use_of = |path: &str| proto::svc_push_use("POST", path, &[]);

    // 没签名：带站点的写法照样被拦
    assert_eq!(post(addr, &via_site, body).await.outcome(), want(403, proto::upgrade_error_code::UPGRADE_SIGNATURE));

    // 签的是哪条路径，就只认哪条路径。签名过了之后是 409：没有备份可换回
    for (sent, signed, accepted) in [
        (&plain, &plain, true),
        (&via_site, &via_site, true),
        (&via_site, &plain, false),
        (&plain, &via_site, false),
        (&via_site_lower, &via_site, false),
        (&via_site_lower, &via_site_lower, true),
    ] {
        let r = signed_post(addr, &key, sent, &use_of(signed), body).await;
        let expected = if accepted { want(409, proto::upgrade_error_code::NOTHING_TO_ROLLBACK) } else { want(403, proto::upgrade_error_code::UPGRADE_SIGNATURE) };
        assert_eq!(r.outcome(), expected, "发 {sent}，签的是 {signed}：{}", r.body);
    }
    // 站点不存在：签得再对也是「没有这个站点」
    let no_such = "/v1/sites/NoSuch/services/rollback";
    assert_eq!(signed_post(addr, &key, no_such, &use_of(no_such), body).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));

    // 被拦下的推包请求进审计，记的是实际发来的路径
    let audit = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    assert!(audit.contains("\"services.push\"") && audit.contains(&via_site), "{audit}");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
