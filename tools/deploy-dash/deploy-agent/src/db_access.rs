//! 数据管理（ADR-109）到站点 SurrealDB 的通路：按站点配置找到库，起短 HTTP/1.1 请求打 `POST /rpc`（CBOR），
//! 管代理在库里建的只读账号。
//!
//! 找库的规矩和 `stack.ps1` 一致：
//! - 地址 `[database] host`（缺省 127.0.0.1），写 0.0.0.0、`::`、`localhost` 的连 127.0.0.1（`Get-DatabaseProbeHost`）；
//!   端口 `[database] port`。
//! - 账号只看后端配置 `<[backend] work_dir，缺省 work/backend>\DbOption.toml` 的 `v_user` / `v_password`：起库时的
//!   `SURREAL_USER` / `SURREAL_PASS` 就是从这里读的（`Get-DatabaseCredential`）。
//! - 命名空间与库是同一份后端配置的 `surreal_ns` / `project_name`（后端连库用的就是它们）。
//!
//! 只读账号：库级 VIEWER 用户 [`VIEWER_USER`]，口令随机、存在站点的 `run/gui/db_viewer.json`，不出代理。第一次用、
//! 文件丢了、ns/db 换了、认证失败时用 root 重新定义一次（`DEFINE USER OVERWRITE`）；建不起来就报原因，不拿 root 顶替。
//! 库级用户的 Basic 认证要带 `surreal-auth-ns` / `surreal-auth-db`（不带是 401，实测）。

use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::config::site_paths;
use crate::proto::db_state;
use crate::surreal_cbor::{self, Cbor, RpcReply};
use crate::{stackcfg, timefmt};

/// 代理在库里建的只读用户。
pub const VIEWER_USER: &str = "deploy_dash_viewer";
/// 库的一次答复最多读这么多字节，再多断开报「结果太大」。给网页的结果另有 8 MB 的上限，这里给 CBOR 本身留足余量。
pub const REPLY_MAX_BYTES: usize = 32 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEAD_MAX: usize = 16 * 1024;
/// 建只读账号、读版本这类小事最多等多久。
const SHORT_TIMEOUT: Duration = Duration::from_secs(15);

/// 一个站点的库在哪、用什么账号。口令不进 `Debug`。
#[derive(Clone)]
pub struct DbTarget {
    /// `主机:端口`（IPv6 带方括号）。
    pub addr: String,
    pub ns: String,
    pub db: String,
    user: String,
    pass: String,
}

impl std::fmt::Debug for DbTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbTarget").field("addr", &self.addr).field("ns", &self.ns).field("db", &self.db).field("user", &self.user).field("pass", &"••••").finish()
    }
}

impl DbTarget {
    /// 外部库只使用操作者提供的库级账号，不读写站点的 viewer 文件。
    pub(crate) fn external(addr: String, input: crate::proto::DbMigrationConnect) -> Self {
        Self { addr, ns: input.ns, db: input.db, user: input.user, pass: input.password }
    }

    pub(crate) fn username(&self) -> &str {
        &self.user
    }
}

/// 连库不成的各种原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DbError {
    /// 站点还没配置好（没有 `stack.toml`、后端配置还没生成、里面没有账号或 ns/db）。
    NotConfigured(String),
    /// 连不上。
    Down(String),
    /// 库不认账号。
    Auth(String),
    Timeout,
    TooLarge,
    Other(String),
}

impl DbError {
    /// 答复里的 `state`。
    pub fn state(&self) -> &'static str {
        match self {
            DbError::NotConfigured(_) => db_state::NOT_CONFIGURED,
            DbError::Down(_) => db_state::DB_DOWN,
            DbError::Auth(_) => db_state::AUTH_FAILED,
            DbError::Timeout => db_state::TIMEOUT,
            DbError::TooLarge => db_state::TOO_LARGE,
            DbError::Other(_) => db_state::ERROR,
        }
    }

    /// 给人看的一句。
    pub fn reason(&self) -> String {
        match self {
            DbError::NotConfigured(m) | DbError::Down(m) | DbError::Auth(m) | DbError::Other(m) => m.clone(),
            DbError::Timeout => "库在限定时间里没有答复（库那边可能还在算）".into(),
            DbError::TooLarge => format!("库的答复超过 {} MB，没读完：加 LIMIT 或者只取要的字段再试", REPLY_MAX_BYTES / 1024 / 1024),
        }
    }
}

