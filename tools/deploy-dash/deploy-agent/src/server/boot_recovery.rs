//! 一次 Windows 启动只生成一轮。站点清单与业务进程的实际状态分开，避免将启动失败当成手停。
use super::*;
use crate::boot::{self, Policy};
use proto::{ReasonCode, SvcState};
use serde::{Deserialize, Serialize};

const ACTION: &str = "boot.start";
const JOB_BY: &str = "开机恢复";
#[derive(Clone, Copy, Serialize, Deserialize, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Phase {
    #[default]
    Waiting,
    Starting,
    Verifying,
    Healthy,
    Disabled,
    Cancelled,
    Failed,
    Timeout,
}
impl Phase {
    fn pending(self) -> bool {
        matches!(self, Self::Waiting | Self::Starting | Self::Verifying)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Item {
    service: SvcName,
    phase: Phase,
    attempts: u8,
    retry_at: u64,
    job: Option<u64>,
    reason: String,
}
impl Item {
    fn new(service: SvcName) -> Self {
        Self {
            service,
            phase: Phase::Waiting,
            attempts: 0,
            retry_at: 0,
            job: None,
            reason: "等待首份状态".into(),
        }
    }
    fn mark(&mut self, phase: Phase, why: &str) {
        self.phase = phase;
        self.reason = why.into();
    }
    fn finished(&mut self, code: i32, now: u64) {
        match code {
            0 => {
                self.mark(Phase::Verifying, "等待健康确认");
                self.retry_at = now + 30;
            }
            20 => self.mark(Phase::Cancelled, "停止指令或启动条件已变更"),
            3 | 21 => {
                self.attempts = self.attempts.saturating_sub(1);
                self.retry_at = now + 5;
                self.mark(Phase::Waiting, "等待依赖、版本或站点锁");
            }
            _ if self.attempts >= 3 => self.mark(Phase::Failed, "启动连续失败 3 次，已停止自动尝试"),
            _ => {
                self.retry_at = now + if self.attempts < 2 { 30 } else { 120 };
                self.mark(Phase::Waiting, "启动失败，等待重试");
            }
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Target {
    name: String,
    dir: String,
    created_at: String,
    items: Vec<Item>,
    next_probe: u64,
    misses: u8,
}
impl Target {
    fn new(name: String, dir: String, created_at: String) -> Self {
        Self {
            name,
            dir,
            created_at,
            items: SvcName::ALL.into_iter().map(Item::new).collect(),
            next_probe: 0,
            misses: 0,
        }
    }
    fn pending(&self) -> bool {
        self.items.iter().any(|x| x.phase.pending())
    }
    fn block(&mut self, now: u64, why: &str) {
        if now < self.next_probe {
            return;
        }
        for item in &mut self.items {
            if item.phase.pending() {
                item.reason = why.into()
            }
        }
        self.next_probe = now + [5, 15, 30, 60][self.misses.min(3) as usize];
        self.misses = self.misses.saturating_add(1);
    }
    fn next(&mut self, sample: &watchdog::Sample, stopped: &[SvcName], external: bool, now: u64) -> Option<SvcName> {
        let mut candidate = None;
        for item in &mut self.items {
            let svc = item.service;
            if !item.phase.pending() {
                continue;
            }
            let Some(v) = sample.services.iter().find(|s| s.svc == svc) else {
                continue;
            };
            if !v.enabled || v.state == SvcState::Disabled || (svc == SvcName::Database && external) {
                item.mark(
                    Phase::Disabled,
                    if external && svc == SvcName::Database {
                        "外部数据库，仅探测"
                    } else {
                        "未启用"
                    },
                );
            } else if stopped.contains(&svc) {
                item.mark(Phase::Cancelled, "本轮已手动停止");
            } else if v.state == SvcState::Ok {
                item.mark(Phase::Healthy, "健康检查通过");
            } else if item.phase == Phase::Starting || now < item.retry_at {
                continue;
            } else if v.pid != 0 || v.reason == ReasonCode::PortTaken {
                item.reason = if v.reason == ReasonCode::PortTaken {
                    "端口冲突，请检查占用程序"
                } else {
                    "已有进程，等待健康检查"
                }
                .into();
            } else if state::dependencies(svc).iter().any(|d| {
                if *d == SvcName::Database && external {
                    return sample.services.iter().any(|s| s.svc == *d && s.enabled && s.state != SvcState::Ok);
                }
                !sample.services.iter().any(|s| s.svc == *d && s.state == SvcState::Ok)
            }) {
                item.reason = "等待依赖就绪".into();
            } else if item.attempts >= 3 {
                item.mark(Phase::Failed, "启动 3 次仍未就绪");
            } else if candidate.is_none() && sample.active_job.is_none() {
                candidate = Some(svc);
            }
        }
        candidate
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Round {
    v: u8,
    boot: u64,
    deadline: u64,
    cursor: usize,
    sites: Vec<Target>,
}
impl Round {
    fn pending(&self) -> bool {
        self.sites.iter().any(Target::pending)
    }
    fn expire(&mut self, now: u64) {
        if now >= self.deadline {
            for item in self.sites.iter_mut().flat_map(|s| s.items.iter_mut()).filter(|i| i.phase.pending()) {
                item.phase = Phase::Timeout;
                item.reason = format!("超过 30 分钟，已停止尝试。{}", item.reason);
            }
        }
    }
    fn open(root: &Path, install: &boot::Install, epoch: u64, now: u64) -> Result<Option<Self>, String> {
        if install.policy != Policy::AllEnabled || epoch == install.boot {
            return Ok(None);
        }
        if epoch <= install.installed_at || epoch > now {
            return Err("系统启动时间与安装记录冲突".into());
        }
        let old = boot::load::<Self>(&boot::gui(root, "boot-recovery.json"))?;
        if let Some(mut round) = old {
            if round.v != 1
                || round.boot == 0
                || round.cursor >= round.sites.len()
                || round.boot > epoch
                || round.deadline != round.boot.saturating_add(boot::WINDOW)
                || round.sites.is_empty()
                || round.sites.iter().enumerate().any(|(index, s)| {
                    (index == 0) != s.dir.is_empty()
                        || (!s.dir.is_empty() && sites::site_dir_name(&s.dir).ok().as_deref() != Some(&s.dir))
                        || s.items.len() != 4
                        || s.items
                            .iter()
                            .enumerate()
                            .any(|(i, t)| t.service.index() != Some(i) || t.attempts > 3)
                })
            {
                return Err("恢复进度无效，请核对原记录".into());
            }
            if round.boot == epoch {
                // 旧代理的未决命令可能已经创建进程，先重新采样，不重放成功项。
                for item in round.sites.iter_mut().flat_map(|s| &mut s.items) {
                    if item.phase == Phase::Starting {
                        item.finished(0, now);
                    }
                }
                round.expire(now);
                return Ok(Some(round));
            }
        }
        let reg = sites::load_registry(root).map_err(|_| "登记表暂时不可读")?;
        let claim = sites::read_claim(root, true);
        let mut default = Target::new(claim.name.clone(), String::new(), String::new());
        if claim.name.is_empty() && !root.join("stack.toml").exists() {
            for item in &mut default.items {
                item.mark(Phase::Disabled, "默认站点尚未配置")
            }
        }
        let mut targets = vec![default];
        targets.extend(reg.sites.into_iter().map(|s| Target::new(s.name, s.dir, s.created_at)));
        let mut round = Self {
            v: 1,
            boot: epoch,
            deadline: epoch + boot::WINDOW,
            cursor: 0,
            sites: targets,
        };
        round.expire(now);
        Ok(Some(round))
    }
}

#[derive(Deserialize)]
struct Control {
    v: u8,
    boot: u64,
    stopped: Vec<SvcName>,
}
fn stops(root: &Path, boot: u64) -> Result<Vec<SvcName>, String> {
    match boot::load::<Control>(&boot::gui(root, "boot-control.json"))? {
        Some(c) if c.v != 1 || c.boot > boot || c.stopped.contains(&SvcName::Unknown) => Err("停机记录异常".into()),
        Some(c) if c.boot == boot => Ok(c.stopped),
        _ => Ok(vec![]),
    }
}

#[derive(Default)]
pub(super) struct Runtime {
    round: Mutex<Option<Round>>,
    issue: Mutex<Option<String>>,
    task: tokio::sync::Mutex<Option<(Instant, boot::Task)>>,
    pub(super) submit: tokio::sync::Mutex<()>,
    initializing: AtomicBool,
    recovered: Mutex<std::collections::BTreeSet<(PathBuf, SvcName)>>,
}

impl Runtime {
    pub(super) fn new(cfg: &AgentConfig) -> Self {
        let enabled = cfg!(windows) && boot::gui(&cfg.root, "boot-install.json").exists();
        Self {
            initializing: AtomicBool::new(enabled),
            ..Self::default()
        }
    }
    pub(super) fn filter(&self, site: &Site, sample: &mut watchdog::Sample) {
        if self.initializing.load(std::sync::atomic::Ordering::Acquire) {
            sample.services.clear();
            return;
        }
        let round = lock(&self.round);
        if let Some(target) = round.as_ref().and_then(|r| r.sites.iter().find(|t| matches_site(site, t))) {
            for v in &mut sample.services {
                if let Some(item) = target.items.iter().find(|i| i.service == v.svc) {
                    if item.phase.pending() {
                        if v.state != SvcState::Ok {
                            v.reason = ReasonCode::None;
                        }
                    } else if matches!(item.phase, Phase::Failed | Phase::Timeout | Phase::Cancelled) {
                        let mut recovered = lock(&self.recovered);
                        let key = (site.root.clone(), v.svc);
                        if v.state == SvcState::Ok {
                            recovered.insert(key);
                        } else if !recovered.contains(&key) {
                            v.reason = ReasonCode::None;
                        }
                    }
                }
            }
        }
    }
    async fn inspect(&self, root: &Path, refresh: bool) -> boot::Task {
        let mut current = self.task.lock().await;
        if let Some((stamp, t)) = &*current {
            if stamp.elapsed() < Duration::from_secs(if refresh { 2 } else { 30 }) {
                return t.clone();
            }
        }
        let path = root.to_path_buf();
        let task = tokio::task::spawn_blocking(move || boot::inspect(&path, &std::env::current_exe().unwrap_or_default()))
            .await
            .unwrap_or_else(|_| boot::Task {
                state: "unknown".into(),
                ..Default::default()
            });
        *current = Some((Instant::now(), task.clone()));
        task
    }
}
fn matches_site(site: &Site, t: &Target) -> bool {
    match &site.name {
        None => t.dir.is_empty(),
        Some(n) => sites::same_name(n, &t.name) && site.root.file_name() == Some(std::ffi::OsStr::new(&t.dir)),
    }
}
pub(super) fn automatic_busy(sh: &Shared) -> bool {
    std::iter::once(sh.default_site.clone()).chain(sh.other_sites()).any(|s| {
        let jobs = lock(&s.jobs);
        jobs.active_id().and_then(|id| jobs.get(id)).is_some_and(|j| {
            j.by == JOB_BY
                || j.by == watchdog::BY
                || matches!(j.kind, JobKindName::Upgrade | JobKindName::Rollback | JobKindName::UpgradeAgent)
        })
    })
}
pub(super) async fn status(sh: &Shared, site: &Site, req: &Request) -> Response {
    let task = sh.boot.inspect(&sh.cfg.root, req.query("refresh") == Some("1")).await;
    let record = boot::installed(&sh.cfg.root);
    let policy = record.as_ref().ok().and_then(|x| x.as_ref()).map(|i| i.policy).unwrap_or_default();
    let issue = record.err().or_else(|| lock(&sh.boot.issue).clone());
    let round = lock(&sh.boot.round);
    let items = round
        .as_ref()
        .map(|r| {
            r.sites
                .iter()
                .filter(|t| req.site.is_none() || matches_site(site, t))
                .map(|t| serde_json::json!({"name":if t.name.is_empty(){"默认站点"}else{&t.name},"items":t.items}))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    json(
        200,
        &serde_json::json!({"schema":proto::SCHEMA,"agent_version":AGENT_VERSION,"task":task,"policy":policy,
      "issue":issue,"watchdog_save_error":lock(&site.watchdog_error).is_some(),"sites":items,
      "boot":round.as_ref().map(|r|r.boot),"deadline":round.as_ref().map(|r|r.deadline),
      "pending":round.as_ref().is_some_and(Round::pending)}),
    )
}

fn warn(sh: &Shared, msg: String) {
    let mut issue = lock(&sh.boot.issue);
    if issue.as_ref() != Some(&msg) {
        sh.agent_log(LogLevel::Warn, format!("开机恢复：{msg}"));
        sh.default_site.notify(NoticeKind::Warning, "开机恢复".into(), msg.clone());
        sh.audit_local(&sh.default_site, "boot.blocked", serde_json::json!({"reason":msg}), None, "failed");
        *issue = Some(msg);
    }
}
fn store_round(sh: &Shared, r: &Round) -> bool {
    if let Err(e) = boot::atomic(&boot::gui(&sh.cfg.root, "boot-recovery.json"), r) {
        warn(sh, format!("恢复进度写入失败，停止派发：{e}"));
        return false;
    }
    *lock(&sh.boot.round) = Some(r.clone());
    true
}

fn attach_missing(sh: &Arc<Shared>, shutdown: &watch::Receiver<bool>, reg: &sites::Registry) {
    let Some(factory) = sh.backend_factory.clone() else { return };
    for entry in &reg.sites {
        if read(&sh.others).iter().any(|o| {
            (sites::same_name(&o.name, &entry.name) || o.dir.eq_ignore_ascii_case(&entry.dir))
                && (o.site.is_some() || o.dir != entry.dir || o.name != entry.name)
        }) {
            continue;
        }
        let path = sites::site_root(&sh.cfg.root, &entry.dir);
        if !path.is_dir() || !sites::same_name(&sites::read_claim(&path, false).name, &entry.name) {
            continue;
        }
        let Some(_safe) = path.canonicalize().ok().filter(|actual| {
            sites::sites_dir(&sh.cfg.root)
                .canonicalize()
                .is_ok_and(|parent| actual.starts_with(parent))
        }) else {
            continue;
        };
        let (site, stream) = open_site(sh, &factory, &entry.name, path);
        if lock(&sh.boot.round).is_some() {
            lock(&site.watchdog).protect_pauses();
        }
        {
            let mut others = write(&sh.others);
            if let Some(o) = others.iter_mut().find(|o| o.dir == entry.dir && o.name == entry.name) {
                o.site = Some(site.clone());
            } else {
                others.push(OtherSite {
                    name: entry.name.clone(),
                    dir: entry.dir.clone(),
                    site: Some(site.clone()),
                });
            }
        }
        lock(&sh.site_pumps).push(sh.rt_handle.spawn(pump(sh.clone(), site.clone(), stream, shutdown.clone())));
        sh.agent_log(LogLevel::Info, format!("{}目录已恢复，重新接入站点", site.tag()));
    }
}

async fn submit(sh: &Arc<Shared>, site: &Arc<Site>, round: &mut Round, index: usize, svc: SvcName) -> bool {
    let Ok(_dispatch) = sh.boot.submit.try_lock() else { return false };
    let Ok(_submit) = site.submit.try_lock() else { return false };
    if sh.is_shutting_down()
        || site.fresh_stack().is_none()
        || automatic_busy(sh)
        || site.active_job_id().is_some()
        || !matches!(sys::stack_lock_busy(&site.root), Ok(false))
        || boot::now() >= round.deadline
    {
        return false;
    }
    let item = &mut round.sites[index].items[svc.index().unwrap()];
    item.attempts += 1;
    item.mark(Phase::Starting, "正在启动");
    item.job = None;
    round.cursor = (index + 1) % round.sites.len();
    if !store_round(sh, round) {
        let item = &mut round.sites[index].items[svc.index().unwrap()];
        item.mark(Phase::Waiting, "进度写入失败，稍后重试");
        item.attempts = item.attempts.saturating_sub(1);
        item.retry_at = boot::now() + 10;
        return false;
    }
    let job = NewJob {
        kind: JobKindName::Start,
        args: JobArgs {
            service: Some(svc),
            ..Default::default()
        },
        label: format!("开机启动{}", svc.title()),
        by: JOB_BY.into(),
        from: "local".into(),
        confirm: false,
        note: "系统开机".into(),
        chain: vec![BackendCommand::RecoverService(svc, Some((round.boot, round.deadline)))],
    };
    let (id, cmd) = lock(&site.jobs).create(job);
    round.sites[index].items[svc.index().unwrap()].job = Some(id);
    site.backend_send(cmd);
    sh.audit_local(
        site,
        ACTION,
        serde_json::json!({"service":svc,"boot":round.boot}),
        Some(id),
        "accepted",
    );
    sh.agent_log(LogLevel::Info, format!("{}开机启动{}，任务 {id}", site.tag(), svc.title()));
    sh.publish(site);
    true
}

async fn tick(sh: &Arc<Shared>, round: &mut Round, reg: &sites::Registry) {
    let now = boot::now();
    round.expire(now);
    let count = round.sites.len();
    let start = round.cursor;
    let mut sent = false;
    for offset in 0..count {
        let index = (start + offset) % count;
        let t = &mut round.sites[index];
        let site = if t.dir.is_empty() {
            Some(sh.default_site.clone())
        } else {
            if !reg
                .sites
                .iter()
                .any(|e| e.dir == t.dir && e.name == t.name && e.created_at == t.created_at)
            {
                t.block(now, "登记已变更，禁止启动");
                continue;
            }
            sh.other_sites().into_iter().find(|s| matches_site(s, t))
        };
        let Some(site) = site else {
            t.block(now, "等待站点目录");
            continue;
        };
        if site.fresh_stack().is_none() {
            continue;
        }
        let Some(sample) = sample_of(&site) else { continue };
        for item in &mut t.items {
            if item.phase == Phase::Starting {
                let result = item.job.and_then(|id| lock(&site.jobs).get(id).cloned());
                if result.as_ref().is_some_and(|j| j.state.is_active()) {
                    continue;
                }
                let code = result.and_then(|j| j.exit_code).unwrap_or(1);
                item.finished(code, now);
                sh.audit_local(
                    &site,
                    "boot.attempt",
                    serde_json::json!({"service":item.service,"exit":code}),
                    item.job,
                    match code {
                        0 => "ok",
                        20 => "cancelled",
                        3 | 21 => "waiting",
                        _ => "failed",
                    },
                );
            }
        }
        // 人工处理后已重新健康，后续异常退出仍交给日常守护。
        for item in &mut t.items {
            if matches!(item.phase, Phase::Failed | Phase::Cancelled | Phase::Timeout)
                && sample.services.iter().any(|s| s.svc == item.service && s.state == SvcState::Ok)
            {
                item.mark(Phase::Healthy, "已人工恢复");
            }
        }
        if !t.pending() || now < t.next_probe {
            continue;
        }
        if site.read_only || site.mock || !boot::compatible(&site.root) {
            t.block(now, "需升级站点脚本或切换为可管理站点");
            continue;
        }
        let Some(table) = std::fs::read_to_string(site.root.join("stack.toml"))
            .ok()
            .and_then(|s| s.trim_start_matches('\u{feff}').parse::<toml::Table>().ok())
        else {
            t.block(now, "等待有效配置");
            continue;
        };
        let name = table
            .get("project")
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if name.is_empty() || (!t.name.is_empty() && !sites::same_name(&t.name, name)) {
            t.block(now, "站点未配置或身份不匹配");
            continue;
        }
        let Ok(stopped) = stops(&site.root, round.boot) else {
            t.block(now, "停机记录异常，禁止启动");
            continue;
        };
        if let Some(svc) = t.next(&sample, &stopped, boot::external(&table), now) {
            // 恢复等待期间管理员可能改过配置。与初始预检一样，派发前校验实际端口。
            let claim = sites::read_claim(&site.root, site.is_default());
            let (occupancy, me) = sites::occupancy_for(&sh.cfg.root, reg, sh.cfg.listen.port(), site.name.as_deref());
            if me.is_none() || occupancy.port_conflicts(claim.ports, me).iter().any(|c| c.svc == svc) {
                if let Some(item) = t.items.iter_mut().find(|i| i.service == svc) {
                    item.mark(Phase::Waiting, "端口配置冲突，请核对各站点");
                    item.retry_at = now + 30;
                }
                continue;
            }
            if !sent {
                sent = submit(sh, &site, round, index, svc).await;
            }
        }
    }
}

pub(super) async fn run(sh: Arc<Shared>, mut shutdown: watch::Receiver<bool>) {
    if !cfg!(windows) || sh.default_site.mock || sh.default_site.read_only {
        sh.boot.initializing.store(false, std::sync::atomic::Ordering::Release);
        return;
    }
    let mut round = None;
    let mut new_round = false;
    let mut registry_probe = 0;
    let mut missed = 0usize;
    let started = Instant::now();
    let mut interval = tokio::time::interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {_=shutdown.changed()=>return,_=interval.tick()=>{}}
        if *shutdown.borrow() {
            return;
        }
        let now = boot::now();
        if sh.boot.initializing.load(std::sync::atomic::Ordering::Acquire) {
            let install = match boot::installed(&sh.cfg.root) {
                Ok(Some(i)) if i.policy == Policy::AllEnabled && !sh.default_site.mock && !sh.default_site.read_only => Some(i),
                Ok(_) => None,
                Err(e) => {
                    warn(&sh, e);
                    None
                }
            };
            if let Some(i) = install {
                let task = sh.boot.inspect(&sh.cfg.root, false).await;
                if !task.healthy() || !task.reliable(boot::now()) || !std::env::current_exe().is_ok_and(|exe| boot::same(&exe, &i.exe)) {
                    warn(&sh, "任务归属、程序或系统启动时间无法确认，未启动全部进程".into());
                    if (task.state == "unknown" || task.boot == 0 || !task.reliable(boot::now()))
                        && started.elapsed().as_secs() < boot::WINDOW
                        && task.uptime < boot::WINDOW
                    {
                        continue;
                    }
                } else {
                    match Round::open(&sh.cfg.root, &i, task.boot, boot::now()) {
                        Ok(Some(r)) => {
                            if !store_round(&sh, &r) {
                                continue;
                            }
                            for site in std::iter::once(sh.default_site.clone()).chain(sh.other_sites()) {
                                lock(&site.watchdog).protect_pauses();
                            }
                            *lock(&sh.boot.issue) = None;
                            if !r.pending() && r.sites.iter().any(|t| t.items.iter().any(|v| v.phase == Phase::Timeout)) {
                                warn(&sh, "开机恢复超过 30 分钟，请核对未完成项".into());
                            }
                            if r.pending() {
                                sh.audit_local(
                                    &sh.default_site,
                                    "boot.recovery",
                                    serde_json::json!({"boot":r.boot,"deadline":r.deadline,"sites":r.sites.len()}),
                                    None,
                                    "accepted",
                                );
                            }
                            new_round = true;
                            round = Some(r);
                        }
                        Ok(None) => {}
                        Err(e) => {
                            warn(&sh, e);
                            if now < task.boot + boot::WINDOW {
                                continue;
                            }
                        }
                    }
                }
            }
            sh.boot.initializing.store(false, std::sync::atomic::Ordering::Release);
        }
        let active = round.as_ref().is_some_and(Round::pending);
        if !active && !new_round && now < registry_probe {
            continue;
        }
        let Ok(reg) = sites::load_registry(&sh.cfg.root) else {
            warn(&sh, "站点登记表暂时不可读".into());
            if let Some(r) = &mut round {
                r.expire(now);
                store_round(&sh, r);
            }
            continue;
        };
        if lock(&sh.boot.issue).as_deref() == Some("站点登记表暂时不可读") {
            *lock(&sh.boot.issue) = None;
        }
        if now >= registry_probe {
            registry_probe = now + [5, 15, 30, 60][missed.min(3)];
            missed = missed.saturating_add(1);
            if sh.backend_factory.is_some() {
                let shared = sh.clone();
                let rx = shutdown.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let Ok(_changing) = shared.sites_change.try_lock() else { return };
                    if let Ok(current) = sites::load_registry(&shared.cfg.root) {
                        attach_missing(&shared, &rx, &current);
                    }
                })
                .await;
            }
        }
        let Some(r) = &mut round else { continue };
        if !active && !new_round {
            continue;
        }
        new_round = false;
        let prev = r.clone();
        let valid_install =
            matches!(boot::installed(&sh.cfg.root),Ok(Some(ref setup)) if setup.policy==Policy::AllEnabled && setup.boot!=r.boot);
        if !valid_install {
            for t in &mut r.sites {
                for i in &mut t.items {
                    if i.phase.pending() {
                        i.mark(Phase::Cancelled, "开机策略已停用或重新安装");
                    }
                }
            }
        } else {
            tick(&sh, r, &reg).await;
        }
        for (t, old) in r.sites.iter().zip(&prev.sites) {
            for (v, prior) in t.items.iter().zip(&old.items) {
                if v.phase != prior.phase || (v.reason != prior.reason && v.phase == Phase::Waiting) {
                    let result = match v.phase {
                        Phase::Failed | Phase::Timeout => "failed",
                        Phase::Cancelled => "cancelled",
                        Phase::Healthy => "ok",
                        _ => "waiting",
                    };
                    sh.audit_local(
                        &sh.default_site,
                        "boot.progress",
                        serde_json::json!({"site":t.name,"service":v.service,"phase":v.phase,"reason":v.reason}),
                        v.job,
                        result,
                    );
                    if result == "failed" {
                        sh.default_site.notify(
                            NoticeKind::Warning,
                            "开机恢复未完成".into(),
                            format!("{} {}：{}", t.name, v.service.title(), v.reason),
                        );
                    }
                }
            }
        }
        if prev.pending() && !r.pending() {
            let failed = r
                .sites
                .iter()
                .flat_map(|t| &t.items)
                .filter(|i| matches!(i.phase, Phase::Failed | Phase::Timeout))
                .count();
            sh.audit_local(
                &sh.default_site,
                "boot.recovery",
                serde_json::json!({"boot":r.boot,"failed":failed}),
                None,
                if failed > 0 { "failed" } else { "done" },
            );
            sh.publish(&sh.default_site);
        }
        if prev != *r && !store_round(&sh, r) {
            sh.boot.initializing.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(service: SvcName, state: SvcState) -> watchdog::SvcView {
        watchdog::SvcView {
            svc: service,
            enabled: true,
            state,
            reason: ReasonCode::None,
            pid: if state == SvcState::Ok { 44 } else { 0 },
        }
    }
    fn sample() -> watchdog::Sample {
        watchdog::Sample {
            services: SvcName::ALL.map(|s| row(s, SvcState::Stopped)).to_vec(),
            active_job: None,
        }
    }
    fn target() -> Target {
        Target::new(String::new(), String::new(), String::new())
    }
    fn temp(id: &str) -> PathBuf {
        std::env::temp_dir().join(format!("boot-{id}-{}", std::process::id()))
    }
    fn install(root: &Path) -> boot::Install {
        boot::Install {
            v: 1,
            boot: 100,
            installed_at: 150,
            policy: Policy::AllEnabled,
            root: root.into(),
            exe: "agent".into(),
        }
    }
    #[test]
    fn starts_without_pid_records_and_obeys_dependencies() {
        let mut t = target();
        let mut s = sample();
        for svc in SvcName::ALL {
            assert_eq!(t.next(&s, &[], false, 200), Some(svc));
            s.services[svc.index().unwrap()] = row(svc, SvcState::Ok);
        }
        assert_eq!(t.next(&s, &[], false, 210), None);
        assert!(!t.pending());
    }
    #[test]
    fn manual_stop_cancels_pending_and_busy_waits() {
        let mut t = target();
        let mut s = sample();
        s.active_job = Some(3);
        assert_eq!(t.next(&s, &[], false, 200), None);
        s.active_job = None;
        assert_eq!(t.next(&s, &[SvcName::Database], false, 211), None);
        assert_eq!(t.items[0].phase, Phase::Cancelled);
        assert_eq!(t.next(&s, &[], false, 215), None);
    }
    #[test]
    fn external_database_and_disabled_frontend_not_started() {
        let mut t = target();
        let mut s = sample();
        s.services[3].enabled = false;
        assert_eq!(t.next(&s, &[], true, 200), None);
        s.services[0] = row(SvcName::Database, SvcState::Ok);
        assert_eq!(t.next(&s, &[], true, 205), Some(SvcName::Backend));
        assert_eq!(t.items[0].phase, Phase::Disabled);
        assert_eq!(t.items[3].phase, Phase::Disabled);
    }
    #[test]
    fn port_conflict_and_existing_process_never_forced() {
        let mut t = target();
        let mut s = sample();
        s.services[0].reason = ReasonCode::PortTaken;
        assert_eq!(t.next(&s, &[], false, 300), None);
        s.services[0].reason = ReasonCode::HealthFailed;
        s.services[0].pid = 99;
        assert_eq!(t.next(&s, &[], false, 301), None);
    }
    #[test]
    fn retry_budget_excludes_locks_and_waits() {
        let mut t = target();
        for code in [3, 21, 3, 21] {
            let i = &mut t.items[0];
            i.attempts += 1;
            i.finished(code, 199);
            assert_eq!(i.attempts, 0);
        }
        for (n, delay) in [(1, 30), (2, 120)] {
            let i = &mut t.items[0];
            i.attempts = n;
            i.finished(4, 300);
            assert_eq!(i.retry_at, 300 + delay);
            assert_eq!(t.next(&sample(), &[], false, 299 + delay), None);
            assert_eq!(t.next(&sample(), &[], false, 300 + delay), Some(SvcName::Database));
        }
        t.items[0].attempts = 3;
        t.items[0].finished(4, 550);
        assert_eq!(t.items[0].phase, Phase::Failed);
    }
    #[test]
    fn boot_once_resume_and_timeout() {
        let root = temp("resume");
        let installed = install(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("stack.toml"), "[project]\nname='A'").unwrap();
        assert!(Round::open(&root, &installed, 100, 152).unwrap().is_none());
        let mut r = Round::open(&root, &installed, 200, 207).unwrap().unwrap();
        r.sites[0].items[0].phase = Phase::Healthy;
        r.sites[0].items[1].phase = Phase::Starting;
        let path = boot::gui(&root, "boot-recovery.json");
        boot::atomic(&path, &r).unwrap();
        let mut resumed = Round::open(&root, &installed, 200, 255).unwrap().unwrap();
        assert_eq!(resumed.sites[0].items[0].phase, Phase::Healthy);
        assert_eq!(resumed.sites[0].items[1].phase, Phase::Verifying);
        resumed.expire(1999);
        assert!(resumed.pending());
        resumed.expire(2000);
        assert!(!resumed.pending());
        boot::atomic(&path, &resumed).unwrap();
        assert!(!Round::open(&root, &installed, 200, 2001).unwrap().unwrap().pending());
        assert!(Round::open(&root, &installed, 2010, 2013).unwrap().unwrap().pending());
        std::fs::write(path, "{").unwrap();
        assert!(Round::open(&root, &installed, 2010, 2013).is_err());
    }
    #[test]
    fn stop_marker_is_per_boot_and_corrupt_fails_closed() {
        let root = temp("stops");
        let path = boot::gui(&root, "boot-control.json");
        boot::atomic(&path, &serde_json::json!({"boot":200,"v":1,"stopped":["backend"]})).unwrap();
        assert_eq!(stops(&root, 200).unwrap(), vec![SvcName::Backend]);
        assert!(stops(&root, 250).unwrap().is_empty());
        std::fs::write(path, "{").unwrap();
        assert!(stops(&root, 200).is_err());
    }
}

#[cfg(test)]
mod scheduler_tests {
    use super::*;
    use crate::mock::{MockBackend, MockOptions};
    async fn engine(mode: &str) -> (AgentHandle, PathBuf) {
        let root = std::env::temp_dir().join(format!("boot-agent-{}-{mode}-{}", std::process::id(), boot::now()));
        std::fs::create_dir_all(root.join("run/gui")).unwrap();
        std::fs::write(root.join("stack.toml"), "[project]\nname='Default'").unwrap();
        let mut cfg = AgentConfig::new(&root);
        cfg.single_instance = false;
        cfg.listen.set_port(0);
        cfg.listen.set_ip(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        cfg.protect_token_file = false;
        cfg.watchdog.enabled = false;
        let backend = MockBackend::new(MockOptions {
            start: proto::FixtureName::Stopped,
            ..Default::default()
        });
        let h = start_agent_with_factory(cfg, Box::new(backend), crate::mock::backend_factory())
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while sample_of(&h.shared.default_site).is_none() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
        (h, root)
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_job_queue_and_mock_processes_boot_disabled_watchdog() {
        let (h, root) = engine("queue").await;
        let sh = h.shared.clone();
        let now = boot::now();
        let i = boot::Install {
            v: 1,
            boot: 1,
            installed_at: 2,
            policy: Policy::AllEnabled,
            root: root.clone(),
            exe: "demo".into(),
        };
        let mut r = Round::open(&root, &i, now - 10, now).unwrap().unwrap();
        let sample = sample_of(&sh.default_site).unwrap();
        let first = r.sites[0].next(&sample, &[], false, now).unwrap();
        assert_eq!(first, SvcName::Database);
        assert!(submit(&sh, &sh.default_site, &mut r, 0, first).await);
        assert!(!submit(&sh, &sh.default_site, &mut r, 0, SvcName::Backend).await);
        let id = r.sites[0].items[0].job.unwrap();
        for _ in 0..180 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let info = lock(&sh.default_site.jobs).get(id).unwrap().clone();
            if !info.state.is_active() {
                break;
            }
        }
        let job = lock(&sh.default_site.jobs).get(id).unwrap().clone();
        assert_eq!(job.by, JOB_BY);
        assert_eq!(job.exit_code, Some(0));
        assert!(!lock(&sh.default_site.watchdog).enabled());
        h.shutdown().await;
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn late_site_identity_checked_and_attached_only_once() {
        let (h, root) = engine("late").await;
        let sh = h.shared.clone();
        let target = sites::site_root(&root, "Late");
        std::fs::create_dir_all(&target).unwrap();
        let mut reg = sites::Registry::default();
        reg.sites.push(sites::SiteEntry {
            name: "Late".into(),
            dir: "Late".into(),
            ..Default::default()
        });
        sites::save_registry(&root, &reg).unwrap();
        let shutdown = h.shutdown_tx.subscribe();
        let cfg = target.join("stack.toml");
        std::fs::write(&cfg, "[project]\nname='Other'").unwrap();
        attach_missing(&sh, &shutdown, &reg);
        assert_eq!(sh.other_sites().len(), 0);
        std::fs::write(&cfg, "[project]\nname='Late'").unwrap();
        attach_missing(&sh, &shutdown, &reg);
        attach_missing(&sh, &shutdown, &reg);
        assert_eq!(sh.other_sites().len(), 1);
        assert_eq!(lock(&sh.site_pumps).len(), 1);
        h.shutdown().await;
    }
    #[test]
    fn boot_status_always_requires_authentication() {
        for path in ["/v1/boot-start", "/v1/boot-start?refresh=1", "//v1/sites/demo//boot-start/"] {
            assert!(token_even_when_open(path));
        }
    }

    // 只替换 Windows 的任务查询结果和业务进程，运行正式调度循环、队列和磁盘接续路径。
    #[cfg(windows)]
    struct IsolatedStack(MockBackend);
    #[cfg(windows)]
    impl AgentBackend for IsolatedStack {
        fn start(&mut self, sink: EventSink) {
            self.0.start(sink)
        }
        fn send(&self, cmd: BackendCommand) {
            self.0.send(cmd)
        }
        fn shutdown(&mut self) {
            self.0.shutdown()
        }
        fn label(&self) -> &'static str {
            self.0.label()
        }
    }

    #[cfg(windows)]
    async fn start_isolated_stack(root: &Path) -> AgentHandle {
        let mut cfg = AgentConfig::new(root);
        cfg.single_instance = false;
        cfg.listen.set_port(0);
        cfg.listen.set_ip(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        cfg.protect_token_file = false;
        cfg.watchdog.enabled = false;
        let backend = MockBackend::new(MockOptions {
            start: proto::FixtureName::Stopped,
            ..Default::default()
        });
        super::super::start_agent(cfg, Box::new(IsolatedStack(backend))).await.unwrap()
    }

    #[cfg(windows)]
    async fn simulate_boot(h: &AgentHandle, epoch: u64) {
        let b = &h.shared.boot;
        let task = boot::Task {
            boot: epoch,
            uptime: boot::now() - epoch,
            clock_ok: true,
            state: "configured".into(),
            kind: "boot".into(),
            enabled: true,
            running: true,
            matches: true,
            account_ok: true,
            valid: true,
            repeat: true,
            login: "S4U".into(),
            ..Default::default()
        };
        *b.task.lock().await = Some((Instant::now(), task));
        b.initializing.store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cold_boot_all_then_no_replay() {
        let root = std::env::temp_dir().join(format!("boot-cold-{}", sites::new_marker_token()));
        std::fs::create_dir_all(root.join("run/gui")).unwrap();
        std::fs::write(root.join("stack.toml"), "[project]\nname='Default'\n").unwrap();
        std::fs::write(
            root.join("stack.ps1"),
            "# deploy-dash boot-control.v1\nfunction Test-StackRecovery() {}\n",
        )
        .unwrap();
        let epoch = boot::now() - 60;
        let h = start_isolated_stack(&root).await;
        assert!(!h.shared.default_site.mock);
        assert!(!lock(&h.shared.default_site.watchdog).enabled());
        let setup = boot::Install {
            v: 1,
            policy: Policy::AllEnabled,
            boot: epoch - 600,
            installed_at: epoch - 500,
            root: root.clone(),
            exe: std::env::current_exe().unwrap(),
        };
        boot::atomic(&boot::gui(&root, "boot-install.json"), &setup).unwrap();
        simulate_boot(&h, epoch).await;
        let until = Instant::now() + Duration::from_secs(63);
        loop {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let snapshot = lock(&h.shared.boot.round).clone();
            if snapshot.as_ref().is_some_and(|r| !r.pending()) {
                break;
            }
            assert!(
                Instant::now() < until,
                "开机恢复未完成 {:?} {:?}",
                snapshot,
                lock(&h.shared.boot.issue)
            );
        }
        let snap = lock(&h.shared.boot.round).clone().unwrap();
        assert_eq!(snap.boot, epoch);
        let live = sample_of(&h.shared.default_site).unwrap();
        let mut ids = Vec::new();
        for item in &snap.sites[0].items {
            let srv = live.services.iter().find(|v| v.svc == item.service).unwrap();
            if srv.enabled {
                assert_eq!(item.phase, Phase::Healthy, "{item:?}");
                assert_eq!(item.attempts, 1);
                ids.push(item.job.unwrap());
                assert_eq!(srv.state, SvcState::Ok);
            } else {
                assert_eq!(item.phase, Phase::Disabled);
            }
        }
        assert_eq!(ids.len(), 4, "四项都应启动：{snap:?}");
        assert!(ids.windows(2).all(|w| w[0] < w[1]));
        assert!(!lock(&h.shared.default_site.watchdog).enabled());
        h.shutdown().await;
        let saved = std::fs::read(boot::gui(&root, "boot-recovery.json")).unwrap();
        // 再起代理时，替身进程全部停着。已完成的轮次不能重新启动这些进程。
        // 先启动无任务的测试代理，再把策略交给模拟时钟，避免测试线程抢先查询本机计划任务。
        let path = boot::gui(&root, "boot-install.json");
        let saved_install = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let h2 = start_isolated_stack(&root).await;
        std::fs::write(&path, saved_install).unwrap();
        simulate_boot(&h2, epoch).await;
        tokio::time::sleep(Duration::from_secs(7)).await;
        let resumed = lock(&h2.shared.boot.round).clone().unwrap();
        assert_eq!(resumed, snap);
        assert_eq!(std::fs::read(boot::gui(&root, "boot-recovery.json")).unwrap(), saved);
        assert!(
            sample_of(&h2.shared.default_site)
                .unwrap()
                .services
                .iter()
                .all(|v| v.state != SvcState::Ok)
        );
        assert!(h2.shared.default_site.active_job_id().is_none());
        h2.shutdown().await;
    }
}
