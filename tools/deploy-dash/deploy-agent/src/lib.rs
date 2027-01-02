//! 部署面板的 stack 代理（服务端半边，设计 REMOTE-ACCESS-DESIGN.md 第 3、4、6 节）。
//!
//! - [`AgentBackend`]：数据来源接口，和面板的 `StackDriver` 一一对上（见 `backend.rs` 的对照表）。
//!   一个站点一个后端：安装根那个站点的直接交给代理，其它站点的由 [`BackendFactory`] 造（规范 042）。
//! - [`run_agent`] / [`start_agent`]（带工厂的是 [`run_agent_with_factory`] / [`start_agent_with_factory`]）：HTTP/1.1 服务层（`httparse` + tokio 手写，不开 hyper 的 server 特性）：
//!   Bearer 鉴权（常量时间比较）、快照长轮询、每来源 5,000 行日志环、任务表（落盘、重启读回）、审计。
//! - [`mock::MockBackend`]：模拟数据（照 deploy-dash `data\mock.rs` 的场景和故障注入抄的逻辑）。
//! - [`install`]：`open-firewall`、`install-autostart`、`show-token`、`rotate-token`。
//!
//! 协议类型在 `deploy-dash-proto`（`schema = 1`），从这里 re-export 成 [`proto`]。

pub mod audit;
pub mod backend;
pub mod boot;
pub mod broker;
pub mod collab;
pub mod config;
pub mod config_apply;
pub mod db_access;
pub mod db_admin;
mod db_legacy_export;
mod db_migration;
pub mod db_mock;
pub mod e3d_list;
pub mod fsx;
pub mod http;
pub mod init_run;
mod model_pair;
pub mod install;
pub mod jobs;
pub mod meta_rules;
pub mod mock;
pub mod mock_rooms;
pub mod name_diff;
pub mod project_meta;
pub mod ring;
pub mod room_list;
pub mod rs_forward;
pub mod rule_check;
pub mod server;
pub mod sites;
pub mod stack_cli;
pub mod stackcfg;
mod resources;
pub mod state;
pub mod surreal_cbor;
pub mod svc_upgrade;
pub mod sys;
pub mod tail;
pub mod takeover;
pub mod timefmt;
pub mod token;
pub mod upgrade_apply;
mod upgrade_archive;
pub mod upgrade_http;
pub mod upgrade_key;
pub mod upgrade_run;
pub mod upgrade_store;
pub mod watchdog;

pub use backend::*;
pub use config::AgentConfig;
pub use deploy_dash_proto as proto;
pub use server::{AgentHandle, AlreadyRunning, start_agent, start_agent_with_factory};
pub use takeover::{TakeoverFailed, TakeoverGuard, wait_for_takeover};

/// 代理版本（`/v1/ping` 的 `agent_version`）。
pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 启动参数是否带有 `--takeover`（由旧代理自更新拉起接管端口）。
pub fn has_takeover_flag() -> bool {
    std::env::args().any(|a| a == "--takeover")
}

/// 运行目录下是否存在待接管的 `handover.json`。
pub fn handover_pending(root: &std::path::Path) -> bool {
    upgrade_http::handover_path(root).is_file()
}

/// 起代理，一直跑到进程被结束。阻塞当前线程。
///
/// 依次：端口不在保护名单里（含 stack.toml `[guard] protect_ports`）→ 单实例互斥量（见 [`acquire_instance`]；已有一个在跑 → 返回
/// [`AlreadyRunning`]，调用方以退出码 2 退出；配置了 `quiet_if_running` 时直接返回 `Ok(())`）→ 起 tokio（2 个工作线程）→ 交由 `server` 监听。
/// 状态随时落盘（任务结果、审计），所以被直接结束（Ctrl+C、任务管理器）也不丢东西；服务归 stack 管，照常跑。
pub fn run_agent(config: AgentConfig, backend: Box<dyn AgentBackend>) -> anyhow::Result<()> {
    run_agent_with_guard(config, backend, None)
}

/// 同 [`run_agent`]，单实例互斥量由调用方先拿好交进来：交给服务端保管，交接时由它放掉。
/// （握在调用方手里的互斥量交接时放不掉，这样起来的代理就再也升级不了——见 [`takeover`]。）
pub fn run_agent_with_guard(
    config: AgentConfig,
    backend: Box<dyn AgentBackend>,
    pre_guard: Option<sys::InstanceGuard>,
) -> anyhow::Result<()> {
    run_inner(config, backend, None, pre_guard, false)
}

/// 接管起来的代理用：把 [`wait_for_takeover`] 等到的结果交进来。
/// 拿到了互斥量就同 [`run_agent_with_guard`]；旧代理放不掉的（[`TakeoverGuard::Later`]）不等它，先起来接管端口，旧进程退出后补拿。
pub fn run_agent_after_takeover(config: AgentConfig, backend: Box<dyn AgentBackend>, guard: TakeoverGuard) -> anyhow::Result<()> {
    run_agent_with_factory(config, backend, None, Some(guard))
}