/// 按站点配置找库（规矩见模块说明）。只读盘。
pub fn target(root: &Path) -> Result<DbTarget, DbError> {
    let Some(stack) = stackcfg::read_toml_file(&site_paths::stack_toml(root)) else {
        return Err(DbError::NotConfigured("站点还没配置（没有 stack.toml）".into()));
    };
    let section = |name: &str| stack.get(name).and_then(|v| v.as_table());
    let database = section("database");
    let host = database.map(|d| stackcfg::text(d.get("host")).trim().to_string()).filter(|h| !h.is_empty()).unwrap_or_else(|| "127.0.0.1".into());
    let host = if matches!(host.as_str(), "0.0.0.0" | "::" | "localhost") { "127.0.0.1".to_string() } else { host };
    let port = database
        .and_then(|d| d.get("port"))
        .and_then(|v| v.as_integer())
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(stackcfg::DEFAULT_PORTS[0]);
    let work = section("backend").map(|b| stackcfg::text(b.get("work_dir")).trim().to_string()).filter(|w| !w.is_empty()).unwrap_or_else(|| "work/backend".into());
    let dbopt_path = stackcfg::resolve_cfg_path(root, &work).join("DbOption.toml");
    let Some(dbopt) = stackcfg::read_toml_file(&dbopt_path) else {
        return Err(DbError::NotConfigured(format!("后端配置还没有生成（{}）：先起一次后端", dbopt_path.display())));
    };
    let get = |k: &str| stackcfg::text(dbopt.get(k)).trim().to_string();
    let (user, pass, ns, db) = (get("v_user"), stackcfg::text(dbopt.get("v_password")), get("surreal_ns"), get("project_name"));
    if user.is_empty() || pass.is_empty() {
        return Err(DbError::NotConfigured(format!("后端配置（{}）里没有数据库账号（v_user / v_password）", dbopt_path.display())));
    }
    if ns.is_empty() || db.is_empty() {
        return Err(DbError::NotConfigured(format!("后端配置（{}）里没有 surreal_ns / project_name", dbopt_path.display())));
    }
    if [&host, &ns, &db, &user].iter().any(|s| s.chars().any(char::is_control)) {
        return Err(DbError::NotConfigured("库的地址、账号、ns 或 db 里有控制字符".into()));
    }
    let addr = if host.parse::<std::net::Ipv6Addr>().is_ok() { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    Ok(DbTarget { addr, ns, db, user, pass })
}

// ───────────────────────── HTTP ─────────────────────────

/// 一次 HTTP 答复。
#[derive(Debug)]
struct HttpReply {
    status: u16,
    body: Vec<u8>,
}

/// 发一个 HTTP/1.1 请求（`Connection: close`），读完答复。认 `Content-Length` 和分块，答复超过 `max` 字节就断开。
async fn http(addr: &str, method: &str, path: &str, headers: &[(&str, String)], body: &[u8], timeout: Duration, max: usize) -> Result<HttpReply, DbError> {
    match tokio::time::timeout(timeout, exchange(addr, method, path, headers, body, max)).await {
        Ok(r) => r,
        Err(_) => Err(DbError::Timeout),
    }
}

/// 与库请求共用有大小和时间上限的 HTTP 传输；只读本站点，不跟随重定向或转发凭据。
pub(crate) async fn local_get(port: u16, path: &'static str, timeout: Duration, max: usize) -> Result<(u16, Vec<u8>), DbError> {
    let addr = std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port);
    let reply = http(&addr.to_string(), "GET", path, &[], &[], timeout, max).await?;
    Ok((reply.status, reply.body))
}

fn io_err(e: std::io::Error) -> DbError {
    DbError::Other(format!("和库通信出错：{e}"))
}

