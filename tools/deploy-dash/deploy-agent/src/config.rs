//! 代理配置：`<根>\run\gui\agent.toml`（设计第 6 节、R1）。缺省监听 `0.0.0.0:8600`（允许局域网/外网通过本机 IP 访问）。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use deploy_dash_proto as proto;
use serde::Deserialize;

use crate::watchdog::WatchdogConfig;

/// 代理运行时的全部配置。路径都从 `root` 推出来。
#[derive(Clone, Debug)]
pub struct AgentConfig {
    /// 安装根（`stack.ps1`、`stack.toml` 所在的目录）。
    pub root: PathBuf,
    /// 监听地址；缺省 `0.0.0.0:8600`。
    pub listen: SocketAddr,
    /// 对外地址（可空）。配了就用它的主机名拼快照里的 `urls`，不看请求的 `Host` 头。
    pub public_url: String,
    /// 每个日志来源的环形缓冲行数。
    pub log_ring_lines: usize,
    /// 审计文件满多少字节改名 `.1`。
    pub audit_rotate_bytes: u64,
    /// 每个 401 的基本延迟。
    pub unauthorized_delay: Duration,
    /// 同一来源一分钟里 401 超过这么多次，就对它延迟 `unauthorized_slow_delay`。
    pub unauthorized_burst: u32,
    pub unauthorized_slow_delay: Duration,
    /// 长轮询最多挂多久。
    pub long_poll_max: Duration,
    /// `GET /v1/rooms` 等读取结果最多等多久（要盖过后端数构件的 15 秒封顶和取数线程的 20 秒超时）。
    pub rooms_wait_max: Duration,
    /// 远程「浏览文件夹」的白名单根（第二版的 `/v1/fs/dirs` 用；这一版只写进 `/v1/config`）。
    pub browse_roots: Vec<String>,
    /// 日志行里含这些字样（不分大小写）就整行隐去再发出去。
    pub redact_keywords: Vec<String>,
    /// 按安装根取名的单实例互斥量；正式身份和开发 bin 是 true，单测是 false。
    pub single_instance: bool,
    /// 这个根已经有代理在跑时安静地退（`--quiet-if-running`）：[`crate::run_agent`] 返回 `Ok(())`，不打印、不写日志。
    /// 计划任务每 5 分钟起一次代理用；缺省 false，照旧返回 [`crate::AlreadyRunning`]（退出码 2）。
    pub quiet_if_running: bool,
    /// 起来时给令牌文件设 ACL（只给当前账户）；单测可以关掉省时间。
    pub protect_token_file: bool,
    /// 代理自己的日志行同时打到标准输出（开发 bin 用）。
    pub echo_log: bool,
    /// 代理自己写 `<根>\logs\gui\agent.log`（满 10 MB 改名 `.1`）。嵌进 deploy-dash、由它的 tracing 写这个文件时关掉，
    /// 免得两边同时写、一边改名另一边还拿着句柄。关掉后日志行照样进 `agent` 日志来源。
    pub write_agent_log: bool,
    /// 只在模拟数据时有效：`/v1/ping` 报这个协议版本（例如 0 冒充老代理），给面板自检「版本对不上」那句用；别的端点照旧。
    /// `agent.toml` 的 `mock_ping_schema`，或 `deploy-agent-dev --ping-schema <n>`。真实后端不理它。
    pub mock_ping_schema: Option<u32>,
    /// 自动升级（设计 5.9）：渠道白名单、收不收 dirty 的包、留几次备份、检查等多久。
    pub upgrade: UpgradeConfig,
    /// 这个进程是不是「不带界面库的代理」（`deploy-dash-agent.exe`）。决定 `agent_exe.kind`：
    /// `headless` 能单独升，`panel`（面板 exe 的 `--agent` 身份）跟面板一起换、这一版不单独升。
    pub headless: bool,
    /// 免令牌模式（仅限受控内网或安全组已隔离来源 IP 时启用）；缺省 false。
    /// 只放行只读接口（GET），写接口照旧要令牌；也不给跨源（CORS）应答头。
    pub no_auth: bool,
    /// 跨源（CORS）放行的来源，只在令牌模式下给；空 = 任何来源（请求照样要带令牌）。
    pub cors_origins: Vec<String>,
    /// 数据管理页（ADR-109）的写模式：`POST /v1/db/write` 用站点库的 root 账号执行。缺省开；
    /// 关了不报 `db.write.v1`，写接口回 403，只读的浏览和查询照旧。
    pub db_write: bool,
    /// 服务守护（规范 045）：没点过开关的站点开不开、连续几次才动手、限流和退避。
    pub watchdog: WatchdogConfig,
    /// 登录账号配置（未配置时默认 admin / admin）。
    pub auth: AuthConfig,
    /// 本地一键初始化编排器的轮询与停滞告警参数（默认 1.5s 轮询、180s 停滞告警、60s 断连中止）。
    pub init_tuning: InitRunnerTuning,
}

