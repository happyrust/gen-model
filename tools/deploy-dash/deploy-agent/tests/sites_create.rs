//! 新建站点（规范 042，协议 6.12）：起一个真的代理，用最小的 tokio 客户端打 `POST /v1/sites` 和
//! `GET /v1/sites/new-defaults`，再照磁盘上每个文件的哈希对一遍。
//!
//! - 建得出第二个站点：它有自己的后端、任务和日志，能自己启停；默认站点的文件一个字节没变，
//!   新写的只有新站点自己的文件夹和站点登记表。
//! - 被拒绝的请求什么都不写：重名、工程代号被占、撞端口、名字不合法、参数不对、文件夹已经在、路径过长、
//!   没有 `release.json`、有别的任务在跑。
//! - 拷到一半取消、拷到一半出错：清理之后只少了这一次新建的文件夹。
//! - 代理起来时收拾上一次没走完的新建。
//!
//! 另外两种拒绝不在这里：「磁盘不够」在 `sites.rs` 的单元测试里（真的磁盘造不出这个情况），
//! 「正在升级」在 `server.rs` 的单元测试里。
//!
//! 令牌和数据库的登录信息一律是明显的假值。

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deploy_agent::backend::{AgentBackend, BackendFactory, SiteSeed};
use deploy_agent::http::percent_encode;
use deploy_agent::mock::{self, MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName, JobKindName, JobState, LogLevel, NoticeKind, SiteState};
use deploy_agent::sites;
use deploy_agent::token::{self, Token};
use deploy_agent::{AgentConfig, AgentHandle, start_agent_with_factory, upgrade_store};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "fake-token-for-tests-0123456789";
/// 模拟后端配置好之后的工程名、工程代号和端口：默认站点现在用着的。
const MOCK_SITE: &str = "AvevaMarineSample";
const MOCK_CODE: &str = "1516";
const MOCK_PORTS: [u16; 4] = [5391, 5392, 5393, 5394];
/// 发布包带的缺省配置里的那组端口。默认站点自己的配置没写端口，按这一组算。
const PACKAGED_PORTS: [u16; 4] = [8009, 8022, 9098, 3100];
/// 只有默认站点时，建议给新站点的那组端口：缺省那组整组往后挪一步。
const FIRST_FREE_PORTS: [u16; 4] = [8109, 8122, 9198, 3200];
/// 安装根那份程序的版本。
const VERSION: &str = "0.1.49";
/// 数据库登录信息的假值：一个写在默认站点的配置里，一个随新建请求给新站点。
/// 故意不带日志隐去规则认得的词：不然漏进日志的那一行会被整行换掉，测不出来。
const DEFAULT_DB_WORD: &str = "fake-db-word-of-default-site-0001";
const NEW_DB_WORD: &str = "fake-db-word-of-new-site-0002";

// ───────────────────────── 最小客户端 ─────────────────────────

struct Resp {
    status: u16,
    body: String,
}

impl Resp {
    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("应答认不出（{e}）：{} {}", self.status, self.body))
    }
    /// 状态码和错误码。
    fn outcome(&self) -> (u16, String) {
        (self.status, self.json::<proto::ErrorBody>().error)
    }
}

fn want(status: u16, code: &str) -> (u16, String) {
    (status, code.to_string())
}

/// 带着令牌发一个请求。路径原样写进请求行。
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

