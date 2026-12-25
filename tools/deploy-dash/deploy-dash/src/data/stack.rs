//! 真实数据层：界面下命令，stack 管服务（DESIGN-REVIEW 4.2 乙路的第一版）。
//!
//! - 起停、生成模型、自检都跑离线包里自己的 `stack.ps1`（`up -NoInit` / `down` / `init <库号…>` / `doctor`），
//!   Windows PowerShell 5.1、隐藏窗口，输出逐行进「任务」日志，同时落到面板工作目录的 `jobs\`。
//! - 状态由面板自己看：stack 的 `run\state.json`（它起的进程号）、监听表（端口）、各服务的健康接口、进程采样；
//!   日志读 `root\logs\<服务>\` 下最新的文件尾。`stack status` 一次要 6 秒还写日志，不拿它轮询。
//! - 增量同步开关 = 后端批次队列的暂停 / 恢复（`POST /api/v1/queue/pause|resume`，写进库里的
//!   `queue_control:main`，后端重启时在起 worker 之前读回），状态以 `/api/v1/health` 的 `queue_paused` 为准。
//!   全新部署（运行目录里还没有数据库数据）第一次起好、库版本记录写上之后，面板把队列暂停：增量同步缺省是关的。
//! - 生成模型 = `stack init`：初始化一个库就是解析进数据库并生成它的模型（后端里分不开），走同一条批次队列；
//!   队列暂停着时先临时恢复，`init` 结束再暂停回去。
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write as _};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Proc, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[cfg(windows)]
use windows_sys::Win32::System::Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW};

#[cfg(not(windows))]
use crate::winsys::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CommandExt};

use crate::data::{Command, StackDriver};
use crate::events::{LogLine, LogSource, NoticeKind, SharedString, UiEvent, guess_level};
use crate::http;
use crate::json::Json;
use crate::model::*;
use crate::data::parse_iso;
use crate::room_list::{self, RoomsRead};
use crate::winsys;

/// 入口脚本怎么跑，按系统分：Windows 上是 Windows PowerShell 5.1 跑 `stack.ps1`，别的系统上是 bash 跑 `stack.sh`。
/// 两个入口的子命令、参数、退出码和输出里的记号是一样的，所以起任务、看结果的代码不分系统。
#[cfg(windows)]
mod entry {
    use std::path::PathBuf;

    pub const SCRIPT: &str = "stack.ps1";
    pub const RUNNER: &str = "PowerShell";
    pub const RUNNER_FULL: &str = "PowerShell 5.1";
    /// 程序后面、脚本路径前面的固定参数。
    pub const BEFORE_SCRIPT: [&str; 5] = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"];
    /// 脚本里记版本号的那一行的开头。
    pub const VERSION_PREFIX: &str = "$script:StackVersion = ";

    pub fn program() -> PathBuf {
        std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows")).join("System32\\WindowsPowerShell\\v1.0\\powershell.exe")
    }
}

#[cfg(not(windows))]
mod entry {
    use std::path::PathBuf;

    pub const SCRIPT: &str = "stack.sh";
    pub const RUNNER: &str = "bash";
    pub const RUNNER_FULL: &str = "bash";
    pub const BEFORE_SCRIPT: [&str; 0] = [];
    pub const VERSION_PREFIX: &str = "STACK_VERSION=";

    pub fn program() -> PathBuf {
        PathBuf::from("bash")
    }
}

pub struct StackOptions {
    /// 离线包解开的目录：`stack.ps1`、`stack.toml` 都在这里。
    pub root: PathBuf,
    /// 面板接 stack 命令输出的目录。
    pub jobs_dir: PathBuf,
}

pub struct StackCliDriver {
    opts: Option<StackOptions>,
    tx: Option<Sender<Msg>>,
    stop: Arc<AtomicBool>,
    poll_wake: Arc<Mutex<Option<Sender<()>>>>,
    db_wake: Arc<Mutex<Option<Sender<DbnumsReq>>>>,
    rooms_wake: Arc<Mutex<Option<Sender<room_list::FetchReq>>>>,
    jobs_wake: Arc<Mutex<Option<Sender<JobsReq>>>>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl StackCliDriver {
    pub fn new(opts: StackOptions) -> Self {
        Self {
            opts: Some(opts),
            tx: None,
            stop: Arc::new(AtomicBool::new(false)),
            poll_wake: Arc::new(Mutex::new(None)),
            db_wake: Arc::new(Mutex::new(None)),
            rooms_wake: Arc::new(Mutex::new(None)),
            jobs_wake: Arc::new(Mutex::new(None)),
            threads: Vec::new(),
        }
    }
}

impl StackDriver for StackCliDriver {
    fn start(&mut self, events: async_channel::Sender<UiEvent>) {
        let Some(opts) = self.opts.take() else { return };
        let (tx, rx) = mpsc::channel();
        let (poll_wake_tx, poll_wake_rx) = mpsc::channel();
        let (db_tx, db_rx) = mpsc::channel();
        let (rooms_tx, rooms_rx) = mpsc::channel();
        let (jobs_tx, jobs_rx) = mpsc::channel();
        self.tx = Some(tx.clone());
        *self.poll_wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(poll_wake_tx.clone());
        *self.db_wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(db_tx.clone());
        *self.rooms_wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(rooms_tx.clone());
        *self.jobs_wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(jobs_tx.clone());

        let shared = Arc::new(SharedPollState::new(opts.root.clone(), self.stop.clone(), poll_wake_tx, db_tx, rooms_tx, jobs_tx));
        let stop_db = self.stop.clone();
        let ui_db = events.clone();
        let shared_db = shared.clone();
        if let Ok(t) = std::thread::Builder::new()
            .name("stack-dbnums".into())
            .spawn(move || dbnums_loop(shared_db, ui_db, db_rx, stop_db))
        {
            self.threads.push(t);
        }

        let stop_rooms = self.stop.clone();
        let ui_rooms = events.clone();
        let shared_rooms = shared.clone();
        if let Ok(t) = std::thread::Builder::new()
            .name("stack-rooms".into())
            .spawn(move || rooms_loop(shared_rooms, ui_rooms, rooms_rx, stop_rooms))
        {
            self.threads.push(t);
        }

        let stop_jobs = self.stop.clone();
        let ui_jobs = events.clone();
        let shared_jobs = shared.clone();
        if let Ok(t) = std::thread::Builder::new()
            .name("stack-backend-jobs".into())
            .spawn(move || backend_jobs_loop(shared_jobs, ui_jobs, jobs_rx, stop_jobs))
        {
            self.threads.push(t);
        }

        let stop_poll = self.stop.clone();
        let ui_poll = events.clone();
        let tx_poll = tx.clone();
        let shared_poll = shared.clone();
        if let Ok(t) = std::thread::Builder::new()
            .name("stack-poll".into())
            .spawn(move || poll_loop(shared_poll, ui_poll, tx_poll, poll_wake_rx, stop_poll))
        {
            self.threads.push(t);
        }

        let stop_logs = self.stop.clone();
        let ui_logs = events.clone();
        let root_logs = opts.root.clone();
        if let Ok(t) = std::thread::Builder::new()
            .name("stack-logs".into())
            .spawn(move || logs_loop(root_logs, ui_logs, stop_logs))
        {
            self.threads.push(t);
        }

        let stop_cmd = self.stop.clone();
        if let Ok(t) = std::thread::Builder::new()
            .name("stack-driver".into())
            .spawn(move || {
                let mut w = Worker::new(opts, events, tx, shared);
                w.resume_pause_mark();
                w.sync_pause_mark();
                w.wake_poll();
                loop {
                    if stop_cmd.load(Ordering::Relaxed) || w.ui.is_closed() {
                        return;
                    }
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                        Ok(msg) => w.handle(msg),
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    w.sync_pause_mark();
                }
            })
        {
            self.threads.push(t);
        }
    }

    fn send(&self, cmd: Command) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Cmd(cmd));
        }
    }

    /// 服务归 stack 管，面板关了它们照常跑；停止标志设上后快速收尾，绝不卡死 UI 主线程。
    fn shutdown(&mut self, _keep_services: bool) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Msg::Quit);
        }
        if let Some(w) = self.poll_wake.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = w.send(());
        }
        if let Some(d) = self.db_wake.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = d.send(DbnumsReq { force_names: false, cfg: StackToml::default() });
        }
        if let Some(r) = self.rooms_wake.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = r.send(room_list::FetchReq { port: 0 });
        }
        if let Some(j) = self.jobs_wake.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = j.send(JobsReq { port: 0 });
        }
        let until = Instant::now() + Duration::from_millis(400);
        for t in self.threads.drain(..) {
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }

    fn source_label(&self) -> Cow<'static, str> {
        Cow::Borrowed("真实服务（stack）")
    }

    fn is_real(&self) -> bool {
        true
    }

    fn take_pending_initial_pause(&self) -> bool {
        let Some(tx) = &self.tx else {
            return false;
        };
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if tx.send(Msg::TakePendingInitialPause(reply_tx)).is_err() {
            return false;
        }
        reply_rx.recv_timeout(Duration::from_secs(2)).unwrap_or(false)
    }
}

enum Msg {
    Cmd(Command),
    JobLine(u64, String),
    JobDone(u64, i32),
    PollStatus { backend_ok: bool, paused: Option<bool>, caught_up: bool },
    TakePendingInitialPause(mpsc::SyncSender<bool>),
    Quit,
}

const NAMES: [&str; 4] = ["database", "backend", "rs_server", "frontend"];

// ───────────────────────── stack.toml（只读需要的几项） ─────────────────────────

#[derive(Clone, Debug, Default)]
struct StackToml {
    present: bool,
    name: String,
    root: PathBuf,
    project: ProjectInfo,
    db_host: String,
    ports: [u16; 4],
    enabled: [bool; 4],
    loopback_only: bool,
    guard: Guard,
    /// [frontend] kind 是 vite-dev（没写时 stack.ps1 也按 vite-dev）；否则是 nginx。
    frontend_dev: bool,
    frontend_root: PathBuf,
}

impl StackToml {
    fn database_probe_host(&self) -> &str {
        let h = self.db_host.trim();
        if h.is_empty() || h == "0.0.0.0" || h == "::" || h.eq_ignore_ascii_case("localhost") {
            "127.0.0.1"
        } else {
            h
        }
    }

    fn is_external_db(&self) -> bool {
        !self.enabled[0] || !is_local_db_host(&self.db_host)
    }
}

fn is_local_db_host(raw: &str) -> bool {
    let h = raw.trim();
    if h.is_empty()
        || h.eq_ignore_ascii_case("localhost")
        || h == "127.0.0.1"
        || h == "0.0.0.0"
        || h == "::"
        || h == "::1"
        || h == "[::1]"
    {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        if ip.is_loopback() || ip.is_unspecified() {
            return true;
        }
        return std::net::TcpListener::bind((ip, 0)).is_ok();
    }
    false
}

fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match (quote, ch) {
            (Some('"'), '\\') => escaped = true,
            (None, '"') | (None, '\'') => quote = Some(ch),
            (Some(q), c) if c == q => quote = None,
            (None, '#') => return &line[..i],
            _ => {}
        }
    }
    line
}

fn toml_value(raw: &str) -> String {
    let v = raw.trim();
    if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
        let inner = &v[1..v.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2 {
        v[1..v.len() - 1].to_string()
    } else {
        v.to_string()
    }
}

fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn parse_stack_toml(path: &Path) -> StackToml {
    let mut t = StackToml { enabled: [true, true, false, false], ports: [8009, 8022, 9098, 3100], ..Default::default() };
    let Ok(text) = std::fs::read_to_string(path) else { return t };
    t.present = true;
    let mut section = String::new();
    let mut seen = [false; 4];
    let mut explicit_off = [false; 4];
    let mut root = ".".to_string();
    let mut frontend_kind = String::new();
    let mut frontend_root = String::new();
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            section = line.trim_matches(|c: char| c == '[' || c == ']').trim().to_string();
            if let Some(i) = NAMES.iter().position(|n| *n == section) {
                seen[i] = true;
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let (k, v) = (k.trim(), toml_value(v));
        match (section.as_str(), k) {
            ("stack", "name") => t.name = v,
            ("stack", "root") => root = v,
            ("project", "e3d_root") => t.project.e3d_root = v,
            ("project", "name") => t.project.name = v,
            ("project", "dir") => t.project.dir = v,
            ("project", "code") => t.project.code = v,
            ("project", "mdb") => t.project.mdb = v,
            ("project", "e3d_version") => t.project.e3d_version = v,
            ("database", "host") => t.db_host = v,
            ("listen", "loopback_only") => t.loopback_only = v == "true",
            ("frontend", "kind") => frontend_kind = v,
            ("frontend", "root") => frontend_root = v,
            ("guard", "min_commit_free_gb") => t.guard.min_commit_free_gb = v.parse().unwrap_or(0.0),
            ("guard", "abort_commit_free_gb") => t.guard.abort_commit_free_gb = v.parse().unwrap_or(0.0),
            ("guard", "max_backend_gb") => t.guard.max_backend_gb = v.parse().unwrap_or(0.0),
            ("guard", "min_disk_free_gb") => t.guard.min_disk_free_gb = v.parse().unwrap_or(0.0),
            (s, "port") => {
                if let Some(i) = NAMES.iter().position(|n| *n == s) {
                    t.ports[i] = v.parse().unwrap_or(t.ports[i]);
                }
            }
            (s, "enabled") => {
                if let Some(i) = NAMES.iter().position(|n| *n == s) {
                    explicit_off[i] = v == "false";
                }
            }
            _ => {}
        }
    }
    for i in 0..2 {
        t.enabled[i] = !explicit_off[i];
    }
    for i in 2..4 {
        t.enabled[i] = seen[i] && !explicit_off[i];
    }
    if t.project.mdb.is_empty() {
        t.project.mdb = "ALL".into();
    }
    if t.guard.min_disk_free_gb <= 0.0 {
        t.guard.min_disk_free_gb = 2.0;
    }
    if t.db_host.trim().is_empty() {
        t.db_host = "127.0.0.1".into();
    }
    let base = path.parent().unwrap_or(Path::new("."));
    t.root = if Path::new(&root).is_absolute() {
        PathBuf::from(&root)
    } else if matches!(root.trim(), "" | "." | "./" | ".\\") {
        base.to_path_buf()
    } else {
        base.join(&root)
    };
    t.frontend_dev = matches!(frontend_kind.as_str(), "" | "vite-dev");
    t.frontend_root = if frontend_root.is_empty() || Path::new(&frontend_root).is_absolute() { PathBuf::from(&frontend_root) } else { t.root.join(&frontend_root) };
    t
}

/// 只改 [project] 一节里的几个键（保留注释和别的行；支持 dir、转义、含 # 的值和原子替换）。
fn write_project(path: &Path, form: &ProjectForm) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(path)?;
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let norm_e3d_root = {
        let s = form.e3d_root.trim();
        let is_sep = |c: char| c == '\\' || c == '/';
        let mut chars = s.chars();
        if matches!((chars.next(), chars.next()), (Some(a), Some(b)) if is_sep(a) && is_sep(b)) {
            let parts: Vec<&str> = s.trim_start_matches(is_sep).split(is_sep).filter(|seg| !seg.is_empty()).collect();
            if parts.len() >= 2 && !matches!(parts.first().copied(), Some("?" | ".")) {
                format!("//{}", parts.join("/"))
            } else {
                s.replace('\\', "/")
            }
        } else {
            s.replace('\\', "/")
        }
    };
    let mut wanted: Vec<(&str, String)> = vec![
        ("e3d_root", toml_quote(&norm_e3d_root)),
        ("name", toml_quote(&form.name)),
        ("code", form.code.trim().to_string()),
        ("e3d_version", toml_quote(&form.e3d_version)),
        ("mdb", toml_quote(if form.mdb.trim().is_empty() { "ALL" } else { form.mdb.trim() })),
    ];
    let dir_trimmed = form.dir.trim();
    if !dir_trimmed.is_empty() {
        wanted.insert(2, ("dir", toml_quote(dir_trimmed)));
    }
    let start = match lines.iter().position(|l| strip_comment(l).trim() == "[project]") {
        Some(pos) => pos,
        None => {
            if !lines.is_empty() && !lines.last().unwrap().trim().is_empty() {
                lines.push(String::new());
            }
            lines.push("[project]".to_string());
            lines.len() - 1
        }
    };
    let mut end = lines.iter().skip(start + 1).position(|l| strip_comment(l).trim().starts_with('[')).map(|p| p + start + 1).unwrap_or(lines.len());
    if dir_trimmed.is_empty() {
        if let Some(dir_idx) = (start + 1..end).find(|&i| strip_comment(&lines[i]).split_once('=').is_some_and(|(k, _)| k.trim() == "dir")) {
            lines.remove(dir_idx);
            end -= 1;
        }
    }
    for (key, value) in wanted {
        let found = (start + 1..end).find(|&i| strip_comment(&lines[i]).split_once('=').is_some_and(|(k, _)| k.trim() == key));
        match found {
            Some(i) => {
                // 使用 strip_comment 的长度定位真正的行尾注释，不误截断引号内部的 `#`
                let code_len = strip_comment(&lines[i]).len();
                let comment = (code_len < lines[i].len()).then(|| lines[i][code_len..].trim_start().to_string());
                lines[i] = match comment {
                    Some(c) if !c.is_empty() => format!("{key} = {value}   {c}"),
                    _ => format!("{key} = {value}"),
                };
            }
            None => {
                lines.insert(end, format!("{key} = {value}"));
                end += 1;
            }
        }
    }
    let mut out = lines.join("\r\n");
    out.push_str("\r\n");
    let bak = path.with_file_name("stack.toml.bak");
    let _ = std::fs::copy(path, &bak);
    let tmp = path.with_file_name(format!("stack.toml.{}.tmp", std::process::id()));
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(out.as_bytes())?;
        f.sync_all()
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    let mut last_err = None;
    for attempt in 0..6u64 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(30 * (attempt + 1)));
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("rename failed")).into())
}

// ───────────────────────── 运行目录里的东西 ─────────────────────────

#[derive(Clone, Debug, Default)]
struct Rec {
    pid: u32,
    start_ticks: Option<u64>,
    log: String,
}

fn sample_matches_ticks(s: &winsys::ProcSample, recorded_ticks: Option<u64>) -> bool {
    let (Some(want), Some(created)) = (recorded_ticks, s.created) else {
        return true;
    };
    let Ok(dur) = created.duration_since(SystemTime::UNIX_EPOCH) else {
        return true;
    };
    let unix_100ns = dur.as_secs().saturating_mul(10_000_000).saturating_add((dur.subsec_nanos() / 100) as u64);
    let actual_utc_ticks = unix_100ns.saturating_add(621_355_968_000_000_000);
    actual_utc_ticks.abs_diff(want) < 20_000_000
}

fn sample_for_rec(r: &Rec) -> Option<winsys::ProcSample> {
    winsys::proc_sample(r.pid)
        .filter(|s| s.alive && sample_matches_ticks(s, r.start_ticks))
}