/// 一键初始化原生编排器的运行参数。
#[derive(Clone, Copy, Debug)]
pub struct InitRunnerTuning {
    pub poll_interval: Duration,
    pub stall_threshold: Duration,
    pub disconnect_abort: Duration,
}

impl Default for InitRunnerTuning {
    fn default() -> Self {
        Self {
            poll_interval: Duration::from_millis(1500),
            stall_threshold: Duration::from_secs(180),
            disconnect_abort: Duration::from_secs(60),
        }
    }
}

/// 管理员登录账号配置。
#[derive(Clone)]
pub struct AuthConfig {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthConfig").field("username", &self.username).field("password", &"••••").finish()
    }
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self { username: proto::DEFAULT_ADMIN_USERNAME.to_string(), password: proto::DEFAULT_ADMIN_PASSWORD.to_string() }
    }
}

/// `agent.toml` 的 `[upgrade]` 一节（设计 5.9），都可以不写。
#[derive(Clone, Debug)]
pub struct UpgradeConfig {
    /// 收哪些渠道的包；空 = 什么都收。正式服务器写 `["release"]`。
    pub accept_channels: Vec<String>,
    /// 收不收带 `dirty`（没提交的代码编的）的包。
    pub accept_dirty: bool,
    /// 留最近几次成功的升级的备份。
    pub keep_backups: u32,
    /// 升级后检查服务最多等多久（秒）。
    pub check_secs: u32,
    /// 要不要升级密钥才能推包 / 交清单 / 下升级任务。缺省 false（有令牌就能推）；
    /// 正式服务器写 `require_key = true` 恢复「必须签名」。
    pub require_key: bool,
}

impl Default for UpgradeConfig {
    fn default() -> Self {
        UpgradeConfig { accept_channels: Vec::new(), accept_dirty: true, keep_backups: 2, check_secs: 90, require_key: false }
    }
}

/// 缺省要隐去的字样：口令、令牌与 E3D 用户表口令属性（`PASS` / `PASEXT` / `LCKPSW`，#403）。
pub const DEFAULT_REDACT_KEYWORDS: [&str; 13] = [
    "password",
    "passwd",
    "pwd=",
    "pass",
    "pasext",
    "psw",
    "secret",
    "token",
    "authorization",
    "bearer ",
    "v_password",
    "口令",
    "密码",
];

/// 本机已知别人在用的端口（设计第 6 节、派工单）：代理不许听在这些端口上。
pub const RESERVED_PORTS: [u16; 20] =
    [8009, 8022, 8023, 8029, 8199, 9199, 9098, 3080, 3100, 3101, 3102, 4877, 5181, 5182, 5190, 5390, 18700, 18709, 18722, 18798];

