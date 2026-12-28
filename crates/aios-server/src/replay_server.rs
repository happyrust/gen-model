//! Dedicated libtest child for an isolated incremental replay. The protocol is
//! private to tests/increment_replay/harness.rs and never issues SITE tickets.
use std::io::Read;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, ensure};
use axum::body::Body;
use axum::http::{HeaderValue, Method, Request, header};

const MARKER: &str = "x-aios-replay-child";
static ACTIVE: OnceLock<LocalWrites> = OnceLock::new();

#[derive(serde::Deserialize)]
struct Launch {
    project_root: PathBuf,
    http_port: u16,
    db_port: u16,
    marker: String,
}

struct LocalWrites {
    shadow: PathBuf,
    marker: HeaderValue,
}

fn marked(root: &Path) -> bool {
    root.join(".increment-shadow")
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_file())
}

impl Launch {
    fn validate(self, project: &Path, http: SocketAddr, db: SocketAddr) -> Result<LocalWrites> {
        ensure!(
            self.http_port != 0
                && self.db_port != 0
                && self.http_port != self.db_port
                && http == SocketAddr::from((Ipv4Addr::LOCALHOST, self.http_port))
                && db == SocketAddr::from((Ipv4Addr::LOCALHOST, self.db_port)),
            "回放只允许本次分配的本机 HTTP 和数据库端口"
        );
        ensure!(
            self.project_root.is_absolute()
                && project.is_absolute()
                && self.project_root.symlink_metadata()?.is_dir()
                && project.symlink_metadata()?.is_dir(),
            "回放工程根必须为绝对路径下的实体目录"
        );
        let shadow = self.project_root.canonicalize()?;
        ensure!(
            shadow == project.canonicalize()? && marked(&shadow),
            "project_path 必须指向本次带 .increment-shadow 标记的影子工程"
        );
        ensure!(
            self.marker.len() == 32 && self.marker.bytes().all(|b| b.is_ascii_hexdigit()),
            "回放子进程标记无效"
        );
        let mut marker = HeaderValue::from_str(&self.marker)?;
        marker.set_sensitive(true);
        Ok(LocalWrites { shadow, marker })
    }
}

impl LocalWrites {
    fn allows(&self, request: &Request<Body>) -> bool {
        let headers = request.headers();
        request.method() == Method::POST
            && matches!(
                request.uri().path(),
                "/api/v1/model/generate"
                    | "/api/v1/pbs/rebuild"
                    | "/api/v1/update/execute"
                    | "/api/v1/dbnums/8000/model/rebuild"
                    | "/api/v1/rooms/rebuild"
            )
            && crate::handlers::is_local_peer(request)
            && !headers.contains_key(header::ORIGIN)
            && !headers.contains_key(header::REFERER)
            && !headers
                .keys()
                .any(|key| key.as_str().starts_with("sec-fetch-"))
            && !headers.contains_key(header::AUTHORIZATION)
            && headers.get_all(MARKER).iter().eq([&self.marker])
            && marked(&self.shadow)
    }
}

pub(super) fn allows(request: &Request<Body>) -> bool {
    ACTIVE.get().is_some_and(|policy| policy.allows(request))
}

#[test]
#[ignore = "only started as a dedicated increment_replay child"]
fn serve() -> Result<()> {
    if std::env::var("AIOS_REPLAY_LOCAL_WRITES").as_deref() != Ok("1")
        || !std::env::args().any(|arg| arg == "--exact")
    {
        return Ok(());
    }
    let launch: Launch = serde_json::from_reader(std::io::stdin().lock().take(65536))?;
    const STACK: usize = 64 * 1024 * 1024;
    aios_database::init_host_bridges();
    crate::review::ensure_host_hooks();
    aios_database::process_diagnostics::install_panic_hook();
    aios_database::process_diagnostics::install_crash_handlers();
    let _ = aios_database::tracing_telemetry::init_from_env();
    rayon::ThreadPoolBuilder::new()
        .stack_size(STACK)
        .build_global()?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(STACK)
        .build()?
        .block_on(async {
            let options = aios_database::get_db_option_ext();
            let http = crate::effective_http_api_addr(
                options.http_api_addr.as_deref(),
                &options.server_release_ip,
            );
            let policy = launch.validate(
                Path::new(&options.project_path),
                http.parse()?,
                SocketAddr::new(options.v_ip.parse()?, options.v_port),
            )?;
            ensure!(ACTIVE.set(policy).is_ok(), "回放服务已启动");
            println!("SITE_LOCAL_REPLAY_ACTIVE 本机影子工程已启用测试写入");
            crate::run_server(Default::default()).await
        })
}

