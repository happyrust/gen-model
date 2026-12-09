//! `GET /v1/db/storage-version` 与 `POST /v1/db/storage-version/stamp` 的代理集成测试。
//! 覆盖模拟站点、真实 `/rpc` CBOR 假库（v2 探测、旧版无字段 JSON 回退 v1、缺失/失败探针拒绝伪造、
//! 原子事务防 TOCTOU 竞争、`force+confirm` 保留 `schema_version`）、鉴权/`--no-auth`、`read_only`、`db_write`、
//! 方法校验以及未配置/停库状态。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deploy_agent::backend::{AgentBackend, BackendCommand, BackendEvent, EventSink, ServiceState, StackState};
use deploy_agent::mock::{MockBackend, MockOptions};
use deploy_agent::proto::{self, DbStorageVersionCheck, DbStorageVersionStampResult, FixtureName, ReasonCode, StorageVersionStatus, SvcName, SvcState, Urls};
use deploy_agent::surreal_cbor::{self, Cbor};
use deploy_agent::token::{self, Token};
use deploy_agent::{AgentConfig, start_agent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const TOKEN: &str = "fake-token-storage-version-0123456789";

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Resp {
    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("应答 JSON 解析失败（{e}）：{} {}", self.status, self.body))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn error(&self) -> String {
        self.json::<proto::ErrorBody>().error
    }
}