fn read_state(root: &Path) -> HashMap<String, Rec> {
    let mut out = HashMap::new();
    let Ok(bytes) = std::fs::read(root.join("run").join("state.json")) else { return out };
    let Ok(j) = Json::parse(&String::from_utf8_lossy(&bytes)) else { return out };
    for (name, v) in j.get("services").entries() {
        let start_ticks = v.get("startTicks").text().trim().parse::<u64>().ok().filter(|&t| t > 0);
        out.insert(
            name.clone(),
            Rec {
                pid: v.get("pid").u64().unwrap_or(0) as u32,
                start_ticks,
                log: v.get("log").text(),
            },
        );
    }
    out
}

/// 数据库账号口令：只从后端配置里取这两个键，只在面板进程里用来数模型行，不显示、不写日志。
fn db_credentials(root: &Path) -> Option<(String, String)> {
    let text = std::fs::read_to_string(root.join("work").join("backend").join("DbOption.toml")).ok()?;
    let pick = |key: &str| {
        text.lines().find_map(|l| {
            let (k, v) = strip_comment(l).split_once('=')?;
            (k.trim() == key).then(|| toml_value(v))
        })
    };
    Some((pick("v_user")?, pick("v_password")?))
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// 去掉颜色控制符和回车。
fn clean_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn decode(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.contains('\u{FFFD}') { winsys::decode_oem(bytes) } else { text.into_owned() }
}

struct Tail {
    path: PathBuf,
    offset: u64,
    partial: Vec<u8>,
}

fn newest_log(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("log")))
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH))
        .map(|e| e.path())
}

/// 服务的输出行自己不带时间，面板给每行盖的是读到它的时刻，所以要读得勤，而且不能跟状态轮询挤在一起：
/// 后端起来的那十几秒里，健康检查和任务队列都要等超时，一轮轮询拖到 5～10 秒，这期间写下的几百行会盖成同一个时刻。
const LOG_TAIL_EVERY: Duration = Duration::from_millis(500);

/// 跟着四个服务的日志文件读新行：用 stack 记下的那个文件，没记就用目录里最新的。
struct LogTailer {
    root: PathBuf,
    tails: [Option<Tail>; 4],
    /// 首次读取时旧日志不盖时间。后端启动时会集中打印房间面板警告，代理重启补读一轮缓冲区。
    /// 其他服务仍从文件末尾 64 KiB 补读。
    /// 之后才出现的文件（服务起了、重起了）从头读，都是刚写的。
    primed: bool,
}

impl LogTailer {
    fn new(root: PathBuf) -> Self {
        Self { root, tails: [None, None, None, None], primed: false }
    }

    fn read_new(&mut self, state: &HashMap<String, Rec>, now: &SharedString) -> Vec<LogLine> {
        let backlog = !self.primed;
        self.primed = true;
        let mut out = Vec::new();
        for svc in Svc::ALL {
            let i = svc.index();
            let dir = self.root.join("logs").join(NAMES[i]);
            let recorded = state.get(NAMES[i]).map(|r| PathBuf::from(&r.log)).filter(|p| p.is_file());
            let Some(path) = recorded.or_else(|| newest_log(&dir)) else { continue };
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            let len = meta.len();
            let (backlog_bytes, max_lines) = (64 * 1024, 800);
            #[cfg(feature = "remote")]
            let (backlog_bytes, max_lines) = if backlog && svc == Svc::Backend {
                (512 * 1024, deploy_dash_proto::LOG_RING_LINES)
            } else {
                (backlog_bytes, max_lines)
            };
            let keep = matches!(&self.tails[i], Some(t) if t.path == path && t.offset <= len);
            if !keep {
                self.tails[i] = Some(Tail { path: path.clone(), offset: if backlog { len.saturating_sub(backlog_bytes) } else { 0 }, partial: Vec::new() });
            }
            let Some(tail) = self.tails[i].as_mut() else { continue };
            if len <= tail.offset {
                continue;
            }
            let Ok(mut f) = std::fs::OpenOptions::new().read(true).open(&path) else { continue };
            if f.seek(SeekFrom::Start(tail.offset)).is_err() {
                continue;
            }
            let want = (len - tail.offset).min(512 * 1024) as usize;
            let mut buf = vec![0u8; want];
            let Ok(n) = f.read(&mut buf) else { continue };
            buf.truncate(n);
            tail.offset += n as u64;
            let mut data = std::mem::take(&mut tail.partial);
            data.extend_from_slice(&buf);
            let cut = data.iter().rposition(|b| *b == b'\n').map(|p| p + 1).unwrap_or(0);
            tail.partial = data.split_off(cut);
            let time = if backlog { SharedString::default() } else { now.clone() };
            let lines: Vec<LogLine> = data
                .split(|b| *b == b'\n')
                .map(|l| clean_line(&decode(l)))
                .filter(|l| !l.trim().is_empty())
                .map(|text| LogLine { time: time.clone(), source: LogSource::Svc(svc), level: guess_level(&text), text: text.into() })
                .collect();
            let skip = lines.len().saturating_sub(max_lines);
            out.extend(lines.into_iter().skip(skip));
        }
        out
    }
}

// ───────────────────────── 后台线程 ─────────────────────────

struct Job {
    id: u64,
    kind: JobKind,
    started: Instant,
    lines: Vec<String>,
    log: Option<std::fs::File>,
    /// 生成前临时恢复了队列：做完要暂停回去。
    repause_after: bool,
    /// 这次 up 是全新部署（运行目录里还没有数据库数据）。
    fresh: bool,
    dbs: Vec<u32>,
}

struct Health {
    ok: bool,
    version: String,
    reason: String,
    json: Option<Json>,
}

/// 「等着暂停」落盘的记号：设上时写、暂停做完或不再要时删。管 stack 的进程（代理，或 `--direct` 时的面板）
/// 在全新部署的 `up` 半路没了，下一个驱动起来见到它就接着等后端写上库版本记录、接着暂停。
fn pause_mark_path(root: &Path) -> PathBuf {
    root.join("run").join("gui").join("pause-pending")
}

struct DbnumsReq {
    force_names: bool,
    cfg: StackToml,
}

struct JobsReq {
    port: u16,
}

struct SharedPollState {
    root: PathBuf,
    cfg_path: PathBuf,
    stack_version: String,
    stop: Arc<AtomicBool>,
    poll_wake: Sender<()>,
    db_tx: Sender<DbnumsReq>,
    db_busy: AtomicBool,
    rooms_tx: Sender<room_list::FetchReq>,
    /// 读房间清单的线程正读着：再来的请求并到这一次，不另排。
    rooms_busy: AtomicBool,
    jobs_tx: Sender<JobsReq>,
    /// 后端任务线程正拉着队列和任务历史：上一次还在跑就不重复排队。
    jobs_busy: AtomicBool,
    /// 轮询探完过一轮。在这之前 `backend_ok` 只是初值，不能当「后端没在跑」用。
    polled: AtomicBool,
    inner: Mutex<PollSync>,
}

struct PollSync {
    cfg: StackToml,
    active_job: Option<JobKind>,
    census_noted: bool,
    jobs_stale: bool,
    dbnums_until: Instant,
    backend_ok: bool,
    paused: Option<bool>,
    caught_up: bool,
    /// 最近一次健康接口里的房间参照。后端不在时清空，门禁不拿过期的「未通过」挡人。
    room: crate::json::RoomSnap,
}

impl SharedPollState {
    fn new(root: PathBuf, stop: Arc<AtomicBool>, poll_wake: Sender<()>, db_tx: Sender<DbnumsReq>, rooms_tx: Sender<room_list::FetchReq>, jobs_tx: Sender<JobsReq>) -> Self {
        let cfg_path = root.join("stack.toml");
        let cfg = parse_stack_toml(&cfg_path);
        let stack_version = std::fs::read_to_string(root.join(entry::SCRIPT))
            .ok()
            .and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix(entry::VERSION_PREFIX).map(|v| v.trim_matches('\'').to_string())))
            .unwrap_or_default();
        let now = Instant::now();
        Self {
            root,
            cfg_path,
            stack_version,
            stop,
            poll_wake,
            db_tx,
            db_busy: AtomicBool::new(false),
            rooms_tx,
            rooms_busy: AtomicBool::new(false),
            jobs_tx,
            jobs_busy: AtomicBool::new(false),
            polled: AtomicBool::new(false),
            inner: Mutex::new(PollSync {
                cfg,
                active_job: None,
                census_noted: false,
                jobs_stale: false,
                dbnums_until: now,
                backend_ok: false,
                paused: None,
                caught_up: false,
                room: crate::json::RoomSnap::default(),
            }),
        }
    }

    fn trigger_dbnums(&self, force_names: bool) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        if !force_names && self.db_busy.load(Ordering::Relaxed) {
            return;
        }
        let cfg = self.inner.lock().unwrap_or_else(|e| e.into_inner()).cfg.clone();
        self.db_busy.store(true, Ordering::Relaxed);
        let _ = self.db_tx.send(DbnumsReq { force_names, cfg });
    }

    /// 让读房间清单的线程读一次；它正读着就并到那一次，不另排。
    ///
    /// 返回假 = 请求交不出去（那个线程不在了），调用方要自己答一个结果：每条 `ListRooms` 之后都得有一个 `UiEvent::Rooms`。
    fn trigger_rooms(&self) -> bool {
        if self.stop.load(Ordering::Relaxed) || self.rooms_busy.swap(true, Ordering::AcqRel) {
            return true;
        }
        let port = self.inner.lock().unwrap_or_else(|e| e.into_inner()).cfg.ports[Svc::Backend.index()];
        if self.rooms_tx.send(room_list::FetchReq { port }).is_ok() {
            return true;
        }
        self.rooms_busy.store(false, Ordering::Release);
        false
    }

    /// 让后端任务线程拉一次队列和任务历史。它正拉着就不再排，免得慢接口在通道里叠成一串。
    ///
    /// 返回假 = 没交出去（正忙，或那个线程不在了）。
    fn trigger_backend_jobs(&self, port: u16) -> bool {
        if self.stop.load(Ordering::Relaxed) || self.jobs_busy.swap(true, Ordering::AcqRel) {
            return false;
        }
        if self.jobs_tx.send(JobsReq { port }).is_ok() {
            return true;
        }
        self.jobs_busy.store(false, Ordering::Release);
        false
    }

    /// 后端在不在跑。`None` = 还不知道（第一轮状态没探完）。
    fn backend_running(&self) -> Option<bool> {
        if !self.polled.load(Ordering::Acquire) {
            return None;
        }
        Some(self.inner.lock().unwrap_or_else(|e| e.into_inner()).backend_ok)
    }
}

struct Worker {
    root: PathBuf,
    cfg_path: PathBuf,
    jobs_dir: PathBuf,
    ui: async_channel::Sender<UiEvent>,
    me: Sender<Msg>,
    shared: Arc<SharedPollState>,
    cfg: StackToml,
    job: Option<Job>,
    next_job: u64,
    pending_initial_pause: bool,
    initial_pause_tries: u32,
    backend_ok: bool,
    paused: Option<bool>,
    caught_up: bool,
    /// 盘上有没有 `pause_mark_path` 那个记号（本线程最后一次写 / 删的结果）。
    pause_mark: bool,
}

impl Worker {
    fn new(opts: StackOptions, ui: async_channel::Sender<UiEvent>, me: Sender<Msg>, shared: Arc<SharedPollState>) -> Self {
        let cfg_path = opts.root.join("stack.toml");
        let cfg = parse_stack_toml(&cfg_path);
        let _ = std::fs::create_dir_all(&opts.jobs_dir);
        tracing::info!(target: "app", "真实模式：运行目录 {}，配置 {}", opts.root.display(), cfg_path.display());
        Self {
            root: opts.root,
            cfg_path,
            jobs_dir: opts.jobs_dir,
            ui,
            me,
            shared,
            cfg,
            job: None,
            next_job: 1,
            pending_initial_pause: false,
            initial_pause_tries: 0,
            backend_ok: false,
            paused: None,
            caught_up: false,
            pause_mark: false,
        }
    }

    fn wake_poll(&self) {
        let _ = self.shared.poll_wake.send(());
    }

    fn room(&self) -> crate::json::RoomSnap {
        self.shared.inner.lock().unwrap_or_else(|e| e.into_inner()).room.clone()
    }

    /// 上一个驱动留下了「等着暂停」：接着等后端写上库版本记录再暂停（`PollStatus` 到时做）。
    fn resume_pause_mark(&mut self) {
        if !pause_mark_path(&self.root).is_file() {
            return;
        }
        self.pending_initial_pause = true;
        self.initial_pause_tries = 0;
        self.pause_mark = true;
        self.job_line("接着上次没做完的「等着暂停」（全新部署的 up 半路，管 stack 的进程没了）：后端起好、写上库版本记录后关增量同步");
    }

