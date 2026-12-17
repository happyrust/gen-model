//! 机器级 mosquitto（规范 046 第 8.3.4 节）。
//!
//! 程序在 `<安装根>\bin\mosquitto\`，配置、口令文件、ACL、持久化在 `<安装根>\run\broker\`（升级不覆盖），
//! 日志在 `<安装根>\logs\broker.log`。口令只在调用 `mosquitto_passwd` 时出现在它的参数里，不进 `broker.json`、
//! 不进日志、不进审计。进程跟代理不是一路：代理退出不带它走；`desired = running` 时代理起来会再拉起。

use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;

use crate::http::{Request, Response};
use crate::server::Shared;
use crate::timefmt;
use crate::{AGENT_VERSION, proto};

const SCHEMA: u32 = 1;
const DEFAULT_PORT: u16 = 1883;
const DEFAULT_BIND: &str = "0.0.0.0";

fn gate() -> &'static Mutex<()> {
    static G: OnceLock<Mutex<()>> = OnceLock::new();
    G.get_or_init(|| Mutex::new(()))
}

fn lock() -> std::sync::MutexGuard<'static, ()> {
    gate().lock().unwrap_or_else(|e| e.into_inner())
}

static QUIESCED: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

fn quiesce_map() -> &'static Mutex<HashMap<PathBuf, usize>> {
    QUIESCED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn quiesce_key(root: &Path) -> PathBuf {
    let abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    #[cfg(windows)]
    return PathBuf::from(abs.to_string_lossy().to_ascii_lowercase());
    #[cfg(not(windows))]
    abs
}

fn enter_quiesce(root: &Path) {
    let key = quiesce_key(root);
    let mut g = quiesce_map().lock().unwrap_or_else(|e| e.into_inner());
    *g.entry(key).or_insert(0) += 1;
}

fn leave_quiesce(root: &Path) {
    let key = quiesce_key(root);
    let mut g = quiesce_map().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(count) = g.get_mut(&key) {
        if *count <= 1 {
            g.remove(&key);
        } else {
            *count -= 1;
        }
    }
}

fn is_quiesced(root: &Path) -> bool {
    let key = quiesce_key(root);
    let g = quiesce_map().lock().unwrap_or_else(|e| e.into_inner());
    g.get(&key).copied().unwrap_or(0) > 0
}

struct Unquiesce(PathBuf);

impl Drop for Unquiesce {
    fn drop(&mut self) {
        leave_quiesce(&self.0);
    }
}

pub fn mosquitto_dir(root: &Path) -> PathBuf {
    root.join("bin").join("mosquitto")
}

pub fn mosquitto_exe(root: &Path) -> PathBuf {
    mosquitto_dir(root).join("mosquitto.exe")
}

fn passwd_exe(root: &Path) -> PathBuf {
    mosquitto_dir(root).join("mosquitto_passwd.exe")
}

fn broker_dir(root: &Path) -> PathBuf {
    root.join("run").join("broker")
}

fn conf_path(root: &Path) -> PathBuf {
    broker_dir(root).join("mosquitto.conf")
}

fn passwd_path(root: &Path) -> PathBuf {
    broker_dir(root).join("passwd")
}

fn acl_path(root: &Path) -> PathBuf {
    broker_dir(root).join("acl")
}

fn data_dir(root: &Path) -> PathBuf {
    broker_dir(root).join("data")
}

fn state_path(root: &Path) -> PathBuf {
    broker_dir(root).join("broker.json")
}

fn log_path(root: &Path) -> PathBuf {
    root.join("logs").join("broker.log")
}

fn err_path(root: &Path) -> PathBuf {
    root.join("logs").join("broker.err")
}

/// 账号名：`collab-<group_id>`，`group_id` 原样，不改大小写。
pub fn username_for(group_id: &str) -> String {
    format!("collab-{group_id}")
}

/// ACL：每个账号一行 `user` 加两行 `topic`，此外什么都没有（规范 8.2）。
pub fn render_acl(accounts: &[proto::BrokerAccount]) -> String {
    let mut out = String::new();
    for a in accounts {
        out.push_str("user ");
        out.push_str(&a.username);
        out.push('\n');
        out.push_str("topic readwrite Sync/E3d/");
        out.push_str(&a.group_id);
        out.push('\n');
        out.push_str("topic readwrite Sync/E3d/");
        out.push_str(&a.group_id);
        out.push_str("/#\n");
    }
    out
}

/// mosquitto 2.1 把配置值里的引号当成路径的一部分，所以这里只把反斜杠换成正斜杠，不加引号。
fn slash_path(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn slash_dir(path: &Path) -> String {
    let mut s = slash_path(path);
    if !s.ends_with('/') {
        s.push('/');
    }
    s
}

/// mosquitto.conf。路径用正斜杠。2.1 不剥配置值上的引号，加了引号反而打不开文件。
pub fn render_conf(bind: &str, port: u16, passwd: &Path, acl: &Path, data: &Path, log: &Path) -> String {
    format!(
        "listener {port} {bind}\nallow_anonymous false\npassword_file {pw}\nacl_file {acl}\npersistence true\npersistence_location {data}\nlog_dest file {log}\n",
        pw = slash_path(passwd),
        acl = slash_path(acl),
        data = slash_dir(data),
        log = slash_path(log),
    )
}

pub fn firewall_for(port: u16) -> proto::BrokerFirewall {
    let rule_name = format!("AiosCollabBroker-{port}");
    let command = format!("netsh advfirewall firewall add rule name=\"{rule_name}\" dir=in action=allow protocol=TCP localport={port}");
    proto::BrokerFirewall { rule_name, command }
}

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
struct FileState {
    schema: u32,
    desired: String,
    bind: String,
    port: u16,
    accounts: Vec<proto::BrokerAccount>,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    started_at: Option<String>,
    /// 进程创建时间（Windows FILETIME）。和 pid 一起核对是不是还是当初拉起的那一个。
    #[serde(default)]
    started_ticks: u64,
    #[serde(default)]
    last_error: Option<String>,
}

impl Default for FileState {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            desired: "stopped".into(),
            bind: DEFAULT_BIND.into(),
            port: DEFAULT_PORT,
            accounts: Vec::new(),
            pid: None,
            started_at: None,
            started_ticks: 0,
            last_error: None,
        }
    }
}

impl FileState {
    fn normalize(mut self) -> Self {
        if self.schema == 0 {
            self.schema = SCHEMA;
        }
        if self.desired != "running" {
            self.desired = "stopped".into();
        }
        if self.bind.trim().is_empty() {
            self.bind = DEFAULT_BIND.into();
        }
        if self.port == 0 {
            self.port = DEFAULT_PORT;
        }
        self
    }
}

enum LoadState {
    Missing,
    Loaded(FileState),
    Broken(String),
    IoErr(String),
}

