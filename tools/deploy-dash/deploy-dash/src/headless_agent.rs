//! 不带界面库的代理 exe：`deploy-dash.exe --agent` 里「真实后端」那一半（代理库 + stack 驱动），不链 GPUI 的窗口和绘制。
//! 给起不了面板 exe 的老系统用（Windows Server 2012 R2 这类：系统里没有面板 exe 要的 Win10 函数）。
//!
//! deploy-dash-agent.exe --root <离线包解开的目录> [--listen 127.0.0.1:8600] [--mock] [--no-auth]
//! deploy-dash-agent.exe --root <根> --takeover <旧进程PID> [--listen …]   自更新接管模式（U5）
//! deploy-dash-agent.exe --self-test [--root <根>] [--listen …]           快速健康校验（U5 试跑用）
//! deploy-dash-agent.exe show-token|rotate-token --root <根>
//! deploy-dash-agent.exe upgrade-key --root <根> [--rotate|--disable|--id]
//!
//! 退出码：0 正常；1 出错；2 这个根上已经有一个代理（或接管超时）。
#![allow(dead_code)]

mod agent_adapter;
mod client_store;
mod data;
mod events;
mod fleet_state;
mod http;
mod json;
mod model;
mod ui_layer;
#[cfg(feature = "watch-driver")]
mod watch;
mod winsys;
mod ui {
    pub mod format;
}

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing_subscriber::Layer as _;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt as _;

use crate::data::mock::{MockDriver, MockOptions};
use crate::data::stack::{StackCliDriver, StackOptions};
use crate::data::{Fixture, StackDriver};

const TAKEOVER_WAIT_SECS: u64 = 15;

const USAGE_BASE: &str = "用法：
  deploy-dash-agent --root <离线包解开的目录> [--listen 127.0.0.1:8600] [--mock] [--no-auth] [--takeover <旧PID>]
  deploy-dash-agent --self-test [--root <根>] [--listen 127.0.0.1:8600]
  deploy-dash-agent --version
  deploy-dash-agent show-token|rotate-token --root <根>
  deploy-dash-agent upgrade-key --root <根> [--rotate|--disable|--id]   升级密钥（设计 5.9）
  --no-auth 免令牌：只开放查看，改动照旧要令牌；只在受控内网用";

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
    sub: Option<String>,
    key_rotate: bool,
    key_disable: bool,
    key_id_only: bool,
    #[cfg(feature = "watch-driver")]
    watch: bool,
}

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
            "--takeover" => {
                let Some(v) = it.next() else { return Err("--takeover 后面要给旧代理 PID".into()) };
                let pid: u32 = v.parse().map_err(|_| format!("--takeover 的 PID 要是正整数，收到 {v:?}"))?;
                if pid == 0 {
                    return Err("--takeover 的 PID 不能为 0".into());
                }
                a.takeover = Some(pid);
            }
            "--mock" => a.mock = true,
            "--no-auth" => a.no_auth = true,
            "--self-test" => a.self_test = true,
            "--version" | "-V" => a.version = true,
            #[cfg(feature = "watch-driver")]
            "--watch" => a.watch = true,
            "--rotate" => a.key_rotate = true,
            "--disable" => a.key_disable = true,
            "--id" => a.key_id_only = true,
            "show-token" | "rotate-token" | "upgrade-key" if a.sub.is_none() => a.sub = Some(arg.clone()),
            "-h" | "--help" => return Ok(None),
            other => return Err(format!("不认识的参数 {other}")),
        }
    }
    if (a.key_rotate || a.key_disable || a.key_id_only) && a.sub.as_deref() != Some("upgrade-key") {
        return Err("--rotate、--disable、--id 只给 upgrade-key 子命令使用".into());
    }
    if a.takeover.is_some() && a.sub.is_some() {
        return Err("--takeover 不能和子命令一起用".into());
    }
    Ok(Some(a))
}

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
    if exe_dir.join("stack.ps1").is_file() {
        return Some(exe_dir.to_path_buf());
    }
    exe_dir.parent().filter(|p| p.join("stack.ps1").is_file()).map(Path::to_path_buf)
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
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    // 同面板 exe 的 `--agent`：被带 CREATE_NEW_PROCESS_GROUP 拉起时 Windows 设的「不理 Ctrl+C」会传给子孙，
    // stack.ps1 停数据库时发的 Ctrl+C 就没人理。恢复缺省处理，之后起的进程不再继承。
    let ctrl_c_kept = if unsafe { SetConsoleCtrlHandler(None, 0) } != 0 { None } else { Some(std::io::Error::last_os_error()) };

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
        eprintln!("要给 --root <离线包解开的目录>（或在旁边放 deploy-dash.real.toml / stack.ps1）\n{}", usage());
        return 1;
    };
    let root = canonical_root(&root);
    let mut cfg = match deploy_agent::AgentConfig::load(&root, listen) {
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
        Some("upgrade-key") => return upgrade_key_command(&root, args.key_rotate, args.key_disable, args.key_id_only),
        _ => {}
    }

    cleanup_old_exe();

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

    let _takeover_guard = if let Some(old_pid) = args.takeover {
        let protect = deploy_agent::config::stack_protect_ports(&cfg.stack_toml_path());
        if let Err(e) = cfg.check_listen(&protect) {
            eprintln!("{e:#}");
            return 1;
        }
        tracing::info!(target: "app", "接管模式（--takeover {old_pid}）：等待旧代理释放互斥量与端口 {}…", cfg.listen);
        let deadline = Instant::now() + Duration::from_secs(TAKEOVER_WAIT_SECS);
        let mutex_name = deploy_agent::sys::instance_mutex_name(&cfg.root);
        let guard = loop {
            match deploy_agent::sys::acquire_single_instance(&mutex_name) {
                Ok(Some(g)) => break g,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                Ok(None) => {
                    eprintln!("接管超时：旧代理（PID {old_pid}）在 {TAKEOVER_WAIT_SECS} 秒内未释放单实例互斥量");
                    return 2;
                }
                Err(e) => {
                    eprintln!("拿单实例互斥量失败：{e}");
                    return 1;
                }
            }
        };
        // 再等旧代理释放监听端口
        loop {
            match std::net::TcpListener::bind(cfg.listen) {
                Ok(probe) => {
                    drop(probe);
                    break;
                }
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => {
                    eprintln!("接管超时：旧代理（PID {old_pid}）在 {TAKEOVER_WAIT_SECS} 秒内未释放端口 {}：{e}", cfg.listen);
                    return 1;
                }
            }
        }
        cfg.single_instance = false;
        Some(guard)
    } else {
        None
    };

    match deploy_agent::run_agent(cfg, Box::new(adapter)) {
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
    }

    #[test]
    fn detects_real_toml_or_sibling_stack_root() {
        let dir = std::env::temp_dir().join(format!("deploy-agent-main-test-{}", std::process::id()));
        let sub = dir.join("agent");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&sub).unwrap();
        assert!(detect_stack_root(&dir).is_none());
        std::fs::write(dir.join("stack.ps1"), "# test").unwrap();
        assert_eq!(detect_stack_root(&dir), Some(dir.clone()));
        assert_eq!(detect_stack_root(&sub), Some(dir.clone()));
        std::fs::write(sub.join("deploy-dash.real.toml"), "stack_root = \"..\"\n").unwrap();
        assert_eq!(detect_stack_root(&sub), Some(sub.join("..")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
