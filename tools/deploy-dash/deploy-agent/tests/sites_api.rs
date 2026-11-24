//! 多站点的路由和站点清单（规范 042，协议 6.12）：起一个真的代理，用最小的 tokio 客户端打。
//!
//! - 带站点的路径 `/v1/sites/<名字>/…` 和不带站点的写法结果相同；名字先切分再解码，加号不当空格。
//! - 一律先过鉴权再认站点；不是这台机器上的站点回 404 `site_not_found`。
//! - `GET /v1/sites` 列出默认站点和登记的站点。
//! - 带后端工厂起的代理和不带的一样起得来；没有别的站点时工厂不被调。带了工厂的能力清单报多站点；没带的不报，
//!   新建站点的两个接口回 501（新建本身的测试在 `sites_create.rs`）。
//! - 登记了别的站点：代理起来时照登记表建，各有自己的后端、状态、任务和日志，互不串；文件夹不在的列为「目录丢失」；
//!   升级这一组只对默认站点开放。登记表读不懂、起代理时没带工厂，都只管默认站点一个，登记表原样留着。
//!
//! 令牌一律是明显的假值。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deploy_agent::backend::{AgentBackend, BackendCommand, BackendEvent, BackendFactory, EventSink, ServiceState, SiteSeed, StackState};
use deploy_agent::http::percent_encode;
use deploy_agent::mock::{MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName, JobKindName, JobState, LogLevel, ReasonCode, SiteState, SvcName, SvcState, Urls};
use deploy_agent::sites::{self, SiteEntry};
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