fn load_state(root: &Path) -> LoadState {
    let path = state_path(root);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LoadState::Missing,
        Err(e) => return LoadState::IoErr(format!("读不了 broker.json：{e}")),
    };
    match serde_json::from_str::<FileState>(text.trim_start_matches('\u{feff}')) {
        Ok(s) if s.schema > SCHEMA => {
            LoadState::Broken(format!("broker.json 的格式版本是 {}，本代理只认 {SCHEMA}", s.schema))
        }
        Ok(s) => LoadState::Loaded(s.normalize()),
        Err(e) => LoadState::Broken(format!("broker.json 读不懂：{e}")),
    }
}

fn load_for_status(root: &Path) -> FileState {
    match load_state(root) {
        LoadState::Missing => FileState::default(),
        LoadState::Loaded(s) => s,
        LoadState::Broken(msg) | LoadState::IoErr(msg) => {
            let mut s = FileState::default();
            s.last_error = Some(msg);
            s
        }
    }
}

fn load_for_mutate(root: &Path) -> Result<FileState, Fail> {
    match load_state(root) {
        LoadState::Missing => Ok(FileState::default()),
        LoadState::Loaded(s) => Ok(s),
        LoadState::Broken(msg) | LoadState::IoErr(msg) => {
            Err(Fail::new(500, proto::error_code::INTERNAL, msg))
        }
    }
}

fn save(root: &Path, state: &FileState) -> Result<(), String> {
    let path = state_path(root);
    let text = serde_json::to_string_pretty(state).map_err(|e| format!("生成不了 broker.json：{e}"))?;
    atomic_write(&path, text.as_bytes())
}

fn tmp_path_for(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| format!("{}.tmp", n.to_string_lossy()))
        .unwrap_or_else(|| "broker.tmp".into());
    path.with_file_name(name)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("建不了目录 {}：{e}", dir.display()))?;
    }
    let tmp = tmp_path_for(path);
    let write = || -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("写不进 {}：{e}", path.display())
    })
}

#[derive(Debug)]
struct Fail {
    status: u16,
    code: &'static str,
    message: String,
}

impl Fail {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}

fn installed(root: &Path) -> bool {
    mosquitto_exe(root).is_file()
}

fn require_installed(root: &Path) -> Result<(), Fail> {
    if installed(root) && passwd_exe(root).is_file() {
        Ok(())
    } else if installed(root) {
        Err(Fail::new(409, proto::error_code::BROKER_NOT_INSTALLED, "包里有 mosquitto.exe，但没有 mosquitto_passwd.exe，建不了账号"))
    } else {
        Err(Fail::new(409, proto::error_code::BROKER_NOT_INSTALLED, "发布包里没有 bin\\mosquitto\\mosquitto.exe"))
    }
}

fn require_broker_exe(root: &Path) -> Result<(), Fail> {
    if installed(root) {
        Ok(())
    } else {
        Err(Fail::new(409, proto::error_code::BROKER_NOT_INSTALLED, "发布包里没有 bin\\mosquitto\\mosquitto.exe"))
    }
}

fn check_bind(bind: &str) -> Result<(), Fail> {
    if bind.is_empty() || bind.len() > 255 || bind.chars().any(|c| c.is_whitespace() || c == '/' || c == '\\' || c == '"') || bind.contains("://") {
        return Err(Fail::new(400, proto::error_code::BAD_REQUEST, "bind 只能是主机名或 IP，不能带空格、斜杠"));
    }
    Ok(())
}

fn check_port(port: u16) -> Result<(), Fail> {
    if port == 0 {
        Err(Fail::new(400, proto::error_code::BAD_REQUEST, "端口要在 1–65535"))
    } else {
        Ok(())
    }
}

/// `GET /v1/broker/status?port=`。空着、非数字、0 都拒绝；不传这个参数时状态接口保持原样。
fn parse_probe_port(raw: &str) -> Result<u16, Fail> {
    match raw.parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(Fail::new(400, "invalid_input", "查询参数 port 要是 1–65535 的整数")),
    }
}

fn check_group_id(group_id: &str) -> Result<(), Fail> {
    if proto::is_ident(group_id) {
        Ok(())
    } else {
        Err(Fail::new(400, proto::error_code::BAD_REQUEST, "group_id 只能是字母或数字开头，后面可加字母、数字、_、-，最长 32 个字符"))
    }
}

fn scrub(text: String, secret: &str) -> String {
    if secret.is_empty() { text } else { text.replace(secret, "••••") }
}

fn run_passwd(root: &Path, args: &[&str], secret: &str) -> Result<(), String> {
    let exe = passwd_exe(root);
    let mut cmd = Command::new(&exe);
    cmd.args(args).current_dir(exe.parent().unwrap_or(Path::new("."))).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().map_err(|e| scrub(format!("起不了 mosquitto_passwd：{e}"), secret))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let out_s = String::from_utf8_lossy(&out.stdout);
    let code = out.status.code().unwrap_or(1);
    Err(scrub(format!("mosquitto_passwd 退出码 {code}：{}{}", err.trim(), out_s.trim()), secret))
}

fn write_passwd(root: &Path, username: &str, password: &str) -> Result<(), String> {
    std::fs::create_dir_all(broker_dir(root)).map_err(|e| format!("建不了 broker 目录：{e}"))?;
    let file = passwd_path(root);
    let file_s = file.display().to_string();
    let create = !file.is_file() || std::fs::metadata(&file).map(|m| m.len() == 0).unwrap_or(true);
    if create {
        run_passwd(root, &["-b", "-c", &file_s, username, password], password)
    } else {
        run_passwd(root, &["-b", &file_s, username, password], password)
    }
}

fn delete_passwd_user(root: &Path, username: &str) -> Result<(), String> {
    let file = passwd_path(root);
    if !file.is_file() {
        return Ok(());
    }
    let file_s = file.display().to_string();
    // 用户不在文件里时 mosquitto_passwd -D 会失败：账号账本已经删了，口令文件里没有也不算失败。
    match run_passwd(root, &["-D", &file_s, username], "") {
        Ok(()) => Ok(()),
        Err(e) if e.contains("not found") || e.contains("找不到") => Ok(()),
        Err(e) => Err(e),
    }
}

fn status_of(root: &Path, state: &FileState, probe: Option<u16>) -> proto::BrokerStatus {
    let exe = mosquitto_exe(root);
    let running = process_is_ours(state);
    // 不带 ?port= 时仍看已保存端口，自己的进程占着不算占用。
    // 带了别的端口就探测那个端口；问的正是自己正在听的端口则 port_owner 留空。
    let target = probe.unwrap_or(state.port);
    let port_owner = if probe.is_some() && running && target == state.port {
        None
    } else {
        win::listener_on(target).filter(|o| !running || state.pid != Some(o.pid))
    };
    proto::BrokerStatus {
        schema: SCHEMA,
        agent_version: AGENT_VERSION.into(),
        installed: exe.is_file(),
        version: if exe.is_file() { version_of(&exe) } else { String::new() },
        running,
        pid: running.then_some(state.pid).flatten(),
        started_at: running.then(|| state.started_at.clone()).flatten(),
        desired: state.desired.clone(),
        bind: state.bind.clone(),
        port: state.port,
        port_owner,
        accounts: state.accounts.clone(),
        last_error: state.last_error.clone(),
        firewall: firewall_for(state.port),
    }
}