/// `agent.toml` 的形状（都可以不写）。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AgentToml {
    listen: Option<String>,
    public_url: Option<String>,
    browse_roots: Option<Vec<String>>,
    redact_keywords: Option<Vec<String>>,
    audit_rotate_mb: Option<u64>,
    mock_ping_schema: Option<u32>,
    mock_upgrade_fail: Option<String>,
    mock_upgrade_busy_secs: Option<u32>,
    no_auth: Option<bool>,
    cors_origins: Option<Vec<String>>,
    db_write: Option<bool>,
    upgrade: UpgradeToml,
    watchdog: WatchdogToml,
    auth: AuthToml,
}

/// `[auth]` 一节。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct AuthToml {
    username: Option<String>,
    password: Option<String>,
}

/// `[upgrade]` 一节。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct UpgradeToml {
    accept_channels: Option<Vec<String>>,
    accept_dirty: Option<bool>,
    keep_backups: Option<u32>,
    check_secs: Option<u32>,
    require_key: Option<bool>,
}

/// `[watchdog]` 一节。
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct WatchdogToml {
    enabled: Option<bool>,
    confirm_samples: Option<u32>,
    window_minutes: Option<u32>,
    max_restarts: Option<u32>,
    backoff_secs: Option<Vec<u64>>,
}

/// `[watchdog]` 换算成 [`WatchdogConfig`]。写错的值不用、用缺省，记一句原因：限流不对劲时要查得到为什么。
fn watchdog_from_toml(w: WatchdogToml) -> WatchdogConfig {
    let mut c = WatchdogConfig::default();
    if let Some(b) = w.enabled {
        c.enabled = b;
    }
    match w.confirm_samples {
        Some(0) => c.notes.push(format!("agent.toml [watchdog] confirm_samples = 0 不行（至少 1），用缺省 {}", c.confirm_samples)),
        Some(n) => c.confirm_samples = n,
        None => {}
    }
    match w.window_minutes {
        Some(0) => c.notes.push(format!("agent.toml [watchdog] window_minutes = 0 不行（至少 1），用缺省 {}", c.window.as_secs() / 60)),
        Some(m) => c.window = Duration::from_secs(u64::from(m) * 60),
        None => {}
    }
    match w.max_restarts {
        Some(0) => c.notes.push(format!(
            "agent.toml [watchdog] max_restarts = 0 不行（至少 1；不要自动重启就写 enabled = false），用缺省 {}",
            c.max_restarts
        )),
        Some(n) => c.max_restarts = n,
        None => {}
    }
    match w.backoff_secs {
        Some(v) if v.is_empty() => c.notes.push("agent.toml [watchdog] backoff_secs 是空的，用缺省 [0, 30, 120]".to_string()),
        Some(v) => c.backoff = v.into_iter().map(Duration::from_secs).collect(),
        None => {}
    }
    c
}

