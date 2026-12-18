//! 不带界面库的代理 exe：`deploy-dash.exe --agent` 里「真实后端」那一半（代理库 + stack 驱动），不链 GPUI 的窗口和绘制。
//! 给起不了面板 exe 的老系统用（Windows Server 2012 R2 这类：系统里没有面板 exe 要的 Win10 函数）。
//!
//! deploy-dash-agent.exe --root <离线包解开的目录> [--listen 127.0.0.1:8600] [--mock] [--no-auth] [--quiet-if-running]
//! deploy-dash-agent.exe --root <根> --takeover <旧进程PID> [--listen …]   自更新接管模式（U5）
//! deploy-dash-agent.exe --self-test [--root <根>] [--listen …]           快速健康校验（U5 试跑用）
//! deploy-dash-agent.exe show-token|rotate-token --root <根>
//! deploy-dash-agent.exe upgrade-key --root <根> [--rotate|--disable|--id]
//!
//! 退出码：0 正常（带 `--quiet-if-running` 时已经有代理在跑也是 0）；1 出错；2 这个根上已经有一个代理（或接管超时）。
#![allow(dead_code)]

mod agent_adapter;
mod client_store;
mod data;
mod events;
mod fleet_state;
mod http;
mod json;
mod model;
mod room_list;
mod ui_layer;
#[cfg(feature = "watch-driver")]
mod watch;
#[cfg(windows)]
mod winsys;
#[cfg(not(windows))]
#[path = "winsys_unix.rs"]
mod winsys;
mod ui {
    pub mod format;
}

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use tracing_subscriber::Layer as _;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt as _;

use crate::data::mock::{MockDriver, MockOptions};
use crate::data::stack::{StackCliDriver, StackOptions};
use crate::data::{Fixture, StackDriver};

const USAGE_BASE: &str = "用法：
  deploy-dash-agent --root <离线包解开的目录> [--listen 127.0.0.1:8600] [--mock] [--no-auth] [--takeover <旧PID>] [--quiet-if-running]
  deploy-dash-agent --self-test [--root <根>] [--listen 127.0.0.1:8600]
  deploy-dash-agent --version
  deploy-dash-agent show-token|rotate-token|share-link --root <根> [--listen <局域网IP:端口>] [--no-auth]
  deploy-dash-agent boot-status|open-firewall|install-autostart|install-boot-start|uninstall-autostart [--boot-policy previous|all-enabled] [--root <根>] [--remote-ip <网段>] [--store-password] [--apply|--dry-run]
  deploy-dash-agent upgrade-key --root <根> [--rotate|--disable|--id]   升级密钥（设计 5.9）
  --agent 可有可无：和 deploy-dash --agent 同一套参数，自启的任务里带着它
  --no-auth 免令牌：只开放查看，改动照旧要令牌；只在受控内网用
  --store-password 只给 install-boot-start：存账户密码（执行时弹系统凭据框），开机起的代理才碰得到网络共享；不写就不存密码（S4U）
  --quiet-if-running 这个根已经有代理在跑时安静地退出：退出码 0，不打印、不写日志（计划任务用）；不带时退出码 2";

#[cfg(feature = "watch-driver")]
const USAGE_WATCH: &str = "
  deploy-dash-agent --root <目录> --watch [--listen 127.0.0.1:8600]   只看 <目录>\\watch.toml 描述的那套（试验中）";
#[cfg(not(feature = "watch-driver"))]
const USAGE_WATCH: &str = "";

fn usage() -> String {
    format!("{USAGE_BASE}{USAGE_WATCH}")
}

fn main() {
    std::process::exit(run());
}

#[derive(Debug, Default)]
struct ParsedArgs {
    root: Option<PathBuf>,
    listen: Option<String>,
    mock: bool,
    no_auth: bool,
    self_test: bool,
    version: bool,
    takeover: Option<u32>,
    quiet_if_running: bool,
    sub: Option<String>,
    key_rotate: bool,
    key_disable: bool,
    key_id_only: bool,
    apply: bool,
    dry_run: bool,
    store_password: bool,
    boot_policy: Option<String>,
    remote_ip: Option<String>,
    #[cfg(feature = "watch-driver")]
    watch: bool,
}