fn process_is_ours(state: &FileState) -> bool {
    let Some(pid) = state.pid else { return false };
    if state.started_ticks == 0 {
        return false;
    }
    match win::query(pid) {
        Some(info) => info.ticks == state.started_ticks && is_mosquitto_name(&info.name),
        None => false,
    }
}

fn is_mosquitto_name(name: &str) -> bool {
    let name = name.rsplit(['\\', '/']).next().unwrap_or(name);
    name.eq_ignore_ascii_case("mosquitto.exe") || name.eq_ignore_ascii_case("mosquitto")
}

fn stop_process(state: &mut FileState) -> bool {
    let Some(pid) = state.pid else { return false };
    if !process_is_ours(state) {
        state.pid = None;
        state.started_at = None;
        state.started_ticks = 0;
        return false;
    }
    let ok = win::kill(pid);
    state.pid = None;
    state.started_at = None;
    state.started_ticks = 0;
    ok
}

fn wait_until_free(port: u16, dying: Option<u32>) {
    for _ in 0..20 {
        match win::listener_on(port) {
            None => return,
            Some(o) if Some(o.pid) == dying => std::thread::sleep(Duration::from_millis(100)),
            Some(_) => return,
        }
    }
}

fn port_taken(port: u16) -> Option<proto::PortOwner> {
    win::listener_on(port)
}

fn start_process(root: &Path, state: &mut FileState) -> Result<(), String> {
    require_broker_exe(root).map_err(|e| e.message)?;
    if state.accounts.is_empty() {
        return Err("先建账号".into());
    }
    if !passwd_path(root).is_file() {
        return Err("口令文件不在，请重新保存账号".into());
    }
    if let Some(owner) = port_taken(state.port) {
        let name = if owner.name.is_empty() { "程序名未知".into() } else { owner.name };
        return Err(format!("端口 {} 被别的进程占着（pid {}，{name}）", state.port, owner.pid));
    }
    std::fs::create_dir_all(data_dir(root)).map_err(|e| format!("建不了 broker 数据目录：{e}"))?;
    if let Some(dir) = log_path(root).parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("建不了日志目录：{e}"))?;
    }
    atomic_write(&acl_path(root), render_acl(&state.accounts).as_bytes())?;
    let conf = render_conf(&state.bind, state.port, &passwd_path(root), &acl_path(root), &data_dir(root), &log_path(root));
    atomic_write(&conf_path(root), conf.as_bytes())?;
    let err_file = open_trunc(&err_path(root))?;
    let exe = mosquitto_exe(root);
    let pid = spawn_mosquitto(&exe, &conf_path(root), err_file)?;
    std::thread::sleep(Duration::from_millis(400));
    if !win::alive(pid) {
        let why = std::fs::read_to_string(err_path(root)).unwrap_or_default();
        let why = why.trim();
        return Err(if why.is_empty() { format!("mosquitto 刚启动就退出了（pid {pid}）") } else { format!("mosquitto 刚启动就退出了：{}", clip(why, 400)) });
    }
    let ticks = win::query(pid).map(|i| i.ticks).unwrap_or(0);
    if ticks == 0 || !win::query(pid).is_some_and(|i| is_mosquitto_name(&i.name)) {
        let _ = win::kill(pid);
        return Err("拉起了进程，但核对不上 mosquitto 的进程号和启动时间".into());
    }
    state.pid = Some(pid);
    state.started_ticks = ticks;
    state.started_at = Some(timefmt::now_iso());
    state.last_error = None;
    Ok(())
}

fn open_trunc(path: &Path) -> Result<File, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("建不了目录 {}：{e}", dir.display()))?;
    }
    File::create(path).map_err(|e| format!("写不了 {}：{e}", path.display()))
}

fn clip(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n { s.to_string() } else { s.chars().skip(count - n).collect() }
}

fn spawn_mosquitto(exe: &Path, conf: &Path, err_file: File) -> Result<u32, String> {
    let run = |flags: u32| {
        let mut cmd = Command::new(exe);
        cmd.arg("-c").arg(conf).current_dir(exe.parent().unwrap_or(Path::new("."))).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::from(err_file.try_clone().map_err(|e| e.to_string())?));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(flags);
        }
        #[cfg(not(windows))]
        let _ = flags;
        cmd.spawn().map_err(|e| format!("起不了 mosquitto：{e}"))
    };
    #[cfg(windows)]
    let flags = 0x0800_0000 | 0x0000_0008 | 0x0000_0200;
    #[cfg(windows)]
    let child = run(flags | 0x0100_0000).or_else(|_| run(flags))?;
    #[cfg(not(windows))]
    let child = run(0)?;
    let pid = child.id();
    drop(child);
    Ok(pid)
}

fn exe_stamp(exe: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(exe).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), modified))
}

fn version_of(exe: &Path) -> String {
    if let Some(v) = version_cache(exe) {
        return v;
    }
    let v = probe_version(exe);
    if !v.is_empty() {
        remember_version(exe, &v);
    }
    v
}

fn version_cache(exe: &Path) -> Option<String> {
    let stamp = exe_stamp(exe);
    let g = VERSIONS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap_or_else(|e| e.into_inner());
    g.iter().find(|(p, s, _)| p == exe && *s == stamp).map(|(_, _, v)| v.clone())
}

fn remember_version(exe: &Path, v: &str) {
    let stamp = exe_stamp(exe);
    let mut g = VERSIONS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = g.iter_mut().find(|(p, _, _)| p == exe) {
        slot.1 = stamp;
        slot.2 = v.to_string();
    } else {
        g.push((exe.to_path_buf(), stamp, v.to_string()));
    }
}

fn clear_version_cache(root: &Path) {
    let key = quiesce_key(root);
    let mut g = VERSIONS.get_or_init(|| Mutex::new(Vec::new())).lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|(p, _, _)| !(p.starts_with(root) || quiesce_key(p).starts_with(&key)));
}

static VERSIONS: OnceLock<Mutex<Vec<(PathBuf, Option<(u64, u128)>, String)>>> = OnceLock::new();

fn probe_version(exe: &Path) -> String {
    let mut cmd = Command::new(exe);
    cmd.arg("-h").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let Ok(mut child) = cmd.spawn() else { return String::new() };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > Duration::from_secs(3) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(_) => break,
        }
    }
    let Ok(out) = child.wait_with_output() else { return String::new() };
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    parse_version(&text).unwrap_or_default()
}

fn parse_version(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let at = lower.find("version ")?;
    let rest = text[at + "version ".len()..].trim();
    let token: String = rest.split_whitespace().next()?.chars().take(32).collect();
    if token.is_empty() { None } else { Some(token) }
}