const DEFAULT_TOML: &str = "# 部署面板 stack 代理的配置（第一次起来时自动写的，可以改，改完重启代理）。\r\n\
# 缺省监听所有网卡（0.0.0.0:8600），允许局域网/外网通过本机 IP 访问；如仅限本机访问可改为 \"127.0.0.1:8600\"。\r\n\
# 如需在防火墙放行端口，可用 open-firewall 子命令打出放行命令（加 --apply 才真建）。\r\n\
listen = \"0.0.0.0:8600\"\r\n\
\r\n\
# 对外地址（可空）。经过端口映射、或者有域名时填，例如 \"http://<服务器地址>\"；\r\n\
# 配了就用它的主机名拼面板上「打开网页」的地址，不看请求里的 Host。\r\n\
public_url = \"\"\r\n\
\r\n\
# 远程「浏览文件夹」只许在这些目录下走（第二版用）。\r\n\
browse_roots = []\r\n\
\r\n\
# 别的网页（跨源）用浏览器连这台时放不放行：只在令牌模式下放行，请求照样要带令牌；免令牌模式下一律不放行。\r\n\
# 空 = 任何来源；要收紧就写全来源，例如 [\"http://<面板所在机器>:8600\"]。\r\n\
cors_origins = []\r\n\
\r\n\
# 数据管理页的写模式：在面板里用站点数据库的 root 账号改数据（每次都要确认、进审计）。\r\n\
# 不想让这台服务器上的库被面板改动就写 false；只读的浏览和查询不受影响。\r\n\
db_write = true\r\n\
\r\n\
# 自动升级（设计 5.9）。缺省不要求升级密钥：有令牌、来源包比装的新的就能推。\r\n\
# 要恢复「必须签名」（正式服务器建议）：把下面 require_key 改成 true，再在服务器上跑 upgrade-key 生成密钥。\r\n\
[upgrade]\r\n\
# 收哪些渠道的包；空 = 什么都收。正式服务器写 [\"release\"]，挡住测试包和没提交的代码编出来的包。\r\n\
accept_channels = []\r\n\
# false = 清单里有部件标着 dirty（没提交的代码编的）就不收。\r\n\
accept_dirty = true\r\n\
# 留最近几次成功升级的备份。\r\n\
keep_backups = 2\r\n\
# 升级后检查服务最多等多少秒。\r\n\
check_secs = 90\r\n\
# 交清单 / 下升级任务 / 网页推包要不要升级密钥的签名。\r\n\
# false（缺省）= 只要有令牌就能推；true = 必须有 run\\gui\\upgrade.key，且请求带三个 X-Upgrade-* 头。\r\n\
require_key = false\r\n\
\r\n\
# 服务守护：stack 起的服务被外部关掉（记录还在、进程没了）时自动起回来；面板和命令行停掉的不起。\r\n\
# 每个站点在面板上开关，存在那个站点的 run\\gui\\watchdog.json；这里的 enabled 是没点过开关的站点用的。\r\n\
[watchdog]\r\n\
enabled = true\r\n\
# 连续几次采样（约 2 秒一次）都是「进程不在」才动手。\r\n\
confirm_samples = 3\r\n\
# 同一个服务 window_minutes 分钟里最多自动重启 max_restarts 次；再要重启就暂停、发警告，等人处理。\r\n\
window_minutes = 10\r\n\
max_restarts = 3\r\n\
# 第 1、2、3 次自动重启离上一次结束至少等几秒；次数更多时用最后一个。\r\n\
backoff_secs = [0, 30, 120]\r\n";

