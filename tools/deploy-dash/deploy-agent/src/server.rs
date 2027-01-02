//! 代理的服务层（R3）：接连接、鉴权、路由、长轮询；事件泵把后端的事件变成快照 + 日志环 + 任务表；审计。
//!
//! 并发：每个连接一个 tokio 任务，最多 128 个同时在处理；快照放 `RwLock`，`seq` 用 `watch` 通知长轮询
//! （`seq` 一变，挂着的请求马上醒）；日志另有一个 `watch`；房间清单的读取结果也另有一个（`GET /v1/rooms` 等它，
//! 不动 `seq`）。锁都只拿很短的时间，从不嵌套拿两把。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime};

use deploy_dash_proto as proto;
use proto::error_code as code;
use proto::{
    AgentInfo, ConfigureRequest, DbnumList, DebugFault, DebugFixture, DebugResponse, E3dMdbList, E3dProjectList, ErrorBody, FaultName,
    FixtureName, FsProbe, JobAccepted, JobArgs, JobDetail, JobKindName, JobList, JobOutput, JobRequest, LogLevel, LogLine, LogSourceName, LogsResponse, MetaElementPage, Notice,
    NoticeKind, NoticesResponse, OkResponse, Ping, ProjectMeta, QueueSwitch, SvcName, project_state,
};
use serde::Serialize;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc as tokio_mpsc, oneshot, watch};

use crate::audit::{self, AuditEntry, AuditLog};
use crate::backend::{AgentBackend, BackendCommand, BackendEvent, BackendFactory, EventSink, EventStream, SiteSeed};
use crate::config::{AgentConfig, site_paths};
use crate::http::{self, ReadError, Request, Response};
#[path = "increment_verifications.rs"]
mod increment_verifications;
mod boot_recovery;
mod history_archive;
use crate::jobs::{self, CancelRequest, Finish, JobTable, NewJob};
use crate::ring::{Ring, Window};
use crate::state::{self, Extras, Snap};
use crate::tail::FileTail;
use crate::token::{self, TokenHash};
use crate::upgrade_apply;
use crate::upgrade_http::{self as upgrade, UpgradeHub, UpgradeRoute};
use crate::upgrade_key::{self, SignHeaders};
use crate::upgrade_store as store;
use crate::watchdog::{self, Watchdog};
use crate::{AGENT_VERSION, config_apply, e3d_list, fsx, project_meta, room_list, sites, stackcfg, svc_upgrade, sys, timefmt};

const MAX_CONNECTIONS: usize = 128;
const NOTICE_RING: usize = 200;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read<T>(m: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(m: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(|e| e.into_inner())
}

// ───────────────────────── 日志环 ─────────────────────────

/// 每个来源一个环（按 `LogSourceName::ALL` 的顺序）。
pub(crate) struct Logs {
    rings: Vec<Ring<LogLine>>,
    files: Vec<String>,
}

impl Logs {
    fn new(cap: usize) -> Self {
        Self { rings: LogSourceName::ALL.iter().map(|_| Ring::new(cap)).collect(), files: vec![String::new(); LogSourceName::ALL.len()] }
    }

    fn idx(src: LogSourceName) -> Option<usize> {
        LogSourceName::ALL.iter().position(|s| *s == src)
    }

    fn push(&mut self, src: LogSourceName, t: String, level: LogLevel, text: String) -> Option<LogLine> {
        let ring = self.rings.get_mut(Self::idx(src)?)?;
        let line = LogLine { n: ring.newest() + 1, t, level, text };
        ring.push(line.clone());
        Some(line)
    }

    fn newest(&self, src: LogSourceName) -> u64 {
        Self::idx(src).map(|i| self.rings[i].newest()).unwrap_or(0)
    }

    fn set_file(&mut self, src: LogSourceName, file: String) {
        if let Some(i) = Self::idx(src) {
            self.files[i] = file;
        }
    }

    fn heads(&self) -> BTreeMap<String, u64> {
        LogSourceName::ALL.iter().zip(&self.rings).map(|(s, r)| (s.as_str().to_string(), r.newest())).collect()
    }
}

/// 日志行里含口令一类字样就整行隐去（设计 4.3：隐去在代理端做，账号信息不过网）。
///
/// `"密码本"`（如 `rs-server` 的布置密码本映射日志）不是凭证，不触发 `"密码"` 关键字的整行隐去；
/// 若同一行里除 `"密码本"` 外仍出现 `"密码"` 或其他敏感词，照旧整行隐去。
pub fn redact(text: String, keywords: &[String]) -> String {
    let lower = text.to_lowercase();
    let hit = keywords.iter().any(|k| {
        if k.is_empty() {
            return false;
        }
        let needle = k.to_lowercase();
        if needle == "密码" {
            lower.replace("密码本", "").contains("密码")
        } else {
            lower.contains(&needle)
        }
    });
    if hit {
        "（这一行可能含账号信息，已隐去）".to_string()
    } else {
        text
    }
}

// ───────────────────────── 鉴权与限流 ─────────────────────────

struct AuthBucket {
    tokens: f64,
    last: Instant,
    recent: VecDeque<Instant>,
}

const SESSION_TTL_SECS: u64 = 7 * 24 * 3600;

fn now_unix_secs() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedAuth {
    username: String,
    password: String,
}

struct AuthState {
    path: std::path::PathBuf,
    auth_path: std::path::PathBuf,
    hash: Option<TokenHash>,
    mtime: Option<SystemTime>,
    auth_mtime: Option<SystemTime>,
    username: String,
    password: String,
    revoked_sessions: VecDeque<TokenHash>,
    failures: HashMap<IpAddr, AuthBucket>,
}

impl AuthState {
    /// 令牌文件或账号文件变了就重读。
    fn refresh(&mut self) {
        let m = std::fs::metadata(&self.path).and_then(|m| m.modified()).ok();
        if m != self.mtime || self.hash.is_none() {
            self.mtime = m;
            self.hash = token::read(&self.path).ok().map(|t| t.hash());
        }
        let am = std::fs::metadata(&self.auth_path).and_then(|m| m.modified()).ok();
        if am.is_some() && am != self.auth_mtime {
            self.auth_mtime = am;
            if let Ok(text) = std::fs::read_to_string(&self.auth_path) {
                if let Ok(p) = serde_json::from_str::<PersistedAuth>(&text) {
                    if !p.username.trim().is_empty() && !p.password.is_empty() {
                        self.username = p.username.trim().to_string();
                        self.password = p.password;
                    }
                }
            }
        }
    }

    fn is_revoked(&self, presented: &str) -> bool {
        let h = TokenHash::of(presented);
        self.revoked_sessions.iter().any(|x| x == &h)
    }

    fn revoke(&mut self, presented: &str) {
        let h = TokenHash::of(presented);
        if !self.revoked_sessions.contains(&h) {
            if self.revoked_sessions.len() >= 1024 {
                self.revoked_sessions.pop_front();
            }
            self.revoked_sessions.push_back(h);
        }
    }

    /// 记一次 401（按来源 IP 轻量令牌桶限流）：返回（一分钟内次数, 是否仍在桶内允许短延迟）。
    /// 超出桶容量后不再睡眠阻塞连接槽位，立即返回 401。
    fn record_failure(&mut self, ip: IpAddr, burst: u32) -> (usize, bool) {
        let now = Instant::now();
        let cap = (burst.max(1)) as f64;
        let rate = cap / 60.0;
        let b = self.failures.entry(ip).or_insert_with(|| AuthBucket {
            tokens: cap,
            last: now,
            recent: VecDeque::new(),
        });
        let elapsed = now.duration_since(b.last).as_secs_f64();
        b.last = now;
        b.tokens = (b.tokens + elapsed * rate).min(cap);
        let has_token = b.tokens >= 1.0;
        if has_token {
            b.tokens -= 1.0;
        }
        while b.recent.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(60)) {
            b.recent.pop_front();
        }
        b.recent.push_back(now);
        let n = b.recent.len();
        if self.failures.len() > 4096 {
            self.failures.retain(|_, b| b.recent.back().is_some_and(|t| now.duration_since(*t) <= Duration::from_secs(60)));
        }
        (n, has_token)
    }
}

enum ListenCtrl {
    Release(oneshot::Sender<()>),
    Rebind(SocketAddr, oneshot::Sender<Result<SocketAddr, String>>),
}

// ───────────────────────── 共享状态 ─────────────────────────

/// 一个站点在运行时的全部状态：它的后端、快照、日志环、通知、任务表。机器级的东西（监听、令牌、审计、升级）在 `Shared` 里。
pub(crate) struct Site {
    /// 这个站点的根目录（`stack.toml` 所在）；安装根这个站点的就是 `AgentConfig::root`。
    root: PathBuf,
    /// 登记的名字（= 建站点时的工程名），带站点的路径认的就是它。安装根这个站点不登记，是 `None`：它的名字随它自己的工程名。
    name: Option<String>,
    pub(crate) mock: bool,
    /// 只看驱动：不起停、不改配置、不生成模型、不开关增量同步。
    pub(crate) read_only: bool,
    can_stop_single: bool,
    pub(crate) supports_local_init: bool,
    label: &'static str,
    backend: Mutex<Box<dyn AgentBackend>>,
    snap: RwLock<Snap>,
    seq_tx: watch::Sender<u64>,
    /// 房间清单读取结果的专用通道，值是 `Snap::rooms_seq`。和 `seq_tx` 分开：读清单不叫醒状态长轮询。
    rooms_tx: watch::Sender<u64>,
    logs: Mutex<Logs>,
    log_tx: watch::Sender<u64>,
    notices: Mutex<Ring<Notice>>,
    jobs: Mutex<JobTable>,
    pub(crate) model_pairs: crate::model_pair::Pairings,
    pub(crate) submit: tokio::sync::Mutex<()>,
    pending_ports: Mutex<Option<[u16; 4]>>,
    stack_tail: Mutex<FileTail>,
    /// 服务守护（规范 045）：泵每拿到一份快照问它一次，这个站点的执行任务（[`watchdog_exec`]）照它说的交任务。
    watchdog: Mutex<Watchdog>,
    /// 存 `watchdog.json` 一次一个：执行任务和开关、恢复的接口都会存，后存的那份不能被先存的盖掉。
    watchdog_save: tokio::sync::Mutex<()>,
    watchdog_error: Mutex<Option<String>>,
    verification_mock: Mutex<increment_verifications::Mock>,
    /// 模拟站点的协同状态（规范 046）。真站点的协同走后端，不用这份。
    pub(crate) collab_mock: Mutex<crate::collab::MockState>,
    /// 模拟站点的样例库（数据管理页，ADR-109），第一次用到时建。真站点连自己的库，不用这份。
    pub(crate) db_mock: Mutex<Option<crate::db_mock::MockDb>>,
    pub(crate) migrations: crate::db_migration::Sessions,
    pub(crate) legacy_exports: crate::db_legacy_export::Exports,
    /// 模拟站点的元数据规则库状态，第一次用到时建。
    pub(crate) meta_rules_mock: Mutex<Option<crate::meta_rules::MockMetaRulesState>>,
    /// 模拟站点的项目级规范校验规则包状态（#513 M2-3）。
    pub(crate) rule_pack_mock: Mutex<Option<crate::rule_check::MockRulePackState>>,
}

impl Site {
    /// 一个站点的运行时状态。`table` 是从这个站点自己的任务目录读回来的，`watchdog` 是 [`open_watchdog`] 按它的根读回来的；
    /// 事件泵（[`pump`]）由调用方另起。
    fn new(root: PathBuf, name: Option<String>, backend: Box<dyn AgentBackend>, table: JobTable, log_ring_lines: usize, watchdog: Watchdog) -> Site {
        Site {
            name,
            mock: backend.is_mock(),
            read_only: backend.is_read_only(),
            can_stop_single: backend.can_stop_single_service(),
            supports_local_init: backend.supports_local_init(),
            label: backend.label(),
            backend: Mutex::new(backend),
            snap: RwLock::new(Snap::default()),
            seq_tx: watch::channel(0u64).0,
            rooms_tx: watch::channel(0u64).0,
            logs: Mutex::new(Logs::new(log_ring_lines)),
            log_tx: watch::channel(0u64).0,
            notices: Mutex::new(Ring::new(NOTICE_RING)),
            jobs: Mutex::new(table),
            model_pairs: Default::default(),
            submit: tokio::sync::Mutex::new(()),
            pending_ports: Mutex::new(None),
            stack_tail: Mutex::new(FileTail::new(site_paths::stack_log_dir(&root))),
            watchdog: Mutex::new(watchdog),
            watchdog_save: tokio::sync::Mutex::new(()),
            watchdog_error: Mutex::new(None),
            verification_mock: Mutex::new(Default::default()),
            collab_mock: Mutex::new(crate::collab::MockState::default()),
            db_mock: Mutex::new(None),
            migrations: Default::default(),
            legacy_exports: Default::default(),
            meta_rules_mock: Mutex::new(None),
            rule_pack_mock: Mutex::new(None),
            root,
        }
    }

    /// 是不是安装根那个站点（默认站点）。
    pub(crate) fn is_default(&self) -> bool {
        self.name.is_none()
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// 代理自己的日志里提到这个站点的事（任务开始、结束之类）时放在最前面的一段：任务号各站点各编各的，不写明分不清。
    /// 安装根这个站点是空的，写出来和只有一个站点时一个样。
    pub(crate) fn tag(&self) -> String {
        self.name.as_ref().map(|n| format!("站点「{n}」：")).unwrap_or_default()
    }

    pub(crate) fn backend_send(&self, cmd: BackendCommand) {
        lock(&self.backend).send(cmd);
    }

    /// 正在跑的任务号（升级开会话、预览「在忙」用）。
    pub(crate) fn active_job_id(&self) -> Option<u64> {
        lock(&self.jobs).active_info().map(|i| i.id)
    }

    pub(crate) fn backend_load(&self) -> (u32, u32) {
        let s = read(&self.snap);
        if !s.stack.as_ref().is_some_and(|st| st.backend_ok()) {
            return (0, 0);
        }
        let Some(bj) = &s.backend_jobs else {
            return (0, 0);
        };
        let running = bj.rows.iter().filter(|r| r.state == proto::QueueState::Running).count() as u32;
        let queued = bj.rows.iter().filter(|r| r.state == proto::QueueState::Queued).count() as u32;
        (running, queued)
    }

    pub(crate) fn set_job_cancellable(&self, id: u64, yes: bool) {
        lock(&self.jobs).set_cancellable(id, yes);
    }

    pub(crate) fn job_cancel_flag(&self, id: u64) -> Option<Arc<AtomicBool>> {
        lock(&self.jobs).cancel_flag(id)
    }

    pub(crate) fn init_skip_target(&self, id: u64) -> Option<Arc<std::sync::atomic::AtomicU32>> {
        lock(&self.jobs).skip_target(id)
    }

    pub(crate) fn take_pending_initial_pause(&self) -> bool {
        lock(&self.backend).take_pending_initial_pause()
    }

    pub(crate) fn append_init_log(&self, id: u64, level: LogLevel, text: String) {
        lock(&self.jobs).append_local_line(id, level, text);
    }

    pub(crate) fn bump_logs(&self) {
        self.log_tx.send_modify(|v| *v += 1);
    }

    pub(crate) fn update_init_report(&self, id: u64, report: proto::InitReport, persist_now: bool) {
        lock(&self.jobs).update_init_report(id, report, persist_now);
    }

    pub(crate) async fn accept_migration(&self, req: &Request, session: &str, plan: &str, report: proto::DbMigrationReport) -> Result<proto::JobInfo, Response> {
        self.accept_db_job(req, JobKindName::DbMigration, format!("数据迁移（{} 张表）", report.tables.len()),
            || self.migrations.consume(req, session, plan), Some(report)).await
    }

    pub(crate) async fn accept_legacy_export(&self, req: &Request, plan: &str, count: usize) -> Result<proto::JobInfo, Response> {
        self.accept_db_job(req, JobKindName::DbLegacyExport, format!("旧库导出（{count} 张表）"),
            || self.legacy_exports.consume(req, plan), None).await
    }

    async fn accept_db_job(&self, req: &Request, kind: JobKindName, label: String,
        consume: impl FnOnce() -> Result<(), Response>, report: Option<proto::DbMigrationReport>,
    ) -> Result<proto::JobInfo, Response> {
        let _submit = self.submit.lock().await;
        let mut jobs = lock(&self.jobs);
        if let Some(id) = jobs.active_id() {
            return Err(busy(id));
        }
        consume()?;
        let id = jobs.create_local(NewJob {
            kind,
            args: JobArgs::default(),
            label,
            by: audit::clean_client(req.header(proto::HEADER_CLIENT)),
            from: req.peer.ip().to_string(),
            confirm: true,
            note: String::new(),
            chain: Vec::new(),
        });
        jobs.set_cancellable(id, true);
        if let Some(report) = report {
            jobs.update_migration(id, report, true);
        }
        Ok(jobs.get(id).expect("刚创建的数据库任务").clone())
    }

    pub(crate) fn migration_job(&self, id: u64) -> Option<proto::JobInfo> {
        lock(&self.jobs).get(id).filter(|j| j.kind == JobKindName::DbMigration).cloned()
    }

    pub(crate) fn record_migration_check(&self, id: u64, check: Option<proto::DbMigrationAcceptance>) -> Result<proto::JobInfo, Response> {
        lock(&self.jobs).record_migration_check(id, check)
            .map_err(|_| crate::db_admin::err(500, proto::error_code::INTERNAL, "验收结果未能保存，请核对任务目录后重试"))
    }

    pub(crate) fn record_mirror(&self, receipt: proto::MirrorReceipt) -> Result<(), &'static str> {
        lock(&self.jobs).record_mirror(receipt.progress.job_id, receipt)
            .map_err(|_| "镜像回执无法落盘，请核对任务目录")
    }

    pub(crate) fn mirror_receipt(&self, id: u64) -> Option<proto::MirrorReceipt> {
        lock(&self.jobs).get(id)?.legacy_export.clone()
    }

    pub(crate) fn unresolved_mirror(&self, target: &str) -> bool {
        lock(&self.jobs).unresolved_mirror(target)
    }

    pub(crate) fn update_migration(&self, id: u64, report: proto::DbMigrationReport, persist: bool) {
        lock(&self.jobs).update_migration(id, report, persist);
    }

    pub(crate) fn finish_init_job(&self, id: u64, exit_code: i32, message: String, report: proto::InitReport, cancelled: bool) {
        lock(&self.jobs).finish_local_init(id, exit_code, message, report, cancelled);
    }

    pub(crate) fn notify_public(&self, kind: NoticeKind, title: String, message: String) {
        self.notify(kind, title, message);
    }

    pub(crate) fn backend_port(&self) -> u16 {
        let s = read(&self.snap);
        backend_port_of(s.stack.as_ref())
    }

    pub(crate) fn project_name(&self) -> String {
        let s = read(&self.snap);
        s.stack
            .as_ref()
            .and_then(|st| {
                st.project
                    .as_ref()
                    .and_then(|p| {
                        let name = p.name.trim();
                        if !name.is_empty() {
                            Some(name.to_string())
                        } else {
                            let dir = p.dir.trim();
                            (!dir.is_empty()).then(|| dir.to_string())
                        }
                    })
                    .or_else(|| {
                        let name = st.name.trim();
                        (!name.is_empty()).then(|| name.to_string())
                    })
            })
            .unwrap_or_default()
    }

    pub(crate) fn dbnums_snapshot(&self) -> Vec<proto::DbnumRow> {
        read(&self.snap).dbnums.clone()
    }

    /// 任务的发起人和来源地址（升级报告里用）。
    pub(crate) fn client_of(&self, id: u64) -> Option<String> {
        lock(&self.jobs).get(id).map(|j| j.by.clone())
    }

    pub(crate) fn from_of(&self, id: u64) -> Option<String> {
        lock(&self.jobs).get(id).map(|j| j.from.clone())
    }

    pub(crate) fn stack(&self) -> Option<crate::backend::StackState> {
        read(&self.snap).stack.clone()
    }

    /// 动作前的就绪判断不能只看保留下来的服务状态。
    pub(crate) fn fresh_stack(&self) -> Option<crate::backend::StackState> {
        read(&self.snap).fresh_stack(Instant::now()).cloned()
    }

    /// 往这个站点的通知里放一条。调用方另外发布快照，`notice_seq` 才变。
    fn notify(&self, kind: NoticeKind, title: String, message: String) {
        let mut ring = lock(&self.notices);
        let n = ring.newest() + 1;
        ring.push(Notice { n, at: timefmt::now_iso(), kind, title, message });
    }
}

/// 登记表里的一个站点（安装根以外的）在运行时的样子。
struct OtherSite {
    /// 登记的名字。
    name: String,
    /// `sites\` 下的文件夹名。
    dir: String,
    /// 文件夹不在了的是 `None`（「目录丢失」）：不建后端，登记也不动。
    site: Option<Arc<Site>>,
}

pub(crate) struct Shared {
    boot: boot_recovery::Runtime,
    pub(crate) cfg: AgentConfig,
    addr: Mutex<SocketAddr>,
    instance: String,
    started_at: String,
    /// 安装根这个站点。整包升级、单服务升级、代理自己的日志行都落在它上面。
    default_site: Arc<Site>,
    /// 安装根以外的站点，按登记的先后。起来时照登记表建（[`open_registered_sites`]）。
    others: RwLock<Vec<OtherSite>>,
    /// 那些站点的事件泵。
    site_pumps: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// 造其它站点的后端用。没有就只有安装根这一个站点，也不报多站点能力。
    backend_factory: Option<BackendFactory>,
    /// 机器级的锁（规范 042）：一个站点改自己的工程名、工程代号、服务端口，或者新建一个站点，都要对照别的站点占着什么。
    /// 从对照到写下去（或者到任务收下）拿着它，不然两个站点可以同时各自查过，再写出同一个名字、代号或端口。
    /// 加锁的顺序：先这一把，再站点自己的提交锁（`Site::submit`）。
    sites_change: tokio::sync::Mutex<()>,
    /// 正在新建、还没登记的那个站点要的名字、工程代号和端口：盘上还看不到，但已经算占着。
    /// 新建任务收下时放进来，登记完或者没建成时清掉。
    creating: Mutex<Option<sites::SiteClaim>>,
    audit: AuditLog,
    auth: Mutex<AuthState>,
    /// 自动升级的一次性随机数池与会话/分片锁（设计 4.3）。
    pub(crate) upgrade: UpgradeHub,
    svc_upgrade: Arc<svc_upgrade::SvcUpgradeManager>,
    pub(crate) startup_exe_path: Option<PathBuf>,
    pub(crate) startup_exe_sha256: String,
    pub(crate) startup_exe_bytes: u64,
    instance_guard: Mutex<Option<sys::InstanceGuard>>,
    listen_ctrl_tx: tokio_mpsc::UnboundedSender<ListenCtrl>,
    shutdown_tx: watch::Sender<bool>,
    rt_handle: tokio::runtime::Handle,
}

impl Shared {
    pub(crate) fn listen_addr(&self) -> SocketAddr {
        *lock(&self.addr)
    }

    pub(crate) fn default_site(&self) -> &Arc<Site> {
        &self.default_site
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        *self.shutdown_tx.borrow()
    }

    /// 安装根以外、文件夹还在的站点。
    pub(crate) fn other_sites(&self) -> Vec<Arc<Site>> {
        read(&self.others).iter().filter_map(|o| o.site.clone()).collect()
    }

    /// 审计里记的站点：请求是带着哪个登记的站点来的（按登记的写法）。不带站点、指的是安装根那个站点、名字不认识，都是 `None`。
    /// 和路由认站点的顺序一致（[`site_by_segment`]：先认登记的名字）。
    fn audited_site(&self, req: &Request) -> Option<String> {
        let name = http::decode_path_segment(req.site.as_deref()?)?;
        read(&self.others).iter().find(|o| sites::same_name(&o.name, &name)).map(|o| o.name.clone())
    }

    pub(crate) fn begin_handover_release(&self) {
        let (tx, rx) = oneshot::channel();
        if self.listen_ctrl_tx.send(ListenCtrl::Release(tx)).is_ok() {
            let _ = self.rt_handle.block_on(async { tokio::time::timeout(Duration::from_secs(5), rx).await });
        }
        let _ = lock(&self.instance_guard).take();
    }

    pub(crate) fn rollback_handover_rebind(&self) {
        if self.cfg.single_instance && lock(&self.instance_guard).is_none() {
            if let Ok(Some(g)) = sys::acquire_single_instance(&sys::instance_mutex_names(&self.cfg.root)) {
                *lock(&self.instance_guard) = Some(g);
            }
        }
        let (tx, rx) = oneshot::channel();
        if self.listen_ctrl_tx.send(ListenCtrl::Rebind(self.cfg.listen, tx)).is_ok() {
            if let Ok(Ok(Ok(new_addr))) = self.rt_handle.block_on(async { tokio::time::timeout(Duration::from_secs(5), rx).await }) {
                *lock(&self.addr) = new_addr;
            }
        }
    }

    pub(crate) fn trigger_handover_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// 升级类动作进审计（和 `audit` 同一份文件，字段一致）。
    pub(crate) fn audit_upgrade(&self, req: &Request, action: &str, args: serde_json::Value, result: &str) {
        let entry = AuditEntry {
            t: timefmt::now_iso(),
            from_ip: req.peer.ip().to_string(),
            client: audit::clean_client(req.header(proto::HEADER_CLIENT)),
            site: self.audited_site(req),
            action: action.to_string(),
            args,
            job_id: None,
            confirm: None,
            result: result.to_string(),
        };
        if let Err(e) = self.audit.append(&entry) {
            self.agent_log(LogLevel::Error, format!("审计写不进去（{}）：{e}", self.audit.path().display()));
        }
    }

    /// 往「任务」日志来源推一行（升级状态机用），级别和 stack 的任务输出一样按内容猜。
    pub(crate) fn push_job_line(&self, site: &Site, text: &str) {
        let line = self.push_log(site, LogSourceName::Job, String::new(), LogLevel::guess(text), text.to_string());
        if let Some(l) = line {
            lock(&site.jobs).on_output(&l);
        }
        site.log_tx.send_modify(|v| *v += 1);
    }

    /// `/v1/ping` 报的协议版本：模拟数据时 `mock_ping_schema` 可以冒充别的版本，真实后端一律是真的。
    fn ping_schema(&self) -> u32 {
        match self.cfg.mock_ping_schema {
            Some(n) if self.default_site.mock => n,
            _ => proto::SCHEMA,
        }
    }

    /// 代理自己的日志行只有一份：记在安装根这个站点的 `agent` 日志来源里，同时写 `agent.log`。
    pub(crate) fn agent_log(&self, level: LogLevel, text: impl Into<String>) {
        let text = redact(text.into(), &self.cfg.redact_keywords);
        lock(&self.default_site.logs).push(LogSourceName::Agent, timefmt::now_hms(), level, text.clone());
        let word = match level {
            LogLevel::Warn => "WARN",
            LogLevel::Error => "ERROR",
            _ => "INFO",
        };
        let line = format!("{} {word} {text}\n", timefmt::now_iso());
        if self.cfg.write_agent_log {
            let _ = audit::append_rotating(&self.cfg.agent_log_path(), &line, self.cfg.audit_rotate_bytes);
        }
        if self.cfg.echo_log {
            print!("{line}");
        }
        self.default_site.log_tx.send_modify(|v| *v += 1);
    }

    fn push_log(&self, site: &Site, src: LogSourceName, t: String, level: LogLevel, text: String) -> Option<LogLine> {
        // 服务日志里时间空着的行是面板启动时补读的旧日志，不知道是什么时候写的：不补成现在
        let service = matches!(src, LogSourceName::Database | LogSourceName::Backend | LogSourceName::RsServer | LogSourceName::Frontend);
        let t = if t.is_empty() && !service { timefmt::now_hms() } else { t };
        let text = redact(text, &self.cfg.redact_keywords);
        lock(&site.logs).push(src, t, level, text)
    }

    pub(crate) fn audit(&self, req: &Request, action: &str, args: serde_json::Value, job_id: Option<u64>, confirm: Option<bool>, result: &str) {
        let entry = AuditEntry {
            t: timefmt::now_iso(),
            from_ip: req.peer.ip().to_string(),
            client: audit::clean_client(req.header(proto::HEADER_CLIENT)),
            site: self.audited_site(req),
            action: action.to_string(),
            args,
            job_id,
            confirm,
            result: result.to_string(),
        };
        if let Err(e) = self.audit.append(&entry) {
            self.agent_log(LogLevel::Error, format!("审计写不进去（{}）：{e}", self.audit.path().display()));
        }
    }

    /// 迁移由后台执行，审计沿用受理任务时保存的客户端和来源，不保留带授权头的请求。
    pub(crate) fn finish_migration(&self, site: &Site, id: u64, exit: Option<i32>, message: String) {
        self.finish_db_job(site, id, JobKindName::DbMigration, exit, message);
    }

    pub(crate) fn finish_db_job(&self, site: &Site, id: u64, kind: JobKindName, exit: Option<i32>, message: String) {
        let action = match kind {
            JobKindName::DbMigration => "db.migration.finish",
            JobKindName::DbLegacyExport => "db.legacy_export.finish",
            _ => return,
        };
        let entry = {
            let mut jobs = lock(&site.jobs);
            let Some(job) = jobs.get(id).filter(|j| j.state.is_active() && j.kind == kind) else { return };
            let entry = AuditEntry {
                t: timefmt::now_iso(),
                from_ip: job.from.clone(),
                client: job.by.clone(),
                site: site.name.clone(),
                action: action.into(),
                args: match job.legacy_export.as_ref() {
                    Some(m) => serde_json::json!({"exit_code":exit, "digest":m.progress.digest,
                        "trial":m.progress.trial, "commit":m.progress.commit,
                        "verified":m.progress.verified, "cleanup_pending":m.progress.cleanup_pending}),
                    None => serde_json::json!({ "exit_code": exit }),
                },
                job_id: Some(id),
                confirm: Some(job.confirm),
                result: match exit {
                    None => "cancelled",
                    Some(0) => "succeeded",
                    Some(proto::EXIT_PARTIAL) => "partial",
                    Some(_) => "failed",
                }.into(),
            };
            match exit {
                Some(code) => jobs.finish_local(id, code, message, None),
                None => jobs.finish_cancelled(id, message, None),
            }
            entry
        };
        if let Err(e) = self.audit.append(&entry) {
            self.agent_log(LogLevel::Error, format!("审计写不进去（{}）：{e}", self.audit.path().display()));
        }
        self.publish(site);
    }

    /// 不是哪个请求做的事（服务守护，规范 045）进审计：来源 `local`、客户端「守护」，站点照它登记的名字，别的和 `audit` 一样。
    pub(crate) fn audit_local(&self, site: &Site, action: &str, args: serde_json::Value, job_id: Option<u64>, result: &str) {
        let entry = AuditEntry {
            t: timefmt::now_iso(),
            from_ip: crate::watchdog::FROM.to_string(),
            client: if action.starts_with("boot.") { "开机恢复" } else {crate::watchdog::BY}.to_string(),
            site: site.name.clone(),
            action: action.to_string(),
            args,
            job_id,
            confirm: None,
            result: result.to_string(),
        };
        if let Err(e) = self.audit.append(&entry) {
            self.agent_log(LogLevel::Error, format!("审计写不进去（{}）：{e}", self.audit.path().display()));
        }
    }

    /// 重新拼快照、`seq` 加一、叫醒长轮询。还没收到第一份快照时什么都不做。
    pub(crate) fn publish(&self, site: &Site) {
        let (active, last) = {
            let j = lock(&site.jobs);
            (j.active_info().cloned(), j.last_finished_info().cloned())
        };
        let notice_seq = lock(&site.notices).newest();
        let log_heads = lock(&site.logs).heads();
        let watchdog = Some(lock(&site.watchdog).view(Instant::now()).wire());
        let seq = {
            let mut s = write(&site.snap);
            if s.stack.is_none() {
                return;
            }
            s.seq += 1;
            let x = Extras { agent_version: AGENT_VERSION, instance: &self.instance, active: active.as_ref(), last: last.as_ref(), notice_seq, log_heads, watchdog };
            let assembled = state::assemble(&s, &x);
            s.publish(assembled);
            s.seq
        };
        site.seq_tx.send_replace(seq);
    }

    /// 处理一个后端事件。返回要不要重新发布快照。
    fn apply(&self, site: &Site, ev: BackendEvent) -> bool {
        match ev {
            BackendEvent::Snapshot(s) => {
                {
                    let mut logs = lock(&site.logs);
                    for svc in &s.services {
                        logs.set_file(LogSourceName::from_svc(svc.svc), svc.log.clone());
                    }
                }
                write(&site.snap).sampled(*s, Instant::now(), SystemTime::now());
                true
            }
            BackendEvent::SnapshotFailed { reason } => {
                write(&site.snap).sample_failed();
                self.agent_log(LogLevel::Warn, format!("{}后端这一轮没采到快照：{reason}", site.tag()));
                true
            }
            BackendEvent::Metrics(m) => {
                write(&site.snap).metrics = Some(*m);
                true
            }
            BackendEvent::BackendJobs(b) => {
                write(&site.snap).backend_jobs = Some(*b);
                true
            }
            BackendEvent::JobStarted { id, kind } => {
                let aid = lock(&site.jobs).on_started(id, kind);
                self.agent_log(LogLevel::Info, format!("{}任务 {aid}（{}）开始", site.tag(), kind.label()));
                true
            }
            BackendEvent::JobFinished { id, kind, exit_code, message } => {
                let fin = lock(&site.jobs).on_finished(id, exit_code, &message);
                match fin {
                    Finish::Next(cmd) => site.backend_send(cmd),
                    Finish::Done(aid) => self.agent_log(LogLevel::Info, format!("{}任务 {aid}（{}）结束：退出码 {exit_code}", site.tag(), kind.label())),
                    Finish::Unknown => {}
                }
                true
            }
            BackendEvent::LogLines(lines) => {
                for l in lines {
                    let src = l.source;
                    if let Some(line) = self.push_log(site, src, l.time, l.level, l.text) {
                        if src == LogSourceName::Job {
                            lock(&site.jobs).on_output(&line);
                        }
                    }
                }
                site.log_tx.send_modify(|v| *v += 1);
                false
            }
            BackendEvent::Notice { kind, title, message } => {
                {
                    let mut ring = lock(&site.notices);
                    let n = ring.newest() + 1;
                    ring.push(Notice { n, at: timefmt::now_iso(), kind, title: title.clone(), message: message.clone() });
                }
                if let Some(id) = lock(&site.jobs).on_notice(kind, &title, &message) {
                    self.agent_log(LogLevel::Warn, format!("{}任务 {id} 后端没接：{title}：{message}", site.tag()));
                }
                true
            }
            BackendEvent::Doctor(report) => {
                lock(&site.jobs).on_doctor(report);
                true
            }
            BackendEvent::DownBusy { reasons } => {
                lock(&site.jobs).on_down_busy(reasons);
                true
            }
            BackendEvent::Dbnums(rows) => {
                let mut s = write(&site.snap);
                s.dbnums = rows;
                s.dbnums_at = Some(SystemTime::now());
                s.dbnums_seq += 1;
                true
            }
            BackendEvent::Rooms(rooms) => {
                // 只留这一份，叫醒等着的 `GET /v1/rooms`。不发布状态：`seq` 不变，状态长轮询不被叫醒
                let seq = {
                    let mut s = write(&site.snap);
                    room_list::store(&mut s, *rooms, SystemTime::now())
                };
                site.rooms_tx.send_replace(seq);
                false
            }
            BackendEvent::UpdatePreview(rows) => {
                lock(&site.jobs).on_preview(rows);
                true
            }
            BackendEvent::HistorySeed(seed) => {
                let mut s = write(&site.snap);
                s.history = Some(*seed);
                s.history_seq += 1;
                true
            }
        }
    }

    /// 每秒一次：收下太久没开始的任务标 lost；读 `logs\stack\` 的文件尾。
    fn tick(&self, site: &Site) {
        let lost = lock(&site.jobs).check_timeouts(jobs::START_TIMEOUT);
        for id in &lost {
            self.agent_log(LogLevel::Warn, format!("{}任务 {id}：后端 {} 秒内没有开始它，标成 lost", site.tag(), jobs::START_TIMEOUT.as_secs()));
        }
        let (lines, file) = {
            let mut t = lock(&site.stack_tail);
            let lines = t.poll();
            (lines, t.file().map(|p| p.display().to_string()))
        };
        if let Some(f) = file {
            lock(&site.logs).set_file(LogSourceName::Stack, f);
        }
        if !lines.is_empty() {
            for text in lines {
                let level = LogLevel::guess(&text);
                self.push_log(site, LogSourceName::Stack, String::new(), level, text);
            }
            site.log_tx.send_modify(|v| *v += 1);
        }
        if !lost.is_empty() {
            self.publish(site);
        }
    }

    /// 一份新快照之后问一次守护（规范 045）：要做的事交给这个站点的执行任务（[`watchdog_exec`]），这里不等锁、不碰盘。
    fn ask_watchdog(&self, site: &Site, todo: &tokio_mpsc::UnboundedSender<WatchdogTodo>) {
        let Some(mut sample) = sample_of(site) else { return };
        self.boot.filter(site,&mut sample);
        let actions = lock(&site.watchdog).observe(&sample, &watchdog_now());
        for a in actions {
            let _ = todo.send(WatchdogTodo::Act(a));
        }
    }

    fn url_host(&self, req: &Request) -> String {
        if let Some(h) = state::host_of_url(&self.cfg.public_url) {
            return h;
        }
        if let Some(h) = req.header("host").and_then(state::host_from_header) {
            return h;
        }
        match req.local.ip() {
            IpAddr::V6(v6) => format!("[{v6}]"),
            ip => ip.to_string(),
        }
    }
}

// ───────────────────────── 起停 ─────────────────────────

/// `run_agent` 在已有一个实例时返回的错误（开发 bin 据此以退出码 2 退出）。
#[derive(Debug)]
pub struct AlreadyRunning;

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("这个安装根已经有一个代理在跑了（单实例互斥量被占着）")
    }
}

impl std::error::Error for AlreadyRunning {}

/// 在跑的代理。单测和嵌入方用它拿实际端口、关掉代理。
pub struct AgentHandle {
    addr: SocketAddr,
    shared: Arc<Shared>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl AgentHandle {
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// 这次运行的标识。
    pub fn instance(&self) -> &str {
        &self.shared.instance
    }

    /// 这个代理能不能有多个站点：起的时候给了后端工厂才能。
    pub fn multi_site(&self) -> bool {
        self.shared.backend_factory.is_some()
    }

    /// 停接新连接、停事件泵、关各站点的后端（服务留着）。
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for t in self.tasks {
            let _ = t.await;
        }
        let site_pumps = std::mem::take(&mut *lock(&self.shared.site_pumps));
        for t in site_pumps {
            let _ = t.await;
        }
        let shared = self.shared.clone();
        let _ = tokio::task::spawn_blocking(move || {
            lock(&shared.default_site.backend).shutdown();
            for site in shared.other_sites() {
                lock(&site.backend).shutdown();
            }
        })
        .await;
    }

    /// 一直等到被关掉（`run_agent` 用）。
    pub async fn wait(mut self) {
        for t in self.tasks.drain(..) {
            let _ = t.await;
        }
    }

    /// 接管时旧代理放不掉单实例互斥量（`takeover::TakeoverGuard::Later`），这边已经先起来了：
    /// 等旧进程退出、互斥量空出来，就补拿回来交给服务端保管（下次交接照常放得掉）。
    pub(crate) fn take_instance_guard_later(&self) {
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let names = sys::instance_mutex_names(&shared.cfg.root);
            let started = std::time::Instant::now();
            loop {
                if lock(&shared.instance_guard).is_some() {
                    return;
                }
                if let Ok(Some(g)) = sys::acquire_single_instance(&names) {
                    let note = g.note().map(str::to_owned);
                    let mut slot = lock(&shared.instance_guard);
                    if slot.is_none() {
                        *slot = Some(g);
                    }
                    drop(slot);
                    shared.agent_log(LogLevel::Info, format!("旧代理已退出，单实例互斥量补拿到了（等了 {:.1} 秒）", started.elapsed().as_secs_f32()));
                    if let Some(n) = note {
                        shared.agent_log(LogLevel::Warn, n);
                    }
                    return;
                }
                // 旧进程正常一两秒就退出；老不退的（卡死了）慢慢看，反正它占着互斥量，别的代理也起不来
                std::thread::sleep(if started.elapsed() < Duration::from_secs(60) { Duration::from_millis(200) } else { Duration::from_secs(5) });
            }
        });
    }

    /// 单实例互斥量现在是否在服务端手里（单测用）。
    #[cfg(test)]
    pub(crate) fn holds_instance_guard(&self) -> bool {
        lock(&self.shared.instance_guard).is_some()
    }
}

/// 起代理：令牌、监听、任务表读回、交接单恢复、崩溃恢复 `recover()`、后端、事件泵。返回后就已经在接连接了。
///
/// 这样起来的代理只有安装根这一个站点，`backend` 就是它的后端。要能有多个站点，用 [`start_agent_with_factory`]。
pub async fn start_agent(config: AgentConfig, backend: Box<dyn AgentBackend>) -> anyhow::Result<AgentHandle> {
    start_agent_with_guard(config, backend, None, None).await
}

/// 同 [`start_agent`]，另外给一个后端工厂：`backend` 还是安装根那个站点的，其它站点的后端由工厂造。
pub async fn start_agent_with_factory(config: AgentConfig, backend: Box<dyn AgentBackend>, factory: BackendFactory) -> anyhow::Result<AgentHandle> {
    start_agent_with_guard(config, backend, Some(factory), None).await
}

pub(crate) async fn start_agent_with_guard(
    config: AgentConfig,
    mut backend: Box<dyn AgentBackend>,
    backend_factory: Option<BackendFactory>,
    instance_guard: Option<sys::InstanceGuard>,
) -> anyhow::Result<AgentHandle> {
    let (_token, created, acl_note) = token::ensure(&config.token_path(), config.protect_token_file)?;
    let takeover = crate::has_takeover_flag() || crate::handover_pending(&config.root);
    let listener = if takeover {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        loop {
            match TcpListener::bind(config.listen).await {
                Ok(l) => break l,
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(e) => return Err(anyhow::anyhow!("听不了 {}：{e}", config.listen)),
            }
        }
    } else {
        TcpListener::bind(config.listen).await.map_err(|e| anyhow::anyhow!("听不了 {}：{e}", config.listen))?
    };
    let addr = listener.local_addr()?;
    let (mut table, mut job_notes) = JobTable::load(config.jobs_dir());
    let handover_done = upgrade::complete_handover_on_startup(&config.root, &mut table);
    if let Some(ref done) = handover_done {
        job_notes.push(done.message.clone());
    }
    // 旁边的旧代理 exe：交接对上了的，等旧进程那 20 秒的应答等待过去再删（它交接失败要拿 .old 换回来）；
    // 没有交接单却还剩着的，是上次没删掉的，直接删。
    let stale_old = match &handover_done {
        Some(done) => done.stale_old.clone().map(|p| (p, Duration::from_secs(30))),
        None => upgrade::leftover_old_exe(&config.root).map(|p| (p, Duration::ZERO)),
    };
    if let Some((old, wait)) = stale_old {
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            for _ in 0..60 {
                if std::fs::remove_file(&old).is_ok() || !old.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }
    let (restored, restored_jobs) = table.recent_output(jobs::RESTORE_OUTPUT_LINES);
    let (sink, stream) = EventSink::channel();
    let label = backend.label();
    backend.start(sink);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (listen_ctrl_tx, listen_ctrl_rx) = tokio_mpsc::unbounded_channel();
    let instance = format!("{}-{}", timefmt::stamp(SystemTime::now()), std::process::id());
    let auth = AuthState {
        path: config.token_path(),
        auth_path: config.auth_path(),
        hash: None,
        mtime: None,
        auth_mtime: None,
        username: config.auth.username.clone(),
        password: config.auth.password.clone(),
        revoked_sessions: VecDeque::new(),
        failures: HashMap::new(),
    };
    let startup_exe_path = std::env::current_exe().ok();
    let (startup_exe_sha256, startup_exe_bytes) = startup_exe_path
        .as_ref()
        .map(|p| (store::file_sha256(p).unwrap_or_default(), std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)))
        .unwrap_or_default();
    let (site_watchdog, watchdog_note) = open_watchdog(&config, &config.root);
    let default_site = Arc::new(Site::new(config.root.clone(), None, backend, table, config.log_ring_lines, site_watchdog));
    *lock(&default_site.watchdog_error) = watchdog_note.clone();
    let shared = Arc::new(Shared {
        boot: boot_recovery::Runtime::new(&config),
        addr: Mutex::new(addr),
        instance,
        started_at: timefmt::now_iso(),
        default_site,
        others: RwLock::new(Vec::new()),
        site_pumps: Mutex::new(Vec::new()),
        backend_factory,
        sites_change: tokio::sync::Mutex::new(()),
        creating: Mutex::new(None),
        audit: AuditLog::new(config.audit_path(), config.audit_rotate_bytes),
        auth: Mutex::new(auth),
        upgrade: UpgradeHub::new(),
        svc_upgrade: Arc::new(svc_upgrade::SvcUpgradeManager::new(config.root.clone())),
        startup_exe_path,
        startup_exe_sha256,
        startup_exe_bytes,
        instance_guard: Mutex::new(instance_guard),
        listen_ctrl_tx,
        shutdown_tx: shutdown_tx.clone(),
        rt_handle: tokio::runtime::Handle::current(),
        cfg: config,
    });
    lock(&shared.auth).refresh();
    shared.agent_log(LogLevel::Info, format!("代理 {AGENT_VERSION} 起来了：听 {addr}，安装根 {}，后端「{label}」", shared.cfg.root.display()));
    let lock_note = lock(&shared.instance_guard).as_ref().and_then(|g| g.note().map(str::to_owned));
    if let Some(n) = lock_note {
        shared.agent_log(LogLevel::Warn, n);
    }
    if created {
        shared.agent_log(LogLevel::Info, format!("第一次起来：生成了令牌文件 {}（{acl_note}）。在服务器上用 show-token 看", shared.cfg.token_path().display()));
    }
    for n in job_notes {
        shared.agent_log(LogLevel::Info, n);
    }
    if let Some(done) = handover_done {
        let (kind, title) = match done.report.outcome {
            proto::UpgradeOutcome::Ok => (NoticeKind::Success, "代理已升级"),
            proto::UpgradeOutcome::RolledBack => (NoticeKind::Warning, "代理升级没有完成，还是旧版"),
            _ => (NoticeKind::Error, "代理升级没有完成"),
        };
        if !done.ok {
            shared.agent_log(LogLevel::Error, format!("代理交接收尾：{}", done.message));
        }
        let mut ring = lock(&shared.default_site.notices);
        let n = ring.newest() + 1;
        ring.push(Notice { n, at: timefmt::now_iso(), kind, title: title.into(), message: done.message });
    }
    if !restored.is_empty() {
        let count = restored.len();
        {
            let mut logs = lock(&shared.default_site.logs);
            for l in restored {
                logs.push(LogSourceName::Job, l.t, l.level, redact(l.text, &shared.cfg.redact_keywords));
            }
        }
        shared.agent_log(LogLevel::Info, format!("把重起前最近 {restored_jobs} 个任务的输出放回了「任务」日志（{count} 行，时刻照原样）"));
    }
    if !addr.ip().is_loopback() {
        shared.agent_log(LogLevel::Warn, format!("在听非本机地址 {addr}：局域网里的机器拿到令牌就能连；记得只在 Domain、Private 网络放行这个端口"));
    }
    match shared.cfg.mock_ping_schema {
        Some(n) if shared.default_site.mock => {
            shared.agent_log(LogLevel::Warn, format!("模拟：/v1/ping 报协议 {n}（mock_ping_schema，冒充老代理给面板自检用；别的端点照旧报 {}）", proto::SCHEMA))
        }
        Some(_) => shared.agent_log(LogLevel::Warn, "mock_ping_schema 只在模拟数据时有效：这是真实后端，不理它"),
        None => {}
    }
    for n in &shared.cfg.watchdog.notes {
        shared.agent_log(LogLevel::Warn, n.clone());
    }
    if let Some(n) = watchdog_note {
        shared.agent_log(LogLevel::Warn, n);
    }

    // 先起事件泵，让快照通道处于活跃状态；在开始接 HTTP 连接前执行崩溃恢复 `recover()` 与 7 天清理 GC
    let pump = tokio::spawn(pump(shared.clone(), shared.default_site.clone(), stream, shutdown_rx.clone()));
    let recover_sh = shared.clone();
    let recovered = tokio::task::spawn_blocking(move || {
        svc_upgrade::recover_interrupted_frontend_swap(&recover_sh.cfg.root, |line| recover_sh.agent_log(LogLevel::Warn, line));
        let env = upgrade::SharedEnv::for_recover(recover_sh.clone());
        crate::upgrade_run::recover(&recover_sh.cfg.root, &env)
    })
    .await;
    match recovered {
        // 恢复那一步自己崩了：磁盘可能停在半新半旧。不能当没事——记日志、发通知，让人知道要看。
        // 照样起来接请求：代理不起来的话，远程连看都看不到，也没法再下一次换回。
        Err(e) => {
            let msg = format!("启动时的升级中断恢复没有跑完（{e}）：安装目录可能停在半新半旧，请核对 run\\gui\\upgrade\\applied 下最近一次的日志，必要时再下一次「换回」");
            shared.agent_log(LogLevel::Error, msg.clone());
            let mut ring = lock(&shared.default_site.notices);
            let n = ring.newest() + 1;
            ring.push(Notice { n, at: timefmt::now_iso(), kind: NoticeKind::Error, title: "升级中断恢复没有跑完".into(), message: msg });
        }
        Ok(reports) => {
            for report in reports {
                let (level, kind, title) = match report.outcome {
                    proto::UpgradeOutcome::Ok | proto::UpgradeOutcome::NothingToDo => (LogLevel::Info, NoticeKind::Success, "升级中断恢复完成"),
                    proto::UpgradeOutcome::RolledBack => (LogLevel::Warn, NoticeKind::Warning, "升级中断已换回"),
                    _ => (LogLevel::Error, NoticeKind::Error, "升级中断恢复失败"),
                };
                shared.agent_log(level, format!("崩溃恢复（{}）：{}", report.id, report.message));
                let mut ring = lock(&shared.default_site.notices);
                let n = ring.newest() + 1;
                ring.push(Notice { n, at: timefmt::now_iso(), kind, title: title.into(), message: report.message });
            }
        }
    }
    let gc_sh = shared.clone();
    if let Ok(gc_res) = tokio::task::spawn_blocking(move || {
        let (rs, rb) = store::gc(&gc_sh.cfg.root, store::RETENTION);
        let rj = jobs::gc(&gc_sh.cfg.jobs_dir(), jobs::KEEP_IN_MEMORY, store::RETENTION);
        (rs, rb, rj)
    })
    .await
    {
        if gc_res.0 + gc_res.1 + gc_res.2 > 0 {
            shared.agent_log(LogLevel::Info, format!("启动清理 7 天前过期数据：会话 {} 个、内容库 {} 个、旧任务文件 {} 个", gc_res.0, gc_res.1, gc_res.2));
        }
    }

    // 安装根以外的站点：照登记表建起来，各有自己的任务表、日志和事件泵。放在开始接连接之前：第一个请求来时站点已经认得了
    let sites_sh = shared.clone();
    let sites_rx = shutdown_rx.clone();
    if let Err(e) = tokio::task::spawn_blocking(move || open_registered_sites(&sites_sh, &sites_rx)).await {
        shared.agent_log(LogLevel::Error, format!("照登记表建站点时出了异常（{e}）：没建起来的站点这次用不了，登记表没有动"));
    }

    let boot = shared.clone();
    match tokio::task::spawn_blocking(move || crate::broker::ensure_desired(&boot.cfg.root)).await {
        Ok(Some(e)) => shared.agent_log(LogLevel::Warn, format!("协同 broker 没有起来：{e}（每 60 秒再试一次）")),
        Ok(None) => {}
        Err(e) => shared.agent_log(LogLevel::Error, format!("协同 broker 恢复任务异常：{e}")),
    }
    let broker_task = tokio::spawn(broker_retry_loop(shared.clone(), shutdown_rx.clone()));
    let recovery = tokio::spawn(boot_recovery::run(shared.clone(), shutdown_rx.clone()));
    let accept = tokio::spawn(accept_loop(shared.clone(), listener, listen_ctrl_rx, shutdown_rx));
    Ok(AgentHandle { addr, shared, shutdown_tx, tasks: vec![pump, accept, broker_task, recovery] })
}

/// `desired = running` 但进程不在时，每 60 秒再拉一次。同一种失败只记一次日志，免得刷屏。
async fn broker_retry_loop(sh: Arc<Shared>, mut shutdown: watch::Receiver<bool>) {
    let mut logged = String::new();
    loop {
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
        }
        if *shutdown.borrow() {
            return;
        }
        let root = sh.cfg.root.clone();
        match tokio::task::spawn_blocking(move || crate::broker::ensure_desired(&root)).await {
            Ok(Some(e)) if e != logged => {
                sh.agent_log(LogLevel::Warn, format!("协同 broker 没有起来：{e}"));
                logged = e;
            }
            Ok(None) if !logged.is_empty() => {
                sh.agent_log(LogLevel::Info, "协同 broker 起来了");
                logged.clear();
            }
            Err(e) => sh.agent_log(LogLevel::Error, format!("协同 broker 恢复任务异常：{e}")),
            _ => {}
        }
    }
}

/// 照登记表把安装根以外的站点建起来。起代理时没给后端工厂的不建：那样的代理只有安装根这一个站点。
///
/// 建之前先收拾上一次没走完的新建（拷到一半代理被关了）：这时还没开始收请求，没有新建任务在跑（[`sites::sweep_unfinished`]）。
///
/// 登记了但文件夹不在的列为「目录丢失」，不建后端；登记表读不懂就当没有别的站点。这两种情况都只记日志，登记表原样留着：
/// 文件夹可能只是暂时不在（盘没挂上），删了登记就找不回来了。
fn open_registered_sites(sh: &Arc<Shared>, shutdown: &watch::Receiver<bool>) {
    let reg = match sites::load_registry(&sh.cfg.root) {
        Ok(reg) => reg,
        Err(e) => {
            sh.agent_log(LogLevel::Error, format!("{e}。这次先当这台机器只有安装根一个站点；登记表没有动，修好后重启代理"));
            return;
        }
    };
    if sh.backend_factory.is_some() {
        for action in sites::sweep_unfinished(&sh.cfg.root, &reg) {
            let dir = format!("{}\\{}", sites::SITES_DIR, action.dir());
            match action {
                sites::SweepAction::Removed { .. } => sh.agent_log(LogLevel::Warn, format!("上一次新建站点没走完：没建完的文件夹 {dir} 已经删掉（它没登记，带着「正在创建」的标记）")),
                sites::SweepAction::MarkerCleared { .. } => sh.agent_log(LogLevel::Info, format!("站点文件夹 {dir} 已经登记，只是「正在创建」的标记上次没来得及去掉：现在去掉了")),
                sites::SweepAction::Failed { error, .. } => sh.agent_log(LogLevel::Error, format!("上一次新建站点留下的文件夹 {dir} 没收拾成：{error}。代理下次起来时再试")),
            }
        }
    }
    if reg.sites.is_empty() {
        return;
    }
    let Some(factory) = sh.backend_factory.clone() else {
        sh.agent_log(LogLevel::Warn, format!("登记表里有 {} 个站点，但这个代理起的时候没带后端工厂：只管安装根这一个站点", reg.sites.len()));
        return;
    };
    for entry in reg.sites {
        let root = sites::site_root(&sh.cfg.root, &entry.dir);
        let site = if root.is_dir() {
            let (site, stream) = open_site(sh, &factory, &entry.name, root);
            lock(&sh.site_pumps).push(sh.rt_handle.spawn(pump(sh.clone(), site.clone(), stream, shutdown.clone())));
            sh.agent_log(LogLevel::Info, format!("站点「{}」起来了：文件夹 {}\\{}，后端「{}」", entry.name, sites::SITES_DIR, entry.dir, site.label));
            Some(site)
        } else {
            sh.agent_log(
                LogLevel::Warn,
                format!("站点「{}」登记着，但它的文件夹不在了（{}\\{}）：列为「目录丢失」，不起它的后端；登记没有动", entry.name, sites::SITES_DIR, entry.dir),
            );
            None
        };
        write(&sh.others).push(OtherSite { name: entry.name, dir: entry.dir, site });
    }
}

/// 把一个登记的站点建起来：读回它自己的任务表（在它的文件夹里）、清掉过期的任务文件、把重起前最近的任务输出放回它的「任务」日志，
/// 再用工厂造它的后端并起来。返回站点和它的事件流，事件流要交给一个 [`pump`]。
fn open_site(sh: &Shared, factory: &BackendFactory, name: &str, root: PathBuf) -> (Arc<Site>, EventStream) {
    let jobs_dir = site_paths::jobs_dir(&root);
    let (table, notes) = JobTable::load(jobs_dir.clone());
    let _ = jobs::gc(&jobs_dir, jobs::KEEP_IN_MEMORY, store::RETENTION);
    let (restored, _) = table.recent_output(jobs::RESTORE_OUTPUT_LINES);
    let mut backend = factory(&SiteSeed { root: root.clone(), name: name.to_string() });
    let (sink, stream) = EventSink::channel();
    backend.start(sink);
    let (site_watchdog, watchdog_note) = open_watchdog(&sh.cfg, &root);
    let site = Arc::new(Site::new(root, Some(name.to_string()), backend, table, sh.cfg.log_ring_lines, site_watchdog));
    *lock(&site.watchdog_error) = watchdog_note.clone();
    {
        let mut logs = lock(&site.logs);
        for l in restored {
            logs.push(LogSourceName::Job, l.t, l.level, redact(l.text, &sh.cfg.redact_keywords));
        }
    }
    for n in notes {
        sh.agent_log(LogLevel::Info, format!("{}{n}", site.tag()));
    }
    if let Some(n) = watchdog_note {
        sh.agent_log(LogLevel::Warn, format!("{}{n}", site.tag()));
    }
    (site, stream)
}

/// 一个站点的守护：照 `agent.toml [watchdog]` 建，读回上次存在 `run\gui\watchdog.json` 的开关、暂停和最近的记录。
/// 配置异常时保持关闭，原文件交给管理员核对。
fn open_watchdog(cfg: &AgentConfig, root: &Path) -> (Watchdog, Option<String>) {
    match watchdog::load(&site_paths::watchdog_json(root)) {
        Ok(Some(saved)) => (Watchdog::restore(cfg.watchdog.clone(), saved), None),
        Ok(None) => (Watchdog::new(cfg.watchdog.clone()), None),
        Err(e) => {
            let mut safe = cfg.watchdog.clone();
            safe.enabled = false;
            (Watchdog::new(safe), Some(format!("服务守护：{e}。暂不自动重启，请先修复守护记录")))
        }
    }
}

async fn pump(sh: Arc<Shared>, site: Arc<Site>, mut stream: EventStream, mut shutdown: watch::Receiver<bool>) {
    let (watchdog_tx, watchdog_rx) = tokio_mpsc::unbounded_channel();
    let watchdog_task = tokio::spawn(watchdog_exec(sh.clone(), site.clone(), watchdog_rx, shutdown.clone()));
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ticks = 0u64;
    loop {
        tokio::select! {
            ev = stream.recv() => {
                let Some(ev) = ev else { break };
                let mut sampled = matches!(ev, BackendEvent::Snapshot(_));
                let mut ended = matches!(ev, BackendEvent::JobFinished { .. });
                let mut dirty = sh.apply(&site, ev);
                // 同一轮采样的快照、指标、后端任务一起到：攒 30 毫秒再发布，seq 只加一次
                tokio::time::sleep(Duration::from_millis(30)).await;
                while let Some(ev) = stream.try_recv() {
                    sampled |= matches!(ev, BackendEvent::Snapshot(_));
                    ended |= matches!(ev, BackendEvent::JobFinished { .. });
                    dirty |= sh.apply(&site, ev);
                }
                if dirty {
                    sh.publish(&site);
                }
                if sampled || ended {
                    let _ = watchdog_tx.send(WatchdogTodo::Settle);
                }
                if sampled {
                    sh.ask_watchdog(&site, &watchdog_tx);
                }
            }
            _ = tick.tick() => {
                ticks += 1;
                if ticks % 10 == 0 && lock(&site.watchdog_error).is_some() {
                    let _ = watchdog_tx.send(WatchdogTodo::Settle);
                }
                let s = sh.clone();
                let st = site.clone();
                let do_gc = ticks % 3600 == 0;
                let _ = tokio::task::spawn_blocking(move || {
                    s.tick(&st);
                    if do_gc {
                        // 升级目录整台机器只有一份，由安装根那个站点的泵清；任务文件各站点清各自的
                        if st.is_default() {
                            let _ = store::gc(&s.cfg.root, store::RETENTION);
                        }
                        let _ = jobs::gc(&site_paths::jobs_dir(&st.root), jobs::KEEP_IN_MEMORY, store::RETENTION);
                    }
                }).await;
            }
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
    drop(watchdog_tx);
    let _ = watchdog_task.await;
}

/// 守护看的样本：最新一份快照里四个服务的启用、状态、原因码、进程号，加上这个站点正在跑的任务。还没采到快照是 `None`。
fn sample_of(site: &Site) -> Option<watchdog::Sample> {
    let active_job = site.active_job_id();
    let s = read(&site.snap);
    s.stack.as_ref()?;
    let services = s
        .snapshot
        .as_ref()?
        .services
        .iter()
        .map(|v| watchdog::SvcView { svc: v.name, enabled: v.enabled, state: v.state, reason: v.reason_code, pid: v.pid })
        .collect();
    Some(watchdog::Sample { services, active_job })
}

fn watchdog_now() -> watchdog::Now {
    watchdog::Now { mono: Instant::now(), wall: timefmt::now_iso() }
}

/// 泵交给守护执行任务（[`watchdog_exec`]）的事。
enum WatchdogTodo {
    /// 判定说这一轮要做的事。
    Act(watchdog::Action),
    /// 来了一份快照，或者有任务结束了：核一下守护交的任务结束没有（[`settle_watchdog`]）。
    Settle,
}

/// 守护的执行任务，一个站点一个，跟着泵起（规范 045）：泵把判定要做的事交过来，这里探锁、拿提交锁、交任务，发通知、写日志、记审计；
/// 守护交的任务结束了把结果交回判定。每做完一件，要存盘的东西变了就存。
/// 泵停了（站点收掉、代理要退）就不再有新的事，这里做完手上这件、再存一次盘也停；泵等它停了才算停完。
async fn watchdog_exec(sh: Arc<Shared>, site: Arc<Site>, mut todo: tokio_mpsc::UnboundedReceiver<WatchdogTodo>, shutdown: watch::Receiver<bool>) {
    while let Some(item) = todo.recv().await {
        if *shutdown.borrow() {
            break;
        }
        match item {
            WatchdogTodo::Settle => settle_watchdog(&sh, &site),
            WatchdogTodo::Act(watchdog::Action::Restart { svc, pid, why }) => watchdog_restart(&sh, &site, svc, pid, why).await,
            WatchdogTodo::Act(watchdog::Action::Remind { svc, why }) => {
                sh.agent_log(LogLevel::Warn, format!("{}服务守护：{why}", site.tag()));
                site.notify(NoticeKind::Warning, format!("{}没有自动重启", svc.title()), why);
                sh.publish(&site);
            }
            WatchdogTodo::Act(watchdog::Action::Pause { svc, why }) => {
                sh.agent_log(LogLevel::Warn, format!("{}服务守护暂停了{}的自动重启：{why}", site.tag(), svc.title()));
                sh.audit_local(&site, "watchdog.pause", serde_json::json!({ "service": svc, "why": why }), None, "paused");
                site.notify(NoticeKind::Warning, format!("{}暂停自动重启", svc.title()), format!("{why}。查明原因后手动启动它，起来以后守护接着管"));
                sh.publish(&site);
            }
        }
        save_watchdog(&sh, &site).await;
    }
    save_watchdog(&sh, &site).await;
}

/// 交守护的启动任务（计划 2.2）：探锁 → 拿提交锁 → 再看一次有没有任务、再问一次判定 → 用 `plan` 拼 → 收下、交给后端。
/// 哪一步没过都告诉判定这次没交成，下一份快照再说。
async fn watchdog_restart(sh: &Arc<Shared>, site: &Arc<Site>, svc: SvcName, pid: Option<u32>, why: String) {
    let skip = |reason: String| lock(&site.watchdog).not_submitted(svc, &reason);
    match sys::stack_lock_busy(&site.root) {
        Ok(false) => {}
        Ok(true) => return skip("有 stack 命令在起停（stack.lock 占着），等它结束".into()),
        Err(e) => {
            sh.agent_log(LogLevel::Warn, format!("{}服务守护：{e}，当作有 stack 命令在跑", site.tag()));
            return skip(format!("{e}，当作有 stack 命令在跑"));
        }
    }
    let _dispatch = sh.boot.submit.lock().await;
    if boot_recovery::automatic_busy(sh) {return skip("另一自动任务或升级进行中".into())}
    let _submitting = site.submit.lock().await;
    if let Some(id) = site.active_job_id() {
        return skip(format!("任务 #{id} 在跑，等它结束"));
    }
    let still_gone = site.fresh_stack().is_some() && sample_of(site).is_some_and(|mut s| {
        sh.boot.filter(site, &mut s);
        s.services.iter().any(|v| v.svc == svc && v.gone())
    });
    if !lock(&site.watchdog).confirm(svc, still_gone) {
        return;
    }
    let jr = JobRequest { kind: JobKindName::Start, args: JobArgs { service: Some(svc), ..Default::default() }, confirm: false, note: why.clone() };
    let (label, mut chain) = match plan(&jr) {
        Ok(p) => p,
        Err(e) => return skip(e),
    };
    if cfg!(windows) && !site.mock {
        chain = vec![BackendCommand::RecoverService(svc, None)];
    }
    let new = NewJob { kind: jr.kind, args: jr.args, label: label.clone(), by: watchdog::BY.into(), from: watchdog::FROM.into(), confirm: false, note: why.clone(), chain };
    let s = site.clone();
    let created = tokio::task::spawn_blocking(move || {
        let mut table = lock(&s.jobs);
        match table.active_id() {
            Some(busy) => Err(busy),
            None => Ok(table.create(new)),
        }
    })
    .await;
    let (id, first) = match created {
        Ok(Ok(v)) => v,
        Ok(Err(busy)) => return skip(format!("任务 #{busy} 在跑，等它结束")),
        Err(e) => {
            sh.agent_log(LogLevel::Error, format!("{}服务守护建任务时出了异常：{e}", site.tag()));
            return skip(format!("建任务时出了异常：{e}"));
        }
    };
    site.backend_send(first);
    lock(&site.watchdog).started(svc, id, pid, &watchdog_now());
    sh.audit_local(site, "watchdog.restart", serde_json::json!({ "service": svc, "pid": pid, "why": why }), Some(id), "accepted");
    sh.agent_log(LogLevel::Info, format!("{}服务守护：{}的{why}，交了任务 {id}（{label}）", site.tag(), svc.title()));
    site.notify(NoticeKind::Info, format!("自动重启{}", svc.title()), format!("{}的{why}，守护交了任务 #{id}（{label}）", svc.title()));
    sh.publish(site);
}

/// 守护交的任务结束了就把结果交给判定，再记一条 `watchdog.restart`（规范 045 T208）。按任务号到任务表里看，
/// 不靠结束事件：超时丢了的、被拒的不一定有。代理重启以前交的不追：判定读回来时就不记得它。
fn settle_watchdog(sh: &Shared, site: &Site) {
    let Some(id) = lock(&site.watchdog).pending_job() else { return };
    let (ok, text) = match lock(&site.jobs).get(id) {
        Some(info) if info.state.is_active() => return,
        Some(info) => job_outcome(info),
        None => (false, "任务表里找不到这个任务".to_string()),
    };
    let Some(svc) = lock(&site.watchdog).finished(id, ok, &text, &watchdog_now()) else { return };
    sh.audit_local(site, "watchdog.restart", serde_json::json!({ "service": svc, "message": text }), Some(id), if ok { "ok" } else { "failed" });
    if ok {
        sh.agent_log(LogLevel::Info, format!("{}服务守护：任务 {id} 把{}起好了", site.tag(), svc.title()));
    } else {
        sh.agent_log(LogLevel::Warn, format!("{}服务守护：任务 {id} 没把{}起来：{text}", site.tag(), svc.title()));
    }
    sh.publish(site);
}

/// 守护交的任务结束得怎么样：做完、退出码 0 才算起好了；别的退出码、后端没接、取消、没等到结果都算没起来。
/// 那句结果要进守护的记录、要存盘，太长的截掉。
fn job_outcome(info: &proto::JobInfo) -> (bool, String) {
    let head = match (info.state, info.exit_code) {
        (proto::JobState::Done, Some(0)) => return (true, "已起好".to_string()),
        (proto::JobState::Done, Some(code)) => format!("退出码 {code}"),
        (proto::JobState::Rejected, _) => "后端没接".to_string(),
        (proto::JobState::Cancelled, _) => "取消了".to_string(),
        (proto::JobState::Lost, _) => "没等到结果".to_string(),
        _ => "没起来".to_string(),
    };
    let text = if info.message.is_empty() { head } else { format!("{head}：{}", info.message) };
    (false, text.chars().take(200).collect())
}

/// 守护要存盘的东西（开关、暂停、最近的记录）变了就写 `run\gui\watchdog.json`（规范 045 Q7）。
/// 写入失败保留脏标记。下次事件或定时检查时重试。
async fn save_watchdog(sh: &Shared, site: &Site) {
    let _one = site.watchdog_save.lock().await;
    let saved = {
        let mut w = lock(&site.watchdog);
        if !w.take_dirty() {
            return;
        }
        w.saved()
    };
    let path = site_paths::watchdog_json(&site.root);
    let err = match tokio::task::spawn_blocking(move || {
        watchdog::load(&path)?;
        watchdog::store(&path, &saved)
    }).await {
        Ok(Ok(())) => {
            *lock(&site.watchdog_error) = None;
            return;
        }
        Ok(Err(e)) => e,
        Err(e) => format!("存盘时出了异常：{e}"),
    };
    lock(&site.watchdog).retry_save();
    let mut error = lock(&site.watchdog_error);
    if error.as_ref() != Some(&err) {
        sh.agent_log(LogLevel::Error, format!("{}服务守护：{err}", site.tag()));
        site.notify(NoticeKind::Warning, "守护记录未保存".into(), "将自动重试，请检查目录权限和磁盘空间".into());
    }
    *error = Some(err);
}

/// `GET /v1/watchdog`：快照里那一节，外加最近 20 次自动重启（新的在前）。
fn h_watchdog(site: &Site) -> Response {
    let view = lock(&site.watchdog).view(Instant::now());
    json(200, &view.response(AGENT_VERSION))
}

// 同一保存锁下，写盘成功后才提交内存和审计。阻塞 I/O 不占用事件泵线程。
async fn change_watchdog(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request, change: WatchdogChange) -> Response {
    let (action, args) = match change {
        WatchdogChange::Set(on) => ("watchdog.set", serde_json::json!({"enabled":on})),
        WatchdogChange::Resume(svc) => ("watchdog.resume", serde_json::json!({"service":svc})),
    };
    let _one = site.watchdog_save.lock().await;
    let target = site.clone();
    let result = tokio::task::spawn_blocking(move || {
        let path = site_paths::watchdog_json(&target.root);
        let mut current = lock(&target.watchdog);
        watchdog::load(&path)?;
        let mut next = current.clone();
        match change {
            WatchdogChange::Set(on) => next.set_enabled(on),
            WatchdogChange::Resume(svc) if !next.resume(svc) => return Ok(false),
            _ => {}
        }
        watchdog::store(&path, &next.saved())?;
        next.take_dirty();
        *current = next;
        Ok::<_, String>(true)
    }).await.unwrap_or_else(|e| Err(e.to_string()));
    match result {
        Err(e) => {
            *lock(&site.watchdog_error) = Some(e.clone());
            sh.audit(req, action, args, None, None, "failed");
            sh.agent_log(LogLevel::Error, format!("{}守护设置未保存：{e}",site.tag()));
            return err(500, "watchdog_save_failed", "守护设置未保存，已保留原设置。请检查文件、目录权限和磁盘空间");
        }
        Ok(changed) => {
            sh.audit(req, action, args, None, None, if changed {"ok"} else {"not_paused"});
            if changed {
                *lock(&site.watchdog_error) = None;
                sh.agent_log(LogLevel::Info, format!("{}服务守护设置已保存：{action}", site.tag()));
                sh.publish(site);
            }
        }
    }
    h_watchdog(site)
}

#[derive(Clone, Copy)]
enum WatchdogChange { Set(bool), Resume(SvcName) }

async fn h_watchdog_set(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    match parse_body::<proto::WatchdogSetRequest>(req) {
        Ok(b) => change_watchdog(sh, site, req, WatchdogChange::Set(b.enabled)).await,
        Err(r) => r,
    }
}

async fn h_watchdog_resume(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    match parse_body::<proto::WatchdogResumeRequest>(req) {
        Ok(b) if b.service.index().is_some() => change_watchdog(sh, site, req, WatchdogChange::Resume(b.service)).await,
        Ok(_) => err(400, code::BAD_REQUEST, "service 只认 database、backend、rs_server、frontend"),
        Err(r) => r,
    }
}

async fn accept_loop(
    sh: Arc<Shared>,
    initial_listener: TcpListener,
    mut ctrl_rx: tokio_mpsc::UnboundedReceiver<ListenCtrl>,
    mut shutdown: watch::Receiver<bool>,
) {
    let sem = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut listener: Option<TcpListener> = Some(initial_listener);
    loop {
        tokio::select! {
            ctrl = ctrl_rx.recv() => match ctrl {
                Some(ListenCtrl::Release(ack)) => {
                    listener.take();
                    let _ = ack.send(());
                }
                Some(ListenCtrl::Rebind(addr, ack)) => {
                    match TcpListener::bind(addr).await {
                        Ok(l) => {
                            let local = l.local_addr().unwrap_or(addr);
                            listener = Some(l);
                            let _ = ack.send(Ok(local));
                        }
                        Err(e) => {
                            let _ = ack.send(Err(e.to_string()));
                        }
                    }
                }
                None => {}
            },
            r = async {
                match listener.as_ref() {
                    Some(l) => l.accept().await,
                    None => std::future::pending().await,
                }
            } => match r {
                Ok((stream, peer)) => {
                    let Ok(permit) = sem.clone().try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let sh = sh.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        handle_conn(sh, stream, peer).await;
                    });
                }
                Err(e) => {
                    sh.agent_log(LogLevel::Warn, format!("接连接出错：{e}"));
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
        }
    }
}

fn is_public_head(req: &Request) -> bool {
    if req.method == "OPTIONS" {
        return true;
    }
    if req.site.is_some() {
        return false;
    }
    let clean = req.path.trim_end_matches('/');
    if req.method == "POST" && clean == proto::paths::AUTH_LOGIN {
        return true;
    }
    // 带站点的写法没有不要令牌的：一律先过鉴权，再认站点名字（不然不带令牌就能试出站点叫什么）
    if req.method != "GET" {
        return false;
    }
    matches!(clean, "" | "/index.html" | "/dashboard" | "/v1/ping")
}

async fn handle_conn(sh: Arc<Shared>, mut stream: TcpStream, peer: SocketAddr) {
    let _ = stream.set_nodelay(true);
    let local = stream.local_addr().unwrap_or_else(|_| sh.listen_addr());
    let (mut req, pending) = match http::read_head(&mut stream, peer, local, Duration::from_secs(30)).await {
        Ok(r) => r,
        Err(ReadError::Gone) => return,
        Err(ReadError::Status(status, msg)) => {
            let c = match status {
                413 => code::PAYLOAD_TOO_LARGE,
                431 => code::HEADERS_TOO_LARGE,
                _ => code::BAD_REQUEST,
            };
            let _ = http::write_response(&mut stream, &err(status, c, msg)).await;
            http::linger(&mut stream).await;
            return;
        }
    };
    let cors_origin = req.header("origin").map(str::to_string);
    if !is_public_head(&req) && !authorized_async(&sh, &req).await {
        let resp = unauthorized(&sh, &req).await;
        let resp = cors_with_origin(&sh, cors_origin.as_deref(), resp);
        let _ = http::write_response(&mut stream, &resp).await;
        if pending.len > pending.pre_read.len() {
            http::linger(&mut stream).await;
        }
        return;
    }
    if let Err(e) = http::read_body(&mut stream, &mut req, pending, Duration::from_secs(30)).await {
        if let ReadError::Status(status, msg) = e {
            let _ = http::write_response(&mut stream, &err(status, code::BAD_REQUEST, msg)).await;
            http::linger(&mut stream).await;
        }
        return;
    }
    let resp = route_authed(&sh, req).await;
    let resp = cors_with_origin(&sh, cors_origin.as_deref(), resp);
    let _ = http::write_response(&mut stream, &resp).await;
}

// ───────────────────────── 应答小工具 ─────────────────────────

pub(crate) fn json<T: Serialize>(status: u16, v: &T) -> Response {
    Response::json(status, proto::encode(v))
}

pub(crate) fn err(status: u16, c: &str, message: impl Into<String>) -> Response {
    json(status, &ErrorBody { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), error: c.into(), message: message.into(), busy_job_id: None })
}

/// 升级相关的错误（错误码在 `proto::upgrade_error_code`）。
pub(crate) fn err_upgrade(status: u16, c: &str, message: impl Into<String>) -> Response {
    err(status, c, message)
}

pub(crate) fn busy(id: u64) -> Response {
    json(
        409,
        &ErrorBody {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            error: code::BUSY.into(),
            message: format!("另一个任务（{id}）在跑，等它结束再操作"),
            busy_job_id: Some(id),
        },
    )
}

fn parse_u64(req: &Request, key: &str) -> Result<Option<u64>, Response> {
    match req.query(key) {
        None | Some("") => Ok(None),
        Some(v) => v.parse().map(Some).map_err(|_| err(400, code::BAD_REQUEST, format!("{key} 要是非负整数"))),
    }
}

fn parse_body<T: serde::de::DeserializeOwned>(req: &Request) -> Result<T, Response> {
    serde_json::from_slice(&req.body).map_err(|e| err(400, code::BAD_REQUEST, format!("请求体认不出来：{e}")))
}

// ───────────────────────── 路由 ─────────────────────────

/// 每个路径允许的方法（给 405 用）。
fn allowed(segs: &[&str]) -> Option<&'static str> {
    if let Some(allow) = crate::collab::method_allow(segs) {
        return Some(allow);
    }
    if let Some(allow) = crate::broker::method_allow(segs) {
        return Some(allow);
    }
    if let Some(allow) = crate::db_admin::method_allow(segs) {
        return Some(allow);
    }
    if let Some(allow) = crate::meta_rules::method_allow(segs) {
        return Some(allow);
    }
    if let Some(allow) = crate::rs_forward::method_allow(segs) {
        return Some(allow);
    }
    if let Some(allow) = crate::rule_check::method_allow(segs) {
        return Some(allow);
    }
    Some(match segs {
        ["v1", "history-archive", "status" | "generations"] | ["v1", "history-archive", "jobs", _] => "GET",
        ["v1", "history-archive", "jobs"] | ["v1", "history-archive", "jobs", _, "control"] => "POST",
        ["v1", "increment-verifications", "settings"] => "GET, PUT",
        ["v1", "increment-verifications"] | ["v1", "increment-verifications", _]
        | ["v1", "increment-verifications", _, "report" | "samples"] => "GET",
        ["v1", "increment-verifications", _, "retry"] => "POST",
        [] | ["index.html"] | ["dashboard"] => "GET",
        ["v1", "auth", "login"] | ["v1", "auth", "logout"] => "POST",
        ["v1", "auth", "me"] => "GET",
        ["v1", "auth", "password"] => "PUT",
        ["v1", "ping"]
        | ["v1", "info"]
        | ["v1", "status"]
        | ["v1", "logs"]
        | ["v1", "logs", _]
        | ["v1", "notices"]
        | ["v1", "dbnums"]
        | ["v1", "db-hex"]
        | ["v1", "rooms"]
        | ["v1", "project"]
        | ["v1", "project", "elements"]
        | ["v1", "name-diff"]
        | ["v1", "increment-view"]
        | ["v1", "config"]
        | ["v1", "fs", "probe"]
        | ["v1", "e3d", "projects"]
        | ["v1", "e3d", "mdbs"]
        | ["v1", "services", "versions"] => "GET",
        ["v1", "jobs"] | ["v1", "sites"] => "GET, POST",
        ["v1", "sites", "new-defaults"] => "GET",
        ["v1", "jobs", _] | ["v1", "jobs", _, "output"] => "GET",
        ["v1", "rs-server", "model-pair"]
        | ["v1", "jobs", _, "cancel"]
        | ["v1", "jobs", _, "skip"]
        | ["v1", "queue", "pause"]
        | ["v1", "queue", "resume"]
        | ["v1", "refresh"]
        | ["v1", "services", "compare-path"]
        | ["v1", "services", "stage-clear"]
        | ["v1", "services", "upgrade"]
        | ["v1", "services", "rollback"]
        | ["v1", "debug", "fault"]
        | ["v1", "debug", "fixture"] => "POST",
        ["v1", "services", "upload"] => "PUT",
        ["v1", "config", "project"] | ["v1", "config", "services"] | ["v1", "config", "rooms"] => "PUT",
        ["v1", "config", "apply"] | ["v1", "config", "rooms", "preview"] => "POST",
        // 服务守护（规范 045）
        ["v1", "boot-start"] => "GET",
        ["v1", "watchdog"] => "GET, PUT",
        ["v1", "watchdog", "resume"] => "POST",
        // 自动升级（设计第 4 节）
        ["v1", "upgrade", "inventory"] | ["v1", "upgrade", "history"] | ["v1", "upgrade", "sessions", _] => "GET",
        ["v1", "upgrade", "nonce"] | ["v1", "upgrade", "sessions"] => "POST",
        ["v1", "upgrade", "sessions", _, "manifest"] | ["v1", "upgrade", "sessions", _, "blobs", _] => "PUT",
        _ => return None,
    })
}

async fn route_authed(sh: &Arc<Shared>, mut req: Request) -> Response {
    let segs_owned: Vec<String> = req.path.trim_end_matches('/').split('/').filter(|s| !s.is_empty()).map(str::to_string).collect();
    let segs: Vec<&str> = segs_owned.iter().map(String::as_str).collect();
    let m = req.method.clone();
    let m = m.as_str();
    if m == "OPTIONS" {
        return Response::empty(204);
    }
    // 带站点的写法（`req.path` 已经去掉了站点那一段）：先认出是哪个站点，往下和不带站点走同一张路由表。
    let site = match req.site.as_deref() {
        None => sh.default_site.clone(),
        // `/v1/ping`、`/v1/sites…`、`/v1/auth…`、`/v1/broker…` 答的是代理自己，没有带站点的写法
        Some(_) if matches!(segs.as_slice(), ["v1", "ping"] | ["v1", "sites", ..] | ["v1", "auth", ..] | ["v1", "broker", ..]) => return err(404, code::NOT_FOUND, "没有这个端点"),
        Some(seg) => match site_by_segment(sh, seg).await {
            Ok(site) => site,
            Err(resp) => return resp,
        },
    };
    let site = &site;
    // 升级这一组（整包升级、单服务升级）换的是安装根里的程序和代理自己，只对默认站点做：
    // 带着别的站点的名字来一律拒绝，不悄悄落到默认站点上
    if !site.is_default() && matches!(segs.as_slice(), ["v1", "upgrade", ..] | ["v1", "services", ..]) {
        if m != "GET" {
            sh.audit(&req, "site.default_only", serde_json::json!({ "method": m, "path": req.raw_path }), None, None, "not_supported");
        }
        return default_site_only(site);
    }
    if m == "GET" && (segs.is_empty() || segs.as_slice() == ["index.html"] || segs.as_slice() == ["dashboard"]) {
        return Response::html(200, include_str!("dashboard.html"));
    }
    if segs.as_slice() == ["v1", "ping"] && m == "GET" {
        return json(200, &Ping { agent: proto::AGENT_NAME.into(), agent_version: AGENT_VERSION.into(), schema: sh.ping_schema() });
    }
    if is_service_push(m, &segs) {
        if let Some(r) = verify_service_push(sh, &req).await {
            return r;
        }
    }
    let mock = site.mock;
    match (m, segs.as_slice()) {
        ("POST", ["v1", "auth", "login"]) => h_auth_login(sh, &req).await,
        ("POST", ["v1", "auth", "logout"]) => h_auth_logout(sh, &req),
        ("GET", ["v1", "auth", "me"]) => h_auth_me(sh, &req),
        ("PUT", ["v1", "auth", "password"]) => h_auth_password(sh, &req).await,
        ("GET", ["v1", "info"]) => h_info(sh, site),
        ("GET", ["v1", "sites"]) => h_sites(sh).await,
        ("POST", ["v1", "sites"]) => h_create_site(sh, &req).await,
        ("GET", ["v1", "sites", "new-defaults"]) => h_new_site_defaults(sh, &req).await,
        ("GET", ["v1", "status"]) => h_status(sh, site, &req).await,
        ("GET", ["v1", "logs"]) => h_logs(sh, site, &req, None).await,
        ("GET", ["v1", "logs", src]) => h_logs(sh, site, &req, Some(*src)).await,
        ("GET", ["v1", "notices"]) => h_notices(sh, site, &req),
        ("POST", ["v1", "rs-server", "model-pair"]) => crate::model_pair::begin(site, &req).await,
        ("GET", ["v1", "jobs"]) => h_jobs_list(site, &req),
        ("POST", ["v1", "jobs"]) => match parse_body::<JobRequest>(&req) {
            Ok(jr) => submit_job(sh, site, &req, jr).await,
            Err(r) => r,
        },
        ("GET", ["v1", "jobs", id]) => h_job(site, id),
        ("GET", ["v1", "jobs", id, "output"]) => h_job_output(site, &req, id).await,
        ("POST", ["v1", "jobs", id, "cancel"]) => {
            if id.parse::<u64>().ok().is_some_and(|n| lock(&site.jobs).get(n).is_some_and(|j| j.kind == JobKindName::DbLegacyExport)) {
                crate::db_admin::err(409, proto::error_code::REJECTED, "请从旧库导出页确认取消")
            } else {
                h_job_cancel(sh, site, &req, id)
            }
        }
        ("POST", ["v1", "jobs", id, "skip"]) => h_job_skip(sh, site, &req, id),
        ("POST", ["v1", "queue", "pause"]) => h_queue(sh, site, &req, false).await,
        ("POST", ["v1", "queue", "resume"]) => h_queue(sh, site, &req, true).await,
        ("GET", ["v1", "boot-start"]) => boot_recovery::status(sh, site, &req).await,
        ("GET", ["v1", "watchdog"]) => h_watchdog(site),
        ("PUT", ["v1", "watchdog"]) => h_watchdog_set(sh, site, &req).await,
        ("POST", ["v1", "watchdog", "resume"]) => h_watchdog_resume(sh, site, &req).await,
        ("GET", ["v1", "dbnums"]) => h_dbnums(site).await,
        ("GET", ["v1", "rooms"]) => h_rooms(sh, site, &req).await,
        ("GET", ["v1", "project"]) => h_project(site).await,
        ("GET", ["v1", "project", "elements"]) => h_project_elements(site, &req).await,
        ("GET", ["v1", "db-hex"]) => h_db_hex(site, &req).await,
        ("GET", ["v1", "name-diff"]) => h_name_diff(site, &req, false).await,
        ("GET", ["v1", "history-archive", "status" | "generations"] | ["v1", "history-archive", "jobs", _])
        | ("POST", ["v1", "history-archive", "jobs"] | ["v1", "history-archive", "jobs", _, "control"]) => {
            history_archive::handle(sh, site, &req, &segs[2..]).await
        }
        ("GET", ["v1", "increment-view"]) => h_name_diff(site, &req, true).await,
        ("GET" | "POST" | "PUT", ["v1", "increment-verifications", tail @ ..]) => {
            increment_verifications::handle(sh, site, &req, tail).await
        }
        ("GET", ["v1", "config"]) => h_config(sh, site, &req).await,
        ("PUT", ["v1", "config", "project"]) => match parse_body::<ConfigureRequest>(&req) {
            Ok(c) => {
                let jr = JobRequest { kind: JobKindName::Configure, args: JobArgs { project: Some(c.project), ..Default::default() }, confirm: c.confirm, note: c.note };
                submit_job(sh, site, &req, jr).await
            }
            Err(r) => r,
        },
        ("PUT", ["v1", "config", "services"]) => h_config_services(sh, site, &req).await,
        ("PUT", ["v1", "config", "rooms"]) => h_config_rooms(sh, site, &req).await,
        ("POST", ["v1", "config", "rooms", "preview"]) => h_config_rooms_preview(sh, site, &req).await,
        ("GET", ["v1", "rooms", "audit"]) => h_rooms_audit(site).await,
        ("PUT", ["v1", "rooms", "audit"]) => h_rooms_audit_set(sh, site, &req).await,
        ("POST", ["v1", "rooms", "audit", "run"]) => h_rooms_audit_run(sh, site, &req).await,
        ("GET" | "POST", ["v1", "rooms", "audit", "runs", tail @ ..]) =>
            audit_run_route(sh,site,&req,tail).await,
        ("POST", ["v1", "config", "apply"]) => h_config_apply(sh, site, &req).await,
        ("GET", ["v1", "services", "versions"]) => h_services_versions(sh).await,
        ("PUT", ["v1", "services", "upload"]) => h_services_upload(sh, &mut req).await,
        ("POST", ["v1", "services", "compare-path"]) => h_services_compare_path(sh, &req).await,
        ("POST", ["v1", "services", "stage-clear"]) => h_services_stage_clear(sh, &req).await,
        ("POST", ["v1", "services", "upgrade"]) => h_services_upgrade(sh, &req).await,
        ("POST", ["v1", "services", "rollback"]) => h_services_rollback(sh, &req).await,
        ("GET", ["v1", "fs", "probe"]) => h_probe(sh, &req).await,
        ("GET", ["v1", "e3d", "projects"]) => h_e3d_projects(sh, &req).await,
        ("GET", ["v1", "e3d", "mdbs"]) => h_e3d_mdbs(sh, &req).await,
        ("POST", ["v1", "refresh"]) => {
            site.backend_send(BackendCommand::RefreshNow);
            json(202, &OkResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true })
        }
        ("POST", ["v1", "debug", "fault"]) if mock => match parse_body::<DebugFault>(&req) {
            Ok(f) if f.fault != FaultName::Unknown => h_debug(sh, site, &req, "debug.fault", serde_json::json!({ "fault": f.fault }), BackendCommand::InjectFault(f.fault)).await,
            Ok(_) => err(400, code::BAD_REQUEST, "fault 只认 rs_server_exit、field_incident、database_exit、backend_exit、frontend_exit、rs_server_start_fail"),
            Err(r) => r,
        },
        ("POST", ["v1", "debug", "fixture"]) if mock => match parse_body::<DebugFixture>(&req) {
            Ok(f) if f.fixture != FixtureName::Unknown => h_debug(sh, site, &req, "debug.fixture", serde_json::json!({ "fixture": f.fixture }), BackendCommand::Fixture(f.fixture)).await,
            Ok(_) => err(400, code::BAD_REQUEST, "fixture 只认 unconfigured、stopped、running_healthy"),
            Err(r) => r,
        },
        (_, ["v1", "debug", ..]) if !mock => err(404, code::NOT_FOUND, "没有这个端点"),
        (_, ["v1", "collab", ..]) => {
            let label = if let Some(n) = &site.name { n.clone() } else { site_name(site).await };
            crate::collab::handle(sh, site, &req, &label).await
        }
        (_, ["v1", "broker", ..]) => crate::broker::handle(sh, &req).await,
        // 数据管理（ADR-109）：每个站点连自己的库
        (_, ["v1", "db", ..]) => crate::db_admin::handle(sh, site, &req).await,
        // 元数据规则库：每个站点转给自己的 rs-server
        (_, ["v1", "meta-rules", ..]) => crate::meta_rules::handle(sh, site, &req).await,
        // rs-server 测试人员列表：每个站点转给自己的 rs-server
        (_, ["v1", "rs-server", ..]) => crate::rs_forward::handle(sh, site, &req).await,
        // 规范校验目录与 rule_check.toml 只读监控
        (_, ["v1", "rule-check", ..]) => crate::rule_check::handle(sh, site, &req).await,
        // 自动升级（设计第 4 节）：现状、随机数、会话与清单、传内容、历史
        (_, ["v1", "upgrade", ..]) => {
            let route_res = upgrade::parse_route(m, &segs, |k| req.query(k).map(|s| s.to_string()));
            match route_res {
                Some(Ok(r)) => {
                    let owned_r = OwnedUpgradeRoute::from(r);
                    handle_upgrade(sh, &mut req, owned_r).await
                }
                Some(Err(msg)) => err(400, code::BAD_REQUEST, msg),
                None => match allowed(&segs) {
                    Some(allow) => err(405, code::METHOD_NOT_ALLOWED, format!("这个端点只认 {allow}")).with_header("Allow", allow),
                    None => err(404, code::NOT_FOUND, "没有这个端点"),
                },
            }
        }
        (_, s) => match allowed(s) {
            Some(allow) => err(405, code::METHOD_NOT_ALLOWED, format!("这个端点只认 {allow}")).with_header("Allow", allow),
            None => err(404, code::NOT_FOUND, "没有这个端点"),
        },
    }
}

/// 501：这个接口这一版只对默认站点（安装根）开放。
fn default_site_only(site: &Site) -> Response {
    let name = site.name.as_deref().unwrap_or_default();
    err(501, code::NOT_SUPPORTED, format!("这个操作这一版只对默认站点（安装根）开放：站点「{name}」的程序是创建时从安装根拷过去的那一份，还不能单独查版本、升级或换回"))
}

/// 带站点的路径里 `<名字>` 那一段 → 站点。名字不分大小写、不管首尾空白（[`sites::same_name`]）。
///
/// 先认登记的名字（安装根以外的站点），再看是不是默认站点现在的名字。默认站点配置过（有工程名）才有名字可认，
/// 还没配置时只能用不带站点的路径找它。登记着但文件夹不在了的站点没有后端，也算找不到，提示里说明原因。
async fn site_by_segment(sh: &Arc<Shared>, seg: &str) -> Result<Arc<Site>, Response> {
    let Some(name) = http::decode_path_segment(seg) else {
        return Err(err(400, code::BAD_REQUEST, "站点名字的写法不对：要按 UTF-8 做百分号编码"));
    };
    let registered = read(&sh.others).iter().find(|o| sites::same_name(&o.name, &name)).map(|o| (o.name.clone(), o.dir.clone(), o.site.clone()));
    match registered {
        Some((_, _, Some(site))) => return Ok(site),
        Some((name, dir, None)) => {
            let msg = format!("站点「{name}」登记着，但它的文件夹不在了（{}\\{dir}）：把文件夹放回原处，再重启代理", sites::SITES_DIR);
            return Err(err(404, proto::site_error_code::SITE_NOT_FOUND, msg));
        }
        None => {}
    }
    let site = sh.default_site.clone();
    let current = site_name(&site).await;
    if !current.is_empty() && sites::same_name(&name, &current) {
        return Ok(site);
    }
    let shown: String = name.trim().chars().take(sites::MAX_NAME_CHARS).collect();
    Err(err(404, proto::site_error_code::SITE_NOT_FOUND, format!("这台机器上没有叫「{shown}」的站点")))
}

/// 最近一次采到的状态里和站点清单有关的几样。
struct SiteSeen {
    /// 站点名字（= 工程名）：状态说还没配置是空串；状态里没带工程名是 `None`。
    name: Option<String>,
    /// 工程代号。`Some` 是快照已经能确定的（没配置时是空串）；`None` 表示快照没带工程，改读配置文件。
    code: Option<String>,
    /// 四个服务的端口，顺序同 `SvcName::ALL`；状态里没有的是 0。
    ports: [u16; 4],
    services: proto::SiteServiceCount,
}

/// 还没采到状态是 `None`。只拿一下快照的读锁，不读盘。
fn site_seen(site: &Site) -> Option<SiteSeen> {
    let snap = read(&site.snap);
    let st = snap.stack.as_ref()?;
    let (name, code) = if st.first_run {
        (Some(String::new()), Some(String::new()))
    } else if let Some(p) = st.project.as_ref() {
        let trimmed = p.name.trim();
        let name = if trimmed.is_empty() { None } else { Some(trimmed.to_string()) };
        (name, Some(p.code.trim().to_string()))
    } else {
        (None, None)
    };
    let ports = SvcName::ALL.map(|svc| st.service(svc).map_or(0, |s| s.port));
    let count = |ok_only: bool| st.services.iter().filter(|s| s.enabled && (!ok_only || s.state == proto::SvcState::Ok)).count() as u32;
    Some(SiteSeen { name, code, ports, services: proto::SiteServiceCount { enabled: count(false), ok: count(true) } })
}

/// 一个站点现在的名字（= 它的工程名）；还没配置是空串。
///
/// 以最近一次采到的状态为准（模拟模式下工程名只在状态里）；状态还没采到、或者里面没带工程名，再读它自己的 `stack.toml`。
async fn site_name(site: &Arc<Site>) -> String {
    if let Some(name) = site_seen(site).and_then(|seen| seen.name) {
        return name;
    }
    let root = site.root.clone();
    tokio::task::spawn_blocking(move || sites::read_claim(&root, true).name).await.unwrap_or_default()
}

/// 站点清单里的一条（文件夹还在的站点）。工程名、端口、服务数以最近一次采到的状态为准，状态里没有的读它自己的配置；
/// 版本读它自己那份 `release.json`。要读盘：放在 `spawn_blocking` 里调，读盘时不拿快照的锁。
///
/// 默认站点的名字就是它现在的工程名；登记的站点以登记的名字为准（带站点的路径认的是它），有没有工程名只决定「已配置 / 未配置」。
fn site_summary(site: &Site, dir: &str) -> proto::SiteSummary {
    let is_default = site.is_default();
    let seen = site_seen(site);
    let mut name = seen.as_ref().and_then(|s| s.name.clone());
    let mut code = seen.as_ref().and_then(|s| s.code.clone());
    let mut ports = seen.as_ref().map_or([0; 4], |s| s.ports);
    if name.is_none() || code.is_none() || ports.contains(&0) {
        // 状态里没有的（还没采到；没带工程名或工程代号；哪个服务没带端口）读它自己的配置
        let claim = sites::read_claim(&site.root, is_default);
        for (port, from_config) in ports.iter_mut().zip(claim.ports) {
            if *port == 0 {
                *port = from_config;
            }
        }
        if name.is_none() {
            name = Some(claim.name);
        }
        if code.is_none() {
            code = Some(claim.code);
        }
    }
    let project = name.unwrap_or_default();
    proto::SiteSummary {
        state: if project.is_empty() { proto::SiteState::Unconfigured } else { proto::SiteState::Configured },
        name: site.name.clone().unwrap_or(project),
        is_default,
        dir: dir.to_string(),
        ports: Some(proto::SitePorts { database: ports[0], backend: ports[1], rs_server: ports[2], frontend: ports[3] }),
        version: sites::installed_version(&site.root),
        services: seen.map(|s| s.services),
        code: code.unwrap_or_default(),
    }
}

/// `GET /v1/sites`：这台机器上的站点。默认站点排第一条，其余按登记的先后；文件夹不在了的也列出来，状态是「目录丢失」。
/// 只读，不动任何站点的状态序号。
async fn h_sites(sh: &Arc<Shared>) -> Response {
    let default_site = sh.default_site.clone();
    let others: Vec<(String, String, Option<Arc<Site>>)> = read(&sh.others).iter().map(|o| (o.name.clone(), o.dir.clone(), o.site.clone())).collect();
    let listed = tokio::task::spawn_blocking(move || {
        let mut list = vec![site_summary(&default_site, "")];
        for (name, dir, site) in others {
            list.push(match site {
                Some(site) => site_summary(&site, &dir),
                None => proto::SiteSummary { name, is_default: false, state: proto::SiteState::Missing, dir, ports: None, version: String::new(), services: None, code: String::new() },
            });
        }
        list
    })
    .await;
    match listed {
        Ok(sites) => json(200, &proto::SiteList { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), sites }),
        Err(e) => err(500, code::INTERNAL, format!("读站点清单异常：{e}")),
    }
}

// ───────────────────────── 新建站点 ─────────────────────────

const NO_MORE_SITES: &str = "这个代理只管安装文件夹这一个站点，不能新建站点";

/// 一个端口现在是不是被这台机器上别的程序占着：在全部地址和本机回环上各试着绑一下，有一个绑不上就算占着；绑上了马上放掉。
///
/// 只对真实部署查。模拟数据的端口是摆着看的，没有程序在听。
fn port_in_use(port: u16) -> bool {
    use std::net::{Ipv4Addr, TcpListener as Probe};
    [Ipv4Addr::UNSPECIFIED, Ipv4Addr::LOCALHOST].into_iter().any(|ip| Probe::bind((ip, port)).is_err())
}

/// 默认站点最近一次采到的状态里的工程名、工程代号和端口。新建站点时这些也算占着
/// （[`sites::Occupancy::note_default_seen`]）。还没采到状态是 `None`；状态说还没配置的，名字和代号是空的。
/// 只拿一下快照的读锁，不读盘。
fn default_seen(site: &Site) -> Option<sites::SeenSite> {
    let snap = read(&site.snap);
    let st = snap.stack.as_ref()?;
    let project = st.project.as_ref().filter(|_| !st.first_run);
    Some(sites::SeenSite {
        name: project.map(|p| p.name.trim().to_string()).unwrap_or_default(),
        code: project.map(|p| p.code.trim().to_string()).unwrap_or_default(),
        ports: SvcName::ALL.map(|svc| st.service(svc).map_or(0, |s| s.port)),
    })
}

/// 新建站点、已有的站点改配置被拒绝时回的 HTTP 状态和错误码。
fn site_refusal(e: &sites::SiteError) -> (u16, &'static str) {
    use proto::site_error_code as sc;
    use sites::SiteError as E;
    match e {
        E::NameInvalid(_) => (400, sc::SITE_NAME_INVALID),
        E::PathTooLong { .. } => (400, sc::SITE_PATH_TOO_LONG),
        E::NameTaken { .. } => (409, sc::SITE_EXISTS),
        E::CodeTaken { .. } => (409, sc::SITE_CODE_TAKEN),
        E::Ports(_) => (409, sc::SITE_PORT_CONFLICT),
        E::DirExists { .. } => (409, sc::SITE_DIR_EXISTS),
        E::NameReadOnly { .. } => (409, sc::SITE_NAME_READONLY),
        E::NotManaged(_) => (409, sc::NOT_MANAGED),
        E::DiskFull { .. } => (507, sc::DISK_FULL),
        E::Registry(_) | E::Create(_) => (500, code::INTERNAL),
    }
}

// ───────────────────────── 已有的站点改配置：对照别的站点 ─────────────────────────

/// 还没落到盘上、但已经算占着的（[`sites::Occupancy::note_pending`]）：各站点正在保存的工程参数（任务收下了，后端还没写完），
/// 以及正在新建、还没登记的那个站点（`with_creating`）。`me` 自己正在保存的不算。
///
/// 调用方拿着 `sites_change`：这期间没有新的保存或新建被收下。只拿各站点任务表的锁，不读盘。
fn pending_claims(sh: &Shared, me: Option<&Site>, with_creating: bool) -> Vec<sites::SiteClaim> {
    let mut out = Vec::new();
    for site in std::iter::once(sh.default_site.clone()).chain(sh.other_sites()) {
        if me.is_some_and(|me| std::ptr::eq(me, site.as_ref())) {
            continue;
        }
        let saving = {
            let table = lock(&site.jobs);
            table.active_info().filter(|job| job.kind == JobKindName::Configure).and_then(|job| job.args.project.clone())
        };
        let pending_ports = *lock(&site.pending_ports);
        if saving.is_some() || pending_ports.is_some() {
            out.push(sites::SiteClaim {
                name: saving.as_ref().map(|p| p.name.trim().to_string()).unwrap_or_else(|| site.name.clone().unwrap_or_default()),
                is_default: site.is_default(),
                code: saving.as_ref().map(|p| p.code.trim().to_string()).unwrap_or_default(),
                ports: pending_ports.unwrap_or([0; 4]),
                protect_ports: Vec::new(),
            });
        }
    }
    if with_creating && let Some(claim) = lock(&sh.creating).clone() {
        out.push(claim);
    }
    out
}

/// 一个已有的站点要改什么。
enum SiteChange {
    /// 四个服务的端口，顺序同 `SvcName::ALL`。
    Ports([u16; 4]),
    /// 工程名和工程代号。
    Project { name: String, code: String },
}

/// 这个站点的工程名受不受「建好之后不能改」的约束。登记的站点都受；默认站点只在这个代理管得了多个站点时受
/// （只管安装根一个站点的代理照旧，随时能改）。受约束不等于已经锁了：锁没锁见 [`site_name_lock`]。
fn name_lock_applies(sh: &Shared, site: &Site) -> bool {
    !site.is_default() || sh.backend_factory.is_some()
}

/// 这个站点的工程名锁。真实的站点看它盘上的 `stack.toml`（[`sites::name_lock`]）。模拟的站点不读也不写那个文件，
/// 工程名只在它的状态里：照最近一次采到的状态判断，还没采到、状态说还没配置的，按没有工程名算。要读盘。
fn site_name_lock(site: &Site) -> sites::NameLock {
    if site.mock {
        let current = site_seen(site).and_then(|seen| seen.name).unwrap_or_default();
        sites::name_lock_for(&current, &site.root, site.name.as_deref())
    } else {
        sites::name_lock(&site.root, site.name.as_deref())
    }
}

/// 这个站点的工程名现在是不是锁着（`GET /v1/config` 的 `project_name_locked`）。要读盘。
fn project_name_locked(sh: &Shared, site: &Site) -> bool {
    name_lock_applies(sh, site) && matches!(site_name_lock(site), sites::NameLock::Locked { .. })
}

/// 一个已有的站点改自己的配置之前，对照这台机器上别的站点（规范 042）：服务端口不能撞上别的站点的服务端口；
/// 工程名锁了的不许换名字，工程名、工程代号不能和别的站点重。
///
/// 对照的是这时现读的登记表和各站点的配置，加上还没落到盘上的（[`pending_claims`]）；`me` 不是默认站点时，
/// 默认站点实际跑着的样子也算（[`sites::Occupancy::note_default_seen`]）。登记表读不懂就拒绝，不猜。
/// 只读盘，放在阻塞线程上调。调用方拿着 `sites_change`。
fn check_site_change(sh: &Shared, me: &Site, change: &SiteChange) -> Result<(), sites::SiteError> {
    let root = &sh.cfg.root;
    if let SiteChange::Project { name, .. } = change
        && name_lock_applies(sh, me)
    {
        sites::check_name_lock(&site_name_lock(me), name)?;
    }
    let reg = sites::load_registry(root)?;
    let (mut occ, mine) = sites::occupancy_for(root, &reg, sh.listen_addr().port(), me.name.as_deref());
    if !me.is_default()
        && let Some(seen) = default_seen(&sh.default_site)
    {
        occ.note_default_seen(&seen);
    }
    for claim in pending_claims(sh, Some(me), true) {
        occ.note_pending(claim);
    }
    match change {
        SiteChange::Ports(ports) => sites::check_ports_change(&occ, mine, *ports),
        SiteChange::Project { name, code } => sites::check_project_change(&reg, &occ, mine, me.name.as_deref(), name, code),
    }
}

/// 对照没过时给人看的话：在原因前面说清是哪一项不能这么改。
fn change_refusal_message(e: &sites::SiteError) -> String {
    use sites::SiteError as E;
    match e {
        E::NameTaken { .. } => format!("工程名不能用：{e}。站点的名字就是工程名，一台机器上不能重名"),
        E::CodeTaken { .. } => format!("{e}。一台机器上各站点的工程代号不能重复"),
        E::Ports(_) => format!("端口和别的站点冲突：{e}。换别的端口再保存"),
        E::Registry(_) => format!("没法对照别的站点，没有改：{e}"),
        _ => e.to_string(),
    }
}

/// `GET /v1/sites/new-defaults`：新建站点向导的缺省值。只读；都不取自哪个站点自己的配置。
///
/// 端口是照占用表算出来的一组空闲端口（真实部署上还要系统里现在没有程序在听），其余取自发布包带的缺省配置。
/// `can_create` 说的是这台机器一时半会儿不会变的情况（是不是发布包装出来的、磁盘够不够、登记表读不读得懂）；
/// 有任务在跑、正在升级这类一会儿就过去的，提交时才说。
async fn h_new_site_defaults(sh: &Arc<Shared>, req: &Request) -> Response {
    let count = match resource_count(req) { Ok(n) => n, Err(e) => return e };
    let input = advice_input(sh, sh.default_site(), req, true, count);
    if sh.backend_factory.is_none() {
        return err(501, code::NOT_SUPPORTED, NO_MORE_SITES);
    }
    let seen = default_seen(&sh.default_site);
    // 正在新建、还没登记的那个站点要的端口也别再建议出去。这里只是给向导出建议，不拿机器级的锁：提交时还会再对一遍
    let pending = pending_claims(sh, None, true);
    let probe_ports = !sh.default_site.mock;
    let agent_port = sh.listen_addr().port();
    let root = sh.cfg.root.clone();
    let built = tokio::task::spawn_blocking(move || {
        let packaged = stackcfg::packaged_defaults(&root);
        let resource_advice = input.map(|x| x.compute(&root, true).1);
        let sites_dir = sites::sites_dir(&root);
        let mut out = proto::NewSiteDefaults {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            can_create: true,
            resource_advice,
            loopback_only: packaged.loopback_only,
            e3d_version: packaged.e3d_version,
            mdb: packaged.mdb,
            room_enabled: packaged.room_enabled,
            disk_free_bytes: store::disk_free_bytes(if sites_dir.is_dir() { &sites_dir } else { &root }),
            ..Default::default()
        };
        let mut problem: Option<sites::SiteError> = None;
        match sites::load_copy_plan(&root) {
            Ok(copy) => {
                out.disk_needed_bytes = copy.bytes.saturating_add(sites::NEW_SITE_DISK_MARGIN);
                out.version = copy.version;
                if out.disk_free_bytes > 0 && out.disk_free_bytes < out.disk_needed_bytes {
                    problem = Some(sites::SiteError::DiskFull { need: out.disk_needed_bytes, free: out.disk_free_bytes });
                }
            }
            Err(e) => problem = Some(e),
        }
        match sites::load_registry(&root) {
            Ok(reg) => {
                let mut occ = sites::occupancy(&root, &reg, agent_port);
                if let Some(seen) = &seen {
                    occ.note_default_seen(seen);
                }
                for claim in pending {
                    occ.note_pending(claim);
                }
                out.ports = occ
                    .suggest_ports(|port| !probe_ports || !port_in_use(port))
                    .map(|p| proto::SitePorts { database: p[0], backend: p[1], rs_server: p[2], frontend: p[3] });
            }
            // 登记表读不懂比别的都要紧：先说它
            Err(e) => problem = Some(e),
        }
        if let Some(e) = problem {
            out.can_create = false;
            out.reason = site_refusal(&e).1.to_string();
            out.message = e.to_string();
        }
        out
    })
    .await;
    match built {
        Ok(defaults) => json(200, &defaults),
        Err(e) => err(500, code::INTERNAL, format!("读新建站点的缺省值时出了异常：{e}")),
    }
}

/// `POST /v1/sites`：在这台机器上再建一个站点（设计 2.4）。
///
/// 先校验，哪一项不过就拒绝，这时磁盘上什么都没写。顺序：请求体读得懂；名字合法；工程参数和服务设置合规矩；
/// 所填的 MDB 这个工程里有（只在读得出工程的 MDB 清单时查，[`e3d_list::mdb_missing`]）；
/// 没在升级或换回（`upgrading`，在读盘之前查：那时安装根里的程序正在被换）；名字、文件夹、工程代号、端口、磁盘
/// （[`sites::check_new_site`]）；默认站点没有别的任务在跑（`busy`）。
/// 都过了收成一个任务，记在默认站点的任务表里（这时新站点还不存在），回 `202`；后面的事见 [`run_create_site`]。
/// 带 `check_only` 的只校验：过了回 `200`，什么都不建，也不进审计。
///
/// 从拿到默认站点的提交锁到任务建好，中间不放手。升级、默认站点别的任务都要过这把锁，所以「没在升级」「没有别的任务」
/// 到任务建好时仍然成立；任务在跑的时候，它们又会被「忙」挡住。
/// 再外面一层是机器级的锁（`Shared::sites_change`）：别的站点改工程名、工程代号、端口也要过它，所以这里对照过的占用，
/// 到任务建好、新站点要的名字、代号、端口记进 `Shared::creating` 时仍然作数；往后别的站点对照时看得到这一条。
async fn h_create_site(sh: &Arc<Shared>, req: &Request) -> Response {
    const ACTION: &str = "site.create";
    if sh.backend_factory.is_none() {
        sh.audit(req, ACTION, serde_json::Value::Null, None, None, "not_supported");
        return err(501, code::NOT_SUPPORTED, NO_MORE_SITES);
    }
    let body: proto::CreateSiteRequest = match parse_body(req) {
        Ok(b) => b,
        Err(r) => {
            sh.audit(req, ACTION, serde_json::Value::Null, None, None, "bad_request");
            return r;
        }
    };
    let check_only = body.check_only;
    let ports = [body.services.database, body.services.backend, body.services.rs_server, body.services.frontend];
    let clip = |s: &str, max: usize| s.trim().chars().take(max).collect::<String>();
    // 被拒绝时审计里记的：要的名字、工程代号、端口（来的是什么记什么，只截短）
    let asked = serde_json::json!({ "name": clip(&body.project.name, 80), "code": clip(&body.project.code, 40), "ports": ports });
    let refuse = |status: u16, c: &str, message: String, busy_job_id: Option<u64>| -> Response {
        if !check_only {
            sh.audit(req, ACTION, asked.clone(), None, None, c);
        }
        json(status, &ErrorBody { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), error: c.into(), message, busy_job_id })
    };
    let refuse_site = |e: sites::SiteError| {
        let (status, c) = site_refusal(&e);
        refuse(status, c, e.to_string(), None)
    };

    let name = match sites::clean_name(&body.project.name) {
        Ok(name) => name,
        Err(e) => return refuse_site(e),
    };
    let tidy = |s: &str| s.trim().to_string();
    let project = proto::ProjectForm {
        e3d_root: tidy(&body.project.e3d_root),
        name: name.clone(),
        dir: tidy(&body.project.dir),
        code: tidy(&body.project.code),
        mdb: tidy(&body.project.mdb),
        e3d_version: tidy(&body.project.e3d_version),
    };
    if let Err(msg) = stackcfg::check_new_project(&project) {
        return refuse(400, code::BAD_REQUEST, msg, None);
    }
    if let Some(values) = &body.services.resources {
        if !resource_capable(sh.default_site()) {
            return err(501, code::NOT_SUPPORTED, RESOURCE_UNSUPPORTED);
        }
        let (_, policy) = stackcfg::site_resources(&sh.cfg.root, true, body.services.database_host.as_deref());
        if let Err(msg) = stackcfg::check_policy(values, policy) {
            return refuse(400, code::BAD_REQUEST, msg, None);
        }
    }
    let services = stackcfg::ServicesPortUpdate {
        resources: body.services.resources.clone(),
        database: ports[0],
        backend: ports[1],
        rs_server: ports[2],
        frontend: ports[3],
        loopback_only: body.services.loopback_only,
        // 入口在状态里报的那个名字：各站点写各自的，不然每个站点都叫包里缺省的那一个
        stack_name: Some(name.clone()),
        reset_work: false,
        database_host: body.services.database_host.clone(),
        database_user: body.services.database_user.clone(),
        database_password: body.services.database_password.clone(),
        room_enabled: body.services.room_enabled,
        room_key_words: body.services.room_key_words.clone(),
        room_noun: body.services.room_noun.clone(),
        room_panel_depth: body.services.room_panel_depth,
        room_extract_rule: body.services.room_extract_rule.clone(),
        room_name_rule: body.services.room_name_rule.clone(),
        ..Default::default()
    };
    // 不读盘就能查的：端口不是 0、四个不重复，主机、用户、房间关键字合规矩。
    // 和代理的端口撞不撞留给下面的占用表查（那边报的是「冲突」，和撞了别的站点一个说法）
    if let Err(msg) = stackcfg::check_services_update(&services, None) {
        return refuse(400, code::BAD_REQUEST, msg, None);
    }
    // 所填的 MDB 这个工程里有没有：读得出清单、里面没有才拦。读不出来的（没有这个工程、系统库解不开、60 秒没读完）
    // 和不许探测的目录（`browse_roots`）不在这里拦。放在拿锁之前：头一次解一个大工程的系统库要些时间，
    // 页面的下拉框读过的话，这里用的是留着的那一份
    if let Ok(e3d_root) = fsx::check_and_normalize_path(&project.e3d_root)
        && browse_allowed(sh, &e3d_root)
    {
        let mdb = stackcfg::mdb_of(&project).to_string();
        let folder = if project.dir.is_empty() { project.name.clone() } else { project.dir.clone() };
        let missing = tokio::time::timeout(Duration::from_secs(60), tokio::task::spawn_blocking(move || e3d_list::mdb_missing(Path::new(&e3d_root), &folder, &mdb))).await;
        if let Ok(Ok(Some(msg))) = missing {
            return refuse(400, code::BAD_REQUEST, msg, None);
        }
    }

    let _changing = sh.sites_change.lock().await;
    let home = sh.default_site.clone();
    let _submitting = home.submit.lock().await;
    let upgrading = lock(&home.jobs).active_info().filter(|i| i.kind.is_upgrade()).map(|i| i.id);
    if let Some(id) = upgrading {
        return refuse(409, proto::site_error_code::UPGRADING, format!("正在升级或换回（任务 {id}）：这期间安装文件夹里的程序在被换，等它结束再新建站点"), Some(id));
    }
    let seen = default_seen(&home);
    let probe_ports = !home.mock;
    let agent_port = sh.listen_addr().port();
    let root = sh.cfg.root.clone();
    let (ask_name, ask_code) = (name.clone(), project.code.clone());
    // 别的站点正在保存、还没落到盘上的工程名和工程代号也算占着
    let pending = pending_claims(sh, None, true);
    let checked = tokio::task::spawn_blocking(move || {
        let ask = sites::NewSiteAsk { name: &ask_name, code: &ask_code, ports };
        sites::check_new_site(&root, agent_port, &ask, seen.as_ref(), &pending, &|port| probe_ports && port_in_use(port), &store::disk_free_bytes)
    })
    .await;
    let checked = match checked {
        Ok(Ok(checked)) => checked,
        Ok(Err(e)) => return refuse_site(e),
        Err(e) => return err(500, code::INTERNAL, format!("校验新站点时出了异常：{e}")),
    };
    // 新建任务也记在默认站点的任务表里，一次只跑一个
    if let Some(id) = home.active_job_id() {
        if !check_only {
            sh.audit(req, ACTION, asked.clone(), None, None, "busy");
        }
        return busy(id);
    }
    let (site_name, dir) = (checked.plan.name.clone(), checked.plan.dir.clone());
    if check_only {
        return json(
            200,
            &proto::SiteCreateChecked {
                schema: proto::SCHEMA,
                agent_version: AGENT_VERSION.into(),
                site: site_name,
                dir,
                disk_needed_bytes: checked.disk_needed,
                disk_free_bytes: checked.disk_free,
            },
        );
    }

    let note: String = body.note.chars().take(500).collect();
    let label = format!("新建站点「{site_name}」");
    // 任务记录会落盘、会被任务接口原样返回：参数里只放工程参数，服务设置（含数据库的登录信息）不放进去
    let new = NewJob {
        kind: JobKindName::CreateSite,
        args: JobArgs { project: Some(project.clone()), ..Default::default() },
        label: label.clone(),
        by: Some(audit::clean_client(req.header(proto::HEADER_CLIENT))).filter(|c| !c.is_empty()).unwrap_or_else(|| "（没带 X-Client）".into()),
        from: req.peer.ip().to_string(),
        confirm: false,
        note: note.clone(),
        chain: Vec::new(),
    };
    // 建任务要写盘，放到阻塞线程上；「没有别的任务在跑」在任务表的同一把锁里再看一眼（后端自己也会报任务开始）
    let jobs_of = home.clone();
    let created = tokio::task::spawn_blocking(move || {
        let mut table = lock(&jobs_of.jobs);
        match table.active_id() {
            Some(running) => Err(running),
            None => Ok(table.create_local(new)),
        }
    })
    .await;
    let id = match created {
        Ok(Ok(id)) => id,
        Ok(Err(running)) => {
            sh.audit(req, ACTION, asked.clone(), None, None, "busy");
            return busy(running);
        }
        Err(e) => return err(500, code::INTERNAL, format!("建任务异常：{e}")),
    };
    // 新站点要到登记时才写得进盘：这之前它要的名字、代号、端口记在这里，别的站点对照时算它占着
    *lock(&sh.creating) = Some(sites::SiteClaim { name: site_name.clone(), is_default: false, code: project.code.clone(), ports, protect_ports: Vec::new() });
    // 建好之后接着启动：到时候替发起人向新站点提交一个 up。这份请求只带发起人的名字和来源地址，别的请求头一概不留
    let start = body.start.then(|| {
        let seg = http::percent_encode(&site_name);
        Request {
            method: "POST".into(),
            path: "/v1/jobs".into(),
            raw_path: format!("{}/{seg}/jobs", proto::paths::SITES),
            site: Some(seg),
            query: Vec::new(),
            headers: req.header(proto::HEADER_CLIENT).map(|c| (proto::HEADER_CLIENT.to_string(), c.to_string())).into_iter().collect(),
            body: br#"{"kind":"up"}"#.to_vec(),
            peer: req.peer,
            local: req.local,
        }
    });
    sh.audit(
        req,
        ACTION,
        serde_json::json!({
            "name": site_name,
            "dir": dir,
            "project": project,
            "database": services.database,
            "backend": services.backend,
            "rs_server": services.rs_server,
            "frontend": services.frontend,
            "loopback_only": services.loopback_only,
            "database_host": services.database_host,
            "database_user": services.database_user,
            "database_password_updated": services.database_password.as_deref().is_some_and(|p| !p.is_empty()),
            "room_enabled": services.room_enabled,
            "room_key_words": services.room_key_words,
            "start": body.start,
            "note": note,
        }),
        Some(id),
        None,
        "accepted",
    );
    sh.agent_log(LogLevel::Info, format!("{}任务 {id}（{label}）收下：来自 {}，{}", home.tag(), req.peer.ip(), audit::clean_client(req.header(proto::HEADER_CLIENT))));
    spawn_create_site_job(sh.clone(), NewSiteJob { id, plan: checked.plan, copy: checked.copy, project, services, start, note, token: sites::new_marker_token() });
    sh.publish(&home);
    let info = lock(&home.jobs).get(id).cloned().unwrap_or_default();
    json(202, &proto::SiteCreateAccepted { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), job_id: id, job: with_progress(info, None), site: site_name, dir })
}

/// 新建站点任务手里的东西，都校验过。数据库的登录信息只在 `services` 里，只会写进新站点自己的配置文件；
/// 这个结构故意不实现 `Debug`，免得被整个打进日志。
struct NewSiteJob {
    id: u64,
    plan: sites::NewSitePlan,
    copy: sites::CopyPlan,
    project: proto::ProjectForm,
    services: stackcfg::ServicesPortUpdate,
    /// 建好之后要接着启动时，替发起人向新站点提交 `up` 用的请求（只带发起人的名字和来源地址）。
    start: Option<Request>,
    note: String,
    /// 这一次任务的记号，写在「正在创建」的标记里；清理时记号对得上才删。
    token: String,
}

/// 新建任务怎么收的场，带一句给人看的话。
enum CreateEnd {
    Done(String),
    Failed(String),
    Cancelled(String),
}

/// 起一个后台线程跑新建站点任务（拷文件是同步阻塞的）。
fn spawn_create_site_job(sh: Arc<Shared>, job: NewSiteJob) {
    let id = job.id;
    let runner = sh.clone();
    let spawned = std::thread::Builder::new().name(format!("create-site-{id}")).spawn(move || {
        let sh = runner;
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_create_site(&sh, &job))).unwrap_or_else(|_| {
            // 不知道走到了哪一步，什么都不删：没登记的半成品带着标记，代理下次起来时会清掉
            CreateEnd::Failed(format!(
                "新建站点「{}」时代理内部出了异常，已经停下。没建完的文件夹（如果有）带着「正在创建」的标记，代理下次起来时会清掉；别的站点没有动",
                job.plan.name
            ))
        });
        finish_create_site(&sh, id, end);
    });
    if spawned.is_err() {
        finish_create_site(&sh, id, CreateEnd::Failed("起不了后台线程，没有开始新建，磁盘上什么都没写".into()));
    }
}

/// 新建任务收场：最后一句话进任务输出，写任务结果，在默认站点上发一条通知。
fn finish_create_site(sh: &Arc<Shared>, id: u64, end: CreateEnd) {
    let home = &sh.default_site;
    // 先清掉「正在新建的站点占着什么」，再让任务结束：任务一结束，下一个新建就可能被收下、放进它自己的那一条
    *lock(&sh.creating) = None;
    let (kind, title, level, message) = match &end {
        CreateEnd::Done(m) => (NoticeKind::Success, "站点已建好", LogLevel::Info, m.clone()),
        CreateEnd::Failed(m) => (NoticeKind::Error, "新建站点没建成", LogLevel::Error, m.clone()),
        CreateEnd::Cancelled(m) => (NoticeKind::Info, "新建站点已取消", LogLevel::Info, m.clone()),
    };
    sh.push_job_line(home, &message);
    {
        let mut table = lock(&home.jobs);
        match end {
            CreateEnd::Done(m) => table.finish_local(id, 0, m, None),
            CreateEnd::Failed(m) => table.finish_local(id, 1, m, None),
            CreateEnd::Cancelled(m) => table.finish_cancelled(id, m, None),
        }
    }
    {
        let mut ring = lock(&home.notices);
        let n = ring.newest() + 1;
        ring.push(Notice { n, at: timefmt::now_iso(), kind, title: title.into(), message: message.clone() });
    }
    sh.agent_log(level, format!("任务 {id} 结束：{message}"));
    sh.publish(home);
}

/// 生成配置时的出错信息里万一带着配置文件的内容（解析器会把出错的那一行原样引出来，占好几行），整句换掉：
/// 这句话会进任务结果和通知，那两处不经过日志的隐去规则，而配置里有数据库的登录信息。
fn hide_config_text(message: String, services: &stackcfg::ServicesPortUpdate) -> String {
    let lower = message.to_ascii_lowercase();
    let secrets = [
        services.database_password.as_deref(),
        services.rs_plat_ukey.as_deref(),
        services.rs_puhua_database_password.as_deref(),
        services.rs_mysql_password.as_deref(),
    ];
    if message.contains('\n')
        || lower.contains("password")
        || lower.contains("ukey")
        || secrets.into_iter().flatten().filter(|p| !p.is_empty()).any(|p| message.contains(p))
    {
        return "详情里带着配置文件的内容，这里不显示".to_string();
    }
    message
}

/// 列出前 `max` 个，多的只说一共几个。
fn first_few(list: &[String], max: usize) -> String {
    let mut text = list.iter().take(max).map(String::as_str).collect::<Vec<_>>().join("、");
    if list.len() > max {
        text.push_str(&format!(" 等共 {} 个", list.len()));
    }
    text
}

/// 新建站点任务的后半程（设计 2.4 的第二到第六步），在后台线程里跑。校验在收下任务之前已经做过（[`h_create_site`]）。
///
/// 按顺序：建文件夹、放「正在创建」的标记 → 按发布清单拷程序（只有这一段可以取消） → 再对一遍名字、代号、端口 →
/// 在新文件夹里生成配置 → 登记 → 把站点建起来、去掉标记 → 要的话向新站点提交启动任务。
///
/// 登记之前出了错、被取消、代理要停：只删这次建的、带着这次标记的那个文件夹，别的一概不动。
/// 登记上了站点就算建成了，往后不再删任何东西：起不来、启动任务提交不上都只是提醒。
fn run_create_site(sh: &Arc<Shared>, job: &NewSiteJob) -> CreateEnd {
    let home = &sh.default_site;
    let root = &sh.cfg.root;
    let id = job.id;
    let name = job.plan.name.as_str();
    let folder = format!("{}\\{}", sites::SITES_DIR, job.plan.dir);
    let ports = [job.services.database, job.services.backend, job.services.rs_server, job.services.frontend];
    let mb = |bytes: u64| bytes.div_ceil(1 << 20);
    let say = |text: String| sh.push_job_line(home, &text);
    let stopping = || *sh.shutdown_tx.borrow();
    let failed = |why: String| CreateEnd::Failed(format!("新建站点「{name}」没建成：{why}"));

    let version = if job.copy.version.is_empty() { "（不知道）" } else { job.copy.version.as_str() };
    say(format!("新建站点「{name}」：文件夹 {folder}，程序版本 {version}，要拷 {} 个文件，共 {} MB", job.copy.total(), mb(job.copy.bytes)));

    // 第二步：建文件夹，放「正在创建」的标记
    let marker = sites::CreatingMarker { token: job.token.clone(), name: name.to_string(), job: id, started_at: timefmt::now_iso() };
    let made_sites_dir = match sites::begin_site_dir(root, &job.plan, &marker) {
        Ok(made) => made,
        Err(e) => return failed(format!("{e}。这次新建没有在磁盘上留下东西")),
    };
    // 登记之前出了事：只删这次建的、带着这次标记的那个文件夹
    let clean_up = || match sites::remove_unfinished_site(root, &job.plan.dir, &job.token, made_sites_dir) {
        Ok(()) => format!("这次建的文件夹 {folder} 已经删掉，别的站点没有动"),
        Err(e) => format!("这次建的文件夹 {folder} 没清掉（{e}）；只要它还带着「正在创建」的标记，代理下次起来时会再清一次。别的站点没有动"),
    };

    // 第三步：按发布清单拷程序。只有这一段可以取消
    let cancel = home.job_cancel_flag(id);
    let cancelled = || cancel.as_ref().is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst));
    home.set_job_cancellable(id, true);
    let mut reported: Option<Instant> = None;
    let copied = sites::copy_release(
        root,
        &job.plan.root,
        &job.copy,
        &mut |done, total, path| {
            // 半秒最多报一次进度；头一个文件和全部拷完一定报
            if done == total || reported.is_none_or(|at| at.elapsed() >= Duration::from_millis(500)) {
                reported = Some(Instant::now());
                let step = if path.is_empty() { "程序拷完了".to_string() } else { format!("正在拷 {path}") };
                lock(&home.jobs).set_progress(id, done as u32, total as u32, step);
                sh.publish(home);
            }
        },
        &|| cancelled() || stopping(),
    );
    home.set_job_cancellable(id, false);
    // 「不能取消」生效之前刚好赶上的取消请求也算数：那一次请求已经回了「收到」
    let report = match copied {
        Ok(report) if !cancelled() && !stopping() => report,
        Err(sites::CopyStop::Failed(why)) => return failed(format!("拷程序时出错（{why}）。{}", clean_up())),
        Ok(_) | Err(sites::CopyStop::Cancelled) => {
            return if cancelled() {
                CreateEnd::Cancelled(format!("新建站点「{name}」已取消。{}", clean_up()))
            } else {
                failed(format!("代理正在停，没有接着建。{}", clean_up()))
            };
        }
    };
    say(format!("程序拷完了：{} 个文件，共 {} MB", report.files, mb(report.bytes)));
    if !report.differing.is_empty() {
        say(format!(
            "提醒：有 {} 个文件和发布清单里记的不一样（比如单独升级过的服务程序），带过去的是磁盘上现在这一版：{}",
            report.differing.len(),
            first_few(&report.differing, 20)
        ));
    }
    let total = job.copy.total() as u32;
    lock(&home.jobs).set_progress(id, total, total, "正在生成配置、登记".into());
    sh.publish(home);

    // 拷程序要一阵子：登记之前照这时的登记表和各站点的配置，再对一遍名字、代号、端口。
    // 从这一遍对照到登记完、站点建起来，拿着机器级的锁：这期间别的站点改不了工程名、工程代号、端口，也没有新的保存被收下。
    // 出了错先放锁再清理（删文件夹可能要一会儿）
    let registered: Result<Option<Arc<Site>>, String> = 'registered: {
        let _changing = sh.sites_change.blocking_lock();
        let ask = sites::NewSiteAsk { name, code: &job.project.code, ports };
        let pending = pending_claims(sh, None, false);
        let occ = match sites::recheck_new_site(root, sh.listen_addr().port(), &job.plan, &ask, default_seen(home).as_ref(), &pending) {
            Ok(occ) => occ,
            Err(e) => break 'registered Err(format!("拷程序的这一阵子情况变了，{e}")),
        };
        // 第四步：在新文件夹里生成它自己的配置
        if let Err(e) = sites::write_site_config(&job.plan.root, &job.services, &job.project, &occ) {
            break 'registered Err(format!("生成配置时出错（{}）", hide_config_text(e, &job.services)));
        }
        say("配置已生成，只写在新站点自己的文件夹里".into());
        if stopping() {
            break 'registered Err("代理正在停，没有接着建".into());
        }

        // 第五步：登记。登记上了站点就算建成了，从这里往下不再删任何东西
        let entry = sites::SiteEntry { name: name.to_string(), dir: job.plan.dir.clone(), created_at: timefmt::now_iso(), created_version: job.copy.version.clone() };
        if let Err(e) = sites::register_site(root, entry) {
            break 'registered Err(format!("登记时出错（{e}）"));
        }
        say(format!("已登记到 {}\\sites.toml", sites::SITES_DIR));
        // 把站点建起来：造它的后端、起事件泵。订阅之后再看一眼是不是已经在停：停的信号发在订阅之前的话，泵等不到它
        let shutdown = sh.shutdown_tx.subscribe();
        let site = match sh.backend_factory.as_ref() {
            Some(factory) if !*shutdown.borrow() => {
                let (site, stream) = open_site(sh, factory, name, job.plan.root.clone());
                lock(&sh.site_pumps).push(sh.rt_handle.spawn(pump(sh.clone(), site.clone(), stream, shutdown)));
                write(&sh.others).push(OtherSite { name: name.to_string(), dir: job.plan.dir.clone(), site: Some(site.clone()) });
                sh.agent_log(LogLevel::Info, format!("站点「{name}」起来了：文件夹 {folder}，后端「{}」", site.label));
                Some(site)
            }
            _ => None,
        };
        // 登记上了：它占着什么，从登记表和它自己的配置里就读得到，不用再另记
        *lock(&sh.creating) = None;
        Ok(site)
    };
    let site = match registered {
        Ok(site) => site,
        Err(why) => return failed(format!("{why}。{}", clean_up())),
    };
    if let Err(e) = sites::finish_site_dir(&job.plan.root) {
        say(format!("提醒：站点文件夹里「正在创建」的标记没去掉（{e}）。不影响使用，代理下次起来时会去掉它"));
    }
    let Some(site) = site else {
        return CreateEnd::Done(format!("站点「{name}」已经建好并登记（文件夹 {folder}）。代理正在停，下次起来时它才会出现在站点清单里"));
    };
    let listening = SvcName::ALL.iter().zip(ports).map(|(svc, port)| format!("{} {port}", svc.title())).collect::<Vec<_>>().join("、");
    say(format!("站点「{name}」建好了，端口：{listening}"));

    // 第六步（可选）：替发起人向新站点提交启动任务，记在新站点自己的任务表里。提交不上不算新建失败
    let started = match &job.start {
        None => String::new(),
        Some(start_req) => {
            let jr = JobRequest { kind: JobKindName::Up, args: JobArgs::default(), confirm: false, note: job.note.clone() };
            let resp = sh.rt_handle.block_on(submit_job(sh, &site, start_req, jr));
            if resp.status == 202 {
                "，启动任务已经提交给它".to_string()
            } else {
                let why = serde_json::from_slice::<ErrorBody>(&resp.body).map(|b| b.message).unwrap_or_else(|_| format!("HTTP {}", resp.status));
                format!("；启动任务没提交上（{why}），要到这个站点里手动启动")
            }
        }
    };
    CreateEnd::Done(format!("站点「{name}」建好了（文件夹 {folder}）{started}"))
}

enum OwnedUpgradeRoute {
    Inventory { files: bool },
    Nonce,
    OpenSession,
    GetSession { id: String },
    PutManifest { id: String },
    PutBlob { id: String, sha: String, offset: u64 },
    History { limit: usize },
}

impl<'a> From<UpgradeRoute<'a>> for OwnedUpgradeRoute {
    fn from(r: UpgradeRoute<'a>) -> Self {
        match r {
            UpgradeRoute::Inventory { files } => Self::Inventory { files },
            UpgradeRoute::Nonce => Self::Nonce,
            UpgradeRoute::OpenSession => Self::OpenSession,
            UpgradeRoute::GetSession { id } => Self::GetSession { id: id.to_string() },
            UpgradeRoute::PutManifest { id } => Self::PutManifest { id: id.to_string() },
            UpgradeRoute::PutBlob { id, sha, offset } => Self::PutBlob { id: id.to_string(), sha: sha.to_string(), offset },
            UpgradeRoute::History { limit } => Self::History { limit },
        }
    }
}

/// 升级端点：鉴权（令牌已在上层查过）+ 分发（全部放进 `spawn_blocking` 避免阻塞 2 线程 tokio）。
async fn handle_upgrade(sh: &Arc<Shared>, req: &mut Request, r: OwnedUpgradeRoute) -> Response {
    let headers = SignHeaders::from_headers(|name| req.header(name).map(|s| s.to_string()));
    let body = std::mem::take(&mut req.body);
    let req_meta = Request {
        method: req.method.clone(),
        path: req.path.clone(),
        raw_path: req.raw_path.clone(),
        site: req.site.clone(),
        query: Vec::new(),
        headers: req.headers.clone(),
        body: Vec::new(),
        peer: req.peer,
        local: req.local,
    };
    let s = sh.clone();
    tokio::task::spawn_blocking(move || match r {
        OwnedUpgradeRoute::Inventory { files } => upgrade::inventory(&s, files),
        OwnedUpgradeRoute::Nonce => upgrade::nonce(&s),
        OwnedUpgradeRoute::OpenSession => upgrade::open_session(&s, &req_meta),
        OwnedUpgradeRoute::GetSession { id } => upgrade::get_session(&s, &id),
        OwnedUpgradeRoute::PutManifest { id } => upgrade::put_manifest(&s, &req_meta, headers.as_ref(), &id, &body),
        OwnedUpgradeRoute::PutBlob { id, sha, offset } => upgrade::put_blob(&s, &req_meta, &id, &sha, offset, &body),
        OwnedUpgradeRoute::History { limit } => upgrade::history(&s, limit),
    })
    .await
    .unwrap_or_else(|e| err(500, code::INTERNAL, format!("升级处理异常：{e}")))
}

/// 免令牌模式下照旧要令牌的只读接口：读服务器磁盘的（`/v1/fs/…`、`/v1/e3d/…`）、读站点数据库的（`/v1/db/…`，ADR-109）
/// 和必备数据库的元素明细（`/v1/project/elements`，SYST 里有 USER 一类账户信息，ADR-108）。
///
/// 按路由的切法分段判断（空段不算），不拿整串去比：不然 `//v1/fs/probe` 这种多写斜杠的写法路由认、这里不认，
/// 免令牌模式下不带令牌就能读到。查询串不算在段里；元素明细带站点的写法（`/v1/sites/{站点}/project/elements`）也认。
fn token_even_when_open(path: &str) -> bool {
    let segs: Vec<&str> = path.split('?').next().unwrap_or_default().split('/').filter(|s| !s.is_empty()).collect();
    matches!(
        segs.as_slice(),
        ["v1", "fs" | "e3d" | "db" | "meta-rules" | "rs-server" | "history-archive", ..]
            | ["v1", "boot-start"] | ["v1","sites",_,"boot-start"]
            | ["v1", "db-hex"]
            | ["v1", "project", "elements"]
            | ["v1", "sites", _, "db-hex"]
            | ["v1", "sites", _, "project", "elements"]
            | ["v1", "sites", _, "meta-rules" | "rs-server" | "history-archive", ..]
    )
}

async fn authorized_async(sh: &Arc<Shared>, req: &Request) -> bool {
    // 免令牌模式只放行状态/日志等只读查看接口；磁盘探测（/v1/fs/probe、/v1/e3d/*）、站点数据库（/v1/db/*）、
    // 必备数据库的元素明细（/v1/project/elements）与写接口照旧要令牌。
    if sh.cfg.no_auth && req.method == "GET" && !token_even_when_open(&req.path) {
        return true;
    }
    let auth_hdr = req.header("authorization").map(str::to_string);
    let s = sh.clone();
    tokio::task::spawn_blocking(move || {
        let presented = auth_hdr.as_deref().and_then(|v| {
            let (scheme, rest) = v.trim().split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
        });
        let mut a = lock(&s.auth);
        a.refresh();
        let Some(p) = presented.filter(|p| !p.is_empty()) else {
            // 没带也照样算一次哈希、比一次，耗时和带了错的一样
            if let Some(h) = a.hash {
                let _ = h.matches("");
            }
            return false;
        };
        if a.is_revoked(p) {
            return false;
        }
        match a.hash {
            Some(h) => token::verify_session_token(&h, p, now_unix_secs()).is_some() || h.matches(p),
            None => false,
        }
    })
    .await
    .unwrap_or(false)
}

/// 401：按来源 IP 轻量令牌桶限流；桶内短延迟（<= 300ms），超阈值立即返回 401，绝不在持有连接槽位时 sleep 2s。
async fn unauthorized(sh: &Arc<Shared>, req: &Request) -> Response {
    let (count, should_delay) = lock(&sh.auth).record_failure(req.peer.ip(), sh.cfg.unauthorized_burst);
    let burst = sh.cfg.unauthorized_burst as usize;
    if count <= burst || count % 20 == 0 {
        let s = sh.clone();
        let audit_args = serde_json::json!({ "method": req.method, "path": req.raw_path, "count_1min": count });
        let req_peer = req.peer;
        let client = audit::clean_client(req.header(proto::HEADER_CLIENT));
        let msg_log = if count == 1 || count % 20 == 0 {
            Some(format!("{} 的请求令牌不对或没带（一分钟内第 {count} 次）：{} {}", req.peer.ip(), req.method, req.raw_path))
        } else {
            None
        };
        let _ = tokio::task::spawn_blocking(move || {
            let entry = AuditEntry {
                t: timefmt::now_iso(),
                from_ip: req_peer.ip().to_string(),
                client,
                site: None,
                action: "auth.401".to_string(),
                args: audit_args,
                job_id: None,
                confirm: None,
                result: "unauthorized".to_string(),
            };
            let _ = s.audit.append(&entry);
            if let Some(m) = msg_log {
                s.agent_log(LogLevel::Warn, m);
            }
        })
        .await;
    }
    if should_delay && !sh.cfg.unauthorized_delay.is_zero() {
        tokio::time::sleep(sh.cfg.unauthorized_delay.min(Duration::from_millis(300))).await;
    }
    let msg = if sh.cfg.no_auth { "免令牌模式只开放查看：这个操作要带令牌" } else { "令牌不对或没带" };
    err(401, code::UNAUTHORIZED, msg).with_header("WWW-Authenticate", "Bearer realm=\"deploy-agent\"")
}

/// 跨源（CORS）放行时允许带的请求头：令牌、客户端名、升级签名。
const CORS_ALLOW_HEADERS: &str = "Authorization, Content-Type, X-Client, X-Plant-Pair, X-Upgrade-Key-Id, X-Upgrade-Nonce, X-Upgrade-Signature";

/// 跨源（CORS）应答头只在令牌模式下给：免令牌模式下别的网页不能借浏览器读这台。
/// `cors_origins` 为空时放行任何来源（请求照样要带令牌）；配了就只认名单里的来源，回显它并带 `Vary: Origin`。
fn cors_with_origin(sh: &Shared, origin: Option<&str>, resp: Response) -> Response {
    if sh.cfg.no_auth {
        return resp;
    }
    let Some(origin) = origin.map(str::trim).filter(|o| !o.is_empty()) else {
        return resp;
    };
    let allow = if sh.cfg.cors_origins.is_empty() {
        "*"
    } else if sh.cfg.cors_origins.iter().any(|o| o.eq_ignore_ascii_case(origin)) {
        origin
    } else {
        return resp;
    };
    let resp = resp
        .with_header("Access-Control-Allow-Origin", allow)
        .with_header("Access-Control-Allow-Methods", "GET, POST, PUT, PATCH, DELETE, OPTIONS")
        .with_header("Access-Control-Allow-Headers", CORS_ALLOW_HEADERS);
    if allow == "*" { resp } else { resp.with_header("Vary", "Origin") }
}

/// 网页面板老的推程序写入与服务端路径对比接口：全部挂在「升级已开 + `svc_push` HMAC-SHA256 验签」后面。
fn is_service_push(m: &str, segs: &[&str]) -> bool {
    matches!(
        (m, segs),
        ("PUT", ["v1", "services", "upload"])
            | ("POST", ["v1", "services", "compare-path" | "stage-clear" | "upgrade" | "rollback"])
    )
}

async fn verify_service_push(sh: &Arc<Shared>, req: &Request) -> Option<Response> {
    // 同名参数出现两次时，签名看到的和处理函数取到的可能不是同一个：直接拒。
    for (i, (k, _)) in req.query.iter().enumerate() {
        if req.query[..i].iter().any(|(p, _)| p == k) {
            return Some(err(400, code::BAD_REQUEST, format!("查询参数 {k} 重复了")));
        }
    }
    let headers = SignHeaders::from_headers(|name| req.header(name).map(|s| s.to_string()));
    let body_hash = upgrade_key::body_sha256(&req.body);
    // 用途里带上方法、路径、查询串：签名不能挪到别的路由，也不能换 service / rel_path / offset 这些参数。
    // 路径用请求行里原样的那一条（带站点的写法连站点那一段一起）：签给一个站点的请求不能挪到另一个站点。
    let sign_use = proto::svc_push_use(&req.method, &req.raw_path, &req.query);
    let s = sh.clone();
    let method = req.method.clone();
    let path = req.raw_path.clone();
    let peer_ip = req.peer.ip().to_string();
    let client = audit::clean_client(req.header(proto::HEADER_CLIENT));
    let res = tokio::task::spawn_blocking(move || {
        let key = match upgrade_key::read_key(&s.cfg.root) {
            Ok(k) => k,
            Err(e) => return Err((500u16, proto::upgrade_error_code::UPGRADE_DISABLED, format!("读不了升级密钥：{e:#}"))),
        };
        // 没有密钥：要密钥才 403，否则放行（令牌已经在这条路由前面验过）
        if key.is_none() && !s.cfg.upgrade.require_key {
            return Ok(());
        }
        let mut nonces = s.upgrade.nonces.lock().map_err(|_| (500u16, code::INTERNAL, "随机数池拿不到".to_string()))?;
        if let Err(e) = upgrade_key::verify_request(key.as_ref(), &mut nonces, headers.as_ref(), &sign_use, &body_hash) {
            let entry = AuditEntry {
                t: timefmt::now_iso(),
                from_ip: peer_ip,
                client,
                site: None,
                action: "services.push".to_string(),
                args: serde_json::json!({ "method": method, "path": path }),
                job_id: None,
                confirm: None,
                result: e.code().to_string(),
            };
            let _ = s.audit.append(&entry);
            let msg = if e == upgrade_key::SignError::Disabled {
                "这台要求升级密钥（agent.toml 的 [upgrade] require_key = true），但服务器上没有 upgrade.key：先在服务器上跑 deploy-dash-agent upgrade-key --root <根>".to_string()
            } else {
                e.message().to_string()
            };
            return Err((403u16, e.code(), msg));
        }
        Ok(())
    })
    .await;
    match res {
        Ok(Ok(())) => None,
        Ok(Err((st, c, msg))) => Some(err_upgrade(st, c, msg)),
        Err(e) => Some(err(500, code::INTERNAL, format!("验签异常：{e}"))),
    }
}

// ───────────────────────── 各端点 ─────────────────────────

fn is_usable_lan_ipv4(ip: std::net::Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() && !ip.is_multicast() && !ip.is_broadcast()
}

pub fn detect_local_lan_ipv4s(listen: std::net::SocketAddr) -> Vec<String> {
    use std::net::{IpAddr, ToSocketAddrs, UdpSocket};
    let mut out = Vec::new();
    let mut push_ip = |ip: IpAddr| {
        if let IpAddr::V4(v4) = ip {
            if is_usable_lan_ipv4(v4) {
                let s = v4.to_string();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
    };
    push_ip(listen.ip());
    for probe in ["192.168.1.1:80", "10.0.0.1:80", "192.0.2.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
            && sock.connect(probe).is_ok()
            && let Ok(local) = sock.local_addr()
        {
            push_ip(local.ip());
        }
    }
    if let Ok(host) = std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")) {
        let host = host.trim();
        if !host.is_empty()
            && let Ok(addrs) = (host, 0u16).to_socket_addrs()
        {
            for sa in addrs {
                push_ip(sa.ip());
            }
        }
    }
    out
}

/// 返回本机首选局域网 IPv4；仅在无可用局域网网卡时回退到 `127.0.0.1`。
pub fn default_local_ip() -> String {
    let any = std::net::SocketAddr::from(([0, 0, 0, 0], 0));
    detect_local_lan_ipv4s(any).into_iter().next().unwrap_or_else(|| "127.0.0.1".into())
}

/// `GET /v1/info`。带着站点来的：`name`、`root`、`stack_version`、`backend`、`mock` 说的是那个站点，`caps` 是带着这个站点的路径能用的那些
/// （随后端变的几项看它的后端；升级那一组只对默认站点做，别的站点不报）；其余说的是代理自己，哪个站点都一样。
fn h_info(sh: &Shared, site: &Site) -> Response {
    let stack = read(&site.snap).stack.as_ref().map(|s| (s.name.clone(), s.root.clone(), s.stack_version.clone()));
    let (name, root, stack_version) = stack.unwrap_or_else(|| (String::new(), site.root.display().to_string(), String::new()));
    let mut caps: Vec<String> = [
        "status.long_poll",
        "status.summary",
        "logs",
        "logs.wait",
        "notices",
        "jobs",
        "jobs.output",
        "jobs.cancel",
        "jobs.init_report",
        "jobs.model_pair",
        "jobs.skip",
        "queue",
        "dbnums",
        // 有这一项 = 代理有 `GET /v1/rooms`；给不给得出清单看那个端点答复里的 `state`。
        "rooms",
        // 有这一项 = 代理有 `GET /v1/project`、`GET /v1/project/elements` 与 `reinit_meta` 任务（ADR-108）；
        // 后端给不给得出看答复里的 `state`。
        "project",
        // 有这一项 = 代理有 `GET /v1/db-hex` 二进制排查入口（免令牌模式下照旧要令牌）。
        "db_hex",
        // 有这一项 = 代理有 `GET /v1/name-diff`（名称口径，gen-model ADR-098）；后端给不给得出看答复里的 `state`。
        "name_diff",
        "increment_view",
        "increment_verifications",
        // 有这一项 = 代理有 `GET /v1/rule-check/overview`（只读规范校验目录与 rule_check.toml 状态）。
        proto::CAP_RULE_CHECK,
        "config",
        "config.project",
        "config.services",
        proto::CAP_CONFIG_APPLY,
        "services.versions",
        "services.push",
        "fs.probe",
        "refresh",
        // 服务守护（规范 045）：快照里有 `watchdog` 一节，有开关和恢复的接口。守护每个站点各有一份，哪个站点都报。
        proto::CAP_WATCHDOG,
        // 异地协同（规范 046）：每个站点都能转发 `/v1/collab/*`。后端支不支持看那个接口的结果，不看这项。
        proto::CAP_COLLAB,
        // 协同实况（规范 047）：`GET /v1/collab/activity`。每个站点都报，不进下面的 `default_only`。
        proto::CAP_COLLAB_ACTIVITY,
        // 同步记录（中继事件）：`GET /v1/collab/events`。每个站点都报，不进下面的 `default_only`。
        proto::CAP_COLLAB_EVENTS,
        proto::CAP_COLLAB_MANAGEMENT,
        // 机器级 broker。只对默认站点报，带着别的站点来问时下面会拿掉。
        proto::CAP_BROKER,
        // 自动升级（设计 4.1）：有这一项 = 代理有 /v1/upgrade/* 的端点；开没开看 inventory 的 enabled。
        proto::CAP_UPGRADE,
        // 交清单时只要「这次真要换、盘上又没有」的内容（设计 4.4）。面板看到它才敢直接交整份清单。
        proto::CAP_UPGRADE_SKIP_INSTALLED,
        "auth.v1",
        "history_archive",
        // 数据管理（ADR-109）：每个站点都报；库连不连得上看 `/v1/db/info` 的 `state`。
        proto::CAP_DB,
        // 启动后端前的数据库存储版本预检与写入接口（`/v1/db/storage-version*`）。
        proto::CAP_DB_STORAGE_VERSION,
        proto::CAP_DB_MIGRATION,
        proto::CAP_DB_MIGRATION_VERIFY,
        proto::CAP_DB_LEGACY_EXPORT,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if cfg!(windows) && !site.read_only { caps.push(crate::boot::CAP.into()); }
    if resource_capable(site) { caps.push(proto::CAP_RESOURCES.into()); }
    if site.can_stop_single {
        caps.push("jobs.stop_single".to_string());
    }
    if sh.cfg.db_write {
        caps.push(proto::CAP_DB_WRITE.to_string());
    }
    if site.mock {
        caps.extend(["debug.fault".to_string(), "debug.fixture".to_string()]);
    }
    if sh.backend_factory.is_some() {
        // 这台机器可以有多个站点：能新建，带站点的路径能指到默认站点以外的站点。说的是代理，带着哪个站点来问都一样
        caps.push(proto::CAP_SITES.to_string());
    }
    if !site.is_default() {
        // 这几项带着别的站点来一律被拒绝（[`default_site_only`]），就不报
        let default_only = ["services.versions", "services.push", proto::CAP_UPGRADE, proto::CAP_UPGRADE_SKIP_INSTALLED, proto::CAP_BROKER];
        caps.retain(|c| !default_only.contains(&c.as_str()));
    }
    let listen_addr = sh.listen_addr();
    // 模拟代理在 `/v1/info` 报固定的文档专用地址（RFC 5737 TEST-NET-1），避免走查基线录进运行机器的真实网卡地址（#404）。
    let lan_ips = if site.mock {
        vec!["192.0.2.10".into()]
    } else {
        detect_local_lan_ipv4s(listen_addr)
    };
    json(
        200,
        &AgentInfo {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            agent: proto::AGENT_NAME.into(),
            instance: sh.instance.clone(),
            name,
            root,
            stack_version,
            agent_started_at: sh.started_at.clone(),
            listen: listen_addr.to_string(),
            caps,
            backend: site.label.into(),
            mock: site.mock,
            lan_ips,
        },
    )
}

async fn h_auth_login(sh: &Arc<Shared>, req: &Request) -> Response {
    let body: proto::LoginRequest = match parse_body(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let username = body.username.trim().to_string();
    let password = body.password;
    if username.is_empty() || password.is_empty() {
        return err(400, code::BAD_REQUEST, "用户名和密码不能为空");
    }
    let s = sh.clone();
    let u = username.clone();
    let issued = tokio::task::spawn_blocking(move || {
        let mut a = lock(&s.auth);
        a.refresh();
        let ok = token::verify_credentials(&a.username, &a.password, &u, &password);
        if !ok {
            return None;
        }
        let secret = a.hash?;
        let tok = token::issue_session_token(&secret, &a.username, now_unix_secs(), SESSION_TTL_SECS);
        Some((a.username.clone(), tok))
    })
    .await
    .ok()
    .flatten();
    let Some((authed_user, tok)) = issued else {
        let (count, should_delay) = lock(&sh.auth).record_failure(req.peer.ip(), sh.cfg.unauthorized_burst);
        if count <= sh.cfg.unauthorized_burst as usize || count % 20 == 0 {
            sh.audit(req, "auth.login_failed", serde_json::json!({ "username": username, "count_1min": count }), None, None, "unauthorized");
        }
        if should_delay && !sh.cfg.unauthorized_delay.is_zero() {
            tokio::time::sleep(sh.cfg.unauthorized_delay.min(Duration::from_millis(300))).await;
        }
        return err(401, code::UNAUTHORIZED, "账号或密码不对");
    };
    sh.audit(req, "auth.login", serde_json::json!({ "username": authed_user }), None, None, "ok");
    json(
        200,
        &proto::LoginResponse {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            username: authed_user,
            token: tok,
            expires_in_secs: SESSION_TTL_SECS,
        },
    )
}

fn h_auth_logout(sh: &Arc<Shared>, req: &Request) -> Response {
    if let Some(presented) = req.header("authorization").and_then(|v| {
        let (scheme, rest) = v.trim().split_once(' ')?;
        scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
    }) {
        lock(&sh.auth).revoke(presented);
    }
    sh.audit(req, "auth.logout", serde_json::json!({}), None, None, "ok");
    json(200, &OkResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true })
}

fn h_auth_me(sh: &Arc<Shared>, req: &Request) -> Response {
    let presented = req.header("authorization").and_then(|v| {
        let (scheme, rest) = v.trim().split_once(' ')?;
        scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
    });
    let mut a = lock(&sh.auth);
    a.refresh();
    let username = presented
        .and_then(|p| a.hash.and_then(|h| token::verify_session_token(&h, p, now_unix_secs())))
        .unwrap_or_else(|| a.username.clone());
    json(200, &proto::AuthMeResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), username })
}

async fn h_auth_password(sh: &Arc<Shared>, req: &Request) -> Response {
    let body: proto::ChangePasswordRequest = match parse_body(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if body.new_password.is_empty() || body.new_password.len() > 256 {
        return err(400, code::BAD_REQUEST, "新密码不能为空且不能超过 256 个字符");
    }
    let s = sh.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<(), &'static str> {
        let mut a = lock(&s.auth);
        a.refresh();
        if !token::verify_credentials(&a.username, &a.password, &a.username, &body.current_password) {
            return Err("当前密码不对");
        }
        let persisted = PersistedAuth { username: a.username.clone(), password: body.new_password.clone() };
        let bytes = serde_json::to_vec_pretty(&persisted).map_err(|_| "序列化账号配置失败")?;
        token::write_protected_bytes(&a.auth_path, &bytes, s.cfg.protect_token_file).map_err(|_| "保存新密码失败")?;
        a.password = body.new_password;
        a.auth_mtime = std::fs::metadata(&a.auth_path).and_then(|m| m.modified()).ok();
        Ok(())
    })
    .await;
    match res {
        Ok(Ok(())) => {
            sh.audit(req, "auth.password_change", serde_json::json!({}), None, None, "ok");
            json(200, &OkResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true })
        }
        Ok(Err(msg)) => err(401, code::UNAUTHORIZED, msg),
        Err(_) => err(500, code::INTERNAL, "修改密码任务失败"),
    }
}

/// `GET /v1/status?since=<seq>&summary=0|1`：`since` 等于当前 `seq` 时挂着，`seq` 一变马上回；25 秒还没变回 304。
/// 还没有第一份快照时最多等 3 秒（带 `since` 时等满长轮询），仍没有回 503。
async fn h_status(sh: &Arc<Shared>, site: &Site, req: &Request) -> Response {
    let since = match parse_u64(req, "since") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let summary = matches!(req.query("summary"), Some("1") | Some("true"));
    let mut rx = site.seq_tx.subscribe();
    let wait = if since.is_some() { sh.cfg.long_poll_max } else { Duration::from_secs(3) };
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let cur = *rx.borrow_and_update();
        if cur > 0 && since != Some(cur) {
            break;
        }
        match tokio::time::timeout_at(deadline, rx.changed()).await {
            Ok(Ok(())) => continue,
            Ok(Err(_)) => return err(503, code::NOT_READY, "代理正在退出"),
            Err(_) if cur == 0 => return err(503, code::NOT_READY, "代理刚起，还没有第一份快照，过一会儿再取"),
            Err(_) => return Response::empty(304),
        }
    }
    let Some(mut snap) = read(&site.snap).published_at(Instant::now()) else { return err(503, code::NOT_READY, "还没有快照") };
    state::rewrite_urls(&mut snap.urls, &sh.url_host(req));
    if summary { json(200, &snap.summary()) } else { json(200, &snap) }
}

/// `GET /v1/logs?source=<源>&after=<行号>&max=<n>&wait=<秒>`（`/v1/logs/<源>` 同义）。
async fn h_logs(sh: &Arc<Shared>, site: &Site, req: &Request, path_source: Option<&str>) -> Response {
    let text = path_source.or(req.query("source")).unwrap_or("");
    let Some(source) = LogSourceName::parse(text) else {
        return err(400, code::BAD_REQUEST, format!("没有这个日志来源「{text}」；可选 database、backend、rs_server、frontend、job、stack、agent"));
    };
    let after = match parse_u64(req, "after") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let max = match parse_u64(req, "max") {
        Ok(v) => v.map(|m| m as usize).unwrap_or(proto::LOGS_MAX_DEFAULT).clamp(1, proto::LOGS_MAX_LIMIT),
        Err(r) => return r,
    };
    let wait = match parse_u64(req, "wait") {
        Ok(v) => Duration::from_secs(v.unwrap_or(0).min(proto::LONG_POLL_MAX_SECS)).min(sh.cfg.long_poll_max),
        Err(r) => return r,
    };
    if let (Some(a), false) = (after, wait.is_zero()) {
        let mut rx = site.log_tx.subscribe();
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let _ = rx.borrow_and_update();
            if lock(&site.logs).newest(source) != a {
                break;
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => continue,
                _ => break,
            }
        }
    }
    let logs = lock(&site.logs);
    let Some(i) = Logs::idx(source) else { return err(400, code::BAD_REQUEST, "没有这个日志来源") };
    let w = logs.rings[i].query(after, max);
    let file = logs.files[i].clone();
    drop(logs);
    json(200, &logs_response(sh, source, file, w))
}

fn lines_of(w: Window<LogLine>) -> (Window<()>, Vec<LogLine>) {
    let lines = w.items.iter().map(|(n, l)| LogLine { n: *n, ..l.clone() }).collect();
    let head = Window { from: w.from, next: w.next, reset: w.reset, dropped: w.dropped, more: w.more, oldest: w.oldest, newest: w.newest, items: Vec::new() };
    (head, lines)
}

fn logs_response(sh: &Shared, source: LogSourceName, file: String, w: Window<LogLine>) -> LogsResponse {
    let (h, lines) = lines_of(w);
    LogsResponse {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        instance: sh.instance.clone(),
        source,
        from: h.from,
        next: h.next,
        reset: h.reset,
        dropped: h.dropped,
        more: h.more,
        oldest: h.oldest,
        newest: h.newest,
        file,
        lines,
    }
}

fn h_notices(sh: &Shared, site: &Site, req: &Request) -> Response {
    let after = match parse_u64(req, "after") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let max = match parse_u64(req, "max") {
        Ok(v) => v.map(|m| m as usize).unwrap_or(50).clamp(1, NOTICE_RING),
        Err(r) => return r,
    };
    let w = lock(&site.notices).query(after, max);
    json(
        200,
        &NoticesResponse {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            instance: sh.instance.clone(),
            next: w.next,
            reset: w.reset,
            notices: w.items.into_iter().map(|(n, x)| Notice { n, ..x }).collect(),
        },
    )
}

fn with_progress(mut info: proto::JobInfo, stack: Option<&crate::backend::StackState>) -> proto::JobInfo {
    info.progress = state::progress_of(&info, stack);
    info
}

fn h_jobs_list(site: &Site, req: &Request) -> Response {
    let limit = match parse_u64(req, "limit") {
        Ok(v) => v.map(|l| l as usize).unwrap_or(20).clamp(1, jobs::KEEP_IN_MEMORY),
        Err(r) => return r,
    };
    let stack = site.stack();
    let list = lock(&site.jobs).list(limit);
    json(200, &JobList { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), jobs: list.into_iter().map(|j| with_progress(j, stack.as_ref())).collect() })
}

fn job_id(text: &str) -> Result<u64, Response> {
    text.parse().map_err(|_| err(404, code::NOT_FOUND, "没有这个任务"))
}

fn h_job(site: &Site, id: &str) -> Response {
    let id = match job_id(id) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let stack = site.stack();
    let info = lock(&site.jobs).get(id).cloned();
    match info {
        Some(info) => json(200, &JobDetail { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), job: with_progress(info, stack.as_ref()) }),
        None => err(404, code::NOT_FOUND, format!("没有任务 {id}（代理只留最近 {} 个）", jobs::KEEP_IN_MEMORY)),
    }
}

async fn h_job_output(site: &Arc<Site>, req: &Request, id: &str) -> Response {
    let id = match job_id(id) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let after = match parse_u64(req, "after") {
        Ok(v) => v.or(Some(0)),
        Err(r) => return r,
    };
    let max = match parse_u64(req, "max") {
        Ok(v) => v.map(|m| m as usize).unwrap_or(proto::LOGS_MAX_DEFAULT).clamp(1, proto::LOGS_MAX_LIMIT),
        Err(r) => return r,
    };
    let s = site.clone();
    let res = tokio::task::spawn_blocking(move || lock(&s.jobs).output(id, after, max)).await;
    let Ok(Some((state, w))) = res else {
        return err(404, code::NOT_FOUND, format!("没有任务 {id}"));
    };
    let (h, lines) = lines_of(w);
    json(
        200,
        &JobOutput {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            job_id: id,
            state,
            from: h.from,
            next: h.next,
            reset: h.reset,
            more: h.more,
            lines,
        },
    )
}

fn h_job_cancel(sh: &Shared, site: &Site, req: &Request, id: &str) -> Response {
    let id = match job_id(id) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let res = lock(&site.jobs).request_cancel(id);
    match res {
        CancelRequest::NotFound => err(404, code::NOT_FOUND, format!("没有任务 {id}")),
        CancelRequest::Requested => {
            sh.audit(req, "job.cancel", serde_json::json!({}), Some(id), None, "accepted");
            sh.agent_log(LogLevel::Info, format!("{}任务 {id} 收到安全阶段取消请求", site.tag()));
            json(202, &OkResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true })
        }
        CancelRequest::NotSupported => {
            sh.audit(req, "job.cancel", serde_json::json!({}), Some(id), None, "not_supported");
            err(501, code::NOT_SUPPORTED, "当前阶段不支持取消任务。升级等待、新建站点拷贝、初始化剩余库和数据迁移可在安全阶段取消。")
        }
    }
}

fn h_job_skip(sh: &Shared, site: &Site, req: &Request, id: &str) -> Response {
    let id = match job_id(id) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let skip_req: proto::JobSkipRequest = if req.body.iter().all(|b| b.is_ascii_whitespace()) {
        proto::JobSkipRequest::default()
    } else {
        match parse_body(req) {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
    if let Some(d) = skip_req.dbnum
        && (d == 0 || d == u32::MAX)
    {
        return err(400, code::BAD_REQUEST, "无效的库号：不能为 0 或保留哨兵值");
    }
    let res = lock(&site.jobs).request_skip(id, skip_req.dbnum);
    match res {
        CancelRequest::NotFound => err(404, code::NOT_FOUND, format!("没有任务 {id}")),
        CancelRequest::Requested => {
            sh.audit(req, "job.skip", serde_json::json!({ "dbnum": skip_req.dbnum }), Some(id), None, "accepted");
            sh.agent_log(LogLevel::Info, format!("{}任务 {id} 收到跳过当前库请求（dbnum={:?}）", site.tag(), skip_req.dbnum));
            json(202, &OkResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true })
        }
        CancelRequest::NotSupported => {
            sh.audit(req, "job.skip", serde_json::json!({ "dbnum": skip_req.dbnum }), Some(id), None, "not_supported");
            err(409, code::NOT_SUPPORTED, "当前任务不支持跳过单库（仅运行中的本地一键初始化任务支持）")
        }
    }
}

/// 哪些任务算危险操作（设计第 10 节第 9 条）：`down`（含 `-Force`）、`stop`、运行中的 `restart`、`init`、`configure`。
fn needs_confirm(jr: &JobRequest, stack: Option<&crate::backend::StackState>) -> bool {
    match jr.kind {
        JobKindName::Up => jr.args.allow_low_memory_once == Some(true),
        JobKindName::Down | JobKindName::Stop | JobKindName::Init | JobKindName::RebuildRooms | JobKindName::ReinitMeta | JobKindName::Configure => true,
        // 升级类都算危险操作（设计 4.6）。
        JobKindName::Upgrade | JobKindName::Rollback | JobKindName::UpgradeAgent => true,
        JobKindName::Restart => match (stack, jr.args.service) {
            (Some(s), Some(svc)) => s.running(svc),
            _ => true,
        },
        _ => false,
    }
}

/// 校验参数，排出要交给后端的命令。
fn plan(jr: &JobRequest) -> Result<(String, Vec<BackendCommand>), String> {
    let svc = || match jr.args.service {
        Some(s) if s != SvcName::Unknown => Ok(s),
        _ => Err("要给 args.service：database、backend、rs_server、frontend 之一".to_string()),
    };
    let dbnums = || match &jr.args.dbnums {
        Some(d) if !d.is_empty() && d.len() <= 2000 && d.iter().all(|x| *x > 0) => Ok(d.clone()),
        Some(d) if d.is_empty() => Err("没有勾选库：args.dbnums 是空的".to_string()),
        Some(_) => Err("args.dbnums 要是 1–2000 个正整数".to_string()),
        None => Err("要给 args.dbnums（库号列表）".to_string()),
    };
    let allow_low = jr.args.allow_low_memory_once == Some(true);
    if allow_low && jr.kind != JobKindName::Up {
        return Err("单次低内存放行只适用于手动启动整套服务".into());
    }
    let force = jr.args.force.unwrap_or(false);
    let label = jobs::label_for(jr.kind, jr.args.service);
    let chain = match jr.kind {
        JobKindName::Up if allow_low => vec![BackendCommand::UpLowMemoryOnce],
        JobKindName::Up => vec![BackendCommand::Up],
        JobKindName::Down => vec![BackendCommand::Down { force }],
        JobKindName::Start => vec![BackendCommand::StartService(svc()?)],
        JobKindName::Stop => vec![BackendCommand::StopService { svc: svc()?, force }],
        JobKindName::Restart => vec![BackendCommand::RestartService(svc()?)],
        JobKindName::Init => {
            let allow = jr.args.allow_degraded_rooms.unwrap_or(false);
            vec![BackendCommand::Init { dbnums: dbnums()?, allow_degraded_rooms: allow }]
        }
        JobKindName::RebuildRooms => vec![BackendCommand::RebuildRooms],
        // 不给 dbnums = 本项目全部必备数据库；给了就照 init 的规矩校验，是不是 Meta 库由后端判。
        JobKindName::ReinitMeta => {
            let dbnums = match jr.args.dbnums {
                None => None,
                Some(_) => Some(dbnums()?),
            };
            vec![BackendCommand::ReinitMeta { dbnums }]
        }
        JobKindName::Doctor => vec![BackendCommand::Doctor],
        JobKindName::Configure => {
            let p = jr.args.project.clone().ok_or("要给 args.project（[project] 那几项）")?;
            stackcfg::check_project(&p)?;
            vec![BackendCommand::Configure(p), BackendCommand::Doctor]
        }
        JobKindName::PreviewUpdate => vec![BackendCommand::PreviewUpdate(dbnums()?)],
        JobKindName::IncrementalUpdate => vec![BackendCommand::IncrementalUpdate(dbnums()?)],
        // 升级类（设计 4.6）：由代理自己跑（不进后端命令链），见 `run_upgrade_job`。
        JobKindName::Upgrade | JobKindName::Rollback | JobKindName::UpgradeAgent => Vec::new(),
        // 新建站点要的不只是任务参数（还有四个端口等服务设置），有它自己的入口，不从这里收
        JobKindName::CreateSite => return Err("新建站点要走 POST /v1/sites，不经 /v1/jobs".into()),
        JobKindName::DbMigration => return Err("迁移要先比对，再走 POST /v1/db/migration/start".into()),
        JobKindName::DbLegacyExport => return Err("旧库导出要先预览，再走 POST /v1/db/legacy-export/start".into()),
        JobKindName::Unknown => return Err("不认识这个 kind；可选 up、down、start、stop、restart、init、rebuild_rooms、reinit_meta、doctor、configure、preview_update、incremental_update、upgrade、rollback、upgrade_agent".into()),
    };
    Ok((label, chain))
}

/// `POST /v1/jobs`、`PUT /v1/config/project` 共用：校验 → 确认 → 有服务在跑不许改配置 → 忙 → 收下、交给后端、记审计、回 202。
/// 改工程参数的在收下之前还要对照别的站点（[`check_site_change`]，规范 042）：工程名锁了的不许换名字，工程名、工程代号不能和别的站点重。
async fn submit_job(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request, jr: JobRequest) -> Response {
    let action = format!("job.{}", jr.kind.as_str());
    let args = serde_json::to_value(&jr.args).unwrap_or(serde_json::Value::Null);
    // 升级类任务换的是安装根里的程序和代理自己：只对默认站点做
    if jr.kind.is_upgrade() && !site.is_default() {
        sh.audit(req, &action, args, None, Some(jr.confirm), "not_supported");
        return default_site_only(site);
    }
    // 只看、以及真实模式下的按库预览/单次增量：在建任务之前拒掉。
    // 否则会占住唯一的 active 槽位，驱动只回一条不命中拒单关键字的提示，任务干等 120 秒后被标成 lost。
    if site.read_only {
        sh.audit(req, &action, args, None, Some(jr.confirm), "not_supported");
        return err(501, code::NOT_SUPPORTED, "这套是只看的部署：代理不起停、不改配置、不生成模型");
    }
    if !site.mock && matches!(jr.kind, JobKindName::PreviewUpdate | JobKindName::IncrementalUpdate) {
        sh.audit(req, &action, args, None, Some(jr.confirm), "not_supported");
        return err(501, code::NOT_SUPPORTED, "真实模式下不支持按库预览或单次增量更新任务，请使用「增量同步」开关（/v1/queue/pause|resume）");
    }
    if jr.args.allow_low_memory_once == Some(true) && !resource_capable(site) {
        return err(501, code::NOT_SUPPORTED, RESOURCE_UNSUPPORTED);
    }
    let (label, chain) = match plan(&jr) {
        Ok(p) => p,
        Err(msg) => {
            sh.audit(req, &action, args, None, Some(jr.confirm), "bad_request");
            return err(400, code::BAD_REQUEST, msg);
        }
    };
    let stack = site.stack();
    if needs_confirm(&jr, stack.as_ref()) && !jr.confirm {
        sh.audit(req, &action, args, None, Some(false), "confirm_required");
        return err(409, code::CONFIRM_REQUIRED, format!("「{label}」是危险操作，请求里要带 \"confirm\": true（界面上先弹确认框）"));
    }
    if jr.kind == JobKindName::Configure && stack.as_ref().is_none_or(|s| s.any_running()) {
        let msg = if stack.is_none() {
            "代理刚起，还没采到第一份服务状态：暂时不能修改工程参数"
        } else {
            "有服务在运行：先全部停止，才能改工程参数"
        };
        sh.audit(req, &action, args, None, Some(jr.confirm), "services_running");
        return err(409, code::SERVICES_RUNNING, msg);
    }
    let stops_one = match (jr.kind, jr.args.service) {
        (JobKindName::Stop, _) => true,
        (JobKindName::Restart, Some(svc)) => stack.as_ref().is_none_or(|s| s.running(svc)),
        _ => false,
    };
    if stops_one && !site.can_stop_single {
        sh.audit(req, &action, args, None, Some(jr.confirm), "not_supported");
        return err(501, code::NOT_SUPPORTED, format!("stack 现在不能单独停{}（-Service 只给它内部用）。要停就「全部停止…」。", jr.args.service.unwrap_or(SvcName::Unknown).title()));
    }
    if stops_one
        && !site.mock
        && !jr.args.force.unwrap_or(false)
        && let Some(svc) = jr.args.service
        && let Some(st) = stack.as_ref()
    {
        let running_deps: Vec<&str> = state::dependents(svc)
            .iter()
            .filter(|d| st.running(**d))
            .map(|d| d.title())
            .collect();
        if !running_deps.is_empty() {
            sh.audit(req, &action, args, None, Some(jr.confirm), "services_running");
            return err(
                409,
                code::SERVICES_RUNNING,
                format!("还有依赖{}的上游服务在运行（{}）：请先停止它们，或传 force: true 强制执行", svc.title(), running_deps.join("、")),
            );
        }
    }
    if matches!(jr.kind, JobKindName::Init | JobKindName::RebuildRooms | JobKindName::ReinitMeta) && !site.mock && !stack.as_ref().is_some_and(|s| s.backend_ok()) {
        sh.audit(req, &action, args, None, Some(jr.confirm), "backend_down");
        let message = match jr.kind {
            JobKindName::RebuildRooms => "后端没在跑：先一键启动，再重新初始化房间模型",
            JobKindName::ReinitMeta => "后端没在跑：先一键启动，再重新初始化必备数据",
            _ => "后端没在跑：先一键启动，再生成模型",
        };
        return err(409, code::BACKEND_DOWN, message);
    }
    if jr.kind == JobKindName::Init {
        let allow = jr.args.allow_degraded_rooms.unwrap_or(false);
        if let Some(msg) = stack.as_ref().and_then(|s| s.backend.as_ref()).and_then(|b| b.room_init_block(allow)) {
            sh.audit(req, &action, args, None, Some(jr.confirm), "room_gate");
            return err(409, code::ROOM_GATE, msg);
        }
    }
    // 升级类：要升级密钥的签名（设计 4.6），再校验参数与会话状态
    if jr.kind.is_upgrade() {
        let headers = SignHeaders::from_headers(|name| req.header(name).map(|s| s.to_string()));
        let sig_res = {
            let s = sh.clone();
            let body = req.body.clone();
            tokio::task::spawn_blocking(move || upgrade::verify_job_signature(&s, headers.as_ref(), &body)).await
        };
        match sig_res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                sh.audit(req, &action, args, None, Some(jr.confirm), e.code());
                return err(403, e.code(), e.message());
            }
            Err(e) => return err(500, code::INTERNAL, format!("验签异常：{e}")),
        }
        let chk_res = {
            let s = sh.clone();
            let jr_c = jr.clone();
            tokio::task::spawn_blocking(move || check_upgrade_args(&s, &jr_c)).await
        };
        match chk_res {
            Ok(Ok(())) => {}
            Ok(Err((st, ec, msg))) => {
                sh.audit(req, &action, args, None, Some(jr.confirm), ec);
                return err(st, ec, msg);
            }
            Err(e) => return err(500, code::INTERNAL, format!("校验升级参数异常：{e}")),
        }
    }
    // 改工程参数要对照别的站点：先拿机器级的锁，再拿这个站点的提交锁，到任务建好才放。
    // 这样两个站点不会同时各自查过、再写出同一个工程名或工程代号；新建站点也要过这把锁
    let _changing = if jr.kind == JobKindName::Configure { Some(sh.sites_change.lock().await) } else { None };
    let _g = site.submit.lock().await;
    if jr.kind == JobKindName::Configure
        && let Some(project) = jr.args.project.as_ref()
    {
        if let Some(running) = site.active_job_id() {
            sh.audit(req, &action, args, None, Some(jr.confirm), "busy");
            return busy(running);
        }
        let (s, me) = (sh.clone(), site.clone());
        let change = SiteChange::Project { name: project.name.clone(), code: project.code.clone() };
        match tokio::task::spawn_blocking(move || check_site_change(&s, &me, &change)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let (status, c) = site_refusal(&e);
                sh.audit(req, &action, args, None, Some(jr.confirm), c);
                return err(status, c, change_refusal_message(&e));
            }
            Err(e) => return err(500, code::INTERNAL, format!("对照别的站点时出了异常：{e}")),
        }
    }
    let is_upgrade = jr.kind.is_upgrade();
    let is_local_init = jr.kind == JobKindName::Init && site.supports_local_init;
    let pairing = match crate::model_pair::take(site, req, &jr, is_local_init) {
        Ok(pairing) => pairing,
        Err(resp) => return resp,
    };
    let new = NewJob {
        kind: jr.kind,
        args: jr.args.clone(),
        label: label.clone(),
        by: Some(audit::clean_client(req.header(proto::HEADER_CLIENT))).filter(|c| !c.is_empty()).unwrap_or_else(|| "（没带 X-Client）".into()),
        from: req.peer.ip().to_string(),
        confirm: jr.confirm,
        note: jr.note.chars().take(500).collect(),
        chain,
    };
    let s = site.clone();
    let created: Result<(u64, Option<BackendCommand>), u64> = tokio::task::spawn_blocking(move || {
        let mut table = lock(&s.jobs);
        match table.active_id() {
            Some(b) => Err(b),
            None if is_upgrade || is_local_init => {
                let id = table.create_local(new);
                Ok((id, None))
            }
            None => {
                let (id, first) = table.create(new);
                Ok((id, Some(first)))
            }
        }
    })
    .await
    .map_err(|e| err(500, code::INTERNAL, format!("建任务异常：{e}")))
    .unwrap_or(Err(0));
    let (id, first) = match created {
        Ok(v) => v,
        Err(0) => return err(500, code::INTERNAL, "建任务失败"),
        Err(b) => {
            sh.audit(req, &action, args, None, Some(jr.confirm), "busy");
            return busy(b);
        }
    };
    match first {
        Some(cmd) => site.backend_send(cmd),
        None if is_local_init => {
            tokio::spawn(crate::init_run::run_job(sh.clone(), site.clone(), id, jr.clone(), pairing));
        }
        None => spawn_upgrade_job(sh.clone(), site.clone(), id, jr.clone()),
    }
    sh.audit(req, &action, args, Some(id), Some(jr.confirm), "accepted");
    sh.agent_log(LogLevel::Info, format!("{}任务 {id}（{label}）收下：来自 {}，{}", site.tag(), req.peer.ip(), audit::clean_client(req.header(proto::HEADER_CLIENT))));
    sh.publish(site);
    let info = lock(&site.jobs).get(id).cloned().unwrap_or_default();
    json(202, &JobAccepted { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), job_id: id, job: with_progress(info, stack.as_ref()) })
}

/// 升级类任务的参数把关（设计 4.6）。
fn check_upgrade_args(sh: &Shared, jr: &JobRequest) -> Result<(), (u16, &'static str, String)> {
    let Some(u) = jr.args.upgrade.as_ref() else {
        return Err((400, code::BAD_REQUEST, "要给 args.upgrade（session 等）".into()));
    };
    match jr.kind {
        JobKindName::Upgrade | JobKindName::UpgradeAgent => {
            let Some(session) = u.session.as_deref().filter(|s| !s.is_empty()) else {
                return Err((400, code::BAD_REQUEST, "要给 args.upgrade.session（会话号）".into()));
            };
            if !store::valid_session_id(session) {
                return Err((400, code::BAD_REQUEST, format!("会话号不合法：{session}")));
            }
            let s_lock = sh.upgrade.lock_session(session);
            let _g = s_lock.lock().unwrap_or_else(|e| e.into_inner());
            let Some(st) = upgrade::session_of(sh, session) else {
                return Err((400, code::BAD_REQUEST, format!("没有这个会话，或者它已经过期：{session}")));
            };
            if st.state != proto::UpgradeSessionState::Ready {
                return Err((400, code::BAD_REQUEST, format!("会话 {session} 现在不是 ready（是 {:?}）：内容还没传齐", st.state)));
            }
            if jr.kind == JobKindName::UpgradeAgent {
                let m = st.manifest.as_ref().ok_or((400u16, code::BAD_REQUEST, "会话里没有清单".to_string()))?;
                let Some(a) = m.agent.as_ref() else {
                    return Err((400, code::BAD_REQUEST, "会话的清单里没有代理 exe（agent），不能升级代理".into()));
                };
                let mine = upgrade::agent_exe_info(sh);
                if a.kind != mine.kind {
                    return Err((409, proto::upgrade_error_code::AGENT_KIND_MISMATCH, format!("清单里代理种类是 {}，当前运行的是 {}", a.kind, mine.kind)));
                }
            }
        }
        JobKindName::Rollback => {
            if upgrade_apply::last_committed_upgrade(&sh.cfg.root).is_none() {
                return Err((409, proto::upgrade_error_code::NOTHING_TO_ROLLBACK, "没有能换回去的备份".into()));
            }
        }
        _ => {}
    }
    Ok(())
}

/// 起一个后台线程跑升级任务（状态机是同步阻塞的），同步维护 SessionState（Applying -> Done/Failed/Ready）。
fn spawn_upgrade_job(sh: Arc<Shared>, site: Arc<Site>, id: u64, jr: JobRequest) {
    let _ = std::thread::Builder::new().name(format!("upgrade-job-{id}")).spawn(move || {
        let session = jr.args.upgrade.as_ref().and_then(|u| u.session.clone());
        if let Some(ref sid) = session
            && store::valid_session_id(sid)
        {
            let s_lock = sh.upgrade.lock_session(sid);
            let _g = s_lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut st) = store::SessionState::load(&sh.cfg.root, sid) {
                st.state = proto::UpgradeSessionState::Applying;
                st.updated_at = timefmt::now_iso();
                let _ = st.save(&sh.cfg.root);
            }
        }
        let out = upgrade::run_job(&sh, &site, id, &jr);
        if out.handed_over {
            // 新进程通过 handover.json 接管任务与会话状态收尾
            return;
        }
        if let Some(ref sid) = session
            && store::valid_session_id(sid)
        {
            let s_lock = sh.upgrade.lock_session(sid);
            let _g = s_lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(mut st) = store::SessionState::load(&sh.cfg.root, sid) {
                st.state = if out.cancelled {
                    proto::UpgradeSessionState::Ready
                } else if out.exit_code == 0 {
                    proto::UpgradeSessionState::Done
                } else {
                    proto::UpgradeSessionState::Failed
                };
                st.updated_at = timefmt::now_iso();
                let _ = st.save(&sh.cfg.root);
            }
        }
        if out.cancelled {
            lock(&site.jobs).finish_cancelled(id, out.message.clone(), out.report.clone());
            let mut ring = lock(&site.notices);
            let n = ring.newest() + 1;
            ring.push(Notice { n, at: timefmt::now_iso(), kind: NoticeKind::Info, title: "升级已取消".into(), message: out.message });
        } else {
            lock(&site.jobs).finish_local(id, out.exit_code, out.message.clone(), out.report.clone());
            if let Some(r) = &out.report {
                let (kind, title) = match r.outcome {
                    proto::UpgradeOutcome::Ok | proto::UpgradeOutcome::NothingToDo => (NoticeKind::Success, "升级完成"),
                    proto::UpgradeOutcome::RolledBack => (NoticeKind::Warning, "已换回"),
                    _ => (NoticeKind::Error, "升级失败"),
                };
                let mut ring = lock(&site.notices);
                let n = ring.newest() + 1;
                ring.push(Notice { n, at: timefmt::now_iso(), kind, title: title.into(), message: r.message.clone() });
            }
        }
        sh.publish(&site);
    });
}

/// `POST /v1/queue/pause|resume`：等后端确认（快照里的 `queue_paused` 变过来）最多 20 秒；仅严重错误/队列拒绝通知才判 `rejected`。
async fn h_queue(sh: &Arc<Shared>, site: &Site, req: &Request, on: bool) -> Response {
    let action = if on { "queue.resume" } else { "queue.pause" };
    if site.read_only {
        sh.audit(req, action, serde_json::json!({}), None, None, "not_supported");
        return err(501, code::NOT_SUPPORTED, "这套是只看的部署，不支持开关增量同步");
    }
    let stack = site.stack();
    if !stack.as_ref().is_some_and(|s| s.backend_ok()) {
        sh.audit(req, action, serde_json::json!({}), None, None, "backend_down");
        return err(409, code::BACKEND_DOWN, "后端没在跑：起好之后才能开关增量同步");
    }
    let init_running = {
        let t = lock(&site.jobs);
        t.active_info().filter(|i| i.kind == JobKindName::Init).map(|i| i.id)
    };
    if let Some(id) = init_running {
        sh.audit(req, action, serde_json::json!({}), None, None, "busy");
        return busy(id);
    }
    let mark = lock(&site.notices).newest();
    let mut rx = site.seq_tx.subscribe();
    let _ = rx.borrow_and_update();
    site.backend_send(BackendCommand::SetIncrements(on));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let paused = read(&site.snap).stack.as_ref().and_then(|s| s.backend.as_ref().map(|b| b.queue_paused));
        if paused == Some(!on) {
            sh.audit(req, action, serde_json::json!({}), None, None, "ok");
            return json(200, &QueueSwitch { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), paused, pending: false });
        }
        let refused = lock(&site.notices)
            .query(Some(mark), 50)
            .items
            .into_iter()
            .map(|(_, n)| n)
            .find(|n| {
                let queue_related = n.title.contains("增量同步")
                    || n.title.contains("队列")
                    || n.title.contains("只看")
                    || n.message.contains("拒绝")
                    || n.message.contains("不开关队列")
                    || n.message.contains("/api/v1/queue/");
                matches!(n.kind, NoticeKind::Error | NoticeKind::Warning) && queue_related
            });
        if let Some(n) = refused {
            sh.audit(req, action, serde_json::json!({}), None, None, "rejected");
            return err(409, code::REJECTED, format!("{}：{}", n.title, n.message));
        }
        match tokio::time::timeout_at(deadline, rx.changed()).await {
            Ok(Ok(())) => continue,
            _ => {
                sh.audit(req, action, serde_json::json!({}), None, None, "pending");
                return json(202, &QueueSwitch { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), paused: None, pending: true });
            }
        }
    }
}

/// `GET /v1/dbnums`：一分钟内拿过就直接给（顺手让后端再要一次）；从没拿到过就等它最多 10 秒。
async fn h_dbnums(site: &Site) -> Response {
    let (seq, stale, backend_ok) = {
        let s = read(&site.snap);
        let stale = s.dbnums_at.is_none_or(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(60));
        (s.dbnums_seq, stale, s.stack.as_ref().is_some_and(|x| x.backend_ok()))
    };
    if stale {
        site.backend_send(BackendCommand::ListDbnums);
    }
    if seq == 0 && (backend_ok || site.mock) {
        let mut rx = site.seq_tx.subscribe();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let _ = rx.borrow_and_update();
            if read(&site.snap).dbnums_seq != 0 {
                break;
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => continue,
                _ => break,
            }
        }
    }
    let s = read(&site.snap);
    json(
        200,
        &DbnumList { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), at: s.dbnums_at.map(timefmt::iso), seq: s.dbnums_seq, dbnums: s.dbnums.clone() },
    )
}

/// `GET /v1/rooms[?fresh=1]`：留着的那一份能直接给就给（`room_list::reusable`），否则让后端读一次并等结果；
/// 已有一次在飞就只等。等到 `cfg.rooms_wait_max` 还没有结果回 `state = error`。读得出读不出 HTTP 都是 200。
/// 结果走专用通道（`rooms_tx`），不动状态的 `seq`；没有人请求就没有任何读取。
async fn h_rooms(sh: &Arc<Shared>, site: &Site, req: &Request) -> Response {
    let fresh = matches!(req.query("fresh"), Some("1") | Some("true"));
    // 先订阅再判定：判定和发命令之间到的结果也不会漏
    let mut rx = site.rooms_tx.subscribe();
    let decision = {
        let mut s = write(&site.snap);
        room_list::decide(&mut s, fresh, Instant::now(), SystemTime::now())
    };
    if let room_list::Decision::Wait { after, send } = decision {
        if send {
            site.backend_send(BackendCommand::ListRooms);
        }
        let wait = sh.cfg.rooms_wait_max;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let cur = *rx.borrow_and_update();
            if cur > after {
                break;
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => continue,
                // 到点了（通道的发送端在 `Site` 里，不会先没）
                _ => {
                    let seq = read(&site.snap).rooms_seq;
                    return json(200, &room_list::timed_out(wait, seq));
                }
            }
        }
    }
    // 锁里只拷指针；拼答复、序列化都在锁外
    let (stored, at, seq) = {
        let s = read(&site.snap);
        room_list::stored(&s)
    };
    match stored {
        Some(r) => json(200, &room_list::answer(&r, at, seq)),
        None => json(200, &room_list::timed_out(sh.cfg.rooms_wait_max, seq)),
    }
}

/// 后端的端口：快照里后端那一行的端口，没有就按缺省 8022。
fn backend_port_of(stack: Option<&crate::backend::StackState>) -> u16 {
    stack
        .and_then(|s| s.services.iter().find(|svc| svc.svc == SvcName::Backend).map(|svc| svc.port))
        .filter(|&p| p > 0)
        .unwrap_or(8022)
}

/// `GET /v1/project`：必备数据库（Meta 库）的状态表（ADR-108）。进页才读：代理直接问后端
/// `GET /api/v1/project/meta`，不缓存、不进状态轮询；HTTP 一律 200，读不到时看 `state` 与 `reason`。
async fn h_project(site: &Site) -> Response {
    if site.mock {
        return json(200, &project_meta::mock_meta());
    }
    let unavailable = |state: &str, reason: String| ProjectMeta {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        state: state.into(),
        reason,
        ..ProjectMeta::default()
    };
    if site.read_only {
        return json(200, &unavailable(project_state::NOT_PROVIDED, "这套是只看的部署，不提供项目管理".into()));
    }
    let stack = site.stack();
    if !stack.as_ref().is_some_and(|s| s.backend_ok()) {
        return json(200, &unavailable(project_state::BACKEND_DOWN, "后端没在跑：先一键启动".into()));
    }
    match send_backend_json("GET", backend_port_of(stack.as_ref()), "/api/v1/project/meta", "", Duration::from_secs(30)).await {
        Ok((status, body)) if (200..300).contains(&status) => match serde_json::from_str::<ProjectMeta>(&body) {
            Ok(meta) => json(
                200,
                &ProjectMeta { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), state: project_state::OK.into(), reason: String::new(), ..meta },
            ),
            Err(e) => json(200, &unavailable(project_state::ERROR, format!("后端回的必备数据状态解不开：{e}"))),
        },
        Ok((404, body)) if project_meta::backend_message(&body).is_none() => {
            json(200, &unavailable(project_state::BACKEND_TOO_OLD, "这个版本的后端没有项目管理接口（/api/v1/project/meta），先升级后端".into()))
        }
        Ok((status, body)) => json(
            200,
            &unavailable(project_state::ERROR, project_meta::backend_message(&body).unwrap_or_else(|| format!("后端回了 HTTP {status}"))),
        ),
        Err(e) => json(200, &unavailable(project_state::ERROR, format!("问后端失败：{e}"))),
    }
}

/// `GET /v1/project/elements?dbnum=&noun=&q=&start=&limit=`：一个必备数据库在库里的元素一页（ADR-108）。
/// 免令牌模式也要令牌（[`token_even_when_open`]）。HTTP 一律 200，读不到时看 `state` 与 `reason`。
async fn h_project_elements(site: &Site, req: &Request) -> Response {
    let dbnum = match req.query("dbnum").map(str::trim).filter(|v| !v.is_empty()).map(str::parse::<u32>) {
        Some(Ok(dbnum)) if dbnum > 0 => dbnum,
        _ => return err(400, code::BAD_REQUEST, "要给 dbnum（正整数）"),
    };
    let start = match parse_u64(req, "start") {
        Ok(v) => v,
        Err(r) => return r,
    };
    let limit = match parse_u64(req, "limit") {
        Ok(v) => v.map(|l| l.clamp(1, project_meta::MAX_PAGE)),
        Err(r) => return r,
    };
    let text = |key: &str| req.query(key).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let (noun, q) = (text("noun"), text("q"));
    if site.mock {
        let page = project_meta::mock_elements(dbnum, noun.as_deref(), q.as_deref(), start.unwrap_or(0), limit.unwrap_or(project_meta::DEFAULT_PAGE));
        return json(200, &page);
    }
    let unavailable = |state: &str, reason: String| MetaElementPage {
        schema: proto::SCHEMA,
        agent_version: AGENT_VERSION.into(),
        state: state.into(),
        reason,
        dbnum,
        ..MetaElementPage::default()
    };
    if site.read_only {
        return json(200, &unavailable(project_state::NOT_PROVIDED, "这套是只看的部署，不提供项目管理".into()));
    }
    let stack = site.stack();
    if !stack.as_ref().is_some_and(|s| s.backend_ok()) {
        return json(200, &unavailable(project_state::BACKEND_DOWN, "后端没在跑：先一键启动".into()));
    }
    let path = project_meta::elements_path(dbnum, noun.as_deref(), q.as_deref(), start, limit);
    match send_backend_json("GET", backend_port_of(stack.as_ref()), &path, "", Duration::from_secs(30)).await {
        Ok((status, body)) if (200..300).contains(&status) => match serde_json::from_str::<MetaElementPage>(&body) {
            Ok(page) => json(
                200,
                &MetaElementPage { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), state: project_state::OK.into(), reason: String::new(), ..page },
            ),
            Err(e) => json(200, &unavailable(project_state::ERROR, format!("后端回的元素页解不开：{e}"))),
        },
        Ok((404, body)) if project_meta::backend_message(&body).is_none() => {
            json(200, &unavailable(project_state::BACKEND_TOO_OLD, "这个版本的后端没有项目管理接口（/api/v1/project/meta），先升级后端".into()))
        }
        Ok((status, body)) => json(
            200,
            &unavailable(project_state::ERROR, project_meta::backend_message(&body).unwrap_or_else(|| format!("后端回了 HTTP {status}"))),
        ),
        Err(e) => json(200, &unavailable(project_state::ERROR, format!("问后端失败：{e}"))),
    }
}

/// `GET /v1/db-hex?dbnum=&extent=&page=&offset=&length=&reason=&failure_id=&view=`：失败/异常数据库二进制 Hex 排查。
/// 带 `failure_id` 时后端打开那条失败记录：`view` 缺省或 `captured` 给失败时保存的字节，`current` 读那条记录对应的当前文件。
/// 免令牌模式下照旧要令牌（[`token_even_when_open`]）；HTTP 正常包返回 200，读不到看 `state` 与 `reason`。
async fn h_db_hex(site: &Site, req: &Request) -> Response {
    let dbnum = match req.query("dbnum").map(str::trim).filter(|v| !v.is_empty()).map(str::parse::<u32>) {
        Some(Ok(dbnum)) if dbnum > 0 => dbnum,
        _ => return err(400, code::BAD_REQUEST, "要给 dbnum（正整数）"),
    };
    let extent = match parse_u64(req, "extent") {
        Ok(Some(ext)) if ext >= 1 && ext <= u64::from(u16::MAX) => Some(ext as u16),
        Ok(Some(_)) => return err(400, code::BAD_REQUEST, "extent 必须是 1..=65535 的正整数"),
        Ok(None) => None,
        Err(r) => return r,
    };
    let page = match parse_u64(req, "page") {
        Ok(Some(p)) if p <= u64::from(u32::MAX) => Some(p as u32),
        Ok(Some(_)) => return err(400, code::BAD_REQUEST, "page 超出 u32 范围"),
        Ok(None) => None,
        Err(r) => return r,
    };
    let offset = req.query("offset").map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    if let Some(ref raw_off) = offset {
        let valid = if let Some(hex) = raw_off.strip_prefix("0x").or_else(|| raw_off.strip_prefix("0X")) {
            !hex.is_empty() && u64::from_str_radix(hex, 16).is_ok()
        } else {
            raw_off.parse::<u64>().is_ok()
        };
        if !valid {
            return err(400, code::BAD_REQUEST, "offset 格式非法（支持十进制或 0x 十六进制）");
        }
    }
    let length = match parse_u64(req, "length") {
        Ok(Some(l)) => Some(l.clamp(16, 4096)),
        Ok(None) => None,
        Err(r) => return r,
    };
    let reason: Option<String> = req
        .query("reason")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|s| s.chars().take(512).collect());
    let failure_id = match req.query("failure_id").map(str::trim).filter(|v| !v.is_empty()) {
        Some(id) if id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) => Some(id),
        Some(_) => return err(400, code::BAD_REQUEST, "failure_id 只能是 1..=64 个字母、数字或 . _ -"),
        None => None,
    };
    let view = match req.query("view").map(str::trim).filter(|v| !v.is_empty()) {
        Some(v @ ("captured" | "current")) => Some(v),
        Some(_) => return err(400, code::BAD_REQUEST, "view 只能是 captured 或 current"),
        None => None,
    };

    if site.mock {
        let p = page.unwrap_or(47);
        let off = u64::from(p) * 2048;
        let off_hex = format!("0x{off:08x}");
        let mut lines = Vec::new();
        for row in 0..8u64 {
            let line_off = off + row * 16;
            lines.push(serde_json::json!({
                "offset": line_off,
                "offset_hex": format!("{line_off:08x}"),
                "hex": if row == 0 { "ff ff ff ff  ff ff ff ff  ff ff ff ff  ff ff ff ff" } else { "00 00 00 00  00 00 00 00  00 00 00 00  00 00 00 00" },
                "ascii": "................",
            }));
        }
        let mut dump = serde_json::json!({
            "schema": proto::SCHEMA,
            "agent_version": AGENT_VERSION,
            "state": project_state::OK,
            "reason": "",
            "dbnum": dbnum,
            "file_name": format!("ams{dbnum}_0001"),
            "file_path": format!("mock://ams{dbnum}_0001"),
            "file_size": 172032u64,
            "extent": extent.unwrap_or(1),
            "page": p,
            "page_count": 84u64,
            "page_size_words": 512u32,
            "page_size_bytes": 2048u32,
            "page_size_assumed": false,
            "offset": off,
            "offset_hex": off_hex,
            "requested_length": length.unwrap_or(512),
            "actual_length": 128usize,
            "truncated": true,
            "page_type_be": 0xffffffffu32,
            "page_type_hex": "0xffffffff",
            "first_words_be": ["0xffffffff", "0xffffffff", "0xffffffff", "0xffffffff"],
            "slice_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
            "auto_located_from": format!("extent {} page {p}", extent.unwrap_or(1)),
            "error_reason": reason.clone().unwrap_or_else(|| format!("extent {} page {p} is page type 4294967295", extent.unwrap_or(1))),
            "lines": lines,
            "text": format!("=== E3D Binary Hex Diagnostic (mock) ===\ndbnum: {dbnum} | extent: {} | page: {p}\n{off_hex}  ff ff ff ff  ...", extent.unwrap_or(1)),
        });
        let captured = failure_id.is_some() && view != Some("current");
        dump["source"] = serde_json::json!(if captured { "captured" } else { "current" });
        if let Some(id) = failure_id {
            dump["failure_id"] = serde_json::json!(id);
        }
        if captured {
            dump["captured_at"] = serde_json::json!(timefmt::now_iso());
            dump["truncated"] = serde_json::json!(false);
        }
        return json(200, &dump);
    }

    let unavailable = |state_str: &str, msg: String| {
        serde_json::json!({
            "schema": proto::SCHEMA,
            "agent_version": AGENT_VERSION,
            "state": state_str,
            "reason": msg,
            "dbnum": dbnum,
        })
    };
    if site.read_only {
        return json(200, &unavailable(project_state::NOT_PROVIDED, "这套是只看的部署，不提供二进制排查".into()));
    }
    let stack = site.stack();
    if !stack.as_ref().is_some_and(|s| s.backend_ok()) {
        return json(200, &unavailable(project_state::BACKEND_DOWN, "后端没在跑：先一键启动".into()));
    }

    let mut pairs = vec![format!("dbnum={dbnum}")];
    if let Some(ext) = extent {
        pairs.push(format!("extent={ext}"));
    }
    if let Some(p) = page {
        pairs.push(format!("page={p}"));
    }
    if let Some(ref off) = offset {
        pairs.push(format!("offset={}", project_meta::encode_query_value(off)));
    }
    if let Some(l) = length {
        pairs.push(format!("length={l}"));
    }
    if let Some(ref r) = reason {
        pairs.push(format!("reason={}", project_meta::encode_query_value(r)));
    }
    if let Some(id) = failure_id {
        pairs.push(format!("failure_id={id}"));
    }
    if let Some(v) = view {
        pairs.push(format!("view={v}"));
    }
    let path = format!("/api/v1/db-hex?{}", pairs.join("&"));
    match send_backend_json("GET", backend_port_of(stack.as_ref()), &path, "", Duration::from_secs(15)).await {
        Ok((status, body)) if (200..300).contains(&status) => match serde_json::from_str::<serde_json::Value>(&body) {
            Ok(serde_json::Value::Object(mut obj)) => {
                obj.insert("schema".into(), serde_json::json!(proto::SCHEMA));
                obj.insert("agent_version".into(), serde_json::json!(AGENT_VERSION));
                obj.insert("state".into(), serde_json::json!(project_state::OK));
                obj.insert("reason".into(), serde_json::json!(""));
                json(200, &serde_json::Value::Object(obj))
            }
            _ => json(200, &unavailable(project_state::ERROR, "后端返回的二进制排查结果格式无法解析".into())),
        },
        Ok((404, body)) if project_meta::backend_message(&body).is_none() => {
            json(200, &unavailable(project_state::BACKEND_TOO_OLD, "这个版本的后端没有二进制 Hex 排查接口（/api/v1/db-hex），先升级后端".into()))
        }
        Ok((status, body)) => json(
            200,
            &unavailable(project_state::ERROR, project_meta::backend_message(&body).unwrap_or_else(|| format!("后端回了 HTTP {status}"))),
        ),
        Err(e) => json(200, &unavailable(project_state::ERROR, format!("问后端失败：{e}"))),
    }
}

/// `GET /v1/name-diff?dbnum=&a=&b=&from=&refno=&category=&unchanged=&rows=&limit=&cursor=`：名称口径的结果
/// （gen-model ADR-098，网页「增量任务」页的「按名称」一档）。只读、进页才读：查询串校验后转给后端
/// `GET /api/v1/name-diff`，应答原样放进 `report`，不缓存、不进状态轮询。参数不对回 400；其余 HTTP 一律 200，
/// 读不到时看 `state` 与 `reason`（后端给了错误码的另带在 `code` 里）。
async fn h_name_diff(site: &Site, req: &Request, increment: bool) -> Response {
    use crate::name_diff;
    let path = if increment {
        name_diff::increment_path(|key| req.query(key))
    } else {
        name_diff::backend_path(|key| req.query(key))
    };
    let path = match path {
        Ok(path) => path,
        Err(why) => return err(400, code::BAD_REQUEST, why),
    };
    if site.mock {
        if increment {
            return json(
                200,
                &name_diff::mock_increment(AGENT_VERSION, |key| req.query(key)),
            );
        }
        return json(200, &name_diff::mock_view(AGENT_VERSION));
    }
    let unavailable = |state: &str, reason: String, code: String| name_diff::unavailable(AGENT_VERSION, state, reason, code);
    let stack = site.stack();
    if !stack.as_ref().is_some_and(|s| s.backend_ok()) {
        return json(200, &unavailable(project_state::BACKEND_DOWN, "后端没在跑：先一键启动".into(), String::new()));
    }
    match send_backend_json("GET", backend_port_of(stack.as_ref()), &path, "", Duration::from_secs(name_diff::BACKEND_TIMEOUT_SECS)).await {
        Ok((status, body)) if (200..300).contains(&status) => match serde_json::from_str::<serde_json::Value>(&body) {
            Ok(report) => json(200, &name_diff::ok(AGENT_VERSION, report)),
            Err(e) => json(200, &unavailable(project_state::ERROR, format!("后端回的名称口径结果解不开：{e}"), String::new())),
        },
        Ok((404, body)) if project_meta::backend_message(&body).is_none() => json(
            200,
            &unavailable(
                project_state::BACKEND_TOO_OLD,
                if increment {
                    "后端不支持增量筛选，请先升级模型服务"
                } else {
                    "这个版本的后端没有名称口径接口（/api/v1/name-diff），先升级后端"
                }
                .into(),
                String::new(),
            ),
        ),
        Ok((status, body)) => json(
            200,
            &unavailable(
                project_state::ERROR,
                project_meta::backend_message(&body).unwrap_or_else(|| format!("后端回了 HTTP {status}")),
                name_diff::backend_code(&body),
            ),
        ),
        Err(e) => json(200, &unavailable(project_state::ERROR, format!("问后端失败：{e}"), String::new())),
    }
}

const RESOURCE_UNSUPPORTED: &str = "当前站点不支持资源设置，请更新 Windows 代理及配套启动脚本";

fn resource_capable(site: &Site) -> bool {
    !site.read_only && (site.mock || crate::resources::supported(&site.root))
}

fn resource_count(req: &Request) -> Result<Option<u32>, Response> {
    match req.query("simultaneous_sites") {
        None => Ok(None),
        Some(n) => n.parse::<u32>().ok().filter(|&v| v > 0).map(Some)
            .ok_or_else(|| err(400, code::BAD_REQUEST, "同时运行站点数应为正整数")),
    }
}

struct AdviceInput {
    metrics: Option<crate::backend::Metrics>,
    registered: u32,
    count: u32,
    host: Option<String>,
    existing: bool,
}

impl AdviceInput {
    fn compute(self, root: &std::path::Path, new: bool) -> (proto::ResourceSettings, proto::ResourceAdvice) {
        let (settings, policy) = stackcfg::site_resources(root, new, self.host.as_deref());
        let advice = crate::resources::recommend(self.metrics.as_ref(), self.registered, self.count, self.existing, policy);
        (settings, advice)
    }
}

fn advice_input(sh: &Shared, site: &Site, req: &Request, new: bool, count: Option<u32>) -> Option<AdviceInput> {
    if !resource_capable(site) { return None; }
    let registered = read(&sh.others).len() as u32 + u32::from(sh.default_site().stack().is_some_and(|s| !s.first_run));
    let snap = read(&site.snap);
    let existing = !new && snap.stack.as_ref().is_some_and(|s| !s.first_run);
    let count = count.unwrap_or_else(|| (registered + u32::from(!existing)).max(1));
    let metrics = snap.sample_health(Instant::now()).filter(|h| h.age_ms <= 15_000 && h.consecutive_failures == 0)
        .and_then(|_| snap.metrics.clone());
    Some(AdviceInput { metrics, registered, count, existing, host:req.query("database_host").map(str::to_owned) })
}

async fn h_config(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let count = match resource_count(req) { Ok(n) => n, Err(e) => return e };
    let input = advice_input(sh, site, req, false, count);
    let s = sh.clone();
    let st = site.clone();
    match tokio::task::spawn_blocking(move || {
        let stack = st.stack();
        let path = if st.mock { s.cfg.run_dir().join("（mock 不读 stack.toml）") } else { site_paths::stack_toml(&st.root) };
        let mut cfg = stackcfg::summary(&path, &st.root, stack.as_ref(), &s.cfg.browse_roots, AGENT_VERSION);
        // 和写工程参数时用的是同一个判断：这里说锁了，换工程名的请求就会被拒绝
        cfg.project_name_locked = project_name_locked(&s, &st);
        if !cfg!(windows) || st.read_only || st.mock { cfg.history_archive_enabled = None; }
        if let Some(input) = input {
            let (settings, advice) = input.compute(&st.root, false);
            cfg.resources = Some(settings);
            cfg.resource_advice = Some(advice);
        } else {
            cfg.resources = None;
        }
        cfg
    })
    .await
    {
        Ok(cfg) => json(200, &cfg),
        Err(e) => err(500, code::INTERNAL, format!("读取配置失败：{e}")),
    }
}

/// `PUT /v1/config/services`：写服务设置（四个端口等）。原有的拒绝一条不变，先后也不变；
/// 多出来的一条排在动笔之前：新端口撞上别的站点的服务端口回 `409 site_port_conflict`（[`check_site_change`]，规范 042）。
async fn h_config_services(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let u: stackcfg::ServicesPortUpdate = match parse_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if u.resources.is_some() && !resource_capable(site) {
        return err(501, code::NOT_SUPPORTED, RESOURCE_UNSUPPORTED);
    }
    // 先拿机器级的锁，再拿这个站点的提交锁：从对照别的站点到写完，别的站点改不了端口，也没有新建被收下
    let _changing = sh.sites_change.lock().await;
    let _g = site.submit.lock().await;
    if let Some(id) = site.active_job_id() {
        sh.audit(req, "config.services", serde_json::Value::Null, None, None, "busy");
        return busy(id);
    }
    let stack = site.stack();
    if stack.as_ref().is_none_or(|s| s.any_running()) {
        let msg = if stack.is_none() {
            "代理刚起，还没采到第一份服务状态：暂时不能修改服务端口"
        } else {
            "有服务在运行：先全部停止，才能修改服务端口"
        };
        sh.audit(req, "config.services", serde_json::Value::Null, None, None, "services_running");
        return err(409, code::SERVICES_RUNNING, msg);
    }
    let toml_path = site_paths::stack_toml(&site.root);
    let agent_port = sh.listen_addr().port();
    // 不用读盘就能查的（端口是 0、四个里有重复、撞了代理的端口，主机、用户这些的写法）照旧回 400，排在对照别的站点之前
    if let Err(msg) = stackcfg::check_services_update(&u, Some(agent_port)) {
        sh.audit(req, "config.services", serde_json::Value::Null, None, None, "bad_request");
        return err(400, code::BAD_REQUEST, msg);
    }
    let ports = [u.database, u.backend, u.rs_server, u.frontend];
    let (s, me) = (sh.clone(), site.clone());
    match tokio::task::spawn_blocking(move || check_site_change(&s, &me, &SiteChange::Ports(ports))).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            let (status, c) = site_refusal(&e);
            sh.audit(req, "config.services", serde_json::json!({ "database": ports[0], "backend": ports[1], "rs_server": ports[2], "frontend": ports[3] }), None, None, c);
            return err(status, c, change_refusal_message(&e));
        }
        Err(e) => return err(500, code::INTERNAL, format!("对照别的站点时出了异常：{e}")),
    }
    let u_c = u.clone();
    let res = tokio::task::spawn_blocking(move || stackcfg::update_services_toml_with_agent_port(&toml_path, &u_c, Some(agent_port))).await;
    match res {
        Ok(Ok(())) => {
            sh.audit(
                req,
                "config.services",
                serde_json::json!({
                    "database": u.database,
                    "backend": u.backend,
                    "rs_server": u.rs_server,
                    "frontend": u.frontend,
                    "loopback_only": u.loopback_only,
                    "database_host": u.database_host,
                    "database_user": u.database_user,
                    "database_password_updated": u.database_password.as_deref().is_some_and(|p| !p.is_empty()),
                    "rs_plat_url": u.rs_plat_url,
                    "rs_plat_ukey_updated": u.rs_plat_ukey.as_deref().is_some_and(|p| !p.is_empty()),
                    "rs_puhua_database_ip": u.rs_puhua_database_ip,
                    "rs_puhua_database_port": u.rs_puhua_database_port,
                    "rs_puhua_database_user": u.rs_puhua_database_user,
                    "rs_puhua_database_password_updated": u.rs_puhua_database_password.as_deref().is_some_and(|p| !p.is_empty()),
                    "rs_mysql_ip": u.rs_mysql_ip,
                    "rs_mysql_port": u.rs_mysql_port,
                    "rs_mysql_user": u.rs_mysql_user,
                    "rs_mysql_password_updated": u.rs_mysql_password.as_deref().is_some_and(|p| !p.is_empty()),
                    "room_enabled": u.room_enabled,
                    "room_key_words": u.room_key_words,
                }),
                None,
                None,
                "ok",
            );
            site.backend_send(BackendCommand::RefreshNow);
            json(200, &OkResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true })
        }
        Ok(Err(msg)) => {
            sh.audit(req, "config.services", serde_json::Value::Null, None, None, "bad_request");
            err(400, code::BAD_REQUEST, msg)
        }
        Err(e) => err(500, code::INTERNAL, format!("保存端口配置失败：{e}")),
    }
}

async fn push_rooms_rule_to_backend(backend_port: u16, checked: &stackcfg::CheckedRoomsRule) -> Result<(bool, String), (u16, &'static str, &'static str, String)> {
    let mut payload = serde_json::Map::new();
    if let Some(on) = checked.enabled {
        payload.insert("enabled".into(), serde_json::Value::Bool(on));
    }
    if let Some(words) = &checked.key_words {
        payload.insert("key_words".into(), serde_json::json!(words));
    }
    if let Some(noun) = &checked.room_noun {
        payload.insert("room_noun".into(), serde_json::Value::String(noun.clone()));
    }
    if let Some(depth) = checked.panel_depth {
        payload.insert("panel_depth".into(), serde_json::json!(depth));
    }
    if let Some(extract) = &checked.extract_rule {
        payload.insert("extract_rule".into(), serde_json::Value::String(extract.clone()));
    }
    if let Some(rule) = &checked.name_rule {
        payload.insert("name_rule".into(), serde_json::Value::String(rule.clone()));
    }
    let body_str = serde_json::Value::Object(payload).to_string();
    match send_backend_json("PUT", backend_port, "/api/v1/rooms/rule", &body_str, Duration::from_secs(10)).await {
        Ok((status, _)) if (200..300).contains(&status) => Ok((true, "房间规则已保存并热更新到后端；点击「重新初始化房间模型」按新规则重建".into())),
        Ok((404, _)) => Ok((false, "房间规则已写入配置；当前后端版本较旧，不支持热更新，需重启后端后生效".into())),
        Ok((status, body)) => {
            let msg = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("message").or_else(|| v.get("error")).and_then(|x| x.as_str()).map(str::to_string))
                .unwrap_or_else(|| format!("后端拒绝了房间规则更新（HTTP {status}）"));
            let out_status = if status == 400 { 400 } else { 409 };
            let c = if status == 400 { code::BAD_REQUEST } else { code::REJECTED };
            Err((out_status, c, "backend_rejected", msg))
        }
        Err(e) => Err((502, code::INTERNAL, "backend_error", format!("通知运行中后端更新房间规则失败：{e}"))),
    }
}

/// `PUT /v1/config/rooms`：单独修改房间开关与认定规则，**不要求停止服务或重新部署**。
/// 1) 校验输入；2) 若后端正在运行，先热推送到 `PUT /api/v1/rooms/rule`（校验正则并即时更新内存规则）；
/// 3) 写入 `stack.toml`（`[backend.config_set]`）与 `work/backend/DbOption.toml`；
/// 4) 刷新状态快照。改完后用户在面板点「重新初始化房间模型」即可按新规则重建。
async fn h_config_rooms(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let u: stackcfg::RoomsRuleUpdate = match parse_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let checked = match stackcfg::check_rooms_rule_update(&u) {
        Ok(c) => c,
        Err(msg) => {
            sh.audit(req, "config.rooms", serde_json::Value::Null, None, None, "bad_request");
            return err(400, code::BAD_REQUEST, msg);
        }
    };
    let _g = site.submit.lock().await;
    if let Some(id) = site.active_job_id() {
        sh.audit(req, "config.rooms", serde_json::Value::Null, None, None, "busy");
        return busy(id);
    }

    let mut applied_live = false;
    let note: String;
    let stack = site.stack();
    let backend_running = stack.as_ref().is_some_and(|s| s.backend_ok());
    let backend_port = stack
        .as_ref()
        .and_then(|s| s.services.iter().find(|svc| svc.svc == SvcName::Backend).map(|svc| svc.port))
        .filter(|&p| p > 0)
        .unwrap_or(8022);

    if site.mock {
        applied_live = backend_running;
        note = if applied_live {
            "房间规则已保存并同步到运行中的后端；点击「重新初始化房间模型」使其生效".into()
        } else {
            "房间规则已保存；后端启动后生效".into()
        };
    } else {
        if backend_running {
            match push_rooms_rule_to_backend(backend_port, &checked).await {
                Ok((live, msg)) => {
                    applied_live = live;
                    note = msg;
                }
                Err((out_status, c, audit_tag, msg)) => {
                    sh.audit(req, "config.rooms", serde_json::Value::Null, None, None, audit_tag);
                    return err(out_status, c, msg);
                }
            }
        } else {
            note = "房间规则已保存并同步到后端配置；后端下次启动时生效".into();
        }

        let toml_path = site_paths::stack_toml(&site.root);
        let checked_c = checked.clone();
        match tokio::task::spawn_blocking(move || stackcfg::update_rooms_toml(&toml_path, &checked_c)).await {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => {
                sh.audit(req, "config.rooms", serde_json::Value::Null, None, None, "bad_request");
                return err(400, code::BAD_REQUEST, msg);
            }
            Err(e) => return err(500, code::INTERNAL, format!("保存房间规则失败：{e}")),
        }
    }

    sh.audit(
        req,
        "config.rooms",
        serde_json::json!({
            "enabled": checked.enabled,
            "key_words": checked.key_words,
            "room_noun": checked.room_noun,
            "panel_depth": checked.panel_depth,
            "extract_rule": checked.extract_rule,
            "name_rule": checked.name_rule,
            "applied_live": applied_live,
        }),
        None,
        None,
        "ok",
    );
    site.backend_send(BackendCommand::RefreshNow);
    json(
        200,
        &serde_json::json!({
            "schema": proto::SCHEMA,
            "agent_version": AGENT_VERSION,
            "ok": true,
            "applied_live": applied_live,
            "message": note,
        }),
    )
}

fn collect_protect_ports(toml_path: &Path) -> Vec<u16> {
    let mut protect = crate::config::stack_protect_ports(toml_path);
    let def_path = toml_path.with_file_name("stack.default.toml");
    if def_path.is_file() {
        for p in crate::config::stack_protect_ports(&def_path) {
            if !protect.contains(&p) {
                protect.push(p);
            }
        }
    }
    protect
}

fn check_apply_site_constraints(
    sh: &Shared,
    site: &Site,
    prepared: &config_apply::PreparedApply,
) -> Result<(), sites::SiteError> {
    if prepared.ports_changed {
        check_site_change(sh, site, &SiteChange::Ports(prepared.effective_ports))?;
    }
    if let Some(ref proj) = prepared.merged_project {
        check_site_change(sh, site, &SiteChange::Project { name: proj.name.clone(), code: proj.code.clone() })?;
    }
    Ok(())
}

/// `POST /v1/config/apply`：按变更影响面分析并热更新配置，仅重启受影响且正在运行的服务。
async fn h_config_apply(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    if site.read_only {
        sh.audit(req, "config.apply", serde_json::Value::Null, None, None, "not_supported");
        return err(501, code::NOT_SUPPORTED, "这套是只看的部署：代理不起停、不改配置、不生成模型");
    }
    let body: proto::ConfigApplyRequest = match parse_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let agent_port = sh.listen_addr().port();
    let toml_path = site_paths::stack_toml(&site.root);
    if body.history_archive_enabled.is_some() && (!cfg!(windows) || site.mock) {
        return err(501, code::NOT_SUPPORTED, "此站点不支持切换历史归档");
    }

    if let Some(resources) = &body.resources {
        if !resource_capable(site) { return err(501, code::NOT_SUPPORTED, RESOURCE_UNSUPPORTED); }
        if let Err(msg) = crate::resources::check(resources) { return err(400, code::BAD_REQUEST, msg); }
    }
    if body.dry_run {
        let _changing = sh.sites_change.lock().await;
        let stack = site.stack();
        if !site.mock && stack.is_none() {
            return err(409, code::SERVICES_RUNNING, "代理刚起，还没采到第一份服务状态：暂时不能应用配置");
        }
        let (s, me, tp, body_c, stack_c) = (sh.clone(), site.clone(), toml_path.clone(), body.clone(), stack.clone());
        let planned = tokio::task::spawn_blocking(move || {
            let summary_path = if me.mock { s.cfg.run_dir().join("（mock 不读 stack.toml）") } else { tp.clone() };
            let mut current = stackcfg::summary(&summary_path, &me.root, stack_c.as_ref(), &s.cfg.browse_roots, AGENT_VERSION);
            if let Some(values) = &body_c.resources {
                let (settings, policy) = stackcfg::site_resources(&me.root, false, body_c.database_host.as_deref());
                stackcfg::check_policy(values, policy).map_err(|msg| (400u16, code::BAD_REQUEST, msg))?;
                current.resources = Some(settings);
            }
            let protect = collect_protect_ports(&tp);
            let has_toml = tp.is_file();
            let prep = config_apply::plan_config_apply(&current, stack_c.as_ref(), &body_c, Some(agent_port), &[], has_toml)
                .map_err(|msg| (400u16, code::BAD_REQUEST, msg))?;
            if prep.history_archive_enabled == Some(true) {
                stackcfg::check_archive_enable(&me.root, &s.cfg.root).map_err(|msg| (400u16, code::BAD_REQUEST, msg))?;
            }
            check_apply_site_constraints(&s, &me, &prep).map_err(|e| {
                let (st, c) = site_refusal(&e);
                (st, c, change_refusal_message(&e))
            })?;
            config_apply::check_protect_ports(prep.effective_ports, &protect)
                .map_err(|msg| (400u16, code::BAD_REQUEST, msg))?;
            Ok::<_, (u16, &'static str, String)>(prep)
        })
        .await;
        return match planned {
            Ok(Ok(prep)) => json(200, &config_apply::dry_run_response(AGENT_VERSION, prep.plan)),
            Ok(Err((st, c, msg))) => err(st, c, msg),
            Err(e) => err(500, code::INTERNAL, format!("预检配置变更失败：{e}")),
        };
    }

    let _changing = sh.sites_change.lock().await;
    let _g = site.submit.lock().await;
    if let Some(id) = site.active_job_id() {
        sh.audit(req, "config.apply", serde_json::Value::Null, None, Some(body.confirm), "busy");
        return busy(id);
    }

    let stack = site.stack();
    if !site.mock && stack.is_none() {
        sh.audit(req, "config.apply", serde_json::Value::Null, None, Some(body.confirm), "services_running");
        return err(409, code::SERVICES_RUNNING, "代理刚起，还没采到第一份服务状态：暂时不能应用配置");
    }
    let (s, me, tp, body_c, stack_c) = (sh.clone(), site.clone(), toml_path.clone(), body.clone(), stack.clone());
    let prepared = match tokio::task::spawn_blocking(move || {
        let summary_path = if me.mock { s.cfg.run_dir().join("（mock 不读 stack.toml）") } else { tp.clone() };
        let mut current = stackcfg::summary(&summary_path, &me.root, stack_c.as_ref(), &s.cfg.browse_roots, AGENT_VERSION);
        if let Some(values) = &body_c.resources {
            let (settings, policy) = stackcfg::site_resources(&me.root, false, body_c.database_host.as_deref());
            stackcfg::check_policy(values, policy).map_err(|msg| (400u16, code::BAD_REQUEST, msg))?;
            current.resources = Some(settings);
        }
        let protect = collect_protect_ports(&tp);
        let has_toml = tp.is_file();
        let prep = config_apply::plan_config_apply(&current, stack_c.as_ref(), &body_c, Some(agent_port), &[], has_toml)
            .map_err(|msg| (400u16, code::BAD_REQUEST, msg))?;
        if prep.history_archive_enabled == Some(true) {
            stackcfg::check_archive_enable(&me.root, &s.cfg.root).map_err(|msg| (400u16, code::BAD_REQUEST, msg))?;
        }
        check_apply_site_constraints(&s, &me, &prep).map_err(|e| {
            let (st, c) = site_refusal(&e);
            (st, c, change_refusal_message(&e))
        })?;
        config_apply::check_protect_ports(prep.effective_ports, &protect)
            .map_err(|msg| (400u16, code::BAD_REQUEST, msg))?;
        Ok::<_, (u16, &'static str, String)>(prep)
    })
    .await
    {
        Ok(Ok(prep)) => prep,
        Ok(Err((st, c, msg))) => {
            sh.audit(req, "config.apply", serde_json::Value::Null, None, Some(body.confirm), c);
            return err(st, c, msg);
        }
        Err(e) => return err(500, code::INTERNAL, format!("规划配置变更失败：{e}")),
    };

    let note_str: String = body.note.chars().take(500).collect();
    let changed_keys: Vec<String> = prepared.plan.changed_fields.iter().map(|f| f.key.clone()).collect();
    let audit_args = serde_json::json!({
        "changed_keys": changed_keys,
        "restart_services": prepared.plan.restart_services,
        "rooms_hot_update": prepared.plan.rooms_hot_update,
        "force": body.force,
        "note": note_str,
    });

    if prepared.plan.changed_fields.is_empty() {
        sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), "no_change");
        return json(
            200,
            &proto::ConfigApplyResponse {
                schema: proto::SCHEMA,
                agent_version: AGENT_VERSION.into(),
                ok: true,
                mode: proto::ConfigApplyMode::NoChange,
                dry_run: false,
                message: prepared.plan.summary.clone(),
                plan: prepared.plan,
                rooms_applied_live: false,
                job_id: None,
                job: None,
            },
        );
    }

    if prepared.plan.needs_confirm && !body.confirm {
        sh.audit(req, "config.apply", audit_args, None, Some(false), "confirm_required");
        return err(
            409,
            code::CONFIRM_REQUIRED,
            format!("{}，请确认后再应用", prepared.plan.summary),
        );
    }

    if prepared.plan.restart_services.is_empty() {
        let mut rooms_applied_live = false;
        let mut message = prepared.plan.summary.clone();
        if prepared.plan.rooms_hot_update {
            if site.mock {
                rooms_applied_live = true;
                message = "房间规则已保存并同步到运行中的后端；点击「重新初始化房间模型」使其生效".into();
            } else if let Some(ref checked_rooms) = prepared.checked_rooms {
                let backend_port = stack
                    .as_ref()
                    .and_then(|st| st.services.iter().find(|svc| svc.svc == SvcName::Backend).map(|svc| svc.port))
                    .filter(|&p| p > 0)
                    .unwrap_or(8022);
                match push_rooms_rule_to_backend(backend_port, checked_rooms).await {
                    Ok((live, msg)) => {
                        rooms_applied_live = live;
                        message = msg;
                    }
                    Err((out_status, c, audit_tag, msg)) => {
                        sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), audit_tag);
                        return err(out_status, c, msg);
                    }
                }
            }
        }

        if site.mock {
            if let Some(proj) = prepared.merged_project.clone() {
                let new = NewJob {
                    kind: JobKindName::Configure,
                    args: JobArgs { project: Some(proj.clone()), ..Default::default() },
                    label: "热更新设置（保存工程参数）".into(),
                    by: Some(audit::clean_client(req.header(proto::HEADER_CLIENT))).filter(|c| !c.is_empty()).unwrap_or_else(|| "（没带 X-Client）".into()),
                    from: req.peer.ip().to_string(),
                    confirm: body.confirm,
                    note: body.note.chars().take(500).collect(),
                    chain: vec![BackendCommand::Configure(proj)],
                };
                let s = site.clone();
                let (id, first) = match tokio::task::spawn_blocking(move || {
                    let mut table = lock(&s.jobs);
                    table.active_id().map(Err).unwrap_or_else(|| Ok(table.create(new)))
                })
                .await
                {
                    Ok(Ok(v)) => v,
                    Ok(Err(b)) => {
                        sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), "busy");
                        return busy(b);
                    }
                    Err(e) => return err(500, code::INTERNAL, format!("建任务异常：{e}")),
                };
                site.backend_send(first);
                sh.audit(req, "config.apply", audit_args, Some(id), Some(body.confirm), "accepted");
                sh.publish(site);
                let info = lock(&site.jobs).get(id).cloned().unwrap_or_default();
                return json(
                    202,
                    &proto::ConfigApplyResponse {
                        schema: proto::SCHEMA,
                        agent_version: AGENT_VERSION.into(),
                        ok: true,
                        mode: config_apply::apply_mode_for_plan(&prepared.plan),
                        dry_run: false,
                        plan: prepared.plan,
                        rooms_applied_live,
                        job_id: Some(id),
                        job: Some(with_progress(info, stack.as_ref())),
                        message,
                    },
                );
            }
            sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), "ok");
            site.backend_send(BackendCommand::RefreshNow);
            return json(
                200,
                &proto::ConfigApplyResponse {
                    schema: proto::SCHEMA,
                    agent_version: AGENT_VERSION.into(),
                    ok: true,
                    mode: config_apply::apply_mode_for_plan(&prepared.plan),
                    dry_run: false,
                    plan: prepared.plan,
                    rooms_applied_live,
                    job_id: None,
                    job: None,
                    message,
                },
            );
        }

        let (root_c, tp_c, prep_c) = (site.root.clone(), toml_path.clone(), prepared.clone());
        match tokio::task::spawn_blocking(move || config_apply::apply_config_files(&root_c, &tp_c, &prep_c, Some(agent_port))).await {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => {
                sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), "bad_request");
                return err(400, code::BAD_REQUEST, msg);
            }
            Err(e) => return err(500, code::INTERNAL, format!("写入配置失败：{e}")),
        }
        sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), "ok");
        site.backend_send(BackendCommand::RefreshNow);
        return json(
            200,
            &proto::ConfigApplyResponse {
                schema: proto::SCHEMA,
                agent_version: AGENT_VERSION.into(),
                ok: true,
                mode: config_apply::apply_mode_for_plan(&prepared.plan),
                dry_run: false,
                plan: prepared.plan,
                rooms_applied_live,
                job_id: None,
                job: None,
                message,
            },
        );
    }

    if !site.can_stop_single {
        sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), "not_supported");
        return err(501, code::NOT_SUPPORTED, "当前运行后端不支持单服务重启");
    }

    let restart_titles: Vec<&str> = prepared.plan.restart_services.iter().map(|s| s.title()).collect();
    let label = format!("热更新设置（重启 {}）", restart_titles.join("、"));
    let by = Some(audit::clean_client(req.header(proto::HEADER_CLIENT)))
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "（没带 X-Client）".into());
    let from = req.peer.ip().to_string();

    if site.mock {
        let mut chain = Vec::new();
        if let Some(proj) = prepared.merged_project.clone() {
            chain.push(BackendCommand::Configure(proj));
        }
        for &svc in &prepared.plan.restart_services {
            chain.push(BackendCommand::RestartService(svc));
        }
        let first_svc = (prepared.plan.restart_services.len() == 1).then(|| prepared.plan.restart_services[0]);
        let new = NewJob {
            kind: JobKindName::Configure,
            args: JobArgs { service: first_svc, force: Some(body.force), project: prepared.merged_project.clone(), ..Default::default() },
            label: label.clone(),
            by,
            from,
            confirm: body.confirm,
            note: note_str,
            chain,
        };
        let s = site.clone();
        let (id, first) = match tokio::task::spawn_blocking(move || {
            let mut table = lock(&s.jobs);
            table.active_id().map(Err).unwrap_or_else(|| Ok(table.create(new)))
        })
        .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(b)) => {
                sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), "busy");
                return busy(b);
            }
            Err(e) => return err(500, code::INTERNAL, format!("建任务异常：{e}")),
        };
        site.backend_send(first);
        sh.audit(req, "config.apply", audit_args.clone(), Some(id), Some(body.confirm), "accepted");
        sh.agent_log(LogLevel::Info, format!("{}任务 {id}（{label}）收下：来自 {}", site.tag(), req.peer.ip()));
        sh.publish(site);
        let info = lock(&site.jobs).get(id).cloned().unwrap_or_default();
        let rooms_applied_live = prepared.plan.rooms_hot_update;
        return json(
            202,
            &proto::ConfigApplyResponse {
                schema: proto::SCHEMA,
                agent_version: AGENT_VERSION.into(),
                ok: true,
                mode: proto::ConfigApplyMode::SelectiveRestart,
                dry_run: false,
                message: prepared.plan.summary.clone(),
                plan: prepared.plan,
                rooms_applied_live,
                job_id: Some(id),
                job: Some(with_progress(info, stack.as_ref())),
            },
        );
    }

    let mut rooms_applied_live = false;
    let mut rooms_live_msg: Option<String> = None;
    if prepared.plan.rooms_hot_update {
        if let Some(ref checked_rooms) = prepared.checked_rooms {
            let backend_port = stack
                .as_ref()
                .and_then(|st| st.services.iter().find(|svc| svc.svc == SvcName::Backend).map(|svc| svc.port))
                .filter(|&p| p > 0)
                .unwrap_or(8022);
            match push_rooms_rule_to_backend(backend_port, checked_rooms).await {
                Ok((live, msg)) => {
                    rooms_applied_live = live;
                    rooms_live_msg = Some(msg);
                }
                Err((out_status, c, audit_tag, msg)) => {
                    sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), audit_tag);
                    return err(out_status, c, msg);
                }
            }
        }
    }

    let first_svc = (prepared.plan.restart_services.len() == 1).then(|| prepared.plan.restart_services[0]);
    let new = NewJob {
        kind: JobKindName::Configure,
        args: JobArgs { service: first_svc, force: Some(body.force), project: prepared.merged_project.clone(), ..Default::default() },
        label: label.clone(),
        by,
        from,
        confirm: body.confirm,
        note: note_str,
        chain: Vec::new(),
    };
    let s = site.clone();
    let job_id = match tokio::task::spawn_blocking(move || {
        let mut table = lock(&s.jobs);
        table.active_id().map(Err).unwrap_or_else(|| Ok(table.create_local(new)))
    })
    .await
    {
        Ok(Ok(id)) => id,
        Ok(Err(b)) => {
            sh.audit(req, "config.apply", audit_args, None, Some(body.confirm), "busy");
            return busy(b);
        }
        Err(e) => return err(500, code::INTERNAL, format!("建任务异常：{e}")),
    };

    *lock(&site.pending_ports) = Some(prepared.effective_ports);

    sh.audit(req, "config.apply", audit_args, Some(job_id), Some(body.confirm), "accepted");
    sh.agent_log(LogLevel::Info, format!("{}任务 {job_id}（{label}）收下：来自 {}", site.tag(), req.peer.ip()));
    sh.publish(site);
    let info = lock(&site.jobs).get(job_id).cloned().unwrap_or_default();

    let (sh_bg, site_bg, prep_bg, tp_bg) = (sh.clone(), site.clone(), prepared.clone(), toml_path);
    let force_bg = body.force;
    let done_msg = format!("配置已生效，仅重启：{}", restart_titles.join("、"));
    tokio::spawn(async move {
        struct PendingPortsGuard(Arc<Site>);
        impl Drop for PendingPortsGuard {
            fn drop(&mut self) {
                *lock(&self.0.pending_ports) = None;
            }
        }
        let _ports_guard = PendingPortsGuard(site_bg.clone());

        let (sh_run, site_run, prep_run) = (sh_bg.clone(), site_bg.clone(), prep_bg.clone());
        let res = tokio::task::spawn_blocking(move || {
            let root = site_run.root.clone();
            config_apply::execute_selective_restart(
                &root,
                &tp_bg,
                &prep_run,
                Some(agent_port),
                force_bg,
                |line| {
                    sh_run.push_job_line(&site_run, line);
                    sh_run.agent_log(LogLevel::guess(line), line);
                },
                |done, total, step| {
                    lock(&site_run.jobs).set_progress(job_id, done, total, step.to_string());
                    sh_run.publish(&site_run);
                },
            )
        })
        .await;
        match res {
            Ok(Ok(())) => {
                let final_msg = match rooms_live_msg {
                    Some(ref msg) => {
                        sh_bg.push_job_line(&site_bg, msg);
                        format!("{done_msg}；{msg}")
                    }
                    None => done_msg,
                };
                lock(&site_bg.jobs).finish_local(job_id, 0, final_msg, None);
                sh_bg.audit_local(
                    &site_bg,
                    "config.apply",
                    serde_json::json!({ "restart_services": prep_bg.plan.restart_services, "rooms_applied_live": rooms_applied_live }),
                    Some(job_id),
                    "ok",
                );
            }
            Ok(Err(e)) => {
                match e.downcast_ref::<svc_upgrade::BackendBusy>() {
                    Some(b) => lock(&site_bg.jobs).finish_local_busy(job_id, b.reasons.clone(), format!("{e}")),
                    None => lock(&site_bg.jobs).finish_local(job_id, 1, format!("{e}"), None),
                }
                sh_bg.audit_local(&site_bg, "config.apply", serde_json::json!({ "error": format!("{e}") }), Some(job_id), "failed");
            }
            Err(e) => {
                lock(&site_bg.jobs).finish_local(job_id, 2, format!("热更新重启任务异常：{e}"), None);
                sh_bg.audit_local(&site_bg, "config.apply", serde_json::json!({ "error": format!("{e}") }), Some(job_id), "failed");
            }
        }
        site_bg.backend_send(BackendCommand::RefreshNow);
        sh_bg.publish(&site_bg);
    });

    json(
        202,
        &proto::ConfigApplyResponse {
            schema: proto::SCHEMA,
            agent_version: AGENT_VERSION.into(),
            ok: true,
            mode: proto::ConfigApplyMode::SelectiveRestart,
            dry_run: false,
            message: prepared.plan.summary.clone(),
            plan: prepared.plan,
            rooms_applied_live,
            job_id: Some(job_id),
            job: Some(with_progress(info, stack.as_ref())),
        },
    )
}

/// `POST /v1/config/rooms/preview`：只读预览当前表单里的房间筛选与房间号提取规则，不写盘、不改现行规则。
async fn h_config_rooms_preview(_sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let u: stackcfg::RoomsRuleUpdate = match parse_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let checked = match stackcfg::check_rooms_rule_update(&u) {
        Ok(c) => c,
        Err(msg) => return err(400, code::BAD_REQUEST, msg),
    };
    let stack = site.stack();
    let backend_running = stack.as_ref().is_some_and(|s| s.backend_ok());
    let backend_port = stack
        .as_ref()
        .and_then(|s| s.services.iter().find(|svc| svc.svc == SvcName::Backend).map(|svc| svc.port))
        .filter(|&p| p > 0)
        .unwrap_or(8022);

    if site.mock {
        let noun = checked.room_noun.unwrap_or_else(|| "FRMW".into());
        let depth = checked.panel_depth.unwrap_or(2);
        let kws = checked.key_words.unwrap_or_else(|| vec!["-R-".into()]);
        let mock_names = [
            ("24381_5062", "/03UJA12-ARCH-30-R-UJA10·30001", 1usize),
            ("24381_5080", "/03UJA12-ARCH-30-R-UJA10·30002", 1),
            ("24381_5088", "/03UJA12-ARCH-30-R-UJA12·30101-1", 1),
            ("24381_5104", "/03UJA12-ARCH-30-R-UJA12·30101-2", 1),
            ("24381_1164", "/1RX-RM01-R972", 3),
        ];
        let mut samples = Vec::new();
        for (refno, name, panels) in mock_names {
            if kws.iter().any(|kw| !kw.is_empty() && name.contains(kw.as_str())) {
                let room_num = name.rsplit('-').next().unwrap_or_default().to_string();
                samples.push(serde_json::json!({ "refno": refno, "name": name, "room_num": room_num, "panels": panels }));
            }
        }
        let n = samples.len();
        return json(
            200,
            &serde_json::json!({
                "schema": proto::SCHEMA,
                "agent_version": AGENT_VERSION,
                "rule": { "room_noun": noun, "panel_depth": depth, "key_words": kws, "extract_rule": checked.extract_rule, "name_rule": checked.name_rule },
                "funnel": { "candidates": mock_names.len(), "keyword_hits": n, "compliant": n },
                "total_matched": n,
                "samples": samples,
                "rejected": [],
            }),
        );
    }

    if !backend_running {
        return err(409, code::BACKEND_DOWN, "后端未运行，无法扫描模型预览；请先启动后端");
    }

    let mut payload = serde_json::Map::new();
    if let Some(words) = &checked.key_words {
        payload.insert("key_words".into(), serde_json::json!(words));
    }
    if let Some(noun) = &checked.room_noun {
        payload.insert("room_noun".into(), serde_json::Value::String(noun.clone()));
    }
    if let Some(depth) = checked.panel_depth {
        payload.insert("panel_depth".into(), serde_json::json!(depth));
    }
    if let Some(extract) = &checked.extract_rule {
        payload.insert("extract_rule".into(), serde_json::Value::String(extract.clone()));
    }
    if let Some(rule) = &checked.name_rule {
        payload.insert("name_rule".into(), serde_json::Value::String(rule.clone()));
    }
    let body_str = serde_json::Value::Object(payload).to_string();
    match send_backend_json("POST", backend_port, "/api/v1/rooms/rule/preview", &body_str, Duration::from_secs(30)).await {
        Ok((status, body)) if (200..300).contains(&status) => match serde_json::from_str::<serde_json::Value>(&body) {
            Ok(v) => json(200, &v),
            Err(e) => err(502, code::INTERNAL, format!("后端返回的预览结果无法解析：{e}")),
        },
        Ok((404, _)) => err(409, code::REJECTED, "当前后端版本较旧，不支持房间号规则预览，请先升级后端"),
        Ok((status, body)) => {
            let msg = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("message").or_else(|| v.get("error")).and_then(|x| x.as_str()).map(str::to_string))
                .unwrap_or_else(|| format!("预览失败（HTTP {status}）"));
            let out_status = if status == 400 { 400 } else { 409 };
            let c = if status == 400 { code::BAD_REQUEST } else { code::REJECTED };
            err(out_status, c, msg)
        }
        Err(e) => err(502, code::INTERNAL, format!("请求后端预览房间规则失败：{e}")),
    }
}

fn backend_port_and_running(site: &Site) -> (u16, bool) {
    let stack = site.stack();
    let running = stack.as_ref().is_some_and(|s| s.backend_ok());
    let port = stack
        .as_ref()
        .and_then(|s| s.services.iter().find(|svc| svc.svc == SvcName::Backend).map(|svc| svc.port))
        .filter(|&p| p > 0)
        .unwrap_or(8022);
    (port, running)
}

/// 演示站点的复核账：两类问题各一条，计数与问题条数对得上。
fn mock_rooms_audit() -> serde_json::Value {
    serde_json::json!({
        "enabled": true,
        "state": "ok",
        "generation": "mock|v1",
        "queued": 0,
        "skipped_batches": 0,
        "last_error": null,
        "problems": 2,
        "dbnums": [{
            "dbnum": 7997,
            "roots": 12,
            "audited_at_ms": 1_797_000_000_000u64,
            "records": 482,
            "pairs": 1310,
            "counts": { "agree": 1308, "false_negative": 1, "false_positive": 0, "undecidable": 1, "strength_distorted": 0 },
            "problems_total": 2,
            "problems": [
                { "element": "24383_1021", "name": "/1RX-PIPE-0012/B1/TUBI 3", "label": "/1RX-PIPE-0012 TUBI 3", "panel": "24381_1170", "room": "24381_1101", "room_num": "R101", "class": "false_negative",
                  "production": null, "relation": "Intersecting", "panel_closed": true, "overlap_fraction": 0.042, "overlap_error": null },
                { "element": "24383_2210", "label": "/1RX-STRU-0007 SCTN 1", "panel": "24381_1188", "room": "24381_1102", "room_num": "R102", "class": "undecidable",
                  "production": { "inside_count": 8, "relation": "Contained", "overlap_fraction": 1.0 }, "relation": "Undecidable(\"panel is not closed\")",
                  "panel_closed": false, "overlap_fraction": null, "overlap_error": "panel is not a closed solid" }
            ],
            "failures_total": 0,
            "failures": [],
            "elements": 482,
            "expected_roots": 14,
            "classes": { "room_model_failed": 1, "element_model_missing": 1, "wrong": 1, "stale_edge": 1, "undecidable": 0, "no_room": 2, "correct": 476 },
            "subs": { "false_negative": 1, "outside": 2 },
            "element_problems_total": 6,
            "element_problems": [
                { "root": "24383/1000", "unit_noun": "BRAN", "unit_name": "/1RX-PIPE-0012/B1", "element": "24383_2210", "label": "/1RX-STRU-0007 SCTN 1", "class": "room_model_failed", "sub": null, "room_nums": ["R102"], "detail": "库里挂在坏面板 24381_1188 上（面板没几何，这条边受保护没重算）" },
                { "root": "24383/1000", "unit_noun": "BRAN", "unit_name": "/1RX-PIPE-0012/B1", "element": "24383_1030", "label": "/1RX-PIPE-0012 ELBO 2", "class": "element_model_missing", "sub": null, "room_nums": [], "detail": "e3d_baked_v2_xxx.mesh: 系统找不到指定的文件" },
                { "root": "24383/1000", "unit_noun": "BRAN", "unit_name": "/1RX-PIPE-0012/B1", "element": "24383_1021", "name": "/1RX-PIPE-0012/B1/TUBI 3", "label": "/1RX-PIPE-0012 TUBI 3", "class": "wrong", "sub": "false_negative", "room_nums": [], "detail": "面板 24381_1170（房间 R101）" },
                { "root": "24383/1200", "unit_noun": "EQUI", "unit_name": "/1RX-PUMP-01", "element": "24383_1201", "name": "/1RX-PUMP-01", "label": "/1RX-PUMP-01", "class": "stale_edge", "sub": null, "room_nums": ["R103"], "detail": "库里存的面板 24381_1170；按当前房间模型应为 24381_1190" },
                { "root": "24383/1300", "unit_noun": "HANG", "unit_name": "/1RX-HANG-07", "element": "24383_1301", "label": "/1RX-HANG-07 ATTA 1", "class": "no_room", "sub": "outside", "room_nums": [], "detail": "不在任何有号房间的面板内" },
                { "root": "24383/1300", "unit_noun": "HANG", "unit_name": "/1RX-HANG-07", "element": "24383_1302", "label": "/1RX-HANG-07 ATTA 2", "class": "no_room", "sub": "outside", "room_nums": [], "detail": "不在任何有号房间的面板内" }
            ],
            "stored_unchecked_roots": 0,
            "units": [
                { "root": "24383/1000", "noun": "BRAN", "name": "/1RX-PIPE-0012/B1", "elements": 40, "classes": { "room_model_failed": 1, "element_model_missing": 1, "wrong": 1, "correct": 37 }, "worst": "room_model_failed", "stored_checked": true, "audited_at_ms": 1_797_000_000_000u64, "note": null },
                { "root": "24383/1200", "noun": "EQUI", "name": "/1RX-PUMP-01", "elements": 3, "classes": { "stale_edge": 1, "correct": 2 }, "worst": "stale_edge", "stored_checked": true, "audited_at_ms": 1_797_000_000_000u64, "note": null },
                { "root": "24383/1300", "noun": "HANG", "name": "/1RX-HANG-07", "elements": 2, "classes": { "no_room": 2 }, "worst": "no_room", "stored_checked": true, "audited_at_ms": 1_797_000_000_000u64, "note": null },
                { "root": "24383/1400", "noun": "BRAN", "name": "/1RX-PIPE-0020/B1", "elements": 437, "classes": { "correct": 437 }, "worst": "correct", "stored_checked": true, "audited_at_ms": 1_797_000_000_000u64, "note": null }
            ]
        }],
        "missing_panels": 3,
        "missing_panel_ids": ["24381_1188", "24381_35033", "24381_35040"],
        "unnumbered_room_panels": 5
    })
}

/// `GET /v1/rooms/audit`：房间计算复核账，原样转后端 `GET /api/v1/rooms/audit`（不缓存，不进状态快照）。
/// 答复里多一格 `reachable`：后端没在跑 / 太旧时 `false`，带 `reason`，网页据此提示。
async fn h_rooms_audit(site: &Arc<Site>) -> Response {
    // `configured` = 配置里写的（下次启动后端生效）；答复里的 `enabled` = 后端此刻生效的。两者不同就是要重启。
    let configured = if site.mock {
        true
    } else {
        let toml_path = site_paths::stack_toml(&site.root);
        tokio::task::spawn_blocking(move || stackcfg::room_audit_configured(&toml_path)).await.unwrap_or(false)
    };
    let unreachable = |reason: &str| {
        json(
            200,
            &serde_json::json!({ "schema": proto::SCHEMA, "agent_version": AGENT_VERSION, "reachable": false, "configured": configured, "reason": reason }),
        )
    };
    let mut body = if site.mock {
        mock_rooms_audit()
    } else {
        let (port, running) = backend_port_and_running(site);
        if !running {
            return unreachable("后端没有运行");
        }
        match send_backend_json("GET", port, "/api/v1/rooms/audit", "", Duration::from_secs(10)).await {
            Ok((status, text)) if (200..300).contains(&status) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => v,
                Err(e) => return err(502, code::INTERNAL, format!("后端返回的复核结果无法解析：{e}")),
            },
            Ok((404, _)) => return unreachable("当前后端版本较旧，没有房间计算复核，请先升级后端"),
            Ok((status, _)) => return unreachable(&format!("后端读复核结果失败（HTTP {status}）")),
            Err(e) => return unreachable(&format!("请求后端失败：{e}")),
        }
    };
    if let Some(obj) = body.as_object_mut() {
        obj.insert("schema".into(), serde_json::json!(proto::SCHEMA));
        obj.insert("agent_version".into(), serde_json::json!(AGENT_VERSION));
        obj.insert("reachable".into(), serde_json::json!(true));
        obj.insert("configured".into(), serde_json::json!(configured));
    }
    json(200, &body)
}

#[derive(serde::Deserialize)]
struct RoomsAuditSet {
    enabled: bool,
}

/// `PUT /v1/rooms/audit` `{enabled}`：写房间计算复核开关（`[backend.config_set] room_audit` 与已生成的后端配置）。
/// 不热切换：答复带 `restart_required`，后端重启后生效。
async fn h_rooms_audit_set(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let body: RoomsAuditSet = match parse_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let detail = serde_json::json!({ "enabled": body.enabled });
    if !site.mock {
        let _g = site.submit.lock().await;
        if let Some(id) = site.active_job_id() {
            sh.audit(req, "rooms.audit_set", detail, None, None, "busy");
            return busy(id);
        }
        let toml_path = site_paths::stack_toml(&site.root);
        let on = body.enabled;
        match tokio::task::spawn_blocking(move || stackcfg::update_room_audit_toml(&toml_path, on)).await {
            Ok(Ok(())) => {}
            Ok(Err(msg)) => {
                sh.audit(req, "rooms.audit_set", detail, None, None, "bad_request");
                return err(400, code::BAD_REQUEST, msg);
            }
            Err(e) => return err(500, code::INTERNAL, format!("保存复核开关失败：{e}")),
        }
    }
    sh.audit(req, "rooms.audit_set", detail, None, None, "ok");
    json(
        200,
        &serde_json::json!({
            "schema": proto::SCHEMA,
            "agent_version": AGENT_VERSION,
            "configured": body.enabled,
            "restart_required": true,
            "note": if body.enabled { "房间计算复核已打开，重启后端后生效" } else { "房间计算复核已关闭，重启后端后生效" },
        }),
    )
}

#[derive(serde::Deserialize)]
struct RoomsAuditRun {
    #[serde(default)]
    dbnum: Option<u32>,
}

/// `POST /v1/rooms/audit/run` `{dbnum?}`：手动复核已算完的房间归属，给 `dbnum` 复核一个库、不给复核全部库
/// （`POST /api/v1/rooms/audit/run`，202；不受 `room_audit` 开关限制）。
async fn h_rooms_audit_run(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request) -> Response {
    let body: RoomsAuditRun = match parse_body(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let detail = serde_json::json!({ "dbnum": body.dbnum });
    if site.mock {
        sh.audit(req, "rooms.audit_run", detail, None, None, "ok");
        return json(202, &serde_json::json!({ "schema": proto::SCHEMA, "agent_version": AGENT_VERSION, "status": "accepted", "dbnum": body.dbnum, "dbnums": body.dbnum.map_or_else(|| vec![1112, 7999], |d| vec![d]), "roots": 12 }));
    }
    let (port, running) = backend_port_and_running(site);
    if !running {
        return err(409, code::BACKEND_DOWN, "后端未运行，无法复核");
    }
    let payload = serde_json::json!({ "dbnum": body.dbnum }).to_string();
    // 返回 202 前后端会先枚举各库的持久化生成根。大库准备可能超过普通状态查询的 10 秒。
    match send_backend_json("POST", port, "/api/v1/rooms/audit/run", &payload, Duration::from_secs(120)).await {
        Ok((status, text)) if (200..300).contains(&status) => {
            sh.audit(req, "rooms.audit_run", detail, None, None, "ok");
            match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(v) => json(202, &v),
                Err(e) => err(502, code::INTERNAL, format!("后端返回无法解析：{e}")),
            }
        }
        Ok((404, _)) => err(409, code::REJECTED, "当前后端版本较旧，没有房间计算复核，请先升级后端"),
        Ok((status, text)) => {
            sh.audit(req, "rooms.audit_run", detail, None, None, "rejected");
            let msg = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("message").or_else(|| v.get("error")).and_then(|x| x.as_str()).map(str::to_string))
                .unwrap_or_else(|| format!("复核没有开始（HTTP {status}）"));
            err(if status == 429 {429} else {409}, code::REJECTED, msg)
        }
        Err(e) => err(502, code::INTERNAL, format!("请求后端复核失败：{e}")),
    }
}

/// 配了 `browse_roots` 时，`path` 在不在它们（和安装根）之下；没配就哪里都行。
fn browse_allowed(sh: &Shared, path: &str) -> bool {
    if sh.cfg.browse_roots.is_empty() {
        return true;
    }
    let mut allowed: Vec<PathBuf> = sh.cfg.browse_roots.iter().map(|r| r.trim()).filter(|r| !r.is_empty()).map(PathBuf::from).collect();
    allowed.push(sh.cfg.root.clone());
    let t_norm = fsx::normalize_path(path).replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    allowed.iter().any(|base| {
        let b_norm = fsx::normalize_path(&base.display().to_string()).replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
        !b_norm.is_empty() && (t_norm == b_norm || t_norm.starts_with(&format!("{b_norm}\\")))
    })
}

async fn h_probe(sh: &Arc<Shared>, req: &Request) -> Response {
    let raw_path = req.query("path").unwrap_or("").to_string();
    let path = match fsx::check_and_normalize_path(&raw_path) {
        Ok(p) => p,
        Err(msg) => return err(400, code::BAD_REQUEST, msg),
    };
    if !browse_allowed(sh, &path) {
        return err(403, code::BAD_REQUEST, "该路径不在允许探测的 browse_roots 范围内");
    }
    let p = path.clone();
    let probed = tokio::time::timeout(Duration::from_secs(5), tokio::task::spawn_blocking(move || fsx::probe(&p))).await;
    match probed {
        Ok(Ok(r)) => json(
            200,
            &FsProbe { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), path, exists: r.exists, is_dir: r.is_dir, readable: r.readable },
        ),
        _ => err(504, code::INTERNAL, "5 秒内没探完（可能是掉线的网络盘）"),
    }
}

/// `root` 参数：完整本地路径或网络共享 UNC 路径，不收设备路径；配了 `browse_roots` 时要在里面。
fn e3d_root_param(sh: &Shared, req: &Request) -> Result<String, Response> {
    let root = req.query("root").unwrap_or("").trim().to_string();
    let root = fsx::check_and_normalize_path(&root).map_err(|msg| err(400, code::BAD_REQUEST, msg))?;
    if !browse_allowed(sh, &root) {
        return Err(err(403, code::BAD_REQUEST, "该路径不在允许探测的 browse_roots 范围内"));
    }
    Ok(root)
}

async fn h_e3d_projects(sh: &Arc<Shared>, req: &Request) -> Response {
    let root = match e3d_root_param(sh, req) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let r = root.clone();
    match tokio::time::timeout(Duration::from_secs(10), tokio::task::spawn_blocking(move || e3d_list::list_projects(Path::new(&r)))).await {
        Ok(Ok(Ok(projects))) => json(200, &E3dProjectList { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), root, projects }),
        Ok(Ok(Err(msg))) => err(400, code::BAD_REQUEST, msg),
        _ => err(504, code::INTERNAL, "10 秒内没列完（可能是掉线的网络盘）"),
    }
}

async fn h_e3d_mdbs(sh: &Arc<Shared>, req: &Request) -> Response {
    let root = match e3d_root_param(sh, req) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let project = req.query("project").unwrap_or("").trim().to_string();
    if let Err(msg) = e3d_list::check_folder_name(&project) {
        return err(400, code::BAD_REQUEST, msg);
    }
    let p = project.clone();
    match tokio::time::timeout(Duration::from_secs(60), tokio::task::spawn_blocking(move || e3d_list::list_mdbs(Path::new(&root), &p))).await {
        Ok(Ok(Ok(mdbs))) => json(200, &E3dMdbList { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), project, mdbs }),
        Ok(Ok(Err(msg))) => err(400, code::BAD_REQUEST, msg),
        _ => err(504, code::INTERNAL, "60 秒内没读完这个工程的系统库"),
    }
}

/// `/v1/debug/*`（只 mock）：下命令，等它推一轮快照（最多 1 秒）；切场景、现场故障会带上 15 分钟历史。
async fn h_debug(sh: &Arc<Shared>, site: &Site, req: &Request, action: &str, args: serde_json::Value, cmd: BackendCommand) -> Response {
    let mark = read(&site.snap).history_seq;
    let mut rx = site.seq_tx.subscribe();
    let _ = rx.borrow_and_update();
    site.backend_send(cmd);
    let _ = tokio::time::timeout(Duration::from_secs(1), rx.changed()).await;
    let s = read(&site.snap);
    let seed = (s.history_seq != mark).then(|| s.history.clone()).flatten();
    drop(s);
    sh.audit(req, action, args, None, None, "ok");
    json(200, &DebugResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true, history_seed: seed })
}

// ───────────────────────── 单服务版本对比与推送升级 ─────────────────────────

#[derive(serde::Deserialize)]
struct ComparePathBody {
    #[serde(default)]
    service: Option<String>,
    path: String,
    #[serde(default)]
    stage: bool,
}

#[derive(serde::Deserialize)]
struct ServiceTargetBody {
    service: String,
    #[serde(default)]
    force: bool,
    #[serde(default = "default_true")]
    auto_start: bool,
}

fn default_true() -> bool {
    true
}

#[derive(serde::Deserialize)]
struct StageClearBody {
    service: String,
}

#[derive(Serialize)]
struct StageUploadResult {
    schema: u32,
    agent_version: String,
    ok: bool,
    finalized: bool,
    entry: Option<svc_upgrade::ServiceVersionEntry>,
}

#[derive(Serialize)]
struct ComparePathResponse {
    schema: u32,
    agent_version: String,
    ok: bool,
    services: Vec<svc_upgrade::ServiceVersionEntry>,
}

#[derive(Serialize)]
struct ServiceUpgradeOpResponse {
    schema: u32,
    agent_version: String,
    ok: bool,
    entry: svc_upgrade::ServiceVersionEntry,
    logs: Vec<String>,
}

async fn h_services_versions(sh: &Arc<Shared>) -> Response {
    let mgr = sh.svc_upgrade.clone();
    let root = sh.cfg.root.display().to_string();
    let res = tokio::task::spawn_blocking(move || mgr.list_all()).await;
    match res {
        Ok(services) => json(200, &svc_upgrade::ServicesVersionsResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), root, services }),
        Err(e) => err(500, code::INTERNAL, format!("读取服务版本失败：{e}")),
    }
}

async fn h_services_upload(sh: &Arc<Shared>, req: &mut Request) -> Response {
    let service = req.query("service").unwrap_or("").to_string();
    if !svc_upgrade::is_valid_service(&service) {
        return err(400, code::BAD_REQUEST, "service 必须是 database、backend、rs_server、frontend 之一");
    }
    let rel_path = req.query("rel_path").or_else(|| req.query("filename")).unwrap_or("").to_string();
    if rel_path.trim().is_empty() {
        return err(400, code::BAD_REQUEST, "缺少 rel_path（或 filename）参数");
    }
    let offset: u64 = match req.query("offset").unwrap_or("0").parse() {
        Ok(v) => v,
        Err(_) => return err(400, code::BAD_REQUEST, "offset 必须是非负整数"),
    };
    let total: Option<u64> = match req.query("total") {
        None | Some("") => None,
        Some(s) => match s.parse() {
            Ok(v) => Some(v),
            Err(_) => return err(400, code::BAD_REQUEST, "total 必须是非负整数"),
        },
    };
    let reset = matches!(req.query("reset"), Some("1") | Some("true"));
    let finalize = matches!(req.query("finalize"), Some("1") | Some("true"));
    let expected_sha = req.query("sha256").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);

    let mgr = sh.svc_upgrade.clone();
    let body = std::mem::take(&mut req.body);
    let svc_c = service.clone();
    let rel_c = rel_path.clone();
    let out = tokio::task::spawn_blocking(move || {
        mgr.upload_chunk_checked(&svc_c, &rel_c, offset, total, reset, finalize, expected_sha.as_deref(), &body)
    })
    .await;
    match out {
        Ok(Ok(entry)) => {
            if finalize {
                sh.audit(req, "services.upload", serde_json::json!({ "service": service, "rel_path": rel_path }), None, None, "staged");
            }
            json(200, &StageUploadResult { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true, finalized: finalize, entry })
        }
        Ok(Err(e)) => err(400, code::BAD_REQUEST, format!("上传暂存失败：{e}")),
        Err(e) => err(500, code::INTERNAL, format!("上传处理异常：{e}")),
    }
}

fn allowed_compare_roots(sh: &Shared) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = sh
        .cfg
        .browse_roots
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();
    if let Some(e3d_root) = sh
        .default_site
        .stack()
        .and_then(|s| s.project)
        .map(|p| p.e3d_root)
        .filter(|s| !s.trim().is_empty())
    {
        roots.push(PathBuf::from(e3d_root.trim()));
    } else if let Ok(text) = std::fs::read_to_string(sh.cfg.stack_toml_path())
        && let Ok(t) = text.trim_start_matches('\u{feff}').parse::<toml::Table>()
        && let Some(e3d_root) = t.get("project").and_then(|p| p.get("e3d_root")).and_then(|v| v.as_str())
        && !e3d_root.trim().is_empty()
    {
        roots.push(PathBuf::from(e3d_root.trim()));
    }
    roots
}

async fn h_services_compare_path(sh: &Arc<Shared>, req: &Request) -> Response {
    let body: ComparePathBody = match parse_body(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let path = match fsx::check_and_normalize_path(&body.path) {
        Ok(p) => p,
        Err(msg) => return err(400, code::BAD_REQUEST, msg),
    };
    let mgr = sh.svc_upgrade.clone();
    let s = sh.clone();
    let svc_opt = body.service.clone();
    let stage = body.stage;
    let out = tokio::task::spawn_blocking(move || {
        let extra = allowed_compare_roots(&s);
        mgr.compare_local_path_with_roots(svc_opt.as_deref(), &path, stage, &extra)
    })
    .await;
    match out {
        Ok(Ok(services)) => {
            if stage {
                sh.audit(req, "services.stage_path", serde_json::json!({ "service": body.service, "path": body.path }), None, None, "staged");
            }
            json(200, &ComparePathResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true, services })
        }
        Ok(Err(e)) => err(400, code::BAD_REQUEST, format!("{e}")),
        Err(e) => err(500, code::INTERNAL, format!("路径对比异常：{e}")),
    }
}

async fn h_services_stage_clear(sh: &Arc<Shared>, req: &Request) -> Response {
    let body: StageClearBody = match parse_body(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mgr = sh.svc_upgrade.clone();
    let svc = body.service.clone();
    match tokio::task::spawn_blocking(move || mgr.clear_stage(&svc)).await {
        Ok(Ok(())) => json(200, &OkResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true }),
        Ok(Err(e)) => err(400, code::BAD_REQUEST, format!("{e}")),
        Err(e) => err(500, code::INTERNAL, format!("清理失败：{e}")),
    }
}

async fn h_services_upgrade(sh: &Arc<Shared>, req: &Request) -> Response {
    let site = &sh.default_site;
    let body: ServiceTargetBody = match parse_body(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if !svc_upgrade::is_valid_service(&body.service) {
        return err(400, code::BAD_REQUEST, "service 必须是 database、backend、rs_server、frontend 之一");
    }
    let job_id = {
        let _g = site.submit.lock().await;
        let mut table = lock(&site.jobs);
        if let Some(active) = table.active_id() {
            sh.audit(req, "services.upgrade", serde_json::json!({ "service": body.service }), None, Some(true), "busy");
            return busy(active);
        }
        let svc_enum = SvcName::parse(&body.service);
        table.create_local(NewJob {
            kind: JobKindName::Upgrade,
            args: JobArgs { service: svc_enum, force: Some(body.force), ..Default::default() },
            label: format!("单服务升级 {}", svc_upgrade::service_title(&body.service)),
            by: Some(audit::clean_client(req.header(proto::HEADER_CLIENT))).filter(|c| !c.is_empty()).unwrap_or_else(|| "（没带 X-Client）".into()),
            from: req.peer.ip().to_string(),
            confirm: true,
            note: "svc_upgrade".into(),
            chain: Vec::new(),
        })
    };
    sh.publish(site);
    let mgr = sh.svc_upgrade.clone();
    let sh_log = sh.clone();
    let site_log = site.clone();
    let svc = body.service.clone();
    let force = body.force;
    let auto_start = body.auto_start;
    let res = tokio::task::spawn_blocking(move || {
        let mut logs = Vec::new();
        let entry = mgr.apply_upgrade(&svc, force, auto_start, |line| {
            logs.push(line.to_string());
            sh_log.push_job_line(&site_log, line);
            sh_log.agent_log(LogLevel::guess(line), line);
        })?;
        Ok::<_, anyhow::Error>((entry, logs))
    })
    .await;
    match res {
        Ok(Ok((entry, logs))) => {
            lock(&site.jobs).finish_local(job_id, 0, format!("{} 升级完成", svc_upgrade::service_title(&body.service)), None);
            sh.publish(site);
            sh.audit(req, "services.upgrade", serde_json::json!({ "service": body.service, "force": force }), Some(job_id), Some(true), "ok");
            site.backend_send(BackendCommand::RefreshNow);
            json(200, &ServiceUpgradeOpResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true, entry, logs })
        }
        Ok(Err(e)) => {
            match e.downcast_ref::<svc_upgrade::BackendBusy>() {
                Some(b) => lock(&site.jobs).finish_local_busy(job_id, b.reasons.clone(), format!("{e}")),
                None => lock(&site.jobs).finish_local(job_id, 1, format!("{e}"), None),
            }
            sh.publish(site);
            sh.audit(req, "services.upgrade", serde_json::json!({ "service": body.service }), Some(job_id), Some(true), "failed");
            sh.agent_log(LogLevel::Error, format!("服务升级失败（{}）：{e}", body.service));
            err(400, code::BAD_REQUEST, format!("{e}"))
        }
        Err(e) => {
            lock(&site.jobs).finish_local(job_id, 2, format!("升级任务异常：{e}"), None);
            sh.publish(site);
            err(500, code::INTERNAL, format!("升级任务异常：{e}"))
        }
    }
}

async fn h_services_rollback(sh: &Arc<Shared>, req: &Request) -> Response {
    let site = &sh.default_site;
    let body: ServiceTargetBody = match parse_body(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if !svc_upgrade::is_valid_service(&body.service) {
        return err(400, code::BAD_REQUEST, "service 必须是 database、backend、rs_server、frontend 之一");
    }
    let job_id = {
        let _g = site.submit.lock().await;
        let mut table = lock(&site.jobs);
        if let Some(active) = table.active_id() {
            sh.audit(req, "services.rollback", serde_json::json!({ "service": body.service }), None, Some(true), "busy");
            return busy(active);
        }
        let svc_enum = SvcName::parse(&body.service);
        table.create_local(NewJob {
            kind: JobKindName::Rollback,
            args: JobArgs { service: svc_enum, force: Some(body.force), ..Default::default() },
            label: format!("单服务回滚 {}", svc_upgrade::service_title(&body.service)),
            by: Some(audit::clean_client(req.header(proto::HEADER_CLIENT))).filter(|c| !c.is_empty()).unwrap_or_else(|| "（没带 X-Client）".into()),
            from: req.peer.ip().to_string(),
            confirm: true,
            note: "svc_rollback".into(),
            chain: Vec::new(),
        })
    };
    sh.publish(site);
    let mgr = sh.svc_upgrade.clone();
    let sh_log = sh.clone();
    let site_log = site.clone();
    let svc = body.service.clone();
    let force = body.force;
    let auto_start = body.auto_start;
    let res = tokio::task::spawn_blocking(move || {
        let mut logs = Vec::new();
        let entry = mgr.rollback_with_force(&svc, force, auto_start, |line| {
            logs.push(line.to_string());
            sh_log.push_job_line(&site_log, line);
            sh_log.agent_log(LogLevel::guess(line), line);
        })?;
        Ok::<_, anyhow::Error>((entry, logs))
    })
    .await;
    match res {
        Ok(Ok((entry, logs))) => {
            lock(&site.jobs).finish_local(job_id, 0, format!("{} 回滚完成", svc_upgrade::service_title(&body.service)), None);
            sh.publish(site);
            sh.audit(req, "services.rollback", serde_json::json!({ "service": body.service, "force": force }), Some(job_id), Some(true), "ok");
            site.backend_send(BackendCommand::RefreshNow);
            json(200, &ServiceUpgradeOpResponse { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), ok: true, entry, logs })
        }
        Ok(Err(e)) => {
            match e.downcast_ref::<svc_upgrade::BackendBusy>() {
                Some(b) => lock(&site.jobs).finish_local_busy(job_id, b.reasons.clone(), format!("{e}")),
                None => lock(&site.jobs).finish_local(job_id, 1, format!("{e}"), None),
            }
            sh.publish(site);
            if e.downcast_ref::<svc_upgrade::NothingToRollback>().is_some() {
                let c = proto::upgrade_error_code::NOTHING_TO_ROLLBACK;
                sh.audit(req, "services.rollback", serde_json::json!({ "service": body.service }), Some(job_id), Some(true), c);
                return err_upgrade(409, c, format!("{e}"));
            }
            sh.audit(req, "services.rollback", serde_json::json!({ "service": body.service }), Some(job_id), Some(true), "failed");
            err(400, code::BAD_REQUEST, format!("{e}"))
        }
        Err(e) => {
            lock(&site.jobs).finish_local(job_id, 2, format!("回滚任务异常：{e}"), None);
            sh.publish(site);
            err(500, code::INTERNAL, format!("回滚任务异常：{e}"))
        }
    }
}

#[cfg(test)]
mod lan_ip_tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use super::{detect_local_lan_ipv4s, is_usable_lan_ipv4};
    use deploy_dash_proto as proto;

    #[test]
    fn usable_lan_ipv4_excludes_loopback_unspecified_and_link_local() {
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(0, 0, 0, 0)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(169, 254, 10, 20)));
        assert!(!is_usable_lan_ipv4(Ipv4Addr::new(224, 0, 0, 1)));
        assert!(is_usable_lan_ipv4(Ipv4Addr::new(192, 168, 1, 20)));
        assert!(is_usable_lan_ipv4(Ipv4Addr::new(10, 0, 0, 12)));
    }

    #[test]
    fn detect_local_lan_ipv4s_keeps_bound_lan_ip_and_drops_loopback() {
        let bound_lan: SocketAddr = "10.20.30.40:8600".parse().unwrap();
        let ips = detect_local_lan_ipv4s(bound_lan);
        assert_eq!(ips.first().map(String::as_str), Some("10.20.30.40"));
        assert!(ips.iter().all(|ip| !ip.starts_with("127.")));

        let bound_loop: SocketAddr = "127.0.0.1:8600".parse().unwrap();
        let loop_ips = detect_local_lan_ipv4s(bound_loop);
        assert!(loop_ips.iter().all(|ip| !ip.starts_with("127.") && ip != "0.0.0.0"));
    }

    #[test]
    fn agent_info_lan_ips_skips_when_empty_and_roundtrips_when_present() {
        let empty_json = serde_json::to_string(&proto::AgentInfo::default()).unwrap();
        assert!(!empty_json.contains("lan_ips"));
        let decoded_empty: proto::AgentInfo = serde_json::from_str(&empty_json).unwrap();
        assert!(decoded_empty.lan_ips.is_empty());

        let with_ips = proto::AgentInfo {
            schema: proto::SCHEMA,
            lan_ips: vec!["192.168.1.20".into()],
            ..Default::default()
        };
        let s = serde_json::to_string(&with_ips).unwrap();
        assert!(s.contains("\"lan_ips\":[\"192.168.1.20\"]"));
        let back: proto::AgentInfo = serde_json::from_str(&s).unwrap();
        assert_eq!(back.lan_ips, vec!["192.168.1.20"]);
    }
}

#[cfg(test)]
mod auth_path_tests {
    use super::token_even_when_open;

    /// 免令牌模式下「读盘、读库的接口照旧要令牌」：路径按路由的切法认，多写斜杠的写法路由认，这里也得认。
    #[test]
    fn the_token_check_splits_the_path_the_way_the_router_does() {
        for p in [
            "/v1/fs/probe",
            "/v1/fs/probe/",
            "//v1/fs/probe",
            "/v1//fs/probe",
            "/v1/fs//probe",
            "/v1/e3d/projects",
            "/v1/e3d/mdbs",
            "//v1//e3d//projects/",
            "/v1/e3d",
            "/v1/fs",
            "/v1/db/tables",
            "//v1//db//records",
            "/v1/db",
        ] {
            assert!(token_even_when_open(p), "{p} 要令牌");
        }
        for p in ["", "/", "/v1", "/v1/status", "/v1/info", "/v1/logs/fs", "/v1/config", "/fs/probe", "/v2/fs/probe", "/v1/e3dx/projects", "/v1/dbnums"] {
            assert!(!token_even_when_open(p), "{p} 免令牌模式下不要令牌");
        }
    }

    #[test]
    fn project_elements_need_a_token_even_when_reads_are_open() {
        for p in ["/v1/project/elements", "/v1/project/elements/", "//v1//project/elements", "/v1/sites/b/project/elements", "/v1/project/elements?dbnum=8191"] {
            assert!(token_even_when_open(p), "{p} 要令牌");
        }
        for p in ["/v1/project", "/v1/status", "/v1/rooms", "/v1/sites/b/project", "/v1/project/elementsx"] {
            assert!(!token_even_when_open(p), "{p} 不算账户明细");
        }
    }
    #[test]
    fn meta_rules_need_a_token_even_when_reads_are_open() {
        for p in [
            "/v1/meta-rules/state",
            "/v1/meta-rules/sets/default/classes",
            "//v1//meta-rules/state",
            "/v1/sites/alpha/meta-rules/state",
            "/v1/rs-server/users",
            "//v1//rs-server/users",
            "/v1/sites/alpha/rs-server/users",
            "/v1/db-hex",
            "/v1/db-hex?dbnum=5100",
            "//v1//db-hex",
            "/v1/sites/alpha/db-hex",
        ] {
            assert!(token_even_when_open(p), "{p} 要令牌");
        }
    }

    #[test]
    fn rule_check_follows_normal_get_no_auth_policy() {
        for p in ["/v1/rule-check/overview", "/v1/sites/b/rule-check/overview", "//v1//rule-check//overview/"] {
            assert!(!token_even_when_open(p), "{p} 免令牌模式下与 /v1/config 同口径放行 GET");
        }
    }
}

#[cfg(test)]
mod create_site_tests {
    use super::*;

    /// 包里带的缺省配置（裁短的）。带着样例工程名，和真的发布包一样；模拟的默认站点配置好之后的工程名也是它。
    const PACKAGED_CONFIG: &str = "[stack]\nname = \"plant-stack\"\nroot = \".\"\n\n[project]\ne3d_root = \"\"\nname = \"AvevaMarineSample\"\ncode = 0\ne3d_version = \"2.1\"\nmdb = \"ALL\"\n\n[database]\nport = 8009\nhost = \"127.0.0.1\"\n\n[backend]\nport = 8022\n\n[rs_server]\nenabled = true\nport = 9098\n\n[frontend]\nenabled = true\nport = 3100\n\n[listen]\nloopback_only = false\n";
    /// 发布清单里列的文件。
    const PACKAGED_FILES: [(&str, &str); 2] = [("stack.default.toml", PACKAGED_CONFIG), ("stack.ps1", "# 入口\n")];

    /// 一个发布包装出来的安装根：清单里的两个文件，加 `release.json`。
    fn packaged_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("deploy-agent-create-site-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut files = Vec::new();
        for (rel, text) in PACKAGED_FILES {
            std::fs::write(root.join(rel), text).unwrap();
            files.push(serde_json::json!({ "path": rel, "bytes": text.len(), "sha256": store::file_sha256(&root.join(rel)).unwrap() }));
        }
        let release = serde_json::json!({ "name": "plant-stack", "version": "0.1.49", "files": files });
        std::fs::write(root.join("release.json"), serde_json::to_vec_pretty(&release).unwrap()).unwrap();
        root
    }

    /// 安装根里那份程序（清单里的文件和 `release.json`）各自的哈希。
    fn program_hashes(root: &Path) -> Vec<String> {
        PACKAGED_FILES.iter().map(|(rel, _)| *rel).chain(["release.json"]).map(|rel| store::file_sha256(&root.join(rel)).unwrap()).collect()
    }

    /// 一个带请求体的请求。处理函数是直接调的，路径只是个样子。
    fn request(agent: &AgentHandle, method: &str, path: &str, body: serde_json::Value) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            raw_path: path.into(),
            site: None,
            query: Vec::new(),
            headers: vec![(proto::HEADER_CLIENT.to_string(), "unit-test".to_string())],
            body: serde_json::to_vec(&body).unwrap(),
            peer: "127.0.0.1:50000".parse().unwrap(),
            local: agent.local_addr(),
        }
    }

    fn post_sites(agent: &AgentHandle, body: serde_json::Value) -> Request {
        request(agent, "POST", proto::paths::SITES, body)
    }

    /// 一份新建请求：名字（也就是工程名）、工程代号、端口自己给。
    fn site_request(name: &str, code: &str, ports: [u16; 4], check_only: bool) -> serde_json::Value {
        serde_json::json!({
            "project": project(name, code),
            "services": { "database": ports[0], "backend": ports[1], "rs_server": ports[2], "frontend": ports[3] },
            "check_only": check_only,
        })
    }

    /// 一份校验得过的新建请求：名字、工程代号、端口都和模拟的默认站点不一样。
    fn new_site(check_only: bool) -> serde_json::Value {
        site_request("乙站", "2002", [8209, 8222, 9298, 3300], check_only)
    }

    /// 被拒绝的应答：状态、错误码、`busy_job_id`。
    fn refusal(resp: &Response) -> (u16, String, Option<u64>) {
        let body: ErrorBody = serde_json::from_slice(&resp.body).unwrap_or_else(|e| panic!("应答不是错误体（{e}）：{}", String::from_utf8_lossy(&resp.body)));
        (resp.status, body.error, body.busy_job_id)
    }

    /// 被拒绝的应答：只看状态和错误码。
    fn outcome(resp: &Response) -> (u16, String) {
        let (status, word, _) = refusal(resp);
        (status, word)
    }

    fn want(status: u16, word: &str) -> (u16, String) {
        (status, word.to_string())
    }

    /// 一份工程参数：只有工程名和工程代号是要紧的。
    fn project(name: &str, code: &str) -> proto::ProjectForm {
        proto::ProjectForm { e3d_root: "D:/e3d/样例".into(), name: name.into(), dir: String::new(), code: code.into(), mdb: "ALL".into(), e3d_version: "2.1".into() }
    }

    /// 一个保存工程参数的任务，直接往任务表里放用：收下了，还没写完。
    fn saving(name: &str, code: &str) -> NewJob {
        let kind = JobKindName::Configure;
        NewJob { kind, args: JobArgs { project: Some(project(name, code)), ..Default::default() }, label: jobs::label_for(kind, None), by: "unit-test".into(), from: "127.0.0.1".into(), confirm: true, note: String::new(), chain: Vec::new() }
    }

    /// 直接调处理函数：给 `site` 保存工程参数（带着确认）。
    async fn save_project(sh: &Arc<Shared>, agent: &AgentHandle, site: &Arc<Site>, name: &str, code: &str) -> Response {
        let jr = JobRequest { kind: JobKindName::Configure, args: JobArgs { project: Some(project(name, code)), ..Default::default() }, confirm: true, note: String::new() };
        submit_job(sh, site, &request(agent, "PUT", "/v1/config/project", serde_json::json!({})), jr).await
    }

    /// 直接调处理函数：给 `site` 保存服务设置，只给四个端口。
    async fn save_ports(sh: &Arc<Shared>, agent: &AgentHandle, site: &Arc<Site>, ports: [u16; 4]) -> Response {
        let body = serde_json::json!({ "database": ports[0], "backend": ports[1], "rs_server": ports[2], "frontend": ports[3] });
        h_config_services(sh, site, &request(agent, "PUT", "/v1/config/services", body)).await
    }

    /// 直接调处理函数：只校验一份新建请求。
    async fn check_new(sh: &Arc<Shared>, agent: &AgentHandle, name: &str, code: &str, ports: [u16; 4]) -> Response {
        h_create_site(sh, &post_sites(agent, site_request(name, code, ports, true))).await
    }

    /// 反复看，直到条件成立，最多等 10 秒。
    async fn wait_until(what: &str, ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready() {
            assert!(Instant::now() < deadline, "10 秒内没等到：{what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 正在升级、换回、升级代理的时候不许新建站点：只校验和真提交都回 `upgrading`，带着那个任务的编号；磁盘上什么都没建。
    /// 升级任务要升级密钥的签名，这里直接往默认站点的任务表里放一个正在跑的。
    #[test]
    fn creating_a_site_is_refused_while_an_upgrade_is_running() {
        let root = packaged_root("upgrading");
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.protect_token_file = false;
        cfg.write_agent_log = false;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let backend = crate::mock::MockBackend::new(crate::mock::MockOptions { start: proto::FixtureName::Stopped, ..Default::default() });
            let agent = start_agent_with_factory(cfg, Box::new(backend), crate::mock::backend_factory()).await.unwrap();
            let sh = agent.shared.clone();
            let before = program_hashes(&root);

            // 平时：这份请求校验得过
            let resp = h_create_site(&sh, &post_sites(&agent, new_site(true))).await;
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));

            for kind in [JobKindName::Upgrade, JobKindName::Rollback, JobKindName::UpgradeAgent] {
                let running = NewJob { kind, args: JobArgs::default(), label: jobs::label_for(kind, None), by: "unit-test".into(), from: "127.0.0.1".into(), confirm: true, note: String::new(), chain: Vec::new() };
                let id = lock(&sh.default_site.jobs).create_local(running);
                for check_only in [true, false] {
                    let resp = h_create_site(&sh, &post_sites(&agent, new_site(check_only))).await;
                    assert_eq!(refusal(&resp), (409, proto::site_error_code::UPGRADING.to_string(), Some(id)), "{kind:?}，check_only = {check_only}");
                }
                lock(&sh.default_site.jobs).finish_local(id, 0, "结束".into(), None);
            }
            assert!(!root.join(sites::SITES_DIR).exists(), "被拒绝的请求不该建出 sites 文件夹");
            assert_eq!(program_hashes(&root), before, "安装根里的程序不该有改动");
            assert!(read(&sh.others).is_empty(), "没有多出站点");

            // 升级结束之后又校验得过
            let resp = h_create_site(&sh, &post_sites(&agent, new_site(true))).await;
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
            agent.shutdown().await;
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 所填的 MDB 这个工程的系统库里没有：只校验和真提交都回 `400 bad_request`，说明里写着那里有哪些；磁盘上什么都没建。
    /// 清单里有的（不分大小写）照常过；读不出清单的（根目录下没有这个工程）不在这一步拦。
    /// 真的系统库这里解不了，清单直接放进 `e3d_list` 留着的那一份。
    #[test]
    fn a_site_is_refused_when_the_project_has_no_such_mdb() {
        let root = packaged_root("mdb");
        let e3d = std::env::temp_dir().join(format!("deploy-agent-create-site-mdb-e3d-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&e3d);
        std::fs::create_dir_all(e3d.join("乙站").join("zdj000")).unwrap();
        std::fs::write(e3d.join("乙站").join("zdj000").join("zdjsys"), b"x").unwrap();
        e3d_list::seed_mdb_names(&e3d, "乙站", &["MASTER", "PIPE"]);
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.protect_token_file = false;
        cfg.write_agent_log = false;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let backend = crate::mock::MockBackend::new(crate::mock::MockOptions { start: proto::FixtureName::Stopped, ..Default::default() });
            let agent = start_agent_with_factory(cfg, Box::new(backend), crate::mock::backend_factory()).await.unwrap();
            let sh = agent.shared.clone();
            let before = program_hashes(&root);
            // 一份新建请求，工程根目录指到上面那个文件夹
            let ask = |name: &str, dir: &str, mdb: &str, check_only: bool| {
                let mut body = site_request(name, "2002", [8209, 8222, 9298, 3300], check_only);
                body["project"]["e3d_root"] = e3d.display().to_string().into();
                body["project"]["dir"] = dir.into();
                body["project"]["mdb"] = mdb.into();
                post_sites(&agent, body)
            };

            for check_only in [true, false] {
                let resp = h_create_site(&sh, &ask("乙站", "", "ALL", check_only)).await;
                assert_eq!(outcome(&resp), want(400, code::BAD_REQUEST), "check_only = {check_only}");
                let body: ErrorBody = serde_json::from_slice(&resp.body).unwrap();
                assert_eq!(body.message, "乙站 的系统库里没有叫 ALL 的 MDB。那里有 2 个：MASTER、PIPE");
            }
            // 空着就是 ALL，一样拦；工程文件夹另有名字（dir）时按那个文件夹查
            assert_eq!(outcome(&h_create_site(&sh, &ask("乙站", "", "", true)).await), want(400, code::BAD_REQUEST));
            assert_eq!(outcome(&h_create_site(&sh, &ask("丁站", "乙站", "ALL", true)).await), want(400, code::BAD_REQUEST));
            assert!(!root.join(sites::SITES_DIR).exists(), "被拒绝的请求不该建出 sites 文件夹");
            assert_eq!(program_hashes(&root), before, "安装根里的程序不该有改动");
            assert!(lock(&sh.default_site.jobs).active_id().is_none(), "被拒绝的请求不该留下任务");

            // 清单里有的照常过，不分大小写（带斜杠的名字过不了前面的写法校验，到不了这一步）
            for ok in ["MASTER", "master", "pipe"] {
                let resp = h_create_site(&sh, &ask("乙站", "", ok, true)).await;
                assert_eq!(resp.status, 200, "{ok}：{}", String::from_utf8_lossy(&resp.body));
            }
            // 读不出清单的不在这一步拦：根目录下没有这个工程
            let resp = h_create_site(&sh, &ask("丙站", "", "ALL", true)).await;
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
            agent.shutdown().await;
        });
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&e3d);
    }

    /// 还没落到盘上的也算占着：别的站点正在保存的工程参数（任务收下了，后端还没写完），正在新建、还没登记的站点要的名字、
    /// 工程代号和端口。保存结束、新建登记完（或者没建成），就不再另算。
    /// 这些时刻从外面掐不准，这里直接往任务表和「正在新建」里放。
    #[test]
    fn what_is_being_saved_or_created_counts_as_taken() {
        use proto::site_error_code as sc;
        /// 模拟的默认站点现在的工程名。
        const HOME: &str = "AvevaMarineSample";
        /// 乙站建的时候要的那组端口，和谁都不撞的另外两组。
        const B_PORTS: [u16; 4] = [8209, 8222, 9298, 3300];
        const NEXT_PORTS: [u16; 4] = [8309, 8322, 9398, 3400];
        const FREE_PORTS: [u16; 4] = [8409, 8422, 9498, 3500];
        let root = packaged_root("pending");
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.protect_token_file = false;
        cfg.write_agent_log = false;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let backend = crate::mock::MockBackend::new(crate::mock::MockOptions { start: proto::FixtureName::Stopped, ..Default::default() });
            let agent = start_agent_with_factory(cfg, Box::new(backend), crate::mock::backend_factory()).await.unwrap();
            let sh = agent.shared.clone();
            let home = sh.default_site.clone();
            wait_until("默认站点采到第一份状态", || home.stack().is_some()).await;

            // 先真的建一个站点「乙站」（工程代号 2002）。登记完，「正在新建」里就不再记着它
            let resp = h_create_site(&sh, &post_sites(&agent, new_site(false))).await;
            assert_eq!(resp.status, 202, "{}", String::from_utf8_lossy(&resp.body));
            wait_until("乙站建好", || home.active_job_id().is_none() && sh.other_sites().len() == 1).await;
            let b = sh.other_sites().remove(0);
            wait_until("乙站采到第一份状态", || b.stack().is_some()).await;
            assert!(lock(&sh.creating).is_none(), "登记完就不再另记");
            // 乙站的工程名建好就锁了：换名字被拒绝。默认站点的工程名还是包里带的那个样例名，没锁
            assert!(project_name_locked(&sh, &b) && !project_name_locked(&sh, &home));
            assert_eq!(outcome(&save_project(&sh, &agent, &b, "丙站", "2002").await), want(409, sc::SITE_NAME_READONLY));
            let b_config = site_paths::stack_toml(&b.root);
            let b_before = store::file_sha256(&b_config).unwrap();

            // ① 默认站点正在保存工程参数（工程名「丙站」、代号 3003）：任务在跑，盘上还没有
            let id = lock(&home.jobs).create_local(saving("丙站", "3003"));
            assert_eq!(outcome(&check_new(&sh, &agent, "丙站", "5005", NEXT_PORTS).await), want(409, sc::SITE_EXISTS), "新建要的名字正被保存着");
            assert_eq!(outcome(&check_new(&sh, &agent, "丁站", "3003", NEXT_PORTS).await), want(409, sc::SITE_CODE_TAKEN), "新建要的代号正被保存着");
            assert_eq!(outcome(&save_project(&sh, &agent, &b, "乙站", "3003").await), want(409, sc::SITE_CODE_TAKEN), "别的站点改成正被保存着的代号");
            lock(&home.jobs).finish_local(id, 0, "结束".into(), None);
            // 保存结束了：不再另算（真的后端这时已经写进了盘，照盘上的对；模拟的不写盘）
            let resp = check_new(&sh, &agent, "丙站", "3003", NEXT_PORTS).await;
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));

            // ② 乙站正在保存工程参数（代号改成 4004）
            let id = lock(&b.jobs).create_local(saving("乙站", "4004"));
            assert_eq!(outcome(&save_project(&sh, &agent, &home, HOME, "4004").await), want(409, sc::SITE_CODE_TAKEN), "默认站点改成正被保存着的代号");
            assert_eq!(outcome(&check_new(&sh, &agent, "丁站", "4004", NEXT_PORTS).await), want(409, sc::SITE_CODE_TAKEN));
            // 它盘上的那个代号也还占着
            assert_eq!(outcome(&save_project(&sh, &agent, &home, HOME, "2002").await), want(409, sc::SITE_CODE_TAKEN));
            // 自己正在保存的不算撞了自己：轮到它自己再提交时，回的是「忙」
            assert_eq!(refusal(&save_project(&sh, &agent, &b, "乙站", "4004").await), (409, "busy".to_string(), Some(id)));
            lock(&b.jobs).finish_local(id, 0, "结束".into(), None);

            // ③ 有个站点「丁站」正在新建、还没登记：它要的名字、代号、端口都算占着
            *lock(&sh.creating) = Some(sites::SiteClaim { name: "丁站".into(), is_default: false, code: "4004".into(), ports: NEXT_PORTS, protect_ports: Vec::new() });
            assert_eq!(outcome(&save_ports(&sh, &agent, &home, [NEXT_PORTS[0], 18022, 19098, 13100]).await), want(409, sc::SITE_PORT_CONFLICT), "默认站点改端口");
            assert_eq!(outcome(&save_ports(&sh, &agent, &b, [B_PORTS[0], B_PORTS[1], B_PORTS[2], NEXT_PORTS[3]]).await), want(409, sc::SITE_PORT_CONFLICT), "乙站改端口");
            assert_eq!(outcome(&save_project(&sh, &agent, &home, "丁站", "1516").await), want(409, sc::SITE_EXISTS), "默认站点改工程名");
            assert_eq!(outcome(&save_project(&sh, &agent, &home, HOME, "4004").await), want(409, sc::SITE_CODE_TAKEN), "默认站点改代号");
            assert_eq!(outcome(&save_project(&sh, &agent, &b, "乙站", "4004").await), want(409, sc::SITE_CODE_TAKEN), "乙站改代号");
            assert_eq!(outcome(&check_new(&sh, &agent, "戊站", "4004", FREE_PORTS).await), want(409, sc::SITE_CODE_TAKEN), "再新建一个：代号");
            assert_eq!(outcome(&check_new(&sh, &agent, "戊站", "5005", NEXT_PORTS).await), want(409, sc::SITE_PORT_CONFLICT), "再新建一个：端口");
            assert_eq!(store::file_sha256(&b_config).unwrap(), b_before, "被拒绝的保存没有动乙站的配置");
            assert_eq!(sh.other_sites().len(), 1, "没有多出站点");

            // 没建成（或者登记完）就清掉：那组端口又能用了，乙站改过去，写的是它自己的配置
            *lock(&sh.creating) = None;
            let resp = save_ports(&sh, &agent, &b, NEXT_PORTS).await;
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
            assert_eq!(sites::read_claim(&b.root, false).ports, NEXT_PORTS);
            // 现在这组端口写在乙站的配置里：默认站点照样拿不走；乙站腾出来的那一组，新建又能用了
            assert_eq!(outcome(&save_ports(&sh, &agent, &home, [NEXT_PORTS[0], 18022, 19098, 13100]).await), want(409, sc::SITE_PORT_CONFLICT));
            let resp = check_new(&sh, &agent, "戊站", "5005", B_PORTS).await;
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
            agent.shutdown().await;
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 新建站点、已有的站点改配置被拒绝的原因各回什么状态和错误码。
    #[test]
    fn each_refusal_has_its_own_status_and_code() {
        use sites::SiteError as E;
        let cases: [(E, u16, &str); 11] = [
            (E::NameInvalid("空的".into()), 400, "site_name_invalid"),
            (E::PathTooLong { len: 300 }, 400, "site_path_too_long"),
            (E::NameTaken { name: "甲站".into() }, 409, "site_exists"),
            (E::CodeTaken { code: "2001".into(), by: "甲站".into() }, 409, "site_code_taken"),
            (E::Ports(Vec::new()), 409, "site_port_conflict"),
            (E::DirExists { dir: "甲站".into() }, 409, "site_dir_exists"),
            (E::NameReadOnly { name: "甲站".into() }, 409, "site_name_readonly"),
            (E::NotManaged("没有清单".into()), 409, "not_managed"),
            (E::DiskFull { need: 2, free: 1 }, 507, "disk_full"),
            (E::Registry("读不懂".into()), 500, "internal"),
            (E::Create("建不了".into()), 500, "internal"),
        ];
        for (e, status, word) in cases {
            assert_eq!(site_refusal(&e), (status, word), "{e}");
        }
    }

    /// 生成配置时的出错信息进任务结果之前：带着配置文件内容的整句换掉，别的原样留着。
    #[test]
    fn memory_override_is_one_confirmed_up_only() {
        let mut request = JobRequest {
            kind: JobKindName::Up, args: JobArgs { allow_low_memory_once: Some(true), ..Default::default() },
            note: String::new(), confirm: false
        };
        assert!(needs_confirm(&request, None));
        assert_eq!(plan(&request).unwrap().1, [BackendCommand::UpLowMemoryOnce]);
        request.kind = JobKindName::Doctor;
        assert!(plan(&request).is_err());
        request.kind = JobKindName::Up;
        request.args = JobArgs::default();
        assert!(!needs_confirm(&request, None));
        assert_eq!(plan(&request).unwrap().1, [BackendCommand::Up]);
    }

    #[test]
    fn config_errors_never_carry_file_content_into_the_job_result() {
        let given = |text: Option<&str>| stackcfg::ServicesPortUpdate { database_password: text.map(str::to_string), ..Default::default() };
        let hidden = "详情里带着配置文件的内容，这里不显示";
        let plain = "生成的配置读回来和填的不一样（名字或端口）";
        for services in [given(Some("s3-样例")), given(Some("")), given(None)] {
            assert_eq!(hide_config_text(plain.into(), &services), plain);
            // 解析器把出错的那一行引了出来（占好几行）、提到那个配置项的：给没给登录信息都换掉
            assert_eq!(hide_config_text("解析 stack.toml 失败: TOML parse error at line 3, column 1\n  |\n3 | x = \"y\"".into(), &services), hidden);
            assert_eq!(hide_config_text("database.Password 不合规矩".into(), &services), hidden);
        }
        // 带着这次给的那一串的
        assert_eq!(hide_config_text("写不进去：s3-样例".into(), &given(Some("s3-样例"))), hidden);
        let rs_given = stackcfg::ServicesPortUpdate {
            rs_plat_ukey: Some("ukey-secret-val".into()),
            rs_puhua_database_password: Some("ph-secret-val".into()),
            rs_mysql_password: Some("my-secret-val".into()),
            ..Default::default()
        };
        assert_eq!(hide_config_text("plat_ukey 写错了".into(), &rs_given), hidden);
        assert_eq!(hide_config_text("令牌是 ukey-secret-val".into(), &rs_given), hidden);
        assert_eq!(hide_config_text("布置平台密码是 ph-secret-val".into(), &rs_given), hidden);
        assert_eq!(hide_config_text("MySQL 密码是 my-secret-val".into(), &rs_given), hidden);
    }

    #[test]
    fn long_lists_are_cut_short() {
        let list: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        assert_eq!(first_few(&list, 3), "a、b、c");
        assert_eq!(first_few(&list, 2), "a、b 等共 3 个");
        assert_eq!(first_few(&[], 2), "");
    }

    /// 守护做的事进审计：来源 `local`、客户端「守护」，安装根这个站点不写 `site`；字段和请求来的那种一样。
    #[test]
    fn audit_local_writes_local_and_the_watchdog_as_the_client() {
        let root = std::env::temp_dir().join(format!("deploy-agent-audit-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.protect_token_file = false;
        cfg.write_agent_log = false;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let backend = crate::mock::MockBackend::new(crate::mock::MockOptions::default());
            let agent = start_agent(cfg, Box::new(backend)).await.unwrap();
            let sh = agent.shared.clone();
            sh.audit_local(&sh.default_site, "watchdog.restart", serde_json::json!({ "service": "rs_server", "pid": 4321 }), Some(7), "accepted");
            let text = std::fs::read_to_string(sh.cfg.audit_path()).unwrap();
            let last: serde_json::Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
            assert_eq!((last["from_ip"].as_str(), last["client"].as_str()), (Some("local"), Some(crate::watchdog::BY)));
            assert_eq!((last["action"].as_str(), last["args"]["service"].as_str(), last["job_id"].as_u64(), last["result"].as_str()), (Some("watchdog.restart"), Some("rs_server"), Some(7), Some("accepted")));
            assert!(last.get("site").is_none(), "安装根这个站点不写 site");
            assert!(last["confirm"].is_null());
            agent.shutdown().await;
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn db_hex_mock_returns_formatted_hex_and_validates_params() {
        let root = std::env::temp_dir().join(format!("deploy-agent-db-hex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.protect_token_file = false;
        cfg.write_agent_log = false;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let backend = crate::mock::MockBackend::new(crate::mock::MockOptions::default());
            let agent = start_agent(cfg, Box::new(backend)).await.unwrap();
            let site = agent.shared.default_site.clone();

            let bad_req = Request {
                method: "GET".into(),
                path: proto::paths::DB_HEX.into(),
                raw_path: proto::paths::DB_HEX.into(),
                site: None,
                query: Vec::new(),
                headers: Vec::new(),
                body: Vec::new(),
                peer: "127.0.0.1:50000".parse().unwrap(),
                local: agent.local_addr(),
            };
            let bad_resp = h_db_hex(&site, &bad_req).await;
            assert_eq!(bad_resp.status, 400);

            let ok_req = Request {
                query: vec![("dbnum".into(), "5100".into()), ("page".into(), "47".into())],
                ..bad_req
            };
            let ok_resp = h_db_hex(&site, &ok_req).await;
            assert_eq!(ok_resp.status, 200);
            let parsed: serde_json::Value = serde_json::from_slice(&ok_resp.body).expect("json");
            assert_eq!(parsed["state"], "ok");
            assert_eq!(parsed["dbnum"], 5100);
            assert_eq!(parsed["offset_hex"], "0x00017800");
            assert!(parsed["lines"][0]["hex"].as_str().unwrap_or("").starts_with("ff ff ff ff"));
            assert_eq!(allowed(&["v1", "db-hex"]), Some("GET"));

            agent.shutdown().await;
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn db_hex_checks_failure_id_and_view_and_the_mock_tells_captured_from_current() {
        let root = std::env::temp_dir().join(format!("deploy-agent-db-hex-failure-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.protect_token_file = false;
        cfg.write_agent_log = false;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let backend = crate::mock::MockBackend::new(crate::mock::MockOptions::default());
            let agent = start_agent(cfg, Box::new(backend)).await.unwrap();
            let site = agent.shared.default_site.clone();
            let req = |query: &[(&str, &str)]| Request {
                method: "GET".into(),
                path: proto::paths::DB_HEX.into(),
                raw_path: proto::paths::DB_HEX.into(),
                site: None,
                query: query.iter().map(|&(k, v)| (k.to_string(), v.to_string())).collect(),
                headers: Vec::new(),
                body: Vec::new(),
                peer: "127.0.0.1:50000".parse().unwrap(),
                local: agent.local_addr(),
            };
            let body = |b: &[u8]| serde_json::from_slice::<serde_json::Value>(b).expect("json");
            let id = "bf-20261203T130914.123-5100-1";
            let too_long = "a".repeat(65);
            for bad in [
                vec![("dbnum", "5100"), ("failure_id", "bf 1")],
                vec![("dbnum", "5100"), ("failure_id", too_long.as_str())],
                vec![("dbnum", "5100"), ("failure_id", id), ("view", "later")],
            ] {
                assert_eq!(h_db_hex(&site, &req(&bad)).await.status, 400, "{bad:?}");
            }

            let captured = body(&h_db_hex(&site, &req(&[("dbnum", "5100"), ("failure_id", id)])).await.body);
            assert_eq!((captured["state"].as_str(), captured["source"].as_str(), captured["failure_id"].as_str()), (Some("ok"), Some("captured"), Some(id)));
            assert!(captured["captured_at"].as_str().is_some_and(|t| !t.is_empty()));
            assert_eq!(captured["truncated"], false);
            let asked = body(&h_db_hex(&site, &req(&[("dbnum", "5100"), ("failure_id", id), ("view", "captured")])).await.body);
            assert_eq!(asked["source"], "captured");

            let current = body(&h_db_hex(&site, &req(&[("dbnum", "5100"), ("failure_id", id), ("view", "current"), ("page", "3")])).await.body);
            assert_eq!((current["source"].as_str(), current["failure_id"].as_str(), current["page"].as_u64()), (Some("current"), Some(id), Some(3)));
            assert!(current.get("captured_at").is_none());

            let plain = body(&h_db_hex(&site, &req(&[("dbnum", "5100"), ("view", "captured")])).await.body);
            assert_eq!(plain["source"], "current", "没有记录号就没有失败时的字节");
            assert!(plain.get("failure_id").is_none());

            agent.shutdown().await;
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 守护交的任务怎么算起好了：只有做完、退出码 0；别的都算没起来，带上任务自己的那句话。
    #[test]
    fn a_watchdog_job_counts_as_started_only_when_done_with_exit_code_zero() {
        let job = |state: proto::JobState, exit_code: Option<i32>, message: &str| proto::JobInfo { state, exit_code, message: message.into(), ..Default::default() };
        assert_eq!(job_outcome(&job(proto::JobState::Done, Some(0), "rs-server 已启动")), (true, "已起好".to_string()));
        assert_eq!(job_outcome(&job(proto::JobState::Done, Some(1), "rs-server 没起来")), (false, "退出码 1：rs-server 没起来".to_string()));
        assert_eq!(job_outcome(&job(proto::JobState::Rejected, None, "")), (false, "后端没接".to_string()));
        assert_eq!(job_outcome(&job(proto::JobState::Cancelled, None, "")), (false, "取消了".to_string()));
        assert_eq!(job_outcome(&job(proto::JobState::Lost, None, "后端 30 秒内没有开始这个任务")), (false, "没等到结果：后端 30 秒内没有开始这个任务".to_string()));
        let (ok, text) = job_outcome(&job(proto::JobState::Done, Some(2), &"很长".repeat(300)));
        assert!(!ok);
        assert_eq!(text.chars().count(), 200, "太长的截掉");
    }

    #[test]
    fn redact_keeps_codebook_logs_while_hiding_real_passwords() {
        let kws: Vec<String> = crate::config::DEFAULT_REDACT_KEYWORDS
            .iter()
            .map(|s| s.to_string())
            .collect();
        let codebook_ok = "[2026-11-27 16:00:00] INFO [startup] 成功加载布置密码本映射表".to_string();
        assert_eq!(redact(codebook_ok.clone(), &kws), codebook_ok);
        let codebook_warn = "[2026-11-27 16:00:00] WARN [preview] assemble_bran: 密码本为空".to_string();
        assert_eq!(redact(codebook_warn.clone(), &kws), codebook_warn);

        let real_pwd = "密码本失败，数据库密码=123456".to_string();
        assert_eq!(redact(real_pwd, &kws), "（这一行可能含账号信息，已隐去）");
        let v_pwd = "v_password=secret".to_string();
        assert_eq!(redact(v_pwd, &kws), "（这一行可能含账号信息，已隐去）");
    }

    #[test]
    fn redact_does_not_hide_codebook_word_but_hides_real_password() {
        let keywords: Vec<String> = crate::config::DEFAULT_REDACT_KEYWORDS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let codebook_ok = "已加载电缆密码本 (2 条)".to_string();
        assert_eq!(redact(codebook_ok.clone(), &keywords), codebook_ok);
        let codebook_warn = "[2026-11-27 12:00:00] WARN [startup] 密码本未加载".to_string();
        assert_eq!(redact(codebook_warn.clone(), &keywords), codebook_warn);

        assert_eq!(redact("连接密码=secret".to_string(), &keywords), "（这一行可能含账号信息，已隐去）");
        assert_eq!(redact("已加载密码本，连接密码=secret".to_string(), &keywords), "（这一行可能含账号信息，已隐去）");
        assert_eq!(redact("UPDATE USER:1 SET PASS='x'".to_string(), &keywords), "（这一行可能含账号信息，已隐去）");
        assert_eq!(redact("v_password = root".to_string(), &keywords), "（这一行可能含账号信息，已隐去）");
    }

    #[test]
    fn pending_ports_on_default_site_blocks_other_site_claim() {
        let root = packaged_root("pending-ports");
        std::fs::create_dir_all(root.join("sites/site-b")).unwrap();
        std::fs::write(root.join("stack.toml"), PACKAGED_CONFIG).unwrap();
        let reg = sites::Registry {
            version: sites::REGISTRY_VERSION,
            sites: vec![sites::SiteEntry { name: "site-b".into(), dir: "site-b".into(), created_at: String::new(), created_version: String::new() }],
        };
        sites::save_registry(&root, &reg).unwrap();
        std::fs::write(
            root.join("sites/site-b/stack.toml"),
            "[project]\ne3d_root = \"\"\nname = \"site-b\"\ncode = 2002\ne3d_version = \"2.1\"\nmdb = \"ALL\"\n[database]\nport = 8109\n[backend]\nport = 8122\n[rs_server]\nport = 9198\n[frontend]\nport = 3200\n",
        )
        .unwrap();

        let mut cfg = AgentConfig::new(&root);
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.protect_token_file = false;
        cfg.write_agent_log = false;
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let backend = crate::mock::MockBackend::new(crate::mock::MockOptions { start: proto::FixtureName::Stopped, ..Default::default() });
            let agent = start_agent_with_factory(cfg, Box::new(backend), crate::mock::backend_factory()).await.unwrap();
            *lock(&agent.shared.default_site.pending_ports) = Some([8009, 8022, 19098, 3100]);
            let other = agent.shared.other_sites().into_iter().next().unwrap();
            let res = check_site_change(&agent.shared, &other, &SiteChange::Ports([8109, 8122, 19098, 3200]));
            assert!(matches!(res, Err(sites::SiteError::Ports(_))), "{res:?}");

            *lock(&agent.shared.default_site.pending_ports) = None;
            let res_after = check_site_change(&agent.shared, &other, &SiteChange::Ports([8109, 8122, 19098, 3200]));
            assert!(res_after.is_ok(), "{res_after:?}");

            agent.shutdown().await;
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn send_backend_json_get_omits_body_headers_and_stops_at_content_length() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req_text = String::from_utf8_lossy(&req_buf[..n]).to_string();
                let body = r#"{"ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                // 故意保持连接打开，验证客户端收齐 Content-Length 后立即返回而非卡死等待 EOF。
                tokio::time::sleep(Duration::from_secs(3)).await;
                req_text
            });

            let (status, text) = send_backend_json("GET", port, "/api/v1/health", "", Duration::from_secs(1))
                .await
                .expect("GET 应按 Content-Length 立即完成");
            assert_eq!(status, 200);
            assert_eq!(text, r#"{"ok":true}"#);

            let req_text = server.await.unwrap();
            assert!(req_text.starts_with("GET /api/v1/health HTTP/1.1\r\n"), "{req_text}");
            assert!(!req_text.to_ascii_lowercase().contains("content-length:"), "{req_text}");
            assert!(!req_text.to_ascii_lowercase().contains("content-type:"), "{req_text}");
        });
    }

    #[test]
    fn send_backend_json_decodes_chunked_without_waiting_for_eof() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let _server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await.unwrap();
                sock.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1,\r\n")
                    .await
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                sock.write_all(b"6\r\n\"b\":2}\r\n0\r\n\r\n").await.unwrap();
                tokio::time::sleep(Duration::from_secs(3)).await;
            });

            let (status, text) = send_backend_json("GET", port, "/api/v1/dbnums", "", Duration::from_secs(1))
                .await
                .expect("分块响应应在末块后立即完成");
            assert_eq!(status, 200);
            assert_eq!(text, r#"{"a":1,"b":2}"#);
        });
    }

    #[test]
    fn send_backend_json_post_sends_json_headers_and_reads_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let payload = r#"{"dbnum":7352}"#;
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req_text = String::from_utf8_lossy(&req_buf[..n]).to_string();
                let resp_body = r#"{"accepted":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                req_text
            });

            let (status, text) = send_backend_json("POST", port, "/api/v1/increment", payload, Duration::from_secs(1))
                .await
                .expect("POST 应正常返回");
            assert_eq!(status, 200);
            assert_eq!(text, r#"{"accepted":true}"#);

            let req_text = server.await.unwrap();
            let lower = req_text.to_ascii_lowercase();
            assert!(lower.contains("content-type: application/json\r\n"), "{req_text}");
            assert!(lower.contains(&format!("content-length: {}\r\n", payload.len())), "{req_text}");
            assert!(req_text.ends_with(payload), "{req_text}");
        });
    }

    #[test]
    fn chunked_decoder_streams_byte_by_byte_with_extensions_trailers_and_many_small_chunks() {
        let stream = b"5;ext=1\r\nhello\r\n6;foo=bar\r\n world\r\n0;last=yes\r\nX-Check: 1\r\nX-Two: 2\r\n\r\n";
        let mut dec = ChunkedDecoder::new(64, 256);
        for (idx, b) in stream.iter().enumerate() {
            let done = dec.push(std::slice::from_ref(b)).unwrap();
            assert_eq!(done, idx + 1 == stream.len(), "byte index {idx}");
        }
        assert_eq!(dec.into_body(), b"hello world");

        let mut empty_dec = ChunkedDecoder::new(64, 64);
        assert!(empty_dec.push(b"0\r\n\r\n").unwrap());
        assert!(empty_dec.into_body().is_empty());

        let mut many_dec = ChunkedDecoder::new(8000, 256);
        for _ in 0..2000 {
            assert!(!many_dec.push(b"4\r\nabcd\r\n").unwrap());
        }
        assert!(many_dec.push(b"0\r\n\r\n").unwrap());
        let body = many_dec.into_body();
        assert_eq!(body.len(), 8000);
        assert!(body.chunks_exact(4).all(|c| c == b"abcd"));

        assert!(ChunkedDecoder::new(64, 64).push(b"+5\r\nhello\r\n0\r\n\r\n").is_err());
        assert!(ChunkedDecoder::new(64, 64).push(b"5\r\nhelloXX").is_err());
        assert!(ChunkedDecoder::new(64, 4).push(b"5;extension=too_long\r\n").is_err());
        assert!(ChunkedDecoder::new(4, 64).push(b"5\r\nhello\r\n0\r\n\r\n").is_err());
    }

    #[test]
    fn send_backend_json_rejects_bad_request_line_and_conflicting_content_length() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        rt.block_on(async {
            for (bad_method, bad_path) in [("GET\r\nX", "/ok"), ("GET ", "/ok"), ("", "/ok"), ("GET", "/bad path"), ("GET", "/bad\r\n")] {
                let err = send_backend_json(bad_method, 1, bad_path, "", Duration::from_millis(200))
                    .await
                    .unwrap_err();
                assert!(err.contains("非法"), "unexpected error for ({bad_method:?}, {bad_path:?}): {err}");
            }

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let (mut s1, _) = listener.accept().await.unwrap();
                let mut b = [0u8; 512];
                let _ = s1.read(&mut b).await.unwrap();
                s1.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 10\r\n\r\nhello")
                    .await
                    .unwrap();

                let (mut s2, _) = listener.accept().await.unwrap();
                let _ = s2.read(&mut b).await.unwrap();
                s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: +5\r\n\r\nhello")
                    .await
                    .unwrap();

                let (mut s3, _) = listener.accept().await.unwrap();
                let _ = s3.read(&mut b).await.unwrap();
                s3.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
                tokio::time::sleep(Duration::from_secs(2)).await;
            });

            let err_conflict = send_backend_json("GET", port, "/c", "", Duration::from_secs(1))
                .await
                .unwrap_err();
            assert!(err_conflict.contains("冲突"), "{err_conflict}");

            let err_plus = send_backend_json("GET", port, "/p", "", Duration::from_secs(1))
                .await
                .unwrap_err();
            assert!(err_plus.contains("非法"), "{err_plus}");

            let (st_204, body_204) = send_backend_json("GET", port, "/n", "", Duration::from_secs(1))
                .await
                .expect("204 无需等待 EOF");
            assert_eq!(st_204, 204);
            assert!(body_204.is_empty());
        });
    }
}

const MAX_BACKEND_HEAD_BYTES: usize = 64 * 1024;
const MAX_BACKEND_BODY_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChunkedState {
    SizeLine,
    Data { remaining: usize },
    DataCrlf,
    Trailers,
    Done,
}

/// 游标增量解析 `Transfer-Encoding: chunked` 正文；每个输入字节仅扫描与拷贝一次。
struct ChunkedDecoder {
    state: ChunkedState,
    pending: Vec<u8>,
    out: Vec<u8>,
    max_body_bytes: usize,
    max_meta_bytes: usize,
    trailer_bytes: usize,
}

impl ChunkedDecoder {
    fn new(max_body_bytes: usize, max_meta_bytes: usize) -> Self {
        Self {
            state: ChunkedState::SizeLine,
            pending: Vec::new(),
            out: Vec::new(),
            max_body_bytes,
            max_meta_bytes,
            trailer_bytes: 0,
        }
    }

    fn push(&mut self, incoming: &[u8]) -> Result<bool, String> {
        if !incoming.is_empty() {
            self.pending.extend_from_slice(incoming);
        }
        let mut pos = 0;
        loop {
            match self.state {
                ChunkedState::Done => break,
                ChunkedState::SizeLine => {
                    let Some(rel) = self.pending[pos..].windows(2).position(|w| w == b"\r\n") else {
                        if self.pending.len() - pos > self.max_meta_bytes {
                            return Err("后端分块响应头过长".to_string());
                        }
                        break;
                    };
                    if rel > self.max_meta_bytes {
                        return Err("后端分块响应头过长".to_string());
                    }
                    let line = std::str::from_utf8(&self.pending[pos..pos + rel])
                        .map_err(|_| "后端分块响应头包含非 UTF-8 字节".to_string())?;
                    let hex = line.split(';').next().unwrap_or("").trim();
                    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(format!("后端分块响应大小非法：{hex}"));
                    }
                    let size = usize::from_str_radix(hex, 16)
                        .map_err(|_| format!("后端分块响应大小溢出：{hex}"))?;
                    pos += rel + 2;
                    if size == 0 {
                        self.state = ChunkedState::Trailers;
                    } else if size > self.max_body_bytes.saturating_sub(self.out.len()) {
                        return Err("后端分块响应正文超过大小限制".to_string());
                    } else {
                        self.state = ChunkedState::Data { remaining: size };
                    }
                }
                ChunkedState::Data { remaining } => {
                    let avail = self.pending.len() - pos;
                    if avail == 0 {
                        break;
                    }
                    let take = avail.min(remaining);
                    self.out.extend_from_slice(&self.pending[pos..pos + take]);
                    pos += take;
                    if take == remaining {
                        self.state = ChunkedState::DataCrlf;
                    } else {
                        self.state = ChunkedState::Data { remaining: remaining - take };
                        break;
                    }
                }
                ChunkedState::DataCrlf => {
                    if self.pending.len() - pos < 2 {
                        break;
                    }
                    if &self.pending[pos..pos + 2] != b"\r\n" {
                        return Err("后端分块响应缺少块尾 CRLF".to_string());
                    }
                    pos += 2;
                    self.state = ChunkedState::SizeLine;
                }
                ChunkedState::Trailers => {
                    let Some(rel) = self.pending[pos..].windows(2).position(|w| w == b"\r\n") else {
                        if self.trailer_bytes.saturating_add(self.pending.len() - pos) > self.max_meta_bytes {
                            return Err("后端分块响应尾部过长".to_string());
                        }
                        break;
                    };
                    let line_len = rel.saturating_add(2);
                    self.trailer_bytes = self.trailer_bytes.saturating_add(line_len);
                    if self.trailer_bytes > self.max_meta_bytes {
                        return Err("后端分块响应尾部过长".to_string());
                    }
                    pos += line_len;
                    if rel == 0 {
                        self.state = ChunkedState::Done;
                        break;
                    }
                }
            }
        }
        if pos > 0 {
            self.pending.drain(..pos);
        }
        Ok(self.state == ChunkedState::Done)
    }

    fn into_body(self) -> Vec<u8> {
        self.out
    }
}

/// 向本机后端发一个短 HTTP/1.1 请求（JSON 请求体），返回 `(HTTP 状态码, 响应正文)`。
/// `path` 可以带查询串。只连 `127.0.0.1`。
pub(crate) async fn send_backend_json(method: &str, port: u16, path: &str, body: &str, read_timeout: Duration) -> Result<(u16, String), String> {
    send_local_json(method, port, path, body, read_timeout, None).await
}

pub(crate) async fn send_local_json(method: &str, port: u16, path: &str, body: &str, read_timeout: Duration, bearer: Option<&str>) -> Result<(u16, String), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let authorization = match bearer {
        None => String::new(),
        Some(token) if method == "POST" && matches!(path,
            "/auth/model-ticket" | "/auth/logout" | "/api/v1/site-access/check" |
            "/api/v1/queue/resume" | "/api/v1/update/execute" | "/api/v1/queue/pause")
            && crate::model_pair::valid_bearer(token) => format!("Authorization: Bearer {token}\r\n"),
        Some(_) => return Err("授权请求参数无效".into()),
    };
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("后端请求方法非法".to_string());
    }
    if path.is_empty() || !path.bytes().all(|b| b >= 0x21 && b != 0x7f) {
        return Err("后端请求路径非法".to_string());
    }
    let addr = format!("127.0.0.1:{port}");
    let mut stream = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(&addr))
        .await
        .map_err(|_| format!("连接后端 {addr} 超时"))?
        .map_err(|e| format!("连接后端 {addr} 失败：{e}"))?;
    let _ = stream.set_nodelay(true);
    let include_body_headers = !body.is_empty() || !matches!(method.to_ascii_uppercase().as_str(), "GET" | "HEAD");
    let req = if include_body_headers {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{authorization}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
    };
    tokio::time::timeout(Duration::from_secs(5), stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| "向后端发送请求超时".to_string())?
        .map_err(|e| format!("向后端发送请求失败：{e}"))?;

    let deadline = tokio::time::Instant::now() + read_timeout;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = vec![0u8; 64 * 1024];
    let (status, head_len, content_length, chunked) = loop {
        let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .map_err(|_| "等待后端响应超时".to_string())?
            .map_err(|e| format!("读取后端响应失败：{e}"))?;
        if n == 0 {
            return Err("后端未返回完整响应头即断开连接".to_string());
        }
        buf.extend_from_slice(&chunk[..n]);
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut resp = httparse::Response::new(&mut headers);
        match resp.parse(&buf) {
            Ok(httparse::Status::Complete(head_len)) => {
                let status = resp.code.unwrap_or(500);
                let mut content_length: Option<usize> = None;
                let mut last_transfer_encoding: Option<String> = None;
                for header in resp.headers.iter() {
                    if header.name.eq_ignore_ascii_case("content-length") {
                        let val = std::str::from_utf8(header.value)
                            .map_err(|_| "后端响应 Content-Length 包含非 UTF-8 字节".to_string())?
                            .trim();
                        if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(format!("后端响应 Content-Length 非法：{val}"));
                        }
                        let len = val
                            .parse::<usize>()
                            .map_err(|_| format!("后端响应 Content-Length 溢出：{val}"))?;
                        if let Some(prev) = content_length
                            && prev != len
                        {
                            return Err("后端响应存在冲突的 Content-Length 头".to_string());
                        }
                        content_length = Some(len);
                    } else if header.name.eq_ignore_ascii_case("transfer-encoding") {
                        let val = std::str::from_utf8(header.value)
                            .map_err(|_| "后端响应 Transfer-Encoding 包含非 UTF-8 字节".to_string())?;
                        for token in val.split(',').map(str::trim).filter(|t| !t.is_empty()) {
                            last_transfer_encoding = Some(token.to_ascii_lowercase());
                        }
                    }
                }
                let chunked = last_transfer_encoding.as_deref() == Some("chunked");
                if chunked {
                    content_length = None;
                }
                break (status, head_len, content_length, chunked);
            }
            Ok(httparse::Status::Partial) => {
                if buf.len() > MAX_BACKEND_HEAD_BYTES {
                    return Err("后端响应头过长".to_string());
                }
            }
            Err(_) => return Err("后端返回了无法解析的 HTTP 响应".to_string()),
        }
    };

    if method.eq_ignore_ascii_case("HEAD") || matches!(status, 100..=199 | 204 | 304) {
        return Ok((status, String::new()));
    }

    let mut resp_body = buf.split_off(head_len);
    if chunked {
        let mut decoder = ChunkedDecoder::new(MAX_BACKEND_BODY_BYTES, MAX_BACKEND_HEAD_BYTES);
        if decoder.push(&resp_body)? {
            return Ok((status, String::from_utf8_lossy(&decoder.into_body()).into_owned()));
        }
        loop {
            let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
                .await
                .map_err(|_| "等待后端响应超时".to_string())?
                .map_err(|e| format!("读取后端响应失败：{e}"))?;
            if n == 0 {
                return Err("后端分块响应未收全即断开连接".to_string());
            }
            if decoder.push(&chunk[..n])? {
                return Ok((status, String::from_utf8_lossy(&decoder.into_body()).into_owned()));
            }
        }
    }

    if let Some(expected_len) = content_length {
        if expected_len > MAX_BACKEND_BODY_BYTES {
            return Err("后端响应正文超过大小限制".to_string());
        }
        loop {
            if resp_body.len() >= expected_len {
                resp_body.truncate(expected_len);
                return Ok((status, String::from_utf8_lossy(&resp_body).into_owned()));
            }
            let n = tokio::time::timeout_at(deadline, stream.read(&mut chunk))
                .await
                .map_err(|_| "等待后端响应超时".to_string())?
                .map_err(|e| format!("读取后端响应失败：{e}"))?;
            if n == 0 {
                return Err("后端响应正文未收全即断开连接".to_string());
            }
            resp_body.extend_from_slice(&chunk[..n]);
        }
    }

    loop {
        if resp_body.len() > MAX_BACKEND_BODY_BYTES {
            return Err("后端响应正文超过大小限制".to_string());
        }
        match tokio::time::timeout_at(deadline, stream.read(&mut chunk))
            .await
            .map_err(|_| "等待后端响应超时".to_string())?
        {
            Ok(0) => break,
            Ok(n) => resp_body.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset && !resp_body.is_empty() => break,
            Err(e) => return Err(format!("读取后端响应失败：{e}")),
        }
    }
    Ok((status, String::from_utf8_lossy(&resp_body).into_owned()))
}

async fn audit_run_route(sh: &Arc<Shared>, site: &Arc<Site>, req: &Request, tail: &[&str]) -> Response {
    let method = req.method.as_str();
    let valid = matches!((method,tail), ("GET", [] | [_] | [_, "findings" | "repair-plan" | "diff"]) | ("POST", [_, "cancel" | "repair"]));
    if !valid || tail.first().is_some_and(|id|id.len()>40 || !id.bytes().all(|b|b.is_ascii_digit())) {
        return err(404, code::NOT_FOUND, "无效复核操作");
    }
    if site.mock {
        return if tail.is_empty() {json(200,&serde_json::json!([]))} else {err(404,code::NOT_FOUND,"模拟站点没有持久报告")};
    }
    let (port,running)=backend_port_and_running(site);
    if !running {return err(409,code::BACKEND_DOWN,"后端未运行");}
    let mut path=format!("/api{}",req.path.trim_end_matches('/'));
    if tail.last()==Some(&"findings"){
        let offset=req.query("offset").and_then(|x|x.parse::<usize>().ok()).unwrap_or(0);
        let limit=req.query("limit").and_then(|x|x.parse::<usize>().ok()).unwrap_or(100).clamp(1,500);
        path.push_str(&format!("?offset={offset}&limit={limit}"));
    }
    let body=if tail.last()==Some(&"repair"){
        let value:serde_json::Value=match parse_body(req){Ok(v)=>v,Err(e)=>return e};
        value.to_string()
    }else{String::new()};
    match send_backend_json(method,port,&path,&body,Duration::from_secs(30)).await{
        Ok((status,text))=>{
            if method=="POST"{
                sh.audit(req,"rooms.audit_run",serde_json::json!({"run_id":tail[0],"action":tail[1]}),None,None,if status<300{"ok"}else{"rejected"});
            }
            match serde_json::from_str::<serde_json::Value>(&text){
                Ok(value)=>json(status,&value),
                Err(_)=>err(502,code::INTERNAL,"报告响应无效"),
            }
        }
        Err(e)=>err(502,code::INTERNAL,format!("复核请求失败：{e}")),
    }
}