/// 代理启动、以及每 60 秒：`desired = running` 且记的进程不在了就拉起。失败写 `last_error`，返回那句原因。
pub fn ensure_desired(root: &Path) -> Option<String> {
    let _g = lock();
    if is_quiesced(root) {
        return None;
    }
    let mut state = match load_state(root) {
        LoadState::Missing => return None,
        LoadState::Loaded(s) => s,
        LoadState::Broken(msg) | LoadState::IoErr(msg) => return Some(msg),
    };
    if state.desired != "running" {
        return None;
    }
    if process_is_ours(&state) {
        if state.last_error.is_some() {
            state.last_error = None;
            let _ = save(root, &state);
        }
        return None;
    }
    if state.accounts.is_empty() {
        let msg = "先建账号".to_string();
        if state.last_error.as_deref() != Some(msg.as_str()) {
            state.last_error = Some(msg.clone());
            state.pid = None;
            state.started_at = None;
            state.started_ticks = 0;
            let _ = save(root, &state);
        }
        return Some(msg);
    }
    match start_process(root, &mut state) {
        Ok(()) => {
            state.desired = "running".into();
            state.last_error = None;
            let _ = save(root, &state);
            None
        }
        Err(e) => {
            state.pid = None;
            state.started_at = None;
            state.started_ticks = 0;
            state.last_error = Some(e.clone());
            let _ = save(root, &state);
            Some(e)
        }
    }
}

/// 换文件前停进程，不改 `desired`。真停了一个进程才回 `true`。
pub fn quiesce(root: &Path) -> bool {
    let _g = lock();
    enter_quiesce(root);
    let mut state = match load_state(root) {
        LoadState::Loaded(s) => s,
        LoadState::Missing | LoadState::Broken(_) | LoadState::IoErr(_) => return false,
    };
    let had_pid = state.pid.is_some();
    let stopped = stop_process(&mut state);
    if stopped || (had_pid && state.pid.is_none()) {
        let _ = save(root, &state);
    }
    stopped
}

/// 换完文件：`desired = running` 就再拉起。没这个打算回 `Ok(false)`。
pub fn resume(root: &Path) -> Result<bool, String> {
    let _g = lock();
    let _unquiesce = Unquiesce(root.to_path_buf());
    clear_version_cache(root);
    let mut state = match load_state(root) {
        LoadState::Missing => return Ok(false),
        LoadState::Loaded(s) => s,
        LoadState::Broken(msg) | LoadState::IoErr(msg) => return Err(msg),
    };
    if state.desired != "running" {
        return Ok(false);
    }
    if process_is_ours(&state) {
        return Ok(false);
    }
    match start_process(root, &mut state) {
        Ok(()) => {
            state.last_error = None;
            save(root, &state)?;
            Ok(true)
        }
        Err(e) => {
            state.last_error = Some(e.clone());
            let _ = save(root, &state);
            Err(e)
        }
    }
}

fn reload(root: &Path, state: &mut FileState) -> Result<bool, String> {
    if !process_is_ours(state) {
        return Ok(false);
    }
    let dying = state.pid;
    let port = state.port;
    stop_process(state);
    wait_until_free(port, dying);
    start_process(root, state)?;
    Ok(true)
}

fn same_group(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn check_not_busy(sh: &std::sync::Arc<Shared>, root: &Path) -> Option<Response> {
    if let Some(id) = sh.default_site().active_job_id() {
        return Some(err_busy(format!("有任务 #{id} 正在跑，暂时不能操作 broker"), Some(id)));
    }
    if is_quiesced(root) {
        return Some(err_busy("正在升级换文件，暂时不能操作 broker", None));
    }
    None
}

/// `GET/POST/PUT/DELETE /v1/broker/*`。调用方已经挡掉了带站点的路径。
pub(crate) async fn handle(sh: &std::sync::Arc<Shared>, req: &Request) -> Response {
    let segs: Vec<&str> = req.path.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).collect();
    let method = req.method.as_str();
    let root = sh.cfg.root.clone();
    let outcome = match (method, segs.as_slice()) {
        ("GET", ["v1", "broker", "status"]) => status_resp(&root, req).await,
        ("POST", ["v1", "broker", "start"]) => match check_not_busy(sh, &root) {
            Some(r) => r,
            None => start_resp(sh, req, &root).await,
        },
        ("POST", ["v1", "broker", "stop"]) => match check_not_busy(sh, &root) {
            Some(r) => r,
            None => stop_resp(sh, req, &root).await,
        },
        ("GET", ["v1", "broker", "accounts"]) => accounts_resp(&root).await,
        ("PUT", ["v1", "broker", "accounts"]) => match check_not_busy(sh, &root) {
            Some(r) => r,
            None => put_resp(sh, req, &root).await,
        },
        ("DELETE", ["v1", "broker", "accounts"]) => match check_not_busy(sh, &root) {
            Some(r) => r,
            None => delete_resp(sh, req, &root).await,
        },
        _ => match method_allow(&segs) {
            Some(allow) => err(405, proto::error_code::METHOD_NOT_ALLOWED, format!("这个端点只认 {allow}")).with_header("Allow", allow),
            None => err(404, proto::error_code::NOT_FOUND, "没有这个端点"),
        },
    };
    outcome
}

pub fn method_allow(segs: &[&str]) -> Option<&'static str> {
    Some(match segs {
        ["v1", "broker", "status"] => "GET",
        ["v1", "broker", "start"] | ["v1", "broker", "stop"] => "POST",
        ["v1", "broker", "accounts"] => "GET, PUT, DELETE",
        _ => return None,
    })
}

async fn status_resp(root: &PathBuf, req: &Request) -> Response {
    let probe = match req.query("port") {
        None => None,
        Some(raw) => match parse_probe_port(raw) {
            Ok(port) => Some(port),
            Err(f) => return err(f.status, f.code, f.message),
        },
    };
    let root = root.clone();
    let st = tokio::task::spawn_blocking(move || {
        let _g = lock();
        let state = load_for_status(&root);
        status_of(&root, &state, probe)
    })
    .await;
    match st {
        Ok(st) => json_ok(&st),
        Err(e) => err(500, proto::error_code::INTERNAL, format!("读 broker 状态异常：{e}")),
    }
}

async fn accounts_resp(root: &PathBuf) -> Response {
    let root = root.clone();
    let rows = tokio::task::spawn_blocking(move || {
        let _g = lock();
        load_for_mutate(&root).map(|s| s.accounts)
    })
    .await;
    match rows {
        Ok(Ok(accounts)) => json_ok(&serde_json::json!({ "schema": SCHEMA, "agent_version": AGENT_VERSION, "accounts": accounts })),
        Ok(Err(f)) => err(f.status, f.code, f.message),
        Err(e) => err(500, proto::error_code::INTERNAL, format!("读 broker 账号异常：{e}")),
    }
}