// ───────────────────────── 起代理 ─────────────────────────

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-sites-create-it-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn test_config(root: &Path) -> AgentConfig {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.unauthorized_delay = Duration::from_millis(80);
    cfg.long_poll_max = Duration::from_secs(2);
    token::write(&cfg.token_path(), &Token::from_text(TOKEN), false).unwrap();
    cfg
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
/// 等到默认站点四个服务都正常才返回：这时它现在的工程名、工程代号、端口都算占着了。
async fn start_with_factory(root: &Path, factory: BackendFactory) -> AgentHandle {
    let backend = MockBackend::new(MockOptions { start: FixtureName::RunningHealthy, ..Default::default() });
    let h = start_agent_with_factory(test_config(root), Box::new(backend), factory).await.unwrap();
    wait_ready(h.local_addr()).await;
    wait_sites(h.local_addr(), "默认站点四个服务都正常", |l| services_of(l, MOCK_SITE) == Some((4, 4))).await;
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

/// 清单里除默认站点外都采到了状态，一共 `count` 个站点。
fn all_seen(list: &[proto::SiteSummary], count: usize) -> bool {
    list.len() == count && list.iter().all(|s| s.services.is_some())
}

/// 一张任务表里的任务（新的在前）：编号和种类。`prefix` 是 `/v1`，或者带站点的 `/v1/sites/<名字>`（下面几个辅助同）。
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

async fn job_at(addr: SocketAddr, prefix: &str, id: u64) -> proto::JobInfo {
    let r = get(addr, &format!("{prefix}/jobs/{id}")).await;
    assert_eq!(r.status, 200, "{prefix}：{}", r.body);
    r.json::<proto::JobDetail>().job
}

/// 反复取一个任务，直到它不再是排队或在跑，最多等 20 秒。
async fn wait_job(addr: SocketAddr, prefix: &str, id: u64) -> proto::JobInfo {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let job = job_at(addr, prefix, id).await;
        if !job.state.is_active() {
            return job;
        }
        assert!(Instant::now() < deadline, "20 秒内任务没结束：{job:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// 一个任务到现在为止的全部输出。
async fn job_output(addr: SocketAddr, prefix: &str, id: u64) -> Vec<String> {
    let r = get(addr, &format!("{prefix}/jobs/{id}/output?after=0")).await;
    assert_eq!(r.status, 200, "{prefix}：{}", r.body);
    r.json::<proto::JobOutput>().lines.into_iter().map(|l| l.text).collect()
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

/// 默认站点上的通知里标题是这个的那一条。
async fn notice_titled(addr: SocketAddr, title: &str) -> proto::Notice {
    let r = get(addr, "/v1/notices?after=0").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let all = r.json::<proto::NoticesResponse>().notices;
    all.iter().find(|n| n.title == title).cloned().unwrap_or_else(|| panic!("没有标题是「{title}」的通知：{all:?}"))
}

/// 审计里的每一行。还没有审计文件就是空的。
fn audit_rows(root: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap_or_default();
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// 审计里新建站点（`site.create`）的那几行，按先后。
fn site_create_rows(root: &Path) -> Vec<serde_json::Value> {
    audit_rows(root).into_iter().filter(|r| r["action"] == "site.create").collect()
}

/// 审计的一行是带着哪个登记的站点来的；没有 `site` 字段是 `None`。
fn audit_site(row: &serde_json::Value) -> Option<&str> {
    row.get("site").and_then(|s| s.as_str())
}

// ───────────────────────── 安装根的夹具 ─────────────────────────

/// 包里带的缺省配置（裁短的）：路径都是相对的，端口是缺省那组。
const PACKAGED_CONFIG: &str = r#"[stack]
name = "plant-stack"
root = "."

[project]
e3d_root = ""   # E3D 工程所在的文件夹
name = ""
code = 0
e3d_version = "2.1"
mdb = "ALL"

[database]
port = 8009
host = "127.0.0.1"

[backend]
port = 8022

[rs_server]
enabled = true
port = 9098

[frontend]
enabled = true
port = 3100

[listen]
loopback_only = false
"#;

/// 发布清单里列的文件：有比一块（1 MiB）大的，有在子文件夹里的，有路径带中文和空格的。
const PACKAGED_FILES: [&str; 5] = ["stack.ps1", "stack.default.toml", "bin/aios-database.exe", "bin/web/index.html", "docs/说明 一.txt"];

fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(root.to_path_buf(), |path, seg| path.join(seg))
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let path = join(root, rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// 清单里另外加的小文件：用来把拷贝拖长。
fn extra_file(i: usize) -> String {
    format!("bin/extra/part-{i:04}.bin")
}

/// 照 `listed` 写一份 `release.json`：哈希和大小按磁盘上现在的算，所以列的文件这时都得在。
fn write_release(root: &Path, listed: &[String]) {
    let files: Vec<serde_json::Value> = listed
        .iter()
        .map(|rel| {
            let path = join(root, rel);
            json!({ "path": rel, "bytes": std::fs::metadata(&path).unwrap().len(), "sha256": upgrade_store::file_sha256(&path).unwrap() })
        })
        .collect();
    let release = json!({ "name": "plant-stack", "version": VERSION, "files": files });
    std::fs::write(root.join("release.json"), serde_json::to_vec_pretty(&release).unwrap()).unwrap();
}

/// 把 `root` 装成发布包装出来的安装根：清单里的程序文件（另加 `extra` 个小文件）和 `release.json`，
/// 再加上默认站点自己的东西（配置、数据、后端配置、日志、运行记录），后面这些不在清单里。
/// 默认站点的配置里有工程名、工程代号和数据库的登录信息，没写端口。
fn package_into(root: &Path, extra: usize) {
    for rel in PACKAGED_FILES {
        let bytes = match rel {
            "stack.default.toml" => PACKAGED_CONFIG.as_bytes().to_vec(),
            "bin/aios-database.exe" => (0..(1usize << 20) + 17).map(|i| (i % 251) as u8).collect(),
            other => format!("内容：{other}\n").into_bytes(),
        };
        put(root, rel, &bytes);
    }
    for i in 0..extra {
        put(root, &extra_file(i), format!("第 {i} 块\n").as_bytes());
    }
    let listed: Vec<String> = PACKAGED_FILES.iter().map(|rel| rel.to_string()).chain((0..extra).map(extra_file)).collect();
    write_release(root, &listed);
    put(root, "stack.toml", format!("[project]\nname = \"{MOCK_SITE}\"\ncode = {MOCK_CODE}\n[database]\npassword = \"{DEFAULT_DB_WORD}\"\n").as_bytes());
    put(root, "data/db/000001.sst", b"default site data");
    put(root, "work/backend/DbOption.toml", b"mdb_name = \"ALL\"\n");
    put(root, "logs/stack/stack.log", b"default site log\n");
    put(root, "run/pids.json", b"{}");
}

/// 代理自己的运行目录（令牌、默认站点的任务记录）和日志目录（审计、代理日志）：代理一直在写，对比磁盘时不看。
const AGENT_DIRS: [&str; 2] = ["logs/gui", "run/gui"];

/// 根下面每个文件夹、每个文件的哈希；`skip` 里列的（相对路径，用 `/` 分隔）连同它下面的都不看。
/// 两次的结果一样，就是磁盘上没有新增、改动、少掉任何东西。
fn snapshot_skipping(root: &Path, skip: &[&str]) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, skip: &[&str], out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            if skip.contains(&rel.as_str()) {
                continue;
            }
            if path.is_dir() {
                walk(base, &path, skip, out);
                out.insert(format!("{rel}/"), String::new());
            } else {
                out.insert(rel, upgrade_store::file_sha256(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, skip, &mut out);
    out
}

/// 代理自己的两个目录之外的全部。
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    snapshot_skipping(root, &AGENT_DIRS)
}

/// 两份快照要一样；不一样时只说差在哪。
fn assert_unchanged(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>, what: &str) {
    let added: Vec<&String> = after.keys().filter(|path| !before.contains_key(*path)).collect();
    let removed: Vec<&String> = before.keys().filter(|path| !after.contains_key(*path)).collect();
    let changed: Vec<&String> = before.iter().filter(|(path, hash)| after.get(*path).is_some_and(|now| now != *hash)).map(|(path, _)| path).collect();
    assert!(added.is_empty() && removed.is_empty() && changed.is_empty(), "{what}，磁盘上不该有变化：多了 {added:?}，少了 {removed:?}，变了 {changed:?}");
}

/// 根下面内容里带着 `needle` 的文件（连代理自己的目录一起找），按路径排好。
fn files_containing(root: &Path, needle: &str) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, needle: &[u8], out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(base, &path, needle, out);
            } else if std::fs::read(&path).unwrap().windows(needle.len()).any(|w| w == needle) {
                out.push(path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, needle.as_bytes(), &mut out);
    out.sort();
    out
}

// ───────────────────────── 新建请求 ─────────────────────────

fn site_ports(p: [u16; 4]) -> proto::SitePorts {
    proto::SitePorts { database: p[0], backend: p[1], rs_server: p[2], frontend: p[3] }
}

/// 一份过得了校验的新建请求。`name` 是工程名，也就是新站点的名字。
fn site_body(name: &str, code: &str, ports: [u16; 4]) -> serde_json::Value {
    json!({
        "project": { "e3d_root": "D:/e3d/样例", "name": name, "dir": "", "code": code, "mdb": "ALL", "e3d_version": "2.1" },
        "services": { "database": ports[0], "backend": ports[1], "rs_server": ports[2], "frontend": ports[3] },
    })
}

/// 同一份请求换掉一项。`pointer` 是 JSON 指针，如 `/project/name`。
fn with(base: &serde_json::Value, pointer: &str, value: serde_json::Value) -> serde_json::Value {
    let mut body = base.clone();
    *body.pointer_mut(pointer).unwrap_or_else(|| panic!("请求里没有 {pointer}")) = value;
    body
}

/// 提交新建请求。`check_only` 为真时只校验。
async fn post_site(addr: SocketAddr, body: &serde_json::Value, check_only: bool) -> Resp {
    let mut body = body.clone();
    body["check_only"] = json!(check_only);
    post(addr, proto::paths::SITES, &body.to_string()).await
}

/// 新建一个站点并等它建完，要成功。返回新建任务。
async fn create_site(addr: SocketAddr, body: &serde_json::Value) -> proto::JobInfo {
    let r = post_site(addr, body, false).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let accepted: proto::SiteCreateAccepted = r.json();
    let done = wait_job(addr, "/v1", accepted.job_id).await;
    assert_eq!((done.kind, done.state, done.exit_code), (JobKindName::CreateSite, JobState::Done, Some(0)), "{done:?}");
    done
}

// ───────────────────────── 测试 ─────────────────────────

/// 建出第二个站点，它能自己启停；默认站点的文件一个没变，新写的只有新站点自己的文件夹和登记表。
/// 新站点的数据库登录信息只进它自己的配置文件：任务记录、任务输出、审计、日志、通知和各个应答里都没有；
/// 默认站点的那一份也没有被带过去。关掉再起，新站点照登记表回来，各站点读回各自的任务。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_site_is_created_and_runs_on_its_own() {
    let root = temp_root("create");
    package_into(&root, 0);
    let (factory, made) = recording_factory();
    let h = start_with_factory(&root, factory).await;
    let addr = h.local_addr();
    let before = snapshot(&root);
    let (site, code, ports, note) = ("乙站", "2002", FIRST_FREE_PORTS, "检查点 D");
    let b_root = sites::site_root(&root, site);
    let pb = via(site);
    let own = format!("sites/{site}/");
    let mut answers: Vec<(String, String)> = Vec::new();

    // 能力清单报多站点。向导的缺省值：端口是照占用表算出来的一组，其余取自发布包里的缺省配置
    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    assert!(info.caps.iter().any(|c| c == proto::CAP_SITES), "{:?}", info.caps);
    let r = get(addr, proto::paths::SITES_NEW_DEFAULTS).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let defaults: proto::NewSiteDefaults = r.json();
    assert!(defaults.can_create && defaults.reason.is_empty() && defaults.message.is_empty(), "{defaults:?}");
    assert_eq!(defaults.ports, Some(site_ports(FIRST_FREE_PORTS)), "默认站点配置里的端口（缺省那组）和它现在用着的都算占着");
    assert_eq!((defaults.version.as_str(), defaults.e3d_version.as_str(), defaults.mdb.as_str(), defaults.loopback_only), (VERSION, "2.1", "ALL", false));
    assert!(defaults.disk_needed_bytes > sites::NEW_SITE_DISK_MARGIN, "要的空间是一份程序加余量：{defaults:?}");
    answers.push((proto::paths::SITES_NEW_DEFAULTS.to_string(), r.body));

    let mut body = site_body(site, code, ports);
    body["services"]["database_user"] = json!("plant");
    body["services"]["database_password"] = json!(NEW_DB_WORD);
    body["start"] = json!(true);
    body["note"] = json!(note);

    // 只校验：过了回 200，什么都没建，不进审计，也没有任务
    let r = post_site(addr, &body, true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let checked: proto::SiteCreateChecked = r.json();
    assert_eq!((checked.site.as_str(), checked.dir.as_str(), checked.disk_needed_bytes), (site, site, defaults.disk_needed_bytes));
    answers.push(("只校验的 POST /v1/sites".to_string(), r.body));
    assert_unchanged(&before, &snapshot(&root), "只校验之后");
    assert!(site_create_rows(&root).is_empty() && jobs_at(addr, "/v1").await.is_empty(), "只校验不进审计、不建任务");

    // 真的提交：收成一个任务，记在默认站点的任务表里
    let r = post_site(addr, &body, false).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let accepted: proto::SiteCreateAccepted = r.json();
    assert_eq!((accepted.job_id, accepted.job.kind, accepted.site.as_str(), accepted.dir.as_str()), (1, JobKindName::CreateSite, site, site));
    answers.push(("POST /v1/sites".to_string(), r.body));
    let done = wait_job(addr, "/v1", 1).await;
    assert_eq!((done.kind, done.state, done.exit_code), (JobKindName::CreateSite, JobState::Done, Some(0)), "{done:?}");
    assert!(done.message.contains("建好了") && done.message.contains("启动任务已经提交给它"), "{done:?}");
    assert_eq!(done.label, format!("新建站点「{site}」"));
    let asked = done.args.project.clone().expect("任务参数里带着工程参数");
    assert_eq!((asked.name.as_str(), asked.code.as_str()), (site, code));
    // 工厂为新站点调了一次：拿到的是它自己的文件夹和名字
    assert_eq!(*made.lock().unwrap(), vec![SiteSeed { root: b_root.clone(), name: site.into() }]);

    // 启动任务是替发起人提交给新站点的：记在新站点自己的任务表里，发起人和备注是新建请求的
    let up = wait_job(addr, &pb, 1).await;
    assert_eq!((up.kind, up.state, up.exit_code), (JobKindName::Up, JobState::Done, Some(0)), "{up:?}");
    assert_eq!((up.by.as_str(), up.note.as_str()), (done.by.as_str(), note));
    assert_eq!(jobs_at(addr, &pb).await, vec![(1, JobKindName::Up)]);
    assert_eq!(jobs_at(addr, "/v1").await, vec![(1, JobKindName::CreateSite)]);
    let up_out = job_output(addr, &pb, 1).await;
    assert!(up_out.iter().any(|l| l.starts_with("up：起 数据库") && l.contains(&format!("端口 {}", ports[0]))), "起的是它自己的端口：{up_out:?}");

    // 清单：默认站点第一条，新站点第二条。端口、版本读的是新站点自己的文件；它四个服务都起来了，默认站点照旧
    let list = wait_sites(addr, "新站点四个服务都正常", |l| services_of(l, site) == Some((4, 4))).await;
    let count = |ok: u32| Some(proto::SiteServiceCount { enabled: 4, ok });
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!((list[0].name.as_str(), list[0].is_default, list[0].services), (MOCK_SITE, true, count(4)));
    let listed = proto::SiteSummary { name: site.into(), is_default: false, state: SiteState::Configured, dir: site.into(), ports: Some(site_ports(ports)), version: VERSION.into(), services: count(4), code: "1516".into() };
    assert_eq!(list[1], listed);

    // 停新站点：只停它自己的
    let down = submit(addr, &pb, r#"{"kind":"down","confirm":true}"#).await;
    let down_done = wait_job(addr, &pb, down).await;
    assert_eq!((down_done.kind, down_done.state, down_done.exit_code), (JobKindName::Down, JobState::Done, Some(0)), "{down_done:?}");
    let list = wait_sites(addr, "新站点的服务都停了", |l| services_of(l, site) == Some((4, 0))).await;
    assert_eq!(services_of(&list, MOCK_SITE), Some((4, 4)), "停一个站点不动别的站点");

    // 磁盘：新写的只有新站点自己的文件夹和登记表，别的一个字节没变（新站点自己的任务记录在它的 run 下面，另看）
    let own_run = format!("{own}run");
    let after = snapshot_skipping(&root, &[AGENT_DIRS[0], AGENT_DIRS[1], own_run.as_str()]);
    let outside: BTreeMap<String, String> = after.iter().filter(|(path, _)| !path.starts_with(own.as_str()) && path.as_str() != "sites/" && path.as_str() != "sites/sites.toml").map(|(path, hash)| (path.clone(), hash.clone())).collect();
    assert_unchanged(&before, &outside, "新建、启动、停止一个站点之后，别处");
    assert!(after.contains_key("sites/sites.toml"), "登记表在 sites 下面");
    // 新站点的文件夹里正好是：清单里的文件、release.json、它自己的配置。「正在创建」的标记已经去掉
    let inside: Vec<&str> = after.keys().filter_map(|path| path.strip_prefix(own.as_str())).filter(|rest| !rest.is_empty()).collect();
    assert_eq!(inside, ["bin/", "bin/aios-database.exe", "bin/web/", "bin/web/index.html", "docs/", "docs/说明 一.txt", "release.json", "stack.default.toml", "stack.ps1", "stack.toml"]);
    for rel in PACKAGED_FILES.into_iter().chain(["release.json"]) {
        assert_eq!(after[&format!("{own}{rel}")], before[rel], "{rel} 拷过去之后要和安装根里的一样");
    }
    assert!(b_root.join("run").join("gui").join("jobs").join("1.result.json").is_file(), "新站点的任务记录在它自己的文件夹里");

    // 新站点自己的配置：名字、工程代号、端口是请求里的；默认站点配置里的端口、它现在用着的端口、代理的端口进了受保护名单
    let claim = sites::read_claim(&b_root, false);
    assert_eq!((claim.name.as_str(), claim.is_default, claim.code.as_str(), claim.ports), (site, false, code, ports));
    let mut protect: Vec<u16> = PACKAGED_PORTS.into_iter().chain(MOCK_PORTS).chain([addr.port()]).collect();
    protect.sort_unstable();
    let mut listed_protect = claim.protect_ports.clone();
    listed_protect.sort_unstable();
    assert_eq!(listed_protect, protect);
    let config: toml::Table = std::fs::read_to_string(b_root.join("stack.toml")).unwrap().parse().unwrap();
    assert_eq!(config["stack"]["name"].as_str(), Some(site), "入口在状态里报的名字写的是这个站点自己的");
    assert_eq!(config["database"]["user"].as_str(), Some("plant"));

    // 数据库的登录信息：新站点的只在它自己的配置里；默认站点的还只在默认站点的配置里，没有被带过去
    assert_eq!(files_containing(&root, NEW_DB_WORD), [format!("{own}stack.toml")]);
    assert_eq!(files_containing(&root, DEFAULT_DB_WORD), ["stack.toml"]);
    // 哪个应答里都没有
    for path in ["/v1/jobs", "/v1/jobs/1", "/v1/jobs/1/output?after=0", "/v1/notices?after=0", "/v1/logs?source=agent&after=0&max=5000", "/v1/logs?source=job&after=0&max=5000", "/v1/status", "/v1/sites", "/v1/config"] {
        let r = get(addr, path).await;
        assert_eq!(r.status, 200, "{path}：{}", r.body);
        answers.push((path.to_string(), r.body));
    }
    for rest in ["/status", "/config", "/jobs", "/jobs/1", "/jobs/1/output?after=0", "/logs?source=job&after=0&max=5000"] {
        let path = format!("{pb}{rest}");
        let r = get(addr, &path).await;
        assert_eq!(r.status, 200, "{path}：{}", r.body);
        answers.push((path, r.body));
    }
    for (what, answer) in &answers {
        assert!(!answer.contains(NEW_DB_WORD) && !answer.contains(DEFAULT_DB_WORD), "{what} 的应答里带着数据库的登录信息");
    }

    // 新建任务的输出里是这几步；结束时在默认站点上发了一条通知，代理日志里有收下、站点起来、结束三行
    let out = job_output(addr, "/v1", 1).await;
    let listening = format!("建好了，端口：数据库 {}", ports[0]);
    for part in ["要拷 6 个文件", "程序拷完了：6 个文件", "配置已生成，只写在新站点自己的文件夹里", "已登记到 sites\\sites.toml", listening.as_str()] {
        assert!(out.iter().any(|l| l.contains(part)), "新建任务的输出里没有「{part}」：{out:?}");
    }
    let notice = notice_titled(addr, "站点已建好").await;
    assert_eq!((notice.kind, notice.message.as_str()), (NoticeKind::Success, done.message.as_str()));
    let agent_log = log_lines(addr, "/v1", "agent").await;
    for part in [format!("任务 1（新建站点「{site}」）收下"), format!("站点「{site}」起来了：文件夹 sites\\{site}"), format!("任务 1 结束：站点「{site}」建好了")] {
        assert!(has_line(&agent_log, LogLevel::Info, &[part.as_str()]), "代理日志里没有「{part}」：{agent_log:?}");
    }

    // 审计：新建记一行，不带站点（任务在默认站点的任务表里），里面只说给没给口令；替发起人提交的启动记在新站点名下
    let created = site_create_rows(&root);
    assert_eq!(created.len(), 1, "只校验的那一次不进审计：{created:?}");
    let row = &created[0];
    assert_eq!((row["result"].as_str(), row["job_id"].as_u64(), audit_site(row)), (Some("accepted"), Some(1), None), "{row}");
    let args = &row["args"];
    assert_eq!(
        (args["name"].as_str(), args["dir"].as_str(), args["database_user"].as_str(), args["database_password_updated"].as_bool(), args["start"].as_bool(), args["note"].as_str()),
        (Some(site), Some(site), Some("plant"), Some(true), Some(true), Some(note)),
        "{row}"
    );
    let rows = audit_rows(&root);
    let started = rows.iter().find(|r| r["action"] == "job.up").expect("替发起人提交的启动也进审计");
    assert_eq!((started["result"].as_str(), started["job_id"].as_u64(), audit_site(started)), (Some("accepted"), Some(1), Some(site)), "{started}");

    // 关掉再起：照登记表把新站点建起来，各站点读回各自的任务；没有要收拾的半成品
    h.shutdown().await;
    let (factory, made) = recording_factory();
    let h = start_with_factory(&root, factory).await;
    let addr = h.local_addr();
    assert_eq!(*made.lock().unwrap(), vec![SiteSeed { root: b_root.clone(), name: site.into() }]);
    let list = wait_sites(addr, "两个站点都采到了状态", |l| all_seen(l, 2)).await;
    assert_eq!((list[0].name.as_str(), list[1].name.as_str(), list[1].state, list[1].version.as_str()), (MOCK_SITE, site, SiteState::Configured, VERSION));
    assert_eq!(jobs_at(addr, &pb).await, vec![(2, JobKindName::Down), (1, JobKindName::Up)]);
    assert_eq!(jobs_at(addr, "/v1").await, vec![(1, JobKindName::CreateSite)]);
    assert!(!log_lines(addr, "/v1", "agent").await.iter().any(|l| l.text.contains("上一次新建站点")), "没有半成品要收拾");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 被拒绝的新建请求什么都不写：重名、工程代号被占、撞端口、名字不合法、参数不对、文件夹已经在、有别的任务在跑、请求体读不懂。
/// 每一种都试两遍（只校验、真的提交），回的状态和错误码一样。之后磁盘、登记表、站点清单、任务表都和之前一样；
/// 真的提交的那几次各进一行审计，只校验的不进。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refused_requests_leave_the_disk_as_it_was() {
    let root = temp_root("refuse");
    package_into(&root, 0);
    let h = start_with_factory(&root, mock::backend_factory()).await;
    let addr = h.local_addr();

    // 先有一个站点 A，再放一个没登记的文件夹
    let a_ports: [u16; 4] = [18109, 18122, 19198, 13200];
    create_site(addr, &site_body("Yard-A", "2001", a_ports)).await;
    put(&root, "sites/Yard-C/留着.txt", "不是代理建的文件夹\n".as_bytes());
    wait_sites(addr, "两个站点都采到了状态", |l| all_seen(l, 2)).await;
    let before = snapshot(&root);
    let registry = std::fs::read(sites::registry_path(&root)).unwrap();
    let names_before: Vec<String> = site_list(addr).await.into_iter().map(|s| s.name).collect();
    let audited_before = site_create_rows(&root).len();

    // 底子：一份过得了校验的请求。下面每一种只换掉其中一项
    let ok = site_body("Yard-B", "2002", [18209, 18222, 19298, 13300]);
    let r = post_site(addr, &ok, true).await;
    assert_eq!(r.status, 200, "底子本身要过得了校验：{}", r.body);
    let cases: Vec<(&str, serde_json::Value, (u16, &str))> = vec![
        ("和站点 A 重名（不分大小写，前后的空格不算）", with(&ok, "/project/name", json!("  yard-a ")), (409, "site_exists")),
        ("和默认站点重名", with(&ok, "/project/name", json!("avevamarinesample")), (409, "site_exists")),
        ("工程代号和站点 A 的是同一个数", with(&ok, "/project/code", json!("02001")), (409, "site_code_taken")),
        ("工程代号是默认站点的", with(&ok, "/project/code", json!(MOCK_CODE)), (409, "site_code_taken")),
        ("后端端口撞了站点 A 的数据库端口", with(&ok, "/services/backend", json!(a_ports[0])), (409, "site_port_conflict")),
        ("数据库端口撞了默认站点现在用着的", with(&ok, "/services/database", json!(MOCK_PORTS[0])), (409, "site_port_conflict")),
        ("前端端口撞了默认站点配置里的（缺省那组）", with(&ok, "/services/frontend", json!(PACKAGED_PORTS[3])), (409, "site_port_conflict")),
        ("端口撞了代理自己在听的", with(&ok, "/services/rs_server", json!(addr.port())), (409, "site_port_conflict")),
        ("名字里有斜杠", with(&ok, "/project/name", json!("a/b")), (400, "site_name_invalid")),
        ("名字是空的", with(&ok, "/project/name", json!("   ")), (400, "site_name_invalid")),
        ("名字太长", with(&ok, "/project/name", json!("长".repeat(sites::MAX_NAME_CHARS + 1))), (400, "site_name_invalid")),
        ("端口是 0", with(&ok, "/services/database", json!(0)), (400, "bad_request")),
        ("两个服务用同一个端口", with(&ok, "/services/backend", json!(18209)), (400, "bad_request")),
        ("没填 E3D 工程根目录", with(&ok, "/project/e3d_root", json!("")), (400, "bad_request")),
        ("没填工程代号", with(&ok, "/project/code", json!("")), (400, "bad_request")),
        ("工程代号不是数", with(&ok, "/project/code", json!("12ab")), (400, "bad_request")),
        ("文件夹已经在了（没登记，不是代理建的）", with(&ok, "/project/name", json!("Yard-C")), (409, "site_dir_exists")),
    ];
    for (what, body, expected) in &cases {
        for check_only in [true, false] {
            let r = post_site(addr, body, check_only).await;
            assert_eq!(r.outcome(), want(expected.0, expected.1), "{what}（check_only = {check_only}）：{}", r.body);
        }
    }

    // 默认站点有别的任务在跑：新建任务也记在它的任务表里，一次只跑一个
    let doctor = submit(addr, "/v1", r#"{"kind":"doctor"}"#).await;
    for check_only in [true, false] {
        let r = post_site(addr, &ok, check_only).await;
        let e: proto::ErrorBody = r.json();
        assert_eq!((r.status, e.error.as_str(), e.busy_job_id), (409, proto::error_code::BUSY, Some(doctor)), "check_only = {check_only}：{}", r.body);
    }
    wait_job(addr, "/v1", doctor).await;

    // 请求体读不懂
    let r = post(addr, proto::paths::SITES, "{不是 JSON").await;
    assert_eq!(r.outcome(), want(400, proto::error_code::BAD_REQUEST), "{}", r.body);

    // 之后：底子照样过得了校验；磁盘、登记表、站点清单、任务表都没变
    let r = post_site(addr, &ok, true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_unchanged(&before, &snapshot(&root), "一连串被拒绝的请求之后");
    assert_eq!(std::fs::read(sites::registry_path(&root)).unwrap(), registry, "登记表一个字节不动");
    let names: Vec<String> = site_list(addr).await.into_iter().map(|s| s.name).collect();
    assert_eq!(names, names_before);
    assert_eq!(jobs_at(addr, "/v1").await, vec![(doctor, JobKindName::Doctor), (1, JobKindName::CreateSite)], "被拒绝的请求不建任务");
    assert!(jobs_at(addr, &via("Yard-A")).await.is_empty());

    // 审计：真的提交、被拒绝的每一次各记一行，结果就是回的错误码；只校验的不记。记的是要的名字、工程代号、端口
    let refused: Vec<serde_json::Value> = site_create_rows(&root).into_iter().skip(audited_before).collect();
    let results: Vec<&str> = refused.iter().map(|r| r["result"].as_str().unwrap_or_default()).collect();
    let mut expected: Vec<&str> = cases.iter().map(|(_, _, (_, code))| *code).collect();
    expected.extend(["busy", "bad_request"]);
    assert_eq!(results, expected);
    assert_eq!((refused[0]["args"]["name"].as_str(), refused[0]["args"]["code"].as_str()), (Some("yard-a"), Some("2002")), "{}", refused[0]);
    assert!(refused.iter().all(|r| r["job_id"].is_null() && audit_site(r).is_none()), "{refused:?}");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 安装根没有 `release.json`（不是发布包装出来的部署），或者清单里列的文件不全：不知道一份程序是哪些文件，不许新建。
/// 补齐之后就能建。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_without_a_complete_release_cannot_grow_sites() {
    let root = temp_root("unmanaged");
    put(&root, "stack.default.toml", PACKAGED_CONFIG.as_bytes());
    put(&root, "stack.ps1", b"# entry\n");
    let h = start_with_factory(&root, mock::backend_factory()).await;
    let addr = h.local_addr();
    let body = site_body("Yard-B", "2002", FIRST_FREE_PORTS);

    // 没有 release.json
    let before = snapshot(&root);
    let defaults: proto::NewSiteDefaults = get(addr, proto::paths::SITES_NEW_DEFAULTS).await.json();
    assert!(!defaults.can_create && defaults.reason == proto::site_error_code::NOT_MANAGED && defaults.message.contains("release.json"), "{defaults:?}");
    for check_only in [true, false] {
        let r = post_site(addr, &body, check_only).await;
        assert_eq!(r.outcome(), want(409, proto::site_error_code::NOT_MANAGED), "check_only = {check_only}：{}", r.body);
    }
    assert_unchanged(&before, &snapshot(&root), "没有 release.json 被拒之后");
    assert!(!sites::sites_dir(&root).exists());

    // 有 release.json 了，但清单里列的文件有一个不在磁盘上
    let program = "bin/aios-database.exe";
    put(&root, program, b"program\n");
    write_release(&root, &["stack.ps1".to_string(), "stack.default.toml".to_string(), program.to_string()]);
    std::fs::remove_file(join(&root, program)).unwrap();
    let before = snapshot(&root);
    for check_only in [true, false] {
        let r = post_site(addr, &body, check_only).await;
        let e: proto::ErrorBody = r.json();
        assert_eq!((r.status, e.error.as_str()), (409, proto::site_error_code::NOT_MANAGED), "check_only = {check_only}：{}", r.body);
        assert!(e.message.contains(program), "要说出缺的是哪个文件：{}", e.message);
    }
    assert_unchanged(&before, &snapshot(&root), "清单里的文件不全被拒之后");
    assert!(!sites::sites_dir(&root).exists());

    // 补齐之后就能建了
    put(&root, program, b"program\n");
    let r = post_site(addr, &body, true).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let defaults: proto::NewSiteDefaults = get(addr, proto::paths::SITES_NEW_DEFAULTS).await.json();
    assert!(defaults.can_create && defaults.version == VERSION, "{defaults:?}");
    let done = create_site(addr, &body).await;
    assert!(done.message.contains("建好了"), "{done:?}");
    assert_eq!(site_list(addr).await.len(), 2);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 新站点文件夹的完整路径要短于 180 个字符：正好到 180 的拒绝，短一个字符的能过。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_site_folder_path_must_stay_short() {
    let top = temp_root("long");
    // 把安装根放深一点，让「<根>\sites\」有 120 个字符以上：这样卡在 180 上的名字不超过名字自己的上限
    let prefix_of = |root: &Path| sites::path_chars(&sites::site_root(root, "x")) - 1;
    let mut root = top.clone();
    while prefix_of(&root) < 120 {
        root = root.join("deep-install-folder");
    }
    std::fs::create_dir_all(&root).unwrap();
    package_into(&root, 0);
    let prefix = prefix_of(&root);
    assert!(prefix < sites::MAX_SITE_PATH_CHARS - 1, "临时目录本身太深，这个夹具摆不出来：{prefix}");
    let longest_ok = sites::MAX_SITE_PATH_CHARS - 1 - prefix;
    assert!(longest_ok < sites::MAX_NAME_CHARS, "{longest_ok}");
    let h = start_with_factory(&root, mock::backend_factory()).await;
    let addr = h.local_addr();
    let before = snapshot(&root);
    let named = |chars: usize| site_body(&"站".repeat(chars), "2002", FIRST_FREE_PORTS);

    let r = post_site(addr, &named(longest_ok), true).await;
    assert_eq!(r.status, 200, "路径 179 个字符，能过：{}", r.body);
    for check_only in [true, false] {
        let r = post_site(addr, &named(longest_ok + 1), check_only).await;
        let e: proto::ErrorBody = r.json();
        assert_eq!((r.status, e.error.as_str()), (400, proto::site_error_code::SITE_PATH_TOO_LONG), "check_only = {check_only}：{}", r.body);
        assert!(e.message.contains(&format!("有 {} 个字符", sites::MAX_SITE_PATH_CHARS)), "要说出路径有多长：{}", e.message);
    }
    assert_unchanged(&before, &snapshot(&root), "路径过长被拒之后");
    assert!(!sites::sites_dir(&root).exists());

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&top);
}

/// 拷到一半取消：任务以「已取消」收场，这一次建的文件夹整个删掉，磁盘回到新建之前的样子；之后同一个名字还能再建。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_while_the_program_is_copied_removes_only_the_new_folder() {
    // 清单里多放这么多小文件，拷贝要一阵子，来得及取消
    const EXTRA: usize = 1500;
    let root = temp_root("cancel");
    package_into(&root, EXTRA);
    let h = start_with_factory(&root, mock::backend_factory()).await;
    let addr = h.local_addr();
    let before = snapshot(&root);
    let body = site_body("Yard-B", "2002", FIRST_FREE_PORTS);

    let r = post_site(addr, &body, false).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::SiteCreateAccepted>().job_id;

    // 等到开始拷（任务报了进度）就取消。只有拷程序这一段可以取消：万一还没到这一段，回的是 501，隔一下再试
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let job = job_at(addr, "/v1", id).await;
        assert!(job.state.is_active(), "还没来得及取消，任务就结束了：{job:?}");
        if let Some(progress) = &job.progress {
            assert_eq!(progress.total as usize, PACKAGED_FILES.len() + EXTRA + 1, "{progress:?}");
            assert!(progress.step.starts_with("正在拷 "), "{progress:?}");
            break;
        }
        assert!(Instant::now() < deadline, "20 秒内任务没有开始拷：{job:?}");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let cancel = format!("/v1/jobs/{id}/cancel");
    loop {
        let r = post(addr, &cancel, "{}").await;
        if r.status == 202 {
            break;
        }
        assert_eq!(r.outcome(), want(501, proto::error_code::NOT_SUPPORTED), "{}", r.body);
        let job = job_at(addr, "/v1", id).await;
        assert!(job.state.is_active(), "没取消上，任务就结束了：{job:?}");
        assert!(Instant::now() < deadline, "20 秒内没取消上：{job:?}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let done = wait_job(addr, "/v1", id).await;
    assert_eq!((done.kind, done.state, done.exit_code), (JobKindName::CreateSite, JobState::Cancelled, None), "{done:?}");
    assert!(done.message.contains("已取消") && done.message.contains("已经删掉"), "{done:?}");

    // 只少了这一次建的文件夹：磁盘和新建之前一模一样，连 sites 文件夹都没留下
    assert_unchanged(&before, &snapshot(&root), "取消之后");
    assert!(!sites::sites_dir(&root).exists(), "sites 文件夹是这一次才建的，清完要一并删掉");
    assert_eq!(site_list(addr).await.len(), 1);
    let notice = notice_titled(addr, "新建站点已取消").await;
    assert_eq!((notice.kind, notice.message.as_str()), (NoticeKind::Info, done.message.as_str()));

    // 结束了的任务不能再取消；同一个名字还能再建
    let r = post(addr, &cancel, "{}").await;
    assert_eq!(r.outcome(), want(501, proto::error_code::NOT_SUPPORTED), "{}", r.body);
    let r = post_site(addr, &body, true).await;
    assert_eq!(r.status, 200, "{}", r.body);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 拷到一半出错（清单里最后一个文件被别的程序独占着，读不了）：任务失败，这一次建的文件夹整个删掉，
/// 磁盘回到新建之前的样子；那个文件放开之后，同一份请求能建成。
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_that_fails_half_way_removes_only_the_new_folder() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = temp_root("copyfail");
    package_into(&root, 0);
    let h = start_with_factory(&root, mock::backend_factory()).await;
    let addr = h.local_addr();
    let before = snapshot(&root);
    let body = site_body("Yard-B", "2002", FIRST_FREE_PORTS);
    let last = PACKAGED_FILES[PACKAGED_FILES.len() - 1];

    // 独占打开：别人读不了它，但看得到它在。所以校验过得了，拷到它才出错，这时前面几个文件已经拷过去了
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(join(&root, last)).unwrap();
    let r = post_site(addr, &body, false).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let id = r.json::<proto::SiteCreateAccepted>().job_id;
    let done = wait_job(addr, "/v1", id).await;
    drop(held);
    assert_eq!((done.kind, done.state, done.exit_code), (JobKindName::CreateSite, JobState::Done, Some(1)), "{done:?}");
    for part in ["没建成", "拷程序时出错", last, "已经删掉"] {
        assert!(done.message.contains(part), "结束时的话里没有「{part}」：{}", done.message);
    }

    // 只少了这一次建的文件夹
    assert_unchanged(&before, &snapshot(&root), "拷到一半出错之后");
    assert!(!sites::sites_dir(&root).exists(), "sites 文件夹是这一次才建的，清完要一并删掉");
    assert_eq!(site_list(addr).await.len(), 1);
    let notice = notice_titled(addr, "新建站点没建成").await;
    assert_eq!((notice.kind, notice.message.as_str()), (NoticeKind::Error, done.message.as_str()));

    // 文件放开之后，同一份请求能建成
    create_site(addr, &body).await;
    let list = wait_sites(addr, "新站点采到了状态", |l| all_seen(l, 2)).await;
    assert_eq!(list[1].name, "Yard-B");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 代理起来时收拾上一次没走完的新建：带着「正在创建」的标记、没登记的文件夹整个删掉；已经登记的只去掉标记；
/// 没有标记的文件夹不碰。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leftovers_of_an_unfinished_creation_are_swept_at_start() {
    let root = temp_root("sweep");
    package_into(&root, 0);
    let h = start_with_factory(&root, mock::backend_factory()).await;
    create_site(h.local_addr(), &site_body("甲站", "2001", FIRST_FREE_PORTS)).await;
    h.shutdown().await;

    // 没有标记、也没登记的文件夹：不是代理建的，不碰
    put(&root, "sites/别人放的/留着.txt", "不是代理建的文件夹\n".as_bytes());
    let skip = [AGENT_DIRS[0], AGENT_DIRS[1], "sites/甲站/run"];
    let before = snapshot_skipping(&root, &skip);

    // 上一次拷到一半代理被关了：文件夹带着标记，没登记
    let half = sites::NewSitePlan { name: "半成品".into(), dir: "半成品".into(), root: sites::site_root(&root, "半成品") };
    let marker = sites::CreatingMarker { token: sites::new_marker_token(), name: half.name.clone(), job: 7, started_at: "2026-11-19T20:00:00+08:00".into() };
    assert!(!sites::begin_site_dir(&root, &half, &marker).unwrap(), "sites 文件夹早就在了，不是这一次建的");
    put(&half.root, "stack.ps1", b"# entry\n");
    put(&half.root, "bin/aios-database.exe", b"copied half way");
    // 登记上了、只是标记没来得及去掉：站点是好的，只去掉标记
    let a_root = sites::site_root(&root, "甲站");
    std::fs::write(a_root.join(sites::CREATING_MARKER), format!("token = \"{}\"\n", sites::new_marker_token())).unwrap();

    let h = start_with_factory(&root, mock::backend_factory()).await;
    let addr = h.local_addr();
    let list = wait_sites(addr, "两个站点都采到了状态", |l| all_seen(l, 2)).await;
    assert_eq!((list[0].name.as_str(), list[1].name.as_str(), list[1].state), (MOCK_SITE, "甲站", SiteState::Configured));

    // 半成品整个没了，登记了的站点只少了标记，没有标记的文件夹原样
    assert_unchanged(&before, &snapshot_skipping(&root, &skip), "代理重起收拾之后");
    let agent_log = log_lines(addr, "/v1", "agent").await;
    assert!(has_line(&agent_log, LogLevel::Warn, &["上一次新建站点没走完", "sites\\半成品", "已经删掉"]), "{agent_log:?}");
    assert!(has_line(&agent_log, LogLevel::Info, &["sites\\甲站", "已经登记，只是「正在创建」的标记上次没来得及去掉"]), "{agent_log:?}");
    // 那个名字又能用了
    let r = post_site(addr, &site_body("半成品", "2003", [8209, 8222, 9298, 3300]), true).await;
    assert_eq!(r.status, 200, "{}", r.body);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