#[test]
fn only_marked_loopback_posts_to_replay_routes_qualify() {
    use axum::extract::ConnectInfo;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(".increment-shadow");
    std::fs::write(&file, []).unwrap();
    let policy = LocalWrites {
        shadow: dir.path().to_owned(),
        marker: HeaderValue::from_static("child"),
    };
    let request = |path: &str| {
        Request::post(format!("/api/v1/{path}"))
            .extension(ConnectInfo(SocketAddr::from((Ipv4Addr::LOCALHOST, 1))))
            .header(MARKER, "child")
            .body(Body::empty())
            .unwrap()
    };
    for path in [
        "model/generate",
        "pbs/rebuild",
        "update/execute",
        "dbnums/8000/model/rebuild",
        "rooms/rebuild",
    ] {
        let req = request(path);
        assert!(!allows(&req), "普通测试进程默认不放行");
        assert!(policy.allows(&req), "{path}");
    }
    for path in [
        "dbnums/7997/model/rebuild",
        "dbnums/8000/model/ensure",
        "update/execute-batch",
        "model/ensure",
        "queue/pause",
        "rooms/rule",
        "group/write",
    ] {
        assert!(!policy.allows(&request(path)), "{path}");
    }
    let mut req = request("rooms/rebuild");
    for method in [Method::GET, Method::PUT, Method::PATCH, Method::DELETE] {
        *req.method_mut() = method;
        assert!(!policy.allows(&req));
    }
    let mut req = request("model/generate");
    req.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
    req.headers_mut()
        .insert("x-forwarded-for", HeaderValue::from_static("localhost"));
    assert!(!policy.allows(&req));
    req.extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((Ipv4Addr::BROADCAST, 1))));
    assert!(!policy.allows(&req));
    for key in [
        "origin",
        "referer",
        "sec-fetch-site",
        "authorization",
        MARKER,
    ] {
        let mut req = request("update/execute");
        req.headers_mut()
            .insert(key, HeaderValue::from_static("other"));
        assert!(!policy.allows(&req), "{key}");
    }
    let mut req = request("pbs/rebuild");
    req.headers_mut().remove(MARKER);
    assert!(!policy.allows(&req));
    std::fs::remove_file(file).unwrap();
    assert!(!policy.allows(&request("rooms/rebuild")));
}

#[test]
fn requires_same_marked_project_and_both_assigned_local_ports() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let launch = || Launch {
        project_root: dir.path().to_owned(),
        http_port: 1,
        db_port: 2,
        marker: "a".repeat(32),
    };
    let http = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
    let db = SocketAddr::from((Ipv4Addr::LOCALHOST, 2));
    assert!(launch().validate(dir.path(), http, db).is_err());
    for root in [dir.path(), other.path()] {
        std::fs::write(root.join(".increment-shadow"), []).unwrap();
    }
    assert!(launch().validate(dir.path(), http, db).is_ok());
    assert!(launch().validate(other.path(), http, db).is_err());
    assert!(launch().validate(dir.path(), db, http).is_err());
    let public = |port| SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    assert!(launch().validate(dir.path(), public(1), db).is_err());
    assert!(launch().validate(dir.path(), http, public(2)).is_err());
}