async fn exchange(addr: &str, method: &str, path: &str, headers: &[(&str, String)], body: &[u8], max: usize) -> Result<HttpReply, DbError> {
    let mut stream = match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err(DbError::Down(format!("连不上库（{addr}）：{e}"))),
        Err(_) => return Err(DbError::Down(format!("连库（{addr}）超时"))),
    };
    let _ = stream.set_nodelay(true);
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
    for (k, v) in headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.map_err(io_err)?;
    stream.write_all(body).await.map_err(io_err)?;

    let mut buf = Vec::with_capacity(8192);
    let mut chunk = vec![0u8; 64 * 1024];
    let (status, head_len, length, chunked) = loop {
        let n = stream.read(&mut chunk).await.map_err(io_err)?;
        if n == 0 {
            return Err(DbError::Other("库没答复就断开了".into()));
        }
        buf.extend_from_slice(&chunk[..n]);
        let mut parsed = [httparse::EMPTY_HEADER; 64];
        let mut resp = httparse::Response::new(&mut parsed);
        match resp.parse(&buf) {
            Ok(httparse::Status::Complete(len)) => {
                let value = |name: &str| resp.headers.iter().find(|h| h.name.eq_ignore_ascii_case(name)).and_then(|h| std::str::from_utf8(h.value).ok()).map(str::trim);
                let length = value("content-length").and_then(|v| v.parse::<usize>().ok());
                let chunked = value("transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
                break (resp.code.unwrap_or(0), len, length, chunked);
            }
            Ok(httparse::Status::Partial) if buf.len() > HEAD_MAX => return Err(DbError::Other("库的答复头太长".into())),
            Ok(httparse::Status::Partial) => {}
            Err(e) => return Err(DbError::Other(format!("库的答复认不出来：{e}"))),
        }
    };
    if length.is_some_and(|l| l > max) {
        return Err(DbError::TooLarge);
    }
    let mut body = buf.split_off(head_len);
    // 分块的答复多了块头，给一点余量
    let raw_max = max + max / 64 + 4096;
    loop {
        if let Some(l) = length
            && body.len() >= l
        {
            body.truncate(l);
            break;
        }
        if body.len() > raw_max {
            return Err(DbError::TooLarge);
        }
        let n = stream.read(&mut chunk).await.map_err(io_err)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    if length.is_some_and(|l| body.len() < l) {
        return Err(DbError::Other("库的答复没收全就断开了".into()));
    }
    let body = if chunked { dechunk(&body).ok_or_else(|| DbError::Other("库的分块答复认不出来".into()))? } else { body };
    if body.len() > max {
        return Err(DbError::TooLarge);
    }
    Ok(HttpReply { status, body })
}

/// `Transfer-Encoding: chunked` 的正文还原成一整段。
fn dechunk(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    loop {
        let line_end = i + raw.get(i..)?.windows(2).position(|w| w == b"\r\n")?;
        let size_text = std::str::from_utf8(&raw[i..line_end]).ok()?;
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        i = line_end + 2;
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(raw.get(i..i.checked_add(size)?)?);
        i += size + 2;
    }
}

fn basic(user: &str, pass: &str) -> String {
    format!("Basic {}", surreal_cbor::base64(format!("{user}:{pass}").as_bytes()))
}

fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ───────────────────────── /rpc ─────────────────────────

/// 用哪个账号。
#[derive(Clone)]
pub enum Auth {
    /// 站点的 root 账号（写模式、建只读账号）。
    Root,
    /// 库级的只读账号。
    Viewer { pass: String },
    /// 已存在的外部库级账号（迁移源）。
    ExternalViewer,
    ExternalOwner,
}

fn next_id() -> u64 {
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::Relaxed)
}