/// 同 [`run_agent`]，外加两样可以不给的：
///
/// - `factory`：造其它站点后端的工厂。给了，这个代理才能有多个站点；`backend` 还是安装根那个站点的。
/// - `takeover`：接管起来的代理把 [`wait_for_takeover`] 等到的结果交进来，同 [`run_agent_after_takeover`]。
pub fn run_agent_with_factory(
    config: AgentConfig,
    backend: Box<dyn AgentBackend>,
    factory: Option<BackendFactory>,
    takeover: Option<TakeoverGuard>,
) -> anyhow::Result<()> {
    match takeover {
        None => run_inner(config, backend, factory, None, false),
        Some(TakeoverGuard::Held(g)) => run_inner(config, backend, factory, Some(g), false),
        Some(TakeoverGuard::Later) => run_inner(config, backend, factory, None, true),
    }
}

/// 单实例互斥量，照 [`run_agent`] 的规矩拿：带 `--takeover` 或有交接单时最多等 15 秒接管；配置不要单实例时不拿，给 `None`。
/// 已经有一个在跑：[`AlreadyRunning`]。
///
/// 带 `--quiet-if-running` 的入口在清旧 exe、写自己的日志之前先用它拿好锁，再以 [`TakeoverGuard::Held`] 交给 [`run_agent_with_factory`]：
/// 计划任务每 5 分钟起一次，已经在跑时一行日志也不留。
pub fn acquire_instance(config: &AgentConfig) -> anyhow::Result<Option<sys::InstanceGuard>> {
    if !config.single_instance {
        return Ok(None);
    }
    let names = sys::instance_mutex_names(&config.root);
    let takeover = has_takeover_flag() || handover_pending(&config.root);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(if takeover { takeover::TAKEOVER_WAIT_SECS } else { 0 });
    loop {
        match sys::acquire_single_instance(&names)? {
            Some(g) => return Ok(Some(g)),
            None if takeover && std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            None => return Err(AlreadyRunning.into()),
        }
    }
}

fn run_inner(
    config: AgentConfig,
    backend: Box<dyn AgentBackend>,
    factory: Option<BackendFactory>,
    pre_guard: Option<sys::InstanceGuard>,
    guard_later: bool,
) -> anyhow::Result<()> {
    let protect = config::stack_protect_ports(&config.stack_toml_path());
    config.check_listen(&protect)?;
    let guard = if let Some(g) = pre_guard {
        Some(g)
    } else if guard_later {
        None
    } else {
        match acquire_instance(&config) {
            Err(e) if config.quiet_if_running && e.is::<AlreadyRunning>() => return Ok(()),
            got => got?,
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().thread_name("deploy-agent").build()?;
    rt.block_on(async move {
        let handle = server::start_agent_with_guard(config, backend, factory, guard).await?;
        if guard_later {
            handle.take_instance_guard_later();
        }
        handle.wait().await;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("deploy-agent-lib-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// 一个空的根，外加它的单实例互斥量：拿在测试手里，就是「这个根上已经有一个代理在跑」。
    fn root_with_agent_running(tag: &str) -> (AgentConfig, sys::InstanceGuard) {
        let mut cfg = AgentConfig::new(empty_root(tag));
        cfg.listen = std::net::SocketAddr::from(([127, 0, 0, 1], 18697));
        let held = sys::acquire_single_instance(&sys::instance_mutex_names(&cfg.root)).unwrap().expect("新建的根上不该已经有代理");
        (cfg, held)
    }

    fn mock_backend() -> Box<dyn AgentBackend> {
        Box::new(mock::MockBackend::new(mock::MockOptions::default()))
    }

    fn leftovers(root: &std::path::Path) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(root).unwrap().map(|e| e.unwrap().path()).collect()
    }

    #[test]
    fn already_running_is_an_error_without_quiet_if_running() {
        let (cfg, _held) = root_with_agent_running("loud");
        let root = cfg.root.clone();
        let err = run_agent(cfg, mock_backend()).unwrap_err();
        assert!(err.is::<AlreadyRunning>(), "{err:#}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quiet_if_running_returns_ok_and_leaves_nothing_behind() {
        let (mut cfg, _held) = root_with_agent_running("quiet");
        cfg.quiet_if_running = true;
        let root = cfg.root.clone();
        run_agent(cfg.clone(), mock_backend()).expect("已经在跑时安静地退");
        assert_eq!(leftovers(&root), Vec::<std::path::PathBuf>::new(), "不写日志、不建运行目录");
        assert!(acquire_instance(&cfg).err().is_some_and(|e| e.is::<AlreadyRunning>()), "锁还在原来那个代理手里");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn acquire_instance_takes_the_root_lock_once() {
        let mut cfg = AgentConfig::new(empty_root("acquire"));
        let first = acquire_instance(&cfg).unwrap();
        assert!(first.is_some());
        assert!(acquire_instance(&cfg).err().is_some_and(|e| e.is::<AlreadyRunning>()));
        cfg.single_instance = false;
        assert!(acquire_instance(&cfg).unwrap().is_none(), "不要单实例时不拿");
        cfg.single_instance = true;
        drop(first);
        assert!(acquire_instance(&cfg).unwrap().is_some(), "放了以后又能拿");
        let _ = std::fs::remove_dir_all(&cfg.root);
    }
}
