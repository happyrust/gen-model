//! 自更新交接里「新代理接管」这一半的等待：`--takeover <旧 PID>` 起来后等旧代理让位（设计第 6 节）。
//!
//! 正常的旧代理在拉起新代理之前，就把监听端口和单实例互斥量都放掉了，这里第一下就拿得到。
//!
//! 但「自己就是接管起来的」旧版本代理把互斥量握在入口函数里（没交给服务端保管），交接时放不掉，只有进程退出才放；
//! 而它要等新代理在端口上应答了才肯退出。两边互相等：以前新代理等满 15 秒以退出码 2 退出，旧代理换回去，
//! 这种代理于是只能被升级一次。现在：互斥量等过一小会儿还拿不到、旧进程还在、端口却已经让出来，就认定是这种情形，
//! 回 [`TakeoverGuard::Later`]——先起来接管端口，旧进程一退出就把互斥量补拿回来（`AgentHandle::take_instance_guard_later`）。
//! 端口还被占着、或者旧进程已经不在了（那就是别的代理占着互斥量），照旧等到超时、以退出码 2 退出。

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use crate::config::AgentConfig;
use crate::sys;

/// 等旧代理让位最多等多久。旧代理那边等新代理应答 `/v1/ping` 是 20 秒，这里要短于它。
pub const TAKEOVER_WAIT_SECS: u64 = 15;

/// 互斥量拿不到时，等过这么久才去看「是不是放不掉」。正常的旧代理在拉起我们之前就放了，用不着等。
const STUCK_GRACE: Duration = Duration::from_secs(3);

/// 接管时单实例互斥量的着落。
pub enum TakeoverGuard {
    /// 拿到了：交给服务端保管，下次交接时由它放掉。
    Held(sys::InstanceGuard),
    /// 旧代理放不掉（见模块说明）：先起来接管端口，等它退出后补拿。
    Later,
}

/// 没等到：`.0` 是进程该用的退出码（2 = 互斥量一直被占着，1 = 别的错），`.1` 是给人看的话。
#[derive(Debug)]
pub struct TakeoverFailed(pub i32, pub String);

/// `--takeover <旧 PID>` 起来时等旧代理让位：先等单实例互斥量，再等监听端口。
///
/// `old_alive` 由调用方给：旧进程还在不在（代理库不自己查进程）。
pub fn wait_for_takeover(config: &AgentConfig, old_pid: u32, old_alive: &dyn Fn() -> bool) -> Result<TakeoverGuard, TakeoverFailed> {
    wait_with(&sys::instance_mutex_name(&config.root), config.listen, old_pid, old_alive, STUCK_GRACE, Duration::from_secs(TAKEOVER_WAIT_SECS))
}

fn wait_with(
    mutex_name: &str,
    listen: SocketAddr,
    old_pid: u32,
    old_alive: &dyn Fn() -> bool,
    grace: Duration,
    total: Duration,
) -> Result<TakeoverGuard, TakeoverFailed> {
    let started = Instant::now();
    let port_free = || std::net::TcpListener::bind(listen).is_ok();
    let guard = loop {
        match sys::acquire_single_instance(mutex_name) {
            Ok(Some(g)) => break TakeoverGuard::Held(g),
            Ok(None) => {
                if started.elapsed() >= grace && old_alive() && port_free() {
                    break TakeoverGuard::Later;
                }
                if started.elapsed() >= total {
                    return Err(TakeoverFailed(2, format!("接管超时：旧代理（PID {old_pid}）在 {} 秒内未释放单实例互斥量", total.as_secs())));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(TakeoverFailed(1, format!("拿单实例互斥量失败：{e}"))),
        }
    };
    // 再等旧代理释放监听端口
    loop {
        match std::net::TcpListener::bind(listen) {
            Ok(probe) => {
                drop(probe);
                break;
            }
            Err(_) if started.elapsed() < total => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                return Err(TakeoverFailed(1, format!("接管超时：旧代理（PID {old_pid}）在 {} 秒内未释放端口 {listen}：{e}", total.as_secs())));
            }
        }
    }
    Ok(guard)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn name(tag: &str) -> String {
        format!("Local\\AiosDeployDashAgent-takeover-test-{tag}-{}", std::process::id())
    }

    /// 一个眼下没人听的本机地址。
    fn free_addr() -> SocketAddr {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
    }

    #[test]
    fn a_free_mutex_is_taken_at_once() {
        let t = Instant::now();
        let r = wait_with(&name("free"), free_addr(), 1, &|| true, Duration::from_millis(300), Duration::from_secs(3)).unwrap();
        assert!(matches!(r, TakeoverGuard::Held(_)));
        assert!(t.elapsed() < Duration::from_millis(300), "拿得到就不该等");
    }

    #[test]
    fn a_stuck_mutex_with_the_port_given_up_goes_ahead_without_it() {
        let n = name("stuck");
        let _old = sys::acquire_single_instance(&n).unwrap().unwrap();
        let t = Instant::now();
        let r = wait_with(&n, free_addr(), 1, &|| true, Duration::from_millis(300), Duration::from_secs(5)).unwrap();
        assert!(matches!(r, TakeoverGuard::Later));
        assert!(t.elapsed() >= Duration::from_millis(300), "要先等过宽限");
        assert!(t.elapsed() < Duration::from_secs(3), "不该等到超时");
    }

    #[test]
    fn a_stuck_mutex_while_the_port_is_still_held_times_out_with_code_2() {
        let n = name("busy");
        let _old = sys::acquire_single_instance(&n).unwrap().unwrap();
        let still_listening = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let e = wait_with(&n, still_listening.local_addr().unwrap(), 7, &|| true, Duration::from_millis(100), Duration::from_millis(600)).err().unwrap();
        assert_eq!(e.0, 2);
        assert!(e.1.contains("PID 7"), "{}", e.1);
    }

    #[test]
    fn a_mutex_held_by_someone_other_than_the_old_agent_times_out_with_code_2() {
        let n = name("other");
        let _other = sys::acquire_single_instance(&n).unwrap().unwrap();
        let e = wait_with(&n, free_addr(), 7, &|| false, Duration::from_millis(100), Duration::from_millis(600)).err().unwrap();
        assert_eq!(e.0, 2);
    }

    #[test]
    fn the_server_takes_the_mutex_once_the_old_agent_is_gone() {
        let root = std::env::temp_dir().join(format!("deploy-agent-takeover-later-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.protect_token_file = false;
        cfg.write_agent_log = false;
        let n = sys::instance_mutex_name(&cfg.root);
        // 旧代理还握着互斥量
        let old = sys::acquire_single_instance(&n).unwrap().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let backend = crate::mock::MockBackend::new(crate::mock::MockOptions { start: crate::proto::FixtureName::Stopped, ..Default::default() });
            let h = crate::server::start_agent_with_guard(cfg, Box::new(backend), None, None).await.unwrap();
            h.take_instance_guard_later();
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(!h.holds_instance_guard(), "旧代理还在，拿不到");
            drop(old);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !h.holds_instance_guard() && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(h.holds_instance_guard(), "旧代理一走就该补拿到");
            assert!(sys::acquire_single_instance(&n).unwrap().is_none(), "补拿到以后别人再拿拿不到");
            h.shutdown().await;
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}