/// 执行一段 SurrealQL（`query` 方法）。`vars` 是语句里的 `$变量`。
pub async fn rpc(t: &DbTarget, auth: &Auth, sql: &str, vars: Vec<(String, Cbor)>, timeout: Duration) -> Result<RpcReply, DbError> {
    let mut headers = vec![("Accept", "application/cbor".to_string()), ("Content-Type", "application/cbor".to_string()), ("surreal-ns", t.ns.clone()), ("surreal-db", t.db.clone())];
    match auth {
        Auth::Root => headers.push(("Authorization", basic(&t.user, &t.pass))),
        Auth::Viewer { .. } | Auth::ExternalViewer | Auth::ExternalOwner => {
            let authorization = match auth {
                Auth::Viewer { pass } => basic(VIEWER_USER, pass),
                _ => basic(&t.user, &t.pass),
            };
            headers.push(("Authorization", authorization));
            headers.push(("surreal-auth-ns", t.ns.clone()));
            headers.push(("surreal-auth-db", t.db.clone()));
        }
    }
    let body = surreal_cbor::query_request(next_id(), sql, vars);
    let reply = http(&t.addr, "POST", "/rpc", &headers, &body, timeout, REPLY_MAX_BYTES).await?;
    match reply.status {
        200 => surreal_cbor::parse_reply(&reply.body).map_err(|e| DbError::Other(format!("库的答复认不出来：{e}"))),
        401 | 403 => Err(DbError::Auth(format!("库不认这个账号（HTTP {}）", reply.status))),
        s => Err(DbError::Other(format!("库返回 HTTP {s}：{}", clip(&String::from_utf8_lossy(&reply.body), 300)))),
    }
}

/// 库的版本（`GET /version`，如 `surrealdb-2.1.4`）。
pub async fn version(t: &DbTarget) -> Result<String, DbError> {
    let reply = http(&t.addr, "GET", "/version", &[], &[], SHORT_TIMEOUT, 4096).await?;
    if reply.status != 200 {
        return Err(DbError::Other(format!("库的 /version 返回 HTTP {}", reply.status)));
    }
    Ok(String::from_utf8_lossy(&reply.body).trim().to_string())
}

// ───────────────────────── 只读账号 ─────────────────────────

/// `run/gui/db_viewer.json`。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct ViewerFile {
    user: String,
    password: String,
    ns: String,
    db: String,
    created_at: String,
}

fn viewer_lock() -> &'static tokio::sync::Mutex<()> {
    static L: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    L.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn read_viewer(path: &Path) -> Option<ViewerFile> {
    serde_json::from_str(std::fs::read_to_string(path).ok()?.trim_start_matches('\u{feff}')).ok()
}

fn write_viewer(path: &Path, f: &ViewerFile) -> Result<(), DbError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| DbError::Other(format!("建不了 {}：{e}", dir.display())))?;
    }
    let text = serde_json::to_string_pretty(f).unwrap_or_default();
    std::fs::write(path, text).map_err(|e| DbError::Other(format!("写不进 {}：{e}", path.display())))
}

/// 验收只使用迁移比对时已准备好的只读账号，不能因认证失败而重建账号。
pub(crate) fn saved_viewer(root: &Path, t: &DbTarget) -> Option<Auth> {
    let f = read_viewer(&site_paths::db_viewer_json(root))?;
    (f.user == VIEWER_USER && f.ns == t.ns && f.db == t.db && !f.password.is_empty())
        .then_some(Auth::Viewer { pass: f.password })
}

/// 24 位字母数字的随机口令。
fn random_password() -> Result<String, DbError> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut bytes = [0u8; 24];
    getrandom::getrandom(&mut bytes).map_err(|e| DbError::Other(format!("取不到随机数：{e}")))?;
    Ok(bytes.iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect())
}