    /// 盘上的记号跟着 `pending_initial_pause` 走：设上就写，清掉（暂停做完、人自己开关过、生成接手、放弃）就删。
    fn sync_pause_mark(&mut self) {
        if self.pause_mark == self.pending_initial_pause {
            return;
        }
        let path = pause_mark_path(&self.root);
        let done = if self.pending_initial_pause {
            let text = format!("{} 设上：全新部署，后端写上库版本记录后要把队列暂停（增量同步缺省关）\n", winsys::local_time_hms());
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, text))
        } else {
            std::fs::remove_file(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
        };
        if let Err(e) = done {
            let what = if self.pending_initial_pause { "写" } else { "删" };
            tracing::warn!(target: "app", "「等着暂停」的记号 {} {what}不了：{e}", path.display());
        }
        // 写删不成也不再反复试：记号只是给下一个驱动的提示，本进程里照旧按 pending_initial_pause 做
        self.pause_mark = self.pending_initial_pause;
    }

    fn send(&self, ev: UiEvent) {
        let _ = self.ui.try_send(ev);
    }

    fn job_line(&self, text: impl Into<String>) {
        let text = text.into();
        let level = guess_level(&text);
        self.send(UiEvent::LogLines(vec![LogLine { time: winsys::local_time_hms().into(), source: LogSource::Job, level, text: text.into() }]));
    }

    fn notice(&self, kind: NoticeKind, title: &str, message: impl Into<String>) {
        self.send(UiEvent::Notice { kind, title: title.into(), message: message.into() });
    }

    fn port(&self, svc: Svc) -> u16 {
        self.cfg.ports[svc.index()]
    }

    // ───────── 命令 ─────────

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Cmd(cmd) => self.command(cmd),
            Msg::JobLine(id, text) => {
                if let Some(job) = self.job.as_mut().filter(|j| j.id == id) {
                    if let Some(f) = job.log.as_mut() {
                        let _ = writeln!(f, "{text}");
                    }
                    job.lines.push(text.clone());
                    if job.lines.len() > 600 {
                        job.lines.drain(..100);
                    }
                }
                self.job_line(text);
            }
            Msg::JobDone(id, code) => self.job_done(id, code),
            Msg::PollStatus { backend_ok, paused, caught_up } => {
                self.backend_ok = backend_ok;
                self.paused = paused;
                self.caught_up = caught_up;
                self.cfg = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner()).cfg.clone();
                if self.pending_initial_pause && backend_ok && caught_up {
                    self.initial_pause_tries += 1;
                    if self.paused == Some(true) {
                        self.pending_initial_pause = false;
                    } else {
                        match self.queue_switch(false) {
                            Ok(()) => {
                                self.pending_initial_pause = false;
                                self.job_line("全新部署：库版本记录写上之后把队列暂停——增量同步缺省是关的（写进库里的 queue_control:main，重启后也保持）");
                                self.wake_poll();
                            }
                            Err(e) if self.initial_pause_tries > 30 => {
                                self.pending_initial_pause = false;
                                self.notice(NoticeKind::Error, "增量同步没能关上", format!("{e:#}；请手动把「增量同步」关掉"));
                            }
                            Err(_) => {}
                        }
                    }
                }
            }
            Msg::TakePendingInitialPause(reply) => {
                let was = self.pending_initial_pause;
                self.pending_initial_pause = false;
                self.sync_pause_mark();
                let _ = reply.send(was);
            }
            Msg::Quit => {}
        }
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::RefreshNow => self.wake_poll(),
            Command::Up => self.begin_up(JobKind::Up, false),
            Command::UpLowMemoryOnce => self.begin_up(JobKind::Up, true),
            Command::StartService(svc) => self.begin_start_service(svc),
            Command::RecoverService(svc, boot) => self.begin_recovery(svc, boot),
            Command::RestartService(svc) => self.begin_restart_service(svc),
            Command::StopService { svc, force } => self.begin_stop_service(svc, force),
            Command::Down { force } => {
                let mut args = vec!["down".to_string()];
                if force {
                    args.push("-Force".into());
                }
                self.run_job(JobKind::Down, args, false, false, Vec::new());
            }
            Command::Doctor => self.run_job(JobKind::Doctor, vec!["doctor".into()], false, false, Vec::new()),
            Command::Init { dbnums, allow_degraded_rooms } => self.begin_init(dbnums, allow_degraded_rooms),
            Command::RebuildRooms => self.begin_rebuild_rooms(),
            Command::ReinitMeta { dbnums } => self.begin_reinit_meta(dbnums),
            Command::Configure(form) => self.configure(form),
            Command::ListDbnums => {
                {
                    let mut s = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                    s.dbnums_until = Instant::now() + Duration::from_secs(600);
                }
                self.shared.trigger_dbnums(true);
            }
            Command::ListRooms => {
                if !self.shared.trigger_rooms() {
                    let read = RoomsRead::unavailable(room_list::state::ERROR, "面板里读房间清单的线程不在了，重启面板后再试");
                    self.send(UiEvent::Rooms(Box::new(read)));
                }
            }
            Command::ListRsForwardUsers => self.list_rs_forward_users(),
            Command::SetIncrements(on) => self.set_increments(on),
            Command::PreviewUpdate(_) | Command::IncrementalUpdate(_) => {
                self.notice(NoticeKind::Info, "增量更新", "真实模式下用「增量同步」开关：开 = 后端处理文件变化，关 = 先攒着不处理。");
            }
            Command::InjectFault(_) | Command::Fixture(_) | Command::MarkDbnumsInitialized(_) => {}
            // 直连没有服务守护：快照里不带，界面上不出开关和恢复
            Command::SetWatchdog(_) | Command::ResumeWatchdog(_) => {}
        }
    }

    fn begin_up(&mut self, kind: JobKind, allow_low_memory_once: bool) {
        let data = self.root.join("data").join("surreal");
        let fresh = !data.exists() || std::fs::read_dir(&data).map(|mut d| d.next().is_none()).unwrap_or(true);
        let mut args = vec!["up".into(), "-NoInit".into()];
        if allow_low_memory_once { args.push("-AllowLowMemoryOnce".into()); }
        self.run_job(kind, args, false, fresh, Vec::new());
        if fresh && self.job.is_some() {
            // 全新部署：后端一写上库版本记录就暂停队列（up 还在起 rs-server、前端也不妨碍）
            self.pending_initial_pause = true;
            self.initial_pause_tries = 0;
            self.job_line("全新部署（运行目录里还没有数据库数据）：后端起好、写上库版本记录后，面板会把增量同步关上");
        }
    }

    fn ps_quote(p: &Path) -> String {
        p.display().to_string().replace('\'', "''")
    }

    fn ps_stop_block(name: &str, force: bool) -> String {
        let force_ps = if force { "$true" } else { "$false" };
        format!(
            r#"
$name = '{name}'
$forceBusy = {force_ps}
$title = Get-ServiceTitle $name
Say "停止单个服务：$title"
if ($name -eq 'database' -and -not (Test-IsManagedDatabase $cfg)) {{
    Say "  数据库位于远端 $($cfg.Database.Host):$($cfg.Database.Port)，不在本机停止" 'Yellow'
    exit 0
}}
[void](Invoke-Adopt $cfg $state $true @($name))
if ($name -eq 'backend' -and $state.ContainsKey('backend') -and (Test-RecordedProcess $cfg 'backend' $state['backend']).Ours) {{
    $busy = Get-BackendBusy $cfg
    if (-not $busy.Known) {{
        if ($forceBusy) {{ Say "  注意：后端接口没应答，按 Force 强停" 'Yellow' }}
        else {{ Stop-Stack "后端的进程在，但接口没应答，判断不了是否在写东西（勾选强制停止再试）" 6 }}
    }} elseif ($busy.Busy) {{
        if ($forceBusy) {{ Say "  注意：后端正在忙，按 Force 强停" 'Yellow' }}
        else {{ Stop-Stack ("后端正在忙：" + ($busy.Reasons -join '；')) 6 }}
    }}
}}
if (Get-Command Set-StackBootStop -CommandType Function -ErrorAction SilentlyContinue) {{ Set-StackBootStop $cfg @($name) }}
if (-not $state.ContainsKey($name)) {{
    Say "  $title：没有在跑，不用停"
}} else {{
    $record = $state[$name]
    if ($cfg.Guard.ProtectPorts.Count -gt 0) {{ [void](Get-ListenTable -Fresh) }}
    $check = Test-RecordedProcess $cfg $name $record
    if ($check.Unreadable) {{ Stop-Stack "$title：$($check.Why)。没有停它" 4 }}
    if (-not $check.Ours) {{
        Say "  $title：$($check.Why)。清理状态记录" 'Yellow'
        $state.Remove($name); Save-StackState $cfg $state
    }} else {{
        $kids = @()
        foreach ($kid in (Get-ChildProcs $record.pid $record.startTicks)) {{ $kids += @{{ pid = [int]$kid.ProcessId; ticks = (Get-ProcTicks $kid); name = $kid.Name }} }}
        $graceful = Request-GracefulStop $cfg $name $record $check.Proc
        if (-not $graceful.Exited) {{
            if (-not (Stop-VerifiedProcess $record.pid $record.startTicks)) {{
                Stop-Stack "$title：进程 $($record.pid) 没有停下来" 4
            }}
        }}
        if ($cfg.Guard.ProtectPorts.Count -gt 0 -and ($kids.Count -gt 0 -or $record.wrapperPid -gt 0)) {{ [void](Get-ListenTable -Fresh) }}
        foreach ($kid in $kids) {{
            if ($kid.name -ieq 'conhost.exe') {{ continue }}
            Start-Sleep -Milliseconds 300
            $p = Get-ProcInfo $kid.pid
            if ($null -eq $p -or -not (Test-SameStart $kid.ticks $p)) {{ continue }}
            if ((Get-ProtectedPortOf $cfg $kid.pid -MaxAgeMs 6000) -gt 0) {{ continue }}
            [void](Stop-VerifiedProcess $kid.pid $kid.ticks)
        }}
        if ($record.wrapperPid -gt 0) {{
            Start-Sleep -Milliseconds 300
            $w = Get-ProcInfo $record.wrapperPid
            if ($null -ne $w -and $w.Name -ieq 'cmd.exe' -and (Get-ProtectedPortOf $cfg $record.wrapperPid -MaxAgeMs 6000) -eq 0) {{
                [void](Stop-VerifiedProcess $record.wrapperPid $record.wrapperTicks)
            }}
        }}
        $state.Remove($name)
        Save-StackState $cfg $state
        Say "已停止 $title（进程 $($record.pid)）" 'Green'
    }}
}}
"#
        )
    }

    fn ps_start_block(name: &str) -> String {
        format!(
            r#"
$name = '{name}'
$title = Get-ServiceTitle $name
$port = Get-ServicePort $cfg $name
Say "启动单个服务：$title（端口 $port）"
if ($name -eq 'database' -and -not (Test-IsManagedDatabase $cfg)) {{
    $dbHealth = Test-ServiceHealth $cfg 'database'
    if ($dbHealth.Ok) {{ Say "  ✓ 远端数据库 $($cfg.Database.Host):$($cfg.Database.Port) 已连通（$($dbHealth.Version)）" 'Green' }}
    else {{ Stop-Stack "远端数据库 $($cfg.Database.Host):$($cfg.Database.Port) 不可达：$($dbHealth.Reason)" 4 }}
    exit 0
}}
[void](Invoke-Adopt $cfg $state $true @($name))
$info = Get-ServiceState $cfg $state $name
if ($autoRecover -and (Get-Prop $info 'Unreadable')) {{ Stop-Stack '进程身份无法确认' 21 }}
if ($info.State -eq 'ok') {{
    Say "  $title 已经在跑（进程 $($info.Pid)）" 'Green'
}} elseif ($info.Ours) {{
    Say "  进程 $($info.Pid) 在，等待就绪…"
    if ($name -eq 'frontend' -and $cfg.Frontend.Kind -eq 'nginx' -and (Get-ServiceState $cfg $state 'backend').State -ne 'ok') {{
        $r = Invoke-StackHttp 'GET' ((Get-FrontendUrl $cfg) + '/') '' 5
        if ($r.Ok -and $r.Body -match 'id="app"') {{ Say "  ✓ $title 静态首页正常" 'Green' }}
        else {{ Wait-ServiceReady $cfg $state $name 1 1 }}
    }} else {{
        Wait-ServiceReady $cfg $state $name 1 1
    }}
}} else {{
    # 成功登记新 PID 时替换旧记录，启动失败仍能识别为 not_running。
    $owners = Get-PortOwners $port -Fresh
    if ($owners.Count -gt 0) {{
        if ($autoRecover -and $recoveryBoot) {{ Stop-Stack "端口 $port 被占用" 21 }}
        Stop-Stack "端口 $port 已被进程 $($owners[0]) 占用，无法启动 $title" 4
    }}
    if ($autoRecover -and (Get-Command Get-ServiceProgramProcs -CommandType Function -ErrorAction SilentlyContinue) -and @(Get-ServiceProgramProcs $cfg $name).Count -gt 0) {{
        Stop-Stack '已有同目录的进程，等待监听和认领' 21
    }}
    if ($name -eq 'database') {{
        Initialize-BackendFiles $cfg
        New-Dir $cfg.Database.DataDir
    }} elseif ($name -eq 'backend') {{
        Initialize-BackendFiles $cfg
        if (Test-IsManagedDatabase $cfg) {{
            $dbState = Get-ServiceState $cfg $state 'database'
            if ($dbState.State -ne 'ok') {{ Stop-Stack "数据库未正常运行，无法启动后端" $(if ($autoRecover) {{ 21 }} else {{ 4 }}) }}
        }} else {{
            $dbHealth = Test-ServiceHealth $cfg 'database'
            if (-not $dbHealth.Ok) {{ Stop-Stack "远端数据库（$($cfg.Database.Host):$($cfg.Database.Port)）不可达，无法启动后端" $(if ($autoRecover) {{ 21 }} else {{ 4 }}) }}
        }}
    }} elseif ($name -eq 'rs_server') {{
        $beState = Get-ServiceState $cfg $state 'backend'
        if ($beState.State -ne 'ok') {{ Stop-Stack "后端未正常运行，无法启动 rs-server" $(if ($autoRecover) {{ 21 }} else {{ 4 }}) }}
        if ($cfg.RsServer.WaitStorageVersion) {{
            # 开机时只探测一次，把等待时间留给其它站点。手动启动仍按原超时等待。
            if ($autoRecover -and $recoveryBoot) {{ $sv = Get-StorageVersionState $cfg }}
            else {{ $sv = Wait-StorageVersion $cfg $state }}
            if ($sv.Kind -ne 'ok') {{
                if ($autoRecover -and $recoveryBoot) {{ Stop-Stack "等待库版本：$($sv.Text)" 21 }}
                Show-StorageVersionAdvice $cfg $sv
                Stop-Stack "后端的库版本还没对上（$($sv.Text)），暂不启动 rs-server" 4
            }}
        }}
        Initialize-RsServerFiles $cfg
    }} elseif ($name -eq 'frontend') {{
        Initialize-FrontendFiles $cfg
    }}
    if ($autoRecover -and (Get-Command Test-StackRecovery -CommandType Function -ErrorAction SilentlyContinue)) {{
        Test-StackRecovery $cfg $state $name $recoveryBoot $recoveryDeadline
    }}
    Start-StackService $cfg $state $name 1 1
    if ($name -eq 'frontend' -and $cfg.Frontend.Kind -eq 'nginx' -and (Get-ServiceState $cfg $state 'backend').State -ne 'ok') {{
        $deadline = (Get-Date).AddSeconds((Get-ServiceTimeout $cfg 'frontend'))
        $ready = $false
        while ((Get-Date) -lt $deadline) {{
            $r = Invoke-StackHttp 'GET' ((Get-FrontendUrl $cfg) + '/') '' 3
            if ($r.Ok -and $r.Body -match 'id="app"') {{ $ready = $true; break }}
            Start-Sleep -Milliseconds 500
        }}
        if ($ready) {{ Say "  ✓ $title 已启动（前端首页可访问；后端当前未运行）" 'Green' }}
        else {{ Stop-Stack "$title 启动超时" 4 }}
    }} else {{
        Wait-ServiceReady $cfg $state $name 1 1
    }}
    if ($name -eq 'rs_server' -and (Get-ServiceState $cfg $state 'backend').State -eq 'ok') {{ Update-PlantUiWebConfig $cfg }}
}}
if (-not $autoRecover -and (Get-Command Set-StackBootStop -CommandType Function -ErrorAction SilentlyContinue)) {{ Set-StackBootStop $cfg @($name) -Clear }}
"#
        )
    }

    fn wrap_ps_script(&self, body: &str) -> String {
        let script = Self::ps_quote(&self.root.join("stack.ps1"));
        let cfg = Self::ps_quote(&self.cfg_path);
        format!(
            r#"$ErrorActionPreference = 'Stop'
. '{script}' __lib
try {{
    $cfg = Get-StackConfig '{cfg}'
    foreach ($dir in $cfg.Root, $cfg.RunDir, $cfg.LogsDir) {{ New-Dir $dir }}
    Enter-StackLock $cfg
    $state = Read-StackState $cfg
    $autoRecover = $false
{body}
    exit 0
}} catch {{
    $code = 1
    $ex = $_.Exception
    if ($null -ne $ex -and $null -ne $ex.Data -and $ex.Data.Contains('StackExitCode')) {{ $code = [int]$ex.Data['StackExitCode'] }}
    Say "✗ $($ex.Message)" 'Red'
    exit $code
}}"#
        )
    }

    fn begin_recovery(&mut self, svc: Svc, boot: Option<(u64,u64)>) {
        let name = NAMES[svc.index()];
        let (epoch, deadline) = boot.unwrap_or_default();
        let guard = format!(r#"
$autoRecover = $true
$recoveryBoot = {epoch}
$recoveryDeadline = {deadline}
if (Get-Command Test-StackRecovery -CommandType Function -ErrorAction SilentlyContinue) {{
    Test-StackRecovery $cfg $state '{name}' $recoveryBoot $recoveryDeadline
}} elseif ({epoch} -ne 0 -or -not $state.ContainsKey('{name}')) {{
    Stop-Stack '启动依据已撤销或脚本版本不兼容' 20
}}
"#);
        let ps = self.wrap_ps_script(&(guard + &Self::ps_start_block(name)));
        self.run_ps_script_job(JobKind::Start(svc), &format!("recover-{name}"), ps, false);
    }

    fn begin_start_service(&mut self, svc: Svc) {
        let name = NAMES[svc.index()];
        let fresh = svc == Svc::Database && {
            let data = self.root.join("data").join("surreal");
            !data.exists() || std::fs::read_dir(&data).map(|mut d| d.next().is_none()).unwrap_or(true)
        };
        if cfg!(windows) {
            let ps = self.wrap_ps_script(&Self::ps_start_block(name));
            self.run_ps_script_job(JobKind::Start(svc), &format!("start-{name}"), ps, fresh);
        } else {
            self.run_service_job(JobKind::Start(svc), "start", name, false, fresh);
        }
        if fresh && self.job.is_some() {
            self.pending_initial_pause = true;
            self.initial_pause_tries = 0;
        }
    }

    fn begin_stop_service(&mut self, svc: Svc, force: bool) {
        let name = NAMES[svc.index()];
        if cfg!(windows) {
            let ps = self.wrap_ps_script(&Self::ps_stop_block(name, force));
            self.run_ps_script_job(JobKind::Stop(svc), &format!("stop-{name}"), ps, false);
        } else {
            self.run_service_job(JobKind::Stop(svc), "stop", name, force, false);
        }
    }

    fn begin_restart_service(&mut self, svc: Svc) {
        let name = NAMES[svc.index()];
        if cfg!(windows) {
            let body = format!("{}\n{}", Self::ps_stop_block(name, true), Self::ps_start_block(name));
            let ps = self.wrap_ps_script(&body);
            self.run_ps_script_job(JobKind::Restart(svc), &format!("restart-{name}"), ps, false);
        } else {
            self.run_service_job(JobKind::Restart(svc), "restart", name, false, false);
        }
    }

    fn begin_init(&mut self, dbs: Vec<u32>, allow_degraded_rooms: bool) {
        if dbs.is_empty() {
            self.notice(NoticeKind::Warning, "生成模型", "没有勾选库：不生成。");
            return;
        }
        if !self.backend_ok {
            self.notice(NoticeKind::Warning, "生成模型", "后端没在跑，先一键启动。");
            return;
        }
        if let Some(msg) = self.room().init_block(allow_degraded_rooms) {
            self.fail_job(JobKind::Init, msg);
            return;
        }
        if self.job.is_some() {
            self.notice(NoticeKind::Warning, "另一个任务在跑", "等它结束再生成。");
            return;
        }
        let was_paused = self.paused == Some(true);
        if was_paused {
            match self.queue_switch(true) {
                Ok(()) => self.job_line("生成模型要走后端的批次队列：增量同步关着（队列暂停），先临时恢复出队，生成完再暂停回去"),
                Err(e) => {
                    self.notice(NoticeKind::Error, "生成模型没开始", format!("恢复队列失败：{e:#}"));
                    return;
                }
            }
        }
        // 全新部署还没等到暂停就点了生成：生成完照样关上，别让轮询在生成中途把队列暂停
        let repause = was_paused || self.pending_initial_pause;
        self.pending_initial_pause = false;
        let list = dbs.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("、");
        self.job_line(format!("生成模型：只给库 {list}（stack init：解析进数据库并生成模型；房间关系随生成自动计算）"));
        if allow_degraded_rooms {
            self.job_line("已确认忽略房间模型缺口，继续生成（stack init -AllowDegradedRooms）");
        }
        let mut args = vec!["init".to_string()];
        args.extend(dbs.iter().map(|d| d.to_string()));
        if allow_degraded_rooms {
            args.push("-AllowDegradedRooms".into());
        }
        self.shared.inner.lock().unwrap_or_else(|e| e.into_inner()).dbnums_until = Instant::now() + Duration::from_secs(900);
        self.run_job(JobKind::Init, args, repause, false, dbs);
    }

    /// 没真正跑起来就结束：界面收到 `JobFinished`，不用再配一条提示。
    fn fail_job(&mut self, kind: JobKind, message: &str) {
        let id = self.next_job;
        self.next_job += 1;
        self.send(UiEvent::JobFinished { id, kind, exit_code: 1, message: message.into() });
    }

    fn begin_rebuild_rooms(&mut self) {
        if !self.backend_ok {
            self.fail_job(JobKind::RebuildRooms, "后端没在跑，先一键启动。");
            return;
        }
        if self.job.is_some() {
            self.notice(NoticeKind::Warning, "另一个任务在跑", "等它结束再重新初始化房间模型。");
            return;
        }
        if let Err(e) = ours_on_port(&self.root, &self.cfg, Svc::Backend) {
            self.fail_job(JobKind::RebuildRooms, &format!("{e:#}"));
            return;
        }
        let port = self.port(Svc::Backend);
        let id = self.next_job;
        self.next_job += 1;
        self.send(UiEvent::JobStarted { id, kind: JobKind::RebuildRooms });
        // 触发之前再看一眼：任务靠「回执换了一趟」认出这一趟的结果，手里那份可能是几秒前的
        let before = http::get(port, "/api/v1/health", Duration::from_secs(8))
            .ok()
            .and_then(|r| r.json())
            .map(|j| crate::json::RoomSnap::from_health(&j))
            .unwrap_or_else(|| self.room());
        let posted = http::post(port, "/api/v1/rooms/rebuild", "{}", Duration::from_secs(20));
        match posted {
            Ok(r) if r.ok() => {
                self.job_line("已请求重新初始化房间模型（POST /api/v1/rooms/rebuild）");
                self.job = Some(Job { id, kind: JobKind::RebuildRooms, started: Instant::now(), lines: Vec::new(), log: None, repause_after: false, fresh: false, dbs: Vec::new() });
                self.spawn_room_watch(id, port, crate::json::RoomWatcher::new(&before));
            }
            Ok(r) => {
                let message = crate::json::conflict_message(&r.body);
                self.job_line(message.clone());
                self.send(UiEvent::JobFinished { id, kind: JobKind::RebuildRooms, exit_code: 1, message });
            }
            Err(e) => {
                let message = format!("POST /api/v1/rooms/rebuild 失败：{e:#}");
                self.job_line(message.clone());
                self.send(UiEvent::JobFinished { id, kind: JobKind::RebuildRooms, exit_code: 1, message });
            }
        }
    }

    /// 「重新初始化必备数据」（ADR-108）：交给后端 `POST /api/v1/project/meta/reinitialize`，排进数据队列就算这一趟做完；
    /// 每个库的进度在「增量任务」页（数据队列）看，不在这里盯。
    fn begin_reinit_meta(&mut self, dbnums: Option<Vec<u32>>) {
        if !self.backend_ok {
            self.fail_job(JobKind::ReinitMeta, "后端没在跑，先一键启动。");
            return;
        }
        if self.job.is_some() {
            self.notice(NoticeKind::Warning, "另一个任务在跑", "等它结束再重新初始化必备数据。");
            return;
        }
        if let Err(e) = ours_on_port(&self.root, &self.cfg, Svc::Backend) {
            self.fail_job(JobKind::ReinitMeta, &format!("{e:#}"));
            return;
        }
        let port = self.port(Svc::Backend);
        let id = self.next_job;
        self.next_job += 1;
        self.send(UiEvent::JobStarted { id, kind: JobKind::ReinitMeta });
        let body = match &dbnums {
            Some(d) => format!("{{\"dbnums\":[{}]}}", d.iter().map(u32::to_string).collect::<Vec<_>>().join(",")),
            None => "{}".to_string(),
        };
        // 后端入队前要扫一遍工程目录（同人工执行），大工程要十几秒
        let (exit_code, message) = match http::post(port, "/api/v1/project/meta/reinitialize", &body, Duration::from_secs(60)) {
            Ok(r) if r.ok() => (0, crate::json::reinit_meta_message(&r.body)),
            Ok(r) if r.status == 404 && r.body.trim().is_empty() => {
                (1, "这个版本的后端没有项目管理接口（/api/v1/project/meta/reinitialize），先升级后端".to_string())
            }
            Ok(r) => (1, crate::json::conflict_message(&r.body)),
            Err(e) => (1, format!("POST /api/v1/project/meta/reinitialize 失败：{e:#}")),
        };
        self.job_line(message.clone());
        self.send(UiEvent::JobFinished { id, kind: JobKind::ReinitMeta, exit_code, message });
        self.wake_poll();
    }

    /// 每 1.5 秒看一次健康接口，把阶段写进任务日志，直到这一趟有了结论：成败看这一趟的回执，读不到回执（老后端）
    /// 按原来的判据（判定在 `json::RoomWatcher`）。任务日志的最后一行就是任务结果。
    fn spawn_room_watch(&self, id: u64, port: u16, mut watcher: crate::json::RoomWatcher) {
        let tx = self.me.clone();
        let _ = std::thread::Builder::new().name(format!("room-rebuild-{id}")).spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(45 * 60);
            let mut last = String::new();
            let mut misses = 0u32;
            let mut silent_since: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_millis(1500));
                if Instant::now() > deadline {
                    let _ = tx.send(Msg::JobLine(id, "等了 45 分钟还没有结论，面板不再等：后端那边可能还在做，进度和结果看房间卡片".into()));
                    let _ = tx.send(Msg::JobDone(id, 1));
                    return;
                }
                let room = match http::get(port, "/api/v1/health", Duration::from_secs(8)) {
                    Ok(r) => r.json().map(|j| crate::json::RoomSnap::from_health(&j)),
                    Err(_) => None,
                };
                let Some(room) = room else {
                    misses += 1;
                    if misses == 1 || misses % 10 == 0 {
                        let _ = tx.send(Msg::JobLine(id, "房间模型：健康接口暂时没应答，继续等".into()));
                    }
                    // 后端一直不应答（多半是进程没了、也没人把它拉起来）：不占着任务位等满 45 分钟
                    let since = *silent_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_secs(5 * 60) {
                        let _ = tx.send(Msg::JobLine(id, "后端连续 5 分钟没有应答，这一趟的结果读不到。先把后端启动起来：已经清掉的房间数据它会在启动时自动补齐，结果看房间卡片".into()));
                        let _ = tx.send(Msg::JobDone(id, 1));
                        return;
                    }
                    continue;
                };
                misses = 0;
                silent_since = None;
                let line = room.stage_line();
                if line != last {
                    last = line.clone();
                    let _ = tx.send(Msg::JobLine(id, line));
                }
                if let crate::json::RoomWatch::Done { ok, line } = watcher.step(&room) {
                    let _ = tx.send(Msg::JobLine(id, line));
                    let _ = tx.send(Msg::JobDone(id, if ok { 0 } else { 1 }));
                    return;
                }
            }
        });
    }

    fn configure(&mut self, form: ProjectForm) {
        let id = self.next_job;
        self.next_job += 1;
        self.send(UiEvent::JobStarted { id, kind: JobKind::Configure });
        let running = read_state(&self.root).values().any(|r| sample_for_rec(r).is_some());
        let result = if running {
            Err(anyhow::anyhow!("有服务在运行：先全部停止，才能改工程参数"))
        } else {
            let mut copy_err: Option<anyhow::Error> = None;
            if !self.cfg_path.is_file() {
                let def_path = self.root.join("stack.default.toml");
                if def_path.is_file() {
                    match std::fs::copy(&def_path, &self.cfg_path) {
                        Ok(_) => self.job_line(format!("已从 {} 初始化 stack.toml", def_path.display())),
                        Err(e) => copy_err = Some(anyhow::anyhow!("从 stack.default.toml 初始化 stack.toml 失败：{e}")),
                    }
                }
            }
            if let Some(err) = copy_err {
                Err(err)
            } else if !self.cfg_path.is_file() {
                Err(anyhow::anyhow!("运行目录里没有 stack.toml：{}", self.cfg_path.display()))
            } else {
                write_project(&self.cfg_path, &form)
            }
        };
        match result {
            Ok(()) => {
                #[cfg(feature = "remote")]
                if let Err(e) = deploy_agent::stackcfg::sync_work_dboptions(&self.root, &self.cfg_path) {
                    self.job_line(format!("同步 DbOption.toml 提示：{e}"));
                }
                self.cfg = parse_stack_toml(&self.cfg_path);
                self.shared.inner.lock().unwrap_or_else(|e| e.into_inner()).cfg = self.cfg.clone();
                self.job_line(format!("已写入 {} 的 [project]", self.cfg_path.display()));
                self.send(UiEvent::JobFinished { id, kind: JobKind::Configure, exit_code: 0, message: "配置已保存".into() });
                self.wake_poll();
            }
            Err(e) => self.send(UiEvent::JobFinished { id, kind: JobKind::Configure, exit_code: 4, message: format!("{e:#}") }),
        }
    }

    fn set_increments(&mut self, on: bool) {
        if !self.backend_ok {
            self.notice(NoticeKind::Warning, "增量同步", "后端没在跑：起好之后才能开关。");
            return;
        }
        if self.job.as_ref().is_some_and(|j| j.kind == JobKind::Init) {
            self.notice(NoticeKind::Warning, "增量同步", "正在生成模型，等它结束再开关。");
            return;
        }
        match self.queue_switch(on) {
            Ok(()) => {
                // 人已经自己拍板，全新部署那次「自动关上」就不再做
                self.pending_initial_pause = false;
                self.job_line(if on { "增量同步开：后端队列恢复出队，文件变了就处理" } else { "增量同步关：后端队列暂停出队（写进库里，重启后也保持），文件变化先攒着" });
                self.wake_poll();
            }
            Err(e) => self.notice(NoticeKind::Error, "增量同步没切换", format!("{e:#}")),
        }
    }

    fn list_rs_forward_users(&self) {
        if !self.cfg.enabled[Svc::RsServer.index()] {
            self.send(UiEvent::RsForwardUsers(RsForwardUsersRead::unavailable("unsupported", "rs-server 未启用")));
            return;
        }
        let port = self.port(Svc::RsServer);
        let tok_path = self.root.join("run").join("gui").join("rs_rules.token");
        let token = std::fs::read_to_string(tok_path)
            .ok()
            .map(|s| s.chars().filter(|c| !c.is_control()).take(256).collect::<String>().trim().to_string())
            .filter(|s| !s.is_empty());
        let mut headers: Vec<(&str, String)> = Vec::new();
        if let Some(tok) = token {
            headers.push(("X-Internal-Rules-Token", tok));
        }
        let read = match http::request_with("GET", port, "/api/v1/forward/users", None, &headers, Duration::from_secs(5)) {
            Ok(resp) if resp.ok() => match resp.json() {
                Some(j) => {
                    let source = j.get("source").text();
                    let reason = j.get("fallbackReason").text();
                    let users = j
                        .get("users")
                        .arr()
                        .iter()
                        .filter_map(|item| {
                            let code = item.get("code").text();
                            let forward_key = item.get("forwardKey").text();
                            if code.is_empty() || forward_key.is_empty() {
                                None
                            } else {
                                Some(RsForwardUser { code, name: item.get("name").text(), forward_key })
                            }
                        })
                        .collect();
                    RsForwardUsersRead::ok(source, users, reason)
                }
                None => RsForwardUsersRead::unavailable("error", "rs-server 返回的人员清单 JSON 格式无效"),
            },
            Ok(resp) if resp.status == 404 => {
                RsForwardUsersRead::unavailable("unsupported", "当前 rs-server 尚未升级，暂不支持查询人员列表")
            }
            Ok(resp) => RsForwardUsersRead::unavailable("error", format!("rs-server 返回 HTTP {}", resp.status)),
            Err(e) => RsForwardUsersRead::unavailable("error", format!("连接 rs-server 失败：{e:#}")),
        };
        self.send(UiEvent::RsForwardUsers(read));
    }

    fn queue_switch(&mut self, on: bool) -> anyhow::Result<()> {
        let path = if on { "/api/v1/queue/resume" } else { "/api/v1/queue/pause" };
        ours_on_port(&self.root, &self.cfg, Svc::Backend)?;
        let r = http::post(self.port(Svc::Backend), path, "{}", Duration::from_secs(10))?;
        if !r.ok() {
            anyhow::bail!("POST {path} 回 HTTP {}：{}", r.status, r.body.chars().take(200).collect::<String>());
        }
        let paused = r.json().and_then(|j| j.get("paused").bool()).unwrap_or(!on);
        self.paused = Some(paused);
        {
            let mut s = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            s.paused = Some(paused);
            // 后端任务磁贴里的「已暂停出队」跟着开关一起变，不等两秒一次的节奏
            s.jobs_stale = true;
        }
        tracing::info!(target: "app", "POST {path} → paused={paused}");
        Ok(())
    }

    fn run_job(&mut self, kind: JobKind, args: Vec<String>, repause_after: bool, fresh: bool, dbs: Vec<u32>) {
        let label = format!("stack {}", args.join(" "));
        let header = format!("{} {} -Config {}", entry::SCRIPT, args.join(" "), self.cfg_path.display());
        let tag = args.first().cloned().unwrap_or_else(|| "job".into());
        let script = self.root.join(entry::SCRIPT);
        let cfg_path = self.cfg_path.clone();
        self.spawn_ps_job(kind, &tag, &label, &header, repause_after, fresh, dbs, move |c| {
            c.args(entry::BEFORE_SCRIPT).arg(&script).args(&args).arg("-Config").arg(&cfg_path);
        });
    }

    /// 只动一个服务：跑入口自己的 `start` / `stop` / `restart <服务>`（`stack.sh` 有这三条子命令）。
    /// Windows 上不走这里：那边是拼一段脚本去调 `stack.ps1` 里的函数（见 `run_ps_script_job`）。
    fn run_service_job(&mut self, kind: JobKind, verb: &str, name: &str, force: bool, fresh: bool) {
        let mut args = vec![verb.to_string(), name.to_string()];
        if force {
            args.push("-Force".to_string());
        }
        let label = kind.label().to_string();
        let tag = format!("{verb}-{name}");
        let header = format!("{} {} -Config {}", entry::SCRIPT, args.join(" "), self.cfg_path.display());
        let script = self.root.join(entry::SCRIPT);
        let cfg_path = self.cfg_path.clone();
        self.spawn_ps_job(kind, &tag, &label, &header, false, fresh, Vec::new(), move |c| {
            c.args(entry::BEFORE_SCRIPT).arg(&script).args(&args).arg("-Config").arg(&cfg_path);
        });
    }

    fn run_ps_script_job(&mut self, kind: JobKind, log_tag: &str, ps_script: String, fresh: bool) {
        let utf16_bytes: Vec<u8> = ps_script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let encoded = base64(&utf16_bytes);
        let label = kind.label().to_string();
        let header = format!("stack.ps1 __lib :: {log_tag}");
        self.spawn_ps_job(kind, log_tag, &label, &header, false, fresh, Vec::new(), move |c| {
            c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded]);
        });
    }

    fn spawn_ps_job<F>(&mut self, kind: JobKind, log_tag: &str, label: &str, header: &str, repause_after: bool, fresh: bool, dbs: Vec<u32>, configure: F)
    where
        F: Fn(&mut Proc),
    {
        if self.job.is_some() {
            self.notice(NoticeKind::Warning, "另一个任务在跑", "等它结束再操作。");
            return;
        }
        let id = self.next_job;
        self.next_job += 1;
        let ps = entry::program();
        let build = |flags: u32| {
            let mut c = Proc::new(&ps);
            configure(&mut c);
            c.current_dir(&self.root)
                // 面板从 pwsh 7 里起时，5.1 会继承 7 的模块路径，加载 CimCmdlets 这类模块会失败
                .env_remove("PSModulePath")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW | flags);
            c
        };
        // 面板自己若在某个 Job 里，stack 起的服务默认也会在里面；申请脱离，不许就照常起
        let spawned = build(CREATE_BREAKAWAY_FROM_JOB).spawn().or_else(|_| build(0).spawn());
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                self.send(UiEvent::JobStarted { id, kind });
                self.send(UiEvent::JobFinished { id, kind, exit_code: 1, message: format!("起不了 {}：{e}", entry::RUNNER) });
                return;
            }
        };
        let stamp = winsys::local_time_hms().replace([':', '.'], "");
        let log_path = self.jobs_dir.join(format!("{stamp}-{log_tag}.log"));
        let mut log = std::fs::File::create(&log_path).ok();
        if let Some(f) = log.as_mut() {
            let _ = writeln!(f, "{header}");
        }
        let mut readers = Vec::new();
        for (pipe, is_err) in [(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), false), (child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>), true)] {
            let Some(pipe) = pipe else { continue };
            let tx = self.me.clone();
            if let Ok(handle) = std::thread::Builder::new().name(format!("stack-job-{id}")).spawn(move || {
                let mut reader = BufReader::new(pipe);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let text = clean_line(decode(&buf).trim_end_matches(['\n', '\r']));
                            if text.trim().is_empty() {
                                continue;
                            }
                            let text = if is_err { format!("（stderr）{text}") } else { text };
                            if tx.send(Msg::JobLine(id, text)).is_err() {
                                break;
                            }
                        }
                    }
                }
            }) {
                readers.push(handle);
            }
        }
        let tx = self.me.clone();
        let _ = std::thread::Builder::new().name(format!("stack-wait-{id}")).spawn(move || {
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1);
            for r in readers {
                let _ = r.join();
            }
            let _ = tx.send(Msg::JobDone(id, code));
        });
        self.job_line(format!("{label}（进程 {}，输出也写到 {}）", entry::RUNNER_FULL, log_path.display()));
        self.send(UiEvent::JobStarted { id, kind });
        {
            let mut s = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            s.active_job = Some(kind);
            s.census_noted = false;
        }
        self.job = Some(Job { id, kind, started: Instant::now(), lines: Vec::new(), log, repause_after, fresh, dbs });
        self.wake_poll();
    }

    fn job_done(&mut self, id: u64, code: i32) {
        if self.job.as_ref().map(|j| j.id) != Some(id) {
            return;
        }
        let Some(job) = self.job.take() else { return };
        {
            let mut s = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            s.active_job = None;
            s.census_noted = false;
        }
        let secs = job.started.elapsed().as_secs_f64();
        let last = job.lines.iter().rev().find(|l| !l.trim().is_empty() && !l.starts_with("（stderr）")).cloned().unwrap_or_default();
        if job.kind == JobKind::RebuildRooms {
            let message = if last.is_empty() { if code == 0 { "房间模型初始化结束".into() } else { "房间模型初始化失败".into() } } else { last };
            self.job_line(format!("重新初始化房间模型结束：退出码 {code}，用时 {secs:.1} 秒"));
            self.send(UiEvent::JobFinished { id, kind: job.kind, exit_code: code, message });
            self.wake_poll();
            return;
        }
        self.job_line(format!("stack {} 结束：退出码 {code}，用时 {secs:.1} 秒", job.kind.label()));
        match job.kind {
            JobKind::Up | JobKind::Start(_) | JobKind::Restart(_) => {
                if job.fresh && self.pending_initial_pause {
                    self.job_line("全新部署：还没等到库版本记录，面板接着等，写上就关增量同步");
                }
            }
            JobKind::Down if code == 6 => {
                let reasons: Vec<String> = job.lines.iter().filter(|l| l.contains("正在") || l.contains("排着") || l.contains("没写进")).map(|l| l.trim().trim_start_matches(['·', '-', ' ']).to_string()).take(4).collect();
                self.send(UiEvent::DownBusy { reasons: if reasons.is_empty() { vec![last.clone()] } else { reasons } });
            }
            JobKind::Doctor => {
                let problems = doctor_problems_from_lines(&job.lines);
                let notes = job.lines.iter().filter(|l| l.trim_start().starts_with('·')).map(|l| l.trim().trim_start_matches('·').trim().to_string()).collect();
                self.send(UiEvent::Doctor(DoctorReport { can_start: code == 0, problems, notes }));
            }
            JobKind::Init => {
                if job.repause_after {
                    match self.queue_switch(false) {
                        Ok(()) => self.job_line("生成结束：队列暂停回去，增量同步仍是关"),
                        Err(e) => self.notice(NoticeKind::Error, "增量同步没关回去", format!("{e:#}；请手动把「增量同步」关掉")),
                    }
                }
                let list = job.dbs.iter().map(|d| d.to_string()).collect::<Vec<_>>().join("、");
                if code == 0 {
                    self.notice(NoticeKind::Success, "生成模型完成", format!("库 {list}，用时 {secs:.0} 秒"));
                }
                self.shared.inner.lock().unwrap_or_else(|e| e.into_inner()).dbnums_until = Instant::now() + Duration::from_secs(600);
                self.shared.trigger_dbnums(true);
            }
            _ => {}
        }
        let message = if code == 0 { format!("{}，用时 {secs:.0} 秒", job.kind.label()) } else { last };
        self.send(UiEvent::JobFinished { id, kind: job.kind, exit_code: code, message });
        self.wake_poll();
    }
}