async fn start_resp(sh: &std::sync::Arc<Shared>, req: &Request, root: &Path) -> Response {
    let body = if req.body.is_empty() {
        proto::BrokerStartRequest::default()
    } else {
        match serde_json::from_slice::<proto::BrokerStartRequest>(&req.body) {
            Ok(b) => b,
            Err(e) => {
                sh.audit(req, "broker.start", serde_json::json!({}), None, None, "bad_request");
                return err(400, proto::error_code::BAD_REQUEST, format!("请求体认不出来：{e}"));
            }
        }
    };
    let root = root.to_path_buf();
    let started = tokio::task::spawn_blocking(move || do_start(&root, body.port, body.bind)).await;
    match started {
        Ok(Ok(st)) => {
            sh.audit(req, "broker.start", serde_json::json!({ "port": st.port, "bind": st.bind }), None, None, "ok");
            json_ok(&st)
        }
        Ok(Err(f)) => {
            sh.audit(req, "broker.start", serde_json::json!({}), None, None, f.code);
            err(f.status, f.code, f.message)
        }
        Err(e) => err(500, proto::error_code::INTERNAL, format!("启动 broker 异常：{e}")),
    }
}

fn do_start(root: &Path, port: Option<u16>, bind: Option<String>) -> Result<proto::BrokerStatus, Fail> {
    let _g = lock();
    if is_quiesced(root) {
        return Err(Fail::new(409, proto::error_code::BUSY, "正在升级换文件，暂时不能操作 broker"));
    }
    require_broker_exe(root)?;
    let mut state = load_for_mutate(root)?;
    let port = port.unwrap_or(state.port);
    let bind = bind.filter(|s| !s.is_empty()).unwrap_or_else(|| state.bind.clone());
    check_port(port)?;
    check_bind(&bind)?;
    if state.accounts.is_empty() {
        return Err(Fail::new(409, proto::error_code::REJECTED, "先建账号"));
    }
    let ours = process_is_ours(&state);
    if ours && state.port == port && state.bind == bind {
        state.desired = "running".into();
        state.last_error = None;
        save(root, &state).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, e))?;
        return Ok(status_of(root, &state, None));
    }
    if (!ours || state.port != port)
        && let Some(owner) = port_taken(port)
    {
        let name = if owner.name.is_empty() { "程序名未知".to_string() } else { owner.name.clone() };
        return Err(Fail::new(409, proto::error_code::BROKER_PORT_TAKEN, format!("端口 {port} 被别的进程占着（pid {}，{name}）", owner.pid)));
    }
    if ours {
        let dying = state.pid;
        let old_port = state.port;
        stop_process(&mut state);
        wait_until_free(old_port, dying);
    }
    if let Some(owner) = port_taken(port) {
        let name = if owner.name.is_empty() { "程序名未知".to_string() } else { owner.name.clone() };
        return Err(Fail::new(409, proto::error_code::BROKER_PORT_TAKEN, format!("端口 {port} 被别的进程占着（pid {}，{name}）", owner.pid)));
    }
    state.port = port;
    state.bind = bind;
    state.desired = "running".into();
    match start_process(root, &mut state) {
        Ok(()) => {
            state.last_error = None;
            save(root, &state).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, e))?;
            Ok(status_of(root, &state, None))
        }
        Err(e) => {
            state.desired = "running".into();
            state.last_error = Some(e.clone());
            let _ = save(root, &state);
            if e.contains("被别的进程占着") {
                Err(Fail::new(409, proto::error_code::BROKER_PORT_TAKEN, e))
            } else if e.contains("没有") && e.contains("mosquitto") {
                Err(Fail::new(409, proto::error_code::BROKER_NOT_INSTALLED, e))
            } else if e.contains("先建账号") {
                Err(Fail::new(409, proto::error_code::REJECTED, e))
            } else {
                Err(Fail::new(500, proto::error_code::INTERNAL, e))
            }
        }
    }
}

async fn stop_resp(sh: &std::sync::Arc<Shared>, req: &Request, root: &Path) -> Response {
    let root = root.to_path_buf();
    let stopped = tokio::task::spawn_blocking(move || do_stop(&root)).await;
    match stopped {
        Ok(Ok(st)) => {
            sh.audit(req, "broker.stop", serde_json::json!({}), None, None, "ok");
            json_ok(&st)
        }
        Ok(Err(f)) => {
            sh.audit(req, "broker.stop", serde_json::json!({}), None, None, f.code);
            err(f.status, f.code, f.message)
        }
        Err(e) => err(500, proto::error_code::INTERNAL, format!("停止 broker 异常：{e}")),
    }
}

/// 把 broker 停掉并记成不再拉起。测试收尾用：就算接口没调成，也不留进程。
pub fn force_stop(root: &Path) {
    let _ = do_stop(root);
}

fn do_stop(root: &Path) -> Result<proto::BrokerStatus, Fail> {
    let _g = lock();
    if is_quiesced(root) {
        return Err(Fail::new(409, proto::error_code::BUSY, "正在升级换文件，暂时不能操作 broker"));
    }
    let mut state = load_for_mutate(root)?;
    stop_process(&mut state);
    state.desired = "stopped".into();
    state.last_error = None;
    save(root, &state).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, e))?;
    Ok(status_of(root, &state, None))
}

async fn put_resp(sh: &std::sync::Arc<Shared>, req: &Request, root: &Path) -> Response {
    let body: proto::PutBrokerAccountRequest = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(_) => {
            sh.audit(req, "broker.account", serde_json::json!({ "group_id": serde_json::Value::Null, "created": false }), None, None, "bad_request");
            return err(400, proto::error_code::BAD_REQUEST, "请求体认不出来");
        }
    };
    let group_id = body.group_id;
    let password = body.password;
    if let Err(f) = check_group_id(&group_id) {
        sh.audit(req, "broker.account", serde_json::json!({ "group_id": group_id, "created": false }), None, None, f.code);
        return err(f.status, f.code, f.message);
    }
    if password.chars().count() < 16 {
        sh.audit(req, "broker.account", serde_json::json!({ "group_id": group_id, "created": false }), None, None, "bad_request");
        return err(400, proto::error_code::BAD_REQUEST, "口令至少 16 个字符");
    }
    if password.chars().any(|c| c.is_control()) {
        sh.audit(req, "broker.account", serde_json::json!({ "group_id": group_id, "created": false }), None, None, "bad_request");
        return err(400, proto::error_code::BAD_REQUEST, "口令不能含控制字符");
    }
    let root = root.to_path_buf();
    let gid = group_id.clone();
    let pw = password;
    let done = tokio::task::spawn_blocking(move || do_put(&root, &gid, &pw)).await;
    match done {
        Ok(Ok(out)) => {
            sh.audit(req, "broker.account", serde_json::json!({ "group_id": group_id, "created": out.created }), None, None, "ok");
            json_ok(&serde_json::json!({
                "schema": SCHEMA,
                "agent_version": AGENT_VERSION,
                "username": out.username,
                "created": out.created,
                "reloaded": out.reloaded,
            }))
        }
        Ok(Err(f)) => {
            sh.audit(req, "broker.account", serde_json::json!({ "group_id": group_id, "created": false }), None, None, f.code);
            err(f.status, f.code, f.message)
        }
        Err(e) => err(500, proto::error_code::INTERNAL, format!("保存 broker 账号异常：{e}")),
    }
}