async fn call(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: Option<&str>) -> Resp {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nX-Client: TEST-PC\\tester\r\n");
    if let Some(t) = token {
        head += &format!("Authorization: Bearer {t}\r\n");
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
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("应答缺少头尾分隔");
    let head_str = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head_str.lines();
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

fn temp_root(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("deploy-agent-sv-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn test_config(root: &Path) -> AgentConfig {
    let mut cfg = AgentConfig::new(root);
    cfg.listen = "127.0.0.1:0".parse().unwrap();
    cfg.single_instance = false;
    cfg.protect_token_file = false;
    cfg.unauthorized_delay = Duration::from_millis(20);
    cfg.long_poll_max = Duration::from_secs(2);
    cfg.write_agent_log = false;
    token::write(&cfg.token_path(), &Token::from_text(TOKEN), false).unwrap();
    cfg
}

async fn wait_ready(addr: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if get(addr, "/v1/status").await.status == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    panic!("代理 5 秒内未就绪");
}

struct ScriptBackend {
    read_only: bool,
}

impl AgentBackend for ScriptBackend {
    fn start(&mut self, sink: EventSink) {
        let svc = |svc: SvcName, port: u16| ServiceState {
            svc,
            enabled: true,
            state: SvcState::Ok,
            reason_code: ReasonCode::None,
            reason: String::new(),
            checked: String::new(),
            next: String::new(),
            port,
            pid: 1000 + u32::from(port),
            ours: true,
            started_at: Some(SystemTime::now()),
            version: String::new(),
            log: String::new(),
        };
        sink.send(BackendEvent::Snapshot(Box::new(StackState {
            generated_at: SystemTime::now(),
            elapsed_ms: 5,
            stack_version: "0.4.0".into(),
            first_run: false,
            name: "sv-test".into(),
            root: String::new(),
            project: None,
            urls: Urls::default(),
            lock: Default::default(),
            backend: None,
            backend_config_generated: true,
            drift: Vec::new(),
            guard: Default::default(),
            backend_exe_note: String::new(),
            services: vec![svc(SvcName::Database, 8009), svc(SvcName::Backend, 8022)],
        })));
    }
    fn send(&self, _cmd: BackendCommand) {}
    fn shutdown(&mut self) {}
    fn label(&self) -> &'static str {
        "storage-version-test"
    }
    fn is_read_only(&self) -> bool {
        self.read_only
    }
}

type FakeRow = Arc<Mutex<Option<Vec<(String, Cbor)>>>>;
type PreTxHook = Arc<Mutex<Option<Box<dyn FnOnce(&mut Option<Vec<(String, Cbor)>>, &mut bool) + Send>>>>;

struct FakeSurrealDb {
    port: u16,
    row: FakeRow,
    pe_non_empty: Arc<Mutex<bool>>,
    on_stamp_tx: PreTxHook,
}

fn cbor_ok_stmt(result: Cbor) -> Cbor {
    Cbor::Map(vec![
        (Cbor::Text("result".into()), result),
        (Cbor::Text("status".into()), Cbor::Text("OK".into())),
        (Cbor::Text("time".into()), Cbor::Text("1µs".into())),
    ])
}

fn cbor_err_stmt(message: String) -> Cbor {
    Cbor::Map(vec![
        (Cbor::Text("result".into()), Cbor::Text(message)),
        (Cbor::Text("status".into()), Cbor::Text("ERR".into())),
        (Cbor::Text("time".into()), Cbor::Text("1µs".into())),
    ])
}

fn cbor_reply(stmts: Vec<Cbor>) -> Vec<u8> {
    surreal_cbor::encode(&Cbor::Map(vec![(Cbor::Text("result".into()), Cbor::Array(stmts))]))
}

fn extract_rpc_params(body: &[u8]) -> (String, Vec<(String, Cbor)>) {
    let Ok(Cbor::Map(entries)) = surreal_cbor::decode(body) else {
        return (String::new(), Vec::new());
    };
    let Some(params) = entries.into_iter().find_map(|(k, v)| match (k, v) {
        (Cbor::Text(k), Cbor::Array(arr)) if k == "params" => Some(arr),
        _ => None,
    }) else {
        return (String::new(), Vec::new());
    };
    let sql = match params.first() {
        Some(Cbor::Text(s)) => s.clone(),
        _ => String::new(),
    };
    let vars = match params.get(1) {
        Some(Cbor::Map(m)) => m
            .iter()
            .filter_map(|(k, v)| match k {
                Cbor::Text(name) => Some((name.clone(), v.clone())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    (sql, vars)
}

fn apply_merge(guard: &mut Option<Vec<(String, Cbor)>>, record_map: Option<Cbor>) {
    let fields = guard.get_or_insert_with(|| vec![("id".into(), Cbor::Text("storage_version:current".into()))]);
    if let Some(Cbor::Map(incoming)) = record_map {
        for (k, v) in incoming {
            let Cbor::Text(key) = k else { continue };
            if let Some(slot) = fields.iter_mut().find(|(ek, _)| *ek == key) {
                slot.1 = v;
            } else {
                fields.push((key, v));
            }
        }
    }
}

async fn spawn_fake_surreal(initial: Option<Vec<(String, Cbor)>>) -> FakeSurrealDb {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let row = Arc::new(Mutex::new(initial));
    let pe_non_empty = Arc::new(Mutex::new(false));
    let on_stamp_tx: PreTxHook = Arc::new(Mutex::new(None));
    let row_ref = row.clone();
    let pe_ref = pe_non_empty.clone();
    let hook_ref = on_stamp_tx.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { return };
            let row_ref = row_ref.clone();
            let pe_ref = pe_ref.clone();
            let hook_ref = hook_ref.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let body = loop {
                    let n = s.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_string();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: ").or_else(|| l.strip_prefix("content-length: ")))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        while buf.len() < p + 4 + len {
                            let n = s.read(&mut chunk).await.unwrap_or(0);
                            if n == 0 {
                                break;
                            }
                            buf.extend_from_slice(&chunk[..n]);
                        }
                        break buf[p + 4..].to_vec();
                    }
                };
                let (sql, vars) = extract_rpc_params(&body);
                let reply = if sql.contains("SELECT * FROM ONLY storage_version:current") {
                    let row_cbor = {
                        let guard = row_ref.lock().unwrap();
                        match guard.as_ref() {
                            None => Cbor::Null,
                            Some(fields) => Cbor::Map(fields.iter().map(|(k, v)| (Cbor::Text(k.clone()), v.clone())).collect()),
                        }
                    };
                    let has_pe = *pe_ref.lock().unwrap();
                    let pe_cbor = if has_pe { Cbor::Array(vec![Cbor::Text("pe:1".into())]) } else { Cbor::Array(Vec::new()) };
                    cbor_reply(vec![cbor_ok_stmt(row_cbor), cbor_ok_stmt(pe_cbor)])
                } else if sql.contains("UPSERT storage_version:current MERGE $record") {
                    let mut guard = row_ref.lock().unwrap();
                    let mut has_pe = pe_ref.lock().unwrap();
                    if let Some(hook) = hook_ref.lock().unwrap().take() {
                        hook(&mut guard, &mut has_pe);
                    }
                    let expected_var = vars.iter().find_map(|(k, v)| match (k.as_str(), v) {
                        ("expected", Cbor::Int(n)) => Some(*n),
                        _ => None,
                    });
                    let record_map = vars.into_iter().find_map(|(k, v)| if k == "record" { Some(v) } else { None });
                    let raw_ver = guard
                        .as_ref()
                        .and_then(|fields| fields.iter().find(|(k, _)| k == "version"))
                        .map(|(_, v)| v.clone());
                    let is_missing = matches!(raw_ver, None | Some(Cbor::Null | Cbor::Undefined | Cbor::Tag(6, _)));
                    let int_ver = match &raw_ver {
                        Some(Cbor::Int(n)) => Some(*n),
                        _ => None,
                    };
                    if sql.contains("STORAGE_VERSION_MISMATCH:")
                        && !is_missing
                        && let Some(exp) = expected_var
                        && int_ver != Some(exp)
                    {
                        let label = int_ver.map_or_else(|| "bad".into(), |c| c.to_string());
                        cbor_reply(vec![
                            cbor_err_stmt("The query was not executed due to a failed transaction".into()),
                            cbor_err_stmt("The query was not executed due to a failed transaction".into()),
                            cbor_err_stmt(format!("An error occurred: STORAGE_VERSION_MISMATCH:{label}")),
                            cbor_err_stmt("The query was not executed due to a failed transaction".into()),
                        ])
                    } else if sql.contains("STORAGE_VERSION_LEGACY_DATA") && is_missing && *has_pe {
                        cbor_reply(vec![
                            cbor_err_stmt("The query was not executed due to a failed transaction".into()),
                            cbor_err_stmt("An error occurred: STORAGE_VERSION_LEGACY_DATA".into()),
                            cbor_err_stmt("The query was not executed due to a failed transaction".into()),
                        ])
                    } else {
                        let prev_cbor = if is_missing { Cbor::Null } else { raw_ver.unwrap_or(Cbor::Null) };
                        let is_forced = !sql.contains("STORAGE_VERSION_MISMATCH:");
                        let did_write = is_forced || is_missing;
                        if did_write {
                            apply_merge(&mut guard, record_map);
                        }
                        let out = Cbor::Map(vec![(Cbor::Text("previous".into()), prev_cbor), (Cbor::Text("written".into()), Cbor::Bool(did_write))]);
                        cbor_reply(vec![cbor_ok_stmt(out)])
                    }
                } else {
                    cbor_reply(vec![cbor_ok_stmt(Cbor::Null)])
                };
                let out = format!("HTTP/1.1 200 OK\r\nContent-Type: application/cbor\r\nContent-Length: {}\r\n\r\n", reply.len());
                let _ = s.write_all(out.as_bytes()).await;
                let _ = s.write_all(&reply).await;
            });
        }
    });
    FakeSurrealDb { port, row, pe_non_empty, on_stamp_tx }
}