impl AgentConfig {
    /// 全部取缺省值。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            listen: SocketAddr::from(([0, 0, 0, 0], proto::DEFAULT_PORT)),
            public_url: String::new(),
            log_ring_lines: proto::LOG_RING_LINES,
            audit_rotate_bytes: 10 * 1024 * 1024,
            unauthorized_delay: Duration::from_millis(300),
            unauthorized_burst: 20,
            unauthorized_slow_delay: Duration::from_secs(2),
            long_poll_max: Duration::from_secs(proto::LONG_POLL_MAX_SECS),
            rooms_wait_max: crate::room_list::WAIT_MAX,
            browse_roots: Vec::new(),
            redact_keywords: DEFAULT_REDACT_KEYWORDS.iter().map(|s| s.to_string()).collect(),
            single_instance: true,
            quiet_if_running: false,
            protect_token_file: true,
            echo_log: false,
            write_agent_log: true,
            mock_ping_schema: None,
            upgrade: UpgradeConfig::default(),
            headless: false,
            no_auth: false,
            cors_origins: Vec::new(),
            db_write: true,
            watchdog: WatchdogConfig::default(),
            auth: AuthConfig::default(),
            init_tuning: InitRunnerTuning::default(),
        }
    }

    /// 读 `<根>\run\gui\agent.toml`（没有就写一份带注释的缺省文件）。`listen` 由命令行给时以命令行为准。
    pub fn load(root: impl Into<PathBuf>, listen_override: Option<SocketAddr>) -> anyhow::Result<Self> {
        Self::load_mode(root, listen_override, true)
    }

    pub fn load_mode(root: impl Into<PathBuf>, listen_override: Option<SocketAddr>, create: bool) -> anyhow::Result<Self> {
        let mut cfg = Self::new(root);
        let path = cfg.toml_path();
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let t: AgentToml = toml::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| anyhow::anyhow!("{} 写得不对：{e}", path.display()))?;
                if let Some(listen) = t.listen.filter(|s| !s.trim().is_empty()) {
                    cfg.listen = listen.trim().parse().map_err(|_| anyhow::anyhow!("{} 里 listen = \"{listen}\" 不是「地址:端口」", path.display()))?;
                }
                cfg.public_url = t.public_url.unwrap_or_default().trim().to_string();
                cfg.browse_roots = t.browse_roots.unwrap_or_default();
                if let Some(k) = t.redact_keywords {
                    cfg.redact_keywords = k;
                }
                if let Some(mb) = t.audit_rotate_mb.filter(|m| *m > 0) {
                    cfg.audit_rotate_bytes = mb * 1024 * 1024;
                }
                cfg.mock_ping_schema = t.mock_ping_schema;
                cfg.no_auth = t.no_auth.unwrap_or(false);
                cfg.cors_origins = t.cors_origins.unwrap_or_default().into_iter().map(|o| o.trim().trim_end_matches('/').to_string()).filter(|o| !o.is_empty()).collect();
                cfg.db_write = t.db_write.unwrap_or(true);
                let u = t.upgrade;
                if let Some(ch) = u.accept_channels {
                    cfg.upgrade.accept_channels = ch.into_iter().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect();
                }
                if let Some(b) = u.accept_dirty {
                    cfg.upgrade.accept_dirty = b;
                }
                if let Some(n) = u.keep_backups.filter(|n| *n > 0) {
                    cfg.upgrade.keep_backups = n;
                }
                if let Some(n) = u.check_secs.filter(|n| *n > 0) {
                    cfg.upgrade.check_secs = n;
                }
                if let Some(b) = u.require_key {
                    cfg.upgrade.require_key = b;
                }
                cfg.watchdog = watchdog_from_toml(t.watchdog);
                if let Some(u) = t.auth.username.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                    cfg.auth.username = u;
                }
                if let Some(p) = t.auth.password.filter(|s| !s.is_empty()) {
                    cfg.auth.password = p;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !create => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&path, DEFAULT_TOML)?;
            }
            Err(e) => return Err(anyhow::anyhow!("读不了 {}：{e}", path.display())),
        }
        if let Some(l) = listen_override {
            cfg.listen = l;
        }
        Ok(cfg)
    }

    /// 端口能不能用：不许是 0、不许是别人的端口。
    pub fn check_listen(&self, extra_protected: &[u16]) -> anyhow::Result<()> {
        let port = self.listen.port();
        if port == 0 {
            anyhow::bail!("监听端口不能是 0（请指定具体端口，缺省是 {}）", proto::DEFAULT_PORT);
        }
        if RESERVED_PORTS.contains(&port) || extra_protected.contains(&port) {
            anyhow::bail!("端口 {port} 是这台机器上别的服务的（在保护名单里），代理不能听它；换一个，缺省是 {}", proto::DEFAULT_PORT);
        }
        Ok(())
    }

    /// 代理自己的东西都放这里：`<根>\run\gui\`。
    pub fn run_dir(&self) -> PathBuf {
        self.root.join("run").join("gui")
    }

    pub fn toml_path(&self) -> PathBuf {
        self.run_dir().join("agent.toml")
    }

    pub fn token_path(&self) -> PathBuf {
        self.run_dir().join("agent.token")
    }

    pub fn auth_path(&self) -> PathBuf {
        self.run_dir().join("agent.auth.json")
    }

    /// 安装根这个站点的任务目录：任务输出 `<编号>.log` 和结果 `<编号>.result.json`。
    pub fn jobs_dir(&self) -> PathBuf {
        site_paths::jobs_dir(&self.root)
    }

    /// `<根>\logs\gui\`：审计和代理自己的日志。
    pub fn log_dir(&self) -> PathBuf {
        self.root.join("logs").join("gui")
    }

    pub fn audit_path(&self) -> PathBuf {
        self.log_dir().join("agent-audit.jsonl")
    }

    pub fn agent_log_path(&self) -> PathBuf {
        self.log_dir().join("agent.log")
    }

    /// 安装根这个站点的 `stack.toml`。
    pub fn stack_toml_path(&self) -> PathBuf {
        site_paths::stack_toml(&self.root)
    }
}

