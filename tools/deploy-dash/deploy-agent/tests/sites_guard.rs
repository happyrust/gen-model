//! 已有的站点改配置时对照别的站点（规范 042，协议 6.12.2）：起一个真的代理，用最小的 tokio 客户端打
//! `PUT …/config/services`、`PUT …/config/project` 和 `GET …/config`，再照磁盘上每个文件的哈希对一遍。
//!
//! - 改端口：不能用别的站点的服务端口，盘上写的、默认站点现在用着的都算；被拒绝时什么都没写。
//!   换一组没人用的就存得进去，变的只有它自己的文件夹；腾出来的端口别的站点接着能用。
//! - 改工程参数：建好的站点不许换工程名，工程代号不能和别的站点重；名字原样带回来、代号没人用就收下。
//! - 还没配置的默认站点能取名，但不能取别的站点的名字（登记了但文件夹不在的也算）和工程代号。
//! - 登记表读不懂时一律不改。
//! - 模拟的站点工程名只在状态里：工程名锁照状态判断，盘上那份配置里写着什么不算。
//!
//! 「正在保存、正在新建的也算占着」在 `server.rs` 的单元测试里（那些时刻从外面掐不准）；
//! 只管默认站点一个的代理不受这些约束，`http_api.rs` 里原有的测试照旧通过就是证明。
//!
//! 令牌和数据库的登录信息一律是明显的假值。

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use deploy_agent::http::percent_encode;
use deploy_agent::mock::{self, MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName, JobKindName, JobState};
use deploy_agent::sites::{self, SiteEntry};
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
/// 安装根那份程序的版本。
const VERSION: &str = "0.1.49";
/// 默认站点配置里数据库登录信息的假值。
const DEFAULT_DB_WORD: &str = "fake-db-word-of-default-site-0001";
/// 另外建的两个站点，和一组谁都没用的端口。
const SITE_A: &str = "甲站";
const CODE_A: &str = "2001";
const PORTS_A: [u16; 4] = [8109, 8122, 9198, 3200];
const SITE_B: &str = "乙站";
const CODE_B: &str = "2002";
const PORTS_B: [u16; 4] = [8209, 8222, 9298, 3300];
const PORTS_FREE: [u16; 4] = [8309, 8322, 9398, 3400];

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
    /// 被拒绝时给人看的那句话。
    fn message(&self) -> String {
        self.json::<proto::ErrorBody>().message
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

async fn send_json(addr: SocketAddr, method: &str, path: &str, body: &serde_json::Value) -> Resp {
    call(addr, method, path, Some(&body.to_string())).await
}

// ───────────────────────── 起代理 ─────────────────────────

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-sites-guard-it-{tag}-{}", std::process::id()));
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

/// 带后端工厂起一个代理：安装根那个站点用模拟后端，从 `start` 这个场景起（服务都停着才许改配置）；其它站点的后端由工厂造，
/// 一起来就是「已配置、全停」。等到默认站点的第一份状态到了才返回：这时它现在的工程名、工程代号、端口都算占着了。
async fn start_default(root: &Path, start: FixtureName) -> AgentHandle {
    let backend = MockBackend::new(MockOptions { start, ..Default::default() });
    let h = start_agent_with_factory(test_config(root), Box::new(backend), mock::backend_factory()).await.unwrap();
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

/// 清单里一共 `count` 个站点，都采到了状态：还没采到状态的站点不许改配置。
fn all_seen(list: &[proto::SiteSummary], count: usize) -> bool {
    list.len() == count && list.iter().all(|s| s.services.is_some())
}

/// 一张任务表里的任务（新的在前）：编号和种类。`prefix` 是 `/v1`，或者带站点的 `/v1/sites/<名字>`（下面几个辅助同）。
async fn jobs_at(addr: SocketAddr, prefix: &str) -> Vec<(u64, JobKindName)> {
    let r = get(addr, &format!("{prefix}/jobs")).await;
    assert_eq!(r.status, 200, "{prefix}：{}", r.body);
    r.json::<proto::JobList>().jobs.into_iter().map(|j| (j.id, j.kind)).collect()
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

/// 审计里的每一行。还没有审计文件就是空的。
fn audit_rows(root: &Path) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap_or_default();
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// 审计的一行是带着哪个登记的站点来的；没有 `site` 字段是 `None`。
fn audit_site(row: &serde_json::Value) -> Option<&str> {
    row.get("site").and_then(|s| s.as_str())
}

/// 审计里某一种操作的那几行，按先后：是哪个站点的、结果是什么。
fn audit_results(root: &Path, action: &str) -> Vec<(Option<String>, String)> {
    audit_rows(root).iter().filter(|r| r["action"] == action).map(|r| (audit_site(r).map(str::to_string), r["result"].as_str().unwrap_or_default().to_string())).collect()
}

// ───────────────────────── 安装根的夹具 ─────────────────────────

/// 包里带的缺省配置（裁短的）：路径都是相对的，端口是缺省那组，工程名是空的。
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

/// 发布清单里列的文件。
const PACKAGED_FILES: [&str; 4] = ["stack.ps1", "stack.default.toml", "bin/aios-database.exe", "bin/web/index.html"];

fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(root.to_path_buf(), |path, seg| path.join(seg))
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let path = join(root, rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// 把 `root` 装成发布包装出来的安装根：清单里的程序文件和 `release.json`，再加上默认站点自己的东西（配置、数据），后面这些不在清单里。
/// 默认站点的配置里有工程名、工程代号和数据库的登录信息，没写端口。
fn package_into(root: &Path) {
    package_with(root, PACKAGED_CONFIG);
}

/// 同 [`package_into`]，包里带的缺省配置用 `packaged_config`。
fn package_with(root: &Path, packaged_config: &str) {
    for rel in PACKAGED_FILES {
        let bytes = if rel == "stack.default.toml" { packaged_config.as_bytes().to_vec() } else { format!("内容：{rel}\n").into_bytes() };
        put(root, rel, &bytes);
    }
    let files: Vec<serde_json::Value> = PACKAGED_FILES
        .iter()
        .map(|rel| {
            let path = join(root, rel);
            json!({ "path": rel, "bytes": std::fs::metadata(&path).unwrap().len(), "sha256": upgrade_store::file_sha256(&path).unwrap() })
        })
        .collect();
    let release = json!({ "name": "plant-stack", "version": VERSION, "files": files });
    std::fs::write(root.join("release.json"), serde_json::to_vec_pretty(&release).unwrap()).unwrap();
    put(root, "stack.toml", format!("[project]\nname = \"{MOCK_SITE}\"\ncode = {MOCK_CODE}\n[database]\npassword = \"{DEFAULT_DB_WORD}\"\n").as_bytes());
    put(root, "data/db/000001.sst", b"default site data");
}

/// 根下面每个文件夹、每个文件的哈希。不看的：代理自己的运行目录和日志目录（令牌、审计、默认站点的任务记录，代理一直在写），
/// 和 `sites` 里各站点自己的运行目录（它们的任务记录）。两次的结果一样，就是磁盘上没有新增、改动、少掉任何东西。
fn snapshot(root: &Path, sites: &[&str]) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, skip: &[String], out: &mut BTreeMap<String, String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            if skip.contains(&rel) {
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
    let skip: Vec<String> = ["logs/gui".to_string(), "run/gui".to_string()].into_iter().chain(sites.iter().map(|site| format!("sites/{site}/run"))).collect();
    let mut out = BTreeMap::new();
    walk(root, root, &skip, &mut out);
    out
}

/// 快照里不在某个站点自己文件夹下面的那些。
fn outside_of(snap: &BTreeMap<String, String>, site: &str) -> BTreeMap<String, String> {
    let own = format!("sites/{site}/");
    snap.iter().filter(|(path, _)| !path.starts_with(own.as_str())).map(|(path, hash)| (path.clone(), hash.clone())).collect()
}

/// 两份快照要一样；不一样时只说差在哪。
fn assert_unchanged(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>, what: &str) {
    let added: Vec<&String> = after.keys().filter(|path| !before.contains_key(*path)).collect();
    let removed: Vec<&String> = before.keys().filter(|path| !after.contains_key(*path)).collect();
    let changed: Vec<&String> = before.iter().filter(|(path, hash)| after.get(*path).is_some_and(|now| now != *hash)).map(|(path, _)| path).collect();
    assert!(added.is_empty() && removed.is_empty() && changed.is_empty(), "{what}，磁盘上不该有变化：多了 {added:?}，少了 {removed:?}，变了 {changed:?}");
}

// ───────────────────────── 请求 ─────────────────────────

/// 一份工程参数：只有工程名和工程代号是要紧的。
fn project(name: &str, code: &str) -> serde_json::Value {
    json!({ "e3d_root": "D:/e3d/样例", "name": name, "dir": "", "code": code, "mdb": "ALL", "e3d_version": "2.1" })
}

/// 新建一个站点并等它建完，要成功。`name` 是工程名，也就是新站点的名字。
async fn create_site(addr: SocketAddr, name: &str, code: &str, ports: [u16; 4]) {
    let body = json!({ "project": project(name, code), "services": { "database": ports[0], "backend": ports[1], "rs_server": ports[2], "frontend": ports[3] } });
    let r = send_json(addr, "POST", proto::paths::SITES, &body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let done = wait_job(addr, "/v1", r.json::<proto::SiteCreateAccepted>().job_id).await;
    assert_eq!((done.kind, done.state, done.exit_code), (JobKindName::CreateSite, JobState::Done, Some(0)), "{done:?}");
}

/// 保存服务设置，只给四个端口。
async fn save_ports(addr: SocketAddr, prefix: &str, ports: [u16; 4]) -> Resp {
    let body = json!({ "database": ports[0], "backend": ports[1], "rs_server": ports[2], "frontend": ports[3] });
    send_json(addr, "PUT", &format!("{prefix}/config/services"), &body).await
}

/// 保存工程参数，带着确认。
async fn save_project(addr: SocketAddr, prefix: &str, name: &str, code: &str) -> Resp {
    let mut body = project(name, code);
    body["confirm"] = json!(true);
    send_json(addr, "PUT", &format!("{prefix}/config/project"), &body).await
}

/// 保存工程参数要被收下，等那个任务做完，要成功。
async fn save_project_done(addr: SocketAddr, prefix: &str, name: &str, code: &str) {
    let r = save_project(addr, prefix, name, code).await;
    assert_eq!(r.status, 202, "{prefix}：{}", r.body);
    let done = wait_job(addr, prefix, r.json::<proto::JobAccepted>().job_id).await;
    assert_eq!((done.kind, done.state, done.exit_code), (JobKindName::Configure, JobState::Done, Some(0)), "{done:?}");
}

async fn config_of(addr: SocketAddr, prefix: &str) -> proto::ConfigSummary {
    let r = get(addr, &format!("{prefix}/config")).await;
    assert_eq!(r.status, 200, "{prefix}：{}", r.body);
    r.json()
}

/// 反复取配置，直到它说工程名锁了，最多等 10 秒（保存的任务做完到新的状态送到，差一点时间）。
async fn wait_name_locked(addr: SocketAddr, prefix: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !config_of(addr, prefix).await.project_name_locked {
        assert!(Instant::now() < deadline, "10 秒内没等到 {prefix} 的工程名锁上");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ───────────────────────── 测试 ─────────────────────────

/// 改端口：别的站点的服务端口一个都拿不走——盘上写的、默认站点现在用着的，同一个服务的、跨服务的都算。
/// 被拒绝时磁盘上什么都没变。换一组没人用的就存得进去，变的只有它自己的文件夹；腾出来的端口别的站点接着能用。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_site_cannot_save_ports_that_another_site_uses() {
    let conflict = || want(409, proto::site_error_code::SITE_PORT_CONFLICT);
    let root = temp_root("ports");
    package_into(&root);
    let h = start_default(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();
    create_site(addr, SITE_A, CODE_A, PORTS_A).await;
    create_site(addr, SITE_B, CODE_B, PORTS_B).await;
    wait_sites(addr, "三个站点的状态都到了", |l| all_seen(l, 3)).await;
    let (pa, pb) = (via(SITE_A), via(SITE_B));
    let both = [SITE_A, SITE_B];
    let before = snapshot(&root, &both);
    let [a_db, a_be, a_rs, a_web] = PORTS_A;
    let [b_db, b_be, b_rs, b_web] = PORTS_B;

    // 乙站要别的站点的端口：说明里写明哪个端口、撞上了谁
    let refused: [(&str, [u16; 4], &str, u16); 4] = [
        ("甲站的数据库端口", [a_db, b_be, b_rs, b_web], SITE_A, a_db),
        ("甲站的网页端口拿来当后端端口", [b_db, a_web, b_rs, b_web], SITE_A, a_web),
        ("默认站点配置里写的端口", [b_db, b_be, PACKAGED_PORTS[2], b_web], MOCK_SITE, PACKAGED_PORTS[2]),
        ("默认站点现在用着的端口", [b_db, b_be, b_rs, MOCK_PORTS[3]], MOCK_SITE, MOCK_PORTS[3]),
    ];
    for (what, ports, owner, port) in refused {
        let r = save_ports(addr, &pb, ports).await;
        assert_eq!(r.outcome(), conflict(), "{what}：{}", r.body);
        let message = r.message();
        assert!(message.contains(&format!("站点「{owner}」")) && message.contains(&port.to_string()), "{what}：{message}");
    }
    // 默认站点也一样：不带站点的路径改的是默认站点
    let r = save_ports(addr, "/v1", [a_be, 18022, 19098, 13100]).await;
    assert_eq!(r.outcome(), conflict(), "{}", r.body);
    // 原有的拒绝照旧，排在前面：撞了代理自己的端口是 400
    let r = save_ports(addr, &pb, [a_db, b_be, b_rs, addr.port()]).await;
    assert_eq!(r.outcome(), want(400, "bad_request"), "{}", r.body);
    assert_unchanged(&before, &snapshot(&root, &both), "被拒绝的保存之后");

    // 只改一个端口、其余三个原样带回来：自己占着的不算冲突。再整组换成没人用的。变的只有乙站自己的文件夹
    let r = save_ports(addr, &pb, [b_db, b_be, b_rs, PORTS_FREE[3]]).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = save_ports(addr, &pb, PORTS_FREE).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // 看盘上写的：模拟后端状态里的端口是开站点时读的、只做显示用，配置改了它不跟着变，站点清单里的也就还是旧的
    assert_eq!(sites::read_claim(&sites::site_root(&root, SITE_B), false).ports, PORTS_FREE);
    assert_unchanged(&outside_of(&before, SITE_B), &outside_of(&snapshot(&root, &both), SITE_B), "乙站改了端口之后，别处");

    // 乙站腾出来的端口甲站接着能用；甲站拿走之后，乙站要不回来
    let r = save_ports(addr, &pa, [b_db, a_be, a_rs, a_web]).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = save_ports(addr, &pb, [b_db, PORTS_FREE[1], PORTS_FREE[2], PORTS_FREE[3]]).await;
    assert_eq!(r.outcome(), conflict(), "{}", r.body);

    // 审计：被拒绝的记的是错误码和要的四个端口；带着是哪个站点，默认站点的不带
    let (a, b) = (Some(SITE_A.to_string()), Some(SITE_B.to_string()));
    let refused = |site: &Option<String>| (site.clone(), "site_port_conflict".to_string());
    let saved = |site: &Option<String>| (site.clone(), "ok".to_string());
    let expected = vec![refused(&b), refused(&b), refused(&b), refused(&b), refused(&None), (b.clone(), "bad_request".to_string()), saved(&b), saved(&b), saved(&a), refused(&b)];
    assert_eq!(audit_results(&root, "config.services"), expected);
    let first = audit_rows(&root).into_iter().find(|r| r["action"] == "config.services").unwrap();
    assert_eq!(first["args"], json!({ "database": a_db, "backend": b_be, "rs_server": b_rs, "frontend": b_web }), "{first}");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 改工程参数：建好的站点（默认站点配置过之后也一样）不许换工程名，工程代号不能和别的站点重。
/// 被拒绝的不建任务，磁盘上什么都没变；名字原样带回来、代号没人用就收下。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_built_site_keeps_its_project_name_and_cannot_take_another_sites_code() {
    let root = temp_root("project");
    package_into(&root);
    let h = start_default(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();
    create_site(addr, SITE_A, CODE_A, PORTS_A).await;
    create_site(addr, SITE_B, CODE_B, PORTS_B).await;
    wait_sites(addr, "三个站点的状态都到了", |l| all_seen(l, 3)).await;
    let (pa, pb) = (via(SITE_A), via(SITE_B));
    let both = [SITE_A, SITE_B];
    let before = snapshot(&root, &both);
    let created = jobs_at(addr, "/v1").await;

    // 三个站点的工程名都锁着：登记的两个建好就锁，默认站点配置过了（它自己的配置里有工程名）
    for prefix in ["/v1", pa.as_str(), pb.as_str()] {
        assert!(config_of(addr, prefix).await.project_name_locked, "{prefix}");
    }

    // 乙站换工程名：换成没人用的、换成甲站的、在后面加几个字的，都是「工程名不能改」
    for name in ["丙站", SITE_A, "乙站二期"] {
        let r = save_project(addr, &pb, name, CODE_B).await;
        assert_eq!(r.outcome(), want(409, proto::site_error_code::SITE_NAME_READONLY), "{name}：{}", r.body);
        assert!(r.message().contains(&format!("「{SITE_B}」")), "说明里写着它现在的工程名：{}", r.message());
    }
    // 乙站的工程代号改成别的站点的：甲站的，默认站点的（数值一样的另一种写法也算）
    for code in [CODE_A, MOCK_CODE, "01516"] {
        let r = save_project(addr, &pb, SITE_B, code).await;
        assert_eq!(r.outcome(), want(409, proto::site_error_code::SITE_CODE_TAKEN), "{code}：{}", r.body);
    }
    // 原有的拒绝照旧，排在前面：没带确认的先回「要确认」
    let r = send_json(addr, "PUT", &format!("{pb}/config/project"), &project("丙站", CODE_A)).await;
    assert_eq!(r.outcome(), want(409, "confirm_required"), "{}", r.body);
    // 默认站点一样：换工程名、拿甲站的代号都被拒绝
    let r = save_project(addr, "/v1", "AvevaPlantSample", MOCK_CODE).await;
    assert_eq!(r.outcome(), want(409, proto::site_error_code::SITE_NAME_READONLY), "{}", r.body);
    let r = save_project(addr, "/v1", MOCK_SITE, CODE_A).await;
    assert_eq!(r.outcome(), want(409, proto::site_error_code::SITE_CODE_TAKEN), "{}", r.body);
    // 被拒绝的不建任务，磁盘上什么都没变
    assert!(jobs_at(addr, &pa).await.is_empty() && jobs_at(addr, &pb).await.is_empty());
    assert_eq!(jobs_at(addr, "/v1").await, created);
    assert_unchanged(&before, &snapshot(&root, &both), "被拒绝的保存之后");

    // 名字原样带回来、代号换成没人用的：收下，做完
    save_project_done(addr, &pb, SITE_B, "2222").await;
    save_project_done(addr, "/v1", MOCK_SITE, "1517").await;

    // 审计：被拒绝的记的是错误码
    let of_b: Vec<String> = audit_results(&root, "job.configure").into_iter().filter(|(site, _)| site.as_deref() == Some(SITE_B)).map(|(_, result)| result).collect();
    assert_eq!(of_b, ["site_name_readonly", "site_name_readonly", "site_name_readonly", "site_code_taken", "site_code_taken", "site_code_taken", "confirm_required", "accepted"]);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 还没配置的默认站点：工程名没锁，配置时取名——但不能取别的站点的名字（不分大小写、不管首尾空白；
/// 登记了但文件夹不在的站点的名字也算），也不能用别的站点的工程代号。登记表读不懂时没法对照，一律不改。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unconfigured_default_site_cannot_be_named_after_another_site() {
    const YARD: &str = "Yard-A";
    const GONE: &str = "旧站";
    let root = temp_root("naming");
    package_into(&root);
    // 默认站点还没配置：它自己的配置里工程名是空的
    put(&root, "stack.toml", b"[project]\nname = \"\"\ncode = 0\n");
    // 登记表里先有一个文件夹不在了的站点
    sites::register_site(&root, SiteEntry { name: GONE.to_string(), dir: sites::site_dir_name(GONE).unwrap(), ..Default::default() }).unwrap();
    let h = start_default(&root, FixtureName::Unconfigured).await;
    let addr = h.local_addr();
    create_site(addr, YARD, CODE_A, PORTS_A).await;
    wait_sites(addr, "新站点的状态到了", |l| l.iter().any(|s| s.name == YARD && s.services.is_some())).await;
    let yard = via(YARD);
    let before = snapshot(&root, &[YARD]);
    assert!(!config_of(addr, "/v1").await.project_name_locked, "还没配置的默认站点，工程名没锁");
    assert!(config_of(addr, &yard).await.project_name_locked, "建好的站点锁着");

    // 取别的站点的名字：建好的那个的（换大小写、两头加空白也一样），文件夹不在了的那个的
    for name in [YARD, "yard-a", " YARD-A ", GONE] {
        let r = save_project(addr, "/v1", name, "3003").await;
        assert_eq!(r.outcome(), want(409, proto::site_error_code::SITE_EXISTS), "{name}：{}", r.body);
    }
    // 用别的站点的工程代号
    let r = save_project(addr, "/v1", "丙站", CODE_A).await;
    assert_eq!(r.outcome(), want(409, proto::site_error_code::SITE_CODE_TAKEN), "{}", r.body);

    // 登记表读不懂：哪个站点改工程参数、改端口都不收，登记表原样不动
    let registry = sites::registry_path(&root);
    let good = std::fs::read(&registry).unwrap();
    let broken = "这不是一份登记表 = [";
    std::fs::write(&registry, broken).unwrap();
    let unreadable = [
        save_project(addr, "/v1", "丙站", "3003").await,
        save_ports(addr, "/v1", [18009, 18022, 19098, 13100]).await,
        save_project(addr, &yard, YARD, "3003").await,
        save_ports(addr, &yard, PORTS_FREE).await,
    ];
    for r in &unreadable {
        assert_eq!(r.outcome(), want(500, "internal"), "{}", r.body);
    }
    assert_eq!(std::fs::read(&registry).unwrap(), broken.as_bytes(), "登记表原样不动");
    std::fs::write(&registry, &good).unwrap();
    assert!(jobs_at(addr, &yard).await.is_empty(), "被拒绝的不建任务");
    assert_unchanged(&before, &snapshot(&root, &[YARD]), "被拒绝的保存之后");

    // 登记表好了，没人用的名字和工程代号：收下，做完
    save_project_done(addr, "/v1", "丙站", "3003").await;

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 模拟的站点不读也不写 `stack.toml`，工程名只在它的状态里：工程名锁照状态判断，盘上那份配置里写着什么不算。
/// 还没配置的能取名，取了名就锁；状态里的工程名还是包里带的那个样例名时不算配置过，还能改。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mock_site_is_locked_by_the_name_in_its_status() {
    let readonly = || want(409, proto::site_error_code::SITE_NAME_READONLY);

    // ① 盘上的配置里写着工程名，模拟后端从「还没配置」起：没锁，取名收下
    let root = temp_root("mock-lock");
    package_into(&root);
    let on_disk = upgrade_store::file_sha256(&root.join("stack.toml")).unwrap();
    let h = start_default(&root, FixtureName::Unconfigured).await;
    let addr = h.local_addr();
    assert!(!config_of(addr, "/v1").await.project_name_locked, "状态说还没配置：没锁");
    save_project_done(addr, "/v1", "丙站", "3003").await;
    // 取了名就锁：认的是状态里的「丙站」，盘上写的那个名字也换不回去
    wait_name_locked(addr, "/v1").await;
    for name in [MOCK_SITE, "丁站"] {
        let r = save_project(addr, "/v1", name, "3003").await;
        assert_eq!(r.outcome(), readonly(), "{name}：{}", r.body);
        assert!(r.message().contains("「丙站」"), "说明里写着它现在的工程名：{}", r.message());
    }
    // 名字原样带回来、只改代号：收下。模拟的保存不写盘
    save_project_done(addr, "/v1", "丙站", "3004").await;
    assert_eq!(upgrade_store::file_sha256(&root.join("stack.toml")).unwrap(), on_disk, "盘上那份配置没动");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);

    // ② 包里带的缺省配置有样例工程名，模拟后端配置好之后的工程名正是它（盘上写的是另一个）：不算配置过，没锁；换成自己的名字就锁
    let root = temp_root("mock-sample");
    package_with(&root, &PACKAGED_CONFIG.replace("name = \"\"", &format!("name = \"{MOCK_SITE}\"")));
    put(&root, "stack.toml", "[project]\nname = \"盘上的名字\"\ncode = 9\n".as_bytes());
    let h = start_default(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();
    assert!(!config_of(addr, "/v1").await.project_name_locked, "工程名还是样例名：没锁");
    save_project_done(addr, "/v1", "丙站", MOCK_CODE).await;
    wait_name_locked(addr, "/v1").await;
    let r = save_project(addr, "/v1", MOCK_SITE, MOCK_CODE).await;
    assert_eq!(r.outcome(), readonly(), "{}", r.body);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// `POST /v1/config/apply` 遵守跨站点端口冲突与工程名锁定约束。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn config_apply_enforces_cross_site_port_conflict_and_name_lock() {
    let root = temp_root("apply-guard");
    package_into(&root);
    let h = start_default(&root, FixtureName::Stopped).await;
    let addr = h.local_addr();
    create_site(addr, SITE_A, CODE_A, PORTS_A).await;
    create_site(addr, SITE_B, CODE_B, PORTS_B).await;
    wait_sites(addr, "三个站点就绪", |l| all_seen(l, 3)).await;

    let pb = via(SITE_B);
    let r_port = send_json(addr, "POST", &format!("{pb}/config/apply"), &json!({ "rs_server": PORTS_A[2], "confirm": true })).await;
    assert_eq!(r_port.outcome(), want(409, proto::site_error_code::SITE_PORT_CONFLICT), "{}", r_port.body);

    let r_name = send_json(addr, "POST", &format!("{pb}/config/apply"), &json!({ "project": { "name": "丙站" }, "confirm": true })).await;
    assert_eq!(r_name.outcome(), want(409, proto::site_error_code::SITE_NAME_READONLY), "{}", r_name.body);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
