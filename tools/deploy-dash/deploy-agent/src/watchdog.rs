//! 服务守护（规范 045）：stack 管的服务被外部关掉（记录还在、进程没了）时自动起回来，我们自己停的不起。
//!
//! 这里是判定、它的配置和存盘；接进代理在 `server.rs`。

use std::time::Duration;

/// `agent.toml` 的 `[watchdog]` 一节（规范 045 Q2），都可以不写。
#[derive(Clone, Debug, PartialEq)]
pub struct WatchdogConfig {
    /// 站点没单独点过开关时，守护开不开。
    pub enabled: bool,
    /// 连续几份快照都是「进程不在」才动手。
    pub confirm_samples: u32,
    /// 「最多几次」按多长的窗口算。
    pub window: Duration,
    /// 窗口里最多自动重启几次；再要重启就暂停。
    pub max_restarts: u32,
    /// 第 n 次自动重启离上一次结束至少等多久；次数比这里列的多时用最后一个。
    pub backoff: Vec<Duration>,
    /// 读 `agent.toml` 时没采用的值和原因，代理起来时写进代理日志。
    pub notes: Vec<String>,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        WatchdogConfig {
            enabled: true,
            confirm_samples: 3,
            window: Duration::from_secs(10 * 60),
            max_restarts: 3,
            backoff: [0, 30, 120].into_iter().map(Duration::from_secs).collect(),
            notes: Vec::new(),
        }
    }
}

impl WatchdogConfig {
    /// 窗口里已经自动重启过 `n` 次时，下一次离上一次结束要等多久。
    pub fn backoff_for(&self, n: usize) -> Duration {
        self.backoff.get(n).or(self.backoff.last()).copied().unwrap_or_default()
    }
}