#[derive(Debug)]
struct PutOut {
    username: String,
    created: bool,
    reloaded: bool,
}

fn do_put(root: &Path, group_id: &str, password: &str) -> Result<PutOut, Fail> {
    let _g = lock();
    if is_quiesced(root) {
        return Err(Fail::new(409, proto::error_code::BUSY, "正在升级换文件，暂时不能操作 broker"));
    }
    require_installed(root)?;
    let mut state = load_for_mutate(root)?;
    let username = username_for(group_id);
    let existing = state.accounts.iter().position(|a| same_group(&a.group_id, group_id));
    let created = existing.is_none();
    let old_username = existing.map(|i| state.accounts[i].username.clone());
    write_passwd(root, &username, password).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, scrub(e, password)))?;
    if let Some(old) = old_username.as_deref()
        && old != username
    {
        let _ = delete_passwd_user(root, old);
    }
    let now = timefmt::now_iso();
    match existing {
        Some(i) => {
            let created_at = state.accounts[i].created_at.clone();
            state.accounts[i] = proto::BrokerAccount { username: username.clone(), group_id: group_id.to_string(), created_at };
        }
        None => state.accounts.push(proto::BrokerAccount { username: username.clone(), group_id: group_id.to_string(), created_at: now }),
    }
    let acl = render_acl(&state.accounts);
    atomic_write(&acl_path(root), acl.as_bytes()).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, e))?;
    let reloaded = match reload(root, &mut state) {
        Ok(v) => v,
        Err(e) => {
            state.last_error = Some(scrub(e.clone(), password));
            let _ = save(root, &state);
            return Err(Fail::new(500, proto::error_code::INTERNAL, format!("账号已写入，但 broker 重启失败：{}", scrub(e, password))));
        }
    };
    save(root, &state).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, e))?;
    Ok(PutOut { username, created, reloaded })
}

async fn delete_resp(sh: &std::sync::Arc<Shared>, req: &Request, root: &Path) -> Response {
    let body: proto::DeleteBrokerAccountRequest = match serde_json::from_slice(&req.body) {
        Ok(b) => b,
        Err(e) => {
            sh.audit(req, "broker.account_delete", serde_json::json!({}), None, None, "bad_request");
            return err(400, proto::error_code::BAD_REQUEST, format!("请求体认不出来：{e}"));
        }
    };
    if let Err(f) = check_group_id(&body.group_id) {
        sh.audit(req, "broker.account_delete", serde_json::json!({ "group_id": body.group_id }), None, None, f.code);
        return err(f.status, f.code, f.message);
    }
    let root = root.to_path_buf();
    let gid = body.group_id.clone();
    let done = tokio::task::spawn_blocking(move || do_delete(&root, &gid)).await;
    match done {
        Ok(Ok(out)) => {
            sh.audit(req, "broker.account_delete", serde_json::json!({ "group_id": body.group_id, "removed": out.removed }), None, None, "ok");
            json_ok(&serde_json::json!({ "removed": out.removed, "reloaded": out.reloaded }))
        }
        Ok(Err(f)) => {
            sh.audit(req, "broker.account_delete", serde_json::json!({ "group_id": body.group_id }), None, None, f.code);
            err(f.status, f.code, f.message)
        }
        Err(e) => err(500, proto::error_code::INTERNAL, format!("删除 broker 账号异常：{e}")),
    }
}

struct DelOut {
    removed: bool,
    reloaded: bool,
}

fn do_delete(root: &Path, group_id: &str) -> Result<DelOut, Fail> {
    let _g = lock();
    if is_quiesced(root) {
        return Err(Fail::new(409, proto::error_code::BUSY, "正在升级换文件，暂时不能操作 broker"));
    }
    let mut state = load_for_mutate(root)?;
    let Some(i) = state.accounts.iter().position(|a| same_group(&a.group_id, group_id)) else {
        return Ok(DelOut { removed: false, reloaded: false });
    };
    let username = state.accounts[i].username.clone();
    state.accounts.remove(i);
    if passwd_exe(root).is_file() {
        delete_passwd_user(root, &username).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, e))?;
    }
    atomic_write(&acl_path(root), render_acl(&state.accounts).as_bytes()).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, e))?;
    let reloaded = if state.accounts.is_empty() {
        let stopped = process_is_ours(&state);
        if stopped {
            stop_process(&mut state);
            state.last_error = Some("没有账号，broker 已停".into());
        }
        stopped
    } else {
        match reload(root, &mut state) {
            Ok(v) => v,
            Err(e) => {
                state.last_error = Some(e.clone());
                let _ = save(root, &state);
                return Err(Fail::new(500, proto::error_code::INTERNAL, format!("账号已删除，但 broker 重启失败：{e}")));
            }
        }
    };
    save(root, &state).map_err(|e| Fail::new(500, proto::error_code::INTERNAL, e))?;
    Ok(DelOut { removed: true, reloaded })
}

fn err(status: u16, code: &str, message: impl Into<String>) -> Response {
    json_ok_status(status, &proto::ErrorBody { schema: SCHEMA, agent_version: AGENT_VERSION.into(), error: code.into(), message: message.into(), busy_job_id: None })
}

fn err_busy(message: impl Into<String>, busy_job_id: Option<u64>) -> Response {
    json_ok_status(409, &proto::ErrorBody { schema: SCHEMA, agent_version: AGENT_VERSION.into(), error: proto::error_code::BUSY.into(), message: message.into(), busy_job_id })
}

fn json_ok<T: Serialize>(v: &T) -> Response {
    json_ok_status(200, v)
}

fn json_ok_status<T: Serialize>(status: u16, v: &T) -> Response {
    Response::json(status, proto::encode(v))
}

// ───────────────────────── 进程与端口（Windows） ─────────────────────────