// ───────── 自检解析 ─────────

fn doctor_field_for(what: &str, checked: &str, next: &str) -> String {
    let all = format!("{what}\n{checked}\n{next}");
    if checked.contains("[guard] min_commit_free_gb") {
        "guard.min_commit_free_gb".into()
    } else if all.contains("[project] e3d_root") || all.contains("E3D 工程根目录") {
        "project.e3d_root".into()
    } else if all.contains("[project] dir") {
        "project.dir".into()
    } else if all.contains("[project] code") || all.contains("项目编码") {
        "project.code".into()
    } else if all.contains("[project] mdb") {
        "project.mdb".into()
    } else if all.contains("[project] e3d_version") || all.contains("e3d_version") || all.contains("E3D 版本") {
        "project.e3d_version".into()
    } else if all.contains("[project] name") || all.contains("工程根目录下没有这个项目") || all.contains("项目文件夹") {
        "project.name".into()
    } else {
        String::new()
    }
}

fn doctor_problems_from_lines(lines: &[String]) -> Vec<DoctorProblem> {
    let mut problems = Vec::new();
    let mut cur: Option<DoctorProblem> = None;
    let flush = |problems: &mut Vec<DoctorProblem>, cur: &mut Option<DoctorProblem>| {
        if let Some(mut p) = cur.take() {
            if p.next.is_empty() {
                p.next = "照上面的说明改好，再「保存并检查」".into();
            }
            if p.field.is_empty() {
                p.field = doctor_field_for(&p.what, &p.checked, &p.next);
            }
            problems.push(p);
        }
    };
    for raw in lines {
        let t = raw.trim();
        if let Some(rest) = t.strip_prefix('✗') {
            flush(&mut problems, &mut cur);
            if rest.trim().ends_with("处要处理。") { continue; }
            cur = Some(DoctorProblem {
                what: rest.trim().to_string(),
                checked: String::new(),
                result: String::new(),
                next: String::new(),
                field: String::new(),
            });
        } else if let Some(p) = cur.as_mut() {
            if let Some(rest) = t.strip_prefix("查的是：") {
                p.checked = rest.trim().to_string();
            } else if let Some(rest) = t.strip_prefix("结果：") {
                p.result = rest.trim().to_string();
            } else if let Some(rest) = t.strip_prefix("下一步：") {
                p.next = rest.trim().to_string();
            }
        }
    }
    flush(&mut problems, &mut cur);
    problems
}

