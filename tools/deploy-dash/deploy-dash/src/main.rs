//! 「部署监控面板」：一屏面板（output\gui-20261112\DASHBOARD-DESIGN.md）。
//! 两种数据来源：真实服务（离线包里的 stack.ps1 管服务，面板看端口、健康接口、进程和日志）和模拟数据（自检、截图用）。
//!
//! deploy-dash.exe                                         打开面板。exe 旁边有 deploy-dash.real.toml 时是真实模式
//! deploy-dash.exe --real --stack-root <离线包解开的目录>   真实模式（stack.ps1、stack.toml 在那个目录里）
//! deploy-dash.exe --mock                                  强制模拟数据
//! deploy-dash.exe --scenario healthy|incident|stopped     模拟数据以某个场景打开（缺省是未配置）
//! deploy-dash.exe --dark                                  深色打开
//! deploy-dash.exe --selftest --work-dir <目录> --shots-dir <目录>   自动走一遍并截图，写报告后退出（真实模式下走 APS 那套）
//! deploy-dash.exe --serve --port <端口>                   无窗口跑模拟后端（从 deploy-ui 沿用）
//! deploy-dash.exe --agent --root <根> [--listen 127.0.0.1:8600] [--mock] [--no-auth] [--takeover <PID>] [--quiet-if-running]   无窗口跑 stack 代理
//! deploy-dash.exe --agent show-token|rotate-token --root <根>
//! deploy-dash.exe --agent upgrade-key --root <根> [--rotate|--disable|--id]
//! deploy-dash.exe --agent open-firewall [--remote-ip <网段>]|install-autostart --root <根> [--apply]   安装类缺省只打印，--apply 才执行
//! deploy-dash.exe --agent install-boot-start --root <根> [--store-password] [--apply]   开机自启（不用登录）
//! deploy-dash.exe --agent uninstall-autostart [--apply]
//! deploy-dash.exe --direct                                 不经代理、面板直接管 stack（逃生口，第二版删）
//! deploy-dash.exe upgrade --source <目录> (--all | --servers <名字>) [--canary] [--yes] [--json] [--watch]   自动升级（命令行）
//! deploy-dash.exe --self-test [--agent --root <根>]       快速健康校验并退出（供自更新试跑）
//! deploy-dash.exe --version
#![windows_subsystem = "windows"]
#![cfg_attr(not(feature = "gui"), allow(dead_code, unused_imports))]

#[cfg(feature = "remote")] mod agent_adapter;
#[cfg(feature = "gui")] mod app;
mod backend;
mod client_store;
mod data;
mod events;
mod fleet_state;
mod http;
mod json;
mod model;
mod plant_ui_open;
mod room_list;
#[cfg(feature = "gui")] mod selftest;
mod state;
mod ui;
mod ui_layer;
#[cfg(feature = "remote")] mod upgrade_cli;
mod winsys;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(feature = "gui")]
use gpui_kit::component::TitleBar;
#[cfg(feature = "gui")]
use gpui_kit::*;
use tracing_subscriber::Layer as _;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt as _;

#[cfg(feature = "gui")]
use crate::app::{AppAgentHandle, AppOptions, DashApp, WINDOW_TITLE, WINDOW_TITLE_REAL};
use crate::data::mock::{MockDriver, MockOptions};
use crate::data::stack::{StackCliDriver, StackOptions};
use crate::data::{Fault, Fixture, StackDriver};
#[cfg(feature = "remote")]
use crate::data::remote::{AgentClient, AgentClientOptions, Token};

const INSTANCE_MUTEX: &str = "Local\\AiosDeployDashSpike";

const USAGE: &str = "用法：
  deploy-dash.exe [--real --stack-root <目录> | --mock] [--scenario healthy|incident|stopped] [--dark] [--direct]
  deploy-dash.exe --selftest [--selftest-via-agent | --selftest-fleet] [--work-dir <目录>] [--shots-dir <目录>]
  deploy-dash.exe --serve --port <端口> [--log-dir <目录>] [--exit-on-stdin-eof]
  deploy-dash.exe --agent --root <根> [--listen 127.0.0.1:8600] [--mock] [--no-auth] [--takeover <旧PID>] [--quiet-if-running]
  deploy-dash.exe --agent show-token|rotate-token|share-link --root <根> [--listen <局域网IP:端口>] [--no-auth]
  deploy-dash.exe --agent upgrade-key --root <根> [--rotate|--disable|--id]
  deploy-dash.exe --agent boot-status|open-firewall|install-autostart|install-boot-start|uninstall-autostart [--boot-policy previous|all-enabled] [--root <根>] [--remote-ip <网段>] [--store-password] [--apply|--dry-run]
  deploy-dash.exe import-sites <分享链接或口令> [--store-dir <配置目录>]
  deploy-dash.exe export-sites [--no-token] [--store-dir <配置目录>]
  deploy-dash.exe upgrade --source <目录> (--all | --servers <名字,名字>) [--canary] [--yes] [--json] [--watch]
  deploy-dash.exe --self-test [--agent --root <根>]
  deploy-dash.exe --version

  --quiet-if-running 只给 --agent：这个根已经有代理在跑时安静地退出，退出码 0、不打印、不写日志（计划任务用）；不带时退出码 2
  --store-password 只给 --agent install-boot-start：存账户密码（执行时弹系统凭据框），开机起的代理才碰得到网络共享；不写就不存密码（S4U）";