#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    use super::proto;

    #[repr(C)]
    struct FileTime {
        lo: u32,
        hi: u32,
    }

    #[repr(C)]
    struct Row {
        _state: u32,
        _addr: u32,
        local_port: u32,
        _remote_addr: u32,
        _remote_port: u32,
        pid: u32,
    }

    pub struct ProcInfo {
        pub ticks: u64,
        pub name: String,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn QueryFullProcessImageNameW(handle: *mut c_void, flags: u32, buf: *mut u16, size: *mut u32) -> i32;
        fn GetProcessTimes(handle: *mut c_void, create: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
        fn TerminateProcess(handle: *mut c_void, code: u32) -> i32;
        fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
    }

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(table: *mut u8, size: *mut u32, order: i32, af: u32, class: i32, reserved: u32) -> u32;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const SYNCHRONIZE: u32 = 0x0010_0000;

    pub fn query(pid: u32) -> Option<ProcInfo> {
        if pid == 0 {
            return None;
        }
        // SAFETY：句柄在这个函数里关掉；缓冲区长度和传进去的字数一致。
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut create = FileTime { lo: 0, hi: 0 };
            let mut exit_t = FileTime { lo: 0, hi: 0 };
            let mut kernel_t = FileTime { lo: 0, hi: 0 };
            let mut user_t = FileTime { lo: 0, hi: 0 };
            let times_ok = GetProcessTimes(handle, &mut create, &mut exit_t, &mut kernel_t, &mut user_t) != 0;
            let mut buf = [0u16; 1024];
            let mut n = buf.len() as u32;
            let name_ok = QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut n) != 0;
            CloseHandle(handle);
            if !times_ok {
                return None;
            }
            let ticks = ((create.hi as u64) << 32) | create.lo as u64;
            let name = if name_ok { String::from_utf16_lossy(&buf[..n as usize]) } else { String::new() };
            Some(ProcInfo { ticks, name })
        }
    }

    pub fn alive(pid: u32) -> bool {
        query(pid).is_some()
    }

    pub fn kill(pid: u32) -> bool {
        let Some(info) = query(pid) else { return false };
        let name = info.name.rsplit(['\\', '/']).next().unwrap_or(info.name.as_str());
        if !name.eq_ignore_ascii_case("mosquitto.exe") {
            return false;
        }
        // SAFETY：只结束名字是 mosquitto.exe 的那个 pid；句柄在这里关掉。
        unsafe {
            let handle = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid);
            if handle.is_null() {
                return false;
            }
            let ok = TerminateProcess(handle, 1) != 0;
            if ok {
                WaitForSingleObject(handle, 3000);
            }
            CloseHandle(handle);
            ok
        }
    }

    pub fn listener_on(port: u16) -> Option<proto::PortOwner> {
        if port == 0 {
            return None;
        }
        // SAFETY：先问需要多大，再按返回的字节数分配；只读我们分配的那一段。
        unsafe {
            let mut size = 0u32;
            let _ = GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, 2, 3, 0);
            if size < 4 {
                return None;
            }
            let mut buf = vec![0u8; size as usize + 64];
            let mut got = buf.len() as u32;
            if GetExtendedTcpTable(buf.as_mut_ptr(), &mut got, 0, 2, 3, 0) != 0 {
                return None;
            }
            let n = *(buf.as_ptr() as *const u32) as usize;
            let row_size = std::mem::size_of::<Row>();
            if buf.len() < 4 + n.saturating_mul(row_size) {
                return None;
            }
            let base = buf.as_ptr().add(4) as *const Row;
            for i in 0..n {
                let row = &*base.add(i);
                let row_port = u16::from_be(row.local_port as u16);
                if row_port == port && row.pid != 0 {
                    let name = query(row.pid).map(|p| file_name(&p.name)).unwrap_or_default();
                    return Some(proto::PortOwner { pid: row.pid, name });
                }
            }
            None
        }
    }

    fn file_name(path: &str) -> String {
        path.rsplit(['\\', '/']).next().unwrap_or(path).to_string()
    }
}

#[cfg(not(windows))]
mod win {
    #[cfg(not(target_os = "macos"))]
    use std::collections::HashSet;

    pub struct ProcInfo {
        pub ticks: u64,
        pub name: String,
    }