/// 一个站点自己的文件放在哪：只按这个站点的根目录推，给哪个根都能用。
///
/// 现在只有安装根这一个站点；一台机器上有多个站点时，其它站点各有自己的文件夹，用同一套相对位置。
/// 代理自己的东西（`agent.toml`、令牌、审计、`agent.log`、升级目录）不在这里：它们只在安装根，
/// 见 [`AgentConfig::run_dir`]、[`AgentConfig::log_dir`] 那一组。
pub mod site_paths {
    use std::path::{Path, PathBuf};

    /// `<站点根>\stack.toml`：这个站点的配置。
    pub fn stack_toml(root: &Path) -> PathBuf {
        root.join("stack.toml")
    }

    /// `<站点根>\run\gui\jobs\`：这个站点的任务输出 `<编号>.log` 和结果 `<编号>.result.json`。
    pub fn jobs_dir(root: &Path) -> PathBuf {
        root.join("run").join("gui").join("jobs")
    }

    /// `<站点根>\logs\stack\`：`stack.ps1` 自己写的日志，代理跟着读进 `stack` 这个日志来源。
    pub fn stack_log_dir(root: &Path) -> PathBuf {
        root.join("logs").join("stack")
    }

    /// `<站点根>\run\stack.lock`：`stack.ps1` 起停（up、down、prepare）时独占开着它；守护交任务前探一下（规范 045）。
    pub fn stack_lock(root: &Path) -> PathBuf {
        root.join("run").join("stack.lock")
    }

    /// `<站点根>\run\gui\watchdog.json`：这个站点的守护开关、暂停的服务和最近几次自动重启（规范 045）。
    pub fn watchdog_json(root: &Path) -> PathBuf {
        root.join("run").join("gui").join("watchdog.json")
    }

    /// `<站点根>\run\gui\collab.json`：这个站点上的协同组定义（规范 046）。不存密钥。
    pub fn collab_json(root: &Path) -> PathBuf {
        root.join("run").join("gui").join("collab.json")
    }

    /// `<站点根>\run\gui\db_viewer.json`：数据管理页在这个站点的库里建的只读账号和口令（ADR-109）。口令不出代理。
    pub fn db_viewer_json(root: &Path) -> PathBuf {
        root.join("run").join("gui").join("db_viewer.json")
    }
}

/// 从 `agent.toml` 现读模拟升级测试开关（只在 mock 下有效，运行中改了下一个任务就生效）。
pub fn read_mock_upgrade_opts(agent_toml: &Path) -> (Option<String>, u32) {
    let Ok(text) = std::fs::read_to_string(agent_toml) else {
        return (None, 0);
    };
    let Ok(t) = toml::from_str::<AgentToml>(text.trim_start_matches('\u{feff}')) else {
        return (None, 0);
    };
    let fail = t.mock_upgrade_fail.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let busy = t.mock_upgrade_busy_secs.unwrap_or(0);
    (fail, busy)
}