#[derive(Default, Debug)]
#[cfg_attr(not(feature = "remote"), allow(dead_code))]
struct Args {
    serve: bool,
    version: bool,
    help: bool,
    self_test: bool,
    selftest: bool,
    selftest_via_agent: bool,
    selftest_fleet: bool,
    exit_on_stdin_eof: bool,
    no_single_instance: bool,
    dark: bool,
    real: bool,
    mock: bool,
    port: Option<u16>,
    log_dir: Option<PathBuf>,
    work_dir: Option<PathBuf>,
    shots_dir: Option<PathBuf>,
    stack_root: Option<PathBuf>,
    scenario: Option<String>,
    exit_after: Option<u64>,
    /// `--agent`：无窗口的 stack 代理身份。
    agent: bool,
    /// `--agent` 的子命令。
    agent_cmd: Option<String>,
    root: Option<PathBuf>,
    listen: Option<String>,
    no_auth: bool,
    takeover: Option<u32>,
    /// `--agent` 守护进程模式：这个根已经有代理在跑时安静地退出码 0（计划任务用）。
    quiet_if_running: bool,
    key_rotate: bool,
    key_disable: bool,
    key_id_only: bool,
    dry_run: bool,
    /// 安装类子命令真执行（缺省只打印）。
    apply: bool,
    /// `open-firewall` 只放这些对方地址（缺省本网段）。
    remote_ip: Option<String>,
    /// `install-boot-start` 存账户密码（缺省不存，用 S4U）。
    store_password: bool,
    boot_policy: Option<String>,
    /// 不经代理、直接管 stack。
    direct: bool,
}

/// exe 旁边的 deploy-dash.real.toml：`stack_root = "…"`（离线包解开的目录），有它就以真实模式打开。
/// 相对路径（如 `.` / `..`）按 `exe_dir` 拼接，避免从快捷方式或别的工作目录双击时解析跑偏。
fn real_config_root(exe_dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(exe_dir.join("deploy-dash.real.toml")).ok()?;
    text.lines().find_map(|l| {
        let l = l.split('#').next()?.trim();
        let (k, v) = l.split_once('=')?;
        if k.trim() != "stack_root" {
            return None;
        }
        let raw = PathBuf::from(v.trim().trim_matches('"').trim_matches('\''));
        Some(if raw.is_relative() { exe_dir.join(raw) } else { raw })
    })
}

/// 当未显式提供 `deploy-dash.real.toml` 时，若 exe 同级（或上一级，如放在 `agent\` 子目录）就是带 `stack.ps1` 的离线包目录，
/// 自动进入真实模式管理该目录，避免直接双击 `deploy-dash.exe` 落回模拟演示模式。
fn sibling_stack_root(exe_dir: &Path) -> Option<PathBuf> {
    if exe_dir.join("stack.ps1").is_file() {
        return Some(exe_dir.to_path_buf());
    }
    exe_dir.parent().filter(|p| p.join("stack.ps1").is_file()).map(Path::to_path_buf)
}

fn resolve_stack_root(exe_dir: &Path, auto_sibling: bool) -> Option<PathBuf> {
    real_config_root(exe_dir).or_else(|| if auto_sibling { sibling_stack_root(exe_dir) } else { None })
}

fn parse_args_from(raw: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = raw.iter();
    let next_val = |flag: &str, it: &mut std::slice::Iter<'_, String>| -> Result<String, String> {
        it.next().cloned().ok_or_else(|| format!("{flag} 后面缺少参数值"))
    };
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--serve" => a.serve = true,
            "--version" | "-V" => a.version = true,
            "-h" | "--help" => a.help = true,
            "--self-test" => a.self_test = true,
            "--selftest" => a.selftest = true,
            "--selftest-via-agent" => a.selftest_via_agent = true,
            "--selftest-fleet" => a.selftest_fleet = true,
            "--exit-on-stdin-eof" => a.exit_on_stdin_eof = true,
            "--no-single-instance" => a.no_single_instance = true,
            "--dark" => a.dark = true,
            "--real" => a.real = true,
            "--mock" => a.mock = true,
            "--port" => {
                let v = next_val("--port", &mut it)?;
                let p: u16 = v.parse().map_err(|_| format!("--port 要是 1–65535 的整数，收到 {v:?}"))?;
                a.port = Some(p);
            }
            "--log-dir" => a.log_dir = Some(PathBuf::from(next_val("--log-dir", &mut it)?)),
            "--work-dir" => a.work_dir = Some(PathBuf::from(next_val("--work-dir", &mut it)?)),
            "--shots-dir" => a.shots_dir = Some(PathBuf::from(next_val("--shots-dir", &mut it)?)),
            "--stack-root" => a.stack_root = Some(PathBuf::from(next_val("--stack-root", &mut it)?)),
            "--scenario" => a.scenario = Some(next_val("--scenario", &mut it)?),
            "--exit-after" => {
                let v = next_val("--exit-after", &mut it)?;
                let secs: u64 = v.parse().map_err(|_| format!("--exit-after 要是非负整数，收到 {v:?}"))?;
                a.exit_after = Some(secs);
            }
            "--agent" => a.agent = true,
            "--root" => a.root = Some(PathBuf::from(next_val("--root", &mut it)?)),
            "--listen" => a.listen = Some(next_val("--listen", &mut it)?),
            "--no-auth" => a.no_auth = true,
            "--quiet-if-running" => a.quiet_if_running = true,
            "--takeover" => {
                let v = next_val("--takeover", &mut it)?;
                let pid: u32 = v.parse().map_err(|_| format!("--takeover 后面要是正整数 PID，收到 {v:?}"))?;
                if pid == 0 {
                    return Err("--takeover 的 PID 不能为 0".into());
                }
                a.takeover = Some(pid);
            }
            "--rotate" => a.key_rotate = true,
            "--disable" => a.key_disable = true,
            "--id" => a.key_id_only = true,
            "--dry-run" => a.dry_run = true,
            "--apply" => a.apply = true,
            "--remote-ip" => a.remote_ip = Some(next_val("--remote-ip", &mut it)?),
            "--boot-policy" => {
                let val = it.next().ok_or("--boot-policy 需要指定 previous 或 all-enabled")?;
                if !matches!(val.as_str(), "previous" | "all-enabled") || a.boot_policy.replace(val.clone()).is_some() {
                    return Err("--boot-policy 仅可指定一次 previous 或 all-enabled".into());
                }
            }
            "--store-password" => a.store_password = true,
            "--direct" => a.direct = true,
            "show-token" | "rotate-token" | "share-link" | "open-firewall" | "install-autostart" | "install-boot-start"
            | "boot-status" | "uninstall-autostart" | "upgrade-key"
                if a.agent_cmd.is_none() =>
            {
                a.agent_cmd = Some(arg.clone());
            }
            other => return Err(format!("不认识的参数：{other}")),
        }
    }
    if let Some(sub) = &a.agent_cmd
        && !a.agent
    {
        return Err(format!("子命令 {sub} 必须配合 --agent 使用"));
    }
    if (a.key_rotate || a.key_disable || a.key_id_only) && a.agent_cmd.as_deref() != Some("upgrade-key") {
        return Err("--rotate、--disable、--id 只给 --agent upgrade-key 使用".into());
    }
    if a.takeover.is_some() && (!a.agent || a.agent_cmd.is_some()) {
        return Err("--takeover 只给 --agent 守护进程模式使用".into());
    }
    if a.no_auth && !a.agent {
        return Err("--no-auth 只给 --agent 使用".into());
    }
    if a.quiet_if_running && (!a.agent || a.agent_cmd.is_some()) {
        return Err("--quiet-if-running 只给 --agent 守护进程模式使用".into());
    }
    if a.boot_policy.is_some() && a.agent_cmd.as_deref() != Some("install-boot-start") {
        return Err("--boot-policy 只给 install-boot-start 使用".into());
    }
    if a.store_password && a.agent_cmd.as_deref() != Some("install-boot-start") {
        return Err("--store-password 只给 --agent install-boot-start 使用".into());
    }
    if a.real && a.mock {
        return Err("--real 和 --mock 不能同时使用".into());
    }
    Ok(a)
}