    pub fn query(pid: u32) -> Option<ProcInfo> {
        if pid == 0 {
            return None;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let rest = &stat[stat.rfind(')')? + 1..];
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let state = *fields.first()?;
        if state == "Z" || state == "X" {
            return None;
        }
        let ticks = fields.get(19).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let name = std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .or_else(|| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok().map(|s| s.trim().to_string()))
            .unwrap_or_default();
        Some(ProcInfo { ticks, name })
    }

    pub fn alive(pid: u32) -> bool {
        query(pid).is_some()
    }

    pub fn kill(pid: u32) -> bool {
        let Some(info) = query(pid) else { return false };
        let base = info.name.strip_suffix(" (deleted)").unwrap_or(info.name.as_str());
        if !base.eq_ignore_ascii_case("mosquitto") {
            return false;
        }
        let ok = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline && alive(pid) {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        ok
    }

    #[cfg(target_os = "macos")]
    pub fn listener_on(port: u16) -> Option<crate::proto::PortOwner> {
        if port == 0 {
            return None;
        }
        crate::sys::macos::tcp_listeners(Some(port)).remove(&port)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn listener_on(port: u16) -> Option<crate::proto::PortOwner> {
        if port == 0 {
            return None;
        }
        let mut inodes = HashSet::new();
        for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
            let Ok(text) = std::fs::read_to_string(table) else { continue };
            for line in text.lines().skip(1) {
                let fields: Vec<&str> = line.split_whitespace().collect();
                if fields.len() > 9 && fields[3] == "0A" {
                    let row_port = fields[1]
                        .rsplit(':')
                        .next()
                        .and_then(|hex| u16::from_str_radix(hex, 16).ok());
                    if row_port == Some(port) && fields[9] != "0" {
                        inodes.insert(format!("socket:[{}]", fields[9]));
                    }
                }
            }
        }
        if inodes.is_empty() {
            return None;
        }
        let Ok(procs) = std::fs::read_dir("/proc") else { return None };
        for entry in procs.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else { continue };
            for fd in fds.flatten() {
                if let Ok(link) = std::fs::read_link(fd.path()) {
                    if inodes.contains(link.to_string_lossy().as_ref()) {
                        let name = query(pid).map(|p| p.name).unwrap_or_default();
                        return Some(crate::proto::PortOwner { pid, name });
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acl_is_two_topic_lines_per_account_and_nothing_else() {
        let accounts = [
            proto::BrokerAccount { username: "collab-scb-main".into(), group_id: "scb-main".into(), created_at: String::new() },
            proto::BrokerAccount { username: "collab-other".into(), group_id: "other".into(), created_at: String::new() },
        ];
        assert_eq!(
            render_acl(&accounts),
            "user collab-scb-main\ntopic readwrite Sync/E3d/scb-main\ntopic readwrite Sync/E3d/scb-main/#\nuser collab-other\ntopic readwrite Sync/E3d/other\ntopic readwrite Sync/E3d/other/#\n"
        );
        assert_eq!(render_acl(&[]), "");
    }

    #[test]
    fn conf_turns_anonymous_off_and_points_at_the_runtime_files() {
        let text = render_conf(
            "0.0.0.0",
            1883,
            Path::new("C:/pack/run/broker/passwd"),
            Path::new("C:/pack/run/broker/acl"),
            Path::new("C:/pack/run/broker/data"),
            Path::new("C:/pack/logs/broker.log"),
        );
        assert!(text.starts_with("listener 1883 0.0.0.0\nallow_anonymous false\n"), "{text}");
        assert!(text.contains("password_file C:/pack/run/broker/passwd\n"), "{text}");
        assert!(text.contains("acl_file C:/pack/run/broker/acl\n"), "{text}");
        assert!(text.contains("persistence true\n"), "{text}");
        assert!(text.contains("persistence_location C:/pack/run/broker/data/\n"), "{text}");
        assert!(text.contains("log_dest file C:/pack/logs/broker.log\n"), "{text}");
        assert!(!text.contains("allow_anonymous true"), "{text}");
    }

    #[test]
    fn firewall_command_names_the_port_and_is_not_run_here() {
        let fw = firewall_for(1883);
        assert_eq!(fw.rule_name, "AiosCollabBroker-1883");
        assert_eq!(fw.command, "netsh advfirewall firewall add rule name=\"AiosCollabBroker-1883\" dir=in action=allow protocol=TCP localport=1883");
    }

    #[test]
    fn version_line_parses_the_token_after_version() {
        assert_eq!(parse_version("mosquitto version 2.1.2\n").as_deref(), Some("2.1.2"));
        assert_eq!(parse_version("nope").as_deref(), None);
    }

    #[test]
    fn saving_an_account_without_mosquitto_does_not_write_the_password() {
        let root = std::env::temp_dir().join(format!("broker-no-mosq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let secret = "SENTINEL-broker-password";
        let err = do_put(&root, "scb-main", secret).unwrap_err();
        assert_eq!(err.code, proto::error_code::BROKER_NOT_INSTALLED);
        assert!(!err.message.contains(secret), "{}", err.message);
        for entry in walk(&root) {
            let text = std::fs::read_to_string(&entry).unwrap_or_default();
            assert!(!text.contains(secret), "{} 里出现了口令", entry.display());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else { return out };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    #[cfg(windows)]
    #[test]
    fn listener_table_sees_a_socket_this_process_holds() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let owner = win::listener_on(port).unwrap_or_else(|| panic!("端口 {port} 上找不到监听者"));
        assert_eq!(owner.pid, std::process::id(), "{owner:?}");
        assert!(!owner.name.is_empty(), "{owner:?}");
        drop(listener);
    }

    fn seed_dummy_mosquitto(root: &Path) {
        let dir = mosquitto_dir(root);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(mosquitto_exe(root), b"dummy-mosq").unwrap();
        std::fs::write(passwd_exe(root), b"dummy-passwd").unwrap();
    }

    #[test]
    fn quiesce_blocks_ensure_desired_and_mutators_until_resume() {
        let root = std::env::temp_dir().join(format!("broker-quiesce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        seed_dummy_mosquitto(&root);
        let state = FileState {
            schema: SCHEMA,
            port: 1883,
            bind: DEFAULT_BIND.into(),
            desired: "running".into(),
            pid: None,
            started_at: None,
            started_ticks: 0,
            last_error: None,
            accounts: vec![proto::BrokerAccount {
                username: "collab-scb-main".into(),
                group_id: "scb-main".into(),
                created_at: "2026-11-30T00:00:00Z".into(),
            }],
        };
        save(&root, &state).unwrap();
        let before = std::fs::read(state_path(&root)).unwrap();

        assert!(!quiesce(&root));
        assert_eq!(std::fs::read(state_path(&root)).unwrap(), before, "quiesce 不得改写静态配置");
        assert!(ensure_desired(&root).is_none(), "quiesce 期间 ensure_desired 必须跳过拉起");
        assert_eq!(std::fs::read(state_path(&root)).unwrap(), before, "ensure_desired 不得改写 broker.json");

        assert_eq!(do_stop(&root).err().map(|e| (e.status, e.code)), Some((409, proto::error_code::BUSY)));
        assert_eq!(do_start(&root, None, None).err().map(|e| (e.status, e.code)), Some((409, proto::error_code::BUSY)));
        assert_eq!(do_put(&root, "scb-main", "0123456789abcdef").err().map(|e| (e.status, e.code)), Some((409, proto::error_code::BUSY)));
        assert_eq!(do_delete(&root, "scb-main").err().map(|e| (e.status, e.code)), Some((409, proto::error_code::BUSY)));

        let _ = resume(&root);
        let after = do_stop(&root).expect("resume 后即便拉起失败也必须解除静默");
        assert_eq!(after.desired, "stopped");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_broker_json_is_never_overwritten_and_surfaces_in_status() {
        let root = std::env::temp_dir().join(format!("broker-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        seed_dummy_mosquitto(&root);
        std::fs::create_dir_all(broker_dir(&root)).unwrap();
        let raw = b"{corrupt json";
        std::fs::write(state_path(&root), raw).unwrap();
        std::fs::write(acl_path(&root), b"keep-acl").unwrap();

        let status = status_of(&root, &load_for_status(&root), None);
        assert!(status.last_error.is_some(), "status 应暴露 broker.json 损坏错误: {status:?}");

        assert!(!quiesce(&root));
        assert_eq!(std::fs::read(state_path(&root)).unwrap(), raw, "quiesce 不得覆盖损坏的 broker.json");
        assert!(resume(&root).is_err(), "损坏时 resume 应显式失败");
        assert_eq!(std::fs::read(state_path(&root)).unwrap(), raw, "resume 不得覆盖损坏的 broker.json");
        assert!(ensure_desired(&root).is_some(), "损坏时 ensure_desired 应返回错误而不是静默忽略");
        assert_eq!(std::fs::read(state_path(&root)).unwrap(), raw);

        assert_eq!(do_stop(&root).err().map(|e| e.status), Some(500));
        assert_eq!(do_start(&root, None, None).err().map(|e| e.status), Some(500));
        assert_eq!(do_put(&root, "scb-main", "0123456789abcdef").err().map(|e| e.status), Some(500));
        assert_eq!(do_delete(&root, "scb-main").err().map(|e| e.status), Some(500));
        assert_eq!(std::fs::read(state_path(&root)).unwrap(), raw, "任何操作都不得覆盖损坏的 broker.json");
        assert_eq!(std::fs::read(acl_path(&root)).unwrap(), b"keep-acl", "失败闭合后不得改写 acl");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quiesce_on_missing_broker_json_does_not_create_file() {
        let root = std::env::temp_dir().join(format!("broker-missing-quiesce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(!state_path(&root).exists());

        assert!(!quiesce(&root));
        assert!(!state_path(&root).exists(), "缺失 broker.json 时 quiesce 不得新建文件");
        assert_eq!(resume(&root), Ok(false));
        assert!(!state_path(&root).exists(), "缺失 broker.json 时 resume 不得新建文件");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn version_cache_invalidates_when_binary_changes_or_on_resume() {
        let root = std::env::temp_dir().join(format!("broker-vcache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(mosquitto_dir(&root)).unwrap();
        let exe = mosquitto_exe(&root);
        std::fs::write(&exe, b"v1").unwrap();

        remember_version(&exe, "2.1.2");
        assert_eq!(version_cache(&exe).as_deref(), Some("2.1.2"));

        std::fs::write(&exe, b"version-2-longer-payload").unwrap();
        assert_eq!(version_cache(&exe), None, "二进制变更后缓存应失效");

        remember_version(&exe, "2.1.3");
        assert_eq!(version_cache(&exe).as_deref(), Some("2.1.3"));
        assert!(!quiesce(&root));
        assert_eq!(resume(&root), Ok(false));
        assert_eq!(version_cache(&exe), None, "resume 后该根目录版本缓存应清空");

        let _ = std::fs::remove_dir_all(&root);
    }
}