/// 只读账号。文件里有、对得上这个库且不要求 `fresh` 就直接用，否则用 root 重新定义一次。
pub async fn viewer(root: &Path, t: &DbTarget, fresh: bool) -> Result<Auth, DbError> {
    let _one_at_a_time = viewer_lock().lock().await;
    let path = site_paths::db_viewer_json(root);
    if !fresh && let Some(auth) = saved_viewer(root, t) {
        return Ok(auth);
    }
    let password = random_password()?;
    let sql = format!("DEFINE USER OVERWRITE {VIEWER_USER} ON DATABASE PASSWORD {} ROLES VIEWER;", surreal_cbor::string_literal(&password));
    let failed = |why: String| DbError::Auth(format!("建不了只读账号：{why}"));
    match rpc(t, &Auth::Root, &sql, Vec::new(), SHORT_TIMEOUT).await {
        Ok(RpcReply::Statements(s)) if s.len() == 1 && s[0].ok => {}
        Ok(RpcReply::Statements(s)) => {
            let why = s.first().map(|x| match &x.result {
                Cbor::Text(m) => m.clone(),
                other => format!("{other:?}"),
            });
            return Err(failed(why.unwrap_or_else(|| "库没有给结果".into())));
        }
        Ok(RpcReply::Error { message, .. }) => return Err(failed(message)),
        Err(DbError::Auth(_)) => return Err(failed("库不认站点配置里的 root 账号（v_user / v_password）".into())),
        Err(e) => return Err(e),
    }
    write_viewer(&path, &ViewerFile { user: VIEWER_USER.into(), password: password.clone(), ns: t.ns.clone(), db: t.db.clone(), created_at: timefmt::now_iso() })?;
    Ok(Auth::Viewer { pass: password })
}