/// 端口上在听的进程就是 stack 记下的那个（数据库、后端、rs-server 自己听端口）。
/// 往库里写、按账号读库之前都先核对：别的会话的服务占着同一个端口时，绝不去碰它。
fn ours_on_port(root: &Path, cfg: &StackToml, svc: Svc) -> anyhow::Result<()> {
    let port = cfg.ports[svc.index()];
    let recorded = read_state(root).get(NAMES[svc.index()]).map(|r| r.pid).unwrap_or(0);
    match winsys::listening_port_owners().get(&port).copied() {
        Some(pid) if pid == recorded && recorded != 0 => Ok(()),
        Some(pid) => anyhow::bail!("端口 {port} 上在听的是进程 {pid}，不是这套 stack 起的{}（记录里是 {recorded}），不去碰它", svc.title()),
        None => anyhow::bail!("端口 {port} 上没有进程在听"),
    }
}

fn parse_backend_time(obj: &Json, keys: &[&str]) -> Option<SystemTime> {
    for k in keys {
        let val = obj.get(k);
        if let Some(s) = val.str()
            && let Some(t) = parse_iso(s)
        {
            return Some(t);
        }
        if let Some(n) = val.u64() {
            // 大于 1e12 按毫秒算，否则按秒算
            let secs = if n >= 1_000_000_000_000 { n / 1000 } else { n };
            if secs > 946_684_800 {
                return Some(std::time::UNIX_EPOCH + Duration::from_secs(secs));
            }
        }
    }
    None
}

/// 查询参数值的百分号编码：保留 `A-Za-z0-9-_.~`，其余字节写成 `%XX`。
fn encode_query_val(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 近 24 小时的数据任务（「最近完成」用）：一页 160 条、按入队时刻新的在前；后面还有、本页最老一条又还在
/// 24 小时内就往前翻，至多 4 页，再早的不算（很忙的现场件数会偏少）。
/// 任何一页超时、非 200，或轮询已经停了，都回 None：调用方留着上一轮完整列表，不用半截替换。
fn recent_task_pages(port: u16, stop: &AtomicBool) -> Option<Vec<Json>> {
    let day_ago = SystemTime::now() - Duration::from_secs(24 * 3600);
    let mut list = Vec::new();
    let mut before = String::new();
    for _page in 0..4 {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let mut path = "/api/v1/tasks?kind=data_batch&limit=160".to_string();
        if !before.is_empty() {
            path += &format!("&before={}", encode_query_val(&before));
        }
        let Some(j) = http::get(port, &path, Duration::from_secs(4)).ok().filter(|r| r.ok()).and_then(|r| r.json()) else {
            return None;
        };
        let tasks = if j.arr().is_empty() { j.get("tasks").arr() } else { j.arr() };
        let oldest = tasks.last().map(|t| t.get("created_at").text()).unwrap_or_default();
        list.extend(tasks.iter().cloned());
        if !j.get("has_more").bool().unwrap_or(false) || !parse_iso(&oldest).is_some_and(|t| t > day_ago) {
            break;
        }
        before = oldest;
    }
    Some(list)
}

/// 失败账。先读合并了 `queue_stall` 的 `/api/v1/error-log`（上限 200）；老后端没有这条（非 200，常见 404）
/// 再退回 `/api/v1/batch-failures?limit=200`。超时或连不上回 None，调用方留着上一轮。
fn fetch_failure_log(port: u16) -> Option<Json> {
    match http::get(port, "/api/v1/error-log?limit=200", Duration::from_secs(4)) {
        Ok(r) if r.ok() => r.json(),
        Ok(_) => http::get(port, "/api/v1/batch-failures?limit=200", Duration::from_secs(4)).ok().filter(|r| r.ok()).and_then(|r| r.json()),
        Err(_) => None,
    }
}

/// 队列里正在跑的任务号（没有任务号的行不算）。
fn running_task_ids(rows: &[Json]) -> Vec<String> {
    rows.iter()
        .filter(|r| matches!(r.get("state").str(), Some("running")))
        .map(|r| r.get("task_id").text())
        .filter(|id| !id.is_empty())
        .collect()
}

fn is_expected_wait_stall_reason(code: &str) -> bool {
    matches!(
        code,
        "queue_paused" | "held_until_real_trigger" | "auto_work_not_armed" | "data_incremental_disabled"
    )
}

fn translate_stall_reason(code: &str) -> Cow<'_, str> {
    match code {
        "worker_not_alive" => Cow::Borrowed("后台工作线程已停止"),
        "dispatcher_not_claiming_eligible_row" => Cow::Borrowed("可运行任务未被派发"),
        "queue_paused" => Cow::Borrowed("增量同步已暂停"),
        "held_until_real_trigger" => Cow::Borrowed("挂起等待变更触发"),
        "auto_work_not_armed" => Cow::Borrowed("自动同步未启用"),
        "data_incremental_disabled" => Cow::Borrowed("数据增量已关闭"),
        other => match other.strip_prefix("blocked_by_phase:") {
            Some("meta") => Cow::Borrowed("前置阶段（元数据库）阻塞且无任务在跑"),
            Some("system") => Cow::Borrowed("前置阶段（系统库）阻塞且无任务在跑"),
            Some("catalogue") => Cow::Borrowed("前置阶段（目录库）阻塞且无任务在跑"),
            Some("design") => Cow::Borrowed("前置阶段（设计库）阻塞且无任务在跑"),
            Some("manifest") => Cow::Borrowed("前置阶段（清单）阻塞且无任务在跑"),
            Some(phase) => Cow::Owned(format!("前置阶段（{phase}）阻塞且无任务在跑")),
            None => Cow::Borrowed(other),
        },
    }
}

/// 近 24 小时的失败。`error-log` 连 `batch_park` 和 `queue_stall` 一起给：`batch_park` 跟在某次失败后面，不另算一次；
/// `queue_stall` 跳过仅含预期等待原因码的历史记录，同一库只保留最新一条真实停滞并标「队列停滞」。
/// 库停没停自动重跑看那次失败自己的 `park_cause`。没有 `event` 的老记录照算。
/// 失败带上记录的 `id`（Hex 排查按它打开那一条）；队列停滞不是哪一次解析失败，不带。
fn failure_rows(records: &[Json], now: SystemTime) -> Vec<FailureRow> {
    let day = Duration::from_secs(24 * 3600);
    let mut rows: Vec<(bool, FailureRow)> = Vec::new();
    for r in records {
        if !matches!(r.get("event").str(), None | Some("" | "batch_failure" | "queue_stall")) {
            continue;
        }
        let stall = r.get("event").str() == Some("queue_stall");
        let reasons: Vec<&str> = if stall {
            r.get("reasons").arr().iter().filter_map(|v| v.str()).filter(|s| !s.is_empty()).collect()
        } else {
            Vec::new()
        };
        if stall && !reasons.is_empty() && reasons.iter().all(|code| is_expected_wait_stall_reason(code)) {
            continue;
        }
        let at = parse_backend_time(r, &["at", "timestamp", "time"]).unwrap_or(now);
        if now.duration_since(at).unwrap_or_default() >= day {
            continue;
        }
        let reason = if stall {
            [r.get("message"), r.get("reason"), r.get("detail"), r.get("summary")]
                .iter()
                .map(|v| v.text())
                .find(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    let translated: Vec<Cow<'_, str>> = reasons
                        .iter()
                        .copied()
                        .filter(|code| !is_expected_wait_stall_reason(code))
                        .map(translate_stall_reason)
                        .collect();
                    if translated.is_empty() {
                        "队列停滞".into()
                    } else {
                        translated.join("；")
                    }
                })
        } else {
            [r.get("message"), r.get("error"), r.get("reason")]
                .iter()
                .map(|v| v.text())
                .find(|s| !s.is_empty())
                .unwrap_or_else(|| "后端没有给出原因".into())
        };
        let parked = !stall && r.get("park_cause").str().is_some_and(|c| !c.is_empty());
        let message = if stall {
            if reason.contains("队列停滞") { reason } else { format!("队列停滞：{reason}") }
        } else if parked {
            format!("已停自动重跑：{reason}")
        } else {
            reason
        };
        rows.push((
            stall,
            FailureRow {
                at,
                dbnum: r.get("dbnum").u64().unwrap_or(0) as u32,
                message,
                id: if stall { None } else { r.get("id").str().filter(|s| !s.is_empty()).map(str::to_string) },
            },
        ));
    }

    let mut latest_stall_idx: HashMap<u32, (usize, SystemTime)> = HashMap::new();
    for (idx, (stall, row)) in rows.iter().enumerate() {
        if !*stall {
            continue;
        }
        latest_stall_idx
            .entry(row.dbnum)
            .and_modify(|best| {
                if row.at > best.1 {
                    *best = (idx, row.at);
                }
            })
            .or_insert((idx, row.at));
    }

    rows.into_iter()
        .enumerate()
        .filter(|(idx, (stall, row))| !*stall || latest_stall_idx.get(&row.dbnum).is_some_and(|(best_idx, _)| best_idx == idx))
        .map(|(_, (_, row))| row)
        .collect()
}

// ───────────────────────── 独立轮询与库列表采集线程 ─────────────────────────

/// 只认元数据正文，不把代理的 HTML 首页、空对象或别的数据库实例当成服务就绪。
fn rs_metadata_version(body: &str, database_port: u16) -> Result<String, &'static str> {
    let meta = Json::parse(body).map_err(|_| "元数据应答不是 JSON 对象")?;
    let version = meta.get("version").str().map(str::trim).filter(|v| !v.is_empty()).ok_or("元数据缺少有效版本号")?;
    // 部分旧版不报告数据库地址；报告了就必须与 stack 的数据库端口吻合。
    let address = meta.at(&["database", "address"]);
    if !address.is_null() {
        let addr = address.str().map(str::trim).filter(|a| !a.is_empty()).ok_or("元数据的数据库地址无效")?;
        if !addr.trim_end_matches('/').ends_with(&format!(":{database_port}")) {
            return Err("元数据对应的不是本套数据库端口");
        }
    }
    Ok(version.to_owned())
}

fn check_health(cfg: &StackToml, web_version: &str, svc: Svc) -> Health {
    let port = cfg.ports[svc.index()];
    let fail = |reason: String| Health { ok: false, version: String::new(), reason, json: None };
    match svc {
        Svc::Database => match http::request_to("GET", cfg.database_probe_host(), port, "/version", None, &[], Duration::from_millis(2000)) {
            Ok(r) if r.ok() && r.body.contains("2.1.") => Health { ok: true, version: r.body.trim().to_string(), reason: String::new(), json: None },
            Ok(r) => fail(format!("/version 回 HTTP {}：{}", r.status, r.body.trim().chars().take(80).collect::<String>())),
            Err(e) => fail(format!("没有应答（{e:#}）")),
        },
        Svc::Backend => match http::get(port, "/api/v1/health", Duration::from_secs(5)) {
            Ok(r) => match r.json() {
                Some(j) => {
                    let setup = j.get("mode").str() == Some("setup");
                    let connected = j.at(&["sul_db", "connected"]).bool() == Some(true);
                    let version = j.get("version").text();
                    if setup || connected {
                        Health { ok: true, version, reason: String::new(), json: Some(j) }
                    } else {
                        Health { ok: false, version, reason: "后端有应答，但还没连上数据库".into(), json: Some(j) }
                    }
                }
                None => fail(format!("应答不是健康检查的格式（HTTP {}）", r.status)),
            },
            Err(e) => fail(format!("没有应答（{e:#}）")),
        },
        Svc::RsServer => match http::get(port, "/api/metadata/meta", Duration::from_secs(3)) {
            Ok(r) if r.ok() => match rs_metadata_version(&r.body, cfg.ports[Svc::Database.index()]) {
                Ok(v) => Health { ok: true, version: format!("rs-server {v}"), reason: String::new(), json: None },
                Err(problem) => fail(problem.to_string()),
            },
            Ok(r) => fail(format!("/api/metadata/meta 回 HTTP {}", r.status)),
            Err(e) => fail(format!("没有应答（{e:#}）")),
        },
        // 前端开发服务器（Vite）只在 Accept 含 text/html 或 */* 时回首页，只要 JSON 就回 404。
        Svc::Frontend => {
            let t0 = Instant::now();
            match http::request_with("GET", port, "/", None, &[("Accept", "text/html".into())], Duration::from_secs(3)) {
                Ok(r) if r.ok() && r.body.contains("id=\"app\"") => {
                    // 合计按 5 秒算（和后端检查同一上限）：转发的健康检查用首页剩下的时间，至少 2 秒。
                    let left = Duration::from_secs(5).saturating_sub(t0.elapsed()).max(Duration::from_secs(2));
                    match forwarded_backend_problem(cfg, port, left) {
                        Some(reason) => fail(reason),
                        None => {
                            let kind = if cfg.frontend_dev { "开发服务器" } else { "nginx" };
                            Health { ok: true, version: format!("plant3d-web {web_version}（{kind}）"), reason: String::new(), json: None }
                        }
                    }
                }
                Ok(r) if r.ok() => fail("应答不是前端首页（里面没有 id=\"app\"）".into()),
                Ok(r) => fail(format!("首页回 HTTP {}", r.status)),
                Err(e) => fail(format!("没有应答（{e:#}）")),
            }
        }
    }
}

/// 后端回了健康检查的格式、只是没连上数据库：[`check_health`] 里带着 JSON 却没通过的只有这一种。
fn backend_db_down(svc: Svc, health: &Health) -> bool {
    svc == Svc::Backend && !health.ok && health.json.is_some()
}

/// 和 stack.ps1 status 一样：经前端转发问一次后端健康检查，确认接口请求转给的是本套的后端。
/// 路径也照它：开发服务器是 /gm/api/v1/health，nginx 是 /api/v1/health；配置向导模式（setup）不核端口。没问题回 None。
fn forwarded_backend_problem(cfg: &StackToml, port: u16, timeout: Duration) -> Option<String> {
    let path = if cfg.frontend_dev { "/gm/api/v1/health" } else { "/api/v1/health" };
    let r = match http::get(port, path, timeout) {
        Ok(r) => r,
        Err(e) => return Some(format!("首页有了，但经前端转发的后端健康检查没通（{e:#}）")),
    };
    let Some(j) = r.json() else {
        return Some(format!("首页有了，但经前端转发的后端健康检查没有拿到正常应答（HTTP {}）。多半是后端没在跑", r.status));
    };
    let backend = cfg.ports[Svc::Backend.index()];
    let bind = j.at(&["http", "bind_addr"]).text();
    if j.get("mode").str() != Some("setup") && !bind.ends_with(&format!(":{backend}")) {
        return Some(format!("前端把接口请求转给了别的后端（那一个监听「{bind}」），不是本套的 {backend}"));
    }
    None
}

/// 和 stack.ps1 status 取法一致：都在 [frontend] root 下读，nginx 读 version.json，开发服务器读 package.json。
/// 没写 root 就不读：空路径再拼文件名会按进程当前目录去找。
fn frontend_version(cfg: &StackToml) -> String {
    if cfg.frontend_root.as_os_str().is_empty() {
        return String::new();
    }
    let file = cfg.frontend_root.join(if cfg.frontend_dev { "package.json" } else { "version.json" });
    std::fs::read_to_string(file).ok().and_then(|t| Json::parse(&t).ok()).map(|j| j.get("version").text()).unwrap_or_default()
}

fn checked_text(cfg: &StackToml, svc: Svc, port: u16) -> String {
    match svc {
        Svc::Database => format!("GET http://{}:{port}/version 要回 2.1.x 的版本号", cfg.database_probe_host()),
        Svc::Backend => format!("GET http://127.0.0.1:{port}/api/v1/health 要有应答，并且已经连上数据库"),
        Svc::RsServer => format!("GET http://127.0.0.1:{port}/api/metadata/meta 要有有效版本；若报告数据库地址，其端口应属于本套"),
        Svc::Frontend => format!("GET http://127.0.0.1:{port}/ 要回 plant3d-web 首页，并且经它转发的 /api/v1/health 来自本套的后端"),
    }
}

struct Poller {
    shared: Arc<SharedPollState>,
    ui: async_channel::Sender<UiEvent>,
    cmd_tx: Sender<Msg>,
    cpu_prev: HashMap<u32, (Instant, u64)>,
    last_jobs: Instant,
    last_dbnums: Instant,
    backend_ok: bool,
    caught_up: bool,
}

impl Poller {
    fn new(shared: Arc<SharedPollState>, ui: async_channel::Sender<UiEvent>, cmd_tx: Sender<Msg>) -> Self {
        let past = Instant::now() - Duration::from_secs(60);
        Self {
            shared,
            ui,
            cmd_tx,
            cpu_prev: HashMap::new(),
            last_jobs: past,
            last_dbnums: past,
            backend_ok: false,
            caught_up: false,
        }
    }

    fn send(&self, ev: UiEvent) {
        if !self.shared.stop.load(Ordering::Relaxed) {
            let _ = self.ui.try_send(ev);
        }
    }