const INSTALL_SUBS: [&str; 4] = ["open-firewall", "install-autostart", "install-boot-start", "uninstall-autostart"];

fn parse_args(raw: &[String]) -> Result<Option<ParsedArgs>, String> {
    let mut a = ParsedArgs::default();
    let mut it = raw.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--root" => {
                let Some(v) = it.next() else { return Err("--root 后面要给目录".into()) };
                a.root = Some(PathBuf::from(v));
            }
            "--listen" => {
                let Some(v) = it.next() else { return Err("--listen 后面要给「地址:端口」".into()) };
                a.listen = Some(v.clone());
            }
            "--remote-ip" => {
                let Some(v) = it.next() else { return Err("--remote-ip 后面要给网段或地址".into()) };
                a.remote_ip = Some(v.clone());
            }
            "--takeover" => {
                let Some(v) = it.next() else { return Err("--takeover 后面要给旧代理 PID".into()) };
                let pid: u32 = v.parse().map_err(|_| format!("--takeover 的 PID 要是正整数，收到 {v:?}"))?;
                if pid == 0 {
                    return Err("--takeover 的 PID 不能为 0".into());
                }
                a.takeover = Some(pid);
            }
            // 自启的任务按 `install::agent_args` 拼，和面板 exe 一样带 `--agent`
            "--agent" => {}
            "--mock" => a.mock = true,
            "--no-auth" => a.no_auth = true,
            "--quiet-if-running" => a.quiet_if_running = true,
            "--self-test" => a.self_test = true,
            "--version" | "-V" => a.version = true,
            #[cfg(feature = "watch-driver")]
            "--watch" => a.watch = true,
            "--rotate" => a.key_rotate = true,
            "--disable" => a.key_disable = true,
            "--id" => a.key_id_only = true,
            "--apply" => a.apply = true,
            "--dry-run" => a.dry_run = true,
            "--boot-policy" => {
                let val = it.next().ok_or("--boot-policy 需要指定 previous 或 all-enabled")?;
                if !matches!(val.as_str(), "previous" | "all-enabled") || a.boot_policy.replace(val.clone()).is_some() {
                    return Err("--boot-policy 仅可指定一次 previous 或 all-enabled".into());
                }
            }
            "--store-password" => a.store_password = true,
            "show-token" | "rotate-token" | "share-link" | "upgrade-key" | "open-firewall" | "install-autostart" | "install-boot-start"
            | "boot-status" | "uninstall-autostart"
                if a.sub.is_none() =>
            {
                a.sub = Some(arg.clone())
            }
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("不认识的参数 {other}")),
        }
    }
    if (a.key_rotate || a.key_disable || a.key_id_only) && a.sub.as_deref() != Some("upgrade-key") {
        return Err("--rotate、--disable、--id 只给 upgrade-key 子命令使用".into());
    }
    if (a.apply || a.dry_run) && !a.sub.as_deref().is_some_and(|s| INSTALL_SUBS.contains(&s)) {
        return Err("--apply、--dry-run 只给 open-firewall、install-autostart、install-boot-start、uninstall-autostart".into());
    }
    if a.boot_policy.is_some() && a.sub.as_deref() != Some("install-boot-start") {
        return Err("--boot-policy 只给 install-boot-start 使用".into());
    }
    if a.store_password && a.sub.as_deref() != Some("install-boot-start") {
        return Err("--store-password 只给 install-boot-start".into());
    }
    if a.apply && a.dry_run {
        return Err("--apply 和 --dry-run 不能同时给".into());
    }
    if a.remote_ip.is_some() && a.sub.as_deref() != Some("open-firewall") {
        return Err("--remote-ip 只给 open-firewall".into());
    }
    if a.takeover.is_some() && a.sub.is_some() {
        return Err("--takeover 不能和子命令一起用".into());
    }
    if a.quiet_if_running && a.sub.is_some() {
        return Err("--quiet-if-running 只在起代理时用".into());
    }
    Ok(Some(a))
}

