use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::assertions::{record_identity, refno_u64};
use crate::case::{Case, ProjectSpec, RebuildOrder};

pub fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn read_service_logs(current: &Path) -> String {
    let mut text = String::new();
    let dir = current.parent().unwrap_or(current);
    if let Ok(entries) = fs::read_dir(dir) {
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("stdout") && name.ends_with(".log"))
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Ok(chunk) = fs::read_to_string(&path) {
                text.push_str(&chunk);
                text.push('\n');
            }
        }
    }
    if text.is_empty() {
        fs::read_to_string(current).unwrap_or_default()
    } else {
        text
    }
}

/// 用例目录。本机新录的用例（终稿是本机上的库文件，不进仓库）放在别处，用 `AIOS_REPLAY_CASES_DIR` 指过去；
pub fn cases_dir() -> PathBuf {
    match std::env::var_os("AIOS_REPLAY_CASES_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => repo().join("tests/increment_replay/cases"),
    }
}

pub struct Env {
    pub project_root: PathBuf,
    local_writes: bool,
    pub base_config: PathBuf,
    pub server_exe: PathBuf,
    pub fixture_exe: PathBuf,
    pub surreal_exe: PathBuf,
}

fn bin_file_name(stem: &str) -> String {
    format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

fn find_bin_in_ancestors(current_exe: Option<&Path>, bin_name: &str) -> Option<PathBuf> {
    current_exe.and_then(|exe| {
        exe.ancestors()
            .skip(1)
            .take(5)
            .map(|dir| dir.join(bin_name))
            .find(|candidate| candidate.is_file())
    })
}

fn resolve_server_exe(
    override_path: Option<std::ffi::OsString>,
    current_exe: Option<&Path>,
) -> Result<PathBuf, String> {
    match override_path {
        Some(path) if !path.is_empty() => {
            let p = PathBuf::from(path);
            if !p.is_file() {
                return Err(format!("AIOS_REPLAY_SERVER_EXE 指向的后端程序不在：{}", p.display()));
            }
            Ok(p)
        }
        _ => {
            let bin_name = bin_file_name("aios-database");
            find_bin_in_ancestors(current_exe, &bin_name).ok_or_else(|| {
                format!(
                    "被测的后端程序不在：{}（aios-database 已迁入 crates/aios-server，请先执行 `cargo build -p aios-server --bin aios-database` 或设置 AIOS_REPLAY_SERVER_EXE）",
                    bin_name
                )
            })
        }
    }
}

fn resolve_fixture_exe(
    override_path: Option<std::ffi::OsString>,
    server_exe: &Path,
    current_exe: Option<&Path>,
) -> Result<PathBuf, String> {
    match override_path {
        Some(path) if !path.is_empty() => {
            let p = PathBuf::from(path);
            if !p.is_file() {
                return Err(format!("AIOS_REPLAY_FIXTURE_EXE 指向的夹具程序不在：{}", p.display()));
            }
            Ok(p)
        }
        _ => {
            let bin_name = bin_file_name("db_session_fixture");
            let sibling = server_exe.with_file_name(&bin_name);
            if sibling.is_file() {
                return Ok(sibling);
            }
            find_bin_in_ancestors(current_exe, &bin_name).ok_or_else(|| {
                format!(
                    "会话夹具程序不在：{}（db_session_fixture 已迁入 tools/aios-probes，请先执行 `cargo build -p aios-probes --bin db_session_fixture` 或设置 AIOS_REPLAY_FIXTURE_EXE）",
                    bin_name
                )
            })
        }
    }
}

pub fn python_exe() -> std::ffi::OsString {
    std::env::var_os("AIOS_REPLAY_PYTHON").unwrap_or_else(|| {
        if cfg!(windows) { "python" } else { "python3" }.into()
    })
}

pub fn environment() -> Result<Env, String> {
    let project_root = std::env::var_os("AIOS_REPLAY_PROJECT_ROOT")
        .map(PathBuf::from)
        .ok_or("AIOS_REPLAY_PROJECT_ROOT 未设（影子工程根，见 scripts/replay/New-ShadowProjectRoot.ps1）")?;
    // 工程目录在不在按用例查（`run_case`）：用例可以落在别的工程里（`Case::project`）。
    if !project_root.is_dir() {
        return Err(format!("影子工程根 {} 不在", project_root.display()));
    }
    let base_config = repo().join("DbOption.toml");
    if !base_config.is_file() {
        return Err("仓根没有 DbOption.toml".into());
    }
    let surreal_exe = std::env::var_os("AIOS_REPLAY_SURREAL_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let native = repo().join("bin").join(bin_file_name("surreal"));
            if native.is_file() { native } else { repo().join("bin/surreal.exe") }
        });
    if !surreal_exe.is_file() {
        return Err("缺少 SurrealDB，请将 AIOS_REPLAY_SURREAL_EXE 指向本机程序".into());
    }
    let current_exe = std::env::current_exe().ok();
    let local_writes = std::env::var("AIOS_REPLAY_LOCAL_WRITES").as_deref() == Ok("1");
    if std::env::var("AIOS_REPLAY_SITE_PREFLIGHT").as_deref() == Ok("1")
        && (local_writes || super::auth::ticket_file().is_none())
    {
        return Err("SITE 预检必须使用正常服务和受保护的票据文件".into());
    }
    let server_override = std::env::var_os("AIOS_REPLAY_SERVER_EXE");
    if local_writes {
        if std::env::var_os("AIOS_REPLAY_TICKET_FILE").is_some() {
            return Err("本机隔离回放不能同时提供 SITE 票据，请选择一种验收方式".into());
        }
        if server_override.as_ref().is_none_or(|path| path.is_empty()) {
            return Err("本机回放写入须将 AIOS_REPLAY_SERVER_EXE 指向 aios-server 的 --lib 测试程序".into());
        }
        if !project_root.is_absolute()
            || !project_root.symlink_metadata().is_ok_and(|m| m.is_dir())
            || !project_root.join(".increment-shadow").symlink_metadata().is_ok_and(|m| m.is_file())
        {
            return Err("本机回放写入要求带 .increment-shadow 的独立影子工程绝对路径".into());
        }
    }
    let server_exe = resolve_server_exe(server_override, current_exe.as_deref())?;
    let fixture_exe = resolve_fixture_exe(
        std::env::var_os("AIOS_REPLAY_FIXTURE_EXE"),
        &server_exe,
        current_exe.as_deref(),
    )?;
    Ok(Env {
        project_root,
        local_writes,
        base_config,
        server_exe,
        fixture_exe,
        surreal_exe,
    })
}

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind a loopback port")
        .local_addr()
        .expect("local addr")
        .port()
}

/// 从仓根 DbOption.toml 派生用例配置：只改六个键，其余（模板、文件排除、生成开关）照本机开发配置。
pub fn derive_config(
    base: &Path,
    out: &Path,
    project_root: &Path,
    port: u16,
    surreal_port: u16,
    watch_dbnums: &[u32],
    project_spec: Option<&ProjectSpec>,
    overrides: &BTreeMap<String, Value>,
) {
    let text = fs::read_to_string(base).expect("read base DbOption.toml");
    let project = project_root.to_string_lossy().replace('\\', "/");
    // `included_projects` 不动：ADR-078 之后工程集合由 MDB 的声明派生，那个键已经退役。
    // 库的命名空间跟着工程码走（与 `db_options/DbOption-aps.toml` 同一个口径），库名就是工程名。
    let project_keys: BTreeMap<&str, String> = match project_spec {
        Some(spec) => {
            let priority = if spec.catalogue_project_priority.is_empty() {
                vec![spec.name.clone(), "AvevaCatalogue".to_string()]
            } else {
                spec.catalogue_project_priority.clone()
            };
            let quoted = priority
                .iter()
                .map(|name| format!("\"{name}\""))
                .collect::<Vec<_>>()
                .join(", ");
            BTreeMap::from([
                ("project_name", format!("project_name = \"{}\"", spec.name)),
                ("project_code", format!("project_code = {}", spec.code)),
                ("surreal_ns", format!("surreal_ns = {}", spec.code)),
                ("mdb_name", format!("mdb_name = \"{}\"", spec.mdb)),
                (
                    "catalogue_project_priority",
                    format!("catalogue_project_priority = [{quoted}]"),
                ),
            ])
        }
        None => BTreeMap::new(),
    };
    let mut seen = BTreeMap::new();
    let rewritten: Vec<String> = text
        .lines()
        .map(|line| {
            let key = line.split('=').next().unwrap_or("").trim();
            if let Some(value) = project_keys.get(key) {
                if line.trim_start().starts_with(key) && !line.trim_start().starts_with('#') {
                    seen.insert(key.to_string(), true);
                    return value.clone();
                }
            }
            let replacement = match key {
                "project_path" => Some(format!("project_path = \"{project}\"")),
                "http_api_addr" => Some(format!("http_api_addr = \"127.0.0.1:{port}\"")),
                "watch_dbnums" => Some(format!(
                    "watch_dbnums = [{}]",
                    watch_dbnums
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
                "auto_initialize_new_dbnums" => {
                    Some("auto_initialize_new_dbnums = true".to_string())
                }
                "v_ip" => Some("v_ip = \"127.0.0.1\"".to_string()),
                "v_port" => Some(format!("v_port = {surreal_port}")),
                _ => None,
            };
            match replacement {
                Some(value)
                    if line.trim_start().starts_with(key)
                        && !line.trim_start().starts_with('#') =>
                {
                    seen.insert(key.to_string(), true);
                    value
                }
                _ => line.to_string(),
            }
        })
        .collect();
    for key in [
        "project_path",
        "http_api_addr",
        "watch_dbnums",
        "auto_initialize_new_dbnums",
        "v_ip",
        "v_port",
    ] {
        assert!(
            seen.contains_key(key),
            "仓根 DbOption.toml 里没有键 {key}，派生不了用例配置"
        );
    }
    for key in project_keys.keys() {
        assert!(
            seen.contains_key(*key),
            "仓根 DbOption.toml 里没有键 {key}，派生不了别的工程的用例配置"
        );
    }
    let mut rewritten = rewritten;
    for (key, value) in overrides {
        assert!(
            CONFIG_OVERRIDE_KEYS.contains(&key.as_str()),
            "用例的 config_overrides 里有不放行的键 {key}（放行的：{CONFIG_OVERRIDE_KEYS:?}）"
        );
        let number = value
            .as_u64()
            .unwrap_or_else(|| panic!("config_overrides.{key} 要是非负整数，现在是 {value}"));
        let line = format!("{key} = {number}");
        let existing = rewritten.iter().position(|have| {
            let have = have.trim_start();
            !have.starts_with('#') && have.split('=').next().unwrap_or("").trim() == key
        });
        match existing {
            Some(index) => rewritten[index] = line,
            None => rewritten.push(line),
        }
    }
    fs::write(out, rewritten.join("\n") + "\n").expect("write derived DbOption.toml");
}

/// 用例的 `config_overrides` 放行的键（`DbOption.toml` 的数据面事务上限，见 `src/runtime_exec/tx_limits.rs`）。
pub const CONFIG_OVERRIDE_KEYS: &[&str] = &[
    "data_tx_max_bytes",
    "data_tx_max_write_rows",
    "data_tx_elements",
];

pub fn source_args(case: &Case, run_dir: &Path) -> Vec<String> {
    if let Some(file) = &case.source_file {
        let path = repo().join(file);
        assert!(
            path.is_file(),
            "用例 {} 的 source_file 不在：{}",
            case.name,
            path.display()
        );
        return vec!["--source".into(), path.to_string_lossy().into_owned()];
    }
    if let Some(zip_spec) = &case.source_zip {
        let zip_path = repo().join(&zip_spec.path);
        let file = fs::File::open(&zip_path)
            .unwrap_or_else(|e| panic!("open {}: {e}", zip_path.display()));
        let mut archive = zip::ZipArchive::new(file).expect("zip archive");
        let mut entry = archive
            .by_name(&zip_spec.entry)
            .unwrap_or_else(|e| panic!("zip 条目 {}: {e}", zip_spec.entry));
        let out = run_dir.join("final_db");
        let mut target = fs::File::create(&out).expect("create final_db");
        std::io::copy(&mut entry, &mut target).expect("extract final");
        return vec!["--source".into(), out.to_string_lossy().into_owned()];
    }
    if let Some(dir) = &case.fixture_dir {
        return vec![
            "--fixture".into(),
            repo().join(dir).to_string_lossy().into_owned(),
        ];
    }
    panic!(
        "用例 {} 没有终稿来源（source_file / source_zip / fixture_dir 三选一）",
        case.name
    );
}

pub fn run_fixture_tool(exe: &Path, args: &[String]) -> Value {
    let output = Command::new(exe)
        .env_remove("AIOS_REPLAY_TICKET_FILE")
        .env_remove("PLANT_SITE_TICKET_SECRET")
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("run {}: {e}", exe.display()));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "db_session_fixture {:?} 失败：\n{stdout}\n{stderr}",
        args
    );
    let line = stdout.lines().last().unwrap_or("{}");
    serde_json::from_str(line).unwrap_or_else(|e| panic!("回执不是 JSON：{line} ({e})"))
}