    fn poll_once(&mut self) {
        let t0 = Instant::now();
        let cfg = parse_stack_toml(&self.shared.cfg_path);
        let default_cfg = parse_stack_toml(&self.shared.root.join("stack.default.toml"));
        let project_defaults = default_cfg.present.then_some(default_cfg.project);
        let (active_job, jobs_stale, dbnums_until) = {
            let mut s = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            s.cfg = cfg.clone();
            (s.active_job, s.jobs_stale, s.dbnums_until)
        };
        let web_version = frontend_version(&cfg);
        let state = read_state(&self.shared.root);
        let owners = winsys::listening_port_owners();
        let cores = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(1);

        // 并行问四个服务的健康检查（最慢不超过 5 秒）
        let mut healths: [Option<Health>; 4] = [None, None, None, None];
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for svc in Svc::ALL {
                let i = svc.index();
                let port = cfg.ports[i];
                let external_db = svc == Svc::Database && cfg.enabled[0] && cfg.is_external_db();
                let want = (cfg.enabled[i] && owners.contains_key(&port)) || external_db;
                if want {
                    let cfg_ref = &cfg;
                    let wv = web_version.as_str();
                    handles.push((i, scope.spawn(move || check_health(cfg_ref, wv, svc))));
                }
            }
            for (i, h) in handles {
                healths[i] = h.join().ok();
            }
        });
        if self.shared.stop.load(Ordering::Relaxed) {
            return;
        }

        let mut services = Vec::with_capacity(4);
        let mut per_svc: [Option<ProcMetric>; 4] = [None; 4];
        let mut backend_json: Option<Json> = None;
        for svc in Svc::ALL {
            let i = svc.index();
            let name = NAMES[i];
            let port = cfg.ports[i];
            let enabled = cfg.enabled[i];
            let rec = state.get(name).cloned();
            let sample = rec.as_ref().and_then(sample_for_rec);
            let listener = owners.get(&port).copied();
            let health = healths[i].take().unwrap_or_else(|| Health {
                ok: false,
                version: String::new(),
                reason: "端口上没有进程在听".into(),
                json: None,
            });
            if svc == Svc::Backend {
                backend_json = health.json.clone();
            }
            let external_db = svc == Svc::Database && cfg.is_external_db();
            let pid = if !external_db && sample.is_some() { rec.as_ref().map(|r| r.pid).unwrap_or(0) } else { 0 };
            let (state_v, reason_code, reason, next) = if !enabled {
                (SvcState::Disabled, ReasonCode::None, String::new(), String::new())
            } else if external_db {
                if health.ok {
                    (SvcState::Ok, ReasonCode::None, String::new(), String::new())
                } else {
                    (
                        SvcState::Bad,
                        ReasonCode::HealthFailed,
                        format!("远端数据库 {}:{} 不可达：{}", cfg.database_probe_host(), port, health.reason),
                        "检查远端数据库服务、端口和网络防火墙".into(),
                    )
                }
            } else {
                // nginx 由工作进程听端口，进程号和 stack 记下的主进程不一样，只核对另外三个
                let foreign = svc != Svc::Frontend && rec.as_ref().zip(listener).is_some_and(|(r, owner)| owner != r.pid);
                match (&rec, sample, health.ok) {
                    (Some(r), Some(_), _) if foreign => (
                        SvcState::Bad,
                        ReasonCode::PortTaken,
                        format!("端口 {port} 上在听的是进程 {}，不是 stack 记下的 {}", listener.unwrap_or(0), r.pid),
                        "核对是不是别的程序占了这个端口；是的话全部停止，改 stack.toml 里的端口再起".into(),
                    ),
                    (Some(_), Some(_), true) => (SvcState::Ok, ReasonCode::None, String::new(), String::new()),
                    (Some(r), None, _) => (
                        SvcState::Bad,
                        ReasonCode::NotRunning,
                        format!("stack 记下的那个进程（进程号 {}）已经不在了", r.pid),
                        "一键启动：stack up 只把没起的补起来，别的服务不动".into(),
                    ),
                    (Some(_), Some(_), false) if backend_db_down(svc, &health) => (
                        SvcState::Bad,
                        ReasonCode::DbDisconnected,
                        format!("进程在，但检查没通过：{}", health.reason),
                        "先看数据库那一格；库连上后后端自己恢复，排着的任务等库连接恢复、稳定后按原顺序开工".into(),
                    ),
                    (Some(_), Some(_), false) => (SvcState::Bad, ReasonCode::HealthFailed, format!("进程在，但检查没通过：{}", health.reason), "如果是刚起来，过一会儿再看；一直不好就全部停止再一键启动".into()),
                    (None, _, _) if listener.is_some() => (
                        SvcState::Bad,
                        ReasonCode::PortTaken,
                        format!("端口 {port} 被进程 {} 占着，不是 stack 起的", listener.unwrap_or(0)),
                        "核对是不是别的程序占了这个端口；是的话改 stack.toml 里的端口".into(),
                    ),
                    (None, _, _) if svc == Svc::RsServer && self.backend_ok && !self.caught_up => (
                        SvcState::Waiting,
                        ReasonCode::WaitingStorageVersion,
                        "后端的库版本记录还没写上，stack 先不起 rs-server".into(),
                        "等后端写上库版本记录（全新库起好十来秒；先生成过一个库也会写），再一键启动把它补起来".into(),
                    ),
                    _ => (SvcState::Stopped, ReasonCode::None, String::new(), String::new()),
                }
            };
            if let (Some(s), true) = (sample, pid != 0) {
                let now = Instant::now();
                let cpu = match self.cpu_prev.insert(pid, (now, s.cpu_100ns)) {
                    Some((t, prev)) if now > t => {
                        let wall = now.duration_since(t).as_secs_f64() * 1e7 * cores as f64;
                        (s.cpu_100ns.saturating_sub(prev) as f64 / wall * 100.0).clamp(0.0, 100.0)
                    }
                    _ => 0.0,
                };
                per_svc[i] = Some(ProcMetric { cpu_pct: cpu, mem_gb: s.working_set.max(s.private_bytes) as f64 / 1073741824.0 });
            }
            services.push(ServiceSnap {
                svc,
                enabled,
                state: state_v,
                reason_code,
                reason,
                checked: checked_text(&cfg, svc, port),
                next,
                port,
                pid,
                ours: pid != 0,
                started_at: sample.and_then(|s| s.created),
                version: health.version,
                log: rec.map(|r| r.log).unwrap_or_default(),
            });
        }

        let backend_up = services[Svc::Backend.index()].state == SvcState::Ok;
        // 后端有应答、只是连不上数据库（Spec 043）：队列照常取，排着的行报「等库连接」；别的仍只认 `backend_up`。
        let backend_answering = backend_up || services[Svc::Backend.index()].reason_code == ReasonCode::DbDisconnected;
        let generating = active_job == Some(JobKind::Init);
        let census_only = |j: &Json| {
            let d = j.get("degraded_sections").arr();
            !d.is_empty() && d.iter().all(|v| v.text() == "dbnum_consistency")
        };
        let quiet = generating && backend_json.as_ref().is_some_and(census_only);
        if quiet {
            let need_note = {
                let mut s = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
                if !s.census_noted {
                    s.census_noted = true;
                    true
                } else {
                    false
                }
            };
            if need_note {
                self.send(UiEvent::LogLines(vec![LogLine {
                    time: winsys::local_time_hms().into(),
                    source: LogSource::Job,
                    level: crate::events::LogLevel::Info,
                    text: "生成期间后端健康接口的按库统计（dbnum_consistency）没在限时内算完：库在忙，面板这段时间不把它当降级".into(),
                }]));
            }
        }
        let room = backend_json.as_ref().map(crate::json::RoomSnap::from_health).unwrap_or_default();
        let backend = backend_json.as_ref().filter(|_| backend_up).map(|j| {
            let mut health = BackendHealth {
                #[cfg(feature = "remote")]
                resources: crate::json::runtime_resources(j),
                status: if quiet { "ok".into() } else { j.get("status").text() },
                degraded_sections: if quiet { Vec::new() } else { j.get("degraded_sections").arr().iter().map(|v| v.text()).collect() },
                mdb_closure_status: j.at(&["mdb_closure", "status"]).str().unwrap_or("ok").to_string(),
                worker_alive: j.get("worker_alive").bool().unwrap_or(false),
                worker_idle_secs: j.get("worker_idle_secs").u64().unwrap_or(0),
                requests_total: None,
                queue_paused: j.get("queue_paused").bool().unwrap_or(false),
                storage_caught_up: j.at(&["storage_version", "caught_up"]).bool().unwrap_or(false),
                ..Default::default()
            };
            room.apply(&mut health);
            // 必备数据（SYST 等）启动入库的结论：老后端没有这一格，三样都是空的。
            crate::json::EssentialSnap::from_health(j).apply(&mut health);
            health
        });
        self.backend_ok = backend_up;
        let paused = backend.as_ref().map(|b| b.queue_paused);
        self.caught_up = backend.as_ref().is_some_and(|b| b.storage_caught_up);
        {
            let mut s = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            s.backend_ok = backend_up;
            s.paused = paused;
            s.caught_up = self.caught_up;
            s.room = if backend_up { room } else { crate::json::RoomSnap::default() };
        }
        self.shared.polled.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(Msg::PollStatus { backend_ok: backend_up, paused, caught_up: self.caught_up });

        let lifecycle = active_job.filter(|k| k.is_lifecycle());
        let be_port = cfg.ports[Svc::Backend.index()];
        let fe_port = cfg.ports[Svc::Frontend.index()];
        let rs_port = cfg.ports[Svc::RsServer.index()];
        let rs_on = cfg.enabled[Svc::RsServer.index()];
        let snap = StackSnapshot {
            generated_at: SystemTime::now(),
            elapsed_ms: t0.elapsed().as_millis() as u64,
            stack_version: self.shared.stack_version.clone(),
            first_run: !cfg.present || cfg.project.name.is_empty(),
            name: if cfg.name.is_empty() { "stack".into() } else { cfg.name.clone() },
            root: cfg.root.display().to_string(),
            project: cfg.present.then(|| cfg.project.clone()),
            project_defaults,
            urls: Urls {
                frontend: format!("http://127.0.0.1:{fe_port}/"),
                backend: format!("http://127.0.0.1:{be_port}/"),
                ops: format!("http://127.0.0.1:{be_port}/ops.html"),
                rs_server: if rs_on { format!("http://127.0.0.1:{rs_port}/") } else { String::new() },
            },
            lock: match lifecycle {
                Some(k) => LockInfo { held: true, command: if k.is_stopping() { "down".into() } else { "up".into() }, pid: std::process::id(), since: String::new() },
                None => LockInfo::default(),
            },
            backend,
            backend_config_generated: self.shared.root.join("work").join("backend").join("DbOption.toml").is_file(),
            drift: Vec::new(),
            guard: cfg.guard,
            backend_exe_note: backend_json.as_ref().map(|j| j.get("version").text()).filter(|v| !v.is_empty()).map(|v| format!("{v}（离线包）")).unwrap_or_else(|| "离线包".into()),
            services,
            watchdog: None,
        };
        self.send(UiEvent::Snapshot(Box::new(snap)));

        let (commit, mem_total) = winsys::memory_status_gb();
        let (free, total) = winsys::disk_free_gb(&self.shared.root).unwrap_or((0.0, 0.0));
        let sys_root = Path::new(winsys::SYS_DISK_ROOT);
        let (sys_free, sys_total) = winsys::disk_free_gb(sys_root).unwrap_or((0.0, 0.0));
        let drive = winsys::disk_label(&self.shared.root);
        let sys_drive = winsys::disk_label(sys_root);
        self.send(UiEvent::Metrics(Box::new(MetricSample {
            at: Instant::now(),
            per_svc,
            disk: DiskInfo { drive, free_gb: free, total_gb: total },
            sys_disk: DiskInfo { drive: sys_drive, free_gb: sys_free, total_gb: sys_total },
            commit_free_gb: commit,
            mem_total_gb: mem_total,
            cores,
        })));

        if backend_answering && (jobs_stale || self.last_jobs.elapsed() >= Duration::from_secs(2)) {
            let port = cfg.ports[Svc::Backend.index()];
            if self.shared.trigger_backend_jobs(port) {
                self.shared.inner.lock().unwrap_or_else(|e| e.into_inner()).jobs_stale = false;
                self.last_jobs = Instant::now();
            }
        }
        if backend_up && Instant::now() < dbnums_until && self.last_dbnums.elapsed() >= Duration::from_secs(5) {
            self.last_dbnums = Instant::now();
            self.shared.trigger_dbnums(false);
        }
    }

}

/// 队列、失败账、任务历史。放在自己的线程上：四页任务列表最慢十来秒，不能堵 2 秒一次的主快照。
struct BackendJobsPoller {
    last_failures: Instant,
    failures: Vec<FailureRow>,
    /// 最近完成与 24 小时件数：读任务列表比队列重，隔一会儿读一次；上一轮在跑的任务不在了就马上读。
    last_recent: Instant,
    recent: (Vec<DoneRow>, Option<(u32, u32)>),
    running: Vec<String>,
    queue_since: HashMap<(u32, String), SystemTime>,
}

impl BackendJobsPoller {
    fn new() -> Self {
        let past = Instant::now() - Duration::from_secs(60);
        Self {
            last_failures: past,
            failures: Vec::new(),
            last_recent: past,
            recent: (Vec::new(), None),
            running: Vec::new(),
            queue_since: HashMap::new(),
        }
    }