/// 入口脚本的文件名：exe 旁边（或上一级）有它，那个目录就是离线包解开的目录。
const ENTRY_SCRIPT: &str = if cfg!(windows) { "stack.ps1" } else { "stack.sh" };

fn detect_stack_root(exe_dir: &Path) -> Option<PathBuf> {
    if let Ok(text) = std::fs::read_to_string(exe_dir.join("deploy-dash.real.toml"))
        && let Some(p) = text.lines().find_map(|l| {
            let l = l.split('#').next()?.trim();
            let (k, v) = l.split_once('=')?;
            (k.trim() == "stack_root").then(|| PathBuf::from(v.trim().trim_matches('"').trim_matches('\'')))
        })
    {
        return Some(if p.is_relative() { exe_dir.join(p) } else { p });
    }
    if exe_dir.join(ENTRY_SCRIPT).is_file() {
        return Some(exe_dir.to_path_buf());
    }
    exe_dir.parent().filter(|p| p.join(ENTRY_SCRIPT).is_file()).map(Path::to_path_buf)
}

fn cleanup_old_exe() {
    if let Ok(exe) = std::env::current_exe()
        && let Some(name) = exe.file_name().and_then(|n| n.to_str())
    {
        let old = exe.with_file_name(format!("{name}.old"));
        if old.exists() {
            let _ = std::fs::remove_file(&old);
        }
    }
}