/// 读 `stack.toml` 里 `[guard] protect_ports`（没有就是空）。
pub fn stack_protect_ports(stack_toml: &Path) -> Vec<u16> {
    let Ok(text) = std::fs::read_to_string(stack_toml) else { return Vec::new() };
    let Ok(v) = text.trim_start_matches('\u{feff}').parse::<toml::Table>() else { return Vec::new() };
    v.get("guard")
        .and_then(|g| g.get("protect_ports"))
        .and_then(|p| p.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_integer()).filter_map(|x| u16::try_from(x).ok()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_writes_the_default_file_and_reads_mock_ping_schema() {
        let root = std::env::temp_dir().join(format!("deploy-agent-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = AgentConfig::load(&root, None).unwrap();
        assert_eq!((cfg.listen.to_string().as_str(), cfg.mock_ping_schema), ("0.0.0.0:8600", None));
        let default_text = std::fs::read_to_string(cfg.toml_path()).unwrap();
        assert!(default_text.contains("--apply"), "缺省文件写了说明");
        assert!(!default_text.contains("mock_ping_schema"), "自检用的开关不写进缺省文件");

        std::fs::write(cfg.toml_path(), "listen = \"0.0.0.0:8600\"\nmock_ping_schema = 0\n").unwrap();
        let cfg = AgentConfig::load(&root, Some("127.0.0.1:18650".parse().unwrap())).unwrap();
        assert_eq!((cfg.listen.port(), cfg.mock_ping_schema), (18650, Some(0)), "命令行的 listen 优先");
        std::fs::write(cfg.toml_path(), "mock_ping_schema = -1\n").unwrap();
        assert!(AgentConfig::load(&root, None).unwrap_err().to_string().contains("写得不对"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_auth_and_cors_origins_default_off_and_are_read_from_the_file() {
        let root = std::env::temp_dir().join(format!("deploy-agent-config-cors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = AgentConfig::load(&root, None).unwrap();
        assert!(!cfg.no_auth && cfg.cors_origins.is_empty(), "缺省要令牌、不限来源");
        let default_text = std::fs::read_to_string(cfg.toml_path()).unwrap();
        assert!(default_text.contains("cors_origins = []") && !default_text.contains("no_auth"), "缺省文件写了来源名单，不提免令牌");

        std::fs::write(cfg.toml_path(), "no_auth = true\ncors_origins = [\" http://panel.example:8600/ \", \"\", \"https://ops.example\"]\n").unwrap();
        let cfg = AgentConfig::load(&root, None).unwrap();
        assert!(cfg.no_auth);
        assert_eq!(cfg.cors_origins, vec!["http://panel.example:8600".to_string(), "https://ops.example".to_string()], "去掉空白、末尾斜杠和空项");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_data_page_write_mode_is_on_unless_the_file_turns_it_off() {
        let root = std::env::temp_dir().join(format!("deploy-agent-config-dbwrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = AgentConfig::load(&root, None).unwrap();
        assert!(cfg.db_write, "缺省开");
        assert!(std::fs::read_to_string(cfg.toml_path()).unwrap().contains("db_write = true"), "缺省文件写了开关和说明");
        std::fs::write(cfg.toml_path(), "db_write = false\n").unwrap();
        assert!(!AgentConfig::load(&root, None).unwrap().db_write);
        std::fs::write(cfg.toml_path(), "listen = \"0.0.0.0:8600\"\n").unwrap();
        assert!(AgentConfig::load(&root, None).unwrap().db_write, "老文件没写这一项：开");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn check_listen_rejects_port_zero_and_reads_mock_upgrade_opts() {
        let root = std::env::temp_dir().join(format!("deploy-agent-config-port0-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        assert!(cfg.check_listen(&[]).unwrap_err().to_string().contains("不能是 0"));

        std::fs::create_dir_all(cfg.run_dir()).unwrap();
        std::fs::write(cfg.toml_path(), "mock_upgrade_fail = \"UP\"\nmock_upgrade_busy_secs = 7\n").unwrap();
        assert_eq!(read_mock_upgrade_opts(&cfg.toml_path()), (Some("up".into()), 7));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn watchdog_section_defaults_on_is_read_from_the_file_and_bad_values_fall_back_with_a_note() {
        let root = std::env::temp_dir().join(format!("deploy-agent-config-watchdog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let cfg = AgentConfig::load(&root, None).unwrap();
        assert_eq!(cfg.watchdog, WatchdogConfig::default(), "没有 agent.toml：全用缺省");
        assert!(cfg.watchdog.enabled, "缺省开（规范 045 Q1）");
        let default_text = std::fs::read_to_string(cfg.toml_path()).unwrap();
        assert!(default_text.contains("[watchdog]") && default_text.contains("backoff_secs = [0, 30, 120]"), "缺省文件写了这一节");
        assert_eq!(AgentConfig::load(&root, None).unwrap().watchdog, WatchdogConfig::default(), "缺省文件读回来和缺省一样");

        std::fs::write(cfg.toml_path(), "listen = \"127.0.0.1:8600\"\n").unwrap();
        assert_eq!(AgentConfig::load(&root, None).unwrap().watchdog, WatchdogConfig::default(), "老文件没有这一节：缺省");

        std::fs::write(cfg.toml_path(), "[watchdog]\nenabled = false\nconfirm_samples = 5\nwindow_minutes = 30\nmax_restarts = 2\nbackoff_secs = [1, 2]\n").unwrap();
        let w = AgentConfig::load(&root, None).unwrap().watchdog;
        assert_eq!(
            (w.enabled, w.confirm_samples, w.window, w.max_restarts, w.backoff.clone()),
            (false, 5, Duration::from_secs(1800), 2, vec![Duration::from_secs(1), Duration::from_secs(2)])
        );
        assert!(w.notes.is_empty());
        assert_eq!((w.backoff_for(0), w.backoff_for(1), w.backoff_for(7)), (Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(2)), "次数更多时用最后一个");

        std::fs::write(cfg.toml_path(), "[watchdog]\nconfirm_samples = 0\nwindow_minutes = 0\nmax_restarts = 0\nbackoff_secs = []\n").unwrap();
        let w = AgentConfig::load(&root, None).unwrap().watchdog;
        let d = WatchdogConfig::default();
        assert_eq!((w.confirm_samples, w.window, w.max_restarts, w.backoff.clone()), (d.confirm_samples, d.window, d.max_restarts, d.backoff), "写错的值用缺省");
        assert_eq!(w.notes.len(), 4, "每个写错的键记一句：{:?}", w.notes);
        assert!(w.notes.iter().all(|n| n.contains("[watchdog]")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn site_paths_depend_only_on_the_site_root_and_the_agent_config_methods_agree() {
        let root = Path::new("install-root");
        assert_eq!(site_paths::stack_toml(root), root.join("stack.toml"));
        assert_eq!(site_paths::jobs_dir(root), root.join("run").join("gui").join("jobs"));
        assert_eq!(site_paths::stack_log_dir(root), root.join("logs").join("stack"));

        let cfg = AgentConfig::new(root);
        assert_eq!(cfg.stack_toml_path(), site_paths::stack_toml(root), "安装根这个站点走的是同一组函数");
        assert_eq!(cfg.jobs_dir(), site_paths::jobs_dir(root));
        assert_eq!(cfg.jobs_dir(), cfg.run_dir().join("jobs"), "任务目录还在原来的位置");

        let other = Path::new("install-root").join("sites").join("B");
        assert_eq!(site_paths::stack_toml(&other), other.join("stack.toml"), "换一个根，相对位置不变");
        assert_eq!(site_paths::jobs_dir(&other), other.join("run").join("gui").join("jobs"));
        assert_eq!(site_paths::stack_log_dir(&other), other.join("logs").join("stack"));

        assert_eq!(cfg.toml_path(), root.join("run").join("gui").join("agent.toml"), "代理自己的文件只跟安装根走");
        assert_eq!(cfg.token_path(), root.join("run").join("gui").join("agent.token"));
        assert_eq!(cfg.audit_path(), root.join("logs").join("gui").join("agent-audit.jsonl"));
        assert_eq!(cfg.agent_log_path(), root.join("logs").join("gui").join("agent.log"));
    }
}