    fn poll(&mut self, port: u16, ui: &async_channel::Sender<UiEvent>, stop: &AtomicBool) {
        if stop.load(Ordering::Relaxed) || ui.is_closed() {
            return;
        }
        // 超时或非 200：留着界面上的上一轮，不把偶发超时当成「队列空了」。
        let Some(q) = http::get(port, "/api/v1/queue", Duration::from_secs(4)).ok().filter(|r| r.ok()).and_then(|r| r.json()) else { return };
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let q_rows = q.get("rows").arr();
        let running = running_task_ids(q_rows);
        let ended = self.running.iter().any(|id| !running.contains(id));
        if ended || self.last_failures.elapsed() >= Duration::from_secs(10) {
            self.last_failures = Instant::now();
            if let Some(f) = fetch_failure_log(port) {
                self.failures = failure_rows(f.get("records").arr(), SystemTime::now());
            }
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let mut read = false;
        if ended || self.last_recent.elapsed() >= Duration::from_secs(30) {
            self.last_recent = Instant::now();
            if let Some(list) = recent_task_pages(port, stop) {
                let (rows, counts) = crate::json::recent_tasks(&list, SystemTime::now());
                self.recent = (rows, Some(counts));
                read = true;
            }
        }
        // 结束了却没读到任务列表（含中途超时）：留着旧名单，下一轮再读。
        if read || !ended {
            self.running = running;
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let need_tasks = q_rows.iter().any(|r| {
            matches!(r.get("state").str(), Some("running"))
                && !r.get("task_id").text().is_empty()
                && parse_backend_time(r, &["since", "started_at", "queued_at", "created_at"]).is_none()
        });
        let task_starts: HashMap<String, SystemTime> = if need_tasks {
            http::get(port, "/api/v1/tasks?state=running&limit=50", Duration::from_secs(3))
                .ok()
                .filter(|r| r.ok())
                .and_then(|r| r.json())
                .map(|j| {
                    let list = if j.arr().is_empty() { j.get("tasks").arr() } else { j.arr() };
                    list.iter()
                        .filter_map(|t| {
                            let id = t.get("task_id").text();
                            let at = parse_backend_time(t, &["started_at", "stage_started_at", "created_at"])?;
                            (!id.is_empty()).then_some((id, at))
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            HashMap::new()
        };

        let now = SystemTime::now();
        let mut seen_keys: Vec<(u32, String)> = Vec::with_capacity(q_rows.len());
        let mut held = 0;
        let active = q.at(&["node_generate_ingest", "active"]).arr();
        let blockers = q.get("blockers").arr();
        let rows = q_rows
            .iter()
            .filter_map(|r| {
                let state = match r.get("state").str().unwrap_or("") {
                    "running" => QueueState::Running,
                    "queued" => QueueState::Queued,
                    "held" => {
                        held += 1;
                        QueueState::Held
                    }
                    _ => {
                        held += 1;
                        return None;
                    }
                };
                let dbnum = r.get("dbnum").u64().unwrap_or(0) as u32;
                let task_id = r.get("task_id").text();
                let key = (dbnum, if task_id.is_empty() { format!("{:?}", state) } else { task_id.clone() });
                seen_keys.push(key.clone());
                let since = parse_backend_time(r, &["since", "started_at", "queued_at", "created_at"])
                    .or_else(|| task_starts.get(&task_id).copied())
                    .unwrap_or_else(|| *self.queue_since.entry(key).or_insert(now));
                Some(QueueRow {
                    dbnum,
                    state,
                    intent: crate::json::intent_label(r.get("intent").str().unwrap_or("")),
                    phase: r.get("phase").text(),
                    since,
                    extra: crate::json::queue_row_extra_with_blockers(r, active, blockers),
                })
            })
            .collect();
        self.queue_since.retain(|k, _| seen_keys.contains(k));
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let _ = ui.try_send(UiEvent::BackendJobs(Box::new(BackendJobs {
            at: Instant::now(),
            paused: q.get("paused").bool().unwrap_or(false),
            rows,
            held,
            failures_24h: self.failures.clone(),
            upgrade: None,
            recent: self.recent.0.clone(),
            done_24h: self.recent.1,
        })));
    }
}

fn backend_jobs_loop(shared: Arc<SharedPollState>, ui: async_channel::Sender<UiEvent>, rx: std::sync::mpsc::Receiver<JobsReq>, stop: Arc<AtomicBool>) {
    let mut poller = BackendJobsPoller::new();
    while let Ok(mut req) = rx.recv() {
        while let Ok(more) = rx.try_recv() {
            req = more;
        }
        let _clear = BusyClear(&shared.jobs_busy);
        if stop.load(Ordering::Relaxed) || ui.is_closed() {
            return;
        }
        poller.poll(req.port, &ui, &stop);
    }
}

fn poll_loop(
    shared: Arc<SharedPollState>,
    ui: async_channel::Sender<UiEvent>,
    cmd_tx: Sender<Msg>,
    wake_rx: std::sync::mpsc::Receiver<()>,
    stop: Arc<AtomicBool>,
) {
    let mut poller = Poller::new(shared.clone(), ui, cmd_tx);
    loop {
        if stop.load(Ordering::Relaxed) || poller.ui.is_closed() {
            return;
        }
        poller.poll_once();
        let every = {
            let s = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if s.active_job.is_some_and(|k| k.is_lifecycle()) { Duration::from_millis(1000) } else { Duration::from_millis(2000) }
        };
        match wake_rx.recv_timeout(every) {
            Ok(()) => {
                while wake_rx.try_recv().is_ok() {}
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn logs_loop(root: PathBuf, ui: async_channel::Sender<UiEvent>, stop: Arc<AtomicBool>) {
    let mut tailer = LogTailer::new(root);
    loop {
        if stop.load(Ordering::Relaxed) || ui.is_closed() {
            return;
        }
        let now: SharedString = winsys::local_time_hms().into();
        let lines = tailer.read_new(&read_state(&tailer.root), &now);
        if !lines.is_empty() && !stop.load(Ordering::Relaxed) {
            let _ = ui.try_send(UiEvent::LogLines(lines));
        }
        let until = Instant::now() + LOG_TAIL_EVERY;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// 读房间清单的线程。这里只接线：怎么读、读不到怎么说都在 `room_list.rs`。
///
/// 单独一条线程：等后端答完最长 20 秒，放在命令线程或轮询线程上会拖住别的命令和状态刷新。
fn rooms_loop(
    shared: Arc<SharedPollState>,
    ui: async_channel::Sender<UiEvent>,
    rx: std::sync::mpsc::Receiver<room_list::FetchReq>,
    stop: Arc<AtomicBool>,
) {
    room_list::fetch_loop(
        rx,
        &stop,
        &shared.rooms_busy,
        || shared.backend_running(),
        |read| {
            let _ = ui.try_send(UiEvent::Rooms(Box::new(read)));
            !ui.is_closed()
        },
    );
}

struct BusyClear<'a>(&'a AtomicBool);
impl Drop for BusyClear<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

fn dbnums_loop(
    shared: Arc<SharedPollState>,
    ui: async_channel::Sender<UiEvent>,
    rx: std::sync::mpsc::Receiver<DbnumsReq>,
    stop: Arc<AtomicBool>,
) {
    let mut names: HashMap<u32, Vec<String>> = HashMap::new();
    let mut names_at: Option<Instant> = None;
    while let Ok(mut req) = rx.recv() {
        while let Ok(more) = rx.try_recv() {
            req.force_names |= more.force_names;
            req.cfg = more.cfg;
        }
        let _clear = BusyClear(&shared.db_busy);
        if stop.load(Ordering::Relaxed) || ui.is_closed() {
            return;
        }
        let backend_ok = shared.inner.lock().unwrap_or_else(|e| e.into_inner()).backend_ok;
        if !backend_ok {
            continue;
        }
        let port = req.cfg.ports[Svc::Backend.index()];
        let Some(d) = http::get(port, "/api/v1/dbnums", Duration::from_secs(20)).ok().and_then(|r| r.json()) else {
            continue;
        };
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if req.force_names || names_at.is_none_or(|t| t.elapsed() > Duration::from_secs(300)) {
            if let Some(t) = http::get(port, "/api/v1/tree/roots?nouns=SITE,APPLDW", Duration::from_secs(30)).ok().and_then(|r| r.json()) {
                names.clear();
                for n in t.get("nodes").arr() {
                    let Some(db) = n.get("dbnum").u64() else { continue };
                    let name = n.get("name").text();
                    if !name.is_empty() {
                        names.entry(db as u32).or_default().push(name);
                    }
                }
                names_at = Some(Instant::now());
            }
        }
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let pieces = count_pieces(&shared.root, &req.cfg);
        let rows = d
            .get("dbnums")
            .arr()
            .iter()
            .filter(|r| {
                r.get("excluded").bool() != Some(true)
                    && r.get("not_in_project").bool() != Some(true)
                    && dbnum_in_project_dir(&r.get("file_path").text(), &req.cfg.project)
            })
            .map(|r| {
                let dbnum = r.get("dbnum").u64().unwrap_or(0) as u32;
                let db_names = names.get(&dbnum).cloned().unwrap_or_default();
                let name = match db_names.len() {
                    0 => String::new(),
                    1 | 2 => db_names.join("、"),
                    n => format!("{} 等 {n} 个", db_names[..2].join("、")),
                };
                DbnumRow {
                    dbnum,
                    initialized: r.get("initialized").bool().unwrap_or(false),
                    db_type: r.get("db_type").text(),
                    model_verdict: match r.get("model_verdict").text() {
                        value if value.is_empty() => None,
                        value => Some(value),
                    },
                    name,
                    file_size: r.get("file_size").u64().unwrap_or(0),
                    pieces: pieces.as_ref().map(|m| m.get(&dbnum).copied().unwrap_or(0)),
                }
            })
            .collect();
        if !stop.load(Ordering::Relaxed) {
            let _ = ui.try_send(UiEvent::Dbnums(rows));
        }
    }
}

/// 库文件是否位于当前项目目录内；MDB 引用的外部项目库（如 AvevaCatalogue / SCB）不在本项目目录下，后端不会为它们排初始化。
fn dbnum_in_project_dir(file_path: &str, project: &ProjectInfo) -> bool {
    let file_norm = file_path.trim().replace('/', "\\").to_ascii_lowercase();
    if file_norm.is_empty() {
        return true;
    }
    let root = project.e3d_root.trim().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    let folder = if project.dir.trim().is_empty() { project.name.trim() } else { project.dir.trim() }
        .replace('/', "\\")
        .trim_matches('\\')
        .to_ascii_lowercase();
    if root.is_empty() || folder.is_empty() {
        return true;
    }
    let prefix = format!("{root}\\{folder}\\");
    file_norm.starts_with(&prefix)
}

/// 已生成的件数：库里 `inst_relate` 按库号数（只读查询）。
fn count_pieces(root: &Path, cfg: &StackToml) -> Option<HashMap<u32, u64>> {
    if !cfg.is_external_db() {
        ours_on_port(root, cfg, Svc::Database).ok()?;
    }
    let (user, pass) = db_credentials(root)?;
    let auth = format!("Basic {}", base64(format!("{user}:{pass}").as_bytes()));
    let ns = cfg.project.code.clone();
    let db = cfg.project.name.clone();
    let r = http::request_to(
        "POST",
        cfg.database_probe_host(),
        cfg.ports[Svc::Database.index()],
        "/sql",
        Some("SELECT dbnum, count() AS n FROM inst_relate GROUP BY dbnum;"),
        &[("Authorization", auth), ("surreal-ns", ns), ("surreal-db", db), ("Content-Type", "text/plain".into())],
        Duration::from_secs(10),
    )
    .ok()?;
    let j = r.json()?;
    let first = j.arr().first()?;
    if first.get("status").str() != Some("OK") {
        return None;
    }
    Some(first.get("result").arr().iter().filter_map(|row| Some((row.get("dbnum").u64()? as u32, row.get("n").u64()?))).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn rs_metadata_rejects_html_bad_schema_and_other_database() {
        for wrong in ["<html>ok</html>", "[]", "{}", r#"{"version":"  "}"#, r#"{"version":123}"#,
            r#"{"version":"1.0","database":{"address":"ws://localhost:9000/"}}"#, r#"{"version":"1.0","database":{"address":42}}"#] {
            assert!(super::rs_metadata_version(wrong, 8000).is_err());
        }
        assert_eq!(super::rs_metadata_version(r#"{"version":"1.0","database":{"address":"ws://localhost:8000/"}}"#, 8000).unwrap(), "1.0");
        assert!(super::rs_metadata_version(r#"{"version":"0.9"}"#, 8000).is_ok());
    }
    use super::*;

    #[test]
    fn reads_the_test_stack_toml_shape() {
        let dir = std::env::temp_dir().join(format!("dash-stack-toml-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("stack.toml");
        std::fs::write(&p, "[project]\ne3d_root = \"D:/AVEVA/Projects/E3D3.1\"   # 注释\nname = \"AvevaPlantSample\"\ncode = 9001\n\n[database]\nport = 18709\n[backend]\nport = 18722\n[rs_server]\nport = 18798\n[frontend]\nkind = \"nginx\"\nport = 18700\n[listen]\nloopback_only = true\n[stack]\nname = \"aps-test\"\nroot = \".\"\n").unwrap();
        let t = parse_stack_toml(&p);
        assert_eq!(t.ports, [18709, 18722, 18798, 18700]);
        assert_eq!(t.enabled, [true, true, true, true]);
        assert_eq!(t.project.name, "AvevaPlantSample");
        assert_eq!(t.project.code, "9001");
        assert!(t.loopback_only);
        assert!(!t.frontend_dev);
        write_project(
            &p,
            &ProjectForm {
                e3d_root: "E:\\x\\proj#1".into(),
                name: "AMS \"A\"".into(),
                dir: "AMS_DIR".into(),
                code: "1516".into(),
                e3d_version: "e3d31".into(),
                mdb: "ALL".into(),
            },
        )
        .unwrap();
        let t = parse_stack_toml(&p);
        assert_eq!(t.project.e3d_root, "E:/x/proj#1");
        assert_eq!(t.project.name, "AMS \"A\"");
        assert_eq!(t.project.dir, "AMS_DIR");
        assert_eq!(t.project.code, "1516");
        assert_eq!(t.project.mdb, "ALL");
        assert!(dir.join("stack.toml.bak").is_file(), "应写备份文件");
        let leftovers = std::fs::read_dir(&dir).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp")).count();
        assert_eq!(leftovers, 0);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(base64(b"ab:c"), "YWI6Yw==");
        assert_eq!(clean_line("\u{1b}[32mok\u{1b}[0m\r"), "ok");
    }

    #[test]
    fn low_memory_is_a_single_distinct_doctor_problem() {
        let mut lines = vec!["✗ 内存余量不够开工".into(), "查的是：可提交内存 [guard] min_commit_free_gb".into(), "结果：低".into(), "下一步：核对".into(), "✗ 1 处要处理。".into()];
        let p = doctor_problems_from_lines(&lines);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].field, "guard.min_commit_free_gb");
        lines.push("✗ 端口冲突".into());
        assert_eq!(doctor_problems_from_lines(&lines).len(), 2);
    }

    #[test]
    fn doctor_problems_extract_fields_and_details() {
        let lines = vec![
            "  · 数据库程序：2.1.4".into(),
            "  ✗ E3D 工程根目录不在".into(),
            "      查的是：配置 [project] e3d_root 指的目录在不在".into(),
            "      结果：没有这个目录：D:\\missing".into(),
            "      下一步：核对路径".into(),
            "  ✗ 工程根目录下没有这个项目".into(),
            "      查的是：配置 [project] name 在工程根目录下有没有同名文件夹".into(),
        ];
        let probs = doctor_problems_from_lines(&lines);
        assert_eq!(probs.len(), 2);
        assert_eq!(probs[0].field, "project.e3d_root");
        assert_eq!(probs[0].result, "没有这个目录：D:\\missing");
        assert_eq!(probs[0].next, "核对路径");
        assert_eq!(probs[1].field, "project.name");
    }

    #[test]
    fn dbnum_in_project_dir_filters_external_mdb_libraries() {
        let proj = ProjectInfo {
            e3d_root: "D:/AVEVA/Projects/E3D3.1".into(),
            name: "AvevaMarineSample".into(),
            dir: String::new(),
            code: "1516".into(),
            e3d_version: "e3d31".into(),
            mdb: "ALL".into(),
        };
        assert!(dbnum_in_project_dir(
            r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7997_0001",
            &proj
        ));
        assert!(!dbnum_in_project_dir(
            r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000\acp7009_0001",
            &proj
        ));
        assert!(!dbnum_in_project_dir(
            r"D:\AVEVA\Projects\E3D3.1\SCB\scb000\scb6003_0001",
            &proj
        ));
        // 缺省无 file_path 时放行，兼容轻量或模拟载荷
        assert!(dbnum_in_project_dir("", &proj));
    }

    #[test]
    fn running_task_ids_skip_waiting_rows_and_rows_without_ids() {
        let j = Json::parse(r#"{"rows":[{"state":"running","task_id":"db-1"},{"state":"queued","task_id":"db-2"},{"state":"running","task_id":""},{"state":"held"}]}"#).unwrap();
        assert_eq!(running_task_ids(j.get("rows").arr()), vec!["db-1".to_string()]);
    }

    #[test]
    fn a_failure_and_its_park_record_count_once() {
        let j = Json::parse(
            r#"{"records":[
                {"event":"batch_park","at":"2026-11-20T16:20:32+08:00","dbnum":7997,"cause":"data_batch","last_reason":"库连接断了"},
                {"event":"batch_failure","at":"2026-11-20T16:19:34+08:00","dbnum":7997,"park_cause":"data_batch","reason":"库连接断了"},
                {"event":"batch_failure","at":"2026-11-20T16:10:00+08:00","dbnum":8000,"park_cause":null,"reason":"根 23736/1 网格为空"},
                {"at":"2026-11-20T16:00:00+08:00","dbnum":7334,"error":"老记录没有 event"},
                {"event":"batch_failure","at":"2026-11-19T16:00:00+08:00","dbnum":8001,"reason":"超过 24 小时"}
            ]}"#,
        )
        .unwrap();
        let now = parse_backend_time(&Json::parse(r#"{"at":"2026-11-20T17:00:00+08:00"}"#).unwrap(), &["at"]).unwrap();
        let rows = failure_rows(j.get("records").arr(), now);
        assert_eq!(rows.iter().map(|r| r.dbnum).collect::<Vec<_>>(), vec![7997, 8000, 7334]);
        assert_eq!(rows.iter().map(|r| r.message.as_str()).collect::<Vec<_>>(), vec!["已停自动重跑：库连接断了", "根 23736/1 网格为空", "老记录没有 event"]);
    }

    #[test]
    fn queue_stall_counts_as_a_failure_and_park_does_not() {
        let j = Json::parse(
            r#"{"records":[
                {"event":"queue_stall","at":"2026-11-20T16:30:00+08:00","dbnum":30999,"message":"worker 卡住"},
                {"event":"queue_stall","at":"2026-11-20T16:25:00+08:00","dbnum":8191,"reason":"队列停滞超过 10 分钟"},
                {"event":"queue_stall","at":"2026-11-20T16:20:00+08:00","dbnum":1112,"detail":"看门狗"},
                {"event":"batch_park","at":"2026-11-20T16:19:00+08:00","dbnum":7997,"reason":"不算"},
                {"event":"batch_failure","at":"2026-11-20T16:10:00+08:00","dbnum":8000,"reason":"根失败"}
            ]}"#,
        )
        .unwrap();
        let now = parse_backend_time(&Json::parse(r#"{"at":"2026-11-20T17:00:00+08:00"}"#).unwrap(), &["at"]).unwrap();
        let rows = failure_rows(j.get("records").arr(), now);
        assert_eq!(rows.iter().map(|r| r.dbnum).collect::<Vec<_>>(), vec![30999, 8191, 1112, 8000]);
        assert_eq!(
            rows.iter().map(|r| r.message.as_str()).collect::<Vec<_>>(),
            vec!["队列停滞：worker 卡住", "队列停滞超过 10 分钟", "队列停滞：看门狗", "根失败"]
        );
    }

    #[test]
    fn failure_rows_carry_the_record_id_and_queue_stall_rows_do_not() {
        let j = Json::parse(
            r#"{"records":[
                {"event":"queue_stall","at":"2026-11-20T16:30:00+08:00","dbnum":30999,"message":"worker 卡住","id":"qs-1"},
                {"event":"batch_failure","at":"2026-11-20T16:19:34+08:00","dbnum":5100,"reason":"extent 1 page 47 is page type 4294967295","id":"bf-20261120T161934.123-5100-1"},
                {"event":"batch_failure","at":"2026-11-20T16:10:00+08:00","dbnum":8000,"reason":"根失败","id":""},
                {"at":"2026-11-20T16:00:00+08:00","dbnum":7334,"error":"老记录没有 id"}
            ]}"#,
        )
        .unwrap();
        let now = parse_backend_time(&Json::parse(r#"{"at":"2026-11-20T17:00:00+08:00"}"#).unwrap(), &["at"]).unwrap();
        let rows = failure_rows(j.get("records").arr(), now);
        assert_eq!(
            rows.iter().map(|r| (r.dbnum, r.id.as_deref())).collect::<Vec<_>>(),
            vec![(30999, None), (5100, Some("bf-20261120T161934.123-5100-1")), (8000, None), (7334, None)]
        );
    }

    #[test]
    fn failure_rows_filters_expected_wait_stalls_translates_reasons_and_dedups_per_dbnum() {
        let j = Json::parse(
            r#"{"records":[
                {"event":"queue_stall","at":"2026-12-10T12:45:00+08:00","dbnum":30525,"reasons":["queue_paused"]},
                {"event":"queue_stall","at":"2026-12-10T12:40:00+08:00","dbnum":30511,"reasons":["held_until_real_trigger"]},
                {"event":"queue_stall","at":"2026-12-10T12:35:00+08:00","dbnum":30512,"reasons":["auto_work_not_armed","data_incremental_disabled"]},
                {"event":"queue_stall","at":"2026-12-10T12:30:00+08:00","dbnum":30999,"reasons":["blocked_by_phase:catalogue"]},
                {"event":"queue_stall","at":"2026-12-10T12:25:00+08:00","dbnum":30999,"reasons":["blocked_by_phase:catalogue"]},
                {"event":"queue_stall","at":"2026-12-10T12:20:00+08:00","dbnum":8191,"reasons":["worker_not_alive"]},
                {"event":"queue_stall","at":"2026-12-10T12:28:00+08:00","dbnum":8191,"reasons":["dispatcher_not_claiming_eligible_row"]},
                {"event":"batch_failure","at":"2026-12-10T12:15:00+08:00","dbnum":8000,"reason":"解析失败 2"},
                {"event":"batch_failure","at":"2026-12-10T12:10:00+08:00","dbnum":8000,"reason":"解析失败 1"}
            ]}"#,
        )
        .unwrap();
        let now = parse_backend_time(&Json::parse(r#"{"at":"2026-12-10T13:00:00+08:00"}"#).unwrap(), &["at"]).unwrap();
        let rows = failure_rows(j.get("records").arr(), now);
        assert_eq!(
            rows.iter().map(|r| (r.dbnum, r.message.as_str())).collect::<Vec<_>>(),
            vec![
                (30999, "队列停滞：前置阶段（目录库）阻塞且无任务在跑"),
                (8191, "队列停滞：可运行任务未被派发"),
                (8000, "解析失败 2"),
                (8000, "解析失败 1"),
            ]
        );
    }

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(encode_query_val("2026-11-19T15:31:00+08:00"), "2026-11-19T15%3A31%3A00%2B08%3A00");
        assert_eq!(encode_query_val("AZaz09-_.~"), "AZaz09-_.~");
        assert_eq!(encode_query_val("a b"), "a%20b");
    }

    /// Spec 043：后端回了健康检查、只是库没连上，和「没有应答」分开：前一种队列照常取。
    #[test]
    fn a_backend_answering_without_its_database_is_told_apart() {
        let answered = Json::parse(r#"{"mode":"normal","sul_db":{"connected":false}}"#).ok();
        let health = |ok: bool, json: Option<Json>| Health { ok, version: String::new(), reason: String::new(), json };
        assert!(backend_db_down(Svc::Backend, &health(false, answered.clone())));
        assert!(!backend_db_down(Svc::Backend, &health(true, answered.clone())), "连上了就是 Ok");
        assert!(!backend_db_down(Svc::Backend, &health(false, None)), "没有应答，或应答不是健康检查的格式");
        assert!(!backend_db_down(Svc::Database, &health(false, answered)), "只看后端那一格");
    }

    #[test]
    fn parses_real_backend_timestamps() {
        let j = Json::parse(r#"{"at":"2026-11-12T18:40:00+08:00","started_at":"2026-11-12T19:18:00+08:00"}"#).unwrap();
        let a = parse_backend_time(&j, &["at"]).unwrap();
        let b = parse_backend_time(&j, &["since", "started_at"]).unwrap();
        assert!(b > a);
    }

    #[cfg(feature = "remote")]
    #[test]
    fn log_tailer_recovers_backend_room_warnings_on_agent_restart_within_ring_limit() {
        let root = fresh_root("log-room-startup");
        let dir = root.join("logs").join("backend");
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("backend.log");
        let warnings = "phase=room_preload_plan\ndbnum=5 panel=1_7 stage=mesh-warm reason=panel mesh is not closed\n";
        let recent = format!("{}\n", "x".repeat(80)).repeat(1200);
        std::fs::write(&log, format!("{warnings}{recent}")).unwrap();
        let mut tailer = LogTailer::new(root.clone());
        let first = tailer.read_new(&HashMap::new(), &"now".into());
        assert_eq!(first.len(), 1202);
        assert!(first[0].text.contains("room_preload_plan"));
        assert!(first[1].text.contains("panel=1_7"));
        assert!(first.iter().all(|line| line.time.is_empty()));
        assert!(tailer.read_new(&HashMap::new(), &"now".into()).is_empty());

        std::fs::write(&log, format!("{warnings}{}", "line\n".repeat(deploy_dash_proto::LOG_RING_LINES))).unwrap();
        let mut restarted = LogTailer::new(root.clone());
        let capped = restarted.read_new(&HashMap::new(), &"now".into());
        assert_eq!(capped.len(), deploy_dash_proto::LOG_RING_LINES);
        assert!(capped.iter().all(|line| line.text.as_str() == "line"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn log_tailer_leaves_backlog_untimed_and_stamps_what_it_sees_written() {
        use std::io::Write as _;
        let root = fresh_root("log-tailer");
        let dir = root.join("logs").join("backend");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("backend-1.log");
        std::fs::write(&old, "旧的一行\r\n旧的第二行\n").unwrap();
        let seen = |lines: Vec<LogLine>| lines.iter().map(|l| (l.time.to_string(), l.text.to_string())).collect::<Vec<_>>();
        let pair = |t: &str, s: &str| (t.to_string(), s.to_string());

        let mut tailer = LogTailer::new(root.clone());
        let none = HashMap::new();
        let first = seen(tailer.read_new(&none, &"10:00:00.000".into()));
        assert_eq!(first, [pair("", "旧的一行"), pair("", "旧的第二行")], "面板打开时补读的旧日志不盖时间");

        std::fs::OpenOptions::new().append(true).open(&old).unwrap().write_all("新写的一行\n写了一半".as_bytes()).unwrap();
        let next = seen(tailer.read_new(&none, &"10:00:00.500".into()));
        assert_eq!(next, [pair("10:00:00.500", "新写的一行")], "之后写的行盖读到它的时刻，没写完的半行留到下次");
        assert!(tailer.read_new(&none, &"10:00:01.000".into()).is_empty());

        let new = dir.join("backend-2.log");
        std::fs::write(&new, "重起后第一行\n").unwrap();
        let restarted = HashMap::from([("backend".to_string(), Rec { pid: 1, start_ticks: None, log: new.display().to_string() })]);
        let after = seen(tailer.read_new(&restarted, &"10:00:01.500".into()));
        assert_eq!(after, [pair("10:00:01.500", "重起后第一行")], "服务重起后 stack 记下的新文件从头读，是刚写的");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn fresh_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("dash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn worker_at(root: &Path) -> Worker {
        let (ui, _) = async_channel::unbounded();
        let (me, _) = mpsc::channel();
        let (pw, _) = mpsc::channel();
        let (dt, _) = mpsc::channel();
        let (rt, _) = mpsc::channel();
        let (jt, _) = mpsc::channel();
        let shared = Arc::new(SharedPollState::new(root.to_path_buf(), Arc::new(AtomicBool::new(false)), pw, dt, rt, jt));
        Worker::new(StackOptions { root: root.to_path_buf(), jobs_dir: root.join("jobs") }, ui, me, shared)
    }

    /// 同 `worker_at`，但把界面那头和「读房间清单」请求的接收端留在手里。
    fn worker_with_rooms(root: &Path) -> (Worker, async_channel::Receiver<UiEvent>, mpsc::Receiver<room_list::FetchReq>) {
        let (ui, ui_rx) = async_channel::unbounded();
        let (me, _) = mpsc::channel();
        let (pw, _) = mpsc::channel();
        let (dt, _) = mpsc::channel();
        let (rt, rooms_rx) = mpsc::channel();
        let (jt, _) = mpsc::channel();
        let shared = Arc::new(SharedPollState::new(root.to_path_buf(), Arc::new(AtomicBool::new(false)), pw, dt, rt, jt));
        (Worker::new(StackOptions { root: root.to_path_buf(), jobs_dir: root.join("jobs") }, ui, me, shared), ui_rx, rooms_rx)
    }

    /// 等下一个房间清单的结果（别的事件跳过）。
    fn next_rooms(rx: &async_channel::Receiver<UiEvent>) -> RoomsRead {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            match rx.try_recv() {
                Ok(UiEvent::Rooms(read)) => return *read,
                Ok(_) => {}
                Err(_) => {
                    assert!(Instant::now() < until, "等房间清单的结果超时");
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    /// 仿前端：`/` 照 Vite 的规矩回首页（Accept 里没有 text/html、*/* 就 404），`health_path` 回 `health`，当作经它转发的后端应答。
    /// 正好接两个请求：先首页，再转发的健康检查。
    fn fake_frontend(health_path: &'static str, health_status: &'static str, health: &'static str) -> (u16, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("绑空闲端口");
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (s, _) = listener.accept().unwrap();
                let mut reader = std::io::BufReader::new(s.try_clone().unwrap());
                let mut request_line = String::new();
                std::io::BufRead::read_line(&mut reader, &mut request_line).unwrap();
                let path = request_line.split_whitespace().nth(1).unwrap_or_default().to_string();
                let mut accept = String::new();
                loop {
                    let mut line = String::new();
                    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("accept:") {
                        accept = v.trim().to_string();
                    }
                }
                let page = accept.is_empty() || accept.contains("text/html") || accept.contains("*/*");
                let (status, body) = match path.as_str() {
                    "/" if page => ("200 OK", "<div id=\"app\"></div>"),
                    p if p == health_path => (health_status, health),
                    _ => ("404 Not Found", ""),
                };
                let mut s = s;
                std::io::Write::write_all(&mut s, format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
            }
        });
        (port, server)
    }

    /// 照 Vite 的规矩回应的前端：Accept 里没有 text/html、*/* 就不回首页。面板要判它正常，版本读源码的 package.json。
    #[test]
    fn a_vite_dev_frontend_passes_the_probe() {
        let root = fresh_root("vite-dev-frontend");
        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::write(root.join("web").join("package.json"), r#"{"name":"plant3d-web","version":"0.2.10"}"#).unwrap();
        let p = root.join("stack.toml");
        std::fs::write(&p, "[frontend]\nroot = \"web\"\nport = 3101\n").unwrap();
        let mut cfg = parse_stack_toml(&p);
        assert!(cfg.frontend_dev, "没写 kind 按 vite-dev");
        assert_eq!(cfg.frontend_root, root.join("web"));

        let (port, server) = fake_frontend("/gm/api/v1/health", "200 OK", r#"{"http":{"bind_addr":"0.0.0.0:8022"}}"#);
        cfg.ports[Svc::Frontend.index()] = port;
        let h = check_health(&cfg, &frontend_version(&cfg), Svc::Frontend);
        // 先断言再 join：探测没连上时 check_health 只回失败，服务线程还卡在 accept，先 join 会挂住。
        assert!(h.ok, "{}", h.reason);
        assert_eq!(h.version, "plant3d-web 0.2.10（开发服务器）");
        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 经前端转发的健康检查要来自本套的后端（和 stack.ps1 status 一样）：转给了别的后端、转发没拿到 JSON 都判异常；配置向导模式不核端口。
    #[test]
    fn the_frontend_must_forward_to_this_stacks_backend() {
        let root = fresh_root("frontend-forward");
        let p = root.join("stack.toml");
        std::fs::write(&p, "[backend]\nport = 18722\n[frontend]\nkind = \"nginx\"\nroot = \"www\"\nport = 3100\n").unwrap();
        let mut cfg = parse_stack_toml(&p);
        for (status, health, problem) in [
            ("200 OK", r#"{"http":{"bind_addr":"0.0.0.0:18722"}}"#, None),
            ("200 OK", r#"{"mode":"setup","http":{"bind_addr":"0.0.0.0:8022"}}"#, None),
            ("200 OK", r#"{"http":{"bind_addr":"0.0.0.0:8022"}}"#, Some("转给了别的后端")),
            ("502 Bad Gateway", "<html>502 Bad Gateway</html>", Some("多半是后端没在跑")),
        ] {
            let (port, server) = fake_frontend("/api/v1/health", status, health);
            cfg.ports[Svc::Frontend.index()] = port;
            let h = check_health(&cfg, "", Svc::Frontend);
            match problem {
                None => assert!(h.ok, "{health}：{}", h.reason),
                Some(want) => assert!(!h.ok && h.reason.contains(want), "{health}：{}", h.reason),
            }
            server.join().unwrap();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 版本和 stack.ps1 status 一样从 [frontend] root 下取：nginx 读 version.json（root 不必叫 www）；没配前端就不读文件。
    #[test]
    fn frontend_version_reads_under_the_frontend_root() {
        let root = fresh_root("frontend-version");
        std::fs::create_dir_all(root.join("site")).unwrap();
        std::fs::write(root.join("site").join("version.json"), r#"{"version":"0.2.11"}"#).unwrap();
        let p = root.join("stack.toml");
        std::fs::write(&p, "[frontend]\nkind = \"nginx\"\nroot = \"site\"\nport = 3100\n").unwrap();
        let cfg = parse_stack_toml(&p);
        assert!(!cfg.frontend_dev);
        assert_eq!(frontend_version(&cfg), "0.2.11");

        std::fs::write(&p, "[stack]\nname = \"no-frontend\"\n").unwrap();
        let cfg = parse_stack_toml(&p);
        assert!(cfg.frontend_root.as_os_str().is_empty());
        assert_eq!(frontend_version(&cfg), "");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn without_a_pause_mark_nothing_is_pending() {
        let root = fresh_root("no-pause-mark");
        let mut w = worker_at(&root);
        w.resume_pause_mark();
        assert!(!w.pending_initial_pause);
        w.sync_pause_mark();
        assert!(!pause_mark_path(&root).exists(), "没设上「等着暂停」就不写记号");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pause_mark_left_behind_is_picked_up() {
        let root = fresh_root("pause-mark-left");
        let mark = pause_mark_path(&root);
        let mut w = worker_at(&root);
        w.pending_initial_pause = true;
        w.sync_pause_mark();
        assert!(mark.is_file(), "设上就写记号，run\\gui\\ 不在也建出来");
        drop(w);

        let mut w = worker_at(&root);
        w.resume_pause_mark();
        assert!(w.pending_initial_pause, "下一个驱动见到记号接着等暂停");
        assert_eq!(w.initial_pause_tries, 0);
        w.sync_pause_mark();
        assert!(mark.is_file(), "还没暂停，记号留着");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_pause_mark_goes_away_once_paused() {
        let root = fresh_root("pause-mark-done");
        let mark = pause_mark_path(&root);
        std::fs::create_dir_all(mark.parent().unwrap()).unwrap();
        std::fs::write(&mark, "x").unwrap();
        let mut w = worker_at(&root);
        w.resume_pause_mark();
        assert!(w.pending_initial_pause);
        w.pending_initial_pause = false;
        w.sync_pause_mark();
        assert!(!mark.exists(), "暂停做完（poll 里清掉 pending_initial_pause）就删记号");

        let mut w = worker_at(&root);
        w.resume_pause_mark();
        assert!(!w.pending_initial_pause, "记号删了，再起来不再等暂停");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 「读房间清单」接到了取数线程上：后端没在跑直接答，在跑就去配置里的后端端口问；一条命令一个结果。
    /// （应答怎么变成结果、读不到怎么说，在 `room_list.rs` 里测。）
    #[test]
    fn list_rooms_is_answered_by_the_rooms_thread() {
        use crate::room_list::tests::{READY, fake_backend, http_ok};

        let root = fresh_root("rooms-wired");
        let (mut w, ui_rx, rooms_rx) = worker_with_rooms(&root);
        let shared = w.shared.clone();
        let reader = std::thread::spawn({
            let (shared, ui, stop) = (shared.clone(), w.ui.clone(), shared.stop.clone());
            move || rooms_loop(shared, ui, rooms_rx, stop)
        });

        // 状态探完过一轮、后端没在跑：不问后端，直接答
        shared.polled.store(true, Ordering::Release);
        w.command(Command::ListRooms);
        let read = next_rooms(&ui_rx);
        assert_eq!((read.state.as_str(), read.reason.as_str(), read.rooms.len()), ("backend_down", "后端没有运行", 0));

        // 后端在跑：去问
        let (port, seen, server) = fake_backend(Some(http_ok(READY)));
        {
            let mut s = shared.inner.lock().unwrap();
            s.backend_ok = true;
            s.cfg.ports[Svc::Backend.index()] = port;
        }
        w.command(Command::ListRooms);
        let read = next_rooms(&ui_rx);
        assert_eq!((read.state.as_str(), read.rooms.len(), read.counts.as_str()), ("ok", 4, "ready"));
        assert_eq!(seen.recv_timeout(Duration::from_secs(5)).unwrap(), format!("GET {} HTTP/1.1", room_list::BACKEND_PATH));
        server.join().unwrap();
        assert!(ui_rx.try_recv().is_err(), "一条命令只有一个结果");

        // 收工：照 shutdown 的做法立起停止标志再唤醒它
        shared.stop.store(true, Ordering::Relaxed);
        shared.rooms_tx.send(room_list::FetchReq { port: 0 }).unwrap();
        reader.join().unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 在读的时候再来请求：并到在读的这一次，不另排；读完之后再来的才另起一次。
    #[test]
    fn a_rooms_request_joins_the_read_in_flight() {
        let root = fresh_root("rooms-merge");
        let (w, _ui_rx, rooms_rx) = worker_with_rooms(&root);
        w.shared.inner.lock().unwrap().cfg.ports[Svc::Backend.index()] = 40123;
        assert!(w.shared.trigger_rooms());
        assert!(w.shared.trigger_rooms(), "并进去也算交出去了");
        assert_eq!(rooms_rx.try_recv().map(|req| req.port).ok(), Some(40123), "去配置里的后端端口问");
        assert!(rooms_rx.try_recv().is_err(), "在读的时候不另排一个");
        // 取数线程交结果之前会放下「在读」
        w.shared.rooms_busy.store(false, Ordering::Release);
        assert!(w.shared.trigger_rooms());
        assert!(rooms_rx.try_recv().is_ok(), "读完之后再来的另起一次");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 取数线程不在了（没起来，或已经退出）：命令照样有一个结果，说清原因，不让要清单的一方干等。
    #[test]
    fn list_rooms_still_gets_an_answer_when_the_rooms_thread_is_gone() {
        let root = fresh_root("rooms-gone");
        let (mut w, ui_rx, rooms_rx) = worker_with_rooms(&root);
        drop(rooms_rx);
        w.command(Command::ListRooms);
        let read = next_rooms(&ui_rx);
        assert_eq!((read.state.as_str(), read.rooms.len()), ("error", 0));
        assert!(read.reason.contains("线程不在了"), "{}", read.reason);
        assert!(!w.shared.rooms_busy.load(Ordering::Acquire), "交不出去就不该留着「在读」");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 第一轮状态探完之前，后端在不在跑是「不知道」，不是「没在跑」。
    #[test]
    fn backend_state_is_unknown_until_the_first_poll() {
        let root = fresh_root("rooms-polled");
        let w = worker_at(&root);
        assert_eq!(w.shared.backend_running(), None);
        w.shared.polled.store(true, Ordering::Release);
        assert_eq!(w.shared.backend_running(), Some(false));
        w.shared.inner.lock().unwrap().backend_ok = true;
        assert_eq!(w.shared.backend_running(), Some(true));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_project_and_parse_stack_toml_handle_missing_keys_escaped_quotes_and_disabled_db() {
        let root = fresh_root("write-proj-no-dup");
        let p = root.join("stack.toml");
        // 原 [project] 只有 mdb 在最后，缺失多个前序键时插入不能把 mdb 挤出范围产生重复键
        std::fs::write(&p, "[database]\nenabled = false\nport = 8009\n\n[project]\nmdb = \"ALL\" # 尾部注释\n\n[backend]\nenabled = false\nport = 8022\n").unwrap();
        let cfg0 = parse_stack_toml(&p);
        assert_eq!(cfg0.enabled, [false, false, false, false], "database 与 backend 的 enabled = false 应生效");

        let form = ProjectForm {
            e3d_root: "D:\\AVEVA\\Projects".into(),
            name: "AMS".into(),
            dir: "AMS_DIR".into(),
            code: "1516".into(),
            mdb: "ALL".into(),
            e3d_version: "e3d31".into(),
        };
        write_project(&p, &form).unwrap();
        let saved = std::fs::read_to_string(&p).unwrap();
        assert_eq!(saved.matches("mdb =").count(), 1, "mdb 不能被重复插入：{saved}");
        let cfg1 = parse_stack_toml(&p);
        assert_eq!(cfg1.project.name, "AMS");
        assert_eq!(cfg1.project.dir, "AMS_DIR");
        assert_eq!(cfg1.project.code, "1516");
        assert_eq!(strip_comment("name = \"a\\\"#b\" # comment").trim(), "name = \"a\\\"#b\"");

        // 没有 [project] 节时自动补建
        let p2 = root.join("stack2.toml");
        std::fs::write(&p2, "[database]\nport = 8009\n").unwrap();
        write_project(&p2, &form).unwrap();
        assert_eq!(parse_stack_toml(&p2).project.name, "AMS");

        // PID 复用保护：当前进程真实活着，但伪造一个远古 startTicks 时不认作本套运行中进程
        let cur_rec_mismatch = Rec { pid: std::process::id(), start_ticks: Some(630_000_000_000_000_000), log: String::new() };
        assert!(sample_for_rec(&cur_rec_mismatch).is_none(), "startTicks 不匹配时应判定 PID 已复用");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ps_start_block_gates_rs_server_on_storage_version() {
        let script = Worker::ps_start_block("rs_server");
        let cond_pos = script.find("$cfg.RsServer.WaitStorageVersion").expect("必须受 $cfg.RsServer.WaitStorageVersion 开关控制");
        let wait_pos = script.find("Wait-StorageVersion").expect("单服务启动 rs-server 必须先等库版本一致");
        let advice_pos = script.find("Show-StorageVersionAdvice").expect("库版本不一致时须输出指导原因");
        let init_pos = script.find("Initialize-RsServerFiles").expect("缺少 Initialize-RsServerFiles");
        let start_pos = script.find("Start-StackService").expect("缺少 Start-StackService");
        assert!(script.contains("Get-StorageVersionState $cfg") && script.contains("等待库版本：$($sv.Text)\" 21"));
        assert!(!script.contains("$state.Remove($name)"), "登记前失败必须保留恢复依据");
        assert!(cond_pos < wait_pos && wait_pos < advice_pos, "版本门禁顺序异常：{script}");
        assert!(advice_pos < init_pos && init_pos < start_pos, "版本门禁必须早于生成配置与拉起进程：{script}");
        assert!(script.contains("Stop-Stack \"后端的库版本还没对上（$($sv.Text)），暂不启动 rs-server\" 4"), "门禁退出码必须为 4：{script}");
    }
}