/// 用只读账号执行；认证失败（口令文件旧了、库重建过）就重建一次账号再试一次。
pub async fn read_rpc(root: &Path, t: &DbTarget, sql: &str, vars: Vec<(String, Cbor)>, timeout: Duration) -> Result<RpcReply, DbError> {
    let auth = viewer(root, t, false).await?;
    match rpc(t, &auth, sql, vars.clone(), timeout).await {
        Err(DbError::Auth(_)) => {
            let auth = viewer(root, t, true).await?;
            rpc(t, &auth, sql, vars, timeout).await.map_err(|e| match e {
                DbError::Auth(m) => DbError::Auth(format!("只读账号认证失败：{m}")),
                other => other,
            })
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("deploy-agent-db-access-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work").join("backend")).unwrap();
        root
    }

    fn configure(root: &Path, stack: &str, dbopt: &str) {
        std::fs::write(root.join("stack.toml"), stack).unwrap();
        std::fs::write(root.join("work").join("backend").join("DbOption.toml"), dbopt).unwrap();
    }

    const DBOPT: &str = "surreal_ns = 1516\nproject_name = \"AvevaMarineSample\"\nv_ip = \"127.0.0.1\"\nv_port = \"8509\"\nv_user = \"root\"\nv_password = \"pw-root\"\n";

    #[test]
    fn the_database_is_found_the_way_stack_ps1_finds_it() {
        let root = temp_root("target");
        assert_eq!(target(&root).unwrap_err().state(), db_state::NOT_CONFIGURED, "没有 stack.toml");
        std::fs::write(root.join("stack.toml"), "[database]\nport = 8509\n").unwrap();
        let e = target(&root).unwrap_err();
        assert!(matches!(&e, DbError::NotConfigured(m) if m.contains("后端配置还没有生成")), "{e:?}");

        configure(&root, "[database]\nport = 8509\nhost = \"0.0.0.0\"\n", DBOPT);
        let t = target(&root).unwrap();
        assert_eq!((t.addr.as_str(), t.ns.as_str(), t.db.as_str()), ("127.0.0.1:8509", "1516", "AvevaMarineSample"));
        assert!(!format!("{t:?}").contains("pw-root"), "口令不进 Debug");

        configure(&root, "[database]\nhost = \"10.0.0.8\"\n[backend]\nwork_dir = \"custom/be\"\n", DBOPT);
        assert!(matches!(target(&root), Err(DbError::NotConfigured(_))), "后端配置在 work_dir 下");
        std::fs::create_dir_all(root.join("custom").join("be")).unwrap();
        std::fs::write(root.join("custom").join("be").join("DbOption.toml"), DBOPT).unwrap();
        assert_eq!(target(&root).unwrap().addr, "10.0.0.8:8009", "远端库照配置的地址连；没写端口用缺省");

        configure(&root, "[database]\nhost = \"::1\"\nport = 8509\n", DBOPT);
        assert_eq!(target(&root).unwrap().addr, "[::1]:8509");
        configure(&root, "[database]\nport = 8509\n", "surreal_ns = 1516\nproject_name = \"X\"\nv_user = \"root\"\n");
        assert!(matches!(target(&root), Err(DbError::NotConfigured(m)) if m.contains("v_password")));
        configure(&root, "[database]\nport = 8509\n", "v_user = \"root\"\nv_password = \"x\"\n");
        assert!(matches!(target(&root), Err(DbError::NotConfigured(m)) if m.contains("surreal_ns")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn chunked_bodies_come_back_whole() {
        assert_eq!(dechunk(b"5\r\nhello\r\n7;ext=1\r\n, world\r\n0\r\n\r\n").unwrap(), b"hello, world");
        assert_eq!(dechunk(b"5\r\nhel"), None, "块没收全");
        assert_eq!(dechunk(b"zz\r\n"), None);
    }

    /// 一个假的 SurrealDB：记下收到的请求头和语句，按 `answer` 给答复。
    struct FakeDb {
        addr: String,
        seen: Arc<Mutex<Vec<(String, String)>>>,
    }

    async fn fake_db(answer: fn(&str, &str) -> (u16, Vec<u8>, bool)) -> FakeDb {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { return };
                let log = log.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head, body) = loop {
                        let n = s.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..p]).to_string();
                            let len: usize = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).and_then(|v| v.parse().ok()).unwrap_or(0);
                            while buf.len() < p + 4 + len {
                                let n = s.read(&mut chunk).await.unwrap_or(0);
                                if n == 0 {
                                    break;
                                }
                                buf.extend_from_slice(&chunk[..n]);
                            }
                            break (head, buf[p + 4..].to_vec());
                        }
                    };
                    let sql = match surreal_cbor::decode(&body) {
                        Ok(Cbor::Map(m)) => m
                            .into_iter()
                            .find_map(|(k, v)| match (k, v) {
                                (Cbor::Text(k), Cbor::Array(p)) if k == "params" => match p.into_iter().next() {
                                    Some(Cbor::Text(sql)) => Some(sql),
                                    _ => None,
                                },
                                _ => None,
                            })
                            .unwrap_or_default(),
                        _ => String::new(),
                    };
                    let (status, reply, hang) = answer(&head, &sql);
                    log.lock().unwrap().push((head, sql));
                    if hang {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                    let out = format!("HTTP/1.1 {status} X\r\nContent-Type: application/cbor\r\nContent-Length: {}\r\n\r\n", reply.len());
                    let _ = s.write_all(out.as_bytes()).await;
                    let _ = s.write_all(&reply).await;
                });
            }
        });
        FakeDb { addr, seen }
    }

    fn ok_reply(result: Cbor) -> Vec<u8> {
        let statement = Cbor::Map(vec![(Cbor::Text("result".into()), result), (Cbor::Text("status".into()), Cbor::Text("OK".into())), (Cbor::Text("time".into()), Cbor::Text("1µs".into()))]);
        surreal_cbor::encode(&Cbor::Map(vec![(Cbor::Text("result".into()), Cbor::Array(vec![statement]))]))
    }

    fn target_at(addr: &str) -> DbTarget {
        DbTarget { addr: addr.into(), ns: "1516".into(), db: "AMS".into(), user: "root".into(), pass: "pw-root".into() }
    }

    #[tokio::test]
    async fn the_viewer_is_created_once_used_with_its_level_headers_and_recreated_after_a_401() {
        // 假库：root 什么都认；只读账号只认最后一次定义的口令（写在一个静态里）
        static PASSWORD: Mutex<String> = Mutex::new(String::new());
        fn answer(head: &str, sql: &str) -> (u16, Vec<u8>, bool) {
            let auth = head.lines().find_map(|l| l.strip_prefix("Authorization: Basic ")).unwrap_or("").to_string();
            if let Some(rest) = sql.strip_prefix("DEFINE USER OVERWRITE deploy_dash_viewer ON DATABASE PASSWORD \"") {
                *PASSWORD.lock().unwrap() = rest.split('"').next().unwrap().to_string();
                return (200, ok_reply(Cbor::Null), false);
            }
            let want = surreal_cbor::base64(format!("{VIEWER_USER}:{}", PASSWORD.lock().unwrap()).as_bytes());
            if auth == want && head.contains("surreal-auth-ns: 1516") && head.contains("surreal-auth-db: AMS") {
                (200, ok_reply(Cbor::Int(1)), false)
            } else {
                (401, b"{\"code\":401}".to_vec(), false)
            }
        }
        let db = fake_db(answer).await;
        let root = temp_root("viewer");
        let t = target_at(&db.addr);

        let reply = read_rpc(&root, &t, "RETURN 1;", Vec::new(), Duration::from_secs(5)).await.unwrap();
        assert!(matches!(&reply, RpcReply::Statements(s) if s[0].result == Cbor::Int(1)));
        let file: ViewerFile = read_viewer(&site_paths::db_viewer_json(&root)).unwrap();
        assert_eq!((file.user.as_str(), file.ns.as_str(), file.db.as_str(), file.password.len()), (VIEWER_USER, "1516", "AMS", 24));

        // 口令文件还在：不再定义
        read_rpc(&root, &t, "RETURN 1;", Vec::new(), Duration::from_secs(5)).await.unwrap();
        let defines = || db.seen.lock().unwrap().iter().filter(|(_, sql)| sql.starts_with("DEFINE USER")).count();
        assert_eq!(defines(), 1);
        let root_auth = surreal_cbor::base64(b"root:pw-root");
        assert!(db.seen.lock().unwrap().iter().any(|(h, sql)| sql.starts_with("DEFINE USER") && h.contains(&root_auth) && !h.contains("surreal-auth-ns")), "建账号用 root，不带层级头");

        // 库重建过（口令不对了）：401 一次就重建一次，再试成功
        *PASSWORD.lock().unwrap() = "something-else".into();
        read_rpc(&root, &t, "RETURN 1;", Vec::new(), Duration::from_secs(5)).await.unwrap();
        assert_eq!(defines(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn a_root_account_the_database_rejects_is_reported_and_never_replaced_by_root() {
        fn answer(_: &str, _: &str) -> (u16, Vec<u8>, bool) {
            (401, b"{\"code\":401}".to_vec(), false)
        }
        let db = fake_db(answer).await;
        let root = temp_root("rootbad");
        let e = read_rpc(&root, &target_at(&db.addr), "SELECT * FROM pe;", Vec::new(), Duration::from_secs(5)).await.unwrap_err();
        assert!(matches!(&e, DbError::Auth(m) if m.contains("建不了只读账号")), "{e:?}");
        assert!(db.seen.lock().unwrap().iter().all(|(_, sql)| !sql.starts_with("SELECT")), "只读账号建不起来时不拿 root 去查");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn down_slow_and_oversized_databases_say_so() {
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().to_string();
        let e = rpc(&target_at(&free), &Auth::Root, "RETURN 1;", Vec::new(), Duration::from_secs(5)).await.unwrap_err();
        assert_eq!(e.state(), db_state::DB_DOWN, "{e:?}");

        fn slow(_: &str, _: &str) -> (u16, Vec<u8>, bool) {
            (200, ok_reply(Cbor::Int(1)), true)
        }
        let db = fake_db(slow).await;
        let e = rpc(&target_at(&db.addr), &Auth::Root, "SLEEP 1m;", Vec::new(), Duration::from_millis(300)).await.unwrap_err();
        assert_eq!(e, DbError::Timeout);

        fn huge(_: &str, _: &str) -> (u16, Vec<u8>, bool) {
            (200, ok_reply(Cbor::Bytes(vec![7; 64 * 1024])), false)
        }
        let db = fake_db(huge).await;
        let reply = http(&db.addr, "POST", "/rpc", &[], b"", Duration::from_secs(5), 1024).await;
        assert_eq!(reply.unwrap_err(), DbError::TooLarge);
        let reply = http(&db.addr, "POST", "/rpc", &[], b"", Duration::from_secs(5), REPLY_MAX_BYTES).await.unwrap();
        assert!(reply.body.len() > 64 * 1024);
    }
}