/// INC-I04 同时保留夹具写完和子进程退出两个时刻。旧夹具没有 written_at，留空。
pub fn record_step_applied(run_dir: &Path, seq: u64, dbnum: u32, report: &Value) {
    let line = serde_json::json!({
        "seq": seq,
        "dbnum": dbnum,
        "applied_sesno": report["to_sesno"],
        "header_sesno_after": report["header_sesno_after"],
        "half": report["half"],
        "rollback": report["rollback"],
        "written_at": report["written_at"],
        "applied_at": chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, false),
    });
    let path = run_dir.join("steps.jsonl");
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .unwrap_or_else(|e| panic!("打开 {} 失败：{e}", path.display()));
    use std::io::Write as _;
    writeln!(file, "{line}").expect("steps.jsonl 落盘");
}

/// 房间表的一行，拆成「要一字不差的」和「按容差比的」两半（见 [`Service::room_tables`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct RoomRow {
    pub identity: String,
    pub numbers: Vec<Option<f64>>,
}

pub type RoomTables = BTreeMap<&'static str, Vec<RoomRow>>;

pub(crate) mod continuous;

struct LocalWrites {
    project_root: PathBuf,
    http_port: u16,
    db_port: u16,
}

pub struct Service {
    child: Child,
    surreal: Child,
    base: String,
    surreal_port: u16,
    surreal_ns: String,
    surreal_db: String,
    pub stdout_path: PathBuf,
    client: reqwest::Client,
    db_client: reqwest::Client,
    local_writes: Option<LocalWrites>,
    runtime: tokio::runtime::Runtime,
    /// 重启用：同一份派生配置、同一个运行目录、同一套额外环境变量。
    server_exe: PathBuf,
    surreal_exe: PathBuf,
    run_dir: PathBuf,
    extra_env: BTreeMap<String, String>,
    restarts: u32,
    log_mark: u64,
    // 删除后 owner 链可能已经断开，后续步骤仍要能按旧成员编号查残留。
    deletion_members: BTreeMap<String, BTreeSet<String>>,
    pub initial_generator: Option<String>,
}

/// 把仓根 `resource/surreal/*`（普通文件）拷进 `<run_dir>/resource/surreal`，在 spawn 服务之前调。
/// `resource/surreal` 装 SurrealQL 函数脚本，目录不在就 `Failed to define common functions … (os error 3)`，用例连场景
pub(crate) fn resolve_surreal_scripts_dir(repo: &Path) -> PathBuf {
    let local = repo.join("resource").join("surreal");
    if local.is_dir() {
        return local;
    }
    if let Some(parent) = repo.parent() {
        let core = parent
            .join("vendor")
            .join("old-aios-core")
            .join("resource")
            .join("surreal");
        if core.is_dir() {
            return core;
        }
    }
    local
}

fn stage_surreal_scripts(repo: &Path, run_dir: &Path) {
    let source = resolve_surreal_scripts_dir(repo);
    assert!(
        source.is_dir(),
        "仓根没有 SurrealQL 脚本目录 {}，被测服务连库时装不了函数",
        source.display()
    );
    let target = run_dir.join("resource").join("surreal");
    fs::create_dir_all(&target).unwrap_or_else(|e| panic!("create {}: {e}", target.display()));
    let mut copied = 0usize;
    let entries =
        fs::read_dir(&source).unwrap_or_else(|e| panic!("read {}: {e}", source.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("read {}: {e}", source.display()));
        let is_file = entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false);
        if !is_file {
            continue;
        }
        fs::copy(entry.path(), target.join(entry.file_name())).unwrap_or_else(|e| {
            panic!(
                "stage SurrealQL script {} into {}: {e}",
                entry.path().display(),
                target.display()
            )
        });
        copied += 1;
    }
    assert!(
        copied > 0,
        "{} 下一个 SurrealQL 脚本都没有，被测服务连库时装不了函数",
        source.display()
    );
}

