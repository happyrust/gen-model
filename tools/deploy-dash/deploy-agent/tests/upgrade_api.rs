//! 自动升级的端到端单测（U1）：真起一个代理，把设计 4.2–4.7 的端点和 4.3 的验签走一遍。
//!
//! 覆盖验收口径（设计第 10 节 U1）：
//! - 大文件分块传完（这里用 3 MiB，跨 3 块；云服务器上 220 MB 走同一条路）；
//! - 中途断开能接着传（offset 对不上回 409 + `have`）；
//! - 内容改一个字节被拒（`hash_mismatch`，`.part` 删掉）；
//! - 没有密钥被拒、令牌对签名不对被拒、用过的随机数被拒；
//! - 路径把关（`bad_manifest`）与「本机改过不覆盖」（`kept_modified` / `conflicts`）。

use std::net::SocketAddr;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use deploy_agent::backend::{AgentBackend, BackendCommand, BackendEvent, EventSink};
use deploy_agent::mock::{MockBackend, MockOptions};
use deploy_agent::proto::{self, FixtureName};
use deploy_agent::token::{self, Token};
use deploy_agent::upgrade_key::{self, UpgradeKey};
use deploy_agent::{AgentConfig, AgentHandle, start_agent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "fake-token-for-upgrade-tests-0123456789";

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

/// 最小客户端（容错版本）：方法、路径、可选的二进制体、可选的额外头。
async fn try_raw_call(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, String)], body: Option<Vec<u8>>) -> Result<Resp, String> {
    let mut s = TcpStream::connect(addr).await.map_err(|e| format!("connect: {e}"))?;
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nX-Client: TEST-PC\\tester\r\nAuthorization: Bearer {TOKEN}\r\n");
    for (k, v) in headers {
        head += &format!("{k}: {v}\r\n");
    }
    if let Some(b) = &body {
        head += &format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len());
    }
    head += "\r\n";
    s.write_all(head.as_bytes()).await.map_err(|e| format!("write head: {e}"))?;
    if let Some(b) = &body {
        s.write_all(b).await.map_err(|e| format!("write body: {e}"))?;
    }
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).await.map_err(|e| format!("read: {e}"))?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| "应答没有头部结束标记".to_string())?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| format!("缺少状态行：{head}"))?
        .parse::<u16>()
        .map_err(|e| format!("状态码解析失败：{e}"))?;
    Ok(Resp { status, body: String::from_utf8_lossy(&raw[split + 4..]).into_owned() })
}

async fn try_get(addr: SocketAddr, path: &str) -> Result<Resp, String> {
    try_raw_call(addr, "GET", path, &[], None).await
}

/// 最小客户端：方法、路径、可选的二进制体、可选的额外头。
async fn raw_call(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, String)], body: Option<Vec<u8>>) -> Resp {
    try_raw_call(addr, method, path, headers, body).await.unwrap()
}

async fn get(addr: SocketAddr, path: &str) -> Resp {
    raw_call(addr, "GET", path, &[], None).await
}

async fn post_empty(addr: SocketAddr, path: &str) -> Resp {
    raw_call(addr, "POST", path, &[], None).await
}

// ───────────────────────── 夹具 ─────────────────────────

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-upgrade-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn test_config(root: &PathBuf) -> AgentConfig {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.unauthorized_delay = Duration::from_millis(20);
    cfg.long_poll_max = Duration::from_secs(2);
    cfg.write_agent_log = false;
    cfg.headless = true;
    token::write(&cfg.token_path(), &Token::from_text(TOKEN), false).unwrap();
    cfg
}

async fn start(cfg: AgentConfig) -> AgentHandle {
    let backend = MockBackend::new(MockOptions { start: FixtureName::RunningHealthy, ..Default::default() });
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

/// 在根下写一份「已装清单」：两个文件，一个和盘上一致、一个本机改过。
fn write_installed_pkg(root: &std::path::Path) {
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::write(root.join("bin").join("aios-database.exe"), b"old-backend-bytes").unwrap();
    let same = sha(b"old-backend-bytes");
    let modified_disk = b"user-filled-password";
    std::fs::write(root.join("config.toml"), modified_disk).unwrap();
    let declared = sha(b"template-without-password");
    let text = format!(
        r#"{{
  "name": "pkg-test", "version": "v1", "channel": "rc", "created_at": "2026-11-12T09:37:05+08:00",
  "components": [{{"id": "backend", "version": "0.1.44", "path": "bin/aios-database.exe", "sha256": "{same}", "dirty": false, "bytes": 17}}],
  "files": [
    {{"path": "bin/aios-database.exe", "bytes": 17, "sha256": "{same}"}},
    {{"path": "config.toml", "bytes": 25, "sha256": "{declared}"}}
  ]
}}"#
    );
    std::fs::write(root.join("release.json"), text).unwrap();
}

fn sha(bytes: &[u8]) -> String {
    deploy_agent::upgrade_http::sha256_hex(bytes)
}