fn write_fake_backend_script(root: &Path, json_line: &str, exit_code: i32) -> String {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    #[cfg(windows)]
    {
        let p = bin.join("fake-aios-database.cmd");
        let escaped = json_line.replace('%', "%%");
        let body = if exit_code == 0 {
            format!("@echo off\r\necho {escaped}\r\n")
        } else {
            format!("@echo off\r\necho {escaped}\r\nexit /b {exit_code}\r\n")
        };
        std::fs::write(&p, body).unwrap();
        "bin/fake-aios-database.cmd".into()
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let p = bin.join("fake-aios-database.sh");
        let body = format!("#!/bin/sh\nprintf '%s\\n' '{}'\nexit {exit_code}\n", json_line.replace('\'', "'\\''"));
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        "bin/fake-aios-database.sh".into()
    }
}

fn write_real_site_cfg(root: &Path, port: u16, exe_rel: Option<&str>) {
    let mut stack = format!("[database]\nhost = \"127.0.0.1\"\nport = {port}\n");
    if let Some(exe) = exe_rel {
        stack.push_str(&format!("[backend]\nexe = \"{exe}\"\n"));
    }
    std::fs::write(root.join("stack.toml"), stack).unwrap();
    let be = root.join("work").join("backend");
    std::fs::create_dir_all(&be).unwrap();
    std::fs::write(be.join("DbOption.toml"), "surreal_ns = 1516\nproject_name = \"AMS\"\nv_user = \"root\"\nv_password = \"pw-root\"\n").unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mock_site_check_stamp_matched_and_idempotent() {
    let root = temp_root("mock");
    let backend = MockBackend::new(MockOptions { start: FixtureName::RunningHealthy, ..Default::default() });
    let h = start_agent(test_config(&root), Box::new(backend)).await.unwrap();
    let addr = h.local_addr();
    wait_ready(addr).await;

    let info: proto::AgentInfo = get(addr, "/v1/info").await.json();
    let db_pos = info.caps.iter().position(|c| c == proto::CAP_DB).expect("caps 含 db.v1");
    assert!(info.caps[db_pos + 1..].iter().any(|c| c == proto::CAP_DB_STORAGE_VERSION), "{:?}", info.caps);

    // MockDb::sample() 自带 37 条 pe 行且缺版本号，必须识别为 mismatch 并拒绝非 force 写入
    let first: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!(first.status, StorageVersionStatus::Mismatch);
    assert_eq!(first.stored, None);
    assert_eq!(first.expected, 1);
    assert!(first.reason.contains("pe 表非空"));

    let blocked = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await;
    assert_eq!((blocked.status, blocked.error()), (409, proto::error_code::VERSION_MISMATCH.to_string()));

    let stamped: DbStorageVersionStampResult = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":true,"confirm":true}"#).await.json();
    assert!(stamped.written);
    assert!(stamped.forced);
    assert_eq!(stamped.previous, None);
    assert_eq!(stamped.current, first.expected);

    let after: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!(after.status, StorageVersionStatus::Matched);
    assert_eq!(after.stored, Some(first.expected));

    let again: DbStorageVersionStampResult = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await.json();
    assert!(!again.written);
    assert_eq!(again.previous, Some(first.expected));
    assert_eq!(again.current, first.expected);

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_cbor_v2_probe_missing_mismatch_force_and_toctou_race() {
    let db = spawn_fake_surreal(None).await;
    let root = temp_root("real-v2");
    let exe_rel = write_fake_backend_script(
        &root,
        r#"{"product":"aios-database","version":"0.2.0","model_storage_version":2,"model_storage_shape":"v2","model_storage_rebuild":"rebuild-v2"}"#,
        0,
    );
    write_real_site_cfg(&root, db.port, Some(&exe_rel));
    let h = start_agent(test_config(&root), Box::new(ScriptBackend { read_only: false })).await.unwrap();
    let addr = h.local_addr();
    wait_ready(addr).await;

    // 1. 缺字段静默补写 v2
    let check1: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!(check1.status, StorageVersionStatus::Missing);
    assert_eq!(check1.expected, 2);
    let stamp1: DbStorageVersionStampResult = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await.json();
    assert!(stamp1.written);
    assert!(!stamp1.forced);
    assert_eq!(stamp1.current, 2);

    // 2. 幂等跳过
    let matched_v2: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((matched_v2.status, matched_v2.stored, matched_v2.expected), (StorageVersionStatus::Matched, Some(2), 2));

    // 3. 模拟 TOCTOU 竞争：行被清空后 check 返回 missing，但在无 force stamp 事务前另一个写者写入 v99
    *db.row.lock().unwrap() = None;
    *db.on_stamp_tx.lock().unwrap() = Some(Box::new(|guard, _| {
        *guard = Some(vec![
            ("id".into(), Cbor::Text("storage_version:current".into())),
            ("version".into(), Cbor::Int(99)),
            ("schema_version".into(), Cbor::Int(5)),
            ("shape".into(), Cbor::Text("legacy-shape".into())),
        ]);
    }));
    let toctou = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await;
    assert_eq!((toctou.status, toctou.error()), (409, proto::error_code::VERSION_MISMATCH.to_string()));
    let after_toctou: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((after_toctou.status, after_toctou.stored, after_toctou.schema_version), (StorageVersionStatus::Mismatch, Some(99), Some(5)));

    // 4. force=true 缺少 confirm 回 409 confirm_required
    let need_confirm = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":true,"confirm":false}"#).await;
    assert_eq!((need_confirm.status, need_confirm.error()), (409, proto::error_code::CONFIRM_REQUIRED.to_string()));

    // 5. force=true & confirm=true 覆写为 v2 并保留 schema_version=5
    let forced: DbStorageVersionStampResult = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":true,"confirm":true}"#).await.json();
    assert!(forced.written);
    assert!(forced.forced);
    assert_eq!(forced.previous, Some(99));
    assert_eq!(forced.current, 2);

    let row_after = db.row.lock().unwrap().clone().expect("行仍在");
    assert!(row_after.iter().any(|(k, v)| k == "schema_version" && *v == Cbor::Int(5)), "应保留 schema_version：{row_after:?}");
    let matched: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((matched.status, matched.stored, matched.expected), (StorageVersionStatus::Matched, Some(2), 2));

    // 6. version 为 NULL 时应视作缺失并允许非强制静默写入，同时保留 schema_version=5
    *db.row.lock().unwrap() = Some(vec![
        ("id".into(), Cbor::Text("storage_version:current".into())),
        ("version".into(), Cbor::Null),
        ("schema_version".into(), Cbor::Int(5)),
    ]);
    let null_check: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((null_check.status, null_check.stored), (StorageVersionStatus::Missing, None));
    let null_stamp: DbStorageVersionStampResult = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await.json();
    assert_eq!((null_stamp.state.as_str(), null_stamp.written, null_stamp.previous, null_stamp.current), (proto::db_state::OK, true, None, 2));
    let row_null_after = db.row.lock().unwrap().clone().expect("行仍在");
    assert!(row_null_after.iter().any(|(k, v)| k == "schema_version" && *v == Cbor::Int(5)));

    // 7. version 为损坏文本时，check 返回 mismatch（非 unavailable），非 force 拒写 409，force+confirm 覆写成功并返回 written=true, previous=None
    *db.row.lock().unwrap() = Some(vec![
        ("id".into(), Cbor::Text("storage_version:current".into())),
        ("version".into(), Cbor::Text("bad".into())),
        ("schema_version".into(), Cbor::Int(5)),
    ]);
    let bad_check: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((bad_check.state.as_str(), bad_check.status, bad_check.stored), (proto::db_state::OK, StorageVersionStatus::Mismatch, None));
    assert!(bad_check.reason.contains("格式异常"));
    let bad_unforced = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await;
    assert_eq!((bad_unforced.status, bad_unforced.error()), (409, proto::error_code::VERSION_MISMATCH.to_string()));
    let bad_forced: DbStorageVersionStampResult = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":true,"confirm":true}"#).await.json();
    assert_eq!((bad_forced.state.as_str(), bad_forced.written, bad_forced.forced, bad_forced.previous, bad_forced.current), (proto::db_state::OK, true, true, None, 2));
    let row_bad_after = db.row.lock().unwrap().clone().expect("行仍在");
    assert!(row_bad_after.iter().any(|(k, v)| k == "schema_version" && *v == Cbor::Int(5)));

    // 8. 存量未迁移老库（pe 非空 + 无 storage_version:current 或 version = NULL）：check 报 mismatch 且禁止非 force 写入，确认 force 后保留 schema_version=5
    *db.pe_non_empty.lock().unwrap() = true;
    *db.row.lock().unwrap() = None;
    let legacy_missing_row: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((legacy_missing_row.state.as_str(), legacy_missing_row.status, legacy_missing_row.stored), (proto::db_state::OK, StorageVersionStatus::Mismatch, None));
    assert!(legacy_missing_row.reason.contains("pe 表非空"));
    let legacy_blocked = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await;
    assert_eq!((legacy_blocked.status, legacy_blocked.error()), (409, proto::error_code::VERSION_MISMATCH.to_string()));
    assert!(db.row.lock().unwrap().is_none(), "老库非 force 不得静默写入");

    *db.row.lock().unwrap() = Some(vec![
        ("id".into(), Cbor::Text("storage_version:current".into())),
        ("version".into(), Cbor::Null),
        ("schema_version".into(), Cbor::Int(5)),
    ]);
    let legacy_null_row: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((legacy_null_row.status, legacy_null_row.stored), (StorageVersionStatus::Mismatch, None));
    let legacy_null_blocked = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await;
    assert_eq!((legacy_null_blocked.status, legacy_null_blocked.error()), (409, proto::error_code::VERSION_MISMATCH.to_string()));

    let legacy_forced: DbStorageVersionStampResult = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":true,"confirm":true}"#).await.json();
    assert_eq!((legacy_forced.state.as_str(), legacy_forced.written, legacy_forced.forced, legacy_forced.previous, legacy_forced.current), (proto::db_state::OK, true, true, None, 2));
    let row_legacy_after = db.row.lock().unwrap().clone().expect("行仍在");
    assert!(row_legacy_after.iter().any(|(k, v)| k == "schema_version" && *v == Cbor::Int(5)));

    // 9. TOCTOU 老库并发写入拦截：check 时 pe 为空（missing），但 stamp 事务前另一个连接向 pe 写入了模型行 -> 409 且绝不落盘
    *db.pe_non_empty.lock().unwrap() = false;
    *db.row.lock().unwrap() = None;
    let empty_before_race: DbStorageVersionCheck = get(addr, proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!(empty_before_race.status, StorageVersionStatus::Missing);
    *db.on_stamp_tx.lock().unwrap() = Some(Box::new(|_, pe| {
        *pe = true;
    }));
    let toctou_legacy = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await;
    assert_eq!((toctou_legacy.status, toctou_legacy.error()), (409, proto::error_code::VERSION_MISMATCH.to_string()));
    assert!(db.row.lock().unwrap().is_none(), "TOCTOU 注入 pe 数据后不得静默写版本");

    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_build_info_falls_back_to_v1_while_missing_or_failing_exe_reports_unavailable() {
    // 1. 旧版 BuildInfo JSON（无 model_storage_version）安全视作 v1
    let db1 = spawn_fake_surreal(None).await;
    let root1 = temp_root("legacy-be");
    let exe_rel1 = write_fake_backend_script(&root1, r#"{"product":"aios-database","version":"0.1.60"}"#, 0);
    write_real_site_cfg(&root1, db1.port, Some(&exe_rel1));
    let h1 = start_agent(test_config(&root1), Box::new(ScriptBackend { read_only: false })).await.unwrap();
    wait_ready(h1.local_addr()).await;
    let check_legacy: DbStorageVersionCheck = get(h1.local_addr(), proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((check_legacy.status, check_legacy.expected), (StorageVersionStatus::Missing, 1));
    h1.shutdown().await;
    let _ = std::fs::remove_dir_all(&root1);

    // 2. 找不到 exe -> Unavailable (expected=0)，stamp 返回错误且绝不写入 v1
    let db2 = spawn_fake_surreal(None).await;
    let root2 = temp_root("no-exe");
    write_real_site_cfg(&root2, db2.port, None);
    let h2 = start_agent(test_config(&root2), Box::new(ScriptBackend { read_only: false })).await.unwrap();
    wait_ready(h2.local_addr()).await;
    let check_missing_exe: DbStorageVersionCheck = get(h2.local_addr(), proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((check_missing_exe.status, check_missing_exe.expected, check_missing_exe.state.as_str()), (StorageVersionStatus::Unavailable, 0, proto::db_state::ERROR));
    let stamp_missing_exe: DbStorageVersionStampResult = post(h2.local_addr(), proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await.json();
    assert_eq!((stamp_missing_exe.written, stamp_missing_exe.current, stamp_missing_exe.state.as_str()), (false, 0, proto::db_state::ERROR));
    assert!(db2.row.lock().unwrap().is_none(), "探针失败不能写库");
    h2.shutdown().await;
    let _ = std::fs::remove_dir_all(&root2);

    // 3. exe 返回非 0 退出码 -> Unavailable (expected=0)，stamp 拒绝写库
    let db3 = spawn_fake_surreal(None).await;
    let root3 = temp_root("fail-exe");
    let exe_rel3 = write_fake_backend_script(&root3, r#"{"product":"aios-database"}"#, 2);
    write_real_site_cfg(&root3, db3.port, Some(&exe_rel3));
    let h3 = start_agent(test_config(&root3), Box::new(ScriptBackend { read_only: false })).await.unwrap();
    wait_ready(h3.local_addr()).await;
    let check_fail_exe: DbStorageVersionCheck = get(h3.local_addr(), proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!((check_fail_exe.status, check_fail_exe.expected, check_fail_exe.state.as_str()), (StorageVersionStatus::Unavailable, 0, proto::db_state::ERROR));
    let stamp_fail_exe: DbStorageVersionStampResult = post(h3.local_addr(), proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await.json();
    assert!(!stamp_fail_exe.written);
    assert!(db3.row.lock().unwrap().is_none());
    h3.shutdown().await;
    let _ = std::fs::remove_dir_all(&root3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auth_read_only_db_write_and_method_gates_are_enforced() {
    let db = spawn_fake_surreal(None).await;

    // 1. --no-auth 下依然强制 401，db_write = false 拒写 403，方法/JSON 校验正确
    let root = temp_root("gates-dbw");
    let exe_rel = write_fake_backend_script(&root, r#"{"product":"aios-database","model_storage_version":1}"#, 0);
    write_real_site_cfg(&root, db.port, Some(&exe_rel));
    let mut cfg = test_config(&root);
    cfg.no_auth = true;
    cfg.db_write = false;
    let h = start_agent(cfg, Box::new(ScriptBackend { read_only: false })).await.unwrap();
    let addr = h.local_addr();
    wait_ready(addr).await;

    assert_eq!(call(addr, "GET", proto::paths::DB_STORAGE_VERSION, None, None).await.status, 401);
    assert_eq!(call(addr, "POST", proto::paths::DB_STORAGE_VERSION_STAMP, None, Some("{}")).await.status, 401);

    let m_get = post(addr, proto::paths::DB_STORAGE_VERSION, "{}").await;
    assert_eq!((m_get.status, m_get.header("Allow")), (405, Some("GET")));
    let m_post = get(addr, proto::paths::DB_STORAGE_VERSION_STAMP).await;
    assert_eq!((m_post.status, m_post.header("Allow")), (405, Some("POST")));

    let bad_json = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, "not-json").await;
    assert_eq!((bad_json.status, bad_json.error()), (400, proto::error_code::BAD_REQUEST.to_string()));

    let dbw_init = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await;
    assert_eq!((dbw_init.status, dbw_init.error()), (403, proto::error_code::DB_WRITE_DISABLED.to_string()));
    let dbw_force = post(addr, proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":true,"confirm":true}"#).await;
    assert_eq!((dbw_force.status, dbw_force.error()), (403, proto::error_code::DB_WRITE_DISABLED.to_string()));
    assert!(db.row.lock().unwrap().is_none(), "db_write = false 不得写库");
    h.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);

    // 2. site.read_only == true 返回 501 not_supported
    let root_ro = temp_root("gates-ro");
    let exe_ro = write_fake_backend_script(&root_ro, r#"{"product":"aios-database","model_storage_version":1}"#, 0);
    write_real_site_cfg(&root_ro, db.port, Some(&exe_ro));
    let h_ro = start_agent(test_config(&root_ro), Box::new(ScriptBackend { read_only: true })).await.unwrap();
    wait_ready(h_ro.local_addr()).await;
    let ro_res = post(h_ro.local_addr(), proto::paths::DB_STORAGE_VERSION_STAMP, r#"{"force":false,"confirm":false}"#).await;
    assert_eq!((ro_res.status, ro_res.error()), (501, proto::error_code::NOT_SUPPORTED.to_string()));
    assert!(db.row.lock().unwrap().is_none(), "read_only 不得写库");
    h_ro.shutdown().await;
    let _ = std::fs::remove_dir_all(&root_ro);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unavailable_states_report_not_configured_and_db_down() {
    // 1. 已探测出后端 v1，但未配置 DbOption.toml -> not_configured
    let root_unconf = temp_root("unconf");
    let exe_unconf = write_fake_backend_script(&root_unconf, r#"{"product":"aios-database","model_storage_version":1}"#, 0);
    std::fs::write(root_unconf.join("stack.toml"), format!("[backend]\nexe = \"{exe_unconf}\"\n")).unwrap();
    let h1 = start_agent(test_config(&root_unconf), Box::new(ScriptBackend { read_only: false })).await.unwrap();
    wait_ready(h1.local_addr()).await;
    let check_unconf: DbStorageVersionCheck = get(h1.local_addr(), proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!(check_unconf.status, StorageVersionStatus::Unavailable);
    assert_eq!(check_unconf.state, proto::db_state::NOT_CONFIGURED);
    h1.shutdown().await;
    let _ = std::fs::remove_dir_all(&root_unconf);

    // 2. 已配置但库未监听 -> db_down
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = free.local_addr().unwrap().port();
    drop(free);
    let root_down = temp_root("down");
    let exe_down = write_fake_backend_script(&root_down, r#"{"product":"aios-database","model_storage_version":1}"#, 0);
    write_real_site_cfg(&root_down, dead_port, Some(&exe_down));
    let h2 = start_agent(test_config(&root_down), Box::new(ScriptBackend { read_only: false })).await.unwrap();
    wait_ready(h2.local_addr()).await;
    let check_down: DbStorageVersionCheck = get(h2.local_addr(), proto::paths::DB_STORAGE_VERSION).await.json();
    assert_eq!(check_down.status, StorageVersionStatus::Unavailable);
    assert_eq!(check_down.state, proto::db_state::DB_DOWN);
    h2.shutdown().await;
    let _ = std::fs::remove_dir_all(&root_down);
}