fn spawn_surreal(surreal_exe: &Path, run_dir: &Path, surreal_port: u16, tag: &str) -> Child {
    let store = run_dir.join("store");
    // 与项目启动脚本一致。避免每笔本地 RPC 都等待响应缓冲定时器。
    const BUFFER: &str = "SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE";
    let buffer = std::env::var_os(BUFFER).filter(|size| !size.is_empty())
        .unwrap_or_else(|| "0".into());
    let mut surreal = Command::new(surreal_exe)
        .env_remove("AIOS_REPLAY_TICKET_FILE")
        .env_remove("PLANT_SITE_TICKET_SECRET")
        .env(BUFFER, buffer)
        .args(["start", "--user", "root", "--pass", "root", "--bind"])
        .arg(format!("127.0.0.1:{surreal_port}"))
        .arg(format!("rocksdb:{}", store.display()))
        .stdout(Stdio::from(
            fs::File::create(run_dir.join(format!("{tag}.log"))).expect("surreal log"),
        ))
        .stderr(Stdio::from(
            fs::File::create(run_dir.join(format!("{tag}.err"))).expect("surreal err"),
        ))
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", surreal_exe.display()));
    let started = Instant::now();
    while std::net::TcpStream::connect(("127.0.0.1", surreal_port)).is_err() {
        if let Some(status) = surreal.try_wait().expect("poll surreal") {
            panic!("surreal 进程在端口 {surreal_port} 就绪前已退出：{status}");
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "60 s 内 surreal {surreal_port} 没有起来"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    if let Some(status) = surreal.try_wait().expect("poll surreal after connect") {
        panic!("端口 {surreal_port} 已被外部进程占用，本用例的 surreal 已退出：{status}");
    }
    surreal
}

/// 仅对非 race、非预算门、且未显式定制 delay/watch 环境变量的常规用例允许默认 1s 快速轮询。
pub fn fast_poll_allowed_for_case(case: &Case) -> bool {
    !case.budget_gate
        && !case.steps.iter().any(|s| s.race.is_some())
        && !case
            .service_env
            .keys()
            .any(|k| k.starts_with("AIOS_TEST_DELAY_") || k.starts_with("AIOS_WATCH_"))
}

pub fn default_poll_env_enabled() -> bool {
    std::env::var("AIOS_REPLAY_DEFAULT_POLL")
        .map(|val| !matches!(val.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
        .unwrap_or(true)
}

/// 为被测服务构造最终环境变量：先按开关写入回放加速默认项，再由 `case.service_env` 显式覆盖。
pub fn effective_service_env(
    case: &Case,
    fast_poll_enabled: bool,
    startup_cal_equip: bool,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    if fast_poll_enabled && fast_poll_allowed_for_case(case) {
        let poll_secs = std::env::var("AIOS_REPLAY_WATCH_POLL_SECS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "1".to_string());
        env.insert("AIOS_WATCH_POLL_SECS".to_string(), poll_secs);
        env.insert("AIOS_WATCH_MIN_SWEEP_GAP_SECS".to_string(), "1".to_string());
        env.insert("AIOS_WATCH_SETTLE_MS".to_string(), "100".to_string());
    }
    if !startup_cal_equip {
        env.insert("AIOS_STARTUP_CAL_EQUIP".to_string(), "0".to_string());
    }
    for (k, v) in &case.service_env {
        env.insert(k.clone(), v.clone());
    }
    env
}

fn site_checks(case: &Case) -> Vec<Value> {
    use serde_json::json;
    let mut checks = Vec::new();
    if let Some(init) = &case.init
        && !init.generate_prime.is_empty()
    {
        checks.push(json!({"scope":"elements", "action":"generate", "refnos":init.generate_prime}));
    }
    if !case.rebuild_records_equal.is_empty() || !case.rebuild_edges_equal.is_empty() {
        checks.push(json!({"scope":"database","action":"model/rebuild","dbnums":[case.dbnum]}));
    }
    if case.probe_execute {
        checks.push(json!({"scope":"database","action":"update/execute","dbnums":[case.dbnum]}));
    }
    if case.steps.iter().any(|s| s.recover_room_reference) {
        checks.push(json!({"scope":"project","action":"pbs/rebuild"}));
    }
    if case.steps.iter().any(|s| s.rooms_equal_fresh_init) {
        checks.push(json!({"scope":"project","action":"rooms/rebuild"}));
    }
    checks
}

#[test]
fn site_preflight_covers_the_six_original_write_scenarios() {
    let scenarios: [(&str, &[(&str, &str)]); 6] = [
        ("ams8000-equi-data-fail-park", &[("elements", "generate")]),
        ("ams8000-room-pending-restart", &[
            ("project", "pbs/rebuild"), ("project", "rooms/rebuild"),
        ]),
        ("ams8000-equi-fail-inject", &[
            ("elements", "generate"), ("database", "model/rebuild"),
        ]),
        ("ams8000-equi-rotate-chain", &[
            ("elements", "generate"), ("database", "model/rebuild"),
        ]),
        ("ams8000-equi-room-cross", &[
            ("elements", "generate"), ("database", "model/rebuild"), ("project", "rooms/rebuild"),
        ]),
        ("db8000-two-delete", &[
            ("database", "update/execute"), ("project", "rooms/rebuild"),
        ]),
    ];
    for (name, expected) in scenarios {
        let case = crate::load_named_case(&format!("{name}.json"));
        let checks = site_checks(&case);
        assert_eq!(checks.len(), expected.len(), "{name}");
        for ((scope, action), check) in expected.iter().zip(checks) {
            assert_eq!(check["scope"], *scope, "{name}");
            assert_eq!(check["action"], *action, "{name}");
            match *scope {
                "database" => assert_eq!(check["dbnums"], serde_json::json!([8000])),
                "elements" => {
                    let refs = check["refnos"].as_array().unwrap();
                    assert!(refs.contains(&serde_json::json!("24384/24776")));
                    assert_eq!(refs.len(), case.init.as_ref().unwrap().generate_prime.len());
                }
                "project" => assert!(check.get("dbnums").is_none()),
                _ => unreachable!(),
            }
        }
    }
}

fn replay_client(headers: reqwest::header::HeaderMap) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .default_headers(headers)
        .build()
        .expect("创建隔离回放客户端")
}

/// CWD 是运行目录，不是仓根：服务按进程 CWD 取单实例锁（`.gen-model.instance.lock`，Windows 上 deny-share 打开），
/// 仓根那把锁常被本机常驻开发服务持有，用仓根当 CWD 的用例会在 `stage=instance-lock` 退出；服务还会把
fn spawn_server(
    server_exe: &Path,
    run_dir: &Path,
    extra_env: &BTreeMap<String, String>,
    tag: &str,
    local_writes: Option<&LocalWrites>,
) -> (Child, PathBuf, reqwest::Client) {
    let stdout_path = run_dir.join(format!("{tag}.log"));
    let stderr_path = run_dir.join(format!("{tag}.err"));
    let config = run_dir.join("DbOption.toml");
    let assets = run_dir.join("assets");
    fs::create_dir_all(&assets).expect("assets dir");
    let mut cmd = Command::new(server_exe);
    cmd.current_dir(run_dir)
        .env_remove("AIOS_REPLAY_REMOTE_CONFIG")
        .env_remove("AIOS_REPLAY_SSH_HOST")
        .env("DB_OPTION_FILE", config.with_extension(""))
        .env("AIOS_STORE_MODE", "rocksdb")
        .env("AIOS_DATA_FACE", "ingest")
        .env("AIOS_STARTUP_AUTORUN", "1")
        .env("PLANT_ASSET_ROOT", &assets)
        .env("AIOS_SKIP_STARTUP_ROOM_BUILD", "1")
        .env("AIOS_ALLOW_TEST_HOOKS", "1")
        .env("RUST_MIN_STACK", "134217728");
    cmd.envs(extra_env)
        .env_remove("AIOS_REPLAY_LOCAL_WRITES")
        .env_remove("AIOS_REPLAY_SITE_PREFLIGHT")
        .env_remove("AIOS_REPLAY_TICKET_FILE");
    if local_writes.is_some() {
        cmd.args(["--exact", "replay_server::serve", "--ignored", "--nocapture", "--test-threads=1"])
            .env_remove("PLANT_SITE_TICKET_SECRET")
            .env("AIOS_REPLAY_LOCAL_WRITES", "1")
            .env("AIOS_OPEN_BROWSER", "0")
            .stdin(Stdio::piped());
    }
    let mut child = cmd
        .stdout(Stdio::from(
            fs::File::create(&stdout_path).expect("stdout log"),
        ))
        .stderr(Stdio::from(
            fs::File::create(&stderr_path).expect("stderr log"),
        ))
        .spawn()
        .unwrap_or_else(|e| panic!("spawn {}: {e}", server_exe.display()));
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(local) = local_writes {
        use std::hash::BuildHasher;
        // Per-child correlation only. Send it over the private pipe, never in argv or logs.
        let random = std::collections::hash_map::RandomState::new();
        let marker = format!("{:016x}{:016x}", random.hash_one(0_u8), random.hash_one(1_u8));
        let mut header = reqwest::header::HeaderValue::from_str(&marker).unwrap();
        header.set_sensitive(true);
        headers.insert("x-aios-replay-child", header);
        let launch = serde_json::json!({
            "project_root": local.project_root,
            "http_port": local.http_port,
            "db_port": local.db_port,
            "marker": marker,
        });
        if let Err(error) = serde_json::to_writer(child.stdin.take().expect("回放子进程管道"), &launch) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("发送影子工程和回放子进程标记失败：{error}");
        }
    }
    (child, stdout_path, replay_client(headers))
}

impl Service {
    pub fn start(
        env: &Env,
        run_dir: &Path,
        port: u16,
        surreal_port: u16,
        extra_env: &BTreeMap<String, String>,
    ) -> Self {
        // 一次性 rocksdb surreal：库目录在运行目录里，跑完就是废纸。
        let surreal = spawn_surreal(&env.surreal_exe, run_dir, surreal_port, "surreal");

        // 服务以运行目录为 CWD，连库时按 CWD 找 `resource/surreal`：脚本得在 spawn 之前就位。
        stage_surreal_scripts(&repo(), run_dir);
        let local_writes = env.local_writes.then(|| LocalWrites {
            project_root: env.project_root.clone(),
            http_port: port,
            db_port: surreal_port,
        });
        let (child, stdout_path, client) = spawn_server(
            &env.server_exe, run_dir, extra_env, "stdout", local_writes.as_ref(),
        );
        let config = run_dir.join("DbOption.toml");
        let config_text = fs::read_to_string(&config).expect("derived config");
        let config_value = |key: &str| -> String {
            config_text
                .lines()
                .find(|line| line.trim_start().starts_with(key) && line.contains('='))
                .and_then(|line| line.split_once('='))
                .map(|(_, value)| value.trim().trim_matches('"').to_string())
                .unwrap_or_else(|| panic!("派生配置里没有 {key}"))
        };
        Self {
            child,
            surreal,
            surreal_port,
            surreal_ns: config_value("surreal_ns"),
            surreal_db: config_value("project_name"),
            base: format!("http://127.0.0.1:{port}/api/v1"),
            stdout_path,
            client,
            db_client: replay_client(Default::default()),
            local_writes,
            runtime: tokio::runtime::Runtime::new().expect("tokio runtime"),
            server_exe: env.server_exe.clone(),
            surreal_exe: env.surreal_exe.clone(),
            run_dir: run_dir.to_path_buf(),
            extra_env: extra_env.clone(),
            restarts: 0,
            log_mark: 0,
            deletion_members: BTreeMap::new(),
            initial_generator: None,
        }
    }

    pub fn model_generator(&self, dbnum: u32) -> Option<String> {
        let rows = self.store_rows(&format!("SELECT model_generator FROM dbnum_watermark:{dbnum};"));
        rows.first()?.get("model_generator")?.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
    }

    /// 本次重启仅改变模型消费许可，数据库和文件均沿用上一步。
    pub fn assert_deferred_model(&mut self, dbnum: u32, end: u32, base: u32) {
        let start = Instant::now();
        loop {
            self.assert_alive("模型关闭重启");
            let health = self.get("health").expect("读取健康状态");
            let init = &health["initialization"];
            assert_eq!(health["model_incremental"], false);
            assert_ne!(init["model_ready"], true);
            assert!(init["startup_data_wait_degraded"].is_null());
            if init["data_ready"] == true && init["startup_reconcile_pending"] != true
                && init["deferred_model_dbnums"].as_array().is_some_and(|v| v.iter().any(|x| *x == dbnum))
            {
                let row = self.dbnum_row(dbnum).unwrap();
                assert_eq!(row["applied_sesno"], end);
                assert_eq!(row["file_latest_sesno"], end);
                assert_eq!(row["model_sesno"], base);
                let logs = read_service_logs(&self.stdout_path);
                assert!(!logs.contains("等待含房设计库落库超过上限"));
                eprintln!("  [关闭模型] 数据已就绪，模型仍在 {base}，耗时 {:?}", start.elapsed());
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(90), "关闭模型启动受阻: {init}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn wait_queued_rollback(&mut self, dbnum: u32, back: u32) -> String {
        let start = Instant::now();
        loop {
            let q = self.get("queue").expect("查询回退排队状态");
            assert_eq!(q["paused"], true);
            if let Some(row) = q["rows"].as_array().unwrap().iter().find(|r| {
                r["dbnum"] == dbnum && r["state"] == "queued" && r["intent"] == "reinitialize" && r["end_sesno"] == back
            }) {
                return row["task_id"].as_str().unwrap().to_owned();
            }
            assert!(start.elapsed() < Duration::from_secs(90), "未发现回退任务: {q}");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn assert_recovered_rebuild(&mut self, task: &str, end: u32, expected: u32) {
        let start = Instant::now();
        loop {
            let row = self.get(&format!("tasks/{task}")).expect("重算任务");
            if !matches!(row["state"].as_str(), Some("queued" | "running" | "held")) {
                assert_eq!(row["state"], "succeeded");
                assert_eq!(row["end_sesno"], end);
                assert_eq!(row["detail"]["model_request_kind"], "full");
                let result = &row["result"];
                assert_eq!(result["model_request_outcome"], "covered");
                assert_eq!(result["model_roots_planned"], expected);
                assert_eq!(result["model_roots_succeeded"], expected);
                let units = result["units"].as_array().expect("生成明细");
                let roots = units.iter().map(|u| u["root_refno"].as_str().unwrap()).collect::<BTreeSet<_>>();
                assert_eq!(roots.len(), expected as usize);
                let log = fs::read(&self.stdout_path).unwrap();
                assert!(!String::from_utf8_lossy(&log[self.log_mark as usize..]).contains("已整库清空"));
                eprintln!("  [回退解除] task={task} end={end} 成功根数={} 清库次数=0", roots.len());
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(480), "重算超时: {task}");
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn restart_queued_rebuild(
        &mut self,
        dbnum: u32,
        step: &crate::case::Step,
        advance: impl FnOnce(),
    ) {
        let end = step.to;
        let disabled = step.restart_with_model_disabled;
        assert_eq!(
            self.post("queue/pause", serde_json::json!({}))["paused"],
            true
        );
        let route = format!("dbnums/{dbnum}/model/rebuild");
        let receipt = self.post(&route, serde_json::json!({}));
        let again = self.post(&route, serde_json::json!({}));
        assert_eq!(receipt["persistent"], true);
        assert_eq!(receipt["expected_roots"], 953);
        let id = receipt["rebuild_request_id"].as_str().expect("显式请求号");
        assert_eq!(again["rebuild_request_id"], id);
        assert_eq!(again["task_id"], receipt["task_id"]);
        assert_eq!(
            self.dbnum_row(dbnum).unwrap()["rebuild_request"]["status"],
            "pending"
        );
        self.stop("重建排队后中断");
        advance();
        if disabled {
            self.extra_env
                .insert("AIOS_MODEL_INCREMENTAL".into(), "false".into());
        }
        self.start_again("重建排队恢复");
        if let Some(fault) = step.rebuild_review {
            // The normal scanner may discover a rollback. The old manual request
            // must stay with its original id and may never authorize that job.
            let deadline = Instant::now() + Duration::from_secs(90);
            loop {
                let status = self.dbnum_row(dbnum).expect("恢复后应可查到原库");
                let row = &status["rebuild_request"];
                assert_eq!(row["rebuild_request_id"], id);
                assert_eq!(row["task_id"], receipt["task_id"]);
                assert_eq!(row["target_sesno"], receipt["target_sesno"]);
                assert_eq!(status["applied_sesno"], receipt["target_sesno"]);
                assert_eq!(status["model_sesno"], receipt["target_sesno"]);
                if row["status"] == "review" {
                    let reason = row["reason"].as_str().expect("需要核对原因");
                    let expected = match fault {
                        crate::case::RebuildReview::Replaced => "文件身份",
                        crate::case::RebuildReview::Rollback => "回退",
                    };
                    assert!(reason.contains(expected), "{row}");
                    let queue = self.get("queue").expect("恢复暂停状态");
                    assert_eq!(queue["paused"], true);
                    assert!(
                        queue["rows"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .all(|r| r["dbnum"] != dbnum || r["model_start_sesno"] != 0),
                        "{queue}"
                    );
                    let code = self.runtime.block_on(async {
                        super::auth::attach(self.client.post(format!("{}/{route}", self.base)))
                            .json(&serde_json::json!({}))
                            .timeout(Duration::from_secs(30))
                            .send()
                            .await
                            .unwrap()
                            .status()
                    });
                    super::auth::assert_authorized(code.as_u16(), &route);
                    assert!(!code.is_success(), "重复提交意外接受 {fault:?}");
                    let stored = self.store_rows(&format!(
                        "SELECT status, request_id, task_id FROM model_rebuild_request:{dbnum};"
                    ));
                    assert_eq!(stored.len(), 1);
                    assert_eq!(stored[0]["status"], "review");
                    assert_eq!(stored[0]["request_id"], id);
                    assert_eq!(stored[0]["task_id"], receipt["task_id"]);
                    eprintln!(
                        "  [重建核对] request={id} fault={fault:?} review 已保留原水位及任务号"
                    );
                    return;
                }
                assert_eq!(row["status"], "pending");
                assert!(Instant::now() < deadline, "没有进入核对状态 {row}");
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        let start = Instant::now();
        let task = loop {
            let queue = self.get("queue").expect("恢复队列");
            assert_eq!(queue["paused"], true);
            let status = self.dbnum_row(dbnum).unwrap();
            let row = &status["rebuild_request"];
            assert_eq!(row["rebuild_request_id"], id);
            assert_eq!(row["status"], "pending", "{row}");
            let debt = queue["rows"].as_array().unwrap().iter().find(|r| {
                r["dbnum"] == dbnum && r["model_start_sesno"] == 0 && r["end_sesno"] == end
            });
            if let Some(queued) = debt {
                assert_eq!(queued["state"], "queued");
                if row["task_id"] == queued["task_id"] && row["task_id"] != receipt["task_id"] {
                    assert_eq!(row["recovered_from_task_id"], receipt["task_id"]);
                    if end > 725 {
                        assert_eq!(queued["intent"], "apply_window");
                    }
                    break queued["task_id"].as_str().unwrap().to_owned();
                }
            }
            assert!(
                start.elapsed() < Duration::from_secs(180),
                "恢复请求未排队 {row} {queue}"
            );
            std::thread::sleep(Duration::from_millis(250));
        };
        assert_eq!(
            self.post("queue/resume", serde_json::json!({}))["paused"],
            false
        );
        if disabled {
            self.assert_deferred_model(dbnum, end, 725);
            assert_eq!(
                self.dbnum_row(dbnum).unwrap()["rebuild_request"]["status"],
                "pending"
            );
            self.restart_model_stage(true);
        }
        let deadline = Instant::now();
        loop {
            self.assert_alive("重建恢复");
            let status = self.dbnum_row(dbnum).unwrap();
            let row = &status["rebuild_request"];
            assert_eq!(row["rebuild_request_id"], id);
            if row["status"] == "completed" {
                let owner = row["task_id"].as_str().unwrap();
                if !disabled {
                    assert_eq!(owner, task);
                }
                self.assert_recovered_rebuild(owner, end, 953);
                let entry = self.get(&format!("tasks/{owner}")).unwrap();
                assert_eq!(entry["result"]["rebuild_request_id"], id);
                assert_eq!(status["applied_sesno"], end);
                assert_eq!(status["model_sesno"], end);
                eprintln!("  [重建恢复] request={id} owner={owner} target={end} 成功 953/953");
                break;
            }
            assert!(
                deadline.elapsed() < Duration::from_secs(600),
                "请求未完成 {row}"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn hold_room_reference(&mut self, dbnum: u32) {
        let prior = self.get("element/rooms?refno=24384%2F24776").unwrap();
        assert!(
            !prior["memberships"]
                .as_array()
                .expect("初始房间归属")
                .is_empty(),
            "{prior}"
        );
        self.extra_env
            .insert("AIOS_TEST_ROOM_REFERENCE_HOLD".into(), dbnum.to_string());
        self.restart("注入房间参照不可用");
        self.wait_startup_settled(Duration::from_secs(600), "房间故障待命");
    }

    pub fn recover_room_reference(&mut self, dbnum: u32, end: u32) {
        let task = self
            .latest_terminal_task_for_intent(dbnum, end, Some("apply_window"))
            .expect("增量几何任务");
        assert_eq!(task["state"], "partial");
        assert_eq!(task["result"]["geometry_completed"], true);
        assert_eq!(task["result"]["room_pending"], true);
        assert!(self.batch_failure(dbnum).is_none());
        let status = self.dbnum_row(dbnum).unwrap();
        assert_eq!(status["room_alignment"]["current"], false);
        assert_eq!(status["model_sesno"], end);
        assert_eq!(status["applied_sesno"], end);
        let answer = self.get("element/rooms?refno=24384%2F24776").unwrap();
        assert_eq!(answer["settled"], false, "{answer}");
        assert_eq!(answer["settled_reason"], "room_reference_pending");
        for route in [
            "pbs/roots",
            "pbs/children?parent=pbs%3A0",
            "pbs/ancestors?refno=24384_24776",
            "pbs/refnos?node=pbs%3A0",
            "pbs/rebuild",
        ] {
            let response = self.runtime.block_on(async {
                let url = format!("{}/{route}", self.base);
                let request = if route == "pbs/rebuild" {
                    super::auth::attach(self.client.post(url))
                } else {
                    self.client.get(url)
                };
                let reply = request
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await
                    .unwrap();
                super::auth::assert_authorized(reply.status().as_u16(), route);
                (
                    reply.status().as_u16(),
                    reply.json::<Value>().await.unwrap(),
                )
            });
            assert_eq!(response.0, 503, "{route}: {response:?}");
            assert_eq!(
                response.1["code"], "room_reference_pending",
                "{route}: {response:?}"
            );
        }
        assert_eq!(answer["memberships"], serde_json::json!([]));
        assert_eq!(
            self.get("health").unwrap()["room_build"]["pending"]["count"],
            1
        );
        self.restart_after_room_debt(dbnum, end);
    }

    pub fn restart_after_room_debt(&mut self, dbnum: u32, end: u32) {
        self.stop("房间欠账已持久化");
        let rows = self.store_rows(&format!("SELECT target FROM room_refresh_debt:{dbnum};"));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["target"], end);
        self.extra_env.remove("AIOS_TEST_ROOM_REFERENCE_HOLD");
        self.start_again("无需再次保存，恢复房间参照");
        self.wait_rooms_settled(Duration::from_secs(600), "补算房间");
        let answer = self.get("element/rooms?refno=24384%2F24776").unwrap();
        assert_eq!(answer["settled"], true, "{answer}");
        assert!(!answer["memberships"].as_array().unwrap().is_empty());
        assert!(
            self.store_rows(&format!("SELECT target FROM room_refresh_debt:{dbnum};"))
                .is_empty()
        );
        eprintln!("  [房间恢复] target={end} geometry_completed=true 旧值不可见，重启后已补齐");
    }

    pub fn interrupt_model_write(&mut self, dbnum: u32, end: u32) {
        self.mark_log();
        let before = self.task_ids(dbnum);
        self.post(&format!("dbnums/{dbnum}/model/rebuild"), serde_json::json!({}));
        let hook = format!("[测试钩] dbnum={dbnum} model_only writing 已落库 end={end}");
        self.wait_for_log_after_mark(&hook, Duration::from_secs(180), "模型中断").expect("模型写入钩未到达");
        self.assert_write_state(dbnum, end, "writing", "model_only");
        self.stop("终止模型写入");
        self.assert_write_state(dbnum, end, "writing", "model_only");
        self.extra_env.remove("AIOS_TEST_INTERRUPT_MODEL_WRITE");
        self.start_again("中断后恢复");
        self.wait_startup_settled(Duration::from_secs(600), "中断后恢复");
        let task = self.latest_terminal_task_for_intent(dbnum, end, Some("reinitialize")).expect("缺少重初始化");
        assert!(!before.contains(task["task_id"].as_str().unwrap()));
        assert_eq!(task["detail"]["reinit_trigger"], "interrupted_write");
        assert_eq!(task["state"], "succeeded");
        self.assert_write_state(dbnum, end, "finished", "initialize");
    }

    pub fn restart_without_type_restriction(&mut self) {
        self.extra_env.remove("AIOS_MODEL_INCREMENTAL_TYPES");
        self.restart("解除根类型限制");
    }

    pub fn restart_model_stage(&mut self, enabled: bool) {
        self.extra_env.insert("AIOS_MODEL_INCREMENTAL".into(), enabled.to_string());
        self.restart(if enabled { "恢复模型增量" } else { "关闭模型增量" });
        let health = self.get("health").expect("重启后缺少 /health");
        assert_eq!(health["model_incremental"].as_bool(), Some(enabled));
    }

    pub fn assert_write_state(&self, dbnum: u32, end: u32, status: &str, intent: &str) {
        let rows = self.store_rows(&format!(
            "SELECT status, intent, end_sesno FROM dbnum_write_state:{dbnum};"
        ));
        assert_eq!(rows, [serde_json::json!({
            "status": status, "intent": intent, "end_sesno": end,
        })], "dbnum={dbnum} 写入标记");
        eprintln!("  [写入标记] dbnum={dbnum} {intent} 到 {end}，状态 {status}");
    }

    /// 暂停标志会持久化。原进程退出前不放行后继，恢复只在新进程启动后发生。
    pub fn restart_after_paused_failure(&mut self, what: &str) {
        self.stop(what);
        self.set_fail_roots(None);
        self.extra_env.remove("AIOS_TEST_DELAY_BEFORE_REGISTRY_FINISH");
        self.start_again(what);
        let paused = self.get("queue").expect("重启后查询暂停状态");
        assert_eq!(paused["paused"], true, "未恢复测试设置的暂停标志");
        assert_eq!(self.post("queue/resume", serde_json::json!({}))["paused"], false);
        eprintln!("  [{what}] 新进程确认重启前暂停，已恢复派发");
    }

    pub fn restart_with_fail_roots(&mut self, roots: Option<String>, what: &str) {
        self.set_fail_roots(roots);
        self.restart(what);
    }

    pub fn seed_model_gap(&mut self, dbnum: u32, applied: u32, floor: u32) {
        assert!(self.child.try_wait().unwrap().is_some(), "改水位前必须停服务");
        let marks = self.store_rows(&format!(
            "SELECT status, end_sesno FROM dbnum_write_state:{dbnum};"
        ));
        assert_eq!(marks, [serde_json::json!({"status": "finished", "end_sesno": applied})]);
        let rows = self.store_rows(&format!(
            "UPDATE dbnum_watermark:{dbnum} SET model_sesno = {floor} \
             WHERE applied_sesno = {applied} AND model_sesno = {applied} RETURN AFTER;"
        ));
        assert_eq!(rows.len(), 1, "缺口注入前数据和模型都应已到 {applied}");
        assert_eq!(rows[0]["model_sesno"], floor);
        eprintln!("  [停机预置] dbnum={dbnum} finished 数据={applied} 模型={floor}");
    }

    pub fn replay_with_rebuild(
        &mut self,
        dbnum: u32,
        to: u32,
        order: RebuildOrder,
        replay: impl FnOnce(),
    ) {
        let pause = self.post("queue/pause", serde_json::json!({}));
        assert_eq!(pause["paused"], true);
        let rebuild = |service: &Self| {
            let receipt = service.post(&format!("dbnums/{dbnum}/model/rebuild"), serde_json::json!({}));
            assert!(receipt["expected_roots"].as_u64().is_some_and(|count| count > 1), "{receipt}");
            receipt["task_id"].as_str().expect("整库重建任务号").to_owned()
        };
        let model = (order == RebuildOrder::ModelFirst).then(|| rebuild(self));
        replay();
        let started = Instant::now();
        loop {
            self.assert_alive("等待数据窗口排队");
            let queue = self.get("queue").expect("队列快照");
            assert_eq!(queue["paused"], true);
            let rows = queue["rows"].as_array().expect("queue.rows");
            if let Some(data) = rows.iter().find(|row| {
                row["dbnum"] == dbnum && row["state"] == "queued"
                    && row["intent"] == "apply_window" && row["end_sesno"] == to
            }) {
                let task_id = model.unwrap_or_else(|| rebuild(self));
                assert_eq!(data["task_id"], task_id, "窗口与重建应合并到同一任务");
                let merged = self.get("queue").expect("合并后队列快照");
                let rows: Vec<_> = merged["rows"].as_array().unwrap().iter()
                    .filter(|row| row["dbnum"] == dbnum).collect();
                assert_eq!(rows.len(), 1, "{rows:?}");
                assert_eq!(rows[0]["task_id"], task_id);
                assert_eq!(rows[0]["intent"], "apply_window");
                assert_eq!(rows[0]["model_start_sesno"], 0, "整库重建请求丢失");
                assert_eq!(rows[0]["end_sesno"], to);
                eprintln!("  [合并] {order:?} task={task_id} dbnum={dbnum} 数据到 {to}，整库起点 0");
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(90), "未排入 {dbnum} → {to}，队列 {rows:?}");
            std::thread::sleep(Duration::from_millis(200));
        }
        let resume = self.post("queue/resume", serde_json::json!({}));
        assert_eq!(resume["paused"], false);
    }

    /// 让「停机 → 改环境变量 → 推文件 → 拉起」一次完成，避免服务先按旧文件冷启动抢跑。
    pub fn set_fail_roots(&mut self, roots: Option<String>) {
        match roots {
            Some(roots) => {
                self.extra_env
                    .insert("AIOS_TEST_FAIL_ROOTS".to_string(), roots);
            }
            None => {
                self.extra_env.remove("AIOS_TEST_FAIL_ROOTS");
            }
        }
    }

    pub fn restart(&mut self, what: &str) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.start_again(what);
    }

    pub fn mark_log(&mut self) {
        self.log_mark = fs::metadata(&self.stdout_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
    }

    pub fn assert_single_rollback(&self, dbnum: u32, end: u32, before: &BTreeSet<String>) {
        let after = self.task_ids(dbnum);
        let fresh: Vec<_> = after.difference(before).map(|id| {
            self.get(&format!("tasks/{id}"))
                .unwrap_or_else(|| panic!("回退任务 {id} 详情不可读"))
        }).collect();
        let bytes = fs::read(&self.stdout_path).expect("回退后读取服务日志");
        let log = String::from_utf8_lossy(&bytes[self.log_mark as usize..]);
        let id = single_rollback(&fresh, dbnum, end, &log)
            .unwrap_or_else(|why| panic!("回退到 {dbnum}/{end} 断言失败：{why}"));
        eprintln!("  [rollback] dbnum={dbnum} end={end} 一条新重建任务 {id}，按回退清库一次");
    }

    /// 等 `mark_log` 之后的日志里出现 `needle`；时限内没等到回 `None`（由调用方决定算不算失败）。
    pub fn wait_for_log_after_mark(
        &mut self,
        needle: &str,
        timeout: Duration,
        what: &str,
    ) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            self.assert_alive(what);
            let bytes = fs::read(&self.stdout_path).unwrap_or_default();
            let from = usize::try_from(self.log_mark).unwrap_or(0).min(bytes.len());
            let text = String::from_utf8_lossy(&bytes[from..]);
            if let Some(line) = text.lines().find(|line| line.contains(needle)) {
                return Some(line.to_string());
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    pub fn stop(&mut self, what: &str) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        eprintln!("  [{what}] 服务已停");
    }

    /// 同一份配置、同一套环境变量把服务再拉起来，等 `/health`。日志换新文件，步的日志起点归零。
    pub fn start_again(&mut self, what: &str) {
        self.restarts += 1;
        let tag = format!("stdout-restart{}", self.restarts);
        let (child, stdout_path, client) = spawn_server(
            &self.server_exe, &self.run_dir, &self.extra_env, &tag, self.local_writes.as_ref(),
        );
        self.client = client;
        self.child = child;
        self.stdout_path = stdout_path;
        self.log_mark = 0;
        let elapsed = self.wait_for_health(what, "重启后 180 s 内 /health 没有起来");
        eprintln!(
            "  [{what}] 服务已冷重启（{:.1}s 到 /health），日志 {}",
            elapsed.as_secs_f64(),
            self.stdout_path.display()
        );
    }

    pub fn preflight_site(&self, case: &Case) {
        if std::env::var("AIOS_REPLAY_SITE_PREFLIGHT").as_deref() != Ok("1") {
            return;
        }
        let scopes = site_checks(case);
        assert!(!scopes.is_empty(), "该用例没有定义 SITE 预检范围");
        for check in &scopes {
            self.runtime.block_on(async {
                let response = super::auth::attach(
                    self.client.post(format!("{}/site-access/check", self.base)),
                )
                .json(check)
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .unwrap_or_else(|_| panic!("无法连接隔离模型服务进行 SITE 预检"));
                let status = response.status().as_u16();
                let reply = if status == 200 {
                    response.json::<Value>().await.unwrap_or(Value::Null)
                } else {
                    Value::Null
                };
                super::auth::require_preflight(status, &reply);
            });
        }
        eprintln!("SITE_PREFLIGHT_OK case={} scopes={}", case.name, scopes.len());
    }

    pub fn wait_for_health(&mut self, what: &str, err_prefix: &str) -> Duration {
        let started = Instant::now();
        while self.get("health").is_none() {
            self.assert_alive(what);
            assert!(
                started.elapsed() < Duration::from_secs(180),
                "[{what}] {err_prefix}；日志 {}",
                self.stdout_path.display()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
        if self.local_writes.is_some() {
            let log = fs::read_to_string(&self.stdout_path).expect("读取测试服务启动日志");
            assert!(
                log.lines().any(|line| line.contains("SITE_LOCAL_REPLAY_ACTIVE")),
                "服务未确认本机隔离回放模式"
            );
            eprintln!("SITE_LOCAL_REPLAY_ACTIVE 本次仅验证隔离工程写入，不验证 SITE 授权");
        }
        started.elapsed()
    }

    pub fn shutdown_for_snapshot(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = self.surreal.kill();
        let _ = self.surreal.wait();
    }

    pub fn resume_after_snapshot(&mut self, what: &str) {
        self.restarts += 1;
        let surreal_tag = format!("surreal-restart{}", self.restarts);
        self.surreal = spawn_surreal(&self.surreal_exe, &self.run_dir, self.surreal_port, &surreal_tag);
        let server_tag = format!("stdout-restart{}", self.restarts);
        let (child, stdout_path, client) = spawn_server(
            &self.server_exe, &self.run_dir, &self.extra_env, &server_tag, self.local_writes.as_ref(),
        );
        self.client = client;
        self.child = child;
        self.stdout_path = stdout_path;
        self.log_mark = 0;
        let elapsed = self.wait_for_health(what, "快照后重启 180 s 内 /health 没有起来");
        eprintln!(
            "  [{what}] 快照保存后已重拉（{:.1}s 到 /health），日志 {}",
            elapsed.as_secs_f64(),
            self.stdout_path.display()
        );
    }

    /// 等启动期全量/后台任务彻底收敛（`model_ready`、`storage_version` 与全部任务终态）。
    pub fn wait_startup_settled(&mut self, timeout: Duration, what: &str) {
        let started = Instant::now();
        let mut last_summary = String::from("health 未响应");
        while started.elapsed() < timeout {
            self.assert_alive(what);
            if let Some(health) = self.get("health") {
                let init = health.get("initialization");
                if let Some(degraded) = init
                    .and_then(|obj| obj.get("startup_data_wait_degraded"))
                    .filter(|v| !v.is_null())
                {
                    let blockers = init.and_then(|obj| obj.get("blockers"));
                    panic!(
                        "[{what}] 启动期数据等待已降级（startup_data_wait_degraded={degraded}, blockers={blockers:?}）；日志 {}",
                        self.stdout_path.display()
                    );
                }

                let flag = |key: &str| {
                    init.and_then(|obj| obj.get(key))
                        .and_then(Value::as_bool)
                };
                let flag_or_false = |key: &str| match init {
                    None => false,
                    Some(_) => flag(key).unwrap_or(false),
                };
                let data_ready = flag("data_ready");
                let model_ready = flag("model_ready");
                let reconcile_pending = flag_or_false("startup_reconcile_pending");
                let rooms_pending = flag_or_false("startup_rooms_pending");
                let model_in_flight = flag_or_false("model_in_flight");
                let model_incremental = health
                    .get("model_incremental")
                    .and_then(Value::as_bool)
                    != Some(false);

                let storage_caught_up = if !model_incremental {
                    Some(true)
                } else {
                    match health.get("storage_version") {
                        None => Some(false),
                        Some(sv) if sv.is_null() => Some(false),
                        Some(sv) => sv.get("caught_up").and_then(Value::as_bool),
                    }
                };
                let unfinished = self.has_any_unfinished_task();

                last_summary = format!(
                    "data_ready={data_ready:?} model_ready={model_ready:?} \
                     model_incremental={model_incremental} reconcile_pending={reconcile_pending} \
                     rooms_pending={rooms_pending} model_in_flight={model_in_flight} \
                     storage_caught_up={storage_caught_up:?} unfinished_tasks={unfinished}"
                );

                let model_ok = !model_incremental || model_ready == Some(true);
                if data_ready == Some(true)
                    && model_ok
                    && !reconcile_pending
                    && !rooms_pending
                    && !model_in_flight
                    && storage_caught_up == Some(true)
                    && !unfinished
                {
                    eprintln!(
                        "  [{what}] 启动已完全收敛（{:.1}s）",
                        started.elapsed().as_secs_f64()
                    );
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        panic!(
            "[{what}] {timeout:?} 内启动未完全收敛（最近：{last_summary}）；日志 {}",
            self.stdout_path.display()
        );
    }

    /// `/model/records` 的全部行（一页取完，超过 5000 行就报），按身份排好序；根已不在索引里回 `None`。
    pub fn records_items(&self, root: &str) -> Option<(String, Vec<Value>)> {
        let url = format!("{}/model/records", self.base);
        self.runtime.block_on(async {
            let response = self
                .client
                .post(&url)
                .json(&serde_json::json!({ "generation_root": root, "limit": 5000 }))
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .unwrap_or_else(|e| panic!("POST {url}: {e}"));
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if status.as_u16() == 400 && text.contains("索引里没有它") {
                return None;
            }
            assert!(status.is_success(), "POST {url} → {status}: {text}");
            let payload: Value = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("POST {url} 回的不是 JSON: {e}\n{text}"));
            assert!(
                payload.get("truncated").and_then(Value::as_bool) != Some(true),
                "根 {root} /model/records 超过一页（5000 行），harness 不翻页"
            );
            let source = payload
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut items = payload
                .get("items")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            items.sort_by_key(record_identity);
            Some((source, items))
        })
    }

    pub fn get(&self, route: &str) -> Option<Value> {
        let url = format!("{}/{route}", self.base);
        self.runtime.block_on(async {
            let response = self
                .client
                .get(&url)
                .timeout(Duration::from_secs(30))
                .send()
                .await
                .ok()?;
            response.json::<Value>().await.ok()
        })
    }

    /// 同时发出请求，保留各自的原始回执，避免串行重试掩盖并发准入问题。
    pub fn post_burst(&self, route: &str, body: Value, count: usize) -> Vec<Value> {
        let url = format!("{}/{route}", self.base);
        self.runtime.block_on(async {
            let mut requests = tokio::task::JoinSet::new();
            let start = std::sync::Arc::new(tokio::sync::Barrier::new(count));
            for _ in 0..count {
                let start = start.clone();
                let route = route.to_owned();
                let request = super::auth::attach(self.client.post(&url)).json(&body).timeout(Duration::from_secs(120));
                requests.spawn(async move {
                    start.wait().await;
                    let response = request.send().await.expect("burst request");
                    let status = response.status();
                    super::auth::assert_authorized(status.as_u16(), &route);
                    let value = response.json::<Value>().await.expect("receipt");
                    assert_eq!(status.as_u16(), 202, "{value}");
                    value
                });
            }
            let mut receipts = Vec::new();
            while let Some(reply) = requests.join_next().await {
                receipts.push(reply.expect("burst client"));
            }
            receipts
        })
    }

    pub fn post(&self, route: &str, body: Value) -> Value {
        let url = format!("{}/{route}", self.base);
        let started = Instant::now();
        let mut waited_409 = false;
        loop {
            let (status, text) = self.runtime.block_on(async {
                let response = super::auth::attach(self.client.post(&url))
                    .json(&body)
                    .timeout(Duration::from_secs(120))
                    .send()
                    .await
                    .unwrap_or_else(|e| panic!("POST {url}: {e}"));
                let status = response.status();
                let text = response.text().await.unwrap_or_default();
                (status, text)
            });
            // （`memory_dbnum_task_error`：「已切换为 database 模型源；本次未创建整库即时任务」，再打一次就走库那条路）。
            if status.as_u16() == 409
                && (text.contains("RESIDENT_MODEL_UPDATING")
                    || text.contains("已切换为 database 模型源"))
                && started.elapsed() < Duration::from_secs(120)
            {
                waited_409 = true;
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            super::auth::assert_authorized(status.as_u16(), route);
            assert!(status.is_success(), "POST {url} → {status}: {text}");
            if waited_409 {
                eprintln!(
                    "  POST {route} 先回了 409（常驻房间模型没装好，或模型源正在切换），等了 {:.1}s 再试成的",
                    started.elapsed().as_secs_f64()
                );
            }
            return serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("POST {url} 回的不是 JSON: {e}\n{text}"));
        }
    }

    pub fn dbnum_row(&self, dbnum: u32) -> Option<Value> {
        let dbnums = self.get("dbnums")?;
        dbnums
            .get("dbnums")?
            .as_array()?
            .iter()
            .find(|row| row.get("dbnum").and_then(Value::as_u64) == Some(dbnum as u64))
            .cloned()
    }

    /// `/dbnums` 骨架只有 MDB 元素库，meta 库不在里面；它们的水位行只在
    /// `dbnum_watermark` 表里——同步判据读这个兜底（含 `db_type`，meta 判相用它）。
    pub(crate) fn watermark_row(&self, dbnum: u32) -> Option<Value> {
        self.store_rows(&format!(
            "SELECT dbnum, db_type, applied_sesno, file_latest_sesno, model_sesno \
             FROM ONLY dbnum_watermark:{dbnum};"
        ))
        .into_iter()
        .next()
    }

    /// `/health` 里这个 dbnum 的数据连败账；没失败过、或已经清账，回 `None`。
    pub fn batch_failure(&self, dbnum: u32) -> Option<Value> {
        let health = self.get("health")?;
        let failures = health.get("batch_failures")?;
        if failures.is_null() {
            return None;
        }
        failures
            .get(dbnum.to_string())
            .filter(|entry| !entry.is_null())
            .cloned()
    }

    pub fn wait_batch_parked(
        &mut self,
        dbnum: u32,
        end: u32,
        timeout: Duration,
        what: &str,
    ) -> Value {
        let started = Instant::now();
        let row = self.watermark_row(dbnum).or_else(|| self.dbnum_row(dbnum))
            .unwrap_or_else(|| panic!("[{what}] 找不到库 {dbnum} 的类型"));
        let db_type = row.get("db_type").and_then(Value::as_str)
            .filter(|kind| !kind.is_empty()).unwrap_or_else(|| panic!("[{what}] 缺少 db_type"));
        let expected = expected_park_streak(db_type);
        let mut last = String::from("（还没有 batch_failures）");
        loop {
            self.assert_alive(what);
            if let Some(entry) = self.batch_failure(dbnum) {
                let parked = entry
                    .get("parked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let streak = entry.get("streak").and_then(Value::as_u64).unwrap_or(0);
                let end_sesno = entry.get("end_sesno").and_then(Value::as_i64);
                last = format!("parked={parked} streak={streak} end_sesno={end_sesno:?}");
                if parked && end_sesno == Some(end as i64) {
                    assert_eq!(streak, expected, "[{what}] {db_type} 停跑次数错误，{last}");
                    eprintln!("  [{what}] {last}");
                    return entry;
                }
            }
            assert!(
                started.elapsed() < timeout,
                "[{what}] {timeout:?} 内 dbnum {dbnum} 右端 {end} 没有 park（最近：{last}）；日志 {}",
                self.stdout_path.display()
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn wait_in_sync(&mut self, dbnum: u32, sesno: u32, timeout: Duration, what: &str) {
        const PARKED_IDLE_GRACE: Duration = Duration::from_secs(45);
        let started = Instant::now();
        let mut last = None;
        let mut parked_idle_since: Option<Instant> = None;
        while started.elapsed() < timeout {
            self.assert_alive(what);
            // `/dbnums` 的骨架只有 MDB 元素库——meta 库（SYST/DICT/COMM/MISC/GLB/GLOB）
            // 不在里面，它们的水位行只在 `dbnum_watermark` 表里，直查兜底。
            if let Some(row) = self.dbnum_row(dbnum).or_else(|| self.watermark_row(dbnum)) {
                let get = |key: &str| row.get(key).and_then(Value::as_i64);
                let meta = row
                    .get("db_type")
                    .and_then(Value::as_str)
                    .is_some_and(is_meta_db_type);
                let triple = (
                    get("applied_sesno"),
                    get("file_latest_sesno"),
                    get("model_sesno"),
                );
                let model_ok = meta || triple.2 == Some(sesno as i64);
                if triple.0 == Some(sesno as i64) && triple.1 == Some(sesno as i64) && model_ok {
                    eprintln!(
                        "  [{what}] dbnum {dbnum} 三水位 = {sesno}（{:.1}s）",
                        started.elapsed().as_secs_f64()
                    );
                    return;
                }
                last = Some(triple);
            }
            let parked_entry = self.batch_failure(dbnum).filter(|entry| {
                entry
                    .get("parked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    && entry.get("end_sesno").and_then(Value::as_i64) == Some(sesno as i64)
            });
            if parked_entry.is_none() || self.has_unfinished_task(dbnum) {
                parked_idle_since = None;
            } else if let Some(entry) = parked_entry {
                let idle_since = *parked_idle_since.get_or_insert_with(Instant::now);
                if idle_since.elapsed() >= PARKED_IDLE_GRACE {
                    // 一次失败在日志里有好几行「失败原因」（来源、伴随告警、落盘位置）：真正的原因是带
                    let logs = read_service_logs(&self.stdout_path);
                    let tag = format!("dbnum={dbnum}");
                    let all: Vec<&str> = logs
                        .lines()
                        .filter(|line| line.contains("失败原因") && line.contains(&tag))
                        .collect();
                    let task = all.last().and_then(|line| {
                        line.split_whitespace()
                            .find(|word| word.starts_with("task="))
                    });
                    let mut mine: Vec<&str> = all
                        .iter()
                        .copied()
                        .filter(|line| task.map_or(true, |task| line.contains(task)))
                        .collect();
                    mine.sort_by_key(|line| !line.contains("来源="));
                    let reason = mine
                        .iter()
                        .map(|line| line.chars().take(600).collect::<String>())
                        .collect::<Vec<_>>()
                        .join("\n  ");
                    panic!(
                        "[{what}] dbnum {dbnum} 在右端 {sesno} 上的数据批次失败并停跑了，这个库上之后闲了 {}s 也没有再排（{:.0}s 时判，水位 {last:?}）：{reason}\n连败账：{entry}\n日志 {}",
                        PARKED_IDLE_GRACE.as_secs(),
                        started.elapsed().as_secs_f64(),
                        self.stdout_path.display()
                    );
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        panic!(
            "[{what}] {timeout:?} 内 dbnum {dbnum} 没有到 sesno {sesno}，最后看到 (applied, file_latest, model) = {last:?}；日志 {}",
            self.stdout_path.display()
        );
    }

    pub fn assert_alive(&mut self, what: &str) {
        if let Ok(Some(status)) = self.child.try_wait() {
            panic!(
                "[{what}] 服务进程已退出 {status}；日志 {}",
                self.stdout_path.display()
            );
        }
    }

    pub fn wait_for_log_line(&mut self, needle: &str, timeout: Duration, what: &str) -> String {
        let started = Instant::now();
        while started.elapsed() < timeout {
            self.assert_alive(what);
            let log = fs::read_to_string(&self.stdout_path).unwrap_or_default();
            if let Some(line) = log.lines().find(|line| line.contains(needle)) {
                return line.to_string();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!(
            "[{what}] {timeout:?} 内服务日志里没出现「{needle}」；日志 {}",
            self.stdout_path.display()
        );
    }

    /// `/tasks` 最近 160 条里落在 `dbnum` 上的任务号（房间重建那一类不算）。
    pub fn task_ids(&self, dbnum: u32) -> BTreeSet<String> {
        let list = self.get("tasks?limit=160").expect("无法获取断言前的任务快照");
        list.get("tasks")
            .and_then(Value::as_array)
            .expect("任务快照缺少 tasks 数组")
            .iter()
            .filter(|task| {
                task["dbnum"] == dbnum && task["kind"] != "room_rebuild"
            })
            .map(|task| task["task_id"].as_str().expect("任务快照缺少 task_id").to_owned())
            .collect()
    }

    fn has_unfinished_task_matching(&self, dbnum: Option<u32>) -> bool {
        let Some(list) = self.get("tasks?limit=160") else {
            return true;
        };
        list.get("tasks")
            .and_then(Value::as_array)
            .is_none_or(|tasks| {
                tasks.iter().any(|task| {
                    let matches_dbnum = match dbnum {
                        Some(target) => task.get("dbnum").and_then(Value::as_u64) == Some(target as u64),
                        None => true,
                    };
                    matches_dbnum
                        && !matches!(
                            task.get("state").and_then(Value::as_str),
                            Some("succeeded" | "partial" | "yielded" | "failed")
                        )
                })
            })
    }

    pub fn has_unfinished_task(&self, dbnum: u32) -> bool {
        self.has_unfinished_task_matching(Some(dbnum))
    }

    pub fn has_any_unfinished_task(&self) -> bool {
        self.has_unfinished_task_matching(None)
    }

    /// `dbnum` 上不在 `before` 里的任务（完整的任务 JSON），按任务号排——任务号带时刻和序号，新的在后。
    pub fn new_tasks(&self, dbnum: u32, before: &BTreeSet<String>) -> Vec<Value> {
        self.task_ids(dbnum)
            .into_iter()
            .filter(|id| !before.contains(id))
            .filter_map(|id| self.get(&format!("tasks/{id}")))
            .collect()
    }

    /// 最近一条落在 `dbnum` 且右端 == `end` 的数据批次任务；`intent` 为 `Some` 时仅匹配指定 `detail.intent`。
    pub fn latest_task(&self, dbnum: u32, end: u32) -> Option<Value> {
        self.latest_task_for_intent(dbnum, end, None)
    }

    pub fn latest_task_for_intent(
        &self,
        dbnum: u32,
        end: u32,
        intent: Option<&str>,
    ) -> Option<Value> {
        let list = self.get("tasks?limit=50&kind=data_batch")?;
        let tasks = list.get("tasks")?.as_array()?;
        let entry = tasks
            .iter()
            .find(|task| data_batch_matches(task, dbnum, end, intent))?;
        let id = entry.get("task_id")?.as_str()?;
        self.get(&format!("tasks/{id}"))
    }

    /// 最近一条**已落终态**的、落在 `dbnum` 且右端 == `end` 的数据批次任务；`intent` 为 `Some` 时仅匹配指定 `detail.intent`。
    pub fn latest_terminal_task_for_intent(
        &self,
        dbnum: u32,
        end: u32,
        intent: Option<&str>,
    ) -> Option<Value> {
        let list = self.get("tasks?limit=50&kind=data_batch")?;
        let tasks = list.get("tasks")?.as_array()?;
        let id = latest_terminal_task_id_from_tasks(tasks, dbnum, end, intent)?;
        self.get(&format!("tasks/{id}"))
    }

    /// 等 `(dbnum, end)` 的数据批次收尾落终态并返回该终态任务。
    /// `registry.finish` 之间仍有瞬时收尾窗口（例如 SYST 落完 `applied_sesno` 后还要跑 ~35–80ms
    /// `mdb_reload` 再落 `task_end` 与 `finish`，DESI 也有 ~10–30ms）。这里在同 `(dbnum, end)`
    /// 仍有批次正在收尾、或尚未出现终态批次时短等至多 `timeout`，并确认本进程启动的任务已把
    pub fn wait_terminal_task(
        &mut self,
        dbnum: u32,
        end: u32,
        timeout: Duration,
        what: &str,
    ) -> Option<Value> {
        self.wait_terminal_task_for_intent(dbnum, end, None, timeout, what)
    }

    pub fn wait_terminal_task_for_intent(
        &mut self,
        dbnum: u32,
        end: u32,
        intent: Option<&str>,
        timeout: Duration,
        what: &str,
    ) -> Option<Value> {
        let started = Instant::now();
        loop {
            self.assert_alive(what);
            let tasks = self
                .get("tasks?limit=50&kind=data_batch")
                .and_then(|list| list.get("tasks").and_then(Value::as_array).cloned());
            if let Some(tasks) = tasks.as_deref() {
                if !data_batch_still_closing_for_intent(tasks, dbnum, end, intent) {
                    if let Some(task_id) =
                        latest_terminal_task_id_from_tasks(tasks, dbnum, end, intent)
                    {
                        if let Some(task) = self.get(&format!("tasks/{task_id}")) {
                            self.wait_task_finished_log_if_started(
                                &task_id,
                                Duration::from_secs(3),
                            );
                            return Some(task);
                        }
                    }
                }
            }
            if started.elapsed() >= timeout {
                return self.latest_terminal_task_for_intent(dbnum, end, intent);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// 最多短等 `timeout` 让 `[增量] 执行完毕 task={task_id} ` 落盘，防止预算门紧接着 `kill()` 截断尾行。
    fn wait_task_finished_log_if_started(&mut self, task_id: &str, timeout: Duration) {
        let marker = format!("task={task_id}");
        let done_marker = format!("[增量] 执行完毕 task={task_id} ");
        let started = Instant::now();
        loop {
            let log = fs::read_to_string(&self.stdout_path).unwrap_or_default();
            if !log.contains(&marker) || log.contains(&done_marker) {
                return;
            }
            if started.elapsed() >= timeout {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// `/model/records` 的行数；根已经不在文件最新会话的索引里（被删）时服务回 400，这里记成 `None`。
    pub fn records_count(&self, root: &str) -> Option<usize> {
        let url = format!("{}/model/records", self.base);
        self.runtime.block_on(async {
            let response = self
                .client
                .post(&url)
                .json(&serde_json::json!({ "generation_root": root }))
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .unwrap_or_else(|e| panic!("POST {url}: {e}"));
            let status = response.status();
            let text = response.text().await.unwrap_or_default();
            if status.as_u16() == 400 && text.contains("索引里没有它") {
                return None;
            }
            assert!(status.is_success(), "POST {url} → {status}: {text}");
            let payload: Value = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("POST {url} 回的不是 JSON: {e}\n{text}"));
            Some(
                payload
                    .get("items")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
            )
        })
    }

    /// 直查自己起的那台 surreal：这根名下还有几条 `inst_relate`（覆盖祖先链 `anc`、直接 `in` 与 `owner`）。
    /// O2 的库上半边：ADR-088 那类「库上还留着老行」只有这里看得见。
    pub fn store_rows_under(&self, root: &str) -> u64 {
        let (word1, word2) = root
            .split_once('/')
            .or_else(|| root.split_once('_'))
            .unwrap_or_else(|| panic!("refno {root:?} 不是 a/b"));
        let refno_u64 = (word1.trim().parse::<u64>().expect("refno word1") << 32)
            | word2.trim().parse::<u64>().expect("refno word2");
        let root_key = format!("{}_{}", word1.trim(), word2.trim());
        let sql = format!(
            "SELECT count() AS n FROM inst_relate WHERE anc CONTAINS {refno_u64} \
             OR in = type::thing('pe', '{root_key}') OR owner = type::thing('pe', '{root_key}') GROUP ALL;"
        );
        let url = format!("http://127.0.0.1:{}/sql", self.surreal_port);
        self.runtime.block_on(async {
            let response = self
                .db_client
                .post(&url)
                .basic_auth("root", Some("root"))
                .header("surreal-ns", &self.surreal_ns)
                .header("surreal-db", &self.surreal_db)
                .header("Accept", "application/json")
                .body(sql.clone())
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .unwrap_or_else(|e| panic!("surreal /sql: {e}"));
            let text = response.text().await.unwrap_or_default();
            let payload: Value = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("surreal /sql 回的不是 JSON: {e}\n{text}"));
            let statement = payload
                .get(0)
                .unwrap_or_else(|| panic!("surreal /sql 没有语句结果：{text}"));
            assert_eq!(
                statement.get("status").and_then(Value::as_str),
                Some("OK"),
                "surreal /sql 语句失败：{sql}\n{text}"
            );
            statement
                .get("result")
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(|row| row.get("n"))
                .and_then(Value::as_u64)
                .unwrap_or(0)
        })
    }

    /// 启动复核结束后还会有新的周期扫描，不能依赖后续轮次的 model_ready。
    pub fn wait_startup_reconcile(&mut self, timeout: Duration, what: &str) {
        let started = Instant::now();
        loop {
            self.assert_alive(what);
            if self.get("health").and_then(|health| {
                health.pointer("/initialization/startup_reconcile_pending").and_then(Value::as_bool)
            }) == Some(false) {
                eprintln!("  [{what}] 启动复核已结束");
                return;
            }
            assert!(started.elapsed() < timeout, "[{what}] 等待启动复核超时，日志 {}", self.stdout_path.display());
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// `/health.catalogue_reconcile`（本进程最近一次目录版本核对）。
    fn catalogue_reconcile(&self) -> Option<Value> {
        let health = self.get("health")?;
        health.get("catalogue_reconcile").cloned()
    }

    pub fn wait_catalogue_out_of_scope_behind(
        &mut self,
        expected: &[u32],
        timeout: Duration,
        what: &str,
    ) -> Value {
        let started = Instant::now();
        let mut last = String::from("（还没跑过目录版本核对）");
        loop {
            self.assert_alive(what);
            if let Some(snapshot) = self.catalogue_reconcile() {
                let behind = snapshot
                    .get("behind_out_of_scope_libraries")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_u64).collect::<Vec<_>>())
                    .unwrap_or_default();
                last = serde_json::to_string(&snapshot).unwrap_or_default();
                if expected
                    .iter()
                    .all(|dbnum| behind.contains(&(*dbnum as u64)))
                {
                    eprintln!("  [{what}] 目录版本核对：{last}（照旧不出声）");
                    return snapshot;
                }
            }
            assert!(
                started.elapsed() < timeout,
                "[{what}] {timeout:?} 内 `/health.catalogue_reconcile.behind_out_of_scope_libraries` \
                 没点到 {expected:?}（最后看到 {last}）；日志 {}",
                self.stdout_path.display()
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn wait_catalogue_stamp_only(
        &mut self,
        expected: &[u32],
        timeout: Duration,
        what: &str,
    ) -> Value {
        let started = Instant::now();
        let mut last = String::from("（还没跑过目录版本核对）");
        loop {
            self.assert_alive(what);
            if let Some(snapshot) = self.catalogue_reconcile() {
                let stamp_only = snapshot
                    .pointer("/catalogue_cascade/stamp_only")
                    .and_then(Value::as_array)
                    .map(|items| items.iter().filter_map(Value::as_u64).collect::<Vec<_>>())
                    .unwrap_or_default();
                last = serde_json::to_string(&snapshot).unwrap_or_default();
                if expected
                    .iter()
                    .all(|dbnum| stamp_only.contains(&(*dbnum as u64)))
                {
                    eprintln!("  [{what}] 目录版本核对：{last}");
                    return snapshot;
                }
            }
            assert!(
                started.elapsed() < timeout,
                "[{what}] {timeout:?} 内 `catalogue_cascade.stamp_only` 没排到 {expected:?}（最后看到 {last}）；日志 {}",
                self.stdout_path.display()
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// 等下一次**安静**的对账：`at` 与点名都换了，且 stale / stamp_only 都空。
    pub fn wait_catalogue_quiet(&mut self, since: &str, timeout: Duration, what: &str) -> Value {
        let started = Instant::now();
        let mut last = String::from("（还没等到新的对账）");
        loop {
            self.assert_alive(what);
            if let Some(snapshot) = self.catalogue_reconcile() {
                let at = snapshot.get("at").and_then(Value::as_str).unwrap_or("");
                last = snapshot.to_string();
                if at > since && catalogue_reconcile_is_quiet(&snapshot) {
                    eprintln!("  [{what}] 下一拍安静：{last}");
                    return snapshot;
                }
            }
            assert!(
                started.elapsed() < timeout,
                "[{what}] {timeout:?} 内没等到安静的那一拍（最后看到 {last}）；日志 {}",
                self.stdout_path.display()
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// 本次运行自己的 surreal（不给 `--url` 它会去连缺省地址，所以这里总是显式给）。程序路径取环境变量
    pub fn rvm_compare(
        &self,
        snapshot: &Path,
        rvm: Option<&Path>,
        tag: &str,
    ) -> Result<(), String> {
        let exe = std::env::var_os("AIOS_RVM_VERIFY_EXE")
            .map(PathBuf::from)
            .ok_or("AIOS_RVM_VERIFY_EXE 未设（rvm_verify.exe 的路径）")?;
        if !snapshot.is_file() {
            return Err(format!("快照不在：{}", snapshot.display()));
        }
        let mut command = Command::new(&exe);
        command
            .env_remove("AIOS_REPLAY_TICKET_FILE")
            .env_remove("PLANT_SITE_TICKET_SECRET");
        command
            .arg("compare")
            .arg("--snapshot")
            .arg(snapshot)
            .arg("--url")
            .arg(format!("ws://127.0.0.1:{}", self.surreal_port))
            .arg("--ns")
            .arg(&self.surreal_ns)
            .arg("--db")
            .arg(&self.surreal_db)
            .arg("--user")
            .arg("root")
            .arg("--password")
            .arg("root");
        if let Some(rvm) = rvm {
            command.arg("--rvm").arg(rvm);
        }
        // 布尔后的网格是被测服务落在本次运行目录里的（`PLANT_ASSET_ROOT` = 运行目录下的 assets）。
        // `rvm_verify` 不给 `PLANT_MESH_DIR` 时按当前目录找 `assets/meshes`——那是仓根，找不到，
        command.env("PLANT_MESH_DIR", self.run_dir.join("assets").join("meshes"));
        let output = command
            .output()
            .map_err(|error| format!("run {}: {error}", exe.display()))?;
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let log = self.run_dir.join(format!("rvm-compare-{tag}.log"));
        let _ = fs::write(&log, &text);
        if output.status.success() {
            return Ok(());
        }
        let mut tail: Vec<&str> = text.lines().rev().take(14).collect();
        tail.reverse();
        Err(format!(
            "rvm_verify compare 不过（{}，全文 {}）：\n{}",
            output.status,
            log.display(),
            tail.join("\n")
        ))
    }

    pub fn store_rows(&self, sql: &str) -> Vec<Value> {
        let url = format!("http://127.0.0.1:{}/sql", self.surreal_port);
        let body = self.runtime.block_on(async {
            let response = self
                .db_client
                .post(&url)
                .basic_auth("root", Some("root"))
                .header("surreal-ns", &self.surreal_ns)
                .header("surreal-db", &self.surreal_db)
                .header("Accept", "application/json")
                .body(sql.to_string())
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .unwrap_or_else(|e| panic!("surreal /sql: {e}"));
            response.text().await.unwrap_or_default()
        });
        let payload: Value = serde_json::from_str(&body)
            .unwrap_or_else(|e| panic!("surreal /sql 回的不是 JSON: {e}\n{body}"));
        let mut rows = Vec::new();
        for statement in payload.as_array().into_iter().flatten() {
            assert_eq!(
                statement.get("status").and_then(Value::as_str),
                Some("OK"),
                "surreal /sql 语句失败：{sql}\n{body}"
            );
            match statement.get("result") {
                Some(Value::Array(items)) => rows.extend(items.iter().cloned()),
                Some(Value::Null) | None => {}
                Some(other) => rows.push(other.clone()),
            }
        }
        rows
    }

    /// 等房间这一面收敛，三张房间表才读得：整库房间对齐没有欠账（`/health.room_build.alignment_debt.owed_dbnums`
    pub fn wait_rooms_settled(&mut self, timeout: Duration, what: &str) {
        const STABLE_FOR: Duration = Duration::from_secs(3);
        let started = Instant::now();
        let mut settled_since: Option<Instant> = None;
        loop {
            self.assert_alive(what);
            let health = self.get("health").unwrap_or(Value::Null);
            let owed = health
                .pointer("/room_build/alignment_debt/owed_dbnums")
                .and_then(Value::as_array)
                .map(Vec::len);
            let sweeping = health
                .pointer("/room_build/debt_sweep/in_flight")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let unfinished = self.unfinished_tasks();
            let pending = health.pointer("/room_build/pending/count").and_then(Value::as_u64);
            if owed == Some(0) && pending==Some(0) && !sweeping && unfinished == Some(0) {
                let since = *settled_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= STABLE_FOR {
                    eprintln!(
                        "  [{what}] 房间已收敛（{:.1}s）",
                        started.elapsed().as_secs_f64()
                    );
                    return;
                }
            } else {
                settled_since = None;
            }
            assert!(
                started.elapsed() < timeout,
                "[{what}] {timeout:?} 内房间这一面没有收敛：欠整库房间对齐的库 {}、清扫器在跑={sweeping}、没做完的任务 {}；日志 {}",
                owed.map_or_else(
                    || "（/health 里没有这一格）".to_string(),
                    |count| format!("{count} 个")
                ),
                unfinished.map_or_else(
                    || "（任务表取不到）".to_string(),
                    |count| format!("{count} 条")
                ),
                self.stdout_path.display()
            );
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    /// 任务表最近 160 条里还没落终态的有几条（哪个库、哪一类都算，房间重建也算）；任务表取不到回 `None`。
    fn unfinished_tasks(&self) -> Option<usize> {
        let list = self.get("tasks?limit=160")?;
        let tasks = list.get("tasks")?.as_array()?;
        Some(
            tasks
                .iter()
                .filter(|task| {
                    !matches!(
                        task.get("state").and_then(Value::as_str),
                        Some("succeeded" | "partial" | "yielded" | "failed")
                    )
                })
                .count(),
        )
    }

    /// 三张房间表读成一份快照，给 `rooms_equal_fresh_init` 对拍用（`assertions::room_tables_differ`）。
    pub fn room_tables(&self) -> RoomTables {
        let plain = |row: &Value, key: &str| match row.get(key) {
            None | Some(Value::Null) => "null".to_string(),
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
        };
        let number = |row: &Value, key: &str| row.get(key).and_then(Value::as_f64);
        let mut tables = RoomTables::new();
        let mut put = |table: &'static str, mut rows: Vec<RoomRow>| {
            rows.sort_by(|a, b| {
                a.identity.cmp(&b.identity).then_with(|| {
                    a.numbers
                        .partial_cmp(&b.numbers)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            });
            tables.insert(table, rows);
        };
        put(
            "room_relate",
            self.store_rows(
                "SELECT <string>in AS panel, <string>out AS member, room_num, inside_count, center_dist FROM room_relate;",
            )
            .iter()
            .map(|row| RoomRow {
                identity: format!(
                    "面板 {} → 成员 {} 房间号 {} inside_count {}",
                    plain(row, "panel"),
                    plain(row, "member"),
                    plain(row, "room_num"),
                    plain(row, "inside_count")
                ),
                numbers: vec![number(row, "center_dist")],
            })
            .collect(),
        );
        put(
            "room_panel_relate",
            self.store_rows(
                "SELECT <string>in AS room, <string>out AS panel, room_num FROM room_panel_relate;",
            )
            .iter()
            .map(|row| RoomRow {
                identity: format!(
                    "房间 {} → 面板 {} 房间号 {}",
                    plain(row, "room"),
                    plain(row, "panel"),
                    plain(row, "room_num")
                ),
                numbers: Vec::new(),
            })
            .collect(),
        );
        put(
            "room_panel_anchor",
            self.store_rows(
                "SELECT panel_refno, room_refno, room_name, room_num, room_code, min_z, max_z FROM room_panel_anchor;",
            )
            .iter()
            .map(|row| RoomRow {
                identity: format!(
                    "面板 {} 房间 {} 房间名 {} 房间号 {} 房间码 {}",
                    plain(row, "panel_refno"),
                    plain(row, "room_refno"),
                    plain(row, "room_name"),
                    plain(row, "room_num"),
                    plain(row, "room_code")
                ),
                numbers: vec![number(row, "min_z"), number(row, "max_z")],
            })
            .collect(),
        );
        tables
    }

    /// [`Self::store_room_edges_under`] 的边集合里取 `room_num`。
    pub fn store_rooms_of(&self, root: &str) -> BTreeSet<String> {
        self.store_room_edges_under(root)
            .into_iter()
            .filter_map(|edge| edge.rsplit('|').next().map(str::to_string))
            .collect()
    }

    /// 一个根名下**整棵子树**的构件（含根自身）。`inst_relate.anc` 只记直接祖先链，所以逐层下探——
    /// 不是一句 `anc CONTAINS` 就完事：2026-10-27 在 room-cross 的库里实测，EQUI `24384/24776` 的
    /// `anc CONTAINS` 只回直接子件 `24384_24777` 一个，而房间边正挂在那个子件上（R124 / R144 / R411 / R413），
    /// 且 `inst_relate` 是 `in = pe:<refno>, out = inst_info:<id>`，孩子 `pe` 必须读 `in`；
    /// 另同步走 `<-pe_owner`，确保被删构件即使 `inst_relate` 已清也能查到残留的子孙 `room_relate` 边。
    fn store_subtree_members(&self, root: &str) -> Vec<String> {
        const MAX_MEMBERS: usize = 2000;
        const MAX_DEPTH: usize = 8;
        let root_key = root.replace('/', "_");
        let mut seen = BTreeSet::from([root_key.clone()]);
        let mut members = vec![root_key.clone()];
        let mut frontier = vec![root_key];
        for _ in 0..MAX_DEPTH {
            if frontier.is_empty() {
                break;
            }
            let sql = build_subtree_children_sql(&frontier);
            let children: Vec<String> = self
                .store_rows(&sql)
                .iter()
                .filter_map(Value::as_str)
                .filter_map(normalize_pe_member_id)
                .collect();
            frontier = Vec::new();
            for child in children {
                if seen.insert(child.clone()) {
                    members.push(child.clone());
                    frontier.push(child);
                }
            }
            assert!(
                members.len() <= MAX_MEMBERS,
                "根 {root} 的子树超过 {MAX_MEMBERS} 个构件，这道断言不再适用（先收窄根名，或改成按窗口取边）"
            );
        }
        members
    }

    pub fn remember_deletion_members(&mut self, roots: &[String]) {
        for root in roots {
            let members = self.store_subtree_members(root);
            let known = self.deletion_members.entry(root.clone()).or_default();
            known.extend(members);
            eprintln!("  [删除前] {root} 已记录 {} 个成员（含根）", known.len());
        }
    }

    pub fn previous_member_residue(&self, root: &str) -> Vec<Value> {
        self.deletion_members.get(root)
            .map(|members| self.store_rows(&previous_member_sql(members)))
            .unwrap_or_default()
    }

    /// 整棵子树上的房间边集合，每条边写成 `构件|面板|房间号`（边逐构件按边目标读，走 `unique_room_relate`
    pub fn store_room_edges_under(&self, root: &str) -> BTreeSet<String> {
        let mut edges = BTreeSet::new();
        for member in self.store_subtree_members(root) {
            let rows = self.store_rows(&format!(
                "LET $pe = type::thing('pe', '{member}');\n\
                 SELECT record::id(in) AS panel, room_num FROM $pe<-room_relate;"
            ));
            for row in rows {
                let panel = row.get("panel").and_then(Value::as_str).unwrap_or("");
                let room = row.get("room_num").and_then(Value::as_str).unwrap_or("");
                if !panel.is_empty() && !room.is_empty() {
                    edges.insert(format!("{member}|{panel}|{room}"));
                }
            }
        }
        edges
    }

    pub fn batch_failure_ledger_has_park(&self, dbnum: u32, end_sesno: u32) -> bool {
        let logs_dir = self.run_dir.join("logs");
        let Ok(entries) = fs::read_dir(&logs_dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !(name.starts_with("batch-failures-") && name.ends_with(".jsonl")) {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                if jsonl_contains_batch_park(&text, dbnum, end_sesno) {
                    return true;
                }
            }
        }
        false
    }
}

pub(crate) fn normalize_pe_member_id(raw: &str) -> Option<String> {
    let stripped = raw.trim().trim_start_matches("pe:");
    let (w1, w2) = stripped.split_once('_').or_else(|| stripped.split_once('/'))?;
    w1.trim().parse::<u64>().ok()?;
    w2.trim().parse::<u64>().ok()?;
    Some(format!("{}_{}", w1.trim(), w2.trim()))
}

pub(crate) fn previous_member_sql(members: &BTreeSet<String>) -> String {
    assert!(!members.is_empty());
    let keys = members.iter().map(|member| {
        let key = normalize_pe_member_id(member).expect("必须是已核实的成员编号");
        format!("type::thing('pe', '{key}')")
    }).collect::<Vec<_>>().join(", ");
    // 直接从边表按构件端匹配，不依赖 pe 顶点、祖先链、房间号仍然存在。
    format!(
        "SELECT VALUE <string>id FROM inst_relate WHERE in IN [{keys}];\n\
         SELECT VALUE <string>id FROM room_relate WHERE out IN [{keys}];"
    )
}

pub(crate) fn expected_park_streak(db_type: &str) -> u64 {
    if is_meta_db_type(db_type) { 3 } else { 1 }
}

pub(crate) fn build_subtree_children_sql(frontier: &[String]) -> String {
    let refnos: Vec<String> = frontier
        .iter()
        .map(|member| refno_u64(member).to_string())
        .collect();
    let pe_refs: Vec<String> = frontier
        .iter()
        .map(|member| format!("type::thing('pe', '{}')", member.replace('/', "_")))
        .collect();
    let mut statements = vec![format!(
        "SELECT VALUE record::id(in) FROM inst_relate WHERE anc CONTAINSANY [{}] OR owner IN [{}];",
        refnos.join(", "),
        pe_refs.join(", ")
    )];
    for member in frontier {
        let key = member.replace('/', "_");
        statements.push(format!(
            "SELECT VALUE record::id(in) FROM type::thing('pe', '{key}')<-pe_owner;"
        ));
    }
    statements.join("\n")
}

pub(crate) fn jsonl_contains_batch_park(text: &str, dbnum: u32, end_sesno: u32) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            return false;
        };
        if entry.get("dbnum").and_then(Value::as_u64) != Some(u64::from(dbnum))
            || entry.get("end_sesno").and_then(Value::as_i64) != Some(i64::from(end_sesno))
        {
            return false;
        }
        match entry.get("event").and_then(Value::as_str) {
            Some("batch_park") => entry.get("auto_retry").and_then(Value::as_bool) == Some(false),
            Some("batch_failure") => {
                entry.get("parked").and_then(Value::as_bool) == Some(true)
                    && entry.get("auto_retry_left").and_then(Value::as_u64) == Some(0)
            }
            _ => false,
        }
    })
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = self.surreal.kill();
        let _ = self.surreal.wait();
    }
}

pub(crate) fn is_meta_db_type(db_type: &str) -> bool {
    matches!(
        db_type.trim().to_ascii_uppercase().as_str(),
        "SYST" | "DICT" | "COMM" | "MISC" | "GLB" | "GLOB"
    )
}

/// 没有过期目录时服务可省略整个反查结果。缺字段、读取失败或反查降级都不能证明已收敛。
pub(crate) fn catalogue_reconcile_is_quiet(snapshot: &Value) -> bool {
    snapshot["trigger"] == "periodic"
        && snapshot["stale_catalogue_dbnums"].as_array().is_some_and(Vec::is_empty)
        && snapshot["unreadable_catalogue_dbnums"] == 0
        && snapshot["catalogue_cascade_degraded"] == false
        && snapshot.get("catalogue_cascade").is_none_or(|cascade| {
            cascade["stamp_only"].as_array().is_some_and(Vec::is_empty)
                && cascade["roots"].as_object().is_some_and(|roots| roots.is_empty())
        })
}

fn single_rollback<'a>(
    fresh: &'a [Value], dbnum: u32, end: u32, log: &str,
) -> Result<&'a str, String> {
    // 同一右端可能有旧任务。只数本步提交之后的新重建，包括仍在排队的重复任务。
    let jobs: Vec<_> = fresh.iter().filter(|task| {
        task["dbnum"] == dbnum && task["kind"] == "data_batch"
            && task_intent(task) == Some("reinitialize")
    }).collect();
    let [job] = jobs.as_slice() else {
        return Err(format!("应有一条新重建任务，实际 {} 条", jobs.len()));
    };
    if job["end_sesno"] != end || job["state"] != "succeeded"
        || job["detail"]["reinit_trigger"] != "rollback"
    {
        return Err(format!("任务 {} 右端、状态或来源不符", job["task_id"]));
    }
    let stage = format!("dbnum={dbnum} 执行阶段: ");
    let wipes: Vec<_> = log.lines().filter(|line| {
        line.contains(&stage) && line.contains("按 ADR-021 整库清空重建")
    }).collect();
    if wipes.len() != 1 || !wipes[0].contains("检测到回退") {
        return Err(format!("应按回退清库一次，实际 {wipes:?}"));
    }
    job["task_id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| "缺任务号".into())
}

#[test]
fn rollback_requires_one_new_success_and_exactly_one_automatic_wipe() {
    let ok = serde_json::json!({
        "dbnum": 8000, "end_sesno": 726, "kind": "data_batch", "task_id": "first",
        "state": "succeeded", "detail": {"intent":"reinitialize", "reinit_trigger":"rollback"}
    });
    let log = "dbnum=8000 执行阶段: 检测到回退（731 → 726），按 ADR-021 整库清空重建";
    let mut duplicate = ok.clone();
    duplicate["task_id"] = "second".into();
    duplicate["state"] = "queued".into();
    let check = |jobs: &[Value], text: &str| single_rollback(jobs, 8000, 726, text).map(str::to_owned);
    let one = std::slice::from_ref(&ok);
    assert_eq!(check(one, log).unwrap(), "first");
    assert!(check(&[], log).is_err());
    assert!(check(&[ok.clone(), duplicate], log).is_err());
    assert!(check(one, "").is_err());
    assert!(check(one, &format!("{log}\n{log}")).is_err());
    assert!(check(one, &log.replace("检测到回退", "人工重新解析")).is_err());
    assert!(check(one, &log.replace("8000", "7997")).is_err());
}

fn task_intent(task: &Value) -> Option<&str> {
    task.pointer("/detail/intent")
        .or_else(|| task.get("intent"))
        .and_then(Value::as_str)
}

fn data_batch_matches(task: &Value, dbnum: u32, sesno: u32, intent: Option<&str>) -> bool {
    task.get("dbnum").and_then(Value::as_u64) == Some(dbnum as u64)
        && task.get("end_sesno").and_then(Value::as_u64) == Some(sesno as u64)
        && task.get("kind").and_then(Value::as_str) == Some("data_batch")
        && intent.is_none_or(|want| task_intent(task) == Some(want))
}

/// 判断 `(dbnum, sesno)` 上是否有 `data_batch` 正处在「水位已落、任务收尾未完」的瞬时窗口：
/// - 只要存在处于 `running`（或其它非终态非 `queued`）的 `data_batch`（即使历史里已有更早的
/// - 若存在 `queued` 且尚无任何同 `(dbnum, sesno)` 的终态任务，返回 `true`；
/// - 若已有终态任务、仅对账轮随后又排了一条 `queued`（2026-10-27 记过的重排场景），返回 `false`。
pub(crate) fn data_batch_still_closing_from_tasks(
    tasks: &[Value],
    dbnum: u32,
    sesno: u32,
) -> bool {
    data_batch_still_closing_for_intent(tasks, dbnum, sesno, None)
}

pub(crate) fn data_batch_still_closing_for_intent(
    tasks: &[Value],
    dbnum: u32,
    sesno: u32,
    intent: Option<&str>,
) -> bool {
    let mut has_terminal = false;
    let mut has_queued = false;
    for task in tasks {
        if !data_batch_matches(task, dbnum, sesno, intent) {
            continue;
        }
        match task.get("state").and_then(Value::as_str) {
            Some("succeeded" | "partial" | "yielded" | "failed") => has_terminal = true,
            Some("queued") => has_queued = true,
            _ => return true,
        }
    }
    has_queued && !has_terminal
}

pub(crate) fn latest_terminal_task_id_from_tasks(
    tasks: &[Value],
    dbnum: u32,
    end: u32,
    intent: Option<&str>,
) -> Option<String> {
    tasks
        .iter()
        .find(|task| {
            data_batch_matches(task, dbnum, end, intent)
                && matches!(
                    task.get("state").and_then(Value::as_str),
                    Some("succeeded" | "failed" | "partial")
                )
        })
        .and_then(|task| task.get("task_id").and_then(Value::as_str))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_receipt_preserves_sync_time_header_and_legacy_fixture_support() {
        let run = tempfile::tempdir().unwrap();
        let stamp = "2026-12-17T01:02:03.123456700+08:00";
        let mut report = serde_json::json!({
            "to_sesno": 728, "header_sesno_after": 727, "half": "pages",
            "rollback": false, "written_at": stamp
        });
        record_step_applied(run.path(), 1, 8000, &report);
        report.as_object_mut().unwrap().remove("written_at");
        record_step_applied(run.path(), 2, 7997, &report);
        let lines = std::fs::read_to_string(run.path().join("steps.jsonl")).unwrap();
        let steps: Vec<Value> = lines.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
        assert_eq!(steps[0]["written_at"], stamp);
        assert_eq!(steps[0]["applied_sesno"], 728);
        assert_eq!(steps[0]["header_sesno_after"], 727);
        assert_eq!(steps[0]["half"], "pages");
        assert_eq!(steps[1]["seq"], 2);
        assert_eq!(steps[1]["dbnum"], 7997);
        assert!(steps[1]["written_at"].is_null());
        chrono::DateTime::parse_from_rfc3339(steps[1]["applied_at"].as_str().unwrap()).unwrap();
    }

    fn minimal_case() -> Case {
        serde_json::from_value(serde_json::json!({
            "name": "plain",
            "dbnum": 8000,
            "db_file": "AvevaMarineSample/ams000/ams8000_0001",
            "start": 725,
            "steps": []
        }))
        .expect("minimal case")
    }

    #[test]
    fn quiet_catalogue_requires_a_complete_read_and_no_pending_work() {
        let quiet = serde_json::json!({
            "trigger": "periodic", "stale_catalogue_dbnums": [],
            "unreadable_catalogue_dbnums": 0, "catalogue_cascade_degraded": false
        });
        assert!(catalogue_reconcile_is_quiet(&quiet));
        for field in quiet.as_object().unwrap().keys() {
            let mut incomplete = quiet.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert!(!catalogue_reconcile_is_quiet(&incomplete), "{field}");
        }
        for change in [
            serde_json::json!({"stale_catalogue_dbnums": [7000]}),
            serde_json::json!({"unreadable_catalogue_dbnums": 1}),
            serde_json::json!({"catalogue_cascade_degraded": true}),
            serde_json::json!({"catalogue_cascade": {"stamp_only": [8000], "roots": {}}}),
            serde_json::json!({"catalogue_cascade": {"stamp_only": [], "roots": {"8000": 1}}}),
        ] {
            let mut sample = quiet.clone();
            sample.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            assert!(!catalogue_reconcile_is_quiet(&sample), "{sample}");
        }
    }

    #[test]
    fn fast_poll_skips_race_budget_delay_and_watch_cases() {
        let plain = minimal_case();
        assert!(fast_poll_allowed_for_case(&plain));

        let mut budget_case = minimal_case();
        budget_case.budget_gate = true;
        assert!(!fast_poll_allowed_for_case(&budget_case));

        let race_case: Case = serde_json::from_value(serde_json::json!({
            "name": "race",
            "dbnum": 8000,
            "db_file": "AvevaMarineSample/ams000/ams8000_0001",
            "start": 725,
            "steps": [
                { "to": 727, "race": { "next": 728, "message_contains": "anchor" } }
            ]
        }))
        .expect("race case");
        assert!(!fast_poll_allowed_for_case(&race_case));

        let mut delay_case = minimal_case();
        delay_case
            .service_env
            .insert("AIOS_TEST_DELAY_BEFORE_FROZEN_VERIFY".into(), "727:20000".into());
        assert!(!fast_poll_allowed_for_case(&delay_case));

        let mut watch_case = minimal_case();
        watch_case
            .service_env
            .insert("AIOS_WATCH_POLL_SECS".into(), "5".into());
        assert!(!fast_poll_allowed_for_case(&watch_case));
    }

    #[test]
    fn effective_service_env_respects_flags_and_case_overrides() {
        let mut c = minimal_case();
        c.service_env
            .insert("AIOS_STARTUP_CAL_EQUIP".into(), "1".into());
        let injected = effective_service_env(&c, true, false);
        assert_eq!(
            injected.get("AIOS_WATCH_MIN_SWEEP_GAP_SECS").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            injected.get("AIOS_STARTUP_CAL_EQUIP").map(String::as_str),
            Some("1"),
            "用例显式 service_env 应覆盖默认注入"
        );

        let mut race_or_budget = minimal_case();
        race_or_budget.budget_gate = true;
        let product = effective_service_env(&race_or_budget, true, true);
        assert!(!product.contains_key("AIOS_WATCH_POLL_SECS"));
        assert!(!product.contains_key("AIOS_STARTUP_CAL_EQUIP"));
    }
}

#[cfg(test)]
mod binary_resolution_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gen-model-replay-bin-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, b"").expect("write dummy file");
    }

    #[test]
    fn resolve_fixture_exe_prefers_override_and_rejects_missing_override() {
        let dir = TempDirGuard::new("override");
        let server_exe = dir.0.join("release").join(bin_file_name("aios-database"));
        let sibling_fixture = dir.0.join("release").join(bin_file_name("db_session_fixture"));
        let override_fixture = dir.0.join("custom").join(bin_file_name("db_session_fixture"));
        touch(&server_exe);
        touch(&sibling_fixture);
        touch(&override_fixture);

        let resolved = resolve_fixture_exe(
            Some(override_fixture.as_os_str().to_os_string()),
            &server_exe,
            None,
        )
        .expect("override fixture exists");
        assert_eq!(resolved, override_fixture);

        let missing = dir.0.join("missing").join(bin_file_name("db_session_fixture"));
        let err = resolve_fixture_exe(
            Some(missing.as_os_str().to_os_string()),
            &server_exe,
            None,
        )
        .expect_err("missing explicit override must fail closed");
        assert!(err.contains("AIOS_REPLAY_FIXTURE_EXE"));
    }

    #[test]
    fn resolve_fixture_exe_picks_sibling_next_to_server_exe() {
        let dir = TempDirGuard::new("sibling");
        let server_exe = dir.0.join("debug").join(bin_file_name("aios-database"));
        let sibling_fixture = dir.0.join("debug").join(bin_file_name("db_session_fixture"));
        touch(&server_exe);
        touch(&sibling_fixture);

        let resolved = resolve_fixture_exe(None, &server_exe, None).expect("sibling fixture");
        assert_eq!(resolved, sibling_fixture);
    }

    #[test]
    fn resolve_fixture_exe_falls_back_to_current_exe_ancestors_when_server_is_in_release_dir() {
        let dir = TempDirGuard::new("ancestor");
        let server_exe = dir.0.join("release").join(bin_file_name("aios-database"));
        let debug_fixture = dir.0.join("debug").join(bin_file_name("db_session_fixture"));
        let fake_current_exe = dir
            .0
            .join("debug")
            .join("deps")
            .join(bin_file_name("increment_replay"));
        touch(&server_exe);
        touch(&debug_fixture);
        touch(&fake_current_exe);

        let resolved =
            resolve_fixture_exe(None, &server_exe, Some(&fake_current_exe)).expect("ancestor debug fixture");
        assert_eq!(resolved, debug_fixture);
    }

    #[test]
    fn resolve_fixture_exe_fails_closed_when_missing_everywhere() {
        let dir = TempDirGuard::new("missing");
        let server_exe = dir.0.join("release").join(bin_file_name("aios-database"));
        let fake_current_exe = dir
            .0
            .join("debug")
            .join("deps")
            .join(bin_file_name("increment_replay"));
        touch(&server_exe);
        touch(&fake_current_exe);

        let err = resolve_fixture_exe(None, &server_exe, Some(&fake_current_exe))
            .expect_err("missing db_session_fixture must error instead of returning broken path");
        assert!(err.contains("aios-probes"));
    }
}