/// 反复取站点清单（没登记别的站点，只有默认站点一条），直到那一条满足条件，最多等 5 秒。
async fn wait_site(addr: SocketAddr, what: &str, ready: impl Fn(&proto::SiteSummary) -> bool) -> proto::SiteSummary {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let r = get(addr, proto::paths::SITES).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let mut list: proto::SiteList = r.json();
        assert_eq!(list.sites.len(), 1, "没登记别的站点，清单只有默认站点一条：{}", r.body);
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

    // 这个代理起的时候没带后端工厂，只管安装根一个站点：能力清单不报多站点
    assert!(!plain_caps(addr).await.iter().any(|c| c == proto::CAP_SITES));
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

async fn plain_caps(addr: SocketAddr) -> Vec<String> {
    get(addr, "/v1/info").await.json::<proto::AgentInfo>().caps
}

/// `GET /v1/sites`：没登记别的站点时只列默认站点一条。名字、端口、服务数和状态接口里的一致；版本是站点自己那份 `release.json` 里的；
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

    // 这个代理起的时候没带后端工厂：新建站点的两个接口都回 501，磁盘上什么都不建；别的方法 405；照样要令牌
    assert_eq!(post(addr, proto::paths::SITES, "{}").await.outcome(), want(501, proto::error_code::NOT_SUPPORTED));
    assert_eq!(get(addr, proto::paths::SITES_NEW_DEFAULTS).await.outcome(), want(501, proto::error_code::NOT_SUPPORTED));
    assert!(!root.join(sites::SITES_DIR).exists(), "被拒绝的新建不该建出 sites 文件夹");
    let r = call(addr, "PUT", proto::paths::SITES, Some(TOKEN), Some("{}")).await;
    assert_eq!((r.outcome(), r.header("Allow")), (want(405, proto::error_code::METHOD_NOT_ALLOWED), Some("GET, POST")));
    let r = post(addr, proto::paths::SITES_NEW_DEFAULTS, "{}").await;
    assert_eq!((r.outcome(), r.header("Allow")), (want(405, proto::error_code::METHOD_NOT_ALLOWED), Some("GET")));
    assert_eq!(get_anon(addr, proto::paths::SITES).await.outcome(), want(401, proto::error_code::UNAUTHORIZED));
    assert_eq!(call(addr, "POST", proto::paths::SITES, None, Some("{}")).await.outcome(), want(401, proto::error_code::UNAUTHORIZED));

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
    for (m, path, body) in [
        ("POST", "jobs", r#"{"kind":"doctor"}"#),
        ("POST", "refresh", "{}"),
        ("PUT", "config/services", "{}"),
        ("PUT", "watchdog", r#"{"enabled":false}"#),
        ("POST", "watchdog/resume", r#"{"service":"backend"}"#),
    ] {
        let r = call(addr, m, &format!("/v1/sites/{MOCK_SITE}/{path}"), None, Some(body)).await;
        assert_eq!(r.outcome(), want(401, proto::error_code::UNAUTHORIZED), "{m} {path}");
    }
    assert_eq!(post(addr, &format!("/v1/sites/{MOCK_SITE}/refresh"), "{}").await.status, 202);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 带后端工厂起的代理：和不带的一样起得来、一样答，安装根那个站点用的是直接交进去的后端。没有别的站点时工厂一次都不调。
/// 能不能有多个站点看起的时候给没给工厂：给了的，能力清单报多站点；没给的不报。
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
    assert!(plain_caps(addr).await.iter().any(|c| c == proto::CAP_SITES), "给了工厂就能有多个站点，能力清单要报");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);

    // 不带工厂起的：只有安装根这一个站点，能力清单不报多站点
    let root = temp_root("no-factory");
    let h = start_mock(&root, FixtureName::Stopped).await;
    assert!(!h.multi_site());
    assert!(!plain_caps(h.local_addr()).await.iter().any(|c| c == proto::CAP_SITES));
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

// ───────────────────────── 多个站点 ─────────────────────────

/// 在安装根下登记一个站点（写进站点登记表）；`with_folder` 为真时连它的文件夹一起建。返回它的文件夹。
fn add_site(root: &PathBuf, name: &str, with_folder: bool) -> PathBuf {
    let dir = sites::site_dir_name(name).unwrap();
    let folder = sites::site_root(root, &dir);
    if with_folder {
        std::fs::create_dir_all(&folder).unwrap();
    }
    sites::register_site(root, SiteEntry { name: name.to_string(), dir, ..Default::default() }).unwrap();
    folder
}

/// 登记表文件现在的内容。
fn registry_bytes(root: &PathBuf) -> Vec<u8> {
    std::fs::read(sites::registry_path(root)).unwrap()
}

/// 记下每次被调时拿到什么的后端工厂；造出来的是模拟后端。
fn recording_factory() -> (BackendFactory, Arc<Mutex<Vec<SiteSeed>>>) {
    let made = Arc::new(Mutex::new(Vec::<SiteSeed>::new()));
    let seen = made.clone();
    let factory: BackendFactory = Arc::new(move |seed: &SiteSeed| -> Box<dyn AgentBackend> {
        seen.lock().unwrap().push(seed.clone());
        Box::new(MockBackend::new(MockOptions::for_site(seed)))
    });
    (factory, made)
}

/// 带后端工厂起一个代理：安装根那个站点用「稳定运行」的模拟后端，其它站点的后端由工厂造。
async fn start_with_factory(root: &PathBuf, factory: BackendFactory) -> AgentHandle {
    let backend = MockBackend::new(MockOptions { start: FixtureName::RunningHealthy, ..Default::default() });
    let h = start_agent_with_factory(test_config(root), Box::new(backend), factory).await.unwrap();
    wait_ready(h.local_addr()).await;
    h
}

/// 带站点的路径前缀 `/v1/sites/<名字>`（名字做了百分号编码），后面接原有路径去掉 `/v1` 之后的部分。
fn via(site: &str) -> String {
    format!("/v1/sites/{}", percent_encode(site))
}

async fn site_list(addr: SocketAddr) -> Vec<proto::SiteSummary> {
    let r = get(addr, proto::paths::SITES).await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.json::<proto::SiteList>().sites
}

/// 反复取站点清单，直到满足条件，最多等 10 秒。
async fn wait_sites(addr: SocketAddr, what: &str, ready: impl Fn(&[proto::SiteSummary]) -> bool) -> Vec<proto::SiteSummary> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let list = site_list(addr).await;
        if ready(&list) {
            return list;
        }
        assert!(Instant::now() < deadline, "10 秒内没等到：{what}；最后一次是 {list:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// 清单里某个站点「启用了几个服务、几个正常」；清单里没有这个站点、或者还没采到它的状态，是 `None`。
fn services_of(list: &[proto::SiteSummary], name: &str) -> Option<(u32, u32)> {
    list.iter().find(|s| s.name == name).and_then(|s| s.services).map(|c| (c.enabled, c.ok))
}

/// 取状态。`prefix` 是 `/v1`，或者带站点的 `/v1/sites/<名字>`（下面几个辅助同）。
async fn status_at(addr: SocketAddr, prefix: &str) -> proto::StatusSnapshot {
    let r = get(addr, &format!("{prefix}/status")).await;
    assert_eq!(r.status, 200, "{prefix}：{}", r.body);
    r.json()
}

/// 一张任务表里的任务（新的在前）：编号和种类。
async fn jobs_at(addr: SocketAddr, prefix: &str) -> Vec<(u64, JobKindName)> {
    let r = get(addr, &format!("{prefix}/jobs")).await;
    assert_eq!(r.status, 200, "{prefix}：{}", r.body);
    r.json::<proto::JobList>().jobs.into_iter().map(|j| (j.id, j.kind)).collect()
}

/// 提交一个任务，要被收下；返回编号。
async fn submit(addr: SocketAddr, prefix: &str, body: &str) -> u64 {
    let r = post(addr, &format!("{prefix}/jobs"), body).await;
    assert_eq!(r.status, 202, "{prefix} {body}：{}", r.body);
    r.json::<proto::JobAccepted>().job_id
}

/// 反复取一个任务，直到它不再是排队或在跑，最多等 20 秒。
async fn wait_job(addr: SocketAddr, prefix: &str, id: u64) -> proto::JobInfo {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let r = get(addr, &format!("{prefix}/jobs/{id}")).await;
        assert_eq!(r.status, 200, "{prefix}：{}", r.body);
        let job = r.json::<proto::JobDetail>().job;
        if !job.state.is_active() {
            return job;
        }
        assert!(Instant::now() < deadline, "20 秒内任务没结束：{job:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// 一个日志来源现在的全部行。
async fn log_lines(addr: SocketAddr, prefix: &str, source: &str) -> Vec<proto::LogLine> {
    let r = get(addr, &format!("{prefix}/logs?source={source}&after=0&max=5000")).await;
    assert_eq!(r.status, 200, "{prefix} {source}：{}", r.body);
    r.json::<proto::LogsResponse>().lines
}

/// 有没有一行是这个级别、并且这几段文字都在里面。
fn has_line(lines: &[proto::LogLine], level: LogLevel, parts: &[&str]) -> bool {
    lines.iter().any(|l| l.level == level && parts.iter().all(|p| l.text.contains(*p)))
}

fn audit_rows(root: &PathBuf) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// 审计的一行是带着哪个登记的站点来的；没有 `site` 字段是 `None`。
fn audit_site(row: &serde_json::Value) -> Option<&str> {
    row.get("site").and_then(|s| s.as_str())
}

/// 登记了三个站点，其中一个的文件夹不在。代理起来时照登记表把文件夹在的两个建起来：各有自己的后端、状态、任务和日志，互不串。
/// 文件夹不在的列为「目录丢失」，不建后端，也不替它把文件夹建回来；登记表一个字节不动。升级这一组只对默认站点开放。
/// 关掉再起，各站点读回自己的任务。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registered_sites_run_side_by_side() {
    let root = temp_root("multi");
    let (site_a, site_gone, site_b) = ("示例 二期", "搬走了的站点", "Yard-B");
    let a_root = add_site(&root, site_a, true);
    let gone_root = add_site(&root, site_gone, false);
    let b_root = add_site(&root, site_b, true);
    // 站点 A 有自己的配置和版本；站点 B 还没有自己的配置，只有包里带的那份缺省配置
    let ports_toml = |p: &proto::SitePorts| format!("[database]\nport = {}\n[backend]\nport = {}\n[rs_server]\nport = {}\n[frontend]\nport = {}\n", p.database, p.backend, p.rs_server, p.frontend);
    let a_ports = proto::SitePorts { database: 18009, backend: 18022, rs_server: 19098, frontend: 13100 };
    let b_ports = proto::SitePorts { database: 28009, backend: 28022, rs_server: 29098, frontend: 23100 };
    std::fs::write(a_root.join("stack.toml"), ports_toml(&a_ports)).unwrap();
    std::fs::write(a_root.join("release.json"), r#"{"name":"plant-stack","version":"0.1.50","files":[]}"#).unwrap();
    std::fs::write(b_root.join("stack.default.toml"), ports_toml(&b_ports)).unwrap();
    let registry = registry_bytes(&root);

    let (factory, made) = recording_factory();
    let h = start_with_factory(&root, factory).await;
    let addr = h.local_addr();
    let (pa, pb, pgone) = (via(site_a), via(site_b), via(site_gone));
    let (a_tag, b_tag, gone_tag) = (format!("站点「{site_a}」"), format!("站点「{site_b}」"), format!("站点「{site_gone}」"));

    // 工厂只为文件夹在的两个站点各调一次，按登记的先后；拿到的是站点自己的文件夹和登记的名字
    assert_eq!(*made.lock().unwrap(), vec![SiteSeed { root: a_root.clone(), name: site_a.into() }, SiteSeed { root: b_root.clone(), name: site_b.into() }]);

    // 清单：默认站点第一条，其余按登记的先后；文件夹不在的也列出来，没有端口和服务数
    let list = wait_sites(addr, "三个有后端的站点都采到了状态", |l| l.iter().filter(|s| s.services.is_some()).count() == 3).await;
    let count = |ok: u32| Some(proto::SiteServiceCount { enabled: 4, ok });
    assert_eq!(list.len(), 4, "{list:?}");
    assert_eq!((list[0].name.as_str(), list[0].is_default, list[0].state, list[0].dir.as_str(), list[0].services), (MOCK_SITE, true, SiteState::Configured, "", count(4)));
    // 端口、版本读的是各站点自己的文件；这两个站点的后端起来时服务都停着。这几个名字推出来的文件夹名就是名字本身
    let a = proto::SiteSummary { name: site_a.into(), is_default: false, state: SiteState::Configured, dir: site_a.into(), ports: Some(a_ports), version: "0.1.50".into(), services: count(0), code: "1516".into() };
    let gone = proto::SiteSummary { name: site_gone.into(), is_default: false, state: SiteState::Missing, dir: site_gone.into(), ports: None, version: String::new(), services: None, code: String::new() };
    let b = proto::SiteSummary { name: site_b.into(), is_default: false, state: SiteState::Configured, dir: site_b.into(), ports: Some(b_ports), version: String::new(), services: count(0), code: "1516".into() };
    assert_eq!(list[1..].to_vec(), vec![a, gone, b]);

    // 状态：各站点答各自的工程名、端口和服务；名字不分大小写，默认站点照旧能用它的工程名找到
    let project = |s: &proto::StatusSnapshot| s.project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
    let db_port = |s: &proto::StatusSnapshot| s.service(SvcName::Database).map(|x| x.port).unwrap_or_default();
    let (sd, sa, sb) = (status_at(addr, "/v1").await, status_at(addr, &pa).await, status_at(addr, &pb).await);
    assert_eq!((project(&sd).as_str(), project(&sa).as_str(), project(&sb).as_str()), (MOCK_SITE, site_a, site_b));
    assert_eq!((db_port(&sa), db_port(&sb)), (a_ports.database, b_ports.database));
    assert!(sd.services.iter().all(|s| s.state == SvcState::Ok) && sa.services.iter().chain(&sb.services).all(|s| s.state != SvcState::Ok));
    assert_eq!(project(&status_at(addr, "/v1/sites/yard-b").await), site_b);
    assert_eq!(project(&status_at(addr, &via(MOCK_SITE)).await), MOCK_SITE);

    // 任务：各站点各有一张任务表，各编各的号；一个站点在忙，不挡别的站点
    let a_job = submit(addr, &pa, r#"{"kind":"start","args":{"service":"database"}}"#).await;
    let r = post(addr, &format!("{pa}/jobs"), r#"{"kind":"doctor"}"#).await;
    let e: proto::ErrorBody = r.json();
    assert_eq!((r.status, e.error.as_str(), e.busy_job_id), (409, proto::error_code::BUSY, Some(a_job)), "同一个站点同一时刻只跑一个");
    let b_job = submit(addr, &pb, r#"{"kind":"doctor"}"#).await;
    let d_job = submit(addr, "/v1", r#"{"kind":"doctor"}"#).await;
    assert_eq!((a_job, b_job, d_job), (1, 1, 1), "三张任务表各从 1 编起");
    let a_done = wait_job(addr, &pa, a_job).await;
    assert_eq!((a_done.kind, a_done.state, a_done.exit_code), (JobKindName::Start, JobState::Done, Some(0)), "{a_done:?}");
    wait_job(addr, &pb, b_job).await;
    wait_job(addr, "/v1", d_job).await;
    assert_eq!(jobs_at(addr, &pa).await, vec![(1, JobKindName::Start)]);
    assert_eq!(jobs_at(addr, &pb).await, vec![(1, JobKindName::Doctor)]);
    assert_eq!(jobs_at(addr, "/v1").await, vec![(1, JobKindName::Doctor)]);
    // 任务文件落在各站点自己的文件夹里
    for (who, site_root, kind) in [("默认站点", &root, JobKindName::Doctor), ("站点 A", &a_root, JobKindName::Start), ("站点 B", &b_root, JobKindName::Doctor)] {
        let jobs_dir = site_root.join("run").join("gui").join("jobs");
        let text = std::fs::read_to_string(jobs_dir.join("1.result.json")).unwrap_or_else(|e| panic!("{who} 的任务结果不在它自己的文件夹里：{e}"));
        assert_eq!(serde_json::from_str::<proto::JobInfo>(&text).unwrap().kind, kind, "{who}");
        assert!(jobs_dir.join("1.log").is_file(), "{who}");
    }

    // 日志：站点 A 起数据库的输出在它自己的「任务」日志里，带的是它自己的端口；别的站点的日志里没有
    let a_out: Vec<String> = get(addr, &format!("{pa}/jobs/{a_job}/output?after=0")).await.json::<proto::JobOutput>().lines.into_iter().map(|l| l.text).collect();
    assert!(a_out.iter().any(|l| l.starts_with("up：起 数据库") && l.contains("端口 18009")), "{a_out:?}");
    let a_log = log_lines(addr, &pa, "job").await;
    assert!(a_out.iter().all(|text| a_log.iter().any(|l| &l.text == text)), "{a_log:?}");
    for (who, prefix) in [("站点 B", pb.as_str()), ("默认站点", "/v1")] {
        let other = log_lines(addr, prefix, "job").await;
        assert!(!other.iter().any(|l| l.text.contains("数据库")), "{who} 的「任务」日志里不该有站点 A 的输出：{other:?}");
    }
    assert!(log_lines(addr, &pa, "database").await.iter().any(|l| l.text.contains("SurrealDB")), "站点 A 的数据库起来了，它的服务日志有内容");
    assert!(log_lines(addr, &pb, "database").await.is_empty(), "站点 B 的数据库没起，它的服务日志是空的");

    // 服务状态：站点 A 的数据库起来了，别的站点不受影响；调试接口也只动带着的那个站点
    let list = wait_sites(addr, "站点 A 有一个服务正常", |l| services_of(l, site_a) == Some((4, 1))).await;
    assert_eq!((services_of(&list, site_b), services_of(&list, MOCK_SITE), services_of(&list, site_gone)), (Some((4, 0)), Some((4, 4)), None));
    assert_eq!(post(addr, &format!("{pb}/debug/fixture"), r#"{"fixture":"running_healthy"}"#).await.status, 200);
    let list = wait_sites(addr, "站点 B 的服务都正常", |l| services_of(l, site_b) == Some((4, 4))).await;
    assert_eq!((services_of(&list, site_a), services_of(&list, MOCK_SITE)), (Some((4, 1)), Some((4, 4))));

    // 代理自己的日志只有一份，在默认站点的 agent 来源里；别的站点的事带着站点的名字
    let agent = log_lines(addr, "/v1", "agent").await;
    assert!(has_line(&agent, LogLevel::Info, &[a_tag.as_str(), "起来了：文件夹 sites"]), "{agent:?}");
    assert!(has_line(&agent, LogLevel::Info, &[b_tag.as_str(), "起来了：文件夹 sites"]), "{agent:?}");
    assert!(has_line(&agent, LogLevel::Warn, &[gone_tag.as_str(), "文件夹不在了", "目录丢失"]), "{agent:?}");
    assert!(has_line(&agent, LogLevel::Info, &[a_tag.as_str(), "：任务 1（", "收下"]), "{agent:?}");
    assert!(log_lines(addr, &pa, "agent").await.is_empty(), "别的站点的 agent 来源是空的");

    // 文件夹不在的站点：带着它的名字来是「没有这个站点」，提示里说原因；不替它把文件夹建回来
    let r = get(addr, &format!("{pgone}/status")).await;
    assert_eq!(r.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));
    assert!(r.json::<proto::ErrorBody>().message.contains("文件夹不在了"), "{}", r.body);
    assert_eq!(post(addr, &format!("{pgone}/jobs"), r#"{"kind":"doctor"}"#).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));
    assert!(!gone_root.exists(), "文件夹不在的站点，不替它把文件夹建回来");

    // 升级这一组只对默认站点开放：带着别的站点的名字来一律 501，不悄悄落到默认站点上；不验签就拒，没带签名也不是 403
    for path in ["services/versions", "upgrade/inventory", "upgrade/history"] {
        assert_eq!(get(addr, &format!("{pa}/{path}")).await.outcome(), want(501, proto::error_code::NOT_SUPPORTED), "{path}");
    }
    let r = post(addr, &format!("{pa}/upgrade/nonce"), "").await;
    assert_eq!(r.outcome(), want(501, proto::error_code::NOT_SUPPORTED));
    assert!(r.json::<proto::ErrorBody>().message.contains(site_a), "提示里说是哪个站点：{}", r.body);
    assert_eq!(post(addr, &format!("{pa}/services/rollback"), r#"{"service":"backend"}"#).await.outcome(), want(501, proto::error_code::NOT_SUPPORTED));
    for kind in ["upgrade", "rollback", "upgrade_agent"] {
        let body = format!(r#"{{"kind":"{kind}","confirm":true,"args":{{"upgrade":{{"session":"u20261113-031200-abcd"}}}}}}"#);
        assert_eq!(post(addr, &format!("{pa}/jobs"), &body).await.outcome(), want(501, proto::error_code::NOT_SUPPORTED), "{kind}");
    }
    assert_eq!(jobs_at(addr, &pa).await.len(), 1, "被拒的升级任务不进任务表");
    // 同样的路径带着默认站点的名字来，和不带站点时一样答
    let pd = via(MOCK_SITE);
    for (m, path) in [("GET", "services/versions"), ("GET", "upgrade/inventory"), ("POST", "upgrade/nonce")] {
        let body = (m == "POST").then_some("");
        let plain = call(addr, m, &format!("/v1/{path}"), Some(TOKEN), body).await;
        let named = call(addr, m, &format!("{pd}/{path}"), Some(TOKEN), body).await;
        assert!(plain.status != 501 && named.status == plain.status, "{m} {path}：不带站点 {}，带默认站点的名字 {}", plain.status, named.status);
    }

    // 审计：带着登记的站点来的，记下是哪个站点；默认站点的不带这一项。被拒的升级请求里只读的不记，写的记实际发来的路径
    let rows = audit_rows(&root);
    let a_start = rows.iter().find(|v| v["action"] == "job.start" && v["result"] == "accepted").expect("站点 A 的任务进审计");
    assert_eq!((audit_site(a_start), a_start["job_id"].as_u64()), (Some(site_a), Some(1)));
    assert!(rows.iter().any(|v| v["action"] == "job.doctor" && v["result"] == "busy" && audit_site(v) == Some(site_a)), "站点 A 在忙时被拒的那一次");
    assert!(rows.iter().any(|v| v["action"] == "job.doctor" && v["result"] == "accepted" && audit_site(v) == Some(site_b)), "站点 B 的任务");
    assert!(rows.iter().any(|v| v["action"] == "job.doctor" && v["result"] == "accepted" && audit_site(v).is_none()), "默认站点的任务不带 site");
    let refused: Vec<&serde_json::Value> = rows.iter().filter(|v| v["action"] == "site.default_only").collect();
    assert!(refused.iter().all(|v| v["result"] == "not_supported" && audit_site(v) == Some(site_a)), "{refused:?}");
    let refused_paths: Vec<String> = refused.iter().map(|v| v["args"]["path"].as_str().unwrap_or_default().to_string()).collect();
    assert_eq!(refused_paths, vec![format!("{pa}/upgrade/nonce"), format!("{pa}/services/rollback")]);
    for kind in ["upgrade", "rollback", "upgrade_agent"] {
        let action = format!("job.{kind}");
        assert!(rows.iter().any(|v| v["action"] == action.as_str() && v["result"] == "not_supported" && audit_site(v) == Some(site_a)), "{kind}");
    }

    // info：带着站点来，说的是那个站点；升级那几项能力只对默认站点报。多站点这一项说的是代理，带着哪个站点来问都报
    let plain: proto::AgentInfo = get(addr, "/v1/info").await.json();
    let at_a: proto::AgentInfo = get(addr, &format!("{pa}/info")).await.json();
    assert_eq!((&at_a.instance, at_a.mock, at_a.root.as_str()), (&plain.instance, true, a_root.display().to_string().as_str()));
    let default_only = ["services.versions", "services.push", proto::CAP_UPGRADE, proto::CAP_UPGRADE_SKIP_INSTALLED, proto::CAP_BROKER];
    assert!(default_only.iter().all(|cap| plain.caps.iter().any(|c| c.as_str() == *cap)), "{:?}", plain.caps);
    let kept: Vec<String> = plain.caps.iter().filter(|c| !default_only.contains(&c.as_str())).cloned().collect();
    assert_eq!(at_a.caps, kept, "别的能力和默认站点一样（都是模拟后端）");
    assert!(plain.caps.iter().any(|c| c == proto::CAP_SITES) && at_a.caps.iter().any(|c| c == proto::CAP_SITES));
    // 守护每个站点各一份：哪个站点都报能力；带着站点 A 关掉开关，默认站点的不跟着变
    assert!(at_a.caps.iter().any(|c| c == proto::CAP_WATCHDOG), "{:?}", at_a.caps);
    let r = call(addr, "PUT", &format!("{pa}/watchdog"), Some(TOKEN), Some(r#"{"enabled":false}"#)).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(!get(addr, &format!("{pa}/watchdog")).await.json::<proto::WatchdogResponse>().view.enabled);
    assert!(get(addr, "/v1/watchdog").await.json::<proto::WatchdogResponse>().view.enabled, "默认站点的开关不跟着变");

    // 关掉再起（同一个根）：各站点读回自己的任务和任务输出，编号各自接着编；登记表还是一个字节不动
    h.shutdown().await;
    let (factory, made) = recording_factory();
    let h = start_with_factory(&root, factory).await;
    let addr = h.local_addr();
    assert_eq!(made.lock().unwrap().len(), 2);
    assert_eq!(jobs_at(addr, &pa).await, vec![(1, JobKindName::Start)]);
    assert_eq!(jobs_at(addr, &pb).await, vec![(1, JobKindName::Doctor)]);
    assert_eq!(jobs_at(addr, "/v1").await, vec![(1, JobKindName::Doctor)]);
    let restored: Vec<String> = log_lines(addr, &pa, "job").await.into_iter().take(a_out.len()).map(|l| l.text).collect();
    assert_eq!(restored, a_out, "站点 A 重起前的任务输出放回了它自己的「任务」日志");
    assert_eq!((submit(addr, &pa, r#"{"kind":"doctor"}"#).await, submit(addr, &pb, r#"{"kind":"doctor"}"#).await), (2, 2), "编号各自接着编");
    let agent = log_lines(addr, "/v1", "agent").await;
    for tag in [&a_tag, &b_tag] {
        assert!(has_line(&agent, LogLevel::Info, &[tag.as_str(), "读回 1 个任务，下一个编号 2"]), "{tag}：{agent:?}");
    }
    assert!(!gone_root.exists());
    assert_eq!(registry_bytes(&root), registry, "登记表一个字节不动");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 登记表读不懂（这里是格式版本比代理认得的新）：这次只当这台机器只有安装根一个站点，记一条错误；
/// 文件原样留着，不当成空表去覆盖；工厂不调，登记着的那个站点的文件夹里什么都不写。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_registry_leaves_only_the_default_site() {
    let root = temp_root("bad-registry");
    let name = "Yard-B";
    let folder = add_site(&root, name, true);
    let text = format!("version = 99\n\n[[site]]\nname = '{name}'\ndir = '{name}'\n");
    std::fs::write(sites::registry_path(&root), &text).unwrap();
    let (factory, made) = recording_factory();
    let h = start_with_factory(&root, factory).await;
    let addr = h.local_addr();

    let list = site_list(addr).await;
    assert_eq!(list.iter().map(|s| (s.name.as_str(), s.is_default)).collect::<Vec<_>>(), vec![(MOCK_SITE, true)]);
    assert!(made.lock().unwrap().is_empty(), "工厂不该被调：{:?}", made.lock().unwrap());
    assert_eq!(get(addr, &format!("{}/status", via(name))).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));
    let agent = log_lines(addr, "/v1", "agent").await;
    assert!(has_line(&agent, LogLevel::Error, &["站点登记表", "格式版本是 99", "登记表没有动"]), "{agent:?}");
    assert_eq!(registry_bytes(&root), text.as_bytes(), "读不懂的登记表原样留着");
    assert!(!folder.join("run").exists(), "没建起来的站点，文件夹里什么都不写");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 登记表里有站点，但起代理时没带后端工厂：只管安装根这一个站点，记一条警告；登记表和那个站点的文件夹都不动。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_factory_registered_sites_are_left_alone() {
    let root = temp_root("registry-no-factory");
    let name = "Yard-B";
    let folder = add_site(&root, name, true);
    let registry = registry_bytes(&root);
    let h = start_mock(&root, FixtureName::RunningHealthy).await;
    let addr = h.local_addr();
    assert!(!h.multi_site());

    let list = site_list(addr).await;
    assert_eq!(list.iter().map(|s| (s.name.as_str(), s.is_default)).collect::<Vec<_>>(), vec![(MOCK_SITE, true)]);
    assert_eq!(get(addr, &format!("{}/status", via(name))).await.outcome(), want(404, proto::site_error_code::SITE_NOT_FOUND));
    let agent = log_lines(addr, "/v1", "agent").await;
    assert!(has_line(&agent, LogLevel::Warn, &["登记表里有 1 个站点", "没带后端工厂"]), "{agent:?}");
    assert_eq!(registry_bytes(&root), registry, "登记表一个字节不动");
    assert!(!folder.join("run").exists(), "没建起来的站点，文件夹里什么都不写");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