/// 缺省放在 exe 旁边的 logs；装在只读目录时退回 %LOCALAPPDATA%（deploy-ui 的做法）。
fn default_log_dir(exe_dir: &Path) -> PathBuf {
    let beside = exe_dir.join("logs");
    if std::fs::create_dir_all(&beside).is_ok() && std::fs::metadata(&beside).is_ok_and(|m| !m.permissions().readonly()) {
        return beside;
    }
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    local.join("AiosDeployDashSpike").join("logs")
}

fn open_log(dir: &Path, name: &str) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(dir)?;
    std::fs::OpenOptions::new().create(true).append(true).open(dir.join(name))
}

fn open_log_with_fallback(primary: &Path, name: &str) -> Option<(std::fs::File, PathBuf)> {
    if let Ok(f) = open_log(primary, name) {
        return Some((f, primary.join(name)));
    }
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("AiosDeployDashSpike")
        .join("logs");
    if let Ok(f) = open_log(&local, name) {
        return Some((f, local.join(name)));
    }
    let tmp = std::env::temp_dir().join("AiosDeployDashSpike").join("logs");
    open_log(&tmp, name).ok().map(|f| (f, tmp.join(name)))
}

/// 离线包目录的规范写法（去掉 `\\?\`）。面板、代理、`--direct` 的互斥量都用它，同一个根才对得上同一个名字。
fn canonical_root(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).map(|p| PathBuf::from(p.display().to_string().trim_start_matches(r"\\?\"))).unwrap_or_else(|_| root.to_path_buf())
}

/// 按规范化 `stack_root` 区分的桌面面板单实例互斥量名称，不同安装根可各自开一个面板。
fn gui_mutex_name(stack_root: Option<&Path>) -> String {
    match stack_root {
        Some(root) => {
            let canon = canonical_root(root);
            let text = canon.display().to_string().replace('/', "\\").trim_start_matches(r"\\?\").to_lowercase();
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in text.as_bytes() {
                h ^= u64::from(*b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            format!("Local\\AiosDeployDashReal-{h:016x}")
        }
        None => INSTANCE_MUTEX.to_string(),
    }
}

/// 真实模式（R5）：缺省经本机代理（没在跑就隐藏拉起，关面板时它留着）；`--direct` 时照旧直接管 stack（计划待定 1 的逃生口）。
#[cfg(feature = "gui")]
#[cfg_attr(not(feature = "remote"), allow(unused_variables))]
fn local_driver(root: &Path, args: &Args, work_dir: &Path, tx: &async_channel::Sender<events::UiEvent>) -> (Box<dyn StackDriver>, Option<AppAgentHandle>) {
    #[cfg(feature = "remote")]
    if !args.direct {
        let mut opts = match data::remote::ensure_local_agent(root) {
            Ok(agent) => {
                let how = if agent.started { "（刚拉起）" } else { "" };
                tracing::info!(target: "app", "启动：PID {}，真实模式经本机代理 127.0.0.1:{}{how}，离线包目录 {}", std::process::id(), agent.port, root.display());
                AgentClientOptions::local(&agent)
            }
            Err(e) => {
                tracing::error!(target: "app", "本机代理没起来：{e}");
                let _ = tx.try_send(events::UiEvent::Notice {
                    kind: events::NoticeKind::Error,
                    title: "本机代理没起来".into(),
                    message: format!("{e}。修好后点横幅上的「重新拉起代理」；急用可以加 --direct 直接管 stack。"),
                });
                AgentClientOptions::new("本机", "127.0.0.1", deploy_dash_proto::DEFAULT_PORT, Token::new(""))
            }
        };
        opts.backoff = fleet_state::backoff;
        let client = AgentClient::new(opts);
        let handle = client.handle();
        return (Box::new(client), Some(handle));
    }
    tracing::info!(target: "app", "启动：PID {}，参数 {:?}，真实模式（直接管 stack），离线包目录 {}", std::process::id(), args, root.display());
    (Box::new(StackCliDriver::new(StackOptions { root: root.to_path_buf(), jobs_dir: work_dir.join("jobs") })), None)
}

#[cfg(feature = "remote")]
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

#[cfg(feature = "remote")]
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

/// `--agent` 身份：无窗口的 stack 代理（REMOTE-ACCESS-DESIGN 3.2、R1 / R5）。退出码：0 正常；1 出错；2 这个根上已经有一个代理。
/// 令牌只在 `show-token` / `rotate-token` 时打印到控制台，别处一律不出现。
#[cfg(feature = "remote")]
fn agent_main(args: &Args, exe_dir: &Path) -> i32 {
    use deploy_agent::install::{self, RemoteIp};
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    // 面板拉代理带 CREATE_NEW_PROCESS_GROUP，Windows 因此给代理设了「不理 Ctrl+C」，还会传给它起的每个进程：
    // stack.ps1 停数据库时发的 Ctrl+C 就没人理，等满 30 秒被直接结束。这里恢复缺省处理，之后起的进程不再继承。
    let ctrl_c_kept = if unsafe { SetConsoleCtrlHandler(None, 0) } != 0 { None } else { Some(std::io::Error::last_os_error()) };

    const INSTALL_SUBS: [&str; 4] = ["open-firewall", "install-autostart", "install-boot-start", "uninstall-autostart"];
    let apply = match install::wants_apply(args.apply, args.dry_run) {
        Ok(apply) => apply,
        Err(msg) => {
            eprintln!("{msg}");
            return 1;
        }
    };
    if (args.apply || args.dry_run) && !args.agent_cmd.as_deref().is_some_and(|s| INSTALL_SUBS.contains(&s)) {
        eprintln!("--apply、--dry-run 只给 open-firewall、install-autostart、install-boot-start、uninstall-autostart");
        return 1;
    }
    let remote = match args.remote_ip.as_deref().map(RemoteIp::parse).transpose() {
        Ok(remote) => remote.unwrap_or_default(),
        Err(msg) => {
            eprintln!("{msg}");
            return 1;
        }
    };
    if args.remote_ip.is_some() && args.agent_cmd.as_deref() != Some("open-firewall") {
        eprintln!("--remote-ip 只给 open-firewall");
        return 1;
    }
    #[cfg(not(windows))]
    if args.agent_cmd.as_deref() == Some("uninstall-autostart") {
        return install::uninstall_autostart(apply);
    }

    let listen = match args.listen.as_deref().map(str::parse::<std::net::SocketAddr>).transpose() {
        Ok(l) => l,
        Err(_) => {
            eprintln!("--listen 要写成「地址:端口」，例如 127.0.0.1:8600");
            return 1;
        }
    };

    if args.self_test {
        if let Some(r) = args.root.clone().or_else(|| resolve_stack_root(exe_dir, true)) {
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
        println!("ok deploy-dash --agent {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    let Some(root) = args.root.clone().or_else(|| resolve_stack_root(exe_dir, true)) else {
        eprintln!("--agent 要给 --root <离线包解开的目录>（或者 exe 旁边有 deploy-dash.real.toml / stack.ps1）");
        return 1;
    };
    let root = canonical_root(&root);
    let task_cmd = args.agent_cmd.as_deref();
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
    if args.no_auth {
        cfg.no_auth = true;
    }
    cfg.quiet_if_running = args.quiet_if_running;
    let program = std::env::current_exe().unwrap_or_else(|_| exe_dir.join("deploy-dash.exe"));
    match args.agent_cmd.as_deref() {
        Some("show-token") => {
            return match install::show_token(&cfg) {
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
            return match install::rotate_token(&cfg) {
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
            return match install::build_local_share_output(&cfg, args.listen.as_deref(), !args.no_auth) {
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
        Some("open-firewall") => return install::open_firewall(cfg.listen.port(), &program, &remote, apply),
        Some("install-autostart") => return install::install_autostart(&cfg, &program, listen.is_some(), apply),
        Some("install-boot-start") => {
            return deploy_agent::boot::configure(&cfg, &program, listen.is_some(), args.store_password, apply, args.boot_policy.as_deref().map(deploy_agent::boot::Policy::parse).transpose().unwrap());
        }
        Some(other) => {
            eprintln!("不认识的子命令 {other}");
            return 1;
        }
        None => {}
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

    let driver: Box<dyn StackDriver> = if args.mock {
        let start = match args.scenario.as_deref() {
            Some("healthy") | Some("incident") => Fixture::RunningHealthy,
            Some("stopped") => Fixture::Stopped,
            _ => Fixture::Unconfigured,
        };
        Box::new(MockDriver::new(MockOptions { start, ports: MockDriver::pick_ports(), root: root.display().to_string() }))
    } else {
        // stack 命令的输出文件放 run\gui\jobs\stack\：run\gui\jobs\ 下是代理自己的 <编号>.log / .result.json
        Box::new(StackCliDriver::new(StackOptions { root: root.clone(), jobs_dir: cfg.jobs_dir().join("stack") }))
    };
    let adapter = agent_adapter::AgentAdapter::new(driver);
    // 其它站点的后端由工厂造，和安装根那个站点用同一种驱动
    let factory = agent_adapter::backend_factory(args.mock);
    // 进程自己的 tracing（Worker 的说明、出错）：写 <根>\logs\gui\agent-worker.log，并经 UiLayer 进代理的 agent 日志来源。
    if let Ok(file) = open_log(&cfg.log_dir(), "agent-worker.log") {
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_writer(Mutex::new(file)).with_ansi(false).with_filter(LevelFilter::INFO))
            .with(ui_layer::UiLayer::new(adapter.events(), Arc::new(AtomicU64::new(0))).with_filter(LevelFilter::INFO));
        tracing::subscriber::set_global_default(subscriber).ok();
    }
    let what = if args.mock { "模拟数据" } else { "真实服务（stack）" };
    tracing::info!(target: "app", "代理启动：PID {}，根 {}，听 {}，{what}", std::process::id(), root.display(), cfg.listen);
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
    let ran = deploy_agent::run_agent_with_factory(cfg, Box::new(adapter), Some(factory), takeover_guard);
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

#[cfg(feature = "remote")]
fn unique_site_name(existing: &[client_store::ServerEntry], desired: &str, fallback_ep: &str) -> String {
    let base_name = {
        let t = desired.trim();
        if t.is_empty() { fallback_ep.to_string() } else { t.chars().take(64).collect() }
    };
    if !existing.iter().any(|s| s.name == base_name) {
        return base_name;
    }
    for n in 2..=999 {
        let cand = format!("{base_name} ({n})");
        if !existing.iter().any(|s| s.name == cand) {
            return cand;
        }
    }
    format!("{base_name}-{}", std::process::id())
}

#[cfg(feature = "remote")]
fn import_sites_into_store(store: &client_store::ClientStore, raw_share: &str) -> Result<(usize, usize, PathBuf), String> {
    use deploy_agent::install::{normalize_share_endpoint, parse_share_input};
    let items = parse_share_input(raw_share)?;
    let loaded = store.load_servers();
    if loaded.read_only {
        return Err(loaded.notes.first().cloned().unwrap_or_else(|| "servers.toml 当前只读，无法写入".into()));
    }
    let mut list = loaded.value;
    let mut added = 0usize;
    let mut updated = 0usize;
    for it in items {
        let (_, store_addr, port) = normalize_share_endpoint(&it.base)?;
        let ep = client_store::endpoint(&store_addr, port);
        if let Some(prev) = list.servers.iter_mut().find(|s| s.endpoint().eq_ignore_ascii_case(&ep)) {
            if !it.name.trim().is_empty() {
                prev.name = it.name.trim().chars().take(64).collect();
            }
            if !it.note.trim().is_empty() {
                prev.note = it.note.trim().chars().take(120).collect();
            }
            if !it.token.trim().is_empty() {
                prev.token = client_store::StoredToken::Present(client_store::Secret::new(it.token.trim()));
            }
            updated += 1;
        } else {
            let name = unique_site_name(&list.servers, &it.name, &ep);
            let tok = if it.token.trim().is_empty() {
                client_store::StoredToken::None
            } else {
                client_store::StoredToken::Present(client_store::Secret::new(it.token.trim()))
            };
            let order = (list.servers.len() + 1) as u32;
            list.servers.push(client_store::ServerEntry {
                name,
                address: store_addr,
                port,
                token: tok,
                note: it.note.trim().chars().take(120).collect(),
                order,
                upgrade_key: client_store::StoredToken::None,
                auto_upgrade: false,
                ..Default::default()
            });
            added += 1;
        }
    }
    store.save_servers(&list)?;
    Ok((added, updated, store.servers_path()))
}

#[cfg(feature = "remote")]
fn export_sites_from_store(store: &client_store::ClientStore, with_token: bool) -> Result<(usize, String, String), String> {
    use deploy_agent::install::{SiteShareItem, encode_share_bundle};
    let loaded = store.load_servers();
    if loaded.value.servers.is_empty() {
        return Err(format!("{} 中还没有保存任何服务器站点", store.servers_path().display()));
    }
    let items: Vec<SiteShareItem> = loaded
        .value
        .servers
        .iter()
        .map(|s| {
            let base = if s.address.starts_with("https://") {
                s.endpoint()
            } else {
                format!("http://{}", s.endpoint())
            };
            let tok = if with_token {
                s.token.secret().map(|sec| sec.expose().to_string()).unwrap_or_default()
            } else {
                String::new()
            };
            SiteShareItem {
                base,
                name: s.name.clone(),
                note: s.note.clone(),
                token: tok,
            }
        })
        .collect();
    let (code, link) = encode_share_bundle(&items, with_token, "http://127.0.0.1:8600")?;
    Ok((items.len(), code, link))
}

#[cfg(feature = "remote")]
fn run_sites_sync_cli(sub: &str, rest: &[String]) -> i32 {
    let mut store_dir: Option<PathBuf> = None;
    let mut no_token = false;
    let mut share_arg: Option<String> = None;
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--store-dir" => {
                let Some(d) = it.next() else {
                    eprintln!("--store-dir 后面要给目录");
                    return 1;
                };
                store_dir = Some(PathBuf::from(d));
            }
            "--no-token" => no_token = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other if sub == "import-sites" && share_arg.is_none() && !other.starts_with('-') => {
                share_arg = Some(other.to_string());
            }
            other => {
                eprintln!("不认识的参数：{other}\n\n{USAGE}");
                return 1;
            }
        }
    }
    let Some(store) = store_dir.map(client_store::ClientStore::at).or_else(client_store::ClientStore::user_default) else {
        eprintln!("取不到 %LOCALAPPDATA% 目录，请用 --store-dir 指定配置目录");
        return 1;
    };
    if sub == "import-sites" {
        let Some(raw) = share_arg else {
            eprintln!("用法：deploy-dash.exe import-sites <分享链接或口令>");
            return 1;
        };
        match import_sites_into_store(&store, &raw) {
            Ok((added, updated, path)) => {
                println!("站点同步完成（新增 {added} 台，更新 {updated} 台）→ {}", path.display());
                0
            }
            Err(e) => {
                eprintln!("导入站点失败：{e}");
                1
            }
        }
    } else {
        match export_sites_from_store(&store, !no_token) {
            Ok((n, code, link)) => {
                println!("共导出 {n} 台站点（{}）：", if no_token { "不含令牌" } else { "含可解密令牌" });
                println!("客户机导入链接：{link}");
                println!("通用分享口令：  {code}");
                0
            }
            Err(e) => {
                eprintln!("导出站点失败：{e}");
                1
            }
        }
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if matches!(argv.first().map(String::as_str), Some("import-sites" | "export-sites")) {
        winsys::attach_parent_console();
        #[cfg(feature = "remote")]
        {
            let code = run_sites_sync_cli(&argv[0], &argv[1..]);
            std::process::exit(code);
        }
        #[cfg(not(feature = "remote"))]
        {
            eprintln!("这个 deploy-dash 编译时没带 remote 特性，没有站点导入导出子命令");
            std::process::exit(1);
        }
    }
    if argv.first().map(String::as_str) == Some("upgrade") {
        winsys::attach_parent_console();
        #[cfg(feature = "remote")]
        {
            let code = upgrade_cli::run(&argv[1..]);
            std::process::exit(code);
        }
        #[cfg(not(feature = "remote"))]
        {
            eprintln!("这个 deploy-dash 编译时没带 remote 特性，没有 upgrade 子命令");
            std::process::exit(1);
        }
    }

    let args = match parse_args_from(&argv) {
        Ok(a) => a,
        Err(msg) => {
            winsys::attach_parent_console();
            eprintln!("{msg}\n\n{USAGE}");
            std::process::exit(1);
        }
    };
    let console = if args.serve || args.version || args.help || args.agent || args.self_test {
        winsys::attach_parent_console()
    } else {
        "界面模式，不挂控制台"
    };
    let exe = std::env::current_exe().unwrap_or_default();
    let exe_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let log_dir = args.log_dir.clone().unwrap_or_else(|| default_log_dir(&exe_dir));

    if args.help {
        println!("{USAGE}");
        return;
    }

    if args.version {
        #[cfg(feature = "gui")]
        println!("deploy-dash {}（gui=on，gpui-kit main b003decb / gpui-pre 0.3.12）", env!("CARGO_PKG_VERSION"));
        #[cfg(not(feature = "gui"))]
        println!("deploy-dash {}（gui=off，默认不编译 gpui-kit）", env!("CARGO_PKG_VERSION"));
        println!("程序目录：{}", exe_dir.display());
        println!("日志目录：{}", log_dir.display());
        println!("控制台：{console}");
        return;
    }

    #[cfg(feature = "remote")]
    if args.agent {
        std::process::exit(agent_main(&args, &exe_dir));
    }
    #[cfg(not(feature = "remote"))]
    if args.agent {
        eprintln!("这个 deploy-dash 编译时没带 remote 特性，没有 --agent 身份");
        std::process::exit(1);
    }

    if args.self_test {
        println!("ok deploy-dash {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.serve {
        let port = args.port.unwrap_or(5390);
        let file_opt = open_log_with_fallback(&log_dir, &format!("serve-{port}.log"));
        if let Some((file, _)) = file_opt {
            let subscriber = tracing_subscriber::registry()
                .with(tracing_subscriber::fmt::layer().with_writer(std::io::stdout).with_ansi(false).with_filter(LevelFilter::INFO))
                .with(tracing_subscriber::fmt::layer().with_writer(Mutex::new(file)).with_ansi(false).with_filter(LevelFilter::INFO));
            tracing::subscriber::set_global_default(subscriber).ok();
        } else {
            eprintln!("警告：无法打开日志文件（{}），仅输出到标准输出", log_dir.display());
            let subscriber = tracing_subscriber::registry()
                .with(tracing_subscriber::fmt::layer().with_writer(std::io::stdout).with_ansi(false).with_filter(LevelFilter::INFO));
            tracing::subscriber::set_global_default(subscriber).ok();
        }
        let cfg = backend::BackendConfig { port, log_interval: Duration::from_millis(200), log_batch: 1, log_total: None };
        if let Err(e) = backend::run_serve_mode(cfg, args.exit_on_stdin_eof) {
            tracing::error!(target: "backend", "后端退出：{e:#}");
            std::process::exit(1);
        }
        return;
    }

    #[cfg(not(feature = "gui"))]
    {
        winsys::attach_parent_console();
        let msg = "当前 deploy-dash 构建未启用桌面 GUI 特性（默认关闭 gpui-kit 编译）。\n请使用 Web 控制面板（运行 stack-dashboard.cmd 或 deploy-dash-agent.exe），或添加 `--features gui` 重新编译桌面界面。";
        eprintln!("{msg}");
        std::process::exit(1);
    }

    #[cfg(feature = "gui")]
    {
    let stack_root = if args.mock { None } else { args.stack_root.clone().or_else(|| resolve_stack_root(&exe_dir, !args.selftest)) };
    let real = stack_root.is_some();
    let title = if real { WINDOW_TITLE_REAL } else { WINDOW_TITLE };
    let mutex_name = gui_mutex_name(stack_root.as_deref());
    let _instance = if args.no_single_instance {
        None
    } else {
        match winsys::acquire_single_instance(&mutex_name) {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => {
                winsys::attach_parent_console();
                let how = match winsys::activate_window_by_title(title) {
                    winsys::Activation::Foreground => "已把它切到前台",
                    winsys::Activation::Refused => "找到了它的窗口，但系统不允许本进程切前台",
                    winsys::Activation::NotFound => "但没找到它的窗口",
                };
                println!("已有一个部署面板在运行，{how}。");
                std::process::exit(2);
            }
            Err(e) => {
                eprintln!("单实例检查失败：{e:#}");
                None
            }
        }
    };

    let (tx, rx) = async_channel::bounded(200_000);
    let dropped = Arc::new(AtomicU64::new(0));
    let log_file = open_log_with_fallback(&log_dir, "deploy-dash.log");
    let effective_log_dir = log_file.as_ref().and_then(|(_, p)| p.parent().map(Path::to_path_buf)).unwrap_or_else(|| log_dir.clone());
    if let Some((file, _)) = log_file {
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_writer(Mutex::new(file)).with_ansi(false).with_filter(LevelFilter::INFO))
            .with(ui_layer::UiLayer::new(tx.clone(), dropped.clone()).with_filter(LevelFilter::INFO));
        tracing::subscriber::set_global_default(subscriber).ok();
    } else {
        let subscriber = tracing_subscriber::registry()
            .with(ui_layer::UiLayer::new(tx.clone(), dropped.clone()).with_filter(LevelFilter::INFO));
        tracing::subscriber::set_global_default(subscriber).ok();
        let _ = tx.try_send(events::UiEvent::Notice {
            kind: events::NoticeKind::Warning,
            title: "日志文件未打开".into(),
            message: format!("无法写入 {}，本次运行仅在界面日志区保留输出。", log_dir.display()),
        });
    }

    let (start, extra) = match args.scenario.as_deref() {
        Some("healthy") => (Fixture::RunningHealthy, None),
        Some("incident") => (Fixture::RunningHealthy, Some(Fault::FieldIncident)),
        Some("stopped") => (Fixture::Stopped, None),
        _ => (Fixture::Unconfigured, None),
    };
    let work_dir = args.work_dir.clone().unwrap_or_else(|| exe_dir.clone());
    std::fs::create_dir_all(&work_dir).ok();
    let selftest_exit = Arc::new(AtomicI32::new(0));
    let opts = AppOptions {
        shots_dir: args.shots_dir.clone().unwrap_or_else(|| work_dir.join("shots")),
        work_dir: work_dir.clone(),
        selftest: args.selftest,
        selftest_exit: selftest_exit.clone(),
        initial_fault: if real { None } else { extra },
        dark: args.dark,
        real,
        local_root: stack_root.as_deref().map(canonical_root),
        title,
    };
    // `--direct` 时占住代理的互斥量，活到面板退出；互斥量按根路径取名，所以和代理一样先规范化路径
    #[cfg(feature = "remote")]
    let _agent_lock = match &stack_root {
        Some(root) if args.direct => match deploy_agent::sys::acquire_single_instance(&deploy_agent::sys::instance_mutex_names(&canonical_root(root))) {
            Ok(Some(guard)) => {
                if let Some(n) = guard.note() {
                    tracing::warn!(target: "app", "{n}");
                }
                Some(guard)
            }
            Ok(None) => {
                let _ = tx.try_send(events::UiEvent::Notice {
                    kind: events::NoticeKind::Error,
                    title: "直接模式和代理撞了".into(),
                    message: "这个根上的代理正在跑：直接模式会和它各起一套 Worker（首启暂停、生成前恢复队列会各做一遍）。先结束代理再用 --direct。".into(),
                });
                None
            }
            Err(_) => None,
        },
        _ => None,
    };
    let (driver, local_handle): (Box<dyn StackDriver>, _) = match &stack_root {
        Some(root) => local_driver(&canonical_root(root), &args, &work_dir, &tx),
        None => {
            let ports = MockDriver::pick_ports();
            tracing::info!(target: "app", "启动：PID {}，参数 {:?}，模拟端口 {:?}", std::process::id(), args, ports);
            (Box::new(MockDriver::new(MockOptions { start, ports, root: "D:\\AIOS".into() })), None)
        }
    };
    let focus_window = !args.selftest;
    let exit_after = args.exit_after;
    let exit_flag = selftest_exit.clone();
    let log_dir_for_err = effective_log_dir;

    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(move |cx| {
        gpui_kit::init(cx);
        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(1280.), px(800.))),
            focus: focus_window,
            ..TitleBar::window_options()
        };
        if let Err(e) = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| DashApp::new(opts, driver, local_handle, rx, tx, dropped, window, cx))
        }) {
            let msg = format!("打不开程序窗口：{e:#}\n\n日志目录：{}", log_dir_for_err.display());
            tracing::error!(target: "app", "{msg}");
            winsys::attach_parent_console();
            eprintln!("{msg}");
            if focus_window {
                winsys::show_error_box("AIOS 部署面板", &msg);
            }
            exit_flag.store(1, Ordering::Relaxed);
            cx.quit();
            return;
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        if let Some(secs) = exit_after {
            cx.spawn(async move |cx| {
                cx.background_executor().timer(Duration::from_secs(secs)).await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });

    let code = selftest_exit.load(Ordering::Relaxed);
    if code != 0 {
        std::process::exit(code);
    }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Args, INSTANCE_MUTEX, gui_mutex_name, parse_args_from};

    fn parse(s: &str) -> Result<Args, String> {
        parse_args_from(&s.split_whitespace().map(str::to_string).collect::<Vec<_>>())
    }

    #[test]
    fn parses_agent_subcommands_takeover_and_self_test() {
        let uk = parse("--agent upgrade-key --root D:\\pkg --rotate").unwrap();
        assert!(uk.agent && uk.key_rotate && uk.agent_cmd.as_deref() == Some("upgrade-key"));

        let tk = parse("--agent --root D:\\pkg --takeover 4321 --no-auth").unwrap();
        assert!(tk.agent && tk.no_auth && tk.takeover == Some(4321));

        let st = parse("--self-test").unwrap();
        assert!(st.self_test);

        let sf = parse("--selftest --selftest-fleet --work-dir D:\\w --shots-dir D:\\s").unwrap();
        assert!(sf.selftest && sf.selftest_fleet);
    }

    #[test]
    fn rejects_unknown_positional_args_and_invalid_combinations() {
        assert!(parse("--agent bogus-cmd --root D:\\pkg").unwrap_err().contains("不认识的参数"));
        assert!(parse("--unknown-flag").unwrap_err().contains("不认识的参数"));
        assert!(parse("--agent --takeover 0 --root D:\\pkg").unwrap_err().contains("不能为 0"));
        assert!(parse("upgrade-key --root D:\\pkg").unwrap_err().contains("--agent"));
        assert!(parse("--real --mock").unwrap_err().contains("不能同时"));
    }

    #[test]
    fn quiet_if_running_is_only_for_the_agent_daemon() {
        let q = parse("--agent --root D:\\pkg --quiet-if-running").unwrap();
        assert!(q.agent && q.quiet_if_running);
        assert!(parse("--quiet-if-running").unwrap_err().contains("--agent"));
        assert!(parse("--agent show-token --root D:\\pkg --quiet-if-running").unwrap_err().contains("守护进程模式"));
        assert!(super::USAGE.contains("--quiet-if-running"));
    }

    #[test]
    fn store_password_is_only_for_install_boot_start() {
        let b = parse("--agent install-boot-start --root D:\\pkg --store-password").unwrap();
        assert_eq!(b.agent_cmd.as_deref(), Some("install-boot-start"));
        assert!(b.store_password && !b.apply);
        assert!(parse("install-boot-start --root D:\\pkg").unwrap_err().contains("--agent"));
        assert!(parse("--agent install-autostart --store-password").unwrap_err().contains("只给 --agent install-boot-start"));
        assert!(parse("--store-password").is_err());
        assert!(super::USAGE.contains("install-boot-start") && super::USAGE.contains("--store-password"));
    }

    #[test]
    fn real_mutex_name_varies_by_canonical_root() {
        let a = gui_mutex_name(Some(Path::new("D:\\stack-a")));
        let b = gui_mutex_name(Some(Path::new("d:/STACK-A")));
        let c = gui_mutex_name(Some(Path::new("D:\\stack-b")));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(gui_mutex_name(None), INSTANCE_MUTEX);
    }

    #[test]
    fn resolves_relative_real_toml_and_sibling_stack_root() {
        let dir = std::env::temp_dir().join(format!("deploy-dash-main-test-{}", std::process::id()));
        let sub = dir.join("agent");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&sub).unwrap();

        assert!(super::resolve_stack_root(&dir, true).is_none());

        std::fs::write(dir.join("stack.ps1"), "# test").unwrap();
        assert_eq!(super::resolve_stack_root(&dir, true), Some(dir.clone()));
        assert_eq!(super::resolve_stack_root(&sub, true), Some(dir.clone()));
        assert!(super::resolve_stack_root(&dir, false).is_none());

        std::fs::write(sub.join("deploy-dash.real.toml"), "stack_root = \"..\"\n").unwrap();
        assert_eq!(super::real_config_root(&sub), Some(sub.join("..")));
        assert_eq!(super::resolve_stack_root(&sub, false), Some(sub.join("..")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "remote")]
    #[test]
    fn import_and_export_sites_roundtrip_via_client_store() {
        let dir = std::env::temp_dir().join(format!("deploy-dash-sites-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = super::client_store::ClientStore::at(&dir);

        let items = vec![
            deploy_agent::install::SiteShareItem {
                base: "http://192.168.1.20:8600".into(),
                name: "二号车间服".into(),
                note: "主库".into(),
                token: "tok_secret_123".into(),
            },
            deploy_agent::install::SiteShareItem {
                base: "10.0.0.12:8601".into(),
                name: "测试服".into(),
                note: String::new(),
                token: "tok_beta_456".into(),
            },
        ];
        let (code, _) = deploy_agent::install::encode_share_bundle(&items, true, "http://127.0.0.1:8600").unwrap();
        let (added, updated, _) = super::import_sites_into_store(&store, &code).unwrap();
        assert_eq!((added, updated), (2, 0));

        // 不带令牌再次导入同一站点时保留本地已有 DPAPI 加密令牌
        let (_, no_tok_link) = deploy_agent::install::encode_share_bundle(
            &[deploy_agent::install::SiteShareItem {
                base: "http://192.168.1.20:8600".into(),
                name: "二号车间服-改名".into(),
                note: String::new(),
                token: String::new(),
            }],
            false,
            "http://127.0.0.1:8600",
        )
        .unwrap();
        let (added2, updated2, _) = super::import_sites_into_store(&store, &no_tok_link).unwrap();
        assert_eq!((added2, updated2), (0, 1));

        let (count, exported_code, _) = super::export_sites_from_store(&store, true).unwrap();
        assert_eq!(count, 2);
        let round = deploy_agent::install::parse_share_input(&exported_code).unwrap();
        assert_eq!(round[0].name, "二号车间服-改名");
        assert_eq!(round[0].token, "tok_secret_123", "不含令牌的导入不得清空本地已存令牌");
        assert_eq!(round[1].base, "http://10.0.0.12:8601");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