fn manifest_json(files: &[(&str, &[u8])], release: Option<(&str, &str)>) -> String {
    let list: Vec<String> = files
        .iter()
        .map(|(p, b)| format!(r#"{{"path":"{p}","bytes":{},"sha256":"{}"}}"#, b.len(), sha(b)))
        .collect();
    let rel = match release {
        Some((version, channel)) => format!(r#""release":{{"name":"pkg-test","version":"{version}","channel":"{channel}","created_at":"2026-11-13T00:00:00+08:00"}},"#),
        None => r#""release":null,"#.to_string(),
    };
    format!(r#"{{{rel}"components":[],"files":[{}],"release_json":null,"agent":null}}"#, list.join(","))
}

/// 领随机数 → 用密钥签一份清单 → 交上去。
async fn submit_manifest(addr: SocketAddr, session: &str, key: &UpgradeKey, body: &str) -> Resp {
    let n: proto::UpgradeNonce = post_empty(addr, "/v1/upgrade/nonce").await.json();
    let hash = upgrade_key::body_sha256(body.as_bytes());
    let use_ = format!("{}:{session}", proto::SIGN_USE_MANIFEST);
    let sig = key.sign(&use_, &n.nonce, &hash);
    let headers = [
        (proto::header::KEY_ID, key.key_id()),
        (proto::header::NONCE, n.nonce.clone()),
        (proto::header::SIGNATURE, sig),
    ];
    raw_call(addr, "PUT", &format!("/v1/upgrade/sessions/{session}/manifest"), &headers, Some(body.as_bytes().to_vec())).await
}

/// 传一块：`whole` 是整份内容的 sha 依据（清单里的 sha256 是整份的），`chunk` 是这一块的字节。
async fn put_chunk(addr: SocketAddr, session: &str, whole: &[u8], chunk: &[u8], offset: u64) -> Resp {
    let path = format!("/v1/upgrade/sessions/{session}/blobs/{}?offset={offset}", sha(whole));
    raw_call(addr, "PUT", &path, &[], Some(chunk.to_vec())).await
}

/// 一次传完一整份（小块用）。
async fn put_blob(addr: SocketAddr, session: &str, content: &[u8]) -> Resp {
    put_chunk(addr, session, content, content, 0).await
}

async fn open_session(addr: SocketAddr) -> String {
    let r = post_empty(addr, "/v1/upgrade/sessions").await;
    assert_eq!(r.status, 201, "{}", r.body);
    let c: proto::UpgradeSessionCreated = r.json();
    assert_eq!(c.max_chunk_bytes, proto::MAX_CHUNK_BYTES);
    c.session
}

// ───────────────────────── 测试 ─────────────────────────

#[tokio::test]
async fn without_a_key_upgrade_is_open_by_default() {
    let root = temp_root("nokey");
    write_installed_pkg(&root);
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    let inv: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory").await.json();
    assert!(inv.managed, "根下有 release.json");
    assert_eq!(inv.enabled, inv.managed, "免密钥时 enabled 与 managed 一致");
    assert_eq!(inv.key_id, "");
    assert_eq!(inv.release.as_ref().unwrap().version, "v1");

    // 免密钥：只要令牌就能领随机数、开会话、交清单
    assert_eq!(post_empty(addr, "/v1/upgrade/nonce").await.status, 200);
    let session = open_session(addr).await;
    let body = manifest_json(&[("www/a.js", b"x")], Some(("v2", "rc")));
    let r = raw_call(addr, "PUT", &format!("/v1/upgrade/sessions/{session}/manifest"), &[], Some(body.into_bytes())).await;
    assert_eq!(r.status, 200, "免密钥交清单应当收下：{}", r.body);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn require_key_still_refuses_without_a_key() {
    let root = temp_root("require-key");
    write_installed_pkg(&root);
    let mut cfg = test_config(&root);
    cfg.upgrade.require_key = true;
    let h = start(cfg).await;
    let addr = h.local_addr();

    let inv: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory").await.json();
    assert!(!inv.enabled, "要求密钥却没有 upgrade.key");
    assert_eq!(inv.key_id, "");

    let r = post_empty(addr, "/v1/upgrade/nonce").await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_DISABLED);

    let r = post_empty(addr, "/v1/upgrade/sessions").await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_DISABLED);

    // 交清单也拒（会话号合法，只是没密钥）
    let body = manifest_json(&[("www/a.js", b"x")], Some(("v2", "rc")));
    let r = raw_call(addr, "PUT", "/v1/upgrade/sessions/u20261113-031200-abcd/manifest", &[], Some(body.into_bytes())).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_DISABLED);

    // 下升级任务同样拒
    let job = r#"{"kind":"upgrade","confirm":true,"args":{"upgrade":{"session":"u20261113-031200-abcd"}}}"#;
    let r = raw_call(addr, "POST", "/v1/jobs", &[], Some(job.as_bytes().to_vec())).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_DISABLED);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn not_a_release_package_cannot_open_a_session() {
    let root = temp_root("unmanaged");
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    let inv: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory").await.json();
    assert!(!inv.managed, "根下没有 release.json");
    assert!(!inv.enabled, "enabled 现在是「能升级」：非发布包就是 false（不管有没有密钥）");
    assert_eq!(inv.key_id, key.key_id(), "密钥本身还是有的，指纹照报");

    let r = post_empty(addr, "/v1/upgrade/sessions").await;
    assert_eq!(r.status, 409);
    assert_eq!(r.error(), proto::upgrade_error_code::NOT_MANAGED);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn full_transfer_round_trip_and_ready_state() {
    let root = temp_root("transfer");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    // 3 MiB 的「后端」：跨 3 块传（每块 1 MiB，远小于 8 MiB 上限）
    let big: Vec<u8> = (0..3 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    let body = manifest_json(&[("bin/aios-database.exe", &big), ("www/index.html", b"<html>new</html>")], Some(("v2", "rc")));
    let session = open_session(addr).await;

    let r = submit_manifest(addr, &session, &key, &body).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let s: proto::UpgradeSession = r.json();
    assert_eq!(s.state, proto::UpgradeSessionState::Open);
    assert_eq!(s.missing.len(), 2, "两个内容都要传");
    assert_eq!(s.missing_bytes, big.len() as u64 + "<html>new</html>".len() as u64);
    let plan = s.plan.as_ref().unwrap();
    assert_eq!((plan.add, plan.replace, plan.delete), (1, 1, 0), "www 是新的、后端是替换；config.toml 只在旧清单里但本机改过 → 不删");
    assert!(plan.needs_stop, "换了 bin/ 就要停服务");
    assert_eq!(plan.kept_modified, vec!["config.toml"], "本机改过、新包没它 → 留着不动");
    assert!(plan.conflicts.is_empty());

    // 分块传 big
    let chunk = 1024 * 1024;
    let mut offset = 0u64;
    while offset < big.len() as u64 {
        let end = ((offset as usize) + chunk).min(big.len());
        let ack: proto::UpgradeBlobAck = put_chunk(addr, &session, &big, &big[offset as usize..end], offset).await.json();
        assert!(!ack.complete || end == big.len());
        offset = end as u64;
        assert_eq!(ack.have, offset);
    }
    // 传小的
    let ack: proto::UpgradeBlobAck = put_blob(addr, &session, b"<html>new</html>").await.json();
    assert!(ack.complete);

    // 内容齐了 → ready
    let s: proto::UpgradeSession = get(addr, &format!("/v1/upgrade/sessions/{session}")).await.json();
    assert_eq!(s.state, proto::UpgradeSessionState::Ready, "{}", s.missing_bytes);
    assert!(s.missing.is_empty());

    // 历史是空的（U1 还没有应用）
    let hist: proto::UpgradeHistory = get(addr, "/v1/upgrade/history").await.json();
    assert!(hist.items.is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn resume_after_break_and_offset_mismatch() {
    let root = temp_root("resume");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    let payload = vec![7u8; 4096];
    let body = manifest_json(&[("www/a.js", &payload)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);

    // 传前 1000 字节
    let ack: proto::UpgradeBlobAck = put_chunk(addr, &session, &payload, &payload[..1000], 0).await.json();
    assert_eq!(ack.have, 1000);

    // 断线后从 0 重传：offset 对不上 → 409 + have
    let r = put_chunk(addr, &session, &payload, &payload[..1000], 0).await;
    assert_eq!(r.status, 409, "偏移对不上");
    let ack: proto::UpgradeBlobAck = r.json();
    assert_eq!(ack.have, 1000, "回已经收到的字节数");
    assert!(!ack.complete);

    // 从 have 接着传
    let ack: proto::UpgradeBlobAck = put_chunk(addr, &session, &payload, &payload[1000..], 1000).await.json();
    assert_eq!(ack.have, 4096);
    assert!(ack.complete);

    // 会话状态里也能看到 have（面板断线重连后先问这个）
    let s: proto::UpgradeSession = get(addr, &format!("/v1/upgrade/sessions/{session}")).await.json();
    assert_eq!(s.state, proto::UpgradeSessionState::Ready);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_flipped_byte_is_refused_and_the_part_is_dropped() {
    let root = temp_root("hashbad");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    let good = b"the-real-content";
    let body = manifest_json(&[("www/x.js", good)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);

    // 传同样长度但内容不对的：sha 是 good 的，体是坏的
    let mut bad = good.to_vec();
    bad[0] ^= 0xff;
    let path = format!("/v1/upgrade/sessions/{session}/blobs/{}?offset=0", sha(good));
    let r = raw_call(addr, "PUT", &path, &[], Some(bad)).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.error(), proto::upgrade_error_code::HASH_MISMATCH);

    // .part 已经删掉，重传从头开始
    let ack: proto::UpgradeBlobAck = put_blob(addr, &session, good).await.json();
    assert_eq!(ack.have, good.len() as u64);
    assert!(ack.complete);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn signature_rules() {
    let root = temp_root("sig");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();
    let session = open_session(addr).await;
    let body = manifest_json(&[("www/a.js", b"x")], Some(("v2", "rc")));

    // 没带签名头
    let r = raw_call(addr, "PUT", &format!("/v1/upgrade/sessions/{session}/manifest"), &[], Some(body.as_bytes().to_vec())).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_SIGNATURE);

    // key_id 不对
    let n: proto::UpgradeNonce = post_empty(addr, "/v1/upgrade/nonce").await.json();
    let bad_key = UpgradeKey::generate().unwrap();
    let hash = upgrade_key::body_sha256(body.as_bytes());
    let headers = [
        (proto::header::KEY_ID, bad_key.key_id()),
        (proto::header::NONCE, n.nonce.clone()),
        (proto::header::SIGNATURE, bad_key.sign(&format!("manifest:{session}"), &n.nonce, &hash)),
    ];
    let r = raw_call(addr, "PUT", &format!("/v1/upgrade/sessions/{session}/manifest"), &headers, Some(body.as_bytes().to_vec())).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_KEY_MISMATCH);

    // 签名不对（体被改过）
    let n: proto::UpgradeNonce = post_empty(addr, "/v1/upgrade/nonce").await.json();
    let headers = [
        (proto::header::KEY_ID, key.key_id()),
        (proto::header::NONCE, n.nonce.clone()),
        (proto::header::SIGNATURE, key.sign(&format!("manifest:{session}"), &n.nonce, &hash)),
    ];
    let tampered = body.replace("v2", "v3");
    let r = raw_call(addr, "PUT", &format!("/v1/upgrade/sessions/{session}/manifest"), &headers, Some(tampered.into_bytes())).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_SIGNATURE);

    // 用过的随机数：拿刚才那个（已经作废）
    let n2: proto::UpgradeNonce = post_empty(addr, "/v1/upgrade/nonce").await.json();
    let hash2 = upgrade_key::body_sha256(body.as_bytes());
    let headers = [
        (proto::header::KEY_ID, key.key_id()),
        (proto::header::NONCE, n2.nonce.clone()),
        (proto::header::SIGNATURE, key.sign(&format!("manifest:{session}"), &n2.nonce, &hash2)),
    ];
    assert_eq!(raw_call(addr, "PUT", &format!("/v1/upgrade/sessions/{session}/manifest"), &headers, Some(body.as_bytes().to_vec())).await.status, 200);
    // 同一组头再来一次
    let r = raw_call(addr, "PUT", &format!("/v1/upgrade/sessions/{session}/manifest"), &headers, Some(body.as_bytes().to_vec())).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_NONCE, "随机数用一次就废");

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn path_and_channel_guardrails() {
    let root = temp_root("guard");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let mut cfg = test_config(&root);
    cfg.upgrade.accept_channels = vec!["release".into()];
    let h = start(cfg).await;
    let addr = h.local_addr();
    let session = open_session(addr).await;

    // 路径越界
    let bad = r#"{"release":null,"components":[],"files":[{"path":"../evil.exe","bytes":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}],"release_json":null,"agent":null}"#;
    let r = submit_manifest(addr, &session, &key, bad).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.error(), proto::upgrade_error_code::BAD_MANIFEST);
    assert!(r.body.contains("../evil.exe"), "要点名第一个不合格的路径：{}", r.body);

    // stack.toml 不许进清单
    let bad2 = manifest_json(&[("stack.toml", b"x")], None);
    let r = submit_manifest(addr, &session, &key, &bad2).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.error(), proto::upgrade_error_code::BAD_MANIFEST);

    // 渠道不对
    let body = manifest_json(&[("www/a.js", b"x")], Some(("v2", "rc")));
    let r = submit_manifest(addr, &session, &key, &body).await;
    assert_eq!(r.status, 403);
    assert_eq!(r.error(), proto::upgrade_error_code::CHANNEL_REFUSED);

    // 换成收的渠道就好了
    let body = manifest_json(&[("www/a.js", b"x")], Some(("v2", "release")));
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn kept_modified_and_conflicts_are_reported_in_the_plan() {
    let root = temp_root("modified");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();
    let session = open_session(addr).await;

    // 新包没改 config.toml（盘上被本机改过）→ kept_modified
    let keep = manifest_json(&[("config.toml", b"template-without-password")], None);
    let s: proto::UpgradeSession = submit_manifest(addr, &session, &key, &keep).await.json();
    let plan = s.plan.as_ref().unwrap();
    assert_eq!(plan.kept_modified, vec!["config.toml"], "本机改过、包没改 → 留着");
    assert!(plan.conflicts.is_empty());
    assert!(plan.needs_stop, "config.toml 不在 web/www 下面，要停服务");

    // 新包也改了它 → conflicts（不覆盖）
    let session2 = open_session(addr).await;
    let conflict = manifest_json(&[("config.toml", b"template-with-a-new-key")], None);
    let s: proto::UpgradeSession = submit_manifest(addr, &session2, &key, &conflict).await.json();
    let plan = s.plan.as_ref().unwrap();
    assert_eq!(plan.conflicts, vec!["config.toml"], "本机改过、包也改 → 冲突，留着本机的");

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn new_session_supersedes_the_open_one_but_keeps_blobs() {
    let root = temp_root("supersede");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    let first = open_session(addr).await;
    let body = manifest_json(&[("www/a.js", b"content-here")], None);
    assert_eq!(submit_manifest(addr, &first, &key, &body).await.status, 200);
    put_blob(addr, &first, b"content-here").await;

    let second = open_session(addr).await;
    assert_ne!(first, second);
    let s: proto::UpgradeSession = get(addr, &format!("/v1/upgrade/sessions/{first}")).await.json();
    assert_eq!(s.state, proto::UpgradeSessionState::Superseded, "新开会话，旧的作废");

    // 新会话交同一份清单：已经传过的内容不用再传
    let s: proto::UpgradeSession = submit_manifest(addr, &second, &key, &body).await.json();
    assert_eq!(s.state, proto::UpgradeSessionState::Ready, "内容库共用，直接 ready");
    assert!(s.missing.is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn upgrade_jobs_need_a_signature_and_a_ready_session() {
    let root = temp_root("job");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    // 没有签名头 → 403
    for kind in ["upgrade", "rollback"] {
        let body = format!(r#"{{"kind":"{kind}","confirm":true,"args":{{"upgrade":{{"session":"s1"}}}}}}"#);
        let r = raw_call(addr, "POST", "/v1/jobs", &[], Some(body.into_bytes())).await;
        assert_eq!(r.status, 403, "{kind}：{}", r.body);
        assert_eq!(r.error(), proto::upgrade_error_code::UPGRADE_SIGNATURE);
    }

    // 带了签名但会话不存在 → 400
    let body = r#"{"kind":"upgrade","confirm":true,"args":{"upgrade":{"session":"nope"}}}"#;
    let r = post_signed_job(addr, &key, body).await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert!(r.body.contains("没有这个会话"), "{}", r.body);

    // 会话在但内容没齐（不是 ready）→ 400
    let session = open_session(addr).await;
    let m = manifest_json(&[("www/a.js", b"x")], None);
    assert_eq!(submit_manifest(addr, &session, &key, &m).await.status, 200);
    let body = format!(r#"{{"kind":"upgrade","confirm":true,"args":{{"upgrade":{{"session":"{session}"}}}}}}"#);
    let r = post_signed_job(addr, &key, &body).await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert!(r.body.contains("不是 ready"), "{}", r.body);

    // 升级类算危险操作：不带 confirm 也要被拦住
    let body = r#"{"kind":"upgrade","args":{}}"#;
    let r = raw_call(addr, "POST", "/v1/jobs", &[], Some(body.as_bytes().to_vec())).await;
    assert!(r.status == 409 || r.status == 403, "{}", r.body);

    let _ = std::fs::remove_dir_all(&root);
}

/// 带签名下任务（用途 `job`）。
async fn post_signed_job(addr: SocketAddr, key: &UpgradeKey, body: &str) -> Resp {
    let n: proto::UpgradeNonce = post_empty(addr, "/v1/upgrade/nonce").await.json();
    let hash = upgrade_key::body_sha256(body.as_bytes());
    let sig = key.sign(proto::SIGN_USE_JOB, &n.nonce, &hash);
    let headers = [
        (proto::header::KEY_ID, key.key_id()),
        (proto::header::NONCE, n.nonce.clone()),
        (proto::header::SIGNATURE, sig),
    ];
    raw_call(addr, "POST", "/v1/jobs", &headers, Some(body.as_bytes().to_vec())).await
}
#[tokio::test]
async fn info_advertises_the_upgrade_capability() {
    let root = temp_root("caps");
    write_installed_pkg(&root);
    let h = start(test_config(&root)).await;
    let info: proto::AgentInfo = get(h.local_addr(), "/v1/info").await.json();
    assert!(info.caps.iter().any(|c| c == proto::CAP_UPGRADE), "caps 里要有 upgrade.v1：{:?}", info.caps);
    assert!(info.caps.iter().any(|c| c == proto::CAP_UPGRADE_SKIP_INSTALLED), "caps 里要有 upgrade.skip_installed：{:?}", info.caps);
    let _ = std::fs::remove_dir_all(&root);
}

/// 设计 4.4：服务器上已经有的内容不算缺。同一份包再推一遍、只是换了代理 exe：只缺代理 exe 那一份。
#[tokio::test]
async fn content_already_on_disk_is_not_asked_for() {
    let root = temp_root("skip-installed");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    // 现状：本机改过的文件带「已装清单里记的 sha256」，没改过的不带；release.json 自己的 sha256 也给
    let inv: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory?files=1").await.json();
    let exe = inv.files.iter().find(|f| f.path == "bin/aios-database.exe").expect("清单里有后端");
    assert_eq!(exe.state, proto::UpgradeFileState::Same);
    assert_eq!(exe.installed_sha256, "", "和已装清单一样时不用再给一遍");
    let conf = inv.files.iter().find(|f| f.path == "config.toml").expect("清单里有配置");
    assert_eq!(conf.state, proto::UpgradeFileState::Modified);
    assert_eq!(conf.sha256, sha(b"user-filled-password"), "sha256 是盘上实际的");
    assert_eq!(conf.installed_sha256, sha(b"template-without-password"), "installed_sha256 是已装清单里记的");
    let release_json = std::fs::read(root.join("release.json")).unwrap();
    assert_eq!(inv.release_json_sha256, sha(&release_json));

    // 同一份包（两个文件和已装清单一样，release.json 也是盘上那一份）+ 一个新的代理 exe
    let agent = b"new-agent-exe-bytes";
    let body = format!(
        r#"{{"release":{{"name":"pkg-test","version":"v1","channel":"rc","created_at":"2026-11-12T09:37:05+08:00"}},"components":[],"files":[{{"path":"bin/aios-database.exe","bytes":17,"sha256":"{}"}},{{"path":"config.toml","bytes":25,"sha256":"{}"}}],"release_json":{{"bytes":{},"sha256":"{}"}},"agent":{{"kind":"headless","version":"9.9.9","bytes":{},"sha256":"{}"}}}}"#,
        sha(b"old-backend-bytes"),
        sha(b"template-without-password"),
        release_json.len(),
        sha(&release_json),
        agent.len(),
        sha(agent),
    );
    let session = open_session(addr).await;
    let r = submit_manifest(addr, &session, &key, &body).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let s: proto::UpgradeSession = r.json();
    let plan = s.plan.as_ref().unwrap();
    assert_eq!((plan.add, plan.replace, plan.delete), (0, 0, 0), "文件一个都不用换");
    assert_eq!(plan.kept_modified, vec!["config.toml"]);
    assert_eq!(s.state, proto::UpgradeSessionState::Open);
    assert_eq!(s.missing.len(), 1, "只缺代理 exe：{:?}", s.missing);
    assert_eq!(s.missing[0].sha256, sha(agent));
    assert_eq!(s.missing_bytes, agent.len() as u64, "要传的就是代理 exe 那几个字节");

    // 用不到的内容传上来也不收，并且说清楚「不用传」
    let r = put_blob(addr, &session, b"old-backend-bytes").await;
    assert_eq!(r.status, 404, "{}", r.body);
    assert_eq!(r.error(), proto::upgrade_error_code::NOT_IN_MANIFEST);
    assert!(r.body.contains("不用传"), "{}", r.body);

    // 代理 exe 传完就 ready
    let ack: proto::UpgradeBlobAck = put_blob(addr, &session, agent).await.json();
    assert!(ack.complete);
    let s: proto::UpgradeSession = get(addr, &format!("/v1/upgrade/sessions/{session}")).await.json();
    assert_eq!(s.state, proto::UpgradeSessionState::Ready);
    assert!(s.missing.is_empty());

    let _ = std::fs::remove_dir_all(&root);
}

/// 要的内容盘上别的路径正好有：服务器自己复制进内容库，不让面板传。
#[tokio::test]
async fn content_found_elsewhere_on_disk_is_copied_locally_instead_of_uploaded() {
    let root = temp_root("stage-local");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    // 新包多了一个文件，内容和盘上的 bin/aios-database.exe 一模一样
    let body = manifest_json(
        &[("bin/aios-database.exe", b"old-backend-bytes"), ("bin/copy-of-backend.exe", b"old-backend-bytes"), ("config.toml", b"template-without-password")],
        Some(("v2", "rc")),
    );
    let session = open_session(addr).await;
    let r = submit_manifest(addr, &session, &key, &body).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let s: proto::UpgradeSession = r.json();
    assert_eq!(s.plan.as_ref().unwrap().add, 1, "多出来的那个文件要加");
    assert!(s.missing.is_empty(), "内容盘上就有，不用传：{:?}", s.missing);
    assert_eq!(s.missing_bytes, 0);
    assert_eq!(s.state, proto::UpgradeSessionState::Ready);
    let blob = root.join("run").join("gui").join("upgrade").join("blobs").join(sha(b"old-backend-bytes"));
    assert_eq!(std::fs::read(&blob).unwrap(), b"old-backend-bytes", "内容库里那一份是本机复制来的");
    assert_eq!(std::fs::read(root.join("bin").join("aios-database.exe")).unwrap(), b"old-backend-bytes", "原文件不动");

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn blob_route_accepts_more_than_one_megabyte() {
    let root = temp_root("bigchunk");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    let payload = vec![9u8; 2 * 1024 * 1024]; // 2 MiB > 1 MiB 的常规上限
    let body = manifest_json(&[("www/big.js", &payload)], None);
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);

    let ack: proto::UpgradeBlobAck = put_blob(addr, &session, &payload).await.json();
    assert_eq!(ack.have, payload.len() as u64);
    assert!(ack.complete, "一条 2 MiB 的请求体走通了");

    // 别的路由还是 1 MiB
    let big_json = format!(r#"{{"kind":"doctor","note":"{}"}}"#, "x".repeat(2 * 1024 * 1024));
    let r = raw_call(addr, "POST", "/v1/jobs", &[], Some(big_json.into_bytes())).await;
    assert_eq!(r.status, 413, "非 blob 路由仍是 1 MiB");

    let _ = std::fs::remove_dir_all(&root);
}

// ───────────────── 真起服务的端到端（假 stack.ps1） ─────────────────

/// 造一个能真跑起来的根：假 `stack.ps1`（`up` 成功 / `down` 成功 / 按需失败）+ 一份已装清单。
///
/// 这里不真起数据库，只验「代理会不会照设计 5.4 的顺序停、换、起、写日志、换回」。
fn fake_stack_root(tag: &str, up_fails: bool) -> PathBuf {
    // 假 stack.ps1：up 按 up_fails 决定退出码；down 一律成功
    fake_stack_root_with(tag, if up_fails { 4 } else { 0 }, 0)
}

/// 同上，`up` / `down` 的退出码都能指定。每次调用把命令名记进 `<根>\run\stack-calls.log`，测试拿它看代理到底跑了哪几条。
fn fake_stack_root_with(tag: &str, up_exit: i32, down_exit: i32) -> PathBuf {
    let root = temp_root(tag);
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::write(root.join("bin").join("aios-database.exe"), b"old-backend").unwrap();
    let old = sha(b"old-backend");
    std::fs::write(
        root.join("release.json"),
        format!(
            r#"{{"name":"pkg","version":"v1","channel":"rc","created_at":"2026-11-12T09:37:05+08:00",
"components":[{{"id":"backend","version":"0.1.44","path":"bin/aios-database.exe","sha256":"{old}","dirty":false,"bytes":11}}],
"files":[{{"path":"bin/aios-database.exe","bytes":11,"sha256":"{old}"}}]}}"#
        ),
    )
    .unwrap();
    #[cfg(windows)]
    {
        let script = format!(
            "param([Parameter(Position=0)][string]$Command = 'help', [string]$Config = '', [switch]$NoInit)\r\n\
Write-Output \"fake: $Command\"\r\n\
$callLog = Join-Path $PSScriptRoot 'run\\stack-calls.log'\r\n\
if (Test-Path -LiteralPath (Split-Path -Parent $callLog)) {{ Add-Content -LiteralPath $callLog -Value $Command }}\r\n\
if ($Command -eq 'up') {{ Write-Output 'fake: starting services'; exit {up_exit} }}\r\n\
if ($Command -eq 'down') {{ Write-Output 'fake: stopping services'; exit {down_exit} }}\r\n\
exit 0\r\n"
        );
        std::fs::write(root.join("stack.ps1"), script).unwrap();
    }
    #[cfg(not(windows))]
    {
        let script = format!(
            "#!/usr/bin/env bash\n\
cmd=\"${{1:-help}}\"\n\
echo \"fake: $cmd\"\n\
root=\"$(cd \"$(dirname \"$0\")\" && pwd)\"\n\
if [[ -d \"$root/run\" ]]; then echo \"$cmd\" >> \"$root/run/stack-calls.log\"; fi\n\
if [[ \"$cmd\" == \"up\" ]]; then echo 'fake: starting services'; exit {up_exit}; fi\n\
if [[ \"$cmd\" == \"down\" ]]; then echo 'fake: stopping services'; exit {down_exit}; fi\n\
exit 0\n"
        );
        std::fs::write(root.join("stack.sh"), script).unwrap();
    }
    std::fs::write(root.join("stack.toml"), "[project]\nname = \"t\"\n").unwrap();
    root
}

/// 同上，假 `stack.ps1` 还认得 `__lib`（升级等后端空下来时问的那一句 `Get-BackendBusy`）和 `down -Force`。
///
/// 后端手上的活一行一条：问的时候读 `<根>\busy.txt`；`down` 读 `<根>\down-busy.txt`（没有就也读 `busy.txt`），
/// 有活又没带 `-Force` 就照真脚本的样子拒停（退出码 6）。`stack-calls.log` 里记的命令带着 `-Force`。
/// 脚本带 BOM：Windows PowerShell 5.1 才按 UTF-8 读里面的中文。
#[cfg(windows)]
fn fake_stack_root_with_busy(tag: &str, busy: &[&str]) -> PathBuf {
    let root = fake_stack_root(tag, false);
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::write(root.join("busy.txt"), busy.join("\n")).unwrap();
    let script = r#"param([Parameter(Position=0)][string]$Command = 'help', [string]$Config = '', [switch]$NoInit, [switch]$Force)
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding -ArgumentList $false } catch { }
$script:FakeRoot = Split-Path $MyInvocation.MyCommand.Path -Parent
function Read-FakeBusy([string]$Name) {
    $path = Join-Path $script:FakeRoot $Name
    if (-not (Test-Path -LiteralPath $path)) { return @() }
    return @(Get-Content -Encoding UTF8 -LiteralPath $path | Where-Object { $_ })
}
if ($Command -eq '__lib') {
    function Get-StackConfig($p) { return @{ Root = $script:FakeRoot } }
    function Read-StackState($c) { return @{ backend = @{ pid = 1 } } }
    function Invoke-Adopt($c, $s, $persist, $names, $quiet) { }
    function Test-RecordedProcess($c, $n, $r) { return @{ Ours = $true } }
    function Get-BackendBusy($c) {
        $reasons = @(Read-FakeBusy 'busy.txt')
        return @{ Known = $true; Busy = ($reasons.Count -gt 0); Reasons = $reasons; NoRecord = $false }
    }
    return
}
$call = $Command
if ($Force) { $call += ' -Force' }
Add-Content -LiteralPath (Join-Path $script:FakeRoot 'run\stack-calls.log') -Value $call
if ($Command -eq 'down' -and -not $Force) {
    $reasons = @(Read-FakeBusy 'busy.txt')
    if (Test-Path -LiteralPath (Join-Path $script:FakeRoot 'down-busy.txt')) { $reasons = @(Read-FakeBusy 'down-busy.txt') }
    if ($reasons.Count -gt 0) {
        Write-Output "stack down —— fake"
        Write-Output "✗ 后端正在忙，这一次什么都没有停。它手上的活："
        foreach ($reason in $reasons) { Write-Output "    · $reason" }
        Write-Output "  下一步：等它做完再停；确实要现在停：stack down -Force"
        Write-Output "          （双击「停止」的话，窗口最后会用英文问一句要不要照停，输入 Y 回车就是它。）"
        exit 6
    }
}
Write-Output "fake: $call"
exit 0
"#;
    std::fs::write(root.join("stack.ps1"), format!("\u{feff}{script}")).unwrap();
    root
}

/// 喂固定快照的后端：升级流程要读快照判「服务在不在跑、检查过没过」。
/// 用 `ScriptedBackend` 一样的路子（`EventSink` 推事件），每 150 毫秒推一次。
struct StaticBackend {
    snap: deploy_agent::backend::StackState,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl AgentBackend for StaticBackend {
    fn start(&mut self, sink: EventSink) {
        let s = self.snap.clone();
        let stop = self.stop.clone();
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = sink.send(BackendEvent::Snapshot(Box::new(s.clone())));
                std::thread::sleep(Duration::from_millis(150));
            }
        });
    }
    fn send(&self, _cmd: BackendCommand) {}
    fn shutdown(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    fn label(&self) -> &'static str {
        "真实服务（stack）"
    }
}

fn healthy_state() -> deploy_agent::backend::StackState {
    let svc = |svc: proto::SvcName, port: u16| deploy_agent::backend::ServiceState {
        svc,
        enabled: true,
        state: proto::SvcState::Ok,
        reason_code: proto::ReasonCode::None,
        reason: String::new(),
        checked: String::new(),
        next: String::new(),
        port,
        pid: 4000 + port as u32,
        ours: true,
        started_at: Some(std::time::SystemTime::now()),
        version: String::new(),
        log: String::new(),
    };
    deploy_agent::backend::StackState {
        generated_at: std::time::SystemTime::now(),
        elapsed_ms: 12,
        stack_version: "0.4.0".into(),
        first_run: false,
        name: "plant-stack".into(),
        root: "D:\\<根>".into(),
        project: None,
        urls: proto::Urls::default(),
        lock: Default::default(),
        backend: Some(proto::BackendHealth { status: "ok".into(), storage_caught_up: true, worker_idle_secs: 30, queue_paused: true, ..Default::default() }),
        backend_config_generated: true,
        drift: vec![],
        guard: Default::default(),
        backend_exe_note: String::new(),
        services: vec![svc(proto::SvcName::Database, 8009), svc(proto::SvcName::Backend, 8022)],
    }
}

fn stopped_state() -> deploy_agent::backend::StackState {
    let mut snap = healthy_state();
    snap.backend = None;
    for service in &mut snap.services {
        service.state = proto::SvcState::Stopped;
        service.reason_code = proto::ReasonCode::NotRunning;
        service.pid = 0;
        service.started_at = None;
        service.ours = false;
    }
    snap
}

/// 起一个「真实服务」身份的代理（后端喂固定快照），跑升级流程。
async fn start_static(root: &PathBuf) -> AgentHandle {
    start_static_with_state(root, healthy_state()).await
}

async fn start_static_with_state(root: &PathBuf, snap: deploy_agent::backend::StackState) -> AgentHandle {
    let mut cfg = test_config(root);
    cfg.headless = true;
    let backend = StaticBackend { snap, stop: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)) };
    let h = start_agent(cfg, Box::new(backend)).await.unwrap();
    wait_ready(h.local_addr()).await;
    h
}

/// 等任务结束。
async fn wait_job_done(addr: SocketAddr, id: u64, secs: u64) -> proto::JobDetail {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let r = get(addr, &format!("/v1/jobs/{id}")).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let d: proto::JobDetail = r.json();
        if !d.job.state.is_active() || Instant::now() > deadline {
            return d;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn real_upgrade_replaces_files_and_writes_history() {
    let root = fake_stack_root("e2e-ok", false);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start_static(&root).await;
    let addr = h.local_addr();

    // 交清单 + 传内容
    let new_bytes = b"new-backend-binary";
    let body = manifest_json(&[("bin/aios-database.exe", new_bytes)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);
    let ack: proto::UpgradeBlobAck = put_blob(addr, &session, new_bytes).await.json();
    assert!(ack.complete);

    // 下升级任务
    let job_body = format!(r#"{{"kind":"upgrade","confirm":true,"args":{{"upgrade":{{"session":"{session}","wait_idle_secs":2}}}}}}"#);
    let r = post_signed_job(addr, &key, &job_body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let accepted: proto::JobAccepted = r.json();
    let done = wait_job_done(addr, accepted.job_id, 30).await;

    assert_eq!(done.job.state, proto::JobState::Done, "{}", done.job.message);
    assert_eq!(done.job.exit_code, Some(0), "{}", done.job.message);
    let report = done.job.result.as_ref().and_then(|r| r.upgrade.clone()).expect("要有升级报告");
    assert_eq!(report.outcome, proto::UpgradeOutcome::Ok, "{}", report.message);
    assert_eq!(std::fs::read(root.join("bin").join("aios-database.exe")).unwrap(), new_bytes, "文件换了");

    // 历史里有这一条
    let hist: proto::UpgradeHistory = get(addr, "/v1/upgrade/history").await.json();
    assert_eq!(hist.items.len(), 1);
    assert_eq!(hist.items[0].outcome, proto::UpgradeOutcome::Ok);

    // 现状里 can_rollback 变成真（有日志了）
    let inv: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory").await.json();
    assert!(inv.can_rollback);

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn real_upgrade_that_cannot_start_rolls_back() {
    let root = fake_stack_root("e2e-fail", true); // up 退出码 4
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start_static(&root).await;
    let addr = h.local_addr();

    let new_bytes = b"broken-backend";
    let body = manifest_json(&[("bin/aios-database.exe", new_bytes)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);
    put_blob(addr, &session, new_bytes).await;

    let job_body = format!(r#"{{"kind":"upgrade","confirm":true,"args":{{"upgrade":{{"session":"{session}","wait_idle_secs":2}}}}}}"#);
    let r = post_signed_job(addr, &key, &job_body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let accepted: proto::JobAccepted = r.json();
    let done = wait_job_done(addr, accepted.job_id, 40).await;

    let report = done.job.result.as_ref().and_then(|r| r.upgrade.clone()).expect("要有升级报告");
    // up 失败 → 换回；换回后还要再起一次（也失败，因为假脚本恒 4）→ outcome 是 Failed
    assert!(matches!(report.outcome, proto::UpgradeOutcome::RolledBack | proto::UpgradeOutcome::Failed), "{:?}", report.outcome);
    assert_eq!(report.failed_step, proto::failed_step::UP);
    assert_eq!(std::fs::read(root.join("bin").join("aios-database.exe")).unwrap(), b"old-backend", "文件换回旧版");

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn real_upgrade_whose_down_fails_starts_services_again_and_writes_history() {
    // 真机上见过：`stack down` 把服务停掉了，最后才报错退出（退出码 1）。文件一个没换，但服务不能就这么停着。
    let root = fake_stack_root_with("e2e-downfail", 0, 1);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start_static(&root).await;
    let addr = h.local_addr();

    let new_bytes = b"new-backend-binary";
    let body = manifest_json(&[("bin/aios-database.exe", new_bytes)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);
    put_blob(addr, &session, new_bytes).await;

    let job_body = format!(r#"{{"kind":"upgrade","confirm":true,"args":{{"upgrade":{{"session":"{session}","wait_idle_secs":2}}}}}}"#);
    let r = post_signed_job(addr, &key, &job_body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let accepted: proto::JobAccepted = r.json();
    let done = wait_job_done(addr, accepted.job_id, 40).await;

    assert_eq!(done.job.exit_code, Some(2), "{}", done.job.message);
    let report = done.job.result.as_ref().and_then(|r| r.upgrade.clone()).expect("要有升级报告");
    assert_eq!(report.outcome, proto::UpgradeOutcome::Failed, "{}", report.message);
    assert_eq!(report.failed_step, proto::failed_step::DOWN);
    assert!(report.message.contains("服务已经恢复运行"), "{}", report.message);
    assert!(report.downtime_ms.is_some(), "服务回来了，要有停服时长");
    assert_eq!(std::fs::read(root.join("bin").join("aios-database.exe")).unwrap(), b"old-backend", "文件一个都没换");

    // 停失败以后，代理真的又跑了一次 up
    let log = std::fs::read_to_string(root.join("run").join("stack-calls.log")).unwrap_or_default();
    let calls: Vec<&str> = log.lines().map(str::trim).filter(|l| matches!(*l, "up" | "down")).collect();
    assert_eq!(calls, vec!["down", "up"], "停失败以后要把服务拉回来：{log}");

    // 这次失败在历史里，也是「上一次结果」
    let hist: proto::UpgradeHistory = get(addr, "/v1/upgrade/history").await.json();
    assert_eq!(hist.items.len(), 1);
    assert_eq!(hist.items[0].failed_step, proto::failed_step::DOWN);
    let inv: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory").await.json();
    assert_eq!(inv.last.map(|r| r.failed_step), Some(proto::failed_step::DOWN.to_string()));
    assert!(!inv.can_rollback, "没换过文件，没有可回的版本");

    let _ = std::fs::remove_dir_all(&root);
}

/// 交清单、传内容、下升级任务（把 `bin/aios-database.exe` 换成 `new_bytes`），等它结束，返回报告。
#[cfg(windows)]
async fn upgrade_backend_exe(root: &PathBuf, new_bytes: &[u8]) -> (AgentHandle, proto::UpgradeReport) {
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(root, &key, false).unwrap();
    let h = start_static(root).await;
    let addr = h.local_addr();
    let body = manifest_json(&[("bin/aios-database.exe", new_bytes)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);
    put_blob(addr, &session, new_bytes).await;
    let job_body = format!(r#"{{"kind":"upgrade","confirm":true,"args":{{"upgrade":{{"session":"{session}","wait_idle_secs":20}}}}}}"#);
    let r = post_signed_job(addr, &key, &job_body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let accepted: proto::JobAccepted = r.json();
    let done = wait_job_done(addr, accepted.job_id, 60).await;
    let report = done.job.result.as_ref().and_then(|r| r.upgrade.clone()).expect("要有升级报告");
    (h, report)
}

/// 代理跑过的 `up` / `down`（带着 `-Force`）。
#[cfg(windows)]
fn stack_calls(root: &Path) -> Vec<String> {
    let log = std::fs::read_to_string(root.join("run").join("stack-calls.log")).unwrap_or_default();
    log.lines().map(str::trim).filter(|l| l.starts_with("up") || l.starts_with("down")).map(String::from).collect()
}

#[cfg(windows)]
#[tokio::test]
async fn real_upgrade_with_only_queued_rows_in_a_paused_queue_stops_with_force() {
    // 2026-11-21 腾讯云：队列暂停着、里面排着一行，`stack down` 不带 -Force 就拒停（退出码 6），升级一次都成不了
    let root = fake_stack_root_with_busy("e2e-queued", &["队列里排着、还没跑：库 7352（model_only，design）"]);
    let new_bytes = b"new-backend-binary";
    let (_h, report) = upgrade_backend_exe(&root, new_bytes).await;

    assert_eq!(report.outcome, proto::UpgradeOutcome::Ok, "{}", report.message);
    assert_eq!(std::fs::read(root.join("bin").join("aios-database.exe")).unwrap(), new_bytes, "文件换了");
    assert_eq!(stack_calls(&root), vec!["down -Force", "up"]);
    assert!(report.stopped_services && report.downtime_ms.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(windows)]
#[tokio::test]
async fn real_upgrade_whose_down_refuses_stops_nothing_and_says_why() {
    // 问的时候后端还闲，轮到 `stack down` 时又接了活：它在动任何一个服务之前就拒停（退出码 6）。
    // 2026-11-21 腾讯云那次拒停以后，代理又跑了一次 up、报告写「停过服务」、原因是一句「输入 Y 回车就是它」。
    let root = fake_stack_root_with_busy("e2e-down-refused", &[]);
    std::fs::write(root.join("down-busy.txt"), "队列里正在跑：库 7997（init）").unwrap();
    let (h, report) = upgrade_backend_exe(&root, b"new-backend-binary").await;

    assert_eq!(report.outcome, proto::UpgradeOutcome::Failed, "{}", report.message);
    assert_eq!(report.failed_step, proto::failed_step::DOWN);
    assert!(report.message.contains("后端正在忙，这一次什么都没有停。它手上的活：队列里正在跑：库 7997（init）"), "{}", report.message);
    assert!(!report.message.contains("输入 Y"), "{}", report.message);
    assert!(!report.stopped_services, "没停过服务");
    assert_eq!(report.downtime_ms, None);
    assert_eq!(std::fs::read(root.join("bin").join("aios-database.exe")).unwrap(), b"old-backend", "文件一个都没换");
    assert_eq!(stack_calls(&root), vec!["down"], "什么都没停，不用拉起来");
    let hist: proto::UpgradeHistory = get(h.local_addr(), "/v1/upgrade/history").await.json();
    assert_eq!(hist.items.len(), 1);
    assert_eq!(hist.items[0].failed_step, proto::failed_step::DOWN);
    assert!(!hist.items[0].stopped_services);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn history_shows_one_item_for_an_upgrade_that_also_swapped_the_agent() {
    let root = temp_root("hist-merge");
    write_installed_pkg(&root);
    // 老版本留下的样子：换完文件旧代理写一行，新代理接管后又写一行（编号、开始时刻一样，都是成功）
    let line = |msg: &str| proto::UpgradeReport {
        id: "0003-u-x".into(),
        kind: proto::JobKindName::Upgrade,
        session: "u-x".into(),
        outcome: proto::UpgradeOutcome::Ok,
        started_at: "2026-11-17T20:31:00+08:00".into(),
        message: msg.into(),
        ..Default::default()
    };
    deploy_agent::upgrade_apply::append_history(&root, &line("升级完成：换了 3 个文件，服务停了 35 秒")).unwrap();
    deploy_agent::upgrade_apply::append_history(&root, &line("升级完成：换了 3 个文件，服务停了 35 秒；代理已升级（0.1.0 → 0.1.1）")).unwrap();

    let h = start(test_config(&root)).await;
    let addr = h.local_addr();
    let hist: proto::UpgradeHistory = get(addr, "/v1/upgrade/history").await.json();
    assert_eq!(hist.items.len(), 1, "同一次升级只出一条：{:?}", hist.items);
    assert!(hist.items[0].message.ends_with("代理已升级（0.1.0 → 0.1.1）"), "留的是补全的那条：{}", hist.items[0].message);
    let inv: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory").await.json();
    assert_eq!(inv.last.map(|r| r.message), Some(hist.items[0].message.clone()), "「上一次结果」和历史第一条是同一条");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn path_traversal_rejected_dual_offset_mismatch_and_audit_ip_client() {
    let root = temp_root("trav-dual");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    // session_id 与 sha256 路径穿越拒绝
    assert_eq!(get(addr, "/v1/upgrade/sessions/..").await.status, 400);
    assert_eq!(get(addr, "/v1/upgrade/sessions/bad:id").await.status, 400);
    assert_eq!(submit_manifest(addr, "..", &key, "{}").await.status, 400);
    let session = open_session(addr).await;
    assert_eq!(raw_call(addr, "PUT", &format!("/v1/upgrade/sessions/{session}/blobs/.."), &[], Some(b"x".to_vec())).await.status, 400);
    assert_eq!(
        post_signed_job(addr, &key, r#"{"kind":"upgrade","confirm":true,"args":{"upgrade":{"session":"../evil"}}}"#).await.status,
        400
    );

    // 409 offset_mismatch 同时兼容 ErrorBody 和 UpgradeBlobAck
    let payload = b"hello-offset-mismatch";
    let body = manifest_json(&[("www/m.js", payload)], Some(("v2", "rc")));
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);
    assert_eq!(put_chunk(addr, &session, payload, &payload[..5], 0).await.status, 200);
    let r = put_chunk(addr, &session, payload, &payload[..5], 0).await;
    assert_eq!(r.status, 409);
    let err_b: proto::ErrorBody = r.json();
    assert_eq!(err_b.error, proto::upgrade_error_code::OFFSET_MISMATCH);
    assert!(!err_b.message.is_empty());
    let ack: proto::UpgradeBlobAck = r.json();
    assert_eq!((ack.have, ack.complete, ack.sha256.as_str()), (5, false, sha(payload).as_str()));

    // audit_upgrade 必须记录 from_ip 和 client
    let audit = std::fs::read_to_string(root.join("logs").join("gui").join("agent-audit.jsonl")).unwrap();
    let man_entry: serde_json::Value = audit
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["action"] == "upgrade.manifest")
        .expect("应有 upgrade.manifest 审计");
    assert_eq!(man_entry["from_ip"], "127.0.0.1");
    assert_eq!(man_entry["client"], "TEST-PC\\tester");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_blob_uploads_are_serialized_safely() {
    let root = temp_root("conc-blob");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let h = start(test_config(&root)).await;
    let addr = h.local_addr();

    let payload: Vec<u8> = (0..128 * 1024).map(|i| (i % 241) as u8).collect();
    let half = payload.len() / 2;
    let body = manifest_json(&[("www/conc.bin", &payload)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);

    // 并发发送 8 个 offset=0 的前半分块：有且仅有一个成功（200），其余全部干净收到 409 offset_mismatch，不会写花 .part 或丢失 state
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let ses = session.clone();
        let pl = payload.clone();
        tasks.push(tokio::spawn(async move { put_chunk(addr, &ses, &pl, &pl[..half], 0).await }));
    }
    let mut ok_200 = 0usize;
    let mut conflict_409 = 0usize;
    for t in tasks {
        let r = t.await.unwrap();
        if r.status == 200 {
            ok_200 += 1;
        } else if r.status == 409 {
            conflict_409 += 1;
            let ack: proto::UpgradeBlobAck = r.json();
            assert_eq!(ack.have, half as u64);
        } else {
            panic!("非预期状态码 {}: {}", r.status, r.body);
        }
    }
    assert_eq!((ok_200, conflict_409), (1, 7));

    // 从 half 续传后半段：完整校验通过并进入 Ready
    let r = put_chunk(addr, &session, &payload, &payload[half..], half as u64).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let ack: proto::UpgradeBlobAck = r.json();
    assert!(ack.complete);
    let s: proto::UpgradeSession = get(addr, &format!("/v1/upgrade/sessions/{session}")).await.json();
    assert_eq!(s.state, proto::UpgradeSessionState::Ready);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

const CRASHED_BACKEND: &[u8] = b"crashed-half-backend";
const RECOVERY_TARGET: &str = "bin/aios-database.exe";

/// 模拟服务已停时换文件中断：磁盘留半更新文件且旧版备份仍在。保留旧日志格式。
fn interrupted_offline_upgrade(root: &std::path::Path) -> deploy_agent::upgrade_apply::Applied {
    use deploy_agent::upgrade_apply::{self, Applied, JournalLine};
    use deploy_agent::upgrade_store as store;

    // 假 stack 只有在 run 存在时才记命令；空记录让“不停服”确实可观测。
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::write(root.join("run/stack-calls.log"), b"").unwrap();
    let crashed = Applied::create(root, 1, "u-crashed").unwrap();
    crashed
        .append(JournalLine {
            op: upgrade_apply::op::BEGIN.into(),
            kind: "upgrade".into(),
            session: "u-crashed".into(),
            services_running: true,
            queue_state_known: Some(false),
            ..Default::default()
        })
        .unwrap();
    let half_sha = sha(CRASHED_BACKEND);
    std::fs::create_dir_all(store::blobs_dir(root)).unwrap();
    std::fs::write(store::blobs_dir(root).join(&half_sha), CRASHED_BACKEND).unwrap();
    upgrade_apply::replace_file(root, &crashed, RECOVERY_TARGET, &half_sha, true).unwrap();
    assert_eq!(std::fs::read(root.join(RECOVERY_TARGET)).unwrap(), CRASHED_BACKEND);
    crashed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_recover_wired_on_startup_and_second_rollback_rejected_409() {
    let root = fake_stack_root("recover-rb", false);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();
    let crashed = interrupted_offline_upgrade(&root);

    // 原服务已停，当前采样也确认全停：允许按日志恢复，但不得擅自启动服务。
    let h = start_static_with_state(&root, stopped_state()).await;
    let addr = h.local_addr();
    assert_eq!(std::fs::read(root.join(RECOVERY_TARGET)).unwrap(), b"old-backend");
    assert!(crashed.finished());
    assert_eq!(std::fs::read(root.join("run/stack-calls.log")).unwrap(), b"");

    let logs: proto::LogsResponse = get(addr, "/v1/logs?source=agent&after=0").await.json();
    assert!(logs.lines.iter().any(|l| l.text.contains("崩溃恢复")), "{:?}", logs.lines);
    let notices: proto::NoticesResponse = get(addr, "/v1/notices?after=0").await.json();
    assert!(notices.notices.iter().any(|n| n.title.contains("中断")), "{:?}", notices.notices);
    let hist: proto::UpgradeHistory = get(addr, "/v1/upgrade/history").await.json();
    assert_eq!(hist.items.len(), 1);
    assert_eq!(hist.items[0].outcome, proto::UpgradeOutcome::RolledBack);

    // 未完成任务恢复后没有有效已提交备份：此刻直接 rollback 必须回 409 nothing_to_rollback
    let rb_empty = post_signed_job(addr, &key, r#"{"kind":"rollback","confirm":true,"args":{"upgrade":{}}}"#).await;
    assert_eq!((rb_empty.status, rb_empty.error()), (409, proto::upgrade_error_code::NOTHING_TO_ROLLBACK.to_string()));

    // 已收尾的日志不得二次恢复。用运行中夹具继续覆盖在线升级、消费备份及第二次 409。
    h.shutdown().await;
    let h = start_static(&root).await;
    let addr = h.local_addr();
    let hist: proto::UpgradeHistory = get(addr, "/v1/upgrade/history").await.json();
    assert_eq!(hist.items.len(), 1);
    let new_bytes = b"new-backend-v2";
    let body = manifest_json(&[("bin/aios-database.exe", new_bytes)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);
    assert!(put_blob(addr, &session, new_bytes).await.status == 200);
    let job_body = format!(r#"{{"kind":"upgrade","confirm":true,"args":{{"upgrade":{{"session":"{session}","wait_idle_secs":2}}}}}}"#);
    let acc: proto::JobAccepted = post_signed_job(addr, &key, &job_body).await.json();
    let done = wait_job_done(addr, acc.job_id, 30).await;
    assert_eq!(done.job.exit_code, Some(0), "{}", done.job.message);
    assert_eq!(std::fs::read(root.join("bin/aios-database.exe")).unwrap(), new_bytes);

    let s_after: proto::UpgradeSession = get(addr, &format!("/v1/upgrade/sessions/{session}")).await.json();
    assert_eq!(s_after.state, proto::UpgradeSessionState::Done);
    let inv: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory").await.json();
    assert!(inv.can_rollback);
    assert!(inv.last.is_some());

    // 第一次回滚：成功回到 old-backend，消费备份并写入 ROLLED_BACK 标记
    let rb1 = post_signed_job(addr, &key, r#"{"kind":"rollback","confirm":true,"args":{"upgrade":{"wait_idle_secs":2}}}"#).await;
    assert_eq!(rb1.status, 202, "{}", rb1.body);
    let rb1_id = rb1.json::<proto::JobAccepted>().job_id;
    let rb1_done = wait_job_done(addr, rb1_id, 30).await;
    assert_eq!(rb1_done.job.exit_code, Some(0), "{}", rb1_done.job.message);
    assert_eq!(std::fs::read(root.join("bin/aios-database.exe")).unwrap(), b"old-backend");

    let inv2: proto::UpgradeInventory = get(addr, "/v1/upgrade/inventory").await.json();
    assert!(!inv2.can_rollback, "唯一备份已被消费");

    // 二次空回滚：必须被 check_upgrade_args 拦截返回 409 nothing_to_rollback
    let rb2 = post_signed_job(addr, &key, r#"{"kind":"rollback","confirm":true,"args":{"upgrade":{}}}"#).await;
    assert_eq!((rb2.status, rb2.error()), (409, proto::upgrade_error_code::NOTHING_TO_ROLLBACK.to_string()), "{}", rb2.body);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_recover_refuses_if_offline_service_is_now_running_then_retries_when_stopped() {
    let root = fake_stack_root("recover-rb-now-running", false);
    let crashed = interrupted_offline_upgrade(&root);
    let backed_up = deploy_agent::upgrade_apply::backup_path(&crashed, RECOVERY_TARGET);

    let h = start_static_with_state(&root, healthy_state()).await;
    let addr = h.local_addr();
    assert_eq!(std::fs::read(root.join(RECOVERY_TARGET)).unwrap(), CRASHED_BACKEND);
    assert_eq!(std::fs::read(&backed_up).unwrap(), b"old-backend");
    assert_eq!(std::fs::read(root.join("run/stack-calls.log")).unwrap(), b"");
    assert!(!crashed.finished(), "保留备份和未完成日志，不能误报成功或消费备份");

    let hist: proto::UpgradeHistory = get(addr, "/v1/upgrade/history").await.json();
    assert_eq!(hist.items.len(), 1);
    let refusal = &hist.items[0];
    assert_eq!(refusal.outcome, proto::UpgradeOutcome::Failed);
    assert!(refusal.rollback.as_ref().is_some_and(|r| !r.ok));
    assert!(refusal.message.contains("原来停着的服务现在在运行"), "{}", refusal.message);
    let notices: proto::NoticesResponse = get(addr, "/v1/notices?after=0").await.json();
    assert!(notices.notices.iter().any(|n| n.kind == proto::NoticeKind::Error && n.message == refusal.message));
    let logs: proto::LogsResponse = get(addr, "/v1/logs?source=agent&after=0").await.json();
    assert!(logs.lines.iter().any(|l| l.text.contains(&refusal.message)));
    h.shutdown().await;

    // 操作者后来停服：重新启动的代理应从保留的同一份备份完成恢复。
    let h = start_static_with_state(&root, stopped_state()).await;
    assert_eq!(std::fs::read(root.join(RECOVERY_TARGET)).unwrap(), b"old-backend");
    assert_eq!(std::fs::read(root.join("run/stack-calls.log")).unwrap(), b"");
    assert!(crashed.finished());
    let hist: proto::UpgradeHistory = get(h.local_addr(), "/v1/upgrade/history").await.json();
    assert_eq!(hist.items.len(), 2);
    assert!(hist.items.iter().any(|r| r.id == refusal.id && r.outcome == proto::UpgradeOutcome::RolledBack));
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_upgrade_in_wait_idle_and_mock_upgrade_fail_and_busy() {
    let root = temp_root("cancel-mockfail");
    write_installed_pkg(&root);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key, false).unwrap();

    // 先从 Stopped 起服务（队列为空，确保只有 mock_upgrade_busy_secs 控制忙碌）
    let cfg = test_config(&root);
    std::fs::create_dir_all(cfg.run_dir()).unwrap();
    std::fs::write(cfg.toml_path(), "mock_upgrade_busy_secs = 15\n").unwrap();
    let backend = MockBackend::new(MockOptions { start: FixtureName::Stopped, ..Default::default() });
    let h = start_agent(cfg, Box::new(backend)).await.unwrap();
    let addr = h.local_addr();
    wait_ready(addr).await;

    let up_r = raw_call(addr, "POST", "/v1/jobs", &[], Some(br#"{"kind":"up","args":{"no_init":true}}"#.to_vec())).await;
    assert_eq!(up_r.status, 202, "{}", up_r.body);
    let up_id = up_r.json::<proto::JobAccepted>().job_id;
    let up_done = wait_job_done(addr, up_id, 20).await;
    assert_eq!(up_done.job.exit_code, Some(0));

    let new_bytes = b"mock-new-backend";
    let body = manifest_json(&[("bin/aios-database.exe", new_bytes)], Some(("v2", "rc")));
    let session = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session, &key, &body).await.status, 200);
    assert_eq!(put_blob(addr, &session, new_bytes).await.status, 200);

    // 下升级任务，在 wait_idle 阶段发起 cancel（mock_upgrade_busy_secs = 15 使其停在 wait_idle）
    let job_body = format!(r#"{{"kind":"upgrade","confirm":true,"args":{{"upgrade":{{"session":"{session}","wait_idle_secs":20}}}}}}"#);
    let r = post_signed_job(addr, &key, &job_body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let jid = r.json::<proto::JobAccepted>().job_id;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let cancel_r = raw_call(addr, "POST", &format!("/v1/jobs/{jid}/cancel"), &[], Some(b"{}".to_vec())).await;
    assert_eq!(cancel_r.status, 202, "wait_idle 阶段应允许取消：{}", cancel_r.body);

    let done = wait_job_done(addr, jid, 10).await;
    assert_eq!(done.job.state, proto::JobState::Cancelled, "{:?}", done.job);
    assert_eq!(std::fs::read(root.join("bin/aios-database.exe")).unwrap(), b"old-backend-bytes", "取消后文件不得被修改");
    let s: proto::UpgradeSession = get(addr, &format!("/v1/upgrade/sessions/{session}")).await.json();
    assert_eq!(s.state, proto::UpgradeSessionState::Ready, "取消后会话保持 ready 可重试");

    // 取消已结束的任务 -> 501
    let cancel_again = raw_call(addr, "POST", &format!("/v1/jobs/{jid}/cancel"), &[], Some(b"{}".to_vec())).await;
    assert_eq!(cancel_again.status, 501);

    // 动态修改 agent.toml 为 mock_upgrade_fail = "swap"（无需重启代理，下一个任务即生效）
    std::fs::write(root.join("run/gui/agent.toml"), "mock_upgrade_fail = \"swap\"\nmock_upgrade_busy_secs = 0\n").unwrap();
    let r2 = post_signed_job(addr, &key, &job_body).await;
    assert_eq!(r2.status, 202, "{}", r2.body);
    let jid2 = r2.json::<proto::JobAccepted>().job_id;
    let done2 = wait_job_done(addr, jid2, 30).await;
    let rep2 = done2.job.result.as_ref().and_then(|r| r.upgrade.as_ref()).expect("应有报告");
    assert_eq!(rep2.outcome, proto::UpgradeOutcome::RolledBack, "{:?}", rep2);
    assert_eq!(rep2.failed_step, proto::failed_step::SWAP);
    assert_eq!(std::fs::read(root.join("bin/aios-database.exe")).unwrap(), b"old-backend-bytes", "swap 失败回滚旧版");

    // mock_upgrade_fail = "down"：服务停掉以后才报错。代理要把服务拉回来，再报失败；文件不动。
    // 上一次任务没成，那个会话已经记成 failed，这里新开一个（内容库里已经有这份内容，再传一遍也无妨）。
    std::fs::write(root.join("run/gui/agent.toml"), "mock_upgrade_fail = \"down\"\nmock_upgrade_busy_secs = 0\n").unwrap();
    let session3 = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &session3, &key, &body).await.status, 200);
    let _ = put_blob(addr, &session3, new_bytes).await;
    let job_body3 = format!(r#"{{"kind":"upgrade","confirm":true,"args":{{"upgrade":{{"session":"{session3}","wait_idle_secs":20}}}}}}"#);
    let r3 = post_signed_job(addr, &key, &job_body3).await;
    assert_eq!(r3.status, 202, "{}", r3.body);
    let jid3 = r3.json::<proto::JobAccepted>().job_id;
    let done3 = wait_job_done(addr, jid3, 90).await;
    let rep3 = done3.job.result.as_ref().and_then(|r| r.upgrade.as_ref()).expect("应有报告");
    assert_eq!(rep3.outcome, proto::UpgradeOutcome::Failed, "{:?}", rep3);
    assert_eq!(rep3.failed_step, proto::failed_step::DOWN);
    assert!(rep3.message.contains("服务已经恢复运行"), "{}", rep3.message);
    let out3: proto::JobOutput = get(addr, &format!("/v1/jobs/{jid3}/output?after=0")).await.json();
    assert!(out3.lines.iter().any(|l| l.text.contains("服务已经停掉，最后才报错")), "模拟的是停掉以后才报错：{:?}", out3.lines);
    let st3: proto::StatusSnapshot = get(addr, "/v1/status").await.json();
    assert!(st3.services.iter().all(|s| matches!(s.state, proto::SvcState::Ok | proto::SvcState::Disabled)), "停掉的服务都拉回来了：{:?}", st3.services);
    assert_eq!(std::fs::read(root.join("bin/aios-database.exe")).unwrap(), b"old-backend-bytes", "down 失败什么都没换");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

struct ChildGuard(Option<std::process::Child>);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upgrade_agent_trial_fail_and_live_takeover_self_update() {
    // 1. 先测试新代理 --self-test 试跑失败保护（agent_trial）
    let root_fail = temp_root("self-trial-fail");
    write_installed_pkg(&root_fail);
    let key = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root_fail, &key, false).unwrap();
    let h = start(test_config(&root_fail)).await;
    let addr = h.local_addr();

    let bad_exe = b"not-a-valid-pe-binary";
    let bad_sha = sha(bad_exe);
    let bad_manifest = format!(
        r#"{{"release":null,"components":[],"files":[],"release_json":null,"agent":{{"kind":"headless","version":"9.9.9","sha256":"{bad_sha}","bytes":{}}}}}"#,
        bad_exe.len()
    );
    let sess_bad = open_session(addr).await;
    assert_eq!(submit_manifest(addr, &sess_bad, &key, &bad_manifest).await.status, 200);
    assert_eq!(put_blob(addr, &sess_bad, bad_exe).await.status, 200);
    let j_bad = format!(r#"{{"kind":"upgrade_agent","confirm":true,"args":{{"upgrade":{{"session":"{sess_bad}"}}}}}}"#);
    let r = post_signed_job(addr, &key, &j_bad).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let jid_bad = r.json::<proto::JobAccepted>().job_id;
    let done_bad = wait_job_done(addr, jid_bad, 20).await;
    let rep_bad = done_bad.job.result.as_ref().and_then(|r| r.upgrade.as_ref()).expect("应有失败报告");
    assert_eq!(rep_bad.outcome, proto::UpgradeOutcome::Failed);
    assert_eq!(rep_bad.failed_step, proto::failed_step::AGENT_TRIAL);
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root_fail);

    // 2. 真进程自更新闭环：拉起复制出来的 deploy-agent-dev.exe，上传带不同 sha256 的有效 PE 副本，走完整 --self-test -> handover.json -> --takeover 交接
    let dev_bin = PathBuf::from(env!("CARGO_BIN_EXE_deploy-agent-dev"));
    let root = temp_root("self-live");
    write_installed_pkg(&root);
    let key2 = UpgradeKey::generate().unwrap();
    upgrade_key::write_key(&root, &key2, false).unwrap();
    let mut cfg2 = test_config(&root);
    cfg2.headless = false; // deploy-agent-dev 的 agent_exe.kind 是 panel
    let _ = cfg2;
    let running_exe = root.join("bin").join("deploy-agent-live.exe");
    std::fs::copy(&dev_bin, &running_exe).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&running_exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // 构造合法的 v2 PE（在末尾追加 8 字节 overlay 数据：保持 PE 可执行与 --self-test 有效，同时改变 sha256）
    let mut v2_bytes = std::fs::read(&dev_bin).unwrap();
    v2_bytes.extend_from_slice(b"TAKEOVER");
    let v2_sha = sha(&v2_bytes);

    let probe_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe_listener.local_addr().unwrap().port();
    drop(probe_listener);
    let live_addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();

    let child = std::process::Command::new(&running_exe)
        .args(["--mock", "--fixture", "running_healthy", "--root"])
        .arg(&root)
        .args(["--listen", &live_addr.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut _guard = ChildGuard(Some(child));

    // 等真代理进程就绪
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(Ok(r)) = tokio::time::timeout(Duration::from_secs(1), try_get(live_addr, "/v1/status")).await
            && r.status == 200
        {
            break;
        }
        assert!(Instant::now() < deadline, "deploy-agent-live.exe 未在 10 秒内就绪");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let inv: proto::UpgradeInventory = get(live_addr, "/v1/upgrade/inventory").await.json();
    let my_kind = inv.agent_exe.unwrap().kind;
    let manifest = format!(
        r#"{{"release":null,"components":[],"files":[],"release_json":null,"agent":{{"kind":"{my_kind}","version":"{}","sha256":"{v2_sha}","bytes":{}}}}}"#,
        deploy_agent::AGENT_VERSION,
        v2_bytes.len()
    );
    let session = open_session(live_addr).await;
    assert_eq!(submit_manifest(live_addr, &session, &key2, &manifest).await.status, 200);
    // 分 4 MiB 块上传 v2_bytes
    let chunk = 4 * 1024 * 1024;
    let mut off = 0usize;
    while off < v2_bytes.len() {
        let end = (off + chunk).min(v2_bytes.len());
        let ack: proto::UpgradeBlobAck = put_chunk(live_addr, &session, &v2_bytes, &v2_bytes[off..end], off as u64).await.json();
        off = end;
        assert_eq!(ack.have, off as u64);
    }

    let job_body = format!(r#"{{"kind":"upgrade_agent","confirm":true,"args":{{"upgrade":{{"session":"{session}"}}}}}}"#);
    let r = post_signed_job(live_addr, &key2, &job_body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let jid = r.json::<proto::JobAccepted>().job_id;

    // 轮询直到新进程接管端口并把交接任务标为 Done
    let ho_deadline = Instant::now() + Duration::from_secs(30);
    let final_job = loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        if let Ok(Ok(jr)) = tokio::time::timeout(Duration::from_secs(2), try_get(live_addr, &format!("/v1/jobs/{jid}"))).await
            && jr.status == 200
        {
            let detail: proto::JobDetail = jr.json();
            if !detail.job.state.is_active() {
                break detail;
            }
        }
        assert!(Instant::now() < ho_deadline, "自更新 --takeover 30 秒内未完成");
    };
    assert_eq!(final_job.job.state, proto::JobState::Done, "{:?}", final_job.job);
    assert_eq!(final_job.job.exit_code, Some(0));
    assert_eq!(deploy_agent::upgrade_store::file_sha256(&running_exe).unwrap(), v2_sha, "磁盘上的 exe 必须已替换为 v2");
    assert!(!deploy_agent::upgrade_http::handover_path(&root).exists(), "handover.json 应已清理");

    // 通过旧端口清理接管后的新进程（按根路径通过 taskkill 或留给 Drop，但旧进程已退出，新进程持有同一实例锁；用 wmic/powershell 或 ping 确认新进程活着然后从 PID 杀掉）
    drop(_guard);
    // 确保新进程也退出再清理目录
    #[cfg(windows)]
    {
        let pat = running_exe.display().to_string().replace('\'', "''");
        let root_pat = root.display().to_string().replace('\'', "''");
        let _ = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "Get-CimInstance Win32_Process | Where-Object {{ $_.ExecutablePath -ieq '{pat}' -or ($_.Name -ieq 'deploy-agent-live.exe' -and $_.CommandLine -like '*{root_pat}*') }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}"
                ),
            ])
            .env_remove("PSModulePath")
            .output();
    }
    #[cfg(unix)]
    {
        if let Ok(target) = std::fs::canonicalize(&running_exe) {
            if let Ok(entries) = std::fs::read_dir("/proc") {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let pid = name.to_string_lossy();
                    if pid.chars().all(|c| c.is_ascii_digit()) {
                        if let Ok(exe) = std::fs::read_link(entry.path().join("exe")) {
                            if exe == target {
                                let _ = std::process::Command::new("kill").args(["-TERM", &pid]).output();
                            }
                        }
                    }
                }
            }
        }
    }
    for _ in 0..10 {
        if std::fs::remove_dir_all(&root).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