fn run() -> i32 {
    // 同面板 exe 的 `--agent`：被带 CREATE_NEW_PROCESS_GROUP 拉起时 Windows 设的「不理 Ctrl+C」会传给子孙，
    // stack.ps1 停数据库时发的 Ctrl+C 就没人理。恢复缺省处理，之后起的进程不再继承。
    #[cfg(windows)]
    let ctrl_c_kept = {
        use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
        if unsafe { SetConsoleCtrlHandler(None, 0) } != 0 { None } else { Some(std::io::Error::last_os_error()) }
    };
    // 别的系统上没有这回事：stack.sh 停数据库发的是 SIGINT，直接给到那一个进程。
    #[cfg(not(windows))]
    let ctrl_c_kept: Option<std::io::Error> = None;

    let raw: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(&raw) {
        Ok(Some(a)) => a,
        Ok(None) => {
            println!("{}", usage());
            return 0;
        }
        Err(e) => {
            eprintln!("{e}\n{}", usage());
            return 1;
        }
    };

    if args.version {
        println!("deploy-dash-agent {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    let apply = match deploy_agent::install::wants_apply(args.apply, args.dry_run) {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("{msg}");
            return 1;
        }
    };
    let remote = match args.remote_ip.as_deref().map(deploy_agent::install::RemoteIp::parse).transpose() {
        Ok(r) => r.unwrap_or_default(),
        Err(msg) => {
            eprintln!("{msg}");
            return 1;
        }
    };
    #[cfg(not(windows))]
    if args.sub.as_deref() == Some("uninstall-autostart") {
        return deploy_agent::install::uninstall_autostart(apply);
    }

    let listen = match args.listen.as_deref().map(str::parse::<std::net::SocketAddr>).transpose() {
        Ok(l) => l,
        Err(_) => {
            eprintln!("--listen 要写成「地址:端口」，例如 127.0.0.1:8600");
            return 1;
        }
    };

    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));

    if args.self_test {
        if let Some(r) = args.root.clone().or_else(|| exe_dir.as_deref().and_then(detect_stack_root)) {
            let root = canonical_root(&r);
            match deploy_agent::AgentConfig::load(&root, listen) {
                Ok(cfg) => {
                    let protect = deploy_agent::config::stack_protect_ports(&cfg.stack_toml_path());
                    if let Err(e) = cfg.check_listen(&protect) {
                        eprintln!("自检未通过：{e:#}");
                        return 1;
                    }
                }
                Err(e) => {
                    eprintln!("自检读不了配置：{e:#}");
                    return 1;
                }
            }
        }
        println!("ok deploy-dash-agent {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    let Some(root) = args.root.clone().or_else(|| exe_dir.as_deref().and_then(detect_stack_root)) else {
        eprintln!("要给 --root <离线包解开的目录>（或在旁边放 deploy-dash.real.toml / {ENTRY_SCRIPT}）\n{}", usage());
        return 1;
    };
    let root = canonical_root(&root);
    let task_cmd = args.sub.as_deref();
    if matches!(task_cmd, Some("boot-status" | "uninstall-autostart")) {
        let Ok(exe) = std::env::current_exe() else {return 1};
        if task_cmd==Some("boot-status"){return deploy_agent::boot::status(&root,&exe)}
        return deploy_agent::install::uninstall_for_root(&root,&exe,apply)
    }
    let mut cfg = match deploy_agent::AgentConfig::load_mode(&root, listen, !matches!(task_cmd,Some("install-boot-start"|"install-autostart"|"open-firewall"))) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("读不了代理配置：{e:#}");
            return 1;
        }
    };
    // 不带界面库的代理：清单里的 agent_exe.kind 是 headless（能单独升）；面板 exe 的 --agent 身份是 panel。
    cfg.headless = true;
    if args.no_auth {
        cfg.no_auth = true;
    }
    cfg.quiet_if_running = args.quiet_if_running;
    match args.sub.as_deref() {
        Some("show-token") => {
            return match deploy_agent::install::show_token(&cfg) {
                Ok(t) => {
                    println!("{}", t.expose());
                    0
                }
                Err(e) => {
                    eprintln!("{e:#}");
                    1
                }
            };
        }
        Some("rotate-token") => {
            return match deploy_agent::install::rotate_token(&cfg) {
                Ok(t) => {
                    println!("已换新令牌（旧的立刻失效，在跑的代理会自己重读）：\n{}", t.expose());
                    0
                }
                Err(e) => {
                    eprintln!("{e:#}");
                    1
                }
            };
        }
        Some("share-link") => {
            return match deploy_agent::install::build_local_share_output(&cfg, args.listen.as_deref(), !args.no_auth) {
                Ok(out) => {
                    println!("站点名称：{}（{}，{}）", out.name, out.base, if out.with_token { "含访问令牌" } else { "不含令牌" });
                    println!("客户机导入链接：{}", out.client_link);
                    println!("通用分享口令：  {}", out.code);
                    if let Some(w) = out.loopback_listen_warn {
                        eprintln!("{w}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("{e:#}");
                    1
                }
            };
        }
        Some("upgrade-key") => return upgrade_key_command(&root, args.key_rotate, args.key_disable, args.key_id_only),
        Some("open-firewall") => {
            let program = std::env::current_exe().unwrap_or_else(|_| root.join("deploy-dash-agent.exe"));
            return deploy_agent::install::open_firewall(cfg.listen.port(), &program, &remote, apply);
        }
        Some("install-autostart") => {
            let program = std::env::current_exe().unwrap_or_else(|_| root.join("deploy-dash-agent.exe"));
            return deploy_agent::install::install_autostart(&cfg, &program, listen.is_some(), apply);
        }
        Some("install-boot-start") => {
            let program = std::env::current_exe().unwrap_or_else(|_| root.join("deploy-dash-agent.exe"));
            return deploy_agent::boot::configure(&cfg, &program, listen.is_some(), args.store_password, apply, args.boot_policy.as_deref().map(deploy_agent::boot::Policy::parse).transpose().unwrap());
        }
        _ => {}
    }

    // 计划任务每 5 分钟起一次：已经有代理在跑就安静地退，所以在清旧 exe、写日志之前先把锁拿好
    let quiet_guard = if cfg.quiet_if_running && args.takeover.is_none() {
        match deploy_agent::acquire_instance(&cfg) {
            Ok(g) => g,
            Err(e) if e.downcast_ref::<deploy_agent::AlreadyRunning>().is_some() => return 0,
            Err(e) => {
                eprintln!("{e:#}");
                return 1;
            }
        }
    } else {
        None
    };

    if args.takeover.is_none() && !deploy_agent::handover_pending(&root) {
        cleanup_old_exe();
    }

    #[cfg(feature = "watch-driver")]
    let watched: Option<Box<dyn StackDriver>> = if args.watch {
        match watch::load(&root) {
            Ok(spec) => Some(Box::new(watch::WatchDriver::new(spec))),
            Err(e) => {
                eprintln!("{e}");
                return 1;
            }
        }
    } else {
        None
    };
    #[cfg(not(feature = "watch-driver"))]
    let watched: Option<Box<dyn StackDriver>> = None;
    let what = if args.mock { "模拟数据" } else { "真实服务（stack）" };
    #[cfg(feature = "watch-driver")]
    let what = if watched.is_some() { "只看（watch.toml）" } else { what };

    // 其它站点的后端由工厂造，和安装根那个站点用同一种驱动。只看的驱动管不了别的站点：不给工厂，这个代理就只有安装根这一个站点
    let read_only = watched.is_some();
    let factory = watched.is_none().then(|| agent_adapter::backend_factory(args.mock));
    let driver: Box<dyn StackDriver> = if let Some(d) = watched {
        d
    } else if args.mock {
        Box::new(MockDriver::new(MockOptions { start: Fixture::Unconfigured, ports: MockDriver::pick_ports(), root: root.display().to_string() }))
    } else {
        // 同面板 exe：stack 命令的输出放 run\gui\jobs\stack\，run\gui\jobs\ 下是代理自己的 <编号>.log / .result.json
        Box::new(StackCliDriver::new(StackOptions { root: root.clone(), jobs_dir: cfg.jobs_dir().join("stack") }))
    };
    let adapter = agent_adapter::AgentAdapter::new(driver);
    if let Ok(file) = open_log(&cfg.log_dir(), "agent-worker.log") {
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_writer(Mutex::new(file)).with_ansi(false).with_filter(LevelFilter::INFO))
            .with(ui_layer::UiLayer::new(adapter.events(), Arc::new(AtomicU64::new(0))).with_filter(LevelFilter::INFO));
        tracing::subscriber::set_global_default(subscriber).ok();
    }
    tracing::info!(target: "app", "代理启动（不带界面库的 exe）：PID {}，根 {}，听 {}，{what}", std::process::id(), root.display(), cfg.listen);
    if let Some(e) = ctrl_c_kept {
        tracing::warn!(target: "app", "恢复 Ctrl+C 的缺省处理没成（{e}）：stack 停数据库时它可能收不到 Ctrl+C，会等满 30 秒再被直接结束");
    }

    let takeover_guard = if let Some(old_pid) = args.takeover {
        let protect = deploy_agent::config::stack_protect_ports(&cfg.stack_toml_path());
        if let Err(e) = cfg.check_listen(&protect) {
            eprintln!("{e:#}");
            return 1;
        }
        tracing::info!(target: "app", "接管模式（--takeover {old_pid}）：等待旧代理释放互斥量与端口 {}…", cfg.listen);
        let old_alive = || winsys::proc_sample(old_pid).is_some_and(|s| s.alive);
        match deploy_agent::wait_for_takeover(&cfg, old_pid, &old_alive) {
            Ok(g) => {
                if matches!(g, deploy_agent::TakeoverGuard::Later) {
                    tracing::warn!(target: "app", "旧代理（PID {old_pid}）让出了端口，单实例互斥量却没放（它自己是接管起来的旧版本，交接时放不掉）：先接管端口，等它退出后补拿");
                }
                Some(g)
            }
            Err(deploy_agent::TakeoverFailed(code, msg)) => {
                tracing::error!(target: "app", "{msg}");
                eprintln!("{msg}");
                return code;
            }
        }
    } else {
        quiet_guard.map(deploy_agent::TakeoverGuard::Held)
    };

    // 接管时拿到的互斥量交给服务端保管（握在这里的话下次交接放不掉，这个代理就再也升级不了）
    let backend: Box<dyn deploy_agent::AgentBackend> = if read_only { Box::new(WatchOnlyBackend { inner: adapter }) } else { Box::new(adapter) };
    let ran = deploy_agent::run_agent_with_factory(cfg, backend, factory, takeover_guard);
    match ran {
        Ok(()) => 0,
        Err(e) if e.downcast_ref::<deploy_agent::AlreadyRunning>().is_some() => {
            eprintln!("{e}");
            2
        }
        Err(e) => {
            tracing::error!(target: "app", "代理退出：{e:#}");
            eprintln!("代理退出：{e:#}");
            1
        }
    }
}

/// `--watch` 只看驱动包一层：告诉代理这套不能起停、不能改配置、不能开关队列。
struct WatchOnlyBackend {
    inner: agent_adapter::AgentAdapter,
}

impl deploy_agent::AgentBackend for WatchOnlyBackend {
    fn start(&mut self, sink: deploy_agent::EventSink) {
        self.inner.start(sink);
    }
    fn send(&self, cmd: deploy_agent::BackendCommand) {
        self.inner.send(cmd);
    }
    fn shutdown(&mut self) {
        self.inner.shutdown();
    }
    fn label(&self) -> &'static str {
        self.inner.label()
    }
    fn is_mock(&self) -> bool {
        self.inner.is_mock()
    }
    fn can_stop_single_service(&self) -> bool {
        self.inner.can_stop_single_service()
    }
    fn is_read_only(&self) -> bool {
        true
    }
}

fn open_log(dir: &Path, name: &str) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    std::fs::OpenOptions::new().create(true).append(true).open(dir.join(name))
}

/// 离线包目录的规范写法（去掉 `\\?\`）：代理的互斥量按它取名，同一个根才对得上同一个名字。
fn canonical_root(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).map(|p| PathBuf::from(p.display().to_string().trim_start_matches(r"\\?\"))).unwrap_or_else(|_| root.to_path_buf())
}

/// `upgrade-key`（设计 5.9）：没有就生成、`--rotate` 换一把、`--disable` 关掉、`--id` 只看指纹。
///
/// 密钥只打印这一次；落盘那一刻文件已经只有当前账户能读（ACL 同令牌文件）。
/// 换密钥不用重启代理：它每次验签都重新看文件。
fn upgrade_key_command(root: &Path, rotate: bool, disable: bool, id_only: bool) -> i32 {
    use deploy_agent::upgrade_key;
    if [rotate, disable, id_only].iter().filter(|b| **b).count() > 1 {
        eprintln!("--rotate、--disable、--id 只能给一个");
        return 1;
    }
    if disable {
        return match upgrade_key::disable(root) {
            Ok(true) => {
                println!("已删掉升级密钥：这台不再接受升级（交清单、下升级任务都会回 403 upgrade_disabled）");
                0
            }
            Ok(false) => {
                println!("本来就没开升级（没有 {}）", upgrade_key::key_path(root).display());
                0
            }
            Err(e) => {
                eprintln!("删不掉 {}：{e}", upgrade_key::key_path(root).display());
                1
            }
        };
    }
    let existing = match upgrade_key::read_key(root) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{e:#}");
            return 1;
        }
    };
    if id_only {
        return match existing {
            Some(k) => {
                println!("{}", k.key_id());
                0
            }
            None => {
                println!("（没开升级：没有 {}）", upgrade_key::key_path(root).display());
                1
            }
        };
    }
    if existing.is_some() && !rotate {
        eprintln!("这台已经有一把升级密钥了（指纹 {}）。要换一把加 --rotate（旧的立刻作废），只看指纹加 --id", existing.as_ref().map(|k| k.key_id()).unwrap_or_default());
        return 1;
    }
    let key = match upgrade_key::UpgradeKey::generate() {
        Ok(k) => k,
        Err(e) => {
            eprintln!("{e:#}");
            return 1;
        }
    };
    match upgrade_key::write_key(root, &key, true) {
        Ok(acl) => {
            println!(
                "{}升级密钥（{}）：\n{}\n\n指纹 {}；面板里把这一把填进去（令牌另外填）。密钥只显示这一次，别外传。\n不用重启代理：它每次验签都重新看文件。",
                if rotate { "已换新" } else { "已生成" },
                acl,
                key.to_hex(),
                key.key_id()
            );
            0
        }
        Err(e) => {
            eprintln!("{e:#}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_takeover_self_test_and_rejects_unknown() {
        let ok = parse_args(&["--root".into(), "D:\\r".into(), "--takeover".into(), "1234".into()]).unwrap().unwrap();
        assert_eq!(ok.takeover, Some(1234));
        let st = parse_args(&["--self-test".into()]).unwrap().unwrap();
        assert!(st.self_test);
        assert!(parse_args(&["unknown-pos".into()]).unwrap_err().contains("不认识的参数"));
        assert!(parse_args(&["--takeover".into(), "0".into()]).unwrap_err().contains("不能为 0"));
        assert!(parse_args(&["upgrade-key".into(), "--root".into(), "D:\\r".into(), "--rotate".into()]).unwrap().is_some());
        assert!(parse_args(&["--rotate".into()]).unwrap_err().contains("upgrade-key"));
        let fw = parse_args(&["open-firewall".into(), "--root".into(), "D:\\r".into(), "--remote-ip".into(), "192.168.1.0/24".into(), "--apply".into()]).unwrap().unwrap();
        assert_eq!(fw.sub.as_deref(), Some("open-firewall"));
        assert!(fw.apply);
        assert!(parse_args(&["open-firewall".into(), "--apply".into(), "--dry-run".into()]).is_err());
        assert!(parse_args(&["show-token".into(), "--apply".into()]).is_err());
    }

    #[test]
    fn quiet_if_running_is_only_for_starting_the_agent() {
        let q = parse_args(&["--root".into(), "D:\\r".into(), "--quiet-if-running".into()]).unwrap().unwrap();
        assert!(q.quiet_if_running);
        assert!(parse_args(&["show-token".into(), "--root".into(), "D:\\r".into(), "--quiet-if-running".into()]).unwrap_err().contains("只在起代理时用"));
        assert!(usage().contains("--quiet-if-running"));
    }

    #[test]
    fn accepts_what_the_autostart_task_passes() {
        let cfg = deploy_agent::AgentConfig::new("D:\\<根> 1");
        let a = parse_args(&deploy_agent::install::agent_args(&cfg, false)).unwrap().unwrap();
        assert_eq!(a.root.as_deref(), Some(Path::new("D:\\<根> 1")));
        assert!(a.sub.is_none());
        assert!(usage().contains("--agent 可有可无"));
    }

    #[test]
    fn store_password_is_only_for_install_boot_start() {
        let b = parse_args(&["install-boot-start".into(), "--root".into(), "D:\\r".into(), "--store-password".into()]).unwrap().unwrap();
        assert_eq!(b.sub.as_deref(), Some("install-boot-start"));
        assert!(b.store_password && !b.apply, "缺省只打印");
        assert!(parse_args(&["install-boot-start".into(), "--apply".into()]).unwrap().unwrap().apply);
        assert!(parse_args(&["install-autostart".into(), "--store-password".into()]).unwrap_err().contains("只给 install-boot-start"));
        assert!(parse_args(&["--store-password".into()]).is_err());
        assert!(usage().contains("install-boot-start") && usage().contains("--store-password"));
    }

    #[test]
    fn detects_real_toml_or_sibling_stack_root() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-main-test-{}", std::process::id()));
        let sub = dir.join("agent");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&sub).unwrap();
        assert!(detect_stack_root(&dir).is_none());
        std::fs::write(dir.join(ENTRY_SCRIPT), "# test").unwrap();
        assert_eq!(detect_stack_root(&dir), Some(dir.clone()));
        assert_eq!(detect_stack_root(&sub), Some(dir.clone()));
        std::fs::write(sub.join("deploy-dash.real.toml"), "stack_root = \"..\"\n").unwrap();
        assert_eq!(detect_stack_root(&sub), Some(sub.join("..")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
